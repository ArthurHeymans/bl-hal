#![no_std]
#![no_main]

use core::fmt::Write as _;

#[cfg(feature = "ram-bootstrap")]
use bl_hal::Peri;
use bl_hal::bind_interrupts;
#[cfg(feature = "ram-bootstrap")]
use bl_hal::flash::Flash;
use bl_hal::interrupt::InterruptExt as _;
use bl_hal::pac;
use bl_hal::usb::{self, Driver};
use embassy_executor::Executor;
use embassy_futures::join::join;
use embassy_time::Timer;
use embassy_usb::class::cdc_acm::{CdcAcmClass, State};
use embassy_usb::{Builder, Config as UsbConfig};
#[cfg(feature = "ram-bootstrap")]
use embedded_storage::nor_flash::{NorFlash as _, ReadNorFlash as _};
use static_cell::StaticCell;

const MAGIC_REQ: [u8; 4] = *b"BLBT";
const MAGIC_OK: [u8; 4] = *b"BLOK";
const MAGIC_ERR: [u8; 4] = *b"BERR";

const CMD_PING: u32 = 1;
const CMD_LOAD_RAM: u32 = 2;
const CMD_FLASH: u32 = 3;
const CMD_REBOOT: u32 = 4;

// Reply error codes shared with tools/bl-usb-load. The XIP image and the RAM bootstrap
// each send a subset.
#[allow(dead_code)]
mod err {
    pub const ERR_BAD_CMD: u32 = 1;
    pub const ERR_BAD_RANGE: u32 = 2;
    pub const ERR_CRC_MISMATCH: u32 = 3;
    pub const ERR_FLASH_IDENT: u32 = 4;
    pub const ERR_FLASH_ERASE: u32 = 5;
    pub const ERR_FLASH_WRITE: u32 = 6;
    pub const ERR_FLASH_READ: u32 = 7;
    pub const ERR_FLASH_VERIFY: u32 = 8;
    pub const ERR_XIP_MODE: u32 = 9;
}
use err::*;

const ROM_APITABLE: *const usize = 0x9001_5800 as *const usize;
const ROM_API_GLB_SW_POR_RESET: usize = 118;

/// Layout chosen at build time (see build.rs): XIP from flash, or the one-time RAM bootstrap
/// that can program flash.
const RUNS_FROM_XIP: bool = !cfg!(feature = "ram-bootstrap");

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

unsafe extern "C" {
    // Upload staging window, defined by the layout script (flash.x or ram-bootstrap.x).
    static __bl_stage_start: u8;
    static __bl_stage_end: u8;
}

fn ram_stage_base() -> u32 {
    (&raw const __bl_stage_start) as usize as u32
}

