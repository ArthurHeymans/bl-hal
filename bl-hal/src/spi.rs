//! SPI controller driver (blocking `embedded-hal` 1.0 and async `embedded-hal-async` 1.0)
//! for BL616/BL618 SPI v2.

use core::marker::PhantomData;
use core::task::Poll;

use embassy_hal_internal::drop::OnDrop;
use embassy_sync::waitqueue::AtomicWaker;
use embedded_hal::spi::{ErrorKind, ErrorType, Mode as SpiMode, Phase, Polarity, SpiBus};

use crate::dma::{self, DmaChannel};
use crate::fifo;
use crate::gpio::{self, PadDirection, Pin, Pull};
use crate::interrupt::typelevel::{Binding, Handler, Interrupt as _};
use crate::mode::{Async, Blocking, Mode};
use crate::pac;
use crate::pac::glb::vals::GpioFunc;
use crate::{Peri, PeripheralType};

const TIMEOUT_SPINS: u32 = 2_000_000;
const SPI_FIFO_DEPTH: usize = 32;

/// SPI bit transmission order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BitOrder {
    #[default]
    MsbFirst,
    LsbFirst,
}

/// SPI bus configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// Target SCLK frequency in Hz (must be achievable with an 8-bit half-period divider from XCLK).
    pub frequency: u32,
    /// Clock polarity and phase (Mode 0..3).
    pub mode: SpiMode,
    /// Bit order within each byte.
    pub bit_order: BitOrder,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            frequency: 1_000_000,
            mode: embedded_hal::spi::MODE_0,
            bit_order: BitOrder::MsbFirst,
        }
    }
}

/// SPI configuration error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    FrequencyOutOfRange,
}

/// SPI runtime error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Timeout,
    Dma(dma::Error),
}

impl embedded_hal::spi::Error for Error {
    fn kind(&self) -> ErrorKind {
        match self {
            Self::Timeout | Self::Dma(_) => ErrorKind::Other,
        }
    }
}

pub(crate) struct State {
    waker: AtomicWaker,
}

impl State {
    pub(crate) const fn new() -> Self {
        Self {
            waker: AtomicWaker::new(),
        }
    }
}

pub(crate) trait SealedInstance {
    fn regs() -> pac::spi::Spi;
    fn state() -> &'static State;
    fn gpio_func() -> GpioFunc;
    fn tx_dma_request() -> dma::Request;
    fn rx_dma_request() -> dma::Request;
}

/// Sealed trait implemented by SPI peripheral singletons (`SPI0`).
#[allow(private_bounds)]
pub trait Instance: PeripheralType + SealedInstance + 'static {
    type Interrupt: crate::interrupt::typelevel::Interrupt;
}

/// Interrupt handler for `Spi<T, Async>`, bound via [`crate::bind_interrupts!`].
pub struct InterruptHandler<T: Instance> {
    _phantom: PhantomData<T>,
}

impl<T: Instance> Handler<T::Interrupt> for InterruptHandler<T> {
    unsafe fn on_interrupt() {
        mask_all_interrupts(T::regs());
        T::state().waker.wake();
    }
}

/// Marker trait for pins that can serve as SPI SCLK (`pin % 4 == 1`).
pub trait SckPin: Pin {}
/// Marker trait for pins that can serve as SPI MOSI (`pin % 4 == 3`).
pub trait MosiPin: Pin {}
/// Marker trait for pins that can serve as SPI MISO (`pin % 4 == 2`).
pub trait MisoPin: Pin {}

fn compute_divider(spi_clk_hz: u32, freq_hz: u32) -> Result<u8, ConfigError> {
    if freq_hz == 0 || freq_hz > spi_clk_hz / 2 {
        return Err(ConfigError::FrequencyOutOfRange);
    }
    // Matches bouffalo_sdk bflb_spi.c integer rounding formula.
    let half = u64::from(spi_clk_hz) / 2;
    let div = ((half * 10 / u64::from(freq_hz)) + 5) / 10;
    let reg_div = div.saturating_sub(1);
    u8::try_from(reg_div).map_err(|_| ConfigError::FrequencyOutOfRange)
}

