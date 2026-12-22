use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use sha2::{Digest, Sha256};

const BY_ID_DIR: &str = "/dev/serial/by-id";
const BY_ID_PREFIX: &str = "usb-bl-hal_BL618_USB_Bootloader";

const MAGIC_REQ: [u8; 4] = *b"BLBT";
const MAGIC_OK: [u8; 4] = *b"BLOK";

const CMD_PING: u32 = 1;
const CMD_LOAD_RAM: u32 = 2;
const CMD_FLASH: u32 = 3;
const CMD_REBOOT: u32 = 4;

#[derive(Parser)]
#[command(
    name = "bl-usb-load",
    about = "BL618 USB CDC-ACM bootloader host CLI and cargo runner"
)]
struct Cli {
    /// Explicit /dev/ttyACM* path (auto-detected via /dev/serial/by-id if omitted).
    #[arg(long, global = true)]
    port: Option<PathBuf>,

    /// Seconds to wait for the USB bootloader port to appear.
    #[arg(long, global = true, default_value_t = 5.0)]
    wait: f64,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Ping the bootloader and report mode, JEDEC ID, and max RAM staging size.
    Ping,
    /// Load an ELF or raw binary into OCRAM and jump to it.
    Load {
        /// Path to ELF or raw .bin image.
        image: PathBuf,
        /// Target OCRAM address.
        #[arg(long, default_value = "0x62fc0400", value_parser = parse_u32)]
        addr: u32,
        /// Optional UART serial port to capture after jumping.
        #[arg(long)]
        uart: Option<PathBuf>,
        /// UART baud rate when --uart is set.
        #[arg(long, default_value_t = 115_200)]
        baud: u32,
        /// Seconds to capture UART output when --uart is set.
        #[arg(long, default_value_t = 3.0)]
        uart_secs: f64,
    },
    /// Program SPI NOR flash (requires bootloader in RAM mode).
    Flash {
        /// XIP ELF or raw .bin image (auto-packed with 4 KiB BL616 bootheader unless --raw).
        image: PathBuf,
        /// 4 KiB-aligned flash offset.
        #[arg(long, default_value = "0x0", value_parser = parse_u32)]
        offset: u32,
        /// Write raw bytes without prepending a BL616 flash bootheader.
        #[arg(long)]
        raw: bool,
    },
    /// Pack an XIP ELF or .bin with a SHA-256 BL616 flash bootheader.
    PackFlash { image: PathBuf, out: PathBuf },
    /// Trigger a software power-on reset (`GLB_SW_POR_Reset`).
    Reboot,
}

fn parse_u32(s: &str) -> Result<u32, String> {
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).map_err(|e| e.to_string())
    } else {
        s.parse::<u32>().map_err(|e| e.to_string())
    }
}

fn crc32(data: &[u8]) -> u32 {
    crc32fast::hash(data)
}

