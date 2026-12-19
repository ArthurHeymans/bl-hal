//! Pure-Rust 2.4 GHz IEEE 802.11 Wi-Fi driver (RivieraWaves NXMAC + Wi-Fi PHY) for BL616/BL618.
//!
//! Phase 1 implements RF/PHY bring-up, AGC microcode loading, NXMAC hardware circular RX ring
//! initialization, channel tuning (`1..=13`, 20 MHz), and passive 802.11 Beacon / Probe Response
//! scanning with zero C blobs.

use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::mem::{MaybeUninit, offset_of};
use core::sync::atomic::{AtomicU32, Ordering, compiler_fence};

use embassy_sync::waitqueue::AtomicWaker;

use crate::interrupt::typelevel::{Binding, Handler, Interrupt as _};
use crate::pac;
use crate::peripherals::WB;
use crate::rf::{self, CalSummary};
use crate::wifi_agcmem::AGCMEM;

#[cfg(feature = "wifi-ht")]
mod ampdu;
#[cfg(feature = "wifi-ht")]
mod amsdu;
#[cfg(feature = "wifi-ht")]
mod ba;
pub mod softap;
#[cfg(feature = "wifi-ht")]
pub use amsdu::TxStorage;
#[cfg(feature = "wifi-he")]
pub use ba::{BssColor, HeMaxMcs};
#[cfg(feature = "wifi-ht")]
pub use ba::{Mode, RxSetup, RxStorage};
pub use softap::{SoftAp, SoftApConfig, SoftApEntropy, SoftApEvent, SoftApSecurity};

/// Snapshot receive agreement negotiation separately from the traffic counters.
#[cfg(feature = "wifi-ht")]
pub fn rx_setup() -> RxSetup {
    ba::setup()
}
// fhost_rc_rate_ctrl_info: format 5 = HE SU, BW 0 = 20 MHz.
#[cfg(feature = "wifi-he")]
const HE_SU: u32 = 5 << 11;

/// DMA status captured before returning each descriptor to NXMAC.
#[derive(Clone, Copy)]
pub(crate) struct RxStatus(u32);

#[cfg(feature = "wifi-ht")]
impl RxStatus {
    pub(crate) fn pairwise_ccmp(self) -> bool {
        // rxu_cntrl_frame_handle: successful and complete, station slot 8
        // valid. rxu_cntrl_protected_handle: CCMP-128, not a group frame.
        const DONE_OK: u32 = 3 << 13;
        const VALID: u32 = 1 << 25;
        const SLOT: u32 = 0x3ff << 15;
        const DECRYPT: u32 = 0x7c;
        const GROUP: u32 = 1 << 10;
        self.0 & (DONE_OK | VALID | SLOT | DECRYPT | GROUP)
            == (DONE_OK | VALID | (8 << 15) | (3 << 2))
    }
}
static NET_WAKER: AtomicWaker = AtomicWaker::new();
const RX_TRIGGER: u32 = 1 << 16;
// NXMAC TX triggers start at bit 6. Best effort uses AC1.
const AC1_TRIGGER: u32 = 1 << 7;
const RX_IRQS: u32 = (1 << 31) | RX_TRIGGER;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Irqs {
    Disabled,
    Rx,
    #[cfg(feature = "wifi-ht")]
    RxTx,
}

impl Irqs {
    fn mask(self) -> u32 {
        match self {
            Self::Disabled => 0,
            Self::Rx => RX_IRQS,
            #[cfg(feature = "wifi-ht")]
            Self::RxTx => RX_IRQS | AC1_TRIGGER,
        }
    }
}
static IRQ_COUNT: AtomicU32 = AtomicU32::new(0);
#[cfg(all(feature = "embassy", feature = "wifi-net"))]
static IDLE_PERIODS: AtomicU32 = AtomicU32::new(0);
static CCMP_DECRYPT_OK: AtomicU32 = AtomicU32::new(0);
static CCMP_DECRYPT_FAIL: AtomicU32 = AtomicU32::new(0);
static TX_ERRORS: AtomicU32 = AtomicU32::new(0);
static TX_UNACKED: AtomicU32 = AtomicU32::new(0);
static RX_RESYNCS: AtomicU32 = AtomicU32::new(0);
static RX_NEAR_FULL: AtomicU32 = AtomicU32::new(0);

// Embassy tokens cannot return a submission error to smoltcp. Count failed
// operations separately from frames which exhausted their ACK retries.
#[cfg(feature = "wifi-net")]
fn account_tx<T>(result: Result<T, Error>) {
    if result.is_err() {
        TX_ERRORS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Diagnostic counters for Wi-Fi IRQ and CCMP activity.
#[derive(Debug, Clone, Copy)]
pub struct WifiDiag {
    pub irq_count: u32,
    #[cfg(all(feature = "embassy", feature = "wifi-net"))]
    pub idle_periods: u32,
    pub ccmp_ok: u32,
    pub ccmp_fail: u32,
    pub tx_errors: u32,
    pub tx_unacked: u32,
    pub rx_resyncs: u32,
    pub rx_near_full: u32,
    #[cfg(feature = "wifi-ht")]
    pub ba_skipped: u32,
    #[cfg(feature = "wifi-ht")]
    pub ba_full: u32,
    #[cfg(feature = "wifi-ht")]
    pub tx_prefix: u32,
    #[cfg(feature = "wifi-ht")]
    pub ba_accepted: u32,
    #[cfg(feature = "wifi-ht")]
    pub ba_released: u32,
    #[cfg(feature = "wifi-ht")]
    pub ba_buffered: u32,
    #[cfg(feature = "wifi-ht")]
    pub ba_recovered: u32,
    #[cfg(feature = "wifi-ht")]
    pub he_rx: u32,
    #[cfg(feature = "wifi-ht")]
    pub he_tx: u32,
    #[cfg(feature = "wifi-ht")]
    pub tx_batches: u32,
    #[cfg(feature = "wifi-ht")]
    pub tx_retried: u32,
    pub rx1_pending: bool,
    pub rx2_pending: bool,
    pub txrx_int_status: u32,
}

/// Read Wi-Fi IRQ and CCMP diagnostic counters.
pub fn diagnostics() -> WifiDiag {
    WifiDiag {
        irq_count: IRQ_COUNT.load(Ordering::Relaxed),
        #[cfg(all(feature = "embassy", feature = "wifi-net"))]
        idle_periods: IDLE_PERIODS.load(Ordering::Relaxed),
        ccmp_ok: CCMP_DECRYPT_OK.load(Ordering::Relaxed),
        ccmp_fail: CCMP_DECRYPT_FAIL.load(Ordering::Relaxed),
        tx_errors: TX_ERRORS.load(Ordering::Relaxed),
        tx_unacked: TX_UNACKED.load(Ordering::Relaxed),
        rx_resyncs: RX_RESYNCS.load(Ordering::Relaxed),
        rx_near_full: RX_NEAR_FULL.load(Ordering::Relaxed),
        #[cfg(feature = "wifi-ht")]
        ba_skipped: ba::SKIPPED.load(Ordering::Relaxed),
        #[cfg(feature = "wifi-ht")]
        ba_full: ba::FULL.load(Ordering::Relaxed),
        #[cfg(feature = "wifi-ht")]
        tx_prefix: ampdu::PREFIX.load(Ordering::Relaxed),
        #[cfg(feature = "wifi-ht")]
        ba_accepted: ba::ACCEPTED.load(Ordering::Relaxed),
        #[cfg(feature = "wifi-ht")]
        ba_released: ba::RELEASED.load(Ordering::Relaxed),
        #[cfg(feature = "wifi-ht")]
        ba_buffered: ba::BUFFERED.load(Ordering::Relaxed),
        #[cfg(feature = "wifi-ht")]
        ba_recovered: ba::RECOVERED.load(Ordering::Relaxed),
        #[cfg(feature = "wifi-ht")]
        he_rx: ba::HE_RX.load(Ordering::Relaxed),
        #[cfg(feature = "wifi-ht")]
        he_tx: ba::HE_TX.load(Ordering::Relaxed),
        #[cfg(feature = "wifi-ht")]
        tx_batches: ampdu::BATCHES.load(Ordering::Relaxed),
        #[cfg(feature = "wifi-ht")]
        tx_retried: ampdu::RETRIED.load(Ordering::Relaxed),
        rx1_pending: pac::WIFI.rx_buf1_wr().read() != pac::WIFI.rx_buf1_rd().read(),
        rx2_pending: pac::WIFI.rx_buf2_wr().read() != pac::WIFI.rx_buf2_rd().read(),
        txrx_int_status: pac::WIFI.txrx_int_status().read(),
    }
}

/// Interrupt handler for `WIFI` (CLIC IRQ 70, RivieraWaves NXMAC TX/RX).
pub struct InterruptHandler {
    _private: (),
}

impl Handler<crate::interrupt::typelevel::WIFI> for InterruptHandler {
    unsafe fn on_interrupt() {
        IRQ_COUNT.fetch_add(1, Ordering::Relaxed);
        let status = pac::WIFI.txrx_int_status().read();
        pac::WIFI.txrx_int_ack().write_value(status);
        if (status & 0x00F1_0000) != 0 {
            // Mask RX trigger until software drains the ring, then wake async RX consumers.
            pac::WIFI.txrx_int_enable().modify(|v| *v &= !RX_TRIGGER);
        }
        if status & (0x00F1_0000 | AC1_TRIGGER) != 0 {
            NET_WAKER.wake();
        }
        let gen_st = pac::WIFI.gen_int_status().read();
        if gen_st != 0 {
            pac::WIFI.gen_int_ack().write_value(gen_st);
        }
    }
}

impl Handler<crate::interrupt::typelevel::MAC_INT_TX_TRIGGER> for InterruptHandler {
    unsafe fn on_interrupt() {
        IRQ_COUNT.fetch_add(1, Ordering::Relaxed);
        pac::WIFI.txrx_int_ack().write_value(AC1_TRIGGER);
        NET_WAKER.wake();
    }
}

/// Wi-Fi driver error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Channel must be in `1..=13`.
    InvalidChannel,
    /// On-chip RF VCO calibration failed.
    CalibrationFailed,
    /// NXMAC failed to transition state within timeout.
    MacTimeout,
    /// `.wifi_ram` is misaligned or extends beyond the active WRAM partition.
    InvalidDmaMemory,
    /// Frame exceeds the 1600-byte TX buffer or is too short.
    InvalidFrame,
    /// TX descriptor did not complete within timeout.
    TxTimeout,
    /// 802.11 Authentication or Association failed or timed out.
    ConnectFailed,
}

/// Discovered 802.11 access point from a Beacon or Probe Response frame.
#[derive(Debug, Clone, Copy)]
pub struct ApInfo {
    /// AP BSSID (6-byte MAC address).
    pub bssid: [u8; 6],
    /// Raw SSID bytes (`ssid[..ssid_len]`).
    pub ssid: [u8; 32],
    /// Length of valid SSID bytes (`0..=32`).
    pub ssid_len: u8,
    /// 2.4 GHz channel (`1..=13`, parsed from DS Parameter Set IE when present).
    pub channel: u8,
    /// Measured signal strength in dBm (`rx_vec_1.rssi1`).
    pub rssi_dbm: i8,
    /// Group Data Cipher Suite from RSN IE (tag 48), if WPA2/RSN is advertised.
    pub rsn_group_cipher: Option<[u8; 4]>,
    /// The AP requires protected A-MSDU signaling, which we do not negotiate.
    pub spp_amsdu_required: bool,
    /// The AP advertises WPA3-SAE (AKM `00-0F-AC-08`) in its RSN IE.
    pub sae_supported: bool,
    /// The AP advertises WPA3-SAE Hash-to-Element (H2E, RSNXE Element ID 244 bit 5).
    pub sae_h2e: bool,
    /// The AP advertises Management Frame Protection Capable (MFPC, RSN Cap bit 7).
    pub mfpc: bool,
    /// The AP requires Management Frame Protection (MFPR, RSN Cap bit 6).
    pub mfpr: bool,
}

impl Default for ApInfo {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl ApInfo {
    /// Empty placeholder entry.
    pub const EMPTY: Self = Self {
        bssid: [0; 6],
        ssid: [0; 32],
        ssid_len: 0,
        channel: 0,
        rssi_dbm: -127,
        rsn_group_cipher: None,
        spp_amsdu_required: false,
        sae_supported: false,
        sae_h2e: false,
        mfpc: false,
        mfpr: false,
    };

    /// SSID as a UTF-8 string slice (if valid UTF-8).
    pub fn ssid_str(&self) -> &str {
        core::str::from_utf8(&self.ssid[..usize::from(self.ssid_len).min(32)]).unwrap_or("")
    }
}

/// Result summary from [`Wifi::scan_channel`].
#[derive(Debug, Clone, Copy, Default)]
pub struct ScanStats {
    /// Total valid hardware RX descriptors seen during the dwell window.
    pub rx_frames: u32,
    /// Number of unique APs written into the caller's output slice.
    pub aps_found: usize,
}

// Leave space for descriptors and an aggregate arriving while the CPU drains RX.
const RX_BUF1_LEN: usize = if cfg!(feature = "wifi-ht") {
    44 * 1024
} else {
    16 * 1024
};
const RX_BUF2_LEN: usize = 4 * 1024;
const RXDESC_SIZE: u32 = 0x9C;
const RX_HD_OFFSET: usize = 0x14;
const RX_HD_PATTERN: u32 = 0xBAAD_F00D;
const WRAM_UNCACHED_START: u32 = 0x2301_0000;

/// RivieraWaves NXMAC RX header descriptor (`struct rx_hd`, 68 bytes at `rxdesc + 0x14`).
#[repr(C)]
struct RxHd {
    upatternrx: u32,
    next: u32,
    first_pbd_ptr: u32,
    rxdesc: u32,
    datastartptr: u32,
    dataendptr: u32,
    headerctrlinfo: u32,
    frmlen: u16,
    ampdu_stat_info: u16,
    tsflo: u32,
    tsfhi: u32,
    rx_vec_1: [u8; 16],
    rx_vec_2: [u8; 8],
    statinfo: u32,
}

/// RivieraWaves NXMAC RX payload buffer descriptor (`struct rx_pbd`, 20 bytes).
#[repr(C)]
struct RxPbd {
    upattern: u32,
    next: u32,
    datastartptr: u32,
    dataendptr: u32,
    bufstatinfo: u16,
    reserved: u16,
}

/// RivieraWaves NXMAC TX header descriptor (`struct tx_hd`, 68 bytes).
#[repr(C)]
#[derive(Default)]
struct TxHd {
    upatterntx: u32,
    nextfrmexseq_ptr: u32,
    nextmpdudesc_ptr: u32,
    first_pbd_ptr: u32,
    datastartptr: u32,
    dataendptr: u32,
    frmlen: u32,
    frmlifetime: u32,
    phyctrlinfo: u32,
    policyentryaddr: u32,
    optlen: [u32; 3],
    macctrlinfo1: u32,
    macctrlinfo2: u32,
    statinfo: u32,
    mediumtimeused: u32,
}

/// RivieraWaves NXMAC TX policy table (`struct tx_policy_tbl`, 52 bytes).
#[repr(C)]
#[derive(Default)]
struct TxPolicyTbl {
    upatterntx: u32,
    phycntrlinfo1: u32,
    phycntrlinfo2: u32,
    maccntrlinfo1: u32,
    maccntrlinfo2: u32,
    ratecntrlinfo: [u32; 4],
    powercntrlinfo: [u32; 4],
}

#[repr(align(4))]
struct AlignedFrame<const N: usize>([u8; N]);

// SAFETY: dst must point to a word-aligned, CPU-owned WRAM slot with room
// for the entire frame. Neither the source nor the length need be aligned.
unsafe fn write_tx_payload(dst: *mut u32, frame: &[u8]) {
    let (words, tail) = frame.as_chunks::<4>();
    let src = frame.as_ptr().cast::<u32>();
    if src.is_aligned() {
        // E907 otherwise assembles each word with four loads and six shifts/ORs.
        for i in 0..words.len() {
            unsafe { dst.add(i).write_volatile(src.add(i).read()) };
        }
    } else {
        for (i, word) in words.iter().enumerate() {
            unsafe { dst.add(i).write_volatile(u32::from_ne_bytes(*word)) };
        }
    }
    for (i, &byte) in tail.iter().enumerate() {
        unsafe {
            dst.cast::<u8>()
                .add(words.len() * 4 + i)
                .write_volatile(byte)
        };
    }
}

const TX_BUF_LEN: usize = 1600;
#[cfg(feature = "wifi-ht")]
const DMA_TX_LEN: usize = amsdu::MPDU;
#[cfg(not(feature = "wifi-ht"))]
const DMA_TX_LEN: usize = TX_BUF_LEN;

// AC1 can own either the single descriptor or one aggregate bank. The
// other bank remains available for staging even during a transmission.
#[derive(Default)]
enum Ac1 {
    #[default]
    Idle,
    Single(InFlight),
    #[cfg(feature = "wifi-ht")]
    Aggregate(ampdu::Flight),
}

impl Ac1 {
    fn take_single(&mut self) -> Option<InFlight> {
        match core::mem::take(self) {
            Self::Single(tx) => Some(tx),
            other => {
                *self = other;
                None
            }
        }
    }
}

struct InFlight {
    started: u64,
    rate: u32,
    kind: TxKind,
    unicast: bool,
    len: usize,
}
#[derive(Clone, Copy)]
enum TxKind {
    Raw,
    Single,
    #[cfg(feature = "wifi-ht")]
    Aggregate,
}

struct Completion {
    acked: bool,
    #[cfg(feature = "wifi-ht")]
    retries: u8,
}

/// One spatial stream. Probe up only after a clean observation period;
/// step down on sustained retry pressure, not on a single collision.
#[cfg(feature = "wifi-ht")]
struct RateControl {
    mcs: u8,
    samples: u8,
    cost: u16,
}

#[cfg(feature = "wifi-ht")]
impl RateControl {
    const fn new() -> Self {
        Self {
            mcs: 7,
            samples: 0,
            cost: 0,
        }
    }

    fn observe(&mut self, done: &Completion, ceiling: u8) {
        self.samples += 1;
        self.cost += u16::from(done.retries.min(8)) + if done.acked { 0 } else { 4 };
        if self.cost >= 12 {
            self.mcs = self.mcs.saturating_sub(1);
        } else if self.samples < 32 {
            return;
        } else if self.cost <= 3 {
            self.mcs = (self.mcs + 1).min(ceiling);
        }
        self.cost = 0;
        self.samples = 0;
    }
}

const TX_HD_PATTERN: u32 = 0xCAFE_BABE;
const TX_POL_PATTERN: u32 = 0xBADC_AB1E;
const TX_TIMEOUT_US: u64 = 150_000;
const TX_STAT_DONE: u32 = 0x8000_0000;
const TX_STAT_SUCCESS: u32 = 0x0080_0000;

/// Legacy 1 Mbps DSSS/CCK rate control word (`mcsIndex = 0`, 2.4 GHz long-preamble bit 10 set).
pub const RATE_1M_DSSS: u32 = 0x0000_0400;
/// Legacy 6 Mbps OFDM rate control word (`formatMod = 0`, `mcsIndex = 4`).
pub const RATE_6M_OFDM: u32 = 0x0000_0004;
/// Legacy 12 Mbps OFDM rate control word (`formatMod = 0`, `mcsIndex = 6`).
pub const RATE_12M_OFDM: u32 = 0x0000_0006;
/// Legacy 24 Mbps OFDM rate control word (`formatMod = 0`, `mcsIndex = 8`).
pub const RATE_24M_OFDM: u32 = 0x0000_0008;
/// Legacy 54 Mbps OFDM rate control word (`formatMod = 0`, `mcsIndex = 11`).
pub const RATE_54M_OFDM: u32 = 0x0000_000B;
/// 802.11n HT Mixed-Format MCS0 (6.5 Mbps, 20 MHz, `formatMod = 2`, `mcsIndex = 0`).
pub const RATE_HT_MCS0: u32 = 0x0000_1000;
/// 802.11n HT Mixed-Format MCS7 (65 Mbps, 20 MHz, `formatMod = 2`, `mcsIndex = 7`).
pub const RATE_HT_MCS7: u32 = 0x0000_1007;

/// 802.11g/b supported rates IE payload (1, 2, 5.5, 11, 6, 12, 24, 54 Mbps).
const SUPPORTED_RATES_IE: [u8; 8] = [0x82, 0x84, 0x8B, 0x96, 0x0C, 0x18, 0x30, 0x6C];

const _: () = {
    assert!(core::mem::size_of::<RxHd>() == 68);
    assert!(offset_of!(RxHd, upatternrx) == 0x00);
    assert!(offset_of!(RxHd, first_pbd_ptr) == 0x08);
    assert!(offset_of!(RxHd, frmlen) == 0x1C);
    assert!(offset_of!(RxHd, rx_vec_1) == 0x28);
    assert!(offset_of!(RxHd, statinfo) == 0x40);

    assert!(core::mem::size_of::<RxPbd>() == 20);
    assert!(offset_of!(RxPbd, next) == 0x04);
    assert!(offset_of!(RxPbd, datastartptr) == 0x08);
    assert!(offset_of!(RxPbd, dataendptr) == 0x0C);
    assert!(offset_of!(RxPbd, bufstatinfo) == 0x10);

    assert!(core::mem::size_of::<TxHd>() == 68);
    assert!(offset_of!(TxHd, datastartptr) == 0x10);
    assert!(offset_of!(TxHd, dataendptr) == 0x14);
    assert!(offset_of!(TxHd, frmlen) == 0x18);
    assert!(offset_of!(TxHd, policyentryaddr) == 0x24);
    assert!(offset_of!(TxHd, macctrlinfo1) == 0x34);
    assert!(offset_of!(TxHd, macctrlinfo2) == 0x38);
    assert!(offset_of!(TxHd, statinfo) == 0x3C);

    assert!(core::mem::size_of::<TxPolicyTbl>() == 52);
    assert!(offset_of!(TxPolicyTbl, maccntrlinfo2) == 0x10);
    assert!(offset_of!(TxPolicyTbl, ratecntrlinfo) == 0x14);
    assert!(offset_of!(TxPolicyTbl, powercntrlinfo) == 0x24);
};

#[repr(C, align(32))]
struct WifiDmaMem {
    rx_buf1: [u8; RX_BUF1_LEN],
    rx_buf2: [u8; RX_BUF2_LEN],
    tx_hd: TxHd,
    tx_pol: TxPolicyTbl,
    tx_buf: [u8; DMA_TX_LEN],
    #[cfg(feature = "wifi-ht")]
    pool: [ampdu::Pool; 2],
}

const _: () = assert!(offset_of!(WifiDmaMem, tx_buf).is_multiple_of(align_of::<u32>()));

struct WifiDmaCell(UnsafeCell<MaybeUninit<WifiDmaMem>>);
unsafe impl Sync for WifiDmaCell {}

#[unsafe(link_section = ".wifi_ram")]
static WIFI_DMA: WifiDmaCell = WifiDmaCell(UnsafeCell::new(MaybeUninit::uninit()));

#[inline]
fn fence_before_dma() {
    compiler_fence(Ordering::SeqCst);
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("fence w, o", options(nostack, preserves_flags));
    }
}

#[inline]
fn dma_base() -> Result<u32, Error> {
    // SRAM_CFG3 assigns the top of WRAM to radio exchange memory. Do not
    // change the partition: another radio may already be using it.
    use pac::glb::vals::ExchangeMemory;
    let kib = match pac::GLB.sram_cfg3().read().em_sel() {
        ExchangeMemory::EM_0K => 160,
        ExchangeMemory::EM_32K => 128,
        ExchangeMemory::EM_64K => 96,
        _ => return Err(Error::InvalidDmaMemory),
    };
    let raw = WIFI_DMA.0.get() as usize as u32;
    let uncached = if (raw & 0xF000_0000) == 0x6000_0000 {
        raw & !0x4000_0000
    } else {
        raw
    };
    let end = uncached
        .checked_add(size_of::<WifiDmaMem>() as u32)
        .ok_or(Error::InvalidDmaMemory)?;
    if !uncached.is_multiple_of(align_of::<WifiDmaMem>() as u32)
        || uncached < WRAM_UNCACHED_START
        || end > WRAM_UNCACHED_START + kib * 1024
    {
        return Err(Error::InvalidDmaMemory);
    }
    Ok(uncached)
}

#[inline]
fn fence_after_dma() {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("fence i, r", options(nostack, preserves_flags));
    }
    compiler_fence(Ordering::SeqCst);
}

