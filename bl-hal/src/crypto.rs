//! Hardware cryptography (`SEC_ENG` SHA-256 and AES-128/256) for BL616/BL618.

use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::sync::atomic::{Ordering, compiler_fence};

use crate::Peri;
use crate::pac;
use crate::peripherals::SEC_ENG;
use crate::trng::Trng;

const TIMEOUT_SPINS: u32 = 2_000_000;

#[repr(align(32))]
struct AlignedBuf<const N: usize>(UnsafeCell<[u8; N]>);
unsafe impl<const N: usize> Sync for AlignedBuf<N> {}

// Static uncached-alias DMA buffers for SHA-256 (64B block) and AES (256B = 16 blocks).
static SHA_BLK: AlignedBuf<64> = AlignedBuf(UnsafeCell::new([0; 64]));
static AES_IN: AlignedBuf<256> = AlignedBuf(UnsafeCell::new([0; 256]));
static AES_OUT: AlignedBuf<256> = AlignedBuf(UnsafeCell::new([0; 256]));

#[inline]
fn uncached_addr(ptr: *mut u8) -> *mut u8 {
    let addr = ptr as usize;
    if (addr & 0xF000_0000) == 0x6000_0000 {
        (addr & !0x4000_0000) as *mut u8
    } else {
        ptr
    }
}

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

/// Hardware cryptography error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Hardware accelerator timed out waiting for completion.
    Timeout,
    /// Input/output buffer length is not a multiple of 16 bytes or mismatched.
    InvalidLength,
}

/// Split handles for `SEC_ENG` (independent TRNG, SHA-256, and AES sub-blocks).
pub struct CryptoParts<'d> {
    pub trng: Trng<'d>,
    pub sha: Sha256<'d>,
    pub aes: Aes<'d>,
}

/// Split `SEC_ENG` into its independent TRNG, SHA-256, and AES sub-blocks.
pub fn split<'d>(_peri: Peri<'d, SEC_ENG>) -> CryptoParts<'d> {
    critical_section::with(|_| {
        pac::GLB.cgen_cfg1().modify(|w| w.set_sec_eng(true));
    });
    pac::SEC_ENG.se_sha_0_endian().write_value(1);
    CryptoParts {
        trng: Trng::new_unchecked(),
        sha: Sha256 {
            _marker: PhantomData,
            buf: [0; 64],
            buf_len: 0,
            total_bytes: 0,
            fed: false,
        },
        aes: Aes {
            _marker: PhantomData,
        },
    }
}

/// Hardware SHA-256 accelerator (`SEC_ENG` SHA0).
pub struct Sha256<'d> {
    _marker: PhantomData<&'d mut SEC_ENG>,
    buf: [u8; 64],
    buf_len: usize,
    total_bytes: u64,
    fed: bool,
}

