#![no_std]
#![no_main]

use core::arch::asm;
use core::fmt::Write as _;

use bl_hal::bind_interrupts;
use bl_hal::pac;
use bl_hal::usb::{self, Driver};
use embassy_executor::Executor;
use embassy_futures::join::join;
use embassy_time::Timer;
use embassy_usb::class::cdc_acm::{CdcAcmClass, State};
use embassy_usb::{Builder, Config as UsbConfig};
use static_cell::StaticCell;

const RAM_STAGE_BASE: u32 = 0x62fc_0400;
const RAM_XIP_LIMIT: u32 = 0x6300_0000;
const RAM_BOOT_LIMIT: u32 = 0x62fe_8000;

const MAGIC_REQ: [u8; 4] = *b"BLBT";
const MAGIC_OK: [u8; 4] = *b"BLOK";
const MAGIC_ERR: [u8; 4] = *b"BERR";

const CMD_PING: u32 = 1;
const CMD_LOAD_RAM: u32 = 2;
const CMD_FLASH: u32 = 3;
const CMD_REBOOT: u32 = 4;

const ERR_BAD_CMD: u32 = 1;
const ERR_BAD_RANGE: u32 = 2;
const ERR_CRC_MISMATCH: u32 = 3;
const ERR_FLASH_IDENT: u32 = 4;
const ERR_FLASH_ERASE: u32 = 5;
const ERR_FLASH_WRITE: u32 = 6;
const ERR_FLASH_READ: u32 = 7;
const ERR_FLASH_VERIFY: u32 = 8;
const ERR_XIP_MODE: u32 = 9;

const ROM_APITABLE: *const usize = 0x9001_5800 as *const usize;
const ROM_API_AON_POWER_ON_SFREG: usize = 12;
const ROM_API_GLB_SW_POR_RESET: usize = 118;
const ROM_API_GLB_SET_SF_CLK: usize = 152;
const ROM_API_SF_CFG_INIT_FLASH_GPIO: usize = 323;
const ROM_API_SF_CFG_FLASH_IDENTIFY: usize = 325;
const ROM_API_SFLASH_GET_JEDEC_ID: usize = 395;
const ROM_API_SFLASH_INIT: usize = 398;
const ROM_API_XIP_SFLASH_ERASE_NEED_LOCK: usize = 440;
const ROM_API_XIP_SFLASH_READ_NEED_LOCK: usize = 444;
const ROM_API_XIP_SFLASH_WRITE_NEED_LOCK: usize = 448;

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    struct RawUart0;
    impl core::fmt::Write for RawUart0 {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let regs = pac::UART0;
            for b in s.bytes() {
                while regs.fifo_config_1().read().tx_fifo_cnt() == 0 {}
                regs.fifo_wdata().write_value(b);
            }
            Ok(())
        }
    }
    let _ = writeln!(RawUart0, "\r\nUSB-BOOT PANIC: {info}\r");
    loop {
        core::hint::spin_loop();
    }
}

bind_interrupts!(struct Irqs {
    USB => usb::InterruptHandler;
});

static EXECUTOR: StaticCell<Executor> = StaticCell::new();

/// Address this image executes from (XIP flash or one of the RAM layouts).
fn code_addr() -> u32 {
    code_addr as *const () as usize as u32
}

#[inline]
fn running_from_xip() -> bool {
    code_addr() >= 0xA000_0000
}

#[inline]
fn ram_stage_base() -> u32 {
    let pc = code_addr();
    if (RAM_STAGE_BASE..0x62fd_0000).contains(&pc) {
        0x62fd_0000
    } else {
        RAM_STAGE_BASE
    }
}

#[inline]
fn ram_stage_limit() -> u32 {
    let pc = code_addr();
    if pc >= 0xA000_0000 || (RAM_STAGE_BASE..0x62fd_0000).contains(&pc) {
        RAM_XIP_LIMIT
    } else {
        RAM_BOOT_LIMIT
    }
}

fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    crc
}

fn crc32(data: &[u8]) -> u32 {
    !crc32_update(0xFFFF_FFFF, data)
}

#[inline]
unsafe fn rom_fn<F: Copy>(index: usize) -> F {
    let addr = unsafe { ROM_APITABLE.add(index).read_volatile() };
    unsafe { core::mem::transmute_copy(&addr) }
}

fn flash_identify(cfg: &mut [u8; 84]) -> u32 {
    type FnAonSfReg = unsafe extern "C" fn() -> i32;
    type FnSetSfClk = unsafe extern "C" fn(u8, u8, u8) -> i32;
    type FnSFlashInit = unsafe extern "C" fn(*const u8, *const u8);
    type FnIdentify = unsafe extern "C" fn(u8, u8, u8, *mut u8, u8, u8) -> u32;
    type FnInitGpio = unsafe extern "C" fn(u8, u8) -> i32;
    type FnGetJedec = unsafe extern "C" fn(*mut u8, *mut u8);
    let from_xip = running_from_xip();
    critical_section::with(|_| unsafe {
        if !from_xip {
            let f_aon: FnAonSfReg = rom_fn(ROM_API_AON_POWER_ON_SFREG);
            let _ = f_aon();
            // Ensure LDO18IO is powered on for embedded SiP flash (GLB_LDO18IO at 0x2000_0884).
            let ldo18 = 0x2000_0884usize as *mut u32;
            ldo18.write_volatile(ldo18.read_volatile() | 1);
            for _ in 0..40_000 {
                core::hint::spin_loop();
            }
            // Ungate SF_CTRL in GLB_CGEN_CFG1 (bit 11).
            let cgen1 = 0x2000_0584usize as *mut u32;
            cgen1.write_volatile(cgen1.read_volatile() | (1 << 11));
            let f_clk: FnSetSfClk = rom_fn(ROM_API_GLB_SET_SF_CLK);
            let _ = f_clk(1, 1, 0); // enable, GLB_SFLASH_CLK_XTAL (40 MHz), div 0
            // BL616 sf_ctrl_cfg_type (8 bytes): owner=SAHB(0), en32b=0, clk_delay=1, clk_invert=1
            let sf_cfg: [u8; 8] = [0, 0, 1, 1, 0, 0, 0, 0];
            let f_init: FnSFlashInit = rom_fn(ROM_API_SFLASH_INIT);
            f_init(sf_cfg.as_ptr(), core::ptr::null());
        }
        let f: FnIdentify = rom_fn(ROM_API_SF_CFG_FLASH_IDENTIFY);
        let id = f(
            u8::from(from_xip),
            0x80,
            u8::from(!from_xip),
            cfg.as_mut_ptr(),
            0,
            0,
        ) & 0x00FF_FFFF;
        if id != 0 && id != 0x00FF_FFFF {
            return id;
        }
        // Fallback: try explicit pin configs and read JEDEC ID directly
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
    })
}

