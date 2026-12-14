//! Power management (`PDS` Power-Down Sleep and `HBN` Hibernation) for BL616/BL618.
//!
//! Supports:
//! - **PDS1 retained sleep** ([`sleep_pds1_ticks`], [`sleep_pds1_ms`]): powers down the wireless
//!   (`WB`) domain and gates clocks while retaining CPU state, OCRAM, and WRAM, waking cleanly
//!   right after `wfi` via the `PDS_WAKEUP` interrupt (CLIC IRQ 66) from the 32 kHz PDS timer
//!   or an `HBN_OUT0` RTC alarm.
//! - **HBN deep hibernation** ([`enter_hbn`]): powers down the core and RAM domains (`HBN0`/`HBN1`/`HBN2`)
//!   and wakes via cold/warm reset on RTC alarm or AON GPIO trigger.
//! - **Always-on HBN retention scratchpad** ([`read_scratch`], [`write_scratch`]) backed by
//!   `HBN_RSV0..3` (`0x2000_F100..0x2000_F10C`), plus `PDS_STAT` reset-cause inspection.

use core::convert::Infallible;
use core::sync::atomic::{AtomicU16, AtomicU32, Ordering};

use crate::pac;
use crate::rf;

/// Minimum PDS sleep duration in 32.768 kHz ticks (matches `PDS_WARMUP_LATENCY_CNT = 32`).
pub const PDS_MIN_SLEEP_TICKS: u32 = 32;

/// Nominal 32 kHz sleep timer frequency (Hz).
pub const SLEEP_TICK_HZ: u32 = 32_768;

/// Power management errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Requested sleep duration is zero or shorter than hardware warmup latency (`<= 32` ticks).
    DurationTooShort,
    /// Scratchpad register index is out of range (`0..=3`).
    InvalidScratchIndex,
    /// Cannot power down the wireless (`WB`) domain in PDS1 while Wi-Fi, BLE, or M154 is active.
    RadioActive,
    /// Requested wakeup source is incompatible with the chosen hibernation level (e.g. RTC in HBN2).
    InvalidWakeupConfig,
}

/// HBN deep hibernation levels (wakes via chip reset).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HbnLevel {
    /// `HBN0`: AON + HBN RTC + HBN core powered; main core/RAM off.
    Hbn0,
    /// `HBN1`: AON + HBN RTC powered; HBN core and main core/RAM off.
    Hbn1,
    /// `HBN2`: AON only; HBN RTC, HBN core, and main core/RAM off (GPIO wakeup only).
    Hbn2,
}

/// Decoded PDS wakeup event bitmask (`PDS_INT.wakeup_event`, bits 30:21).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WakeupEvents(pub u16);

impl WakeupEvents {
    /// Woke due to `PDS_TIME1` sleep timer expiration (event bit 0).
    #[inline]
    pub const fn pds_timer(self) -> bool {
        (self.0 & (1 << 0)) != 0
    }

    /// Woke due to `HBN_OUT0` (RTC alarm or AON GPIO, event bit 1).
    #[inline]
    pub const fn hbn_out0(self) -> bool {
        (self.0 & (1 << 1)) != 0
    }

    /// Woke due to `HBN_OUT1` (BOR / ACOMP, event bit 2).
    #[inline]
    pub const fn hbn_out1(self) -> bool {
        (self.0 & (1 << 2)) != 0
    }

    /// Woke due to PDS GPIO interrupt (event bit 3).
    #[inline]
    pub const fn pds_gpio(self) -> bool {
        (self.0 & (1 << 3)) != 0
    }

    /// Raw 10-bit `wakeup_event` bitfield.
    #[inline]
    pub const fn raw(self) -> u16 {
        self.0
    }
}

/// Bitmask of wakeup sources enabled for PDS sleep (`PDS_INT.wakeup_src_en`, bits 19:10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WakeupSources(u16);

impl WakeupSources {
    /// No additional wakeup sources.
    pub const NONE: Self = Self(0);
    /// Wake on `PDS_TIME1` timer expiration.
    pub const PDS_TIMER: Self = Self(1 << 0);
    /// Wake on `HBN_OUT0` (RTC alarm or AON GPIO).
    pub const HBN_OUT0: Self = Self(1 << 1);
    /// Wake on `HBN_OUT1` (BOR / ACOMP).
    pub const HBN_OUT1: Self = Self(1 << 2);
    /// Wake on PDS GPIO interrupt.
    pub const PDS_GPIO: Self = Self(1 << 3);