#[inline]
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

struct RxRing {
    start: u32,
    end: u32,
    rd: u32,
    is_buf2: bool,
}

impl RxRing {
    #[inline]
    fn read_wr(&self) -> u32 {
        if self.is_buf2 {
            pac::WIFI.rx_buf2_wr().read()
        } else {
            pac::WIFI.rx_buf1_wr().read()
        }
    }

    #[inline]
    fn write_rd(&mut self, val: u32) {
        self.rd = val;
        if self.is_buf2 {
            pac::WIFI.rx_buf2_rd().write_value(val);
        } else {
            pac::WIFI.rx_buf1_rd().write_value(val);
        }
    }

    fn reset_hw(&mut self) {
        self.rd = self.start;
        if self.is_buf2 {
            pac::WIFI.rx_buf2_start().write_value(self.start);
            pac::WIFI.rx_buf2_end().write_value(self.end - 4);
            pac::WIFI.rx_buf2_rd().write_value(self.start);
            pac::WIFI.rx_buf2_wr().write_value(self.start);
        } else {
            pac::WIFI.rx_buf1_start().write_value(self.start);
            pac::WIFI.rx_buf1_end().write_value(self.end - 4);
            pac::WIFI.rx_buf1_rd().write_value(self.start);
            pac::WIFI.rx_buf1_wr().write_value(self.start);
        }
    }

    fn drain(&mut self) {
        let wr = self.read_wr();
        self.write_rd(wr);
    }

    fn poll_raw(&mut self, out: &mut [u8]) -> Option<(usize, usize, i8, u8, RxStatus)> {
        let wr = self.read_wr();
        if self.rd == wr {
            return None;
        }

        fence_after_dma();

        if !self.is_buf2 {
            let read = self.rd & 0x7fff_ffff;
            let write = wr & 0x7fff_ffff;
            let free = if write > read {
                (self.end - self.start).saturating_sub(write - read)
            } else {
                read - write
            };
            // Low headroom is a pressure sample, not proof of an overrun.
            if free < RXDESC_SIZE + 20 + 1600 {
                RX_NEAR_FULL.fetch_add(1, Ordering::Relaxed);
            }
        }
        // Hardware skips the tail if fewer than 156 bytes (sizeof(rxdesc)) remain before end.
        let mut rd_addr = self.rd & 0x7FFF_FFFF;
        let mut wrap_bit = self.rd & 0x8000_0000;
        if self.end.saturating_sub(rd_addr) < RXDESC_SIZE {
            if self.start < rd_addr {
                wrap_bit ^= 0x8000_0000;
            }
            rd_addr = self.start;
            self.rd = wrap_bit | rd_addr;
        }

        if (rd_addr & 3) != 0 || rd_addr < self.start || rd_addr > self.end - RXDESC_SIZE {
            RX_RESYNCS.fetch_add(1, Ordering::Relaxed);
            self.write_rd(wr);
            return None;
        }

        let hd_ptr = core::ptr::with_exposed_provenance::<RxHd>(rd_addr as usize + RX_HD_OFFSET);
        let pattern = unsafe { core::ptr::addr_of!((*hd_ptr).upatternrx).read_volatile() };
        if pattern != RX_HD_PATTERN {
            RX_RESYNCS.fetch_add(1, Ordering::Relaxed);
            self.write_rd(wr);
            return None;
        }

        let first_pbd = unsafe { core::ptr::addr_of!((*hd_ptr).first_pbd_ptr).read_volatile() };
        let frmlen = unsafe { core::ptr::addr_of!((*hd_ptr).frmlen).read_volatile() } as usize;
        let rssi1 = unsafe {
            core::ptr::addr_of!((*hd_ptr).rx_vec_1)
                .cast::<i8>()
                .add(5)
                .read_volatile()
        };

        // Walk the rx_pbd chain (port of rxl_go_to_last_rbd): copy payload segments without
        // pulling ring headers across wrap boundaries, and compute the exact next read pointer.
        let mut copied = 0usize;
        let target_len = frmlen.min(out.len());
        let mut pbd_addr = first_pbd;
        let mut last_end: Option<u32> = None;

        for _ in 0..16 {
            if pbd_addr == 0
                || (pbd_addr & 3) != 0
                || pbd_addr < self.start
                || pbd_addr > self.end - 20
            {
                break;
            }
            let pbd = core::ptr::with_exposed_provenance::<RxPbd>(pbd_addr as usize);
            let seg_start = unsafe { core::ptr::addr_of!((*pbd).datastartptr).read_volatile() };
            let seg_end = unsafe { core::ptr::addr_of!((*pbd).dataendptr).read_volatile() };
            let bufstat = unsafe { core::ptr::addr_of!((*pbd).bufstatinfo).read_volatile() };
            let next_pbd = unsafe { core::ptr::addr_of!((*pbd).next).read_volatile() };

            if seg_start >= self.start && seg_end >= seg_start && seg_end < self.end {
                last_end = Some(seg_end);
                let seg_len = (seg_end - seg_start + 1) as usize;
                let take = seg_len.min(target_len.saturating_sub(copied));
                // Each PBD is bounded by the ring but can start or end in
                // the middle of a word. Never read beyond this segment.
                let src = core::ptr::with_exposed_provenance::<u8>(seg_start as usize);
                let mut i = 0;
                while i < take && !(seg_start as usize + i).is_multiple_of(4) {
                    out[copied + i] = unsafe { src.add(i).read_volatile() };
                    i += 1;
                }
                let dst = out[copied + i..copied + take].as_mut_ptr().cast::<u32>();
                if dst.is_aligned() {
                    // SAFETY: the prefix aligned src, and the bounded output
                    // slice covers exactly the remaining segment.
                    let words = (take - i) / 4;
                    for j in 0..words {
                        unsafe {
                            dst.add(j)
                                .write(src.add(i + j * 4).cast::<u32>().read_volatile())
                        };
                    }
                    i += words * 4;
                } else {
                    while i + 4 <= take {
                        let word = unsafe { src.add(i).cast::<u32>().read_volatile() };
                        out[copied + i..copied + i + 4].copy_from_slice(&word.to_ne_bytes());
                        i += 4;
                    }
                }
                while i < take {
                    out[copied + i] = unsafe { src.add(i).read_volatile() };
                    i += 1;
                }
                copied += take;
            }
            if (bufstat & 1) != 0 {
                break;
            }
            pbd_addr = next_pbd;
        }

        let mut next_rd_addr = match last_end {
            Some(end_byte) => (end_byte & !3).wrapping_add(4),
            None => rd_addr.wrapping_add(RXDESC_SIZE),
        };
        if next_rd_addr >= self.end || next_rd_addr < self.start {
            next_rd_addr = self.start;
        }
        if next_rd_addr < rd_addr {
            wrap_bit ^= 0x8000_0000;
        }
        // stats_rx_packets_update: RX vector 1 low nibble is FORMAT_MOD.
        let format = unsafe {
            core::ptr::addr_of!((*hd_ptr).rx_vec_1)
                .cast::<u8>()
                .read_volatile()
        } & 15;
        let status = RxStatus(unsafe { core::ptr::addr_of!((*hd_ptr).statinfo).read_volatile() });
        self.write_rd(wrap_bit | next_rd_addr);

        Some((copied, frmlen, rssi1, format, status))
    }
}

/// Pure-Rust BL616/BL618 2.4 GHz Wi-Fi driver (passive scan + active TX/STA/Ethernet bridge).
///
/// Created via [`crate::wb::Wb::into_wifi`] or [`crate::wb::Wb::into_wifi_ble`].
pub struct Wifi<'d> {
    cal: CalSummary,
    ble_coex: bool,
    _marker: PhantomData<&'d mut WB>,
    rx1: RxRing,
    rx2: RxRing,
    #[cfg(feature = "wifi-ht")]
    amsdu: Option<&'static mut TxStorage>,
    #[cfg(feature = "wifi-ht")]
    rate_control: RateControl,
    #[cfg(feature = "wifi-ht")]
    batch: ampdu::Batch,
    ac1: Ac1,
    tx_hd_addr: u32,
    tx_pol_addr: u32,
    tx_buf_addr: u32,
    channel: u8,
    mac: [u8; 6],
    bssid: [u8; 6],
    seq_num: u16,
    data_rate: u32,
    #[cfg(feature = "wifi-ht")]
    mode: Mode,
    #[cfg(feature = "wifi-ht")]
    qos_seq: u16,
    #[cfg(feature = "wifi-ht")]
    ba: ba::Rx,
    #[cfg(all(feature = "embassy", feature = "wifi-net"))]
    dtim: Option<Dtim>,
    last_rx_us: u64,
    associated: bool,
    irqs: Irqs,
    #[cfg(feature = "wifi-net")]
    ccmp: Option<crate::wifi_wpa2::CcmpSession>,
    #[cfg(feature = "wifi-wpa3")]
    igtk: Option<crate::wifi_wpa3::IgtkSession>,
    #[cfg(feature = "wifi-wpa3")]
    pmf: bool,
    #[cfg(feature = "wifi-net")]
    crypto: crate::wifi_wpa2::WifiCrypto<'d>,
}

// Null Data frame control: ToDS and the station's Power Management bit.
#[repr(u8)]
enum StationPower {
    Awake = 0x01,
    #[cfg(all(feature = "embassy", feature = "wifi-net"))]
    BufferAtAp = 0x11,
}

impl<'d> Wifi<'d> {
    /// Load Wi-Fi PHY + AGC microcode and initialize NXMAC in passive monitor mode on channel 1.
    ///
    /// Called by [`crate::wb::Wb`] after RF front-end calibration and PTA policy setup.
    pub(crate) fn new_from_wb(cal: CalSummary, ble_coex: bool) -> Result<Self, Error> {
        let base = dma_base()?;
        let rx1_start = base + offset_of!(WifiDmaMem, rx_buf1) as u32;
        let rx1_end = rx1_start + RX_BUF1_LEN as u32;
        let rx2_start = base + offset_of!(WifiDmaMem, rx_buf2) as u32;
        let rx2_end = rx2_start + RX_BUF2_LEN as u32;
        let tx_hd_addr = base + offset_of!(WifiDmaMem, tx_hd) as u32;
        let tx_pol_addr = base + offset_of!(WifiDmaMem, tx_pol) as u32;
        let tx_buf_addr = base + offset_of!(WifiDmaMem, tx_buf) as u32;

        // 1. Ungate Wi-Fi AHB clock (GLB_CGEN_CFG2 bit 4) and release Wi-Fi reset (GLB_SWRST_CFG0 bit 4).
        rf::mmio_rmw(0x2000_0588, !0x10, 0x10);
        rf::mmio_rmw(0x2000_0540, !0x10, 0x10);
        rf::delay_us(5);
        rf::mmio_rmw(0x2000_0540, !0x10, 0x00);
        rf::delay_us(5);

        // Complete rf_pri_init + modem_init_core tail (RF FSM, Wi-Fi DFE, RF-to-PHY bridge, RC2 timing).
        rf::mmio_rmw(0x2000_1220, 0xF3FF_E61C, 0x0800_0000);
        rf::mmio_rmw(0x2000_102C, 0xFFFF_FFFF, 0x0000_0006);
        rf::mmio_rmw(0x2000_102C, 0xFFFF_FFFF, 0x0000_4021);
        rf::mmio_rmw(0x2000_163C, 0xFFFF_FFFF, 0x0000_8080);
        rf::mmio_rmw(0x2000_1220, 0xFFFF_F9FF, 0x0000_0000);
        for &(addr, pres, set) in MODEM_INIT_CORE_TAIL {
            rf::mmio_rmw(addr, pres, set);
        }

        // 2. Zero WRAM RX rings and initialize RivieraWaves NXMAC (before phy_init so dma_sw_rst
        //    does not wipe 0x24B0_0700 / 0x24B0_0310 written by phy_init/bba_init).
        unsafe {
            core::ptr::write_bytes(
                core::ptr::with_exposed_provenance_mut::<u8>(rx1_start as usize),
                0,
                RX_BUF1_LEN,
            );
            core::ptr::write_bytes(
                core::ptr::with_exposed_provenance_mut::<u8>(rx2_start as usize),
                0,
                RX_BUF2_LEN,
            );
        }

        machw_init_monitor(rx1_start, rx1_end, rx2_start, rx2_end)?;

        // 3. Wi-Fi PHY + AGC microcode init (after NXMAC reset, matching macsw startup order).
        phy_init();

        let default_mac = [0x02, 0xB1, 0x61, 0x60, 0x00, 0x01];
        let mut wifi = Self {
            cal,
            ble_coex,
            _marker: PhantomData,
            rx1: RxRing {
                start: rx1_start,
                end: rx1_end,
                rd: rx1_start,
                is_buf2: false,
            },
            rx2: RxRing {
                start: rx2_start,
                end: rx2_end,
                rd: rx2_start,
                is_buf2: true,
            },
            #[cfg(feature = "wifi-ht")]
            amsdu: None,
            #[cfg(feature = "wifi-ht")]
            rate_control: RateControl::new(),
            #[cfg(feature = "wifi-ht")]
            batch: ampdu::Batch::new(base + offset_of!(WifiDmaMem, pool) as u32),
            ac1: Ac1::Idle,
            tx_hd_addr,
            tx_pol_addr,
            tx_buf_addr,
            channel: 1,
            mac: default_mac,
            bssid: [0; 6],
            seq_num: 1,
            data_rate: RATE_24M_OFDM,
            #[cfg(feature = "wifi-ht")]
            mode: Mode::Legacy,
            #[cfg(feature = "wifi-ht")]
            qos_seq: 0,
            #[cfg(feature = "wifi-ht")]
            ba: ba::Rx::default(),
            #[cfg(all(feature = "embassy", feature = "wifi-net"))]
            dtim: None,
            last_rx_us: mtime_now_us(),
            associated: false,
            irqs: Irqs::Disabled,
            #[cfg(feature = "wifi-net")]
            ccmp: None,
            #[cfg(feature = "wifi-wpa3")]
            igtk: None,
            #[cfg(feature = "wifi-wpa3")]
            pmf: false,
            #[cfg(feature = "wifi-net")]
            crypto: crate::wifi_wpa2::WifiCrypto::Soft,
        };
        wifi.set_mac_address(default_mac);
        wifi.set_channel(1)?;
        Ok(wifi)
    }

    /// Attach BL616 `SEC_ENG` hardware crypto engines (AES, SHA, and PKA under `wifi-wpa3`)
    /// to accelerate WPA2/WPA3 handshakes and CCMP data protection.
    #[cfg(feature = "wifi-net")]
    pub fn with_hw_crypto(
        mut self,
        aes: crate::crypto::Aes<'d>,
        sha: crate::crypto::Sha256<'d>,
        #[cfg(feature = "wifi-wpa3")] pka: crate::pka::Pka<'d>,
    ) -> Self {
        self.crypto = crate::wifi_wpa2::WifiCrypto::Hw {
            aes,
            sha,
            #[cfg(feature = "wifi-wpa3")]
            pka,
        };
        self
    }

    /// Use the shared `SEC_ENG` hardware crypto hub installed via [`crate::crypto::install_shared`]
    /// (allows Wi-Fi and BLE to share hardware crypto safely under coexistence).
    #[cfg(feature = "wifi-net")]
    pub fn with_shared_crypto(mut self) -> Self {
        self.crypto = crate::wifi_wpa2::WifiCrypto::Shared;
        self
    }

    /// Set the primary 802.11 TX rate used for Data frames (e.g., [`RATE_24M_OFDM`],
    /// [`RATE_54M_OFDM`], [`RATE_6M_OFDM`]). Unacked unicast Data frames automatically retry
    /// once at [`RATE_6M_OFDM`]. Negotiated HT/HE uses adaptive MCS instead.
    pub fn set_data_rate(&mut self, rate_code: u32) {
        self.data_rate = rate_code;
    }

    /// Milliseconds elapsed since the last valid Beacon or Data frame received from our BSSID.
    pub fn ms_since_last_rx(&self) -> u32 {
        (mtime_now_us().wrapping_sub(self.last_rx_us) / 1000) as u32
    }

    /// True if associated and a valid frame from our BSSID was heard within `max_idle_ms`.
    pub fn is_link_alive(&self, max_idle_ms: u32) -> bool {
        self.associated && self.ms_since_last_rx() <= max_idle_ms
    }

    /// Transmit an 802.11 Null Data frame (`fc0 = 0x48, ToDS = 1`) to the associated AP to keep
    /// the AP's station inactivity timer alive.
    pub fn send_null_data(&mut self) -> Result<bool, Error> {
        self.send_null(StationPower::Awake)
    }

