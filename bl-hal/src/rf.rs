//! Shared BL616/BL618 2.4 GHz RF front-end, LO calibration, TX power tables, and coex arbiter.
//!
//! Both [`crate::wifi::Wifi`] and [`crate::m154::Radio`] share the 2.4 GHz RF front-end, Wi-Fi
//! PLL, GLB modem reset bits (`0x2000_0540`), and coexistence arbiter (`0x2492_0000`). This
//! module coordinates ownership via [`RadioLease`] so neither driver clobbers the other's
//! resets or power tables.

use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use crate::efuse::Package;

const CLIENT_WIFI: u8 = 1 << 0;
const CLIENT_M154: u8 = 1 << 1;
const CLIENT_BLE: u8 = 1 << 2;

static ACTIVE_CLIENTS: AtomicU8 = AtomicU8::new(0);
static RF_INITIALIZED: AtomicBool = AtomicBool::new(false);
static RF_INITIALIZING: AtomicBool = AtomicBool::new(false);
static LAST_CAL_LO: AtomicU8 = AtomicU8::new(0);
static LAST_CAL_HI: AtomicU8 = AtomicU8::new(0);
static LAST_IDAC_LO: AtomicU8 = AtomicU8::new(0);
static LAST_IDAC_HI: AtomicU8 = AtomicU8::new(0);

/// Summary of the 2.4 GHz RF LO frequency and amplitude calibration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CalSummary {
    pub vco_freq_lo: u8,
    pub vco_freq_hi: u8,
    pub vco_idac_lo: u8,
    pub vco_idac_hi: u8,
}

/// RF front-end initialization error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RfError {
    /// VCO calibration counter did not assert done within the bounded poll window.
    CalibrationTimeout,
}

/// Which 2.4 GHz radio subsystem is acquiring the shared RF front-end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RadioClient {
    Wifi,
    M154,
    Ble,
}

/// RAII lease representing an active user of the shared 2.4 GHz RF front-end and coex arbiter.
pub struct RadioLease {
    client_bit: u8,
    cal: CalSummary,
}

impl RadioLease {
    /// LO calibration summary from the most recent RF bring-up.
    pub fn cal_summary(&self) -> CalSummary {
        self.cal
    }
}

impl Drop for RadioLease {
    fn drop(&mut self) {
        critical_section::with(|_| {
            let remaining =
                ACTIVE_CLIENTS.fetch_and(!self.client_bit, Ordering::AcqRel) & !self.client_bit;
            if remaining != 0 {
                apply_coex_policy(remaining);
            }
        });
    }
}

/// Acquire a lease on the shared 2.4 GHz RF front-end for `client`.
pub(crate) fn acquire(client: RadioClient, pkg: Package) -> Result<RadioLease, RfError> {
    let bit = match client {
        RadioClient::Wifi => CLIENT_WIFI,
        RadioClient::M154 => CLIENT_M154,
        RadioClient::Ble => CLIENT_BLE,
    };

    // Serialize one-time RF initialization across callers so concurrent acquires never race on
    // calibration registers or observe a half-initialized front-end.
    loop {
        let state = critical_section::with(|_| {
            if RF_INITIALIZED.load(Ordering::Acquire) {
                ACTIVE_CLIENTS.fetch_or(bit, Ordering::AcqRel);
                0u8 // already initialized
            } else if !RF_INITIALIZING.swap(true, Ordering::AcqRel) {
                1u8 // we own initialization
            } else {
                2u8 // another caller is initializing; retry
            }
        });
        match state {
            0 => break,
            1 => {
                let res = init_40mhz(pkg);
                match res {
                    Ok(c) => {
                        LAST_CAL_LO.store(c.vco_freq_lo, Ordering::Relaxed);
                        LAST_CAL_HI.store(c.vco_freq_hi, Ordering::Relaxed);
                        LAST_IDAC_LO.store(c.vco_idac_lo, Ordering::Relaxed);
                        LAST_IDAC_HI.store(c.vco_idac_hi, Ordering::Relaxed);
                        critical_section::with(|_| {
                            RF_INITIALIZED.store(true, Ordering::Release);
                            RF_INITIALIZING.store(false, Ordering::Release);
                            ACTIVE_CLIENTS.fetch_or(bit, Ordering::AcqRel);
                        });
                        break;
                    }
                    Err(e) => {
                        RF_INITIALIZING.store(false, Ordering::Release);
                        return Err(e);
                    }
                }
            }
            _ => core::hint::spin_loop(),
        }
    }

    let cal = CalSummary {
        vco_freq_lo: LAST_CAL_LO.load(Ordering::Relaxed),
        vco_freq_hi: LAST_CAL_HI.load(Ordering::Relaxed),
        vco_idac_lo: LAST_IDAC_LO.load(Ordering::Relaxed),
        vco_idac_hi: LAST_IDAC_HI.load(Ordering::Relaxed),
    };

    critical_section::with(|_| {
        // Re-read current active mask under the lock so concurrent acquire/drop never leaves a
        // stale coexistence policy applied.
        let current = ACTIVE_CLIENTS.load(Ordering::Acquire);
        apply_coex_policy(current);
    });

    Ok(RadioLease {
        client_bit: bit,
        cal,
    })
}

