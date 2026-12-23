#![no_std]
#![no_main]
#![cfg_attr(feature = "softap", allow(dead_code, unused_imports))]

use core::fmt::Write as _;

use bl_hal::bind_interrupts;
use bl_hal::crypto;
use bl_hal::efuse::Efuse;
use bl_hal::uart::{Config as UartConfig, Uart};
use bl_hal::wifi::{ApInfo, Credentials, JoinEntropy, RATE_54M_OFDM, Wifi, WifiNetDriver};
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
    MAC_INT_TX_TRIGGER => bl_hal::wifi::InterruptHandler;
});

#[derive(Clone, Copy)]
struct Target {
    ssid: &'static str,
    bssid: Option<[u8; 6]>,
    passphrase: &'static [u8],
}

impl Target {
    fn scan(self, wifi: &mut Wifi<'_>, channel: u8, best: &mut Option<ApInfo>) {
        let mut aps = [ApInfo::EMPTY; 16];
        let Ok(stats) = wifi.scan_channel(channel, 150, &mut aps) else {
            return;
        };
        for ap in &aps[..stats.aps_found] {
            if ap.ssid_str() == self.ssid
                && (1..=13).contains(&ap.channel)
                && (!self.passphrase.is_empty() || ap.rsn_group_cipher.is_none())
                && self.bssid.is_none_or(|bssid| bssid == ap.bssid)
                && best.is_none_or(|b| ap.rssi_dbm > b.rssi_dbm)
            {
                *best = Some(*ap);
            }
        }
    }
}

#[derive(Default)]
enum Discovery {
    #[default]
    RetryKnown,
    Scanning {
        channel: u8,
        best: Option<ApInfo>,
    },
}

struct Station {
    ap: ApInfo,
    discovery: Discovery,
    target: Target,
    credentials: Credentials<'static>,
    #[cfg(feature = "wpa3")]
    wpa3: Option<Credentials<'static>>,
    trng: bl_hal::trng::Trng<'static>,
}

impl Station {
    fn join(&mut self, wifi: &mut Wifi<'_>, timeout_ms: u32) -> Result<u16, bl_hal::wifi::Error> {
        let mut entropy = JoinEntropy {
            snonce: [0; 32],
            rand: [0; 32],
            mask: [0; 32],
        };
        for random in [&mut entropy.snonce, &mut entropy.rand, &mut entropy.mask] {
            self.trng
                .fill_bytes(random)
                .map_err(|_| bl_hal::wifi::Error::ConnectFailed)?;
        }
        let credentials = &self.credentials;
        #[cfg(feature = "wpa3")]
        let credentials = match &self.wpa3 {
            Some(wpa3) if self.ap.sae_supported => wpa3,
            _ => credentials,
        };
        wifi.join(&self.ap, credentials, entropy, timeout_ms)
    }
}

impl bl_hal::wifi::Reassociate for Station {
    fn poll_discovery(
        &mut self,
        wifi: &mut Wifi<'_>,
    ) -> core::task::Poll<Result<(), bl_hal::wifi::Error>> {
        use core::task::Poll;
        let Discovery::Scanning { channel, best } = &mut self.discovery else {
            return Poll::Ready(Ok(()));
        };
        self.target.scan(wifi, *channel, best);
        if *channel < 13 {
            *channel += 1;
            return Poll::Pending;
        }
        *channel = 1;
        let Some(ap) = best.take() else {
            return Poll::Ready(Err(bl_hal::wifi::Error::ConnectFailed));
        };
        self.ap = ap;
        Poll::Ready(Ok(()))
    }

    fn rejoin(&mut self, wifi: &mut Wifi<'_>) -> Result<(), bl_hal::wifi::Error> {
        // Retry the last channel once. A failed join schedules discovery.
        self.discovery = Discovery::Scanning {
            channel: 1,
            best: None,
        };
        self.join(wifi, 750)?;
        if !wifi.send_null_data()? {
            return Err(bl_hal::wifi::Error::ConnectFailed);
        }
        self.discovery = Discovery::RetryKnown;
        Ok(())
    }
}