    #[cfg(all(feature = "embassy", feature = "wifi-net"))]
    fn wake_station(&mut self) {
        if machw_set_state(3).is_err() || !self.send_null_data().unwrap_or(false) {
            self.reset_link();
        }
    }

    fn send_null(&mut self, power: StationPower) -> Result<bool, Error> {
        if !self.associated {
            return Ok(false);
        }
        let mut frame = [0u8; 24];
        frame[0] = 0x48; // Null Data (type=2, subtype=4)
        frame[1] = power as u8;
        frame[4..10].copy_from_slice(&self.bssid);
        frame[10..16].copy_from_slice(&self.mac);
        frame[16..22].copy_from_slice(&self.bssid);
        let seq = self.next_seq_ctrl();
        frame[22..24].copy_from_slice(&seq);
        let acked = self.send_raw_80211(&frame, RATE_6M_OFDM)?;
        if acked {
            self.last_rx_us = mtime_now_us();
        }
        Ok(acked)
    }

    /// Enable RX wakeups on CLIC IRQ 70 (`WIFI`) via the Wi-Fi INTC
    /// (`0x2491_0010`/`0x2491_0014`, matching `intc_init` in `libmacsw`).
    pub fn enable_irq(
        &mut self,
        _irq: impl Binding<crate::interrupt::typelevel::WIFI, InterruptHandler>,
    ) {
        pac::WIFI.txrx_int_ack().write_value(0xFFFF_FFFF);
        pac::WIFI.gen_int_ack().write_value(0xFFFF_FFFF);
        if self.irqs == Irqs::Disabled {
            self.irqs = Irqs::Rx;
        }
        pac::WIFI.txrx_int_enable().write_value(self.irqs.mask());
        // Unmask NXMAC TX/RX/GEN lines in Wi-Fi INTC (0x2491_0010/14) so they route to CLIC IRQ 70.
        rf::mmio_write(0x2491_0010, 0xFF00_0000);
        rf::mmio_write(0x2491_0014, 0x2010_0500);
        unsafe { crate::interrupt::typelevel::WIFI::enable() };
    }

    /// True if the station is currently associated with an AP.
    pub fn is_associated(&self) -> bool {
        self.associated
    }

