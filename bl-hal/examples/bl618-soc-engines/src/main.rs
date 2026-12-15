#![no_std]
#![no_main]

use core::fmt::Write as _;

use bl_hal::adc::{self, Adc, TsenMode};
use bl_hal::bind_interrupts;
use bl_hal::cks::{ByteOrder, Cks};
use bl_hal::dac::{self, Channel as DacChannel, Dac};
use bl_hal::efuse::Efuse;
use bl_hal::mjpeg::{self, FrameSize, Mjpeg, MjpegBuffer, PixelFormat, Quality};
use bl_hal::peripherals;
use bl_hal::pm::{self, BodMode, BodThreshold};
use bl_hal::uart::{self, Config as UartConfig, Uart};
use embassy_executor::Executor;
use embassy_time::Timer;
use embedded_io_async::Write as _;
use heapless::String;
use panic_halt as _;
use static_cell::{ConstStaticCell, StaticCell};

bind_interrupts!(struct Irqs {
    UART0 => uart::InterruptHandler<peripherals::UART0>;
    GPADC_DMA => adc::InterruptHandler;
    MJPEG => mjpeg::InterruptHandler;
});

static EXECUTOR: StaticCell<Executor> = StaticCell::new();

static YUYV_IN: ConstStaticCell<MjpegBuffer<2048>> = ConstStaticCell::new(MjpegBuffer::new());
static GRAY_IN: ConstStaticCell<MjpegBuffer<256>> = ConstStaticCell::new(MjpegBuffer::new());
static NV12_Y_IN: ConstStaticCell<MjpegBuffer<1024>> = ConstStaticCell::new(MjpegBuffer::new());
static NV12_UV_IN: ConstStaticCell<MjpegBuffer<512>> = ConstStaticCell::new(MjpegBuffer::new());
static JPEG_OUT: ConstStaticCell<MjpegBuffer<4096>> = ConstStaticCell::new(MjpegBuffer::new());

