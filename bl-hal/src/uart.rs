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

const TX_FIFO_CAPACITY: u8 = 32;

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
    // Only service unmasked interrupt causes.
    let active = pac::uart::regs::IntFlags(regs.int_sts().read().0 & !regs.int_mask().read().0);
    if active.tx_frdy() {
        regs.int_mask().modify(|w| w.set_tx_frdy(true));
        state.tx_waker.wake();
    }
    if active.rx_frdy() || active.rto() || active.pce() || active.rx_fer() {
        regs.int_mask().modify(|w| {
            if active.rx_frdy() {
                w.set_rx_frdy(true);
            }
            if active.rto() {
                w.set_rto(true);
            }
            if active.pce() {
                w.set_pce(true);
            }
            if active.rx_fer() {
                w.set_rx_fer(true);
            }
        });
        if active.rto() {
            regs.int_clear().write(|w| w.set_rto(true));
        }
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

fn route_uart_mux(slot: usize, signal: UartSignal) {
    // Route `signal` to `slot` and clear any stale duplicate selector left by ROM/reset
    // in other slots (matches bouffalo_sdk `bflb_gpio_uart_init`).
    critical_section::with(|_| {
        pac::GLB.uart_cfg1().modify(|w| {
            for i in 0..8 {
                if i == slot {
                    w.set_sig(i, signal);
                } else if w.sig(i) == signal {
                    w.set_sig(i, UartSignal::NONE);
                }
            }
        });
        pac::GLB.uart_cfg2().modify(|w| {
            for i in 0..4 {
                if i + 8 == slot {
                    w.set_sig(i, signal);
                } else if w.sig(i) == signal {
                    w.set_sig(i, UartSignal::NONE);
                }
            }
        });
    });
}

fn check_rx_errors(regs: pac::uart::Uart) -> Result<(), Error> {
    let sts = regs.int_sts().read();
    if sts.pce() {
        regs.int_clear().write(|w| w.set_pce(true));
        return Err(Error::Parity);
    }
    let fifo0 = regs.fifo_config_0().read();
    if fifo0.rx_fifo_overflow() {
        regs.fifo_config_0().modify(|w| w.set_rx_fifo_clr(true));
        return Err(Error::Overrun);
    }
    Ok(())
}

fn configure_hardware<T: Instance>(
    tx_pin: u8,
    rx_pin: u8,
    config: Config,
) -> Result<(), ConfigError> {
    let uart_hz = crate::clocks::clocks().uart_hz;
    if config.baudrate == 0 {
        return Err(ConfigError::BaudrateOutOfRange);
    }
    let divisor = (uart_hz + config.baudrate / 2) / config.baudrate;
    if !(1..=65_536).contains(&divisor) {
        return Err(ConfigError::BaudrateOutOfRange);
    }
    let bit_prd = (divisor - 1) as u16;

    // Route TX/RX pins through GLB pad mux (peripheral drives OE in alternate mode)
    // and the UART signal matrix.
    gpio::configure_alternate(tx_pin, GpioFunc::UART, Pull::Up, true, false);
    gpio::configure_alternate(rx_pin, GpioFunc::UART, Pull::Up, true, false);
    route_uart_mux(usize::from(tx_pin % 12), T::tx_signal());
    route_uart_mux(usize::from(rx_pin % 12), T::rx_signal());

    let regs = T::regs();
    regs.tx_config().write(|w| w.set_en(false));
    regs.rx_config().write(|w| w.set_en(false));

    // Mask all interrupts and clear FIFOs before enabling.
    regs.int_mask().write_value(pac::uart::regs::IntFlags(u32::MAX));
    regs.int_clear().write_value(pac::uart::regs::IntClear(u32::MAX));
    regs.int_en().write(|w| {
        w.set_tx_frdy(true);
        w.set_rx_frdy(true);
        w.set_rto(true);
        w.set_pce(true);
        w.set_rx_fer(true);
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
///
/// Ownership of the TX/RX pins and their corresponding `UART_MUXn` slots is held
/// for the lifetime `'d`, making intra-UART and cross-UART mux collisions unrepresentable.
pub struct Uart<'d, T: Instance, M: Mode> {
    _peri: Peri<'d, T>,
    _mode: PhantomData<M>,
}

impl<'d, T: Instance> Uart<'d, T, Blocking> {
    /// Create a blocking UART driver.
    pub fn new_blocking<TX: Pin, RX: Pin>(
        peri: Peri<'d, T>,
        tx: Peri<'d, TX>,
        _tx_mux: Peri<'d, TX::UartMux>,
        rx: Peri<'d, RX>,
        _rx_mux: Peri<'d, RX::UartMux>,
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
        _tx_mux: Peri<'d, TX::UartMux>,
        rx: Peri<'d, RX>,
        _rx_mux: Peri<'d, RX::UartMux>,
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
        while regs.fifo_config_1().read().tx_fifo_cnt() < TX_FIFO_CAPACITY
            || regs.status().read().tx_bus_busy()
        {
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
        loop {
            check_rx_errors(regs)?;
            let count = usize::from(regs.fifo_config_1().read().rx_fifo_cnt());
            if count > 0 {
                let n = count.min(buf.len());
                for slot in &mut buf[..n] {
                    *slot = regs.fifo_rdata().read();
                }
                return Ok(n);
            }
            core::hint::spin_loop();
        }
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
                self.0.int_mask().modify(|w| w.set_tx_frdy(true));
            }
        }
        let _guard = TxMaskGuard(regs);

        let avail = poll_fn(|cx| {
            let space = usize::from(regs.fifo_config_1().read().tx_fifo_cnt());
            if space > 0 {
                return Poll::Ready(space);
            }
            state.tx_waker.register(cx.waker());
            regs.int_mask().modify(|w| w.set_tx_frdy(false));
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
    ///
    /// Free-run TX mode does not assert `TX_END`, so this drains the TX FIFO via
    /// `tx_frdy` with a full-empty threshold and then yields cooperatively until
    /// the shift register reports idle (`!tx_bus_busy`).
    pub async fn flush(&mut self) -> Result<(), Error> {
        let regs = T::regs();
        let state = T::state();

        struct FlushGuard(pac::uart::Uart);
        impl Drop for FlushGuard {
            fn drop(&mut self) {
                self.0.int_mask().modify(|w| w.set_tx_frdy(true));
                self.0.fifo_config_1().modify(|w| w.set_tx_fifo_th(0));
            }
        }
        let _guard = FlushGuard(regs);

        // Wait for the TX FIFO to become completely empty (32 free slots).
        regs.fifo_config_1()
            .modify(|w| w.set_tx_fifo_th(TX_FIFO_CAPACITY - 1));
        poll_fn(|cx| {
            if regs.fifo_config_1().read().tx_fifo_cnt() >= TX_FIFO_CAPACITY {
                return Poll::Ready(());
            }
            state.tx_waker.register(cx.waker());
            regs.int_mask().modify(|w| w.set_tx_frdy(false));
            if regs.fifo_config_1().read().tx_fifo_cnt() >= TX_FIFO_CAPACITY {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;

        // Wait for the final byte to finish shifting out on the wire.
        while regs.status().read().tx_bus_busy() {
            embassy_futures::yield_now().await;
        }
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
                    w.set_rx_frdy(true);
                    w.set_rto(true);
                    w.set_pce(true);
                    w.set_rx_fer(true);
                });
            }
        }
        let _guard = RxMaskGuard(regs);

        let avail = poll_fn(|cx| {
            if let Err(e) = check_rx_errors(regs) {
                return Poll::Ready(Err(e));
            }
            let count = usize::from(regs.fifo_config_1().read().rx_fifo_cnt());
            if count > 0 {
                return Poll::Ready(Ok(count));
            }
            state.rx_waker.register(cx.waker());
            regs.int_clear().write(|w| w.set_rto(true));
            regs.int_mask().modify(|w| {
                w.set_rx_frdy(false);
                w.set_rto(false);
                w.set_pce(false);
                w.set_rx_fer(false);
            });
            if let Err(e) = check_rx_errors(regs) {
                return Poll::Ready(Err(e));
            }
            let count = usize::from(regs.fifo_config_1().read().rx_fifo_cnt());
            if count > 0 {
                Poll::Ready(Ok(count))
            } else {
                Poll::Pending
            }
        })
        .await?;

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