    /// Execute `f` while NXMAC is in IDLE state, restoring ACTIVE afterwards if it was ACTIVE.
    fn with_mac_idle<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let was_active = (pac::WIFI.state_cntrl().read() & 0xF) == 3;
        if was_active {
            let _ = machw_set_state(0);
        }
        let res = f(self);
        if was_active {
            let _ = machw_set_state(3);
        }
        res
    }

    fn reset_link(&mut self) {
        #[cfg(all(feature = "embassy", feature = "wifi-net"))]
        {
            self.dtim = None;
        }
        // Finish hardware ownership but never retry after a disconnect.
        if let Some(tx) = self.ac1.take_single() {
            let _ = self.wait_tx(tx.started);
        }
        #[cfg(feature = "wifi-ht")]
        {
            let _ = self.retire_batch(false);
            self.rate_control = RateControl::new();
            self.batch.reset();
            self.discard_held();
            self.reset_peer();
        }
        #[cfg(feature = "wifi-net")]
        {
            self.ccmp = None;
        }
        #[cfg(feature = "wifi-wpa3")]
        {
            self.igtk = None;
            self.pmf = false;
        }
        self.associated = false;
    }

    /// Program the station MAC address in IDLE. A change drops the association.
    pub fn set_mac_address(&mut self, mac: [u8; 6]) {
        if self.mac != mac {
            self.reset_link();
        }
        self.with_mac_idle(|w| {
            w.mac = mac;
            let lo = u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]);
            let hi = u32::from_le_bytes([mac[4], mac[5], 0, 0]);
            pac::WIFI.mac_addr_lo().write_value(lo);
            pac::WIFI.mac_addr_hi().write_value(hi);
        });
    }

    /// Current station MAC address.
    pub fn mac_address(&self) -> [u8; 6] {
        self.mac
    }

    /// Program the target BSSID into `NXMAC_BSSID_LO/HI` (in IDLE state).
    pub fn set_bssid(&mut self, bssid: [u8; 6]) {
        if self.bssid != bssid {
            self.reset_link();
        }
        self.with_mac_idle(|w| {
            w.bssid = bssid;
            let lo = u32::from_le_bytes([bssid[0], bssid[1], bssid[2], bssid[3]]);
            let hi = u32::from_le_bytes([bssid[4], bssid[5], 0, 0]);
            pac::WIFI.bssid_lo().write_value(lo);
            pac::WIFI.bssid_hi().write_value(hi);
        });
    }

    /// Switch NXMAC into active infrastructure STA mode (matches `mm_hw_info_set` +
    /// `rxl_hwdesc_monitor(0)`): preserves PHY mode bits 16:14, clears only monitor auto-response
    /// disable bits (`0x0700`), sets BSS type = infrastructure (`bit 0 = 1, bit 1 = 0`), sets
    /// STA RX filter (`0x3503_858C`), and programs 802.11 BE EDCA defaults on AC1.
    pub fn set_sta_mode(&mut self) {
        self.reset_link();
        self.with_mac_idle(|w| {
            pac::WIFI.mac_cntrl_1().modify(|v| {
                *v = (*v & !0x0000_0702) | 0x0000_0001;
            });
            pac::WIFI.bss_addr_mask_lo().write_value(0);
            pac::WIFI.bss_addr_mask_hi().write_value(0);
            pac::WIFI.rx_cntrl().write_value(0x3503_858C);
            // rxl_hwdesc_monitor(0) -> rxl_hwdesc_init: clear monitor bits and reset both RX rings.
            rf::mmio_rmw(0x24B0_0324, !(1 << 10), 0);
            rf::mmio_rmw(0x24B0_010C, !(1 << 19), 0);
            w.rx1.reset_hw();
            w.rx2.reset_hw();
            // Standard 802.11 BE EDCA parameters: AIFSN=3, CWmin=4 (15), CWmax=10 (1023), TXOP=0.
            pac::WIFI.edca_ac1().write_value(0x0000_0A43);
        });
    }

    /// Switch NXMAC back into passive monitor mode (disables all hardware auto-responses,
    /// accepts all frames, and invalidates any active STA association).
    pub fn set_monitor_mode(&mut self) {
        self.reset_link();
        self.with_mac_idle(|w| {
            pac::WIFI
                .mac_cntrl_1()
                .modify(|v| *v = (*v & 0xFFFE_3FFF) | 0x0000_E700);
            pac::WIFI.rx_cntrl().write_value(0x7FFF_FFDE);
            rf::mmio_rmw(0x24B0_0324, !(1 << 10), 1 << 10);
            rf::mmio_rmw(0x24B0_010C, !(1 << 19), 1 << 19);
            w.rx1.reset_hw();
            w.rx2.reset_hw();
        });
    }

    /// RF calibration summary from `Wb::initialize`.
    #[inline]
    pub fn cal_summary(&self) -> CalSummary {
        self.cal
    }

    /// Tune the Wi-Fi PHY and RF LO to a 2.4 GHz 20 MHz channel (`1..=13`), discarding any
    /// frames buffered in the RX rings from the previous channel.
    pub fn set_channel(&mut self, ch: u8) -> Result<(), Error> {
        if !(1..=13).contains(&ch) {
            return Err(Error::InvalidChannel);
        }
        if self.channel != ch {
            self.reset_link();
        }
        let freq_mhz = 2412u16 + 5 * u16::from(ch - 1);
        machw_set_state(0)?; // IDLE before retune
        // Discard any frames buffered on the previous channel while MAC is idle.
        self.rx1.drain();
        self.rx2.drain();
        phy_hw_set_channel_20m(freq_mhz);
        if self.ble_coex {
            rf::apply_ble_modem_tuning();
        }
        machw_set_state(3)?; // ACTIVE
        self.channel = ch;
        Ok(())
    }

    /// Current 2.4 GHz channel (`1..=13`).
    pub fn channel(&self) -> u8 {
        self.channel
    }

    fn next_seq_ctrl(&mut self) -> [u8; 2] {
        let seq = self.seq_num & 0x0FFF;
        self.seq_num = self.seq_num.wrapping_add(1) & 0x0FFF;
        (seq << 4).to_le_bytes()
    }

    /// Pop one received 802.11 MPDU from the WRAM circular RX rings (`RX_BUF1` or `RX_BUF2`) into `out`.
    /// Returns `Some((copied_len, total_frmlen, rssi_dbm))` if a valid frame was dequeued.
    pub fn poll_rx_raw(&mut self, out: &mut [u8]) -> Option<(usize, usize, i8)> {
        self.poll_mpdu(out)
            .map(|(copied, len, rssi, _, _)| (copied, len, rssi))
    }

    fn poll_mpdu(&mut self, out: &mut [u8]) -> Option<(usize, usize, i8, u8, RxStatus)> {
        #[cfg(feature = "wifi-ht")]
        if matches!(self.ac1, Ac1::Aggregate(_)) {
            return self.rx1.poll_raw(out);
        }
        self.rx1.poll_raw(out).or_else(|| self.rx2.poll_raw(out))
    }

    /// Transmit a raw 802.11 MPDU (without 4-byte FCS; NXMAC appends FCS) on the `AC1` (BE) queue.
    ///
    /// Returns `Ok(true)` if the hardware reported `frmSuccessfulTx` (for unicast frames, this
    /// proves the peer AP replied with an 802.11 ACK), or `Ok(false)` if retries were exhausted.
    pub fn send_raw_80211(&mut self, frame: &[u8], rate_code: u32) -> Result<bool, Error> {
        self.drain_ac1()?;
        let tx = self.start_frame(frame, rate_code, TxKind::Raw)?;
        Ok(self.wait_tx(tx.started)?.acked)
    }

    fn drain_ac1(&mut self) -> Result<(), Error> {
        #[cfg(feature = "wifi-ht")]
        {
            self.flush_batch()?;
            self.complete_batch()?;
        }
        self.finish_data()?;
        Ok(())
    }

    fn wait_idle(&self) -> Result<(), Error> {
        // Wait briefly for AC1/BE channel to be idle (bits 9:8 != 2 active).
        let wait_start = mtime_now_us();
        while ((pac::WIFI.dma_status_2().read() >> 8) & 0x3) == 2 {
            if mtime_now_us().wrapping_sub(wait_start) > 20_000 {
                return Err(Error::TxTimeout);
            }
            core::hint::spin_loop();
        }

        Ok(())
    }

    #[cfg(feature = "wifi-net")]
    fn ingress_pending(&self) -> bool {
        if self.rx1.read_wr() != self.rx1.rd {
            return true;
        }
        #[cfg(feature = "wifi-ht")]
        if matches!(self.ac1, Ac1::Aggregate(_)) {
            return false;
        }
        self.rx2.read_wr() != self.rx2.rd
    }

    #[cfg(feature = "wifi-net")]
    fn submit(&mut self, frame: &[u8], kind: TxKind) -> Result<(), Error> {
        #[cfg(feature = "wifi-ht")]
        if self.queue_mpdu(frame, kind)? {
            return Ok(());
        }
        self.drain_ac1()?;
        self.ac1 = Ac1::Single(self.start_frame(frame, self.tx_rate(), kind)?);
        Ok(())
    }

    fn start_frame(
        &mut self,
        frame: &[u8],
        rate_code: u32,
        kind: TxKind,
    ) -> Result<InFlight, Error> {
        let limit = match kind {
            TxKind::Raw | TxKind::Single => TX_BUF_LEN,
            #[cfg(feature = "wifi-ht")]
            TxKind::Aggregate => DMA_TX_LEN,
        };
        if !(10..=limit).contains(&frame.len()) {
            return Err(Error::InvalidFrame);
        }
        self.wait_idle()?;
        // SAFETY: wait_idle returned the slot, the length was checked above,
        // and tx_buf follows the word-sized TX descriptor and policy.
        let dst = core::ptr::with_exposed_provenance_mut(self.tx_buf_addr as usize);
        unsafe { write_tx_payload(dst, frame) };

        Ok(self.kick(frame.len(), frame[4] & 1 == 0, rate_code, kind))
    }

    fn tx_policy(&self, rate_code: u32, cipher: bool) -> TxPolicyTbl {
        // me_update_buffer_control_slow: antenna 0, HE-SIG-A color in 25:20.
        let phy2 = 1u32;
        #[cfg(feature = "wifi-he")]
        let phy2 = match self.mode {
            Mode::He20 {
                color: BssColor::Enabled { color, .. },
                ..
            } if (rate_code >> 11) & 7 == 5 => phy2 | (u32::from(color) << 20),
            _ => phy2,
        };
        let he = (rate_code >> 11) & 7 == 5;
        #[cfg(feature = "wifi-he")]
        let fec = if he && matches!(self.mode, Mode::He20 { ldpc: true, .. }) {
            0x40
        } else {
            0
        };
        #[cfg(not(feature = "wifi-he"))]
        let fec = 0;
        // txl_hwdesc_config_post: 2x HE-LTF for either supported guard interval.
        TxPolicyTbl {
            upatterntx: TX_POL_PATTERN,
            phycntrlinfo1: fec,
            phycntrlinfo2: phy2,
            maccntrlinfo1: if cipher { 8 } else { 0 },
            maccntrlinfo2: 0xffff0704,
            ratecntrlinfo: [rate_code, 0, 0, 0],
            powercntrlinfo: [if he { 0x11010 } else { 0x1010 }, 0, 0, 0],
        }
    }

    fn kick(&mut self, len: usize, is_unicast: bool, rate_code: u32, kind: TxKind) -> InFlight {
        #[cfg(feature = "wifi-ht")]
        let cipher = !matches!(kind, TxKind::Raw)
            && self
                .ccmp
                .as_ref()
                .is_some_and(|s| matches!(s.pairwise, crate::wifi_wpa2::Pairwise::Nxmac));
        #[cfg(not(feature = "wifi-ht"))]
        let cipher = false;
        let pol = core::ptr::with_exposed_provenance_mut::<TxPolicyTbl>(self.tx_pol_addr as usize);
        unsafe {
            pol.write_volatile(self.tx_policy(rate_code, cipher));
        }

        // Normal ACK (bit 9 = 0x200) for unicast addr1, No ACK for broadcast/multicast.
        let macctrl1 = if is_unicast { 0x0000_0200 } else { 0 };

        let hd = core::ptr::with_exposed_provenance_mut::<TxHd>(self.tx_hd_addr as usize);
        unsafe {
            core::ptr::addr_of_mut!((*hd).upatterntx).write_volatile(TX_HD_PATTERN);
            core::ptr::addr_of_mut!((*hd).nextfrmexseq_ptr).write_volatile(0);
            core::ptr::addr_of_mut!((*hd).nextmpdudesc_ptr).write_volatile(0);
            core::ptr::addr_of_mut!((*hd).first_pbd_ptr).write_volatile(0);
            core::ptr::addr_of_mut!((*hd).datastartptr).write_volatile(self.tx_buf_addr);
            core::ptr::addr_of_mut!((*hd).dataendptr)
                .write_volatile(self.tx_buf_addr + (len as u32) - 1);
            core::ptr::addr_of_mut!((*hd).frmlen)
                .write_volatile((len + 4 + if cipher { 8 } else { 0 }) as u32);
            core::ptr::addr_of_mut!((*hd).frmlifetime).write_volatile(0);
            core::ptr::addr_of_mut!((*hd).phyctrlinfo).write_volatile(0);
            core::ptr::addr_of_mut!((*hd).policyentryaddr).write_volatile(self.tx_pol_addr);
            core::ptr::addr_of_mut!((*hd).optlen).write_volatile([0; 3]);
            core::ptr::addr_of_mut!((*hd).macctrlinfo1).write_volatile(macctrl1);
            core::ptr::addr_of_mut!((*hd).macctrlinfo2).write_volatile(1 << 8);
            core::ptr::addr_of_mut!((*hd).statinfo).write_volatile(0);
            core::ptr::addr_of_mut!((*hd).mediumtimeused).write_volatile(0);
        }

        InFlight {
            started: self.submit_ac1(self.tx_hd_addr),
            rate: rate_code,
            kind,
            unicast: is_unicast,
            len,
        }
    }

    /// Publish a complete descriptor chain to AC1 and start its timeout.
    #[inline]
    fn submit_ac1(&mut self, head: u32) -> u64 {
        debug_assert!(matches!(self.ac1, Ac1::Idle));
        fence_before_dma();
        pac::WIFI.tx_ac1_head_ptr().write_value(head);
        pac::WIFI.dma_cntrl_set().write_value(0x0000_0400);
        mtime_now_us()
    }

    fn wait_tx(&mut self, tx_start: u64) -> Result<Completion, Error> {
        self.wait_descriptor(self.tx_hd_addr, tx_start)
    }

    fn wait_descriptor(&self, addr: u32, tx_start: u64) -> Result<Completion, Error> {
        let hd = core::ptr::with_exposed_provenance::<TxHd>(addr as usize);
        loop {
            let stat = unsafe { core::ptr::addr_of!((*hd).statinfo).read_volatile() };
            fence_after_dma();
            if (stat & TX_STAT_DONE) != 0 {
                return Ok(Completion {
                    acked: stat & TX_STAT_SUCCESS != 0,
                    #[cfg(feature = "wifi-ht")]
                    retries: (stat >> 8) as u8, // NUM_MPDU_RETRIES
                });
            }
            if mtime_now_us().wrapping_sub(tx_start) > TX_TIMEOUT_US {
                // Halt AC1 cleanly (txl_cntrl_halt_ac(1)) so DMA no longer owns tx_hd/tx_buf.
                pac::WIFI.dma_cntrl_set().write_value(0x0002_0000);
                let halt_start = mtime_now_us();
                while ((pac::WIFI.dma_status_2().read() >> 8) & 0x3) != 0 {
                    if mtime_now_us().wrapping_sub(halt_start) > 10_000 {
                        break;
                    }
                    core::hint::spin_loop();
                }
                pac::WIFI.dma_cntrl_clear().write_value(0x0002_0000);
                return Err(Error::TxTimeout);
            }
            core::hint::spin_loop();
        }
    }

    /// Send an active 802.11 Probe Request on `channel` to `bssid` (or broadcast) for `ssid` and
    /// wait up to `timeout_ms` for a unicast Probe Response (`fc0 == 0x50`) addressed to `self.mac`.
    ///
    /// Returns `Ok((tx_acked, Option<ApInfo>))`.
    pub fn active_probe(
        &mut self,
        channel: u8,
        bssid: [u8; 6],
        ssid: &[u8],
        timeout_ms: u32,
    ) -> Result<(bool, Option<ApInfo>), Error> {
        self.set_channel(channel)?;
        self.set_bssid(bssid);
        self.set_sta_mode();
        // During active probe scanning, accept Probe Responses and management frames from any BSSID.
        self.with_mac_idle(|_| {
            pac::WIFI.rx_cntrl().write_value(0x7FFF_FFDE);
        });

        let ssid_len = ssid.len().min(32);
        let mut req = [0u8; 96];
        // Frame Control: Probe Request (type=0, subtype=4 -> 0x40, flags=0x00)
        req[0] = 0x40;
        req[1] = 0x00;
        // Duration = 0
        req[4..10].copy_from_slice(&bssid);
        req[10..16].copy_from_slice(&self.mac);
        req[16..22].copy_from_slice(&bssid);
        let seq = self.next_seq_ctrl();
        req[22..24].copy_from_slice(&seq);

        let mut pos = 24usize;
        // IE 0: SSID
        req[pos] = 0;
        req[pos + 1] = ssid_len as u8;
        req[pos + 2..pos + 2 + ssid_len].copy_from_slice(&ssid[..ssid_len]);
        pos += 2 + ssid_len;
        // IE 1: Supported Rates (1, 2, 5.5, 11, 6, 12, 24, 54 Mbps)
        req[pos] = 1;
        req[pos + 1] = SUPPORTED_RATES_IE.len() as u8;
        req[pos + 2..pos + 2 + SUPPORTED_RATES_IE.len()].copy_from_slice(&SUPPORTED_RATES_IE);
        pos += 2 + SUPPORTED_RATES_IE.len();

        let tx_acked = self.send_raw_80211(&req[..pos], RATE_1M_DSSS)?;

        let mut rx_buf = [0u8; 1600];
        let start_us = mtime_now_us();
        let dur_us = u64::from(timeout_ms).saturating_mul(1000);
        while mtime_now_us().wrapping_sub(start_us) < dur_us {
            if let Some((copied, frmlen, rssi)) = self.poll_rx_raw(&mut rx_buf) {
                if copied == frmlen
                    && copied >= 40
                    && (40..=1600).contains(&frmlen)
                    && rx_buf[0] == 0x50
                    && rx_buf[4..10] == self.mac
                    && let Some(ap) =
                        parse_beacon_or_probe_resp(&rx_buf[..copied - 4], channel, rssi)
                {
                    return Ok((tx_acked, Some(ap)));
                }
            } else {
                core::hint::spin_loop();
            }
        }
        Ok((tx_acked, None))
    }

    /// Perform 802.11 Open System Authentication and Association with `ap`, returning the assigned
    /// Association ID (AID) on success.
    pub fn connect_open(&mut self, ap: &ApInfo, timeout_ms: u32) -> Result<u16, Error> {
        let aid = self.auth_and_assoc(ap, None, timeout_ms)?;
        self.last_rx_us = mtime_now_us();
        self.associated = true;
        Ok(aid)
    }

    fn auth_and_assoc(
        &mut self,
        ap: &ApInfo,
        rsn_ie: Option<&[u8]>,
        timeout_ms: u32,
    ) -> Result<u16, Error> {
        self.reset_link();
        self.set_channel(ap.channel)?;
        self.set_bssid(ap.bssid);
        self.set_sta_mode();

        // 1. Open System Authentication (algo=0, seq=1, status=0)
        let mut auth = [0u8; 30];
        auth[0] = 0xB0; // Auth
        auth[4..10].copy_from_slice(&ap.bssid);
        auth[10..16].copy_from_slice(&self.mac);
        auth[16..22].copy_from_slice(&ap.bssid);
        let seq = self.next_seq_ctrl();
        auth[22..24].copy_from_slice(&seq);
        auth[24..26].copy_from_slice(&0u16.to_le_bytes()); // Open System
        auth[26..28].copy_from_slice(&1u16.to_le_bytes()); // Auth Seq 1
        auth[28..30].copy_from_slice(&0u16.to_le_bytes()); // Status 0

        if !self.send_raw_80211(&auth, RATE_1M_DSSS)? {
            return Err(Error::ConnectFailed);
        }

        let mut rx_buf = [0u8; 512];
        let start_us = mtime_now_us();
        let dur_us = u64::from(timeout_ms).saturating_mul(1000);
        let mut authed = false;
        while mtime_now_us().wrapping_sub(start_us) < dur_us {
            if let Some((copied, _, _)) = self.poll_rx_raw(&mut rx_buf) {
                if copied >= 34
                    && rx_buf[0] == 0xB0
                    && rx_buf[4..10] == self.mac
                    && rx_buf[10..16] == ap.bssid
                    && rx_buf[16..22] == ap.bssid
                {
                    let rx_seq = u16::from_le_bytes([rx_buf[26], rx_buf[27]]);
                    let status = u16::from_le_bytes([rx_buf[28], rx_buf[29]]);
                    if rx_seq == 2 && status == 0 {
                        authed = true;
                        break;
                    }
                    return Err(Error::ConnectFailed);
                }
            } else {
                core::hint::spin_loop();
            }
        }
        if !authed {
            return Err(Error::ConnectFailed);
        }

        // 2. Association Request
        self.assoc_with_rsn(ap, rsn_ie, None, timeout_ms)
    }

    fn assoc_with_rsn(
        &mut self,
        ap: &ApInfo,
        rsn_ie: Option<&[u8]>,
        rsnxe: Option<&[u8]>,
        timeout_ms: u32,
    ) -> Result<u16, Error> {
        let mut rx_buf = [0u8; 512];
        let dur_us = u64::from(timeout_ms).saturating_mul(1000);
        let ssid_len = usize::from(ap.ssid_len).min(32);
        let mut assoc = [0u8; 192];
        assoc[0] = 0x00; // Assoc Req
        assoc[4..10].copy_from_slice(&ap.bssid);
        assoc[10..16].copy_from_slice(&self.mac);
        assoc[16..22].copy_from_slice(&ap.bssid);
        let seq = self.next_seq_ctrl();
        assoc[22..24].copy_from_slice(&seq);
        // Capability Info (ESS=1, Privacy=1 if RSN, Short Preamble=1)
        let cap: u16 = if rsn_ie.is_some() { 0x0031 } else { 0x0021 };
        assoc[24..26].copy_from_slice(&cap.to_le_bytes());
        assoc[26..28].copy_from_slice(&10u16.to_le_bytes()); // Listen Interval = 10
        let mut pos = 28usize;
        assoc[pos] = 0;
        assoc[pos + 1] = ssid_len as u8;
        assoc[pos + 2..pos + 2 + ssid_len].copy_from_slice(&ap.ssid[..ssid_len]);
        pos += 2 + ssid_len;
        assoc[pos] = 1;
        assoc[pos + 1] = SUPPORTED_RATES_IE.len() as u8;
        assoc[pos + 2..pos + 2 + SUPPORTED_RATES_IE.len()].copy_from_slice(&SUPPORTED_RATES_IE);
        pos += 2 + SUPPORTED_RATES_IE.len();
        if let Some(ie) = rsn_ie {
            assoc[pos..pos + ie.len()].copy_from_slice(ie);
            pos += ie.len();
            if let Some(xe) = rsnxe {
                assoc[pos..pos + xe.len()].copy_from_slice(xe);
                pos += xe.len();
            }
        }

        #[cfg(feature = "wifi-ht")]
        if self.ba.enabled() && rsn_ie.is_some() {
            pos += ba::capabilities(&mut assoc[pos..]);
        }
        if !self.send_raw_80211(&assoc[..pos], RATE_1M_DSSS)? {
            return Err(Error::ConnectFailed);
        }

        let start_us = mtime_now_us();
        while mtime_now_us().wrapping_sub(start_us) < dur_us {
            if let Some((copied, _, _)) = self.poll_rx_raw(&mut rx_buf) {
                // Need 30-byte header + 4-byte FCS before slicing `[30..copied - 4]`.
                if copied >= 34
                    && rx_buf[0] == 0x10
                    && rx_buf[4..10] == self.mac
                    && rx_buf[10..16] == ap.bssid
                    && rx_buf[16..22] == ap.bssid
                {
                    let status = u16::from_le_bytes([rx_buf[26], rx_buf[27]]);
                    let aid = u16::from_le_bytes([rx_buf[28], rx_buf[29]]) & 0x3FFF;
                    if status == 0 {
                        #[cfg(feature = "wifi-ht")]
                        {
                            self.ba.clear();
                            let mode = if self.ba.enabled() && rsn_ie.is_some() {
                                ba::negotiated(&rx_buf[30..copied - 4])
                            } else {
                                Mode::Legacy
                            };
                            if mode != Mode::Legacy {
                                self.register_peer(aid, mode)?;
                            }
                            self.mode = mode;
                            self.update_bss(&rx_buf[30..copied - 4]);
                        }
                        return Ok(aid);
                    }
                    return Err(Error::ConnectFailed);
                }
            } else {
                core::hint::spin_loop();
            }
        }
        Err(Error::ConnectFailed)
    }

    /// Connect to a WPA2-PSK (AES-CCMP) access point: Open Auth, Assoc with RSN IE, 4-way
    /// EAPOL-Key handshake (PBKDF2-SHA1 PMK, PRF-384 PTK, RFC 3394 GTK unwrap), and install
    /// CCMP keys for subsequent data frames. HT/HE stations offload pairwise CCMP to NXMAC.
    ///
    /// Pass a fresh 32-byte random `snonce` (e.g., from [`crate::trng::Trng`]).
    #[cfg(feature = "wifi-net")]
    pub fn connect_wpa2(
        &mut self,
        ap: &ApInfo,
        passphrase: &[u8],
        snonce: [u8; 32],
        timeout_ms: u32,
    ) -> Result<u16, Error> {
        let result = self.join_wpa2(ap, passphrase, snonce, timeout_ms);
        // Even after successful association, any EAPOL step can fail.
        if result.is_err() {
            self.reset_link();
        }
        result
    }

    #[cfg(feature = "wifi-net")]
    fn join_wpa2(
        &mut self,
        ap: &ApInfo,
        passphrase: &[u8],
        snonce: [u8; 32],
        timeout_ms: u32,
    ) -> Result<u16, Error> {
        use crate::wifi_wpa2::{
            CIPHER_CCMP, CcmpSession, aes_key_unwrap, build_rsn_ie, derive_pmk, derive_ptk,
            eapol_key_mic, parse_gtk_kde, verify_eapol_key_mic,
        };

        self.reset_link();

        // Precompute PMK (PBKDF2-HMAC-SHA1, 4096 rounds) before associating so AP EAPOL timeout
        // does not fire while computing PBKDF2.
        let ssid_len = usize::from(ap.ssid_len).min(32);
        let pmk = crate::crypto::SecretBuf::new(
            derive_pmk(passphrase, &ap.ssid[..ssid_len], &mut self.crypto)
                .map_err(|_| Error::ConnectFailed)?,
        );
        if ap.spp_amsdu_required {
            return Err(Error::ConnectFailed);
        }
        let group_cipher = ap.rsn_group_cipher.unwrap_or(CIPHER_CCMP);
        let rsn_ie = build_rsn_ie(group_cipher);

        let aid = self.auth_and_assoc(ap, Some(&rsn_ie), timeout_ms)?;

        // 4-way EAPOL-Key handshake over unencrypted EtherType 0x888E Data frames.
        let mut eth_buf = [0u8; 512];
        let start_us = mtime_now_us();
        let dur_us = u64::from(timeout_ms).saturating_mul(1000);

        // Wait for EAPOL-Key Message 1 (Pairwise + Ack, no MIC)
        let mut msg1_replay = [0u8; 8];
        let mut anonce = [0u8; 32];
        let mut got_msg1 = false;
        while mtime_now_us().wrapping_sub(start_us) < dur_us {
            if let Some(n) = self.poll_rx_ethernet(&mut eth_buf) {
                // Ethernet II: dst[6] src[6] ethertype[2] eapol[...]
                if n >= 14 + 99
                    && eth_buf[12] == 0x88
                    && eth_buf[13] == 0x8E
                    && eth_buf[14 + 1] == 3 // EAPOL-Key
                    && eth_buf[14 + 4] == 2
                // RSN Key Descriptor
                {
                    let key_info = u16::from_be_bytes([eth_buf[14 + 5], eth_buf[14 + 6]]);
                    // Pairwise (0x0008) | Ack (0x0080), MIC (0x0100) == 0
                    if (key_info & 0x0188) == 0x0088 {
                        msg1_replay.copy_from_slice(&eth_buf[14 + 9..14 + 17]);
                        anonce.copy_from_slice(&eth_buf[14 + 17..14 + 49]);
                        got_msg1 = true;
                        break;
                    }
                }
            } else {
                core::hint::spin_loop();
            }
        }
        if !got_msg1 {
            return Err(Error::ConnectFailed);
        }

        let ptk = derive_ptk(&pmk, &ap.bssid, &self.mac, &anonce, &snonce, &mut self.crypto)
            .map_err(|_| Error::ConnectFailed)?;

        // Build & send EAPOL-Key Message 2 (Key Info = 0x010A: Version=2, Pairwise, MIC)
        let eapol_body_len = 95 + rsn_ie.len();
        let mut m2 = [0u8; 14 + 4 + 95 + 22];
        m2[0..6].copy_from_slice(&ap.bssid);
        m2[6..12].copy_from_slice(&self.mac);
        m2[12..14].copy_from_slice(&0x888Eu16.to_be_bytes());
        let ep = &mut m2[14..];
        ep[0] = 1; // 802.1X version 1
        ep[1] = 3; // EAPOL-Key
        ep[2..4].copy_from_slice(&(eapol_body_len as u16).to_be_bytes());
        ep[4] = 2; // RSN Key Descriptor
        ep[5..7].copy_from_slice(&0x010Au16.to_be_bytes());
        ep[7..9].copy_from_slice(&16u16.to_be_bytes()); // Key Length = 16 (CCMP)
        ep[9..17].copy_from_slice(&msg1_replay);
        ep[17..49].copy_from_slice(&snonce);
        ep[97..99].copy_from_slice(&(rsn_ie.len() as u16).to_be_bytes());
        ep[99..99 + rsn_ie.len()].copy_from_slice(&rsn_ie);
        let mic2 = eapol_key_mic(&ptk.kck, ep, &mut self.crypto)
            .map_err(|_| Error::ConnectFailed)?;
        ep[81..97].copy_from_slice(&mic2);

        if !self.send_ethernet(&m2)? {
            return Err(Error::ConnectFailed);
        }

        // Wait for EAPOL-Key Message 3 (Pairwise + Install + Ack + MIC + Secure + Encrypted)
        let mut msg3_replay = [0u8; 8];
        let mut gtk = None;
        let mut got_msg3 = false;
        while mtime_now_us().wrapping_sub(start_us) < dur_us {
            if let Some(n) = self.poll_rx_ethernet(&mut eth_buf) {
                if n >= 14 + 99
                    && eth_buf[12] == 0x88
                    && eth_buf[13] == 0x8E
                    && eth_buf[14 + 1] == 3
                    && eth_buf[14 + 4] == 2
                {
                    let key_info = u16::from_be_bytes([eth_buf[14 + 5], eth_buf[14 + 6]]);
                    // Pairwise (0x0008) | Install (0x0040) | Ack (0x0080) | MIC (0x0100)
                    // | Secure (0x0200) | EncryptedKeyData (0x1000)
                    if (key_info & 0x13C8) == 0x13C8 {
                        let body_len =
                            u16::from_be_bytes([eth_buf[14 + 2], eth_buf[14 + 3]]) as usize;
                        if body_len < 95 || 4 + body_len > n - 14 {
                            continue;
                        }
                        let eapol = &eth_buf[14..14 + 4 + body_len];
                        if u16::from_be_bytes([eapol[7], eapol[8]]) != 16 {
                            continue;
                        }
                        let replay = u64::from_be_bytes(eapol[9..17].try_into().unwrap());
                        if replay <= u64::from_be_bytes(msg1_replay) {
                            continue;
                        }
                        if !verify_eapol_key_mic(&ptk.kck, eapol, &mut self.crypto) {
                            continue;
                        }
                        let kd_len = u16::from_be_bytes([eapol[97], eapol[98]]) as usize;
                        if 99 + kd_len > eapol.len() {
                            continue;
                        }
                        let mut unwrapped = crate::crypto::SecretBuf::<400>::zeroed();
                        let Some(ulen) = aes_key_unwrap(
                            &ptk.kek,
                            &eapol[99..99 + kd_len],
                            &mut unwrapped[..],
                            &mut self.crypto,
                        ) else {
                            continue;
                        };
                        let Some(parsed_gtk) = parse_gtk_kde(&unwrapped[..ulen]) else {
                            continue;
                        };
                        msg3_replay.copy_from_slice(&eapol[9..17]);
                        gtk = Some(parsed_gtk);
                        got_msg3 = true;
                        break;
                    }
                }
            } else {
                core::hint::spin_loop();
            }
        }
        if !got_msg3 {
            return Err(Error::ConnectFailed);
        }

        // Build & send EAPOL-Key Message 4 (Key Info = 0x030A: Version=2, Pairwise, MIC, Secure)
        let mut m4 = [0u8; 14 + 4 + 95];
        m4[0..6].copy_from_slice(&ap.bssid);
        m4[6..12].copy_from_slice(&self.mac);
        m4[12..14].copy_from_slice(&0x888Eu16.to_be_bytes());
        let ep4 = &mut m4[14..];
        ep4[0] = 1;
        ep4[1] = 3;
        ep4[2..4].copy_from_slice(&95u16.to_be_bytes());
        ep4[4] = 2;
        ep4[5..7].copy_from_slice(&0x030Au16.to_be_bytes());
        ep4[9..17].copy_from_slice(&msg3_replay);
        let mic4 = eapol_key_mic(&ptk.kck, ep4, &mut self.crypto)
            .map_err(|_| Error::ConnectFailed)?;
        ep4[81..97].copy_from_slice(&mic4);

        if !self.send_ethernet(&m4)? {
            return Err(Error::ConnectFailed);
        }

        // Install CCMP session keys for all subsequent Data frames.
        use crate::wifi_wpa2::Pairwise;
        let pairwise = Pairwise::Host(ptk.tk);
        #[cfg(feature = "wifi-ht")]
        let pairwise = if self.mode != Mode::Legacy {
            Self::program_peer(Some(self.bssid), Some(&ptk.tk))?;
            Pairwise::Nxmac
        } else {
            pairwise
        };
        self.ccmp = Some(CcmpSession::new(pairwise, gtk));
        self.associated = true;
        self.last_rx_us = mtime_now_us();
        #[cfg(feature = "wifi-ht")]
        {
            self.finish_rx_setup();
            self.request_tx_ba();
        }
        Ok(aid)
    }

    /// Connect to a WPA3-SAE (Group 19 NIST P-256 + PMF / BIP-CMAC-128) access point:
    /// SAE Commit/Confirm, Association with WPA3 RSN IE (AKM 8, MFPC+MFPR), AKM 8 4-way
    /// EAPOL-Key handshake (`KDF-SHA256-384`, HMAC-SHA256-128 MIC, GTK + IGTK unwrap),
    /// and CCMP + PMF session installation.
    ///
    /// Pass fresh 32-byte random values from [`crate::trng::Trng`] for `rand_seed`,
    /// `mask_seed`, and `snonce`.
    #[cfg(feature = "wifi-wpa3")]
    pub fn connect_wpa3(
        &mut self,
        ap: &ApInfo,
        passphrase: &[u8],
        rand_seed: [u8; 32],
        mask_seed: [u8; 32],
        snonce: [u8; 32],
        timeout_ms: u32,
    ) -> Result<u16, Error> {
        let result = self.join_wpa3(ap, passphrase, rand_seed, mask_seed, snonce, timeout_ms);
        if result.is_err() {
            self.reset_link();
        }
        result
    }

    #[cfg(feature = "wifi-wpa3")]
    fn join_wpa3(
        &mut self,
        ap: &ApInfo,
        passphrase: &[u8],
        rand_seed: [u8; 32],
        mask_seed: [u8; 32],
        snonce: [u8; 32],
        timeout_ms: u32,
    ) -> Result<u16, Error> {
        use crate::wifi_wpa2::{
            CIPHER_CCMP, CcmpSession, Pairwise, aes_key_unwrap, parse_gtk_kde,
        };
        use crate::wifi_wpa3::{
            IgtkSession, SaeCommit, SaeSession, build_wpa3_rsn_ie, derive_pt_h2e,
            derive_ptk_sha256, derive_pwe_hnp, eapol_key_mic_cmac, verify_eapol_key_mic_cmac,
        };

        self.reset_link();
        if ap.spp_amsdu_required {
            return Err(Error::ConnectFailed);
        }

        // Precompute PWE + SAE Commit before switching radio into active STA mode.
        // Prefer constant-time Hash-to-Element (H2E, status=126) when the AP advertises RSNXE bit 5.
        let (mut sae, commit_status) = if ap.sae_h2e {
            let ssid_len = usize::from(ap.ssid_len).min(32);
            let pt = derive_pt_h2e(passphrase, &ap.ssid[..ssid_len], b"", &mut self.crypto)
                .map_err(|_| Error::ConnectFailed)?;
            let sess = SaeSession::from_pt(
                &pt,
                &self.mac,
                &ap.bssid,
                rand_seed,
                mask_seed,
                &mut self.crypto,
            )
            .ok_or(Error::ConnectFailed)?;
            (sess, 126u16) // SAE_HASH_TO_ELEMENT (IEEE 802.11-2020 Table 9-50)
        } else {
            let pwe = derive_pwe_hnp(passphrase, &self.mac, &ap.bssid, &mut self.crypto)
                .map_err(|_| Error::ConnectFailed)?
                .ok_or(Error::ConnectFailed)?;
            let sess = SaeSession::new(pwe, rand_seed, mask_seed, &mut self.crypto)
                .ok_or(Error::ConnectFailed)?;
            (sess, 0u16)
        };

        self.set_channel(ap.channel)?;
        self.set_bssid(ap.bssid);
        self.set_sta_mode();

        let dur_us = u64::from(timeout_ms).saturating_mul(1000);
        let mut rx_buf = [0u8; 512];

        // 1. SAE Authentication Commit (algo=3, seq=1, status=0 for H&P or 126 for H2E)
        let mut commit_frame = [0u8; 30 + 98];
        commit_frame[0] = 0xB0;
        commit_frame[4..10].copy_from_slice(&ap.bssid);
        commit_frame[10..16].copy_from_slice(&self.mac);
        commit_frame[16..22].copy_from_slice(&ap.bssid);
        commit_frame[22..24].copy_from_slice(&self.next_seq_ctrl());
        commit_frame[24..26].copy_from_slice(&3u16.to_le_bytes()); // SAE
        commit_frame[26..28].copy_from_slice(&1u16.to_le_bytes()); // Commit
        commit_frame[28..30].copy_from_slice(&commit_status.to_le_bytes());
        commit_frame[30..128].copy_from_slice(&sae.own_commit().to_bytes());
        if !self.send_raw_80211(&commit_frame, RATE_1M_DSSS)? {
            return Err(Error::ConnectFailed);
        }

        let start_us = mtime_now_us();
        let mut peer_commit = None;
        while mtime_now_us().wrapping_sub(start_us) < dur_us {
            if let Some((copied, _, _)) = self.poll_rx_raw(&mut rx_buf) {
                if copied >= 30 + 98 + 4
                    && rx_buf[0] == 0xB0
                    && rx_buf[4..10] == self.mac
                    && rx_buf[10..16] == ap.bssid
                    && rx_buf[16..22] == ap.bssid
                {
                    let algo = u16::from_le_bytes([rx_buf[24], rx_buf[25]]);
                    let seq = u16::from_le_bytes([rx_buf[26], rx_buf[27]]);
                    let status = u16::from_le_bytes([rx_buf[28], rx_buf[29]]);
                    if algo == 3 && seq == 1 && status == commit_status {
                        peer_commit = SaeCommit::from_bytes(&rx_buf[30..copied - 4]);
                        break;
                    }
                    return Err(Error::ConnectFailed);
                }
            } else {
                core::hint::spin_loop();
            }
        }
        let peer_commit = peer_commit.ok_or(Error::ConnectFailed)?;
        let sae_keys = sae
            .process_peer_commit(&peer_commit, &mut self.crypto)
            .ok_or(Error::ConnectFailed)?;

        // 2. SAE Authentication Confirm (algo=3, seq=2, status=0)
        let own_confirm = sae
            .build_confirm(&sae_keys.kck, &peer_commit, &mut self.crypto)
            .ok_or(Error::ConnectFailed)?;
        let mut confirm_frame = [0u8; 30 + 34];
        confirm_frame[0] = 0xB0;
        confirm_frame[4..10].copy_from_slice(&ap.bssid);
        confirm_frame[10..16].copy_from_slice(&self.mac);
        confirm_frame[16..22].copy_from_slice(&ap.bssid);
        confirm_frame[22..24].copy_from_slice(&self.next_seq_ctrl());
        confirm_frame[24..26].copy_from_slice(&3u16.to_le_bytes()); // SAE
        confirm_frame[26..28].copy_from_slice(&2u16.to_le_bytes()); // Confirm
        confirm_frame[28..30].copy_from_slice(&0u16.to_le_bytes()); // Status 0
        confirm_frame[30..64].copy_from_slice(&own_confirm);
        if !self.send_raw_80211(&confirm_frame, RATE_1M_DSSS)? {
            return Err(Error::ConnectFailed);
        }

        let start_us = mtime_now_us();
        let mut confirmed = false;
        while mtime_now_us().wrapping_sub(start_us) < dur_us {
            if let Some((copied, _, _)) = self.poll_rx_raw(&mut rx_buf) {
                if copied >= 30 + 34 + 4
                    && rx_buf[0] == 0xB0
                    && rx_buf[4..10] == self.mac
                    && rx_buf[10..16] == ap.bssid
                    && rx_buf[16..22] == ap.bssid
                {
                    let algo = u16::from_le_bytes([rx_buf[24], rx_buf[25]]);
                    let seq = u16::from_le_bytes([rx_buf[26], rx_buf[27]]);
                    let status = u16::from_le_bytes([rx_buf[28], rx_buf[29]]);
                    if algo == 3
                        && seq == 2
                        && status == 0
                        && sae.verify_peer_confirm(
                            &sae_keys.kck,
                            &peer_commit,
                            &rx_buf[30..copied - 4],
                            &mut self.crypto,
                        )
                    {
                        confirmed = true;
                        break;
                    }
                    return Err(Error::ConnectFailed);
                }
            } else {
                core::hint::spin_loop();
            }
        }
        if !confirmed {
            return Err(Error::ConnectFailed);
        }

        // 3. Association Request with WPA3-SAE RSN IE (AKM 8, MFPC+MFPR, BIP-CMAC-128)
        // and, when H2E was negotiated, RSNXE (Element ID 244, bit 5 = SAE H2E).
        const RSNXE_H2E: [u8; 3] = [244, 1, 0x20];
        let rsnxe: Option<&[u8]> = if ap.sae_h2e { Some(&RSNXE_H2E) } else { None };
        let group_cipher = ap.rsn_group_cipher.unwrap_or(CIPHER_CCMP);
        let rsn_ie = build_wpa3_rsn_ie(group_cipher);
        let aid = self.assoc_with_rsn(ap, Some(&rsn_ie), rsnxe, timeout_ms)?;

        // 4. AKM 8 4-way EAPOL-Key handshake (KDF-SHA256-384, AES-128-CMAC MIC, Version 0)
        let mut eth_buf = [0u8; 512];
        let start_us = mtime_now_us();
        let mut msg1_replay = [0u8; 8];
        let mut anonce = [0u8; 32];
        let mut got_msg1 = false;
        while mtime_now_us().wrapping_sub(start_us) < dur_us {
            if let Some(n) = self.poll_rx_ethernet(&mut eth_buf) {
                if n >= 14 + 99
                    && eth_buf[12] == 0x88
                    && eth_buf[13] == 0x8E
                    && eth_buf[14 + 1] == 3
                    && eth_buf[14 + 4] == 2
                {
                    let key_info = u16::from_be_bytes([eth_buf[14 + 5], eth_buf[14 + 6]]);
                    if (key_info & 0x0188) == 0x0088 {
                        msg1_replay.copy_from_slice(&eth_buf[14 + 9..14 + 17]);
                        anonce.copy_from_slice(&eth_buf[14 + 17..14 + 49]);
                        got_msg1 = true;
                        break;
                    }
                }
            } else {
                core::hint::spin_loop();
            }
        }
        if !got_msg1 {
            return Err(Error::ConnectFailed);
        }

        let ptk = derive_ptk_sha256(
            &sae_keys.pmk,
            &ap.bssid,
            &self.mac,
            &anonce,
            &snonce,
            &mut self.crypto,
        )
        .map_err(|_| Error::ConnectFailed)?;

        // EAPOL-Key Message 2 (Key Info = 0x0108: Version=0 for AKM 8, Pairwise, MIC).
        // Per IEEE 802.11-2020 §12.7.6.3, Key Data must carry the exact RSN IE + RSNXE
        // sent in the Association Request.
        let key_data_len = rsn_ie.len() + rsnxe.map_or(0, |xe| xe.len());
        let eapol_body_len = 95 + key_data_len;
        let m2_len = 14 + 4 + eapol_body_len;
        let mut m2 = [0u8; 14 + 4 + 95 + 28 + 3];
        m2[0..6].copy_from_slice(&ap.bssid);
        m2[6..12].copy_from_slice(&self.mac);
        m2[12..14].copy_from_slice(&0x888Eu16.to_be_bytes());
        let ep = &mut m2[14..m2_len];
        ep[0] = 2; // 802.1X-2004
        ep[1] = 3; // EAPOL-Key
        ep[2..4].copy_from_slice(&(eapol_body_len as u16).to_be_bytes());
        ep[4] = 2; // RSN Key Descriptor
        ep[5..7].copy_from_slice(&0x0108u16.to_be_bytes());
        ep[7..9].copy_from_slice(&16u16.to_be_bytes());
        ep[9..17].copy_from_slice(&msg1_replay);
        ep[17..49].copy_from_slice(&snonce);
        ep[97..99].copy_from_slice(&(key_data_len as u16).to_be_bytes());
        ep[99..99 + rsn_ie.len()].copy_from_slice(&rsn_ie);
        if let Some(xe) = rsnxe {
            ep[99 + rsn_ie.len()..99 + key_data_len].copy_from_slice(xe);
        }
        let mic2 = eapol_key_mic_cmac(&ptk.kck, ep, &mut self.crypto)
            .map_err(|_| Error::ConnectFailed)?;
        ep[81..97].copy_from_slice(&mic2);
        if !self.send_ethernet(&m2[..m2_len])? {
            return Err(Error::ConnectFailed);
        }

        let mut msg3_replay = [0u8; 8];
        let mut gtk = None;
        let mut igtk = None;
        let mut got_msg3 = false;
        while mtime_now_us().wrapping_sub(start_us) < dur_us {
            if let Some(n) = self.poll_rx_ethernet(&mut eth_buf) {
                if n >= 14 + 99
                    && eth_buf[12] == 0x88
                    && eth_buf[13] == 0x8E
                    && eth_buf[14 + 1] == 3
                    && eth_buf[14 + 4] == 2
                {
                    let key_info = u16::from_be_bytes([eth_buf[14 + 5], eth_buf[14 + 6]]);
                    // Pairwise (0x0008) | Install (0x0040) | Ack (0x0080) | MIC (0x0100)
                    // | Secure (0x0200) | EncryptedKeyData (0x1000)
                    if (key_info & 0x13C8) == 0x13C8 {
                        let body_len =
                            u16::from_be_bytes([eth_buf[14 + 2], eth_buf[14 + 3]]) as usize;
                        if body_len < 95 || 4 + body_len > n - 14 {
                            continue;
                        }
                        let eapol = &eth_buf[14..14 + 4 + body_len];
                        if u16::from_be_bytes([eapol[7], eapol[8]]) != 16 {
                            continue;
                        }
                        let replay = u64::from_be_bytes(eapol[9..17].try_into().unwrap());
                        if replay <= u64::from_be_bytes(msg1_replay) {
                            continue;
                        }
                        if !verify_eapol_key_mic_cmac(&ptk.kck, eapol, &mut self.crypto) {
                            continue;
                        }
                        let kd_len = u16::from_be_bytes([eapol[97], eapol[98]]) as usize;
                        if 99 + kd_len > eapol.len() {
                            continue;
                        }
                        let mut unwrapped = crate::crypto::SecretBuf::<400>::zeroed();
                        let Some(ulen) = aes_key_unwrap(
                            &ptk.kek,
                            &eapol[99..99 + kd_len],
                            &mut unwrapped[..],
                            &mut self.crypto,
                        ) else {
                            continue;
                        };
                        let Some(parsed_gtk) = parse_gtk_kde(&unwrapped[..ulen]) else {
                            continue;
                        };
                        let Some(parsed_igtk) = IgtkSession::parse_igtk_kde(&unwrapped[..ulen])
                        else {
                            continue;
                        };
                        msg3_replay.copy_from_slice(&eapol[9..17]);
                        gtk = Some(parsed_gtk);
                        igtk = Some(parsed_igtk);
                        got_msg3 = true;
                        break;
                    }
                }
            } else {
                core::hint::spin_loop();
            }
        }
        if !got_msg3 {
            return Err(Error::ConnectFailed);
        }

        // EAPOL-Key Message 4 (Key Info = 0x0308: Version=0, Pairwise, MIC, Secure)
        let mut m4 = [0u8; 14 + 4 + 95];
        m4[0..6].copy_from_slice(&ap.bssid);
        m4[6..12].copy_from_slice(&self.mac);
        m4[12..14].copy_from_slice(&0x888Eu16.to_be_bytes());
        let ep4 = &mut m4[14..];
        ep4[0] = 2;
        ep4[1] = 3;
        ep4[2..4].copy_from_slice(&95u16.to_be_bytes());
        ep4[4] = 2;
        ep4[5..7].copy_from_slice(&0x0308u16.to_be_bytes());
        ep4[9..17].copy_from_slice(&msg3_replay);
        let mic4 = eapol_key_mic_cmac(&ptk.kck, ep4, &mut self.crypto)
            .map_err(|_| Error::ConnectFailed)?;
        ep4[81..97].copy_from_slice(&mic4);
        if !self.send_ethernet(&m4)? {
            return Err(Error::ConnectFailed);
        }

        let pairwise = Pairwise::Host(ptk.tk);
        #[cfg(feature = "wifi-ht")]
        let pairwise = if self.mode != Mode::Legacy {
            Self::program_peer(Some(self.bssid), Some(&ptk.tk))?;
            Pairwise::Nxmac
        } else {
            pairwise
        };
        self.ccmp = Some(CcmpSession::new(pairwise, gtk));
        self.igtk = igtk;
        self.pmf = true;
        self.associated = true;
        self.last_rx_us = mtime_now_us();
        #[cfg(feature = "wifi-ht")]
        {
            self.finish_rx_setup();
            self.request_tx_ba();
        }
        Ok(aid)
    }

    fn tx_rate(&self) -> u32 {
        #[cfg(feature = "wifi-ht")]
        if self.ccmp.is_some() {
            match self.mode {
                Mode::Legacy => (),
                Mode::Ht20 => return RATE_HT_MCS0 | u32::from(self.rate_control.mcs.min(7)),
                #[cfg(feature = "wifi-he")]
                Mode::He20 {
                    short_gi, max_mcs, ..
                } => {
                    return HE_SU
                        | (u32::from(!short_gi) << 9)
                        | u32::from(self.rate_control.mcs.min(max_mcs as u8));
                }
            }
        }
        self.data_rate
    }

    /// Encapsulate an Ethernet II frame (`dst[6] + src[6] + ethertype[2] + payload`) as an
    /// 802.11 Data frame (ToDS=1, LLC/SNAP `AA AA 03 00 00 00`), encrypting with AES-128-CCM
    /// when a WPA2 session is active, and transmit it to the associated AP.
    pub fn send_ethernet(&mut self, eth_frame: &[u8]) -> Result<bool, Error> {
        let mut mpdu = [0u8; TX_BUF_LEN];
        let len = self.prepare_data(eth_frame, &mut mpdu)?;
        // Direct callers expect the ACK for this particular MPDU. Only
        // Embassy egress may defer a frame to the next aggregate.
        self.drain_ac1()?;
        self.ac1 = Ac1::Single(self.start_frame(&mpdu[..len], self.tx_rate(), TxKind::Single)?);
        self.finish_data()
    }

    #[cfg(feature = "wifi-ht")]
    fn next_qos_seq(&mut self) -> [u8; 2] {
        let seq = self.qos_seq << 4;
        self.qos_seq = self.qos_seq.wrapping_add(1) & 4095;
        seq.to_le_bytes()
    }

    fn prepare_data(&mut self, eth_frame: &[u8], mpdu: &mut [u8]) -> Result<usize, Error> {
        #[cfg(feature = "wifi-ht")]
        let qos = self.mode != Mode::Legacy;
        #[cfg(not(feature = "wifi-ht"))]
        let qos = false;
        let hdr_len = if qos { 26 } else { 24 };
        if !(14..=TX_BUF_LEN - hdr_len - 10).contains(&eth_frame.len()) || mpdu.len() < TX_BUF_LEN {
            return Err(Error::InvalidFrame);
        }
        let mut header = [0u8; 26];
        let hdr = &mut header[..hdr_len];
        // ToDS, normal ACK, best effort (TID 0).
        hdr[0] = if qos { 0x88 } else { 0x08 };
        hdr[1] = 0x01;
        // addr1 = BSSID, addr2 = SA (our MAC), addr3 = DA (eth dst)
        hdr[4..10].copy_from_slice(&self.bssid);
        hdr[10..16].copy_from_slice(&self.mac);
        hdr[16..22].copy_from_slice(&eth_frame[0..6]);
        #[cfg(feature = "wifi-ht")]
        let seq = if qos {
            self.next_qos_seq()
        } else {
            self.next_seq_ctrl()
        };
        #[cfg(not(feature = "wifi-ht"))]
        let seq = self.next_seq_ctrl();
        hdr[22..24].copy_from_slice(&seq);

        let plain_len = eth_frame.len() - 6;
        let write_payload = |plain: &mut [u8]| {
            plain[..6].copy_from_slice(&[0xAA, 0xAA, 0x03, 0, 0, 0]);
            plain[6..].copy_from_slice(&eth_frame[12..]);
        };

        #[cfg(feature = "wifi-net")]
        if let Some(ref mut ccmp) = self.ccmp {
            return ccmp
                .encrypt_data_mpdu(hdr, plain_len, mpdu, &mut self.crypto, write_payload)
                .ok_or(Error::InvalidFrame);
        }
        mpdu[..hdr_len].copy_from_slice(hdr);
        write_payload(&mut mpdu[hdr_len..hdr_len + plain_len]);
        Ok(hdr_len + plain_len)
    }

    fn finish_data(&mut self) -> Result<bool, Error> {
        let Some(tx) = self.ac1.take_single() else {
            return Ok(true);
        };
        let done = self.wait_tx(tx.started)?;
        let acked = done.acked;
        #[cfg(feature = "wifi-ht")]
        if tx.unicast && self.ccmp.is_some() {
            match self.mode {
                Mode::Legacy => (),
                Mode::Ht20 => self.rate_control.observe(&done, 7),
                #[cfg(feature = "wifi-he")]
                Mode::He20 { max_mcs, .. } => self.rate_control.observe(&done, max_mcs as u8),
            }
        }
        #[cfg(feature = "wifi-he")]
        if acked && matches!(self.mode, Mode::He20 { .. }) && self.ccmp.is_some() {
            ba::HE_TX.fetch_add(1, Ordering::Relaxed);
        }
        // An A-MSDU needs an HT-capable receiver even when short.
        let rate = match tx.kind {
            TxKind::Raw | TxKind::Single => RATE_6M_OFDM,
            #[cfg(feature = "wifi-ht")]
            TxKind::Aggregate => RATE_HT_MCS0,
        };
        if !acked && tx.rate != rate && tx.unicast {
            self.wait_idle()?;
            // DMA has returned ownership. Reuse the same ciphertext, sequence
            // and PN. Retry is masked out of the CCMP authenticated header.
            let flags = core::ptr::with_exposed_provenance_mut::<u8>(self.tx_buf_addr as usize + 1);
            unsafe { flags.write_volatile(flags.read_volatile() | 0x08) };
            let retry = self.kick(tx.len, true, rate, tx.kind);
            let delivered = self.wait_tx(retry.started)?.acked;
            if !delivered {
                TX_UNACKED.fetch_add(1, Ordering::Relaxed);
            }
            return Ok(delivered);
        }
        if !acked && tx.unicast {
            TX_UNACKED.fetch_add(1, Ordering::Relaxed);
        }
        Ok(acked)
    }

    /// Poll for an incoming 802.11 Data frame (FromDS=1, LLC/SNAP, or A-MSDU under `wifi-ht`)
    /// from our associated BSSID addressed to `self.mac` or broadcast/multicast, transparently
    /// decrypting CCMP when a WPA2 session is active, and decapsulate it into an Ethernet II
    /// frame in `out`.
    pub fn poll_rx_ethernet(&mut self, out: &mut [u8]) -> Option<usize> {
        #[cfg(feature = "wifi-ht")]
        if let Some(session) = self.ccmp.as_mut()
            && let Some(n) = self.ba.pop(session, out)
        {
            return Some(n);
        }
        #[cfg(feature = "wifi-net")]
        if !self.ingress_pending() {
            return None;
        }
        let mut storage = AlignedFrame([0u8; 1600]);
        let mpdu = &mut storage.0;
        let (copied, frmlen, _, _format, status) = self.poll_mpdu(mpdu)?;
        #[cfg(not(feature = "wifi-ht"))]
        let _ = status.0;
        #[cfg(feature = "wifi-ht")]
        if copied == frmlen && copied >= 24 && matches!(mpdu[0], 0x84 | 0xd0) {
            let frame = &mpdu[..copied - 4];
            if frame[0] == 0x84 {
                self.block_ack_request(frame);
            } else {
                self.block_ack_action(frame);
            }
            return self.ba.pop(self.ccmp.as_mut()?, out);
        }
        if copied < frmlen || copied < 28 {
            return None;
        }
        // NXMAC `rx_hd.frmlen` includes the trailing 4-byte 802.11 FCS.
        let mpdu_len = copied - 4;
        let fc0 = mpdu[0];
        let fc1 = mpdu[1];

        // Track Beacons from our associated AP for beacon-loss detection.
        if fc0 == 0x80
            && self.bssid != [0; 6]
            && mpdu[10..16] == self.bssid
            && mpdu[16..22] == self.bssid
        {
            self.last_rx_us = mtime_now_us();
            #[cfg(all(feature = "embassy", feature = "wifi-net"))]
            {
                self.dtim = Dtim::from_beacon(&mpdu[24..mpdu_len], self.last_rx_us);
            }
            #[cfg(feature = "wifi-ht")]
            if self.associated && mpdu_len >= 36 {
                self.update_bss(&mpdu[36..mpdu_len]);
            }
            return None;
        }

        // Track AP Deauth (0xC0) or Disassoc (0xA0) addressed to us (or broadcast under PMF).
        if (fc0 == 0xC0 || fc0 == 0xA0) && mpdu[10..16] == self.bssid {
            let da_unicast = mpdu[4..10] == self.mac;
            let da_group = (mpdu[4] & 1) != 0;
            #[cfg(feature = "wifi-wpa3")]
            if self.pmf {
                if da_unicast {
                    // Reject unprotected unicast Deauth/Disassoc when PMF is active.
                    if (fc1 & 0x40) != 0
                        && let Some(ccmp) = self.ccmp.as_mut()
                    {
                        let (hdr, body) = mpdu[..mpdu_len].split_at_mut(24);
                        if ccmp
                            .decrypt_data_mpdu(
                                hdr,
                                body,
                                #[cfg(feature = "wifi-ht")]
                                status,
                                &mut self.crypto,
                            )
                            .is_some()
                        {
                            self.reset_link();
                        }
                    }
                    return None;
                }
                if da_group
                    && let Some(igtk) = self.igtk.as_mut()
                    && igtk.verify_mmie(&mpdu[..mpdu_len], &mut self.crypto)
                {
                    self.reset_link();
                }
                return None;
            }
            if da_unicast {
                self.reset_link();
                return None;
            }
            let _ = da_group;
        }

        if mpdu_len < 32 {
            return None;
        }
        // Data (type = 2 -> bits 3:2 == 0b10), FromDS = 1, ToDS = 0
        if !matches!(fc0, 0x08 | 0x88) || (fc1 & 0x07) != 0x02 || mpdu[22] & 15 != 0 {
            return None;
        }
        let is_qos = (fc0 & 0x80) != 0;
        let hdr_len = if is_qos { 26 } else { 24 };
        if mpdu_len < hdr_len + 8 {
            return None;
        }
        let is_amsdu = is_qos && (mpdu[24] & 0x80) != 0;
        #[cfg(not(feature = "wifi-ht"))]
        if is_amsdu {
            return None;
        }
        // addr1 = DA, addr2 = BSSID, addr3 = SA
        let (hdr, body) = mpdu[..mpdu_len].split_at_mut(hdr_len);
        let da = &hdr[4..10];
        if da != self.mac && (da[0] & 1) == 0 {
            return None;
        }
        if self.bssid != [0; 6] && hdr[10..16] != self.bssid {
            return None;
        }
        let protected = (fc1 & 0x40) != 0;
        #[cfg(feature = "wifi-net")]
        let mut authenticated = None;
        let llc_slice: &[u8] = if protected {
            #[cfg(feature = "wifi-net")]
            {
                let ccmp = self.ccmp.as_mut()?;
                match ccmp.decrypt_data_mpdu(
                    hdr,
                    body,
                    #[cfg(feature = "wifi-ht")]
                    status,
                    &mut self.crypto,
                ) {
                    Some((plain, pn)) => {
                        authenticated = Some(pn);
                        CCMP_DECRYPT_OK.fetch_add(1, Ordering::Relaxed);
                        plain
                    }
                    None => {
                        CCMP_DECRYPT_FAIL.fetch_add(1, Ordering::Relaxed);
                        return None;
                    }
                }
            }
            #[cfg(not(feature = "wifi-net"))]
            {
                return None;
            }
        } else {
            #[cfg(feature = "wifi-net")]
            if self.ccmp.is_some() {
                return None;
            }
            body
        };

        // A rejected or unauthenticated frame must not keep the link alive.
        self.last_rx_us = mtime_now_us();
        #[cfg(feature = "wifi-ht")]
        if is_amsdu {
            let pn = authenticated?;
            if da != self.mac {
                return None;
            }
            #[cfg(feature = "wifi-he")]
            if matches!(_format, 5..=7) {
                ba::HE_RX.fetch_add(1, Ordering::Relaxed);
            }
            let tid = hdr[24] & 15;
            let seq = u16::from_le_bytes([hdr[22], hdr[23]]) >> 4;
            return self.handle_rx_amsdu(tid, seq, pn, llc_slice, out);
        }
        if llc_slice.len() < 8 || llc_slice[0..6] != [0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00] {
            return None;
        }
        let payload_len = llc_slice.len() - 6;
        let eth_len = 12 + payload_len;
        if eth_len > out.len() {
            return None;
        }
        out[0..6].copy_from_slice(da);
        out[6..12].copy_from_slice(&hdr[16..22]);
        out[12..eth_len].copy_from_slice(&llc_slice[6..]);
        #[cfg(feature = "wifi-net")]
        if let Some(pn) = authenticated {
            #[cfg(feature = "wifi-he")]
            if da == self.mac && matches!(_format, 5..=7) {
                ba::HE_RX.fetch_add(1, Ordering::Relaxed);
            }
            let session = self.ccmp.as_mut()?;
            #[cfg(feature = "wifi-ht")]
            if is_qos
                && da == self.mac
                && let Some(w) = self.ba.active(hdr[24] & 15)
            {
                let seq = u16::from_le_bytes([hdr[22], hdr[23]]) >> 4;
                if w.take_head(seq) {
                    session.release(pn)?;
                    ba::RELEASED.fetch_add(1, Ordering::Relaxed);
                    return Some(eth_len);
                }
                w.insert(seq, pn, &out[..eth_len]);
                return self.ba.pop(session, out);
            }
            session.release(pn)?;
        }
        Some(eth_len)
    }

    #[cfg(feature = "wifi-ht")]
    #[inline(never)]
    fn handle_rx_amsdu(
        &mut self,
        tid: u8,
        seq: u16,
        pn: crate::wifi_wpa2::RxPn,
        llc_slice: &[u8],
        out: &mut [u8],
    ) -> Option<usize> {
        let mut count = 0usize;
        let mut off = 0usize;
        let mut scratch = [0u8; 1536];
        while off < llc_slice.len() {
            let (eth_len, next) =
                amsdu::parse_subframe(&llc_slice[off..], &self.mac, &mut scratch)?;
            if eth_len != 0 {
                if count == 0 && eth_len > out.len() {
                    return None;
                }
                count += 1;
            }
            off += next;
        }
        let session = self.ccmp.as_mut()?;
        let w = self.ba.active(tid)?;
        if count == 0 {
            if w.take_head(seq) {
                session.release(pn)?;
            }
            return None;
        }
        let at_head = w.is_head(seq);
        let needed = if at_head { count - 1 } else { count };
        if needed != 0 && !w.has_free_slots(needed) {
            ba::FULL.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let mut first_len = None;
        let mut sub = 0u8;
        off = 0;
        while off < llc_slice.len() {
            let (eth_len, next) =
                amsdu::parse_subframe(&llc_slice[off..], &self.mac, &mut scratch)?;
            off += next;
            if eth_len == 0 {
                continue;
            }
            let is_last = usize::from(sub) + 1 == count;
            if at_head && sub == 0 {
                out[..eth_len].copy_from_slice(&scratch[..eth_len]);
                if is_last {
                    w.take_head(seq);
                    session.release(pn)?;
                }
                ba::RELEASED.fetch_add(1, Ordering::Relaxed);
                first_len = Some(eth_len);
            } else {
                w.insert_subframe(seq, sub, is_last, pn, &scratch[..eth_len]);
            }
            sub = sub.saturating_add(1);
        }
        if at_head {
            first_len
        } else {
            self.ba.pop(session, out)
        }
    }

    /// Passively listen on `channel` (`1..=13`) for `duration_ms` and collect unique AP beacons /
    /// probe responses into `out`.
    pub fn scan_channel(
        &mut self,
        channel: u8,
        duration_ms: u32,
        out: &mut [ApInfo],
    ) -> Result<ScanStats, Error> {
        self.set_monitor_mode();
        self.set_channel(channel)?;

        let mut stats = ScanStats::default();
        let mut frame = [0u8; 1600];
        let start_us = mtime_now_us();
        let dur_us = u64::from(duration_ms).saturating_mul(1000);

        while mtime_now_us().wrapping_sub(start_us) < dur_us {
            if let Some((copied, frmlen, rssi1)) = self.poll_rx_raw(&mut frame) {
                stats.rx_frames = stats.rx_frames.saturating_add(1);
                if copied == frmlen
                    && copied >= 40
                    && let Some(ap) =
                        parse_beacon_or_probe_resp(&frame[..copied - 4], channel, rssi1)
                {
                    if let Some(existing) = out[..stats.aps_found]
                        .iter_mut()
                        .find(|e| e.bssid == ap.bssid)
                    {
                        if ap.rssi_dbm > existing.rssi_dbm {
                            existing.rssi_dbm = ap.rssi_dbm;
                        }
                        if let Some(cipher) = ap.rsn_group_cipher {
                            existing.rsn_group_cipher = Some(cipher);
                            existing.spp_amsdu_required |= ap.spp_amsdu_required;
                            existing.sae_supported |= ap.sae_supported;
                            existing.sae_h2e |= ap.sae_h2e;
                            existing.mfpc |= ap.mfpc;
                            existing.mfpr |= ap.mfpr;
                        }
                        if existing.ssid_len == 0 && ap.ssid_len > 0 {
                            existing.ssid = ap.ssid;
                            existing.ssid_len = ap.ssid_len;
                        }
                    } else if stats.aps_found < out.len() {
                        out[stats.aps_found] = ap;
                        stats.aps_found += 1;
                    }
                }
            } else {
                core::hint::spin_loop();
            }
        }

        Ok(stats)
    }
}