fn build_bl616_bootheader(img_len: u32, img_hash: &[u8; 32]) -> [u8; 256] {
    let mut hdr = [0u8; 256];
    hdr[0x00..0x04].copy_from_slice(&0x504E_4642u32.to_le_bytes()); // "BFNP"
    hdr[0x04..0x08].copy_from_slice(&0x0000_0001u32.to_le_bytes());

    // boot_flash_cfg_t (matches bouffalo_sdk fw_header.c, ioMode = 0x11 DO + unwrap)
    hdr[0x08..0x0C].copy_from_slice(&0x4746_4346u32.to_le_bytes()); // "FCFG"
    let f = &mut hdr[0x0C..0x60]; // 84 bytes
    let prefix: [u8; 14] = [
        0x11, 0x00, 0x01, 0x01, 0x66, 0x99, 0xFF, 0x03, 0x9F, 0x00, 0xB7, 0xE9, 0x04, 0x00,
    ];
    f[0..14].copy_from_slice(&prefix);
    f[14..16].copy_from_slice(&0x0100u16.to_le_bytes()); // pageSize
    let mid: [u8; 56] = [
        0xC7, 0x20, 0x52, 0xD8, 0x06, 0x02, 0x32, 0x00, // erase/prog cmds
        0x0B, 0x01, 0x0B, 0x01, 0x3B, 0x01, 0xBB, 0x00, // fast/dual read
        0x6B, 0x01, 0xEB, 0x02, 0xEB, 0x02, 0x02, 0x50, // quad read/prog
        0x00, 0x01, 0x00, 0x01, 0x01, 0x00, 0x02, 0x01, // status reg bits
        0x02, 0x01, 0xAB, 0x01, // qe/pd/busy
        0x05, 0x35, 0x00, 0x00, // readRegCmd[4]
        0x01, 0x01, 0x00, 0x00, // writeRegCmd[4]
        0x38, 0xFF, 0x20, 0xF0, // qpi/cread
        0x77, 0x03, 0x02, 0x40, // burstWrap
        0x77, 0x03, 0x02, 0xF0, // deBurstWrap
    ];
    f[16..72].copy_from_slice(&mid);
    f[72..74].copy_from_slice(&300u16.to_le_bytes());
    f[74..76].copy_from_slice(&1200u16.to_le_bytes());
    f[76..78].copy_from_slice(&1200u16.to_le_bytes());
    f[78..80].copy_from_slice(&50u16.to_le_bytes());
    f[80..82].copy_from_slice(&30000u16.to_le_bytes());
    f[82] = 20; // pdDelay
    f[83] = 0; // qeData
    let f_crc = crc32(&hdr[0x0C..0x60]);
    hdr[0x60..0x64].copy_from_slice(&f_crc.to_le_bytes());

    // boot_clk_cfg_t
    hdr[0x64..0x68].copy_from_slice(&0x4746_4350u32.to_le_bytes()); // "PCFG"
    let clk: [u8; 12] = [
        0x07, 0x05, 0x00, 0x00, 0x03, 0x02, 0x01, 0x01, 0x00, 0x01, 0x00, 0x00,
    ];
    hdr[0x68..0x74].copy_from_slice(&clk);
    let c_crc = crc32(&hdr[0x68..0x74]);
    hdr[0x74..0x78].copy_from_slice(&c_crc.to_le_bytes());

    // boot_basic_cfg_t (no_segment=1, crc_ignore=0, hash_ignore=0, real SHA-256)
    let basic_flags: u32 = (1 << 8)
        | (1 << 18)
        | (1 << 19)
        | (1 << 22)
        | (1 << 23)
        | (9 << 25)
        | (1 << 29)
        | (1 << 30);
    hdr[0x78..0x7C].copy_from_slice(&basic_flags.to_le_bytes());
    hdr[0x7C..0x80].copy_from_slice(&0x0000_1000u32.to_le_bytes()); // group_image_offset
    hdr[0x80..0x84].copy_from_slice(&0u32.to_le_bytes());
    hdr[0x84..0x88].copy_from_slice(&img_len.to_le_bytes());
    hdr[0x88..0xA8].copy_from_slice(img_hash);

    // boot_cpu_cfg_t
    hdr[0xA8] = 1; // config_enable
    hdr[0xB0..0xB4].copy_from_slice(&0xA000_0000u32.to_le_bytes());

    // patch_on_read[0]
    hdr[0xC8..0xCC].copy_from_slice(&0x2000_0548u32.to_le_bytes());
    hdr[0xCC..0xD0].copy_from_slice(&0x0100_0000u32.to_le_bytes());

    let h_crc = crc32(&hdr[0x00..0xFC]);
    hdr[0xFC..0x100].copy_from_slice(&h_crc.to_le_bytes());
    hdr
}

fn pack_flash_image(mut xip_bin: Vec<u8>) -> Vec<u8> {
    let rem = xip_bin.len() % 16;
    if rem != 0 {
        xip_bin.resize(xip_bin.len() + (16 - rem), 0xFF);
    }
    let hash: [u8; 32] = Sha256::digest(&xip_bin).into();
    let hdr = build_bl616_bootheader(xip_bin.len() as u32, &hash);
    let mut out = Vec::with_capacity(0x1000 + xip_bin.len());
    out.extend_from_slice(&hdr);
    out.resize(0x1000, 0xFF);
    out.extend_from_slice(&xip_bin);
    out
}

/// XIP flash is mapped at this address; the bootheader jumps here.
const XIP_ENTRY: u32 = 0xA000_0000;

/// Load an image for the flash bootheader. An ELF must be linked for XIP: packing a RAM-linked
/// ELF would write an image that the BootROM jumps into at the wrong address.
fn load_xip_binary(path: &Path) -> io::Result<Vec<u8>> {
    let data = fs::read(path)?;
    if data.starts_with(b"\x7fELF") {
        // ELF32 little-endian: EI_CLASS = 1 at 0x04, e_entry at 0x18.
        let entry = (data.len() >= 0x1C && data[4] == 1)
            .then(|| u32::from_le_bytes([data[0x18], data[0x19], data[0x1A], data[0x1B]]));
        if entry != Some(XIP_ENTRY) {
            let entry = entry.map_or_else(|| "unknown".into(), |e| format!("{e:#010x}"));
            return Err(io::Error::other(format!(
                "{} is not an XIP image: entry {entry}, expected {XIP_ENTRY:#010x}; \
                 build the flash layout, or pass --raw for data",
                path.display()
            )));
        }
    }
    load_binary(path)
}

