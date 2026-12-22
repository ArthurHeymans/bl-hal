#![no_std]
#![no_main]

use core::fmt::Write as _;

use bl_hal::adc::{self, Adc, TsenMode};
use bl_hal::auadc::{self, Auadc, Coupling, PgaGain};
use bl_hal::audac::{self, Audac};
use bl_hal::bind_interrupts;
use bl_hal::cks::{ByteOrder, Cks};
use bl_hal::dac::{self, Channel as DacChannel, Dac};
use bl_hal::dbi::{self, Dbi};
use bl_hal::efuse::Efuse;
use bl_hal::i2s::{self, I2s};
use bl_hal::ir::{self, IrRx, NecFrame, SwmConfig};
use bl_hal::mjpeg::{self, FrameSize, Mjpeg, MjpegBuffer, PixelFormat, Quality};
use bl_hal::pac;
use bl_hal::peripherals;
use bl_hal::pm::{self, BodMode, BodThreshold};
use bl_hal::uart::{self, Config as UartConfig, Uart};
use embassy_executor::{Executor, Spawner};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Timer, with_timeout};
use embedded_io_async::Write as _;
use heapless::String;
use panic_halt as _;
use static_cell::{ConstStaticCell, StaticCell};

bind_interrupts!(struct Irqs {
    UART0 => uart::InterruptHandler<peripherals::UART0>;
    AUDIO => audac::InterruptHandler;
    AUPDM => auadc::InterruptHandler;
    DBI => dbi::InterruptHandler;
    GPADC_DMA => adc::InterruptHandler;
    I2S => i2s::InterruptHandler;
    IRRX => ir::InterruptHandler;
    MJPEG => mjpeg::InterruptHandler;
});

static EXECUTOR: StaticCell<Executor> = StaticCell::new();

enum IrTxCmd {
    Nec(u32),
    SwmPulses,
}

static IR_TX_SIG: Signal<CriticalSectionRawMutex, IrTxCmd> = Signal::new();

