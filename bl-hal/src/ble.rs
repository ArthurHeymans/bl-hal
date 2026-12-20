//! Pure-Rust Bluetooth Low Energy (BLE 5.x) baseband driver for BL616/BL618.
//!
//! Drives the on-chip RivieraWaves RW-DM (`0x2800_0000`), RW-BLE (`0x2800_0800`), and
//! Exchange Memory (`0x2801_0000`, `EM_32K`) directly. Constructed exclusively through
//! [`crate::wb::Wb<crate::wb::layout::Em32, crate::wb::state::Ready>`].

use core::marker::PhantomData;
#[cfg(feature = "embassy")]
use core::sync::atomic::{AtomicBool, Ordering};

#[cfg(feature = "embassy")]
use embassy_sync::waitqueue::AtomicWaker;

#[cfg(feature = "ble-hci")]
use crate::crypto::{Aes, AesKey};
#[cfg(feature = "embassy")]
use crate::interrupt::typelevel::{Binding, Handler, Interrupt as _};
use crate::pac;
use crate::peripherals::WB;
use crate::rf::{self, CalSummary, RfError};
#[cfg(feature = "ble-hci")]
use crate::trng::Trng;

#[cfg(feature = "embassy")]
static DM_WAKER: AtomicWaker = AtomicWaker::new();
#[cfg(feature = "embassy")]
static DM_IRQ_BOUND: AtomicBool = AtomicBool::new(false);

/// Interrupt handler for RW-DM (`DM`, CLIC IRQ 61) enabling interrupt-driven BLE event waits.
#[cfg(feature = "embassy")]
pub struct DmInterruptHandler {
    _private: (),
}

#[cfg(feature = "embassy")]
impl Handler<crate::interrupt::typelevel::DM> for DmInterruptHandler {
    unsafe fn on_interrupt() {
        // Mask CLIC IRQ 61 (keeping `dm_int_cntl1` enabled so `dm_int_stat1` stays readable)
        // until `wait_dm_fifo_until` re-arms it after the task drains `dm_act_fifo_stat`.
        crate::interrupt::typelevel::DM::disable();
        DM_WAKER.wake();
    }
}

#[cfg(feature = "ble-hci")]
async fn wait_dm_fifo_until(deadline: embassy_time::Instant) {
    if !DM_IRQ_BOUND.load(Ordering::Acquire) {
        embassy_futures::yield_now().await;
        return;
    }
    let _irq_guard = embassy_hal_internal::drop::OnDrop::new(|| {
        crate::interrupt::typelevel::DM::disable();
    });
    let fifo_fut = core::future::poll_fn(|cx| {
        if (pac::BLE.dm_int_stat1().read() & 0x0000_8000) != 0 {
            return core::task::Poll::Ready(());
        }
        DM_WAKER.register(cx.waker());
        unsafe { crate::interrupt::typelevel::DM::enable() };
        if (pac::BLE.dm_int_stat1().read() & 0x0000_8000) != 0 {
            crate::interrupt::typelevel::DM::disable();
            core::task::Poll::Ready(())
        } else {
            core::task::Poll::Pending
        }
    });
    let _ = embassy_futures::select::select(fifo_fut, embassy_time::Timer::at(deadline)).await;
}

/// Cancel an Exchange Table entry and drain pending DM FIFO events.
fn cancel_et_raw(et_idx: u8) {
    let et = (et_idx as usize) * ET_STRIDE;
    let cur = em::read_u16(et);
    em::write_u16(et, (cur & !0x0038) | 0x0018);
    fence_w_o();
    for _ in 0..ET_COUNT {
        let stat = pac::BLE.dm_int_stat1().read();
        if stat & 0x0000_8000 == 0 {
            break;
        }
        let _ = pac::BLE.dm_act_fifo_stat().read();
        pac::BLE.dm_int_ack1().write_value(0x0000_8000);
    }
}

/// Base address and size of the 32 KiB BLE Exchange Memory window (`EM_32K`).
const EM_BASE: usize = 0x2801_0000;
const EM_SIZE: usize = 32 * 1024;
/// Number of Exchange Table entries (`0x0000..0x0100`, 16 bytes each).
const ET_COUNT: usize = 16;
const ET_STRIDE: usize = 0x10;

/// Control Structure table (`0x0120`, 148 bytes = `0x94` each).
const EM_CS_BASE: usize = 0x0120;
const EM_CS_STRIDE: usize = 0x94;
const EM_CS_WORD_BASE: u16 = (EM_CS_BASE / 4) as u16; // 0x0048

/// Whitelist (`0x052C`, 9 entries × 12 bytes) and RAL (`0x0598`, 2 entries × 56 bytes).
const EM_WL_COUNT: u32 = 9;
const EM_WL_WORD_BASE: u16 = 0x014B; // 0x052C / 4
const EM_RAL_WORD_BASE: u16 = EM_WL_WORD_BASE + (EM_WL_COUNT as u16) * (12 / 4); // 0x0166 (0x0598 / 4)

/// RX descriptor ring (`0x0608`, 8 entries × 32 bytes = `0x20` each).
const EM_RXDESC_BASE: usize = 0x0608;
const EM_RXDESC_STRIDE: usize = 0x20;
const EM_RXDESC_COUNT: usize = 8;
const EM_RXDESC_WORD_BASE: u16 = (EM_RXDESC_BASE / 4) as u16; // 0x0182

/// TX descriptor table (`0x0708`, 16 bytes = `0x10` each).
const EM_TXDESC_BASE: usize = 0x0708;
const EM_TXDESC_WORD_BASE: u16 = (EM_TXDESC_BASE / 4) as u16; // 0x01C2

/// Advertising TX payload buffer (`0x0800`, 64 bytes), scan response buffer (`0x0840`, 64 bytes),
/// RX payload buffers (`0x0900`, 8 × 256 B), and connection TX payload buffers (`0x1200`, 4 × 256 B).
const EM_ADV_TXBUF_OFFSET: u16 = 0x0800;
const EM_SCAN_RSP_TXBUF_OFFSET: u16 = 0x0840;
const EM_RXBUF_BASE: u16 = 0x0900;
const EM_RXBUF_STRIDE: u16 = 0x0100;
const EM_CON_TXDESC_BASE: usize = EM_TXDESC_BASE + 2 * 0x10; // 0x0728
const EM_CON_TXDESC_WORD_BASE: u16 = (EM_CON_TXDESC_BASE / 4) as u16; // 0x01CA
const EM_CON_TXDESC_COUNT: usize = 4;
const EM_CON_TXBUF_BASE: u16 = 0x1200;
const EM_CON_TXBUF_STRIDE: u16 = 0x0100;

/// Advertising Access Address (`0x8E89BED6`) and CRC-24 init (`0x555555`).
const ADV_ACCESS_ADDR_LO: u16 = 0xBED6;
const ADV_ACCESS_ADDR_HI: u16 = 0x8E89;
const ADV_CRC_INIT_LO: u16 = 0x5555;
const ADV_CRC_INIT_HI: u16 = 0x0055;

/// RW-BLE Control Structure formats (`CS + 0x00`, bits 4:0).
const CS_FMT_SLV_CON: u16 = 0x03;
const CS_FMT_ADV: u16 = 0x04;
const CS_FMT_PASSIVE_SCAN: u16 = 0x08;
const CS_FMT_ACTIVE_SCAN: u16 = 0x09;

/// RX status error mask (`SYNC_ERR | RXTIME_ERR | LEN_ERR | CRC_ERR`).
const RXSTAT_ERR_MASK: u16 = 0x002D;

/// Maximum legacy advertising payload length (excluding the 6-byte AdvA).
pub const MAX_ADV_DATA_LEN: usize = 31;
/// Maximum BLE 5.x data-channel PDU payload length.
pub const MAX_DATA_PDU_LEN: usize = 251;

/// BLE Link Layer Data Channel LLID values.
pub const LLID_CONT_OR_EMPTY: u8 = 0x01;
pub const LLID_START: u8 = 0x02;
pub const LLID_CTRL: u8 = 0x03;

// BLE Link Layer Control Protocol (LLCP) opcodes (Core Spec Vol 6 Part B §2.4.2).
const LL_TERMINATE_IND: u8 = 0x02;
#[cfg(feature = "ble-hci")]
const LL_CONN_UPDATE_IND: u8 = 0x00;
#[cfg(feature = "ble-hci")]
const LL_CHANNEL_MAP_IND: u8 = 0x01;
#[cfg(feature = "ble-hci")]
const LL_ENC_REQ: u8 = 0x03;
#[cfg(feature = "ble-hci")]
const LL_ENC_RSP: u8 = 0x04;
#[cfg(feature = "ble-hci")]
const LL_START_ENC_REQ: u8 = 0x05;
#[cfg(feature = "ble-hci")]
const LL_START_ENC_RSP: u8 = 0x06;
#[cfg(feature = "ble-hci")]
const LL_UNKNOWN_RSP: u8 = 0x07;
#[cfg(feature = "ble-hci")]
const LL_FEATURE_REQ: u8 = 0x08;
#[cfg(feature = "ble-hci")]
const LL_FEATURE_RSP: u8 = 0x09;
#[cfg(feature = "ble-hci")]
const LL_PAUSE_ENC_REQ: u8 = 0x0A;
#[cfg(feature = "ble-hci")]
const LL_PAUSE_ENC_RSP: u8 = 0x0B;
#[cfg(feature = "ble-hci")]
const LL_VERSION_IND: u8 = 0x0C;
#[cfg(feature = "ble-hci")]
const LL_REJECT_IND: u8 = 0x0D;
#[cfg(feature = "ble-hci")]
const LL_PING_REQ: u8 = 0x12;
#[cfg(feature = "ble-hci")]
const LL_PING_RSP: u8 = 0x13;
#[cfg(feature = "ble-hci")]
const LL_LENGTH_REQ: u8 = 0x14;
#[cfg(feature = "ble-hci")]
const LL_LENGTH_RSP: u8 = 0x15;
#[cfg(feature = "ble-hci")]
const LL_PHY_REQ: u8 = 0x16;
#[cfg(feature = "ble-hci")]
const LL_PHY_RSP: u8 = 0x17;
#[cfg(feature = "ble-hci")]
const LL_PHY_UPDATE_IND: u8 = 0x18;

/// Maximum plaintext TX PDU length (leaves 4 bytes for the AES-CCM MIC inside 251-byte air PDUs).
#[cfg(feature = "ble-hci")]
pub(crate) const MAX_TX_DATA_OCTETS: u16 = (MAX_DATA_PDU_LEN - 4) as u16;
/// Maximum BLE 5.x TX/RX data PDU air time in microseconds (`251 B` on 1M PHY = 2120 us).
#[cfg(feature = "ble-hci")]
pub(crate) const MAX_DATA_TIME_US: u16 = 2120;

/// Cryptographic backend for BLE Link-Layer encryption (`SE_AES_0` + `SE_TRNG_0`).
#[cfg(feature = "ble-hci")]
pub trait BleCrypto {
    fn fill_random(&mut self, buf: &mut [u8]) -> Result<(), BleError>;
    fn encrypt_ecb(
        &mut self,
        key: &[u8; 16],
        input: &[u8; 16],
        output: &mut [u8; 16],
    ) -> Result<(), BleError>;
    fn ccm_encrypt_tag4(
        &mut self,
        key: &[u8; 16],
        nonce: &[u8; 13],
        aad: &[u8],
        payload: &mut [u8],
    ) -> Result<[u8; 4], BleError>;
    fn ccm_decrypt_tag4(
        &mut self,
        key: &[u8; 16],
        nonce: &[u8; 13],
        aad: &[u8],
        payload: &mut [u8],
        tag: &[u8; 4],
    ) -> Result<bool, BleError>;
}

/// Owned `SEC_ENG` AES + TRNG pair implementing [`BleCrypto`].
#[cfg(feature = "ble-hci")]
pub struct OwnedBleCrypto<'d> {
    pub trng: Trng<'d>,
    pub aes: Aes<'d>,
}

#[cfg(feature = "ble-hci")]
impl BleCrypto for OwnedBleCrypto<'_> {
    fn fill_random(&mut self, buf: &mut [u8]) -> Result<(), BleError> {
        self.trng.fill_bytes(buf).map_err(|_| BleError::CryptoFailed)
    }
    fn encrypt_ecb(
        &mut self,
        key: &[u8; 16],
        input: &[u8; 16],
        output: &mut [u8; 16],
    ) -> Result<(), BleError> {
        self.aes
            .encrypt_ecb(AesKey::Aes128(key), input, output)
            .map_err(|_| BleError::CryptoFailed)
    }
    fn ccm_encrypt_tag4(
        &mut self,
        key: &[u8; 16],
        nonce: &[u8; 13],
        aad: &[u8],
        payload: &mut [u8],
    ) -> Result<[u8; 4], BleError> {
        self.aes
            .ccm_encrypt_128_tag4(key, nonce, aad, payload)
            .map_err(|_| BleError::CryptoFailed)
    }
    fn ccm_decrypt_tag4(
        &mut self,
        key: &[u8; 16],
        nonce: &[u8; 13],
        aad: &[u8],
        payload: &mut [u8],
        tag: &[u8; 4],
    ) -> Result<bool, BleError> {
        self.aes
            .ccm_decrypt_128_tag4(key, nonce, aad, payload, tag)
            .map_err(|_| BleError::CryptoFailed)
    }
}

/// Shared [`BleCrypto`] adapter borrowing the singleton installed via
/// [`crate::crypto::install_shared`] (or `crate::embassy_crypto::install`).
#[cfg(feature = "ble-hci")]
pub struct SharedBleCrypto;

#[cfg(feature = "ble-hci")]
impl BleCrypto for SharedBleCrypto {
    fn fill_random(&mut self, buf: &mut [u8]) -> Result<(), BleError> {
        crate::crypto::with_trng(|trng| trng.fill_bytes(buf)).map_err(|_| BleError::CryptoFailed)
    }
    fn encrypt_ecb(
        &mut self,
        key: &[u8; 16],
        input: &[u8; 16],
        output: &mut [u8; 16],
    ) -> Result<(), BleError> {
        crate::crypto::with_aes(|aes| aes.encrypt_ecb(AesKey::Aes128(key), input, output))
            .map_err(|_| BleError::CryptoFailed)
    }
    fn ccm_encrypt_tag4(
        &mut self,
        key: &[u8; 16],
        nonce: &[u8; 13],
        aad: &[u8],
        payload: &mut [u8],
    ) -> Result<[u8; 4], BleError> {
        crate::crypto::with_aes(|aes| aes.ccm_encrypt_128_tag4(key, nonce, aad, payload))
            .map_err(|_| BleError::CryptoFailed)
    }
    fn ccm_decrypt_tag4(
        &mut self,
        key: &[u8; 16],
        nonce: &[u8; 13],
        aad: &[u8],
        payload: &mut [u8],
        tag: &[u8; 4],
    ) -> Result<bool, BleError> {
        crate::crypto::with_aes(|aes| aes.ccm_decrypt_128_tag4(key, nonce, aad, payload, tag))
            .map_err(|_| BleError::CryptoFailed)
    }
}

/// BLE device address in little-endian wire order (`addr[0]` is LSB).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BdAddr(pub [u8; 6]);

impl BdAddr {
    /// Convert a big-endian IEEE MAC address (e.g. from [`crate::efuse::read_mac`])
    /// into little-endian BLE wire order.
    pub const fn from_be_mac(mac: [u8; 6]) -> Self {
        Self([mac[5], mac[4], mac[3], mac[2], mac[1], mac[0]])
    }

    /// Return the address in big-endian human-readable order (`MSB..LSB`).
    pub const fn to_be_bytes(self) -> [u8; 6] {
        [
            self.0[5], self.0[4], self.0[3], self.0[2], self.0[1], self.0[0],
        ]
    }
}

/// BLE advertising address type (`TxAdd` / `RxAdd`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AddrType {
    Public = 0,
    Random = 1,
}

/// Legacy BLE advertising PDU type (`TXPHADV` / `RXPHADV` bits 3:0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AdvPduType {
    AdvInd = 0x0,
    AdvDirectInd = 0x1,
    AdvNonConnInd = 0x2,
    ScanReq = 0x3,
    ScanRsp = 0x4,
    ConnectInd = 0x5,
    AdvScanInd = 0x6,
}

impl AdvPduType {
    pub const fn from_bits(bits: u8) -> Option<Self> {
        match bits & 0x0F {
            0x0 => Some(Self::AdvInd),
            0x1 => Some(Self::AdvDirectInd),
            0x2 => Some(Self::AdvNonConnInd),
            0x3 => Some(Self::ScanReq),
            0x4 => Some(Self::ScanRsp),
            0x5 => Some(Self::ConnectInd),
            0x6 => Some(Self::AdvScanInd),
            _ => None,
        }
    }
}