static STATION: StaticCell<Station> = StaticCell::new();
static EXECUTOR: StaticCell<Executor> = StaticCell::new();
// DHCP, two echo listeners, and either UDP or two stream listeners.
static RESOURCES: StaticCell<StackResources<5>> = StaticCell::new();

#[cfg(feature = "profile")]
use core::sync::atomic::{AtomicU32, Ordering};

#[cfg(feature = "profile")]
static NET_CYCLES: AtomicU32 = AtomicU32::new(0);

#[embassy_executor::task]
async fn net_task(mut runner: Runner<'static, WifiNetDriver<'static>>) -> ! {
    #[cfg(not(feature = "profile"))]
    runner.run().await;
    #[cfg(feature = "profile")]
    {
        use riscv::register::mcycle;
        let mut run = core::pin::pin!(runner.run());
        core::future::poll_fn(|cx| {
            let start = mcycle::read();
            let poll = run.as_mut().poll(cx);
            let cycles = mcycle::read().wrapping_sub(start);
            NET_CYCLES.fetch_add(cycles as u32, Ordering::Relaxed);
            poll
        })
        .await
    }
}

/// Keep a listener available while the previous connection waits for its
/// final FIN acknowledgement. A single socket refused back-to-back connects.
#[cfg(feature = "tcp-echo")]
#[embassy_executor::task(pool_size = 2)]
async fn echo_task(stack: embassy_net::Stack<'static>) -> ! {
    use embassy_net::tcp::TcpSocket;
    use embassy_time::Duration;

    // Leave room for the stream listeners and diagnostics without shrinking
    // the primary one-way benchmark's send or receive window.
    const CAPACITY: usize = if cfg!(feature = "tcp-bench") {
        10 * 1024
    } else {
        16 * 1024
    };
    let mut rx = [0; CAPACITY];
    let mut tx = [0; CAPACITY];
    let mut buf = [0; 1460];
    loop {
        stack.wait_config_up().await;
        let mut socket = TcpSocket::new(stack, &mut rx, &mut tx);
        socket.set_timeout(Some(Duration::from_secs(15)));
        if socket.accept(5002).await.is_err() {
            Timer::after_millis(100).await;
            continue;
        }
        while let Ok(n) = socket.read(&mut buf).await {
            if n == 0 {
                socket.close();
                let _ = socket.flush().await;
                break;
            }
            if socket.write_all(&buf[..n]).await.is_err() {
                break;
            }
        }
    }
}

// A new SYN can arrive in the same ingress poll as the previous FIN ACK.
// Keep a second socket listening until the primary can accept again.
#[cfg(feature = "tcp-bench")]
#[embassy_executor::task]
async fn spare_stream(stack: embassy_net::Stack<'static>) -> ! {
    let mut rx = [0; 4096];
    let mut tx = [0; 4096];
    loop {
        tcp_bench(stack, &mut rx, &mut tx).await;
    }
}

#[cfg(all(feature = "tcp-bench", feature = "profile", feature = "ht"))]
#[derive(Default)]
struct TxWait {
    port: u16,
    capacity: usize,
    micros: u64,
    submitted: u32,
    queued: usize,
    batches: u32,
    retries: u32,
    rx: u32,
    idle: u32,
    irq: u32,
    errors: u32,
    unacked: u32,
    prefix: u32,
}

#[cfg(all(feature = "tcp-bench", feature = "profile", feature = "ht"))]
static WAITS: embassy_sync::channel::Channel<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    TxWait,
    2,
> = embassy_sync::channel::Channel::new();

#[cfg(all(feature = "tcp-bench", feature = "profile", feature = "ht"))]
#[embassy_executor::task]
async fn report_waits(
    mut console: Uart<'static, bl_hal::peripherals::UART0, bl_hal::mode::Async>,
) -> ! {
    loop {
        let w = WAITS.receive().await;
        let mut line: String<256> = String::new();
        let _ = writeln!(
            line,
            "TCP port={} wait_us={} submitted={} queued={} batches={} retries={} rx={} idle={} irq={} capacity={} errors={} unacked={} prefix={}\r",
            w.port,
            w.micros,
            w.submitted,
            w.queued,
            w.batches,
            w.retries,
            w.rx,
            w.idle,
            w.irq,
            w.capacity,
            w.errors,
            w.unacked,
            w.prefix
        );
        let _ = console.write_all(line.as_bytes()).await;
    }
}

