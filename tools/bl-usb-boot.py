#!/usr/bin/env python3
"""Host tool for bl618-usb-boot (USB CDC-ACM RAM loader and SPI flasher)."""

import argparse
import glob
import hashlib
import os
import struct
import subprocess
import sys
import tempfile
import termios
import time
import zlib

DEFAULT_GLOB = "/dev/serial/by-id/usb-bl-hal_BL618_USB_Bootloader*"
MAGIC_REQ = b"BLBT"
MAGIC_OK = b"BLOK"
MAGIC_ERR = b"BERR"

CMD_PING = 1
CMD_LOAD_RAM = 2
CMD_FLASH = 3
CMD_REBOOT = 4


def crc32(data: bytes) -> int:
    return zlib.crc32(data) & 0xFFFFFFFF


def build_bl616_bootheader(img_len: int, img_hash: bytes) -> bytes:
    """Build a 256-byte BL616/BL618 flash bootheader (matches bouffalo_sdk fw_header.c)."""
    # spi_flash_cfg_t: 84 bytes, dual-output unwrap (ioMode = 0x11, matches bouffalo_sdk fw_header.c)
    flash_cfg = struct.pack(
        "<14BH40B4B4B8B5H2B",
        0x11,  # ioMode: 0x11 = DO (dual output) + unwrap (matches bouffalo_sdk fw_header.c)
        0x00,  # cReadSupport
        0x01,  # clkDelay
        0x01,  # clkInvert
        0x66,  # resetEnCmd
        0x99,  # resetCmd
        0xFF,  # resetCreadCmd
        0x03,  # resetCreadCmdSize
        0x9F,  # jedecIdCmd
        0x00,  # jedecIdCmdDmyClk
        0xB7,  # enter32BitsAddrCmd
        0xE9,  # exit32BitsAddrCmd
        0x04,  # sectorSize (*1024)
        0x00,  # mid
        0x0100,  # pageSize (u16)
        0xC7,  # chipEraseCmd
        0x20,  # sectorEraseCmd
        0x52,  # blk32EraseCmd
        0xD8,  # blk64EraseCmd
        0x06,  # writeEnableCmd
        0x02,  # pageProgramCmd
        0x32,  # qpageProgramCmd
        0x00,  # qppAddrMode
        0x0B,  # fastReadCmd
        0x01,  # frDmyClk
        0x0B,  # qpiFastReadCmd
        0x01,  # qpiFrDmyClk
        0x3B,  # fastReadDoCmd
        0x01,  # frDoDmyClk
        0xBB,  # fastReadDioCmd
        0x00,  # frDioDmyClk
        0x6B,  # fastReadQoCmd
        0x01,  # frQoDmyClk
        0xEB,  # fastReadQioCmd
        0x02,  # frQioDmyClk
        0xEB,  # qpiFastReadQioCmd
        0x02,  # qpiFrQioDmyClk
        0x02,  # qpiPageProgramCmd
        0x50,  # writeVregEnableCmd
        0x00,  # wrEnableIndex
        0x01,  # qeIndex
        0x00,  # busyIndex
        0x01,  # wrEnableBit
        0x01,  # qeBit
        0x00,  # busyBit
        0x02,  # wrEnableWriteRegLen
        0x01,  # wrEnableReadRegLen
        0x02,  # qeWriteRegLen
        0x01,  # qeReadRegLen
        0xAB,  # releasePowerDown
        0x01,  # busyReadRegLen
        0x05, 0x35, 0x00, 0x00,  # readRegCmd[4]
        0x01, 0x01, 0x00, 0x00,  # writeRegCmd[4]
        0x38,  # enterQpi
        0xFF,  # exitQpi
        0x20,  # cReadMode
        0xF0,  # cRExit
        0x77,  # burstWrapCmd
        0x03,  # burstWrapCmdDmyClk
        0x02,  # burstWrapDataMode
        0x40,  # burstWrapData
        0x77,  # deBurstWrapCmd
        0x03,  # deBurstWrapCmdDmyClk
        0x02,  # deBurstWrapDataMode
        0xF0,  # deBurstWrapData
        300,   # timeEsector
        1200,  # timeE32k
        1200,  # timeE64k
        50,    # timePagePgm
        30000, # timeCe
        20,    # pdDelay
        0,     # qeData
    )
    assert len(flash_cfg) == 84, f"unexpected spi_flash_cfg_t size {len(flash_cfg)}"
    boot_flash_cfg = struct.pack("<I", 0x47464346) + flash_cfg + struct.pack("<I", crc32(flash_cfg))

    # sys_clk_cfg_t: 12 bytes
    clk_cfg = struct.pack(
        "<12B",
        0x07,  # xtal_type: 7 = auto-detect (matches bouffalo_sdk fw_header.c)
        0x05,  # mcu_clk: 5 = wifipll_320M
        0x00,  # mcu_clk_div
        0x00,  # mcu_bclk_div
        0x03,  # mcu_pbclk_div
        0x02,  # emi_clk
        0x01,  # emi_clk_div
        0x01,  # flash_clk_type: 1 = xtal (40 MHz)
        0x00,  # flash_clk_div
        0x01,  # wifipll_pu
        0x00,  # aupll_pu
        0x00,  # rsvd0
    )
    assert len(clk_cfg) == 12
    boot_clk_cfg = struct.pack("<I", 0x47464350) + clk_cfg + struct.pack("<I", crc32(clk_cfg))

    # boot_basic_cfg_t flags (crc_ignore=0, hash_ignore=0 with real SHA-256)
    basic_flags = (
        (1 << 8)   # no_segment
        | (1 << 18)  # power_on_mm
        | (1 << 19)  # em_sel = 1
        | (1 << 22)  # cmds_en
        | (1 << 23)  # cmds_wrap_mode = 1
        | (9 << 25)  # cmds_wrap_len = 9
        | (1 << 29)  # icache_invalid
        | (1 << 30)  # dcache_invalid
    )
    basic_cfg = struct.pack(
        "<4I32s",
        basic_flags,
        0x00001000,  # group_image_offset
        0x00000000,  # aes_region_len
        img_len,     # img_len_cnt
        img_hash,
    )

    # boot_cpu_cfg_t: 16 bytes
    cpu_cfg = struct.pack(
        "<4B3I",
        0x01,        # config_enable
        0x00,        # halt_cpu
        0x00,        # cache flags
        0x00,        # rsvd
        0x00000000,  # image_address_offset
        0xA0000000,  # rsvd1 (XIP entry base)
        0x00000000,  # msp_val
    )

    # boot2_pt_table_0/1, flash_cfg_table_addr/len, rsvd0[6], rsvd1[6], rsvd
    tail = struct.pack(
        "<4I6I6II",
        0, 0, 0, 0,
        0x20000548, 0x01000000, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0,
        0,
    )

    body = struct.pack("<II", 0x504E4642, 0x00000001) + boot_flash_cfg + boot_clk_cfg + basic_cfg + cpu_cfg + tail
    assert len(body) == 252, f"unexpected header body size {len(body)}"
    return body + struct.pack("<I", crc32(body))


