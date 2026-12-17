//! Internal SPI NOR flash driver (`embedded-storage` `NorFlash`) for BL616/BL618 via BootROM API.

use embedded_storage::nor_flash::{
    ErrorType, NorFlash, NorFlashError, NorFlashErrorKind, ReadNorFlash,
};

use crate::Peri;
use crate::pac;
use crate::peripherals::FLASH;

const ROM_APITABLE: *const usize = 0x9001_5800 as *const usize;
const ROM_API_AON_POWER_ON_SFREG: usize = 12;
const ROM_API_GLB_SET_SF_CLK: usize = 152;
const ROM_API_SF_CFG_GET_FLASH_CFG_NEED_LOCK: usize = 320;
const ROM_API_SF_CFG_FLASH_IDENTIFY: usize = 325;
const ROM_API_SFLASH_INIT: usize = 398;
const ROM_API_SFLASH_ERASE: usize = 371;
const ROM_API_SFLASH_PROGRAM: usize = 374;
const ROM_API_SFLASH_READ: usize = 379;
const ROM_API_SFLASH_GETJEDECID: usize = 395;
const ROM_API_XIP_SFLASH_STATE_RESTORE: usize = 446;
const ROM_API_XIP_SFLASH_STATE_SAVE: usize = 447;
const ROM_API_XIP_SFLASH_OPT_ENTER: usize = 449;
const ROM_API_XIP_SFLASH_OPT_EXIT: usize = 450;

/// `GLB_HW_RSV1`: the boot ROM leaves the flash JEDEC ID here, tagged with
/// `0x5A` in bits 24..=30.
const GLB_HW_RSV1: usize = 0x2000_05C4;
/// The flash configuration in the SDK's default boot header (`fw_header.c`,
/// I/O mode 0x11: dual output, no wrap), which `bl-usb-load pack-flash` also
/// writes. Used when no second-stage loader recorded the flash's JEDEC ID; XIP
/// is restored in this read mode after each command.
#[rustfmt::skip]
const BOOT_HEADER_CFG: [u8; 84] = [
    0x11, 0x00, 0x01, 0x01, 0x66, 0x99, 0xFF, 0x03, 0x9F, 0x00, 0xB7, 0xE9, 0x04, 0x00,
    0x00, 0x01, // page size 256
    0xC7, 0x20, 0x52, 0xD8, 0x06, 0x02, 0x32, 0x00,
    0x0B, 0x01, 0x0B, 0x01, 0x3B, 0x01, 0xBB, 0x00,
    0x6B, 0x01, 0xEB, 0x02, 0xEB, 0x02, 0x02, 0x50,
    0x00, 0x01, 0x00, 0x01, 0x01, 0x00, 0x02, 0x01,
    0x02, 0x01, 0xAB, 0x01,
    0x05, 0x35, 0x00, 0x00,
    0x01, 0x01, 0x00, 0x00,
    0x38, 0xFF, 0x20, 0xF0,
    0x77, 0x03, 0x02, 0x40,
    0x77, 0x03, 0x02, 0xF0,
    0x2C, 0x01, // 4 KiB erase: 300 ms
    0xB0, 0x04, // 32 KiB erase: 1200 ms
    0xB0, 0x04, // 64 KiB erase: 1200 ms
    0x32, 0x00, // page program: 50 ms
    0x30, 0x75, // chip erase: 30000 ms
    20,   // power-down release delay
    0,    // QE data
];

/// `SF_CTRL_0` and `SF_IF_IO_DLY_1`: the clock and pad delays XIP runs with.
const SF_CTRL_0: usize = 0x2000_B000;
const SF_IF_IO_DLY_1: usize = 0x2000_B034;
/// Byte offsets in the ROM's 84-byte `SPI_Flash_Cfg_Type`.
const CFG_CLK_DELAY: usize = 2;
const CFG_CLK_INVERT: usize = 3;
const CFG_MID: usize = 13;

/// SPI NOR flash error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Flash address or length is not aligned to required boundary.
    NotAligned,
    /// Flash range exceeds detected flash capacity.
    OutOfBounds,
    /// Flash initialization failed (no valid JEDEC ID detected).
    IdentifyFailed,
    /// Calling `Flash::new` while executing from XIP is not supported by auto-scan identify.
    /// Use [`Flash::new_xip`] there instead.
    RunningFromXip,
    /// BootROM flash erase/write/read returned a non-zero error code.
    RomError,
}