fn enable_spi_clock() {
    critical_section::with(|_| {
        if !pac::GLB.spi_cfg0().read().clk_en() {
            pac::GLB.spi_cfg0().modify(|w| {
                w.set_clk_sel(true); // XCLK
                w.set_clk_div(0);
            });
            pac::GLB.spi_cfg0().modify(|w| w.set_clk_en(true));
        }
        pac::GLB
            .param_cfg0()
            .modify(|w| w.set_spi_0_master_mode(true));
        pac::GLB.cgen_cfg1().modify(|w| w.set_spi(true));
    });
}

fn mask_all_interrupts(regs: pac::spi::Spi) {
    regs.int_sts().modify(|w| {
        w.set_end_mask(true);
        w.set_txf_mask(true);
        w.set_rxf_mask(true);
        w.set_sto_mask(true);
        w.set_txu_mask(true);
        w.set_fer_mask(true);
    });
}

fn clear_fifos(regs: pac::spi::Spi) {
    regs.fifo_config_0().modify(|w| {
        w.set_tx_fifo_clr(true);
        w.set_rx_fifo_clr(true);
    });
}

/// Abandon a transfer: stop feeding the bus, let the current frame end, drop what is left.
fn abort(regs: pac::spi::Spi) {
    mask_all_interrupts(regs);
    clear_fifos(regs);
    for _ in 0..10_000 {
        if !regs.bus_busy().read().busy() {
            break;
        }
        core::hint::spin_loop();
    }
    clear_fifos(regs);
}

/// Connect both FIFOs to the DMA controller until the returned guard drops.
fn dma_enabled(regs: pac::spi::Spi) -> OnDrop<impl FnOnce()> {
    regs.fifo_config_0().modify(|w| {
        w.set_tx_fifo_clr(true);
        w.set_rx_fifo_clr(true);
        w.set_dma_tx_en(true);
        w.set_dma_rx_en(true);
    });
    OnDrop::new(move || {
        regs.fifo_config_0().modify(|w| {
            w.set_dma_tx_en(false);
            w.set_dma_rx_en(false);
        });
        abort(regs);
    })
}

/// Progress of a full-duplex transfer that is paced by the FIFOs.
struct Exchange {
    len: usize,
    sent: usize,
    received: usize,
}

impl Exchange {
    /// Queue TX bytes without outrunning the RX FIFO, then take what has arrived.
    ///
    /// Pending means that bytes are on the bus, so the RX interrupt will fire.
    fn step(&mut self, regs: pac::spi::Spi, data: &mut impl Duplex) -> Poll<()> {
        while self.received < self.len {
            while self.sent < self.len
                && self.sent - self.received < SPI_FIFO_DEPTH
                && regs.fifo_config_1().read().tx_fifo_cnt() > 0
            {
                regs.fifo_wdata().write_value(u32::from(data.tx(self.sent)));
                self.sent += 1;
            }
            while self.received < self.len && regs.fifo_config_1().read().rx_fifo_cnt() > 0 {
                data.rx(self.received, regs.fifo_rdata().read() as u8);
                self.received += 1;
            }
            if self.received < self.sent {
                return Poll::Pending;
            }
        }
        Poll::Ready(())
    }
}

/// The bytes of a transfer by position. Dummy bytes are `0xFF`.
trait Duplex {
    fn len(&self) -> usize;
    fn tx(&self, index: usize) -> u8;
    fn rx(&mut self, index: usize, byte: u8);
}

/// Separate buffers. Missing TX bytes are padded and RX bytes past the end are discarded, so an
/// empty slice makes a transfer one-way.
struct Separate<'a> {
    read: &'a mut [u8],
    write: &'a [u8],
}