fn crc32_mjpeg_buf<const N: usize>(buf: &MjpegBuffer<N>, len: usize) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for i in 0..len {
        crc ^= u32::from(buf.read_byte(i));
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn check_jpeg_markers<const N: usize>(buf: &MjpegBuffer<N>, len: usize) -> bool {
    len >= 4
        && buf.read_byte(0) == 0xFF
        && buf.read_byte(1) == 0xD8
        && buf.read_byte(len - 2) == 0xFF
        && buf.read_byte(len - 1) == 0xD9
}

#[embassy_executor::task]
async fn soc_engines_task(p: bl_hal::Peripherals) {
    let mut console = Uart::new(
        p.UART0,
        p.P21,
        p.UART_MUX9,
        p.P22,
        p.UART_MUX10,
        Irqs,
        UartConfig::default(),
    )
    .unwrap();

    let mut line = String::<160>::new();
    let xclk = bl_hal::clocks::clocks().xclk_hz;
    let _ = writeln!(
        line,
        "=== bl-hal BL616/BL618 on-chip SoC engines selftest (XCLK {xclk} Hz) ===\r"
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    // 1. MJPEG hardware encoder: 32x32 YUYV422 (blocking + async), 16x16 Gray (async), 32x32 NV12 (async)
    let yuyv_in = YUYV_IN.take();
    let gray_in = GRAY_IN.take();
    let nv12_y = NV12_Y_IN.take();
    let nv12_uv = NV12_UV_IN.take();
    let jpeg_out = JPEG_OUT.take();

    // Synthetic 32x32 YUYV422 color-bar + gradient test pattern.
    for y in 0..32usize {
        for x_pair in 0..16usize {
            let x0 = x_pair * 2;
            let y0 = ((x0 * 7 + y * 5) & 0xFF) as u8;
            let y1 = (((x0 + 1) * 7 + y * 5) & 0xFF) as u8;
            let u = if (x_pair / 4 + y / 8).is_multiple_of(2) {
                0x50
            } else {
                0xB0
            };
            let v = if (x_pair / 4).is_multiple_of(2) {
                0xC0
            } else {
                0x40
            };
            let off = (y * 32 + x0) * 2;
            yuyv_in.write_at(off, &[y0, u, y1, v]);
        }
    }

    let cfg_yuyv = mjpeg::Config {
        format: PixelFormat::Yuv422Yuyv,
        size: FrameSize::new(32, 32).unwrap(),
        quality: Quality::new(50).unwrap(),
    };
    let mut mjpeg = Mjpeg::new(p.MJPEG, Irqs, cfg_yuyv);

    jpeg_out.fill(0);
    let blk_res = mjpeg.blocking_encode_packed(yuyv_in, jpeg_out);
    let blk_crc = blk_res.map(|n| crc32_mjpeg_buf(jpeg_out, n)).unwrap_or(0);

    jpeg_out.fill(0);
    let async_res = mjpeg.encode_packed(yuyv_in, jpeg_out).await;
    let (async_len, async_crc, markers_ok) = match async_res {
        Ok(n) => (
            n,
            crc32_mjpeg_buf(jpeg_out, n),
            check_jpeg_markers(jpeg_out, n),
        ),
        Err(_) => (0, 0, false),
    };
    let yuyv_pass = blk_res == Ok(async_len)
        && async_len > 100
        && markers_ok
        && blk_crc == async_crc
        && async_crc != 0;

    line.clear();
    let _ = writeln!(
        line,
        "[1] MJPEG 32x32 YUYV422 (blk={:?} async={:?} soi_eoi={} crc32=0x{:08x}): {}\r",
        blk_res,
        async_res,
        markers_ok,
        async_crc,
        if yuyv_pass { "PASS" } else { "FAIL" }
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    // Print the encoded 32x32 YUYV422 JPEG hex dump so it can be decoded on the host.
    if yuyv_pass {
        let _ = console.write_all(b"MJPEG_HEX_BEGIN\r\n").await;
        for chunk_start in (0..async_len).step_by(32) {
            line.clear();
            let chunk_end = (chunk_start + 32).min(async_len);
            for i in chunk_start..chunk_end {
                let _ = write!(line, "{:02x}", jpeg_out.read_byte(i));
            }
            let _ = write!(line, "\r\n");
            let _ = console.write_all(line.as_bytes()).await;
        }
        let _ = console.write_all(b"MJPEG_HEX_END\r\n").await;
        let _ = console.flush().await;
    }

    // 2. MJPEG 16x16 Grayscale (async)
    for y in 0..16usize {
        for x in 0..16usize {
            let val = ((x * 16 + y * 16) / 2) as u8;
            gray_in.write_at(y * 16 + x, &[val]);
        }
    }
    mjpeg.reconfigure(mjpeg::Config {
        format: PixelFormat::Gray,
        size: FrameSize::new(16, 16).unwrap(),
        quality: Quality::new(75).unwrap(),
    });
    jpeg_out.fill(0);
    let gray_res = mjpeg.encode_packed(gray_in, jpeg_out).await;
    let (gray_markers, gray_crc) = match gray_res {
        Ok(n) => (check_jpeg_markers(jpeg_out, n), crc32_mjpeg_buf(jpeg_out, n)),
        Err(_) => (false, 0),
    };
    let gray_pass = matches!(gray_res, Ok(n) if n > 100) && gray_markers;
    line.clear();
    let _ = writeln!(
        line,
        "[2] MJPEG 16x16 GRAY async (res={:?} soi_eoi={} crc32=0x{:08x}): {}\r",
        gray_res,
        gray_markers,
        gray_crc,
        if gray_pass { "PASS" } else { "FAIL" }
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    // 3. MJPEG 32x32 NV12 semi-planar (async)
    for y in 0..32usize {
        for x in 0..32usize {
            nv12_y.write_at(y * 32 + x, &[((x * 8 + y * 4) & 0xFF) as u8]);
        }
    }
    for y in 0..16usize {
        for x in 0..16usize {
            let u = if (x + y).is_multiple_of(2) { 0x60 } else { 0xA0 };
            let v = if x < 8 { 0xB0 } else { 0x50 };
            nv12_uv.write_at((y * 16 + x) * 2, &[u, v]);
        }
    }
    mjpeg.reconfigure(mjpeg::Config {
        format: PixelFormat::Yuv420SpNv12,
        size: FrameSize::new(32, 32).unwrap(),
        quality: Quality::new(50).unwrap(),
    });
    jpeg_out.fill(0);
    let nv12_res = mjpeg.encode_semi_planar(nv12_y, nv12_uv, jpeg_out).await;
    let (nv12_markers, nv12_crc) = match nv12_res {
        Ok(n) => (check_jpeg_markers(jpeg_out, n), crc32_mjpeg_buf(jpeg_out, n)),
        Err(_) => (false, 0),
    };
    let nv12_pass = matches!(nv12_res, Ok(n) if n > 100) && nv12_markers;
    line.clear();
    let _ = writeln!(
        line,
        "[3] MJPEG 32x32 NV12 async (res={:?} soi_eoi={} crc32=0x{:08x}): {}\r",
        nv12_res,
        nv12_markers,
        nv12_crc,
        if nv12_pass { "PASS" } else { "FAIL" }
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    // 4. GPADC TSEN internal temperature sensor (blocking + async) + eFuse TSEN trim + VBAT restore
    let mut adc0 = Adc::new(p.GPADC, Irqs, adc::Config::default());
    {
        let efuse = Efuse::new(p.EFUSE);
        let dev_info = efuse.device_info();
        let trim = efuse.tsen_trim();
        let offset = efuse.tsen_offset();

        let temp_blk = adc0.blocking_read_temperature_mc(TsenMode::InternalDiode, Some(offset));
        let temp_async = adc0
            .read_temperature_mc(TsenMode::InternalDiode, Some(offset))
            .await;
        let vbat_after = adc0.read_vbat_mv().await;

        let tsen_pass = matches!(
            (temp_blk, temp_async),
            (Ok(tb), Ok(ta)) if (0..=95_000).contains(&tb)
                && (0..=95_000).contains(&ta)
                && tb.abs_diff(ta) <= 5_000
        ) && matches!(vbat_after, Ok(v) if (2500..=3800).contains(&v));

        line.clear();
        let _ = writeln!(
            line,
            "[4] GPADC TSEN (efuse_trim={:?} off={} blk={:?}mC async={:?}mC vbat_after={:?}mV): {}\r",
            trim,
            offset,
            temp_blk,
            temp_async,
            vbat_after,
            if tsen_pass { "PASS" } else { "FAIL" }
        );
        let _ = console.write_all(line.as_bytes()).await;
        line.clear();
        let _ = writeln!(
            line,
            "[4b] eFuse DeviceInfo: pkg={:?} flash={:?} psram={:?} ver={} mac={:02x?}\r",
            dev_info.package, dev_info.flash, dev_info.psram, dev_info.version, efuse.mac_address()
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    // 5. CKS hardware 16-bit Internet checksum (RFC 1071 IPv4 header test vector)
    {
        // RFC 1071 / Wikipedia IPv4 header checksum vector -> expected 0xB861 (LE) / 0x61B8 (BE)
        const IPV4_HDR: [u8; 20] = [
            0x45, 0x00, 0x00, 0x73, 0x00, 0x00, 0x40, 0x00, 0x40, 0x11, 0x00, 0x00, 0xC0, 0xA8,
            0x00, 0x01, 0xC0, 0xA8, 0x00, 0xC7,
        ];
        let mut cks = Cks::new(p.CKS, ByteOrder::Network);
        let net_val = cks.compute(&IPV4_HDR);
        cks.set_byte_order(ByteOrder::Swapped);
        let swap_val = cks.compute(&IPV4_HDR);
        let cks_pass = net_val == 0xB861 && swap_val == 0x61B8;

        line.clear();
        let _ = writeln!(
            line,
            "[5] CKS RFC1071 IPv4 (net=0x{:04x} swap=0x{:04x}): {}\r",
            net_val,
            swap_val,
            if cks_pass { "PASS" } else { "FAIL" }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    // 6. HBN BOD (Brown-Out Detector, POR-independent safe status mode)
    {
        pm::configure_bod(BodThreshold::V2P05, BodMode::InterruptOnly);
        Timer::after_millis(1).await;
        let bod_205 = pm::bod_triggered();

        pm::configure_bod(BodThreshold::V2P40, BodMode::InterruptOnly);
        Timer::after_millis(1).await;
        let bod_240 = pm::bod_triggered();

        pm::disable_bod();
        let bod_pass = !bod_205 && !bod_240;

        line.clear();
        let _ = writeln!(
            line,
            "[6] HBN BOD safe status (v2p05_trig={} v2p40_trig={}): {}\r",
            bod_205,
            bod_240,
            if bod_pass { "PASS" } else { "FAIL" }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    // 7. GPDAC -> GPADC internal loopback (Channel A & Channel B across 400/1000/1600 mV)
    {
        let mut dac = Dac::new(p.GPDAC, dac::Config::default());
        dac.enable_channel_internal(DacChannel::A);
        dac.enable_channel_internal(DacChannel::B);

        let targets = [400u16, 1000, 1600];
        let mut a_mv = [0u16; 3];
        let mut b_mv = [0u16; 3];
        let mut dac_ok = true;

        for (i, &mv) in targets.iter().enumerate() {
            dac.set_internal_mv(DacChannel::A, mv);
            dac.set_internal_mv(DacChannel::B, mv);
            Timer::after_millis(2).await;
            match (
                adc0.read_mv(adc::Channel::DacA).await,
                adc0.read_mv(adc::Channel::DacB).await,
            ) {
                (Ok(va), Ok(vb)) => {
                    a_mv[i] = va;
                    b_mv[i] = vb;
                    if va.abs_diff(mv) > 80 || vb.abs_diff(mv) > 80 {
                        dac_ok = false;
                    }
                }
                _ => {
                    dac_ok = false;
                }
            }
        }
        let mono = a_mv[0] < a_mv[1] && a_mv[1] < a_mv[2] && b_mv[0] < b_mv[1] && b_mv[1] < b_mv[2];
        let dac_pass = dac_ok && mono;

        line.clear();
        let _ = writeln!(
            line,
            "[7] GPDAC->GPADC internal loopback (targets={:?}mV A={:?}mV B={:?}mV): {}\r",
            targets,
            a_mv,
            b_mv,
            if dac_pass { "PASS" } else { "FAIL" }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    let _ = console
        .write_all(b"=== soc-engines selftest complete ===\r\n")
        .await;
    let _ = console.flush().await;
}

#[unsafe(no_mangle)]
fn main() -> ! {
    let p = bl_hal::init(bl_hal::Config::default());
    EXECUTOR.init(Executor::new()).run(|spawner| {
        spawner.spawn(soc_engines_task(p).unwrap());
    });
}
