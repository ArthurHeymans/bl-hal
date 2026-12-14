//! Hardware cryptography (`SEC_ENG` SHA-256 and AES-128/256) for BL616/BL618.

use core::cell::{RefCell, UnsafeCell};
use core::marker::PhantomData;
use core::sync::atomic::{AtomicBool, Ordering, compiler_fence};

use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
#[cfg(feature = "embassy")]
use embassy_sync::waitqueue::AtomicWaker;

use crate::Peri;
use crate::pac;
use crate::peripherals::SEC_ENG;
use crate::trng::Trng;

const TIMEOUT_SPINS: u32 = 2_000_000;

#[cfg(feature = "embassy")]
static SHA_WAKER: AtomicWaker = AtomicWaker::new();
#[cfg(feature = "embassy")]
pub(crate) static PKA_WAKER: AtomicWaker = AtomicWaker::new();
#[cfg(feature = "embassy")]
static SEC_ENG_IRQ_BOUND: AtomicBool = AtomicBool::new(false);

/// Interrupt handler for `SEC_ENG_ID0` (IRQ 26): wakes async `SE_SHA_0` and `SE_PKA_0` waiters.
#[cfg(feature = "embassy")]
pub struct InterruptHandler;

#[cfg(feature = "embassy")]
impl crate::interrupt::typelevel::Handler<crate::interrupt::typelevel::SEC_ENG_ID0>
    for InterruptHandler
{
    unsafe fn on_interrupt() {
        let regs = pac::SEC_ENG;
        if regs.se_sha_0_ctrl().read().int() {
            regs.se_sha_0_ctrl().modify(|w| {
                w.set_int_clr_1t(true);
                w.set_int_mask(true);
            });
            SHA_WAKER.wake();
        }
        if regs.se_pka_0_ctrl_0().read().int() {
            regs.se_pka_0_ctrl_0().modify(|w| {
                w.set_int_clr_1t(true);
                w.set_int_mask(true);
            });
            PKA_WAKER.wake();
        }
    }
}

/// Enable `SEC_ENG_ID0` (IRQ 26) for async `SE_SHA_0` and `SE_PKA_0` operations.
#[cfg(feature = "embassy")]
pub fn enable_irq(
    _irq: impl crate::interrupt::typelevel::Binding<
        crate::interrupt::typelevel::SEC_ENG_ID0,
        InterruptHandler,
    >,
) {
    use crate::interrupt::typelevel::Interrupt as _;
    let regs = pac::SEC_ENG;
    regs.se_sha_0_ctrl().modify(|w| {
        w.set_int_clr_1t(true);
        w.set_int_mask(true);
    });
    regs.se_pka_0_ctrl_0().modify(|w| {
        w.set_int_clr_1t(true);
        w.set_int_mask(true);
    });
    SEC_ENG_IRQ_BOUND.store(true, Ordering::Release);
    crate::rt::enable_irq(crate::interrupt::typelevel::SEC_ENG_ID0::IRQ);
}

#[repr(align(32))]
struct AlignedBuf<const N: usize>(UnsafeCell<[u8; N]>);
unsafe impl<const N: usize> Sync for AlignedBuf<N> {}

// Static uncached-alias DMA buffers for SHA (256B = 4 blocks for 2-block PBKDF2 bursts),
// AES (256B = 16 blocks), and GMAC link descriptor (40B padded to 64B) + data buffer (256B).
static SHA_BLK: AlignedBuf<256> = AlignedBuf(UnsafeCell::new([0; 256]));
static AES_IN: AlignedBuf<256> = AlignedBuf(UnsafeCell::new([0; 256]));
static AES_OUT: AlignedBuf<256> = AlignedBuf(UnsafeCell::new([0; 256]));
static GMAC_LINK: AlignedBuf<64> = AlignedBuf(UnsafeCell::new([0; 64]));
static GMAC_BUF: AlignedBuf<256> = AlignedBuf(UnsafeCell::new([0; 256]));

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

#[inline(always)]
fn delay_4_cycles() {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!(
            "nop; nop; nop; nop",
            options(nomem, nostack, preserves_flags)
        );
    }
    #[cfg(not(target_arch = "riscv32"))]
    for _ in 0..4 {
        core::hint::spin_loop();
    }
}

#[inline]
fn scrub_uncached(ptr: *mut u8, len: usize) {
    let dst = uncached_addr(ptr);
    for i in 0..len {
        unsafe { dst.add(i).write_volatile(0) };
    }
}

/// Volatile-zero a stack or heap secret buffer so the compiler cannot elide scrubbing.
#[inline]
pub(crate) fn scrub_bytes(buf: &mut [u8]) {
    for b in buf {
        unsafe { core::ptr::write_volatile(b, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// Fixed-size secret byte buffer that volatile-scrubs itself on every exit path (including `?`).
#[cfg(any(feature = "wifi-net", feature = "wifi-wpa3"))]
pub(crate) struct SecretBuf<const N: usize>([u8; N]);

#[cfg(any(feature = "wifi-net", feature = "wifi-wpa3"))]
impl<const N: usize> SecretBuf<N> {
    pub(crate) const fn zeroed() -> Self {
        Self([0u8; N])
    }

    pub(crate) const fn new(bytes: [u8; N]) -> Self {
        Self(bytes)
    }
}

#[cfg(any(feature = "wifi-net", feature = "wifi-wpa3"))]
impl<const N: usize> core::ops::Deref for SecretBuf<N> {
    type Target = [u8; N];
    fn deref(&self) -> &[u8; N] {
        &self.0
    }
}

#[cfg(any(feature = "wifi-net", feature = "wifi-wpa3"))]
impl<const N: usize> core::ops::DerefMut for SecretBuf<N> {
    fn deref_mut(&mut self) -> &mut [u8; N] {
        &mut self.0
    }
}

#[cfg(any(feature = "wifi-net", feature = "wifi-wpa3"))]
impl<const N: usize> Drop for SecretBuf<N> {
    fn drop(&mut self) {
        scrub_bytes(&mut self.0);
    }
}

/// RFC 4493 §2.3 GF(2^128) doubling for AES-128-CMAC subkey derivation.
pub(crate) fn cmac_dbl(inp: &[u8; 16]) -> [u8; 16] {
    let mut out = [0u8; 16];
    let mut carry = 0u8;
    for i in (0..16).rev() {
        out[i] = (inp[i] << 1) | carry;
        carry = inp[i] >> 7;
    }
    if (inp[0] & 0x80) != 0 {
        out[15] ^= 0x87;
    }
    out
}

/// Hardware cryptography error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Hardware accelerator timed out waiting for completion.
    Timeout,
    /// Input/output buffer length is not a multiple of 16 bytes or mismatched.
    InvalidLength,
    /// Shared interruptible engine (`SHA` or `PKA`) is currently leased by another caller.
    Busy,
}

/// Split handles for `SEC_ENG` (independent TRNG, SHA-256, AES, and PKA sub-blocks).
pub struct CryptoParts<'d> {
    pub trng: Trng<'d>,
    pub sha: Sha256<'d>,
    pub aes: Aes<'d>,
    pub pka: crate::pka::Pka<'d>,
}

/// Split `SEC_ENG` into its independent TRNG, SHA-256, AES, and PKA sub-blocks.
pub fn split<'d>(_peri: Peri<'d, SEC_ENG>) -> CryptoParts<'d> {
    critical_section::with(|_| {
        pac::GLB.cgen_cfg1().modify(|w| w.set_sec_eng(true));
    });
    pac::SEC_ENG.se_sha_0_endian().write_value(1);
    CryptoParts {
        trng: Trng::from_split(),
        sha: Sha256 {
            _marker: PhantomData,
            mode: 0,
            buf: [0; 64],
            buf_len: 0,
            total_bytes: 0,
            fed: false,
        },
        aes: Aes {
            _marker: PhantomData,
        },
        pka: crate::pka::Pka::from_split(),
    }
}