def pack_flash_image(xip_bin: bytes) -> bytes:
    if len(xip_bin) % 16 != 0:
        xip_bin = xip_bin + b"\xff" * (16 - (len(xip_bin) % 16))
    img_hash = hashlib.sha256(xip_bin).digest()
    hdr = build_bl616_bootheader(len(xip_bin), img_hash)
    return hdr + b"\xff" * (0x1000 - len(hdr)) + xip_bin


def load_binary(path: str) -> bytes:
    with open(path, "rb") as f:
        data = f.read()
    if data[:4] == b"\x7fELF":
        with tempfile.NamedTemporaryFile(suffix=".bin", delete=False) as tf:
            tmp_path = tf.name
        try:
            subprocess.run(["llvm-objcopy", "-O", "binary", path, tmp_path], check=True)
            with open(tmp_path, "rb") as f:
                return f.read()
        finally:
            if os.path.exists(tmp_path):
                os.unlink(tmp_path)
    return data


def find_port(port: str | None, wait_secs: float) -> str:
    deadline = time.monotonic() + wait_secs
    while True:
        if port:
            if os.path.exists(port):
                return port
        else:
            matches = sorted(glob.glob(DEFAULT_GLOB))
            if matches:
                return matches[0]
        if time.monotonic() >= deadline:
            raise SystemExit(f"bootloader USB port not found (searched {port or DEFAULT_GLOB})")
        time.sleep(0.05)


def open_raw_serial(path: str) -> int:
    fd = os.open(path, os.O_RDWR | os.O_NOCTTY)
    attrs = termios.tcgetattr(fd)
    attrs[0] = 0
    attrs[1] = 0
    attrs[2] = termios.CS8 | termios.CREAD | termios.CLOCAL
    attrs[3] = 0
    attrs[6][termios.VMIN] = 1
    attrs[6][termios.VTIME] = 0
    termios.tcsetattr(fd, termios.TCSANOW, attrs)
    termios.tcflush(fd, termios.TCIOFLUSH)
    return fd


def write_all(fd: int, data: bytes) -> None:
    view = memoryview(data)
    off = 0
    while off < len(view):
        n = os.write(fd, view[off : off + 4096])
        off += n


