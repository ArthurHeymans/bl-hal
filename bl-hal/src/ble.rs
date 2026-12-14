//! Pure-Rust Bluetooth Low Energy (BLE 5.x) baseband driver for BL616/BL618.
//!
//! Drives the on-chip RivieraWaves RW-DM (`0x2800_0000`), RW-BLE (`0x2800_0800`), and
//! Exchange Memory (`0x2801_0000`, `EM_32K`) directly, sharing the 2.4 GHz RF front-end
//! and coexistence arbiter with Wi-Fi and IEEE 802.15.4 via [`crate::rf::RadioLease`].

use core::marker::PhantomData;

use crate::Peri;
use crate::efuse::Package;
use crate::pac;
use crate::pac::glb::vals::ExchangeMemory;
use crate::peripherals::BLE;
use crate::rf::{self, CalSummary, RadioClient, RadioLease, RfError};

/// Base address of the 32 KiB BLE Exchange Memory window (`EM_32K`).
const EM_BASE: usize = 0x2801_0000;
/// Number of Exchange Table entries (`0x0000..0x0100`, 16 bytes each).
const ET_COUNT: usize = 16;
const ET_STRIDE: usize = 0x10;

/// Control Structure table (`0x0120`, 148 bytes = `0x94` each).
const EM_CS_BASE: usize = 0x0120;
const EM_CS_STRIDE: usize = 0x94;
const EM_CS_WORD_BASE: u16 = (EM_CS_BASE / 4) as u16; // 0x0048

/// Whitelist (`0x052C`, 9 entries × 12 bytes) and RAL (`0x0598`, 2 entries × 56 bytes).
const EM_WL_WORD_BASE: u16 = 0x014B; // 0x052C / 4
const EM_RAL_WORD_BASE: u16 = 0x0166; // 0x0598 / 4

/// RX descriptor ring (`0x0608`, 8 entries × 32 bytes = `0x20` each).
const EM_RXDESC_BASE: usize = 0x0608;
const EM_RXDESC_STRIDE: usize = 0x20;
const EM_RXDESC_COUNT: usize = 8;
const EM_RXDESC_WORD_BASE: u16 = (EM_RXDESC_BASE / 4) as u16; // 0x0182

/// TX descriptor table (`0x0708`, 16 bytes = `0x10` each).
const EM_TXDESC_BASE: usize = 0x0708;
const EM_TXDESC_WORD_BASE: u16 = (EM_TXDESC_BASE / 4) as u16; // 0x01C2

/// Advertising TX payload buffer (`0x0800`, 64 bytes) and RX payload buffers (`0x0900`, 8 × 256 B).
const EM_ADV_TXBUF_OFFSET: u16 = 0x0800;
const EM_RXBUF_BASE: u16 = 0x0900;
const EM_RXBUF_STRIDE: u16 = 0x0100;

/// Advertising Access Address (`0x8E89BED6`) and CRC-24 init (`0x555555`).
const ADV_ACCESS_ADDR_LO: u16 = 0xBED6;
const ADV_ACCESS_ADDR_HI: u16 = 0x8E89;
const ADV_CRC_INIT_LO: u16 = 0x5555;
const ADV_CRC_INIT_HI: u16 = 0x0055;

/// RW-BLE Control Structure formats (`CS + 0x00`, bits 4:0).
const CS_FMT_ADV: u16 = 0x04;
const CS_FMT_PASSIVE_SCAN: u16 = 0x08;

/// RX status error mask (`SYNC_ERR | RXTIME_ERR | LEN_ERR | CRC_ERR`).
const RXSTAT_ERR_MASK: u16 = 0x002D;

/// Maximum legacy advertising payload length (excluding the 6-byte AdvA).
pub const MAX_ADV_DATA_LEN: usize = 31;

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

/// BLE driver error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BleError {
    Rf(RfError),
    ResetTimeout,
    PayloadTooLong,
    EventTimeout,
}

impl From<RfError> for BleError {
    fn from(e: RfError) -> Self {
        Self::Rf(e)
    }
}

/// Pure-Rust BL616/BL618 BLE 5.x baseband controller.
pub struct Ble<'d> {
    _peri: PhantomData<Peri<'d, BLE>>,
    lease: RadioLease,
    bd_addr: BdAddr,
    tx_power_dbm: i8,
    et_idx: u8,
    rx_idx: u8,
}

