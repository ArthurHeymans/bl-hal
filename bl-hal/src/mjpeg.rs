//! Hardware MJPEG encoder (`MJPEG`) driver (blocking and interrupt-driven async) for BL616/BL618.
//!
//! Encodes YUV422, YUV420 (NV12/NV21), or grayscale frames in RAM into baseline JPEG bitstreams
//! using the on-chip MJPEG engine at `0x2005_9000` (CLIC IRQ 39).
//!
//! All input/output buffers are wrapped in [`MjpegBuffer`] and accessed strictly through the
//! BL616/BL618 uncached RAM alias (`0x2xxx_xxxx`) with RISC-V I/O fences for E907 D-cache coherency.

use core::cell::UnsafeCell;
use core::future::poll_fn;
use core::marker::PhantomData;
use core::sync::atomic::{AtomicU8, Ordering, compiler_fence};
use core::task::Poll;

use embassy_sync::waitqueue::AtomicWaker;

use crate::Peri;
use crate::dma::uncached_addr;
use crate::interrupt::typelevel::{Binding, Handler, Interrupt as _, MJPEG as MJPEG_IRQ};
use crate::mode::{Async, Blocking, Mode};
use crate::pac;
use crate::pac::mjpeg::vals::YuvMode;
use crate::peripherals::MJPEG;

const TIMEOUT_SPINS: u32 = 4_000_000;
const HEADER_SRAM_BYTES: usize = 800;

static WAKER: AtomicWaker = AtomicWaker::new();
static IRQ_FLAGS: AtomicU8 = AtomicU8::new(0);
const IRQ_FLAG_NORMAL: u8 = 1 << 0;
const IRQ_FLAG_MEM_OVF: u8 = 1 << 1;

#[inline]
fn fence_before_dma() {
    compiler_fence(Ordering::SeqCst);
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("fence w, o", options(nostack, preserves_flags));
    }
}

#[inline]
fn fence_after_dma() {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("fence i, r", options(nostack, preserves_flags));
    }
    compiler_fence(Ordering::SeqCst);
}

/// 32-byte-aligned RAM buffer accessed exclusively through the BL616/BL618 uncached alias
/// (`0x2xxx_xxxx`) so CPU pixel writes and JPEG bitstream reads are always D-cache coherent
/// with the MJPEG AXI bus master.
#[repr(C, align(32))]
pub struct MjpegBuffer<const N: usize>(UnsafeCell<[u8; N]>);

// Safety: `&mut self` is required for mutation; uncached alias access is single-core coherent.
unsafe impl<const N: usize> Sync for MjpegBuffer<N> {}

impl<const N: usize> MjpegBuffer<N> {
    /// Create a zero-initialized uncached MJPEG buffer.
    pub const fn new() -> Self {
        Self(UnsafeCell::new([0u8; N]))
    }

    /// Capacity of this buffer in bytes.
    #[inline]
    pub const fn len(&self) -> usize {
        N
    }

    /// Returns `true` if the buffer has zero capacity.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        N == 0
    }

    /// Uncached physical/AXI address passed to the MJPEG hardware registers (32-byte aligned).
    #[inline]
    pub fn dma_addr(&self) -> u32 {
        uncached_addr(self.0.get().cast::<u8>()) as u32
    }

    /// Fill the entire buffer via uncached writes.
    pub fn fill(&mut self, value: u8) {
        let base = uncached_addr(self.0.get().cast::<u8>());
        for i in 0..N {
            unsafe { base.add(i).write_volatile(value) };
        }
    }

    /// Write `src` starting at `offset` via uncached writes.
    ///
    /// # Panics
    /// Panics if `offset + src.len() > N`.
    pub fn write_at(&mut self, offset: usize, src: &[u8]) {
        assert!(offset.checked_add(src.len()).is_some_and(|end| end <= N));
        let base = uncached_addr(self.0.get().cast::<u8>());
        for (i, &b) in src.iter().enumerate() {
            unsafe { base.add(offset + i).write_volatile(b) };
        }
    }

    /// Read a single byte at `index` via uncached read.
    ///
    /// # Panics
    /// Panics if `index >= N`.
    #[inline]
    pub fn read_byte(&self, index: usize) -> u8 {
        assert!(index < N);
        let base = uncached_addr(self.0.get().cast::<u8>());
        unsafe { base.add(index).read_volatile() }
    }

    /// Copy `dst.len()` bytes starting at `offset` out of the buffer via uncached reads.
    ///
    /// # Panics
    /// Panics if `offset + dst.len() > N`.
    pub fn read_at(&self, offset: usize, dst: &mut [u8]) {
        assert!(offset.checked_add(dst.len()).is_some_and(|end| end <= N));
        let base = uncached_addr(self.0.get().cast::<u8>());
        for (i, slot) in dst.iter_mut().enumerate() {
            *slot = unsafe { base.add(offset + i).read_volatile() };
        }
    }
}