    /// Combine two wakeup source bitmasks.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Raw 10-bit mask written to `PDS_INT.wakeup_src_en`.
    #[inline]
    pub const fn bits(self) -> u16 {
        self.0 & 0x03FF
    }
}

static LAST_PDS_EVENTS: AtomicU16 = AtomicU16::new(0);
static LAST_HBN_STAT: AtomicU32 = AtomicU32::new(0);

#[cfg(feature = "embassy")]
static HBN_WAKER: embassy_sync::waitqueue::AtomicWaker = embassy_sync::waitqueue::AtomicWaker::new();

/// Interrupt handler for `PDS_WAKEUP` (CLIC IRQ 66).
pub struct PdsWakeupHandler {
    _private: (),
}

impl crate::interrupt::typelevel::Handler<crate::interrupt::typelevel::PDS_WAKEUP>
    for PdsWakeupHandler
{
    unsafe fn on_interrupt() {
        let pds = pac::PDS;
        let events = pds.int().read().wakeup_event();
        LAST_PDS_EVENTS.fetch_or(events, Ordering::AcqRel);
        // Pulse `int_clr` (0 -> 1 -> 0) per `PDS_IntClear` in `bl616_pds.c`.
        pds.int().modify(|w| w.set_int_clr(false));
        pds.int().modify(|w| w.set_int_clr(true));
        pds.int().modify(|w| w.set_int_clr(false));
    }
}

/// Interrupt handler for `HBN_OUT0` (CLIC IRQ 67, RTC alarm and AON GPIO wakeup).
pub struct HbnOut0Handler {
    _private: (),
}

impl crate::interrupt::typelevel::Handler<crate::interrupt::typelevel::HBN_OUT0>
    for HbnOut0Handler
{
    unsafe fn on_interrupt() {
        let hbn = pac::HBN;
        let stat = hbn.irq_stat().read();
        // Disable RTC compare BEFORE clearing `irq_clr` so a level-triggered alarm cannot re-latch.
        hbn.ctl().modify(|w| w.set_rtc_ctl(0));
        hbn.irq_clr().write_value(stat);
        hbn.irq_clr().write_value(0);
        LAST_HBN_STAT.fetch_or(stat, Ordering::AcqRel);
        #[cfg(feature = "embassy")]
        HBN_WAKER.wake();
    }
}

/// Read one of the four always-on 32-bit HBN retention scratchpad registers (`HBN_RSV0..3`).
pub fn read_scratch(index: usize) -> Result<u32, Error> {
    if index >= 4 {
        return Err(Error::InvalidScratchIndex);
    }
    Ok(pac::HBN.rsv(index).read())
}

/// Write one of the four always-on 32-bit HBN retention scratchpad registers (`HBN_RSV0..3`).
pub fn write_scratch(index: usize, value: u32) -> Result<(), Error> {
    if index >= 4 {
        return Err(Error::InvalidScratchIndex);
    }
    pac::HBN.rsv(index).write_value(value);
    Ok(())
}

/// Read the 3-bit `PDS_STAT.reset_event` field indicating the last hardware reset source.
#[inline]
pub fn reset_event() -> u8 {
    pac::PDS.stat().read().reset_event()
}

/// Clear the latched `PDS_STAT.reset_event` field.
#[inline]
pub fn clear_reset_event() {
    pac::PDS.stat().modify(|w| w.set_clr_reset_event(true));
    pac::PDS.stat().modify(|w| w.set_clr_reset_event(false));
}

/// Clear all pending `HBN_IRQ_STAT` flags.
pub fn clear_hbn_irqs() {
    let hbn = pac::HBN;
    hbn.irq_clr().write_value(0xFFFF_FFFF);
    hbn.irq_clr().write_value(0);
    LAST_HBN_STAT.store(0, Ordering::Release);
}