fn flash_program_and_verify(
    cfg: &mut [u8; 84],
    offset: u32,
    src: &[u8],
    expected_crc: u32,
) -> Result<u32, u32> {
    type FnErase = unsafe extern "C" fn(*mut u8, u32, i32, u8, u8) -> i32;
    type FnWrite = unsafe extern "C" fn(*mut u8, u32, *const u8, u32, u8, u8) -> i32;
    type FnRead = unsafe extern "C" fn(*mut u8, u32, *mut u8, u32, u8, u8) -> i32;

    let erase_len = (src.len() as u32 + 4095) & !4095;
    let mut verify_crc = 0xFFFF_FFFFu32;

    let res: Result<(), u32> = critical_section::with(|_| unsafe {
        let f_erase: FnErase = rom_fn(ROM_API_XIP_SFLASH_ERASE_NEED_LOCK);
        let f_write: FnWrite = rom_fn(ROM_API_XIP_SFLASH_WRITE_NEED_LOCK);
        let f_read: FnRead = rom_fn(ROM_API_XIP_SFLASH_READ_NEED_LOCK);

        if f_erase(cfg.as_mut_ptr(), offset, erase_len as i32, 0, 0) != 0 {
            return Err(ERR_FLASH_ERASE);
        }

        let mut pos = 0usize;
        while pos < src.len() {
            let chunk = (src.len() - pos).min(4096);
            if f_write(
                cfg.as_mut_ptr(),
                offset + pos as u32,
                src.as_ptr().add(pos),
                chunk as u32,
                0,
                0,
            ) != 0
            {
                return Err(ERR_FLASH_WRITE);
            }
            pos += chunk;
        }

        let mut rbuf = [0u8; 256];
        let mut rpos = 0usize;
        while rpos < src.len() {
            let chunk = (src.len() - rpos).min(rbuf.len());
            if f_read(
                cfg.as_mut_ptr(),
                offset + rpos as u32,
                rbuf.as_mut_ptr(),
                chunk as u32,
                0,
                0,
            ) != 0
            {
                return Err(ERR_FLASH_READ);
            }
            verify_crc = crc32_update(verify_crc, &rbuf[..chunk]);
            rpos += chunk;
        }
        Ok(())
    });

    res?;
    let actual = !verify_crc;
    if actual != expected_crc {
        return Err(ERR_FLASH_VERIFY);
    }
    Ok(actual)
}

fn disconnect_usb_and_quiesce() {
    unsafe {
        asm!("csrci mstatus, 8", options(nomem, nostack));
    }
    let usb = pac::USB;
    usb.dev_ctl().modify(|w| w.set_glint_en(false));
    usb.vdma_ctrl().modify(|w| w.set_en(false));
    usb.phy_tst().modify(|w| w.set_unplug(true));
    // Disconnect USB PHY cleanly so host sees disconnect immediately.
    pac::PDS.usb_phy_ctrl().modify(|w| {
        w.set_pu_usb20_psw(false);
        w.set_ponrst(false);
    });
    // Disable MTIME (IRQ 7) and USB (IRQ 37) and clear pending bits in CLIC.
    for irq in [7usize, 37usize] {
        unsafe {
            let clic_ip = (0xe080_0000usize + 0x1000 + irq * 4) as *mut u8;
            let clic_ie = (0xe080_0000usize + 0x1000 + irq * 4 + 1) as *mut u8;
            clic_ie.write_volatile(0);
            clic_ip.write_volatile(0);
        }
    }
}

fn jump_to_ram(entry: u32) -> ! {
    disconnect_usb_and_quiesce();
    unsafe {
        // Flush & invalidate D-cache, disable D-cache (MHCR bit 1) so RAM-loaded apps
        // start with D-cache off (matching BootROM RAM boot), invalidate I-cache, and jump.
        asm!(
            ".word 0x0030000b", // dcache.ciall
            "fence iorw, iorw",
            "csrci 0x7c1, 2",   // clear MHCR.DE
            ".word 0x0100000b", // icache.iall
            "fence.i",
            "jr {entry}",
            entry = in(reg) entry,
            options(noreturn)
        );
    }
}

fn sw_system_reset() -> ! {
    type FnReset = unsafe extern "C" fn() -> i32;
    disconnect_usb_and_quiesce();
    unsafe {
        let f: FnReset = rom_fn(ROM_API_GLB_SW_POR_RESET);
        let _ = f();
    }
    loop {
        core::hint::spin_loop();
    }
}

struct CdcReader {
    buf: [u8; 512],
    pos: usize,
    len: usize,
}

impl CdcReader {
    const fn new() -> Self {
        Self {
            buf: [0; 512],
            pos: 0,
            len: 0,
        }
    }

    fn reset(&mut self) {
        self.pos = 0;
        self.len = 0;
    }

