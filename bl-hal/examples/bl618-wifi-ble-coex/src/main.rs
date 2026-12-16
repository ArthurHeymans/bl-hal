#![no_std]
#![no_main]

use core::fmt::Write as _;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use bl_hal::ble::{self, BdAddr, SharedBleCrypto};
use bl_hal::ble_hci::{self, BleHciRunner, HciState};
use bl_hal::bind_interrupts;
use bl_hal::efuse::Efuse;
use bl_hal::interrupt::typelevel::Handler;
use bl_hal::interrupt::{InterruptExt as _, Priority, Trigger};
use bl_hal::pac::Interrupt;
use bl_hal::peripherals;
use bl_hal::uart::{self, Config as UartConfig, Uart};
use embassy_executor::raw;
use embassy_futures::join::join3;
use embassy_time::{Duration, Instant, Timer};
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

static WIFI_BEACONS: AtomicU32 = AtomicU32::new(0);
static WIFI_FRAMES: AtomicU32 = AtomicU32::new(0);
static PBKDF2_RUNS: AtomicU32 = AtomicU32::new(0);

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
    /// Number of 4096-round PBKDF2-HMAC-SHA1 derivations completed via shared `SE_SHA_0`.
    #[characteristic(uuid = "fff3", read, value = 0)]
    pbkdf2_runs: u32,
}

#[embassy_executor::task]
async fn ble_runner_task(mut ble_runner: BleHciRunner<'static, 'static, SharedBleCrypto>) {
    ble_runner.run().await
}

#[embassy_executor::task]
async fn coex_task(
    p: bl_hal::Peripherals,
    ble_spawner: embassy_executor::SendSpawner,
) {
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
    let _ = writeln!(
        line,
        "=== bl-hal BL616/BL618 Wi-Fi + BLE Shared-SEC_ENG Coex Demo ===\r"
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    let efuse = Efuse::new(p.EFUSE);
    let mac = efuse
        .mac_address()
        .unwrap_or([0x7C, 0x3E, 0x82, 0x61, 0x80, 0x01]);
    let bd_addr = BdAddr::from_be_mac(mac);
    let pkg = efuse.device_info().package;

    // 1. Install the shared SEC_ENG hub once so Wi-Fi, BLE HCI, and TrouBLE SMP share hardware crypto.
    bl_hal::crypto::install_shared(bl_hal::crypto::split(p.SEC_ENG));

    // 2. Initialize unified WB wireless domain in EM_32K layout and split into Wi-Fi + BLE coex.
    let wb = bl_hal::wb::Wb::new(p.WB)
        .em32()
        .initialize(pkg)
        .expect("WB init failed");
    let (wifi, mut ble, _reunion) = wb.into_wifi_ble(bd_addr).expect("Wi-Fi+BLE coex failed");
    let mut wifi = wifi.with_shared_crypto();
    wifi.set_mac_address(mac);
    wifi.set_monitor_mode();
    let _ = wifi.set_channel(1);

    ble.enable_dm_irq(Irqs);

    let hci_state = HCI_STATE.init(HciState::new());
    let (controller, ble_runner) = ble_hci::new_shared(ble, hci_state);
    ble_spawner.spawn(ble_runner_task(ble_runner).unwrap());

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
        "Coex ready: BD_ADDR={:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X} (beacons=0x{:04X}, frames=0x{:04X}, pbkdf2=0x{:04X})\r",
        mac[0],
        mac[1],
        mac[2],
        mac[3],
        mac[4],
        mac[5],
        server.coex.wifi_beacons.handle,
        server.coex.wifi_frames.handle,
        server.coex.pbkdf2_runs.handle,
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
            // Every 5 s run a full 4096-round WPA2 PBKDF2-HMAC-SHA1 on shared SE_SHA_0
            // (with interrupts enabled so BLE IRQ 12 preempts cleanly during active LESC/GATT).
            if ticks.is_multiple_of(1000) {
                let t0 = Instant::now();
                let res = bl_hal::crypto::with_sha(|sha| {
                    sha.pbkdf2_hmac_sha1(b"coex-passphrase", b"coex-ssid", 4096)
                });
                let dt_ms = t0.elapsed().as_millis();
                if res.is_ok() {
                    let n = PBKDF2_RUNS.fetch_add(1, Ordering::Relaxed) + 1;
                    let _ = server.set(&server.coex.pbkdf2_runs, &n);
                    if n <= 3 || n.is_multiple_of(5) {
                        let b = WIFI_BEACONS.load(Ordering::Relaxed);
                        let f = WIFI_FRAMES.load(Ordering::Relaxed);
                        let mut msg = String::<128>::new();
                        let _ = writeln!(
                            msg,
                            "[Coex] pbkdf2#{n} ({dt_ms} ms) wifi_b={b} wifi_f={f}\r"
                        );
                        let _ = console.write_all(msg.as_bytes()).await;
                        let _ = console.flush().await;
                    }
                }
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
            let _ = conn.set_bondable(false);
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

    let _ = join3(host_loop, gatt_loop, wifi_loop).await;
}

#[riscv_rt::entry]
fn main() -> ! {
    let p = bl_hal::init(bl_hal::Config::default());

    let ble_exec = BLE_IRQ_EXEC.init(raw::Executor::new(ble_irq_ctx()));
    BLE_IRQ_EXEC_PTR.store(ble_exec as *mut _, Ordering::Release);
    let soft = Interrupt::CLIC_SOFT_PEND;
    soft.set_trigger(Trigger::RisingEdge);
    // Below the hardware IRQs (DM, MTIME) at the default P0, so they preempt it.
    soft.set_priority(Priority::P7);
    soft.unpend();
    unsafe { soft.enable() };

    let ble_spawner = ble_exec.spawner().make_send();
    let thread_exec = THREAD_EXEC.init(raw::Executor::new(core::ptr::null_mut()));
    thread_exec
        .spawner()
        .spawn(coex_task(p, ble_spawner).unwrap());

    loop {
        unsafe { thread_exec.poll() };
        riscv::interrupt::free(|| {
            if SIGNAL_THREAD.load(Ordering::SeqCst) {
                SIGNAL_THREAD.store(false, Ordering::SeqCst);
            } else {
                riscv::asm::wfi();
            }
        });
    }
}