fn apply_coex_policy(clients: u8) {
    match clients {
        CLIENT_WIFI => {
            mmio_rmw(0x2000_0540, !0x0000_0300, 0x0000_0C00);
            mmio_write(0x2492_0028, 0x0000_000A);
            mmio_write(0x2492_0004, 0x5010_001F);
        }
        c if c & CLIENT_WIFI == 0 => {
            mmio_rmw(0x2000_0540, !0x0000_0F00, 0);
            mmio_write(0x2492_0028, 0x0000_0002);
            mmio_write(0x2492_0004, 0x5000_0013);
        }
        _ => {
            // Concurrent Wi-Fi + BLE/M154 PTA arbitration (`hal_machw_coex_pta_switch(2)`):
            // release BT/BLE/M154 resets, enable PTA grant for both radios (`0x5000_0013` / `0x02`),
            // and lower NXMAC default PTI weight (`0x0024_6637`) if Wi-Fi is already clocked/unreset.
            mmio_rmw(0x2000_0540, !0x0000_0F00, 0);
            mmio_write(0x2492_0028, 0x0000_0002);
            mmio_write(0x2492_0004, 0x5000_0013);
            if (mmio_read(0x2000_0588) & 0x10) != 0 && (mmio_read(0x2000_0540) & 0x10) == 0 {
                mmio_write(0x24B0_0400, 0x0000_0048);
                mmio_write(0x24B0_0404, 0x0024_6637);
                mmio_write(0x24B0_0400, 0x0000_0049);
            }
        }
    }
}

/// Return whether Wi-Fi currently holds a [`RadioLease`].
pub(crate) fn wifi_active() -> bool {
    ACTIVE_CLIENTS.load(Ordering::Acquire) & CLIENT_WIFI != 0
}

/// Return whether IEEE 802.15.4 (`M154`) currently holds a [`RadioLease`].
pub(crate) fn m154_active() -> bool {
    ACTIVE_CLIENTS.load(Ordering::Acquire) & CLIENT_M154 != 0
}

/// Return whether BLE currently holds a [`RadioLease`].
pub(crate) fn ble_active() -> bool {
    ACTIVE_CLIENTS.load(Ordering::Acquire) & CLIENT_BLE != 0
}

/// Apply the BZ/PHY modem register tuning required by the RW-BLE baseband (`rf_reset`).
pub(crate) fn apply_ble_modem_tuning() {
    critical_section::with(|_| {
        // Ensure RF_BASE + 0x02C bit 5 (pulsed by Wi-Fi modem_init_core) is cleared so the
        // BZ/BLE RF path is not held off when Wi-Fi initializes after BLE.
        mmio_rmw(0x2000_102C, 0xFFFF_FFDF, 0x0000_0000);
        mmio_rmw(0x2000_1220, 0xF3FF_FFFF, 0x0000_0000);
        mmio_write(0x2000_2C84, 0x1208_102B);
        mmio_rmw(0x2000_288C, 0xFF80_3FFF, 0x0001_4000);
        mmio_write(0x2000_2808, 0x0842_001A);
        mmio_write(0x2000_28A8, 0x0000_0000);
    });
}