impl<const N: usize> Default for MjpegBuffer<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// Supported MJPEG input pixel formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PixelFormat {
    /// Packed YUV 4:2:2 (`Y0 U0 Y1 V0`, 2 bytes/pixel).
    #[default]
    Yuv422Yuyv,
    /// Packed YUV 4:2:2 (`Y0 V0 Y1 U0`, 2 bytes/pixel).
    Yuv422Yvyu,
    /// Packed YUV 4:2:2 (`U0 Y0 V0 Y1`, 2 bytes/pixel).
    Yuv422Uyvy,
    /// Packed YUV 4:2:2 (`V0 Y0 U0 Y1`, 2 bytes/pixel).
    Yuv422Vyuy,
    /// Semi-planar YUV 4:2:2 (`Y` plane + interleaved `UV` plane).
    Yuv422SpNv16,
    /// Semi-planar YUV 4:2:2 (`Y` plane + interleaved `VU` plane).
    Yuv422SpNv61,
    /// Semi-planar YUV 4:2:0 (`Y` plane + half-height interleaved `UV` plane).
    Yuv420SpNv12,
    /// Semi-planar YUV 4:2:0 (`Y` plane + half-height interleaved `VU` plane).
    Yuv420SpNv21,
    /// 8-bit grayscale (`Y` plane only, 1 byte/pixel).
    Gray,
}

impl PixelFormat {
    /// Required byte size of the primary (`Y` or packed `YUV`) input plane for `size`.
    pub const fn y_plane_bytes(self, size: FrameSize) -> usize {
        let pixels = (size.width as usize) * (size.height as usize);
        match self {
            Self::Yuv422Yuyv | Self::Yuv422Yvyu | Self::Yuv422Uyvy | Self::Yuv422Vyuy => pixels * 2,
            Self::Yuv422SpNv16
            | Self::Yuv422SpNv61
            | Self::Yuv420SpNv12
            | Self::Yuv420SpNv21
            | Self::Gray => pixels,
        }
    }

    /// Required byte size of the secondary (`UV`) plane (`0` for packed YUV422 and Gray).
    pub const fn uv_plane_bytes(self, size: FrameSize) -> usize {
        let pixels = (size.width as usize) * (size.height as usize);
        match self {
            Self::Yuv422SpNv16 | Self::Yuv422SpNv61 => pixels,
            Self::Yuv420SpNv12 | Self::Yuv420SpNv21 => pixels / 2,
            Self::Yuv422Yuyv
            | Self::Yuv422Yvyu
            | Self::Yuv422Uyvy
            | Self::Yuv422Vyuy
            | Self::Gray => 0,
        }
    }

    const fn is_semi_planar(self) -> bool {
        matches!(
            self,
            Self::Yuv422SpNv16 | Self::Yuv422SpNv61 | Self::Yuv420SpNv12 | Self::Yuv420SpNv21
        )
    }

    const fn jpeg_subsampling(self) -> JpegSubsampling {
        match self {
            Self::Gray => JpegSubsampling::Yuv400,
            Self::Yuv420SpNv12 | Self::Yuv420SpNv21 => JpegSubsampling::Yuv420,
            Self::Yuv422Yuyv
            | Self::Yuv422Yvyu
            | Self::Yuv422Uyvy
            | Self::Yuv422Vyuy
            | Self::Yuv422SpNv16
            | Self::Yuv422SpNv61 => JpegSubsampling::Yuv422,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JpegSubsampling {
    Yuv400,
    Yuv420,
    Yuv422,
}

/// Validated frame dimensions (non-zero multiples of 8, up to 4096×4096).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameSize {
    width: u16,
    height: u16,
}

impl FrameSize {
    /// Construct a validated frame size. Returns `None` if either dimension is 0, > 4096,
    /// or not a multiple of 8.
    pub const fn new(width: u16, height: u16) -> Option<Self> {
        if width == 0
            || height == 0
            || width > 4096
            || height > 4096
            || !width.is_multiple_of(8)
            || !height.is_multiple_of(8)
        {
            None
        } else {
            Some(Self { width, height })
        }
    }

    #[inline]
    pub const fn width(self) -> u16 {
        self.width
    }

    #[inline]
    pub const fn height(self) -> u16 {
        self.height
    }
}

/// Validated JPEG quality factor (`1..=100`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quality(u8);

impl Quality {
    /// Construct a validated JPEG quality factor (`1..=100`).
    pub const fn new(q: u8) -> Option<Self> {
        if q >= 1 && q <= 100 {
            Some(Self(q))
        } else {
            None
        }
    }

    #[inline]
    pub const fn get(self) -> u8 {
        self.0
    }
}

impl Default for Quality {
    fn default() -> Self {
        Self(50)
    }
}

/// MJPEG encoder configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    pub format: PixelFormat,
    pub size: FrameSize,
    pub quality: Quality,
}

/// MJPEG encoder errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Input Y/packed buffer is smaller than required for the configured format and frame size.
    InputTooSmall,
    /// Semi-planar format requires a UV buffer of sufficient size (or non-semi-planar received one).
    InvalidUvBuffer,
    /// Output JPEG buffer must be at least 128 bytes.
    OutputTooSmall,
    /// Hardware reported output buffer overflow (`sts_mem_int`) during encoding.
    OutputOverflow,
    /// Encoding did not complete within the bounded poll timeout.
    Timeout,
}