impl<'d> Ble<'d> {
    /// Initialize the shared 2.4 GHz RF front-end, `EM_32K` exchange memory, RW-DM, and RW-BLE.
    pub fn new(_ble: Peri<'d, BLE>, pkg: Package, bd_addr: BdAddr) -> Result<Self, BleError> {
        let lease = rf::acquire(RadioClient::Ble, pkg)?;

        // Reserve 32 KiB exchange memory at the top of WRAM (mapped at 0x2801_0000).
        pac::GLB.sram_cfg3().modify(|w| w.set_em_sel(ExchangeMemory::EM_32K));
        // Enable BT/BLE2 AHB clock gate and pulse BTDM + BLE2 software resets.
        pac::GLB.cgen_cfg2().modify(|w| w.set_bt_ble2(true));
        pac::GLB.swrst_cfg0().modify(|w| {
            w.set_btdm(true);
            w.set_ble2(true);
        });
        busy_delay_us(10);
        pac::GLB.swrst_cfg0().modify(|w| {
            w.set_btdm(false);
            w.set_ble2(false);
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
        em::zero(0, 0x1200);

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
        pac::BLE.ble_wl_cntl().write_value(0x0009_0000 | (EM_WL_WORD_BASE as u32));
        pac::BLE.ble_wl_ptr().write_value(EM_WL_WORD_BASE as u32);
        pac::BLE.ble_wl_nbdev().write_value(0x10);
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
            _peri: PhantomData,
            lease,
            bd_addr,
            tx_power_dbm: 10,
            et_idx: 0,
            rx_idx: 0,
        })
    }

    /// Return the RF LO calibration summary from [`RadioLease`].
    pub fn cal_summary(&self) -> CalSummary {
        self.lease.cal_summary()
    }

    /// Return the configured local BLE device address.
    pub fn bd_addr(&self) -> BdAddr {
        self.bd_addr
    }

    /// Set TX output power in dBm (clamped to `0..=20` dBm).
    pub fn set_tx_power_dbm(&mut self, dbm: i8) {
        self.tx_power_dbm = dbm.clamp(0, 20);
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

    /// Transmit one legacy BLE advertising event across `channels` and wait for completion.
    pub fn advertise_once(
        &mut self,
        pdu_type: AdvPduType,
        addr_type: AddrType,
        adv_data: &[u8],
        channels: AdvChannels,
    ) -> Result<AdvStats, BleError> {
        if adv_data.len() > MAX_ADV_DATA_LEN {
            return Err(BleError::PayloadTooLong);
        }

        // Copy advertising payload into EM (hardware prepends the 6-byte AdvA from CS).
        em::write_bytes(EM_ADV_TXBUF_OFFSET as usize, adv_data);

        // Configure TXDESC[0] at 0x0708 (word ptr 0x01C2).
        let total_len = (6 + adv_data.len()) as u16;
        let txphadv = (total_len << 8) | ((addr_type as u16) << 6) | (pdu_type as u16);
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
        self.push_et(cs_idx, target_hs, 0, 4_000);

        let mut tx_irqs = 0u16;
        let mut rx_irqs = 0u16;
        let mut skipped = false;
        let start = mtime_us();
        while mtime_us().wrapping_sub(start) < 25_000 {
            if let Some(fifo) = self.poll_fifo_event() {
                if fifo.tx_int() {
                    tx_irqs = tx_irqs.saturating_add(1);
                }
                if fifo.rx_int() {
                    rx_irqs = rx_irqs.saturating_add(1);
                }
                if fifo.skip_act() {
                    skipped = true;
                    return Ok(AdvStats {
                        tx_irqs,
                        rx_irqs,
                        skipped,
                    });
                }
                if fifo.end_act() {
                    return Ok(AdvStats {
                        tx_irqs,
                        rx_irqs,
                        skipped,
                    });
                }
            }
            self.clear_ble_err_irqs();
            core::hint::spin_loop();
        }
        Err(BleError::EventTimeout)
    }

    /// Run a passive BLE scan window (`window_ms`, clamped to `1..=500` ms) on primary
    /// advertising channels and invoke `on_report` for each valid advertising packet received.
    pub fn scan_passive(
        &mut self,
        window_ms: u16,
        mut on_report: impl FnMut(&AdvPacket),
    ) -> Result<ScanStats, BleError> {
        let window_us = (window_ms.clamp(1, 500) as u32) * 1_000;
        let cs_idx: u16 = 1;
        let cs = EM_CS_BASE + (cs_idx as usize) * EM_CS_STRIDE;
        em::zero(cs, EM_CS_STRIDE);

        em::write_u16(cs, CS_FMT_PASSIVE_SCAN);
        em::write_u16(cs + 0x02, (cs_idx << 8) | 0x0020);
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
        // RXWINSZ: clamp to 0x3FFF us or use half-slot mode (bit 15) for longer windows.
        let rxwinsz = if window_us <= 0x3FFF {
            window_us as u16
        } else {
            0x8000 | ((window_us / 625).min(0x3FFF) as u16)
        };
        em::write_u16(cs + 0x1E, rxwinsz);
        em::write_u16(cs + 0x30, ((window_us / 625).clamp(1, 0xFFFF)) as u16);

        let (hs, _) = self.sample_clock();
        let target_hs = hs.wrapping_add(3) & 0x0FFF_FFFF;
        self.push_et(cs_idx, target_hs, 0, window_us);

        let mut packets_ok = 0u32;
        let mut packets_err = 0u32;
        let mut skipped = false;
        let timeout_us = u64::from(window_us) + 50_000;
        let start = mtime_us();

        while mtime_us().wrapping_sub(start) < timeout_us {
            self.drain_rx_ring(&mut packets_ok, &mut packets_err, &mut on_report);
            if let Some(fifo) = self.poll_fifo_event() {
                if fifo.rx_int() {
                    self.drain_rx_ring(&mut packets_ok, &mut packets_err, &mut on_report);
                }
                if fifo.skip_act() {
                    skipped = true;
                    break;
                }
                if fifo.end_act() {
                    self.drain_rx_ring(&mut packets_ok, &mut packets_err, &mut on_report);
                    break;
                }
            }
            self.clear_ble_err_irqs();
            core::hint::spin_loop();
        }

        Ok(ScanStats {
            packets_ok,
            packets_err,
            skipped,
        })
    }

    fn push_et(&mut self, cs_idx: u16, target_hs: u32, hus: u16, duration_us: u32) {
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

        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        pac::BLE.dm_act_sch_cntl().write(|w| {
            w.set_entry_idx(et_idx);
            w.set_start_act(true);
        });
        self.et_idx = (et_idx + 1) & 0x0F;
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
            let rxstat = em::read_u16(desc + 0x02);
            let rxphadv = em::read_u16(desc + 0x04);
            let rxchass = em::read_u16(desc + 0x06);
            let rxdataptr = em::read_u16(desc + 0x14);

            if rxstat & RXSTAT_ERR_MASK == 0 {
                let mut raw = [0u8; 6 + MAX_ADV_DATA_LEN];
                let total_len = ((rxphadv >> 8) as usize).min(raw.len());
                em::read_bytes(rxdataptr as usize, &mut raw[..total_len]);
                if let Some(pkt) = parse_adv_rx(rxphadv, rxchass, &raw[..total_len]) {
                    *packets_ok += 1;
                    on_report(&pkt);
                } else {
                    *packets_err += 1;
                }
            } else {
                *packets_err += 1;
            }

            // Clear RXDONE (bit 15) to return descriptor to hardware.
            em::write_u16(desc, rxcntl & 0x7FFF);
            self.rx_idx = ((self.rx_idx as usize + 1) % EM_RXDESC_COUNT) as u8;
        }
    }
}

