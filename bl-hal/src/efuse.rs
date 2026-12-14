//! Strictly read-only eFuse shadow reader for BL616/BL618.
//!
//! Only autoloaded read-only shadow registers (`0x2005_6000..0x2005_6080`) are mapped;
//! eFuse programming/control registers are intentionally omitted so no fuse can be blown.
//! Shadow reads assume the BootROM has autoloaded the eFuse shadow bank into AHB-readable mode.

use crate::Peri;
use crate::pac;
use crate::peripherals::EFUSE;

/// Bonded chip package decoded from eFuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Package {
    Qfn40,
    Qfn40M,
    Qfn56,
    Unknown(u8),
}

/// Embedded SiP NOR flash size (in megabytes) decoded from eFuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlashInfo {
    External,
    Size2MB,
    Size4MB,
    Size6MB,
    Size8MB,
    Unknown(u8),
}

/// Embedded SiP PSRAM size (in megabytes) decoded from eFuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PsramInfo {
    None,
    Winbond4MB,
    Winbond8MB,
    Winbond16MB,
}

/// Chip identity and SiP memory configuration read from eFuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceInfo {
    pub package: Package,
    pub flash: FlashInfo,
    pub psram: PsramInfo,
    pub version: u8,
}

/// Read-only BL616/BL618 eFuse reader.
pub struct Efuse<'d> {
    _peri: Peri<'d, EFUSE>,
}

impl<'d> Efuse<'d> {
    /// Ungate the eFuse AHB clock for read-only shadow register access.
    pub fn new(peri: Peri<'d, EFUSE>) -> Self {
        critical_section::with(|_| {
            pac::GLB.cgen_cfg1().modify(|w| w.set_ef_ctrl(true));
        });
        Self { _peri: peri }
    }

    /// Read raw 32-bit autoloaded eFuse shadow word (`index` in `0..32`).
    #[inline]
    pub fn read_word(&self, index: usize) -> Option<u32> {
        if index < 32 {
            Some(pac::EFUSE.words(index).read())
        } else {
            None
        }
    }

    /// Read and parity-check the factory 6-byte Wi-Fi/BLE MAC address (slot 0, network byte order).
    ///
    /// Returns `None` if the 6-bit zero-count parity check fails (e.g. unprogrammed slot).
    pub fn mac_address(&self) -> Option<[u8; 6]> {
        let low = pac::EFUSE.wifi_mac_low().read();
        let high = pac::EFUSE.wifi_mac_high().read();
        Self::decode_mac(low, high.mac_hi(), high.mac_parity())
    }

    /// Read and parity-check MAC address slot 1 (`sw_usage_2` / `sw_usage_3`, network byte order).
    pub fn mac_address_slot1(&self) -> Option<[u8; 6]> {
        let low = pac::EFUSE.sw_usage_2().read();
        let high_raw = pac::EFUSE.sw_usage_3().read();
        Self::decode_mac(
            low,
            (high_raw & 0xffff) as u16,
            ((high_raw >> 16) & 0x3f) as u8,
        )
    }

    /// Read and parity-check MAC address slot 2 (`0x70` / `0x74`, network byte order).
    pub fn mac_address_slot2(&self) -> Option<[u8; 6]> {
        let low = pac::EFUSE.mac_slot2_low().read();
        let high_raw = pac::EFUSE.mac_slot2_high().read();
        Self::decode_mac(
            low,
            (high_raw & 0xffff) as u16,
            ((high_raw >> 16) & 0x3f) as u8,
        )
    }

    /// Read the effective manufacturing MAC address, checking slots 2, 1, then 0 (matching
    /// `mfg_efuse_read_macaddr` in `bouffalo_sdk`: picks the highest non-empty slot and returns
    /// `None` if that slot fails the 6-bit zero-count parity check).
    pub fn effective_mac_address(&self) -> Option<[u8; 6]> {
        let slots = [
            (
                pac::EFUSE.mac_slot2_low().read(),
                pac::EFUSE.mac_slot2_high().read(),
            ),
            (
                pac::EFUSE.sw_usage_2().read(),
                pac::EFUSE.sw_usage_3().read(),
            ),
            (
                pac::EFUSE.wifi_mac_low().read(),
                pac::EFUSE.wifi_mac_high().read().0,
            ),
        ];
        for (low, high_raw) in slots {
            if low != 0 || (high_raw & 0x003f_ffff) != 0 {
                return Self::decode_mac(
                    low,
                    (high_raw & 0xffff) as u16,
                    ((high_raw >> 16) & 0x3f) as u8,
                );
            }
        }
        None
    }

