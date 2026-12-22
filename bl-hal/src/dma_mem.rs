//! Memory shared with bus masters: the uncached RAM alias, ordering fences, and buffers that
//! are only ever touched through that alias.
//!
//! The E907 D-cache is not coherent with DMA. RAM at `0x6xxx_xxxx` also appears uncached at
//! `0x2xxx_xxxx`, so drivers keep their DMA buffers in a [`DmaBuf`] and never flush the cache.

use core::cell::UnsafeCell;
use core::sync::atomic::{Ordering, compiler_fence};

/// Map a BL616/BL618 cached OCRAM/WRAM address (`0x6xxx_xxxx`) to its uncached alias
/// (`0x2xxx_xxxx`).
#[inline]
pub fn uncached_addr<T>(ptr: *mut T) -> *mut T {
    ptr.map_addr(|addr| match addr & 0xF000_0000 {
        0x6000_0000 => addr & !0x4000_0000,
        _ => addr,
    })
}

/// Order normal memory writes before the MMIO write that starts DMA (`fence w,o`).
#[inline]
pub(crate) fn fence_before_dma() {
    compiler_fence(Ordering::SeqCst);
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("fence w, o", options(nostack, preserves_flags));
    }
}

/// Order DMA completion or MMIO status reads before reading the memory DMA wrote (`fence i,r`).
#[inline]
pub(crate) fn fence_after_dma() {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("fence i, r", options(nostack, preserves_flags));
    }
    compiler_fence(Ordering::SeqCst);
}

/// Copy `src` to uncached memory with word stores and a byte tail.
///
/// # Safety
/// `dst` must be word-aligned, writable for `src.len()` bytes, and owned by the CPU.
#[inline]
pub(crate) unsafe fn copy_to_uncached(dst: *mut u8, src: &[u8]) {
    let (words, tail) = src.as_chunks::<4>();
    let to = dst.cast::<u32>();
    let from = src.as_ptr().cast::<u32>();
    // SAFETY: the caller vouches for `dst`; `from` is only used when it is aligned.
    unsafe {
        if from.is_aligned() {
            // The E907 otherwise assembles each word from four loads and six shifts and ORs.
            for i in 0..words.len() {
                to.add(i).write_volatile(from.add(i).read());
            }
        } else {
            for (i, word) in words.iter().enumerate() {
                to.add(i).write_volatile(u32::from_ne_bytes(*word));
            }
        }
        let rest = dst.add(size_of_val(words));
        for (i, &byte) in tail.iter().enumerate() {
            rest.add(i).write_volatile(byte);
        }
    }
}

/// Copy `dst.len()` bytes out of uncached memory with word loads and a byte tail.
///
/// # Safety
/// `src` must be word-aligned and readable for `dst.len()` bytes.
#[inline]
pub(crate) unsafe fn copy_from_uncached(src: *const u8, dst: &mut [u8]) {
    let (words, tail) = dst.as_chunks_mut::<4>();
    // SAFETY: the caller vouches for `src`.
    unsafe {
        let rest = src.add(size_of_val(words));
        for (i, word) in words.iter_mut().enumerate() {
            *word = src.cast::<u32>().add(i).read_volatile().to_ne_bytes();
        }
        for (i, byte) in tail.iter_mut().enumerate() {
            *byte = rest.add(i).read_volatile();
        }
    }
}

/// A statically allocated DMA buffer, aligned to an E907 cache line and accessed only through
/// the uncached alias.
///
/// Accesses are volatile and never form a reference, so a bus master may own the memory at any
/// time. The driver decides when the contents are meaningful.
#[repr(C, align(32))]
pub(crate) struct DmaBuf<const N: usize>(UnsafeCell<[u8; N]>);

// SAFETY: no method forms a reference to the contents.
unsafe impl<const N: usize> Sync for DmaBuf<N> {}

impl<const N: usize> DmaBuf<N> {
    pub(crate) const fn new() -> Self {
        Self(UnsafeCell::new([0; N]))
    }

    /// Uncached pointer to the first byte.
    #[inline]
    pub(crate) fn as_ptr(&self) -> *mut u8 {
        uncached_addr(self.0.get().cast())
    }

    /// Uncached address to program into a bus master.
    #[inline]
    pub(crate) fn addr(&self) -> u32 {
        self.as_ptr() as u32
    }

    /// Store `src` at the word-aligned `offset`.
    pub(crate) fn write(&self, offset: usize, src: &[u8]) {
        // SAFETY: `slot` checks the bounds and the alignment.
        unsafe { copy_to_uncached(self.slot(offset, src.len()), src) }
    }

    /// Store a fixed number of words at the word-aligned `offset`. Inlined for loops that hand
    /// the engine a few words at a time, where a general copy would cost more than the engine.
    #[inline(always)]
    pub(crate) fn write_words<const W: usize>(&self, offset: usize, words: &[u32; W]) {
        let dst = self.slot(offset, size_of::<[u32; W]>()).cast::<u32>();
        for (i, word) in words.iter().enumerate() {
            // SAFETY: `slot` checked the bounds and the alignment.
            unsafe { dst.add(i).write_volatile(*word) };
        }
    }

    /// Load `dst.len()` bytes from the word-aligned `offset`.
    pub(crate) fn read(&self, offset: usize, dst: &mut [u8]) {
        // SAFETY: `slot` checks the bounds and the alignment.
        unsafe { copy_from_uncached(self.slot(offset, dst.len()), dst) }
    }

    /// Overwrite the whole buffer with zeros, for example to drop key material.
    pub(crate) fn scrub(&self) {
        self.write(0, &[0; N]);
    }

    #[inline(always)]
    fn slot(&self, offset: usize, len: usize) -> *mut u8 {
        assert!(offset.is_multiple_of(4) && offset <= N && len <= N - offset);
        // SAFETY: the offset is in bounds.
        unsafe { self.as_ptr().add(offset) }
    }
}