/// Wait in `WFI` for an `HBN_OUT0` RTC alarm (CLIC IRQ 67) previously armed with
/// [`crate::rtc::Rtc::set_alarm_ticks`], returning the captured `HBN_IRQ_STAT` bitmask.
pub fn wait_rtc_alarm_blocking(
    _irq: impl crate::interrupt::typelevel::Binding<
        crate::interrupt::typelevel::HBN_OUT0,
        HbnOut0Handler,
    >,
) -> u32 {
    use crate::interrupt::typelevel::Interrupt as _;

    LAST_HBN_STAT.store(0, Ordering::Release);
    // Check status and enter WFI with MIE masked so the ISR cannot consume the alarm between
    // the check and `wfi`. On RISC-V, `wfi` still wakes on an enabled pending CLIC interrupt.
    let stat = critical_section::with(|_| {
        crate::rt::enable_irq(crate::interrupt::typelevel::HBN_OUT0::IRQ);
        loop {
            let hw_stat = pac::HBN.irq_stat().read();
            if hw_stat != 0 {
                pac::HBN.ctl().modify(|w| w.set_rtc_ctl(0));
                pac::HBN.irq_clr().write_value(hw_stat);
                pac::HBN.irq_clr().write_value(0);
                break hw_stat;
            }
            let sw_stat = LAST_HBN_STAT.swap(0, Ordering::AcqRel);
            if sw_stat != 0 {
                break sw_stat;
            }
            #[cfg(target_arch = "riscv32")]
            unsafe {
                core::arch::asm!("wfi", options(nomem, nostack, preserves_flags));
            }
            #[cfg(not(target_arch = "riscv32"))]
            break 0;
        }
    });
    crate::rt::disable_irq(crate::interrupt::typelevel::HBN_OUT0::IRQ);
    stat
}

#[cfg(feature = "embassy")]
struct HbnIrqGuard;

#[cfg(feature = "embassy")]
impl Drop for HbnIrqGuard {
    fn drop(&mut self) {
        use crate::interrupt::typelevel::Interrupt as _;
        crate::rt::disable_irq(crate::interrupt::typelevel::HBN_OUT0::IRQ);
    }
}

/// Asynchronously await an `HBN_OUT0` RTC alarm (CLIC IRQ 67) previously armed with
/// [`crate::rtc::Rtc::set_alarm_ticks`].
///
/// Only one caller may await `wait_rtc_alarm` at a time.
#[cfg(feature = "embassy")]
pub async fn wait_rtc_alarm(
    _irq: impl crate::interrupt::typelevel::Binding<
        crate::interrupt::typelevel::HBN_OUT0,
        HbnOut0Handler,
    >,
) -> u32 {
    use crate::interrupt::typelevel::Interrupt as _;
    LAST_HBN_STAT.store(0, Ordering::Release);
    crate::rt::enable_irq(crate::interrupt::typelevel::HBN_OUT0::IRQ);
    let _guard = HbnIrqGuard;
    core::future::poll_fn(|cx| {
        let s = LAST_HBN_STAT.swap(0, Ordering::AcqRel);
        if s != 0 {
            return core::task::Poll::Ready(s);
        }
        HBN_WAKER.register(cx.waker());
        let s = LAST_HBN_STAT.swap(0, Ordering::AcqRel);
        if s != 0 {
            core::task::Poll::Ready(s)
        } else {
            core::task::Poll::Pending
        }
    })
    .await
}