/// Non-empty bitmask of primary BLE advertising channels (37, 38, 39).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdvChannels(u8);

impl AdvChannels {
    pub const CH37: u8 = 1 << 0;
    pub const CH38: u8 = 1 << 1;
    pub const CH39: u8 = 1 << 2;
    pub const ALL: Self = Self(Self::CH37 | Self::CH38 | Self::CH39);

    pub const fn new(mask: u8) -> Option<Self> {
        let m = mask & 0x07;
        if m == 0 { None } else { Some(Self(m)) }
    }

    pub const fn bits(self) -> u8 {
        self.0
    }
}

/// Received BLE advertising packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdvPacket {
    pub pdu_type: AdvPduType,
    pub addr_type: AddrType,
    pub addr: BdAddr,
    pub data: [u8; MAX_ADV_DATA_LEN],
    pub data_len: u8,
    pub rssi_dbm: i8,
}

impl AdvPacket {
    /// Slice of valid advertising payload bytes (after the 6-byte `AdvA`).
    pub fn payload(&self) -> &[u8] {
        &self.data[..self.data_len as usize]
    }
}

/// BLE scanning mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanType {
    /// Listen only (`ADV_*`), never transmit `SCAN_REQ`.
    Passive,
    /// Transmit `SCAN_REQ` on scannable advertisements to collect `SCAN_RSP` payloads.
    Active,
}

/// Result summary for a single scheduled advertising event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdvStats {
    pub tx_irqs: u16,
    pub rx_irqs: u16,
    pub skipped: bool,
}

/// Result summary for a passive scan window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanStats {
    pub packets_ok: u32,
    pub packets_err: u32,
    pub skipped: bool,
}

/// Parsed `CONNECT_IND` request received during connectable advertising.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectRequest {
    pub init_addr: BdAddr,
    pub init_addr_type: AddrType,
    pub access_addr: u32,
    pub crc_init: u32,
    pub win_size: u8,
    pub win_offset: u16,
    pub interval: u16,
    pub latency: u16,
    pub timeout: u16,
    pub ch_map: [u8; 5],
    pub hop: u8,
    pub sca: u8,
    pub ch_sel_2: bool,
    pub rx_hs: u32,
    pub rx_hus: u16,
}

/// Result summary for a single connection event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnEventStats {
    pub rx_packets: u16,
    pub rx_errors: u16,
    pub synced: bool,
    pub terminated: bool,
}

/// BLE driver error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BleError {
    Rf(RfError),
    ResetTimeout,
    PayloadTooLong,
    EventTimeout,
    TxQueueFull,
    Disconnected,
    CryptoFailed,
    InvalidState,
}

impl From<RfError> for BleError {
    fn from(e: RfError) -> Self {
        Self::Rf(e)
    }
}

/// Pure-Rust BL616/BL618 BLE 5.x baseband controller.
///
/// Created via [`crate::wb::Wb::into_ble`] or [`crate::wb::Wb::into_wifi_ble`].
pub struct Ble<'d> {
    _marker: PhantomData<&'d mut WB>,
    cal: CalSummary,
    bd_addr: BdAddr,
    tx_power_dbm: i8,
    et_idx: u8,
    rx_idx: u8,
}

impl<'d> Ble<'d> {
    /// Initialize RW-DM, RW-BLE, and Exchange Memory (`EM_32K` already established by `Wb<Em32, Ready>`).
    pub(crate) fn new_from_wb(cal: CalSummary, bd_addr: BdAddr) -> Result<Self, BleError> {
        // Enable BT/BLE2 AHB clock gate and pulse BTDM + BLE2 resets (M154 cannot coexist with BLE).
        critical_section::with(|_| {
            pac::GLB.cgen_cfg2().modify(|w| w.set_bt_ble2(true));
            pac::GLB.swrst_cfg0().modify(|w| {
                w.set_btdm(true);
                w.set_ble2(true);
            });
        });
        busy_delay_us(10);
        critical_section::with(|_| {
            pac::GLB.swrst_cfg0().modify(|w| {
                w.set_btdm(false);
                w.set_ble2(false);
            });
        });
        busy_delay_us(10);

        // 1. Soft-reset RW-DM core (`rwip_driver_init`).
        pac::BLE.dm_cntl().modify(|w| w.set_master_soft_rst(true));
        poll_until(|| !pac::BLE.dm_cntl().read().master_soft_rst(), 100_000)?;

        pac::BLE.dm_int_cntl1().write_value(0x0000_8000); // FIFOINT only
        pac::BLE.dm_int_ack1().write_value(0xFFFF_FFFF);
        pac::BLE.dm_enb_preset().write_value(0x1482_9015);
        pac::BLE.dm_timgen_cntl().write_value(0x0118_00C8);

        // 2. Soft-reset RW-BLE core (`lld_init`).
        pac::BLE.ble_cntl().modify(|w| w.set_rwble_en(false));
        pac::BLE.ble_cntl().modify(|w| w.set_master_soft_rst(true));
        poll_until(|| !pac::BLE.ble_cntl().read().master_soft_rst(), 100_000)?;

        pac::BLE.ble_int_cntl0().write_value(0);
        pac::BLE.ble_int_ack0().write_value(0xFFFF_FFFF);

        // 3. Zero the working Exchange Memory region (ET + CS + WL + RAL + RX/TX descs + bufs).
        em::zero(0, 0x1600);

        // Mark all 16 Exchange Table slots as TERM_NORMAL (status = 3, bits 5:3 = 0x18).
        for i in 0..ET_COUNT {
            em::write_u16(i * ET_STRIDE, 0x0018);
        }

        // Build circular 8-entry RX descriptor ring at 0x0608 (word ptr 0x182).
        for i in 0..EM_RXDESC_COUNT {
            let desc = EM_RXDESC_BASE + i * EM_RXDESC_STRIDE;
            let next_word = EM_RXDESC_WORD_BASE + (((i + 1) % EM_RXDESC_COUNT) * (EM_RXDESC_STRIDE / 4)) as u16;
            let buf_byte = EM_RXBUF_BASE + (i as u16) * EM_RXBUF_STRIDE;
            em::write_u16(desc, next_word);
            em::write_u16(desc + 0x14, buf_byte);
        }

        // 4. Program RW-BLE baseband & radio timing registers (`lld_init` + `rf_reset`).
        pac::BLE.ble_cntl().write_value(pac::ble::regs::BleCntl(0x0050_0607));
        pac::BLE.ble_int_cntl0().write_value(0x0001_001E);
        pac::BLE.ble_timgen_cntl().write_value(0xFF96_02EE);
        pac::BLE
            .ble_wl_cntl()
            .write_value((EM_WL_COUNT << 16) | (EM_WL_WORD_BASE as u32));
        pac::BLE.ble_wl_ptr().write_value(EM_WL_WORD_BASE as u32);
        pac::BLE.ble_wl_nbdev().write_value(EM_WL_COUNT);
        pac::BLE.ble_ral_cntl().write_value(0x0002_0000 | (EM_RAL_WORD_BASE as u32));
        pac::BLE.ble_ral_ptr().write_value(EM_RAL_WORD_BASE as u32);
        pac::BLE.ble_curr_rx_desc_ptr().write_value(EM_RXDESC_WORD_BASE as u32);
        pac::BLE.ble_adv_tim().write_value(0);

        pac::BLE.ble_radio_txrx_tim0().write_value(0x0050_0350);
        pac::BLE.ble_radio_txrx_tim1().write_value(0x0050_0350);
        pac::BLE.ble_radio_txrx_tim2().write_value(0x0050_0350);
        pac::BLE.ble_radio_txrx_tim3().write_value(0x0000_0350);
        pac::BLE.ble_radio_pwrup_dn0().write_value(0x0428_0703);
        pac::BLE.ble_radio_pwrup_dn1().write_value(0x003E_0502);
        pac::BLE.ble_radio_pwrup_dn2().write_value(0x06EB_0703);
        pac::BLE.ble_radio_pwrup_dn3().write_value(0x0878_0003);
        pac::BLE.ble_radio_txrx_tim_ext0().write_value(0x0212_0013);
        pac::BLE.ble_radio_txrx_tim_ext1().write_value(0x0212_0013);
        pac::BLE.ble_radio_txrx_tim_ext2().write_value(0x0212_0013);
        pac::BLE.ble_radio_txrx_tim_ext3().write_value(0x0212_0013);
        rf::apply_ble_modem_tuning();

        pac::BLE.ble_ral_local_rnd().write_value(0x8012_3456);
        pac::BLE.ble_ral_peer_rnd().write_value(0x8065_4321);
        pac::BLE
            .ble_search_timeout()
            .modify(|v| *v = (*v & !0xFF) | 0x01);
        pac::BLE
            .ble_coex_cntl0()
            .modify(|v| *v &= 0xFC00_FFFF);
        // Enable BLE/WLAN coexistence interface (`rwip_wlcoex_set`: 0x2800_0950).
        pac::BLE
            .ble_coex_if_cntl0()
            .modify(|v| *v = (*v & !0x000F_0000) | 0x0005_00F3);
        pac::BLE.ble_cntl().modify(|w| w.set_rwble_en(true));

        Ok(Self {
            _marker: PhantomData,
            cal,
            bd_addr,
            tx_power_dbm: 10,
            et_idx: 0,
            rx_idx: 0,
        })
    }

    /// Return the RF LO calibration summary from `Wb::initialize`.
    pub fn cal_summary(&self) -> CalSummary {
        self.cal
    }

    /// Return the configured local BLE device address.
    pub fn bd_addr(&self) -> BdAddr {
        self.bd_addr
    }

    /// Update the local BLE device address used for subsequent advertising/scan events.
    pub fn set_bd_addr(&mut self, bd_addr: BdAddr) {
        self.bd_addr = bd_addr;
    }

    /// Set TX output power in dBm (clamped to `0..=20` dBm).
    pub fn set_tx_power_dbm(&mut self, dbm: i8) {
        self.tx_power_dbm = dbm.clamp(0, 20);
    }

    /// Enable interrupt-driven RW-DM (`DM`, CLIC IRQ 61) wakeups for async BLE operations.
    #[cfg(feature = "embassy")]
    pub fn enable_dm_irq(
        &mut self,
        _irq: impl Binding<crate::interrupt::typelevel::DM, DmInterruptHandler>,
    ) {
        // Keep `dm_int_cntl1 = FIFOINT` enabled so `dm_int_stat1` reflects pending events;
        // CLIC IRQ 61 is armed on-demand inside `wait_dm_fifo_until`.
        pac::BLE.dm_int_cntl1().write_value(0x0000_8000);
        crate::interrupt::typelevel::DM::disable();
        DM_IRQ_BOUND.store(true, Ordering::Release);
    }

    /// Sample the RW-DM hardware clock (`(half_slots_312_5us, half_us_0_to_624)`).
    pub fn sample_clock(&self) -> (u32, u16) {
        pac::BLE.dm_slot_clk().modify(|w| w.set_samp(true));
        let mut spins = 0u32;
        while pac::BLE.dm_slot_clk().read().samp() && spins < 10_000 {
            spins += 1;
            core::hint::spin_loop();
        }
        let hs = pac::BLE.dm_slot_clk().read().sclk();
        let fine = (pac::BLE.dm_fine_time_cnt().read() & 0x3FF) as u16;
        let hus = 624u16.saturating_sub(fine);
        (hs, hus)
    }

    fn start_adv_nonconn(
        &mut self,
        addr_type: AddrType,
        adv_data: &[u8],
        channels: AdvChannels,
    ) -> Result<u8, BleError> {
        if adv_data.len() > MAX_ADV_DATA_LEN {
            return Err(BleError::PayloadTooLong);
        }

        // Copy advertising payload into EM (hardware prepends the 6-byte AdvA from CS).
        em::write_bytes(EM_ADV_TXBUF_OFFSET as usize, adv_data);

        // Configure TXDESC[0] at 0x0708 (word ptr 0x01C2).
        let total_len = (6 + adv_data.len()) as u16;
        let txphadv =
            (total_len << 8) | ((addr_type as u16) << 6) | (AdvPduType::AdvNonConnInd as u16);
        em::write_u16(EM_TXDESC_BASE, 0x0000); // TXDONE=0, NEXTPTR=0
        em::write_u16(EM_TXDESC_BASE + 0x02, txphadv);
        em::write_u16(
            EM_TXDESC_BASE + 0x04,
            if adv_data.is_empty() { 0 } else { EM_ADV_TXBUF_OFFSET },
        );

        // Configure CS[0] for legacy advertising (`CS_FMT_ADV`).
        let cs_idx: u16 = 0;
        let cs = EM_CS_BASE + (cs_idx as usize) * EM_CS_STRIDE;
        em::zero(cs, EM_CS_STRIDE);
        em::write_u16(cs, CS_FMT_ADV);
        em::write_u16(cs + 0x02, (cs_idx << 8) | 0x0020 | (addr_type as u16));
        em::write_u16(cs + 0x06, 0x0000); // 1M PHY (tx/rx rate = 0)
        em::write_u16(cs + 0x08, u16::from_le_bytes([self.bd_addr.0[0], self.bd_addr.0[1]]));
        em::write_u16(cs + 0x0A, u16::from_le_bytes([self.bd_addr.0[2], self.bd_addr.0[3]]));
        em::write_u16(cs + 0x0C, u16::from_le_bytes([self.bd_addr.0[4], self.bd_addr.0[5]]));
        em::write_u16(cs + 0x0E, ADV_ACCESS_ADDR_LO);
        em::write_u16(cs + 0x10, ADV_ACCESS_ADDR_HI);
        em::write_u16(cs + 0x12, ADV_CRC_INIT_LO);
        em::write_u16(cs + 0x14, ADV_CRC_INIT_HI);
        em::write_u16(cs + 0x16, 0x0000); // open filter policy, no RAL
        em::write_u16(cs + 0x18, 0x8027); // FH_EN=1, CH_IDX=39
        em::write_u16(cs + 0x1A, ((self.tx_power_dbm as u16) << 2) & 0x7F);
        em::write_u16(cs + 0x24, EM_TXDESC_WORD_BASE);
        em::write_u16(cs + 0x36, (channels.bits() as u16) << 5);

        // Schedule 3 half-slots (~937 us) in the future with 4 ms bandwidth.
        let (hs, _) = self.sample_clock();
        let target_hs = hs.wrapping_add(3) & 0x0FFF_FFFF;
        Ok(self.push_et(cs_idx, target_hs, 0, 4_000))
    }

    /// Transmit one non-connectable `ADV_NONCONN_IND` advertising event across `channels`
    /// and wait for completion.
    pub fn advertise_once(
        &mut self,
        addr_type: AddrType,
        adv_data: &[u8],
        channels: AdvChannels,
    ) -> Result<AdvStats, BleError> {
        let et_idx = self.start_adv_nonconn(addr_type, adv_data, channels)?;
        let mut tx_irqs = 0u16;
        let mut rx_irqs = 0u16;
        let start = mtime_us();
        while mtime_us().wrapping_sub(start) < 25_000 {
            if let Some(fifo) = self.poll_fifo_event() {
                if fifo.tx_int() && fifo.curr_et_idx() == et_idx {
                    tx_irqs = tx_irqs.saturating_add(1);
                }
                if fifo.rx_int() {
                    rx_irqs = rx_irqs.saturating_add(1);
                    self.drain_rx_discard();
                }
                if fifo.skip_act() && fifo.skip_et_idx() == et_idx {
                    self.drain_rx_discard();
                    return Ok(AdvStats {
                        tx_irqs,
                        rx_irqs,
                        skipped: true,
                    });
                }
                if fifo.end_act() && fifo.curr_et_idx() == et_idx {
                    self.drain_rx_discard();
                    return Ok(AdvStats {
                        tx_irqs,
                        rx_irqs,
                        skipped: false,
                    });
                }
            }
            self.clear_ble_err_irqs();
            core::hint::spin_loop();
        }
        self.cancel_et(et_idx);
        Err(BleError::EventTimeout)
    }