// The peer times each direction separately. Require a verified upload before
// sending the same number of bytes back, with no overlap between transfers.
#[cfg(feature = "tcp-bench")]
async fn tcp_bench(stack: embassy_net::Stack<'_>, rx: &mut [u8], tx: &mut [u8]) -> Option<()> {
    use embassy_net::tcp::TcpSocket;
    use embedded_io_async::Read as _;

    const BLOCKS: u32 = 8192;
    let mut block = [0; 1024];
    let mut socket = TcpSocket::new(stack, rx, tx);
    socket.set_timeout(Some(embassy_time::Duration::from_secs(15)));
    socket.accept(5003).await.ok()?;
    for i in 0..BLOCKS {
        if socket.read_exact(&mut block).await.is_err()
            || block[..4] != i.to_be_bytes()
            || block[4..] != [0x5a; 1020]
        {
            return None;
        }
    }
    #[cfg(all(feature = "profile", feature = "ht"))]
    let mut worst = TxWait {
        port: socket.remote_endpoint()?.port,
        capacity: socket.send_capacity(),
        ..TxWait::default()
    };
    // Include the last ACK wait. A lost tail may never block a write.
    for i in 0..=BLOCKS {
        #[cfg(all(feature = "profile", feature = "ht"))]
        let (queued, before, start) = (
            socket.send_queue(),
            bl_hal::wifi::diagnostics(),
            Instant::now(),
        );
        if i == BLOCKS {
            socket.close();
            socket.flush().await.ok()?;
        } else {
            block[..4].copy_from_slice(&i.to_be_bytes());
            socket.write_all(&block).await.ok()?;
        }
        #[cfg(all(feature = "profile", feature = "ht"))]
        {
            let micros = start.elapsed().as_micros();
            if micros > worst.micros {
                let after = bl_hal::wifi::diagnostics();
                worst = TxWait {
                    port: worst.port,
                    capacity: worst.capacity,
                    micros,
                    submitted: i * 1024,
                    queued,
                    batches: after.tx_batches.wrapping_sub(before.tx_batches),
                    retries: after.tx_retried.wrapping_sub(before.tx_retried),
                    rx: after.ccmp_ok.wrapping_sub(before.ccmp_ok),
                    idle: after.idle_periods.wrapping_sub(before.idle_periods),
                    irq: after.irq_count.wrapping_sub(before.irq_count),
                    errors: after.tx_errors.wrapping_sub(before.tx_errors),
                    unacked: after.tx_unacked.wrapping_sub(before.tx_unacked),
                    prefix: after.tx_prefix.wrapping_sub(before.tx_prefix),
                };
            }
        }
    }
    #[cfg(all(feature = "profile", feature = "ht"))]
    let _ = WAITS.try_send(worst);
    Some(())
}

