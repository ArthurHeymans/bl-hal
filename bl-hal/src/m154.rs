//! IEEE 802.15.4 2.4 GHz radio driver (M154 MAC + BZ PHY + RF bring-up) for BL616/BL618.
//!
//! Pure-Rust implementation covering:
//! - 2.4 GHz RF front-end power-on, Wi-Fi PLL setup, on-chip VCO frequency/amplitude
//!   calibration (21 channels, 2402..2482 MHz for 40 MHz XTAL), and BZ TX power table.
//! - M154 MAC (`0x2C00_0000`) TX/RX packet SRAM, hardware CRC-16 FCS generation/checking,
//!   channel tuning (channels 11..=26), PAN/short-address/promiscuous filtering, RSSI/LQI,
//!   and interrupt-driven async (`M154_INT`, CLIC IRQ 64) or blocking operation.

use core::cell::UnsafeCell;
use core::future::poll_fn;
use core::marker::PhantomData;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use core::task::Poll;

use embassy_sync::waitqueue::AtomicWaker;

use crate::interrupt::typelevel::{Binding, Handler, Interrupt as _};
use crate::mode::{Async, Blocking, Mode};
use crate::pac;
use crate::peripherals::M154;
use crate::Peri;

/// Maximum IEEE 802.15.4 MPDU length excluding the 2-byte hardware FCS (127 - 2).
pub const MAX_MPDU_LEN: usize = 125;

/// Validated IEEE 802.15.4 2.4 GHz O-QPSK channel (`11..=26`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Channel(u8);

impl Channel {
    /// Create a channel from a channel number in `11..=26`.
    pub const fn new(ch: u8) -> Option<Self> {
        if ch >= 11 && ch <= 26 {
            Some(Self(ch))
        } else {
            None
        }
    }

    /// Channel number (`11..=26`).
    pub const fn number(self) -> u8 {
        self.0
    }

    /// Center frequency in MHz (`2405 + 5 * (ch - 11)`).
    pub const fn freq_mhz(self) -> u16 {
        2405 + 5 * (self.0 - 11) as u16
    }
}

/// Radio configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// IEEE 802.15.4 channel (`11..=26`).
    pub channel: Channel,
    /// 16-bit PAN ID for hardware address filtering.
    pub pan_id: u16,
    /// 16-bit short address for hardware address filtering.
    pub short_addr: u16,
    /// Receive all valid frames regardless of PAN ID / destination address.
    pub promiscuous: bool,
    /// Enable hardware CSMA-CA before transmitting.
    pub csma: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            channel: Channel(15),
            pan_id: 0xFFFF,
            short_addr: 0xFFFF,
            promiscuous: true,
            csma: true,
        }
    }
}

/// Radio errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Frame length must be in `3..=125` bytes (hardware appends 2-byte FCS).
    InvalidFrameLength,
    /// Radio MAC stayed busy past the wait limit before TX trigger.
    Busy,
    /// CSMA-CA channel assessment failed (channel busy).
    CsmaFailed,
    /// Transmission was aborted by coexistence/hardware.
    Aborted,
    /// Operation timed out waiting for hardware completion.
    Timeout,
    /// On-chip VCO frequency calibration failed to converge or timed out.
    CalibrationFailed,
    /// Frame requested an IEEE 802.15.4 ACK but none arrived in time.
    NoAck,
    /// Requested channel is outside `11..=26`.
    InvalidChannel,
}

/// Hardware Clear Channel Assessment (CCA) / Energy Detection measurement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CcaResult {
    /// Measured channel energy in dBm.
    pub rssi_dbm: i8,
    /// True if hardware CCA judged the channel busy.
    pub busy: bool,
}

/// Received IEEE 802.15.4 frame snapshot.
#[derive(Debug, Clone, Copy)]
pub struct RxFrame {
    /// PSDU length in bytes (including the 2-byte FCS).
    pub psdu_len: u8,
    /// Raw PSDU bytes (`data[..psdu_len]`; last 2 bytes are the received FCS).
    pub data: [u8; 127],
    /// Received signal strength in dBm.
    pub rssi_dbm: i8,
    /// Link quality indicator (`0..=255`).
    pub lqi: u8,
    /// True if hardware CRC-16 FCS passed.
    pub crc_ok: bool,
}

impl RxFrame {
    /// MPDU bytes excluding the trailing 2-byte FCS.
    pub fn mpdu(&self) -> &[u8] {
        let n = (self.psdu_len as usize).saturating_sub(2).min(MAX_MPDU_LEN);
        &self.data[..n]
    }

    /// Full PSDU bytes including the trailing 2-byte FCS.
    pub fn psdu(&self) -> &[u8] {
        let n = (self.psdu_len as usize).min(127);
        &self.data[..n]
    }
}

/// Summary of on-chip VCO calibration results (for diagnostics).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CalSummary {
    /// Calibrated VCO coarse frequency code at 2402 MHz (slot 0).
    pub vco_freq_lo: u8,
    /// Calibrated VCO coarse frequency code at 2482 MHz (slot 20).
    pub vco_freq_hi: u8,
    /// Calibrated VCO amplitude IDAC code at 2402 MHz (slot 0).
    pub vco_idac_lo: u8,
    /// Calibrated VCO amplitude IDAC code at 2482 MHz (slot 20).
    pub vco_idac_hi: u8,
}

// --- M154 interrupt status/enable bits (0x2C00_0020 / 0x2C00_0024 / 0x2C00_0030) ---
// Verified against liblmac154_bl616.a (LMAC154_ISR / lmac154_init / lmac154_setRxFiltering):
// - bit 19: RX filter-mismatch notification (not enabled by default)
// - bits 20..23: RX passed-filter frame-type interrupts (Beacon, Data, Ack, Command)
// - bit 24: RX raw / promiscuous
// - bits 26..27: TX CSMA-CA failed
// - bit 28: TX done
// - bit 29: hardware auto-TX ACK done
// - bit 31: TX aborted
const INT_RX_GROUP: u32 = 0x00F0_0000; // bits 20..23
const INT_RX_RAW: u32 = 1 << 24;
const INT_TX_CSMA_FAIL: u32 = 0x0C00_0000; // bits 26..27
const INT_TX_DONE: u32 = 1 << 28;
const INT_HW_AUTO_ACK_DONE: u32 = 1 << 29;
const INT_TX_ABORT: u32 = 1 << 31;

const INT_MASK_DEFAULT: u32 =
    INT_RX_GROUP | INT_TX_CSMA_FAIL | INT_TX_DONE | INT_HW_AUTO_ACK_DONE | INT_TX_ABORT;

const US_PER_SYMBOL: u32 = 16;

#[inline]
const fn ms_to_symbols(ms: u32) -> u32 {
    ms.saturating_mul(1000).div_ceil(US_PER_SYMBOL)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TxOutcome {
    Done,
    CsmaFailed,
    Aborted,
}

#[inline]
fn decode_tx_status(status: u32) -> Option<TxOutcome> {
    if (status & INT_TX_CSMA_FAIL) != 0 {
        Some(TxOutcome::CsmaFailed)
    } else if (status & INT_TX_ABORT) != 0 {
        Some(TxOutcome::Aborted)
    } else if (status & INT_TX_DONE) != 0 {
        Some(TxOutcome::Done)
    } else {
        None
    }
}

struct SyncCell<T>(UnsafeCell<T>);
unsafe impl<T> Sync for SyncCell<T> {}

const RX_RING_CAP: usize = 4;

const EMPTY_FRAME: RxFrame = RxFrame {
    psdu_len: 0,
    data: [0u8; 127],
    rssi_dbm: 0,
    lqi: 0,
    crc_ok: false,
};

struct RxRing {
    buf: [RxFrame; RX_RING_CAP],
    head: usize,
    tail: usize,
    len: usize,
    dropped: u32,
}

impl RxRing {
    const fn new() -> Self {
        Self {
            buf: [EMPTY_FRAME; RX_RING_CAP],
            head: 0,
            tail: 0,
            len: 0,
            dropped: 0,
        }
    }

    fn clear(&mut self) {
        self.head = 0;
        self.tail = 0;
        self.len = 0;
    }

    fn push(&mut self, frame: RxFrame) {
        if self.len < RX_RING_CAP {
            self.buf[self.tail] = frame;
            self.tail = (self.tail + 1) % RX_RING_CAP;
            self.len += 1;
        } else {
            self.dropped = self.dropped.saturating_add(1);
        }
    }

    fn pop(&mut self) -> Option<RxFrame> {
        if self.len == 0 {
            return None;
        }
        let frame = self.buf[self.head];
        self.head = (self.head + 1) % RX_RING_CAP;
        self.len -= 1;
        Some(frame)
    }
}

static RX_WAKER: AtomicWaker = AtomicWaker::new();
static TX_WAKER: AtomicWaker = AtomicWaker::new();
static RX_ACTIVE: AtomicBool = AtomicBool::new(false);
static RX_RING: SyncCell<RxRing> = SyncCell(UnsafeCell::new(RxRing::new()));
/// 0 = pending, 1 = tx done, 2 = csma fail, 3 = aborted.
static TX_RESULT: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "openthread")]
static ACK_WAKER: AtomicWaker = AtomicWaker::new();
/// Bit 8 = armed, bits 7..0 = expected sequence number.
#[cfg(feature = "openthread")]
static ACK_WAIT_SEQ: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "openthread")]
static ACK_READY: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "openthread")]
static ACK_FRAME: SyncCell<RxFrame> = SyncCell(UnsafeCell::new(EMPTY_FRAME));

