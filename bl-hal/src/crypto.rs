//! Hardware cryptography (`SEC_ENG` SHA-256 and AES-128/256) for BL616/BL618.

use core::cell::{RefCell, UnsafeCell};
use core::marker::PhantomData;
use core::mem::offset_of;
use core::sync::atomic::{AtomicU8, Ordering, compiler_fence};

use embassy_hal_internal::drop::OnDrop;
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use subtle::ConstantTimeEq;
use zerocopy::{Immutable, IntoBytes};

use crate::Peri;
use crate::dma_mem::{DmaBuf, fence_after_dma, fence_before_dma};
use crate::pac;
use crate::peripherals::SEC_ENG;
use crate::trng::Trng;

const TIMEOUT_SPINS: u32 = 2_000_000;

// Static uncached-alias DMA buffers for SHA (256B = 4 blocks for 2-block PBKDF2 bursts),
// AES (256B = 16 blocks), and GMAC link descriptor (40B padded to 64B) + data buffer (256B).
static SHA_BLK: DmaBuf<256> = DmaBuf::new();
static AES_IN: DmaBuf<256> = DmaBuf::new();
static AES_OUT: DmaBuf<256> = DmaBuf::new();
static GMAC_LINK: DmaBuf<64> = DmaBuf::new();
static GMAC_BUF: DmaBuf<256> = DmaBuf::new();