def read_exact(fd: int, n: int, timeout: float = 10.0) -> bytes:
    import select

    out = bytearray()
    deadline = time.monotonic() + timeout
    while len(out) < n:
        rem = deadline - time.monotonic()
        if rem <= 0:
            raise TimeoutError(f"timed out reading {n} bytes (got {len(out)})")
        r, _, _ = select.select([fd], [], [], rem)
        if not r:
            continue
        chunk = os.read(fd, n - len(out))
        if not chunk:
            raise EOFError("USB CDC port closed")
        out.extend(chunk)
    return bytes(out)


def send_cmd(fd: int, cmd: int, arg0: int = 0, arg1: int = 0, arg2: int = 0, payload: bytes = b"") -> tuple[bytes, int, int, int]:
    hdr = struct.pack("<4s4I", MAGIC_REQ, cmd, arg0, arg1, arg2)
    write_all(fd, hdr)
    if payload:
        write_all(fd, payload)
    resp = read_exact(fd, 16, timeout=15.0)
    magic, v0, v1, v2 = struct.unpack("<4s3I", resp)
    return magic, v0, v1, v2


def main() -> None:
    ap = argparse.ArgumentParser(description="BL618 USB CDC-ACM bootloader host CLI")
    ap.add_argument("--port", help="Explicit /dev/ttyACM* path")
    ap.add_argument("--wait", type=float, default=5.0, help="Seconds to wait for USB bootloader")
    sub = ap.add_subparsers(dest="sub", required=True)

    sub.add_parser("ping")

    p_load = sub.add_parser("load")
    p_load.add_argument("image", help="ELF or raw .bin to load into OCRAM")
    p_load.add_argument("--addr", type=lambda s: int(s, 0), default=0x62FC0400)

    p_flash = sub.add_parser("flash")
    p_flash.add_argument("image", help="XIP ELF or .bin (auto-packed with BL616 bootheader unless --raw)")
    p_flash.add_argument("--offset", type=lambda s: int(s, 0), default=0x0)
    p_flash.add_argument("--raw", action="store_true", help="Write raw bytes without prepending bootheader")

    p_pack = sub.add_parser("pack-flash")
    p_pack.add_argument("image", help="XIP ELF or .bin")
    p_pack.add_argument("out", help="Output flash image with 4 KiB BL616 bootheader")

    sub.add_parser("reboot")

    args = ap.parse_args()

    if args.sub == "pack-flash":
        raw = load_binary(args.image)
        packed = pack_flash_image(raw)
        with open(args.out, "wb") as f:
            f.write(packed)
        print(f"Packed {len(raw)} bytes -> {args.out} ({len(packed)} bytes, crc32=0x{crc32(packed):08x})")
        return

    port = find_port(args.port, args.wait)
    fd = open_raw_serial(port)
    try:
        if args.sub == "ping":
            magic, flags, jedec, max_len = send_cmd(fd, CMD_PING)
            if magic != MAGIC_OK:
                raise SystemExit(f"PING failed: {magic!r} {flags:#x}")
            mode = "XIP" if (flags & 1) else "RAM"
            print(f"BL618-USB-BOOT OK: mode={mode} jedec=0x{jedec:06x} max_len={max_len} port={port}")
        elif args.sub == "load":
            data = load_binary(args.image)
            c = crc32(data)
            t0 = time.monotonic()
            magic, v0, v1, v2 = send_cmd(fd, CMD_LOAD_RAM, args.addr, len(data), c, data)
            dt = (time.monotonic() - t0) * 1000.0
            if magic != MAGIC_OK:
                raise SystemExit(f"LOAD failed: {magic!r} err={v0} v1={v1:#x} v2={v2:#x}")
            print(f"Loaded {len(data)} bytes to 0x{args.addr:08x} in {dt:.1f} ms (crc32=0x{v0:08x}), jumping!")
        elif args.sub == "flash":
            data = load_binary(args.image)
            if not args.raw:
                data = pack_flash_image(data)
            c = crc32(data)
            t0 = time.monotonic()
            magic, v0, v1, v2 = send_cmd(fd, CMD_FLASH, args.offset, len(data), c, data)
            dt = (time.monotonic() - t0) * 1000.0
            if magic != MAGIC_OK:
                raise SystemExit(f"FLASH failed: {magic!r} err={v0} jedec=0x{v1:06x}")
            print(f"Flashed & verified {len(data)} bytes at 0x{args.offset:06x} in {dt:.1f} ms (jedec=0x{v1:06x}, crc32=0x{v0:08x})")
        elif args.sub == "reboot":
            magic, v0, _, _ = send_cmd(fd, CMD_REBOOT)
            if magic != MAGIC_OK:
                raise SystemExit(f"REBOOT failed: {magic!r} {v0}")
            print("Rebooting BL618...")
    finally:
        os.close(fd)


if __name__ == "__main__":
    main()