impl Drop for Ble<'_> {
    fn drop(&mut self) {
        pac::BLE.ble_cntl().modify(|w| w.set_rwble_en(false));
        pac::BLE.dm_int_cntl1().write_value(0);
        pac::BLE.ble_int_cntl0().write_value(0);
    }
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

#[cfg(target_arch = "riscv32")]
fn mtime_us() -> u64 {
    let lo = unsafe { core::ptr::read_volatile(0xE000_BFF8 as *const u32) };
    let hi = unsafe { core::ptr::read_volatile(0xE000_BFFC as *const u32) };
    ((hi as u64) << 32) | (lo as u64)
}

#[cfg(not(target_arch = "riscv32"))]
fn mtime_us() -> u64 {
    0
}

fn busy_delay_us(us: u64) {
    let start = mtime_us();
    while mtime_us().wrapping_sub(start) < us {
        core::hint::spin_loop();
    }
}

/// Volatile Exchange Memory (`0x2801_0000`) accessors.
mod em {
    use super::EM_BASE;

    #[inline]
    pub fn read_u16(offset: usize) -> u16 {
        unsafe { core::ptr::read_volatile((EM_BASE + offset) as *const u16) }
    }

    #[inline]
    pub fn write_u16(offset: usize, val: u16) {
        unsafe { core::ptr::write_volatile((EM_BASE + offset) as *mut u16, val) }
    }

    pub fn zero(offset: usize, len: usize) {
        let mut i = 0;
        while i + 2 <= len {
            write_u16(offset + i, 0);
            i += 2;
        }
    }

    pub fn write_bytes(offset: usize, src: &[u8]) {
        for (i, &b) in src.iter().enumerate() {
            unsafe { core::ptr::write_volatile((EM_BASE + offset + i) as *mut u8, b) };
        }
    }

    pub fn read_bytes(offset: usize, dst: &mut [u8]) {
        for (i, b) in dst.iter_mut().enumerate() {
            *b = unsafe { core::ptr::read_volatile((EM_BASE + offset + i) as *const u8) };
        }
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
}