impl Duplex for Separate<'_> {
    fn len(&self) -> usize {
        self.read.len().max(self.write.len())
    }
    fn tx(&self, index: usize) -> u8 {
        self.write.get(index).copied().unwrap_or(0xFF)
    }
    fn rx(&mut self, index: usize, byte: u8) {
        if let Some(slot) = self.read.get_mut(index) {
            *slot = byte;
        }
    }
}

/// One buffer. A byte is always sent before the reply overwrites it.
struct InPlace<'a>(&'a mut [u8]);

impl Duplex for InPlace<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }
    fn tx(&self, index: usize) -> u8 {
        self.0[index]
    }
    fn rx(&mut self, index: usize, byte: u8) {
        self.0[index] = byte;
    }
}

/// Run two DMA futures concurrently, aborting the peer immediately if either returns `Err`.
async fn try_join_dma<FA, FB>(a: FA, b: FB) -> Result<(), Error>
where
    FA: core::future::Future<Output = Result<(), crate::dma::Error>>,
    FB: core::future::Future<Output = Result<(), crate::dma::Error>>,
{
    use core::pin::pin;
    use embassy_futures::select::{Either, select};

    let mut a = pin!(a);
    let mut b = pin!(b);
    match select(a.as_mut(), b.as_mut()).await {
        Either::First(res) => {
            res.map_err(Error::Dma)?;
            b.await.map_err(Error::Dma)
        }
        Either::Second(res) => {
            res.map_err(Error::Dma)?;
            a.await.map_err(Error::Dma)
        }
    }
}

/// SPI master bus driver, parameterized by [`Blocking`] or [`Async`] mode.
pub struct Spi<'d, T: Instance, M: Mode = Blocking> {
    _peri: Peri<'d, T>,
    dma: Option<(DmaChannel<'d, M>, DmaChannel<'d, M>)>,
    _mode: PhantomData<M>,
}

impl<'d, T: Instance> Spi<'d, T, Blocking> {
    /// Create a full-duplex blocking SPI master driver (no interrupt binding required).
    pub fn new_blocking<SCK: SckPin, MOSI: MosiPin, MISO: MisoPin>(
        peri: Peri<'d, T>,
        sck: Peri<'d, SCK>,
        mosi: Peri<'d, MOSI>,
        miso: Peri<'d, MISO>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        Self::new_inner(peri, sck, mosi, miso, config)
    }
}

impl<'d, T: Instance> Spi<'d, T, Async> {
    /// Create a full-duplex interrupt-driven async SPI master driver.
    pub fn new<SCK: SckPin, MOSI: MosiPin, MISO: MisoPin>(
        peri: Peri<'d, T>,
        sck: Peri<'d, SCK>,
        mosi: Peri<'d, MOSI>,
        miso: Peri<'d, MISO>,
        _irq: impl Binding<T::Interrupt, InterruptHandler<T>>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        let spi = Self::new_inner(peri, sck, mosi, miso, config)?;
        unsafe { T::Interrupt::enable() };
        Ok(spi)
    }

    /// Attach owned TX and RX DMA channels as a duplex pair to this async SPI bus.
    pub fn with_dma(
        mut self,
        tx_dma: DmaChannel<'d, Async>,
        rx_dma: DmaChannel<'d, Async>,
    ) -> Self {
        self.dma = Some((tx_dma, rx_dma));
        self
    }

    async fn exchange(&mut self, mut data: impl Duplex) -> Result<(), Error> {
        let len = data.len();
        if len == 0 {
            return Ok(());
        }
        let regs = T::regs();
        let guard = OnDrop::new(|| abort(regs));
        let progress = Exchange {
            len,
            sent: 0,
            received: 0,
        };
        fifo::wait_irq(
            &T::state().waker,
            &mut (progress, &mut data),
            |(progress, data)| progress.step(regs, *data),
            |_| critical_section::with(|_| regs.int_sts().modify(|w| w.set_rxf_mask(false))),
            || mask_all_interrupts(regs),
        )
        .await;
        self.flush().await?;
        guard.defuse();
        Ok(())
    }