/// Restore shared BZ/PHY modem registers back to `init_40mhz` defaults when BLE is dropped.
pub(crate) fn restore_bz_modem_defaults() {
    critical_section::with(|_| {
        // Clear bit 28 (set by `0x1208_102B`) and restore `0x0208_102B` default.
        mmio_rmw(0x2000_2C84, 0xE000_0000, 0x0208_102B);
        mmio_rmw(0x2000_2808, 0xF77F_FFFF, 0x0000_0000);
        mmio_write(0x2000_28A8, 200);
    });
}

struct WifiPwrSlot {
    pwr_dbm: i8,
    boost: u32,
    tbb: u32,
    tmx: u32,
    r0: u32,
    pa: u32,
    bias: u32,
    dig: i8,
}

/// 13-slot Wi-Fi TX power table (`rf_pri_pwr_table_w2reg` from `rf_pri.o`:
/// `tx_pwr_table[tx_pwr_table_idx[0..13]]`, 24 dBm down to -12 dBm in 3 dB steps).
const WIFI_PWR_SLOTS: [WifiPwrSlot; 13] = [
    WifiPwrSlot {
        pwr_dbm: 24,
        boost: 1,
        tbb: 7,
        tmx: 23,
        r0: 0,
        pa: 7,
        bias: 0,
        dig: -1,
    },
    WifiPwrSlot {
        pwr_dbm: 21,
        boost: 1,
        tbb: 7,
        tmx: 25,
        r0: 0,
        pa: 7,
        bias: 0,
        dig: 0,
    },
    WifiPwrSlot {
        pwr_dbm: 18,
        boost: 1,
        tbb: 7,
        tmx: 17,
        r0: 0,
        pa: 7,
        bias: 0,
        dig: 0,
    },
    WifiPwrSlot {
        pwr_dbm: 15,
        boost: 1,
        tbb: 7,
        tmx: 12,
        r0: 0,
        pa: 7,
        bias: 0,
        dig: -1,
    },
    WifiPwrSlot {
        pwr_dbm: 12,
        boost: 1,
        tbb: 7,
        tmx: 8,
        r0: 0,
        pa: 7,
        bias: 0,
        dig: -1,
    },
    WifiPwrSlot {
        pwr_dbm: 9,
        boost: 1,
        tbb: 5,
        tmx: 8,
        r0: 0,
        pa: 7,
        bias: 0,
        dig: -2,
    },
    WifiPwrSlot {
        pwr_dbm: 6,
        boost: 1,
        tbb: 4,
        tmx: 6,
        r0: 0,
        pa: 7,
        bias: 0,
        dig: 0,
    },
    WifiPwrSlot {
        pwr_dbm: 3,
        boost: 1,
        tbb: 7,
        tmx: 12,
        r0: 3,
        pa: 7,
        bias: 1,
        dig: 1,
    },
    WifiPwrSlot {
        pwr_dbm: 0,
        boost: 1,
        tbb: 7,
        tmx: 9,
        r0: 3,
        pa: 7,
        bias: 1,
        dig: -2,
    },
    WifiPwrSlot {
        pwr_dbm: -3,
        boost: 1,
        tbb: 6,
        tmx: 7,
        r0: 3,
        pa: 7,
        bias: 1,
        dig: -1,
    },
    WifiPwrSlot {
        pwr_dbm: -6,
        boost: 1,
        tbb: 4,
        tmx: 7,
        r0: 3,
        pa: 7,
        bias: 1,
        dig: -1,
    },
    WifiPwrSlot {
        pwr_dbm: -9,
        boost: 1,
        tbb: 3,
        tmx: 6,
        r0: 3,
        pa: 7,
        bias: 1,
        dig: -1,
    },
    WifiPwrSlot {
        pwr_dbm: -12,
        boost: 1,
        tbb: 1,
        tmx: 9,
        r0: 3,
        pa: 7,
        bias: 1,
        dig: -1,
    },
];

