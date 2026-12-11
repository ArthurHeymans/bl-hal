#![no_std]
#![no_main]

use core::fmt::Write as _;

use bl_hal::bind_interrupts;
use bl_hal::crypto;
use bl_hal::efuse::Efuse;
use bl_hal::uart::{Config as UartConfig, Uart};
use bl_hal::wifi::{ApInfo, RATE_54M_OFDM, Wifi, WifiNetDriver};
use embassy_executor::{Executor, Spawner};
use embassy_net::{Config as NetConfig, DhcpConfig, Runner, StackResources};
use embassy_time::{Instant, Timer};
use embedded_io_async::Write as _;
use heapless::String;
use panic_halt as _;
use static_cell::StaticCell;

bind_interrupts!(struct Irqs {
    UART0 => bl_hal::uart::InterruptHandler<bl_hal::peripherals::UART0>;
    WIFI => bl_hal::wifi::InterruptHandler;
});

static EXECUTOR: StaticCell<Executor> = StaticCell::new();
static RESOURCES: StaticCell<StackResources<3>> = StaticCell::new();

#[embassy_executor::task]
async fn net_task(mut runner: Runner<'static, WifiNetDriver<'static>>) -> ! {
    runner.run().await
}

#[unsafe(no_mangle)]
extern "C" fn main() -> ! {
    let executor = EXECUTOR.init(Executor::new());
    executor.run(|spawner| {
        spawner.spawn(wifi_main(spawner).unwrap());
    })
}

#[embassy_executor::task]
async fn wifi_main(spawner: Spawner) {
    let p = bl_hal::init(bl_hal::Config::default());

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

    let mut line: String<160> = String::new();
    let _ = writeln!(line, "\r\n=== bl-hal BL616/BL618 pure-Rust Wi-Fi DHCP + Ping ===\r");
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    let efuse = Efuse::new(p.EFUSE);
    let mac = efuse
        .mac_address()
        .unwrap_or([0x02, 0xB6, 0x16, 0x00, 0x00, 0x01]);

    let mut parts = crypto::split(p.SEC_ENG);
    let mut snonce = [0u8; 32];
    let _ = parts.trng.fill_bytes(&mut snonce);
    let mut seed_bytes = [0u8; 8];
    let _ = parts.trng.fill_bytes(&mut seed_bytes);
    let seed = u64::from_le_bytes(seed_bytes);

    // Quick on-silicon benchmark of SEC_ENG hardware AES-128-CCM (1472B payload)
    {
        let key = [0x42u8; 16];
        let nonce = [0x11u8; 13];
        let aad = [0x22u8; 24];
        let mut buf = [0xA5u8; 1472];
        let t0 = Instant::now();
        let tag = parts
            .aes
            .ccm_encrypt_128(&key, &nonce, &aad, &mut buf)
            .expect("hw ccm enc");
        let enc_us = t0.elapsed().as_micros();
        let t1 = Instant::now();
        let ok = parts
            .aes
            .ccm_decrypt_128(&key, &nonce, &aad, &mut buf, &tag)
            .expect("hw ccm dec");
        let dec_us = t1.elapsed().as_micros();
        line.clear();
        let _ = writeln!(
            line,
            "SEC_ENG HW AES-128-CCM (1472B): enc={}us dec={}us ok={}\r",
            enc_us, dec_us, ok
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    let mut wifi = Wifi::new(p.WIFI).expect("wifi init").with_hw_aes(parts.aes);
    wifi.set_mac_address(mac);
    wifi.set_data_rate(RATE_54M_OFDM);

    let target_ssid = option_env!("WIFI_SSID").unwrap_or("");
    let target_pass = option_env!("WIFI_PASSWORD").unwrap_or("");

    line.clear();
    let _ = writeln!(
        line,
        "MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} | scanning ch 1..13 for \"{}\"...\r",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5], target_ssid
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    let mut aps = [ApInfo::EMPTY; 16];
    let mut found = 0usize;
    for ch in 1u8..=13 {
        if found >= aps.len() {
            break;
        }
        if let Ok(st) = wifi.scan_channel(ch, 150, &mut aps[found..]) {
            found += st.aps_found;
        }
    }

    let mut best: Option<ApInfo> = None;
    for ap in &aps[..found] {
        line.clear();
        let _ = writeln!(
            line,
            "  AP ch={:2} rssi={:4}dBm rsn={} bssid={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} ssid=\"{}\"\r",
            ap.channel,
            ap.rssi_dbm,
            ap.rsn_group_cipher.is_some(),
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

        if !target_ssid.is_empty() && ap.ssid_str() == target_ssid {
            if best.is_none_or(|b| ap.rssi_dbm > b.rssi_dbm) {
                best = Some(*ap);
            }
        }
    }

    let Some(ap) = best else {
        line.clear();
        let _ = writeln!(
            line,
            "Target SSID \"{}\" not found (pass WIFI_SSID=... WIFI_PASSWORD=... at build time).\r",
            target_ssid
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
        loop {
            Timer::after_secs(10).await;
        }
    };

    line.clear();
    let _ = writeln!(
        line,
        "Connecting to \"{}\" ch={} (wpa2={})...\r",
        ap.ssid_str(),
        ap.channel,
        !target_pass.is_empty()
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    let t_conn = Instant::now();
    let conn = if target_pass.is_empty() {
        wifi.connect_open(&ap, 5000)
    } else {
        wifi.connect_wpa2_with_sha(&ap, target_pass.as_bytes(), snonce, Some(&mut parts.sha), 5000)
    };

    match conn {
        Ok(aid) => {
            let conn_ms = t_conn.elapsed().as_millis();
            let null_ack = wifi.send_null_data().unwrap_or(false);
            line.clear();
            let _ = writeln!(
                line,
                "Associated! AID={} ({}ms w/ HW SHA-1) null_keepalive_ack={} | starting DHCP (HW AES-CCM, 54M OFDM)...\r",
                aid, conn_ms, null_ack
            );
            let _ = console.write_all(line.as_bytes()).await;
            let _ = console.flush().await;
        }
        Err(e) => {
            line.clear();
            let _ = writeln!(line, "Connect failed: {:?}\r", e);
            let _ = console.write_all(line.as_bytes()).await;
            let _ = console.flush().await;
            loop {
                Timer::after_secs(10).await;
            }
        }
    }

    let driver = WifiNetDriver::new(wifi, Irqs);
    let config = NetConfig::dhcpv4(DhcpConfig::default());
    let (stack, runner) = embassy_net::new(driver, config, RESOURCES.init(StackResources::new()), seed);
    spawner.spawn(net_task(runner).unwrap());

    for _ in 0..10 {
        if let Some(cfg) = stack.config_v4() {
            line.clear();
            let _ = writeln!(
                line,
                "DHCP UP! IP={} gw={:?} -> ready to answer ICMP pings!\r",
                cfg.address, cfg.gateway
            );
            let _ = console.write_all(line.as_bytes()).await;
            let _ = console.flush().await;
            break;
        }
        let d = bl_hal::wifi::diagnostics();
        line.clear();
        let _ = writeln!(
            line,
            "  waiting DHCP... irq={} ccmp_ok={} ccmp_fail={} rx1={} rx2={} int={:#x}\r",
            d.irq_count, d.ccmp_ok, d.ccmp_fail, d.rx1_pending, d.rx2_pending, d.txrx_int_status
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
        Timer::after_secs(1).await;
    }

    loop {
        Timer::after_secs(5).await;
    }
}