impl Sha256<'_> {
    fn wait_idle() -> Result<(), Error> {
        for _ in 0..4 {
            core::hint::spin_loop();
        }
        let regs = pac::SEC_ENG;
        for _ in 0..TIMEOUT_SPINS {
            if !regs.se_sha_0_ctrl().read().busy() {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(Error::Timeout)
    }

    fn feed_block(&mut self, block: &[u8; 64]) -> Result<(), Error> {
        let regs = pac::SEC_ENG;
        Self::wait_idle()?;

        let dst = uncached_addr(SHA_BLK.0.get().cast::<u8>());
        for (i, &b) in block.iter().enumerate() {
            unsafe { dst.add(i).write_volatile(b) };
        }
        fence_before_dma();

        regs.se_sha_0_msa().write_value(dst as u32);
        regs.se_sha_0_ctrl().modify(|w| {
            w.set_mode(0); // SHA-256
            w.set_mode_ext(0);
            w.set_en(true);
            w.set_hash_sel(self.fed);
            w.set_msg_len(1);
            w.set_trig_1t(false);
        });
        regs.se_sha_0_ctrl().modify(|w| w.set_trig_1t(true));
        if let Err(e) = Self::wait_idle() {
            regs.se_sha_0_ctrl().modify(|w| {
                w.set_trig_1t(false);
                w.set_en(false);
            });
            return Err(e);
        }
        regs.se_sha_0_ctrl().modify(|w| w.set_trig_1t(false));
        self.fed = true;
        Ok(())
    }

    /// Reset the hardware SHA-256 state for a new message.
    pub fn reset(&mut self) {
        let regs = pac::SEC_ENG;
        let _ = Self::wait_idle();
        self.buf_len = 0;
        self.total_bytes = 0;
        self.fed = false;
        regs.se_sha_0_endian().write_value(1); // little-endian output word order
        regs.se_sha_0_ctrl().modify(|w| {
            w.set_mode(0);
            w.set_mode_ext(0);
            w.set_en(true);
            w.set_hash_sel(false);
            w.set_trig_1t(false);
        });
    }

    /// Feed arbitrary bytes into the running SHA-256 hash.
    pub fn update(&mut self, mut data: &[u8]) -> Result<(), Error> {
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);

        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let blk = self.buf;
                self.buf_len = 0;
                self.feed_block(&blk)?;
            }
        }

        while data.len() >= 64 {
            let mut blk = [0u8; 64];
            blk.copy_from_slice(&data[..64]);
            self.feed_block(&blk)?;
            data = &data[64..];
        }

        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
        Ok(())
    }

    /// Finalize padding and return the 32-byte SHA-256 digest.
    pub fn finish(&mut self) -> Result<[u8; 32], Error> {
        let bit_len = self.total_bytes.wrapping_mul(8);
        let mut pad = [0u8; 64];
        pad[..self.buf_len].copy_from_slice(&self.buf[..self.buf_len]);
        pad[self.buf_len] = 0x80;

        if self.buf_len >= 56 {
            self.feed_block(&pad)?;
            pad = [0u8; 64];
        }
        pad[56..64].copy_from_slice(&bit_len.to_be_bytes());
        self.feed_block(&pad)?;

        let regs = pac::SEC_ENG;
        let mut out = [0u8; 32];
        for i in 0..8 {
            let w = regs.se_sha_0_hash_l(i).read();
            out[i * 4..(i + 1) * 4].copy_from_slice(&w.to_le_bytes());
        }
        regs.se_sha_0_ctrl().modify(|w| w.set_en(false));
        self.buf_len = 0;
        self.total_bytes = 0;
        self.fed = false;
        Ok(out)
    }

    /// One-shot hardware SHA-256 digest.
    pub fn digest(&mut self, data: &[u8]) -> Result<[u8; 32], Error> {
        self.reset();
        self.update(data)?;
        self.finish()
    }
}

/// AES key (128-bit or 256-bit).
#[derive(Clone, Copy)]
pub enum AesKey<'a> {
    Aes128(&'a [u8; 16]),
    Aes256(&'a [u8; 32]),
}

/// Hardware AES accelerator (`SEC_ENG` AES0) supporting ECB, CBC, and CTR modes.
pub struct Aes<'d> {
    _marker: PhantomData<&'d mut SEC_ENG>,
}