impl NorFlashError for Error {
    fn kind(&self) -> NorFlashErrorKind {
        match self {
            Self::NotAligned => NorFlashErrorKind::NotAligned,
            Self::OutOfBounds => NorFlashErrorKind::OutOfBounds,
            Self::IdentifyFailed | Self::RunningFromXip | Self::RomError => {
                NorFlashErrorKind::Other
            }
        }
    }
}

#[inline]
unsafe fn rom_fn<F: Copy>(index: usize) -> F {
    let addr = unsafe { ROM_APITABLE.add(index).read_volatile() };
    unsafe { core::mem::transmute_copy(&addr) }
}

/// Flash commands for firmware that runs from the flash it is commanding.
///
/// While a command runs, the controller is taken away from XIP, so nothing may
/// be fetched from flash: not the caller, not a helper, not a constant. Each
/// routine below therefore lives in `.data` (copied to RAM at boot) and only
/// calls into the ROM through pointers its caller resolved beforehand. This
/// mirrors the SDK, which keeps its `bflb_xip_sflash_*_need_lock` in TCM rather
/// than calling the ROM's, and waits for in-flight XIP fetches to drain before
/// taking the controller.
mod ram {
    pub(super) struct Xip {
        pub opt_enter: unsafe extern "C" fn(*mut u8),
        pub opt_exit: unsafe extern "C" fn(u8),
        pub save: unsafe extern "C" fn(*mut u8, *mut u32, u8, u8) -> i32,
        pub restore: unsafe extern "C" fn(*mut u8, u32, u8, u8) -> i32,
    }

    impl Xip {
        /// # Safety
        ///
        /// Must run on a BL616/BL618, whose ROM API table holds these routines.
        pub unsafe fn get() -> Self {
            unsafe {
                Self {
                    opt_enter: super::rom_fn(super::ROM_API_XIP_SFLASH_OPT_ENTER),
                    opt_exit: super::rom_fn(super::ROM_API_XIP_SFLASH_OPT_EXIT),
                    save: super::rom_fn(super::ROM_API_XIP_SFLASH_STATE_SAVE),
                    restore: super::rom_fn(super::ROM_API_XIP_SFLASH_STATE_RESTORE),
                }
            }
        }
    }

    /// Let XIP fetches already issued complete before the controller changes
    /// hands (the SDK's `XIP_SFlash_Delay`).
    #[inline(always)]
    fn drain() {
        let mut i: u32 = 64;
        // SAFETY: volatile access to a local keeps the loop, with no call out.
        unsafe {
            while core::ptr::read_volatile(&i) != 0 {
                core::ptr::write_volatile(&mut i, core::ptr::read_volatile(&i).wrapping_sub(1));
            }
        }
    }

    // The command is spliced in as an expression, not passed as a closure: a
    // closure the optimizer chose not to inline would be emitted into flash.
    macro_rules! xip_op {
        ($name:ident(|$cfg:ident| $($arg:ident: $ty:ty),*) $call:expr) => {
            /// # Safety
            ///
            /// Interrupts must be masked, `cfg` must describe the flash XIP runs
            /// on, and every pointer must be valid for the ROM call.
            #[inline(never)]
            #[unsafe(link_section = ".data.bl_hal_flash")]
            pub(super) unsafe extern "C" fn $name(xip: &Xip, $cfg: *mut u8, $($arg: $ty),*) -> i32 {
                let mut aes = 0u8;
                let mut offset = 0u32;
                drain();
                unsafe {
                    (xip.opt_enter)(&mut aes);
                    let mut rc = (xip.save)($cfg, &mut offset, 0, 0);
                    if rc == 0 {
                        rc = $call;
                        (xip.restore)($cfg, offset, 0, 0);
                    }
                    (xip.opt_exit)(aes);
                    rc
                }
            }
        };
    }

    xip_op!(jedec(|cfg| f: unsafe extern "C" fn(*mut u8, *mut u8), out: *mut u8) {
        f(cfg, out);
        0
    });
    xip_op!(erase(|cfg| f: unsafe extern "C" fn(*mut u8, u32, u32) -> i32, start: u32, end: u32)
        f(cfg, start, end));
    xip_op!(program(|cfg| f: unsafe extern "C" fn(*mut u8, u8, u32, *const u8, u32) -> i32,
        addr: u32, data: *const u8, len: u32)
        f(cfg, *cfg & 0x0F, addr, data, len));
    xip_op!(read(|cfg| f: unsafe extern "C" fn(*mut u8, u8, u8, u32, *mut u8, u32) -> i32,
        addr: u32, data: *mut u8, len: u32)
        f(cfg, *cfg & 0x0F, 0, addr, data, len));
}