/// Interrupt handler for `M154_INT` (CLIC IRQ 64).
pub struct InterruptHandler {
    _private: (),
}

impl Handler<crate::interrupt::typelevel::M154_INT> for InterruptHandler {
    unsafe fn on_interrupt() {
        let regs = pac::M154;
        let status = regs.int_status().read();
        regs.int_clr().write_value(status);

        if (status & (INT_RX_GROUP | INT_RX_RAW)) != 0 && RX_ACTIVE.load(Ordering::Acquire) {
            if let Some(frame) = read_rx_sram() {
                #[cfg(feature = "openthread")]
                let captured_ack = {
                    let wait = ACK_WAIT_SEQ.load(Ordering::Acquire);
                    let bytes = frame.psdu();
                    if (wait & 0x100) != 0
                        && frame.crc_ok
                        && bytes.len() >= 5
                        && (bytes[0] & 0x07) == 2
                        && bytes[2] == (wait & 0xFF) as u8
                    {
                        ACK_WAIT_SEQ.store(0, Ordering::Release);
                        unsafe {
                            *ACK_FRAME.0.get() = frame;
                        }
                        ACK_READY.store(true, Ordering::Release);
                        ACK_WAKER.wake();
                        true
                    } else {
                        false
                    }
                };
                #[cfg(not(feature = "openthread"))]
                let captured_ack = false;

                if !captured_ack {
                    unsafe {
                        (*RX_RING.0.get()).push(frame);
                    }
                    RX_WAKER.wake();
                }
            }
            // Immediately re-arm RX so back-to-back frames are captured while the task drains RX_RING.
            regs.rx_cfg().modify(|v| *v |= 1 << 12);
        }

        if let Some(outcome) = decode_tx_status(status) {
            let code = match outcome {
                TxOutcome::Done => 1,
                TxOutcome::CsmaFailed => 2,
                TxOutcome::Aborted => 3,
            };
            TX_RESULT.store(code, Ordering::Release);
            TX_WAKER.wake();
        }
    }
}

/// IEEE 802.15.4 2.4 GHz radio driver.
///
/// Requires a 40 MHz main crystal (`XCLK = 40 MHz`) for the built-in RF PLL and VCO LUT tables.
pub struct Radio<'d, M: Mode> {
    _peri: Peri<'d, M154>,
    channel: Channel,
    csma: bool,
    #[cfg(feature = "openthread")]
    in_rx: bool,
    cal: CalSummary,
    _mode: PhantomData<M>,
}

/// Active continuous receive session backed by a 4-frame ISR ring buffer.
///
/// While held, the receiver stays armed across frames so back-to-back packets are not missed.
/// Dropping the session disables the receiver.
pub struct RxSession<'a, 'd> {
    _radio: &'a mut Radio<'d, Async>,
}

impl RxSession<'_, '_> {
    /// Wait asynchronously for the next received IEEE 802.15.4 frame.
    pub async fn next(&mut self) -> RxFrame {
        poll_fn(|cx| {
            RX_WAKER.register(cx.waker());
            let frame = critical_section::with(|_| unsafe { (*RX_RING.0.get()).pop() });
            match frame {
                Some(f) => Poll::Ready(f),
                None => Poll::Pending,
            }
        })
        .await
    }

    /// Number of frames dropped due to the 4-frame ISR ring buffer filling up.
    pub fn dropped(&self) -> u32 {
        critical_section::with(|_| unsafe { (*RX_RING.0.get()).dropped })
    }
}

impl Drop for RxSession<'_, '_> {
    fn drop(&mut self) {
        critical_section::with(|_| {
            RX_ACTIVE.store(false, Ordering::Release);
            pac::M154.mac_cfg1().modify(|v| *v &= !0x2);
            rx_off();
            pac::M154.int_clr().write_value(INT_RX_GROUP | INT_RX_RAW);
        });
    }
}

impl<'d> Radio<'d, Blocking> {
    /// Initialize the 2.4 GHz RF front-end, run VCO calibration, and configure M154 in blocking mode.
    pub fn new_blocking(peri: Peri<'d, M154>, config: Config) -> Result<Self, Error> {
        crate::rt::disable_irq(crate::interrupt::typelevel::M154_INT::IRQ);
        let cal = rf::init_40mhz(crate::efuse::read_package())?;
        m154_init_hw(config);
        Ok(Self {
            _peri: peri,
            channel: config.channel,
            csma: config.csma,
            #[cfg(feature = "openthread")]
            in_rx: false,
            cal,
            _mode: PhantomData,
        })
    }

    /// Transmit an IEEE 802.15.4 MPDU synchronously (hardware appends 2-byte CRC-16 FCS).
    ///
    /// Returns `Ok(())` once the frame has been transmitted on air (does not wait for peer ACK).
    pub fn blocking_send(&mut self, mpdu: &[u8]) -> Result<(), Error> {
        wait_tx_idle()?;
        prepare_tx(mpdu, self.csma)?;
        pac::M154.int_clr().write_value(0xFFFF_FFFF);
        pac::M154.tx_ctrl().modify(|v| *v |= 1);

        // Wait up to 50 ms (3,125 x 16 us symbols) for TX completion.
        let start = pac::M154.symbol_timer().read();
        let limit = ms_to_symbols(50);
        loop {
            let st = pac::M154.int_status().read();
            if let Some(outcome) = decode_tx_status(st) {
                pac::M154.int_clr().write_value(st);
                return match outcome {
                    TxOutcome::Done => Ok(()),
                    TxOutcome::CsmaFailed => Err(Error::CsmaFailed),
                    TxOutcome::Aborted => Err(Error::Aborted),
                };
            }
            if pac::M154.symbol_timer().read().wrapping_sub(start) > limit {
                return Err(Error::Timeout);
            }
        }
    }

    /// Receive a single IEEE 802.15.4 frame synchronously with a timeout in milliseconds.
    pub fn blocking_receive(&mut self, timeout_ms: u32) -> Result<RxFrame, Error> {
        pac::M154.int_clr().write_value(0xFFFF_FFFF);
        rx_on_if_idle();
        let start = pac::M154.symbol_timer().read();
        let timeout_syms = ms_to_symbols(timeout_ms);
        let res = loop {
            let st = pac::M154.int_status().read();
            if (st & (INT_RX_GROUP | INT_RX_RAW)) != 0 {
                pac::M154.int_clr().write_value(st);
                if let Some(frame) = read_rx_sram() {
                    break Ok(frame);
                }
                rx_on_if_idle();
            }
            if pac::M154.symbol_timer().read().wrapping_sub(start) > timeout_syms {
                break Err(Error::Timeout);
            }
        };
        rx_off();
        res
    }
}

impl<'d> Radio<'d, Async> {
    /// Initialize the 2.4 GHz RF front-end, run VCO calibration, and configure M154 in async IRQ mode.
    pub fn new(
        peri: Peri<'d, M154>,
        _irq: impl Binding<crate::interrupt::typelevel::M154_INT, InterruptHandler>,
        config: Config,
    ) -> Result<Self, Error> {
        let cal = rf::init_40mhz(crate::efuse::read_package())?;
        m154_init_hw(config);

        critical_section::with(|_| {
            RX_ACTIVE.store(false, Ordering::Relaxed);
            unsafe { (*RX_RING.0.get()).clear() };
            TX_RESULT.store(0, Ordering::Relaxed);
        });

        crate::rt::enable_irq(crate::interrupt::typelevel::M154_INT::IRQ);

        Ok(Self {
            _peri: peri,
            channel: config.channel,
            csma: config.csma,
            #[cfg(feature = "openthread")]
            in_rx: false,
            cal,
            _mode: PhantomData,
        })
    }