/// `SEC_ENG` needs four cycles after a trigger before `BUSY` reads back.
#[inline(always)]
pub(crate) fn delay_4_cycles() {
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

/// Volatile-zero a stack or heap secret buffer so the compiler cannot elide scrubbing.
#[inline]
pub(crate) fn scrub_bytes(buf: &mut [u8]) {
    for b in buf {
        unsafe { core::ptr::write_volatile(b, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// Fixed-size secret byte buffer that volatile-scrubs itself on every exit path (including `?`).
pub(crate) struct SecretBuf<const N: usize>([u8; N]);

impl<const N: usize> SecretBuf<N> {
    pub(crate) const fn zeroed() -> Self {
        Self([0u8; N])
    }

    #[cfg(feature = "wifi-net")]
    pub(crate) const fn new(bytes: [u8; N]) -> Self {
        Self(bytes)
    }
}

impl<const N: usize> core::ops::Deref for SecretBuf<N> {
    type Target = [u8; N];
    fn deref(&self) -> &[u8; N] {
        &self.0
    }
}

impl<const N: usize> core::ops::DerefMut for SecretBuf<N> {
    fn deref_mut(&mut self) -> &mut [u8; N] {
        &mut self.0
    }
}

impl<const N: usize> Drop for SecretBuf<N> {
    fn drop(&mut self) {
        scrub_bytes(&mut self.0);
    }
}

/// RFC 4493 §2.3 GF(2^128) doubling for AES-128-CMAC subkey derivation, in place.
pub(crate) fn cmac_double(block: &mut [u8; 16]) {
    let reduce = block[0] & 0x80 != 0;
    let mut carry = 0;
    for byte in block.iter_mut().rev() {
        let next = *byte >> 7;
        *byte = (*byte << 1) | carry;
        carry = next;
    }
    if reduce {
        block[15] ^= 0x87;
    }
}

/// XOR `mask` into `data`. In place, so neither operand is copied to the stack.
pub(crate) fn xor_in_place(data: &mut [u8], mask: &[u8]) {
    for (byte, mask) in data.iter_mut().zip(mask) {
        *byte ^= mask;
    }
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
            hash: Hash::Sha256,
            buf: SecretBuf::zeroed(),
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

/// Hash function, encoded as `SE_SHA_0` expects it.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Hash {
    Sha256 = 0,
    Sha1 = 2,
}

impl Hash {
    const fn digest_len(self) -> usize {
        match self {
            Self::Sha256 => 32,
            Self::Sha1 => SHA1_LEN,
        }
    }
}

const SHA1_LEN: usize = 20;
/// Block size of both hash functions, and so the HMAC pad size.
const HASH_BLOCK: usize = 64;

/// Hardware SHA-256 / SHA-1 accelerator (`SEC_ENG` SHA0).
pub struct Sha256<'d> {
    _marker: PhantomData<&'d mut SEC_ENG>,
    hash: Hash,
    buf: SecretBuf<HASH_BLOCK>,
    buf_len: usize,
    total_bytes: u64,
    /// The engine holds the state of an earlier block of this message.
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

    fn feed_block(&mut self, block: &[u8; HASH_BLOCK]) -> Result<(), Error> {
        let regs = pac::SEC_ENG;
        Self::wait_idle()?;

        SHA_BLK.write(0, block);
        fence_before_dma();

        regs.se_sha_0_msa().write_value(SHA_BLK.addr());
        regs.se_sha_0_ctrl().modify(|w| {
            w.set_mode(self.hash as u8);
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
        self.start(Hash::Sha256);
    }

    fn start(&mut self, hash: Hash) {
        let regs = pac::SEC_ENG;
        let _ = Self::wait_idle();
        self.hash = hash;
        self.buf_len = 0;
        self.total_bytes = 0;
        self.fed = false;
        regs.se_sha_0_endian().write_value(1); // little-endian output word order
        regs.se_sha_0_ctrl().modify(|w| {
            w.set_mode(hash as u8);
            w.set_mode_ext(0);
            w.set_en(true);
            w.set_hash_sel(false);
            w.set_trig_1t(false);
        });
    }

    fn cleanup_sha(&mut self) {
        pac::SEC_ENG.se_sha_0_ctrl().modify(|w| w.set_en(false));
        SHA_BLK.scrub();
        scrub_bytes(&mut self.buf[..]);
        self.hash = Hash::Sha256;
        self.buf_len = 0;
        self.total_bytes = 0;
        self.fed = false;
    }

    /// Feed arbitrary bytes into the running hash.
    pub fn update(&mut self, mut data: &[u8]) -> Result<(), Error> {
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);

        if self.buf_len > 0 {
            let (head, rest) = data.split_at(data.len().min(HASH_BLOCK - self.buf_len));
            self.buf[self.buf_len..][..head.len()].copy_from_slice(head);
            self.buf_len += head.len();
            data = rest;
            if self.buf_len < HASH_BLOCK {
                return Ok(());
            }
            self.buf_len = 0;
            let mut block = SecretBuf::zeroed();
            block.copy_from_slice(&self.buf[..]);
            self.feed_block(&block)?;
        }

        let (blocks, tail) = data.as_chunks::<HASH_BLOCK>();
        for block in blocks {
            self.feed_block(block)?;
        }
        self.buf[..tail.len()].copy_from_slice(tail);
        self.buf_len = tail.len();
        Ok(())
    }

    /// Pad the message and read the digest.
    fn finalize(&mut self, digest: &mut [u8]) -> Result<(), Error> {
        assert_eq!(digest.len(), self.hash.digest_len());
        let mut block = SecretBuf::<HASH_BLOCK>::zeroed();
        block[..self.buf_len].copy_from_slice(&self.buf[..self.buf_len]);
        block[self.buf_len] = 0x80;
        if self.buf_len >= HASH_BLOCK - 8 {
            self.feed_block(&block)?;
            block.fill(0);
        }
        let bit_len = self.total_bytes.wrapping_mul(8);
        block[HASH_BLOCK - 8..].copy_from_slice(&bit_len.to_be_bytes());
        self.feed_block(&block)?;

        for (i, word) in digest.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *word = pac::SEC_ENG.se_sha_0_hash_l(i).read().to_le_bytes();
        }
        Ok(())
    }

    /// Finalize padding and return the 32-byte SHA-256 digest.
    pub fn finish(&mut self) -> Result<[u8; 32], Error> {
        let mut digest = [0; 32];
        // `update` and `finish` only ever run SHA-256: everything else is one-shot.
        let result = self.finalize(&mut digest);
        self.cleanup_sha();
        result.map(|()| digest)
    }

    /// Hash the concatenation of `parts`, leaving no message bytes in the engine.
    fn hash(&mut self, hash: Hash, parts: &[&[u8]], digest: &mut [u8]) -> Result<(), Error> {
        self.start(hash);
        let result = parts
            .iter()
            .try_for_each(|part| self.update(part))
            .and_then(|()| self.finalize(digest));
        self.cleanup_sha();
        result
    }

    /// RFC 2104 key block: the key itself, or its digest if it is longer than a block.
    fn key_block(
        &mut self,
        hash: Hash,
        key: &[u8],
        block: &mut SecretBuf<HASH_BLOCK>,
    ) -> Result<(), Error> {
        if key.len() > HASH_BLOCK {
            self.hash(hash, &[key], &mut block[..hash.digest_len()])
        } else {
            block[..key.len()].copy_from_slice(key);
            Ok(())
        }
    }

    fn hmac(&mut self, hash: Hash, key: &[u8], data: &[u8], mac: &mut [u8]) -> Result<(), Error> {
        let mut pad = SecretBuf::<HASH_BLOCK>::zeroed();
        self.key_block(hash, key, &mut pad)?;
        xor_in_place(&mut pad[..], &[IPAD; HASH_BLOCK]);
        let mut inner = SecretBuf::<HASH_BLOCK>::zeroed();
        let inner = &mut inner[..hash.digest_len()];
        self.hash(hash, &[&pad[..], data], inner)?;
        xor_in_place(&mut pad[..], &[IPAD ^ OPAD; HASH_BLOCK]);
        self.hash(hash, &[&pad[..], inner], mac)
    }

    /// One-shot hardware SHA-256 digest.
    pub fn digest(&mut self, data: &[u8]) -> Result<[u8; 32], Error> {
        let mut digest = [0; 32];
        self.hash(Hash::Sha256, &[data], &mut digest)?;
        Ok(digest)
    }

    /// One-shot hardware SHA-1 digest.
    pub fn digest_sha1(&mut self, data: &[u8]) -> Result<[u8; 20], Error> {
        let mut digest = [0; 20];
        self.hash(Hash::Sha1, &[data], &mut digest)?;
        Ok(digest)
    }

    /// Hardware-accelerated HMAC-SHA256 (RFC 2104).
    pub fn hmac_sha256(&mut self, key: &[u8], data: &[u8]) -> Result<[u8; 32], Error> {
        let mut mac = [0; 32];
        self.hmac(Hash::Sha256, key, data, &mut mac)?;
        Ok(mac)
    }

    /// Hardware-accelerated HMAC-SHA1 (RFC 2104).
    pub fn hmac_sha1(&mut self, key: &[u8], data: &[u8]) -> Result<[u8; 20], Error> {
        let mut mac = [0; 20];
        self.hmac(Hash::Sha1, key, data, &mut mac)?;
        Ok(mac)
    }

    /// Derive a 32-byte key via PBKDF2-HMAC-SHA1 (e.g. WPA2-PSK PMK, 4096 iterations) using
    /// `SEC_ENG` hardware SHA-1 with precomputed `ipad`/`opad` and 2-block (128 B) DMA bursts.
    ///
    /// # Errors
    /// [`Error::InvalidLength`] if `salt` is longer than 64 bytes.
    pub fn pbkdf2_hmac_sha1(
        &mut self,
        password: &[u8],
        salt: &[u8],
        iterations: u32,
    ) -> Result<[u8; 32], Error> {
        let mut job = Pbkdf2::new(self, password, salt)?;
        job.load_key()?;
        let mut key = SecretBuf::<32>::zeroed();
        for (index, part) in (1..).zip(key.chunks_mut(SHA1_LEN)) {
            job.start_block(index)?;
            job.rounds(iterations.saturating_sub(1))?;
            job.read_block(part);
        }
        Ok(*key)
    }

    /// Async counterpart to [`Sha256::pbkdf2_hmac_sha1`] that yields periodically so other
    /// thread-mode Embassy tasks (such as TrouBLE SMP or `embassy-net`) never starve during
    /// 4,096-round WPA2 key derivation.
    ///
    /// # Errors
    /// [`Error::InvalidLength`] if `salt` is longer than 64 bytes.
    #[cfg(feature = "embassy")]
    pub async fn pbkdf2_hmac_sha1_async(
        &mut self,
        password: &[u8],
        salt: &[u8],
        iterations: u32,
    ) -> Result<[u8; 32], Error> {
        const ROUNDS_PER_POLL: u32 = 64;

        let mut job = Pbkdf2::new(self, password, salt)?;
        job.load_key()?;
        let mut key = SecretBuf::<32>::zeroed();
        for (index, part) in (1..).zip(key.chunks_mut(SHA1_LEN)) {
            job.start_block(index)?;
            let mut left = iterations.saturating_sub(1);
            while left > 0 {
                let batch = left.min(ROUNDS_PER_POLL);
                job.rounds(batch)?;
                left -= batch;
                embassy_futures::yield_now().await;
            }
            job.read_block(part);
        }
        Ok(*key)
    }
}

const IPAD: u8 = 0x36;
const OPAD: u8 = 0x5C;

/// SHA-1 output as the engine returns and accepts it.
type Sha1Words = [u32; SHA1_LEN / 4];

/// A digest that outlives one pass. Scrubbing every intermediate one would dominate PBKDF2.
struct SecretWords(Sha1Words);

impl Drop for SecretWords {
    fn drop(&mut self) {
        scrub_bytes(self.0.as_mut_bytes());
    }
}

/// A two-block SHA-1 message in `SHA_BLK`: a 64-byte HMAC pad, a 20-byte digest and the padding
/// for 84 bytes. PBKDF2 keeps one for each HMAC pass and only rewrites the digest.
#[derive(Clone, Copy)]
enum Pass {
    Inner,
    Outer,
}

impl Pass {
    /// Where the message starts in `SHA_BLK`.
    const fn offset(self) -> usize {
        match self {
            Self::Inner => 0,
            Self::Outer => 2 * HASH_BLOCK,
        }
    }

    fn fill(self, key: &SecretBuf<HASH_BLOCK>) {
        let pad = match self {
            Self::Inner => IPAD,
            Self::Outer => OPAD,
        };
        let mut message = SecretBuf::<{ 2 * HASH_BLOCK }>::zeroed();
        for (byte, key) in message.iter_mut().zip(key.iter()) {
            *byte = key ^ pad;
        }
        message[HASH_BLOCK + SHA1_LEN] = 0x80;
        let bit_len = 8 * (HASH_BLOCK + SHA1_LEN) as u64;
        message[2 * HASH_BLOCK - 8..].copy_from_slice(&bit_len.to_be_bytes());
        SHA_BLK.write(self.offset(), &message[..]);
    }

    /// Replace `digest` with the hash of this pass over it. Working in place matters: returning
    /// the words by value costs more `memcpy` time than the engine takes.
    #[inline]
    fn hash(self, digest: &mut Sha1Words) -> Result<(), Error> {
        SHA_BLK.write_words(self.offset() + HASH_BLOCK, digest);
        fence_before_dma();

        let regs = pac::SEC_ENG;
        regs.se_sha_0_msa()
            .write_value(SHA_BLK.addr() + self.offset() as u32);
        let mut ctrl = pac::sec_eng::regs::SeShaCtrl(0);
        ctrl.set_mode(Hash::Sha1 as u8);
        ctrl.set_en(true);
        ctrl.set_hash_sel(false);
        ctrl.set_msg_len(2);
        regs.se_sha_0_ctrl().write_value(ctrl);
        ctrl.set_trig_1t(true);
        regs.se_sha_0_ctrl().write_value(ctrl);
        Sha256::wait_idle()?;
        for (i, word) in digest.iter_mut().enumerate() {
            *word = regs.se_sha_0_hash_l(i).read();
        }
        Ok(())
    }
}

/// PBKDF2-HMAC-SHA1 in steps, so the caller decides how long to hold the CPU.
///
/// Dropping it, also on cancellation, scrubs the engine and every intermediate value.
struct Pbkdf2<'a, 'd> {
    sha: &'a mut Sha256<'d>,
    password: &'a [u8],
    key: SecretBuf<HASH_BLOCK>,
    /// The salt with room for the block index.
    salt: SecretBuf<{ 64 + 4 }>,
    salt_len: usize,
    /// The latest HMAC output, and the XOR of all of them.
    last: SecretWords,
    sum: SecretWords,
}

impl Drop for Pbkdf2<'_, '_> {
    fn drop(&mut self) {
        self.sha.cleanup_sha();
    }
}

impl<'a, 'd> Pbkdf2<'a, 'd> {
    fn new(sha: &'a mut Sha256<'d>, password: &'a [u8], salt: &[u8]) -> Result<Self, Error> {
        let mut salt_block = SecretBuf::zeroed();
        salt_block[..64]
            .get_mut(..salt.len())
            .ok_or(Error::InvalidLength)?
            .copy_from_slice(salt);
        Ok(Self {
            sha,
            password,
            key: SecretBuf::zeroed(),
            salt: salt_block,
            salt_len: salt.len(),
            last: SecretWords([0; _]),
            sum: SecretWords([0; _]),
        })
    }

    /// Prepare the HMAC key. Separate from [`Self::new`], as moving the job afterwards would
    /// leave an unscrubbed copy of the key behind.
    fn load_key(&mut self) -> Result<(), Error> {
        self.sha.key_block(Hash::Sha1, self.password, &mut self.key)
    }

    /// Compute the first iteration of output block `index`, counted from 1.
    fn start_block(&mut self, index: u32) -> Result<(), Error> {
        self.salt[self.salt_len..][..4].copy_from_slice(&index.to_be_bytes());
        self.sha.hmac(
            Hash::Sha1,
            self.password,
            &self.salt[..self.salt_len + 4],
            self.last.0.as_mut_bytes(),
        )?;
        self.sum.0 = self.last.0;
        Pass::Inner.fill(&self.key);
        Pass::Outer.fill(&self.key);
        pac::SEC_ENG.se_sha_0_endian().write_value(1);
        Ok(())
    }

    fn rounds(&mut self, count: u32) -> Result<(), Error> {
        for _ in 0..count {
            Pass::Inner.hash(&mut self.last.0)?;
            Pass::Outer.hash(&mut self.last.0)?;
            for (sum, word) in self.sum.0.iter_mut().zip(&self.last.0) {
                *sum ^= word;
            }
        }
        Ok(())
    }

    /// Copy the finished block, or its beginning, to `out`.
    fn read_block(&self, out: &mut [u8]) {
        out.copy_from_slice(&self.sum.0.as_bytes()[..out.len()]);
    }
}

/// AES key (128-bit or 256-bit).
#[derive(Clone, Copy)]
pub enum AesKey<'a> {
    Aes128(&'a [u8; 16]),
    Aes256(&'a [u8; 32]),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    Encrypt,
    Decrypt,
}

/// Block cipher mode with exactly the parameters it takes.
#[derive(Clone, Copy)]
enum Cipher<'a> {
    Ecb(Direction),
    Cbc(Direction, &'a [u8; AES_BLOCK]),
    /// Encryption and decryption are the same operation. Takes a partial last block.
    Ctr(&'a [u8; AES_BLOCK]),
}

impl<'a> Cipher<'a> {
    /// `SE_AES_0` block mode.
    const fn mode(self) -> u8 {
        match self {
            Self::Ecb(_) => 0,
            Self::Ctr(_) => 1,
            Self::Cbc(..) => 2,
        }
    }

    const fn iv(self) -> Option<&'a [u8; AES_BLOCK]> {
        match self {
            Self::Ecb(_) => None,
            Self::Cbc(_, iv) | Self::Ctr(iv) => Some(iv),
        }
    }

    fn decrypts(self) -> bool {
        matches!(
            self,
            Self::Ecb(Direction::Decrypt) | Self::Cbc(Direction::Decrypt, _)
        )
    }
}

/// The data of one AES operation.
enum AesData<'a> {
    Copy {
        input: &'a [u8],
        output: &'a mut [u8],
    },
    InPlace(&'a mut [u8]),
    /// Keep only the last output block, as CBC-MAC needs. The others stay on the engine side of
    /// the uncached bus.
    Mac {
        input: &'a [u8],
        last: &'a mut SecretBuf<AES_BLOCK>,
    },
}

impl AesData<'_> {
    fn input(&self) -> &[u8] {
        match self {
            Self::Copy { input, .. } | Self::Mac { input, .. } => input,
            Self::InPlace(data) => data,
        }
    }
}

const AES_BLOCK: usize = 16;
/// Bytes per engine run, the size of `AES_IN` and `AES_OUT`.
const AES_RUN: usize = 256;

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

    /// Run whole blocks through the engine. CTR also takes a partial last block.
    fn run(&mut self, cipher: Cipher<'_>, key: AesKey<'_>, data: AesData<'_>) -> Result<(), Error> {
        let len = data.input().len();
        if matches!(&data, AesData::Copy { output, .. } if output.len() != len)
            || (!matches!(cipher, Cipher::Ctr(_)) && !len.is_multiple_of(AES_BLOCK))
        {
            return Err(Error::InvalidLength);
        }
        if len == 0 {
            return Ok(());
        }

        Self::wait_idle()?;
        // Leave no key, IV or data behind on any path.
        let _scrub = OnDrop::new(|| {
            let regs = pac::SEC_ENG;
            regs.se_aes_0_ctrl().modify(|w| {
                w.set_trig_1t(false);
                w.set_en(false);
            });
            for i in 0..8 {
                regs.se_aes_0_key(i).write_value(0);
            }
            for i in 0..4 {
                regs.se_aes_0_iv(i).write_value(0);
            }
            AES_IN.scrub();
            AES_OUT.scrub();
        });
        Self::load_key(cipher, key);
        Self::run_loaded(cipher, data)
    }

    fn load_key(cipher: Cipher<'_>, key: AesKey<'_>) {
        let regs = pac::SEC_ENG;
        // Standard big-endian byte order for key/IV/data (matches bflb_sec_aes.c CONFIG_BFLB_AES_USE_BE).
        regs.se_aes_0_endian().write_value(0x1f);
        let (key_mode, key): (u8, &[u8]) = match key {
            AesKey::Aes128(key) => (0, key),
            AesKey::Aes256(key) => (1, key),
        };
        regs.se_aes_0_ctrl().modify(|w| {
            w.set_en(true);
            w.set_trig_1t(false);
            w.set_hw_key_en(false);
            w.set_mode(key_mode);
            w.set_block_mode(cipher.mode());
            w.set_dec_key_sel(matches!(cipher, Cipher::Ctr(_))); // CTR uses encrypt key schedule
        });
        for (i, word) in key.as_chunks().0.iter().enumerate() {
            regs.se_aes_0_key(i).write_value(u32::from_le_bytes(*word));
        }
        for (i, word) in cipher
            .iv()
            .into_iter()
            .flat_map(|iv| iv.as_chunks().0)
            .enumerate()
        {
            regs.se_aes_0_iv(i).write_value(u32::from_le_bytes(*word));
        }
    }

    fn run_loaded(cipher: Cipher<'_>, mut data: AesData<'_>) -> Result<(), Error> {
        let regs = pac::SEC_ENG;
        let len = data.input().len();
        for start in (0..len).step_by(AES_RUN) {
            let range = start..len.min(start + AES_RUN);
            let (blocks, tail) = data.input()[range.clone()].as_chunks::<AES_BLOCK>();
            AES_IN.write(0, blocks.as_flattened());
            if !tail.is_empty() {
                let mut last = SecretBuf::<AES_BLOCK>::zeroed();
                last[..tail.len()].copy_from_slice(tail);
                AES_IN.write(size_of_val(blocks), &last[..]);
            }
            fence_before_dma();

            regs.se_aes_0_ctrl().modify(|w| {
                w.set_trig_1t(false);
                // Later runs chain from the engine's own IV state.
                w.set_iv_sel(!(cipher.iv().is_some() && start == 0));
                w.set_dec_en(cipher.decrypts());
                w.set_msg_len(range.len().div_ceil(AES_BLOCK) as u16);
                w.set_int_clr_1t(true);
            });
            regs.se_aes_0_msa().write_value(AES_IN.addr());
            regs.se_aes_0_mda().write_value(AES_OUT.addr());
            regs.se_aes_0_ctrl().modify(|w| w.set_trig_1t(true));
            Self::wait_idle()?;
            regs.se_aes_0_ctrl().modify(|w| w.set_trig_1t(false));
            fence_after_dma();

            match &mut data {
                AesData::Copy { output, .. } => AES_OUT.read(0, &mut output[range]),
                AesData::InPlace(data) => AES_OUT.read(0, &mut data[range]),
                AesData::Mac { last, .. } if range.end == len => {
                    AES_OUT.read(range.len() - AES_BLOCK, &mut last[..])
                }
                AesData::Mac { .. } => (),
            }
        }
        Ok(())
    }

    /// AES-ECB encrypt (`input.len() == output.len()`, multiple of 16 bytes).
    pub fn encrypt_ecb(
        &mut self,
        key: AesKey<'_>,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), Error> {
        self.run(
            Cipher::Ecb(Direction::Encrypt),
            key,
            AesData::Copy { input, output },
        )
    }

    /// AES-ECB decrypt (`input.len() == output.len()`, multiple of 16 bytes).
    pub fn decrypt_ecb(
        &mut self,
        key: AesKey<'_>,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), Error> {
        self.run(
            Cipher::Ecb(Direction::Decrypt),
            key,
            AesData::Copy { input, output },
        )
    }

    /// AES-CBC encrypt (`input.len() == output.len()`, multiple of 16 bytes).
    pub fn encrypt_cbc(
        &mut self,
        key: AesKey<'_>,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), Error> {
        self.run(
            Cipher::Cbc(Direction::Encrypt, iv),
            key,
            AesData::Copy { input, output },
        )
    }

    /// AES-CBC decrypt (`input.len() == output.len()`, multiple of 16 bytes).
    pub fn decrypt_cbc(
        &mut self,
        key: AesKey<'_>,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), Error> {
        self.run(
            Cipher::Cbc(Direction::Decrypt, iv),
            key,
            AesData::Copy { input, output },
        )
    }

    /// AES-CTR encrypt/decrypt (`input.len() == output.len()`, any length).
    pub fn apply_ctr(
        &mut self,
        key: AesKey<'_>,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), Error> {
        self.run(Cipher::Ctr(iv), key, AesData::Copy { input, output })
    }

    fn ctr_in_place(
        &mut self,
        key: AesKey<'_>,
        counter: &[u8; AES_BLOCK],
        data: &mut [u8],
    ) -> Result<(), Error> {
        self.run(Cipher::Ctr(counter), key, AesData::InPlace(data))
    }

    /// Continue a CBC-MAC over whole blocks.
    fn cbc_mac(
        &mut self,
        key: &[u8; 16],
        mac: &mut SecretBuf<AES_BLOCK>,
        blocks: &[u8],
    ) -> Result<(), Error> {
        let mut iv = SecretBuf::zeroed();
        iv.copy_from_slice(&mac[..]);
        self.run(
            Cipher::Cbc(Direction::Encrypt, &iv),
            AesKey::Aes128(key),
            AesData::Mac {
                input: blocks,
                last: mac,
            },
        )
    }

    /// RFC 3610 CBC-MAC (`L=2`) for an `M`-byte tag, before encryption.
    fn ccm_mac<const M: usize>(
        &mut self,
        key: &[u8; 16],
        nonce: &[u8; 13],
        aad: &[u8],
        plaintext: &[u8],
        mac: &mut SecretBuf<AES_BLOCK>,
    ) -> Result<(), Error> {
        // B_0, then the length-prefixed AAD padded to whole blocks.
        let mut header = [0u8; 3 * AES_BLOCK];
        let plain_len = u16::try_from(plaintext.len()).map_err(|_| Error::InvalidLength)?;
        let aad_end = 18 + aad.len();
        if aad.is_empty() || aad_end > header.len() {
            return Err(Error::InvalidLength);
        }
        // Flags: Adata | M' = (M - 2) / 2 | L' = L - 1.
        header[0] = 0x40 | (((M as u8 - 2) / 2) << 3) | 1;
        header[1..14].copy_from_slice(nonce);
        header[14..16].copy_from_slice(&plain_len.to_be_bytes());
        header[16..18].copy_from_slice(&(aad.len() as u16).to_be_bytes());
        header[18..aad_end].copy_from_slice(aad);

        self.cbc_mac(key, mac, &header[..aad_end.next_multiple_of(AES_BLOCK)])?;
        let (blocks, tail) = plaintext.as_chunks::<AES_BLOCK>();
        self.cbc_mac(key, mac, blocks.as_flattened())?;
        if !tail.is_empty() {
            let mut last = SecretBuf::<AES_BLOCK>::zeroed();
            last[..tail.len()].copy_from_slice(tail);
            self.cbc_mac(key, mac, &last[..])?;
        }
        Ok(())
    }

    /// Apply the CCM keystream to `payload`, and its first block `S_0` to the tag.
    fn ccm_ctr(
        &mut self,
        key: &[u8; 16],
        nonce: &[u8; 13],
        payload: &mut [u8],
        tag: &mut SecretBuf<AES_BLOCK>,
    ) -> Result<(), Error> {
        let key = AesKey::Aes128(key);
        let mut counter = [0u8; AES_BLOCK];
        counter[0] = 1; // L' = L - 1
        counter[1..14].copy_from_slice(nonce);
        self.ctr_in_place(key, &counter, &mut tag[..])?;
        counter[15] = 1;
        self.ctr_in_place(key, &counter, payload)
    }

    fn ccm_encrypt<const M: usize>(
        &mut self,
        key: &[u8; 16],
        nonce: &[u8; 13],
        aad: &[u8],
        payload: &mut [u8],
    ) -> Result<[u8; M], Error> {
        let mut tag = SecretBuf::zeroed();
        self.ccm_mac::<M>(key, nonce, aad, payload, &mut tag)?;
        self.ccm_ctr(key, nonce, payload, &mut tag)?;
        Ok(core::array::from_fn(|i| tag[i]))
    }

    fn ccm_decrypt<const M: usize>(
        &mut self,
        key: &[u8; 16],
        nonce: &[u8; 13],
        aad: &[u8],
        payload: &mut [u8],
        tag: &[u8; M],
    ) -> Result<bool, Error> {
        // Unmask the received tag along with the payload, then compare it with the MAC.
        let mut received = SecretBuf::<AES_BLOCK>::zeroed();
        received[..M].copy_from_slice(tag);
        let mut expected = SecretBuf::zeroed();
        let result = self
            .ccm_ctr(key, nonce, payload, &mut received)
            .and_then(|()| self.ccm_mac::<M>(key, nonce, aad, payload, &mut expected))
            .map(|()| bool::from(expected[..M].ct_eq(&received[..M])));
        // Never hand out plaintext that was not authenticated, whatever the reason.
        if !matches!(result, Ok(true)) {
            scrub_bytes(payload);
        }
        result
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
        self.ccm_encrypt(key, nonce, aad, payload)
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
        self.ccm_decrypt(key, nonce, aad, payload, tag)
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
        self.ccm_encrypt(key, nonce, aad, payload)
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
        self.ccm_decrypt(key, nonce, aad, payload, tag)
    }

    /// Hardware-accelerated RFC 4493 AES-128-CMAC (`SEC_ENG` AES0).
    pub fn cmac_128(&mut self, key: &[u8; 16], data: &[u8]) -> Result<[u8; 16], Error> {
        let mut subkey = SecretBuf::<AES_BLOCK>::zeroed();
        self.encrypt_ecb(AesKey::Aes128(key), &[0; AES_BLOCK], &mut subkey[..])?;
        cmac_double(&mut subkey); // K1

        // The last block is always handled apart, even when it is full or the message is empty.
        let split = data.len().saturating_sub(1) / AES_BLOCK * AES_BLOCK;
        let (blocks, tail) = data.split_at(split);
        let mut last = SecretBuf::<AES_BLOCK>::zeroed();
        last[..tail.len()].copy_from_slice(tail);
        if tail.len() < AES_BLOCK {
            last[tail.len()] = 0x80;
            cmac_double(&mut subkey); // K2
        }
        xor_in_place(&mut last[..], &subkey[..]);

        let mut mac = SecretBuf::zeroed();
        self.cbc_mac(key, &mut mac, blocks)?;
        self.cbc_mac(key, &mut mac, &last[..])?;
        Ok(*mac)
    }

    /// GHASH up to one buffer of whole blocks, continuing from the result in `GMAC_LINK`.
    fn ghash_blocks(data: &[u8]) -> Result<(), Error> {
        let (blocks, tail) = data.as_chunks::<AES_BLOCK>();
        GMAC_BUF.write(0, blocks.as_flattened());
        if !tail.is_empty() {
            let mut last = [0u8; AES_BLOCK];
            last[..tail.len()].copy_from_slice(tail);
            GMAC_BUF.write(size_of_val(blocks), &last);
        }
        let count = data.len().div_ceil(AES_BLOCK) as u32;
        GMAC_LINK.write(
            0,
            GmacSource {
                control: count << 16,
                address: GMAC_BUF.addr(),
            }
            .as_bytes(),
        );
        fence_before_dma();

        let regs = pac::SEC_ENG;
        regs.se_gmac_0_lca().write_value(GMAC_LINK.addr());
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
        let _scrub = OnDrop::new(|| {
            pac::SEC_ENG.se_gmac_0_ctrl_0().modify(|w| w.set_en(false));
            GMAC_LINK.scrub();
            GMAC_BUF.scrub();
        });

        let mut hash_key = SecretBuf::<AES_BLOCK>::zeroed();
        for (to, from) in hash_key.iter_mut().zip(h.iter().rev()) {
            *to = *from;
        }
        GMAC_LINK.write(offset_of!(GmacLink, hash_key), &hash_key[..]);
        GMAC_LINK.write(offset_of!(GmacLink, result), &[0; AES_BLOCK]);

        let lengths = [aad, ct].map(|part| (part.len() as u64 * 8).to_be_bytes());
        for part in [aad, ct, lengths.as_flattened()] {
            part.chunks(AES_RUN).try_for_each(Self::ghash_blocks)?;
        }
        let mut hash = [0; AES_BLOCK];
        GMAC_LINK.read(offset_of!(GmacLink, result), &mut hash);
        Ok(hash)
    }

    /// Apply the GCM keystream to `payload`. Its counter starts at 2.
    fn gcm_ctr(
        &mut self,
        key: AesKey<'_>,
        nonce: &[u8; 12],
        payload: &mut [u8],
    ) -> Result<(), Error> {
        self.ctr_in_place(key, &gcm_counter(nonce, 2), payload)
    }

    /// The GCM tag over `aad` and the ciphertext.
    fn gcm_tag(
        &mut self,
        key: AesKey<'_>,
        nonce: &[u8; 12],
        aad: &[u8],
        ciphertext: &[u8],
    ) -> Result<[u8; 16], Error> {
        let mut h = SecretBuf::<AES_BLOCK>::zeroed();
        self.encrypt_ecb(key, &[0; AES_BLOCK], &mut h[..])?;
        let mut mask = SecretBuf::<AES_BLOCK>::zeroed();
        self.encrypt_ecb(key, &gcm_counter(nonce, 1), &mut mask[..])?;
        let mut tag = self.ghash(&h, aad, ciphertext)?;
        xor_in_place(&mut tag, &mask[..]);
        Ok(tag)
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
        self.gcm_ctr(key, nonce, payload)?;
        self.gcm_tag(key, nonce, aad, payload)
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
        let expected = self.gcm_tag(key, nonce, aad, payload)?;
        if !bool::from(expected.ct_eq(tag)) {
            scrub_bytes(payload);
            return Ok(false);
        }
        self.gcm_ctr(key, nonce, payload)?;
        Ok(true)
    }
}

fn gcm_counter(nonce: &[u8; 12], count: u32) -> [u8; AES_BLOCK] {
    let mut counter = [0u8; AES_BLOCK];
    counter[..12].copy_from_slice(nonce);
    counter[12..].copy_from_slice(&count.to_be_bytes());
    counter
}

/// Where `SE_GMAC_0` reads its input.
#[repr(C)]
#[derive(IntoBytes, Immutable)]
struct GmacSource {
    /// Block count in the upper half.
    control: u32,
    address: u32,
}

/// `SE_GMAC_0` link descriptor. Written field by field, so `H` never sits on the stack.
#[repr(C)]
struct GmacLink {
    source: GmacSource,
    /// `H` in reversed byte order.
    hash_key: [u8; 16],
    /// Running GHASH. The engine continues from here on the next trigger.
    result: [u8; 16],
}

// ===========================================================================
// Shared `SEC_ENG` singleton hub (usable simultaneously by Wi-Fi, BLE, and embassy-crypto)
// ===========================================================================

static SHARED_AES: Mutex<CriticalSectionRawMutex, RefCell<Option<Aes<'static>>>> =
    Mutex::new(RefCell::new(None));
static SHARED_TRNG: Mutex<CriticalSectionRawMutex, RefCell<Option<Trng<'static>>>> =
    Mutex::new(RefCell::new(None));

#[repr(u8)]
enum SlotState {
    Empty = 0,
    Installing = 1,
    Idle = 2,
    Busy = 3,
}

struct SlotGuard<'a>(&'a AtomicU8);

impl Drop for SlotGuard<'_> {
    fn drop(&mut self) {
        self.0.store(SlotState::Idle as u8, Ordering::Release);
    }
}

struct SharedInterruptibleSlot<T> {
    state: AtomicU8,
    inner: UnsafeCell<Option<T>>,
}

// Safety: `inner` is written once during `Empty -> Installing -> Idle`, and subsequently accessed
// exclusively while `state` is `Busy` via `Idle -> Busy` Acquire CAS.
unsafe impl<T: Send> Sync for SharedInterruptibleSlot<T> {}

impl<T> SharedInterruptibleSlot<T> {
    const fn new() -> Self {
        Self {
            state: AtomicU8::new(SlotState::Empty as u8),
            inner: UnsafeCell::new(None),
        }
    }

    fn install(&self, value: T) {
        assert!(
            self.state
                .compare_exchange(
                    SlotState::Empty as u8,
                    SlotState::Installing as u8,
                    Ordering::AcqRel,
                    Ordering::Acquire
                )
                .is_ok(),
            "crypto::install_shared called twice"
        );
        // Safety: only the caller that transitioned `Empty -> Installing` may write `self.inner`.
        unsafe {
            *self.inner.get() = Some(value);
        }
        self.state.store(SlotState::Idle as u8, Ordering::Release);
    }

    fn with<R>(&self, f: impl FnOnce(&mut T) -> Result<R, Error>) -> Result<R, Error> {
        match self.state.compare_exchange(
            SlotState::Idle as u8,
            SlotState::Busy as u8,
            Ordering::Acquire,
            Ordering::Acquire,
        ) {
            Ok(_) => {
                let _guard = SlotGuard(&self.state);
                // Safety: `Idle -> Busy` grants exclusive access until `_guard` drops.
                let engine = unsafe { (*self.inner.get()).as_mut().unwrap() };
                f(engine)
            }
            Err(cur) if cur == SlotState::Busy as u8 => Err(Error::Busy),
            Err(_) => panic!("crypto::install_shared must be called before use"),
        }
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