    /// Async SPI read (clocks out `0xFF` bytes; uses attached DMA channels if present).
    pub async fn read(&mut self, words: &mut [u8]) -> Result<(), Error> {
        if words.is_empty() {
            return Ok(());
        }
        if let Some((tx_dma, rx_dma)) = self.dma.as_mut() {
            let regs = T::regs();
            let _dma = dma_enabled(regs);
            // Schedule matched STAGE_BYTES chunks (RX armed first) so TX never outruns RX staging.
            for chunk in words.chunks_mut(dma::STAGE_BYTES) {
                let len = chunk.len();
                let rx_fut = unsafe {
                    rx_dma.read_from_periph(
                        T::rx_dma_request(),
                        regs.fifo_rdata().as_ptr() as u32,
                        chunk,
                    )
                };
                let tx_fut = unsafe {
                    tx_dma.write_repeat_to_periph(
                        T::tx_dma_request(),
                        regs.fifo_wdata().as_ptr() as u32,
                        0xFFu8,
                        len,
                    )
                };
                try_join_dma(rx_fut, tx_fut).await?;
            }
            return Self::wait_bus_idle_async(regs).await;
        }
        self.exchange(Separate {
            read: words,
            write: &[],
        })
        .await
    }

    /// Async SPI write (discards received bytes; uses attached DMA channels if present).
    pub async fn write(&mut self, words: &[u8]) -> Result<(), Error> {
        if words.is_empty() {
            return Ok(());
        }
        if let Some((tx_dma, rx_dma)) = self.dma.as_mut() {
            let regs = T::regs();
            let _dma = dma_enabled(regs);
            for chunk in words.chunks(dma::STAGE_BYTES) {
                let rx_fut = unsafe {
                    rx_dma.read_discard_from_periph::<u8>(
                        T::rx_dma_request(),
                        regs.fifo_rdata().as_ptr() as u32,
                        chunk.len(),
                    )
                };
                let tx_fut = unsafe {
                    tx_dma.write_to_periph(
                        T::tx_dma_request(),
                        regs.fifo_wdata().as_ptr() as u32,
                        chunk,
                    )
                };
                try_join_dma(rx_fut, tx_fut).await?;
            }
            return Self::wait_bus_idle_async(regs).await;
        }
        self.exchange(Separate {
            read: &mut [],
            write: words,
        })
        .await
    }

    /// Async full-duplex SPI transfer (uses attached DMA channels for equal-length slices).
    pub async fn transfer(&mut self, read: &mut [u8], write: &[u8]) -> Result<(), Error> {
        if read.is_empty() && write.is_empty() {
            return Ok(());
        }
        if read.len() == write.len()
            && let Some((tx_dma, rx_dma)) = self.dma.as_mut()
        {
            let regs = T::regs();
            let _dma = dma_enabled(regs);
            for (r_chunk, w_chunk) in read
                .chunks_mut(dma::STAGE_BYTES)
                .zip(write.chunks(dma::STAGE_BYTES))
            {
                let rx_fut = unsafe {
                    rx_dma.read_from_periph(
                        T::rx_dma_request(),
                        regs.fifo_rdata().as_ptr() as u32,
                        r_chunk,
                    )
                };
                let tx_fut = unsafe {
                    tx_dma.write_to_periph(
                        T::tx_dma_request(),
                        regs.fifo_wdata().as_ptr() as u32,
                        w_chunk,
                    )
                };
                try_join_dma(rx_fut, tx_fut).await?;
            }
            return Self::wait_bus_idle_async(regs).await;
        }
        self.exchange(Separate { read, write }).await
    }

    /// Async in-place full-duplex SPI transfer.
    pub async fn transfer_in_place(&mut self, words: &mut [u8]) -> Result<(), Error> {
        self.exchange(InPlace(words)).await
    }