// Run peer.py on UDP_PEER before boot. Keep the destination fixed at build time.
#[cfg(feature = "udp-bench")]
async fn bench(stack: embassy_net::Stack<'_>) -> Bench {
    use embassy_net::udp::{PacketMetadata, UdpSocket};
    use embassy_time::{Duration, with_deadline};

    const SIZE: usize = 1472;
    let host: core::net::Ipv4Addr = env!("UDP_PEER").parse().expect("UDP_PEER IPv4");
    let peer = embassy_net::IpEndpoint::new(host.into(), 5001);
    // Leave room for two ingress polls before the socket task runs.
    const RX_PACKETS: usize = 16;
    let mut rx_meta = [PacketMetadata::EMPTY; RX_PACKETS];
    // Fill one ten-MPDU bank, including when two datagrams share each MPDU.
    const BURST: usize = if cfg!(feature = "amsdu") { 20 } else { 10 };
    let mut tx_meta = [PacketMetadata::EMPTY; BURST];
    let mut rx = [0; SIZE * RX_PACKETS];
    let mut tx = [0; SIZE * BURST];
    let mut socket = UdpSocket::new(stack, &mut rx_meta, &mut rx, &mut tx_meta, &mut tx);
    socket.bind(5001).unwrap();
    // Let the host initiate the flow, so its UDP socket is ready before timing.
    while !socket
        .recv_from_with(|data, src| src.endpoint == peer && data == b"start")
        .await
    {}
    let mut sent = 0u32;
    #[cfg(feature = "profile")]
    NET_CYCLES.store(0, Ordering::Relaxed);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        // The zeroed TX ring holds only SIZE-byte packets until the end record.
        // Reuse the padding and write just the sequence number in place.
        socket
            .send_to_with(SIZE, peer, |data| {
                data[..4].copy_from_slice(&sent.to_be_bytes());
                (SIZE, ())
            })
            .await
            .unwrap();
        sent += 1;
    }
    socket.flush().await;
    let elapsed = start.elapsed().as_micros() as u32;
    #[cfg(feature = "profile")]
    let tx_cycles = NET_CYCLES.swap(0, Ordering::Relaxed);
    // Repeat the short end record in case a datagram is lost.
    let mut end = [0; 8];
    end[..4].copy_from_slice(&sent.to_be_bytes());
    end[4..].copy_from_slice(&elapsed.to_be_bytes());
    for _ in 0..3 {
        socket.send_to(&end, peer).await.unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut received = 0;
    let mut next = 0;
    let sequence = |data: &[u8], src: embassy_net::udp::UdpMetadata| {
        (src.endpoint == peer && data.len() == SIZE)
            .then(|| u32::from_be_bytes(data[..4].try_into().unwrap()))
    };
    while let Ok(seq) = with_deadline(deadline, socket.recv_from_with(sequence)).await {
        if let Some(seq) = seq
            && seq >= next
        {
            received += 1;
            next = seq.saturating_add(1);
        }
    }
    Bench {
        sent,
        received,
        #[cfg(feature = "profile")]
        tx_cycles,
        #[cfg(feature = "profile")]
        rx_cycles: NET_CYCLES.load(Ordering::Relaxed),
    }
}

#[cfg(feature = "udp-bench")]
struct Bench {
    sent: u32,
    received: u32,
    #[cfg(feature = "profile")]
    tx_cycles: u32,
    #[cfg(feature = "profile")]
    rx_cycles: u32,
}

