//! Power management (`PDS` Power-Down Sleep and `HBN` Hibernation) for BL616/BL618.
//!
//! Supports:
//! - **PDS1 retained sleep** ([`sleep_pds1`]): consumes an idle [`Wb`](crate::wb::Wb) handle
//!   (proving at compile time that no 2.4 GHz radio is active), powers down the wireless (`WB`)
//!   domain while retaining CPU/OCRAM/WRAM, wakes cleanly after `wfi` via `PDS_WAKEUP` (CLIC IRQ 66),
//!   and returns `Wb` in [`state::Cold`](crate::wb::state::Cold) so RF re-calibration is enforced
//!   before reusing any radio.
//! - **HBN deep hibernation** ([`enter_hbn`]): infallible enum [`Hibernation`] encoding valid
//!   `(level, rtc_ticks)` combinations (`HBN2` cannot accept an RTC wakeup).
//! - **Always-on HBN retention scratchpad** ([`read_scratch`], [`write_scratch`]) backed by
//!   `HBN_RSV0..3` (`0x2000_F100..0x2000_F10C`), plus `PDS_STAT` reset-cause inspection.

use core::num::NonZeroU64;
use core::sync::atomic::{AtomicU16, AtomicU32, Ordering};

use crate::pac;
use crate::wb::{EmLayout, Wb, WbState, state};

/// Minimum PDS sleep duration in 32.768 kHz ticks (matches `PDS_WARMUP_LATENCY_CNT = 32`).
pub const PDS_MIN_SLEEP_TICKS: u32 = 32;

/// Nominal 32 kHz sleep timer frequency (Hz).
pub const SLEEP_TICK_HZ: u32 = 32_768;

/// Power management errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Scratchpad register index is out of range (`0..=3`).
    InvalidScratchIndex,
}

/// Validated 40-bit non-zero HBN RTC hibernation duration (`1..=0x00FF_FFFF_FFFF` ticks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HbnTicks(NonZeroU64);

impl HbnTicks {
    /// Maximum 40-bit HBN RTC compare delta.
    pub const MAX: u64 = 0x00FF_FFFF_FFFF;

    /// Construct from 32.768 kHz ticks; returns `None` if `0` or `> 0x00FF_FFFF_FFFF`.
    #[inline]
    pub const fn new(ticks: u64) -> Option<Self> {
        if ticks > Self::MAX {
            return None;
        }
        match NonZeroU64::new(ticks) {
            Some(nz) => Some(Self(nz)),
            None => None,
        }
    }

    #[inline]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// Non-empty bitmask of external (non-timer) PDS wakeup sources (`PDS_INT.wakeup_src_en`).
///
/// Excludes `PDS_TIMER` (bit 0) and empty masks by construction so `PdsWakeup::External`
/// can never enter indefinite sleep without a real external wakeup source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExternalWakeup(u16);

impl ExternalWakeup {
    /// Wake on `HBN_OUT0` (RTC alarm or AON GPIO, bit 1).
    pub const HBN_OUT0: Self = Self(1 << 1);
    /// Wake on GLB GPIO interrupt (bit 2).
    pub const GLB_GPIO: Self = Self(1 << 2);
    /// Wake on PDS GPIO interrupt (bit 3).
    pub const PDS_GPIO: Self = Self(1 << 3);

    /// Combine two non-empty external wakeup source masks.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Raw 10-bit mask written to `PDS_INT.wakeup_src_en` (always non-zero, bit 0 clear).
    #[inline]
    pub const fn bits(self) -> u16 {
        self.0 & 0x03FE
    }
}

/// Validated PDS1 sleep duration (`> PDS_MIN_SLEEP_TICKS` 32.768 kHz ticks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PdsTicks(u32);

impl PdsTicks {
    /// Construct from 32.768 kHz ticks; returns `None` if `ticks <= PDS_MIN_SLEEP_TICKS`.
    #[inline]
    pub const fn new(ticks: u32) -> Option<Self> {
        if ticks > PDS_MIN_SLEEP_TICKS {
            Some(Self(ticks))
        } else {
            None
        }
    }

    /// Construct from milliseconds (`>= 2` ms); returns `None` if `<= PDS_MIN_SLEEP_TICKS`.
    #[inline]
    pub const fn from_ms(ms: u32) -> Option<Self> {
        let ticks = (ms as u64).saturating_mul(SLEEP_TICK_HZ as u64) / 1_000;
        let clamped = if ticks > u32::MAX as u64 {
            u32::MAX
        } else {
            ticks as u32
        };
        Self::new(clamped)
    }

    /// Raw 32.768 kHz tick count.
    #[inline]
    pub const fn ticks(self) -> u32 {
        self.0
    }
}

/// Validated PDS1 wakeup plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdsWakeup {
    /// Sleep for `ticks` on `PDS_TIME1`, optionally also waking early on `extra` external sources.
    Timed {
        ticks: PdsTicks,
        extra: Option<ExternalWakeup>,
    },
    /// Sleep indefinitely until one of the non-empty external `sources` fires.
    External(ExternalWakeup),
}

