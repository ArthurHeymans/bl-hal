//! DMA controller driver (blocking and interrupt-driven async) for BL616/BL618 DMA v2.

use core::future::poll_fn;
use core::marker::PhantomData;
use core::sync::atomic::{AtomicU32, Ordering};
use core::task::Poll;

use embassy_hal_internal::drop::OnDrop;
use embassy_sync::waitqueue::AtomicWaker;
use zerocopy::{FromBytes, Immutable, IntoBytes};

pub use crate::dma_mem::uncached_addr;
use crate::dma_mem::{DmaBuf, fence_after_dma, fence_before_dma};
use crate::interrupt::typelevel::{Binding, DMA0_ALL, Handler, Interrupt as _};
use crate::mode::{Async, Blocking, Mode};
use crate::pac;
use crate::pac::dma::vals::{BurstSize, DataWidth, Direction};
use crate::{Peri, PeripheralType};

const NUM_CHANNELS: usize = 4;
const MAX_TRANSFER_WORDS: usize = 4095;
const MEMCPY_TIMEOUT_SPINS: u32 = 4_000_000;
/// Size in bytes of each DMA channel's private uncached staging buffer.
pub(crate) const STAGE_BYTES: usize = 256;

// Each DMA channel singleton exclusively owns its own 32-byte-aligned staging buffer,
// accessed through the uncached alias (`0x2xxx_xxxx`) for E907 D-cache coherency and
// forget-safe async slice transfers.
static STAGE_BUFS: [DmaBuf<STAGE_BYTES>; NUM_CHANNELS] = [const { DmaBuf::new() }; NUM_CHANNELS];

static ACTIVE_MASK: AtomicU32 = AtomicU32::new(0);
static ERROR_MASK: AtomicU32 = AtomicU32::new(0);

static WAKERS: [AtomicWaker; NUM_CHANNELS] = [const { AtomicWaker::new() }; NUM_CHANNELS];

/// BL616/BL618 peripheral DMA request IDs (from `bouffalo_sdk` `bflb_dma.h`).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    Uart0Rx = 0,
    Uart0Tx = 1,
    Uart1Rx = 2,
    Uart1Tx = 3,
    I2c0Rx = 6,
    I2c0Tx = 7,
    Wo = 9,
    Spi0Rx = 10,
    Spi0Tx = 11,
    AudacTx = 13,
    I2sRx = 16,
    I2sTx = 17,
    DbiTx = 20,
    AuadcRx = 21,
    Adc = 22,
    Dac = 23,
}

/// DMA transfer error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// AHB bus error reported by the DMA controller.
    BusError,
    /// Source and destination slices had different lengths.
    LengthMismatch,
    /// Blocking transfer timed out waiting for terminal count.
    Timeout,
}

trait SealedWord {
    const WIDTH: DataWidth;
}

/// Supported DMA transfer element widths (`u8`, `u16`, `u32`).
#[allow(private_bounds)]
pub trait Word: Copy + FromBytes + IntoBytes + Immutable + SealedWord {}

impl SealedWord for u8 {
    const WIDTH: DataWidth = DataWidth::BITS8;
}
impl Word for u8 {}

impl SealedWord for u16 {
    const WIDTH: DataWidth = DataWidth::BITS16;
}
impl Word for u16 {}

impl SealedWord for u32 {
    const WIDTH: DataWidth = DataWidth::BITS32;
}
impl Word for u32 {}

pub(crate) trait SealedChannel {
    fn number(&self) -> u8;
}

/// Sealed trait implemented by DMA channel singletons (`DMA0_CH0..DMA0_CH3`).
#[allow(private_bounds)]
pub trait Channel: PeripheralType + SealedChannel + Sized + 'static {
    #[inline]
    fn channel_number(&self) -> u8 {
        self.number()
    }
}

/// Interrupt handler for [`DmaChannel`] in [`Async`] mode, bound to `DMA0_ALL`.
pub struct InterruptHandler;