/// Hardware SHA-256 / SHA-1 accelerator (`SEC_ENG` SHA0).
pub struct Sha256<'d> {
    _marker: PhantomData<&'d mut SEC_ENG>,
    mode: u8,
    buf: [u8; 64],
    buf_len: usize,
    total_bytes: u64,
    fed: bool,
}

impl Sha256<'_> {
    fn wait_idle() -> Result<(), Error> {
        delay_4_cycles();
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
            w.set_mode(self.mode); // 0 = SHA-256, 2 = SHA-1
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
        self.reset_mode(0);
    }

    fn reset_mode(&mut self, mode: u8) {
        let regs = pac::SEC_ENG;
        let _ = Self::wait_idle();
        self.mode = mode;
        self.buf_len = 0;
        self.total_bytes = 0;
        self.fed = false;
        regs.se_sha_0_endian().write_value(1); // little-endian output word order
        regs.se_sha_0_ctrl().modify(|w| {
            w.set_mode(mode);
            w.set_mode_ext(0);
            w.set_en(true);
            w.set_hash_sel(false);
            w.set_trig_1t(false);
        });
    }

    fn cleanup_sha(&mut self) {
        pac::SEC_ENG.se_sha_0_ctrl().modify(|w| w.set_en(false));
        scrub_uncached(SHA_BLK.0.get().cast::<u8>(), 256);
        self.mode = 0;
        self.buf_len = 0;
        self.total_bytes = 0;
        self.fed = false;
    }

    /// Compute a one-shot 20-byte SHA-1 digest using `SEC_ENG` SHA0 (`SHA_MODE_SHA1 = 2`).
    pub fn digest_sha1(&mut self, data: &[u8]) -> Result<[u8; 20], Error> {
        self.reset_mode(2);
        let res = (|| {
            self.update(data)?;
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
            let mut out = [0u8; 20];
            for i in 0..5 {
                let w = regs.se_sha_0_hash_l(i).read();
                out[i * 4..(i + 1) * 4].copy_from_slice(&w.to_le_bytes());
            }
            Ok(out)
        })();
        self.cleanup_sha();
        res
    }

    /// Compute HMAC-SHA1 using `SEC_ENG` hardware SHA-1.
    pub fn hmac_sha1(&mut self, key: &[u8], data: &[u8]) -> Result<[u8; 20], Error> {
        let mut k_block = [0u8; 64];
        if key.len() > 64 {
            let h = self.digest_sha1(key)?;
            k_block[..20].copy_from_slice(&h);
        } else {
            k_block[..key.len()].copy_from_slice(key);
        }

        let mut ipad = [0x36u8; 64];
        let mut opad = [0x5Cu8; 64];
        for i in 0..64 {
            ipad[i] ^= k_block[i];
            opad[i] ^= k_block[i];
        }

        self.reset_mode(2);
        let res = (|| {
            self.update(&ipad)?;
            self.update(data)?;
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
            let mut inner = [0u8; 20];
            for i in 0..5 {
                let w = regs.se_sha_0_hash_l(i).read();
                inner[i * 4..(i + 1) * 4].copy_from_slice(&w.to_le_bytes());
            }

            let mut outer_in = [0u8; 84];
            outer_in[..64].copy_from_slice(&opad);
            outer_in[64..84].copy_from_slice(&inner);
            let out = self.digest_sha1(&outer_in);
            scrub_bytes(&mut pad);
            scrub_bytes(&mut inner);
            scrub_bytes(&mut outer_in);
            out
        })();
        scrub_bytes(&mut k_block);
        scrub_bytes(&mut ipad);
        scrub_bytes(&mut opad);
        res
    }

    /// Run a single 2-block (128-byte) SHA-1 digest directly from uncached `src_addr`
    /// and read the 5 little-endian digest words.
    #[inline]
    fn sha1_two_blocks_raw(src_addr: u32) -> Result<[u32; 5], Error> {
        let regs = pac::SEC_ENG;
        regs.se_sha_0_msa().write_value(src_addr);
        let mut ctrl = pac::sec_eng::regs::SeShaCtrl(0);
        ctrl.set_mode(2); // SHA-1
        ctrl.set_en(true);
        ctrl.set_hash_sel(false);
        ctrl.set_msg_len(2);
        regs.se_sha_0_ctrl().write_value(ctrl);
        ctrl.set_trig_1t(true);
        regs.se_sha_0_ctrl().write_value(ctrl);
        Self::wait_idle()?;
        Ok([
            regs.se_sha_0_hash_l(0).read(),
            regs.se_sha_0_hash_l(1).read(),
            regs.se_sha_0_hash_l(2).read(),
            regs.se_sha_0_hash_l(3).read(),
            regs.se_sha_0_hash_l(4).read(),
        ])
    }

    /// Pre-fill inner (0..128) and outer (128..256) 2-block SHA-1 frames for PBKDF2-HMAC-SHA1.
    /// Every iteration hashes 64 B pad || 20 B digest = 84 bytes (672 bits).
    fn fill_pbkdf2_pads(base: *mut u8, k_block: &[u8; 64]) {
        let bit_len_84 = (84u64 * 8).to_be_bytes();
        for (i, &kb) in k_block.iter().enumerate() {
            unsafe {
                base.add(i).write_volatile(kb ^ 0x36);
                base.add(128 + i).write_volatile(kb ^ 0x5C);
            }
        }
        for off in [0usize, 128usize] {
            unsafe {
                base.add(off + 84).write_volatile(0x80);
                for j in 85..120 {
                    base.add(off + j).write_volatile(0);
                }
                for (j, &b) in bit_len_84.iter().enumerate() {
                    base.add(off + 120 + j).write_volatile(b);
                }
            }
        }
    }

    /// Derive a 32-byte key via PBKDF2-HMAC-SHA1 (e.g. WPA2-PSK PMK, 4096 iterations) using
    /// `SEC_ENG` hardware SHA-1 with precomputed `ipad`/`opad` and 2-block (128 B) DMA bursts.
    pub fn pbkdf2_hmac_sha1(
        &mut self,
        password: &[u8],
        salt: &[u8],
        iterations: u32,
    ) -> Result<[u8; 32], Error> {
        let mut k_block = [0u8; 64];
        if password.len() > 64 {
            let h = self.digest_sha1(password)?;
            k_block[..20].copy_from_slice(&h);
        } else {
            k_block[..password.len()].copy_from_slice(password);
        }

        let base = uncached_addr(SHA_BLK.0.get().cast::<u8>());
        let inner_ptr = base;
        let outer_ptr = unsafe { base.add(128) };

        let mut salt_blk = [0u8; 68];
        let slen = salt.len().min(64);
        salt_blk[..slen].copy_from_slice(&salt[..slen]);

        let mut out = [0u8; 32];
        let res = (|| -> Result<[u8; 32], Error> {
            for block_idx in 1u32..=2 {
                salt_blk[slen..slen + 4].copy_from_slice(&block_idx.to_be_bytes());
                let u0_bytes = self.hmac_sha1(password, &salt_blk[..slen + 4])?;
                Self::fill_pbkdf2_pads(base, &k_block);
                pac::SEC_ENG.se_sha_0_endian().write_value(1);

                let mut u = [0u32; 5];
                for i in 0..5 {
                    u[i] = u32::from_le_bytes([
                        u0_bytes[i * 4],
                        u0_bytes[i * 4 + 1],
                        u0_bytes[i * 4 + 2],
                        u0_bytes[i * 4 + 3],
                    ]);
                }
                let mut t = u;
                let inner_msg = unsafe { inner_ptr.add(64) as *mut u32 };
                let outer_msg = unsafe { outer_ptr.add(64) as *mut u32 };
                let inner_addr = inner_ptr as u32;
                let outer_addr = outer_ptr as u32;

                for _ in 1..iterations {
                    for (i, &w) in u.iter().enumerate() {
                        unsafe { inner_msg.add(i).write_volatile(w) };
                    }
                    fence_before_dma();
                    let inner_h = Self::sha1_two_blocks_raw(inner_addr)?;
                    for (i, &w) in inner_h.iter().enumerate() {
                        unsafe { outer_msg.add(i).write_volatile(w) };
                    }
                    fence_before_dma();
                    u = Self::sha1_two_blocks_raw(outer_addr)?;
                    for j in 0..5 {
                        t[j] ^= u[j];
                    }
                }

                let mut t_bytes = [0u8; 20];
                for i in 0..5 {
                    t_bytes[i * 4..(i + 1) * 4].copy_from_slice(&t[i].to_le_bytes());
                }
                if block_idx == 1 {
                    out[0..20].copy_from_slice(&t_bytes);
                } else {
                    out[20..32].copy_from_slice(&t_bytes[0..12]);
                }
                scrub_bytes(&mut t_bytes);
            }
            Ok(out)
        })();
        scrub_bytes(&mut k_block);
        self.cleanup_sha();
        res
    }

    /// Async counterpart to [`Sha256::pbkdf2_hmac_sha1`] that yields periodically so other
    /// thread-mode Embassy tasks (such as TrouBLE SMP or `embassy-net`) never starve during
    /// 4,096-round WPA2 key derivation.
    #[cfg(feature = "embassy")]
    pub async fn pbkdf2_hmac_sha1_async(
        &mut self,
        password: &[u8],
        salt: &[u8],
        iterations: u32,
    ) -> Result<[u8; 32], Error> {
        let mut k_block = [0u8; 64];
        if password.len() > 64 {
            let h = self.digest_sha1(password)?;
            k_block[..20].copy_from_slice(&h);
        } else {
            k_block[..password.len()].copy_from_slice(password);
        }

        let base = uncached_addr(SHA_BLK.0.get().cast::<u8>());
        let inner_ptr = base;
        let outer_ptr = unsafe { base.add(128) };

        let mut salt_blk = [0u8; 68];
        let slen = salt.len().min(64);
        salt_blk[..slen].copy_from_slice(&salt[..slen]);

        let mut out = [0u8; 32];
        let res = async {
            for block_idx in 1u32..=2 {
                salt_blk[slen..slen + 4].copy_from_slice(&block_idx.to_be_bytes());
                let u0_bytes = self.hmac_sha1(password, &salt_blk[..slen + 4])?;
                Self::fill_pbkdf2_pads(base, &k_block);
                pac::SEC_ENG.se_sha_0_endian().write_value(1);

                let mut u = [0u32; 5];
                for i in 0..5 {
                    u[i] = u32::from_le_bytes([
                        u0_bytes[i * 4],
                        u0_bytes[i * 4 + 1],
                        u0_bytes[i * 4 + 2],
                        u0_bytes[i * 4 + 3],
                    ]);
                }
                let mut t = u;
                let inner_msg = unsafe { inner_ptr.add(64) as *mut u32 };
                let outer_msg = unsafe { outer_ptr.add(64) as *mut u32 };
                let inner_addr = inner_ptr as u32;
                let outer_addr = outer_ptr as u32;

                for iter in 1..iterations {
                    for (i, &w) in u.iter().enumerate() {
                        unsafe { inner_msg.add(i).write_volatile(w) };
                    }
                    fence_before_dma();
                    let inner_h = Self::sha1_two_blocks_raw(inner_addr)?;
                    for (i, &w) in inner_h.iter().enumerate() {
                        unsafe { outer_msg.add(i).write_volatile(w) };
                    }
                    fence_before_dma();
                    u = Self::sha1_two_blocks_raw(outer_addr)?;
                    for j in 0..5 {
                        t[j] ^= u[j];
                    }
                    if (iter & 0x3F) == 0 {
                        embassy_futures::yield_now().await;
                    }
                }

                let mut t_bytes = [0u8; 20];
                for i in 0..5 {
                    t_bytes[i * 4..(i + 1) * 4].copy_from_slice(&t[i].to_le_bytes());
                }
                if block_idx == 1 {
                    out[0..20].copy_from_slice(&t_bytes);
                } else {
                    out[20..32].copy_from_slice(&t_bytes[0..12]);
                }
                scrub_bytes(&mut t_bytes);
            }
            Ok(out)
        }
        .await;
        scrub_bytes(&mut k_block);
        self.cleanup_sha();
        res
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
        let res = (|| {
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
            Ok(out)
        })();
        self.cleanup_sha();
        res
    }

    /// One-shot hardware SHA-256 digest.
    pub fn digest(&mut self, data: &[u8]) -> Result<[u8; 32], Error> {
        self.reset();
        self.update(data)?;
        self.finish()
    }

    /// Hardware-accelerated HMAC-SHA256 (`SEC_ENG` SHA0, RFC 2104).
    pub fn hmac_sha256(&mut self, key: &[u8], data: &[u8]) -> Result<[u8; 32], Error> {
        let mut k_block = [0u8; 64];
        if key.len() > 64 {
            let h = self.digest(key)?;
            k_block[..32].copy_from_slice(&h);
        } else {
            k_block[..key.len()].copy_from_slice(key);
        }

        let mut ipad = [0x36u8; 64];
        let mut opad = [0x5Cu8; 64];
        for i in 0..64 {
            ipad[i] ^= k_block[i];
            opad[i] ^= k_block[i];
        }

        self.reset();
        let res = (|| {
            self.update(&ipad)?;
            self.update(data)?;
            let mut inner = self.finish()?;

            self.reset();
            self.update(&opad)?;
            self.update(&inner)?;
            scrub_bytes(&mut inner);
            self.finish()
        })();
        scrub_bytes(&mut k_block);
        scrub_bytes(&mut ipad);
        scrub_bytes(&mut opad);
        res
    }
}

