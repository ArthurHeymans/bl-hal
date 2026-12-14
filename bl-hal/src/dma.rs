//! DMA controller driver (blocking and interrupt-driven async) for BL616/BL618 DMA v2.

use core::cell::UnsafeCell;
use core::future::poll_fn;
use core::marker::PhantomData;
use core::sync::atomic::{AtomicU32, Ordering, compiler_fence};
use core::task::Poll;

use embassy_sync::waitqueue::AtomicWaker;

use crate::interrupt::typelevel::{Binding, DMA0_ALL, Handler, Interrupt as _};
use crate::mode::{Async, Blocking, Mode};
use crate::pac;
use crate::pac::dma::vals::{BurstSize, DataWidth, Direction};
use crate::{Peri, PeripheralType};

const NUM_CHANNELS: usize = 4;
const MAX_TRANSFER_WORDS: usize = 4095;
const MEMCPY_TIMEOUT_SPINS: u32 = 4_000_000;
const STAGE_BYTES: usize = 256;

/// Map a BL616/BL618 cached OCRAM/WRAM address (`0x6xxx_xxxx`) to its uncached alias (`0x2xxx_xxxx`).
#[inline]
pub fn uncached_addr<T>(ptr: *mut T) -> *mut T {
    let addr = ptr as usize;
    if (addr & 0xF000_0000) == 0x6000_0000 {
        (addr & !0x4000_0000) as *mut T
    } else {
        ptr
    }
}

#[repr(align(32))]
struct StageBuf(UnsafeCell<[u8; STAGE_BYTES]>);
unsafe impl Sync for StageBuf {}

// Each DMA channel singleton exclusively owns its own 32-byte-aligned staging buffer,
// accessed through the uncached alias (`0x2xxx_xxxx`) for E907 D-cache coherency and
// forget-safe async slice transfers.
static STAGE_BUFS: [StageBuf; NUM_CHANNELS] = [
    StageBuf(UnsafeCell::new([0; STAGE_BYTES])),
    StageBuf(UnsafeCell::new([0; STAGE_BYTES])),
    StageBuf(UnsafeCell::new([0; STAGE_BYTES])),
    StageBuf(UnsafeCell::new([0; STAGE_BYTES])),
];

/// 32-byte-aligned, cache-line-isolated buffer for zero-copy DMA transfers.
///
/// All CPU reads and writes go through the BL616 uncached RAM alias (`0x2xxx_xxxx`)
/// so transfers remain coherent when the E907 D-cache is enabled.
#[repr(align(32))]
pub struct DmaBuffer<T: Word, const N: usize> {
    data: UnsafeCell<[T; N]>,
}

impl<T: Word, const N: usize> DmaBuffer<T, N> {
    /// Create a new DMA buffer initialized with `init`.
    pub const fn new(init: [T; N]) -> Self {
        Self {
            data: UnsafeCell::new(init),
        }
    }

    /// Number of elements in this buffer.
    #[inline]
    pub const fn len(&self) -> usize {
        N
    }

    /// Returns `true` if `N == 0`.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        N == 0
    }

    /// Write `src` into this buffer via the uncached alias.
    ///
    /// Panics if `src.len() > N`.
    pub fn write_from_slice(&mut self, src: &[T]) {
        assert!(src.len() <= N);
        let dst = uncached_addr(self.data.get().cast::<T>());
        for (i, &v) in src.iter().enumerate() {
            unsafe { dst.add(i).write_volatile(v) };
        }
    }

    /// Read from this buffer into `dst` via the uncached alias.
    ///
    /// Panics if `dst.len() > N`.
    pub fn read_to_slice(&self, dst: &mut [T]) {
        assert!(dst.len() <= N);
        let src = uncached_addr(self.data.get().cast::<T>());
        for (i, slot) in dst.iter_mut().enumerate() {
            *slot = unsafe { src.add(i).read_volatile() };
        }
    }

    #[inline]
    fn dma_ptr(&self) -> u32 {
        uncached_addr(self.data.get().cast::<T>()) as u32
    }
}

/// Order normal memory writes before MMIO DMA trigger (`fence w,o`).
#[inline]
fn fence_before_dma() {
    compiler_fence(Ordering::SeqCst);
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("fence w, o", options(nostack, preserves_flags));
    }
}

