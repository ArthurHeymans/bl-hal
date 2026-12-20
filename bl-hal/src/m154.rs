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
#[cfg(feature = "openthread")]
use core::sync::atomic::AtomicU8;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use core::task::Poll;

use embassy_sync::waitqueue::AtomicWaker;

use crate::interrupt::typelevel::{Binding, Handler, Interrupt as _};
use crate::mode::{Async, Blocking, Mode};
use crate::pac;
use crate::peripherals::WB;
use crate::rf;

pub use crate::rf::CalSummary;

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

impl From<rf::RfError> for Error {
    fn from(e: rf::RfError) -> Self {
        match e {
            rf::RfError::CalibrationTimeout => Error::CalibrationFailed,
        }
    }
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
// SAFETY: callers serialize access via critical sections; `T: Send` prevents smuggling `!Send`
// values across execution contexts.
unsafe impl<T: Send> Sync for SyncCell<T> {}

const RX_RING_CAP: usize = 4;

const EMPTY_FRAME: RxFrame = RxFrame {
    psdu_len: 0,
    data: [0u8; 127],
    rssi_dbm: 0,
    lqi: 0,
    crc_ok: false,
};

#[derive(Clone, Copy)]
struct QueuedFrame {
    frame: RxFrame,
    #[cfg(feature = "openthread")]
    channel: u8,
}

const EMPTY_QUEUED_FRAME: QueuedFrame = QueuedFrame {
    frame: EMPTY_FRAME,
    #[cfg(feature = "openthread")]
    channel: 11,
};

struct RxRing {
    buf: [QueuedFrame; RX_RING_CAP],
    head: usize,
    tail: usize,
    len: usize,
    dropped: u32,
}

impl RxRing {
    const fn new() -> Self {
        Self {
            buf: [EMPTY_QUEUED_FRAME; RX_RING_CAP],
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

    fn push(&mut self, frame: RxFrame, #[cfg(feature = "openthread")] channel: u8) {
        if self.len < RX_RING_CAP {
            self.buf[self.tail] = QueuedFrame {
                frame,
                #[cfg(feature = "openthread")]
                channel,
            };
            self.tail = (self.tail + 1) % RX_RING_CAP;
            self.len += 1;
        } else {
            self.dropped = self.dropped.saturating_add(1);
        }
    }

    fn pop(&mut self) -> Option<QueuedFrame> {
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
#[cfg(feature = "openthread")]
static ACTIVE_CHANNEL: AtomicU8 = AtomicU8::new(11);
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
                        (*RX_RING.0.get()).push(
                            frame,
                            #[cfg(feature = "openthread")]
                            ACTIVE_CHANNEL.load(Ordering::Acquire),
                        );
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
/// Created via [`crate::wb::Wb::into_m154_blocking`], [`crate::wb::Wb::into_m154_async`], or
/// [`crate::wb::Wb::into_wifi_m154_async`].
pub struct Radio<'d, M: Mode> {
    _marker: PhantomData<&'d mut WB>,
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
                Some(f) => Poll::Ready(f.frame),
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
    /// Configure M154 in blocking mode (called by [`crate::wb::Wb`] after RF calibration).
    pub(crate) fn new_blocking_from_wb(cal: CalSummary, config: Config, wifi_coex: bool) -> Self {
        crate::interrupt::typelevel::M154_INT::disable();
        m154_init_hw(config, wifi_coex);
        Self {
            _marker: PhantomData,
            channel: config.channel,
            csma: config.csma,
            #[cfg(feature = "openthread")]
            in_rx: false,
            cal,
            _mode: PhantomData,
        }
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
    /// Configure M154 in async IRQ mode (called by [`crate::wb::Wb`] after RF calibration).
    pub(crate) fn new_async_from_wb(
        cal: CalSummary,
        _irq: impl Binding<crate::interrupt::typelevel::M154_INT, InterruptHandler>,
        config: Config,
        wifi_coex: bool,
    ) -> Self {
        m154_init_hw(config, wifi_coex);

        critical_section::with(|_| {
            RX_ACTIVE.store(false, Ordering::Relaxed);
            unsafe { (*RX_RING.0.get()).clear() };
            TX_RESULT.store(0, Ordering::Relaxed);
        });

        unsafe { crate::interrupt::typelevel::M154_INT::enable() };

        Self {
            _marker: PhantomData,
            channel: config.channel,
            csma: config.csma,
            #[cfg(feature = "openthread")]
            in_rx: false,
            cal,
            _mode: PhantomData,
        }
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
        critical_section::with(|_| {
            #[cfg(feature = "openthread")]
            ACTIVE_CHANNEL.store(channel.number(), Ordering::Release);
            pac::M154
                .ctrl()
                .modify(|w| w.set_freq_mhz(channel.freq_mhz()));
        });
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
                *v &= !0x70;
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
            crate::interrupt::typelevel::M154_INT::disable();
            // Pulse M154 hardware reset so any in-flight TX/MAC activity is fully quiescent
            // before `M154Reunion::rejoin` returns an idle `Wb`.
            pac::GLB.swrst_cfg0().modify(|w| w.set_m154(true));
            core::hint::spin_loop();
            pac::GLB.swrst_cfg0().modify(|w| w.set_m154(false));
        });
    }
}

fn m154_init_hw(config: Config, wifi_coex: bool) {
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
    m.tx_ctrl()
        .modify(|v| *v = (*v & 0xFFFF_00FF) | 0x0000_4000);
    m.rx_filter().modify(|v| *v |= 0x0100);

    // Enable BZ/RF hardware arbiter (coex arbiter 0x2492_xxxx is owned by crate::wb).
    m.coex_cfg()
        .modify(|v| *v = (*v & 0x3FFF_0000) | 0x0001_CB31);
    if !wifi_coex {
        rf::mmio_rmw(0x2000_1220, 0xF3FF_FFFF, 0x0000_0000);
    }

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
    #[cfg(feature = "openthread")]
    ACTIVE_CHANNEL.store(config.channel.number(), Ordering::Release);
    m.ctrl()
        .modify(|w| w.set_freq_mhz(config.channel.freq_mhz()));
    m.pan_short().modify(|w| {
        w.set_pan_id(config.pan_id);
        w.set_short_addr(config.short_addr);
    });
    m.pan_short_2().modify(|w| {
        w.set_pan_id(config.pan_id);
        w.set_short_addr(config.short_addr);
    });
    set_promiscuous_hw(config.promiscuous);
}

fn set_promiscuous_hw(enable: bool) {
    let m = pac::M154;
    let bits = if enable { 0x0600_0000 } else { 0x8F00_0000 };
    critical_section::with(|_| {
        m.rx_cfg().modify(|v| *v = (*v & 0x00FF_FFFF) | bits);
        if enable {
            m.rx_filter().modify(|v| *v |= 1 << 16);
            m.int_en().modify(|v| *v |= INT_RX_RAW);
        } else {
            m.rx_filter().modify(|v| *v &= !(1 << 16));
            m.int_en().modify(|v| *v &= !INT_RX_RAW);
        }
    });
}

fn rx_on_if_idle() {
    critical_section::with(|_| {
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
    });
}

fn rx_off() {
    critical_section::with(|_| {
        pac::M154.rx_cfg().modify(|v| *v |= 1 << 8);
    });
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

#[cfg(feature = "openthread")]
mod openthread_impl {
    use core::future::poll_fn;
    use core::sync::atomic::Ordering;
    use core::task::Poll;

    use openthread_driver::radio::{
        Capabilities, Config as OtConfig, PsduRxInfo, PsduTxInfo, RSSI_INVALID, Radio as OtRadio,
        RadioCaps, RadioClock, RadioError, RadioErrorKind, RadioEvent, SrcMatchConfig,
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
            critical_section::with(|_| {
                RX_ACTIVE.store(false, Ordering::Release);
                pac::M154.mac_cfg1().modify(|v| *v &= !0x2);
                rx_off();
            });
            // Wait for hardware idle before switching channel so an in-flight frame cannot be
            // stamped with the new channel.
            super::wait_tx_idle()?;
            critical_section::with(|_| {
                pac::M154.int_clr().write_value(INT_RX_GROUP | INT_RX_RAW);
                if self.channel != ch {
                    self.set_channel(ch);
                }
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

            struct OtScanGuard<'a, 'd> {
                radio: &'a mut Radio<'d, Async>,
                prev_ch: Channel,
                was_rx: bool,
            }
            impl Drop for OtScanGuard<'_, '_> {
                fn drop(&mut self) {
                    critical_section::with(|_| {
                        if self.radio.channel != self.prev_ch {
                            self.radio.set_channel(self.prev_ch);
                        }
                        if self.was_rx {
                            RX_ACTIVE.store(true, Ordering::Release);
                            pac::M154.mac_cfg1().modify(|v| *v |= 0x2);
                            super::rx_on_if_idle();
                            self.radio.in_rx = true;
                        } else {
                            RX_ACTIVE.store(false, Ordering::Release);
                            pac::M154.mac_cfg1().modify(|v| *v &= !0x2);
                            rx_off();
                            self.radio.in_rx = false;
                        }
                    });
                }
            }

            let guard = OtScanGuard {
                radio: self,
                prev_ch,
                was_rx,
            };

            if was_rx {
                RX_ACTIVE.store(false, Ordering::Release);
                pac::M154.mac_cfg1().modify(|v| *v &= !0x2);
                rx_off();
                guard.radio.in_rx = false;
            }
            if ch != prev_ch {
                guard.radio.set_channel(ch);
            }

            let start_us = mtime_now_us();
            let dur_us = u64::from(duration_millis).saturating_mul(1000).max(128);
            let mut max_rssi = i8::MIN;
            let mut sampled = false;
            loop {
                if let Ok(cca) = guard.radio.cca() {
                    max_rssi = max_rssi.max(cca.rssi_dbm);
                    sampled = true;
                }
                if mtime_now_us().wrapping_sub(start_us) >= dur_us {
                    break;
                }
                embassy_futures::yield_now().await;
            }

            drop(guard);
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
                        RX_ACTIVE.store(false, Ordering::Release);
                        pac::M154.mac_cfg1().modify(|v| *v &= !0x2);
                        rx_off();
                        pac::M154.int_clr().write_value(INT_RX_GROUP | INT_RX_RAW);
                        self.radio.csma = self.prev_csma;
                        if self.radio.channel != self.prev_ch {
                            self.radio.set_channel(self.prev_ch);
                        }
                        if self.was_rx {
                            RX_ACTIVE.store(true, Ordering::Release);
                            pac::M154.mac_cfg1().modify(|v| *v |= 0x2);
                            pac::M154.rx_cfg().modify(|v| *v |= 1 << 12);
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

            let ack_req = (psdu[0] & 0x20) != 0;
            let tx_seq = psdu[2];
            let mpdu_len = psdu.len() - 2; // M154 appends 2-byte hardware FCS

            // Quiesce RX completely before switching channel or arming ACK capture so an
            // in-flight frame cannot finish during `wait_tx_idle()` and re-arm RX or match ACK.
            critical_section::with(|_| {
                RX_ACTIVE.store(false, Ordering::Release);
                pac::M154.mac_cfg1().modify(|v| *v &= !0x2);
                rx_off();
            });
            super::wait_tx_idle()?;

            if ch != prev_ch {
                guard.radio.set_channel(ch);
            }
            // Note: cca_threshold enables/disables hardware CSMA-CA; per-frame power is fixed.
            guard.radio.csma = cca_threshold.is_some();

            critical_section::with(|_| {
                pac::M154.int_clr().write_value(INT_RX_GROUP | INT_RX_RAW);
                if ack_req {
                    ACK_READY.store(false, Ordering::Release);
                    ACK_WAIT_SEQ.store(0x100 | u32::from(tx_seq), Ordering::Release);
                    RX_ACTIVE.store(true, Ordering::Release);
                    pac::M154.mac_cfg1().modify(|v| *v |= 0x2);
                }
            });

            let tx_res = guard.radio.send(&psdu[..mpdu_len]).await;

            match tx_res {
                Err(e) => Err(e),
                Ok(()) if !ack_req => Ok(None),
                Ok(()) => {
                    // Wait up to 2 ms (IEEE 802.15.4 macAckWaitDuration = 864 us + margin) for ISR ACK.
                    #[cfg(feature = "embassy")]
                    let deadline_ticks = embassy_time_driver::now()
                        .saturating_add((2 * embassy_time_driver::TICK_HZ).div_ceil(1_000).max(1));
                    #[cfg(not(feature = "embassy"))]
                    let start_us = mtime_now_us();
                    let ack_pkt = core::future::poll_fn(|cx| {
                        ACK_WAKER.register(cx.waker());
                        let ready = critical_section::with(|_| {
                            if ACK_READY.load(Ordering::Acquire) {
                                ACK_READY.store(false, Ordering::Release);
                                Some(unsafe { *ACK_FRAME.0.get() })
                            } else {
                                None
                            }
                        });
                        if let Some(pkt) = ready {
                            return Poll::Ready(Some(pkt));
                        }
                        #[cfg(feature = "embassy")]
                        {
                            if embassy_time_driver::now() >= deadline_ticks {
                                return Poll::Ready(None);
                            }
                            embassy_time_driver::schedule_wake(deadline_ticks, cx.waker());
                        }
                        #[cfg(not(feature = "embassy"))]
                        {
                            if mtime_now_us().wrapping_sub(start_us) >= 2000 {
                                return Poll::Ready(None);
                            }
                            cx.waker().wake_by_ref();
                        }
                        Poll::Pending
                    })
                    .await;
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

            let bytes = pkt.frame.psdu();
            let n = bytes.len().min(psdu_buf.len());
            psdu_buf[..n].copy_from_slice(&bytes[..n]);
            let mut info = PsduRxInfo::new(n, pkt.channel);
            info.rssi = Some(pkt.frame.rssi_dbm);
            info.lqi = Some(pkt.frame.lqi);
            Ok(RadioEvent::Rx(info))
        }
    }
}
