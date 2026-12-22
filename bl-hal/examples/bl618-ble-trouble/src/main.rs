#![no_std]
#![no_main]

use core::fmt::Write as _;
use core::sync::atomic::{AtomicBool, Ordering};

use bl_hal::bind_interrupts;
use bl_hal::ble::{self, BdAddr};
use bl_hal::ble_hci::{self, BleHciRunner, HciState};
use bl_hal::efuse::Efuse;
use bl_hal::interrupt::typelevel::Handler;
use bl_hal::interrupt::{InterruptExt as _, Priority, Trigger};
use bl_hal::pac::Interrupt;
use bl_hal::peripherals;
use bl_hal::uart::{self, Config as UartConfig, Uart};
use embassy_executor::raw;
use embassy_futures::join::join;
use embedded_io_async::Write as _;
use heapless::String;
use panic_halt as _;
use static_cell::StaticCell;
use trouble_host::prelude::*;

static SIGNAL_THREAD: AtomicBool = AtomicBool::new(false);
static THREAD_EXEC: StaticCell<raw::Executor> = StaticCell::new();
static BLE_IRQ_EXEC: StaticCell<raw::Executor> = StaticCell::new();
static BLE_IRQ_EXEC_PTR: core::sync::atomic::AtomicPtr<raw::Executor> =
    core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());

static BLE_IRQ_CTX_TAG: u8 = 0;

#[inline]
fn ble_irq_ctx() -> *mut () {
    core::ptr::addr_of!(BLE_IRQ_CTX_TAG) as *mut ()
}

#[unsafe(export_name = "__pender")]
fn __pender(context: *mut ()) {
    if context == ble_irq_ctx() {
        Interrupt::CLIC_SOFT_PEND.pend();
    } else {
        SIGNAL_THREAD.store(true, Ordering::SeqCst);
    }
}

struct BleIrqExecutorHandler;
impl Handler<bl_hal::interrupt::typelevel::CLIC_SOFT_PEND> for BleIrqExecutorHandler {
    unsafe fn on_interrupt() {
        Interrupt::CLIC_SOFT_PEND.unpend();
        let ptr = BLE_IRQ_EXEC_PTR.load(Ordering::Acquire);
        if !ptr.is_null() {
            // Re-enable MIE so higher-priority hardware IRQs (DM, MTIME) preempt this executor.
            unsafe {
                riscv::interrupt::enable();
                (&*ptr).poll();
                riscv::interrupt::disable();
            }
        }
    }
}

bind_interrupts!(struct Irqs {
    UART0 => uart::InterruptHandler<peripherals::UART0>;
    DM => ble::DmInterruptHandler;
    CLIC_SOFT_PEND => BleIrqExecutorHandler;
});

static HCI_STATE: StaticCell<HciState> = StaticCell::new();
static RESOURCES: StaticCell<HostResources<DefaultPacketPool, 1, 2>> = StaticCell::new();

#[embassy_executor::task]
async fn ble_runner_task(mut ble_runner: BleHciRunner<'static, 'static, ble::SharedBleCrypto>) {
    ble_runner.run().await
}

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
    #[characteristic(uuid = "fff2", read, write, permissions(encrypted), value = *b"BL618-AES-CCM-OK")]
    secret: [u8; 16],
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
    bl_hal::embassy_crypto::install(crypto);
    let wb = bl_hal::wb::Wb::new(p.WB)
        .em32()
        .initialize(pkg)
        .expect("WB init failed");
    let (mut ble, _reunion) = wb.into_ble(bd_addr).expect("BLE init failed");
    ble.enable_dm_irq(Irqs);
    let hci_state = HCI_STATE.init(HciState::new());
    let (controller, ble_runner) = ble_hci::new_shared(ble, hci_state);

    // Run the real-time BLE Link Layer on a preemptive CLIC software IRQ (priority P7)
    // so heavy thread-mode host crypto (e.g. LESC P-256 ECDH) never starves 45 ms BLE events.
    let ble_exec = BLE_IRQ_EXEC.init(raw::Executor::new(ble_irq_ctx()));
    BLE_IRQ_EXEC_PTR.store(ble_exec as *mut raw::Executor, Ordering::Release);
    let soft = Interrupt::CLIC_SOFT_PEND;
    soft.set_trigger(Trigger::RisingEdge);
    // Below the hardware IRQs (DM, MTIME) at the default P0, so they preempt it.
    soft.set_priority(Priority::P7);
    soft.unpend();
    unsafe { soft.enable() };
    ble_exec
        .spawner()
        .make_send()
        .spawn(ble_runner_task(ble_runner).unwrap());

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
            let mut writes = 0u32;
            let mut encrypted = false;
            loop {
                match gatt_conn.next().await {
                    GattConnectionEvent::Disconnected { .. } => break,
                    GattConnectionEvent::PairingComplete { security_level, .. } => {
                        encrypted = security_level.encrypted();
                        line.clear();
                        let _ =
                            writeln!(line, "[TrouBLE] pairing complete (encrypted={encrypted})\r");
                        let _ = console.write_all(line.as_bytes()).await;
                        let _ = console.flush().await;
                    }
                    GattConnectionEvent::Encrypted { security_level, .. } => {
                        encrypted = security_level.encrypted();
                        line.clear();
                        let _ = writeln!(line, "[TrouBLE] link encrypted={encrypted}\r");
                        let _ = console.write_all(line.as_bytes()).await;
                        let _ = console.flush().await;
                    }
                    GattConnectionEvent::Gatt { event } => {
                        match &event {
                            GattEvent::Read(_) => reads += 1,
                            GattEvent::Write(_) => writes += 1,
                            _ => {}
                        }
                        if let Ok(reply) = event.accept() {
                            reply.send().await;
                        }
                    }
                    _ => {}
                }
            }

            line.clear();
            let _ = writeln!(
                line,
                "[TrouBLE] disconnected (enc={encrypted} reads={reads} writes={writes})\r"
            );
            let _ = console.write_all(line.as_bytes()).await;
            let _ = console.flush().await;
        }
    };

    let host_loop = async {
        let _ = runner.run().await;
    };

    let _ = join(host_loop, gatt_loop).await;
}

#[riscv_rt::entry]
fn main() -> ! {
    let p = bl_hal::init(bl_hal::Config::default());
    let exec = THREAD_EXEC.init(raw::Executor::new(core::ptr::null_mut()));
    exec.spawner().spawn(trouble_task(p).unwrap());
    loop {
        unsafe { exec.poll() };
        critical_section::with(|_| {
            if SIGNAL_THREAD.load(Ordering::SeqCst) {
                SIGNAL_THREAD.store(false, Ordering::SeqCst);
            } else {
                unsafe { core::arch::asm!("wfi") };
            }
        });
    }
}
