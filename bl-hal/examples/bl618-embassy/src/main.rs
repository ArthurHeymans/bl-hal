#![no_std]
#![no_main]

use core::fmt::Write as _;

use bl_hal::bind_interrupts;
use bl_hal::mode::Async;
use bl_hal::peripherals::{self, UART0};
use bl_hal::uart::{self, Config as UartConfig, Uart, UartRx, UartTx};
use embassy_executor::Executor;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_time::{Instant, Timer};
use embedded_io_async::Write as _;
use heapless::{String, Vec};
use panic_halt as _;
use static_cell::StaticCell;

bind_interrupts!(struct Irqs {
    UART0 => uart::InterruptHandler<peripherals::UART0>;
});

static EXECUTOR: StaticCell<Executor> = StaticCell::new();
static EVENTS: Channel<CriticalSectionRawMutex, Event, 8> = Channel::new();

enum Event {
    Timer { interval_ms: u64, elapsed_us: u64 },
    Rx(Vec<u8, 32>),
}

#[embassy_executor::task(pool_size = 2)]
async fn timer_task(interval_ms: u64) {
    loop {
        let before = Instant::now();
        Timer::after_millis(interval_ms).await;
        EVENTS
            .send(Event::Timer {
                interval_ms,
                elapsed_us: before.elapsed().as_micros(),
            })
            .await;
    }
}

#[embassy_executor::task]
async fn rx_task(mut rx: UartRx<'static, UART0, Async>) {
    let mut buf = [0u8; 32];
    loop {
        if let Ok(n) = rx.read(&mut buf).await {
            let mut chunk = Vec::<u8, 32>::new();
            let _ = chunk.extend_from_slice(&buf[..n]);
            EVENTS.send(Event::Rx(chunk)).await;
        }
    }
}

#[embassy_executor::task]
async fn report_task(mut tx: UartTx<'static, UART0, Async>) {
    let mut line = String::<96>::new();
    let xclk = bl_hal::clocks::clocks().xclk_hz;
    let _ = writeln!(line, "bl-hal BL618 Embassy start; XCLK {xclk} Hz\r");
    let _ = tx.write_all(line.as_bytes()).await;
    let _ = tx.flush().await;

    loop {
        line.clear();
        match EVENTS.receive().await {
            Event::Timer {
                interval_ms,
                elapsed_us,
            } => {
                let _ = writeln!(line, "timer {interval_ms} ms woke after {elapsed_us} us\r");
            }
            Event::Rx(bytes) => {
                let text = core::str::from_utf8(&bytes).unwrap_or("<non-utf8>");
                let _ = writeln!(line, "rx ({} bytes): {}\r", bytes.len(), text.trim_end());
            }
        }
        let _ = tx.write_all(line.as_bytes()).await;
        let _ = tx.flush().await;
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
        Irqs,
        UartConfig::default(),
    )
    .unwrap();
    let (tx, rx) = uart.split();

    EXECUTOR.init(Executor::new()).run(|spawner| {
        spawner.spawn(report_task(tx).unwrap());
        spawner.spawn(rx_task(rx).unwrap());
        spawner.spawn(timer_task(250).unwrap());
        spawner.spawn(timer_task(700).unwrap());
    });
}
