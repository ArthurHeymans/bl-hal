#![no_std]
#![no_main]

use core::fmt::Write as _;

use bl_hal::adc::{self, Adc, Channel as AdcChannel};
use bl_hal::bind_interrupts;
use bl_hal::dma::{self, DmaChannel};
use bl_hal::exti::{self, ExtiInput};
use bl_hal::gpio::{Input, Level, Output, Pull};
use bl_hal::i2c::{self, I2c};
use bl_hal::peripherals;
use bl_hal::pwm::{self, Pwm};
use bl_hal::spi::{self, Spi};
use bl_hal::uart::{self, Config as UartConfig, Uart};
use embassy_executor::Executor;
use embassy_futures::join::join;
use embassy_time::{Duration, Instant, Timer};
use embedded_io_async::Write as _;
use heapless::String;
use panic_halt as _;
use static_cell::StaticCell;

bind_interrupts!(struct Irqs {
    UART0 => uart::InterruptHandler<peripherals::UART0>;
    UART1 => uart::InterruptHandler<peripherals::UART1>;
    I2C0 => i2c::InterruptHandler<peripherals::I2C0>;
    SPI0 => spi::InterruptHandler<peripherals::SPI0>;
    GPIO_INT0 => exti::InterruptHandler;
    DMA0_ALL => dma::InterruptHandler;
    GPADC_DMA => adc::InterruptHandler;
    TIMER0_CH0 => bl_hal::timer::Ch0InterruptHandler;
    TIMER0_WDT => bl_hal::timer::WdtInterruptHandler;
    M154_INT => bl_hal::m154::InterruptHandler;
    PDS_WAKEUP => bl_hal::pm::PdsWakeupHandler;
    HBN_OUT0 => bl_hal::pm::HbnOut0Handler;
});

static EXECUTOR: StaticCell<Executor> = StaticCell::new();