    /// Async counterpart to [`Self::advertise_once`] using RW-DM IRQ wakeup when enabled.
    #[cfg(feature = "ble-hci")]
    pub(crate) async fn advertise_once_async(
        &mut self,
        addr_type: AddrType,
        adv_data: &[u8],
        channels: AdvChannels,
    ) -> Result<AdvStats, BleError> {
        let et_idx = self.start_adv_nonconn(addr_type, adv_data, channels)?;
        let mut tx_irqs = 0u16;
        let mut rx_irqs = 0u16;
        let deadline = embassy_time::Instant::now() + embassy_time::Duration::from_micros(25_000);
        while embassy_time::Instant::now() < deadline {
            if let Some(fifo) = self.poll_fifo_event() {
                if fifo.tx_int() && fifo.curr_et_idx() == et_idx {
                    tx_irqs = tx_irqs.saturating_add(1);
                }
                if fifo.rx_int() {
                    rx_irqs = rx_irqs.saturating_add(1);
                    self.drain_rx_discard();
                }
                if fifo.skip_act() && fifo.skip_et_idx() == et_idx {
                    self.drain_rx_discard();
                    return Ok(AdvStats {
                        tx_irqs,
                        rx_irqs,
                        skipped: true,
                    });
                }
                if fifo.end_act() && fifo.curr_et_idx() == et_idx {
                    self.drain_rx_discard();
                    return Ok(AdvStats {
                        tx_irqs,
                        rx_irqs,
                        skipped: false,
                    });
                }
            } else {
                self.clear_ble_err_irqs();
                wait_dm_fifo_until(deadline).await;
            }
        }
        self.cancel_et(et_idx);
        Err(BleError::EventTimeout)
    }

    fn start_adv_connectable(
        &mut self,
        addr_type: AddrType,
        adv_data: &[u8],
        scan_rsp_data: &[u8],
        channels: AdvChannels,
    ) -> Result<u8, BleError> {
        if adv_data.len() > MAX_ADV_DATA_LEN || scan_rsp_data.len() > MAX_ADV_DATA_LEN {
            return Err(BleError::PayloadTooLong);
        }

        em::write_bytes(EM_ADV_TXBUF_OFFSET as usize, adv_data);
        em::write_bytes(EM_SCAN_RSP_TXBUF_OFFSET as usize, scan_rsp_data);

        // TXDESC[0]: ADV_IND (NEXTPTR -> TXDESC[1] for automatic hardware SCAN_RSP).
        let scan_rsp_word = EM_TXDESC_WORD_BASE + 4; // 0x718 / 4
        let adv_ph = (((6 + adv_data.len()) as u16) << 8)
            | ((addr_type as u16) << 6)
            | (1u16 << 5) // ChSel #2 supported
            | (AdvPduType::AdvInd as u16);
        em::write_u16(EM_TXDESC_BASE, scan_rsp_word);
        em::write_u16(EM_TXDESC_BASE + 0x02, adv_ph);
        em::write_u16(
            EM_TXDESC_BASE + 0x04,
            if adv_data.is_empty() { 0 } else { EM_ADV_TXBUF_OFFSET },
        );

        // TXDESC[1]: SCAN_RSP (NEXTPTR -> 0).
        let rsp_ph = (((6 + scan_rsp_data.len()) as u16) << 8)
            | ((addr_type as u16) << 6)
            | (AdvPduType::ScanRsp as u16);
        em::write_u16(EM_TXDESC_BASE + 0x10, 0x0000);
        em::write_u16(EM_TXDESC_BASE + 0x12, rsp_ph);
        em::write_u16(
            EM_TXDESC_BASE + 0x14,
            if scan_rsp_data.is_empty() {
                0
            } else {
                EM_SCAN_RSP_TXBUF_OFFSET
            },
        );

        let cs_idx: u16 = 0;
        let cs = EM_CS_BASE + (cs_idx as usize) * EM_CS_STRIDE;
        em::zero(cs, EM_CS_STRIDE);
        em::write_u16(cs, CS_FMT_ADV);
        em::write_u16(cs + 0x02, (cs_idx << 8) | 0x0020 | (addr_type as u16));
        em::write_u16(cs + 0x06, 0x0000); // 1M PHY
        em::write_u16(cs + 0x08, u16::from_le_bytes([self.bd_addr.0[0], self.bd_addr.0[1]]));
        em::write_u16(cs + 0x0A, u16::from_le_bytes([self.bd_addr.0[2], self.bd_addr.0[3]]));
        em::write_u16(cs + 0x0C, u16::from_le_bytes([self.bd_addr.0[4], self.bd_addr.0[5]]));
        em::write_u16(cs + 0x0E, ADV_ACCESS_ADDR_LO);
        em::write_u16(cs + 0x10, ADV_ACCESS_ADDR_HI);
        em::write_u16(cs + 0x12, ADV_CRC_INIT_LO);
        em::write_u16(cs + 0x14, ADV_CRC_INIT_HI);
        em::write_u16(cs + 0x16, 0x0000);
        em::write_u16(cs + 0x18, 0x8027);
        em::write_u16(cs + 0x1A, ((self.tx_power_dbm as u16) << 2) & 0x7F);
        em::write_u16(cs + 0x24, EM_TXDESC_WORD_BASE);
        em::write_u16(cs + 0x36, (channels.bits() as u16) << 5);

        let (hs, _) = self.sample_clock();
        let target_hs = hs.wrapping_add(3) & 0x0FFF_FFFF;
        Ok(self.push_et(cs_idx, target_hs, 0, 5_000))
    }

    /// Transmit one connectable `ADV_IND` event (with optional `SCAN_RSP`) across `channels`.
    ///
    /// Returns `Ok(Some(ConnectRequest))` if a central responded with `CONNECT_IND`, or
    /// `Ok(None)` if no connection request arrived during this advertising event.
    pub fn advertise_connectable_once(
        &mut self,
        addr_type: AddrType,
        adv_data: &[u8],
        scan_rsp_data: &[u8],
        channels: AdvChannels,
    ) -> Result<Option<ConnectRequest>, BleError> {
        let et_idx = self.start_adv_connectable(addr_type, adv_data, scan_rsp_data, channels)?;
        let mut connect_req: Option<ConnectRequest> = None;
        let start = mtime_us();
        while mtime_us().wrapping_sub(start) < 25_000 {
            self.drain_adv_rx_for_connect(&mut connect_req);
            if connect_req.is_some() {
                self.cancel_et(et_idx);
                return Ok(connect_req);
            }
            if let Some(fifo) = self.poll_fifo_event() {
                if fifo.rx_int() {
                    self.drain_adv_rx_for_connect(&mut connect_req);
                    if connect_req.is_some() {
                        self.cancel_et(et_idx);
                        return Ok(connect_req);
                    }
                }
                if (fifo.skip_act() && fifo.skip_et_idx() == et_idx)
                    || (fifo.end_act() && fifo.curr_et_idx() == et_idx)
                {
                    self.drain_adv_rx_for_connect(&mut connect_req);
                    return Ok(connect_req);
                }
            }
            self.clear_ble_err_irqs();
            core::hint::spin_loop();
        }
        self.cancel_et(et_idx);
        Err(BleError::EventTimeout)
    }

    /// Async counterpart to [`Self::advertise_connectable_once`] using RW-DM IRQ wakeup.
    #[cfg(feature = "ble-hci")]
    pub(crate) async fn advertise_connectable_once_async(
        &mut self,
        addr_type: AddrType,
        adv_data: &[u8],
        scan_rsp_data: &[u8],
        channels: AdvChannels,
    ) -> Result<Option<ConnectRequest>, BleError> {
        let et_idx = self.start_adv_connectable(addr_type, adv_data, scan_rsp_data, channels)?;
        let mut connect_req: Option<ConnectRequest> = None;
        let deadline = embassy_time::Instant::now() + embassy_time::Duration::from_micros(25_000);
        while embassy_time::Instant::now() < deadline {
            self.drain_adv_rx_for_connect(&mut connect_req);
            if connect_req.is_some() {
                self.cancel_et(et_idx);
                return Ok(connect_req);
            }
            if let Some(fifo) = self.poll_fifo_event() {
                if fifo.rx_int() {
                    self.drain_adv_rx_for_connect(&mut connect_req);
                    if connect_req.is_some() {
                        self.cancel_et(et_idx);
                        return Ok(connect_req);
                    }
                }
                if (fifo.skip_act() && fifo.skip_et_idx() == et_idx)
                    || (fifo.end_act() && fifo.curr_et_idx() == et_idx)
                {
                    self.drain_adv_rx_for_connect(&mut connect_req);
                    return Ok(connect_req);
                }
            } else {
                self.clear_ble_err_irqs();
                wait_dm_fifo_until(deadline).await;
            }
        }
        self.cancel_et(et_idx);
        Err(BleError::EventTimeout)
    }