/// Compute flash capacity in bytes from a 24-bit JEDEC ID (matches `bflb_flash.c`).
fn capacity_from_jedec(jedec_id: u32) -> usize {
    let cap_id = (jedec_id >> 16) & 0xff;
    let level = if (0x20..=0x23).contains(&cap_id) {
        cap_id - 0x19
    } else if (cap_id & 0x1f) >= 0x13 {
        (cap_id & 0x1f) - 0x13
    } else {
        return 0;
    };
    (1usize << level) * 512 * 1024
}

/// `clk_delay` as the SDK derives it from `SF_CTRL_0` and `SF_IF_IO_DLY_1`:
/// bits 0..=3 hold the read delay plus one when it is enabled, bits 4..=6 the
/// IO0 output delay.
fn clk_delay(ctrl: u32, io_dly: u32) -> u8 {
    let read = if ctrl & (1 << 11) != 0 {
        ((ctrl >> 8) & 0x7) + 1
    } else {
        0
    };
    (read | (((io_dly >> 16) & 0x3) << 4)) as u8
}

/// `clk_invert` as the SDK derives it: bit 0 output clock invert, bit 1 RX
/// clock invert, bits 2..=4 the IO0 input delay, bits 5..=7 the IO0 OE delay.
fn clk_invert(ctrl: u32, io_dly: u32) -> u8 {
    let out = (ctrl >> 4) & 1;
    let rx = (ctrl >> 2) & 1;
    let di = (io_dly >> 8) & 0x3;
    let oe = io_dly & 0x3;
    (out | (rx << 1) | (di << 2) | (oe << 5)) as u8
}

/// BL616/BL618 internal SPI NOR flash driver implementing `embedded-storage` `NorFlash`.
pub struct Flash<'d> {
    _peri: Peri<'d, FLASH>,
    cfg: [u8; 84],
    jedec_id: u32,
    capacity: usize,
}

impl<'d> Flash<'d> {
    /// Sector erase granularity (4 KiB).
    pub const ERASE_SIZE: usize = 4096;
    /// Bytes per ROM read/write call. Each call runs in a critical section, so this bounds how
    /// long interrupts stay masked, like the per-sector erase.
    const CS_CHUNK: usize = 4096;

    /// Initialize and identify the onboard SPI NOR flash (for RAM-resident firmware).
    pub fn new(peri: Peri<'d, FLASH>) -> Result<Self, Error> {
        let pc = Self::new as *const () as usize as u32;
        if (0xA000_0000..0xA800_0000).contains(&pc) {
            return Err(Error::RunningFromXip);
        }

        type FnAonSfReg = unsafe extern "C" fn() -> i32;
        type FnSetSfClk = unsafe extern "C" fn(u8, u8, u8) -> i32;
        type FnSFlashInit = unsafe extern "C" fn(*const u8, *const u8);
        type FnIdentify = unsafe extern "C" fn(u8, u8, u8, *mut u8, u8, u8) -> u32;

        let mut cfg = [0u8; 84];
        let jedec_id = critical_section::with(|_| unsafe {
            let f_aon: FnAonSfReg = rom_fn(ROM_API_AON_POWER_ON_SFREG);
            let _ = f_aon();

            // Power on LDO18IO for embedded SiP 1.8V flash.
            pac::GLB.ldo18io().modify(|w| w.set_pu(true));
            for _ in 0..40_000 {
                core::hint::spin_loop();
            }

            pac::GLB.cgen_cfg1().modify(|w| w.set_sf_ctrl(true));
            let f_clk: FnSetSfClk = rom_fn(ROM_API_GLB_SET_SF_CLK);
            let _ = f_clk(1, 1, 0); // enable, XTAL 40 MHz, div 0

            let sf_cfg: [u8; 8] = [0, 0, 1, 1, 0, 0, 0, 0];
            let f_init: FnSFlashInit = rom_fn(ROM_API_SFLASH_INIT);
            f_init(sf_cfg.as_ptr(), core::ptr::null());

            let f_id: FnIdentify = rom_fn(ROM_API_SF_CFG_FLASH_IDENTIFY);
            let id = f_id(0, 0x80, 1, cfg.as_mut_ptr(), 0, 0) & 0x00FF_FFFF;
            if id != 0 && id != 0x00FF_FFFF { id } else { 0 }
        });

        let capacity = capacity_from_jedec(jedec_id);
        if jedec_id == 0 || capacity == 0 {
            return Err(Error::IdentifyFailed);
        }

        Ok(Self {
            _peri: peri,
            cfg,
            jedec_id,
            capacity,
        })
    }

