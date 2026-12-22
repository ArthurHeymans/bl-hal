//! UART driver (blocking, async, and split TX/RX) for BL616/BL618 UART v2.

use core::future::poll_fn;
use core::marker::PhantomData;
use core::task::Poll;

use embassy_sync::waitqueue::AtomicWaker;

use crate::dma::{self, DmaChannel};
use crate::gpio::{self, PadDirection, Pin, Pull};
use crate::interrupt::typelevel::{Binding, Handler, Interrupt as _};
use crate::mode::{Async, Blocking, Mode};
use crate::pac;
use crate::pac::glb::vals::{GpioFunc, UartSignal};
use crate::{Peri, PeripheralType};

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
    Dma(dma::Error),
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Parity => f.write_str("UART parity error"),
            Self::Overrun => f.write_str("UART FIFO overrun"),
            Self::Dma(_) => f.write_str("UART DMA transfer error"),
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
    pub(crate) const fn new() -> Self {
        Self {
            tx_waker: AtomicWaker::new(),
            rx_waker: AtomicWaker::new(),
        }
    }
}

pub(crate) trait SealedInstance {
    fn regs() -> pac::uart::Uart;
    fn state() -> &'static State;
    fn tx_signal() -> UartSignal;
    fn rx_signal() -> UartSignal;
    fn tx_dma_request() -> dma::Request;
    fn rx_dma_request() -> dma::Request;
}

/// Sealed trait implemented by UART peripheral singletons (`UART0`, `UART1`).
#[allow(private_bounds)]
pub trait Instance: PeripheralType + SealedInstance + 'static {
    type Interrupt: crate::interrupt::typelevel::Interrupt;
}

/// Interrupt handler for `Uart<T, Async>`, bound via [`crate::bind_interrupts!`].
pub struct InterruptHandler<T: Instance> {
    _phantom: PhantomData<T>,
}

impl<T: Instance> Handler<T::Interrupt> for InterruptHandler<T> {
    unsafe fn on_interrupt() {
        let regs = T::regs();
        let state = T::state();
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
}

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
    if fifo0.rx_fifo_overflow() || fifo0.rx_fifo_underflow() || sts.rx_fer() {
        critical_section::with(|_| {
            regs.fifo_config_0().modify(|w| w.set_rx_fifo_clr(true));
        });
        // Keep `Error::Overrun` for all `rx_fer` FIFO errors to avoid breaking the public enum.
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
    gpio::configure_pad(tx_pin, GpioFunc::UART, Pull::Up, PadDirection::Alternate);
    gpio::configure_pad(rx_pin, GpioFunc::UART, Pull::Up, PadDirection::Alternate);
    route_uart_mux(usize::from(tx_pin % 12), T::tx_signal());
    route_uart_mux(usize::from(rx_pin % 12), T::rx_signal());

    let regs = T::regs();
    regs.tx_config().write(|w| w.set_en(false));
    regs.rx_config().write(|w| w.set_en(false));

    // Mask all interrupts and clear FIFOs before enabling.
    regs.int_mask()
        .write_value(pac::uart::regs::IntFlags(u32::MAX));
    regs.int_clear()
        .write_value(pac::uart::regs::IntClear(u32::MAX));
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

/// Split UART transmitter handle.
pub struct UartTx<'d, T: Instance, M: Mode> {
    tx_dma: Option<DmaChannel<'d, M>>,
    _phantom: PhantomData<&'d mut T>,
}

/// Split UART receiver handle.
pub struct UartRx<'d, T: Instance, M: Mode> {
    rx_dma: Option<DmaChannel<'d, M>>,
    _phantom: PhantomData<&'d mut T>,
}

/// Bidirectional UART driver parameterized by peripheral instance and operating mode.
///
/// Ownership of the TX/RX pins and their corresponding `UART_MUXn` slots is held
/// for the lifetime `'d`, making intra-UART and cross-UART mux collisions unrepresentable.
pub struct Uart<'d, T: Instance, M: Mode> {
    tx: UartTx<'d, T, M>,
    rx: UartRx<'d, T, M>,
}