    /// Wait until the SPI TX FIFO has drained and the bus is idle.
    pub async fn flush(&mut self) -> Result<(), Error> {
        Self::wait_bus_idle_async(T::regs()).await
    }
}

impl<'d, T: Instance, M: Mode> Spi<'d, T, M> {
    fn new_inner<SCK: SckPin, MOSI: MosiPin, MISO: MisoPin>(
        peri: Peri<'d, T>,
        sck: Peri<'d, SCK>,
        mosi: Peri<'d, MOSI>,
        miso: Peri<'d, MISO>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        let spi_clk_hz = crate::clocks::clocks().xclk_hz;
        let div = compute_divider(spi_clk_hz, config.frequency)?;

        let func = T::gpio_func();
        gpio::configure_pad(sck.pin_number(), func, Pull::None, PadDirection::Alternate);
        gpio::configure_pad(mosi.pin_number(), func, Pull::None, PadDirection::Alternate);
        gpio::configure_pad(miso.pin_number(), func, Pull::None, PadDirection::Alternate);

        enable_spi_clock();

        let regs = T::regs();
        regs.config().write(|w| {
            w.set_m_en(false);
            w.set_s_en(false);
            w.set_frame_size(0); // 8-bit frame
            // Bouffalo SPI hardware: SCLK_PH = 1 captures on first edge (CPHA=0 / Mode 0 & 2),
            // SCLK_PH = 0 captures on second edge (CPHA=1 / Mode 1 & 3).
            w.set_sclk_pol(config.mode.polarity == Polarity::IdleHigh);
            w.set_sclk_ph(config.mode.phase == Phase::CaptureOnFirstTransition);
            w.set_bit_inv(config.bit_order == BitOrder::LsbFirst);
            w.set_byte_inv(false);
            w.set_rxd_ignr_en(false);
            w.set_m_cont_en(true);
        });

        regs.prd_0().write(|w| {
            w.set_start(div);
            w.set_stop(div);
            w.set_ph_0(div);
            w.set_ph_1(div);
        });
        regs.prd_1().write(|w| w.set_interval(div));

        regs.fifo_config_0().write(|w| {
            w.set_tx_fifo_clr(true);
            w.set_rx_fifo_clr(true);
        });
        regs.fifo_config_1().write(|w| {
            w.set_tx_fifo_th(0);
            w.set_rx_fifo_th(0);
        });

        regs.int_sts().write(|w| {
            w.set_end_mask(true);
            w.set_txf_mask(true);
            w.set_rxf_mask(true);
            w.set_sto_mask(true);
            w.set_txu_mask(true);
            w.set_fer_mask(true);
            w.set_end_clr(true);
            w.set_sto_clr(true);
            w.set_txu_clr(true);
            w.set_end_en(true);
            w.set_txf_en(true);
            w.set_rxf_en(true);
            w.set_sto_en(true);
            w.set_txu_en(true);
            w.set_fer_en(true);
        });

        regs.config().modify(|w| w.set_m_en(true));

        Ok(Self {
            _peri: peri,
            dma: None,
            _mode: PhantomData,
        })
    }

    fn exchange_byte(&mut self, tx: u8) -> Result<u8, Error> {
        let regs = T::regs();
        let mut spins = 0u32;
        while regs.fifo_config_1().read().tx_fifo_cnt() == 0 {
            spins += 1;
            if spins >= TIMEOUT_SPINS {
                return Err(Error::Timeout);
            }
            core::hint::spin_loop();
        }
        regs.fifo_wdata().write_value(u32::from(tx));

        spins = 0;
        while regs.fifo_config_1().read().rx_fifo_cnt() == 0 {
            spins += 1;
            if spins >= TIMEOUT_SPINS {
                return Err(Error::Timeout);
            }
            core::hint::spin_loop();
        }
        Ok(regs.fifo_rdata().read() as u8)
    }

