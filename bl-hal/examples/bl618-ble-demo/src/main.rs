#![no_std]
#![no_main]

use core::fmt::Write as _;

use bl_hal::ble::{AddrType, AdvChannels, AdvPacket, AdvPduType, BdAddr, Ble};
use bl_hal::bind_interrupts;
use bl_hal::efuse;
use bl_hal::peripherals;
use bl_hal::uart::{self, Config as UartConfig, Uart};
use embassy_executor::Executor;
use embassy_time::{Duration, Timer};
use embedded_io_async::Write as _;
use heapless::String;
use panic_halt as _;
use static_cell::StaticCell;

bind_interrupts!(struct Irqs {
    UART0 => uart::InterruptHandler<peripherals::UART0>;
});

static EXECUTOR: StaticCell<Executor> = StaticCell::new();

#[embassy_executor::task]
async fn ble_demo_task(p: bl_hal::Peripherals) {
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
    let _ = writeln!(line, "=== bl-hal BL618 BLE 5.x Stage 1 Demo ===\r");
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    let efuse = efuse::Efuse::new(p.EFUSE);
    let mac = efuse
        .mac_address()
        .unwrap_or([0x7C, 0x3E, 0x82, 0x61, 0x80, 0x01]);
    let bd_addr = BdAddr::from_be_mac(mac);
    let pkg = efuse.device_info().package;

    let mut ble = match Ble::new(p.BLE, pkg, bd_addr) {
        Ok(b) => b,
        Err(e) => {
            line.clear();
            let _ = writeln!(line, "Ble::new failed: {e:?}\r");
            let _ = console.write_all(line.as_bytes()).await;
            let _ = console.flush().await;
            loop {
                Timer::after(Duration::from_secs(1)).await;
            }
        }
    };

    let cal = ble.cal_summary();
    let (hs0, hus0) = ble.sample_clock();
    Timer::after(Duration::from_millis(10)).await;
    let (hs1, hus1) = ble.sample_clock();
    line.clear();
    let _ = writeln!(
        line,
        "BLE init OK: BD_ADDR={:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X} cal=({},{}) clk={}..{} ({}..{})\r",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5],
        cal.vco_freq_lo, cal.vco_freq_hi,
        hs0, hs1, hus0, hus1
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    // Phase 1: Advertise "BL618-BLE" every 20 ms for 4 seconds (200 events).
    // AD Flags (LE General Discoverable + BR/EDR Not Supported) + Complete Local Name "BL618-BLE".
    let adv_data: [u8; 14] = [
        0x02, 0x01, 0x06,
        0x0A, 0x09, b'B', b'L', b'6', b'1', b'8', b'-', b'B', b'L', b'E',
    ];
    let mut adv_ok = 0u32;
    let mut adv_skip = 0u32;
    let mut adv_err = 0u32;
    let mut adv_tx_irqs = 0u32;
    for _ in 0..200u32 {
        match ble.advertise_once(
            AdvPduType::AdvNonConnInd,
            AddrType::Public,
            &adv_data,
            AdvChannels::ALL,
        ) {
            Ok(st) => {
                if st.skipped {
                    adv_skip += 1;
                } else {
                    adv_ok += 1;
                }
                adv_tx_irqs += st.tx_irqs as u32;
            }
            Err(_) => adv_err += 1,
        }
        Timer::after(Duration::from_millis(20)).await;
    }

    line.clear();
    let _ = writeln!(
        line,
        "[ADV] 200 events: ok={adv_ok} tx_irqs={adv_tx_irqs} skip={adv_skip} err={adv_err}\r"
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    // Phase 2: Passive scan for 3 seconds (15 × 200 ms windows).
    let mut total_ok = 0u32;
    let mut total_err = 0u32;
    let mut total_skip = 0u32;
    let mut samples: heapless::Vec<AdvPacket, 12> = heapless::Vec::new();
    for _ in 0..15u32 {
        let res = ble.scan_passive(200, |pkt| {
            if !samples.is_full() && !samples.iter().any(|s| s.addr == pkt.addr) {
                let _ = samples.push(*pkt);
            }
        });
        if let Ok(st) = res {
            total_ok += st.packets_ok;
            total_err += st.packets_err;
            if st.skipped {
                total_skip += 1;
            }
        }
    }

    line.clear();
    let _ = writeln!(
        line,
        "[SCAN] 15x200ms: ok={total_ok} err={total_err} skip={total_skip} unique={}\r",
        samples.len()
    );
    let _ = console.write_all(line.as_bytes()).await;
    for pkt in &samples {
        let be = pkt.addr.to_be_bytes();
        line.clear();
        let _ = write!(
            line,
            "  [RX] {:?} {:?} {:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X} rssi={} len={} data=",
            pkt.pdu_type,
            pkt.addr_type,
            be[0], be[1], be[2], be[3], be[4], be[5],
            pkt.rssi_dbm,
            pkt.data_len
        );
        for &b in pkt.payload().iter().take(16) {
            let _ = write!(line, "{b:02X}");
        }
        let _ = writeln!(line, "\r");
        let _ = console.write_all(line.as_bytes()).await;
    }
    let _ = console.flush().await;

    loop {
        Timer::after(Duration::from_secs(1)).await;
    }
}

#[unsafe(no_mangle)]
fn main() -> ! {
    let p = bl_hal::init(bl_hal::Config::default());
    EXECUTOR.init(Executor::new()).run(|spawner| {
        spawner.spawn(ble_demo_task(p).unwrap());
    });
}
