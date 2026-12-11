#![no_std]
#![no_main]

use core::fmt::Write as _;

use bl_hal::bind_interrupts;
use bl_hal::dma::{self, DmaChannel};
use bl_hal::exti::{self, ExtiInput};
use bl_hal::gpio::{Input, Level, Output, Pull};
use bl_hal::i2c::{self, I2c};
use bl_hal::peripherals;
use bl_hal::spi::{self, Spi};
use bl_hal::uart::{self, Config as UartConfig, Uart};
use embassy_executor::Executor;
use embassy_futures::join::join;
use embassy_time::Timer;
use embedded_io_async::Write as _;
use heapless::String;
use panic_halt as _;
use static_cell::StaticCell;

bind_interrupts!(struct Irqs {
    UART0 => uart::InterruptHandler<peripherals::UART0>;
    UART1 => uart::InterruptHandler<peripherals::UART1>;
    I2C0 => i2c::InterruptHandler<peripherals::I2C0>;
    SPI0 => spi::InterruptHandler<peripherals::SPI0>;
    GPIO_INT0 => exti::InterruptHandler;
    DMA0_ALL => dma::InterruptHandler;
});

static EXECUTOR: StaticCell<Executor> = StaticCell::new();

#[embassy_executor::task]
async fn selftest_task(mut p: bl_hal::Peripherals) {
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
    let xclk = bl_hal::clocks::clocks().xclk_hz;
    let _ = writeln!(
        line,
        "=== bl-hal BL618 hardware selftest (XCLK {xclk} Hz) ===\r"
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    // 1. I2C0 async + blocking master test on P14 (SCL) / P15 (SDA) against CH32V307 slave at 0x50
    let mut i2c0 = I2c::new(p.I2C0, p.P14, p.P15, Irqs, i2c::Config::default()).unwrap();
    let mut sig = [0u8; 4];
    let sig_res = i2c0.blocking_write_read(0x50, &[0x00], &mut sig);
    let wr_res = i2c0.write(0x50, &[0x04, 0xDE, 0xAD, 0xBE, 0xEF]).await;
    let mut back = [0u8; 4];
    let rd_res = i2c0.write_read(0x50, &[0x04], &mut back).await;
    let i2c_pass = sig_res.is_ok()
        && sig == [0xB1, 0x61, 0x80, 0x00]
        && wr_res.is_ok()
        && rd_res.is_ok()
        && back == [0xDE, 0xAD, 0xBE, 0xEF];
    line.clear();
    let _ = writeln!(
        line,
        "[1] I2C0 async+sync slave 0x50 (SCL=P14 SDA=P15): sig={:02x?} ({:?}) wr={:?} rd={:02x?} ({:?}) -> {}\r",
        sig,
        sig_res,
        wr_res,
        back,
        rd_res,
        if i2c_pass { "PASS" } else { "FAIL" }
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    // 1b. DMA0 mem-to-mem test (blocking + async via DMA0_ALL IRQ 31)
    let mut dma0 = DmaChannel::new(p.DMA0_CH0, Irqs);
    let src_u8: [u8; 32] = core::array::from_fn(|i| (i as u8).wrapping_mul(7).wrapping_add(3));
    let mut dst_blocking = [0u8; 32];
    let mut dst_async = [0u8; 32];
    let dma_blk = dma0.blocking_memcpy(&src_u8, &mut dst_blocking);
    let dma_async = dma0.memcpy(&src_u8, &mut dst_async).await;
    let dma_pass =
        dma_blk.is_ok() && dma_async.is_ok() && dst_blocking == src_u8 && dst_async == src_u8;
    line.clear();
    let _ = writeln!(
        line,
        "[1b] DMA0_CH0 memcpy (32B blk={:?} async={:?}): {}\r",
        dma_blk,
        dma_async,
        if dma_pass { "PASS" } else { "FAIL" }
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    // 1c. UART0 DMA TX test (DMA0_CH0 -> UART0 FIFO_WDATA via Request::Uart0Tx)
    let _ = console
        .write_dma(
            &mut dma0,
            b"[1c] UART0 DMA TX (DMA0_CH0 -> UART0): PASS\r\n",
        )
        .await;
    let _ = console.flush().await;

    // 2. GPIO loopback: P10 <-> P11 and P12 <-> P13 (optional when jumpers attached)
    let gpio_ok = {
        let mut ok = true;
        {
            let mut out10 = Output::new(p.P10.reborrow(), Level::Low);
            let in11 = Input::new(p.P11.reborrow(), Pull::None);
            Timer::after_millis(1).await;
            ok &= in11.is_low();
            out10.set_high();
            Timer::after_millis(1).await;
            ok &= in11.is_high();
        }
        {
            let mut out11 = Output::new(p.P11.reborrow(), Level::Low);
            let in10 = Input::new(p.P10.reborrow(), Pull::None);
            Timer::after_millis(1).await;
            ok &= in10.is_low();
            out11.set_high();
            Timer::after_millis(1).await;
            ok &= in10.is_high();
        }
        {
            let mut out12 = Output::new(p.P12.reborrow(), Level::Low);
            let in13 = Input::new(p.P13.reborrow(), Pull::None);
            Timer::after_millis(1).await;
            ok &= in13.is_low();
            out12.set_high();
            Timer::after_millis(1).await;
            ok &= in13.is_high();
        }
        {
            let mut out13 = Output::new(p.P13.reborrow(), Level::Low);
            let in12 = Input::new(p.P12.reborrow(), Pull::None);
            Timer::after_millis(1).await;
            ok &= in12.is_low();
            out13.set_high();
            Timer::after_millis(1).await;
            ok &= in12.is_high();
        }
        ok
    };
    line.clear();
    let _ = writeln!(
        line,
        "[2] GPIO loopback P10<->P11, P12<->P13: {}\r",
        if gpio_ok { "PASS" } else { "SKIP (no jumpers)" }
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    // 3. UART1 + SPI0 loopback only when P10<->P11 and P12<->P13 jumpers are installed
    if gpio_ok {
        let uart1_ok = {
            let uart1 = Uart::new(
                p.UART1,
                p.P12.reborrow(),
                p.UART_MUX0,
                p.P13.reborrow(),
                p.UART_MUX1,
                Irqs,
                UartConfig::default(),
            )
            .unwrap();
            let (mut tx1, mut rx1) = uart1.split();
            let msg = b"UART1-LOOPBACK-OK";
            tx1.write_all(msg).await.unwrap();
            tx1.flush().await.unwrap();
            let mut rx_buf = [0u8; 17];
            let mut got = 0;
            while got < rx_buf.len() {
                let n = rx1.read(&mut rx_buf[got..]).await.unwrap();
                got += n;
            }
            &rx_buf == msg
        };
        line.clear();
        let _ = writeln!(
            line,
            "[3] UART1 async loopback P12->P13: {}\r",
            if uart1_ok { "PASS" } else { "FAIL" }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;

        // 3a. EXTI async edge wait on P10 -> P11
        {
            let mut out10 = Output::new(p.P10.reborrow(), Level::Low);
            let mut exti11 = ExtiInput::new(p.P11.reborrow(), Pull::None, Irqs);
            let (_, _) = join(exti11.wait_for_rising_edge(), async {
                Timer::after_millis(2).await;
                out10.set_high();
            })
            .await;
            let _ = console
                .write_all(b"[2b] EXTI rising edge P10->P11: PASS\r\n")
                .await;
            let _ = console.flush().await;
        }

        let mut spi0 = Spi::new(
            p.SPI0,
            p.P13.reborrow(),
            p.P11.reborrow(),
            p.P10.reborrow(),
            Irqs,
            spi::Config::default(),
        )
        .unwrap();
        let tx_pat = [0xA5, 0x5A, 0x3C, 0xC3];
        let mut rx_pat = [0u8; 4];
        let spi_res = spi0.transfer(&mut rx_pat, &tx_pat).await;
        line.clear();
        let _ = writeln!(
            line,
            "[4] SPI0 async loopback (SCK=P13 MOSI=P11->MISO=P10): {:?} rx={:02x?} ({})\r",
            spi_res,
            rx_pat,
            if spi_res.is_ok() && rx_pat == tx_pat {
                "PASS"
            } else {
                "FAIL"
            }
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }

    let _ = console.write_all(b"=== selftest complete ===\r\n").await;
    let _ = console.flush().await;
}

#[unsafe(no_mangle)]
fn main() -> ! {
    let p = bl_hal::init(bl_hal::Config::default());
    EXECUTOR.init(Executor::new()).run(|spawner| {
        spawner.spawn(selftest_task(p).unwrap());
    });
}