/// Interrupt handler for [`Mjpeg`] in [`Async`] mode, bound to `MJPEG` (IRQ 39).
pub struct InterruptHandler;

impl Handler<MJPEG_IRQ> for InterruptHandler {
    unsafe fn on_interrupt() {
        let st = pac::MJPEG.control_3().read();
        let mut flags = 0u8;
        if st.sts_normal_int() {
            flags |= IRQ_FLAG_NORMAL;
        }
        if st.sts_mem_int() {
            flags |= IRQ_FLAG_MEM_OVF;
        }
        IRQ_FLAGS.fetch_or(flags, Ordering::Release);
        pac::MJPEG.control_3().modify(|w| {
            w.set_int_normal_en(false);
            w.set_int_mem_en(false);
        });
        pac::MJPEG.frame_fifo_pop().write(|w| {
            w.set_int_normal_clr(true);
            w.set_int_mem_clr(true);
        });
        WAKER.wake();
    }
}

struct CancelGuard {
    active: bool,
}

impl CancelGuard {
    fn new() -> Self {
        Self { active: true }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if self.active {
            pac::MJPEG.control_3().modify(|w| {
                w.set_int_normal_en(false);
                w.set_int_mem_en(false);
            });
            pac::MJPEG.control_1().modify(|w| w.set_mjpeg_enable(false));
        }
    }
}

/// Standard JPEG Annex K 8×8 luminance quantization table (raster order, Q=50).
const Q_TABLE_50_Y: [u16; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113,
    92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];

/// Standard JPEG Annex K 8×8 chrominance quantization table (raster order, Q=50).
const Q_TABLE_50_UV: [u16; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];

/// JPEG zig-zag scan order mapping zig-zag index `0..64` -> raster index `0..64`.
const ZIGZAG_TO_RASTER: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// Standard JPEG Annex K Huffman tables (luminance DC + AC).
const DHT_LUMA: [u8; 216] = [
    // DC luminance (table 0x00)
    0xFF, 0xC4, 0x00, 0x1F, 0x00, 0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A,
    0x0B, // AC luminance (table 0x10)
    0xFF, 0xC4, 0x00, 0xB5, 0x10, 0x00, 0x02, 0x01, 0x03, 0x03, 0x02, 0x04, 0x03, 0x05, 0x05, 0x04,
    0x04, 0x00, 0x00, 0x01, 0x7D, 0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41,
    0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, 0x23, 0x42, 0xB1,
    0xC1, 0x15, 0x52, 0xD1, 0xF0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17, 0x18, 0x19,
    0x1A, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44,
    0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64,
    0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84,
    0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2,
    0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9,
    0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7,
    0xD8, 0xD9, 0xDA, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3,
    0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA,
];

/// Standard JPEG Annex K Huffman tables (chrominance DC + AC).
const DHT_CHROMA: [u8; 216] = [
    // DC chrominance (table 0x01)
    0xFF, 0xC4, 0x00, 0x1F, 0x01, 0x00, 0x03, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A,
    0x0B, // AC chrominance (table 0x11)
    0xFF, 0xC4, 0x00, 0xB5, 0x11, 0x00, 0x02, 0x01, 0x02, 0x04, 0x04, 0x03, 0x04, 0x07, 0x05, 0x04,
    0x04, 0x00, 0x01, 0x02, 0x77, 0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12,
    0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1,
    0x09, 0x23, 0x33, 0x52, 0xF0, 0x15, 0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1,
    0x17, 0x18, 0x19, 0x1A, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43,
    0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63,
    0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82,
    0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99,
    0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7,
    0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5,
    0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF2, 0xF3,
    0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA,
];