    /// Transmit an IEEE 802.15.4 MPDU asynchronously (hardware appends 2-byte CRC-16 FCS).
    ///
    /// Returns `Ok(())` once the frame has been transmitted on air (does not wait for peer ACK).
    /// Dropping the returned future waits for the in-flight transmission to finish so the next
    /// `send` never overwrites an active TX buffer.
    pub async fn send(&mut self, mpdu: &[u8]) -> Result<(), Error> {
        struct TxGuard;
        impl Drop for TxGuard {
            fn drop(&mut self) {
                let _ = wait_tx_idle();
                TX_RESULT.store(0, Ordering::Release);
            }
        }

        wait_tx_idle()?;
        prepare_tx(mpdu, self.csma)?;
        TX_RESULT.store(0, Ordering::Release);
        let _guard = TxGuard;
        pac::M154.tx_ctrl().modify(|v| *v |= 1);

        let res = poll_fn(|cx| {
            TX_WAKER.register(cx.waker());
            let r = TX_RESULT.load(Ordering::Acquire);
            if r != 0 {
                Poll::Ready(r)
            } else {
                Poll::Pending
            }
        })
        .await;

        match res {
            1 => Ok(()),
            2 => Err(Error::CsmaFailed),
            _ => Err(Error::Aborted),
        }
    }

    /// Start a continuous receive session backed by a 4-frame ISR ring buffer.
    pub fn rx_session(&mut self) -> RxSession<'_, 'd> {
        critical_section::with(|_| {
            unsafe { (*RX_RING.0.get()).clear() };
            pac::M154.int_clr().write_value(INT_RX_GROUP | INT_RX_RAW);
            RX_ACTIVE.store(true, Ordering::Release);
            pac::M154.mac_cfg1().modify(|v| *v |= 0x2);
            pac::M154.rx_cfg().modify(|v| *v |= 1 << 12);
        });
        RxSession { _radio: self }
    }

    /// Enable the receiver and wait asynchronously for the next valid IEEE 802.15.4 frame.
    ///
    /// Dropping the returned future cleanly disables the receiver. For back-to-back reception
    /// without inter-frame gaps, prefer [`Radio::rx_session`].
    pub async fn receive(&mut self) -> RxFrame {
        let mut session = self.rx_session();
        session.next().await
    }
}

impl<'d, M: Mode> Radio<'d, M> {
    /// On-chip VCO calibration summary captured during initialization.
    pub fn cal_summary(&self) -> CalSummary {
        self.cal
    }

    /// Currently configured IEEE 802.15.4 channel.
    pub fn channel(&self) -> Channel {
        self.channel
    }

    /// Tune the radio to an IEEE 802.15.4 channel (`11..=26`).
    pub fn set_channel(&mut self, channel: Channel) {
        self.channel = channel;
        pac::M154.ctrl().modify(|w| w.set_freq_mhz(channel.freq_mhz()));
    }

    /// Set the 16-bit PAN ID used by hardware frame filtering (mirrors slot 2 when `rx_filter` bit 12 is clear).
    pub fn set_pan_id(&mut self, pan_id: u16) {
        let m = pac::M154;
        m.pan_short().modify(|w| w.set_pan_id(pan_id));
        if (m.rx_filter().read() & (1 << 12)) == 0 {
            m.pan_short_2().modify(|w| w.set_pan_id(pan_id));
        }
    }

    /// Set the 16-bit short address used by hardware frame filtering (mirrors slot 2 when `rx_filter` bit 12 is clear).
    pub fn set_short_addr(&mut self, short_addr: u16) {
        let m = pac::M154;
        m.pan_short().modify(|w| w.set_short_addr(short_addr));
        if (m.rx_filter().read() & (1 << 12)) == 0 {
            m.pan_short_2().modify(|w| w.set_short_addr(short_addr));
        }
    }

    /// Set the 64-bit IEEE extended address used by hardware frame filtering.
    pub fn set_ext_addr(&mut self, ext_addr: u64) {
        let m = pac::M154;
        let lo = ext_addr as u32;
        let hi = (ext_addr >> 32) as u32;
        m.ext_addr_lo().write_value(lo);
        m.ext_addr_hi().write_value(hi);
        if (m.rx_filter().read() & (1 << 12)) == 0 {
            m.ext_addr2_lo().write_value(lo);
            m.ext_addr2_hi().write_value(hi);
        }
    }

    /// Enable or disable hardware automatic ACK transmission for matching frames with `ack_req`.
    ///
    /// Sets `tx_ctrl` bits 5 and 6 (`0x60`, matching `lmac154_setFramePendingSourceMatch(false)`)
    /// so data polls from sleepy children receive `FP = 1` when source matching is disabled.
    pub fn set_auto_ack(&mut self, enable: bool) {
        pac::M154.tx_ctrl().modify(|v| {
            if enable {
                *v |= 0x70;
            } else {
                *v &= !0x10;
            }
        });
    }

    /// Enable or disable promiscuous receive mode.
    pub fn set_promiscuous(&mut self, enable: bool) {
        set_promiscuous_hw(enable);
    }

    /// Run a hardware Clear Channel Assessment / Energy Detection sample on the current channel.
    pub fn cca(&mut self) -> Result<CcaResult, Error> {
        rx_off();
        rf::mmio_rmw(0x2000_2834, !0x2, 0x2);
        rf::mmio_rmw(0x2000_2834, !0x2, 0);
        rf::mmio_rmw(0x2000_282C, !0x0800_0000, 0x0800_0000);
        let mut done = false;
        for _ in 0..100_000u32 {
            if (rf::mmio_read(0x2000_2834) & 0x4) != 0 {
                done = true;
                break;
            }
        }
        let status = rf::mmio_read(0x2000_2834);
        rf::mmio_rmw(0x2000_282C, !0x0800_0000, 0);
        if !done {
            return Err(Error::Timeout);
        }
        let raw = ((status >> 8) & 0x7F) as i32;
        let busy = ((status >> 7) & 1) != 0;
        Ok(CcaResult {
            rssi_dbm: (5 - raw).clamp(-128, 127) as i8,
            busy,
        })
    }
}

impl<'d, M: Mode> Drop for Radio<'d, M> {
    fn drop(&mut self) {
        critical_section::with(|_| {
            RX_ACTIVE.store(false, Ordering::Release);
            rx_off();
            pac::M154.int_en().write_value(0);
            pac::M154.int_clr().write_value(0xFFFF_FFFF);
            crate::rt::disable_irq(crate::interrupt::typelevel::M154_INT::IRQ);
        });
    }
}

fn m154_init_hw(config: Config) {
    // BZ PHY / Coex setup (from lmac154_init & lmac154_enableCoex)
    rf::mmio_write(0x2492_0004, 0x5000_0013);
    rf::mmio_write(0x2492_0028, 0x0000_0002);

    // Pulse GLB_AHB_MCU_SW_M154 (swrst_cfg0 bit 9)
    pac::GLB.swrst_cfg0().modify(|w| w.set_m154(false));
    core::hint::spin_loop();
    pac::GLB.swrst_cfg0().modify(|w| w.set_m154(true));
    core::hint::spin_loop();
    pac::GLB.swrst_cfg0().modify(|w| w.set_m154(false));

    let m = pac::M154;
    m.ctrl().modify(|w| {
        w.set_rst(false);
        w.set_en(true);
    });
    m.mac_cfg0()
        .modify(|v| *v = (*v & 0x00FF_FFFF) | 0xC001_0000);
    m.rx_ctrl().modify(|v| *v &= !0x0100);
    m.mac_cfg1().modify(|v| *v |= 1);
    m.rx_cfg().modify(|v| *v &= !0x20);
    m.tx_ctrl().modify(|v| *v = (*v & 0xFFFF_00FF) | 0x0000_4000);
    m.rx_filter().modify(|v| *v |= 0x0100);

    // Enable BZ/RF hardware arbiter (from lmac154_init & lmac154_enableCoex).
    m.coex_cfg()
        .modify(|v| *v = (*v & 0x3FFF_0000) | 0x0001_CB31);
    rf::mmio_rmw(0x2000_1220, 0xF3FF_FFFF, 0x0000_0000);
    rf::mmio_write(0x2492_0004, 0x5000_0013);
    rf::mmio_write(0x2492_0028, 0x0000_0002);

    // Interrupt enables
    m.int_en().write_value(0);
    m.int_en2().write_value(0);
    m.int_clr().write_value(0xFFFF_FFFF);
    let mut mask = INT_MASK_DEFAULT;
    if (m.rx_filter().read() & (1 << 16)) != 0 {
        mask |= INT_RX_RAW;
    }
    m.int_en().write_value(mask);

    // Apply user config (M154 hardware tunes the RF LO automatically from ctrl.freq_mhz).
    m.ctrl().modify(|w| w.set_freq_mhz(config.channel.freq_mhz()));
    m.pan_short().modify(|w| {
        w.set_pan_id(config.pan_id);
        w.set_short_addr(config.short_addr);
    });
    set_promiscuous_hw(config.promiscuous);
}