impl Handler<DMA0_ALL> for InterruptHandler {
    unsafe fn on_interrupt() {
        let dma = pac::DMA0;
        let tc = dma.int_tc_status().read();
        let err = dma.int_err_status().read();
        if tc != 0 {
            dma.int_tc_clear().write_value(tc);
        }
        if err != 0 {
            dma.int_err_clear().write_value(err);
            ERROR_MASK.fetch_or(err, Ordering::Release);
        }
        let done = tc | err;
        for (ch, waker) in WAKERS.iter().enumerate() {
            let bit = 1u32 << ch;
            if (done & bit) != 0 {
                dma.ch(ch).config().modify(|w| {
                    w.set_itc(true);
                    w.set_ie(true);
                });
                ACTIVE_MASK.fetch_and(!bit, Ordering::AcqRel);
                waker.wake();
            }
        }
    }
}

fn ensure_dma_enabled() {
    critical_section::with(|_| {
        pac::GLB.cgen_cfg1().modify(|w| w.set_dma(true));
        if !pac::DMA0.top_config().read().e() {
            pac::DMA0.top_config().modify(|w| {
                w.set_e(true);
                w.set_m(false);
            });
        }
    });
}

fn stop_and_clear(ch: usize) {
    let dma = pac::DMA0;
    let bit = 1u32 << ch;
    let c = dma.ch(ch);
    // Halt new DMA requests and mask interrupts first so the PL080 channel drains its FIFO
    // cleanly before disabling. Do not return while `enbld_chns` or `config.a` (active) is set.
    c.config().modify(|w| {
        w.set_h(true);
        w.set_itc(true);
        w.set_ie(true);
    });
    while c.config().read().a() {
        core::hint::spin_loop();
    }
    c.config().modify(|w| {
        w.set_e(false);
        w.set_h(false);
    });
    while (dma.enbld_chns().read() & bit) != 0 || c.config().read().a() {
        core::hint::spin_loop();
    }
    dma.int_tc_clear().write_value(bit);
    dma.int_err_clear().write_value(bit);
    ACTIVE_MASK.fetch_and(!bit, Ordering::AcqRel);
    ERROR_MASK.fetch_and(!bit, Ordering::AcqRel);
    fence_after_dma();
}

/// How the memory side of a peripheral transfer advances.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Memory {
    /// One buffer element per word.
    Increment,
    /// The same element for every word: a repeated TX value or an RX sink.
    Fixed,
}

/// One hardware transfer between a channel's staging buffer and a peripheral or itself.
///
/// Holds bus addresses, not pointers, so a future keeping one across an await stays `Send`.
#[derive(Clone, Copy)]
enum Transfer {
    Copy {
        src: u32,
        dst: u32,
    },
    ToPeriph {
        req: Request,
        src: u32,
        fifo: u32,
        memory: Memory,
    },
    FromPeriph {
        req: Request,
        fifo: u32,
        dst: u32,
        memory: Memory,
    },
}

/// Whether completion raises `DMA0_ALL`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Completion {
    Interrupt,
    Polled,
}