fn scale_quant_table(quality: Quality, base: &[u16; 64]) -> [u16; 64] {
    let q = u32::from(quality.get());
    let scale = if q < 50 {
        5_000_000 / q
    } else {
        200_000 - q * 2_000
    };
    core::array::from_fn(|i| {
        let v = (u32::from(base[i]) * scale + 50_000) / 100_000;
        v.clamp(1, 255) as u16
    })
}

#[inline]
const fn quant_reciprocal(q: u16) -> u16 {
    let q = q as u32;
    let mut r = 2048 / q;
    if (20480 / q) % 10 > 4 {
        r += 1;
    }
    r as u16
}

fn build_jpeg_header(
    subsampling: JpegSubsampling,
    size: FrameSize,
    q_y: &[u16; 64],
    q_uv: &[u16; 64],
    out: &mut [u8; HEADER_SRAM_BYTES],
) -> usize {
    let mut idx = 0usize;
    let mut push = |bytes: &[u8]| {
        out[idx..idx + bytes.len()].copy_from_slice(bytes);
        idx += bytes.len();
    };

    // SOI
    push(&[0xFF, 0xD8]);

    // DQT: Y (table 0, zig-zag order)
    push(&[0xFF, 0xDB, 0x00, 0x43, 0x00]);
    for &raster_i in &ZIGZAG_TO_RASTER {
        push(&[q_y[usize::from(raster_i)] as u8]);
    }

    // DQT: UV (table 1, zig-zag order) for color formats
    if subsampling != JpegSubsampling::Yuv400 {
        push(&[0xFF, 0xDB, 0x00, 0x43, 0x01]);
        for &raster_i in &ZIGZAG_TO_RASTER {
            push(&[q_uv[usize::from(raster_i)] as u8]);
        }
    }

    // SOF0 (Baseline DCT)
    let h = size.height().to_be_bytes();
    let w = size.width().to_be_bytes();
    match subsampling {
        JpegSubsampling::Yuv400 => {
            push(&[0xFF, 0xC0, 0x00, 0x0B, 0x08, h[0], h[1], w[0], w[1]]);
            push(&[0x01, 0x01, 0x11, 0x00]);
        }
        JpegSubsampling::Yuv420 => {
            push(&[0xFF, 0xC0, 0x00, 0x11, 0x08, h[0], h[1], w[0], w[1]]);
            push(&[
                0x03, 0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01,
            ]);
        }
        JpegSubsampling::Yuv422 => {
            push(&[0xFF, 0xC0, 0x00, 0x11, 0x08, h[0], h[1], w[0], w[1]]);
            push(&[
                0x03, 0x01, 0x21, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01,
            ]);
        }
    }

    // DHT
    push(&DHT_LUMA);
    if subsampling != JpegSubsampling::Yuv400 {
        push(&DHT_CHROMA);
    }

    // SOS (Start of Scan)
    match subsampling {
        JpegSubsampling::Yuv400 => {
            push(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00]);
        }
        JpegSubsampling::Yuv420 | JpegSubsampling::Yuv422 => {
            push(&[
                0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x01, 0x00, 0x02, 0x11, 0x03, 0x11, 0x00, 0x3F, 0x00,
            ]);
        }
    }

    idx
}

/// Hardware MJPEG encoder driver, parameterized by [`Blocking`] or [`Async`] mode.
pub struct Mjpeg<'d, M: Mode = Blocking> {
    _peri: Peri<'d, MJPEG>,
    config: Config,
    _mode: PhantomData<M>,
}

impl<'d> Mjpeg<'d, Blocking> {
    /// Create a blocking MJPEG encoder (no interrupt binding required).
    pub fn new_blocking(peri: Peri<'d, MJPEG>, config: Config) -> Self {
        Self::new_inner(peri, config)
    }
}

impl<'d> Mjpeg<'d, Async> {
    /// Create an interrupt-driven async MJPEG encoder bound to `MJPEG` (IRQ 39).
    pub fn new(
        peri: Peri<'d, MJPEG>,
        _irq: impl Binding<MJPEG_IRQ, InterruptHandler>,
        config: Config,
    ) -> Self {
        let mjpeg = Self::new_inner(peri, config);
        crate::rt::enable_irq(MJPEG_IRQ::IRQ);
        mjpeg
    }