    fn blocking_exchange(&mut self, mut data: impl Duplex) -> Result<(), Error> {
        for index in 0..data.len() {
            let reply = self.exchange_byte(data.tx(index))?;
            data.rx(index, reply);
        }
        if data.len() == 0 {
            return Ok(());
        }
        self.blocking_flush()
    }

    /// Blocking SPI read.
    pub fn blocking_read(&mut self, words: &mut [u8]) -> Result<(), Error> {
        self.blocking_exchange(Separate {
            read: words,
            write: &[],
        })
    }

    /// Blocking SPI write.
    pub fn blocking_write(&mut self, words: &[u8]) -> Result<(), Error> {
        self.blocking_exchange(Separate {
            read: &mut [],
            write: words,
        })
    }

    /// Blocking full-duplex SPI transfer.
    pub fn blocking_transfer(&mut self, read: &mut [u8], write: &[u8]) -> Result<(), Error> {
        self.blocking_exchange(Separate { read, write })
    }

    /// Blocking in-place full-duplex SPI transfer.
    pub fn blocking_transfer_in_place(&mut self, words: &mut [u8]) -> Result<(), Error> {
        self.blocking_exchange(InPlace(words))
    }

    /// Blocking wait until the SPI TX FIFO has drained and the bus is idle.
    pub fn blocking_flush(&mut self) -> Result<(), Error> {
        let regs = T::regs();
        let mut spins = 0u32;
        while usize::from(regs.fifo_config_1().read().tx_fifo_cnt()) < SPI_FIFO_DEPTH
            || regs.bus_busy().read().busy()
        {
            spins += 1;
            if spins >= TIMEOUT_SPINS {
                return Err(Error::Timeout);
            }
            core::hint::spin_loop();
        }
        Ok(())
    }

    async fn wait_bus_idle_async(regs: pac::spi::Spi) -> Result<(), Error> {
        let mut spins = 0u32;
        while usize::from(regs.fifo_config_1().read().tx_fifo_cnt()) < SPI_FIFO_DEPTH
            || regs.bus_busy().read().busy()
        {
            spins += 1;
            if spins >= TIMEOUT_SPINS {
                return Err(Error::Timeout);
            }
            embassy_futures::yield_now().await;
        }
        Ok(())
    }
}

impl<T: Instance, M: Mode> ErrorType for Spi<'_, T, M> {
    type Error = Error;
}

impl<T: Instance, M: Mode> SpiBus<u8> for Spi<'_, T, M> {
    fn read(&mut self, words: &mut [u8]) -> Result<(), Self::Error> {
        self.blocking_read(words)
    }

    fn write(&mut self, words: &[u8]) -> Result<(), Self::Error> {
        self.blocking_write(words)
    }

    fn transfer(&mut self, read: &mut [u8], write: &[u8]) -> Result<(), Self::Error> {
        self.blocking_transfer(read, write)
    }

    fn transfer_in_place(&mut self, words: &mut [u8]) -> Result<(), Self::Error> {
        self.blocking_transfer_in_place(words)
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        self.blocking_flush()
    }
}

impl<T: Instance> embedded_hal_async::spi::SpiBus<u8> for Spi<'_, T, Async> {
    async fn read(&mut self, words: &mut [u8]) -> Result<(), Self::Error> {
        Spi::read(self, words).await
    }

    async fn write(&mut self, words: &[u8]) -> Result<(), Self::Error> {
        Spi::write(self, words).await
    }

    async fn transfer(&mut self, read: &mut [u8], write: &[u8]) -> Result<(), Self::Error> {
        Spi::transfer(self, read, write).await
    }

    async fn transfer_in_place(&mut self, words: &mut [u8]) -> Result<(), Self::Error> {
        Spi::transfer_in_place(self, words).await
    }

    async fn flush(&mut self) -> Result<(), Self::Error> {
        Spi::flush(self).await
    }
}