fn launch<T: Word>(ch: usize, transfer: Transfer, count: usize, completion: Completion) {
    debug_assert!(count <= MAX_TRANSFER_WORDS);
    stop_and_clear(ch);

    let c = pac::DMA0.ch(ch);
    let (src, dst, src_step, dst_step) = match transfer {
        Transfer::Copy { src, dst } => (src, dst, Memory::Increment, Memory::Increment),
        Transfer::ToPeriph {
            src, fifo, memory, ..
        } => (src, fifo, memory, Memory::Fixed),
        Transfer::FromPeriph {
            fifo, dst, memory, ..
        } => (fifo, dst, Memory::Fixed, memory),
    };
    c.src_addr().write_value(src);
    c.dst_addr().write_value(dst);
    c.lli().write_value(0);
    c.control().write(|w| {
        w.set_transfer_size(count as u16);
        w.set_sbsize(BurstSize::INCR1);
        w.set_dbsize(BurstSize::INCR1);
        w.set_swidth(T::WIDTH);
        w.set_dwidth(T::WIDTH);
        w.set_si(src_step == Memory::Increment);
        w.set_di(dst_step == Memory::Increment);
        w.set_i(true);
    });
    c.config().write(|w| {
        match transfer {
            Transfer::Copy { .. } => w.set_flow_cntrl(Direction::MEM_TO_MEM),
            Transfer::ToPeriph { req, .. } => {
                w.set_flow_cntrl(Direction::MEM_TO_PERIPH);
                w.set_dst_peripheral(req as u8);
            }
            Transfer::FromPeriph { req, .. } => {
                w.set_flow_cntrl(Direction::PERIPH_TO_MEM);
                w.set_src_peripheral(req as u8);
            }
        }
        // ITC and IE are active-low masks: true = masked, false = unmasked.
        w.set_itc(completion == Completion::Polled);
        w.set_ie(completion == Completion::Polled);
    });

    if completion == Completion::Interrupt {
        ACTIVE_MASK.fetch_or(1 << ch, Ordering::Release);
    }
    fence_before_dma();
    c.config().modify(|w| w.set_e(true));
}

/// Staged elements per hardware transfer.
const fn stage_words<T>() -> usize {
    STAGE_BYTES / size_of::<T>()
}

/// Split `count` words into hardware transfers that need no staging.
fn unstaged(count: usize) -> impl Iterator<Item = usize> {
    (0..count)
        .step_by(MAX_TRANSFER_WORDS)
        .map(move |done| (count - done).min(MAX_TRANSFER_WORDS))
}

/// DMA channel driver, parameterized by [`Blocking`] or [`Async`] mode.
pub struct DmaChannel<'d, M: Mode = Blocking> {
    ch: u8,
    _lifetime: PhantomData<&'d ()>,
    _mode: PhantomData<M>,
}

impl<'d> DmaChannel<'d, Blocking> {
    /// Create a blocking DMA channel driver (no interrupt binding required).
    pub fn new_blocking<C: Channel>(ch: Peri<'d, C>) -> Self {
        ensure_dma_enabled();
        let num = ch.channel_number();
        stop_and_clear(usize::from(num));
        Self {
            ch: num,
            _lifetime: PhantomData,
            _mode: PhantomData,
        }
    }
}

impl<'d> DmaChannel<'d, Async> {
    /// Create an interrupt-driven async DMA channel driver bound to `DMA0_ALL`.
    pub fn new<C: Channel>(
        ch: Peri<'d, C>,
        _irq: impl Binding<DMA0_ALL, InterruptHandler>,
    ) -> Self {
        ensure_dma_enabled();
        let num = ch.channel_number();
        stop_and_clear(usize::from(num));
        unsafe { DMA0_ALL::enable() };
        Self {
            ch: num,
            _lifetime: PhantomData,
            _mode: PhantomData,
        }
    }

    async fn run<T: Word>(&mut self, transfer: Transfer, count: usize) -> Result<(), Error> {
        let ch = usize::from(self.ch);
        let bit = 1u32 << ch;
        let guard = OnDrop::new(|| stop_and_clear(ch));

        let mut launched = false;
        poll_fn(|cx| {
            WAKERS[ch].register(cx.waker());
            if !launched {
                launch::<T>(ch, transfer, count, Completion::Interrupt);
                launched = true;
            }
            if (ACTIVE_MASK.load(Ordering::Acquire) & bit) == 0 {
                return Poll::Ready(());
            }
            Poll::Pending
        })
        .await;

        fence_after_dma();
        let had_err = (ERROR_MASK.fetch_and(!bit, Ordering::AcqRel) & bit) != 0;
        guard.defuse();
        if had_err {
            Err(Error::BusError)
        } else {
            Ok(())
        }
    }