    /// Asynchronously encode one packed/grayscale frame from `input` into `output`.
    ///
    /// Returns the encoded JPEG length in bytes (including SOI header and EOI `0xFF 0xD9` tail).
    pub async fn encode_packed<const IN: usize, const OUT: usize>(
        &mut self,
        input: &MjpegBuffer<IN>,
        output: &mut MjpegBuffer<OUT>,
    ) -> Result<usize, Error> {
        if self.config.format.is_semi_planar() {
            return Err(Error::InvalidUvBuffer);
        }
        self.encode_async_raw(input.dma_addr(), IN, 0, 0, output.dma_addr(), OUT)
            .await
    }

    /// Asynchronously encode one semi-planar (`NV12`/`NV21`/`NV16`/`NV61`) frame from `y_in`
    /// and `uv_in` into `output`.
    pub async fn encode_semi_planar<const Y: usize, const UV: usize, const OUT: usize>(
        &mut self,
        y_in: &MjpegBuffer<Y>,
        uv_in: &MjpegBuffer<UV>,
        output: &mut MjpegBuffer<OUT>,
    ) -> Result<usize, Error> {
        if !self.config.format.is_semi_planar() {
            return Err(Error::InvalidUvBuffer);
        }
        self.encode_async_raw(
            y_in.dma_addr(),
            Y,
            uv_in.dma_addr(),
            UV,
            output.dma_addr(),
            OUT,
        )
        .await
    }

    async fn encode_async_raw(
        &mut self,
        y_addr: u32,
        y_len: usize,
        uv_addr: u32,
        uv_len: usize,
        out_addr: u32,
        out_len: usize,
    ) -> Result<usize, Error> {
        IRQ_FLAGS.store(0, Ordering::Release);
        let mut guard = CancelGuard::new();
        // Prepare buffers and clear stale FIFO/interrupt flags before enabling IRQs.
        self.prepare_buffers(y_addr, y_len, uv_addr, uv_len, out_addr, out_len)?;
        pac::MJPEG.control_3().modify(|w| {
            w.set_int_normal_en(true);
            w.set_int_mem_en(true);
        });
        Self::trigger_sw_frame();

        let overflow = poll_fn(|cx| {
            let flags = IRQ_FLAGS.load(Ordering::Acquire);
            let st = pac::MJPEG.control_3().read();
            if (flags & IRQ_FLAG_MEM_OVF) != 0 || st.sts_mem_int() {
                pac::MJPEG.control_3().modify(|w| {
                    w.set_int_normal_en(false);
                    w.set_int_mem_en(false);
                });
                return Poll::Ready(true);
            }
            if (flags & IRQ_FLAG_NORMAL) != 0 || st.sts_normal_int() || st.frame_valid_cnt() > 0 {
                pac::MJPEG.control_3().modify(|w| {
                    w.set_int_normal_en(false);
                    w.set_int_mem_en(false);
                });
                return Poll::Ready(false);
            }
            WAKER.register(cx.waker());
            let flags = IRQ_FLAGS.load(Ordering::Acquire);
            let st = pac::MJPEG.control_3().read();
            if (flags & IRQ_FLAG_MEM_OVF) != 0 || st.sts_mem_int() {
                Poll::Ready(true)
            } else if (flags & IRQ_FLAG_NORMAL) != 0
                || st.sts_normal_int()
                || st.frame_valid_cnt() > 0
            {
                Poll::Ready(false)
            } else {
                Poll::Pending
            }
        })
        .await;

        guard.disarm();
        self.finish_frame(overflow, out_len)
    }
}

impl<'d, M: Mode> Mjpeg<'d, M> {
    fn new_inner(peri: Peri<'d, MJPEG>, config: Config) -> Self {
        critical_section::with(|_| {
            pac::GLB.cgen_cfg2().modify(|w| w.set_emi_misc(true));
        });
        let this = Self {
            _peri: peri,
            config,
            _mode: PhantomData,
        };
        this.apply_config(config);
        this
    }

    /// Reconfigure pixel format, frame size, and JPEG quality.
    pub fn reconfigure(&mut self, config: Config) {
        self.config = config;
        self.apply_config(config);
    }