fn set_promiscuous_hw(enable: bool) {
    let m = pac::M154;
    let bits = if enable { 0x0600_0000 } else { 0x8F00_0000 };
    m.rx_cfg().modify(|v| *v = (*v & 0x00FF_FFFF) | bits);
    if enable {
        m.rx_filter().modify(|v| *v |= 1 << 16);
        m.int_en().modify(|v| *v |= INT_RX_RAW);
    } else {
        m.rx_filter().modify(|v| *v &= !(1 << 16));
        m.int_en().modify(|v| *v &= !INT_RX_RAW);
    }
}

fn rx_on_if_idle() {
    let m = pac::M154;
    let promisc = (m.rx_filter().read() & (1 << 16)) != 0;
    let rxcfg = m.rx_cfg().read();
    let already_on = if promisc {
        (rxcfg & (1 << 19)) != 0 && (rxcfg & (1 << 18)) != 0
    } else {
        (rxcfg & (1 << 20)) != 0
            && (rxcfg & (1 << 19)) != 0
            && (rxcfg & (1 << 18)) != 0
            && (m.mac_cfg0().read() & 0x7FF) != 1
    };
    if !already_on {
        m.rx_cfg().modify(|v| *v |= 1 << 12);
    }
}

fn rx_off() {
    pac::M154.rx_cfg().modify(|v| *v |= 1 << 8);
}

fn prepare_tx(mpdu: &[u8], csma: bool) -> Result<(), Error> {
    if mpdu.len() < 3 || mpdu.len() > MAX_MPDU_LEN {
        return Err(Error::InvalidFrameLength);
    }

    let m = pac::M154;
    m.tx_csma().modify(|v| {
        if csma {
            *v |= 1;
        } else {
            *v &= !1;
        }
    });

    // Write MPDU bytes 0..124 into TX SRAM at 0x2C00_0200..0x2C00_0278 (31 words).
    // Byte 124 (the 125th MPDU byte) shares byte 0 of tx_meta (0x2C00_027C).
    let buf_bytes = mpdu.len().min(124);
    let mut i = 0;
    let mut word_idx = 0;
    while i < buf_bytes {
        let b0 = mpdu[i] as u32;
        let b1 = mpdu.get(i + 1).copied().unwrap_or(0) as u32;
        let b2 = mpdu.get(i + 2).copied().unwrap_or(0) as u32;
        let b3 = mpdu.get(i + 3).copied().unwrap_or(0) as u32;
        m.tx_buf(word_idx)
            .write_value(b0 | (b1 << 8) | (b2 << 16) | (b3 << 24));
        i += 4;
        word_idx += 1;
    }

    // Set PSDU length = mpdu.len() + 2 in bits [31:24], and byte 124 in bits [7:0] if present.
    let psdu_len = (mpdu.len() + 2) as u32;
    let last_byte = mpdu.get(124).copied().unwrap_or(0) as u32;
    m.tx_meta().modify(|v| {
        *v = (*v & 0x00FF_FF00) | (psdu_len << 24) | last_byte;
    });
    Ok(())
}

fn wait_tx_idle() -> Result<(), Error> {
    let m = pac::M154;
    let start = m.symbol_timer().read();
    loop {
        let tx_busy = (m.tx_ctrl().read() & 0x4) != 0;
        let ack_busy = (m.tx_state().read() & (1 << 11)) != 0;
        let mac_idle = (m.mac_cfg0().read() & 0x7FF) == 1;
        let rx_doing = (m.rx_ctrl().read() & (1 << 16)) != 0;
        let rx_active = (m.rx_cfg().read() & (1 << 18)) != 0;
        if !tx_busy && !ack_busy && mac_idle && !rx_doing && !rx_active {
            return Ok(());
        }
        // 31,250 symbols = 500 ms (matching lmac154_triggerTx)
        if m.symbol_timer().read().wrapping_sub(start) > 31_250 {
            return Err(Error::Busy);
        }
    }
}

fn read_rx_sram() -> Option<RxFrame> {
    let m = pac::M154;
    let meta = m.rx_meta().read();
    let psdu_len = (meta >> 24) as u8;
    if !(5..=127).contains(&psdu_len) {
        return None;
    }

    let mut data = [0u8; 127];
    let payload_len = (psdu_len - 2) as usize;
    let buf_bytes = payload_len.min(124);
    let mut i = 0;
    let mut word_idx = 0;
    while i < buf_bytes {
        let w = m.rx_buf(word_idx).read();
        let bytes = w.to_le_bytes();
        let take = (buf_bytes - i).min(4);
        data[i..i + take].copy_from_slice(&bytes[..take]);
        i += 4;
        word_idx += 1;
    }
    if payload_len == 125 {
        // Byte 124 (the 125th MPDU byte) shares byte 0 of rx_meta (0x2C00_047C).
        data[124] = (meta & 0xFF) as u8;
    }
    data[payload_len] = ((meta >> 8) & 0xFF) as u8;
    data[payload_len + 1] = ((meta >> 16) & 0xFF) as u8;

    // RSSI/LQI from BZ PHY register 0x2000_2860 (from lmac154_getRSSI / lmac154_getLQI)
    let raw_rssi = ((rf::mmio_read(0x2000_2860) >> 8) & 0xFF) as i32;
    let rssi_dbm = (5 - raw_rssi).clamp(-128, 127) as i8;
    let lqi = if raw_rssi <= 49 {
        255u8
    } else {
        (505 - 5 * raw_rssi).clamp(0, 255) as u8
    };
    let crc_ok = (m.rx_status().read() & 1) == 0;

    Some(RxFrame {
        psdu_len,
        data,
        rssi_dbm,
        lqi,
        crc_ok,
    })
}

/// Pure-Rust BL616/BL618 2.4 GHz RF front-end & BZ PHY initialization (40 MHz XTAL).
pub(crate) mod rf {
    use super::CalSummary;

    const RF_BASE: usize = 0x2000_1000;
    const AON_MISC: usize = 0x2000_F808;

    // 40 MHz XTAL LO frequency calibration parameters (from rf_pri.o index 4).
    const FCAL_DIV_40M: u32 = 0x855;
    const FCAL_CNT_LO: u16 = 42656;
    const FCAL_CNT_HI: u16 = 42720;
    const FCAL_CNT_MAX: u16 = 44256;

    const CHANNEL_CNT_40M: [u16; 21] = [
        42731, 42802, 42873, 42944, 43016, 43087, 43158, 43229, 43300, 43371, 43442, 43513,
        43584, 43655, 43727, 43798, 43869, 43940, 44011, 44082, 44153,
    ];

    const CHANNEL_DIV_40M: [u32; 21] = [
        0x1408_8889, 0x1411_1111, 0x1419_999A, 0x1422_2222, 0x142A_AAAB, 0x1433_3333, 0x143B_BBBC,
        0x1444_4444, 0x144C_CCCD, 0x1455_5555, 0x145D_DDDE, 0x1466_6666, 0x146E_EEEF, 0x1477_7777,
        0x1480_0000, 0x1488_8889, 0x1491_1111, 0x1499_999A, 0x14A2_2222, 0x14AA_AAAB, 0x14B3_3333,
    ];