impl Drop for Wifi<'_> {
    fn drop(&mut self) {
        self.reset_link();
        if self.irqs != Irqs::Disabled {
            crate::interrupt::typelevel::WIFI::disable();
        }
        #[cfg(feature = "wifi-ht")]
        if self.irqs == Irqs::RxTx {
            crate::interrupt::typelevel::MAC_INT_TX_TRIGGER::disable();
        }
        let _ = machw_set_state(0);
        pac::WIFI.gen_int_enable().write_value(0);
        pac::WIFI.txrx_int_enable().write_value(0);
    }
}

#[cfg(feature = "wifi-net")]
mod embassy_net_impl {
    use core::task::Context;

    use embassy_net_driver::{Capabilities, Driver, HardwareAddress, LinkState, RxToken, TxToken};

    use super::{InterruptHandler, NET_WAKER, TX_BUF_LEN, Wifi};
    use crate::interrupt::typelevel::Binding;
    use crate::pac;

    /// Application-owned association policy. The callback runs synchronously
    /// on the network task while the link is down. Use bounded join attempts,
    /// fresh nonces for WPA2, and do not call back into the Embassy stack.
    #[cfg(feature = "embassy")]
    pub trait Reassociate: Send {
        /// Optionally refresh the target while disconnected. Return `Pending`
        /// to yield between channels. The runner schedules the next step.
        fn poll_discovery(
            &mut self,
            _wifi: &mut Wifi<'_>,
        ) -> core::task::Poll<Result<(), super::Error>> {
            core::task::Poll::Ready(Ok(()))
        }

