//! Pure-Rust 2.4 GHz IEEE 802.11 Wi-Fi driver (RivieraWaves NXMAC + Wi-Fi PHY) for BL616/BL618.
//!
//! Phase 1 implements RF/PHY bring-up, AGC microcode loading, NXMAC hardware circular RX ring
//! initialization, channel tuning (`1..=13`, 20 MHz), and passive 802.11 Beacon / Probe Response
//! scanning with zero C blobs.

use core::sync::atomic::{Ordering, compiler_fence};

use crate::Peri;
use crate::m154::rf;
use crate::pac;
use crate::peripherals::WIFI;
use crate::wifi_agcmem::AGCMEM;

/// Wi-Fi driver error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Channel must be in `1..=13`.
    InvalidChannel,
    /// On-chip RF VCO calibration failed.
    CalibrationFailed,
    /// NXMAC failed to transition state within timeout.
    MacTimeout,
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
    /// 2.4 GHz channel (`1..=13`).
    pub channel: u8,
    /// Measured signal strength in dBm (`rx_vec_1.rssi1`).
    pub rssi_dbm: i8,
}

impl ApInfo {
    /// Empty placeholder entry.
    pub const EMPTY: Self = Self {
        bssid: [0; 6],
        ssid: [0; 32],
        ssid_len: 0,
        channel: 0,
        rssi_dbm: -127,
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

const RX_BUF1_LEN: usize = 16 * 1024;
const RX_BUF2_LEN: usize = 1024;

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

/// Pure-Rust BL616/BL618 2.4 GHz Wi-Fi driver (Phase 1: passive 802.11 monitor / beacon scan).
pub struct Wifi<'d> {
    _peri: Peri<'d, WIFI>,
    rx1_start: u32,
    rx1_end: u32,
    rx1_rd: u32,
    channel: u8,
}

impl<'d> Wifi<'d> {
    /// Power on the 2.4 GHz RF front-end, run VCO calibration, load Wi-Fi PHY + AGC microcode,
    /// and initialize the NXMAC controller in passive monitor mode on channel 1.
    pub fn new(peri: Peri<'d, WIFI>) -> Result<Self, Error> {
        // 1. Ungate Wi-Fi AHB clock (GLB_CGEN_CFG2 bit 4) and release Wi-Fi reset (GLB_SWRST_CFG0 bit 4).
        rf::mmio_rmw(0x2000_0588, !0x10, 0x10);
        rf::mmio_rmw(0x2000_0540, !0x10, 0x10);
        rf::delay_us(5);
        rf::mmio_rmw(0x2000_0540, !0x10, 0x00);
        rf::delay_us(5);

        // 2. Shared 40 MHz RF front-end + VCO calibration.
        rf::init_40mhz(crate::efuse::read_package()).map_err(|_| Error::CalibrationFailed)?;

        // Configure coex arbiter for Wi-Fi (matching bl616_coex_combo_recipe_apply + hal_machw_coex_default_init).
        rf::mmio_write(0x2492_0028, 0x0000_000A);
        rf::mmio_write(0x2492_0004, 0x5010_001F);

        // Complete rf_pri_init + modem_init_core tail (RF FSM, Wi-Fi DFE, RF-to-PHY bridge, RC2 timing).
        rf::mmio_rmw(0x2000_1220, 0xF3FF_E61C, 0x0800_0000);
        rf::mmio_rmw(0x2000_102C, 0xFFFF_FFFF, 0x0000_0006);
        rf::mmio_rmw(0x2000_102C, 0xFFFF_FFFF, 0x0000_4021);
        rf::mmio_rmw(0x2000_163C, 0xFFFF_FFFF, 0x0000_8080);
        rf::mmio_rmw(0x2000_1220, 0xFFFF_F9FF, 0x0000_0000);
        for &(addr, pres, set) in MODEM_INIT_CORE_TAIL {
            rf::mmio_rmw(addr, pres, set);
        }

        // 3. RivieraWaves NXMAC init + hardware circular RX ring buffers (in uncached WRAM
        //    at 0x2301_0000, which is directly accessible by the Wi-Fi MAC DMA master).
        let rx1_start: u32 = 0x2301_0000;
        let rx1_end: u32 = rx1_start + RX_BUF1_LEN as u32;
        let rx2_start: u32 = 0x2301_4000;
        let rx2_end: u32 = rx2_start + RX_BUF2_LEN as u32;
        unsafe {
            core::ptr::write_bytes(core::ptr::with_exposed_provenance_mut::<u8>(rx1_start as usize), 0, RX_BUF1_LEN);
            core::ptr::write_bytes(core::ptr::with_exposed_provenance_mut::<u8>(rx2_start as usize), 0, RX_BUF2_LEN);
        }

        machw_init_monitor(rx1_start, rx1_end, rx2_start, rx2_end)?;

        // 4. Wi-Fi PHY + AGC microcode init (after NXMAC reset, matching macsw startup order).
        phy_init();

        let mut wifi = Self {
            _peri: peri,
            rx1_start,
            rx1_end,
            rx1_rd: rx1_start,
            channel: 1,
        };
        wifi.set_channel(1)?;
        Ok(wifi)
    }