impl Aes<'_> {
    fn wait_idle() -> Result<(), Error> {
        for _ in 0..4 {
            core::hint::spin_loop();
        }
        let regs = pac::SEC_ENG;
        for _ in 0..TIMEOUT_SPINS {
            if !regs.se_aes_0_ctrl().read().busy() {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(Error::Timeout)
    }

    fn run(
        &mut self,
        block_mode: u8,
        decrypt: bool,
        key: AesKey<'_>,
        iv: Option<&[u8; 16]>,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), Error> {
        if input.len() != output.len() || !input.len().is_multiple_of(16) {
            return Err(Error::InvalidLength);
        }
        if input.is_empty() {
            return Ok(());
        }

        let regs = pac::SEC_ENG;
        Self::wait_idle()?;
        // Standard big-endian byte order for key/IV/data (matches bflb_sec_aes.c CONFIG_BFLB_AES_USE_BE).
        regs.se_aes_0_endian().write_value(0x1f);

        let key_mode = match key {
            AesKey::Aes128(_) => 0u8,
            AesKey::Aes256(_) => 1u8,
        };

        regs.se_aes_0_ctrl().modify(|w| {
            w.set_en(true);
            w.set_trig_1t(false);
            w.set_hw_key_en(false);
            w.set_mode(key_mode);
            w.set_block_mode(block_mode);
            w.set_dec_key_sel(block_mode == 1); // CTR uses encrypt key schedule
        });

        let key_bytes: &[u8] = match key {
            AesKey::Aes128(k) => k,
            AesKey::Aes256(k) => k,
        };
        for (i, chunk) in key_bytes.as_chunks::<4>().0.iter().enumerate() {
            regs.se_aes_0_key(i)
                .write_value(u32::from_le_bytes(*chunk));
        }

        let in_dma = uncached_addr(AES_IN.0.get().cast::<u8>());
        let out_dma = uncached_addr(AES_OUT.0.get().cast::<u8>());

        let mut offset = 0usize;
        let mut first = true;
        let mut result = Ok(());
        while offset < input.len() {
            let chunk_len = (input.len() - offset).min(256);
            let blocks = (chunk_len / 16) as u16;

            for (i, &b) in input[offset..offset + chunk_len].iter().enumerate() {
                unsafe { in_dma.add(i).write_volatile(b) };
            }
            fence_before_dma();

            let load_iv = first && iv.is_some();
            regs.se_aes_0_ctrl().modify(|w| {
                w.set_trig_1t(false);
                w.set_iv_sel(!load_iv);
                w.set_dec_en(decrypt);
                w.set_msg_len(blocks);
                w.set_int_clr_1t(true);
            });

            if load_iv && let Some(iv_bytes) = iv {
                for (i, chunk) in iv_bytes.as_chunks::<4>().0.iter().enumerate() {
                    regs.se_aes_0_iv(i).write_value(u32::from_le_bytes(*chunk));
                }
            }

            regs.se_aes_0_msa().write_value(in_dma as u32);
            regs.se_aes_0_mda().write_value(out_dma as u32);
            regs.se_aes_0_ctrl().modify(|w| w.set_trig_1t(true));
            if let Err(e) = Self::wait_idle() {
                regs.se_aes_0_ctrl().modify(|w| w.set_trig_1t(false));
                result = Err(e);
                break;
            }
            regs.se_aes_0_ctrl().modify(|w| w.set_trig_1t(false));
            fence_after_dma();

            for (i, slot) in output[offset..offset + chunk_len].iter_mut().enumerate() {
                *slot = unsafe { out_dma.add(i).read_volatile() };
            }

            offset += chunk_len;
            first = false;
        }

        // Disable engine and scrub key registers on exit (success or error).
        regs.se_aes_0_ctrl().modify(|w| w.set_en(false));
        for i in 0..8 {
            regs.se_aes_0_key(i).write_value(0);
        }
        result
    }

    /// AES-ECB encrypt (`input.len() == output.len()`, multiple of 16 bytes).
    pub fn encrypt_ecb(
        &mut self,
        key: AesKey<'_>,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), Error> {
        self.run(0, false, key, None, input, output)
    }

    /// AES-ECB decrypt (`input.len() == output.len()`, multiple of 16 bytes).
    pub fn decrypt_ecb(
        &mut self,
        key: AesKey<'_>,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), Error> {
        self.run(0, true, key, None, input, output)
    }

    /// AES-CBC encrypt (`input.len() == output.len()`, multiple of 16 bytes).
    pub fn encrypt_cbc(
        &mut self,
        key: AesKey<'_>,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), Error> {
        self.run(2, false, key, Some(iv), input, output)
    }

    /// AES-CBC decrypt (`input.len() == output.len()`, multiple of 16 bytes).
    pub fn decrypt_cbc(
        &mut self,
        key: AesKey<'_>,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), Error> {
        self.run(2, true, key, Some(iv), input, output)
    }

    /// AES-CTR encrypt/decrypt (`input.len() == output.len()`, multiple of 16 bytes).
    pub fn apply_ctr(
        &mut self,
        key: AesKey<'_>,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), Error> {
        self.run(1, false, key, Some(iv), input, output)
    }
}