    /// Async memory-to-memory DMA copy via uncached channel staging (D-cache coherent).
    pub async fn memcpy<T: Word>(&mut self, src: &[T], dst: &mut [T]) -> Result<(), Error> {
        for (transfer, src, dst) in self.copies(src, dst)? {
            let stage = self.stage();
            stage.write(0, src.as_bytes());
            self.run::<T>(transfer, src.len()).await?;
            stage.read(COPY_DST, dst.as_mut_bytes());
        }
        Ok(())
    }

    /// Async memory-to-peripheral DMA transfer via uncached channel staging.
    ///
    /// # Safety
    /// `fifo` must be the address of a peripheral TX FIFO register matching `req` and `T::WIDTH`,
    /// with the peripheral's DMA TX enable bit set.
    pub(crate) async unsafe fn write_to_periph<T: Word>(
        &mut self,
        req: Request,
        fifo: u32,
        src: &[T],
    ) -> Result<(), Error> {
        for chunk in src.chunks(stage_words::<T>()) {
            let transfer = self.stage_tx(req, fifo, chunk, Memory::Increment);
            self.run::<T>(transfer, chunk.len()).await?;
        }
        Ok(())
    }

    /// Async repeated-value memory-to-peripheral DMA transfer (non-incrementing uncached source).
    ///
    /// Useful for clocking out dummy bytes during DMA-backed SPI reads.
    ///
    /// # Safety
    /// As for [`Self::write_to_periph`].
    pub(crate) async unsafe fn write_repeat_to_periph<T: Word>(
        &mut self,
        req: Request,
        fifo: u32,
        word: T,
        count: usize,
    ) -> Result<(), Error> {
        let transfer = self.stage_tx(req, fifo, &[word], Memory::Fixed);
        for count in unstaged(count) {
            self.run::<T>(transfer, count).await?;
        }
        Ok(())
    }

    /// Async peripheral-to-memory DMA transfer via uncached channel staging.
    ///
    /// # Safety
    /// `fifo` must be the address of a peripheral RX FIFO register matching `req` and `T::WIDTH`,
    /// with the peripheral's DMA RX enable bit set.
    pub(crate) async unsafe fn read_from_periph<T: Word>(
        &mut self,
        req: Request,
        fifo: u32,
        dst: &mut [T],
    ) -> Result<(), Error> {
        let transfer = self.stage_rx(req, fifo, Memory::Increment);
        for chunk in dst.chunks_mut(stage_words::<T>()) {
            self.run::<T>(transfer, chunk.len()).await?;
            self.stage().read(0, chunk.as_mut_bytes());
        }
        Ok(())
    }

    /// Async peripheral-to-memory DMA drain into an uncached non-incrementing sink slot.
    ///
    /// # Safety
    /// As for [`Self::read_from_periph`].
    pub(crate) async unsafe fn read_discard_from_periph<T: Word>(
        &mut self,
        req: Request,
        fifo: u32,
        count: usize,
    ) -> Result<(), Error> {
        let transfer = self.stage_rx(req, fifo, Memory::Fixed);
        for count in unstaged(count) {
            self.run::<T>(transfer, count).await?;
        }
        Ok(())
    }
}

/// A copy stages its source in the first half of the buffer and its result in the second.
const COPY_DST: usize = STAGE_BYTES / 2;