    fn apply_config(&self, config: Config) {
        let regs = pac::MJPEG;

        // Disable encoder before reconfiguring.
        regs.control_1().modify(|w| w.set_mjpeg_enable(false));

        let width = config.size.width();
        let height = config.size.height();
        let rows_div_8 = height / 8;

        let (yuv_mode, order_u_even, yuv_order, wblk, hblk, wblk_dmy, hblk_dmy, uv_hblk) =
            match config.format {
                PixelFormat::Yuv422Yuyv => (
                    YuvMode::YUV422_INTERLEAVE,
                    false,
                    Some((0u8, 1u8, 2u8, 3u8)),
                    width.div_ceil(16),
                    height.div_ceil(8),
                    !width.is_multiple_of(16),
                    false,
                    0u16,
                ),
                PixelFormat::Yuv422Yvyu => (
                    YuvMode::YUV422_INTERLEAVE,
                    false,
                    Some((0, 3, 2, 1)),
                    width.div_ceil(16),
                    height.div_ceil(8),
                    !width.is_multiple_of(16),
                    false,
                    0,
                ),
                PixelFormat::Yuv422Uyvy => (
                    YuvMode::YUV422_INTERLEAVE,
                    false,
                    Some((1, 0, 3, 2)),
                    width.div_ceil(16),
                    height.div_ceil(8),
                    !width.is_multiple_of(16),
                    false,
                    0,
                ),
                PixelFormat::Yuv422Vyuy => (
                    YuvMode::YUV422_INTERLEAVE,
                    false,
                    Some((1, 2, 3, 0)),
                    width.div_ceil(16),
                    height.div_ceil(8),
                    !width.is_multiple_of(16),
                    false,
                    0,
                ),
                PixelFormat::Yuv422SpNv16 => (
                    YuvMode::YUV422_SP,
                    true,
                    None,
                    width.div_ceil(16),
                    height.div_ceil(8),
                    !width.is_multiple_of(16),
                    false,
                    rows_div_8,
                ),
                PixelFormat::Yuv422SpNv61 => (
                    YuvMode::YUV422_SP,
                    false,
                    None,
                    width.div_ceil(16),
                    height.div_ceil(8),
                    !width.is_multiple_of(16),
                    false,
                    rows_div_8,
                ),
                PixelFormat::Yuv420SpNv12 => (
                    YuvMode::YUV420,
                    true,
                    None,
                    width.div_ceil(16),
                    height.div_ceil(16),
                    !width.is_multiple_of(16),
                    !height.is_multiple_of(16),
                    rows_div_8.div_ceil(2),
                ),
                PixelFormat::Yuv420SpNv21 => (
                    YuvMode::YUV420,
                    false,
                    None,
                    width.div_ceil(16),
                    height.div_ceil(16),
                    !width.is_multiple_of(16),
                    !height.is_multiple_of(16),
                    rows_div_8.div_ceil(2),
                ),
                PixelFormat::Gray => (
                    YuvMode::GRAY,
                    false,
                    None,
                    width / 8,
                    height / 8,
                    false,
                    false,
                    0,
                ),
            };

        regs.frame_size().write(|w| {
            w.set_frame_wblk(wblk);
            w.set_frame_hblk(hblk);
        });

        regs.control_1().write(|w| {
            w.set_w_xlen(3); // 16-beat incrementing AXI burst
            w.set_read_fwrap(true);
            w.set_mjpeg_bit_order(true);
            w.set_yuv_mode(yuv_mode);
            w.set_order_u_even(order_u_even);
            w.set_last_hf_wblk_dmy(wblk_dmy);
            w.set_last_hf_hblk_dmy(hblk_dmy);
        });

        regs.control_2().modify(|w| {
            w.set_mjpeg_wait_cycle(0x100);
            w.set_mjpeg_sw_mode(false);
        });

        regs.swap_mode().modify(|w| w.set_w_swap_mode(false));

        regs.yuv_mem().write(|w| {
            w.set_yy_mem_hblk(rows_div_8);
            w.set_uv_mem_hblk(uv_hblk);
        });

        regs.control_3().modify(|w| {
            w.set_int_normal_en(false);
            w.set_int_cam_en(false);
            w.set_int_mem_en(false);
            w.set_int_frame_en(false);
            w.set_int_idle_en(false);
            w.set_int_swap_en(false);
            w.set_frame_cnt_trgr_int(1);
        });

        // Clear all pending interrupts.
        regs.frame_fifo_pop().write(|w| {
            w.set_int_normal_clr(true);
            w.set_int_cam_clr(true);
            w.set_int_mem_clr(true);
            w.set_int_frame_clr(true);
            w.set_int_idle_clr(true);
            w.set_int_swap_clr(true);
        });

        // Compute and load reciprocal quantization tables into Q-SRAM.
        let q_y = scale_quant_table(config.quality, &Q_TABLE_50_Y);
        let q_uv = scale_quant_table(config.quality, &Q_TABLE_50_UV);
        for i in 0..8usize {
            for j in 0..4usize {
                let y1 = quant_reciprocal(q_y[16 * j + i]);
                let y2 = quant_reciprocal(q_y[16 * j + i + 8]);
                regs.q_param_y(i * 4 + j)
                    .write_value(u32::from(y1) | (u32::from(y2) << 16));

                let uv1 = quant_reciprocal(q_uv[16 * j + i]);
                let uv2 = quant_reciprocal(q_uv[16 * j + i + 8]);
                regs.q_param_uv(i * 4 + j)
                    .write_value(u32::from(uv1) | (u32::from(uv2) << 16));
            }
        }
        regs.q_enc().modify(|w| w.set_q_sram_sw(true));

        // Build JPEG header template and load into header SRAM (0x800).
        let mut header = [0u8; HEADER_SRAM_BYTES];
        let header_len = build_jpeg_header(
            config.format.jpeg_subsampling(),
            config.size,
            &q_y,
            &q_uv,
            &mut header,
        );
        let word_count = header_len.div_ceil(4);
        for w_idx in 0..word_count {
            let base = w_idx * 4;
            let word = u32::from_le_bytes([
                header[base],
                header[base + 1],
                header[base + 2],
                header[base + 3],
            ]);
            regs.header_sram(w_idx).write_value(word);
        }

        regs.header_byte().modify(|w| {
            w.set_head_byte(header_len as u16);
            w.set_tail_exp(true);
            if let Some((y0, u0, y1, v0)) = yuv_order {
                w.set_y0_order(y0);
                w.set_u0_order(u0);
                w.set_y1_order(y1);
                w.set_v0_order(v0);
            }
        });
    }