    // Fixed RF register setup (rf_pri_fixed_val_regs, lpfw_enable=0, qfn40m=1).
    const FIXED_VAL_REGS: &[(usize, u32, u32)] = &[
        (0x2000_121C, 0xEFFF_EFFF, 0x0000_0000),
        (0x2000_1094, 0xCFFE_FFFF, 0x3001_0000),
        (0x2000_1220, 0xFFFF_F9FF, 0x0000_0600),
        (0x2000_1608, 0xDFFF_FFFF, 0x0000_0000),
        (0x2000_163C, 0x0000_0000, 0x0000_0000),
        (0x2000_1090, 0xFFFF_FFF8, 0x0000_0004),
        (0x2000_1618, 0x3FFF_FFFF, 0x0000_0000),
        (0x2000_1504, 0xFFEF_FFFF, 0x0010_0000),
        (0x2000_F884, 0xCFFF_DFFF, 0x2000_0000),
        (0x2000_F814, 0xFFFF_F0FF, 0x0000_0300),
        (0x2000_0884, 0xFFFF_7FFF, 0x0000_0000),
        (0x2000_1220, 0xFFFF_FFEF, 0x0000_0000),
        (0x2000_1078, 0xCFFF_FFFF, 0x0000_0000),
        (0x2000_0814, 0xFCCF_FFFF, 0x0010_0000),
        (0x2000_F814, 0xFFFF_FFE0, 0x0000_0015),
        (0x2000_10A4, 0xDFFF_FFFF, 0x0000_0000),
        (0x2000_1030, 0xFFFF_EFFC, 0x0000_1003),
        (0x2000_F884, 0xFFFF_FFFB, 0x0000_0004),
        (0x2000_10CC, 0xFFDF_FFFF, 0x0020_0000),
        (0x2000_10A4, 0xFFFF_FFF8, 0x0000_0005),
        (0x2000_10A4, 0xFFFF_F0FF, 0x0000_0A00),
        (0x2000_10B8, 0xFFFF_FFEF, 0x0000_0010),
        (0x2000_1138, 0xFFFF_FFFC, 0x0000_0003),
        (0x2000_10B0, 0xFFFF_FFFE, 0x0000_0000),
        (0x2000_10B4, 0xFFFC_07FF, 0x0000_C000),
        (0x2000_101C, 0xFFFF_FF7F, 0x0000_0000),
        (0x2000_102C, 0xFFFF_FFBF, 0x0000_0040),
        (0x2000_1004, 0xFFFF_FFF3, 0x0000_0004),
        (0x2000_110C, 0xFFFF_FF00, 0x0000_0066),
        (0x2000_107C, 0xFFFF_FF8F, 0x0000_0030),
        (0x2000_1088, 0xFFFF_8FFF, 0x0000_4000),
        (0x2000_10B0, 0xFFFF_FFFB, 0x0000_0000),
        (0x2000_1070, 0xFFFF_F88F, 0x0000_0270),
        (0x2000_10B0, 0xFFFF_FF3F, 0x0000_0000),
        (0x2000_1138, 0xFCC8_8CC3, 0x0222_222C),
        (0x2000_11B0, 0x0000_0000, 0x0FFF_FFFF),
        (0x2000_0848, 0xF7FF_FFFF, 0x0800_0000),
        (0x2000_1068, 0x0C00_C088, 0xE17E_0244),
        (0x2000_10D4, 0xFF00_E00E, 0x00F0_13C1),
        (0x2000_17BC, 0xFFC0_0000, 0x0017_7124),
        (0x2000_17C0, 0xFFC0_0000, 0x0019_E0A4),
        (0x2000_17C4, 0xFFC0_0000, 0x0019_E0A4),
        (0x2000_17C8, 0xFFC0_0000, 0x0017_C0E4),
        (0x2000_17CC, 0xFFC0_0000, 0x0017_C0E4),
        (0x2000_17D0, 0xFFC0_0000, 0x0017_C0E4),
        (0x2000_17D4, 0xFFC0_0000, 0x0019_1064),
        (0x2000_17D8, 0xFFC0_0000, 0x0017_7064),
    ];

    // Registers saved/restored around LO calibration (rf_pri_save_state_before_cal).
    const CAL_SAVE_OFFSETS: &[usize] = &[
        0x004, 0x02C, 0x01C, 0x030, 0x0B8, 0x0C0, 0x0C4, 0x088, 0x090, 0x600, 0x60C, 0x618,
        0x61C, 0x048, 0x20C, 0x214, 0x218, 0x23C, 0x240, 0x244, 0x0F0, 0x064, 0x058, 0x220,
        0x074, 0x0A4,
    ];

    struct BzPwrSlot {
        r0: u32,
        boost: u32,
        pa: u32,
        tmx: u32,
        tbb: u32,
        bias: u32,
        dig: i32,
        pwr_dbm: u32,
    }

    // Default BZ TX power rows [1, 2, 3, 6] from bz_tx_pwr_table (20, 15, 10, 5 dBm).
    const BZ_PWR_SLOTS: &[BzPwrSlot] = &[
        BzPwrSlot { r0: 0, boost: 1, pa: 7, tmx: 15, tbb: 5, bias: 0, dig: 2, pwr_dbm: 20 },
        BzPwrSlot { r0: 0, boost: 1, pa: 7, tmx: 9, tbb: 5, bias: 0, dig: -2, pwr_dbm: 15 },
        BzPwrSlot { r0: 0, boost: 1, pa: 5, tmx: 7, tbb: 5, bias: 0, dig: -4, pwr_dbm: 10 },
        BzPwrSlot { r0: 0, boost: 1, pa: 7, tmx: 10, tbb: 5, bias: 1, dig: 0, pwr_dbm: 5 },
    ];

    #[inline(always)]
    pub(crate) fn mmio_read(addr: usize) -> u32 {
        unsafe { core::ptr::with_exposed_provenance::<u32>(addr).read_volatile() }
    }

    #[inline(always)]
    pub(crate) fn mmio_write(addr: usize, val: u32) {
        unsafe { core::ptr::with_exposed_provenance_mut::<u32>(addr).write_volatile(val) }
    }

    #[inline(always)]
    pub(crate) fn mmio_rmw(addr: usize, preserve: u32, set: u32) {
        let v = mmio_read(addr);
        mmio_write(addr, (v & preserve) | set);
    }

    pub(crate) fn delay_us(us: u32) {
        // E907 MTIME (0xE000_BFF8) ticks at 1 MHz (1 us per tick).
        let lo = core::ptr::without_provenance::<u32>(0xE000_BFF8);
        let start = unsafe { lo.read_volatile() };
        while unsafe { lo.read_volatile() }.wrapping_sub(start) < us {
            core::hint::spin_loop();
        }
    }

    fn save_cal_state() -> [u32; 26] {
        let mut saved = [0u32; 26];
        for (slot, &off) in saved.iter_mut().zip(CAL_SAVE_OFFSETS.iter()) {
            *slot = mmio_read(RF_BASE + off);
        }
        saved
    }

    fn restore_cal_state(saved: &[u32; 26]) {
        for (&val, &off) in saved.iter().zip(CAL_SAVE_OFFSETS.iter()) {
            mmio_write(RF_BASE + off, val);
        }
    }

    fn measure_vco_cnt(cw: u8) -> Result<u16, super::Error> {
        mmio_rmw(RF_BASE + 0x0A0, !0xFF, cw as u32);
        delay_us(100);
        mmio_rmw(RF_BASE + 0x0AC, !0x10, 0x10);
        let mut done = false;
        for _ in 0..100_000u32 {
            if (mmio_read(RF_BASE + 0x0AC) & 0x0010_0000) != 0 {
                done = true;
                break;
            }
        }
        let cnt = (mmio_read(RF_BASE + 0x0A8) >> 16) as u16;
        mmio_rmw(RF_BASE + 0x0AC, !0x10, 0);
        if done {
            Ok(cnt)
        } else {
            Err(super::Error::CalibrationFailed)
        }
    }

    fn lo_fcal() -> Result<[u8; 21], super::Error> {
        mmio_rmw(RF_BASE + 0x014, !0x30, 0x10);
        let saved = save_cal_state();

        let res = (|| -> Result<[u8; 21], super::Error> {
            mmio_rmw(RF_BASE + 0x004, !0x2, 0);
            mmio_write(RF_BASE + 0x02C, 0);
            mmio_rmw(RF_BASE + 0x030, !0x2, 0x2);
            mmio_rmw(RF_BASE + 0x030, 0x0CF0_90FF, 0x0CF0_0000);
            mmio_rmw(RF_BASE + 0x0A0, !0xFF, 0x80);
            mmio_rmw(RF_BASE + 0x0B8, 0xFFFF_CFFF, 0);
            mmio_rmw(RF_BASE + 0x0B8, !0x10, 0);
            mmio_rmw(RF_BASE + 0x0A8, 0xFFFF_0000, FCAL_DIV_40M);
            mmio_write(RF_BASE + 0x0C4, 0x0100_0000);

            // Pulse LO/VCO reset before sweep
            mmio_rmw(RF_BASE + 0x0C0, !0x1000, 0x1000);
            mmio_rmw(RF_BASE + 0x0C0, 0xFFFE_FFFF, 0);
            mmio_rmw(RF_BASE + 0x0B8, !0x1_0000, 0x1_0000);
            delay_us(10);
            mmio_rmw(RF_BASE + 0x0C0, !0x1_0000, 0x1_0000);
            mmio_rmw(RF_BASE + 0x0B8, 0xFFFE_FFFF, 0);
            delay_us(50);
            mmio_rmw(RF_BASE + 0x01C, !0x8, 0x8);
            delay_us(200);

            // 7-bit binary search for the starting VCO code near 2402 MHz.
            let mut cw: u16 = 0x80;
            for bit in (0..=6).rev() {
                let cnt = measure_vco_cnt(cw as u8)?;
                if cnt < FCAL_CNT_LO {
                    cw = cw.saturating_sub(1 << bit);
                } else if cnt > FCAL_CNT_HI {
                    cw = (cw + (1 << bit)).min(255);
                } else {
                    break;
                }
            }

            // Sweep downward from cw+1 recording up to 40 frequency counts.
            let start_cw = (cw + 1).min(255);
            let mut cnts = [0u16; 40];
            let mut count_len = 0usize;
            for (step, slot) in cnts.iter_mut().enumerate() {
                let c = start_cw.saturating_sub(step as u16) as u8;
                let cnt = measure_vco_cnt(c)?;
                *slot = cnt;
                count_len = step + 1;
                if cnt > FCAL_CNT_MAX || c == 0 {
                    break;
                }
            }

            // Match each of the 21 target channels to the closest measured cw.
            let mut freq_cw = [0x80u8; 21];
            for (ch, &target) in CHANNEL_CNT_40M.iter().enumerate() {
                let mut best_step = 0usize;
                let mut best_diff = u16::MAX;
                for (step, &measured) in cnts[..count_len].iter().enumerate() {
                    let diff = measured.abs_diff(target);
                    if diff < best_diff {
                        best_diff = diff;
                        best_step = step;
                    }
                }
                freq_cw[ch] = start_cw.saturating_sub(best_step as u16).min(255) as u8;
            }
            Ok(freq_cw)
        })();

        restore_cal_state(&saved);
        mmio_rmw(RF_BASE + 0x014, !0x30, 0x30);
        res
    }