fn load_binary(path: &Path) -> io::Result<Vec<u8>> {
    let data = fs::read(path)?;
    if data.starts_with(b"\x7fELF") {
        let tmp = std::env::temp_dir().join(format!("bl-usb-load-{}.bin", std::process::id()));
        let status = Command::new("llvm-objcopy")
            .args(["-O", "binary"])
            .arg(path)
            .arg(&tmp)
            .status()?;
        if !status.success() {
            return Err(io::Error::other("llvm-objcopy failed"));
        }
        let bin = fs::read(&tmp)?;
        let _ = fs::remove_file(&tmp);
        Ok(bin)
    } else {
        Ok(data)
    }
}

fn find_port(explicit: Option<&Path>, wait_secs: f64) -> io::Result<PathBuf> {
    let deadline = Instant::now() + Duration::from_secs_f64(wait_secs.max(0.0));
    loop {
        if let Some(p) = explicit {
            if p.exists() {
                return Ok(p.to_path_buf());
            }
        } else if let Ok(entries) = fs::read_dir(BY_ID_DIR) {
            let mut matches: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with(BY_ID_PREFIX))
                })
                .collect();
            matches.sort();
            if let Some(first) = matches.into_iter().next() {
                return Ok(first);
            }
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("bootloader USB port not found (looked for {BY_ID_DIR}/{BY_ID_PREFIX}*)"),
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn open_raw_serial(path: &Path, baud: Option<u32>, nonblock: bool) -> io::Result<OwnedFd> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let cpath = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid path"))?;
    let mut flags = libc::O_RDWR | libc::O_NOCTTY;
    if nonblock {
        flags |= libc::O_NONBLOCK;
    }
    let raw = unsafe { libc::open(cpath.as_ptr(), flags) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };

    let mut term: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd.as_raw_fd(), &mut term) } != 0 {
        return Err(io::Error::last_os_error());
    }
    unsafe { libc::cfmakeraw(&mut term) };
    term.c_cflag |= libc::CS8 | libc::CREAD | libc::CLOCAL;
    if let Some(b) = baud {
        let speed = match b {
            115_200 => libc::B115200,
            230_400 => libc::B230400,
            460_800 => libc::B460800,
            921_600 => libc::B921600,
            2_000_000 => libc::B2000000,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unsupported baud {b}"),
                ));
            }
        };
        unsafe {
            libc::cfsetispeed(&mut term, speed);
            libc::cfsetospeed(&mut term, speed);
        }
    }
    term.c_cc[libc::VMIN] = if nonblock { 0 } else { 1 };
    term.c_cc[libc::VTIME] = 0;
    if unsafe { libc::tcsetattr(fd.as_raw_fd(), libc::TCSANOW, &term) } != 0 {
        return Err(io::Error::last_os_error());
    }
    unsafe { libc::tcflush(fd.as_raw_fd(), libc::TCIOFLUSH) };
    Ok(fd)
}

fn write_all_fd(fd: &OwnedFd, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        let chunk = data.len().min(4096);
        let n = unsafe { libc::write(fd.as_raw_fd(), data.as_ptr().cast(), chunk) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        data = &data[n as usize..];
    }
    Ok(())
}

fn read_exact_timeout(fd: &OwnedFd, dst: &mut [u8], timeout: Duration) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    let mut off = 0usize;
    while off < dst.len() {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("timed out reading {} bytes (got {off})", dst.len()),
            ));
        }
        let mut pfd = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = rem.as_millis().min(i32::MAX as u128) as i32;
        let rc = unsafe { libc::poll(&mut pfd, 1, ms) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if rc == 0 {
            continue;
        }
        let n = unsafe {
            libc::read(
                fd.as_raw_fd(),
                dst[off..].as_mut_ptr().cast(),
                dst.len() - off,
            )
        };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "USB CDC closed",
            ));
        }
        off += n as usize;
    }
    Ok(())
}