fn write_wifi_pwr_table() {
    let p0 = ((WIFI_PWR_SLOTS[0].pwr_dbm as u32) & 0x3F)
        | (((WIFI_PWR_SLOTS[1].pwr_dbm as u32) & 0x3F) << 6)
        | (((WIFI_PWR_SLOTS[2].pwr_dbm as u32) & 0x3F) << 12)
        | (((WIFI_PWR_SLOTS[3].pwr_dbm as u32) & 0x3F) << 18);
    mmio_rmw(RF_BASE + 0x700, 0xFF00_0000, p0);

    let p1 = ((WIFI_PWR_SLOTS[4].pwr_dbm as u32) & 0x3F)
        | (((WIFI_PWR_SLOTS[5].pwr_dbm as u32) & 0x3F) << 6)
        | (((WIFI_PWR_SLOTS[6].pwr_dbm as u32) & 0x3F) << 12)
        | (((WIFI_PWR_SLOTS[7].pwr_dbm as u32) & 0x3F) << 18);
    mmio_rmw(RF_BASE + 0x704, 0xFF00_0000, p1);

    let p2 = ((WIFI_PWR_SLOTS[8].pwr_dbm as u32) & 0x3F)
        | (((WIFI_PWR_SLOTS[9].pwr_dbm as u32) & 0x3F) << 6)
        | (((WIFI_PWR_SLOTS[10].pwr_dbm as u32) & 0x3F) << 12)
        | (((WIFI_PWR_SLOTS[11].pwr_dbm as u32) & 0x3F) << 18)
        | (((WIFI_PWR_SLOTS[12].pwr_dbm as u32) & 0x3F) << 24);
    mmio_rmw(RF_BASE + 0x708, 0xC000_0000, p2);

    for (slot, s) in WIFI_PWR_SLOTS.iter().enumerate() {
        let base = RF_BASE + 0x70C + slot * 8;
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

const RF_BASE: usize = 0x2000_1000;
const AON_MISC: usize = 0x2000_F808;

// 40 MHz XTAL LO frequency calibration parameters (from rf_pri.o index 4).
const FCAL_DIV_40M: u32 = 0x855;
const FCAL_CNT_LO: u16 = 42656;
const FCAL_CNT_HI: u16 = 42720;
const FCAL_CNT_MAX: u16 = 44256;

const CHANNEL_CNT_40M: [u16; 21] = [
    42731, 42802, 42873, 42944, 43016, 43087, 43158, 43229, 43300, 43371, 43442, 43513, 43584,
    43655, 43727, 43798, 43869, 43940, 44011, 44082, 44153,
];

const CHANNEL_DIV_40M: [u32; 21] = [
    0x1408_8889,
    0x1411_1111,
    0x1419_999A,
    0x1422_2222,
    0x142A_AAAB,
    0x1433_3333,
    0x143B_BBBC,
    0x1444_4444,
    0x144C_CCCD,
    0x1455_5555,
    0x145D_DDDE,
    0x1466_6666,
    0x146E_EEEF,
    0x1477_7777,
    0x1480_0000,
    0x1488_8889,
    0x1491_1111,
    0x1499_999A,
    0x14A2_2222,
    0x14AA_AAAB,
    0x14B3_3333,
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
    0x004, 0x02C, 0x01C, 0x030, 0x0B8, 0x0C0, 0x0C4, 0x088, 0x090, 0x600, 0x60C, 0x618, 0x61C,
    0x048, 0x20C, 0x214, 0x218, 0x23C, 0x240, 0x244, 0x0F0, 0x064, 0x058, 0x220, 0x074, 0x0A4,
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
    BzPwrSlot {
        r0: 0,
        boost: 1,
        pa: 7,
        tmx: 15,
        tbb: 5,
        bias: 0,
        dig: 2,
        pwr_dbm: 20,
    },
    BzPwrSlot {
        r0: 0,
        boost: 1,
        pa: 7,
        tmx: 9,
        tbb: 5,
        bias: 0,
        dig: -2,
        pwr_dbm: 15,
    },
    BzPwrSlot {
        r0: 0,
        boost: 1,
        pa: 5,
        tmx: 7,
        tbb: 5,
        bias: 0,
        dig: -4,
        pwr_dbm: 10,
    },
    BzPwrSlot {
        r0: 0,
        boost: 1,
        pa: 7,
        tmx: 10,
        tbb: 5,
        bias: 1,
        dig: 0,
        pwr_dbm: 5,
    },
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

fn measure_vco_cnt(cw: u8) -> Result<u16, RfError> {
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
        Err(RfError::CalibrationTimeout)
    }
}

fn lo_fcal() -> Result<[u8; 21], RfError> {
    mmio_rmw(RF_BASE + 0x014, !0x30, 0x10);
    let saved = save_cal_state();

    let res = (|| -> Result<[u8; 21], RfError> {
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

fn init_40mhz(pkg: Package) -> Result<CalSummary, RfError> {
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
    write_wifi_pwr_table();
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