#[embassy_executor::task]
async fn selftest_task(mut p: bl_hal::Peripherals) {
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

    let mut line = String::<128>::new();
    let xclk = bl_hal::clocks::clocks().xclk_hz;
    let _ = writeln!(
        line,
        "=== bl-hal BL618 hardware selftest (XCLK {xclk} Hz) ===\r"
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    // 1. I2C0 async + blocking master test on P14 (SCL) / P15 (SDA) against CH32V307 slave at 0x50
    let mut i2c0 = I2c::new(p.I2C0, p.P14, p.P15, Irqs, i2c::Config::default()).unwrap();
    let mut sig = [0u8; 4];
    let sig_res = i2c0.blocking_write_read(0x50, &[0x00], &mut sig);
    let wr_res = i2c0.write(0x50, &[0x04, 0xDE, 0xAD, 0xBE, 0xEF]).await;
    let mut back = [0u8; 4];
    let rd_res = i2c0.write_read(0x50, &[0x04], &mut back).await;
    let i2c_pass = sig_res.is_ok()
        && sig == [0xB1, 0x61, 0x80, 0x00]
        && wr_res.is_ok()
        && rd_res.is_ok()
        && back == [0xDE, 0xAD, 0xBE, 0xEF];
    line.clear();
    let _ = writeln!(
        line,
        "[1] I2C0 async+sync slave 0x50 (SCL=P14 SDA=P15): sig={:02x?} ({:?}) wr={:?} rd={:02x?} ({:?}) -> {}\r",
        sig,
        sig_res,
        wr_res,
        back,
        rd_res,
        if i2c_pass { "PASS" } else { "FAIL" }
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    // 1b. DMA0 mem-to-mem test (blocking + async via DMA0_ALL IRQ 31)
    let mut dma0 = DmaChannel::new(p.DMA0_CH0, Irqs);
    let src_u8: [u8; 32] = core::array::from_fn(|i| (i as u8).wrapping_mul(7).wrapping_add(3));
    let mut dst_blocking = [0u8; 32];
    let mut dst_async = [0u8; 32];
    let dma_blk = dma0.blocking_memcpy(&src_u8, &mut dst_blocking);
    let dma_async = dma0.memcpy(&src_u8, &mut dst_async).await;
    let dma_pass =
        dma_blk.is_ok() && dma_async.is_ok() && dst_blocking == src_u8 && dst_async == src_u8;
    line.clear();
    let _ = writeln!(
        line,
        "[1b] DMA0_CH0 memcpy (32B blk={:?} async={:?}): {}\r",
        dma_blk,
        dma_async,
        if dma_pass { "PASS" } else { "FAIL" }
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    // 1c. UART0 owned TX DMA test (DMA0_CH0 -> UART0 via embedded_io_async::Write)
    let mut console = console.with_tx_dma(dma0);
    let uart_dma_res = console
        .write_all(b"[1c] UART0 owned TX DMA (DMA0_CH0 -> UART0): ")
        .await;
    let _ = console
        .write_all(if uart_dma_res.is_ok() {
            b"PASS\r\n"
        } else {
            b"FAIL\r\n"
        })
        .await;
    let _ = console.flush().await;

    // 1d. PWM0 1 kHz 25% duty test via typed Pwm::split() (SetDutyCycle on ch2/ch3/ch0)
    {
        use embedded_hal::pwm::SetDutyCycle as _;
        let pwm0 = Pwm::new(p.PWM0, pwm::Config { frequency: 1_000 }).unwrap();
        let mut chs = pwm0.split();
        chs.ch2.enable_pin(p.P10.reborrow());
        chs.ch3.enable_pin(p.P27);
        chs.ch0.enable_pin(p.P28);
        let _ = chs.ch2.set_duty_cycle_percent(25);
        let _ = chs.ch3.set_duty_cycle_percent(25);
        let _ = chs.ch0.set_duty_cycle_percent(25);

        let pwm_regs = bl_hal::pac::PWM0;
        const CH2H_INT: u32 = 1 << 5;
        const PRDE_INT: u32 = 1 << 8;
        let deadline = Instant::now() + Duration::from_millis(20);
        pwm_regs.mc0_int_clear().write_value(0x7ff);
        while (pwm_regs.mc0_int_sts().read() & PRDE_INT) == 0 && Instant::now() < deadline {}
        pwm_regs.mc0_int_clear().write_value(0x7ff);
        let t0 = Instant::now();
        while (pwm_regs.mc0_int_sts().read() & CH2H_INT) == 0 && Instant::now() < deadline {}
        let t1 = Instant::now();
        while (pwm_regs.mc0_int_sts().read() & PRDE_INT) == 0 && Instant::now() < deadline {}
        let t2 = Instant::now();

        let high_us = t1.saturating_duration_since(t0).as_micros();
        let period_us = t2.saturating_duration_since(t0).as_micros();
        let pwm_pass = (950..=1050).contains(&period_us) && (220..=280).contains(&high_us);

        line.clear();
        let _ = writeln!(
            line,
            "[1d] PWM0 1kHz 25% typed split (ch2/ch3/ch0): high={}us period={}us -> {}\r",
            high_us,
            period_us,
            if pwm_pass { "PASS" } else { "FAIL" }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    // 1e. SPI0 owned DMA test (64B > 32B RX FIFO depth: write, read, transfer)
    {
        let tx_dma = DmaChannel::new(p.DMA0_CH1, Irqs);
        let rx_dma = DmaChannel::new(p.DMA0_CH2, Irqs);
        let mut spi0 = Spi::new(
            p.SPI0.reborrow(),
            p.P17.reborrow(),
            p.P11.reborrow(),
            p.P10.reborrow(),
            Irqs,
            spi::Config::default(),
        )
        .unwrap()
        .with_dma(tx_dma, rx_dma);
        let tx_buf = [0xA5u8; 64];
        let mut rx_buf = [0u8; 64];
        let w_res = spi0.write(&tx_buf).await;
        let r_res = spi0.read(&mut rx_buf).await;
        let t_res = spi0.transfer(&mut rx_buf, &tx_buf).await;
        let spi_dma_pass = w_res.is_ok() && r_res.is_ok() && t_res.is_ok();
        line.clear();
        let _ = writeln!(
            line,
            "[1e] SPI0 owned DMA (64B wr={:?} rd={:?} xfer={:?}): {}\r",
            w_res,
            r_res,
            t_res,
            if spi_dma_pass { "PASS" } else { "FAIL" }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    // 1f. GPADC blocking (GND, Vref) + async (VBAT via GPADC_DMA IRQ 41)
    {
        let mut adc0 = Adc::new(p.GPADC, Irqs, adc::Config::default());
        let gnd_mv = adc0.blocking_read_mv(AdcChannel::Gnd);
        let vref_mv = adc0.blocking_read_mv(AdcChannel::Vref);
        let vbat_mv = adc0.read_vbat_mv().await;
        let adc_pass = matches!(gnd_mv, Ok(g) if g < 200)
            && matches!(vbat_mv, Ok(v) if (2500..=3800).contains(&v));
        line.clear();
        let _ = writeln!(
            line,
            "[1f] GPADC (blk GND={:?}mV VREF={:?}mV, async VBAT={:?}mV): {}\r",
            gnd_mv,
            vref_mv,
            vbat_mv,
            if adc_pass { "PASS" } else { "FAIL" }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    // 1g. SEC_ENG crypto::split -> TRNG + SHA-256 (NIST "abc") + AES-128-ECB (FIPS-197)
    {
        let mut c = bl_hal::crypto::split(p.SEC_ENG);
        let mut b0 = [0u8; 32];
        let mut b1 = [0u8; 32];
        let trng_pass = c.trng.fill_bytes(&mut b0).is_ok()
            && c.trng.fill_bytes(&mut b1).is_ok()
            && b0 != [0u8; 32]
            && b1 != [0u8; 32]
            && b0 != b1;

        const NIST_SHA256_ABC: [u8; 32] = [
            0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
            0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
            0xf2, 0x00, 0x15, 0xad,
        ];
        // NIST FIPS 180-4 56-byte two-block padding vector
        const NIST_SHA256_56B: [u8; 32] = [
            0x24, 0x8d, 0x6a, 0x61, 0xd2, 0x06, 0x38, 0xb8, 0xe5, 0xc0, 0x26, 0x93, 0x0c, 0x3e,
            0x60, 0x39, 0xa3, 0x3c, 0xe4, 0x59, 0x64, 0xff, 0x21, 0x67, 0xf6, 0xec, 0xed, 0xd4,
            0x19, 0xdb, 0x06, 0xc1,
        ];
        let sha_pass = c.sha.digest(b"abc") == Ok(NIST_SHA256_ABC)
            && c.sha
                .digest(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")
                == Ok(NIST_SHA256_56B);

        const AES128_KEY: [u8; 16] = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ];
        const AES128_PT: [u8; 16] = [
            0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93,
            0x17, 0x2a,
        ];
        const AES128_CT: [u8; 16] = [
            0x3a, 0xd7, 0x7b, 0xb4, 0x0d, 0x7a, 0x36, 0x60, 0xa8, 0x9e, 0xca, 0xf3, 0x24, 0x66,
            0xef, 0x97,
        ];
        // NIST SP 800-38A F.2.1 CBC-AES128 block 1
        const CBC_IV: [u8; 16] = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
            0x0e, 0x0f,
        ];
        const CBC_CT: [u8; 16] = [
            0x76, 0x49, 0xab, 0xac, 0x81, 0x19, 0xb2, 0x46, 0xce, 0xe9, 0x8e, 0x9b, 0x12, 0xe9,
            0x19, 0x7d,
        ];
        let mut ct = [0u8; 16];
        let mut pt = [0u8; 16];
        let key = bl_hal::crypto::AesKey::Aes128(&AES128_KEY);
        // Also exercise >256-byte chunked AES-CBC IV carry-over (320 bytes = 20 blocks).
        let mut long_pt = [0u8; 320];
        for (i, b) in long_pt.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(37);
        }
        let mut long_ct = [0u8; 320];
        let mut long_rt = [0u8; 320];
        let aes_pass = c.aes.encrypt_ecb(key, &AES128_PT, &mut ct).is_ok()
            && ct == AES128_CT
            && c.aes.decrypt_ecb(key, &ct, &mut pt).is_ok()
            && pt == AES128_PT
            && c.aes.encrypt_cbc(key, &CBC_IV, &AES128_PT, &mut ct).is_ok()
            && ct == CBC_CT
            && c.aes
                .encrypt_cbc(key, &CBC_IV, &long_pt, &mut long_ct)
                .is_ok()
            && c.aes
                .decrypt_cbc(key, &CBC_IV, &long_ct, &mut long_rt)
                .is_ok()
            && long_rt == long_pt
            && c.aes
                .apply_ctr(key, &CBC_IV, &long_pt, &mut long_ct)
                .is_ok()
            && c.aes
                .apply_ctr(key, &CBC_IV, &long_ct, &mut long_rt)
                .is_ok()
            && long_rt == long_pt;

        line.clear();
        let _ = writeln!(
            line,
            "[1g] SEC_ENG (trng={} sha256={} aes128={}): {}\r",
            trng_pass,
            sha_pass,
            aes_pass,
            if trng_pass && sha_pass && aes_pass {
                "PASS"
            } else {
                "FAIL"
            }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    // 1h. TIMER0 CH0 (1 MHz freerun + async match IRQ 52) + Watchdog (count + feed + stop)
    {
        let mut t = bl_hal::timer::split(p.TIMER0);
        // 40 MHz XTAL / (39 + 1) = 1 MHz
        t.ch0.start_freerun(bl_hal::timer::ClockSource::Xtal, 39);
        let t0 = Instant::now();
        t.ch0.wait_ticks(10_000, Irqs).await;
        let dt_us = t0.elapsed().as_micros();
        t.ch0.stop();

        // Watchdog on 1 kHz clock, div=0, compare=5000 (5s, Interrupt mode so safe)
        let mut wdt = t
            .wdt
            .start_interrupt(bl_hal::timer::ClockSource::Clk1k, 0, 5000, Irqs);
        Timer::after_millis(20).await;
        let w_before = wdt.counter();
        wdt.feed();
        Timer::after_millis(2).await;
        let w_after = wdt.counter();
        let _wdt = wdt.stop();

        let timer_pass = (9_500..=11_500).contains(&dt_us) && w_before >= 10 && w_after < w_before;
        line.clear();
        let _ = writeln!(
            line,
            "[1h] TIMER0+WDT (ch0 async irq dt={}us, wdt {}->{}): {}\r",
            dt_us,
            w_before,
            w_after,
            if timer_pass { "PASS" } else { "FAIL" }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    // 1i. Internal SPI NOR Flash (embedded-storage NorFlash at scratch sector 0x3F0000)
    {
        use embedded_storage::nor_flash::{NorFlash as _, ReadNorFlash as _};
        const TEST_SECTOR: u32 = 0x3F_0000;
        let flash_res = bl_hal::flash::Flash::new(p.FLASH);
        let (jedec, cap, flash_pass) = match flash_res {
            Ok(mut f) => {
                let jedec = f.jedec_id();
                let cap = f.capacity();
                let pattern = *b"BL618-HAL-NOR-FLASH-TEST-OK-1234";
                let mut readback = [0u8; 32];
                let ok = f.erase(TEST_SECTOR, TEST_SECTOR + 4096).is_ok()
                    && f.write(TEST_SECTOR, &pattern).is_ok()
                    && f.read(TEST_SECTOR, &mut readback).is_ok()
                    && readback == pattern;
                (jedec, cap, ok)
            }
            Err(_) => (0, 0, false),
        };
        line.clear();
        let _ = writeln!(
            line,
            "[1i] FLASH NorFlash (jedec=0x{:06x} cap={}KiB @0x3f0000): {}\r",
            jedec,
            cap / 1024,
            if flash_pass { "PASS" } else { "FAIL" }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    // 1j. HBN 40-bit 32 kHz RTC counter
    let mut rtc = bl_hal::rtc::Rtc::new(p.RTC, bl_hal::rtc::RtcClock::Rc32k);
    {
        let r0 = rtc.now_ticks();
        Timer::after_millis(20).await;
        let r1 = rtc.now_ticks();
        let dt_ticks = r1.saturating_sub(r0);
        let rtc_pass = (350..=1000).contains(&dt_ticks);
        line.clear();
        let _ = writeln!(
            line,
            "[1j] HBN RTC (20ms delta={} ticks @32kHz): {}\r",
            dt_ticks,
            if rtc_pass { "PASS" } else { "FAIL" }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    // 1k. Read-only eFuse shadow reader (MAC + package/flash/PSRAM info)
    let (board_mac, board_pkg) = {
        let efuse = bl_hal::efuse::Efuse::new(p.EFUSE);
        let mac = efuse.mac_address();
        let info = efuse.device_info();
        let efuse_pass = mac.is_some();
        line.clear();
        if let Some(m) = mac {
            let _ = writeln!(
                line,
                "[1k] EFUSE (mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} pkg={:?} flash={:?} psram={:?} rev={}): {}\r",
                m[0],
                m[1],
                m[2],
                m[3],
                m[4],
                m[5],
                info.package,
                info.flash,
                info.psram,
                info.version,
                if efuse_pass { "PASS" } else { "FAIL" }
            );
        } else {
            let _ = writeln!(line, "[1k] EFUSE (mac=None info={:?}): FAIL\r", info);
        }
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
        (
            mac.unwrap_or([0x02, 0xB6, 0x16, 0x00, 0x00, 0x01]),
            info.package,
        )
    };

    // 1l. Power management: HBN_RSV scratchpad, async HBN_OUT0 RTC alarm, and PDS1 sleep/wakeup
    let wb = bl_hal::wb::Wb::new(p.WB);
    let wb = {
        let orig = bl_hal::pm::read_scratch(3).unwrap_or(0);
        let _ = bl_hal::pm::write_scratch(3, 0xA55A_5AA5);
        let scratch_ok = bl_hal::pm::read_scratch(3) == Ok(0xA55A_5AA5);
        let _ = bl_hal::pm::write_scratch(3, orig);

        bl_hal::pm::clear_hbn_irqs();
        let a0 = rtc.now_ticks();
        rtc.set_alarm_ticks(1638); // ~50 ms
        let alarm_stat = bl_hal::pm::wait_rtc_alarm(Irqs).await;
        let alarm_dt = rtc.now_ticks().saturating_sub(a0);

        let s0 = rtc.now_ticks();
        let (wb, pds_ev) = bl_hal::pm::sleep_pds1(
            wb,
            bl_hal::pm::PdsWakeup::Timed {
                ticks: bl_hal::pm::PdsTicks::from_ms(50).unwrap(),
                extra: None,
            },
            Irqs,
        );
        let pds_dt = rtc.now_ticks().saturating_sub(s0);

        let pm_pass = scratch_ok
            && alarm_stat != 0
            && (800..=3200).contains(&alarm_dt)
            && pds_ev.pds_timer()
            && (800..=3200).contains(&pds_dt);
        line.clear();
        let _ = writeln!(
            line,
            "[1l] PM (scratch={} alarm_dt={} stat=0x{:x} pds1=0x{:x} pds_dt={}): {}\r",
            scratch_ok,
            alarm_dt,
            alarm_stat,
            pds_ev.raw(),
            pds_dt,
            if pm_pass { "PASS" } else { "FAIL" }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
        wb
    };

    // 1m. Wi-Fi 2.4 GHz passive scan + active 802.11 Probe Request TX test (pure Rust, zero C blobs)
    let wb = wb.initialize(board_pkg).expect("WB RF init failed");
    let wb = {
        match wb.into_wifi() {
            Ok((mut wifi, wifi_reunion)) => {
                wifi.set_mac_address(board_mac);
                let mut aps = [bl_hal::wifi::ApInfo::EMPTY; 16];
                let mut total_rx = 0u32;
                let mut total_aps = 0usize;
                let mut scan_err = None;
                for &ch in &[1u8, 6, 11] {
                    match wifi.scan_channel(ch, 250, &mut aps[total_aps..]) {
                        Ok(st) => {
                            total_rx += st.rx_frames;
                            total_aps += st.aps_found;
                        }
                        Err(e) => {
                            scan_err = Some(e);
                            break;
                        }
                    }
                }
                line.clear();
                let _ = writeln!(
                    line,
                    "[1m] WIFI 2.4GHz scan ch 1/6/11 (rx={} aps={} err={:?}): {}\r",
                    total_rx,
                    total_aps,
                    scan_err,
                    if total_aps > 0 { "PASS" } else { "NO_AP" }
                );
                let _ = console.write_all(line.as_bytes()).await;
                let _ = console.flush().await;
                for ap in &aps[..total_aps.min(8)] {
                    line.clear();
                    let _ = writeln!(
                        line,
                        "     AP ch={:2} rssi={:4}dBm bssid={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} ssid=\"{}\"\r",
                        ap.channel,
                        ap.rssi_dbm,
                        ap.bssid[0],
                        ap.bssid[1],
                        ap.bssid[2],
                        ap.bssid[3],
                        ap.bssid[4],
                        ap.bssid[5],
                        ap.ssid_str()
                    );
                    let _ = console.write_all(line.as_bytes()).await;
                    let _ = console.flush().await;
                }
                if let Some(best) = aps[..total_aps].iter().max_by_key(|a| a.rssi_dbm) {
                    let probe = wifi.active_probe(
                        best.channel,
                        best.bssid,
                        best.ssid_str().as_bytes(),
                        300,
                    );
                    line.clear();
                    match probe {
                        Ok((acked, Some(resp))) => {
                            let _ = writeln!(
                                line,
                                "[1n] WIFI active TX probe ch={} -> tx_acked={} ProbeResp rssi={}dBm ssid=\"{}\": PASS\r",
                                best.channel,
                                acked,
                                resp.rssi_dbm,
                                resp.ssid_str()
                            );
                        }
                        Ok((acked, None)) => {
                            let _ = writeln!(
                                line,
                                "[1n] WIFI active TX probe ch={} -> tx_acked={} ProbeResp=None: {}\r",
                                best.channel,
                                acked,
                                if acked { "TX_ACK_ONLY" } else { "NO_RESP" }
                            );
                        }
                        Err(e) => {
                            let _ = writeln!(
                                line,
                                "[1n] WIFI active TX probe ch={} err={:?}: FAIL\r",
                                best.channel, e
                            );
                        }
                    }
                    let _ = console.write_all(line.as_bytes()).await;
                    let _ = console.flush().await;
                }
                wifi_reunion.rejoin(wifi)
            }
            Err((wb, e)) => {
                line.clear();
                let _ = writeln!(line, "[1m] WIFI init failed: {:?}\r", e);
                let _ = console.write_all(line.as_bytes()).await;
                let _ = console.flush().await;
                wb
            }
        }
    };

    // 1n. IEEE 802.15.4 + openthread-driver::Radio end-to-end test on channel 25
    {
        use openthread_driver::radio::{
            Config as OtConfig, PsduTxInfo, Radio as OtRadio, RadioEvent,
        };

        let cfg = bl_hal::m154::Config {
            channel: bl_hal::m154::Channel::new(25).unwrap(),
            pan_id: 0xCAFE,
            short_addr: 0x6160,
            promiscuous: false,
            csma: true,
        };
        let (mut radio, _m154_reunion) = wb.into_m154_async(Irqs, cfg);
        let cal = radio.cal_summary();

        let caps = OtRadio::init(&mut radio).await.unwrap();
        let mut ot_cfg = OtConfig::new();
        ot_cfg.pan_id = Some(0xCAFE);
        ot_cfg.short_addr = Some(0x6160);
        ot_cfg.promiscuous = false;
        let _ = OtRadio::set_config(&mut radio, &ot_cfg).await;
        let _ = OtRadio::set_receive(&mut radio, 25).await;
        let ed_rssi = OtRadio::energy_scan(&mut radio, 25, 5).await.unwrap_or(127);

        // Transmit with ack_req=true (FCF=0x8861) -> expect 192us hardware ACK from OpenThread RCP!
        let mut tx_psdu = [
            0x61, 0x88, 0x42, 0xFE, 0xCA, 0x34, 0x12, 0x60, 0x61, b'B', b'L', b'6', b'1', b'6',
            b'-', b'O', b'T', b'!', 0x00, 0x00,
        ];
        let mut tx_info = PsduTxInfo::new();
        let mut ack_buf = [0u8; 16];
        let mut ack_ok = false;
        let mut ack_rssi = 0i8;
        for _ in 0..3 {
            match OtRadio::transmit(
                &mut radio,
                &mut tx_psdu,
                &mut tx_info,
                25,
                15,
                Some(-75),
                &mut ack_buf,
            )
            .await
            {
                Ok(Some(ack)) => {
                    ack_ok = ack.len >= 5 && ack_buf[2] == 0x42;
                    ack_rssi = ack.rssi.unwrap_or(0);
                    break;
                }
                Ok(None) => break,
                Err(_) => Timer::after_millis(30).await,
            }
        }

        // Wait up to 1.2s for OpenThread RCP reply via OtRadio::next_event
        let mut rx_buf = [0u8; 127];
        let mut rx_ok = false;
        let mut rx_rssi = 0i8;
        let dl = Instant::now() + Duration::from_millis(1200);
        while Instant::now() < dl {
            let rem = dl.saturating_duration_since(Instant::now());
            match embassy_time::with_timeout(rem, OtRadio::next_event(&mut radio, &mut rx_buf))
                .await
            {
                Ok(Ok(RadioEvent::Rx(info))) => {
                    if info.len >= 18 && &rx_buf[9..18] == b"OT-RCP-OK" {
                        rx_ok = true;
                        rx_rssi = info.rssi.unwrap_or(0);
                        break;
                    }
                }
                _ => break,
            }
        }
        let _ = OtRadio::set_sleep(&mut radio).await;

        let ot_pass = caps.clock.is_some() && ack_ok && rx_ok;
        line.clear();
        let _ = writeln!(
            line,
            "[1o] M154 OpenThread Radio ch25 (vco={:02x}..{:02x} ed={}dBm ack={}({}dBm) rx={}({}dBm)): {}\r",
            cal.vco_freq_lo,
            cal.vco_freq_hi,
            ed_rssi,
            ack_ok,
            ack_rssi,
            rx_ok,
            rx_rssi,
            if ot_pass { "PASS" } else { "NO_PEER" }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    // 2. GPIO loopback: P10 <-> P11 and P12 <-> P13 (optional when jumpers attached)
    let gpio_ok = {
        let mut ok = true;
        {
            let mut out10 = Output::new(p.P10.reborrow(), Level::Low);
            let in11 = Input::new(p.P11.reborrow(), Pull::None);
            Timer::after_millis(1).await;
            ok &= in11.is_low();
            out10.set_high();
            Timer::after_millis(1).await;
            ok &= in11.is_high();
        }
        {
            let mut out11 = Output::new(p.P11.reborrow(), Level::Low);
            let in10 = Input::new(p.P10.reborrow(), Pull::None);
            Timer::after_millis(1).await;
            ok &= in10.is_low();
            out11.set_high();
            Timer::after_millis(1).await;
            ok &= in10.is_high();
        }
        {
            let mut out12 = Output::new(p.P12.reborrow(), Level::Low);
            let in13 = Input::new(p.P13.reborrow(), Pull::None);
            Timer::after_millis(1).await;
            ok &= in13.is_low();
            out12.set_high();
            Timer::after_millis(1).await;
            ok &= in13.is_high();
        }
        {
            let mut out13 = Output::new(p.P13.reborrow(), Level::Low);
            let in12 = Input::new(p.P12.reborrow(), Pull::None);
            Timer::after_millis(1).await;
            ok &= in12.is_low();
            out13.set_high();
            Timer::after_millis(1).await;
            ok &= in12.is_high();
        }
        ok
    };
    line.clear();
    let _ = writeln!(
        line,
        "[2] GPIO loopback P10<->P11, P12<->P13: {}\r",
        if gpio_ok { "PASS" } else { "SKIP (no jumpers)" }
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    // 3. UART1 + SPI0 loopback only when P10<->P11 and P12<->P13 jumpers are installed
    if gpio_ok {
        let uart1_ok = {
            let uart1 = Uart::new(
                p.UART1,
                p.P12.reborrow(),
                p.UART_MUX0,
                p.P13.reborrow(),
                p.UART_MUX1,
                Irqs,
                UartConfig::default(),
            )
            .unwrap();
            let (mut tx1, mut rx1) = uart1.split();
            let msg = b"UART1-LOOPBACK-OK";
            tx1.write_all(msg).await.unwrap();
            tx1.flush().await.unwrap();
            let mut rx_buf = [0u8; 17];
            let mut got = 0;
            while got < rx_buf.len() {
                let n = rx1.read(&mut rx_buf[got..]).await.unwrap();
                got += n;
            }
            &rx_buf == msg
        };
        line.clear();
        let _ = writeln!(
            line,
            "[3] UART1 async loopback P12->P13: {}\r",
            if uart1_ok { "PASS" } else { "FAIL" }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;

        // 3a. EXTI async edge wait on P10 -> P11
        {
            let mut out10 = Output::new(p.P10.reborrow(), Level::Low);
            let mut exti11 = ExtiInput::new(p.P11.reborrow(), Pull::None, Irqs);
            let (_, _) = join(exti11.wait_for_rising_edge(), async {
                Timer::after_millis(2).await;
                out10.set_high();
            })
            .await;
            let _ = console
                .write_all(b"[2b] EXTI rising edge P10->P11: PASS\r\n")
                .await;
            let _ = console.flush().await;
        }

        let mut spi0 = Spi::new(
            p.SPI0,
            p.P13.reborrow(),
            p.P11.reborrow(),
            p.P10.reborrow(),
            Irqs,
            spi::Config::default(),
        )
        .unwrap();
        let tx_pat = [0xA5, 0x5A, 0x3C, 0xC3];
        let mut rx_pat = [0u8; 4];
        let spi_res = spi0.transfer(&mut rx_pat, &tx_pat).await;
        line.clear();
        let _ = writeln!(
            line,
            "[4] SPI0 async loopback (SCK=P13 MOSI=P11->MISO=P10): {:?} rx={:02x?} ({})\r",
            spi_res,
            rx_pat,
            if spi_res.is_ok() && rx_pat == tx_pat {
                "PASS"
            } else {
                "FAIL"
            }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    let _ = console.write_all(b"=== selftest complete ===\r\n").await;
    let _ = console.flush().await;
}

#[riscv_rt::entry]
fn main() -> ! {
    let p = bl_hal::init(bl_hal::Config::default());
    EXECUTOR.init(Executor::new()).run(|spawner| {
        spawner.spawn(selftest_task(p).unwrap());
    });
}