    /// Take over the flash that is already set up for XIP.
    ///
    /// Use this instead of [`Flash::new`] when the firmware runs from flash. It
    /// does not reconfigure the controller. After a second-stage loader that
    /// recorded the JEDEC ID in `GLB_HW_RSV1`, it uses the ROM's configuration
    /// for that chip; booted straight from the ROM, it keeps the boot header's
    /// configuration XIP runs on. Either way it copies in the clock and pad
    /// delays XIP is running with, so every erase, write and read leaves XIP
    /// set up as it found it. Interrupts stay masked during each ROM
    /// call because XIP fetches are not possible until it returns.
    ///
    /// The caller must not read through the XIP window a region it has just
    /// erased or written: the cache may still hold the old contents.
    pub fn new_xip(peri: Peri<'d, FLASH>) -> Result<Self, Error> {
        // SAFETY: plain reads of a GLB scratch register and SF_CTRL configuration registers.
        let (rsv1, ctrl, io_dly) = unsafe {
            (
                core::ptr::without_provenance::<u32>(GLB_HW_RSV1).read_volatile(),
                core::ptr::without_provenance::<u32>(SF_CTRL_0).read_volatile(),
                core::ptr::without_provenance::<u32>(SF_IF_IO_DLY_1).read_volatile(),
            )
        };

        let (mut cfg, jedec_id) = if rsv1 & 0x7F00_0000 == 0x5A00_0000 {
            // A second-stage loader identified the flash and left its JEDEC ID
            // here: use the ROM's configuration for that chip, as the SDK does.
            let jedec_id = rsv1 & 0x00FF_FFFF;
            type FnGetCfg = unsafe extern "C" fn(u32, *mut u8) -> i32;
            let mut cfg = [0u8; 84];
            let rc = critical_section::with(|_| unsafe {
                let f: FnGetCfg = rom_fn(ROM_API_SF_CFG_GET_FLASH_CFG_NEED_LOCK);
                f(jedec_id, cfg.as_mut_ptr())
            });
            if rc != 0 {
                return Err(Error::IdentifyFailed);
            }
            (cfg, jedec_id)
        } else {
            // Booted straight from the ROM: XIP runs on the boot header's
            // configuration. Keep using it, so every ROM call restores XIP to
            // the state it found, and ask the flash for its ID through it.
            let mut cfg = BOOT_HEADER_CFG;
            cfg[CFG_CLK_DELAY] = clk_delay(ctrl, io_dly);
            cfg[CFG_CLK_INVERT] = clk_invert(ctrl, io_dly);
            let mut id = [0u8; 4];
            let rc = critical_section::with(|_| unsafe {
                let xip = ram::Xip::get();
                ram::jedec(
                    &xip,
                    cfg.as_mut_ptr(),
                    rom_fn(ROM_API_SFLASH_GETJEDECID),
                    id.as_mut_ptr(),
                )
            });
            let jedec_id = u32::from_le_bytes(id) & 0x00FF_FFFF;
            if rc != 0 || jedec_id == 0 || jedec_id == 0x00FF_FFFF {
                return Err(Error::IdentifyFailed);
            }
            (cfg, jedec_id)
        };

        let capacity = capacity_from_jedec(jedec_id);
        if capacity == 0 {
            return Err(Error::IdentifyFailed);
        }
        cfg[CFG_MID] = jedec_id as u8;
        cfg[CFG_CLK_DELAY] = clk_delay(ctrl, io_dly);
        cfg[CFG_CLK_INVERT] = clk_invert(ctrl, io_dly);

        Ok(Self {
            _peri: peri,
            cfg,
            jedec_id,
            capacity,
        })
    }

    /// 24-bit JEDEC ID (e.g. `0x1660c8` for GigaDevice GD25LQ32).
    #[inline]
    pub fn jedec_id(&self) -> u32 {
        self.jedec_id
    }
}

impl ErrorType for Flash<'_> {
    type Error = Error;
}

