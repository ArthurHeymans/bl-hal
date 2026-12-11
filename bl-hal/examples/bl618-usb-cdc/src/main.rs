#![no_std]
#![no_main]

use core::fmt::Write as _;

use bl_hal::bind_interrupts;
use bl_hal::peripherals;
use bl_hal::uart::{self, Config as UartConfig, Uart};
use bl_hal::usb::{self, Driver};
use embassy_executor::Executor;
use embassy_futures::join::join;
use embassy_usb::class::cdc_acm::{CdcAcmClass, State};
use embassy_usb::{Builder, Config as UsbConfig};
use embedded_io_async::Write as _;
use static_cell::StaticCell;

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    struct RawUart0;
    impl core::fmt::Write for RawUart0 {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let regs = bl_hal::pac::UART0;
            for b in s.bytes() {
                while regs.fifo_config_1().read().tx_fifo_cnt() == 0 {}
                regs.fifo_wdata().write_value(b);
            }
            Ok(())
        }
    }
    let _ = writeln!(RawUart0, "\r\nPANIC: {info}\r");
    loop {
        core::hint::spin_loop();
    }
}

bind_interrupts!(struct Irqs {
    UART0 => uart::InterruptHandler<peripherals::UART0>;
    USB => usb::InterruptHandler;
});

static EXECUTOR: StaticCell<Executor> = StaticCell::new();

#[embassy_executor::task]
async fn usb_task(p: bl_hal::Peripherals) {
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

    let _ = console
        .write_all(b"=== bl-hal BL618 USB CDC-ACM demo ===\r\n")
        .await;
    let _ = console.flush().await;

    let driver = Driver::new(p.USB, Irqs, usb::Config { high_speed: false });

    let mut config = UsbConfig::new(0x349B, 0x6180);
    config.manufacturer = Some("bl-hal");
    config.product = Some("BL618 USB CDC-ACM");
    config.serial_number = Some("BL618-0001");
    config.max_power = 100;
    config.max_packet_size_0 = 64;

    let mut config_descriptor = [0; 256];
    let mut bos_descriptor = [0; 256];
    let mut control_buf = [0; 64];
    let mut state = State::new();

    let mut builder = Builder::new(
        driver,
        config,
        &mut config_descriptor,
        &mut bos_descriptor,
        &mut [],
        &mut control_buf,
    );

    let mut class = CdcAcmClass::new(&mut builder, &mut state, 64);
    let mut usb = builder.build();

    let _ = console
        .write_all(b"USB built, starting usb.run()...\r\n")
        .await;
    let _ = console.flush().await;

    let usb_fut = usb.run();
    let echo_fut = async {
        let mut buf = [0u8; 64];
        loop {
            class.wait_connection().await;
            let _ = console.write_all(b"USB CDC connected!\r\n").await;
            let _ = console.flush().await;
            let _ = class
                .write_packet(b"Hello from bl-hal BL618 USB!\r\n")
                .await;

            while let Ok(n) = class.read_packet(&mut buf).await {
                if n > 0 {
                    let _ = class.write_packet(&buf[..n]).await;
                }
            }
            let _ = console.write_all(b"USB CDC disconnected\r\n").await;
            let _ = console.flush().await;
        }
    };

    join(usb_fut, echo_fut).await;
}

#[unsafe(no_mangle)]
fn main() -> ! {
    let p = bl_hal::init(bl_hal::Config::default());
    EXECUTOR.init(Executor::new()).run(|spawner| {
        spawner.spawn(usb_task(p).unwrap());
    });
}