/// Order DMA completion / MMIO status reads before reading destination memory (`fence i,r`).
#[inline]
fn fence_after_dma() {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("fence i, r", options(nostack, preserves_flags));
    }
    compiler_fence(Ordering::SeqCst);
}

static ACTIVE_MASK: AtomicU32 = AtomicU32::new(0);
static ERROR_MASK: AtomicU32 = AtomicU32::new(0);

#[allow(clippy::declare_interior_mutable_const)]
const NEW_WAKER: AtomicWaker = AtomicWaker::new();
static WAKERS: [AtomicWaker; NUM_CHANNELS] = [NEW_WAKER; NUM_CHANNELS];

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
pub trait Word: Copy + SealedWord {}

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

#[inline]
fn stage_ptr<T: Word>(ch: usize, byte_offset: usize) -> *mut T {
    let base = uncached_addr(STAGE_BUFS[ch].0.get().cast::<u8>());
    unsafe { base.add(byte_offset).cast::<T>() }
}

fn write_stage<T: Word>(ch: usize, byte_offset: usize, src: &[T]) -> u32 {
    let dst = stage_ptr::<T>(ch, byte_offset);
    for (i, &v) in src.iter().enumerate() {
        unsafe { dst.add(i).write_volatile(v) };
    }
    dst as u32
}

fn read_stage<T: Word>(ch: usize, byte_offset: usize, dst: &mut [T]) {
    let src = stage_ptr::<T>(ch, byte_offset);
    for (i, slot) in dst.iter_mut().enumerate() {
        *slot = unsafe { src.add(i).read_volatile() };
    }
}

struct TransferConfig {
    src_addr: u32,
    dst_addr: u32,
    count: u16,
    width: DataWidth,
    src_inc: bool,
    dst_inc: bool,
    direction: Direction,
    src_req: Option<Request>,
    dst_req: Option<Request>,
}

fn launch_chunk(ch: usize, cfg: &TransferConfig, async_irq: bool) {
    let dma = pac::DMA0;
    let bit = 1u32 << ch;
    stop_and_clear(ch);

    let c = dma.ch(ch);
    c.src_addr().write_value(cfg.src_addr);
    c.dst_addr().write_value(cfg.dst_addr);
    c.lli().write_value(0);
    c.control().write(|w| {
        w.set_transfer_size(cfg.count);
        w.set_sbsize(BurstSize::INCR1);
        w.set_dbsize(BurstSize::INCR1);
        w.set_swidth(cfg.width);
        w.set_dwidth(cfg.width);
        w.set_si(cfg.src_inc);
        w.set_di(cfg.dst_inc);
        w.set_i(true);
    });
    c.config().write(|w| {
        w.set_e(false);
        w.set_src_peripheral(cfg.src_req.map_or(0, |r| r as u8));
        w.set_dst_peripheral(cfg.dst_req.map_or(0, |r| r as u8));
        w.set_flow_cntrl(cfg.direction);
        // ITC and IE are active-low masks: true = masked, false = unmasked.
        w.set_itc(!async_irq);
        w.set_ie(!async_irq);
    });

    if async_irq {
        ACTIVE_MASK.fetch_or(bit, Ordering::Release);
    }
    fence_before_dma();
    c.config().modify(|w| w.set_e(true));
}

struct CancelGuard {
    ch: usize,
    active: bool,
}