impl<'d, T: Instance> Uart<'d, T, Blocking> {
    /// Create a blocking UART driver.
    pub fn new_blocking<TX: Pin, RX: Pin>(
        _peri: Peri<'d, T>,
        tx: Peri<'d, TX>,
        _tx_mux: Peri<'d, TX::UartMux>,
        rx: Peri<'d, RX>,
        _rx_mux: Peri<'d, RX::UartMux>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        configure_hardware::<T>(tx.pin_number(), rx.pin_number(), config)?;
        Ok(Self {
            tx: UartTx {
                tx_dma: None,
                _phantom: PhantomData,
            },
            rx: UartRx {
                rx_dma: None,
                _phantom: PhantomData,
            },
        })
    }
}

impl<'d, T: Instance> Uart<'d, T, Async> {
    /// Create an interrupt-driven async UART driver using a compile-time bound interrupt.
    pub fn new<TX: Pin, RX: Pin>(
        _peri: Peri<'d, T>,
        tx: Peri<'d, TX>,
        _tx_mux: Peri<'d, TX::UartMux>,
        rx: Peri<'d, RX>,
        _rx_mux: Peri<'d, RX::UartMux>,
        _irq: impl Binding<T::Interrupt, InterruptHandler<T>> + 'd,
        config: Config,
    ) -> Result<Self, ConfigError> {
        configure_hardware::<T>(tx.pin_number(), rx.pin_number(), config)?;
        unsafe { T::Interrupt::enable() };
        Ok(Self {
            tx: UartTx {
                tx_dma: None,
                _phantom: PhantomData,
            },
            rx: UartRx {
                rx_dma: None,
                _phantom: PhantomData,
            },
        })
    }
}

impl<'d, T: Instance, M: Mode> Uart<'d, T, M> {
    /// Attach an owned DMA channel for UART TX.
    pub fn with_tx_dma(mut self, dma: DmaChannel<'d, M>) -> Self {
        self.tx.tx_dma = Some(dma);
        self
    }

    /// Attach an owned DMA channel for UART RX.
    pub fn with_rx_dma(mut self, dma: DmaChannel<'d, M>) -> Self {
        self.rx.rx_dma = Some(dma);
        self
    }

    /// Attach owned DMA channels for both UART TX and RX.
    pub fn with_dma(mut self, tx_dma: DmaChannel<'d, M>, rx_dma: DmaChannel<'d, M>) -> Self {
        self.tx.tx_dma = Some(tx_dma);
        self.rx.rx_dma = Some(rx_dma);
        self
    }

    /// Split into independent TX and RX halves for concurrent tasks.
    pub fn split(self) -> (UartTx<'d, T, M>, UartRx<'d, T, M>) {
        (self.tx, self.rx)
    }

    pub fn blocking_write(&mut self, buf: &[u8]) -> Result<(), Error> {
        self.tx.blocking_write(buf)
    }

    pub fn blocking_flush(&mut self) -> Result<(), Error> {
        self.tx.blocking_flush()
    }

    pub fn blocking_read(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        self.rx.blocking_read(buf)
    }

    pub fn blocking_read_exact(&mut self, buf: &mut [u8]) -> Result<(), Error> {
        self.rx.blocking_read_exact(buf)
    }
}

impl<'d, T: Instance, M: Mode> UartTx<'d, T, M> {
    /// Attach an owned DMA channel for TX.
    pub fn with_dma(mut self, dma: DmaChannel<'d, M>) -> Self {
        self.tx_dma = Some(dma);
        self
    }
}

impl<'d, T: Instance, M: Mode> UartRx<'d, T, M> {
    /// Attach an owned DMA channel for RX.
    pub fn with_dma(mut self, dma: DmaChannel<'d, M>) -> Self {
        self.rx_dma = Some(dma);
        self
    }
}

impl<T: Instance> Uart<'_, T, Async> {
    pub async fn write(&mut self, buf: &[u8]) -> Result<usize, Error> {
        self.tx.write(buf).await
    }

    pub async fn flush(&mut self) -> Result<(), Error> {
        self.tx.flush().await
    }

    pub async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        self.rx.read(buf).await
    }

    pub async fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), Error> {
        self.rx.read_exact(buf).await
    }
}