    /// Enter a plaintext peripheral BLE connection from a received [`ConnectRequest`].
    pub fn accept_connection<'a>(&'a mut self, req: &ConnectRequest) -> BleConnection<'a, 'd, Plain> {
        self.accept_connection_inner(req)
    }

    /// Enter an encryption-capable HCI peripheral BLE connection from a received [`ConnectRequest`].
    #[cfg(feature = "ble-hci")]
    pub(crate) fn accept_secured_connection<'a>(
        &'a mut self,
        req: &ConnectRequest,
    ) -> BleConnection<'a, 'd, Secured> {
        self.accept_connection_inner(req)
    }

    fn accept_connection_inner<'a, S>(
        &'a mut self,
        req: &ConnectRequest,
    ) -> BleConnection<'a, 'd, S> {
        let cs_idx: u16 = 2;
        let cs = EM_CS_BASE + (cs_idx as usize) * EM_CS_STRIDE;
        em::zero(cs, EM_CS_STRIDE);

        // Initialize 4-slot circular data TX descriptor ring at 0x0728 (all TXDONE = 1 initially).
        for i in 0..EM_CON_TXDESC_COUNT {
            let desc = EM_CON_TXDESC_BASE + i * 0x10;
            let next_word = EM_CON_TXDESC_WORD_BASE + (((i + 1) % EM_CON_TXDESC_COUNT) * 4) as u16;
            em::write_u16(desc, 0x8000 | next_word);
            em::write_u16(desc + 0x02, 0x0000);
            em::write_u16(desc + 0x04, 0x0000);
        }

        em::write_u16(cs, CS_FMT_SLV_CON);
        em::write_u16(cs + 0x02, cs_idx << 8);
        em::write_u16(cs + 0x06, 0x1100); // 1M PHY, rxthr=1
        em::write_u16(cs + 0x0E, (req.access_addr & 0xFFFF) as u16);
        em::write_u16(cs + 0x10, (req.access_addr >> 16) as u16);
        em::write_u16(cs + 0x12, (req.crc_init & 0xFFFF) as u16);
        em::write_u16(cs + 0x14, ((req.crc_init >> 16) & 0xFF) as u16);
        let hopcntl = 0x8000
            | (if req.ch_sel_2 { 1u16 << 13 } else { 0 })
            | (((req.hop & 0x1F) as u16) << 8);
        em::write_u16(cs + 0x18, hopcntl);
        em::write_u16(cs + 0x1A, ((self.tx_power_dbm as u16) << 2) & 0x7F);
        em::write_u16(cs + 0x1C, 0x0001); // TXDESC_CNT = 1
        em::write_u16(cs + 0x24, EM_CON_TXDESC_WORD_BASE);
        em::write_u16(cs + 0x32, u16::from_le_bytes([req.ch_map[0], req.ch_map[1]]));
        em::write_u16(cs + 0x34, u16::from_le_bytes([req.ch_map[2], req.ch_map[3]]));
        em::write_u16(cs + 0x36, (req.ch_map[4] & 0x1F) as u16);
        em::write_u16(cs + 0x38, MAX_DATA_PDU_LEN as u16);
        em::write_u16(cs + 0x3A, 0x0000);

        // Compute first connection event anchor from CONNECT_IND RX sync timestamp:
        // CONNECT_IND on 1M PHY = 344 us after sync word (~1 half-slot + 63 hus),
        // then transmitWindowOffset starts 1.25 ms (4 hs) + win_offset * 4 hs later.
        let (mut anchor_hs, mut anchor_hus) = add_ble_time(req.rx_hs, req.rx_hus, 1, 63);
        (anchor_hs, anchor_hus) =
            add_ble_time(anchor_hs, anchor_hus, 4 + u32::from(req.win_offset) * 4, 0);

        BleConnection {
            ble: self,
            cs_idx,
            interval_hs: u32::from(req.interval) * 4,
            win_size_us: u32::from(req.win_size.max(1)) * 1_250,
            timeout_us: u64::from(req.timeout.max(10)) * 10_000,
            anchor_hs,
            anchor_hus,
            hop: req.hop & 0x1F,
            ch_sel_2: req.ch_sel_2,
            unmapped_ch: 0,
            evt_cnt: 0,
            pending_conn_upd: None,
            pending_ch_map: None,
            tx_wr_idx: 0,
            acl_tx_pending: [false; EM_CON_TXDESC_COUNT],
            completed_acl_tx: 0,
            first_event: true,
            missed_events: 0,
            last_rx_us: mtime_us(),
            pending_terminate: None,
            terminate_slot: None,
            terminate_attempts: 0,
            remote_terminate_reason: None,
            terminated: false,
            last_rx_sn: None,
            #[cfg(feature = "ble-hci")]
            enc: LinkSecurity::Plaintext,
            #[cfg(feature = "ble-hci")]
            pending_ltk_req: None,
            #[cfg(feature = "ble-hci")]
            pending_enc_change: None,
            #[cfg(feature = "ble-hci")]
            pending_key_refresh: None,
            #[cfg(feature = "ble-hci")]
            pending_ctrl: PendingCtrlQueue::new(),
            #[cfg(feature = "ble-hci")]
            eff_max_tx_octets: 27,
            #[cfg(feature = "ble-hci")]
            eff_max_tx_time: 328,
            #[cfg(feature = "ble-hci")]
            eff_max_rx_octets: 27,
            #[cfg(feature = "ble-hci")]
            eff_max_rx_time: 328,
            #[cfg(feature = "ble-hci")]
            pending_data_len_change: None,
            #[cfg(feature = "ble-hci")]
            tx_phy: 1,
            #[cfg(feature = "ble-hci")]
            rx_phy: 1,
            #[cfg(feature = "ble-hci")]
            pending_phy_upd: None,
            #[cfg(feature = "ble-hci")]
            pending_phy_complete: None,
            _security: PhantomData,
        }
    }

    fn drain_rx_discard(&mut self) {
        for _ in 0..EM_RXDESC_COUNT {
            let desc = EM_RXDESC_BASE + (self.rx_idx as usize) * EM_RXDESC_STRIDE;
            let rxcntl = em::read_u16(desc);
            if rxcntl & 0x8000 == 0 {
                break;
            }
            fence_i_r();
            fence_w_o();
            em::write_u16(desc, rxcntl & 0x7FFF);
            self.rx_idx = ((self.rx_idx as usize + 1) % EM_RXDESC_COUNT) as u8;
        }
    }

    fn drain_adv_rx_for_connect(&mut self, out: &mut Option<ConnectRequest>) {
        for _ in 0..EM_RXDESC_COUNT {
            let desc = EM_RXDESC_BASE + (self.rx_idx as usize) * EM_RXDESC_STRIDE;
            let rxcntl = em::read_u16(desc);
            if rxcntl & 0x8000 == 0 {
                break;
            }
            fence_i_r();
            let rxstat = em::read_u16(desc + 0x02);
            let rxphadv = em::read_u16(desc + 0x04);
            let clk0 = em::read_u16(desc + 0x08);
            let clk1 = em::read_u16(desc + 0x0A);
            let fcnt = em::read_u16(desc + 0x0C);
            let rxdataptr = em::read_u16(desc + 0x14);

            if rxstat & RXSTAT_ERR_MASK == 0
                && AdvPduType::from_bits((rxphadv & 0x0F) as u8) == Some(AdvPduType::ConnectInd)
            {
                let total_len = (rxphadv >> 8) as usize;
                if total_len == 34 {
                    let mut raw = [0u8; 34];
                    if em::read_bytes(rxdataptr as usize, &mut raw) {
                        let rx_hs = (u32::from(clk0) | (u32::from(clk1) << 16)) & 0x0FFF_FFFF;
                        let rx_hus = 624u16.saturating_sub(fcnt & 0x03FF);
                        *out = parse_connect_ind(rxphadv, &raw, rx_hs, rx_hus);
                    }
                }
            }

            fence_w_o();
            em::write_u16(desc, rxcntl & 0x7FFF);
            self.rx_idx = ((self.rx_idx as usize + 1) % EM_RXDESC_COUNT) as u8;
        }
    }

    fn start_scan(&mut self, scan_type: ScanType, addr_type: AddrType, window_ms: u16) -> (u8, u32) {
        let window_us = (window_ms.clamp(1, 500) as u32) * 1_000;
        let cs_idx: u16 = 1;
        let cs = EM_CS_BASE + (cs_idx as usize) * EM_CS_STRIDE;
        em::zero(cs, EM_CS_STRIDE);

        let fmt = match scan_type {
            ScanType::Passive => CS_FMT_PASSIVE_SCAN,
            ScanType::Active => {
                // Prepare SCAN_REQ TX descriptor at EM_TXDESC_BASE; hardware populates AdvA
                // from the received ADV_IND/ADV_SCAN_IND before transmitting at T_IFS.
                let mut scan_req = [0u8; 12];
                scan_req[0..6].copy_from_slice(&self.bd_addr.0);
                em::write_bytes(EM_ADV_TXBUF_OFFSET as usize, &scan_req);
                let txphadv = (12u16 << 8) | ((addr_type as u16) << 6) | (AdvPduType::ScanReq as u16);
                em::write_u16(EM_TXDESC_BASE, 0x0000);
                em::write_u16(EM_TXDESC_BASE + 0x02, txphadv);
                em::write_u16(EM_TXDESC_BASE + 0x04, EM_ADV_TXBUF_OFFSET);
                CS_FMT_ACTIVE_SCAN
            }
        };

        em::write_u16(cs, fmt);
        em::write_u16(cs + 0x02, (cs_idx << 8) | 0x0020 | (addr_type as u16));
        em::write_u16(cs + 0x06, 0x1000); // 1M PHY
        em::write_u16(cs + 0x08, u16::from_le_bytes([self.bd_addr.0[0], self.bd_addr.0[1]]));
        em::write_u16(cs + 0x0A, u16::from_le_bytes([self.bd_addr.0[2], self.bd_addr.0[3]]));
        em::write_u16(cs + 0x0C, u16::from_le_bytes([self.bd_addr.0[4], self.bd_addr.0[5]]));
        em::write_u16(cs + 0x0E, ADV_ACCESS_ADDR_LO);
        em::write_u16(cs + 0x10, ADV_ACCESS_ADDR_HI);
        em::write_u16(cs + 0x12, ADV_CRC_INIT_LO);
        em::write_u16(cs + 0x14, ADV_CRC_INIT_HI);
        em::write_u16(cs + 0x16, 0x0000); // accept all advertisers
        em::write_u16(cs + 0x18, 0x8027); // FH_EN=1, CH_IDX=39 (primary adv channels)
        if scan_type == ScanType::Active {
            em::write_u16(cs + 0x1A, ((self.tx_power_dbm as u16) << 2) & 0x7F);
            em::write_u16(cs + 0x24, EM_TXDESC_WORD_BASE);
        }
        let rxwinsz = if window_us <= 0x3FFF {
            window_us as u16
        } else {
            0x8000 | ((window_us / 625).min(0x3FFF) as u16)
        };
        em::write_u16(cs + 0x1E, rxwinsz);
        em::write_u16(cs + 0x30, ((window_us / 625).clamp(1, 0xFFFF)) as u16);

        let (hs, _) = self.sample_clock();
        let target_hs = hs.wrapping_add(3) & 0x0FFF_FFFF;
        (self.push_et(cs_idx, target_hs, 0, window_us), window_us)
    }

    /// Run a passive BLE scan window (`window_ms`, clamped to `1..=500` ms) on primary
    /// advertising channels and invoke `on_report` for each valid advertising packet received.
    pub fn scan_passive(
        &mut self,
        window_ms: u16,
        on_report: impl FnMut(&AdvPacket),
    ) -> Result<ScanStats, BleError> {
        self.scan(ScanType::Passive, AddrType::Public, window_ms, on_report)
    }

    /// Run an active BLE scan window (`window_ms`, clamped to `1..=500` ms), sending `SCAN_REQ`
    /// on scannable advertisements and reporting both `ADV_*` and `SCAN_RSP` packets.
    pub fn scan_active(
        &mut self,
        addr_type: AddrType,
        window_ms: u16,
        on_report: impl FnMut(&AdvPacket),
    ) -> Result<ScanStats, BleError> {
        self.scan(ScanType::Active, addr_type, window_ms, on_report)
    }

    fn scan(
        &mut self,
        scan_type: ScanType,
        addr_type: AddrType,
        window_ms: u16,
        mut on_report: impl FnMut(&AdvPacket),
    ) -> Result<ScanStats, BleError> {
        let (et_idx, window_us) = self.start_scan(scan_type, addr_type, window_ms);

        let mut packets_ok = 0u32;
        let mut packets_err = 0u32;
        let mut skipped = false;
        let mut completed = false;
        let timeout_us = u64::from(window_us) + 50_000;
        let start = mtime_us();

        while mtime_us().wrapping_sub(start) < timeout_us {
            self.drain_rx_ring(&mut packets_ok, &mut packets_err, &mut on_report);
            if let Some(fifo) = self.poll_fifo_event() {
                if fifo.rx_int() {
                    self.drain_rx_ring(&mut packets_ok, &mut packets_err, &mut on_report);
                }
                if fifo.skip_act() && fifo.skip_et_idx() == et_idx {
                    skipped = true;
                    completed = true;
                    break;
                }
                if fifo.end_act() && fifo.curr_et_idx() == et_idx {
                    self.drain_rx_ring(&mut packets_ok, &mut packets_err, &mut on_report);
                    completed = true;
                    break;
                }
            }
            self.clear_ble_err_irqs();
            core::hint::spin_loop();
        }
        if !completed {
            self.cancel_et(et_idx);
            return Err(BleError::EventTimeout);
        }

        Ok(ScanStats {
            packets_ok,
            packets_err,
            skipped,
        })
    }

    /// Async counterpart to [`Self::scan_passive`] / [`Self::scan_active`] using RW-DM IRQ wakeup.
    #[cfg(feature = "ble-hci")]
    pub(crate) async fn scan_async(
        &mut self,
        scan_type: ScanType,
        addr_type: AddrType,
        window_ms: u16,
        mut on_report: impl FnMut(&AdvPacket),
    ) -> Result<ScanStats, BleError> {
        let (et_idx, window_us) = self.start_scan(scan_type, addr_type, window_ms);

        let mut packets_ok = 0u32;
        let mut packets_err = 0u32;
        let mut skipped = false;
        let mut completed = false;
        let deadline = embassy_time::Instant::now()
            + embassy_time::Duration::from_micros(u64::from(window_us) + 50_000);

        while embassy_time::Instant::now() < deadline {
            self.drain_rx_ring(&mut packets_ok, &mut packets_err, &mut on_report);
            if let Some(fifo) = self.poll_fifo_event() {
                if fifo.rx_int() {
                    self.drain_rx_ring(&mut packets_ok, &mut packets_err, &mut on_report);
                }
                if fifo.skip_act() && fifo.skip_et_idx() == et_idx {
                    skipped = true;
                    completed = true;
                    break;
                }
                if fifo.end_act() && fifo.curr_et_idx() == et_idx {
                    self.drain_rx_ring(&mut packets_ok, &mut packets_err, &mut on_report);
                    completed = true;
                    break;
                }
            } else {
                self.clear_ble_err_irqs();
                wait_dm_fifo_until(deadline).await;
            }
        }
        if !completed {
            self.cancel_et(et_idx);
            return Err(BleError::EventTimeout);
        }

        Ok(ScanStats {
            packets_ok,
            packets_err,
            skipped,
        })
    }

    fn push_et(&mut self, cs_idx: u16, target_hs: u32, hus: u16, duration_us: u32) -> u8 {
        let et_idx = self.et_idx;
        let et = (et_idx as usize) * ET_STRIDE;

        let cs_word = EM_CS_WORD_BASE + cs_idx * (EM_CS_STRIDE as u16 / 4);
        let priobw = encode_priobw(duration_us);

        em::write_u16(et + 0x02, (target_hs & 0xFFFF) as u16);
        em::write_u16(et + 0x04, ((target_hs >> 16) & 0x0FFF) as u16);
        em::write_u16(et + 0x06, 624u16.saturating_sub(hus));
        em::write_u16(et + 0x08, cs_word);
        em::write_u16(et + 0x0A, priobw);
        em::write_u16(et + 0x0C, 0x0101); // prio_max=1, prio_min=1
        em::write_u16(et + 0x0E, 0x0100); // pti_prio=1
        // EXTAB0: status=0 (READY), sch_mode=2 (BLE), prio1d=1.
        em::write_u16(et, (1u16 << 11) | 0x0002);

        fence_w_o();
        pac::BLE.dm_act_sch_cntl().write(|w| {
            w.set_entry_idx(et_idx);
            w.set_start_act(true);
        });
        self.et_idx = (et_idx + 1) & 0x0F;
        et_idx
    }

    fn cancel_et(&self, et_idx: u8) {
        cancel_et_raw(et_idx);
    }

    fn poll_fifo_event(&self) -> Option<pac::ble::regs::ActFifoStat> {
        let stat = pac::BLE.dm_int_stat1().read();
        if stat & 0x0000_8000 != 0 {
            let fifo = pac::BLE.dm_act_fifo_stat().read();
            pac::BLE.dm_int_ack1().write_value(0x0000_8000);
            Some(fifo)
        } else {
            None
        }
    }

    fn clear_ble_err_irqs(&self) {
        let stat = pac::BLE.ble_int_stat0().read();
        if stat != 0 {
            pac::BLE.ble_int_ack0().write_value(stat);
        }
    }

    fn drain_rx_ring(
        &mut self,
        packets_ok: &mut u32,
        packets_err: &mut u32,
        on_report: &mut impl FnMut(&AdvPacket),
    ) {
        for _ in 0..EM_RXDESC_COUNT {
            let desc = EM_RXDESC_BASE + (self.rx_idx as usize) * EM_RXDESC_STRIDE;
            let rxcntl = em::read_u16(desc);
            if rxcntl & 0x8000 == 0 {
                break;
            }
            fence_i_r();
            let rxstat = em::read_u16(desc + 0x02);
            let rxphadv = em::read_u16(desc + 0x04);
            let rxchass = em::read_u16(desc + 0x06);
            let rxdataptr = em::read_u16(desc + 0x14);

            if rxstat & RXSTAT_ERR_MASK == 0 {
                let mut raw = [0u8; 6 + MAX_ADV_DATA_LEN];
                let total_len = ((rxphadv >> 8) as usize).min(raw.len());
                if em::read_bytes(rxdataptr as usize, &mut raw[..total_len]) {
                    if let Some(pkt) = parse_adv_rx(rxphadv, rxchass, &raw[..total_len]) {
                        *packets_ok += 1;
                        on_report(&pkt);
                    } else {
                        *packets_err += 1;
                    }
                } else {
                    *packets_err += 1;
                }
            } else {
                *packets_err += 1;
            }

            // Clear RXDONE (bit 15) to return descriptor to hardware.
            fence_w_o();
            em::write_u16(desc, rxcntl & 0x7FFF);
            self.rx_idx = ((self.rx_idx as usize + 1) % EM_RXDESC_COUNT) as u8;
        }
    }
}

impl Drop for Ble<'_> {
    fn drop(&mut self) {
        #[cfg(feature = "embassy")]
        if DM_IRQ_BOUND.swap(false, Ordering::AcqRel) {
            crate::interrupt::typelevel::DM::disable();
        }
        pac::BLE.ble_cntl().modify(|w| w.set_rwble_en(false));
        pac::BLE.dm_int_cntl1().write_value(0);
        pac::BLE.ble_int_cntl0().write_value(0);
        pac::BLE.dm_int_ack1().write_value(0xFFFF_FFFF);
        pac::BLE.ble_int_ack0().write_value(0xFFFF_FFFF);
        pac::BLE.ble_coex_if_cntl0().write_value(0);
        rf::restore_bz_modem_defaults();
    }
}

#[derive(Debug, Clone, Copy)]
struct PendingConnUpdate {
    instant: u16,
    win_size_us: u32,
    win_offset_hs: u32,
    interval_hs: u32,
    timeout_us: u64,
}

#[derive(Debug, Clone, Copy)]
struct PendingChMapUpdate {
    instant: u16,
    ch_map: [u8; 5],
}

#[cfg(feature = "ble-hci")]
#[derive(Debug, Clone, Copy)]
struct PendingPhyUpdate {
    instant: u16,
    tx_phy: u8,
    rx_phy: u8,
}

/// Parameters from a peer `LL_ENC_REQ` forwarded to the HCI host as `LE_Long_Term_Key_Request`.
#[cfg(feature = "ble-hci")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LtkRequest {
    pub rand: [u8; 8],
    pub ediv: u16,
}

/// Non-`Copy` 128-bit BLE Link-Layer session key scrubbed on drop.
#[cfg(feature = "ble-hci")]
struct SessionKey([u8; 16]);

#[cfg(feature = "ble-hci")]
impl Drop for SessionKey {
    fn drop(&mut self) {
        crate::crypto::scrub_bytes(&mut self.0);
    }
}

/// Active AES-128-CCM session parameters (`SK`, `IV`, and 39-bit packet counters).
#[cfg(feature = "ble-hci")]
struct LinkSession {
    sk: SessionKey,
    iv: [u8; 8],
    tx_pkt_cnt: u64,
    rx_pkt_cnt: u64,
}

/// Peripheral Link-Layer encryption state machine (Bluetooth Core Spec Vol 6 Part B §5.1.3).
#[cfg(feature = "ble-hci")]
enum LinkSecurity {
    /// Unencrypted link (initial state before encryption is ever enabled).
    Plaintext,
    /// `LL_ENC_REQ` received and `LL_ENC_RSP` queued plaintext; waiting for host LTK reply.
    WaitingLtk {
        skdm: [u8; 8],
        skds: [u8; 8],
        iv: [u8; 8],
        refresh: bool,
    },
    /// Host provided LTK; `LL_START_ENC_REQ` queued plaintext. RX is decrypted expecting
    /// encrypted `LL_START_ENC_RSP` from Central; TX remains plaintext until received.
    Starting { sess: LinkSession, refresh: bool },
    /// Both TX and RX are encrypted with AES-128-CCM (`M=4, L=2`).
    Encrypted(LinkSession),
    /// `LL_PAUSE_ENC_REQ` received; queued TX up to and including `LL_PAUSE_ENC_RSP`
    /// is encrypted with `LinkSession`.
    PausingSendRsp(LinkSession),
    /// Encrypted `LL_PAUSE_ENC_RSP` has been queued and the old session key dropped;
    /// TX is plaintext while waiting for the Central's unencrypted `LL_PAUSE_ENC_RSP`.
    PausingAwaitPeerRsp,
    /// Encryption has been paused for key refresh: ACL TX and RX are blocked both ways,
    /// and only `LL_ENC_REQ` or `LL_TERMINATE_IND` are accepted.
    Paused,
}

/// Bounded ordered FIFO of deferred LLCP control PDUs so encryption handshake replies
/// (`LL_ENC_RSP`, `LL_START_ENC_REQ`, `LL_START_ENC_RSP`, `LL_REJECT_IND`) are never
/// overwritten or reordered when the 4-slot hardware TX ring is temporarily full.
#[cfg(feature = "ble-hci")]
struct PendingCtrlQueue {
    slots: [(u8, [u8; 16]); 4],
    head: usize,
    len: usize,
}