/// Drives P10 from an independent Embassy task so `IrRx::receive().await` in the main task
/// can only wake via the real hardware IRRX CLIC interrupt (IRQ 36).
#[embassy_executor::task]
async fn ir_p10_driver_task() {
    let set_low = || pac::GLB.gpio_cfg(10).modify(|w| w.set_o(false));
    let set_high = || pac::GLB.gpio_cfg(10).modify(|w| w.set_o(true));

    loop {
        match IR_TX_SIG.wait().await {
            IrTxCmd::Nec(word) => {
                Timer::after_millis(2).await;
                // 9 ms mark (LOW) + 4.5 ms space (HIGH)
                set_low();
                Timer::after_micros(9_000).await;
                set_high();
                Timer::after_micros(4_500).await;

                // 32 bits LSB-first: 562 us mark + (562 us for 0, 1687 us for 1) space
                for bit in 0..32u32 {
                    set_low();
                    Timer::after_micros(562).await;
                    set_high();
                    if (word >> bit) & 1 != 0 {
                        Timer::after_micros(1_687).await;
                    } else {
                        Timer::after_micros(562).await;
                    }
                }
                // Trailing 562 us stop pulse, then idle HIGH for > end_th (4.5 ms)
                set_low();
                Timer::after_micros(562).await;
                set_high();
            }
            IrTxCmd::SwmPulses => {
                Timer::after_millis(2).await;
                // 4 pulses: 500 us LOW, 1000 us HIGH (1000 / 2000 ticks at 2 MHz)
                for _ in 0..4 {
                    set_low();
                    Timer::after_micros(500).await;
                    set_high();
                    Timer::after_micros(1_000).await;
                }
            }
        }
    }
}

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
async fn soc_engines_task(p: bl_hal::Peripherals, spawner: Spawner) {
    spawner.spawn(ir_p10_driver_task().unwrap());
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
        Ok(n) => (
            check_jpeg_markers(jpeg_out, n),
            crc32_mjpeg_buf(jpeg_out, n),
        ),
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
            let u = if (x + y).is_multiple_of(2) {
                0x60
            } else {
                0xA0
            };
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
        Ok(n) => (
            check_jpeg_markers(jpeg_out, n),
            crc32_mjpeg_buf(jpeg_out, n),
        ),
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
            dev_info.package,
            dev_info.flash,
            dev_info.psram,
            dev_info.version,
            efuse.mac_address()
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

    // 7. GPDAC -> GPADC internal loopback (distinct targets on Ch A & Ch B)
    {
        let mut dac = Dac::new(p.GPDAC, dac::Config::default());
        dac.enable_channel_internal(DacChannel::A);
        dac.enable_channel_internal(DacChannel::B);

        let targets_a = [400u16, 1000, 1600];
        let targets_b = [1500u16, 900, 500];
        let mut a_mv = [0u16; 3];
        let mut b_mv = [0u16; 3];
        let mut dac_ok = true;

        for i in 0..3 {
            dac.set_internal_mv(DacChannel::A, targets_a[i]);
            dac.set_internal_mv(DacChannel::B, targets_b[i]);
            Timer::after_millis(2).await;
            match (
                adc0.read_mv(adc::Channel::DacA).await,
                adc0.read_mv(adc::Channel::DacB).await,
            ) {
                (Ok(va), Ok(vb)) => {
                    a_mv[i] = va;
                    b_mv[i] = vb;
                    if va.abs_diff(targets_a[i]) > 80 || vb.abs_diff(targets_b[i]) > 80 {
                        dac_ok = false;
                    }
                }
                _ => {
                    dac_ok = false;
                }
            }
        }
        let ordered =
            a_mv[0] < a_mv[1] && a_mv[1] < a_mv[2] && b_mv[0] > b_mv[1] && b_mv[1] > b_mv[2];
        let dac_pass = dac_ok && ordered;

        line.clear();
        let _ = writeln!(
            line,
            "[7] GPDAC->GPADC internal loopback (A={:?}mV vs {:?} B={:?}mV vs {:?}): {}\r",
            a_mv,
            targets_a,
            b_mv,
            targets_b,
            if dac_pass { "PASS" } else { "FAIL" }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    // 8. IRRX hardware NEC decoder + SWM pulse-width FIFO capture via independent P10 task
    {
        const NEC_WORD: u32 = 0xE916_FF00; // addr=0x00, ~addr=0xFF, cmd=0x16, ~cmd=0xE9
        let mut irrx = IrRx::new_nec(p.IR, p.P10, Irqs, ir::Config::default()).unwrap();

        // Enable output buffer alongside input buffer on P10 so the pad feeds IRRX internally.
        pac::GLB.gpio_cfg(10).modify(|w| {
            w.set_o(true); // Active-low idle = HIGH
            w.set_oe(true);
            w.set_ie(true);
        });
        Timer::after_millis(10).await;

        IR_TX_SIG.signal(IrTxCmd::Nec(NEC_WORD));
        let nec_res = with_timeout(Duration::from_millis(250), irrx.receive()).await;

        // Transition into SWM pulse-width capture mode (4 alternating 500 us / 1000 us pulses).
        let mut irrx_swm = irrx
            .into_swm(SwmConfig {
                end_threshold: 10_000, // 5 ms at 2 MHz
                fifo_threshold: 2,
            })
            .map_err(|(_, e)| e)
            .unwrap();
        // `into_swm` resets the pad to input-only; re-enable output buffer for single-pin loopback.
        pac::GLB.gpio_cfg(10).modify(|w| {
            w.set_o(true);
            w.set_oe(true);
            w.set_ie(true);
        });
        let mut swm_buf = [0u16; 16];
        IR_TX_SIG.signal(IrTxCmd::SwmPulses);
        let swm_res = with_timeout(
            Duration::from_millis(100),
            irrx_swm.receive_swm(&mut swm_buf),
        )
        .await;

        pac::GLB.gpio_cfg(10).modify(|w| w.set_oe(false));

        let nec_ok = matches!(
            nec_res,
            Ok(f) if f.bits == 32
                && f.data32() == NEC_WORD
                && f.nec() == Some(NecFrame { address: 0x00, command: 0x16 })
        );
        // Expected first 4 widths at 2 MHz: ~1000, ~2000, ~1000, ~2000 ticks (±15%).
        let widths_ok = swm_buf[0].abs_diff(1000) <= 150
            && swm_buf[1].abs_diff(2000) <= 300
            && swm_buf[2].abs_diff(1000) <= 150
            && swm_buf[3].abs_diff(2000) <= 300;
        let swm_ok = matches!(swm_res, Ok(Ok(n)) if n >= 7) && widths_ok;
        let ir_pass = nec_ok && swm_ok;

        line.clear();
        let _ = writeln!(
            line,
            "[8] IRRX P10 loopback (clk={}Hz nec={:?} swm={:?} swm0..4={:?}): {}\r",
            irrx_swm.ir_clock_hz(),
            nec_res,
            swm_res,
            &swm_buf[..4],
            if ir_pass { "PASS" } else { "FAIL" }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    // 9. I2S Master full-duplex async transfer on P12(BCLK)/P13(FS)/P14(DI)/P15(DO)
    //    Verifies AUPLL 24.576 MHz -> 12.288 MHz -> 512 kHz BCLK timing & I2S IRQ 56 wakeup.
    let mut p12 = p.P12;
    let mut p13 = p.P13;
    let mut p14 = p.P14;
    let mut p15 = p.P15;
    {
        let mut i2s = I2s::new(
            p.I2S,
            p12.reborrow(),
            p13.reborrow(),
            p15.reborrow(),
            p14.reborrow(),
            Irqs,
            i2s::Config::default(),
        )
        .unwrap();
        let tx = [
            0x1111u32, 0x2222, 0x3333, 0x4444, 0x5555, 0x6666, 0x7777, 0x8888, 0x9999, 0xAAAA,
            0xBBBB, 0xCCCC, 0xDDDD, 0xEEEE, 0xF00D, 0xCAFE, 0x1234, 0x5678, 0x9ABC, 0xDEF0, 0x1357,
            0x2468, 0x0F0F, 0xF0F0, 0xA5A5, 0x5A5A, 0x3C3C, 0xC3C3, 0x00FF, 0xFF00, 0xBEEF, 0xDEAD,
        ];
        let mut rx = [0u32; 32];
        let t0 = embassy_time::Instant::now();
        let res = with_timeout(Duration::from_millis(50), i2s.transfer(&tx, &mut rx)).await;
        let elapsed_us = t0.elapsed().as_micros();
        // 32 samples * 16 bits / 512 kHz = 1000 us nominal (allow 600..2500 us for FIFO latency).
        let i2s_pass = matches!(res, Ok(Ok(()))) && (600..=2500).contains(&elapsed_us);

        line.clear();
        let _ = writeln!(
            line,
            "[9] I2S master async (ref={}Hz bclk={:?}Hz res={:?} dt={}us rx0..4={:04x?}): {}\r",
            i2s.ref_clock_hz(),
            i2s.bclk_hz(),
            res,
            elapsed_us,
            &rx[..4],
            if i2s_pass { "PASS" } else { "FAIL" }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    // 10. AUDAC PWM async playback on P14/P15 (16 kHz, 160 samples = 10 ms nominal via AUDIO IRQ 20)
    {
        let mut audac = Audac::new_pwm(
            p.AUDAC,
            p14.reborrow(),
            p15.reborrow(),
            Irqs,
            audac::Config::default(),
        )
        .unwrap();
        audac.set_volume_half_db(0);
        // 160 samples of a 1 kHz triangle wave at 16 kHz (~10 ms nominal playback).
        let mut pcm = [0i16; 160];
        for (i, s) in pcm.iter_mut().enumerate() {
            let phase = (i % 16) as i16;
            *s = if phase < 8 {
                (phase - 4) * 4000
            } else {
                (12 - phase) * 4000
            };
        }
        let t0 = embassy_time::Instant::now();
        let res = with_timeout(Duration::from_millis(100), audac.write_i16(&pcm)).await;
        let elapsed_us = t0.elapsed().as_micros();
        // 160 samples at 16 kHz = 10_000 us nominal (allow 6_000..15_000 us for FIFO watermark).
        let audac_pass = res.is_ok() && (6_000..=15_000).contains(&elapsed_us);

        line.clear();
        let _ = writeln!(
            line,
            "[10] AUDAC PWM async (fs={}Hz n={} res={:?} dt={}us): {}\r",
            audac.sample_rate().hz(),
            pcm.len(),
            res,
            elapsed_us,
            if audac_pass { "PASS" } else { "FAIL" }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    // 11. MIPI DBI-C 4-wire async cmd+data and RGB565 pixel stream on P13(CS)/P12(SCL)/P15(DC)/P14(SDA)
    {
        let mut dbi =
            Dbi::new_4wire(p.DBI, p13, p12, p15, p14, Irqs, dbi::Config::default()).unwrap();
        let cmd_data = [0x01u8, 0x02, 0x03, 0x04, 0xAA, 0x55, 0xDE, 0xAD];
        let t0 = embassy_time::Instant::now();
        let cmd_res = with_timeout(
            Duration::from_millis(50),
            dbi.write_cmd_data(0x2A, &cmd_data),
        )
        .await;
        let cmd_us = t0.elapsed().as_micros();

        // 64 RGB565 pixels = 128 bytes + 1 cmd byte = 1032 bits @ 1 MHz ~ 1032 us.
        let mut pixels = [0u16; 64];
        for (i, px) in pixels.iter_mut().enumerate() {
            *px = 0xF800u16 ^ ((i as u16) << 5);
        }
        let t1 = embassy_time::Instant::now();
        let pix_res = with_timeout(
            Duration::from_millis(50),
            dbi.write_cmd_pixels_rgb565(0x2C, &pixels),
        )
        .await;
        let pix_us = t1.elapsed().as_micros();

        let dbi_pass = matches!(cmd_res, Ok(Ok(())))
            && matches!(pix_res, Ok(Ok(())))
            && (700..=2500).contains(&pix_us);

        line.clear();
        let _ = writeln!(
            line,
            "[11] DBI-C 4-wire async (scl={}Hz cmd={:?}/{}us pix64={:?}/{}us): {}\r",
            dbi.scl_hz(),
            cmd_res,
            cmd_us,
            pix_res,
            pix_us,
            if dbi_pass { "PASS" } else { "FAIL" }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    // 12. AUADC analog differential async capture on P27(CH4)/P30(CH7)
    //     (16 kHz, 320 samples = 20 ms nominal via AUPDM IRQ 38, plus overflow + recovery check)
    {
        let mut p27 = p.P27;
        let mut p30 = p.P30;
        let mut auadc_peri = p.AUADC;
        let (fs_hz, res, elapsed_us, min_s, max_s) = {
            let mut auadc = Auadc::new_analog_diff(
                auadc_peri.reborrow(),
                p27.reborrow(),
                p30.reborrow(),
                Coupling::Ac,
                PgaGain::Db24,
                Irqs,
                auadc::Config::default(),
            )
            .unwrap();
            let mut pcm = [0i16; 320];
            let t0 = embassy_time::Instant::now();
            let res = with_timeout(Duration::from_millis(100), auadc.read_i16(&mut pcm)).await;
            let elapsed_us = t0.elapsed().as_micros();
            let tail = &pcm[32..];
            let min_s = tail.iter().copied().min().unwrap_or(0);
            let max_s = tail.iter().copied().max().unwrap_or(0);
            (auadc.sample_rate().hz(), res, elapsed_us, min_s, max_s)
        };

        // Blocking instance (AUPDM IRQ disabled) to probe hardware `rxo_int` latching & flush clear:
        let (st_ovf, st_after_flush, rec_res) = {
            let mut auadc_blk = Auadc::new_blocking_analog_diff(
                auadc_peri,
                p27,
                p30,
                Coupling::Ac,
                PgaGain::Db24,
                auadc::Config::default(),
            )
            .unwrap();
            pac::AUADC.rx_fifo_ctrl().modify(|w| {
                w.set_rx_ch_en(false);
                w.set_rxa_int_en(false);
                w.set_rxo_int_en(false);
                w.set_rx_fifo_flush(true);
            });
            pac::AUADC.rx_fifo_ctrl().modify(|w| {
                w.set_rx_fifo_flush(false);
                w.set_rxo_int_en(true);
                w.set_rx_ch_en(true);
            });
            Timer::after(Duration::from_millis(5)).await;
            let st_ovf = pac::AUADC.rx_fifo_status().read().0;
            pac::AUADC.rx_fifo_ctrl().modify(|w| {
                w.set_rx_ch_en(false);
                w.set_rx_fifo_flush(true);
            });
            pac::AUADC
                .rx_fifo_ctrl()
                .modify(|w| w.set_rx_fifo_flush(false));
            let st_after_flush = pac::AUADC.rx_fifo_status().read().0;
            let mut rec_buf = [0i16; 32];
            let rec_res = auadc_blk.read_i16_blocking(&mut rec_buf);
            (st_ovf, st_after_flush, rec_res)
        };

        // 320 samples at 16 kHz = 20_000 us nominal (allow 16_000..26_000 us).
        let auadc_pass = matches!(res, Ok(Ok(())))
            && (16_000..=26_000).contains(&elapsed_us)
            && min_s < max_s
            && (st_ovf & 0x2) != 0
            && (st_after_flush & 0x2) == 0
            && rec_res.is_ok();

        line.clear();
        let _ = writeln!(
            line,
            "[12] AUADC analog async (fs={}Hz n=320 res={:?} dt={}us min={} max={} ovf_st={:#x} fl_st={:#x} rec={:?}): {}\r",
            fs_hz,
            res,
            elapsed_us,
            min_s,
            max_s,
            st_ovf,
            st_after_flush,
            rec_res,
            if auadc_pass { "PASS" } else { "FAIL" }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    let _ = console
        .write_all(b"=== soc-engines selftest complete ===\r\n")
        .await;
    let _ = console.flush().await;
}

#[riscv_rt::entry]
fn main() -> ! {
    let p = bl_hal::init(bl_hal::Config::default());
    EXECUTOR.init(Executor::new()).run(|spawner| {
        spawner.spawn(soc_engines_task(p, spawner).unwrap());
    });
}