    fn lo_acal(freq_cw: &[u8; 21]) -> [u8; 21] {
        mmio_rmw(RF_BASE + 0x014, !0xC0, 0x40);
        let saved = save_cal_state();

        mmio_rmw(RF_BASE + 0x004, !0x2, 0);
        mmio_write(RF_BASE + 0x02C, 0);
        mmio_rmw(RF_BASE + 0x030, !0x2, 0x2);
        mmio_rmw(RF_BASE + 0x030, 0x0CF0_90FF, 0x0CF0_0000);
        mmio_rmw(RF_BASE + 0x01C, !0x10, 0x10);

        let mut idac_cw = [0x20u8; 21];
        for ch in 0..21 {
            mmio_rmw(RF_BASE + 0x0A0, 0xFFC0_FFFF, 0x0010_0000);
            mmio_rmw(RF_BASE + 0x0A0, !0xFF, freq_cw[ch] as u32);
            mmio_write(RF_BASE + 0x0C4, CHANNEL_DIV_40M[ch]);
            delay_us(1);

            let mut idac: u32 = 0x20;
            for bit in (0..=4).rev() {
                mmio_rmw(RF_BASE + 0x0A0, 0xFFC0_FFFF, (idac & 0x3F) << 16);
                delay_us(1);
                if (mmio_read(RF_BASE + 0x0A4) & 0x1000) != 0 {
                    idac = idac.saturating_sub(1 << bit);
                } else {
                    idac = (idac + (1 << bit)).min(63);
                }
            }
            mmio_rmw(RF_BASE + 0x0A0, 0xFFC0_FFFF, (idac & 0x3F) << 16);
            delay_us(1);
            if (mmio_read(RF_BASE + 0x0A4) & 0x1000) == 0 && idac < 63 {
                idac += 1;
            }
            idac_cw[ch] = idac as u8;
        }

        restore_cal_state(&saved);
        mmio_rmw(RF_BASE + 0x014, !0xC0, 0xC0);
        idac_cw
    }

    fn write_bz_pwr_table() {
        // 0x2000_1700[31:26]: 802.15.4 TX target power in dBm (from rf_pri_set_154_tx_power).
        mmio_rmw(RF_BASE + 0x700, 0x03FF_FFFF, 15 << 26);

        // 0x2000_1788: 4 x 6-bit target dBm powers
        let pwr_word = (BZ_PWR_SLOTS[0].pwr_dbm & 0x3F)
            | ((BZ_PWR_SLOTS[1].pwr_dbm & 0x3F) << 6)
            | ((BZ_PWR_SLOTS[2].pwr_dbm & 0x3F) << 12)
            | ((BZ_PWR_SLOTS[3].pwr_dbm & 0x3F) << 18);
        mmio_rmw(RF_BASE + 0x788, 0xFF00_0000, pwr_word);

        for (slot, s) in BZ_PWR_SLOTS.iter().enumerate() {
            let base = RF_BASE + 0x78C + slot * 8;
            let w0 = (((s.dig as u32) & 0x7F) << 11)
                | ((s.pa & 0x7) << 18)
                | ((s.tmx & 0x1F) << 21)
                | ((s.r0 & 0x3) << 26)
                | ((s.boost & 0x3) << 28);
            mmio_rmw(base, 0xC000_07FF, w0);

            let w1 = ((s.tbb & 0x7) << 24) | ((s.bias & 0x1) << 27);
            mmio_rmw(base + 4, 0xF0FF_FFFF, w1);
        }
    }

    /// Tune the RF LO & transition the RF FSM to LO-ready (`rfc_config_channel`, used by Wi-Fi PHY).
    pub(crate) fn config_channel(freq_mhz: u16) {
        mmio_rmw(RF_BASE + 0x228, !0x8, 0x8);
        mmio_rmw(RF_BASE + 0x02C, !0x40, 0x40);
        mmio_rmw(RF_BASE + 0x02C, !0x200, 0x200);
        mmio_rmw(RF_BASE + 0x02C, !0x1, 0x1);
        mmio_rmw(RF_BASE + 0x264, 0xFFFF_F000, freq_mhz as u32 & 0xFFF);
        mmio_rmw(RF_BASE + 0x268, 0xFFFD_FFFF, 0x0002_0000);
        mmio_rmw(RF_BASE + 0x268, 0xFFFD_FFFF, 0);
        mmio_rmw(RF_BASE + 0x004, !0x2, 0x2);
        delay_us(1);
        mmio_rmw(RF_BASE + 0x26C, !0x7, 0x1);
        delay_us(1);
        mmio_rmw(RF_BASE + 0x26C, !0x8, 0x8);
        delay_us(1);
        mmio_rmw(RF_BASE + 0x26C, !0x7, 0x2);
        delay_us(100);
        mmio_rmw(RF_BASE + 0x26C, !0x8, 0);
        delay_us(1);
        mmio_rmw(RF_BASE + 0x228, !0x8, 0);
    }

