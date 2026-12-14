#![no_std]
#![no_main]

use core::fmt::Write as _;

use bl_hal::ble::{self, BdAddr};
use bl_hal::ble_hci::{self, HciState};
use bl_hal::bind_interrupts;
use bl_hal::efuse::Efuse;
use bl_hal::peripherals;
use bl_hal::uart::{self, Config as UartConfig, Uart};
use embassy_executor::Executor;
use embassy_futures::join::join3;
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

#[gatt_server]
struct Server {
    battery: BatteryService,
    demo: DemoService,
}

#[gatt_service(uuid = service::BATTERY)]
struct BatteryService {
    #[characteristic(uuid = characteristic::BATTERY_LEVEL, read, value = 95)]
    level: u8,
}

#[gatt_service(uuid = "fff0")]
struct DemoService {
    #[characteristic(uuid = "fff1", read, value = *b"TrouBLE on BL618")]
    greeting: [u8; 16],
}

#[embassy_executor::task]
async fn trouble_task(p: bl_hal::Peripherals) {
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
    let _ = writeln!(line, "=== bl-hal BL618 TrouBLE GATT Peripheral ===\r");
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    let efuse = Efuse::new(p.EFUSE);
    let mac = efuse
        .mac_address()
        .unwrap_or([0x7C, 0x3E, 0x82, 0x61, 0x80, 0x01]);
    let bd_addr = BdAddr::from_be_mac(mac);
    let pkg = efuse.device_info().package;

    let crypto = bl_hal::crypto::split(p.SEC_ENG);
    let wb = bl_hal::wb::Wb::new(p.WB)
        .em32()
        .initialize(pkg)
        .expect("WB init failed");
    let (mut ble, _reunion) = wb.into_ble(bd_addr).expect("BLE init failed");
    ble.enable_dm_irq(Irqs);
    let hci_state = HCI_STATE.init(HciState::new());
    let (controller, mut ble_runner) = ble_hci::new(ble, crypto.trng, crypto.aes, hci_state);

    let resources = RESOURCES.init(HostResources::new());
    let stack = trouble_host::new(controller, resources).build();
    let mut runner = stack.runner();
    let mut peripheral = stack.peripheral();

    let server = Server::new_with_config(GapConfig::Peripheral(PeripheralConfig {
        name: "BL618-TrouBLE",
        appearance: &appearance::power_device::GENERIC_POWER_DEVICE,
    }))
    .expect("GATT server init");

    line.clear();
    let _ = writeln!(
        line,
        "TrouBLE ready: BD_ADDR={:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X} (handles batt=0x{:04X}, demo=0x{:04X})\r",
        mac[0],
        mac[1],
        mac[2],
        mac[3],
        mac[4],
        mac[5],
        server.battery.level.handle,
        server.demo.greeting.handle,
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    let gatt_loop = async {
        let mut adv_data = [0u8; 31];
        let adv_len = AdStructure::encode_slice(
            &[
                AdStructure::Flags(LE_GENERAL_DISCOVERABLE | BR_EDR_NOT_SUPPORTED),
                AdStructure::CompleteServiceUuids16(&[[0x0F, 0x18], [0xF0, 0xFF]]),
                AdStructure::CompleteLocalName(b"BL618-TrouBLE"),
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

            let mut reads = 0u32;
            loop {
                match gatt_conn.next().await {
                    GattConnectionEvent::Disconnected { .. } => break,
                    GattConnectionEvent::Gatt { event } => {
                        if let GattEvent::Read(_) = &event {
                            reads += 1;
                        }
                        if let Ok(reply) = event.accept() {
                            reply.send().await;
                        }
                    }
                    _ => {}
                }
            }

            line.clear();
            let _ = writeln!(line, "[TrouBLE] disconnected (gatt_reads={reads})\r");
            let _ = console.write_all(line.as_bytes()).await;
            let _ = console.flush().await;
        }
    };

    let host_loop = async {
        let _ = runner.run().await;
    };

    let _ = join3(ble_runner.run(), host_loop, gatt_loop).await;
}

#[unsafe(no_mangle)]
fn main() -> ! {
    let p = bl_hal::init(bl_hal::Config::default());
    EXECUTOR.init(Executor::new()).run(|spawner| {
        spawner.spawn(trouble_task(p).unwrap());
    });
}
