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
const ROM_API_SF_CFG_INIT_FLASH_GPIO: usize = 323;
const ROM_API_SF_CFG_FLASH_IDENTIFY: usize = 325;
const ROM_API_SFLASH_GET_JEDEC_ID: usize = 395;
const ROM_API_SFLASH_INIT: usize = 398;
const ROM_API_XIP_SFLASH_ERASE_NEED_LOCK: usize = 440;
const ROM_API_XIP_SFLASH_READ_NEED_LOCK: usize = 444;
const ROM_API_XIP_SFLASH_WRITE_NEED_LOCK: usize = 448;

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

    /// Initialize and identify the onboard SPI NOR flash (for RAM-resident firmware).
    pub fn new(peri: Peri<'d, FLASH>) -> Result<Self, Error> {
        let pc = Self::new as *const () as usize as u32;
        if pc >= 0xA000_0000 {
            return Err(Error::RunningFromXip);
        }

        type FnAonSfReg = unsafe extern "C" fn() -> i32;
        type FnSetSfClk = unsafe extern "C" fn(u8, u8, u8) -> i32;
        type FnSFlashInit = unsafe extern "C" fn(*const u8, *const u8);
        type FnIdentify = unsafe extern "C" fn(u8, u8, u8, *mut u8, u8, u8) -> u32;
        type FnInitGpio = unsafe extern "C" fn(u8, u8) -> i32;
        type FnGetJedec = unsafe extern "C" fn(*mut u8, *mut u8);

        let mut cfg = [0u8; 84];
        let jedec_id = critical_section::with(|_| unsafe {
            let f_aon: FnAonSfReg = rom_fn(ROM_API_AON_POWER_ON_SFREG);
            let _ = f_aon();

            // Power on LDO18IO for embedded SiP 1.8V flash (GLB_LDO18IO at 0x2000_0884).
            let ldo18 = 0x2000_0884usize as *mut u32;
            ldo18.write_volatile(ldo18.read_volatile() | 1);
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
            if id != 0 && id != 0x00FF_FFFF {
                return id;
            }
            let f_gpio: FnInitGpio = rom_fn(ROM_API_SF_CFG_INIT_FLASH_GPIO);
            let f_jedec: FnGetJedec = rom_fn(ROM_API_SFLASH_GET_JEDEC_ID);
            for pin in [0u8, 1, 2, 3, 4, 8] {
                let _ = f_gpio(pin, 1);
                let mut jid = [0u8; 4];
                f_jedec(cfg.as_mut_ptr(), jid.as_mut_ptr());
                let v = u32::from_le_bytes(jid) & 0x00FF_FFFF;
                if v != 0 && v != 0x00FF_FFFF {
                    return v;
                }
            }
            0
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
        type FnRead = unsafe extern "C" fn(*mut u8, u32, *mut u8, u32, u8, u8) -> i32;
        let rc = critical_section::with(|_| unsafe {
            let f: FnRead = rom_fn(ROM_API_XIP_SFLASH_READ_NEED_LOCK);
            f(
                self.cfg.as_mut_ptr(),
                offset,
                bytes.as_mut_ptr(),
                bytes.len() as u32,
                0,
                0,
            )
        });
        if rc == 0 { Ok(()) } else { Err(Error::RomError) }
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
        type FnErase = unsafe extern "C" fn(*mut u8, u32, i32, u8, u8) -> i32;
        let len = (to - from) as i32;
        let rc = critical_section::with(|_| unsafe {
            let f: FnErase = rom_fn(ROM_API_XIP_SFLASH_ERASE_NEED_LOCK);
            f(self.cfg.as_mut_ptr(), from, len, 0, 0)
        });
        if rc == 0 { Ok(()) } else { Err(Error::RomError) }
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
        type FnWrite = unsafe extern "C" fn(*mut u8, u32, *const u8, u32, u8, u8) -> i32;
        let rc = critical_section::with(|_| unsafe {
            let f: FnWrite = rom_fn(ROM_API_XIP_SFLASH_WRITE_NEED_LOCK);
            f(
                self.cfg.as_mut_ptr(),
                offset,
                bytes.as_ptr(),
                bytes.len() as u32,
                0,
                0,
            )
        });
        if rc == 0 { Ok(()) } else { Err(Error::RomError) }
    }
}