impl<T: Instance, M: Mode> UartTx<'_, T, M> {
    /// Blocking write of all bytes in `buf` (uses attached TX DMA channel if present).
    pub fn blocking_write(&mut self, buf: &[u8]) -> Result<(), Error> {
        if buf.is_empty() {
            return Ok(());
        }
        let regs = T::regs();
        if let Some(dma) = self.tx_dma.as_mut() {
            critical_section::with(|_| {
                regs.fifo_config_1().modify(|w| w.set_tx_fifo_th(0));
                regs.fifo_config_0().modify(|w| w.set_dma_tx_en(true));
            });
            let res = unsafe {
                dma.blocking_write_to_periph(
                    T::tx_dma_request(),
                    regs.fifo_wdata().as_ptr() as u32,
                    buf,
                )
                .map_err(Error::Dma)
            };
            critical_section::with(|_| {
                regs.fifo_config_0().modify(|w| w.set_dma_tx_en(false));
            });
            return res;
        }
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
}

impl<T: Instance, M: Mode> UartRx<'_, T, M> {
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

    /// Blocking read of exactly `buf.len()` bytes (uses attached RX DMA channel if present).
    pub fn blocking_read_exact(&mut self, buf: &mut [u8]) -> Result<(), Error> {
        if buf.is_empty() {
            return Ok(());
        }
        let regs = T::regs();
        if let Some(dma) = self.rx_dma.as_mut() {
            check_rx_errors(regs)?;
            critical_section::with(|_| {
                regs.fifo_config_1().modify(|w| w.set_rx_fifo_th(0));
                regs.fifo_config_0().modify(|w| w.set_dma_rx_en(true));
            });
            let res = unsafe {
                dma.blocking_read_from_periph(
                    T::rx_dma_request(),
                    regs.fifo_rdata().as_ptr() as u32,
                    buf,
                )
                .map_err(Error::Dma)
            };
            critical_section::with(|_| {
                regs.fifo_config_0().modify(|w| w.set_dma_rx_en(false));
            });
            res?;
            return check_rx_errors(regs);
        }
        let mut off = 0usize;
        while off < buf.len() {
            off += self.blocking_read(&mut buf[off..])?;
        }
        Ok(())
    }
}