    fn prepare_buffers(
        &self,
        y_addr: u32,
        y_len: usize,
        uv_addr: u32,
        uv_len: usize,
        out_addr: u32,
        out_len: usize,
    ) -> Result<(), Error> {
        let need_y = self.config.format.y_plane_bytes(self.config.size);
        let need_uv = self.config.format.uv_plane_bytes(self.config.size);
        if y_len < need_y {
            return Err(Error::InputTooSmall);
        }
        if uv_len < need_uv {
            return Err(Error::InvalidUvBuffer);
        }
        if out_len < 128 {
            return Err(Error::OutputTooSmall);
        }

        let regs = pac::MJPEG;

        // Drain any stale completed frame entries from the 4-deep frame FIFO.
        for _ in 0..4 {
            if regs.control_3().read().frame_valid_cnt() == 0 {
                break;
            }
            regs.frame_fifo_pop().write(|w| w.set_rfifo_pop(true));
        }
        regs.frame_fifo_pop().write(|w| {
            w.set_int_normal_clr(true);
            w.set_int_cam_clr(true);
            w.set_int_mem_clr(true);
            w.set_int_frame_clr(true);
            w.set_int_idle_clr(true);
            w.set_int_swap_clr(true);
        });

        regs.yy_frame_addr().write_value(y_addr);
        regs.uv_frame_addr().write_value(uv_addr);
        regs.jpeg_frame_addr().write_value(out_addr);
        regs.jpeg_store_memory().write_value((out_len / 128) as u32);

        fence_before_dma();
        Ok(())
    }

    fn trigger_sw_frame() {
        let regs = pac::MJPEG;
        // Trigger software single-frame encode (matching bflb_mjpeg_stop + bflb_mjpeg_sw_run(dev, 1)).
        regs.control_1().modify(|w| w.set_mjpeg_enable(false));
        regs.control_2().modify(|w| {
            w.set_sw_kick_mode(false);
            w.set_sw_frame(1);
            w.set_mjpeg_sw_mode(true);
            w.set_mjpeg_sw_run(false);
        });
        regs.control_2().modify(|w| w.set_mjpeg_sw_mode(false));
        regs.control_2().modify(|w| w.set_mjpeg_sw_run(true));
        regs.control_2().modify(|w| w.set_mjpeg_sw_run(false));
    }

    fn prepare_and_trigger(
        &self,
        y_addr: u32,
        y_len: usize,
        uv_addr: u32,
        uv_len: usize,
        out_addr: u32,
        out_len: usize,
    ) -> Result<(), Error> {
        self.prepare_buffers(y_addr, y_len, uv_addr, uv_len, out_addr, out_len)?;
        Self::trigger_sw_frame();
        Ok(())
    }

    fn finish_frame(&self, overflow: bool, out_len: usize) -> Result<usize, Error> {
        let regs = pac::MJPEG;
        fence_after_dma();

        if overflow {
            regs.frame_fifo_pop().write(|w| {
                w.set_int_mem_clr(true);
                w.set_int_normal_clr(true);
            });
            return Err(Error::OutputOverflow);
        }

        let bit_cnt = regs.bit_cnt0().read();
        let bytes = bit_cnt.div_ceil(8) as usize;
        regs.frame_fifo_pop().write(|w| {
            w.set_rfifo_pop(true);
            w.set_int_normal_clr(true);
        });

        if bytes == 0 || bytes > out_len {
            return Err(Error::OutputOverflow);
        }
        Ok(bytes)
    }