impl ReadNorFlash for Flash<'_> {
    const READ_SIZE: usize = 1;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Self::Error> {
        let end = (offset as usize)
            .checked_add(bytes.len())
            .ok_or(Error::OutOfBounds)?;
        if end > self.capacity {
            return Err(Error::OutOfBounds);
        }
        if bytes.is_empty() {
            return Ok(());
        }
        for (i, chunk) in bytes.chunks_mut(Self::CS_CHUNK).enumerate() {
            let addr = offset + (i * Self::CS_CHUNK) as u32;
            let rc = critical_section::with(|_| unsafe {
                let xip = ram::Xip::get();
                ram::read(
                    &xip,
                    self.cfg.as_mut_ptr(),
                    rom_fn(ROM_API_SFLASH_READ),
                    addr,
                    chunk.as_mut_ptr(),
                    chunk.len() as u32,
                )
            });
            if rc != 0 {
                return Err(Error::RomError);
            }
        }
        Ok(())
    }

    fn capacity(&self) -> usize {
        self.capacity
    }
}

impl NorFlash for Flash<'_> {
    const WRITE_SIZE: usize = 1;
    const ERASE_SIZE: usize = Self::ERASE_SIZE;

    fn erase(&mut self, from: u32, to: u32) -> Result<(), Self::Error> {
        if from > to || (to as usize) > self.capacity {
            return Err(Error::OutOfBounds);
        }
        if !(from as usize).is_multiple_of(Self::ERASE_SIZE)
            || !(to as usize).is_multiple_of(Self::ERASE_SIZE)
        {
            return Err(Error::NotAligned);
        }
        if from == to {
            return Ok(());
        }
        let mut addr = from;
        while addr < to {
            let rc = critical_section::with(|_| unsafe {
                let xip = ram::Xip::get();
                ram::erase(
                    &xip,
                    self.cfg.as_mut_ptr(),
                    rom_fn(ROM_API_SFLASH_ERASE),
                    addr,
                    addr + Self::ERASE_SIZE as u32 - 1,
                )
            });
            if rc != 0 {
                return Err(Error::RomError);
            }
            addr += Self::ERASE_SIZE as u32;
        }
        Ok(())
    }

    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Self::Error> {
        let end = (offset as usize)
            .checked_add(bytes.len())
            .ok_or(Error::OutOfBounds)?;
        if end > self.capacity {
            return Err(Error::OutOfBounds);
        }
        if bytes.is_empty() {
            return Ok(());
        }
        for (i, chunk) in bytes.chunks(Self::CS_CHUNK).enumerate() {
            let addr = offset + (i * Self::CS_CHUNK) as u32;
            let rc = critical_section::with(|_| unsafe {
                let xip = ram::Xip::get();
                ram::program(
                    &xip,
                    self.cfg.as_mut_ptr(),
                    rom_fn(ROM_API_SFLASH_PROGRAM),
                    addr,
                    chunk.as_ptr(),
                    chunk.len() as u32,
                )
            });
            if rc != 0 {
                return Err(Error::RomError);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{BOOT_HEADER_CFG, CFG_MID, clk_delay, clk_invert};

    #[test]
    fn timing_fields_follow_the_sdk_layout() {
        // Read delay disabled: only the IO0 output delay lands in bits 4..=6.
        assert_eq!(clk_delay(0x0000_0700, 0x0002_0000), 0x20);
        // Read delay enabled with N = 3 is stored as 4.
        assert_eq!(clk_delay(0x0000_0B00, 0), 0x04);
        assert_eq!(clk_invert(1 << 4, 0), 0b0000_0001);
        assert_eq!(clk_invert(1 << 2, 0), 0b0000_0010);
        assert_eq!(clk_invert(0, 0x0000_0300), 0b0000_1100);
        assert_eq!(clk_invert(0, 0x0000_0003), 0b0110_0000);
    }

    #[test]
    fn boot_header_cfg_matches_the_bl616_layout() {
        // BL616 `spi_flash_cfg_type`: `sector_size`, `mid`, then `page_size`.
        assert_eq!(BOOT_HEADER_CFG[CFG_MID - 1], 4);
        assert_eq!(BOOT_HEADER_CFG[CFG_MID], 0);
        let page = &BOOT_HEADER_CFG[CFG_MID + 1..CFG_MID + 3];
        assert_eq!(u16::from_le_bytes([page[0], page[1]]), 256);
    }
}