impl<T: Instance> UartTx<'_, T, Async> {
    /// Asynchronously write bytes into the UART TX FIFO (uses attached TX DMA channel if present).
    pub async fn write(&mut self, buf: &[u8]) -> Result<usize, Error> {
        if buf.is_empty() {
            return Ok(0);
        }

        let regs = T::regs();
        if let Some(dma) = self.tx_dma.as_mut() {
            struct TxDmaGuard(pac::uart::Uart);
            impl Drop for TxDmaGuard {
                fn drop(&mut self) {
                    critical_section::with(|_| {
                        self.0.fifo_config_0().modify(|w| w.set_dma_tx_en(false));
                    });
                }
            }
            critical_section::with(|_| {
                regs.fifo_config_1().modify(|w| w.set_tx_fifo_th(0));
                regs.fifo_config_0().modify(|w| w.set_dma_tx_en(true));
            });
            let _guard = TxDmaGuard(regs);
            unsafe {
                dma.write_to_periph(T::tx_dma_request(), regs.fifo_wdata().as_ptr() as u32, buf)
                    .await
                    .map_err(Error::Dma)?;
            }
            return Ok(buf.len());
        }
        let state = T::state();

        struct TxMaskGuard(pac::uart::Uart);
        impl Drop for TxMaskGuard {
            fn drop(&mut self) {
                critical_section::with(|_| {
                    self.0.int_mask().modify(|w| w.set_tx_frdy(true));
                });
            }
        }
        let _guard = TxMaskGuard(regs);

        let avail = poll_fn(|cx| {
            let space = usize::from(regs.fifo_config_1().read().tx_fifo_cnt());
            if space > 0 {
                return Poll::Ready(space);
            }
            state.tx_waker.register(cx.waker());
            critical_section::with(|_| {
                regs.int_mask().modify(|w| w.set_tx_frdy(false));
            });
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

        struct FlushGuard(pac::uart::Uart);
        impl Drop for FlushGuard {
            fn drop(&mut self) {
                critical_section::with(|_| {
                    self.0.int_mask().modify(|w| w.set_tx_frdy(true));
                    self.0.fifo_config_1().modify(|w| w.set_tx_fifo_th(0));
                });
            }
        }
        let _guard = FlushGuard(regs);

        critical_section::with(|_| {
            regs.fifo_config_1()
                .modify(|w| w.set_tx_fifo_th(TX_FIFO_CAPACITY - 1));
        });
        poll_fn(|cx| {
            if regs.fifo_config_1().read().tx_fifo_cnt() >= TX_FIFO_CAPACITY {
                return Poll::Ready(());
            }
            state.tx_waker.register(cx.waker());
            critical_section::with(|_| {
                regs.int_mask().modify(|w| w.set_tx_frdy(false));
            });
            if regs.fifo_config_1().read().tx_fifo_cnt() >= TX_FIFO_CAPACITY {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;

        while regs.status().read().tx_bus_busy() {
            embassy_futures::yield_now().await;
        }
        Ok(())
    }
}

impl<T: Instance> UartRx<'_, T, Async> {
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
                critical_section::with(|_| {
                    self.0.int_mask().modify(|w| {
                        w.set_rx_frdy(true);
                        w.set_rto(true);
                        w.set_pce(true);
                        w.set_rx_fer(true);
                    });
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
            critical_section::with(|_| {
                regs.int_clear().write(|w| w.set_rto(true));
                regs.int_mask().modify(|w| {
                    w.set_rx_frdy(false);
                    w.set_rto(false);
                    w.set_pce(false);
                    w.set_rx_fer(false);
                });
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

    /// Asynchronously read exactly `buf.len()` bytes (uses attached RX DMA channel if present).
    pub async fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), Error> {
        if buf.is_empty() {
            return Ok(());
        }
        let regs = T::regs();
        if let Some(dma) = self.rx_dma.as_mut() {
            check_rx_errors(regs)?;
            struct RxDmaGuard(pac::uart::Uart);
            impl Drop for RxDmaGuard {
                fn drop(&mut self) {
                    critical_section::with(|_| {
                        self.0.fifo_config_0().modify(|w| w.set_dma_rx_en(false));
                    });
                }
            }
            critical_section::with(|_| {
                regs.fifo_config_1().modify(|w| w.set_rx_fifo_th(0));
                regs.fifo_config_0().modify(|w| w.set_dma_rx_en(true));
            });
            let _guard = RxDmaGuard(regs);
            unsafe {
                dma.read_from_periph(T::rx_dma_request(), regs.fifo_rdata().as_ptr() as u32, buf)
                    .await
                    .map_err(Error::Dma)?;
            }
            return check_rx_errors(regs);
        }
        let mut off = 0usize;
        while off < buf.len() {
            off += self.read(&mut buf[off..]).await?;
        }
        Ok(())
    }
}

impl<T: Instance, M: Mode> embedded_io::ErrorType for Uart<'_, T, M> {
    type Error = Error;
}
impl<T: Instance, M: Mode> embedded_io::ErrorType for UartTx<'_, T, M> {
    type Error = Error;
}
impl<T: Instance, M: Mode> embedded_io::ErrorType for UartRx<'_, T, M> {
    type Error = Error;
}

impl<T: Instance, M: Mode> embedded_io::Write for Uart<'_, T, M> {
    fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        self.tx.blocking_write(buf)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> Result<(), Self::Error> {
        self.tx.blocking_flush()
    }
}

impl<T: Instance, M: Mode> embedded_io::Write for UartTx<'_, T, M> {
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
        self.rx.blocking_read(buf)
    }
}

impl<T: Instance, M: Mode> embedded_io::Read for UartRx<'_, T, M> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        self.blocking_read(buf)
    }
}

impl<T: Instance> embedded_io_async::Write for Uart<'_, T, Async> {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        self.tx.write(buf).await
    }
    async fn flush(&mut self) -> Result<(), Self::Error> {
        self.tx.flush().await
    }
}

impl<T: Instance> embedded_io_async::Write for UartTx<'_, T, Async> {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        UartTx::write(self, buf).await
    }
    async fn flush(&mut self) -> Result<(), Self::Error> {
        UartTx::flush(self).await
    }
}

impl<T: Instance> embedded_io_async::Read for Uart<'_, T, Async> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        self.rx.read(buf).await
    }
}

impl<T: Instance> embedded_io_async::Read for UartRx<'_, T, Async> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        UartRx::read(self, buf).await
    }
}
