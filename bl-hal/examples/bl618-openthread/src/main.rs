#![no_std]
#![no_main]

use core::fmt::Write as _;

use bl_hal::bind_interrupts;
use bl_hal::efuse;
use bl_hal::m154::{self, Channel, Config as RadioConfig};
use bl_hal::peripherals;
use bl_hal::uart::{self, Config as UartConfig, Uart};
use embassy_executor::Executor;
use embassy_futures::select::{Either, select};
use embassy_time::{Duration, Timer};
use embedded_io_async::Write as _;
use heapless::String;
use openthread_driver::{Config as OtConfig, PsduTxInfo, Radio as OtRadio, RadioEvent};
use panic_halt as _;
use static_cell::StaticCell;

bind_interrupts!(struct Irqs {
    UART0 => uart::InterruptHandler<peripherals::UART0>;
    M154_INT => m154::InterruptHandler;
});

static EXECUTOR: StaticCell<Executor> = StaticCell::new();

#[embassy_executor::task]
async fn openthread_task(p: bl_hal::Peripherals) {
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
    let _ = writeln!(
        line,
        "\r\n=== bl-hal BL616/BL618 OpenThread Radio Example ===\r"
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    let efuse = efuse::Efuse::new(p.EFUSE);
    let mac = efuse
        .mac_address()
        .unwrap_or([0x7C, 0x3E, 0x82, 0x61, 0x80, 0x15]);
    let pkg = efuse.device_info().package;
    let ext_addr = u64::from_be_bytes([mac[0], mac[1], mac[2], 0xFF, 0xFE, mac[3], mac[4], mac[5]]);

    let cfg = RadioConfig {
        channel: Channel::new(15).unwrap(),
        pan_id: 0x1234,
        short_addr: 0x6180,
        promiscuous: true,
        csma: true,
    };
    let wb = bl_hal::wb::Wb::new(p.WB)
        .initialize(pkg)
        .expect("WB init failed");
    let (mut radio, _reunion) = wb.into_m154_async(Irqs, cfg);

    let caps = radio.init().await.expect("init failed");
    line.clear();
    let _ = writeln!(
        line,
        "Caps: phy={:?} sens={}dBm tx={}dBm cca={}dBm ext={:#018x}\r",
        caps.phy,
        caps.receive_sensitivity,
        caps.default_tx_power,
        caps.default_cca_threshold,
        ext_addr
    );
    let _ = console.write_all(line.as_bytes()).await;

    let mut ot_cfg = OtConfig::new();
    ot_cfg.pan_id = Some(0x1234);
    ot_cfg.short_addr = Some(0x6180);
    ot_cfg.ext_addr = Some(ext_addr);
    ot_cfg.promiscuous = true;
    radio.set_config(&ot_cfg).await.expect("set_config failed");

    // 1. Energy scan across all 16 IEEE 802.15.4 2.4 GHz channels (11..=26).
    let mut best_ch = 11u8;
    let mut best_rssi = i8::MAX;
    for ch in 11u8..=26 {
        let rssi = radio.energy_scan(ch, 10).await.expect("energy_scan failed");
        if rssi < best_rssi {
            best_rssi = rssi;
            best_ch = ch;
        }
        line.clear();
        let _ = writeln!(line, "  ED ch={ch:2}: {rssi:4} dBm\r");
        let _ = console.write_all(line.as_bytes()).await;
    }
    line.clear();
    let _ = writeln!(line, "Quietest channel: ch={best_ch} ({best_rssi} dBm)\r");
    let _ = console.write_all(line.as_bytes()).await;

    // 2. Enter RX on channel 15 and transmit an IEEE 802.15.4 MAC Beacon Request (cmd 0x07).
    radio.set_receive(15).await.expect("set_receive failed");

    // Frame Control: MAC Command (0x03), Dst Short (2), Src None (0) -> 0x0803, Seq=1,
    // Dst PAN=0xFFFF, Dst Short=0xFFFF, Cmd=0x07 (Beacon Request), + 2-byte FCS placeholder.
    let mut beacon_req = [0x03, 0x08, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0x07, 0x00, 0x00];
    let mut tx_info = PsduTxInfo::new();
    let mut ack_buf = [0u8; 127];
    let tx_res = radio
        .transmit(
            &mut beacon_req,
            &mut tx_info,
            15,
            15,
            Some(-75),
            &mut ack_buf,
        )
        .await;
    let tx_ok = tx_res.is_ok();
    line.clear();
    let _ = writeln!(line, "Beacon Request TX on ch=15: {tx_res:?}\r");
    let _ = console.write_all(line.as_bytes()).await;

    // 3. Listen for 1.5 s via openthread_driver::Radio::next_event.
    let mut rx_buf = [0u8; 127];
    let mut rx_count = 0u32;
    let listen_end = embassy_time::Instant::now() + Duration::from_millis(1500);
    while embassy_time::Instant::now() < listen_end {
        match select(radio.next_event(&mut rx_buf), Timer::at(listen_end)).await {
            Either::First(Ok(RadioEvent::Rx(info))) => {
                rx_count += 1;
                line.clear();
                let _ = writeln!(
                    line,
                    "  [RX #{rx_count}] len={} ch={} rssi={:?} lqi={:?}\r",
                    info.len, info.channel, info.rssi, info.lqi
                );
                let _ = console.write_all(line.as_bytes()).await;
            }
            Either::First(_) => {}
            Either::Second(()) => break,
        }
    }

    radio.set_sleep().await.expect("set_sleep failed");

    let verdict = if tx_ok { "PASS" } else { "FAIL" };
    line.clear();
    let _ = writeln!(
        line,
        "=== OPENTHREAD RADIO CHECK: {verdict} (tx_ok={tx_ok} rx_frames={rx_count}) ===\r"
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    loop {
        Timer::after(Duration::from_secs(5)).await;
    }
}

#[riscv_rt::entry]
fn main() -> ! {
    let p = bl_hal::init(bl_hal::Config::default());
    EXECUTOR.init(Executor::new()).run(|spawner| {
        spawner.spawn(openthread_task(p).unwrap());
    });
}