#[cfg(feature = "ble-hci")]
impl PendingCtrlQueue {
    const fn new() -> Self {
        Self {
            slots: [(0, [0u8; 16]); 4],
            head: 0,
            len: 0,
        }
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn push(&mut self, pdu: &[u8]) -> bool {
        if self.len >= self.slots.len() || pdu.len() > 16 {
            return false;
        }
        let idx = (self.head + self.len) % self.slots.len();
        self.slots[idx].0 = pdu.len() as u8;
        self.slots[idx].1[..pdu.len()].copy_from_slice(pdu);
        self.len += 1;
        true
    }

    fn front(&self) -> Option<&[u8]> {
        if self.len == 0 {
            return None;
        }
        let (plen, ref buf) = self.slots[self.head];
        Some(&buf[..usize::from(plen)])
    }

    fn pop(&mut self) {
        if self.len > 0 {
            self.head = (self.head + 1) % self.slots.len();
            self.len -= 1;
        }
    }
}

/// Typestate marker for a plaintext-only [`BleConnection`] (no Link-Layer encryption).
pub struct Plain;

/// Typestate marker for an encryption-capable HCI [`BleConnection`]: plaintext `queue_tx`,
/// `send_l2cap`, `disconnect`, and `poll_event` are unavailable at compile time.
#[cfg(feature = "ble-hci")]
pub struct Secured;

/// Active BLE peripheral connection borrowing [`Ble`], parameterized by link-security mode
/// (`Plain` or `Secured`, where `Secured` means encryption-capable).
pub struct BleConnection<'a, 'd, S = Plain> {
    ble: &'a mut Ble<'d>,
    cs_idx: u16,
    interval_hs: u32,
    win_size_us: u32,
    timeout_us: u64,
    anchor_hs: u32,
    anchor_hus: u16,
    hop: u8,
    ch_sel_2: bool,
    unmapped_ch: u8,
    evt_cnt: u16,
    pending_conn_upd: Option<PendingConnUpdate>,
    pending_ch_map: Option<PendingChMapUpdate>,
    tx_wr_idx: usize,
    acl_tx_pending: [bool; EM_CON_TXDESC_COUNT],
    completed_acl_tx: u16,
    first_event: bool,
    missed_events: u32,
    last_rx_us: u64,
    pending_terminate: Option<u8>,
    terminate_slot: Option<usize>,
    terminate_attempts: u8,
    remote_terminate_reason: Option<u8>,
    terminated: bool,
    last_rx_sn: Option<u8>,
    #[cfg(feature = "ble-hci")]
    enc: LinkSecurity,
    #[cfg(feature = "ble-hci")]
    pending_ltk_req: Option<LtkRequest>,
    #[cfg(feature = "ble-hci")]
    pending_enc_change: Option<u8>,
    #[cfg(feature = "ble-hci")]
    pending_key_refresh: Option<u8>,
    #[cfg(feature = "ble-hci")]
    pending_ctrl: PendingCtrlQueue,
    #[cfg(feature = "ble-hci")]
    eff_max_tx_octets: u16,
    #[cfg(feature = "ble-hci")]
    eff_max_tx_time: u16,
    #[cfg(feature = "ble-hci")]
    eff_max_rx_octets: u16,
    #[cfg(feature = "ble-hci")]
    eff_max_rx_time: u16,
    #[cfg(feature = "ble-hci")]
    pending_data_len_change: Option<(u16, u16, u16, u16)>,
    #[cfg(feature = "ble-hci")]
    tx_phy: u8,
    #[cfg(feature = "ble-hci")]
    rx_phy: u8,
    #[cfg(feature = "ble-hci")]
    pending_phy_upd: Option<PendingPhyUpdate>,
    #[cfg(feature = "ble-hci")]
    pending_phy_complete: Option<(u8, u8)>,
    _security: PhantomData<S>,
}

impl<S> BleConnection<'_, '_, S> {
    fn queue_tx_raw(
        &mut self,
        llid: u8,
        payload: &[u8],
        is_acl: bool,
    ) -> Result<usize, BleError> {
        if payload.len() > MAX_DATA_PDU_LEN {
            return Err(BleError::PayloadTooLong);
        }
        let slot = self.tx_wr_idx;
        let desc = EM_CON_TXDESC_BASE + slot * 0x10;
        fence_i_r();
        let txcntl = em::read_u16(desc);
        if txcntl & 0x8000 == 0 {
            return Err(BleError::TxQueueFull);
        }
        // If this completed slot previously held a host ACL PDU whose credit was not yet
        // reclaimed, preserve the credit before overwriting the slot (e.g. for an LLCP reply).
        if self.acl_tx_pending[slot] {
            self.acl_tx_pending[slot] = false;
            self.completed_acl_tx = self.completed_acl_tx.saturating_add(1);
        }
        let buf_off = EM_CON_TXBUF_BASE + (slot as u16) * EM_CON_TXBUF_STRIDE;
        em::write_bytes(buf_off as usize, payload);
        let txphce = ((payload.len() as u16) << 8) | u16::from(llid & 0x03);
        em::write_u16(desc + 0x02, txphce);
        em::write_u16(desc + 0x04, if payload.is_empty() { 0 } else { buf_off });
        fence_w_o();
        // Clear TXDONE (bit 15) to hand descriptor to RW-BLE hardware.
        em::write_u16(desc, txcntl & 0x7FFF);
        self.acl_tx_pending[slot] = is_acl;
        self.tx_wr_idx = (slot + 1) % EM_CON_TXDESC_COUNT;
        Ok(slot)
    }

    /// Reason code from a peer `LL_TERMINATE_IND`, if received.
    pub fn remote_terminate_reason(&self) -> Option<u8> {
        self.remote_terminate_reason
    }

    /// Approximate microseconds remaining until the next connection event anchor.
    ///
    /// Callers running inside an async executor can yield/sleep until ~2 ms before this
    /// deadline so other tasks (such as `trouble-host`) run without starvation.
    pub fn time_until_next_event_us(&self) -> u32 {
        let (now_hs, _) = self.ble.sample_clock();
        let diff_hs = self.anchor_hs.wrapping_sub(now_hs) & 0x0FFF_FFFF;
        if diff_hs > 0x0800_0000 {
            0
        } else {
            diff_hs.saturating_mul(312)
        }
    }

    fn check_local_terminate_done(&mut self) {
        if let Some(slot) = self.terminate_slot {
            self.terminate_attempts = self.terminate_attempts.saturating_add(1);
            let desc = EM_CON_TXDESC_BASE + slot * 0x10;
            if (em::read_u16(desc) & 0x8000 != 0) || self.terminate_attempts >= 3 {
                fence_i_r();
                self.terminated = true;
            }
        }
    }

    fn apply_pending_updates(&mut self, cs: usize) -> u32 {
        if let Some(upd) = self.pending_ch_map
            && upd.instant == self.evt_cnt
        {
            em::write_u16(cs + 0x32, u16::from_le_bytes([upd.ch_map[0], upd.ch_map[1]]));
            em::write_u16(cs + 0x34, u16::from_le_bytes([upd.ch_map[2], upd.ch_map[3]]));
            em::write_u16(cs + 0x36, (upd.ch_map[4] & 0x1F) as u16);
            self.pending_ch_map = None;
        }
        #[cfg(feature = "ble-hci")]
        if let Some(upd) = self.pending_phy_upd
            && upd.instant == self.evt_cnt
        {
            self.tx_phy = upd.tx_phy;
            self.rx_phy = upd.rx_phy;
            let tx_rate: u16 = if self.tx_phy == 2 { 1 } else { 0 };
            let rx_rate: u16 = if self.rx_phy == 2 { 1 } else { 0 };
            // RW-BLE EM_BLE_THRCNTL_RATECNTL (CS + 0x06): AUXTHR=1, RXTHR=1, RXRATE[3:2], TXRATE[1:0].
            em::write_u16(cs + 0x06, 0x1100 | (rx_rate << 2) | tx_rate);
            self.pending_phy_upd = None;
            self.pending_phy_complete = Some((self.tx_phy, self.rx_phy));
        }
        if let Some(upd) = self.pending_conn_upd
            && upd.instant == self.evt_cnt
        {
            (self.anchor_hs, self.anchor_hus) =
                add_ble_time(self.anchor_hs, self.anchor_hus, upd.win_offset_hs, 0);
            self.interval_hs = upd.interval_hs;
            self.timeout_us = upd.timeout_us;
            let extra = upd.win_size_us;
            self.pending_conn_upd = None;
            return extra;
        }
        0
    }

    /// Fast-forward past any connection events whose anchor has already elapsed (e.g. while
    /// another Embassy task ran heavy CPU work such as P-256 ECDH) so `evt_cnt`, CSA #2 channel,
    /// and RX window stay synchronized with the peer.
    fn compute_schedule(&mut self, cs: usize) -> (u32, u32) {
        let mut extra_win_us = self.apply_pending_updates(cs);
        loop {
            let win_us = if self.first_event {
                self.win_size_us + 2_000
            } else {
                (800 + self.missed_events * 600 + extra_win_us).min(12_000)
            };
            let lead_hs = if self.first_event {
                2u32
            } else {
                ((win_us / 2) / 312).clamp(1, 20)
            };
            let sched_hs = self.anchor_hs.wrapping_sub(lead_hs) & 0x0FFF_FFFF;
            let (now_hs, _) = self.ble.sample_clock();
            let diff = sched_hs.wrapping_sub(now_hs) & 0x0FFF_FFFF;
            // Require at least 2 half-slots of lead time unless this is the first event.
            if (2..=0x0800_0000).contains(&diff) || self.first_event {
                return (sched_hs, win_us);
            }
            (self.anchor_hs, self.anchor_hus) =
                add_ble_time(self.anchor_hs, self.anchor_hus, self.interval_hs, 0);
            self.evt_cnt = self.evt_cnt.wrapping_add(1);
            self.unmapped_ch = (self.unmapped_ch + self.hop) % 37;
            self.missed_events = self.missed_events.saturating_add(1);
            extra_win_us = self.apply_pending_updates(cs);
        }
    }
}

impl BleConnection<'_, '_, Plain> {
    /// Queue a plaintext BLE Data Channel PDU (`LLID_START`, `LLID_CONT_OR_EMPTY`, or `LLID_CTRL`).
    pub fn queue_tx(&mut self, llid: u8, payload: &[u8]) -> Result<(), BleError> {
        self.queue_tx_raw(llid, payload, false).map(|_| ())
    }

    /// Frame and queue an L2CAP SDU (`cid = 0x0004` for ATT) as a single `LLID_START` PDU.
    pub fn send_l2cap(&mut self, cid: u16, sdu: &[u8]) -> Result<(), BleError> {
        if sdu.len() + 4 > MAX_DATA_PDU_LEN {
            return Err(BleError::PayloadTooLong);
        }
        let mut pdu = [0u8; MAX_DATA_PDU_LEN];
        pdu[0..2].copy_from_slice(&(sdu.len() as u16).to_le_bytes());
        pdu[2..4].copy_from_slice(&cid.to_le_bytes());
        pdu[4..4 + sdu.len()].copy_from_slice(sdu);
        self.queue_tx(LLID_START, &pdu[..4 + sdu.len()])
    }

    /// Queue `LL_TERMINATE_IND` with `reason` on this plaintext connection.
    pub fn disconnect(&mut self, reason: u8) {
        if self.terminate_slot.is_none() {
            match self.queue_tx_raw(LLID_CTRL, &[LL_TERMINATE_IND, reason], false) {
                Ok(slot) => {
                    self.terminate_slot = Some(slot);
                    self.pending_terminate = None;
                }
                Err(_) => {
                    self.pending_terminate = Some(reason);
                }
            }
        }
    }

    fn flush_pending_terminate(&mut self) {
        if let Some(reason) = self.pending_terminate
            && let Ok(slot) = self.queue_tx_raw(LLID_CTRL, &[LL_TERMINATE_IND, reason], false)
        {
            self.terminate_slot = Some(slot);
            self.pending_terminate = None;
        }
    }

    /// Execute the next scheduled connection event, automatically handling core LLCP
    /// control PDUs and invoking `on_acl_rx(llid, payload)` for non-empty ACL data PDUs.
    pub fn poll_event(
        &mut self,
        mut on_acl_rx: impl FnMut(u8, &[u8]),
    ) -> Result<ConnEventStats, BleError> {
        if self.terminated {
            return Err(BleError::Disconnected);
        }
        if mtime_us().wrapping_sub(self.last_rx_us) > self.timeout_us {
            self.terminated = true;
            return Err(BleError::Disconnected);
        }

        let cs = EM_CS_BASE + (self.cs_idx as usize) * EM_CS_STRIDE;
        let (sched_hs, win_us) = self.compute_schedule(cs);

        // Wait until we are within 4 half-slots (~1.25 ms) of `sched_hs` before pushing ET.
        loop {
            let (now_hs, _) = self.ble.sample_clock();
            let diff = sched_hs.wrapping_sub(now_hs) & 0x0FFF_FFFF;
            if diff <= 4 || diff > 0x0800_0000 {
                break;
            }
            core::hint::spin_loop();
        }

        // Update event counter (CS + 0x60) for CSA #2 and unmapped channel for CSA #1.
        em::write_u16(cs + 0x60, self.evt_cnt);
        if !self.ch_sel_2 {
            let hopcntl = 0x8000 | (u16::from(self.hop) << 8) | u16::from(self.unmapped_ch);
            em::write_u16(cs + 0x18, hopcntl);
        }
        let rxwinsz = if win_us <= 0x3FFF {
            win_us as u16
        } else {
            0x8000 | ((win_us / 625).min(0x3FFF) as u16)
        };
        em::write_u16(cs + 0x1E, rxwinsz);

        let (now_hs, _) = self.ble.sample_clock();
        let rem_hs = sched_hs.wrapping_sub(now_hs) & 0x0FFF_FFFF;
        let target_hs = if !(2..=0x0800_0000).contains(&rem_hs) {
            now_hs.wrapping_add(2) & 0x0FFF_FFFF
        } else {
            sched_hs
        };
        let bw_us = win_us + 6_000;
        let et_idx = self.ble.push_et(self.cs_idx, target_hs, self.anchor_hus, bw_us);

        let mut rx_packets = 0u16;
        let mut rx_errors = 0u16;
        let mut synced = false;
        let mut completed = false;
        let start = mtime_us();
        let timeout = u64::from(bw_us) + 25_000;

        while mtime_us().wrapping_sub(start) < timeout {
            self.drain_con_rx(&mut rx_packets, &mut rx_errors, &mut synced, &mut on_acl_rx);
            if let Some(fifo) = self.ble.poll_fifo_event() {
                if fifo.rx_int() {
                    self.drain_con_rx(&mut rx_packets, &mut rx_errors, &mut synced, &mut on_acl_rx);
                }
                if (fifo.skip_act() && fifo.skip_et_idx() == et_idx)
                    || (fifo.end_act() && fifo.curr_et_idx() == et_idx)
                {
                    self.drain_con_rx(&mut rx_packets, &mut rx_errors, &mut synced, &mut on_acl_rx);
                    completed = true;
                    break;
                }
            }
            self.ble.clear_ble_err_irqs();
            core::hint::spin_loop();
        }
        if !completed {
            self.ble.cancel_et(et_idx);
        }

        if synced {
            self.first_event = false;
            self.missed_events = 0;
            self.last_rx_us = mtime_us();
        } else {
            self.missed_events = self.missed_events.saturating_add(1);
        }

        // Retry queuing `LL_TERMINATE_IND` if it previously hit `TxQueueFull`.
        self.flush_pending_terminate();
        // Close cleanly once the hardware TX descriptor for `LL_TERMINATE_IND` completes (or after 3 tries).
        self.check_local_terminate_done();

        // Advance anchor, event counter, and CSA #1 unmapped channel to next connection event.
        (self.anchor_hs, self.anchor_hus) =
            add_ble_time(self.anchor_hs, self.anchor_hus, self.interval_hs, 0);
        self.evt_cnt = self.evt_cnt.wrapping_add(1);
        self.unmapped_ch = (self.unmapped_ch + self.hop) % 37;

        Ok(ConnEventStats {
            rx_packets,
            rx_errors,
            synced,
            terminated: self.terminated,
        })
    }