    fn decode_mac(low: u32, hi: u16, expected_parity: u8) -> Option<[u8; 6]> {
        let lo_b = low.to_le_bytes();
        let hi_b = hi.to_le_bytes();
        let raw = [lo_b[0], lo_b[1], lo_b[2], lo_b[3], hi_b[0], hi_b[1]];
        let zero_cnt: u32 = raw.iter().map(|b| b.count_zeros()).sum();
        if ((zero_cnt & 0x3f) as u8) != expected_parity {
            return None;
        }
        // Network byte order (reversed from little-endian eFuse words per bl616_ef_cfg.c).
        Some([raw[5], raw[4], raw[3], raw[2], raw[1], raw[0]])
    }

    /// Read chip package, embedded SiP flash, embedded SiP PSRAM, and revision from eFuse.
    pub fn device_info(&self) -> DeviceInfo {
        let h = pac::EFUSE.wifi_mac_high().read();
        let package = match h.package() {
            0 => Package::Qfn40,
            1 => Package::Qfn40M,
            2 => Package::Qfn56,
            v => Package::Unknown(v),
        };
        let flash = match h.flash_info() {
            0 => FlashInfo::External,
            1 => FlashInfo::Size2MB,
            2 => FlashInfo::Size4MB,
            3 => FlashInfo::Size6MB,
            4 => FlashInfo::Size8MB,
            v => FlashInfo::Unknown(v),
        };
        let psram = match h.psram_info() {
            0 => PsramInfo::None,
            1 => PsramInfo::Winbond4MB,
            2 => PsramInfo::Winbond8MB,
            _ => PsramInfo::Winbond16MB,
        };
        DeviceInfo {
            package,
            flash,
            psram,
            version: h.version(),
        }
    }

    /// Read and parity-check the factory 12-bit GPADC TSEN offset trim (`0xF0`).
    ///
    /// Returns `None` if the trim enable bit is clear or parity fails.
    pub fn tsen_trim(&self) -> Option<u16> {
        let reg = pac::EFUSE.tsen_trim().read();
        decode_tsen_trim(reg.value(), reg.parity(), reg.en())
    }

    /// Return the factory GPADC TSEN offset trim, or the BL616/BL618 default (`2042`) if unprogrammed.
    pub fn tsen_offset(&self) -> u16 {
        self.tsen_trim().unwrap_or(DEFAULT_TSEN_OFFSET)
    }
}

/// Default BL616/BL618 TSEN offset when eFuse trim is unprogrammed (`bflb_efuse_get_adc_tsen_trim`).
pub const DEFAULT_TSEN_OFFSET: u16 = 2042;

#[inline]
pub(crate) fn decode_tsen_trim(value: u16, parity: bool, en: bool) -> Option<u16> {
    if !en {
        return None;
    }
    let v = value & 0x0fff;
    let expected = (v.count_ones() & 1) != 0;
    if parity == expected { Some(v) } else { None }
}

/// Read the factory TSEN offset trim directly from read-only eFuse shadow registers.
pub(crate) fn read_tsen_offset() -> u16 {
    critical_section::with(|_| {
        pac::GLB.cgen_cfg1().modify(|w| w.set_ef_ctrl(true));
    });
    let reg = pac::EFUSE.tsen_trim().read();
    decode_tsen_trim(reg.value(), reg.parity(), reg.en()).unwrap_or(DEFAULT_TSEN_OFFSET)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tsen_trim_parity_and_fallback() {
        // 2042 = 0x7FA -> 9 ones -> odd parity (true)
        assert_eq!(decode_tsen_trim(2042, true, true), Some(2042));
        assert_eq!(decode_tsen_trim(2042, false, true), None);
        assert_eq!(decode_tsen_trim(2042, true, false), None);
        // 2048 = 0x800 -> 1 one -> odd parity (true)
        assert_eq!(decode_tsen_trim(2048, true, true), Some(2048));
        // 0x801 -> 2 ones -> even parity (false)
        assert_eq!(decode_tsen_trim(0x801, false, true), Some(0x801));
    }
}