        /// Attempt one association. On failure the driver backs off and retries.
        fn rejoin(&mut self, wifi: &mut Wifi<'_>) -> Result<(), super::Error>;
    }

    #[cfg(feature = "embassy")]
    enum Check {
        Health,
        Retry { delay_secs: u64 },
    }

    #[cfg(feature = "embassy")]
    struct Recovery<'d> {
        policy: &'d mut dyn Reassociate,
        check: Check,
        due: u64,
    }

    #[cfg(feature = "embassy")]
    impl Recovery<'_> {
        fn poll(&mut self, wifi: &mut Wifi<'_>, cx: &Context<'_>) {
            use embassy_time_driver::{TICK_HZ, now, schedule_wake};
            let time = now();
            // Publish Down for at least one poll, even if an immediate join
            // could succeed. Embassy must discard the previous DHCP lease.
            if !wifi.associated && matches!(self.check, Check::Health) {
                self.check = Check::Retry { delay_secs: 1 };
                self.due = time + TICK_HZ;
            } else if time >= self.due {
                match self.check {
                    Check::Health => {
                        if !wifi.is_link_alive(3000) && !wifi.send_null_data().unwrap_or(false) {
                            wifi.reset_link();
                            self.check = Check::Retry { delay_secs: 1 };
                        }
                    }
                    Check::Retry { delay_secs } => {
                        let core::task::Poll::Ready(target) = self.policy.poll_discovery(wifi)
                        else {
                            self.due = now() + TICK_HZ.div_ceil(100);
                            schedule_wake(self.due, cx.waker());
                            return;
                        };
                        self.check = if target.is_ok()
                            && self.policy.rejoin(wifi).is_ok()
                            && wifi.associated
                        {
                            // Re-poll ingress and DHCP. The join consumed RX
                            // descriptors directly and may have masked the IRQ.
                            cx.waker().wake_by_ref();
                            Check::Health
                        } else {
                            wifi.reset_link();
                            Check::Retry {
                                delay_secs: (delay_secs * 2).min(32),
                            }
                        };
                    }
                }
                let delay = match self.check {
                    Check::Health => 3,
                    Check::Retry { delay_secs } => delay_secs,
                };
                self.due = now() + delay * TICK_HZ;
            }
            schedule_wake(self.due, cx.waker());
        }
    }

    #[cfg(feature = "embassy")]
    enum Power {
        AlwaysAwake,
        AwakeUntil(u64),
        BufferedUntil(u64),
    }

    #[cfg(feature = "embassy")]
    impl Power {
        fn activity(&mut self, wifi: &mut Wifi<'_>) {
            if matches!(self, Self::BufferedUntil(_)) {
                wifi.wake_station();
                // A frame arriving during PM entry can mask RX_TRIGGER.
                // Re-poll the ring even if TX completion IRQs are disabled.
                NET_WAKER.wake();
            }
            if !matches!(self, Self::AlwaysAwake) {
                *self = Self::AwakeUntil(embassy_time_driver::now() + embassy_time_driver::TICK_HZ);
            }
        }

        fn poll(&mut self, wifi: &mut Wifi<'_>, cx: &Context<'_>) -> bool {
            use embassy_time_driver::{TICK_HZ, now, schedule_wake};
            match *self {
                Self::AlwaysAwake => return false,
                Self::BufferedUntil(end) if now() >= end => {
                    wifi.wake_station();
                    *self = Self::AwakeUntil(now() + TICK_HZ.div_ceil(10));
                    cx.waker().wake_by_ref();
                }
                Self::AwakeUntil(end) if now() >= end => {
                    #[cfg(feature = "wifi-ht")]
                    let reordering = wifi.ba.buffered();
                    #[cfg(not(feature = "wifi-ht"))]
                    let reordering = false;
                    if !wifi.associated
                        || reordering
                        || !matches!(wifi.ac1, super::Ac1::Idle)
                        || wifi.ingress_pending()
                    {
                        self.activity(wifi);
                    } else if !wifi.dtim.as_ref().is_some_and(super::Dtim::allows_idle) {
                        // Stay awake until we have a fresh, safe beacon schedule.
                        *self = Self::AwakeUntil(now() + TICK_HZ.div_ceil(10));
                    } else if wifi
                        .send_null(super::StationPower::BufferAtAp)
                        .unwrap_or(false)
                        // Contention and retries can consume the available slack.
                        && !wifi.ingress_pending()
                        && wifi.dtim.as_ref().is_some_and(super::Dtim::allows_idle)
                        && super::machw_set_state(0).is_ok()
                        && wifi.dtim.as_ref().is_some_and(super::Dtim::allows_idle)
                    {
                        super::IDLE_PERIODS.fetch_add(1, super::Ordering::Relaxed);
                        *self = Self::BufferedUntil(now() + TICK_HZ.div_ceil(50));
                    } else {
                        // A missing ACK does not prove that the AP missed PM=1.
                        wifi.wake_station();
                        self.activity(wifi);
                    }
                }
                _ => (),
            }
            match *self {
                Self::AlwaysAwake => return false,
                Self::BufferedUntil(end) | Self::AwakeUntil(end) => schedule_wake(end, cx.waker()),
            }
            matches!(self, Self::BufferedUntil(_))
        }
    }

    /// `embassy-net` [`Driver`] adapter wrapping a connected, IRQ-backed [`Wifi`] station.
    pub struct WifiNetDriver<'d> {
        wifi: Wifi<'d>,
        rx_buf: [u8; 1536],
        rx_delivered: u8,
        #[cfg(feature = "embassy")]
        recovery: Option<Recovery<'d>>,
        #[cfg(feature = "embassy")]
        power: Power,
    }

    impl<'d> WifiNetDriver<'d> {
        /// Wrap a [`Wifi`] driver for `embassy-net` and bind CLIC IRQ 70 (`WIFI`) so async
        /// RX wakeups are guaranteed to be active.
        pub fn new(
            mut wifi: Wifi<'d>,
            irq: impl Binding<crate::interrupt::typelevel::WIFI, InterruptHandler>,
        ) -> Self {
            wifi.enable_irq(irq);
            Self {
                wifi,
                rx_buf: [0u8; 1536],
                rx_delivered: 0,
                #[cfg(feature = "embassy")]
                recovery: None,
                #[cfg(feature = "embassy")]
                power: Power::AlwaysAwake,
            }
        }

        /// After one second without unicast RX or local TX, ask the AP to buffer
        /// unicast and idle NXMAC for 20 ms at a time. Stay awake for at least
        /// 100 ms between waits. A fresh TIM must leave room to wake before
        /// the next DTIM. This does not power down the shared RF clocks.
        #[cfg(feature = "embassy")]
        pub fn with_idle_power_save(mut self) -> Self {
            self.power =
                Power::AwakeUntil(embassy_time_driver::now() + embassy_time_driver::TICK_HZ);
            self
        }

        /// Monitor beacon/data activity, probe a quiet AP, and retry a lost
        /// association with a 1 to 32 second exponential backoff.
        #[cfg(feature = "embassy")]
        pub fn with_recovery(mut self, policy: &'d mut dyn Reassociate) -> Self {
            self.recovery = Some(Recovery {
                policy,
                check: Check::Health,
                due: embassy_time_driver::now() + 3 * embassy_time_driver::TICK_HZ,
            });
            self
        }

        /// Yield to other tasks while both TX banks are occupied. The dedicated
        /// MAC TX trigger on CLIC IRQ 76 wakes the runner when AC1 completes.
        #[cfg(feature = "wifi-ht")]
        pub fn with_tx_irq(
            mut self,
            _irq: impl Binding<crate::interrupt::typelevel::MAC_INT_TX_TRIGGER, InterruptHandler>,
        ) -> Self {
            use crate::interrupt::typelevel::{Interrupt as _, MAC_INT_TX_TRIGGER};
            self.wifi.irqs = super::Irqs::RxTx;
            pac::WIFI
                .txrx_int_enable()
                .write_value(self.wifi.irqs.mask());
            unsafe { MAC_INT_TX_TRIGGER::enable() };
            self
        }

        /// Access the underlying [`Wifi`] driver (for scanning, associating, etc.).
        pub fn wifi_mut(&mut self) -> &mut Wifi<'d> {
            #[cfg(feature = "embassy")]
            self.power.activity(&mut self.wifi);
            #[cfg(feature = "wifi-ht")]
            {
                self.wifi.flush_held();
                let _ = self.wifi.flush_batch();
                let _ = self.wifi.complete_batch();
            }
            let _ = self.wifi.finish_data();
            &mut self.wifi
        }

        /// Unwrap and return the underlying [`Wifi`] driver.
        pub fn into_inner(mut self) -> Wifi<'d> {
            self.wifi_mut();
            self.wifi
        }
    }

    /// Receive token yielding one decapsulated Ethernet II frame.
    pub struct WifiRxToken<'a> {
        buf: &'a mut [u8],
    }

    impl RxToken for WifiRxToken<'_> {
        fn consume<R, F>(self, f: F) -> R
        where
            F: FnOnce(&mut [u8]) -> R,
        {
            f(self.buf)
        }
    }

    /// Transmit token encapsulating and sending one Ethernet II frame via NXMAC AC1.
    pub struct WifiTxToken<'a, 'd> {
        wifi: &'a mut Wifi<'d>,
        #[cfg(feature = "embassy")]
        power: &'a mut Power,
    }

    impl TxToken for WifiTxToken<'_, '_> {
        fn consume<R, F>(self, len: usize, f: F) -> R
        where
            F: FnOnce(&mut [u8]) -> R,
        {
            // Count an actual send, including a reply through an RX token.
            #[cfg(feature = "embassy")]
            self.power.activity(self.wifi);
            let mut tx_buf = [0u8; 1536];
            let clamped = len.min(tx_buf.len());
            let res = f(&mut tx_buf[..clamped]);
            #[cfg(feature = "wifi-ht")]
            if self.wifi.aggregate(&tx_buf[..clamped]) {
                return res;
            }
            // Prepare in cached RAM while the previous frame is on air.
            let mut frame = [0; TX_BUF_LEN];
            let prepared = self.wifi.prepare_data(&tx_buf[..clamped], &mut frame);
            super::account_tx(
                prepared.and_then(|len| self.wifi.submit(&frame[..len], super::TxKind::Single)),
            );
            res
        }
    }

    impl<'d> Driver for WifiNetDriver<'d> {
        type RxToken<'a>
            = WifiRxToken<'a>
        where
            Self: 'a;
        type TxToken<'a>
            = WifiTxToken<'a, 'd>
        where
            Self: 'a;

        fn receive(
            &mut self,
            cx: &mut Context<'_>,
        ) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
            if !self.wifi.associated {
                // A failed join can leave the MAC in monitor mode. Never
                // hand those frames to the network stack during discovery.
                return None;
            }
            #[cfg(feature = "embassy")]
            if matches!(self.power, Power::BufferedUntil(_)) {
                return None;
            }
            // smoltcp polls until receive returns None. Under sustained traffic
            // let the executor drain sockets before processing another batch.
            if self.rx_delivered == 8 {
                self.rx_delivered = 0;
                cx.waker().wake_by_ref();
                return None;
            }
            NET_WAKER.register(cx.waker());
            // Drain non-data frames in the RX rings until either an Ethernet frame arrives or
            // both rings are empty.
            for _ in 0..16 {
                if let Some(len) = self.wifi.poll_rx_ethernet(&mut self.rx_buf) {
                    // Broadcast chatter from other stations must not keep
                    // this station awake. A local reply still counts as TX.
                    #[cfg(feature = "embassy")]
                    if self.rx_buf[0] & 1 == 0 {
                        self.power.activity(&mut self.wifi);
                    }
                    self.rx_delivered += 1;
                    return Some((
                        WifiRxToken {
                            buf: &mut self.rx_buf[..len],
                        },
                        WifiTxToken {
                            wifi: &mut self.wifi,
                            #[cfg(feature = "embassy")]
                            power: &mut self.power,
                        },
                    ));
                }
                if !self.wifi.ingress_pending() {
                    break;
                }
            }
            self.rx_delivered = 0;
            #[cfg(feature = "wifi-ht")]
            self.wifi.ba.arm(cx);
            // If the 16-frame budget was exhausted with frames still queued, schedule an immediate
            // re-poll so queued packets never stall waiting for another IRQ edge.
            if self.wifi.ingress_pending() {
                cx.waker().wake_by_ref();
            } else {
                pac::WIFI
                    .txrx_int_enable()
                    .write_value(self.wifi.irqs.mask());
            }
            None
        }

        fn transmit(&mut self, _cx: &mut Context<'_>) -> Option<Self::TxToken<'_>> {
            #[cfg(feature = "embassy")]
            if matches!(self.power, Power::BufferedUntil(_)) {
                NET_WAKER.register(_cx.waker());
                self.power.activity(&mut self.wifi);
            }
            if !self.wifi.associated {
                return None;
            }
            #[cfg(feature = "wifi-ht")]
            if self.wifi.batch.full() {
                self.wifi.poll_egress(_cx);
                if self.wifi.batch.full() {
                    return None;
                }
            }
            Some(WifiTxToken {
                wifi: &mut self.wifi,
                #[cfg(feature = "embassy")]
                power: &mut self.power,
            })
        }

        fn link_state(&mut self, cx: &mut Context<'_>) -> LinkState {
            // Embassy checks the link after each smoltcp egress batch. Submit
            // the tail even when no further packet arrives to trigger a retry.
            #[cfg(feature = "wifi-ht")]
            {
                self.wifi.flush_held();
                self.wifi.poll_egress(cx);
            }
            #[cfg(not(feature = "wifi-ht"))]
            {
                NET_WAKER.register(cx.waker());
                super::account_tx(self.wifi.finish_data());
            }
            #[cfg(feature = "embassy")]
            if self.power.poll(&mut self.wifi, cx) {
                return LinkState::Up;
            }
            #[cfg(feature = "embassy")]
            if let Some(recovery) = &mut self.recovery {
                let was_up = self.wifi.associated;
                recovery.poll(&mut self.wifi, cx);
                if !was_up && self.wifi.associated {
                    // Give DHCP a full awake interval after the synchronous join.
                    self.power.activity(&mut self.wifi);
                }
            }
            if self.wifi.associated {
                LinkState::Up
            } else {
                LinkState::Down
            }
        }

        fn capabilities(&self) -> Capabilities {
            let mut caps = Capabilities::default();
            // Embassy Ethernet MTU includes the 14-byte Ethernet II header (1500 IP + 14).
            caps.max_transmission_unit = 1514;
            // smoltcp also uses this to cap the advertised TCP receive window.
            // A 44 KiB HT ring holds a full 24-MPDU burst including RX headers,
            // descriptors and wrap slack. Preserve the legacy 16 KiB budget.
            caps.max_burst_size = Some(if cfg!(feature = "wifi-ht") { 16 } else { 6 });
            caps
        }

        fn hardware_address(&self) -> HardwareAddress {
            HardwareAddress::Ethernet(self.wifi.mac)
        }
    }
}