    fn handle_llcp(&mut self, pdu: &[u8]) {
        if self.handle_llcp_common(pdu) {
            return;
        }
        let Some(&opcode) = pdu.first() else { return };
        match opcode {
            // LL_FEATURE_REQ -> LL_FEATURE_RSP (minimal BLE 5.x feature set)
            0x08 => {
                let rsp = [0x09, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
                let _ = self.queue_tx(LLID_CTRL, &rsp);
            }
            // LL_VERSION_IND -> LL_VERSION_IND (BLE 5.2 = 0x0B, Bouffalo = 0x07D0, sub=1)
            0x0C => {
                let rsp = [0x0C, 0x0B, 0xD0, 0x07, 0x01, 0x00];
                let _ = self.queue_tx(LLID_CTRL, &rsp);
            }
            // LL_PING_REQ -> LL_PING_RSP
            0x12 => {
                let _ = self.queue_tx(LLID_CTRL, &[0x13]);
            }
            // LL_LENGTH_REQ -> LL_LENGTH_RSP (27 B / 328 us)
            0x14 => {
                let rsp = [0x15, 27, 0, 0x48, 0x01, 27, 0, 0x48, 0x01];
                let _ = self.queue_tx(LLID_CTRL, &rsp);
            }
            other => {
                // LL_UNKNOWN_RSP
                let _ = self.queue_tx(LLID_CTRL, &[0x07, other]);
            }
        }
    }

    fn drain_con_rx(
        &mut self,
        rx_packets: &mut u16,
        rx_errors: &mut u16,
        synced: &mut bool,
        on_acl_rx: &mut impl FnMut(u8, &[u8]),
    ) {
        for _ in 0..EM_RXDESC_COUNT {
            let desc = EM_RXDESC_BASE + (self.ble.rx_idx as usize) * EM_RXDESC_STRIDE;
            let rxcntl = em::read_u16(desc);
            if rxcntl & 0x8000 == 0 {
                break;
            }
            fence_i_r();
            let rxstat = em::read_u16(desc + 0x02);
            let rxphce = em::read_u16(desc + 0x04);
            let clk0 = em::read_u16(desc + 0x08);
            let clk1 = em::read_u16(desc + 0x0A);
            let fcnt = em::read_u16(desc + 0x0C);
            let rxdataptr = em::read_u16(desc + 0x14);

            if rxstat & RXSTAT_ERR_MASK == 0 {
                if !*synced {
                    *synced = true;
                    self.anchor_hs = (u32::from(clk0) | (u32::from(clk1) << 16)) & 0x0FFF_FFFF;
                    self.anchor_hus = 624u16.saturating_sub(fcnt & 0x03FF);
                }
                let sn = ((rxphce >> 3) & 1) as u8;
                let is_dup = self.last_rx_sn == Some(sn);
                self.last_rx_sn = Some(sn);
                let llid = (rxphce & 0x03) as u8;
                let len = ((rxphce >> 8) as usize).min(MAX_DATA_PDU_LEN);
                *rx_packets = rx_packets.saturating_add(1);
                if len > 0 && !is_dup {
                    let mut buf = [0u8; MAX_DATA_PDU_LEN];
                    if em::read_bytes(rxdataptr as usize, &mut buf[..len]) {
                        if llid == LLID_CTRL {
                            self.handle_llcp(&buf[..len]);
                        } else if llid == LLID_START || llid == LLID_CONT_OR_EMPTY {
                            on_acl_rx(llid, &buf[..len]);
                        }
                    } else {
                        *rx_errors = rx_errors.saturating_add(1);
                    }
                }
            } else {
                *rx_errors = rx_errors.saturating_add(1);
            }

            fence_w_o();
            em::write_u16(desc, rxcntl & 0x7FFF);
            self.ble.rx_idx = ((self.ble.rx_idx as usize + 1) % EM_RXDESC_COUNT) as u8;
        }
    }
}

#[cfg(feature = "ble-hci")]
impl BleConnection<'_, '_, Secured> {
    fn queue_tx_secured(
        &mut self,
        llid: u8,
        payload: &[u8],
        is_acl: bool,
        crypto: &mut impl BleCrypto,
    ) -> Result<usize, BleError> {
        let enc_sess = match &mut self.enc {
            LinkSecurity::Encrypted(sess) => Some((sess, false)),
            LinkSecurity::PausingSendRsp(sess) => {
                // Encrypt every pending TX PDU up to and including `LL_PAUSE_ENC_RSP` so
                // previously deferred control replies never leak plaintext ahead of it.
                let finish = llid == LLID_CTRL && payload == [LL_PAUSE_ENC_RSP];
                Some((sess, finish))
            }
            _ => None,
        };
        if let Some((sess, finish_pause)) = enc_sess
            && !payload.is_empty()
        {
            if payload.len() + 4 > MAX_DATA_PDU_LEN {
                return Err(BleError::PayloadTooLong);
            }
            // Check TX ring space before advancing `tx_pkt_cnt`.
            let desc = EM_CON_TXDESC_BASE + self.tx_wr_idx * 0x10;
            fence_i_r();
            if em::read_u16(desc) & 0x8000 == 0 {
                return Err(BleError::TxQueueFull);
            }
            if sess.tx_pkt_cnt >= (1u64 << 39) {
                self.remote_terminate_reason = Some(0x3D);
                self.terminated = true;
                return Err(BleError::CryptoFailed);
            }
            let mut enc = [0u8; MAX_DATA_PDU_LEN];
            enc[..payload.len()].copy_from_slice(payload);
            let nonce = ble_ccm_nonce(sess.tx_pkt_cnt, false, &sess.iv);
            // Match `queue_tx_raw` header encoding (`txphce = llid & 0x03`, RFU bits 5..7 are 0).
            let aad = [llid & 0x03];
            let mic = crypto.ccm_encrypt_tag4(&sess.sk.0, &nonce, &aad, &mut enc[..payload.len()])?;
            enc[payload.len()..payload.len() + 4].copy_from_slice(&mic);
            sess.tx_pkt_cnt += 1;
            let queued = self.queue_tx_raw(llid, &enc[..payload.len() + 4], is_acl)?;
            if finish_pause {
                // Drop and scrub `LinkSession` immediately once `LL_PAUSE_ENC_RSP` is queued.
                self.enc = LinkSecurity::PausingAwaitPeerRsp;
            }
            return Ok(queued);
        }
        self.queue_tx_raw(llid, payload, is_acl)
    }

    fn queue_ctrl_or_defer(&mut self, pdu: &[u8], crypto: &mut impl BleCrypto) -> bool {
        if !self.pending_ctrl.is_empty()
            || self.queue_tx_secured(LLID_CTRL, pdu, false, crypto).is_err()
        {
            return self.pending_ctrl.push(pdu);
        }
        true
    }

    fn flush_pending_ctrl(&mut self, crypto: &mut impl BleCrypto) {
        while let Some(front) = self.pending_ctrl.front() {
            let mut copy = [0u8; 16];
            let len = front.len();
            copy[..len].copy_from_slice(front);
            if self
                .queue_tx_secured(LLID_CTRL, &copy[..len], false, crypto)
                .is_ok()
            {
                self.pending_ctrl.pop();
            } else {
                break;
            }
        }
    }

    /// Queue one host ACL Data Channel PDU fragment (encrypting when the link is encrypted).
    /// Pass `is_final = true` only for the last fragment of a host HCI ACL packet so
    /// `Number_Of_Completed_Packets` returns exactly one credit per host packet.
    pub(crate) fn queue_acl_tx_chunk(
        &mut self,
        llid: u8,
        payload: &[u8],
        is_final: bool,
        crypto: &mut impl BleCrypto,
    ) -> Result<(), BleError> {
        self.queue_tx_secured(llid, payload, is_final, crypto)
            .map(|_| ())
    }

    /// Negotiated maximum plaintext TX payload octets per Link-Layer Data PDU (27..=247).
    pub(crate) fn eff_max_tx_octets(&self) -> usize {
        usize::from(self.eff_max_tx_octets)
    }

    /// Current active `(tx_phy, rx_phy)` (`1` = LE 1M, `2` = LE 2M).
    pub(crate) fn current_phys(&self) -> (u8, u8) {
        (self.tx_phy, self.rx_phy)
    }

    /// Initiate a Link-Layer Data Length Update (`LL_LENGTH_REQ`, Core Spec Vol 6 Part B §5.1.9).
    pub(crate) fn request_data_length(
        &mut self,
        tx_octets: u16,
        tx_time: u16,
        crypto: &mut impl BleCrypto,
    ) -> Result<(), BleError> {
        if self.is_encryption_paused() {
            return Err(BleError::InvalidState);
        }
        let tx_oct = tx_octets.clamp(27, MAX_TX_DATA_OCTETS);
        let tx_t = tx_time.clamp(328, MAX_DATA_TIME_US);
        let rx_oct = MAX_TX_DATA_OCTETS.to_le_bytes();
        let rx_t = MAX_DATA_TIME_US.to_le_bytes();
        let tx_o = tx_oct.to_le_bytes();
        let tx_tb = tx_t.to_le_bytes();
        let req = [
            LL_LENGTH_REQ,
            rx_oct[0],
            rx_oct[1],
            rx_t[0],
            rx_t[1],
            tx_o[0],
            tx_o[1],
            tx_tb[0],
            tx_tb[1],
        ];
        self.queue_ctrl_or_defer(&req, crypto);
        Ok(())
    }

    /// Initiate a Link-Layer PHY Update (`LL_PHY_REQ`, Core Spec Vol 6 Part B §5.1.10).
    pub(crate) fn request_phy(
        &mut self,
        tx_phys: u8,
        rx_phys: u8,
        crypto: &mut impl BleCrypto,
    ) -> Result<(), BleError> {
        if self.is_encryption_paused() {
            return Err(BleError::InvalidState);
        }
        // Clamp to supported PHYs: bit 0 = LE 1M, bit 1 = LE 2M.
        let tx = (tx_phys & 0x03).max(0x01);
        let rx = (rx_phys & 0x03).max(0x01);
        self.queue_ctrl_or_defer(&[LL_PHY_REQ, tx, rx], crypto);
        Ok(())
    }

    /// Returns `true` while an encryption start or pause/refresh handshake is in flight and ACL TX must be paused.
    pub(crate) fn is_encryption_paused(&self) -> bool {
        matches!(
            self.enc,
            LinkSecurity::WaitingLtk { .. }
                | LinkSecurity::Starting { .. }
                | LinkSecurity::PausingSendRsp(_)
                | LinkSecurity::PausingAwaitPeerRsp
                | LinkSecurity::Paused
        )
    }

    /// Take a pending `LE_Long_Term_Key_Request` raised by a peer `LL_ENC_REQ`.
    pub(crate) fn take_ltk_request(&mut self) -> Option<LtkRequest> {
        self.pending_ltk_req.take()
    }

    /// Take a pending `Encryption_Change_V1` status raised when `LL_START_ENC_RSP` completes.
    pub(crate) fn take_encryption_change(&mut self) -> Option<u8> {
        self.pending_enc_change.take()
    }

    /// Take a pending `Encryption_Key_Refresh_Complete` status after pause + re-encrypt completes.
    pub(crate) fn take_key_refresh(&mut self) -> Option<u8> {
        self.pending_key_refresh.take()
    }

    /// Take a pending `LE_Data_Length_Change` `(max_tx_oct, max_tx_time, max_rx_oct, max_rx_time)`.
    pub(crate) fn take_data_length_change(&mut self) -> Option<(u16, u16, u16, u16)> {
        self.pending_data_len_change.take()
    }

    /// Take a pending `LE_PHY_Update_Complete` `(tx_phy, rx_phy)`.
    pub(crate) fn take_phy_update(&mut self) -> Option<(u8, u8)> {
        self.pending_phy_complete.take()
    }

    /// Provide the 16-byte little-endian LTK from `LE_Long_Term_Key_Request_Reply` (`0x201A`),
    /// derive the session key `SK = AES-128-ECB(LTK, SKD)`, and queue plaintext `LL_START_ENC_REQ`.
    pub(crate) fn reply_ltk(
        &mut self,
        ltk_le: &[u8; 16],
        crypto: &mut impl BleCrypto,
    ) -> Result<(), BleError> {
        let LinkSecurity::WaitingLtk {
            skdm,
            skds,
            iv,
            refresh,
        } = self.enc
        else {
            return Err(BleError::InvalidState);
        };
        let mut ltk_be = [0u8; 16];
        for i in 0..16 {
            ltk_be[i] = ltk_le[15 - i];
        }
        let mut skd_be = ble_skd_be(&skdm, &skds);
        let mut sk_be = [0u8; 16];
        let enc_res = crypto.encrypt_ecb(&ltk_be, &skd_be, &mut sk_be);
        crate::crypto::scrub_bytes(&mut ltk_be);
        crate::crypto::scrub_bytes(&mut skd_be);
        enc_res?;

        // `LL_START_ENC_REQ` (0x05) is sent unencrypted per BLE Core Spec Vol 6 Part B §5.1.3.1.
        self.enc = LinkSecurity::Starting {
            sess: LinkSession {
                sk: SessionKey(sk_be),
                iv,
                tx_pkt_cnt: 0,
                rx_pkt_cnt: 0,
            },
            refresh,
        };
        crate::crypto::scrub_bytes(&mut sk_be);
        self.queue_ctrl_or_defer(&[LL_START_ENC_REQ], crypto);
        Ok(())
    }

    /// Reject the peer's `LL_ENC_REQ` (`LE_Long_Term_Key_Request_Negative_Reply`, `0x201B`)
    /// with `LL_REJECT_IND` (PIN or Key Missing = `0x06`). During a key refresh, rejecting the
    /// LTK terminates the link so it can never fall back to plaintext.
    pub(crate) fn reject_ltk(&mut self, crypto: &mut impl BleCrypto) -> Result<(), BleError> {
        let LinkSecurity::WaitingLtk { refresh, .. } = self.enc else {
            return Err(BleError::InvalidState);
        };
        if refresh {
            self.enc = LinkSecurity::Paused;
            self.disconnect_secured(0x06, crypto);
        } else {
            self.enc = LinkSecurity::Plaintext;
            self.queue_ctrl_or_defer(&[LL_REJECT_IND, 0x06], crypto);
        }
        Ok(())
    }

    /// Reclaim completed ACL TX descriptors (`TXDONE == 1`) and return the number completed.
    pub(crate) fn reclaim_completed_acl_tx(&mut self) -> u16 {
        let mut completed = core::mem::take(&mut self.completed_acl_tx);
        for (slot, pending) in self.acl_tx_pending.iter_mut().enumerate() {
            if *pending {
                let desc = EM_CON_TXDESC_BASE + slot * 0x10;
                if em::read_u16(desc) & 0x8000 != 0 {
                    fence_i_r();
                    *pending = false;
                    completed = completed.saturating_add(1);
                }
            }
        }
        completed
    }

    pub(crate) fn disconnect_secured(&mut self, reason: u8, crypto: &mut impl BleCrypto) {
        if self.terminate_slot.is_none() {
            match self.queue_tx_secured(LLID_CTRL, &[LL_TERMINATE_IND, reason], false, crypto) {
                Ok(slot) => {
                    self.terminate_slot = Some(slot);
                    self.pending_terminate = None;
                }
                Err(_) => {
                    self.pending_terminate = Some(reason);
                }
            }
        }
    }

    fn flush_pending_terminate_secured(&mut self, crypto: &mut impl BleCrypto) {
        if let Some(reason) = self.pending_terminate
            && let Ok(slot) =
                self.queue_tx_secured(LLID_CTRL, &[LL_TERMINATE_IND, reason], false, crypto)
        {
            self.terminate_slot = Some(slot);
            self.pending_terminate = None;
        }
    }

    /// Async counterpart to [`BleConnection::poll_event`] using RW-DM IRQ wakeup when enabled,
    /// with hardware AES-128-CCM Link-Layer encryption support.
    pub(crate) async fn poll_event_async(
        &mut self,
        crypto: &mut impl BleCrypto,
        mut on_acl_rx: impl FnMut(u8, &[u8]),
    ) -> Result<ConnEventStats, BleError> {
        if self.terminated {
            return Err(BleError::Disconnected);
        }
        if mtime_us().wrapping_sub(self.last_rx_us) > self.timeout_us {
            self.terminated = true;
            return Err(BleError::Disconnected);
        }

        self.flush_pending_ctrl(crypto);

        let cs = EM_CS_BASE + (self.cs_idx as usize) * EM_CS_STRIDE;
        let (sched_hs, win_us) = self.compute_schedule(cs);

        // Sleep until close to `sched_hs` so we never busy-spin across ms-scale waits.
        loop {
            let (now_hs, _) = self.ble.sample_clock();
            let diff = sched_hs.wrapping_sub(now_hs) & 0x0FFF_FFFF;
            if diff <= 4 || diff > 0x0800_0000 {
                break;
            }
            if diff > 6 {
                embassy_time::Timer::after(embassy_time::Duration::from_micros(
                    u64::from((diff - 4).min(64)) * 312,
                ))
                .await;
            } else {
                embassy_futures::yield_now().await;
            }
        }

        em::write_u16(cs + 0x60, self.evt_cnt);
        if !self.ch_sel_2 {
            let hopcntl = 0x8000 | (u16::from(self.hop) << 8) | u16::from(self.unmapped_ch);
            em::write_u16(cs + 0x18, hopcntl);
        }
        let rxwinsz = if win_us <= 0x3FFF {
            win_us as u16
        } else {
            0x8000 | ((win_us / 625).min(0x3FFF) as u16)
        };
        em::write_u16(cs + 0x1E, rxwinsz);

        let (now_hs, _) = self.ble.sample_clock();
        let rem_hs = sched_hs.wrapping_sub(now_hs) & 0x0FFF_FFFF;
        let target_hs = if !(2..=0x0800_0000).contains(&rem_hs) {
            now_hs.wrapping_add(2) & 0x0FFF_FFFF
        } else {
            sched_hs
        };
        let bw_us = win_us + 6_000;
        let et_idx = self.ble.push_et(self.cs_idx, target_hs, self.anchor_hus, bw_us);
        let et_guard = embassy_hal_internal::drop::OnDrop::new(|| cancel_et_raw(et_idx));

        let mut rx_packets = 0u16;
        let mut rx_errors = 0u16;
        let mut synced = false;
        let mut completed = false;
        let deadline = embassy_time::Instant::now()
            + embassy_time::Duration::from_micros(u64::from(bw_us) + 25_000);

        while embassy_time::Instant::now() < deadline {
            self.drain_con_rx_secured(
                &mut rx_packets,
                &mut rx_errors,
                &mut synced,
                crypto,
                &mut on_acl_rx,
            );
            if let Some(fifo) = self.ble.poll_fifo_event() {
                if fifo.rx_int() {
                    self.drain_con_rx_secured(
                        &mut rx_packets,
                        &mut rx_errors,
                        &mut synced,
                        crypto,
                        &mut on_acl_rx,
                    );
                }
                if (fifo.skip_act() && fifo.skip_et_idx() == et_idx)
                    || (fifo.end_act() && fifo.curr_et_idx() == et_idx)
                {
                    self.drain_con_rx_secured(
                        &mut rx_packets,
                        &mut rx_errors,
                        &mut synced,
                        crypto,
                        &mut on_acl_rx,
                    );
                    completed = true;
                    break;
                }
            } else {
                self.ble.clear_ble_err_irqs();
                wait_dm_fifo_until(deadline).await;
            }
        }
        if completed {
            et_guard.defuse();
        } else {
            drop(et_guard);
        }

        if synced {
            self.first_event = false;
            self.missed_events = 0;
            self.last_rx_us = mtime_us();
        } else {
            self.missed_events = self.missed_events.saturating_add(1);
        }

        self.flush_pending_ctrl(crypto);
        self.flush_pending_terminate_secured(crypto);
        self.check_local_terminate_done();

        (self.anchor_hs, self.anchor_hus) =
            add_ble_time(self.anchor_hs, self.anchor_hus, self.interval_hs, 0);
        self.evt_cnt = self.evt_cnt.wrapping_add(1);
        self.unmapped_ch = (self.unmapped_ch + self.hop) % 37;

        Ok(ConnEventStats {
            rx_packets,
            rx_errors,
            synced,
            terminated: self.terminated,
        })
    }