fn send_cmd(
    fd: &OwnedFd,
    cmd: u32,
    arg0: u32,
    arg1: u32,
    arg2: u32,
    payload: &[u8],
) -> io::Result<([u8; 4], u32, u32, u32)> {
    let mut hdr = [0u8; 20];
    hdr[0..4].copy_from_slice(&MAGIC_REQ);
    hdr[4..8].copy_from_slice(&cmd.to_le_bytes());
    hdr[8..12].copy_from_slice(&arg0.to_le_bytes());
    hdr[12..16].copy_from_slice(&arg1.to_le_bytes());
    hdr[16..20].copy_from_slice(&arg2.to_le_bytes());
    write_all_fd(fd, &hdr)?;
    if !payload.is_empty() {
        write_all_fd(fd, payload)?;
    }
    let mut resp = [0u8; 16];
    read_exact_timeout(fd, &mut resp, Duration::from_secs(30))?;
    let magic = [resp[0], resp[1], resp[2], resp[3]];
    let v0 = u32::from_le_bytes([resp[4], resp[5], resp[6], resp[7]]);
    let v1 = u32::from_le_bytes([resp[8], resp[9], resp[10], resp[11]]);
    let v2 = u32::from_le_bytes([resp[12], resp[13], resp[14], resp[15]]);
    Ok((magic, v0, v1, v2))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    if let Cmd::PackFlash { image, out } = cli.cmd {
        let raw = load_xip_binary(&image)?;
        let raw_len = raw.len();
        let packed = pack_flash_image(raw);
        fs::write(&out, &packed)?;
        println!(
            "Packed {raw_len} bytes -> {} ({} bytes, crc32=0x{:08x})",
            out.display(),
            packed.len(),
            crc32(&packed)
        );
        return Ok(());
    }

    let port = find_port(cli.port.as_deref(), cli.wait)?;
    let fd = open_raw_serial(&port, None, false)?;

    match cli.cmd {
        Cmd::Ping => {
            let (magic, flags, jedec, max_len) = send_cmd(&fd, CMD_PING, 0, 0, 0, &[])?;
            if magic != MAGIC_OK {
                return Err(format!("PING failed: {magic:?} err={flags:#x}").into());
            }
            let mode = if (flags & 1) != 0 { "XIP" } else { "RAM" };
            println!(
                "BL618-USB-BOOT OK: mode={mode} jedec=0x{jedec:06x} max_len={max_len} port={}",
                port.display()
            );
        }
        Cmd::Load {
            image,
            addr,
            uart,
            baud,
            uart_secs,
        } => {
            let uart_fd = match &uart {
                Some(p) => Some(open_raw_serial(p, Some(baud), true)?),
                None => None,
            };
            let data = load_binary(&image)?;
            let c = crc32(&data);
            let t0 = Instant::now();
            let (magic, v0, v1, v2) =
                send_cmd(&fd, CMD_LOAD_RAM, addr, data.len() as u32, c, &data)?;
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            if magic != MAGIC_OK {
                return Err(
                    format!("LOAD failed: {magic:?} err={v0} v1={v1:#x} v2={v2:#x}").into(),
                );
            }
            println!(
                "Loaded {} bytes to 0x{addr:08x} in {dt:.1} ms (crc32=0x{v0:08x}), jumping!",
                data.len()
            );
            drop(fd);
            if let Some(ufd) = uart_fd {
                let mut f = fs::File::from(ufd);
                let deadline = Instant::now() + Duration::from_secs_f64(uart_secs.max(0.0));
                let mut buf = [0u8; 4096];
                let mut stdout = io::stdout().lock();
                while Instant::now() < deadline {
                    let mut pfd = libc::pollfd {
                        fd: f.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    let rc = unsafe { libc::poll(&mut pfd, 1, 50) };
                    if rc > 0 {
                        match f.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                stdout.write_all(&buf[..n])?;
                                stdout.flush()?;
                            }
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                            Err(e) => return Err(e.into()),
                        }
                    }
                }
            }
        }
        Cmd::Flash { image, offset, raw } => {
            let data = if raw {
                load_binary(&image)?
            } else {
                pack_flash_image(load_xip_binary(&image)?)
            };
            let c = crc32(&data);
            let t0 = Instant::now();
            let (magic, v0, v1, _) = send_cmd(&fd, CMD_FLASH, offset, data.len() as u32, c, &data)?;
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            if magic != MAGIC_OK {
                return Err(format!("FLASH failed: {magic:?} err={v0} jedec=0x{v1:06x}").into());
            }
            println!(
                "Flashed & verified {} bytes at 0x{offset:06x} in {dt:.1} ms (jedec=0x{v1:06x}, crc32=0x{v0:08x})",
                data.len()
            );
        }
        Cmd::Reboot => {
            let (magic, v0, _, _) = send_cmd(&fd, CMD_REBOOT, 0, 0, 0, &[])?;
            if magic != MAGIC_OK {
                return Err(format!("REBOOT failed: {magic:?} {v0}").into());
            }
            println!("Rebooting BL618...");
        }
        Cmd::PackFlash { .. } => unreachable!(),
    }

    Ok(())
}