    async fn fill<'d>(&mut self, class: &mut CdcAcmClass<'d, Driver<'d>>) -> Result<(), ()> {
        while self.pos == self.len {
            let n = class.read_packet(&mut self.buf).await.map_err(|_| ())?;
            self.pos = 0;
            self.len = n;
        }
        Ok(())
    }

    async fn read_exact<'d>(
        &mut self,
        class: &mut CdcAcmClass<'d, Driver<'d>>,
        mut dst: &mut [u8],
    ) -> Result<(), ()> {
        while !dst.is_empty() {
            self.fill(class).await?;
            let avail = self.len - self.pos;
            let take = avail.min(dst.len());
            dst[..take].copy_from_slice(&self.buf[self.pos..self.pos + take]);
            self.pos += take;
            dst = &mut dst[take..];
        }
        Ok(())
    }

    async fn read_exact_to_ptr<'d>(
        &mut self,
        class: &mut CdcAcmClass<'d, Driver<'d>>,
        dst_addr: u32,
        len: usize,
    ) -> Result<(), ()> {
        let mut off = 0usize;
        while off < len {
            self.fill(class).await?;
            let avail = self.len - self.pos;
            let take = avail.min(len - off);
            unsafe {
                core::ptr::copy_nonoverlapping(
                    self.buf.as_ptr().add(self.pos),
                    (dst_addr as *mut u8).add(off),
                    take,
                );
            }
            self.pos += take;
            off += take;
        }
        Ok(())
    }
}

async fn send_reply<'d>(
    class: &mut CdcAcmClass<'d, Driver<'d>>,
    magic: [u8; 4],
    v0: u32,
    v1: u32,
    v2: u32,
) -> Result<(), ()> {
    let mut buf = [0u8; 16];
    buf[0..4].copy_from_slice(&magic);
    buf[4..8].copy_from_slice(&v0.to_le_bytes());
    buf[8..12].copy_from_slice(&v1.to_le_bytes());
    buf[12..16].copy_from_slice(&v2.to_le_bytes());
    class.write_packet(&buf).await.map_err(|_| ())
}