/// Enter **PDS1** retained sleep for `sleep_ticks_32k` 32.768 kHz ticks (or indefinitely if
/// `sleep_ticks_32k == 0`, waking on `extra_sources`), returning the hardware [`WakeupEvents`].
///
/// In PDS1, the CPU core, OCRAM, WRAM, and active clocks (XTAL/PLL) remain retained so execution
/// resumes cleanly right after `wfi` without a reset or flash re-initialization, while the
/// wireless (`WB`) domain is isolated and powered down.
///
/// Returns [`Error::RadioActive`] if Wi-Fi, BLE, or IEEE 802.15.4 currently holds a radio lease.
pub fn sleep_pds1_ticks(
    sleep_ticks_32k: u32,
    extra_sources: WakeupSources,
    _irq: impl crate::interrupt::typelevel::Binding<
        crate::interrupt::typelevel::PDS_WAKEUP,
        PdsWakeupHandler,
    >,
) -> Result<WakeupEvents, Error> {
    use crate::interrupt::typelevel::Interrupt as _;

    if rf::wifi_active() || rf::ble_active() || rf::m154_active() {
        return Err(Error::RadioActive);
    }
    if sleep_ticks_32k != 0 && sleep_ticks_32k <= PDS_MIN_SLEEP_TICKS {
        return Err(Error::DurationTooShort);
    }

    let sources = if sleep_ticks_32k != 0 {
        extra_sources.union(WakeupSources::PDS_TIMER)
    } else {
        extra_sources
    };
    if sources.bits() == 0 {
        return Err(Error::InvalidWakeupConfig);
    }

    // Run arm -> WFI -> wake-event capture inside a critical section (MIE = 0) so `PdsWakeupHandler`
    // cannot consume the wakeup before `wfi` executes. On RISC-V, `wfi` wakes on any enabled
    // pending CLIC interrupt even when `mstatus.MIE == 0`.
    let events = critical_section::with(|_| {
        let pds = pac::PDS;

        let saved_ctl2 = pds.ctl2().read();
        let saved_ctl3 = pds.ctl3().read();
        let saved_ctl4 = pds.ctl4().read();
        let saved_ctl5 = pds.ctl5().read();
        let saved_ram1 = pds.ram1().read();

        // 1. Clear stale PDS interrupt flags and unmask `PDS_WAKE_INT` + selected wakeup sources.
        LAST_PDS_EVENTS.store(0, Ordering::Release);
        pds.int().modify(|w| {
            w.set_int_clr(false);
            w.set_wake_int_mask(false);
            w.set_wakeup_src_en(sources.bits());
        });
        pds.int().modify(|w| w.set_int_clr(true));
        pds.int().modify(|w| w.set_int_clr(false));

        // 2. Program PDS_TIME1 (subtracting hardware warmup latency per `PDS_Enable`).
        if sleep_ticks_32k > PDS_MIN_SLEEP_TICKS {
            pds.time1()
                .write_value(sleep_ticks_32k - PDS_MIN_SLEEP_TICKS);
        }

        // 3. Configure PDS1 domain controls (`pdsCfgLevel1` from `bl616_pm.c`, keeping XTAL/PLL/CPU
        //    alive for instant RAM-retained resume while isolating & powering down WB).
        pds.ctl2().write_value(0);
        // PDS_CTL3: wbIsoEn = 1 (bit 27)
        pds.ctl3().write_value(1 << 27);
        // PDS_CTL4: wbPwrOff = 1 (bit 12), wbRst = 1 (bit 13)
        pds.ctl4().write_value((1 << 12) | (1 << 13));
        // PDS_CTL5: cpuWfiMask = 0 (bit 0 = 0 so WFI triggers PDS)
        pds.ctl5().write_value(0);
        pds.ram1().write_value(saved_ram1 | (1 << 31));

        // PDS_CTL: clkOff(8) | memStby(9) | isolation(11) | pdsPwrOff(13) | sleepForever(1 if 0)
        let mut ctl: u32 = (1 << 8) | (1 << 9) | (1 << 11) | (1 << 13);
        if sleep_ticks_32k == 0 {
            ctl |= 1 << 1;
        }

        crate::rt::enable_irq(crate::interrupt::typelevel::PDS_WAKEUP::IRQ);

        // Rising edge on `pdsStart` (bit 0) arms the PDS state machine, which enters sleep on `wfi`.
        pds.ctl().write_value(ctl);
        pds.ctl().write_value(ctl | 1);

        let captured = loop {
            #[cfg(target_arch = "riscv32")]
            unsafe {
                core::arch::asm!("wfi", options(nomem, nostack, preserves_flags));
            }
            let ev = LAST_PDS_EVENTS.swap(0, Ordering::AcqRel) | pds.int().read().wakeup_event();
            if ev != 0 {
                break ev;
            }
            #[cfg(not(target_arch = "riscv32"))]
            break 0;
        };

        // Clear `pdsStart`, pulse `int_clr`, and restore saved PDS control registers.
        pds.ctl().write_value(ctl & !1);
        pds.int().modify(|w| w.set_int_clr(true));
        pds.int().modify(|w| w.set_int_clr(false));
        pds.ctl2().write_value(saved_ctl2);
        pds.ctl3().write_value(saved_ctl3);
        pds.ctl4().write_value(saved_ctl4);
        pds.ctl5().write_value(saved_ctl5);
        pds.ram1().write_value(saved_ram1);
        crate::rt::disable_irq(crate::interrupt::typelevel::PDS_WAKEUP::IRQ);

        // If `HBN_OUT0` woke PDS1, disable RTC compare and clear HBN IRQ so it does not re-trigger.
        if (captured & WakeupSources::HBN_OUT0.bits()) != 0 {
            pac::HBN.ctl().modify(|w| w.set_rtc_ctl(0));
            clear_hbn_irqs();
        }

        captured
    });

    Ok(WakeupEvents(events))
}