    pub(crate) fn init_40mhz(pkg: crate::efuse::Package) -> Result<CalSummary, super::Error> {
        // 1. Power on RF wireless block (AON_SW_WB_EN_AON) and AON RF bias (rf_pri_efuse_init).
        mmio_rmw(AON_MISC, !0x2, 0x2);
        mmio_rmw(0x2000_F824, 0x9FFF_FFFF, 0x4000_0000);
        mmio_rmw(0x2000_F824, 0xFFFF_FFF0, 0x0000_0004);
        mmio_rmw(RF_BASE + 0x220, 0xF3FF_FFFF, 0x0800_0000);

        // 2. Apply fixed RF analog bias/control registers, then select QFN40M vs non-QFN40M arm.
        for &(addr, preserve, set) in FIXED_VAL_REGS {
            mmio_rmw(addr, preserve, set);
        }
        if !matches!(pkg, crate::efuse::Package::Qfn40M) {
            // Non-QFN40M branch of rf_pri_fixed_val_regs (lpfw_enable=0).
            mmio_rmw(0x2000_F814, 0xFFFF_FFE0, 0x0000_001B);
            mmio_rmw(0x2000_10A4, 0xDFFF_FFFF, 0x2000_0000);
        }

        // 3. Configure Wi-Fi PLL dividers for 40 MHz XTAL (rf_pri_wifipll_config).
        mmio_rmw(0x2000_0828, !0x8400_0000, 0x8400_0000);
        mmio_rmw(0x2000_10D0, 0xFFFF_FFFE, 0x0000_000E);
        mmio_rmw(0x2000_0818, 0xFFFF_FE0F, 0x0000_0020);
        mmio_rmw(0x2000_081C, 0xFFF8_0FFE, 0x0003_6100);
        mmio_rmw(0x2000_082C, 0xFFFC_FFFF, 0x0001_0130);
        mmio_rmw(0x2000_0830, 0xFFFF_FFF3, 0x0000_1FF3);

        // 4. Clear test controls and run on-chip VCO frequency + amplitude calibration.
        mmio_rmw(RF_BASE + 0x220, 0xFFFF_E61C, 0);
        let freq_cw = lo_fcal()?;
        let idac_cw = lo_acal(&freq_cw);

        // 5. Write BZ TX power table & post-cal RF enables.
        write_bz_pwr_table();
        mmio_rmw(RF_BASE + 0x02C, !0x4027, 0x4027);
        mmio_rmw(RF_BASE + 0x63C, !0x8080, 0x8080);
        mmio_rmw(RF_BASE + 0x220, 0xFFFF_F9FF, 0);

        // 6. Program 40 MHz rfc_xtal_cfg (row 4).
        mmio_rmw(RF_BASE + 0x1C0, 0xFFFF_F000, 0x0000_097E);
        mmio_rmw(RF_BASE + 0x1C4, 0xE000_0000, 0x1440_0000);
        mmio_rmw(RF_BASE + 0x1C8, 0xFFF0_0000, 0x0002_2222);
        mmio_rmw(RF_BASE + 0x1CC, 0xFFF0_0000, 0x0002_AAAB);

        // 7. Program 21-slot hardware VCO LUT (0x2000_113C..0x2000_1164).
        for pair in 0..10 {
            let i0 = pair * 2;
            let i1 = i0 + 1;
            let w = (idac_cw[i0] as u32)
                | ((freq_cw[i0] as u32) << 8)
                | ((idac_cw[i1] as u32) << 16)
                | ((freq_cw[i1] as u32) << 24);
            mmio_write(RF_BASE + 0x13C + pair * 4, w);
        }
        mmio_write(
            RF_BASE + 0x164,
            (idac_cw[20] as u32) | ((freq_cw[20] as u32) << 8),
        );

        // 8. Program RF FSM & BZ modem runtime registers in exact modem_init_core order.
        mmio_rmw(RF_BASE + 0x004, 0xFFFF_F7FF, 0x0000_0000);
        mmio_rmw(RF_BASE + 0x26C, 0xFFFF_FFF7, 0x0000_0000);
        mmio_rmw(RF_BASE + 0x268, 0xDFFF_0000, 0x2000_1040);
        mmio_rmw(RF_BASE + 0x004, 0xFFFF_FFFD, 0x0000_0002);
        mmio_rmw(RF_BASE + 0x02C, 0xFFFF_FFFB, 0x0000_0004);
        mmio_rmw(RF_BASE + 0x63C, 0xFFFF_0080, 0x0000_8080);
        mmio_rmw(RF_BASE + 0x02C, 0xFFFF_BFDD, 0x0000_4022); // includes bit 5 pulse!
        mmio_rmw(RF_BASE + 0x400, 0xFF7F_3CFF, 0x0080_C300);
        // Release BTDM, ZIGBEE, BLE2, and ZIGBEE2 resets (modem_init_core leaves bits 10..11 set
        // when Wi-Fi-only; clearing all four lets M154 drive the BZ baseband/RF FSM).
        mmio_rmw(0x2000_0540, 0xFFFF_F0FF, 0x0000_0000);
        mmio_rmw(0x2000_0544, 0xFFFF_FFFB, 0x0000_0000);
        mmio_rmw(RF_BASE + 0x220, 0xF7FF_FFFF, 0x0000_0000);

        mmio_rmw(0x2000_2CA8, 0xF0FF_FFFF, 0x0700_0000);
        mmio_rmw(0x2000_2C0C, 0xFFFF_FC00, 0x0000_0055);
        mmio_rmw(0x2000_2C60, 0xFFFF_FC00, 0x0000_000A);
        mmio_rmw(0x2000_2C3C, 0xBFFF_FFFF, 0x0000_0000);
        mmio_rmw(0x2000_2C38, 0xF7FF_FFFF, 0x0000_0000);
        mmio_rmw(0x2000_2C68, 0xFFFF_FFF0, 0x0000_0008);
        mmio_rmw(0x2000_2C7C, 0xFFFF_FFF0, 0x0000_0008);
        mmio_rmw(0x2000_2C6C, 0xFFFF_FFF0, 0x0000_0008);
        mmio_rmw(0x2000_2C80, 0xFFFF_FFF0, 0x0000_0008);
        mmio_rmw(0x2000_2C20, 0xFFFE_00FF, 0x0001_0000);
        mmio_rmw(0x2000_2C70, 0xF000_0000, 0x0204_4088);
        mmio_rmw(0x2000_2C84, 0xF000_0000, 0x0208_102B);
        mmio_rmw(0x2000_288C, 0xFF80_3FFF, 0x0001_4000);
        mmio_rmw(0x2000_2890, 0xFE01_FFFF, 0x01B8_0000);
        mmio_rmw(0x2000_2D10, 0xF000_0000, 0x0204_8088);
        mmio_rmw(0x2000_2C78, 0xF000_0000, 0x060C_183B);
        mmio_rmw(0x2000_282C, 0xFFFC_0000, 0x0000_2C10);
        mmio_rmw(0x2000_2808, 0xFF7F_FFFF, 0x0000_0000);
        mmio_rmw(RF_BASE + 0x004, 0xFFFF_FFFD, 0x0000_0002);
        mmio_rmw(RF_BASE + 0x02C, 0xFFFF_FFDF, 0x0000_0000); // clear bit 5 after BZ init
        mmio_rmw(RF_BASE + 0x094, 0xFFFE_FFFF, 0x0001_0000);
        mmio_rmw(RF_BASE + 0x080, 0xBFFF_FFFF, 0x4000_0000);
        mmio_write(0x2000_28A8, 200);
        mmio_rmw(RF_BASE + 0x2C4, 0xFFFF_FFFD, 0x0000_0002);
        mmio_rmw(RF_BASE + 0x2C4, 0xFFFF_FFFE, 0x0000_0000);
        mmio_rmw(0x24C0_C01C, 0xFFFF_FC00, 0x0000_0050);
        mmio_rmw(0x24C0_C020, 0xFFFF_FC00, 0x0000_0050);
        mmio_rmw(RF_BASE + 0x26C, 0xFFF0_03FF, 0x0001_4000);
        mmio_rmw(RF_BASE + 0x268, 0xC00F_FFFF, 0x0E00_0000);
        mmio_rmw(0x24C0_C01C, 0xFC00_FFFF, 0x0001_0000);
        mmio_rmw(0x24C0_C020, 0xFC00_FFFF, 0x0005_0000);
        mmio_rmw(0x24C0_C02C, 0xFFFF_FF00, 0x0000_000F);
        mmio_rmw(RF_BASE + 0x504, !0x10, 0x10);
        mmio_rmw(RF_BASE + 0x514, !0x10, 0x10);
        mmio_rmw(0x24C0_C018, 0xFFFF_FC00, 0x0000_0050);
        mmio_rmw(RF_BASE + 0x26C, 0xC00F_FFFF, 0x0780_0000);

        Ok(CalSummary {
            vco_freq_lo: freq_cw[0],
            vco_freq_hi: freq_cw[20],
            vco_idac_lo: idac_cw[0],
            vco_idac_hi: idac_cw[20],
        })
    }
}

#[cfg(feature = "openthread")]
mod openthread_impl {
    use core::future::poll_fn;
    use core::sync::atomic::Ordering;
    use core::task::Poll;

    use openthread_driver::radio::{
        Capabilities, Config as OtConfig, PsduRxInfo, PsduTxInfo, RSSI_INVALID,
        Radio as OtRadio, RadioCaps, RadioClock, RadioError, RadioErrorKind, RadioEvent,
        SrcMatchConfig,
    };

    use super::{
        ACK_FRAME, ACK_READY, ACK_WAIT_SEQ, ACK_WAKER, Channel, Error, INT_RX_GROUP, INT_RX_RAW,
        RX_ACTIVE, RX_RING, RX_WAKER, Radio, rx_off,
    };
    use crate::mode::Async;
    use crate::pac;

    fn mtime_now_us() -> u64 {
        let lo = core::ptr::without_provenance::<u32>(0xE000_BFF8);
        let hi = core::ptr::without_provenance::<u32>(0xE000_BFFC);
        loop {
            let h = unsafe { hi.read_volatile() };
            let l = unsafe { lo.read_volatile() };
            if h == unsafe { hi.read_volatile() } {
                return (u64::from(h) << 32) | u64::from(l);
            }
        }
    }

    impl RadioError for Error {
        fn kind(&self) -> RadioErrorKind {
            match self {
                Error::CsmaFailed => RadioErrorKind::ChannelAccessFailure,
                Error::NoAck => RadioErrorKind::NoAck,
                _ => RadioErrorKind::Other,
            }
        }
    }

    impl OtRadio for Radio<'_, Async> {
        type Error = Error;