#[embassy_executor::task]
async fn boot_task(p: bl_hal::Peripherals) {
    let driver = Driver::new(p.USB, Irqs, usb::Config { high_speed: true });

    let mut config = UsbConfig::new(0x349B, 0x6181);
    config.manufacturer = Some("bl-hal");
    config.product = Some("BL618 USB Bootloader");
    config.serial_number = Some("BL618-BOOT");
    config.max_power = 100;
    config.max_packet_size_0 = 64;

    let mut config_descriptor = [0; 256];
    let mut bos_descriptor = [0; 256];
    let mut control_buf = [0; 64];
    let mut state = State::new();

    let mut builder = Builder::new(
        driver,
        config,
        &mut config_descriptor,
        &mut bos_descriptor,
        &mut [],
        &mut control_buf,
    );

    let mut class = CdcAcmClass::new(&mut builder, &mut state, 512);
    let mut usb = builder.build();

    let mut flash_cfg = [0u8; 84];
    let mut jedec_id = 0u32;

    let usb_fut = usb.run();
    let proto_fut = async {
        let mut reader = CdcReader::new();
        let mut hdr = [0u8; 20];
        loop {
            class.wait_connection().await;
            reader.reset();
            while reader.read_exact(&mut class, &mut hdr).await.is_ok() {
                if hdr[0..4] != MAGIC_REQ {
                    let _ = send_reply(&mut class, MAGIC_ERR, ERR_BAD_CMD, 0, 0).await;
                    continue;
                }
                let cmd = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
                let arg0 = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
                let arg1 = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]);
                let arg2 = u32::from_le_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]);

                match cmd {
                    CMD_PING => {
                        if !running_from_xip() && jedec_id == 0 {
                            jedec_id = flash_identify(&mut flash_cfg);
                        }
                        let flags = u32::from(running_from_xip())
                            | (u32::from(jedec_id != 0) << 1);
                        let max_len = ram_stage_limit() - ram_stage_base();
                        let _ = send_reply(&mut class, MAGIC_OK, flags, jedec_id, max_len).await;
                    }
                    CMD_LOAD_RAM => {
                        let addr = arg0;
                        let len = arg1;
                        let want_crc = arg2;
                        let base = ram_stage_base();
                        let limit = ram_stage_limit();
                        let end = addr.checked_add(len);
                        if (addr & 3) != 0
                            || addr < base
                            || len == 0
                            || end.is_none_or(|e| e > limit)
                        {
                            let _ = send_reply(&mut class, MAGIC_ERR, ERR_BAD_RANGE, addr, len)
                                .await;
                            continue;
                        }
                        if reader
                            .read_exact_to_ptr(&mut class, addr, len as usize)
                            .await
                            .is_err()
                        {
                            break;
                        }
                        let slice = unsafe {
                            core::slice::from_raw_parts(addr as *const u8, len as usize)
                        };
                        let actual = crc32(slice);
                        if actual != want_crc {
                            let _ = send_reply(
                                &mut class,
                                MAGIC_ERR,
                                ERR_CRC_MISMATCH,
                                actual,
                                want_crc,
                            )
                            .await;
                            continue;
                        }
                        let _ = send_reply(&mut class, MAGIC_OK, actual, addr, len).await;
                        Timer::after_millis(30).await;
                        jump_to_ram(addr);
                    }
                    CMD_FLASH => {
                        if running_from_xip() {
                            let _ = send_reply(&mut class, MAGIC_ERR, ERR_XIP_MODE, 0, 0).await;
                            continue;
                        }
                        let offset = arg0;
                        let len = arg1;
                        let want_crc = arg2;
                        let base = ram_stage_base();
                        let max_len = ram_stage_limit() - base;
                        if (offset & 4095) != 0
                            || len == 0
                            || len > max_len
                            || offset.checked_add(len).is_none()
                        {
                            let _ =
                                send_reply(&mut class, MAGIC_ERR, ERR_BAD_RANGE, offset, len)
                                    .await;
                            continue;
                        }
                        if reader
                            .read_exact_to_ptr(&mut class, base, len as usize)
                            .await
                            .is_err()
                        {
                            break;
                        }
                        let slice = unsafe {
                            core::slice::from_raw_parts(base as *const u8, len as usize)
                        };
                        let actual = crc32(slice);
                        if actual != want_crc {
                            let _ = send_reply(
                                &mut class,
                                MAGIC_ERR,
                                ERR_CRC_MISMATCH,
                                actual,
                                want_crc,
                            )
                            .await;
                            continue;
                        }
                        if jedec_id == 0 {
                            jedec_id = flash_identify(&mut flash_cfg);
                        }
                        if jedec_id == 0 {
                            let _ =
                                send_reply(&mut class, MAGIC_ERR, ERR_FLASH_IDENT, 0, 0).await;
                            continue;
                        }
                        match flash_program_and_verify(&mut flash_cfg, offset, slice, want_crc) {
                            Ok(vcrc) => {
                                let _ =
                                    send_reply(&mut class, MAGIC_OK, vcrc, jedec_id, len).await;
                            }
                            Err(code) => {
                                let _ =
                                    send_reply(&mut class, MAGIC_ERR, code, jedec_id, 0).await;
                            }
                        }
                    }
                    CMD_REBOOT => {
                        let _ = send_reply(&mut class, MAGIC_OK, 0, 0, 0).await;
                        Timer::after_millis(30).await;
                        sw_system_reset();
                    }
                    _ => {
                        let _ = send_reply(&mut class, MAGIC_ERR, ERR_BAD_CMD, cmd, 0).await;
                    }
                }
            }
        }
    };

    join(usb_fut, proto_fut).await;
}

#[riscv_rt::entry]
fn main() -> ! {
    let p = bl_hal::init(bl_hal::Config::default());
    EXECUTOR.init(Executor::new()).run(|spawner| {
        spawner.spawn(boot_task(p).unwrap());
    });
}