    /// Tune the Wi-Fi PHY and RF LO to a 2.4 GHz 20 MHz channel (`1..=13`).
    pub fn set_channel(&mut self, ch: u8) -> Result<(), Error> {
        if !(1..=13).contains(&ch) {
            return Err(Error::InvalidChannel);
        }
        let freq_mhz = 2412u16 + 5 * u16::from(ch - 1);
        machw_set_state(0)?; // IDLE before retune
        phy_hw_set_channel_20m(freq_mhz);
        machw_set_state(3)?; // ACTIVE
        self.channel = ch;
        Ok(())
    }

    /// Current 2.4 GHz channel (`1..=13`).
    pub fn channel(&self) -> u8 {
        self.channel
    }

    /// Passively listen on `channel` (`1..=13`) for `duration_ms` and collect unique AP beacons /
    /// probe responses into `out`.
    pub fn scan_channel(
        &mut self,
        channel: u8,
        duration_ms: u32,
        out: &mut [ApInfo],
    ) -> Result<ScanStats, Error> {
        self.set_channel(channel)?;

        let mut stats = ScanStats::default();
        let start_us = mtime_now_us();
        let dur_us = u64::from(duration_ms).saturating_mul(1000);

        while mtime_now_us().wrapping_sub(start_us) < dur_us {
            let wr = pac::WIFI.rx_buf1_wr().read();
            if self.rx1_rd == wr {
                core::hint::spin_loop();
                continue;
            }

            fence_after_dma();

            // Hardware skips the tail if fewer than 156 bytes (sizeof(rxdesc)) remain before end.
            let mut rd_addr = self.rx1_rd & 0x7FFF_FFFF;
            let mut wrap_bit = self.rx1_rd & 0x8000_0000;
            if self.rx1_end.saturating_sub(rd_addr) <= 0x9B {
                if self.rx1_start < rd_addr {
                    wrap_bit ^= 0x8000_0000;
                }
                rd_addr = self.rx1_start;
                self.rx1_rd = wrap_bit | rd_addr;
            }

            let desc = rd_addr as usize;
            let pattern = unsafe { core::ptr::with_exposed_provenance::<u32>(desc + 0x14).read_volatile() };
            if pattern == 0xBAAD_F00D {
                stats.rx_frames = stats.rx_frames.saturating_add(1);

                let first_pbd = unsafe {
                    core::ptr::with_exposed_provenance::<u32>(desc + 0x1C).read_volatile()
                } as usize;
                let data_start = if first_pbd >= self.rx1_start as usize
                    && first_pbd + 16 <= self.rx1_end as usize
                {
                    unsafe {
                        core::ptr::with_exposed_provenance::<u32>(first_pbd + 8).read_volatile()
                            as usize
                    }
                } else {
                    0
                };
                let frmlen = unsafe {
                    core::ptr::with_exposed_provenance::<u16>(desc + 0x30).read_volatile()
                } as usize;
                let rssi1 = unsafe {
                    core::ptr::with_exposed_provenance::<i8>(desc + 0x41).read_volatile()
                };

                if (36..=1600).contains(&frmlen)
                    && data_start >= self.rx1_start as usize
                    && data_start < self.rx1_end as usize
                {
                    let mut frame = [0u8; 256];
                    let copy_len = frmlen.min(frame.len());
                    let ring_start = self.rx1_start as usize;
                    let ring_len = RX_BUF1_LEN;
                    let mut pos = data_start - ring_start;
                    for slot in &mut frame[..copy_len] {
                        *slot = unsafe {
                            core::ptr::with_exposed_provenance::<u8>(ring_start + pos)
                                .read_volatile()
                        };
                        pos += 1;
                        if pos >= ring_len {
                            pos = 0;
                        }
                    }

                    if let Some(ap) = parse_beacon_or_probe_resp(&frame[..copy_len], channel, rssi1)
                        && !out[..stats.aps_found].iter().any(|e| e.bssid == ap.bssid)
                        && stats.aps_found < out.len()
                    {
                        out[stats.aps_found] = ap;
                        stats.aps_found += 1;
                    }
                }
            }

            // Advance software read pointer to hardware-provided `new_read` (offset 0x94), or catch up to `wr`.
            let new_rd = unsafe { core::ptr::with_exposed_provenance::<u32>(desc + 0x94).read_volatile() };
            let next_rd_addr = new_rd & 0x7FFF_FFFF;
            if next_rd_addr >= self.rx1_start && next_rd_addr < self.rx1_end && new_rd != self.rx1_rd
            {
                self.rx1_rd = new_rd;
            } else {
                self.rx1_rd = wr;
            }
            pac::WIFI.rx_buf1_rd().write_value(self.rx1_rd);
        }

        Ok(stats)
    }
}

impl Drop for Wifi<'_> {
    fn drop(&mut self) {
        let _ = machw_set_state(0);
        pac::WIFI.gen_int_enable().write_value(0);
        pac::WIFI.txrx_int_enable().write_value(0);
    }
}