        async fn init(&mut self) -> Result<RadioCaps, Self::Error> {
            let mut caps = RadioCaps::new();
            caps.phy = Capabilities::CSMA_BACKOFF | Capabilities::ENERGY_SCAN;
            caps.receive_sensitivity = -98;
            caps.default_tx_power = 15;
            caps.default_cca_threshold = -75;
            caps.clock = Some(RadioClock(mtime_now_us));
            Ok(caps)
        }

        async fn set_config(&mut self, config: &OtConfig) -> Result<(), Self::Error> {
            if let Some(pan) = config.pan_id {
                self.set_pan_id(pan);
            }
            if let Some(short) = config.short_addr {
                self.set_short_addr(short);
            }
            if let Some(ext) = config.ext_addr {
                self.set_ext_addr(ext);
            }
            self.set_promiscuous(config.promiscuous);
            self.set_auto_ack(!config.promiscuous);
            Ok(())
        }

        async fn set_src_match_config(
            &mut self,
            _config: &SrcMatchConfig,
        ) -> Result<(), Self::Error> {
            Ok(())
        }

        async fn set_receive(&mut self, channel: u8) -> Result<(), Self::Error> {
            let ch = Channel::new(channel).ok_or(Error::InvalidChannel)?;
            if self.channel != ch {
                self.set_channel(ch);
            }
            critical_section::with(|_| {
                pac::M154.int_clr().write_value(INT_RX_GROUP | INT_RX_RAW);
                RX_ACTIVE.store(true, Ordering::Release);
                pac::M154.mac_cfg1().modify(|v| *v |= 0x2);
                pac::M154.rx_cfg().modify(|v| *v |= 1 << 12);
            });
            self.in_rx = true;
            Ok(())
        }

        async fn set_sleep(&mut self) -> Result<(), Self::Error> {
            critical_section::with(|_| {
                RX_ACTIVE.store(false, Ordering::Release);
                pac::M154.mac_cfg1().modify(|v| *v &= !0x2);
                rx_off();
                // Per openthread-driver contract, frames already queued in RX_RING stay queued.
                pac::M154.int_clr().write_value(INT_RX_GROUP | INT_RX_RAW);
            });
            self.in_rx = false;
            Ok(())
        }

        async fn energy_scan(
            &mut self,
            channel: u8,
            duration_millis: u16,
        ) -> Result<i8, Self::Error> {
            let ch = Channel::new(channel).ok_or(Error::InvalidChannel)?;
            let prev_ch = self.channel;
            let was_rx = self.in_rx;
            if was_rx {
                RX_ACTIVE.store(false, Ordering::Release);
                pac::M154.mac_cfg1().modify(|v| *v &= !0x2);
                rx_off();
            }
            if ch != prev_ch {
                self.set_channel(ch);
            }

            let start_us = mtime_now_us();
            let dur_us = u64::from(duration_millis).saturating_mul(1000).max(128);
            let mut max_rssi = i8::MIN;
            let mut sampled = false;
            loop {
                if let Ok(cca) = self.cca() {
                    max_rssi = max_rssi.max(cca.rssi_dbm);
                    sampled = true;
                }
                if mtime_now_us().wrapping_sub(start_us) >= dur_us {
                    break;
                }
                embassy_futures::yield_now().await;
            }

            if ch != prev_ch {
                self.set_channel(prev_ch);
            }
            if was_rx {
                self.set_receive(prev_ch.number()).await?;
            }
            Ok(if sampled { max_rssi } else { RSSI_INVALID })
        }

        async fn transmit(
            &mut self,
            psdu: &mut [u8],
            _psdu_tx: &mut PsduTxInfo,
            channel: u8,
            _power: i8,
            cca_threshold: Option<i8>,
            ack_psdu_buf: &mut [u8],
        ) -> Result<Option<PsduRxInfo>, Self::Error> {
            if psdu.len() < 5 || psdu.len() > 127 {
                return Err(Error::InvalidFrameLength);
            }
            let ch = Channel::new(channel).ok_or(Error::InvalidChannel)?;
            let prev_ch = self.channel;
            let was_rx = self.in_rx;
            let prev_csma = self.csma;

            // Drop guard guarantees channel, CSMA, ACK matcher, and RX/sleep state are always
            // restored even if the transmit future is cancelled mid-flight (contract rule 3).
            struct OtTxGuard<'a, 'd> {
                radio: &'a mut Radio<'d, Async>,
                prev_ch: Channel,
                prev_csma: bool,
                was_rx: bool,
            }
            impl Drop for OtTxGuard<'_, '_> {
                fn drop(&mut self) {
                    critical_section::with(|_| {
                        ACK_WAIT_SEQ.store(0, Ordering::Release);
                        ACK_READY.store(false, Ordering::Release);
                        self.radio.csma = self.prev_csma;
                        if self.radio.channel != self.prev_ch {
                            self.radio.set_channel(self.prev_ch);
                        }
                        if self.was_rx {
                            RX_ACTIVE.store(true, Ordering::Release);
                            pac::M154.mac_cfg1().modify(|v| *v |= 0x2);
                            pac::M154.rx_cfg().modify(|v| *v |= 1 << 12);
                        } else {
                            RX_ACTIVE.store(false, Ordering::Release);
                            pac::M154.mac_cfg1().modify(|v| *v &= !0x2);
                            rx_off();
                        }
                    });
                }
            }

            let guard = OtTxGuard {
                radio: self,
                prev_ch,
                prev_csma,
                was_rx,
            };

            if ch != prev_ch {
                guard.radio.set_channel(ch);
            }
            // Note: cca_threshold enables/disables hardware CSMA-CA; per-frame power is fixed.
            guard.radio.csma = cca_threshold.is_some();

            let ack_req = (psdu[0] & 0x20) != 0;
            let tx_seq = psdu[2];
            let mpdu_len = psdu.len() - 2; // M154 appends 2-byte hardware FCS

            // Pre-arm ACK capture and rx_on_when_idle before TX so hardware turns around in <192 us
            // without discarding any frames already queued in RX_RING.
            critical_section::with(|_| {
                if ack_req {
                    ACK_READY.store(false, Ordering::Release);
                    ACK_WAIT_SEQ.store(0x100 | u32::from(tx_seq), Ordering::Release);
                    RX_ACTIVE.store(true, Ordering::Release);
                    pac::M154.mac_cfg1().modify(|v| *v |= 0x2);
                } else if was_rx {
                    pac::M154.mac_cfg1().modify(|v| *v &= !0x2);
                }
                rx_off();
            });

            let tx_res = guard.radio.send(&psdu[..mpdu_len]).await;

            match tx_res {
                Err(e) => Err(e),
                Ok(()) if !ack_req => Ok(None),
                Ok(()) => {
                    // Wait up to 2 ms (IEEE 802.15.4 macAckWaitDuration = 864 us + margin) for ISR ACK.
                    let deadline_us = mtime_now_us().wrapping_add(2000);
                    let mut ack_pkt = None;
                    while mtime_now_us() < deadline_us {
                        let ready = critical_section::with(|_| {
                            if ACK_READY.load(Ordering::Acquire) {
                                ACK_READY.store(false, Ordering::Release);
                                Some(unsafe { *ACK_FRAME.0.get() })
                            } else {
                                None
                            }
                        });
                        if let Some(pkt) = ready {
                            ack_pkt = Some(pkt);
                            break;
                        }
                        core::hint::spin_loop();
                    }
                    // Yield once in case other tasks are runnable; ACK_WAKER is registered if awaited.
                    let _ = &ACK_WAKER;
                    match ack_pkt {
                        Some(pkt) => {
                            let bytes = pkt.psdu();
                            let n = bytes.len().min(ack_psdu_buf.len());
                            ack_psdu_buf[..n].copy_from_slice(&bytes[..n]);
                            let mut info = PsduRxInfo::new(n, channel);
                            info.rssi = Some(pkt.rssi_dbm);
                            info.lqi = Some(pkt.lqi);
                            Ok(Some(info))
                        }
                        None => Err(Error::NoAck),
                    }
                }
            }
        }

        async fn next_event(&mut self, psdu_buf: &mut [u8]) -> Result<RadioEvent, Self::Error> {
            let pkt = poll_fn(|cx| {
                RX_WAKER.register(cx.waker());
                let frame = critical_section::with(|_| unsafe { (*RX_RING.0.get()).pop() });
                match frame {
                    Some(f) => Poll::Ready(f),
                    None => Poll::Pending,
                }
            })
            .await;

            let bytes = pkt.psdu();
            let n = bytes.len().min(psdu_buf.len());
            psdu_buf[..n].copy_from_slice(&bytes[..n]);
            let mut info = PsduRxInfo::new(n, self.channel.number());
            info.rssi = Some(pkt.rssi_dbm);
            info.lqi = Some(pkt.lqi);
            Ok(RadioEvent::Rx(info))
        }
    }
}