#[cfg(all(feature = "wifi-net", feature = "embassy"))]
pub use embassy_net_impl::Reassociate;
#[cfg(feature = "wifi-net")]
pub use embassy_net_impl::{WifiNetDriver, WifiRxToken, WifiTxToken};

/// Borrow complete tagged elements only. A truncated final element has no value.
#[cfg(all(feature = "embassy", feature = "wifi-net"))]
fn elements(mut ies: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    core::iter::from_fn(move || {
        let [id, n, rest @ ..] = ies else { return None };
        let (ie, tail) = rest.split_at_checked(*n as usize)?;
        ies = tail;
        Some((*id, ie))
    })
}

#[cfg(all(feature = "embassy", feature = "wifi-net"))]
struct Dtim {
    observed_us: u64,
    interval_us: u64,
    next_us: u64,
}

#[cfg(all(feature = "embassy", feature = "wifi-net"))]
impl Dtim {
    fn from_beacon(body: &[u8], observed_us: u64) -> Option<Self> {
        let (fixed, ies) = body.split_first_chunk::<12>()?;
        let interval_us = u64::from(u16::from_le_bytes([fixed[8], fixed[9]])) * 1024;
        let (_, tim) = elements(ies).find(|(id, _)| *id == 5)?;
        let &[count, period, control, _, ..] = tim else {
            return None;
        };
        // A DTIM with buffered group traffic keeps us awake until a new beacon.
        if interval_us == 0 || count >= period || (count == 0 && control & 1 != 0) {
            return None;
        }
        let intervals = if count == 0 { period } else { count };
        // Subtract the AP's beacon transmit delay relative to the nominal TBTT.
        let tsf = u64::from_le_bytes(fixed[..8].try_into().ok()?);
        let next_us = interval_us * u64::from(intervals) - tsf % interval_us;
        Some(Self {
            observed_us,
            interval_us,
            next_us,
        })
    }

    fn allows_idle(&self) -> bool {
        // Bound both the age of this estimate and the idle + wake budget.
        // The extra 25 ms covers MAC activation and receive scheduling slack.
        let age = mtime_now_us().wrapping_sub(self.observed_us);
        age < self.interval_us && self.next_us.saturating_sub(age) > 45_000
    }
}

fn parse_beacon_or_probe_resp(frame: &[u8], fallback_channel: u8, rssi_dbm: i8) -> Option<ApInfo> {
    if frame.len() < 36 {
        return None;
    }
    // Frame Control byte 0: Type = 0 (Mgmt, bits 3..2), Subtype = 8 (Beacon) or 5 (Probe Resp)
    let fc0 = frame[0];
    if fc0 != 0x80 && fc0 != 0x50 {
        return None;
    }
    let mut bssid = [0u8; 6];
    bssid.copy_from_slice(&frame[16..22]);

    // Management header (24 bytes) + fixed parameters (12 bytes: timestamp 8 + interval 2 + cap 2)
    let mut ssid = [0u8; 32];
    let mut ssid_len = 0u8;
    let mut channel = fallback_channel;
    let mut rsn_group_cipher = None;
    let mut spp_amsdu_required = false;
    let mut sae_supported = false;
    let mut sae_h2e = false;
    let mut mfpc = false;
    let mut mfpr = false;
    let mut idx = 36usize;
    while idx + 2 <= frame.len() {
        let id = frame[idx];
        let len = frame[idx + 1] as usize;
        if idx + 2 + len > frame.len() {
            break;
        }
        match id {
            0 => {
                let take = len.min(32);
                ssid[..take].copy_from_slice(&frame[idx + 2..idx + 2 + take]);
                ssid_len = take as u8;
            }
            3 if len == 1 => {
                let ds_ch = frame[idx + 2];
                if (1..=14).contains(&ds_ch) {
                    channel = ds_ch;
                }
            }
            48 if len >= 6 => {
                // RSN IE: version[2] + group_cipher[4]
                let mut gc = [0u8; 4];
                gc.copy_from_slice(&frame[idx + 4..idx + 8]);
                rsn_group_cipher = Some(gc);
                // RSN capabilities follow pairwise cipher and AKM suite lists.
                let mut rest = &frame[idx + 8..idx + 2 + len];
                let mut truncated = false;
                for list_idx in 0..2 {
                    if rest.is_empty() {
                        break;
                    }
                    let Some(count_bytes) = rest.get(..2) else {
                        truncated = true;
                        break;
                    };
                    let count = u16::from_le_bytes([count_bytes[0], count_bytes[1]]);
                    let list_bytes = 4 * usize::from(count);
                    let Some((suites, next)) = rest[2..].split_at_checked(list_bytes) else {
                        truncated = true;
                        break;
                    };
                    if list_idx == 1 {
                        sae_supported |= suites
                            .as_chunks::<4>()
                            .0
                            .contains(&[0x00, 0x0F, 0xAC, 0x08]);
                    }
                    rest = next;
                }
                if !truncated && let [cap0, cap1, ..] = rest {
                    mfpr |= cap0 & 0x40 != 0;
                    mfpc |= cap0 & 0x80 != 0;
                    spp_amsdu_required |= cap1 & 8 != 0;
                }
            }
            // RSNXE (Element ID 244, IEEE 802.11-2020 §9.4.2.241): octet 0 bit 5 = SAE H2E.
            244 if len >= 1 => {
                sae_h2e |= (frame[idx + 2] & 0x20) != 0;
            }
            _ => {}
        }
        idx += 2 + len;
    }

    Some(ApInfo {
        bssid,
        ssid,
        ssid_len,
        channel,
        rssi_dbm,
        rsn_group_cipher,
        spp_amsdu_required,
        sae_supported,
        sae_h2e,
        mfpc,
        mfpr,
    })
}

const MODEM_INIT_CORE_TAIL: &[(usize, u32, u32)] = &[
    // 40 MHz XTAL LO SDM scaling constants from rfc_xtal_cfg[4] (0x2000_11C0..11CC).
    (0x2000_11C0, 0xFFFF_F000, 0x0000_097E),
    (0x2000_11C4, 0xE000_0000, 0x1440_0000),
    (0x2000_11C8, 0xFFF0_0000, 0x0002_2222),
    (0x2000_11CC, 0xFFF0_0000, 0x0002_AAAB),
    (0x2000_1004, 0xFFFF_F7FF, 0x0000_0000),
    (0x2000_126C, 0xFFFF_FFF7, 0x0000_0000),
    (0x2000_1268, 0xFFFF_0000, 0x0000_1040),
    (0x2000_1004, 0xFFFF_FFFD, 0x0000_0002),
    (0x2000_102C, 0xFFFF_FFFB, 0x0000_0004),
    (0x2000_163C, 0xFFFF_FF7F, 0x0000_0080),
    (0x2000_163C, 0xFFFF_7FFF, 0x0000_8000),
    (0x2000_163C, 0xFFFF_FF80, 0x0000_0000),
    (0x2000_163C, 0xFFFF_80FF, 0x0000_0000),
    (0x2000_102C, 0xFFFF_FFFD, 0x0000_0002),
    (0x2000_102C, 0xFFFF_BFFF, 0x0000_4000),
    (0x2000_102C, 0xFFFF_FFDF, 0x0000_0020),
    (0x2000_1400, 0xFF7F_FFFF, 0x0080_0000),
    (0x2000_1400, 0xFFFF_7FFF, 0x0000_8000),
    (0x2000_1400, 0xFFFF_BFFF, 0x0000_4000),
    (0x2000_1400, 0xFFFF_FDFF, 0x0000_0200),
    (0x2000_1400, 0xFFFF_FEFF, 0x0000_0100),
    (0x2000_0544, 0xFFFF_FFFB, 0x0000_0000),
    (0x2000_1220, 0xF7FF_FFFF, 0x0000_0000),
    (0x2000_2CA8, 0xF0FF_FFFF, 0x0700_0000),
    (0x2000_2C0C, 0xFFFF_FCFF, 0x0000_0000),
    (0x2000_2C0C, 0xFFFF_FF0F, 0x0000_0050),
    (0x2000_2C0C, 0xFFFF_FFF0, 0x0000_0005),
    (0x2000_2C60, 0xFFFF_FC00, 0x0000_000A),
    (0x2000_2C3C, 0xBFFF_FFFF, 0x0000_0000),
    (0x2000_2C38, 0xF7FF_FFFF, 0x0000_0000),
    (0x2000_2C68, 0xFFFF_FFF0, 0x0000_0008),
    (0x2000_2C7C, 0xFFFF_FFF0, 0x0000_0008),
    (0x2000_2C6C, 0xFFFF_FFF0, 0x0000_0008),
    (0x2000_2C80, 0xFFFF_FFF0, 0x0000_0008),
    (0x2000_2C20, 0xFFFE_00FF, 0x0001_0000),
    (0x2000_2C70, 0xF03F_FFFF, 0x0200_0000),
    (0x2000_2C70, 0xFFC0_FFFF, 0x0004_0000),
    (0x2000_2C70, 0xFFFF_03FF, 0x0000_4000),
    (0x2000_2C70, 0xFFFF_FC0F, 0x0000_0080),
    (0x2000_2C70, 0xFFFF_FFF0, 0x0000_0008),
    (0x2000_2C84, 0xF03F_FFFF, 0x0200_0000),
    (0x2000_2C84, 0xFFC0_FFFF, 0x0008_0000),
    (0x2000_2C84, 0xFFFF_03FF, 0x0000_1000),
    (0x2000_2C84, 0xFFFF_FC0F, 0x0000_0020),
    (0x2000_2C84, 0xFFFF_FFF0, 0x0000_000B),
    (0x2000_288C, 0xFF80_3FFF, 0x0001_4000),
    (0x2000_2890, 0xFE01_FFFF, 0x01B8_0000),
    (0x2000_2D10, 0xF03F_FFFF, 0x0200_0000),
    (0x2000_2D10, 0xFFC0_FFFF, 0x0004_0000),
    (0x2000_2D10, 0xFFFF_03FF, 0x0000_8000),
    (0x2000_2D10, 0xFFFF_FC0F, 0x0000_0080),
    (0x2000_2D10, 0xFFFF_FFF0, 0x0000_0008),
    (0x2000_2C78, 0xF03F_FFFF, 0x0600_0000),
    (0x2000_2C78, 0xFFC0_FFFF, 0x000C_0000),
    (0x2000_2C78, 0xFFFF_03FF, 0x0000_1800),
    (0x2000_2C78, 0xFFFF_FC0F, 0x0000_0030),
    (0x2000_2C78, 0xFFFF_FFF0, 0x0000_000B),
    (0x2000_282C, 0xFFFC_00FF, 0x0000_2C00),
    (0x2000_282C, 0xFFFF_FF00, 0x0000_0010),
    (0x2000_2808, 0xFF7F_FFFF, 0x0000_0000),
    (0x2000_1004, 0xFFFF_FFFD, 0x0000_0002),
    (0x2000_102C, 0xFFFF_FFDF, 0x0000_0000),
    (0x2000_1094, 0xFFFE_FFFF, 0x0001_0000),
    (0x2000_1080, 0xBFFF_FFFF, 0x4000_0000),
    (0x2000_28A8, 0x0000_0000, 0x0000_00C8),
    (0x2000_12C4, 0xFFFF_FFFD, 0x0000_0002),
    (0x2000_12C4, 0xFFFF_FFFE, 0x0000_0000),
    (0x24C0_C01C, 0xFFFF_FC00, 0x0000_0050),
    (0x24C0_C020, 0xFFFF_FC00, 0x0000_0050),
    (0x2000_126C, 0xFFF0_03FF, 0x0001_4000),
    (0x2000_1268, 0xC00F_FFFF, 0x0E00_0000),
    (0x24C0_C01C, 0xFC00_FFFF, 0x0001_0000),
    (0x24C0_C020, 0xFC00_FFFF, 0x0005_0000),
    (0x24C0_C02C, 0xFFFF_FF00, 0x0000_000F),
    (0x2000_1504, 0xFFFF_FFEF, 0x0000_0010),
    (0x2000_1514, 0xFFFF_FFEF, 0x0000_0010),
    (0x24C0_C018, 0xFFFF_FC00, 0x0000_0050),
    (0x2000_126C, 0xC00F_FFFF, 0x0780_0000),
];

fn crm_init() {
    rf::mmio_rmw(0x2494_0010, 0xF7FF_FFFF, 0x0800_0000);
}

fn crm_mdm_reset() {
    rf::mmio_write(0x2494_0018, 0x11);
    rf::delay_us(1);
    rf::mmio_write(0x2494_0018, 0x00);
    rf::delay_us(1);
}

fn crm_clk_set_20m() {
    rf::mmio_rmw(0x2494_0008, !0x30, 0);
    rf::mmio_rmw(0x2494_0008, !0xC0, 0);
}

const PHY_INIT_PRE_AGC: &[(usize, u32, u32)] = &[
    (0x24C0_0870, 0xFEFF_FFFF, 0x0100_0000),
    (0x24C0_0324, 0xFFC0_FFFF, 0x002D_0000),
    (0x24C0_0848, 0x0000_0000, 0x1000_0000),
    (0x24C0_0844, 0x0000_0000, 0x1000_0000),
    (0x24C0_08D4, 0xFC00_FFFF, 0x008C_0000),
    (0x24C0_08D8, 0xFFFF_FC00, 0x0000_006B),
    (0x24C0_08D8, 0xFC00_FFFF, 0x0089_0000),
    (0x24C0_08E0, 0xFFFF_FC00, 0x0000_0032),
    (0x24C0_08E4, 0x0000_0000, 0x0074_0000),
    (0x24C0_08E0, 0xFC00_FFFF, 0x0086_0000),
    (0x24C0_0814, 0xFFF0_0FFF, 0x0000_A000),
    (0x24C0_0894, 0xFFEF_FFFF, 0x0010_0000),
    (0x24C0_0834, 0xFFFF_FFEF, 0x0000_0000),
    (0x2494_0010, 0xF7FF_FFFF, 0x0800_0000),
    (0x24C0_B100, 0xFFFF_80FF, 0x0000_5000),
    (0x24C0_B100, 0xFFFF_FF80, 0x0000_0050),
];