/// HBN deep hibernation mode (wakes via chip reset).
///
/// `Hbn2` powers down the RTC domain and therefore cannot accept an RTC wakeup timer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hibernation {
    /// `HBN0`: AON + HBN RTC + HBN core powered; main core/RAM off.
    Hbn0 { rtc_ticks: Option<HbnTicks> },
    /// `HBN1`: AON + HBN RTC powered; HBN core and main core/RAM off.
    Hbn1 { rtc_ticks: Option<HbnTicks> },
    /// `HBN2`: AON only; HBN RTC, HBN core, and main core/RAM off (AON GPIO wakeup only).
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

    /// Woke due to GLB GPIO interrupt (event bit 2).
    #[inline]
    pub const fn glb_gpio(self) -> bool {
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
        // Only disable RTC compare when the RTC alarm bit (bit 16) fired, before clearing `irq_clr`.
        if (stat & (1 << 16)) != 0 {
            hbn.ctl().modify(|w| w.set_rtc_ctl(0));
        }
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
    let stat = critical_section::with(|_| {
        crate::rt::enable_irq(crate::interrupt::typelevel::HBN_OUT0::IRQ);
        loop {
            let hw_stat = pac::HBN.irq_stat().read();
            if hw_stat != 0 {
                if (hw_stat & (1 << 16)) != 0 {
                    pac::HBN.ctl().modify(|w| w.set_rtc_ctl(0));
                }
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

/// Enter **PDS1** retained sleep, powering down the wireless (`WB`) domain while retaining
/// CPU state, OCRAM, WRAM, and active clocks.
///
/// Consumes the idle [`Wb`] handle — proving at compile time that Wi-Fi, BLE, and M154 are
/// quiescent — and returns `Wb` in [`state::Cold`] (requiring re-calibration before radio use)
/// alongside the hardware [`WakeupEvents`].
pub fn sleep_pds1<L: EmLayout, S: WbState>(
    wb: Wb<L, S>,
    wakeup: PdsWakeup,
    _irq: impl crate::interrupt::typelevel::Binding<
        crate::interrupt::typelevel::PDS_WAKEUP,
        PdsWakeupHandler,
    >,
) -> (Wb<L, state::Cold>, WakeupEvents) {
    use crate::interrupt::typelevel::Interrupt as _;

    let (sleep_ticks_32k, sources_bits) = match wakeup {
        PdsWakeup::Timed { ticks, extra } => {
            (ticks.ticks(), (1 << 0) | extra.map_or(0, ExternalWakeup::bits))
        }
        PdsWakeup::External(src) => (0, src.bits()),
    };

    let events = critical_section::with(|_| {
        let pds = pac::PDS;

        let saved_ctl = pds.ctl().read();
        let saved_int = pds.int().read();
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
            w.set_wakeup_src_en(sources_bits);
        });
        pds.int().modify(|w| w.set_int_clr(true));
        pds.int().modify(|w| w.set_int_clr(false));

        // 2. Program PDS_TIME1 (subtracting hardware warmup latency per `PDS_Enable`).
        if sleep_ticks_32k > PDS_MIN_SLEEP_TICKS {
            pds.time1()
                .write_value(sleep_ticks_32k - PDS_MIN_SLEEP_TICKS);
        }

        // 3. Configure PDS1 domain controls (`pdsCfgLevel1` from `bl616_pm.c`).
        pds.ctl2().write_value(0);
        // PDS_CTL3: wbIsoEn = 1 (bit 27)
        pds.ctl3().write_value(1 << 27);
        // PDS_CTL4: wbPwrOff = 1 (bit 12), wbRst = 1 (bit 13)
        pds.ctl4().write_value((1 << 12) | (1 << 13));
        // PDS_CTL5: cpuWfiMask = 0 (bit 0 = 0 so WFI triggers PDS)
        pds.ctl5().write_value(0);
        pds.ram1().write_value(saved_ram1 | (1 << 31));

        // Preserve upper LDO/RF control fields in `PDS_CTL` (bits 31:19) while setting PDS1 sleep bits:
        // clkOff(8) | memStby(9) | isolation(11) | pdsPwrOff(13) | sleepForever(1 if external-only).
        let mut ctl: u32 = (saved_ctl & 0xFFF8_0000) | (1 << 8) | (1 << 9) | (1 << 11) | (1 << 13);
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

        // Clear `pdsStart`, pulse `int_clr`, and restore all saved PDS control registers.
        pds.ctl().write_value(saved_ctl & !1);
        pds.int().modify(|w| w.set_int_clr(true));
        pds.int().modify(|w| w.set_int_clr(false));
        pds.int().write_value(saved_int);
        pds.ctl2().write_value(saved_ctl2);
        pds.ctl3().write_value(saved_ctl3);
        pds.ctl4().write_value(saved_ctl4);
        pds.ctl5().write_value(saved_ctl5);
        pds.ram1().write_value(saved_ram1);
        crate::rt::disable_irq(crate::interrupt::typelevel::PDS_WAKEUP::IRQ);

        // If `HBN_OUT0` woke PDS1, disable RTC compare (if fired) and clear HBN IRQ.
        if (captured & ExternalWakeup::HBN_OUT0.bits()) != 0 {
            if (pac::HBN.irq_stat().read() & (1 << 16)) != 0 {
                pac::HBN.ctl().modify(|w| w.set_rtc_ctl(0));
            }
            clear_hbn_irqs();
        }

        captured
    });

    (wb.into_cold(), WakeupEvents(events))
}

/// Enter **HBN** deep hibernation (`Hbn0`, `Hbn1`, or `Hbn2`).
///
/// The chip powers down the core and RAM domains and wakes via hardware reset when the
/// programmed RTC alarm (in `Hbn0`/`Hbn1`) or AON GPIO wakeup triggers.
pub fn enter_hbn(mode: Hibernation) -> ! {
    // Mask global interrupts before programming hibernation wakeup and power-down bits.
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("csrc mstatus, 8", options(nomem, nostack));
    }

    let hbn = pac::HBN;
    hbn.ctl().modify(|w| w.set_rtc_ctl(0));
    clear_hbn_irqs();

    let (pwrdn_core, pwrdn_rtc, rtc_ticks) = match mode {
        Hibernation::Hbn0 { rtc_ticks } => (false, false, rtc_ticks),
        Hibernation::Hbn1 { rtc_ticks } => (true, false, rtc_ticks),
        Hibernation::Hbn2 => (true, true, None),
    };

    if let Some(delta) = rtc_ticks {
        hbn.rtc_time_h().modify(|w| w.set_latch(true));
        hbn.rtc_time_h().modify(|w| w.set_latch(false));
        let now = (u64::from(hbn.rtc_time_h().read().val()) << 32) | u64::from(hbn.rtc_time_l().read());
        let target = now.wrapping_add(delta.get()) & 0x00FF_FFFF_FFFF;
        hbn.time_l().write_value(target as u32);
        hbn.time_h().write_value((target >> 32) as u32);
    }

    // Program RTC compare enable (if armed), power-down domain bits, and `hbn_mode` in one write
    // so an RTC alarm cannot fire between arming compare and entering HBN.
    hbn.ctl().modify(|w| {
        if rtc_ticks.is_some() {
            w.set_rtc_dly_option(true);
            w.set_rtc_ctl(1);
            w.set_rtc_en(true);
        }
        w.set_pwrdn_hbn_core(pwrdn_core);
        w.set_pwrdn_hbn_rtc(pwrdn_rtc);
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

/// Brown-out detector (BOD) voltage threshold (`HBN_BOR_CFG.bod_vth`).
pub use crate::pac::hbn::vals::BodThreshold;

/// Brown-out detector (BOD) action when supply falls below [`BodThreshold`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodMode {
    /// POR-independent: assert status/interrupt only (does not reset the chip).
    InterruptOnly,
    /// POR-relevant: trigger hardware brown-out reset when supply drops below threshold.
    Reset,
}

/// Enable and configure the AON/HBN Brown-Out Detector (BOD).
pub fn configure_bod(threshold: BodThreshold, mode: BodMode) {
    pac::HBN.bor_cfg().modify(|w| {
        w.set_bod_vth(threshold);
        w.set_bod_sel(mode == BodMode::Reset);
        w.set_pu_bod(true);
    });
}

/// Power down the AON/HBN Brown-Out Detector comparator.
pub fn disable_bod() {
    pac::HBN.bor_cfg().modify(|w| {
        w.set_pu_bod(false);
        w.set_bod_sel(false);
    });
}

/// Read the live AON/HBN Brown-Out Detector comparator output (`true` = supply below threshold).
#[inline]
pub fn bod_triggered() -> bool {
    pac::HBN.bor_cfg().read().r_bod_out()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wakeup_events_and_sources_decode_bits() {
        let src = ExternalWakeup::HBN_OUT0.union(ExternalWakeup::GLB_GPIO);
        assert_eq!(src.bits(), 0x0006);

        let ev = WakeupEvents(0x0005);
        assert!(ev.pds_timer());
        assert!(!ev.hbn_out0());
        assert!(ev.glb_gpio());
        assert!(!ev.pds_gpio());

        assert!(PdsTicks::new(32).is_none());
        assert!(PdsTicks::new(33).is_some());
        assert!(PdsTicks::from_ms(1).is_none());
        assert!(PdsTicks::from_ms(2).is_some());
        assert!(HbnTicks::new(0).is_none());
        assert!(HbnTicks::new(HbnTicks::MAX).is_some());
        assert!(HbnTicks::new(HbnTicks::MAX + 1).is_none());
    }
}
