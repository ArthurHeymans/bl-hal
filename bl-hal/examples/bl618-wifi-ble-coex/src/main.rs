#![no_std]
#![no_main]

use core::fmt::Write as _;
use core::sync::atomic::{AtomicU32, Ordering};

use bl_hal::ble::{self, BdAddr, Ble};
use bl_hal::ble_hci::{self, HciState};
use bl_hal::bind_interrupts;
use bl_hal::efuse::Efuse;
use bl_hal::peripherals;
use bl_hal::uart::{self, Config as UartConfig, Uart};
use bl_hal::wifi::Wifi;
use embassy_executor::Executor;
use embassy_futures::join::join4;
use embassy_time::{Duration, Timer};
use embedded_io_async::Write as _;
use heapless::String;
use panic_halt as _;
use static_cell::StaticCell;
use trouble_host::prelude::*;

bind_interrupts!(struct Irqs {
    UART0 => uart::InterruptHandler<peripherals::UART0>;
    DM => ble::DmInterruptHandler;
});

static EXECUTOR: StaticCell<Executor> = StaticCell::new();
static HCI_STATE: StaticCell<HciState> = StaticCell::new();
static RESOURCES: StaticCell<HostResources<DefaultPacketPool, 1, 2>> = StaticCell::new();

static WIFI_BEACONS: AtomicU32 = AtomicU32::new(0);
static WIFI_FRAMES: AtomicU32 = AtomicU32::new(0);

#[gatt_server]
struct Server {
    coex: CoexService,
}

#[gatt_service(uuid = "fff0")]
struct CoexService {
    /// Live count of 802.11 beacons received concurrently over Wi-Fi (little-endian u32).
    #[characteristic(uuid = "fff1", read, value = 0)]
    wifi_beacons: u32,
    /// Live count of total 802.11 frames received concurrently over Wi-Fi (little-endian u32).
    #[characteristic(uuid = "fff2", read, value = 0)]
    wifi_frames: u32,
}

#[embassy_executor::task]
async fn coex_task(p: bl_hal::Peripherals) {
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
    let _ = writeln!(line, "=== bl-hal BL616/BL618 Wi-Fi + BLE PTA Coexistence Demo ===\r");
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    let efuse = Efuse::new(p.EFUSE);
    let mac = efuse
        .mac_address()
        .unwrap_or([0x7C, 0x3E, 0x82, 0x61, 0x80, 0x01]);
    let bd_addr = BdAddr::from_be_mac(mac);
    let pkg = efuse.device_info().package;

    // 1. Reserve EM_32K, initialize Wi-Fi on channel 1, then initialize BLE on the shared RF/PTA.
    ble::reserve_exchange_memory().expect("EM_32K reserve failed");
    let mut wifi = Wifi::new(p.WIFI).expect("Wi-Fi init failed");
    wifi.set_mac_address(mac);
    wifi.set_monitor_mode();
    let _ = wifi.set_channel(1);

    let crypto = bl_hal::crypto::split(p.SEC_ENG);
    let mut ble = Ble::new(p.BLE, pkg, bd_addr).expect("BLE init failed");
    ble.enable_dm_irq(Irqs);

    let hci_state = HCI_STATE.init(HciState::new());
    let (controller, mut ble_runner) = ble_hci::new(ble, crypto.trng, crypto.aes, hci_state);

    let resources = RESOURCES.init(HostResources::new());
    let stack = trouble_host::new(controller, resources).build();
    let mut runner = stack.runner();
    let mut peripheral = stack.peripheral();

    let server = Server::new_with_config(GapConfig::Peripheral(PeripheralConfig {
        name: "BL618-Coex",
        appearance: &appearance::power_device::GENERIC_POWER_DEVICE,
    }))
    .expect("GATT server init");

    line.clear();
    let _ = writeln!(
        line,
        "Coex ready: BD_ADDR={:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X} (beacons=0x{:04X}, frames=0x{:04X})\r",
        mac[0],
        mac[1],
        mac[2],
        mac[3],
        mac[4],
        mac[5],
        server.coex.wifi_beacons.handle,
        server.coex.wifi_frames.handle,
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    let wifi_loop = async {
        let mut ticks = 0u32;
        let mut frame = [0u8; 256];

        loop {
            while let Some((len, _, _rssi)) = wifi.poll_rx_raw(&mut frame) {
                let total = WIFI_FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
                if len >= 24 && frame[0] == 0x80 {
                    let b = WIFI_BEACONS.fetch_add(1, Ordering::Relaxed) + 1;
                    let _ = server.set(&server.coex.wifi_beacons, &b);
                }
                let _ = server.set(&server.coex.wifi_frames, &total);
            }

            ticks = ticks.wrapping_add(1);
            if ticks == 200 {
                let b = WIFI_BEACONS.load(Ordering::Relaxed);
                let f = WIFI_FRAMES.load(Ordering::Relaxed);
                let wl_rx = unsafe { (0x2492_0020 as *const u32).read_volatile() };
                let wl_ab = unsafe { (0x2492_0024 as *const u32).read_volatile() };
                let mut msg = String::<128>::new();
                let _ = writeln!(
                    msg,
                    "[Coex 1s] wifi_b={b} wifi_f={f} wl_rx={wl_rx} wl_ab={wl_ab}\r"
                );
                let _ = console.write_all(msg.as_bytes()).await;
                let _ = console.flush().await;
            }

            Timer::after(Duration::from_millis(5)).await;
        }
    };

    let gatt_loop = async {
        let mut adv_data = [0u8; 31];
        let adv_len = AdStructure::encode_slice(
            &[
                AdStructure::Flags(LE_GENERAL_DISCOVERABLE | BR_EDR_NOT_SUPPORTED),
                AdStructure::CompleteServiceUuids16(&[[0xF0, 0xFF]]),
                AdStructure::CompleteLocalName(b"BL618-Coex"),
            ],
            &mut adv_data,
        )
        .unwrap();

        loop {
            let advertiser = peripheral
                .advertise(
                    &Default::default(),
                    Advertisement::ConnectableScannableUndirected {
                        adv_data: &adv_data[..adv_len],
                        scan_data: &[],
                    },
                )
                .await
                .expect("advertise");

            let conn = match advertiser.accept().await {
                Ok(c) => c,
                Err(_) => continue,
            };
            let gatt_conn = match conn.with_attribute_server(&server) {
                Ok(g) => g,
                Err(_) => continue,
            };

            loop {
                match gatt_conn.next().await {
                    GattConnectionEvent::Disconnected { .. } => break,
                    GattConnectionEvent::Gatt { event } => {
                        if let Ok(reply) = event.accept() {
                            reply.send().await;
                        }
                    }
                    _ => {}
                }
            }
        }
    };

    let host_loop = async {
        let _ = runner.run().await;
    };

    let _ = join4(ble_runner.run(), host_loop, gatt_loop, wifi_loop).await;
}

#[unsafe(no_mangle)]
fn main() -> ! {
    let p = bl_hal::init(bl_hal::Config::default());
    EXECUTOR.init(Executor::new()).run(|spawner| {
        spawner.spawn(coex_task(p).unwrap());
    });
}