/// Convenience wrapper for [`sleep_pds1_ticks`] taking a duration in milliseconds (`>= 2` ms).
pub fn sleep_pds1_ms(
    ms: u32,
    extra_sources: WakeupSources,
    irq: impl crate::interrupt::typelevel::Binding<
        crate::interrupt::typelevel::PDS_WAKEUP,
        PdsWakeupHandler,
    >,
) -> Result<WakeupEvents, Error> {
    if ms == 0 {
        return Err(Error::DurationTooShort);
    }
    let ticks = ((u64::from(ms) * u64::from(SLEEP_TICK_HZ)) / 1_000).min(u64::from(u32::MAX)) as u32;
    sleep_pds1_ticks(ticks, extra_sources, irq)
}

/// Enter **HBN** deep hibernation (`HBN0`, `HBN1`, or `HBN2`).
///
/// The chip powers down the core and RAM domains and wakes via hardware reset when the
/// programmed RTC alarm (in `HBN0`/`HBN1`) or AON GPIO wakeup triggers.
///
/// Returns [`Error::InvalidWakeupConfig`] if `HbnLevel::Hbn2` is paired with an RTC alarm
/// (since `HBN2` powers down the RTC domain), or [`Error::DurationTooShort`] if `Some(0)` is passed.
pub fn enter_hbn(level: HbnLevel, rtc_sleep_ticks: Option<u64>) -> Result<Infallible, Error> {
    if matches!(level, HbnLevel::Hbn2) && rtc_sleep_ticks.is_some() {
        return Err(Error::InvalidWakeupConfig);
    }
    if matches!(rtc_sleep_ticks, Some(0)) {
        return Err(Error::DurationTooShort);
    }

    // Mask global interrupts before programming hibernation wakeup and power-down bits.
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("csrc mstatus, 8", options(nomem, nostack));
    }

    let hbn = pac::HBN;
    // Always disable any stale RTC compare before clearing HBN IRQ flags.
    hbn.ctl().modify(|w| w.set_rtc_ctl(0));
    clear_hbn_irqs();

    if let Some(delta) = rtc_sleep_ticks {
        hbn.rtc_time_h().modify(|w| w.set_latch(true));
        hbn.rtc_time_h().modify(|w| w.set_latch(false));
        let now = (u64::from(hbn.rtc_time_h().read().val()) << 32) | u64::from(hbn.rtc_time_l().read());
        let target = now.wrapping_add(delta) & 0x00FF_FFFF_FFFF;
        hbn.time_l().write_value(target as u32);
        hbn.time_h().write_value((target >> 32) as u32);
    }

    // Program RTC compare enable (if armed), power-down domain bits, and `hbn_mode` in one write
    // so an RTC alarm cannot fire between arming compare and entering HBN.
    hbn.ctl().modify(|w| {
        if rtc_sleep_ticks.is_some() {
            w.set_rtc_dly_option(true);
            w.set_rtc_ctl(1);
            w.set_rtc_en(true);
        }
        match level {
            HbnLevel::Hbn0 => {
                w.set_pwrdn_hbn_core(false);
                w.set_pwrdn_hbn_rtc(false);
            }
            HbnLevel::Hbn1 => {
                w.set_pwrdn_hbn_core(true);
                w.set_pwrdn_hbn_rtc(false);
            }
            HbnLevel::Hbn2 => {
                w.set_pwrdn_hbn_core(true);
                w.set_pwrdn_hbn_rtc(true);
            }
        }
        w.set_hbn_mode(true);
    });

    loop {
        #[cfg(target_arch = "riscv32")]
        unsafe {
            core::arch::asm!("wfi", options(nomem, nostack, preserves_flags));
        }
        #[cfg(not(target_arch = "riscv32"))]
        core::hint::spin_loop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wakeup_events_and_sources_decode_bits() {
        let src = WakeupSources::PDS_TIMER.union(WakeupSources::HBN_OUT0);
        assert_eq!(src.bits(), 0x0003);

        let ev = WakeupEvents(0x0005);
        assert!(ev.pds_timer());
        assert!(!ev.hbn_out0());
        assert!(ev.hbn_out1());
        assert!(!ev.pds_gpio());
    }
}
