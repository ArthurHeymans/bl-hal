//! UART driver (blocking and async) for BL616/BL618 UART v2.

use core::future::poll_fn;
use core::marker::PhantomData;
use core::task::Poll;

use embassy_sync::waitqueue::AtomicWaker;

use crate::gpio::{self, Pin, Pull};
use crate::mode::{Async, Blocking, Mode};
use crate::pac;
use crate::pac::glb::vals::{GpioFunc, UartSignal};
use crate::{Peri, PeripheralType, peripherals};

/// UART parity mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Parity {
    None,
    Even,
    Odd,
}

/// UART stop bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopBits {
    Stop0P5 = 0,
    Stop1 = 1,
    Stop1P5 = 2,
    Stop2 = 3,
}

/// UART word length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataBits {
    Five = 4,
    Six = 5,
    Seven = 6,
    Eight = 7,
}

/// UART configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    pub baudrate: u32,
    pub data_bits: DataBits,
    pub stop_bits: StopBits,
    pub parity: Parity,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            baudrate: 115_200,
            data_bits: DataBits::Eight,
            stop_bits: StopBits::Stop1,
            parity: Parity::None,
        }
    }
}

/// Configuration error returned by [`Uart::new_blocking`] / [`Uart::new`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    BaudrateOutOfRange,
    SameMuxSlot,
}

/// Runtime I/O error for UART transfers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Parity,
    Overrun,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Parity => f.write_str("UART parity error"),
            Self::Overrun => f.write_str("UART FIFO overrun"),
        }
    }
}

impl core::error::Error for Error {}

impl embedded_io::Error for Error {
    fn kind(&self) -> embedded_io::ErrorKind {
        embedded_io::ErrorKind::Other
    }
}

pub(crate) struct State {
    tx_waker: AtomicWaker,
    rx_waker: AtomicWaker,
}

impl State {
    const fn new() -> Self {
        Self {
            tx_waker: AtomicWaker::new(),
            rx_waker: AtomicWaker::new(),
        }
    }
}

pub(crate) trait SealedInstance {
    fn regs() -> pac::uart::Uart;
    fn state() -> &'static State;
    fn irq() -> pac::Interrupt;
    fn tx_signal() -> UartSignal;
    fn rx_signal() -> UartSignal;
    fn on_irq() -> extern "C" fn();
}

/// Sealed trait implemented by UART peripheral singletons (`UART0`, `UART1`).
#[allow(private_bounds)]
pub trait Instance: PeripheralType + SealedInstance + 'static {}

static UART0_STATE: State = State::new();
static UART1_STATE: State = State::new();

fn handle_uart_irq(regs: pac::uart::Uart, state: &State) {
    let sts = regs.int_sts().read();
    if sts.tx_fer() || sts.tx_end() {
        regs.int_mask().modify(|w| {
            if sts.tx_fer() {
                w.set_tx_fer(true);
            }
            if sts.tx_end() {
                w.set_tx_end(true);
            }
        });
        regs.int_clear().write(|w| {
            w.set_tx_fer(sts.tx_fer());
            w.set_tx_end(sts.tx_end());
        });
        state.tx_waker.wake();
    }
    if sts.rx_fer() || sts.rto() {
        regs.int_mask().modify(|w| {
            if sts.rx_fer() {
                w.set_rx_fer(true);
            }
            if sts.rto() {
                w.set_rto(true);
            }
        });
        regs.int_clear().write(|w| {
            w.set_rx_fer(sts.rx_fer());
            w.set_rto(sts.rto());
        });
        state.rx_waker.wake();
    }
}

extern "C" fn uart0_irq_handler() {
    handle_uart_irq(pac::UART0, &UART0_STATE);
}

extern "C" fn uart1_irq_handler() {
    handle_uart_irq(pac::UART1, &UART1_STATE);
}

impl SealedInstance for peripherals::UART0 {
    fn regs() -> pac::uart::Uart {
        pac::UART0
    }
    fn state() -> &'static State {
        &UART0_STATE
    }
    fn irq() -> pac::Interrupt {
        pac::Interrupt::UART0
    }
    fn tx_signal() -> UartSignal {
        UartSignal::TXD0
    }
    fn rx_signal() -> UartSignal {
        UartSignal::RXD0
    }
    fn on_irq() -> extern "C" fn() {
        uart0_irq_handler
    }
}
impl Instance for peripherals::UART0 {}

impl SealedInstance for peripherals::UART1 {
    fn regs() -> pac::uart::Uart {
        pac::UART1
    }
    fn state() -> &'static State {
        &UART1_STATE
    }
    fn irq() -> pac::Interrupt {
        pac::Interrupt::UART1
    }
    fn tx_signal() -> UartSignal {
        UartSignal::TXD1
    }
    fn rx_signal() -> UartSignal {
        UartSignal::RXD1
    }
    fn on_irq() -> extern "C" fn() {
        uart1_irq_handler
    }
}
impl Instance for peripherals::UART1 {}