impl<M: Mode> DmaChannel<'_, M> {
    fn stage(&self) -> &'static DmaBuf<STAGE_BYTES> {
        &STAGE_BUFS[usize::from(self.ch)]
    }

    fn stage_tx<T: Word>(
        &mut self,
        req: Request,
        fifo: u32,
        words: &[T],
        memory: Memory,
    ) -> Transfer {
        self.stage().write(0, words.as_bytes());
        Transfer::ToPeriph {
            req,
            src: self.stage().addr(),
            fifo,
            memory,
        }
    }

    fn stage_rx(&mut self, req: Request, fifo: u32, memory: Memory) -> Transfer {
        Transfer::FromPeriph {
            req,
            fifo,
            dst: self.stage().addr(),
            memory,
        }
    }

    /// Pair up the chunks of a memory-to-memory copy.
    fn copies<'s, T: Word>(
        &self,
        src: &'s [T],
        dst: &'s mut [T],
    ) -> Result<impl Iterator<Item = (Transfer, &'s [T], &'s mut [T])> + use<'s, T, M>, Error> {
        if src.len() != dst.len() {
            return Err(Error::LengthMismatch);
        }
        let base = self.stage().addr();
        let transfer = Transfer::Copy {
            src: base,
            dst: base + COPY_DST as u32,
        };
        let words = stage_words::<T>() / 2;
        Ok(src
            .chunks(words)
            .zip(dst.chunks_mut(words))
            .map(move |(src, dst)| (transfer, src, dst)))
    }

    fn run_blocking<T: Word>(
        &mut self,
        transfer: Transfer,
        count: usize,
        timeout_spins: Option<u32>,
    ) -> Result<(), Error> {
        let ch = usize::from(self.ch);
        let bit = 1u32 << ch;
        let dma = pac::DMA0;
        launch::<T>(ch, transfer, count, Completion::Polled);

        let mut spins = 0u32;
        loop {
            if (dma.raw_int_err_status().read() & bit) != 0 {
                stop_and_clear(ch);
                return Err(Error::BusError);
            }
            if (dma.raw_int_tc_status().read() & bit) != 0 {
                dma.int_tc_clear().write_value(bit);
                fence_after_dma();
                return Ok(());
            }
            if let Some(limit) = timeout_spins {
                spins += 1;
                if spins >= limit {
                    stop_and_clear(ch);
                    return Err(Error::Timeout);
                }
            }
            core::hint::spin_loop();
        }
    }

    /// Blocking memory-to-memory DMA copy via uncached channel staging (D-cache coherent).
    pub fn blocking_memcpy<T: Word>(&mut self, src: &[T], dst: &mut [T]) -> Result<(), Error> {
        for (transfer, src, dst) in self.copies(src, dst)? {
            let stage = self.stage();
            stage.write(0, src.as_bytes());
            self.run_blocking::<T>(transfer, src.len(), Some(MEMCPY_TIMEOUT_SPINS))?;
            stage.read(COPY_DST, dst.as_mut_bytes());
        }
        Ok(())
    }

    /// Blocking memory-to-peripheral DMA transfer via uncached channel staging.
    ///
    /// Waits for peripheral-paced completion without an arbitrary spin timeout.
    ///
    /// # Safety
    /// `fifo` must be the address of a peripheral TX FIFO register matching `req` and `T::WIDTH`,
    /// with the peripheral's DMA TX enable bit set.
    pub(crate) unsafe fn blocking_write_to_periph<T: Word>(
        &mut self,
        req: Request,
        fifo: u32,
        src: &[T],
    ) -> Result<(), Error> {
        for chunk in src.chunks(stage_words::<T>()) {
            let transfer = self.stage_tx(req, fifo, chunk, Memory::Increment);
            self.run_blocking::<T>(transfer, chunk.len(), None)?;
        }
        Ok(())
    }

    /// Blocking peripheral-to-memory DMA transfer via uncached channel staging.
    ///
    /// Waits for peripheral-paced completion without an arbitrary spin timeout.
    ///
    /// # Safety
    /// `fifo` must be the address of a peripheral RX FIFO register matching `req` and `T::WIDTH`,
    /// with the peripheral's DMA RX enable bit set.
    pub(crate) unsafe fn blocking_read_from_periph<T: Word>(
        &mut self,
        req: Request,
        fifo: u32,
        dst: &mut [T],
    ) -> Result<(), Error> {
        let transfer = self.stage_rx(req, fifo, Memory::Increment);
        for chunk in dst.chunks_mut(stage_words::<T>()) {
            self.run_blocking::<T>(transfer, chunk.len(), None)?;
            self.stage().read(0, chunk.as_mut_bytes());
        }
        Ok(())
    }
}