    fn drain_con_rx_secured(
        &mut self,
        rx_packets: &mut u16,
        rx_errors: &mut u16,
        synced: &mut bool,
        crypto: &mut impl BleCrypto,
        on_acl_rx: &mut impl FnMut(u8, &[u8]),
    ) {
        for _ in 0..EM_RXDESC_COUNT {
            let desc = EM_RXDESC_BASE + (self.ble.rx_idx as usize) * EM_RXDESC_STRIDE;
            let rxcntl = em::read_u16(desc);
            if rxcntl & 0x8000 == 0 {
                break;
            }
            fence_i_r();
            let rxstat = em::read_u16(desc + 0x02);
            let rxphce = em::read_u16(desc + 0x04);
            let clk0 = em::read_u16(desc + 0x08);
            let clk1 = em::read_u16(desc + 0x0A);
            let fcnt = em::read_u16(desc + 0x0C);
            let rxdataptr = em::read_u16(desc + 0x14);

            if rxstat & RXSTAT_ERR_MASK == 0 {
                if !*synced {
                    *synced = true;
                    self.anchor_hs = (u32::from(clk0) | (u32::from(clk1) << 16)) & 0x0FFF_FFFF;
                    self.anchor_hus = 624u16.saturating_sub(fcnt & 0x03FF);
                }
                let sn = ((rxphce >> 3) & 1) as u8;
                let is_dup = self.last_rx_sn == Some(sn);
                self.last_rx_sn = Some(sn);
                let llid = (rxphce & 0x03) as u8;
                let len = ((rxphce >> 8) as usize).min(MAX_DATA_PDU_LEN);
                *rx_packets = rx_packets.saturating_add(1);
                if len > 0 && !is_dup {
                    let mut buf = [0u8; MAX_DATA_PDU_LEN];
                    if em::read_bytes(rxdataptr as usize, &mut buf[..len]) {
                        self.deliver_rx_pdu(rxphce, llid, &mut buf[..len], crypto, on_acl_rx);
                    } else {
                        *rx_errors = rx_errors.saturating_add(1);
                    }
                }
            } else {
                *rx_errors = rx_errors.saturating_add(1);
            }

            fence_w_o();
            em::write_u16(desc, rxcntl & 0x7FFF);
            self.ble.rx_idx = ((self.ble.rx_idx as usize + 1) % EM_RXDESC_COUNT) as u8;
        }
    }

    #[cfg(feature = "ble-hci")]
    fn deliver_rx_pdu(
        &mut self,
        rxphce: u16,
        llid: u8,
        buf: &mut [u8],
        crypto: &mut impl BleCrypto,
        on_acl_rx: &mut impl FnMut(u8, &[u8]),
    ) {
        match self.enc {
            LinkSecurity::Plaintext
            | LinkSecurity::WaitingLtk { refresh: false, .. } => {
                if llid == LLID_CTRL {
                    self.handle_llcp_secured(buf, crypto);
                } else if llid == LLID_START || llid == LLID_CONT_OR_EMPTY {
                    on_acl_rx(llid, buf);
                }
            }
            LinkSecurity::Starting { ref mut sess, .. } => {
                // Allow plaintext `LL_TERMINATE_IND` if Central aborts before encryption starts.
                if llid == LLID_CTRL && buf.len() == 2 && buf[0] == LL_TERMINATE_IND {
                    self.remote_terminate_reason = Some(buf[1]);
                    self.terminated = true;
                    return;
                }
                if buf.len() <= 4 {
                    self.remote_terminate_reason = Some(0x3D);
                    self.terminated = true;
                    return;
                }
                if sess.rx_pkt_cnt >= (1u64 << 39) {
                    self.remote_terminate_reason = Some(0x3D);
                    self.terminated = true;
                    return;
                }
                let plain_len = buf.len() - 4;
                let mut mic = [0u8; 4];
                mic.copy_from_slice(&buf[plain_len..]);
                let nonce = ble_ccm_nonce(sess.rx_pkt_cnt, true, &sess.iv);
                let aad = [(rxphce as u8) & 0xE3];
                let ok = crypto
                    .ccm_decrypt_tag4(&sess.sk.0, &nonce, &aad, &mut buf[..plain_len], &mic)
                    .unwrap_or(false);
                if !ok {
                    // MIC failure during Start Encryption terminates the link (0x3D).
                    self.remote_terminate_reason = Some(0x3D);
                    self.terminated = true;
                    return;
                }
                sess.rx_pkt_cnt += 1;
                if llid == LLID_CTRL && plain_len == 1 && buf[0] == LL_START_ENC_RSP {
                    let prev = core::mem::replace(&mut self.enc, LinkSecurity::Paused);
                    let mut was_refresh = false;
                    if let LinkSecurity::Starting { sess, refresh } = prev {
                        self.enc = LinkSecurity::Encrypted(sess);
                        was_refresh = refresh;
                    }
                    self.queue_ctrl_or_defer(&[LL_START_ENC_RSP], crypto);
                    if was_refresh {
                        self.pending_key_refresh = Some(0x00);
                    } else {
                        self.pending_enc_change = Some(0x00);
                    }
                } else if llid == LLID_CTRL {
                    self.handle_llcp_secured(&buf[..plain_len], crypto);
                }
            }
            LinkSecurity::Encrypted(ref mut sess) => {
                if buf.len() <= 4 {
                    self.remote_terminate_reason = Some(0x3D);
                    self.terminated = true;
                    return;
                }
                if sess.rx_pkt_cnt >= (1u64 << 39) {
                    self.remote_terminate_reason = Some(0x3D);
                    self.terminated = true;
                    return;
                }
                let plain_len = buf.len() - 4;
                let mut mic = [0u8; 4];
                mic.copy_from_slice(&buf[plain_len..]);
                let nonce = ble_ccm_nonce(sess.rx_pkt_cnt, true, &sess.iv);
                let aad = [(rxphce as u8) & 0xE3];
                let ok = crypto
                    .ccm_decrypt_tag4(&sess.sk.0, &nonce, &aad, &mut buf[..plain_len], &mic)
                    .unwrap_or(false);
                if !ok {
                    self.remote_terminate_reason = Some(0x3D);
                    self.terminated = true;
                    return;
                }
                sess.rx_pkt_cnt += 1;
                if llid == LLID_CTRL {
                    self.handle_llcp_secured(&buf[..plain_len], crypto);
                } else if llid == LLID_START || llid == LLID_CONT_OR_EMPTY {
                    on_acl_rx(llid, &buf[..plain_len]);
                }
            }
            LinkSecurity::PausingSendRsp(_) => {
                // Before our encrypted `LL_PAUSE_ENC_RSP` is queued, peer RX is still ciphertext.
            }
            LinkSecurity::PausingAwaitPeerRsp => {
                // Core Spec Vol 6 Part B §5.1.3.2: accept peer's unencrypted
                // `LL_PAUSE_ENC_RSP` or `LL_TERMINATE_IND` once our response is queued.
                if llid == LLID_CTRL {
                    if buf.len() == 1 && buf[0] == LL_PAUSE_ENC_RSP {
                        self.enc = LinkSecurity::Paused;
                    } else if buf.len() == 2 && buf[0] == LL_TERMINATE_IND {
                        self.handle_llcp_common(buf);
                    }
                }
            }
            LinkSecurity::Paused | LinkSecurity::WaitingLtk { refresh: true, .. } => {
                // Encryption paused for key refresh: drop all ACL; accept only LL_ENC_REQ / LL_TERMINATE_IND.
                if llid == LLID_CTRL
                    && matches!(buf.first(), Some(&LL_ENC_REQ) | Some(&LL_TERMINATE_IND))
                {
                    self.handle_llcp_secured(buf, crypto);
                }
            }
        }
    }

    fn apply_length_negotiation(&mut self, pdu: &[u8]) {
        if pdu.len() != 9 {
            return;
        }
        let peer_rx_oct = u16::from_le_bytes([pdu[1], pdu[2]]);
        let peer_rx_time = u16::from_le_bytes([pdu[3], pdu[4]]);
        let peer_tx_oct = u16::from_le_bytes([pdu[5], pdu[6]]);
        let peer_tx_time = u16::from_le_bytes([pdu[7], pdu[8]]);
        // Cap both TX and RX plaintext octets at 247 so encrypted + 4 B MIC <= 251 B air PDU.
        let new_tx = peer_rx_oct.clamp(27, MAX_TX_DATA_OCTETS);
        let new_tx_time = peer_rx_time.clamp(328, MAX_DATA_TIME_US);
        let new_rx = peer_tx_oct.clamp(27, MAX_TX_DATA_OCTETS);
        let new_rx_time = peer_tx_time.clamp(328, MAX_DATA_TIME_US);
        if (new_tx, new_tx_time, new_rx, new_rx_time)
            != (
                self.eff_max_tx_octets,
                self.eff_max_tx_time,
                self.eff_max_rx_octets,
                self.eff_max_rx_time,
            )
        {
            self.eff_max_tx_octets = new_tx;
            self.eff_max_tx_time = new_tx_time;
            self.eff_max_rx_octets = new_rx;
            self.eff_max_rx_time = new_rx_time;
            self.pending_data_len_change = Some((new_tx, new_tx_time, new_rx, new_rx_time));
        }
    }