#[cfg(feature = "softap")]
fn inet_checksum(data: &[u8]) -> u16 {
    let mut sum = 0u32;
    let mut i = 0;
    while i + 1 < data.len() {
        sum += u32::from(u16::from_be_bytes([data[i], data[i + 1]]));
        i += 2;
    }
    if i < data.len() {
        sum += u32::from(data[i]) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

#[cfg(feature = "softap")]
fn softap_arp_or_icmp(
    eth: &[u8],
    ap_mac: &[u8; 6],
    ap_ip: &[u8; 4],
    out: &mut [u8],
) -> Option<usize> {
    if eth.len() < 42 {
        return None;
    }
    // ARP Request for ap_ip -> ARP Reply
    if eth[12..14] == [0x08, 0x06] && eth[20..22] == [0x00, 0x01] && &eth[38..42] == ap_ip {
        out[0..6].copy_from_slice(&eth[6..12]);
        out[6..12].copy_from_slice(ap_mac);
        out[12..20].copy_from_slice(&eth[12..20]);
        out[20..22].copy_from_slice(&[0x00, 0x02]); // Reply
        out[22..28].copy_from_slice(ap_mac);
        out[28..32].copy_from_slice(ap_ip);
        out[32..38].copy_from_slice(&eth[22..28]);
        out[38..42].copy_from_slice(&eth[28..32]);
        return Some(42);
    }
    // IPv4 ICMP Echo Request for ap_ip -> ICMP Echo Reply
    if eth[12..14] == [0x08, 0x00] && eth.len() >= 14 + 28 && eth[14] == 0x45 && eth[23] == 1 {
        let ip_len = usize::from(u16::from_be_bytes([eth[16], eth[17]]));
        if ip_len < 28 || 14 + ip_len > eth.len() || &eth[30..34] != ap_ip || eth[34] != 8 {
            return None;
        }
        let total = 14 + ip_len;
        out[0..6].copy_from_slice(&eth[6..12]);
        out[6..12].copy_from_slice(ap_mac);
        out[12..total].copy_from_slice(&eth[12..total]);
        // Swap src/dst IP
        out[26..30].copy_from_slice(ap_ip);
        out[30..34].copy_from_slice(&eth[26..30]);
        out[24..26].fill(0);
        let ip_csum = inet_checksum(&out[14..34]);
        out[24..26].copy_from_slice(&ip_csum.to_be_bytes());
        // ICMP Echo Reply (type 0)
        out[34] = 0;
        out[36..38].fill(0);
        let icmp_csum = inet_checksum(&out[34..total]);
        out[36..38].copy_from_slice(&icmp_csum.to_be_bytes());
        return Some(total);
    }
    None
}

#[riscv_rt::entry]
fn main() -> ! {
    // The RAM loader invalidates both caches before jumping. Enable them after
    // BSS initialization, before any DMA. Wi-Fi and SEC_ENG use uncached
    // aliases of separate, cache-line-aligned buffers.
    unsafe {
        core::arch::asm!(
            "fence",
            ".word 0x0030000b", // E907 dcache.ciall
            "csrsi 0x7c1, 15",  // MHCR: I-cache, D-cache, write-back, write-allocate
            "fence",
            "fence.i",
        );
    }
    let executor = EXECUTOR.init(Executor::new());
    executor.run(|spawner| {
        spawner.spawn(wifi_main(spawner).unwrap());
    })
}

#[embassy_executor::task]
async fn wifi_main(#[allow(unused_variables)] spawner: Spawner) {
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
    let _ = writeln!(
        line,
        "\r\n=== bl-hal BL616/BL618 pure-Rust Wi-Fi DHCP + Ping ===\r"
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    #[cfg(feature = "profile")]
    {
        line.clear();
        let em = bl_hal::pac::GLB.sram_cfg3().read().em_sel().to_bits();
        let _ = writeln!(line, "GLB SRAM_CFG3 EM_SEL={em:#x}\r");
        let _ = console.write_all(line.as_bytes()).await;
    }

    let efuse = Efuse::new(p.EFUSE);
    let mac = efuse
        .mac_address()
        .unwrap_or([0x02, 0xB6, 0x16, 0x00, 0x00, 0x01]);

    let mut parts = crypto::split(p.SEC_ENG);
    let mut seed_bytes = [0u8; 8];
    parts
        .trng
        .fill_bytes(&mut seed_bytes)
        .expect("network seed");
    #[allow(unused_variables)]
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
        // Independent OpenSSL AES-128-CCM tags. The second case crosses two
        // DMA boundaries, ends in a partial block and uses one AAD block.
        let ok = ok && buf == [0xa5; 1472] && tag == 0xf61ed03a25464888u64.to_be_bytes();
        let mut short_nonce = nonce;
        short_nonce[0] = 0x12;
        let short = parts
            .aes
            .ccm_encrypt_128(&key, &short_nonce, &aad[..8], &mut buf[..513]);
        let ok = ok && short == Ok(0xf1d7ae3208e1c4b9u64.to_be_bytes());
        line.clear();
        let _ = writeln!(
            line,
            "SEC_ENG HW AES-128-CCM (1472B): enc={}us dec={}us ok={}\r",
            enc_us, dec_us, ok
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    let wb = bl_hal::wb::Wb::new(p.WB)
        .initialize(efuse.device_info().package)
        .expect("wb init");
    let (wifi, _wb_reunion) = wb.into_wifi().expect("wifi init");
    #[cfg(feature = "wpa3")]
    let mut wifi = wifi.with_hw_crypto(parts.aes, parts.sha, parts.pka);
    #[cfg(not(feature = "wpa3"))]
    let mut wifi = wifi.with_hw_crypto(parts.aes, parts.sha);
    #[cfg(feature = "ht")]
    {
        use bl_hal::wifi::RxStorage;
        // WRAM keeps the 43 KiB window out of OCRAM; `init` builds it in place.
        bl_hal::wram_bss! {
            static WINDOW: RxStorage;
        }
        wifi = wifi.with_rx_window(WINDOW.init(RxStorage::new()));
    }
    #[cfg(feature = "amsdu")]
    {
        use bl_hal::wifi::TxStorage;
        static TX: static_cell::ConstStaticCell<TxStorage> =
            static_cell::ConstStaticCell::new(TxStorage::new());
        wifi = wifi.with_tx_storage(TX.take());
    }
    wifi.set_mac_address(mac);
    wifi.set_data_rate(RATE_54M_OFDM);

    let target_ssid = option_env!("WIFI_SSID").unwrap_or("");
    if target_ssid.is_empty() {
        let _ = console.write_all(b"Set WIFI_SSID at build time.\r\n").await;
        let _ = console.flush().await;
        return;
    }
    let target_pass = option_env!("WIFI_PASSWORD").unwrap_or("");

    #[cfg(feature = "softap")]
    {
        use bl_hal::wifi::{SoftAp, SoftApConfig, SoftApEntropy, SoftApSecurity};
        let mut gtk = [0u8; 16];
        let mut igtk = [0u8; 16];
        let mut secret = [0u8; 32];
        parts.trng.fill_bytes(&mut gtk).expect("gtk trng");
        parts.trng.fill_bytes(&mut igtk).expect("igtk trng");
        parts.trng.fill_bytes(&mut secret).expect("secret trng");
        let security = if target_pass.is_empty() {
            SoftApSecurity::Open
        } else {
            #[cfg(feature = "wpa3")]
            {
                SoftApSecurity::Wpa3Sae(target_pass.as_bytes())
            }
            #[cfg(not(feature = "wpa3"))]
            {
                SoftApSecurity::Wpa2Psk(target_pass.as_bytes())
            }
        };
        let cfg = SoftApConfig {
            ssid: target_ssid.as_bytes(),
            channel: 6,
            beacon_interval_tu: 100,
            security,
        };
        let mut ap =
            SoftAp::new(mac, &cfg, SoftApEntropy { gtk, igtk, secret }).expect("softap init");
        wifi.set_ap_mode(cfg.channel).expect("ap mode");
        let ap_ip = [10u8, 61, 8, 1];
        line.clear();
        let _ = writeln!(
            line,
            "SoftAP UP! SSID=\"{}\" ch={} wpa2={} IP=10.61.8.1 MAC={:02x?}\r",
            target_ssid,
            cfg.channel,
            !target_pass.is_empty(),
            mac
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;

        let mut rx_eth = [0u8; 1536];
        let mut tx_eth = [0u8; 1536];
        let mut last_auth = 0usize;
        let mut pings = 0u32;
        loop {
            if let Ok(Some(n)) = wifi.poll_softap(&mut ap, &mut rx_eth)
                && let Some(rlen) = softap_arp_or_icmp(&rx_eth[..n], &mac, &ap_ip, &mut tx_eth)
            {
                let _ = wifi.send_softap_ethernet(&mut ap, &tx_eth[..rlen]);
                if tx_eth[12..14] == [0x08, 0x00] {
                    pings += 1;
                    line.clear();
                    let _ = writeln!(line, "SoftAP ICMP echo reply #{pings}\r");
                    let _ = console.write_all(line.as_bytes()).await;
                }
            }
            let auth = ap.authorized_count();
            if auth != last_auth {
                last_auth = auth;
                line.clear();
                let _ = writeln!(line, "SoftAP authorized stations: {auth}\r");
                let _ = console.write_all(line.as_bytes()).await;
            }
            Timer::after_micros(200).await;
        }
    }

    #[cfg(not(feature = "softap"))]
    {
        // Pin repeated benchmarks to a single radio without changing the normal
        // strongest-match policy. An invalid pin must never turn into a wildcard.
        const BSSID: Option<[u8; 6]> = match option_env!("WIFI_BSSID") {
            None => None,
            Some(value) => {
                assert!(
                    value.len() == 12 && value.as_bytes()[0] != b'+',
                    "WIFI_BSSID: expected 12 hex digits"
                );
                let Ok(mac) = u64::from_str_radix(value, 16) else {
                    panic!("WIFI_BSSID: expected 12 hex digits");
                };
                let [_, _, a, b, c, d, e, f] = mac.to_be_bytes();
                Some([a, b, c, d, e, f])
            }
        };

        line.clear();
        let _ = writeln!(
            line,
            "MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} | scanning ch 1..13 for \"{}\"...\r",
            mac[0], mac[1], mac[2], mac[3], mac[4], mac[5], target_ssid
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;

        let target = Target {
            ssid: target_ssid,
            passphrase: target_pass.as_bytes(),
            bssid: BSSID,
        };
        let ap = loop {
            let mut best = None;
            for ch in 1..=13 {
                target.scan(&mut wifi, ch, &mut best);
            }
            if let Some(ap) = best {
                break ap;
            }
            let _ = console
                .write_all(b"No matching AP; retrying in 2 s\r\n")
                .await;
            Timer::after_secs(2).await;
        };

        line.clear();
        let _ = writeln!(
            line,
            "Connecting to \"{}\" ch={} (wpa2={} sae={} mfpr={}) rssi={}dBm bssid={:02x?}\r",
            ap.ssid_str(),
            ap.channel,
            !target_pass.is_empty(),
            ap.sae_supported,
            ap.mfpr,
            ap.rssi_dbm,
            ap.bssid
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;

        let ssid = target_ssid.as_bytes();
        let credentials = if target_pass.is_empty() {
            Credentials::OPEN
        } else {
            wifi.wpa2_credentials(ssid, target.passphrase)
                .expect("WPA2 key derivation failed")
        };
        #[cfg(feature = "wpa3")]
        let wpa3 = (!target_pass.is_empty()).then(|| {
            wifi.wpa3_credentials(ssid, target.passphrase)
                .expect("WPA3 key derivation failed")
        });
        let station = STATION.init(Station {
            ap,
            target,
            credentials,
            #[cfg(feature = "wpa3")]
            wpa3,
            discovery: Discovery::RetryKnown,
            trng: parts.trng,
        });
        let t_conn = Instant::now();
        match station.join(&mut wifi, 5000) {
            Ok(aid) => {
                let conn_ms = t_conn.elapsed().as_millis();
                let null_ack = wifi.send_null_data().unwrap_or(false);
                line.clear();
                let _ = writeln!(
                    line,
                    "Associated! AID={} ({}ms w/ HW SHA-1) null_keepalive_ack={} | starting DHCP (HW AES-CCM)...\r",
                    aid, conn_ms, null_ack
                );
                let _ = console.write_all(line.as_bytes()).await;
                let _ = console.flush().await;
            }
            Err(e) => {
                line.clear();
                let _ = writeln!(line, "Connect failed: {:?}, retrying after backoff\r", e);
                let _ = console.write_all(line.as_bytes()).await;
                let _ = console.flush().await;
            }
        }

        #[cfg(feature = "ht")]
        {
            line.clear();
            let _ = writeln!(line, "PHY {:?}\r", wifi.mode());
            let _ = console.write_all(line.as_bytes()).await;
        }
        let driver = WifiNetDriver::new(wifi, Irqs).with_recovery(station);
        #[cfg(feature = "power-save")]
        let driver = driver.with_idle_power_save();
        #[cfg(feature = "ht")]
        let driver = driver.with_tx_irq(Irqs);
        // A rejoining AP can acknowledge 802.11 frames before forwarding the
        // first DHCP discovery. Do not spend ten seconds waiting for that offer.
        let mut dhcp = DhcpConfig::default();
        dhcp.retry_config.discover_timeout = core::time::Duration::from_secs(2).into();
        let config = NetConfig::dhcpv4(dhcp);
        let (stack, runner) =
            embassy_net::new(driver, config, RESOURCES.init(StackResources::new()), seed);
        spawner.spawn(net_task(runner).unwrap());
        #[cfg(feature = "tcp-echo")]
        for _ in 0..2 {
            spawner.spawn(echo_task(stack).unwrap());
        }

        loop {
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
                d.irq_count,
                d.ccmp_ok,
                d.ccmp_fail,
                d.rx1_pending,
                d.rx2_pending,
                d.txrx_int_status
            );
            let _ = console.write_all(line.as_bytes()).await;
            let _ = console.flush().await;
            Timer::after_secs(1).await;
        }

        #[cfg(feature = "udp-bench")]
        {
            stack.wait_config_up().await;
            let result = bench(stack).await;
            #[cfg(feature = "profile")]
            {
                line.clear();
                let _ = writeln!(
                    line,
                    "Runner cycles tx={} rx={} irq={} status={:#x}\r",
                    result.tx_cycles,
                    result.rx_cycles,
                    bl_hal::wifi::diagnostics().irq_count,
                    bl_hal::wifi::diagnostics().txrx_int_status
                );
                let _ = console.write_all(line.as_bytes()).await;
            }
            #[cfg(feature = "ht")]
            {
                line.clear();
                let setup = bl_hal::wifi::rx_setup();
                let _ = writeln!(
                    line,
                    "RX setup requests={} expired={} declined={} unacked={} unknown_bar={} tids={:#x}\r",
                    setup.requests,
                    setup.expired,
                    setup.declined,
                    setup.unacked_responses,
                    setup.unknown_bars,
                    setup.installed_tids
                );
                let _ = console.write_all(line.as_bytes()).await;
                line.clear();
                let d = bl_hal::wifi::diagnostics();
                let _ = writeln!(
                    line,
                    "TX A-MPDU batches={} retried={} prefix={} errors={} unacked={}\r",
                    d.tx_batches, d.tx_retried, d.tx_prefix, d.tx_errors, d.tx_unacked
                );
                let _ = console.write_all(line.as_bytes()).await;
                line.clear();
                let _ = writeln!(
                    line,
                    "RX ring near_full={} resyncs={} reorder_full={} skipped={}\r",
                    d.rx_near_full, d.rx_resyncs, d.ba_full, d.ba_skipped
                );
                let _ = console.write_all(line.as_bytes()).await;
            }
            #[cfg(feature = "ht")]
            {
                let d = bl_hal::wifi::diagnostics();
                line.clear();
                let _ = writeln!(
                    line,
                    "BA accepted={} released={} buffered={} recovered={} ccmp_fail={} he_rx={} he_tx={}\r",
                    d.ba_accepted,
                    d.ba_released,
                    d.ba_buffered,
                    d.ba_recovered,
                    d.ccmp_fail,
                    d.he_rx,
                    d.he_tx
                );
                let _ = console.write_all(line.as_bytes()).await;
            }
            line.clear();
            let _ = writeln!(
                line,
                "UDP sent={} received_in_order={} (1472B)\r",
                result.sent, result.received
            );
            let _ = console.write_all(line.as_bytes()).await;
            let _ = console.flush().await;
        }

        #[cfg(feature = "tcp-bench")]
        {
            // Never delay re-arming the primary listener for a UART write. Doing
            // so steers the next connection to the smaller spare socket.
            #[cfg(all(feature = "profile", feature = "ht"))]
            spawner.spawn(report_waits(console).unwrap());
            let mut rx = [0; 24 * 1024];
            let mut tx = [0; 20 * 1460];
            spawner.spawn(spare_stream(stack).unwrap());
            loop {
                tcp_bench(stack, &mut rx, &mut tx).await;
            }
        }
        #[cfg(not(feature = "tcp-bench"))]
        loop {
            Timer::after_secs(5).await;
            #[cfg(feature = "power-save")]
            {
                line.clear();
                let _ = writeln!(
                    line,
                    "MAC idle periods={}\r",
                    bl_hal::wifi::diagnostics().idle_periods
                );
                let _ = console.write_all(line.as_bytes()).await;
            }
        }
    }
}