impl CancelGuard {
    fn new(ch: usize) -> Self {
        Self { ch, active: true }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if self.active {
            stop_and_clear(self.ch);
        }
    }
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
        crate::rt::enable_irq(DMA0_ALL::IRQ);
        Self {
            ch: num,
            _lifetime: PhantomData,
            _mode: PhantomData,
        }
    }

    async fn run_chunk_async(&mut self, cfg: &TransferConfig) -> Result<(), Error> {
        let ch = usize::from(self.ch);
        let bit = 1u32 << ch;
        let mut guard = CancelGuard::new(ch);

        let mut launched = false;
        poll_fn(|cx| {
            WAKERS[ch].register(cx.waker());
            if !launched {
                launch_chunk(ch, cfg, true);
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
        guard.disarm();
        if had_err {
            Err(Error::BusError)
        } else {
            Ok(())
        }
    }

    /// Async memory-to-memory DMA copy via uncached channel staging (D-cache coherent).
    pub async fn memcpy<T: Word>(&mut self, src: &[T], dst: &mut [T]) -> Result<(), Error> {
        if src.len() != dst.len() {
            return Err(Error::LengthMismatch);
        }
        let ch = usize::from(self.ch);
        let half_bytes = STAGE_BYTES / 2;
        let max_words = (half_bytes / core::mem::size_of::<T>()).max(1);
        let mut offset = 0usize;
        while offset < src.len() {
            let chunk = (src.len() - offset).min(max_words);
            let src_addr = write_stage(ch, 0, &src[offset..offset + chunk]);
            let dst_addr = stage_ptr::<T>(ch, half_bytes) as u32;
            let cfg = TransferConfig {
                src_addr,
                dst_addr,
                count: chunk as u16,
                width: T::WIDTH,
                src_inc: true,
                dst_inc: true,
                direction: Direction::MEM_TO_MEM,
                src_req: None,
                dst_req: None,
            };
            self.run_chunk_async(&cfg).await?;
            read_stage(ch, half_bytes, &mut dst[offset..offset + chunk]);
            offset += chunk;
        }
        Ok(())
    }

    /// Zero-copy async memory-to-memory DMA copy between [`DmaBuffer`]s.
    pub async fn memcpy_buf<T: Word, const N: usize>(
        &mut self,
        src: &DmaBuffer<T, N>,
        dst: &mut DmaBuffer<T, N>,
    ) -> Result<(), Error> {
        let mut offset = 0usize;
        let elem = core::mem::size_of::<T>() as u32;
        while offset < N {
            let chunk = (N - offset).min(MAX_TRANSFER_WORDS);
            let cfg = TransferConfig {
                src_addr: src.dma_ptr() + (offset as u32) * elem,
                dst_addr: dst.dma_ptr() + (offset as u32) * elem,
                count: chunk as u16,
                width: T::WIDTH,
                src_inc: true,
                dst_inc: true,
                direction: Direction::MEM_TO_MEM,
                src_req: None,
                dst_req: None,
            };
            self.run_chunk_async(&cfg).await?;
            offset += chunk;
        }
        Ok(())
    }

    /// Async memory-to-peripheral DMA transfer via uncached channel staging.
    ///
    /// # Safety
    /// `periph_addr` must be a valid peripheral TX FIFO register matching `req` and `T::WIDTH`,
    /// with the peripheral's DMA TX enable bit set.
    pub(crate) async unsafe fn write_to_periph<T: Word>(
        &mut self,
        req: Request,
        periph_addr: *mut u32,
        src: &[T],
    ) -> Result<(), Error> {
        let ch = usize::from(self.ch);
        let max_words = (STAGE_BYTES / core::mem::size_of::<T>()).max(1);
        let mut offset = 0usize;
        while offset < src.len() {
            let chunk = (src.len() - offset).min(max_words);
            let src_addr = write_stage(ch, 0, &src[offset..offset + chunk]);
            let cfg = TransferConfig {
                src_addr,
                dst_addr: periph_addr as u32,
                count: chunk as u16,
                width: T::WIDTH,
                src_inc: true,
                dst_inc: false,
                direction: Direction::MEM_TO_PERIPH,
                src_req: None,
                dst_req: Some(req),
            };
            self.run_chunk_async(&cfg).await?;
            offset += chunk;
        }
        Ok(())
    }

    /// Async repeated-value memory-to-peripheral DMA transfer (non-incrementing uncached source).
    ///
    /// Useful for clocking out dummy bytes during DMA-backed SPI reads.
    ///
    /// # Safety
    /// `periph_addr` must be a valid peripheral TX FIFO register matching `req` and `T::WIDTH`,
    /// with the peripheral's DMA TX enable bit set.
    pub(crate) async unsafe fn write_repeat_to_periph<T: Word>(
        &mut self,
        req: Request,
        periph_addr: *mut u32,
        word: T,
        count: usize,
    ) -> Result<(), Error> {
        let ch = usize::from(self.ch);
        let src_addr = write_stage(ch, 0, &[word]);
        let mut remaining = count;
        while remaining > 0 {
            let chunk = remaining.min(MAX_TRANSFER_WORDS);
            let cfg = TransferConfig {
                src_addr,
                dst_addr: periph_addr as u32,
                count: chunk as u16,
                width: T::WIDTH,
                src_inc: false,
                dst_inc: false,
                direction: Direction::MEM_TO_PERIPH,
                src_req: None,
                dst_req: Some(req),
            };
            self.run_chunk_async(&cfg).await?;
            remaining -= chunk;
        }
        Ok(())
    }

    /// Async peripheral-to-memory DMA transfer via uncached channel staging.
    ///
    /// # Safety
    /// `periph_addr` must be a valid peripheral RX FIFO register matching `req` and `T::WIDTH`,
    /// with the peripheral's DMA RX enable bit set.
    pub(crate) async unsafe fn read_from_periph<T: Word>(
        &mut self,
        req: Request,
        periph_addr: *const u32,
        dst: &mut [T],
    ) -> Result<(), Error> {
        let ch = usize::from(self.ch);
        let max_words = (STAGE_BYTES / core::mem::size_of::<T>()).max(1);
        let dst_addr = stage_ptr::<T>(ch, 0) as u32;
        let mut offset = 0usize;
        while offset < dst.len() {
            let chunk = (dst.len() - offset).min(max_words);
            let cfg = TransferConfig {
                src_addr: periph_addr as u32,
                dst_addr,
                count: chunk as u16,
                width: T::WIDTH,
                src_inc: false,
                dst_inc: true,
                direction: Direction::PERIPH_TO_MEM,
                src_req: Some(req),
                dst_req: None,
            };
            self.run_chunk_async(&cfg).await?;
            read_stage(ch, 0, &mut dst[offset..offset + chunk]);
            offset += chunk;
        }
        Ok(())
    }

    /// Async peripheral-to-memory DMA drain into an uncached non-incrementing sink slot.
    ///
    /// # Safety
    /// `periph_addr` must be a valid peripheral RX FIFO register matching `req` and `T::WIDTH`,
    /// with the peripheral's DMA RX enable bit set.
    pub(crate) async unsafe fn read_discard_from_periph<T: Word>(
        &mut self,
        req: Request,
        periph_addr: *const u32,
        count: usize,
    ) -> Result<(), Error> {
        let ch = usize::from(self.ch);
        let dst_addr = stage_ptr::<T>(ch, 0) as u32;
        let mut remaining = count;
        while remaining > 0 {
            let chunk = remaining.min(MAX_TRANSFER_WORDS);
            let cfg = TransferConfig {
                src_addr: periph_addr as u32,
                dst_addr,
                count: chunk as u16,
                width: T::WIDTH,
                src_inc: false,
                dst_inc: false,
                direction: Direction::PERIPH_TO_MEM,
                src_req: Some(req),
                dst_req: None,
            };
            self.run_chunk_async(&cfg).await?;
            remaining -= chunk;
        }
        Ok(())
    }
}

impl<M: Mode> DmaChannel<'_, M> {
    fn run_chunk_blocking(
        &mut self,
        cfg: &TransferConfig,
        timeout_spins: Option<u32>,
    ) -> Result<(), Error> {
        let ch = usize::from(self.ch);
        let bit = 1u32 << ch;
        let dma = pac::DMA0;
        launch_chunk(ch, cfg, false);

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
        if src.len() != dst.len() {
            return Err(Error::LengthMismatch);
        }
        let ch = usize::from(self.ch);
        let half_bytes = STAGE_BYTES / 2;
        let max_words = (half_bytes / core::mem::size_of::<T>()).max(1);
        let mut offset = 0usize;
        while offset < src.len() {
            let chunk = (src.len() - offset).min(max_words);
            let src_addr = write_stage(ch, 0, &src[offset..offset + chunk]);
            let dst_addr = stage_ptr::<T>(ch, half_bytes) as u32;
            let cfg = TransferConfig {
                src_addr,
                dst_addr,
                count: chunk as u16,
                width: T::WIDTH,
                src_inc: true,
                dst_inc: true,
                direction: Direction::MEM_TO_MEM,
                src_req: None,
                dst_req: None,
            };
            self.run_chunk_blocking(&cfg, Some(MEMCPY_TIMEOUT_SPINS))?;
            read_stage(ch, half_bytes, &mut dst[offset..offset + chunk]);
            offset += chunk;
        }
        Ok(())
    }

    /// Zero-copy blocking memory-to-memory DMA copy between [`DmaBuffer`]s.
    pub fn blocking_memcpy_buf<T: Word, const N: usize>(
        &mut self,
        src: &DmaBuffer<T, N>,
        dst: &mut DmaBuffer<T, N>,
    ) -> Result<(), Error> {
        let mut offset = 0usize;
        let elem = core::mem::size_of::<T>() as u32;
        while offset < N {
            let chunk = (N - offset).min(MAX_TRANSFER_WORDS);
            let cfg = TransferConfig {
                src_addr: src.dma_ptr() + (offset as u32) * elem,
                dst_addr: dst.dma_ptr() + (offset as u32) * elem,
                count: chunk as u16,
                width: T::WIDTH,
                src_inc: true,
                dst_inc: true,
                direction: Direction::MEM_TO_MEM,
                src_req: None,
                dst_req: None,
            };
            self.run_chunk_blocking(&cfg, Some(MEMCPY_TIMEOUT_SPINS))?;
            offset += chunk;
        }
        Ok(())
    }

    /// Blocking memory-to-peripheral DMA transfer via uncached channel staging.
    ///
    /// Waits for peripheral-paced completion without an arbitrary spin timeout.
    ///
    /// # Safety
    /// `periph_addr` must be a valid peripheral TX FIFO register matching `req` and `T::WIDTH`,
    /// with the peripheral's DMA TX enable bit set.
    pub(crate) unsafe fn blocking_write_to_periph<T: Word>(
        &mut self,
        req: Request,
        periph_addr: *mut u32,
        src: &[T],
    ) -> Result<(), Error> {
        let ch = usize::from(self.ch);
        let max_words = (STAGE_BYTES / core::mem::size_of::<T>()).max(1);
        let mut offset = 0usize;
        while offset < src.len() {
            let chunk = (src.len() - offset).min(max_words);
            let src_addr = write_stage(ch, 0, &src[offset..offset + chunk]);
            let cfg = TransferConfig {
                src_addr,
                dst_addr: periph_addr as u32,
                count: chunk as u16,
                width: T::WIDTH,
                src_inc: true,
                dst_inc: false,
                direction: Direction::MEM_TO_PERIPH,
                src_req: None,
                dst_req: Some(req),
            };
            self.run_chunk_blocking(&cfg, None)?;
            offset += chunk;
        }
        Ok(())
    }

    /// Blocking peripheral-to-memory DMA transfer via uncached channel staging.
    ///
    /// Waits for peripheral-paced completion without an arbitrary spin timeout.
    ///
    /// # Safety
    /// `periph_addr` must be a valid peripheral RX FIFO register matching `req` and `T::WIDTH`,
    /// with the peripheral's DMA RX enable bit set.
    pub(crate) unsafe fn blocking_read_from_periph<T: Word>(
        &mut self,
        req: Request,
        periph_addr: *const u32,
        dst: &mut [T],
    ) -> Result<(), Error> {
        let ch = usize::from(self.ch);
        let max_words = (STAGE_BYTES / core::mem::size_of::<T>()).max(1);
        let dst_addr = stage_ptr::<T>(ch, 0) as u32;
        let mut offset = 0usize;
        while offset < dst.len() {
            let chunk = (dst.len() - offset).min(max_words);
            let cfg = TransferConfig {
                src_addr: periph_addr as u32,
                dst_addr,
                count: chunk as u16,
                width: T::WIDTH,
                src_inc: false,
                dst_inc: true,
                direction: Direction::PERIPH_TO_MEM,
                src_req: Some(req),
                dst_req: None,
            };
            self.run_chunk_blocking(&cfg, None)?;
            read_stage(ch, 0, &mut dst[offset..offset + chunk]);
            offset += chunk;
        }
        Ok(())
    }
}
