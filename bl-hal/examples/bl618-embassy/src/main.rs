#![no_std]
#![no_main]

use core::fmt::Write as _;

use bl_hal::mode::Async;
use bl_hal::peripherals::UART0;
use bl_hal::uart::{Config as UartConfig, Uart};
use embassy_executor::Executor;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_time::{Instant, Timer};
use embedded_io_async::Write as _;
use heapless::String;
use panic_halt as _;
use static_cell::StaticCell;

static EXECUTOR: StaticCell<Executor> = StaticCell::new();
static REPORTS: Channel<CriticalSectionRawMutex, Wake, 4> = Channel::new();

struct Wake {
    interval_ms: u64,
    elapsed_us: u64,
}

#[embassy_executor::task(pool_size = 2)]
async fn timer_task(interval_ms: u64) {
    loop {
        let before = Instant::now();
        Timer::after_millis(interval_ms).await;
        REPORTS
            .send(Wake {
                interval_ms,
                elapsed_us: before.elapsed().as_micros(),
            })
            .await;
    }
}

#[embassy_executor::task]
async fn report_task(mut uart: Uart<'static, UART0, Async>) {
    let mut line = String::<96>::new();
    let xclk = bl_hal::clocks::clocks().xclk_hz;
    let _ = writeln!(line, "bl-hal BL618 Embassy start; XCLK {xclk} Hz\r");
    let _ = uart.write_all(line.as_bytes()).await;
    let _ = uart.flush().await;

    loop {
        let Wake {
            interval_ms,
            elapsed_us,
        } = REPORTS.receive().await;
        line.clear();
        let _ = writeln!(line, "timer {interval_ms} ms woke after {elapsed_us} us\r");
        let _ = uart.write_all(line.as_bytes()).await;
        let _ = uart.flush().await;
    }
}

#[unsafe(no_mangle)]
fn main() -> ! {
    let p = bl_hal::init(bl_hal::Config::default());
    let uart = Uart::new(
        p.UART0,
        p.P21,
        p.UART_MUX9,
        p.P22,
        p.UART_MUX10,
        UartConfig::default(),
    )
    .unwrap();

    EXECUTOR.init(Executor::new()).run(|spawner| {
        spawner.spawn(report_task(uart).unwrap());
        spawner.spawn(timer_task(250).unwrap());
        spawner.spawn(timer_task(700).unwrap());
    });
}