    /// Blocking encode of one packed/grayscale frame from `input` into `output`.
    ///
    /// Returns the encoded JPEG length in bytes (including SOI header and EOI `0xFF 0xD9` tail).
    pub fn blocking_encode_packed<const IN: usize, const OUT: usize>(
        &mut self,
        input: &MjpegBuffer<IN>,
        output: &mut MjpegBuffer<OUT>,
    ) -> Result<usize, Error> {
        if self.config.format.is_semi_planar() {
            return Err(Error::InvalidUvBuffer);
        }
        self.blocking_encode_raw(input.dma_addr(), IN, 0, 0, output.dma_addr(), OUT)
    }

    /// Blocking encode of one semi-planar (`NV12`/`NV21`/`NV16`/`NV61`) frame from `y_in`
    /// and `uv_in` into `output`.
    pub fn blocking_encode_semi_planar<const Y: usize, const UV: usize, const OUT: usize>(
        &mut self,
        y_in: &MjpegBuffer<Y>,
        uv_in: &MjpegBuffer<UV>,
        output: &mut MjpegBuffer<OUT>,
    ) -> Result<usize, Error> {
        if !self.config.format.is_semi_planar() {
            return Err(Error::InvalidUvBuffer);
        }
        self.blocking_encode_raw(
            y_in.dma_addr(),
            Y,
            uv_in.dma_addr(),
            UV,
            output.dma_addr(),
            OUT,
        )
    }

    fn blocking_encode_raw(
        &mut self,
        y_addr: u32,
        y_len: usize,
        uv_addr: u32,
        uv_len: usize,
        out_addr: u32,
        out_len: usize,
    ) -> Result<usize, Error> {
        self.prepare_and_trigger(y_addr, y_len, uv_addr, uv_len, out_addr, out_len)?;

        let regs = pac::MJPEG;
        let mut spins = 0u32;
        loop {
            let st = regs.control_3().read();
            if st.sts_mem_int() {
                return self.finish_frame(true, out_len);
            }
            if st.sts_normal_int() || st.frame_valid_cnt() > 0 {
                return self.finish_frame(false, out_len);
            }
            spins += 1;
            if spins >= TIMEOUT_SPINS {
                regs.control_1().modify(|w| w.set_mjpeg_enable(false));
                return Err(Error::Timeout);
            }
            core::hint::spin_loop();
        }
    }
}

impl<M: Mode> Drop for Mjpeg<'_, M> {
    fn drop(&mut self) {
        pac::MJPEG.control_3().modify(|w| {
            w.set_int_normal_en(false);
            w.set_int_mem_en(false);
        });
        pac::MJPEG.control_1().modify(|w| w.set_mjpeg_enable(false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quant_scaling_and_reciprocal_match_sdk() {
        let q50 = scale_quant_table(Quality::new(50).unwrap(), &Q_TABLE_50_Y);
        assert_eq!(q50, Q_TABLE_50_Y);

        let q100 = scale_quant_table(Quality::new(100).unwrap(), &Q_TABLE_50_Y);
        assert!(q100.iter().all(|&v| v == 1));

        // 2048 / 16 = 128 exact; 2048 / 11 = 186.18 -> 186; 2048 / 10 = 204.8 -> 205
        assert_eq!(quant_reciprocal(16), 128);
        assert_eq!(quant_reciprocal(11), 186);
        assert_eq!(quant_reciprocal(10), 205);
    }

    #[test]
    fn jpeg_headers_have_valid_markers_and_fit_sram() {
        let size = FrameSize::new(32, 16).unwrap();
        let q_y = scale_quant_table(Quality::default(), &Q_TABLE_50_Y);
        let q_uv = scale_quant_table(Quality::default(), &Q_TABLE_50_UV);

        for sub in [
            JpegSubsampling::Yuv422,
            JpegSubsampling::Yuv420,
            JpegSubsampling::Yuv400,
        ] {
            let mut buf = [0u8; HEADER_SRAM_BYTES];
            let len = build_jpeg_header(sub, size, &q_y, &q_uv, &mut buf);
            assert!(len > 100 && len <= HEADER_SRAM_BYTES);
            // Starts with SOI (0xFF 0xD8) and DQT (0xFF 0xDB)
            assert_eq!(&buf[0..4], &[0xFF, 0xD8, 0xFF, 0xDB]);
            // Ends with SOS spectral tail (0x00, 0x3F, 0x00)
            assert_eq!(&buf[len - 3..len], &[0x00, 0x3F, 0x00]);
        }
    }
}