fn route_uart_mux(pin: u8, signal: UartSignal) {
    let slot = usize::from(pin % 12);
    critical_section::with(|_| {
        if slot < 8 {
            pac::GLB.uart_cfg1().modify(|w| w.set_sig(slot, signal));
        } else {
            pac::GLB.uart_cfg2().modify(|w| w.set_sig(slot - 8, signal));
        }
    });
}

fn configure_hardware<T: Instance>(
    tx_pin: u8,
    rx_pin: u8,
    config: Config,
) -> Result<(), ConfigError> {
    if tx_pin % 12 == rx_pin % 12 {
        return Err(ConfigError::SameMuxSlot);
    }

    let uart_hz = crate::clocks::clocks().uart_hz;
    if config.baudrate == 0 {
        return Err(ConfigError::BaudrateOutOfRange);
    }
    let divisor = (uart_hz + config.baudrate / 2) / config.baudrate;
    if !(1..=65_536).contains(&divisor) {
        return Err(ConfigError::BaudrateOutOfRange);
    }
    let bit_prd = (divisor - 1) as u16;

    // Route TX/RX pins through GLB pad mux and UART signal matrix.
    gpio::configure_alternate(tx_pin, GpioFunc::UART, Pull::Up, false, true);
    gpio::configure_alternate(rx_pin, GpioFunc::UART, Pull::Up, true, false);
    route_uart_mux(tx_pin, T::tx_signal());
    route_uart_mux(rx_pin, T::rx_signal());

    let regs = T::regs();
    regs.tx_config().write(|w| w.set_en(false));
    regs.rx_config().write(|w| w.set_en(false));

    // Mask all interrupts and clear FIFOs before enabling.
    regs.int_mask().write_value(pac::uart::regs::IntFlags(u32::MAX));
    regs.int_clear().write_value(pac::uart::regs::IntFlags(u32::MAX));
    regs.int_en().write(|w| {
        w.set_tx_end(true);
        w.set_tx_fer(true);
        w.set_rx_fer(true);
        w.set_rto(true);
    });
    regs.fifo_config_0().write(|w| {
        w.set_tx_fifo_clr(true);
        w.set_rx_fifo_clr(true);
    });
    regs.fifo_config_1().write(|w| {
        w.set_tx_fifo_th(0);
        w.set_rx_fifo_th(0);
    });

    regs.bit_prd().write(|w| {
        w.set_tx(bit_prd);
        w.set_rx(bit_prd);
    });
    regs.data_config().write(|w| w.set_bit_inv(false));

    let (prt_en, prt_sel) = match config.parity {
        Parity::None => (false, false),
        Parity::Even => (true, false),
        Parity::Odd => (true, true),
    };

    regs.tx_config().write(|w| {
        w.set_en(true);
        w.set_frm_en(true);
        w.set_prt_en(prt_en);
        w.set_prt_sel(prt_sel);
        w.set_bit_cnt_d(config.data_bits as u8);
        w.set_bit_cnt_p(config.stop_bits as u8);
    });
    regs.rx_config().write(|w| {
        w.set_en(true);
        w.set_prt_en(prt_en);
        w.set_prt_sel(prt_sel);
        w.set_bit_cnt_d(config.data_bits as u8);
    });

    Ok(())
}

/// UART driver parameterized by peripheral instance and operating mode (`Blocking` or `Async`).
pub struct Uart<'d, T: Instance, M: Mode> {
    _peri: Peri<'d, T>,
    _mode: PhantomData<M>,
}

impl<'d, T: Instance> Uart<'d, T, Blocking> {
    /// Create a blocking UART driver.
    pub fn new_blocking<TX: Pin, RX: Pin>(
        peri: Peri<'d, T>,
        tx: Peri<'d, TX>,
        rx: Peri<'d, RX>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        configure_hardware::<T>(tx.pin_number(), rx.pin_number(), config)?;
        Ok(Self {
            _peri: peri,
            _mode: PhantomData,
        })
    }
}

impl<'d, T: Instance> Uart<'d, T, Async> {
    /// Create an interrupt-driven async UART driver and register its CLIC handler.
    pub fn new<TX: Pin, RX: Pin>(
        peri: Peri<'d, T>,
        tx: Peri<'d, TX>,
        rx: Peri<'d, RX>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        configure_hardware::<T>(tx.pin_number(), rx.pin_number(), config)?;
        crate::rt::register_and_enable_irq(T::irq(), T::on_irq());
        Ok(Self {
            _peri: peri,
            _mode: PhantomData,
        })
    }
}

impl<T: Instance, M: Mode> Uart<'_, T, M> {
    /// Blocking write of all bytes in `buf`.
    pub fn blocking_write(&mut self, buf: &[u8]) -> Result<(), Error> {
        let regs = T::regs();
        for &byte in buf {
            while regs.fifo_config_1().read().tx_fifo_cnt() == 0 {
                core::hint::spin_loop();
            }
            regs.fifo_wdata().write_value(byte);
        }
        Ok(())
    }

    /// Block until the TX FIFO and shift register are empty.
    pub fn blocking_flush(&mut self) -> Result<(), Error> {
        let regs = T::regs();
        while regs.fifo_config_1().read().tx_fifo_cnt() < 32 || regs.status().read().tx_bus_busy() {
            core::hint::spin_loop();
        }
        Ok(())
    }

    /// Blocking read of at least one byte into `buf`.
    pub fn blocking_read(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        if buf.is_empty() {
            return Ok(0);
        }
        let regs = T::regs();
        while regs.fifo_config_1().read().rx_fifo_cnt() == 0 {
            core::hint::spin_loop();
        }
        let avail = usize::from(regs.fifo_config_1().read().rx_fifo_cnt()).min(buf.len());
        for slot in &mut buf[..avail] {
            *slot = regs.fifo_rdata().read();
        }
        Ok(avail)
    }
}