fn ram_stage_limit() -> u32 {
    (&raw const __bl_stage_end) as usize as u32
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

/// Flash access in the RAM bootstrap. The XIP image never programs flash: it runs from it.
#[cfg(feature = "ram-bootstrap")]
enum FlashPort<'d> {
    Unprobed(Peri<'d, bl_hal::peripherals::FLASH>),
    Ready(Flash<'d>),
}

#[cfg(feature = "ram-bootstrap")]
impl<'d> FlashPort<'d> {
    /// The flash driver, probing again until the flash identifies.
    fn get(&mut self) -> Option<&mut Flash<'d>> {
        if let Self::Unprobed(peri) = self {
            // SAFETY: a failed probe drops its `Flash`, so at most one driver owns FLASH.
            if let Ok(flash) = Flash::new(unsafe { peri.clone_unchecked() }) {
                *self = Self::Ready(flash);
            }
        }
        match self {
            Self::Ready(flash) => Some(flash),
            Self::Unprobed(_) => None,
        }
    }
}

#[cfg(feature = "ram-bootstrap")]
fn flash_program_and_verify(
    flash: &mut Flash<'_>,
    offset: u32,
    src: &[u8],
    expected_crc: u32,
) -> Result<u32, u32> {
    let erase_end = offset + (src.len() as u32).next_multiple_of(Flash::ERASE_SIZE as u32);
    flash
        .erase(offset, erase_end)
        .map_err(|_| ERR_FLASH_ERASE)?;
    flash.write(offset, src).map_err(|_| ERR_FLASH_WRITE)?;

    let mut crc = 0xFFFF_FFFFu32;
    let mut buf = [0u8; 256];
    for (i, chunk) in src.chunks(buf.len()).enumerate() {
        let rbuf = &mut buf[..chunk.len()];
        flash
            .read(offset + (i * 256) as u32, rbuf)
            .map_err(|_| ERR_FLASH_READ)?;
        crc = crc32_update(crc, rbuf);
    }
    let actual = !crc;
    if actual != expected_crc {
        return Err(ERR_FLASH_VERIFY);
    }
    Ok(actual)
}

fn disconnect_usb_and_quiesce() {
    riscv::interrupt::disable();
    let usb = pac::USB;
    usb.dev_ctl().modify(|w| w.set_glint_en(false));
    usb.vdma_ctrl().modify(|w| w.set_en(false));
    usb.phy_tst().modify(|w| w.set_unplug(true));
    // Disconnect USB PHY cleanly so host sees disconnect immediately.
    pac::PDS.usb_phy_ctrl().modify(|w| {
        w.set_pu_usb20_psw(false);
        w.set_ponrst(false);
    });
    // Mask MTIME and USB in the CLIC and clear their CLIC pending bits; the loaded image
    // reinitializes both peripherals before unmasking them.
    for irq in [pac::Interrupt::MTIME, pac::Interrupt::USB] {
        irq.disable();
        irq.unpend();
    }
}

fn jump_to_ram(entry: u32) -> ! {
    use xuantie_riscv::asm::{dcache_ciall, icache_iall};
    use xuantie_riscv::register::mhcr;

    disconnect_usb_and_quiesce();
    unsafe {
        // Write back and invalidate the D-cache, then turn it off so the loaded image starts
        // like a BootROM RAM boot. Drop stale instructions before jumping.
        dcache_ciall();
        riscv::asm::fence();
        mhcr::clear_de();
        icache_iall();
        riscv::asm::fence_i();
        let start: extern "C" fn() -> ! = core::mem::transmute(entry as usize);
        start()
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

    #[cfg(feature = "ram-bootstrap")]
    let mut flash = FlashPort::Unprobed(p.FLASH);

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
                        #[cfg(feature = "ram-bootstrap")]
                        let jedec_id = flash.get().map_or(0, |f| f.jedec_id());
                        #[cfg(not(feature = "ram-bootstrap"))]
                        let jedec_id = 0;
                        let flags = u32::from(RUNS_FROM_XIP) | (u32::from(jedec_id != 0) << 1);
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
                            let _ =
                                send_reply(&mut class, MAGIC_ERR, ERR_BAD_RANGE, addr, len).await;
                            continue;
                        }
                        if reader
                            .read_exact_to_ptr(&mut class, addr, len as usize)
                            .await
                            .is_err()
                        {
                            break;
                        }
                        let slice =
                            unsafe { core::slice::from_raw_parts(addr as *const u8, len as usize) };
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
                    #[cfg(not(feature = "ram-bootstrap"))]
                    CMD_FLASH => {
                        let _ = send_reply(&mut class, MAGIC_ERR, ERR_XIP_MODE, 0, 0).await;
                    }
                    #[cfg(feature = "ram-bootstrap")]
                    CMD_FLASH => {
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
                                send_reply(&mut class, MAGIC_ERR, ERR_BAD_RANGE, offset, len).await;
                            continue;
                        }
                        if reader
                            .read_exact_to_ptr(&mut class, base, len as usize)
                            .await
                            .is_err()
                        {
                            break;
                        }
                        let slice =
                            unsafe { core::slice::from_raw_parts(base as *const u8, len as usize) };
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
                        let Some(flash) = flash.get() else {
                            let _ = send_reply(&mut class, MAGIC_ERR, ERR_FLASH_IDENT, 0, 0).await;
                            continue;
                        };
                        let jedec_id = flash.jedec_id();
                        match flash_program_and_verify(flash, offset, slice, want_crc) {
                            Ok(vcrc) => {
                                let _ = send_reply(&mut class, MAGIC_OK, vcrc, jedec_id, len).await;
                            }
                            Err(code) => {
                                let _ = send_reply(&mut class, MAGIC_ERR, code, jedec_id, 0).await;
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