fn parse_beacon_or_probe_resp(frame: &[u8], channel: u8, rssi_dbm: i8) -> Option<ApInfo> {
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
    let mut idx = 36usize;
    while idx + 2 <= frame.len() {
        let id = frame[idx];
        let len = frame[idx + 1] as usize;
        if idx + 2 + len > frame.len() {
            break;
        }
        if id == 0 {
            let take = len.min(32);
            ssid[..take].copy_from_slice(&frame[idx + 2..idx + 2 + take]);
            ssid_len = take as u8;
            break;
        }
        idx += 2 + len;
    }

    Some(ApInfo {
        bssid,
        ssid,
        ssid_len,
        channel,
        rssi_dbm,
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
    (0x2000_0540, 0xFFFF_F0FF, 0x0000_0C00),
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
    // MDMCONF (0x24C0_0800): NTX-1 = 0 (bits 11:8), NRX = 1 (bits 7:4), BW = 20 MHz (bits 3:0)
    (0x24C0_0800, 0xFFFF_F00F, 0x0000_0010),
    // RXMODE / TXMODE (0x24C0_0820 / 0x24C0_0824) computed from HDMCONFIG = 0x5da24111:
    // enables DSSS/CCK (bit 8), HT (bit 1), OFDM/VHT/HE, LDPC/STBC.
    (0x24C0_0820, 0x0000_0000, 0x1031_0307),
    (0x24C0_0824, 0x0000_0000, 0x0100_0107),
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
    (0x24C0_B340, 0x0000_0000, 0x0204_0507),
    (0x24C0_B344, 0x0000_0000, 0x0000_0001),
    (0x24C0_B348, 0x0000_0000, 0x0000_0000),
    (0x24C0_B378, 0x80FF_FFFF, 0x0800_0000),
    (0x24C0_B374, 0xFCFF_FFFF, 0x0000_0000),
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
    (0x24B0_00F0, 0xFFFF_FFFC, 0x0000_0003),
    (0x24B0_0104, 0xFFFF_FC00, 0x0000_003C),
    (0x24B0_004C, 0xFFFF_F7FF, 0x0000_0000),
    (0x24B0_00D8, 0x0000_0000, 0x0002_0B08),
    (0x24B0_004C, 0xFBFF_F83F, 0x0400_07C0),
    (0x24B0_004C, 0xFBFF_FFFF, 0x0000_0000),
    (0x24B0_0360, 0x0000_0000, 0x0000_0002),
    (0x24B0_0054, 0xFFFE_FFFF, 0x0001_0000),
    (0x24B0_0060, 0x0000_0000, 0x7FFF_FFDE),
    (0x24B0_0064, 0x0000_0000, 0xFF90_0064),
    (0x24B0_0150, 0x0000_0000, 0x0000_1000), // MAX_RX_LENGTH = 4096 bytes (g_macsw_config_MACSW_MAX_AMSDU_RX)
    (0x24B0_0224, 0x0000_0000, 0x0000_0000),
    (0x24B0_00A0, 0x0000_0000, 0xFFFF_00FF),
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

fn machw_init_monitor(rx1_start: u32, rx1_end: u32, rx2_start: u32, rx2_end: u32) -> Result<(), Error> {
    let w = pac::WIFI;

    // Platform DMA/MAC software reset
    w.dma_sw_rst().write_value(1);
    rf::delay_us(10);

    for &(addr, pres, set) in HAL_MACHW_INIT_REGS {
        rf::mmio_rmw(addr, pres, set);
    }

    // Program hardware circular RX ring buffers 1 & 2 (matching rxl_hwdesc_init + rxl_hwdesc_monitor).
    rf::mmio_write(0x24B0_8080, 0x80F1_07C0);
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

    // Passive monitor mode: disable ACK/CTS/BAR auto-responses (matching hal_machw_enter_monitor_mode)
    // and accept all valid frames.
    w.mac_cntrl_1().modify(|v| *v = (*v & 0xFFFE_3FFF) | 0x0000_E000);
    w.rx_cntrl().write_value(0x7FFF_FFDE);
    w.gen_int_enable().write_value(0);
    w.txrx_int_enable().write_value(0);
    w.gen_int_ack().write_value(0xFFFF_FFFF);
    w.txrx_int_ack().write_value(0xFFFF_FFFF);

    Ok(())
}