    fn handle_llcp_secured(&mut self, pdu: &[u8], crypto: &mut impl BleCrypto) {
        let Some(&opcode) = pdu.first() else { return };
        match opcode {
            // LL_ENC_REQ (23 bytes exact: op + rand(8) + ediv(2) + skdm(8) + ivm(4))
            LL_ENC_REQ => {
                if pdu.len() != 23 {
                    self.queue_ctrl_or_defer(&[LL_REJECT_IND, 0x1E], crypto);
                    return;
                }
                match self.enc {
                    LinkSecurity::Plaintext | LinkSecurity::Paused => {
                        let refresh = matches!(self.enc, LinkSecurity::Paused);
                        let mut rand = [0u8; 8];
                        rand.copy_from_slice(&pdu[1..9]);
                        let ediv = u16::from_le_bytes([pdu[9], pdu[10]]);
                        let mut skdm = [0u8; 8];
                        skdm.copy_from_slice(&pdu[11..19]);
                        let mut iv = [0u8; 8];
                        iv[0..4].copy_from_slice(&pdu[19..23]);
                        let mut skds = [0u8; 8];
                        let mut ivs = [0u8; 4];
                        if crypto.fill_random(&mut skds).is_err()
                            || crypto.fill_random(&mut ivs).is_err()
                        {
                            self.queue_ctrl_or_defer(&[LL_REJECT_IND, 0x03], crypto);
                            return;
                        }
                        iv[4..8].copy_from_slice(&ivs);

                        let mut rsp = [0u8; 13];
                        rsp[0] = LL_ENC_RSP;
                        rsp[1..9].copy_from_slice(&skds);
                        rsp[9..13].copy_from_slice(&ivs);
                        self.enc = LinkSecurity::WaitingLtk {
                            skdm,
                            skds,
                            iv,
                            refresh,
                        };
                        self.pending_ltk_req = Some(LtkRequest { rand, ediv });
                        self.queue_ctrl_or_defer(&rsp, crypto);
                    }
                    LinkSecurity::WaitingLtk { .. } => {
                        // Duplicate retransmission while waiting for host LTK: ignore.
                    }
                    LinkSecurity::Starting { .. }
                    | LinkSecurity::Encrypted(_)
                    | LinkSecurity::PausingSendRsp(_)
                    | LinkSecurity::PausingAwaitPeerRsp => {
                        self.queue_ctrl_or_defer(&[LL_REJECT_IND, 0x0C], crypto);
                    }
                }
            }
            // LL_PAUSE_ENC_REQ (1 byte exact, Core Spec Vol 6 Part B §5.1.3.2):
            LL_PAUSE_ENC_REQ => {
                if pdu.len() != 1 {
                    self.queue_ctrl_or_defer(&[LL_REJECT_IND, 0x1E], crypto);
                    return;
                }
                if matches!(self.enc, LinkSecurity::Encrypted(_)) {
                    let prev = core::mem::replace(&mut self.enc, LinkSecurity::Paused);
                    if let LinkSecurity::Encrypted(sess) = prev {
                        self.enc = LinkSecurity::PausingSendRsp(sess);
                    }
                    if !self.queue_ctrl_or_defer(&[LL_PAUSE_ENC_RSP], crypto) {
                        // Do not remain paused indefinitely when the control queue cannot hold the reply.
                        self.terminated = true;
                    }
                } else {
                    self.queue_ctrl_or_defer(&[LL_REJECT_IND, 0x0C], crypto);
                }
            }
            // LL_FEATURE_REQ -> LL_FEATURE_RSP:
            // Byte 0: bit 0 = LE Encryption (0x01), bit 5 = LE Data Packet Length Extension (0x20).
            // Byte 1: bit 0 = LE 2M PHY (0x01).
            LL_FEATURE_REQ => {
                let rsp = [LL_FEATURE_RSP, 0x21, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
                self.queue_ctrl_or_defer(&rsp, crypto);
            }
            LL_VERSION_IND => {
                let rsp = [LL_VERSION_IND, 0x0B, 0xD0, 0x07, 0x01, 0x00];
                self.queue_ctrl_or_defer(&rsp, crypto);
            }
            LL_PING_REQ => {
                self.queue_ctrl_or_defer(&[LL_PING_RSP], crypto);
            }
            // LL_LENGTH_REQ -> LL_LENGTH_RSP (247 B RX / 247 B TX so +4B MIC fits 251 B air PDU)
            LL_LENGTH_REQ if pdu.len() == 9 => {
                self.apply_length_negotiation(pdu);
                let oct = MAX_TX_DATA_OCTETS.to_le_bytes();
                let t = MAX_DATA_TIME_US.to_le_bytes();
                let rsp = [
                    LL_LENGTH_RSP,
                    oct[0],
                    oct[1],
                    t[0],
                    t[1],
                    oct[0],
                    oct[1],
                    t[0],
                    t[1],
                ];
                self.queue_ctrl_or_defer(&rsp, crypto);
            }
            LL_LENGTH_RSP if pdu.len() == 9 => {
                self.apply_length_negotiation(pdu);
            }
            // LL_PHY_REQ -> LL_PHY_RSP (support LE 1M + LE 2M = 0x03)
            LL_PHY_REQ if pdu.len() >= 3 => {
                self.queue_ctrl_or_defer(&[LL_PHY_RSP, 0x03, 0x03], crypto);
            }
            // LL_PHY_UPDATE_IND (5 bytes: op + phy_c_to_p + phy_p_to_c + instant(2))
            LL_PHY_UPDATE_IND if pdu.len() >= 5 => {
                let c_to_p = pdu[1]; // Central -> Peripheral = our RX PHY
                let p_to_c = pdu[2]; // Peripheral -> Central = our TX PHY
                let instant = u16::from_le_bytes([pdu[3], pdu[4]]);
                let new_rx = match c_to_p {
                    0x01 => 1,
                    0x02 => 2,
                    _ => self.rx_phy,
                };
                let new_tx = match p_to_c {
                    0x01 => 1,
                    0x02 => 2,
                    _ => self.tx_phy,
                };
                if c_to_p == 0 && p_to_c == 0 {
                    self.pending_phy_complete = Some((self.tx_phy, self.rx_phy));
                } else {
                    self.pending_phy_upd = Some(PendingPhyUpdate {
                        instant,
                        tx_phy: new_tx,
                        rx_phy: new_rx,
                    });
                }
            }
            LL_CONN_UPDATE_IND
            | LL_CHANNEL_MAP_IND
            | LL_TERMINATE_IND
            | LL_UNKNOWN_RSP
            | LL_FEATURE_RSP
            | LL_REJECT_IND
            | 0x11
            | LL_PING_RSP
            | LL_PHY_RSP => {
                self.handle_llcp_common(pdu);
            }
            other => {
                self.queue_ctrl_or_defer(&[LL_UNKNOWN_RSP, other], crypto);
            }
        }
    }
}

impl<S> BleConnection<'_, '_, S> {
    /// Handle state-only LLCP opcodes that never emit a TX reply.
    /// Returns `true` if `pdu` was handled (or intentionally ignored).
    fn handle_llcp_common(&mut self, pdu: &[u8]) -> bool {
        let Some(&opcode) = pdu.first() else {
            return true;
        };
        match opcode {
            // LL_CONNECTION_UPDATE_IND (12 bytes: op + win_size(1) + win_off(2) + intv(2) + lat(2) + to(2) + instant(2))
            0x00 if pdu.len() >= 12 => {
                let interval = u16::from_le_bytes([pdu[4], pdu[5]]);
                let timeout = u16::from_le_bytes([pdu[8], pdu[9]]);
                if (6..=3200).contains(&interval) && timeout >= 10 {
                    self.pending_conn_upd = Some(PendingConnUpdate {
                        instant: u16::from_le_bytes([pdu[10], pdu[11]]),
                        win_size_us: u32::from(pdu[1].max(1)) * 1_250,
                        win_offset_hs: u32::from(u16::from_le_bytes([pdu[2], pdu[3]])) * 4,
                        interval_hs: u32::from(interval) * 4,
                        timeout_us: u64::from(timeout) * 10_000,
                    });
                }
                true
            }
            // LL_CHANNEL_MAP_IND (8 bytes: op + ch_map(5) + instant(2))
            0x01 if pdu.len() >= 8 => {
                let mut ch_map = [0u8; 5];
                ch_map.copy_from_slice(&pdu[1..6]);
                if active_channel_count(&ch_map) >= 2 {
                    self.pending_ch_map = Some(PendingChMapUpdate {
                        instant: u16::from_le_bytes([pdu[6], pdu[7]]),
                        ch_map,
                    });
                }
                true
            }
            // LL_TERMINATE_IND
            0x02 => {
                self.remote_terminate_reason = pdu.get(1).copied();
                self.terminated = true;
                true
            }
            // Ignore response / reject opcodes so we never enter an LL_UNKNOWN_RSP loop.
            0x07 | 0x09 | 0x0D | 0x11 | 0x13 | 0x15 => true,
            _ => false,
        }
    }
}

fn active_channel_count(ch_map: &[u8; 5]) -> u32 {
    ch_map[0].count_ones()
        + ch_map[1].count_ones()
        + ch_map[2].count_ones()
        + ch_map[3].count_ones()
        + (ch_map[4] & 0x1F).count_ones()
}

/// Build the 16-byte MSB-first `SKD = reverse(SKDm || SKDs)` input to `AES-128-ECB(LTK, SKD)`
/// per Bluetooth Core Spec Vol 6 Part E §1.
#[cfg(feature = "ble-hci")]
pub(crate) fn ble_skd_be(skdm: &[u8; 8], skds: &[u8; 8]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for i in 0..8 {
        out[i] = skds[7 - i];
        out[8 + i] = skdm[7 - i];
    }
    out
}

/// Build the 13-byte BLE AES-CCM nonce (`packetCounter[0..5] | (dir << 39) || IVm || IVs`)
/// per Bluetooth Core Spec Vol 6 Part E §1.
#[cfg(feature = "ble-hci")]
pub(crate) fn ble_ccm_nonce(pkt_cnt: u64, central_to_peripheral: bool, iv: &[u8; 8]) -> [u8; 13] {
    let cnt = pkt_cnt.to_le_bytes();
    let mut nonce = [0u8; 13];
    nonce[0..5].copy_from_slice(&cnt[0..5]);
    nonce[4] = (nonce[4] & 0x7F) | (u8::from(central_to_peripheral) << 7);
    nonce[5..13].copy_from_slice(iv);
    nonce
}

/// Add `(delta_hs, delta_hus)` to a 28-bit RW-DM `(hs, hus)` timestamp (`hus` in `0..625`).
pub(crate) fn add_ble_time(hs: u32, hus: u16, delta_hs: u32, delta_hus: u16) -> (u32, u16) {
    let total_hus = u32::from(hus) + u32::from(delta_hus);
    let carry_hs = total_hus / 625;
    let rem_hus = (total_hus % 625) as u16;
    let new_hs = hs.wrapping_add(delta_hs).wrapping_add(carry_hs) & 0x0FFF_FFFF;
    (new_hs, rem_hus)
}

/// Parse a 34-byte `CONNECT_IND` payload from RXDESC into a [`ConnectRequest`].
pub(crate) fn parse_connect_ind(
    rxphadv: u16,
    raw: &[u8],
    rx_hs: u32,
    rx_hus: u16,
) -> Option<ConnectRequest> {
    if raw.len() != 34 {
        return None;
    }
    let init_addr_type = if rxphadv & (1 << 6) != 0 {
        AddrType::Random
    } else {
        AddrType::Public
    };
    let ch_sel_2 = (rxphadv & (1 << 5)) != 0;
    let mut init_addr = [0u8; 6];
    init_addr.copy_from_slice(&raw[0..6]);
    let access_addr = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]);
    let crc_init = u32::from(raw[16]) | (u32::from(raw[17]) << 8) | (u32::from(raw[18]) << 16);
    let win_size = raw[19];
    let win_offset = u16::from_le_bytes([raw[20], raw[21]]);
    let interval = u16::from_le_bytes([raw[22], raw[23]]);
    let latency = u16::from_le_bytes([raw[24], raw[25]]);
    let timeout = u16::from_le_bytes([raw[26], raw[27]]);
    let mut ch_map = [0u8; 5];
    ch_map.copy_from_slice(&raw[28..33]);
    let hop = raw[33] & 0x1F;
    let sca = (raw[33] >> 5) & 0x07;
    // Validate mandatory BLE Core Spec Vol 6 Part B §2.3.3.1 ranges.
    if !(6..=3200).contains(&interval)
        || !(5..=16).contains(&hop)
        || timeout < 10
        || active_channel_count(&ch_map) < 2
    {
        return None;
    }
    Some(ConnectRequest {
        init_addr: BdAddr(init_addr),
        init_addr_type,
        access_addr,
        crc_init,
        win_size,
        win_offset,
        interval,
        latency,
        timeout,
        ch_map,
        hop,
        sca,
        ch_sel_2,
        rx_hs,
        rx_hus,
    })
}

/// Encode event duration in microseconds into RW-DM `ET.PRIOBW` (`sch_prog_push` format).
pub(crate) fn encode_priobw(duration_us: u32) -> u16 {
    if duration_us < 0x8000 {
        ((duration_us + 1) >> 1) as u16
    } else {
        let slots = ((duration_us + 625) / 625).min(0x7FFF) as u16;
        0x8000 | slots
    }
}

/// Convert raw BL616 BZ-modem RSSI byte to signed dBm (`rf_rssi_convert`: `5 - raw`).
pub(crate) fn rssi_from_raw(raw: u8) -> i8 {
    5i8.wrapping_sub(raw as i8)
}

/// Parse an advertising PDU from RX descriptor header + RSSI word + raw EM payload bytes.
pub(crate) fn parse_adv_rx(rxphadv: u16, rxchass: u16, payload: &[u8]) -> Option<AdvPacket> {
    let pdu_type = AdvPduType::from_bits((rxphadv & 0x0F) as u8)?;
    if matches!(pdu_type, AdvPduType::ScanReq | AdvPduType::ConnectInd) {
        return None;
    }
    if payload.len() < 6 {
        return None;
    }
    let addr_type = if rxphadv & (1 << 6) != 0 {
        AddrType::Random
    } else {
        AddrType::Public
    };
    let mut addr = [0u8; 6];
    addr.copy_from_slice(&payload[..6]);
    let adv_len = (payload.len() - 6).min(MAX_ADV_DATA_LEN);
    let mut data = [0u8; MAX_ADV_DATA_LEN];
    data[..adv_len].copy_from_slice(&payload[6..6 + adv_len]);
    Some(AdvPacket {
        pdu_type,
        addr_type,
        addr: BdAddr(addr),
        data,
        data_len: adv_len as u8,
        rssi_dbm: rssi_from_raw((rxchass & 0xFF) as u8),
    })
}

fn poll_until(mut cond: impl FnMut() -> bool, max_spins: u32) -> Result<(), BleError> {
    for _ in 0..max_spins {
        if cond() {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err(BleError::ResetTimeout)
}

/// Order prior EM descriptor/payload writes before MMIO doorbell / ownership handoff (`fence w, o`).
#[inline]
fn fence_w_o() {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("fence w, o", options(nostack, preserves_flags));
    }
    #[cfg(not(target_arch = "riscv32"))]
    core::sync::atomic::fence(core::sync::atomic::Ordering::Release);
}

/// Order hardware DMA/EM status reads before reading the descriptor payload (`fence i, r`).
#[inline]
fn fence_i_r() {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("fence i, r", options(nostack, preserves_flags));
    }
    #[cfg(not(target_arch = "riscv32"))]
    core::sync::atomic::fence(core::sync::atomic::Ordering::Acquire);
}

#[cfg(target_arch = "riscv32")]
fn mtime_us() -> u64 {
    loop {
        let hi1 = unsafe { core::ptr::read_volatile(0xE000_BFFC as *const u32) };
        let lo = unsafe { core::ptr::read_volatile(0xE000_BFF8 as *const u32) };
        let hi2 = unsafe { core::ptr::read_volatile(0xE000_BFFC as *const u32) };
        if hi1 == hi2 {
            return ((hi1 as u64) << 32) | (lo as u64);
        }
    }
}

#[cfg(not(target_arch = "riscv32"))]
fn mtime_us() -> u64 {
    0
}

#[cfg(target_arch = "riscv32")]
fn busy_delay_us(us: u64) {
    let start = mtime_us();
    while mtime_us().wrapping_sub(start) < us {
        core::hint::spin_loop();
    }
}

#[cfg(not(target_arch = "riscv32"))]
fn busy_delay_us(_us: u64) {}

/// Volatile Exchange Memory (`0x2801_0000`, 32 KiB) accessors with bounds checks.
mod em {
    use super::{EM_BASE, EM_SIZE};

    #[inline]
    pub fn read_u16(offset: usize) -> u16 {
        debug_assert!(offset + 2 <= EM_SIZE);
        unsafe { core::ptr::read_volatile((EM_BASE + offset) as *const u16) }
    }

    #[inline]
    pub fn write_u16(offset: usize, val: u16) {
        debug_assert!(offset + 2 <= EM_SIZE);
        unsafe { core::ptr::write_volatile((EM_BASE + offset) as *mut u16, val) }
    }

    pub fn zero(offset: usize, len: usize) {
        debug_assert!(offset.saturating_add(len) <= EM_SIZE);
        let mut i = 0;
        while i + 2 <= len {
            write_u16(offset + i, 0);
            i += 2;
        }
    }

    pub fn write_bytes(offset: usize, src: &[u8]) {
        debug_assert!(offset.saturating_add(src.len()) <= EM_SIZE);
        for (i, &b) in src.iter().enumerate() {
            unsafe { core::ptr::write_volatile((EM_BASE + offset + i) as *mut u8, b) };
        }
    }

    /// Bounds-checked read from hardware-supplied EM offsets; returns `false` if out of range.
    pub fn read_bytes(offset: usize, dst: &mut [u8]) -> bool {
        let Some(end) = offset.checked_add(dst.len()) else {
            return false;
        };
        if end > EM_SIZE {
            return false;
        }
        for (i, b) in dst.iter_mut().enumerate() {
            *b = unsafe { core::ptr::read_volatile((EM_BASE + offset + i) as *const u8) };
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priobw_encoding_matches_rw_dm() {
        assert_eq!(encode_priobw(4_000), 2_000);
        assert_eq!(encode_priobw(50_000), 0x8000 | 81);
    }

    #[test]
    fn parse_adv_rx_extracts_header_addr_payload_and_rssi() {
        // ADV_NONCONN_IND (2), TxAdd=1 (Random), len = 6 + 4 = 10
        let rxphadv = (10u16 << 8) | (1u16 << 6) | 0x02;
        let rxchass = 55u16; // raw RSSI = 55 -> 5 - 55 = -50 dBm
        let raw = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x02, 0x01, 0x06, 0xAA];
        let pkt = parse_adv_rx(rxphadv, rxchass, &raw).expect("valid adv packet");
        assert_eq!(pkt.pdu_type, AdvPduType::AdvNonConnInd);
        assert_eq!(pkt.addr_type, AddrType::Random);
        assert_eq!(pkt.addr, BdAddr([0x11, 0x22, 0x33, 0x44, 0x55, 0x66]));
        assert_eq!(pkt.payload(), &[0x02, 0x01, 0x06, 0xAA]);
        assert_eq!(pkt.rssi_dbm, -50);
    }

    #[test]
    fn parse_connect_ind_decodes_ll_data_and_time_wrap() {
        let mut raw = [0u8; 34];
        raw[0..6].copy_from_slice(&[0x1B, 0x76, 0x18, 0x41, 0x5F, 0x98]); // InitA
        raw[12..16].copy_from_slice(&0x5065_5DABu32.to_le_bytes()); // AA
        raw[16..19].copy_from_slice(&[0x11, 0x22, 0x33]); // CRCInit
        raw[19] = 2; // WinSize = 2.5 ms
        raw[20..22].copy_from_slice(&4u16.to_le_bytes()); // WinOffset
        raw[22..24].copy_from_slice(&24u16.to_le_bytes()); // Interval = 30 ms
        raw[24..26].copy_from_slice(&0u16.to_le_bytes()); // Latency
        raw[26..28].copy_from_slice(&200u16.to_le_bytes()); // Timeout = 2 s
        raw[28..33].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0x1F]); // 37 channels
        raw[33] = 0x20 | 7; // SCA=1, Hop=7
        let rxphadv = (34u16 << 8) | (1u16 << 5) | 0x05; // ConnectInd, ChSel=1, TxAdd=0
        let req = parse_connect_ind(rxphadv, &raw, 1000, 100).expect("valid CONNECT_IND");
        assert_eq!(req.access_addr, 0x5065_5DAB);
        assert_eq!(req.crc_init, 0x0033_2211);
        assert_eq!(req.interval, 24);
        assert_eq!(req.hop, 7);
        assert!(req.ch_sel_2);
        assert_eq!(add_ble_time(0x0FFF_FFFF, 600, 1, 50), (1, 25));
    }

    #[cfg(feature = "ble-hci")]
    #[test]
    fn ble_skd_and_nonce_match_core_spec_vol6_part_c() {
        // Bluetooth Core Spec Vol 6 Part C §1 sample data
        let skdm = [0x13, 0x02, 0xF1, 0xE0, 0xDF, 0xCE, 0xBD, 0xAC];
        let skds = [0x79, 0x68, 0x57, 0x46, 0x35, 0x24, 0x13, 0x02];
        assert_eq!(
            ble_skd_be(&skdm, &skds),
            [
                0x02, 0x13, 0x24, 0x35, 0x46, 0x57, 0x68, 0x79, 0xAC, 0xBD, 0xCE, 0xDF, 0xE0, 0xF1,
                0x02, 0x13,
            ]
        );
        let iv = [0x24, 0xAB, 0xDC, 0xBA, 0xBE, 0xBA, 0xFE, 0xCA];
        assert_eq!(
            ble_ccm_nonce(0, true, &iv),
            [
                0x00, 0x00, 0x00, 0x00, 0x80, 0x24, 0xAB, 0xDC, 0xBA, 0xBE, 0xBA, 0xFE, 0xCA,
            ]
        );
        assert_eq!(
            ble_ccm_nonce(1, false, &iv),
            [
                0x01, 0x00, 0x00, 0x00, 0x00, 0x24, 0xAB, 0xDC, 0xBA, 0xBE, 0xBA, 0xFE, 0xCA,
            ]
        );
    }
}