impl<T: Instance> Uart<'_, T, Async> {
    /// Asynchronously write bytes into the UART TX FIFO.
    pub async fn write(&mut self, buf: &[u8]) -> Result<usize, Error> {
        if buf.is_empty() {
            return Ok(0);
        }

        let regs = T::regs();
        let state = T::state();

        struct TxMaskGuard(pac::uart::Uart);
        impl Drop for TxMaskGuard {
            fn drop(&mut self) {
                self.0.int_mask().modify(|w| w.set_tx_fer(true));
            }
        }
        let _guard = TxMaskGuard(regs);

        let avail = poll_fn(|cx| {
            let space = usize::from(regs.fifo_config_1().read().tx_fifo_cnt());
            if space > 0 {
                return Poll::Ready(space);
            }
            state.tx_waker.register(cx.waker());
            regs.int_clear().write(|w| w.set_tx_fer(true));
            regs.int_mask().modify(|w| w.set_tx_fer(false));
            let space = usize::from(regs.fifo_config_1().read().tx_fifo_cnt());
            if space > 0 {
                Poll::Ready(space)
            } else {
                Poll::Pending
            }
        })
        .await;

        let n = avail.min(buf.len());
        for &byte in &buf[..n] {
            regs.fifo_wdata().write_value(byte);
        }
        Ok(n)
    }

    /// Asynchronously flush pending TX bytes.
    pub async fn flush(&mut self) -> Result<(), Error> {
        let regs = T::regs();
        let state = T::state();

        struct FlushMaskGuard(pac::uart::Uart);
        impl Drop for FlushMaskGuard {
            fn drop(&mut self) {
                self.0.int_mask().modify(|w| w.set_tx_end(true));
            }
        }
        let _guard = FlushMaskGuard(regs);

        poll_fn(|cx| {
            if !regs.status().read().tx_bus_busy() && regs.fifo_config_1().read().tx_fifo_cnt() == 32
            {
                return Poll::Ready(());
            }
            state.tx_waker.register(cx.waker());
            regs.int_clear().write(|w| w.set_tx_end(true));
            regs.int_mask().modify(|w| w.set_tx_end(false));
            if !regs.status().read().tx_bus_busy() && regs.fifo_config_1().read().tx_fifo_cnt() == 32
            {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;

        Ok(())
    }

    /// Asynchronously read at least one byte from the UART RX FIFO.
    pub async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        if buf.is_empty() {
            return Ok(0);
        }

        let regs = T::regs();
        let state = T::state();

        struct RxMaskGuard(pac::uart::Uart);
        impl Drop for RxMaskGuard {
            fn drop(&mut self) {
                self.0.int_mask().modify(|w| {
                    w.set_rx_fer(true);
                    w.set_rto(true);
                });
            }
        }
        let _guard = RxMaskGuard(regs);

        let avail = poll_fn(|cx| {
            let count = usize::from(regs.fifo_config_1().read().rx_fifo_cnt());
            if count > 0 {
                return Poll::Ready(count);
            }
            state.rx_waker.register(cx.waker());
            regs.int_clear().write(|w| {
                w.set_rx_fer(true);
                w.set_rto(true);
            });
            regs.int_mask().modify(|w| {
                w.set_rx_fer(false);
                w.set_rto(false);
            });
            let count = usize::from(regs.fifo_config_1().read().rx_fifo_cnt());
            if count > 0 {
                Poll::Ready(count)
            } else {
                Poll::Pending
            }
        })
        .await;

        let n = avail.min(buf.len());
        for slot in &mut buf[..n] {
            *slot = regs.fifo_rdata().read();
        }
        Ok(n)
    }
}

impl<T: Instance, M: Mode> embedded_io::ErrorType for Uart<'_, T, M> {
    type Error = Error;
}

impl<T: Instance, M: Mode> embedded_io::Write for Uart<'_, T, M> {
    fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        self.blocking_write(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        self.blocking_flush()
    }
}

impl<T: Instance, M: Mode> embedded_io::Read for Uart<'_, T, M> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        self.blocking_read(buf)
    }
}

impl<T: Instance> embedded_io_async::Write for Uart<'_, T, Async> {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        Uart::write(self, buf).await
    }

    async fn flush(&mut self) -> Result<(), Self::Error> {
        Uart::flush(self).await
    }
}

impl<T: Instance> embedded_io_async::Read for Uart<'_, T, Async> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        Uart::read(self, buf).await
    }
}