const PHY_INIT_POST_AGC: &[(usize, u32, u32)] = &[
    (0x24C0_B390, 0xFFFE_FFFF, 0x0001_0000),
    (0x24C0_B390, 0xFFFF_FBFF, 0x0000_0000),
    (0x24C0_B3A4, 0xFFFF_FF00, 0x0000_0000),
    (0x24C0_B3A4, 0xFFFF_00FF, 0x0000_0000),
    (0x24C0_B394, 0xFF00_FFFF, 0x00F8_0000),
    (0x24C0_B398, 0xFFFF_00FF, 0x0000_9E00),
    (0x24C0_B3C4, 0xFFFF_FF00, 0x0000_00CE),
    (0x24C0_B364, 0xE0FF_FFFF, 0x0800_0000),
    (0x24C0_B364, 0xFFC0_FFFF, 0x003C_0000),
    (0x24C0_B364, 0xFFFF_C0FF, 0x0000_3900),
    (0x24C0_B364, 0xFFFF_FFC0, 0x0000_003A),
    (0x24C0_B368, 0xFFC0_0FFF, 0x0027_0000),
    (0x24C0_B368, 0xFFFF_FC00, 0x0000_0270),
    (0x24C0_B36C, 0xFFFF_FF00, 0x0000_0010),
    (0x24C0_B36C, 0xFFFF_F8FF, 0x0000_0400),
    (0x24C0_B36C, 0xFF00_FFFF, 0x0020_0000),
    (0x24C0_B36C, 0xF8FF_FFFF, 0x0500_0000),
    (0x24C0_B370, 0xFF80_FFFF, 0x0058_0000),
    (0x24C0_B3C0, 0x00FF_FFFF, 0x1800_0000),
    (0x24C0_B3C4, 0xFF00_FFFF, 0x00F3_0000),
    (0x24C0_B3C4, 0x00FF_FFFF, 0xE200_0000),
    (0x24C0_B3A0, 0xFFFF_FF00, 0x0000_009C),
    (0x24C0_B3C0, 0xFFFF_FF00, 0x0000_00B0),
    (0x24C0_B3C0, 0xFFFF_00FF, 0x0000_A000),
    (0x24C0_B380, 0xFFF0_3FFF, 0x000F_8000),
    (0x24C0_B380, 0xFC0F_FFFF, 0x0370_0000),
    (0x24C0_B380, 0x03FF_FFFF, 0x0400_0000),
    (0x24C0_B380, 0xFFFF_DFFF, 0x0000_0000),
    (0x24C0_B380, 0xFFFF_E3FF, 0x0000_0400),
    (0x24C0_B384, 0x03FF_FFFF, 0x0000_0000),
    (0x24C0_B384, 0xFC0F_FFFF, 0x0370_0000),
    (0x24C0_B384, 0xFFF0_3FFF, 0x0005_0000),
    (0x24C0_B384, 0xFFFF_DFFF, 0x0000_0000),
    (0x24C0_B384, 0xFFFF_E3FF, 0x0000_0800),
    (0x24C0_B388, 0x03FF_FFFF, 0x3C00_0000),
    (0x24C0_B388, 0xFC0F_FFFF, 0x0170_0000),
    (0x24C0_B388, 0xFFF0_3FFF, 0x000A_8000),
    (0x24C0_B388, 0xFFFF_DFFF, 0x0000_0000),
    (0x24C0_B388, 0xFFFF_E3FF, 0x0000_1400),
    (0x24C0_B38C, 0x03FF_FFFF, 0x6400_0000),
    (0x24C0_B38C, 0xFC0F_FFFF, 0x0360_0000),
    (0x24C0_B38C, 0xFFF0_3FFF, 0x000E_0000),
    (0x24C0_B38C, 0xFFFF_E3FF, 0x0000_1400),
    (0x24C0_C830, 0x03FF_FFFF, 0xFC00_0000),
    (0x24C0_C830, 0xFC0F_FFFF, 0x0010_0000),
    (0x24C0_C830, 0xFFF0_3FFF, 0x000D_8000),
    (0x24C0_C830, 0xFFFF_E3FF, 0x0000_1400),
    (0x24C0_C838, 0xFFF8_0000, 0x0000_0120),
    (0x24C0_C83C, 0xFFF0_0000, 0x0000_0040),
    (0x24C0_C840, 0xFFC0_0000, 0x0000_0036),
    (0x24C0_B004, 0x0000_0000, 0x0000_0001),
    (0x24C0_B390, 0xFFFF_FFFC, 0x0000_0001),
    (0x24C0_B3BC, 0x0000_0000, 0x007A_1200),
    (0x24C0_B414, 0xFFFF_FEFF, 0x0000_0100),
    (0x24C0_C864, 0x0000_0000, 0x0000_C078),
    (0x24C0_C834, 0xFFFF_FFFC, 0x0000_0001),
    (0x24C0_B304, 0xFFFF_80FF, 0x0000_4B00),
    (0x24C0_B304, 0x80FF_FFFF, 0x4B00_0000),
    (0x24C0_B440, 0x0000_0000, 0x0000_0001),
    (0x24C0_C834, 0x0000_0000, 0x0000_0042),
    (0x24C0_C860, 0x0000_0000, 0x0000_1EC0),
    (0x24C0_B390, 0xFFFF_FF0F, 0x0000_0010),
    (0x24C0_B3B4, 0x0000_0000, 0x00D4_06F8),
    (0x2000_108C, 0xFFFF_FFF0, 0x0000_0007),
    (0x24C0_C814, 0xFFFF_FFFC, 0x0000_0002),
    (0x24C0_C814, 0xFFFF_FFC3, 0x0000_0008),
    (0x24C0_C814, 0xFFFF_FC3F, 0x0000_0080),
    (0x24C0_C040, 0xFE0F_FFFF, 0x00E0_0000),
    (0x24C0_C040, 0xFFF0_7FFF, 0x0002_0000),
    (0x24C0_C044, 0xFFFF_00FF, 0x0000_0800),
    (0x24C0_C044, 0xFFFF_FF00, 0x0000_0000),
];

fn phy_init() {
    crm_init();
    crm_mdm_reset();

    // Derive MDMCONF (0x24C0_0800), RXMODE (0x24C0_0820), TXMODE (0x24C0_0824) from HDMCONFIG
    // (0x24C0_0000), matching phy_init in libbl616_phyrf.a.
    let caps = pac::WIFI.hdm_config().read();
    let hdm = caps.0;
    let nrx_m1 = ((hdm >> 4) & 0xF).saturating_sub(1);
    let ntx_m1 = ((hdm >> 8) & 0xF).saturating_sub(1);
    let nss_m1 = ((hdm >> 12) & 0xF).saturating_sub(1);
    let he = u32::from(caps.he());
    let ldpc_tx = u32::from(caps.ldpc_tx());
    let ldpc_rx = u32::from(caps.ldpc_rx());
    let mu_rx = u32::from(caps.mu_mimo_rx());
    let bw_cap = (hdm >> 24) & 3;
    let ht_en = u32::from(((hdm >> 22) & 1) != 0 || bw_cap != 0);

    // MDMCONF: bits 11:8 = ntx-1, bits 7:4 = ntx-1 (phy_init writes ntx-1 to both), bits 3:0 = 0 (20M).
    rf::mmio_rmw(0x24C0_0800, 0xFFFF_F00F, (ntx_m1 << 8) | (ntx_m1 << 4));

    // RXMODE: gate HE MU reception on both HE and MU-MIMO RX support.
    let rxmode = 0x0000_0205
        | (ntx_m1 << 4)
        | (nss_m1 << 12)
        | (ldpc_rx << 8)
        | (ht_en << 1)
        | (he << 21)
        | (he << 20)
        | ((he & mu_rx) << 28);
    rf::mmio_write(0x24C0_0820, rxmode);

    // TXMODE mirrors the PHY bandwidth, LDPC and HE capabilities.
    let txmode = 0x0000_0005
        | (ntx_m1 << 4)
        | (nrx_m1 << 20)
        | (bw_cap << 24)
        | (ldpc_tx << 8)
        | (ht_en << 1)
        | (he << 17);
    rf::mmio_write(0x24C0_0824, txmode);

    for &(addr, pres, set) in PHY_INIT_PRE_AGC {
        rf::mmio_rmw(addr, pres, set);
    }

    // Load 2048-byte AGC microcode RAM at 0x24C0_A000.
    rf::mmio_rmw(0x24C0_B390, 0xFFFF_EFFF, 0x0000_1000);
    rf::mmio_rmw(0x2494_0010, 0xDFFF_FFFF, 0x2000_0000);
    for (i, &w) in AGCMEM.iter().enumerate() {
        rf::mmio_write(0x24C0_A000 + i * 4, w);
    }
    rf::mmio_rmw(0x2494_0010, 0xDFFF_FFFF, 0x0000_0000);
    rf::mmio_rmw(0x24C0_B390, 0xFFFF_EFFF, 0x0000_0000);

    for &(addr, pres, set) in PHY_INIT_POST_AGC {
        rf::mmio_rmw(addr, pres, set);
    }

    // rc2_config_rxgain(0): program AGC RX gain table (0x24C0_C080..C088).
    rf::mmio_write(0x24C0_C080, 0x201A_130E);
    rf::mmio_write(0x24C0_C084, 0x3932_2D26);
    rf::mmio_rmw(0x24C0_C088, 0xFFFF_FF00, 0x0000_003F);

    // bba_init(): configure baseband analog/AGC interface and MAC/PHY bridge.
    rf::mmio_rmw(0x24C0_B390, 0xFFFF_FF0F, 0x0000_0010);
    rf::mmio_rmw(0x24C0_C830, 0xFC0F_FFFF, 0x0010_0000);
    rf::mmio_rmw(0x2000_150C, 0xFFFF_FCFF, 0x0000_0000);
    rf::mmio_write(0x24B0_0700, 0x0000_0002);
    rf::mmio_write(0x24C0_B3B0, 0xAAAA_0301);
    rf::mmio_write(0x24C0_B3A8, 0x0055_0A0A);
    rf::mmio_write(0x24C0_B3AC, 0x1B5B_F2C2);
    rf::mmio_rmw(0x24C0_B3C0, 0xFFFF_FF00, 0x0000_00B0);
}

fn rfc_config_bandwidth_20m() {
    rf::mmio_rmw(0x2000_1220, 0xFEFF_FFFF, 0x0000_0000);
    rf::mmio_rmw(0x2000_1094, 0xEFFF_FFFF, 0x1000_0000);
    rf::mmio_rmw(0x2000_1094, 0xDFFF_FFFF, 0x2000_0000);
    rf::mmio_rmw(0x2000_1608, 0xDFFF_FFFF, 0x0000_0000);
    rf::mmio_rmw(0x2000_1228, 0xFFFF_FFFB, 0x0000_0000);
    rf::mmio_rmw(0x2000_1088, 0xFCFF_FFFF, 0x0200_0000);
    rf::mmio_rmw(0x2000_107C, 0xFFFF_FEFF, 0x0000_0000);
}

const PHY_SET_CH_20M_PRE: &[(usize, u32, u32)] = &[
    (0x24C0_B080, 0x0000_0000, 0x0000_0000),
    (0x24C0_0850, 0x0000_0000, 0x0000_0000),
    (0x24C0_0824, 0xFCFF_FFFF, 0x0000_0000),
    (0x24B0_0310, 0xFFFC_FFFF, 0x0000_0000),
    (0x24C0_0808, 0x0000_0000, 0xF7C0_FBFF),
    (0x24C0_0800, 0xFFFF_FFF0, 0x0000_0000),
    (0x24C0_0820, 0xFCFF_FFFF, 0x0000_0000),
    (0x24C0_08F0, 0xFFFF_FFFD, 0x0000_0000),
    (0x24C0_0894, 0xFEFF_FFFF, 0x0000_0000),
    (0x24C0_0838, 0x0000_0000, 0x0000_018C),
    (0x24C0_088C, 0xFFFF_00FF, 0x0000_5800),
    (0x24C0_081C, 0x0000_0000, 0x0200_0F0A),
    (0x24C0_0804, 0x00FF_FFFF, 0x1900_0000),
    (0x24C0_0834, 0x00FF_FFFF, 0x0100_0000),
    (0x24C0_B374, 0xFCFF_FFFF, 0x0300_0000),
    (0x24C0_0870, 0xFEFF_FFFF, 0x0100_0000),
    (0x24C0_084C, 0xFDFF_FFFF, 0x0000_0000),
    (0x24C0_B340, 0x0000_0000, 0x0000_0000),
    (0x24C0_B344, 0x0000_0000, 0x0000_0000),
    (0x24C0_B348, 0x0000_0000, 0x0000_0000),
    (0x24C0_0860, 0x0000_0000, 0x0000_7F05),
    (0x24C0_0814, 0x0000_0000, 0x4DA0_31E8),
    (0x24C0_0828, 0x0000_0000, 0x0110_1928),
    (0x24C0_08F4, 0x0000_0000, 0x0000_0707),
];

const PHY_SET_CH_20M_POST: &[(usize, u32, u32)] = &[
    // coeff_def (ch 1..13 filter coefficients at 0x24C0_0330..0340)
    (0x24C0_0330, 0x0000_0000, 0x0000_0000),
    (0x24C0_0334, 0x0000_0000, 0x0A02_FFFF),
    (0x24C0_0338, 0x0000_0000, 0x2328_2317),
    (0x24C0_033C, 0x0000_0000, 0xFF02_0A17),
    (0x24C0_0340, 0x0000_0000, 0x0000_00FF),
    (0x24C0_C80C, 0x00FF_FFFF, 0xA800_0000),
    (0x2000_1680, 0x0000_0000, 0x0000_0000),
    (0x2000_1684, 0x7FFF_FFFF, 0x8000_0000),
];

fn phy_hw_set_channel_20m(freq_mhz: u16) {
    crm_clk_set_20m();
    crm_mdm_reset();

    let inv_freq = (0x0400_0000u32 / u32::from(freq_mhz)) & 0x7FFF;
    rf::mmio_rmw(0x24C0_084C, 0xFFFF_8000, inv_freq);
    rf::mmio_write(0x24C0_08EC, 0x8000);

    for &(addr, pres, set) in PHY_SET_CH_20M_PRE {
        rf::mmio_rmw(addr, pres, set);
    }

    rfc_config_bandwidth_20m();
    rf::config_channel(freq_mhz);

    for &(addr, pres, set) in PHY_SET_CH_20M_POST {
        rf::mmio_rmw(addr, pres, set);
    }

    // bba_init() tail at end of phy_hw_set_channel
    rf::mmio_rmw(0x24C0_B390, 0xFFFF_FF0F, 0x0000_0010);
    rf::mmio_rmw(0x24C0_C830, 0xFC0F_FFFF, 0x0010_0000);
    rf::mmio_rmw(0x2000_150C, 0xFFFF_FCFF, 0x0000_0000);
    rf::mmio_write(0x24B0_0700, 0x0000_0002);
    rf::mmio_write(0x24C0_B3B0, 0xAAAA_0301);
    rf::mmio_write(0x24C0_B3A8, 0x0055_0A0A);
    rf::mmio_write(0x24C0_B3AC, 0x1B5B_F2C2);
    rf::mmio_rmw(0x24C0_B3C0, 0xFFFF_FF00, 0x0000_00B0);
}

const HAL_MACHW_INIT_REGS: &[(usize, u32, u32)] = &[
    (0x24B0_0404, 0x0000_0000, 0x0024_F637),
    (0x24B0_0400, 0xFFFF_FFFE, 0x0000_0001),
    (0x24B0_0400, 0xFFFF_FFFE, 0x0000_0000),
    (0x24B0_0400, 0x0000_0000, 0x0000_0068),
    (0x24B0_0400, 0xFFFF_FFFE, 0x0000_0001),
    (0x24B0_0400, 0xFFFF_FFDF, 0x0000_0000),
    (0x24B0_0410, 0x0000_0000, 0x0000_0001), // hal_machw_coex_default_init
    (0x24B0_00E4, 0xFFFF_FF00, 0x0000_003C), // MAC_CORE_CLK_FREQ = 60 MHz (crm_get_mac_freq)
    (0x24B0_00E4, 0xF003_FFFF, 0x0390_0000),
    (0x24B0_00EC, 0xC00F_FFFF, 0x01E0_0000),
    (0x24B0_00EC, 0xFFFF_FC00, 0x0000_001E),
    (0x24B0_00F0, 0xFFFF_FFFC, 0x0000_0001), // 60 MHz MAC clock (>59 MHz branch in hal_machw_init)
    (0x24B0_0104, 0xFFFF_FC00, 0x0000_003C),
    (0x24B0_004C, 0xFFFF_F7FF, 0x0000_0000),
    (0x24B0_00D8, 0x0000_0000, 0x0002_0B08),
    (0x24B0_004C, 0xFBFF_F83F, 0x0400_07C0),
    (0x24B0_004C, 0xFBFF_FFFF, 0x0000_0000),
    (0x24B0_0054, 0xFFFE_FFFF, 0x0001_0000),
    (0x24B0_0060, 0x0000_0000, 0x7FFF_FFDE),
    (0x24B0_0064, 0x0000_0000, 0xFF90_0064),
    (0x24B0_0150, 0x0000_0000, 0x0000_1000), // MAX_RX_LENGTH = 4096 bytes (g_macsw_config_MACSW_MAX_AMSDU_RX)
    (0x24B0_0224, 0x0000_0000, 0x0000_0000),
    (0x24B0_00A0, 0xFF00_0000, 0x00F6_1616), // TX power capability (phy_get_rf_gain_capab: max=0x16, min=-10)
    (0x24B0_009C, 0xE3FF_FFFF, 0x0400_0000), // ntx + 1 = 1 chain in bits 28:26
    (0x24B0_004C, 0xFFFF_EFFF, 0x0000_1000),
    (0x24B0_004C, 0xFFFF_DFFF, 0x0000_2000),
    (0x24B0_0510, 0x0000_0000, 0x0000_1C25),
    (0x24B0_0310, 0xFFFF_FF7F, 0x0000_0080),
    (0x24B0_004C, 0xFDFF_FFFF, 0x0200_0000),
    (0x24B0_0350, 0xFFFF_F8FF, 0x0000_0000),
    (0x24B0_0350, 0xFFFF_FF1F, 0x0000_0060),
    (0x24B0_0350, 0xFFFF_FFFB, 0x0000_0004),
    (0x24B0_0350, 0xFFFF_FFFE, 0x0000_0001),
    (0x24B0_004C, 0xFFF7_FFFF, 0x0008_0000),
    (0x24B0_0350, 0xF1FF_FFFF, 0x0000_0000),
    (0x24B0_0350, 0xFF00_FFFF, 0x0084_0000),
    (0x24B0_0350, 0xFFFF_FFFD, 0x0000_0002),
    (0x24B0_0100, 0xFFFF_FF00, 0x0000_0035),
    (0x24B0_0100, 0xFF00_FFFF, 0x0098_0000),
    (0x24B0_0100, 0xFFFF_00FF, 0x0000_F800),
];

fn machw_set_state(target: u32) -> Result<(), Error> {
    let w = pac::WIFI;
    w.state_cntrl().write_value((target & 0xF) << 4);
    let start = mtime_now_us();
    while (w.state_cntrl().read() & 0xF) != (target & 0xF) {
        if mtime_now_us().wrapping_sub(start) > 20_000 {
            return Err(Error::MacTimeout);
        }
        core::hint::spin_loop();
    }
    Ok(())
}

fn machw_init_monitor(
    rx1_start: u32,
    rx1_end: u32,
    rx2_start: u32,
    rx2_end: u32,
) -> Result<(), Error> {
    let w = pac::WIFI;

    // Platform DMA/MAC software reset (self-clearing; poll until bit 0 clears).
    w.dma_sw_rst().write_value(1);
    let rst_start = mtime_now_us();
    while (w.dma_sw_rst().read() & 0xFF) != 0 {
        if mtime_now_us().wrapping_sub(rst_start) > 10_000 {
            return Err(Error::MacTimeout);
        }
        core::hint::spin_loop();
    }

    for &(addr, pres, set) in HAL_MACHW_INIT_REGS {
        rf::mmio_rmw(addr, pres, set);
    }

    // Program hardware circular RX ring buffers 1 & 2 (matching rxl_hwdesc_init + rxl_hwdesc_monitor).
    w.rx_buf1_start().write_value(rx1_start);
    w.rx_buf1_end().write_value(rx1_end - 4);
    w.rx_buf1_rd().write_value(rx1_start);
    w.rx_buf1_wr().write_value(rx1_start);
    w.rx_buf2_start().write_value(rx2_start);
    w.rx_buf2_end().write_value(rx2_end - 4);
    w.rx_buf2_rd().write_value(rx2_start);
    w.rx_buf2_wr().write_value(rx2_start);
    w.rx_buf_cfg().write_value(0x2000_1105);
    rf::mmio_write(0x24B0_010C, 0x000F_8025);
    rf::mmio_rmw(0x24B0_0324, 0xFFFF_FBFF, 0x0000_0400);

    // Passive monitor mode: disable ACK/CTS/BAR auto-responses (0xE700 matching hal_machw_monitor_mode)
    // and accept all valid frames.
    w.mac_cntrl_1()
        .modify(|v| *v = (*v & 0xFFFE_3FFF) | 0x0000_E700);
    w.rx_cntrl().write_value(0x7FFF_FFDE);
    w.gen_int_enable().write_value(0);
    w.txrx_int_enable().write_value(0);
    w.gen_int_ack().write_value(0xFFFF_FFFF);
    w.txrx_int_ack().write_value(0xFFFF_FFFF);

    Ok(())
}