/// AES key (128-bit or 256-bit).
#[derive(Clone, Copy)]
pub enum AesKey<'a> {
    Aes128(&'a [u8; 16]),
    Aes256(&'a [u8; 32]),
}

enum AesOutput<'a> {
    All(&'a mut [u8]),
    FinalBlock(&'a mut [u8; 16]),
}

/// Hardware AES accelerator (`SEC_ENG` AES0) supporting ECB, CBC, and CTR modes.
pub struct Aes<'d> {
    _marker: PhantomData<&'d mut SEC_ENG>,
}

impl Aes<'_> {
    fn wait_idle() -> Result<(), Error> {
        delay_4_cycles();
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
        mut output: AesOutput<'_>,
    ) -> Result<(), Error> {
        if matches!(&output, AesOutput::All(buf) if input.len() != buf.len())
            || !input.len().is_multiple_of(16)
        {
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
            regs.se_aes_0_key(i).write_value(u32::from_le_bytes(*chunk));
        }

        let in_dma = uncached_addr(AES_IN.0.get().cast::<u8>());
        let out_dma = uncached_addr(AES_OUT.0.get().cast::<u8>());

        let mut offset = 0usize;
        let mut first = true;
        let mut result = Ok(());
        while offset < input.len() {
            let chunk_len = (input.len() - offset).min(256);
            let blocks = (chunk_len / 16) as u16;

            // Both DMA aliases retain AlignedBuf's 32-byte alignment. Each chunk
            // is whole AES blocks (at most 256 bytes), but caller slices may
            // be unaligned. Use word accesses only on the uncached DMA side.
            let (words, _) = input[offset..offset + chunk_len].as_chunks::<4>();
            for (i, word) in words.iter().enumerate() {
                unsafe {
                    in_dma
                        .cast::<u32>()
                        .add(i)
                        .write_volatile(u32::from_ne_bytes(*word))
                };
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

            // CBC-MAC only needs the last ciphertext block. Leave all
            // intermediate results on the engine side of the uncached bus.
            let end = offset + chunk_len;
            let (start, dst): (usize, &mut [u8]) = match &mut output {
                AesOutput::All(buf) => (0, &mut buf[offset..end]),
                AesOutput::FinalBlock(block) if end == input.len() => {
                    (chunk_len - 16, &mut block[..])
                }
                AesOutput::FinalBlock(_) => (0, &mut []),
            };
            for (i, word) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                *word = unsafe { out_dma.cast::<u32>().add(start / 4 + i).read_volatile() }
                    .to_ne_bytes();
            }

            offset += chunk_len;
            first = false;
        }

        // Disable engine and scrub key registers + DMA buffers on exit (success or error).
        regs.se_aes_0_ctrl().modify(|w| w.set_en(false));
        for i in 0..8 {
            regs.se_aes_0_key(i).write_value(0);
        }
        scrub_uncached(AES_IN.0.get().cast::<u8>(), 256);
        scrub_uncached(AES_OUT.0.get().cast::<u8>(), 256);
        result
    }

    /// AES-ECB encrypt (`input.len() == output.len()`, multiple of 16 bytes).
    pub fn encrypt_ecb(
        &mut self,
        key: AesKey<'_>,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), Error> {
        self.run(0, false, key, None, input, AesOutput::All(output))
    }

    /// AES-ECB decrypt (`input.len() == output.len()`, multiple of 16 bytes).
    pub fn decrypt_ecb(
        &mut self,
        key: AesKey<'_>,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), Error> {
        self.run(0, true, key, None, input, AesOutput::All(output))
    }

    /// AES-CBC encrypt (`input.len() == output.len()`, multiple of 16 bytes).
    pub fn encrypt_cbc(
        &mut self,
        key: AesKey<'_>,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), Error> {
        self.run(2, false, key, Some(iv), input, AesOutput::All(output))
    }

    /// AES-CBC decrypt (`input.len() == output.len()`, multiple of 16 bytes).
    pub fn decrypt_cbc(
        &mut self,
        key: AesKey<'_>,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), Error> {
        self.run(2, true, key, Some(iv), input, AesOutput::All(output))
    }

    /// AES-CTR encrypt/decrypt (`input.len() == output.len()`, multiple of 16 bytes).
    pub fn crypt_ctr(
        &mut self,
        key: AesKey<'_>,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), Error> {
        self.run(1, false, key, Some(iv), input, AesOutput::All(output))
    }

    /// AES-CTR encrypt/decrypt (`input.len() == output.len()`, multiple of 16 bytes).
    pub fn apply_ctr(
        &mut self,
        key: AesKey<'_>,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), Error> {
        self.run(1, false, key, Some(iv), input, AesOutput::All(output))
    }

    /// Compute an RFC 3610 CBC-MAC tag (`L=2`) using `SEC_ENG` hardware AES-128 CBC.
    /// `flags` is `0x59` for `M=8` (IEEE 802.11i CCMP) or `0x49` for `M=4` (BLE AES-CCM).
    fn ccm_cbc_mac_128(
        &mut self,
        flags: u8,
        key: &[u8; 16],
        nonce: &[u8; 13],
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<[u8; 8], Error> {
        if aad.is_empty() || aad.len() > 30 || plaintext.len() > 0xFFFF {
            return Err(Error::InvalidLength);
        }
        // B_0 (16B) + B_1..B_2 (32B for 1..=30B AAD) = 48 bytes (3 AES blocks).
        let mut hdr_blks = [0u8; 48];
        hdr_blks[0] = flags;
        hdr_blks[1..14].copy_from_slice(nonce);
        hdr_blks[14..16].copy_from_slice(&(plaintext.len() as u16).to_be_bytes());
        hdr_blks[16..18].copy_from_slice(&(aad.len() as u16).to_be_bytes());
        hdr_blks[18..18 + aad.len()].copy_from_slice(aad);

        let mut mac = [0u8; 16];
        let mut absorb = |bytes: &[u8]| {
            let iv = mac;
            self.run(
                2,
                false,
                AesKey::Aes128(key),
                Some(&iv),
                bytes,
                AesOutput::FinalBlock(&mut mac),
            )
        };
        let header_len = (18 + aad.len()).next_multiple_of(16);
        absorb(&hdr_blks[..header_len])?;
        let (blocks, tail) = plaintext.as_chunks::<16>();
        if !blocks.is_empty() {
            absorb(blocks.as_flattened())?;
        }
        if !tail.is_empty() {
            let mut last = [0; 16];
            last[..tail.len()].copy_from_slice(tail);
            absorb(&last)?;
        }
        let mut tag = [0u8; 8];
        tag.copy_from_slice(&mac[0..8]);
        Ok(tag)
    }

    /// Apply RFC 3610 AES-128 CTR (`L=2`, counter starting at 1) in-place using `SEC_ENG`.
    fn ccm_apply_ctr_128(
        &mut self,
        key: &[u8; 16],
        nonce: &[u8; 13],
        payload: &mut [u8],
    ) -> Result<[u8; 8], Error> {
        // S_0 = AES_ECB(key, A_0) for encrypting/decrypting the 8-byte MIC tag.
        let mut a0 = [0u8; 16];
        a0[0] = 0x01; // L' = L - 1 = 1
        a0[1..14].copy_from_slice(nonce);
        let mut s0 = [0u8; 16];
        self.encrypt_ecb(AesKey::Aes128(key), &a0, &mut s0)?;

        let mut chunk_in = [0u8; 256];
        let mut chunk_out = [0u8; 256];
        let mut ctr: u16 = 1;
        let mut offset = 0usize;
        while offset < payload.len() {
            let take = (payload.len() - offset).min(256);
            let padded = (take + 15) & !15;
            let mut iv = a0;
            iv[14..16].copy_from_slice(&ctr.to_be_bytes());
            chunk_in[..take].copy_from_slice(&payload[offset..offset + take]);
            chunk_in[take..padded].fill(0);
            self.apply_ctr(
                AesKey::Aes128(key),
                &iv,
                &chunk_in[..padded],
                &mut chunk_out[..padded],
            )?;
            payload[offset..offset + take].copy_from_slice(&chunk_out[..take]);
            ctr = ctr.wrapping_add((padded / 16) as u16);
            offset += take;
        }

        let mut s0_tag = [0u8; 8];
        s0_tag.copy_from_slice(&s0[0..8]);
        Ok(s0_tag)
    }

    /// Hardware-accelerated AES-128-CCM encrypt (`M=8, L=2`, IEEE 802.11i CCMP) in-place,
    /// returning the 8-byte encrypted authentication tag.
    pub fn ccm_encrypt_128(
        &mut self,
        key: &[u8; 16],
        nonce: &[u8; 13],
        aad: &[u8],
        payload: &mut [u8],
    ) -> Result<[u8; 8], Error> {
        let mut tag = self.ccm_cbc_mac_128(0x59, key, nonce, aad, payload)?;
        let s0 = self.ccm_apply_ctr_128(key, nonce, payload)?;
        for i in 0..8 {
            tag[i] ^= s0[i];
        }
        Ok(tag)
    }

    /// Hardware-accelerated AES-128-CCM decrypt & verify (`M=8, L=2`, IEEE 802.11i CCMP) in-place.
    /// Returns `Ok(true)` if the 8-byte authentication tag matches (constant-time comparison).
    pub fn ccm_decrypt_128(
        &mut self,
        key: &[u8; 16],
        nonce: &[u8; 13],
        aad: &[u8],
        payload: &mut [u8],
        tag: &[u8; 8],
    ) -> Result<bool, Error> {
        let s0 = self.ccm_apply_ctr_128(key, nonce, payload)?;
        let calc = self.ccm_cbc_mac_128(0x59, key, nonce, aad, payload)?;
        let mut diff = 0u8;
        for i in 0..8 {
            diff |= (calc[i] ^ s0[i]) ^ tag[i];
        }
        if diff != 0 {
            payload.fill(0);
            return Ok(false);
        }
        Ok(true)
    }

    /// Hardware-accelerated RFC 4493 AES-128-CMAC (`SEC_ENG` AES0).
    pub fn cmac_128(&mut self, key: &[u8; 16], data: &[u8]) -> Result<[u8; 16], Error> {
        let zeros = [0u8; 16];
        let mut l = [0u8; 16];
        self.encrypt_ecb(AesKey::Aes128(key), &zeros, &mut l)?;
        let mut k1 = cmac_dbl(&l);
        let mut k2 = cmac_dbl(&k1);
        scrub_bytes(&mut l);

        let complete = !data.is_empty() && data.len().is_multiple_of(16);
        let n_blocks = if data.is_empty() {
            1
        } else {
            data.len().div_ceil(16)
        };
        let prefix_len = (n_blocks - 1) * 16;

        let mut mac = [0u8; 16];
        if prefix_len > 0 {
            self.run(
                2,
                false,
                AesKey::Aes128(key),
                Some(&zeros),
                &data[..prefix_len],
                AesOutput::FinalBlock(&mut mac),
            )?;
        }

        let mut last = [0u8; 16];
        if complete {
            last.copy_from_slice(&data[prefix_len..]);
            for i in 0..16 {
                last[i] ^= k1[i];
            }
        } else {
            let rem = &data[prefix_len..];
            last[..rem.len()].copy_from_slice(rem);
            last[rem.len()] = 0x80;
            for i in 0..16 {
                last[i] ^= k2[i];
            }
        }

        scrub_bytes(&mut k1);
        scrub_bytes(&mut k2);

        let iv = mac;
        let res = self.run(
            2,
            false,
            AesKey::Aes128(key),
            Some(&iv),
            &last,
            AesOutput::FinalBlock(&mut mac),
        );
        scrub_bytes(&mut last);
        res?;
        Ok(mac)
    }

    /// Hardware-accelerated AES-128-CCM encrypt (`M=4, L=2`, BLE Link Layer) in-place,
    /// returning the 4-byte encrypted MIC.
    pub fn ccm_encrypt_128_tag4(
        &mut self,
        key: &[u8; 16],
        nonce: &[u8; 13],
        aad: &[u8],
        payload: &mut [u8],
    ) -> Result<[u8; 4], Error> {
        // Flags: Adata=1 (0x40), M'=(4-2)/2=1 (<<3 = 0x08), L'=2-1=1 -> 0x49
        let mac = self.ccm_cbc_mac_128(0x49, key, nonce, aad, payload)?;
        let s0 = self.ccm_apply_ctr_128(key, nonce, payload)?;
        let mut tag = [0u8; 4];
        for i in 0..4 {
            tag[i] = mac[i] ^ s0[i];
        }
        Ok(tag)
    }

    /// Hardware-accelerated AES-128-CCM decrypt & verify (`M=4, L=2`, BLE Link Layer) in-place.
    /// Returns `Ok(true)` if the 4-byte MIC matches (constant-time comparison).
    pub fn ccm_decrypt_128_tag4(
        &mut self,
        key: &[u8; 16],
        nonce: &[u8; 13],
        aad: &[u8],
        payload: &mut [u8],
        tag: &[u8; 4],
    ) -> Result<bool, Error> {
        let s0 = self.ccm_apply_ctr_128(key, nonce, payload)?;
        let calc = self.ccm_cbc_mac_128(0x49, key, nonce, aad, payload)?;
        let mut diff = 0u8;
        for i in 0..4 {
            diff |= (calc[i] ^ s0[i]) ^ tag[i];
        }
        if diff != 0 {
            payload.fill(0);
            return Ok(false);
        }
        Ok(true)
    }

    /// Run `SE_GMAC_0` hardware GHASH over `blocks` (multiple of 16 bytes) updating the
    /// 16-byte accumulator inside `GMAC_LINK` in-place.
    fn gmac_run_blocks(link_ptr: *mut u8, buf_ptr: *mut u8, len: usize) -> Result<(), Error> {
        if len == 0 {
            return Ok(());
        }
        debug_assert!(len.is_multiple_of(16) && len <= 256);
        let regs = pac::SEC_ENG;
        let link_words = link_ptr as *mut u32;
        let ctrl_word = ((len / 16) as u32) << 16;
        unsafe {
            link_words.add(0).write_volatile(ctrl_word);
            link_words.add(1).write_volatile(buf_ptr as u32);
        }
        fence_before_dma();

        regs.se_gmac_0_lca().write_value(link_ptr as u32);
        regs.se_gmac_0_ctrl_0().modify(|w| w.set_trig_1t(true));
        delay_4_cycles();
        for _ in 0..TIMEOUT_SPINS {
            if !regs.se_gmac_0_ctrl_0().read().busy() {
                fence_after_dma();
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(Error::Timeout)
    }

    /// Compute NIST SP 800-38D `GHASH(H, aad || pad || ct || pad || len(aad) || len(ct))`
    /// using BL616/BL618 hardware `SE_GMAC_0`.
    pub fn ghash(&mut self, h: &[u8; 16], aad: &[u8], ct: &[u8]) -> Result<[u8; 16], Error> {
        let regs = pac::SEC_ENG;
        regs.se_gmac_0_ctrl_0().modify(|w| {
            w.set_t_endian(true);
            w.set_h_endian(false);
            w.set_x_endian(true);
            w.set_en(true);
        });

        let link_ptr = uncached_addr(GMAC_LINK.0.get().cast::<u8>());
        let buf_ptr = uncached_addr(GMAC_BUF.0.get().cast::<u8>());

        // Zero link struct (including 16-byte result accumulator at offset 0x18) and write H at 0x08.
        // SE_GMAC_0 expects H in reversed 32-bit big-endian word order (key0 = H[12..16]..key3 = H[0..4]).
        for i in 0..40 {
            unsafe { link_ptr.add(i).write_volatile(0) };
        }
        let link_words = link_ptr as *mut u32;
        unsafe {
            link_words.add(2).write_volatile(u32::from_be_bytes([h[12], h[13], h[14], h[15]]));
            link_words.add(3).write_volatile(u32::from_be_bytes([h[8], h[9], h[10], h[11]]));
            link_words.add(4).write_volatile(u32::from_be_bytes([h[4], h[5], h[6], h[7]]));
            link_words.add(5).write_volatile(u32::from_be_bytes([h[0], h[1], h[2], h[3]]));
        }

        let feed_padded = |data: &[u8]| -> Result<(), Error> {
            let mut off = 0usize;
            while off < data.len() {
                let take = (data.len() - off).min(256);
                let padded = (take + 15) & !15;
                for i in 0..take {
                    unsafe { buf_ptr.add(i).write_volatile(data[off + i]) };
                }
                for i in take..padded {
                    unsafe { buf_ptr.add(i).write_volatile(0) };
                }
                Self::gmac_run_blocks(link_ptr, buf_ptr, padded)?;
                off += take;
            }
            Ok(())
        };

        let res = (|| -> Result<[u8; 16], Error> {
            feed_padded(aad)?;
            feed_padded(ct)?;
            let mut len_blk = [0u8; 16];
            len_blk[0..8].copy_from_slice(&((aad.len() as u64) * 8).to_be_bytes());
            len_blk[8..16].copy_from_slice(&((ct.len() as u64) * 8).to_be_bytes());
            for (i, &b) in len_blk.iter().enumerate() {
                unsafe { buf_ptr.add(i).write_volatile(b) };
            }
            Self::gmac_run_blocks(link_ptr, buf_ptr, 16)?;

            let mut out = [0u8; 16];
            for (i, b) in out.iter_mut().enumerate() {
                *b = unsafe { link_ptr.add(24 + i).read_volatile() };
            }
            Ok(out)
        })();

        regs.se_gmac_0_ctrl_0().modify(|w| w.set_en(false));
        scrub_uncached(GMAC_LINK.0.get().cast::<u8>(), 40);
        scrub_uncached(GMAC_BUF.0.get().cast::<u8>(), 256);
        res
    }

    fn gcm_apply_ctr(
        &mut self,
        key: AesKey<'_>,
        nonce: &[u8; 12],
        payload: &mut [u8],
    ) -> Result<[u8; 16], Error> {
        // J0 = nonce || 0x00000001; S = AES_ECB(key, J0); payload CTR starts at counter = 2.
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(nonce);
        j0[15] = 1;
        let mut s = [0u8; 16];
        self.encrypt_ecb(key, &j0, &mut s)?;

        let mut ctr = j0;
        ctr[15] = 2;
        let full = payload.len() & !15;
        if full > 0 {
            let mut off = 0usize;
            while off < full {
                let chunk = (full - off).min(256);
                let mut tmp = [0u8; 256];
                tmp[..chunk].copy_from_slice(&payload[off..off + chunk]);
                self.crypt_ctr(key, &ctr, &tmp[..chunk], &mut payload[off..off + chunk])?;
                let next_c = u32::from_be_bytes([ctr[12], ctr[13], ctr[14], ctr[15]])
                    .wrapping_add((chunk / 16) as u32);
                ctr[12..16].copy_from_slice(&next_c.to_be_bytes());
                off += chunk;
            }
        }
        let rem = payload.len() - full;
        if rem > 0 {
            let mut ks = [0u8; 16];
            self.encrypt_ecb(key, &ctr, &mut ks)?;
            for i in 0..rem {
                payload[full + i] ^= ks[i];
            }
            scrub_bytes(&mut ks);
        }
        Ok(s)
    }

    /// Hardware-accelerated AES-128/256-GCM authenticated encryption in-place
    /// (`SE_AES_0` CTR + `SE_GMAC_0` GHASH, NIST SP 800-38D, 12-byte nonce, 16-byte tag).
    pub fn encrypt_gcm(
        &mut self,
        key: AesKey<'_>,
        nonce: &[u8; 12],
        aad: &[u8],
        payload: &mut [u8],
    ) -> Result<[u8; 16], Error> {
        let mut h = [0u8; 16];
        self.encrypt_ecb(key, &[0u8; 16], &mut h)?;
        let mut s = self.gcm_apply_ctr(key, nonce, payload)?;
        let g = self.ghash(&h, aad, payload);
        scrub_bytes(&mut h);
        let g = match g {
            Ok(g) => g,
            Err(e) => {
                scrub_bytes(&mut s);
                return Err(e);
            }
        };
        let mut tag = [0u8; 16];
        for i in 0..16 {
            tag[i] = g[i] ^ s[i];
        }
        scrub_bytes(&mut s);
        Ok(tag)
    }

    /// Hardware-accelerated AES-128/256-GCM authenticated decryption in-place
    /// (`SE_GMAC_0` GHASH + `SE_AES_0` CTR). Verifies the 16-byte tag in constant time
    /// before decrypting; on mismatch returns `Ok(false)` and leaves `payload` zeroed.
    pub fn decrypt_gcm(
        &mut self,
        key: AesKey<'_>,
        nonce: &[u8; 12],
        aad: &[u8],
        payload: &mut [u8],
        tag: &[u8; 16],
    ) -> Result<bool, Error> {
        let mut h = [0u8; 16];
        self.encrypt_ecb(key, &[0u8; 16], &mut h)?;
        let g = self.ghash(&h, aad, payload);
        scrub_bytes(&mut h);
        let g = g?;

        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(nonce);
        j0[15] = 1;
        let mut s = [0u8; 16];
        self.encrypt_ecb(key, &j0, &mut s)?;
        let mut diff = 0u8;
        for i in 0..16 {
            diff |= (g[i] ^ s[i]) ^ tag[i];
        }
        scrub_bytes(&mut s);
        if diff != 0 {
            payload.fill(0);
            return Ok(false);
        }
        let mut s2 = self.gcm_apply_ctr(key, nonce, payload)?;
        scrub_bytes(&mut s2);
        Ok(true)
    }
}

// ===========================================================================
// Shared `SEC_ENG` singleton hub (usable simultaneously by Wi-Fi, BLE, and embassy-crypto)
// ===========================================================================

static SHARED_AES: Mutex<CriticalSectionRawMutex, RefCell<Option<Aes<'static>>>> =
    Mutex::new(RefCell::new(None));
static SHARED_TRNG: Mutex<CriticalSectionRawMutex, RefCell<Option<Trng<'static>>>> =
    Mutex::new(RefCell::new(None));

struct BusyGuard<'a>(&'a AtomicBool);

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct SharedInterruptibleSlot<T> {
    installed: AtomicBool,
    busy: AtomicBool,
    inner: UnsafeCell<Option<T>>,
}

// Safety: `inner` is written once in `install()` before `installed` is published with
// Release, and subsequently only accessed exclusively while `busy` is held via Acquire/Release CAS.
unsafe impl<T: Send> Sync for SharedInterruptibleSlot<T> {}

impl<T> SharedInterruptibleSlot<T> {
    const fn new() -> Self {
        Self {
            installed: AtomicBool::new(false),
            busy: AtomicBool::new(false),
            inner: UnsafeCell::new(None),
        }
    }

    fn install(&self, value: T) {
        assert!(
            !self.installed.load(Ordering::Acquire),
            "crypto::install_shared called twice"
        );
        // Safety: `installed` is false, so no reader can access `self.inner`.
        unsafe {
            *self.inner.get() = Some(value);
        }
        self.installed.store(true, Ordering::Release);
    }

    fn with<R>(&self, f: impl FnOnce(&mut T) -> Result<R, Error>) -> Result<R, Error> {
        assert!(
            self.installed.load(Ordering::Acquire),
            "crypto::install_shared must be called before use"
        );
        if self
            .busy
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return Err(Error::Busy);
        }
        let _guard = BusyGuard(&self.busy);
        // Safety: `installed` is true and `busy` CAS gives us exclusive access until `_guard` drops.
        let engine = unsafe { (*self.inner.get()).as_mut().unwrap() };
        f(engine)
    }
}

static SHARED_SHA: SharedInterruptibleSlot<Sha256<'static>> = SharedInterruptibleSlot::new();
static SHARED_PKA: SharedInterruptibleSlot<crate::pka::Pka<'static>> =
    SharedInterruptibleSlot::new();

/// Install the sole owned `SEC_ENG` [`CryptoParts`] into the HAL shared crypto hub.
///
/// Once installed, Wi-Fi (`Wifi::with_shared_crypto`), BLE HCI (`ble_hci::new_shared`),
/// and `embassy-crypto` can all safely share hardware AES, SHA, TRNG, and PKA without
/// peripheral aliasing — including under Wi-Fi + BLE coexistence with preemptive BLE IRQs.
///
/// Each sub-block has an independent slot:
/// - `AES` and `TRNG` are fast (~µs) and serialized by independent critical-section mutexes
///   so BLE IRQ 12 and thread-mode callers never alias DMA buffers and nested `AES`→`TRNG`
///   calls cannot panic.
/// - `SHA` and `PKA` are long-running (PBKDF2 / P-256) and serialized by interrupt-preemptible
///   CAS leases so BLE IRQ 12 is never starved during Wi-Fi joins or ECDH.
///
/// # Panics
/// Panics if called more than once.
pub fn install_shared(parts: CryptoParts<'static>) {
    SHARED_AES.lock(|cell| {
        let mut guard = cell.borrow_mut();
        assert!(guard.is_none(), "crypto::install_shared called twice");
        *guard = Some(parts.aes);
    });
    SHARED_TRNG.lock(|cell| {
        let mut guard = cell.borrow_mut();
        assert!(guard.is_none(), "crypto::install_shared called twice");
        *guard = Some(parts.trng);
    });
    SHARED_SHA.install(parts.sha);
    SHARED_PKA.install(parts.pka);
}

/// Borrow the installed hardware [`Aes`] engine inside a critical section.
///
/// Non-reentrant for `AES` itself (calling `with_aes` recursively panics), but independent
/// of `TRNG`, `SHA`, and `PKA`.
///
/// # Panics
/// Panics if [`install_shared`] has not been called or if called re-entrantly.
pub fn with_aes<R>(f: impl FnOnce(&mut Aes<'static>) -> R) -> R {
    SHARED_AES.lock(|cell| {
        let mut guard = cell.borrow_mut();
        let owned = guard
            .as_mut()
            .expect("crypto::install_shared must be called before use");
        f(owned)
    })
}

/// Borrow the installed hardware [`Trng`] engine inside a critical section.
///
/// Non-reentrant for `TRNG` itself (calling `with_trng` recursively panics), but independent
/// of `AES`, `SHA`, and `PKA`.
///
/// # Panics
/// Panics if [`install_shared`] has not been called or if called re-entrantly.
pub fn with_trng<R>(f: impl FnOnce(&mut Trng<'static>) -> R) -> R {
    SHARED_TRNG.lock(|cell| {
        let mut guard = cell.borrow_mut();
        let owned = guard
            .as_mut()
            .expect("crypto::install_shared must be called before use");
        f(owned)
    })
}

/// Borrow the installed hardware [`Sha256`] engine with interrupts enabled
/// (serialized via an atomic CAS lease so BLE IRQs can preempt long PBKDF2/HMAC runs).
///
/// Returns `Err(Error::Busy)` if another SHA operation is already in flight.
/// Callers must perform complete hash/HMAC/PBKDF2 operations within one lease rather
/// than relying on streaming state surviving across separate calls.
///
/// # Panics
/// Panics if [`install_shared`] has not been called.
pub fn with_sha<R>(f: impl FnOnce(&mut Sha256<'static>) -> Result<R, Error>) -> Result<R, Error> {
    SHARED_SHA.with(f)
}

/// Borrow the installed hardware [`Pka`](crate::pka::Pka) engine with interrupts enabled
/// (serialized via an atomic CAS lease so BLE IRQs can preempt long P-256 operations).
///
/// Returns `Err(Error::Busy)` if another PKA operation is already in flight.
///
/// # Panics
/// Panics if [`install_shared`] has not been called.
pub fn with_pka<R>(
    f: impl FnOnce(&mut crate::pka::Pka<'static>) -> Result<R, Error>,
) -> Result<R, Error> {
    SHARED_PKA.with(f)
}
