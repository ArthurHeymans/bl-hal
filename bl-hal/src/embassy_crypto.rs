//! `embassy-crypto` hardware driver implementations backed by an owned BL616/BL618 `SEC_ENG`.
//!
//! Call [`install`] once with [`CryptoParts`] from [`crate::crypto::split`] before invoking any
//! `embassy-crypto` API (such as `trouble-host` security). This gives `embassy-crypto` sole
//! ownership of the `SEC_ENG` sub-blocks so no peripheral or DMA scratch buffer is ever aliased.
//!
//! `SE_PKA_0` (`0x2000_4300`) is physically independent of `SE_AES_0` (`0x2000_4100`) and
//! `SE_TRNG_0` (`0x2000_4200`), so `P256Ecdh` acquires an interrupt-enabling atomic lock while
//! short 16-byte AES-ECB blocks and TRNG reads serialize through a `CriticalSectionRawMutex`.
//! Callers such as BLE HCI can borrow the same owned `Aes`/`Trng` engines via [`with_aes`] and
//! [`with_trng`].

use core::cell::{RefCell, UnsafeCell};
use core::sync::atomic::{AtomicBool, Ordering};

use embassy_crypto::driver::{
    Aes128Cmac, Aes128Ecb, Error, InOutBuf, P256Ecdh, P256Point, P256Scalar, Rng,
};
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;

use crate::crypto::{Aes, AesKey, CryptoParts, Error as CryptoError, cmac_dbl, scrub_bytes};
use crate::pka::{Pka, ct_is_valid_p256_scalar};
use crate::trng::Trng;

const HW_RETRY_LIMIT: usize = 3;

struct OwnedAesTrng {
    aes: Aes<'static>,
    trng: Trng<'static>,
}

static AES_TRNG: Mutex<CriticalSectionRawMutex, RefCell<Option<OwnedAesTrng>>> =
    Mutex::new(RefCell::new(None));

struct PkaSlot {
    installed: AtomicBool,
    busy: AtomicBool,
    inner: UnsafeCell<Option<Pka<'static>>>,
}

// Safety: `inner` is written once in `install()` before `installed` is published with Release,
// and subsequently only accessed exclusively while `busy` is held via Acquire/Release CAS.
unsafe impl Sync for PkaSlot {}

static PKA_SLOT: PkaSlot = PkaSlot {
    installed: AtomicBool::new(false),
    busy: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

/// Install the sole owned `SEC_ENG` [`CryptoParts`] for `embassy-crypto` and shared HAL users.
///
/// # Panics
/// Panics if called more than once.
pub fn install(parts: CryptoParts<'static>) {
    AES_TRNG.lock(|cell| {
        let mut guard = cell.borrow_mut();
        assert!(guard.is_none(), "embassy_crypto::install called twice");
        *guard = Some(OwnedAesTrng {
            aes: parts.aes,
            trng: parts.trng,
        });
    });
    assert!(
        !PKA_SLOT.installed.load(Ordering::Acquire),
        "embassy_crypto::install called twice"
    );
    // Safety: `installed` is false, so no reader can access `PKA_SLOT.inner`.
    unsafe {
        *PKA_SLOT.inner.get() = Some(parts.pka);
    }
    PKA_SLOT.installed.store(true, Ordering::Release);
}

/// Borrow the installed hardware [`Aes`] engine inside a critical section.
///
/// # Panics
/// Panics if [`install`] has not been called.
pub fn with_aes<R>(f: impl FnOnce(&mut Aes<'static>) -> R) -> R {
    AES_TRNG.lock(|cell| {
        let mut guard = cell.borrow_mut();
        let owned = guard
            .as_mut()
            .expect("embassy_crypto::install must be called before use");
        f(&mut owned.aes)
    })
}

/// Borrow the installed hardware [`Trng`] engine inside a critical section.
///
/// # Panics
/// Panics if [`install`] has not been called.
pub fn with_trng<R>(f: impl FnOnce(&mut Trng<'static>) -> R) -> R {
    AES_TRNG.lock(|cell| {
        let mut guard = cell.borrow_mut();
        let owned = guard
            .as_mut()
            .expect("embassy_crypto::install must be called before use");
        f(&mut owned.trng)
    })
}

fn aes128_ecb_block(key: &[u8; 16], input: &[u8; 16], output: &mut [u8; 16], decrypt: bool) {
    with_aes(|aes| {
        for _ in 0..HW_RETRY_LIMIT {
            let res = if decrypt {
                aes.decrypt_ecb(AesKey::Aes128(key), input, output)
            } else {
                aes.encrypt_ecb(AesKey::Aes128(key), input, output)
            };
            if res.is_ok() {
                return;
            }
        }
        panic!("SEC_ENG AES-128 hardware failure");
    });
}

/// Hardware `SE_TRNG_0` implementation of [`Rng`].
pub struct BlRng;

impl Rng for BlRng {
    fn fill_bytes(buf: &mut [u8]) {
        if buf.is_empty() {
            return;
        }
        with_trng(|trng| {
            for _ in 0..HW_RETRY_LIMIT {
                if trng.fill_bytes(buf).is_ok() {
                    return;
                }
            }
            panic!("SEC_ENG TRNG hardware failure");
        });
    }
}

embassy_crypto::rng_impl!(BlRng);

/// Opaque AES-128-ECB context storing only the 16-byte key.
#[derive(Clone)]
pub struct BlAes128EcbCtx {
    key: [u8; 16],
}

impl Drop for BlAes128EcbCtx {
    fn drop(&mut self) {
        scrub_bytes(&mut self.key);
    }
}

/// Hardware `SE_AES_0` implementation of [`Aes128Ecb`].
pub struct BlAes128Ecb;

impl Aes128Ecb for BlAes128Ecb {
    type Context = BlAes128EcbCtx;

    fn init(key: &[u8; 16]) -> Self::Context {
        BlAes128EcbCtx { key: *key }
    }

    fn encrypt_blocks(ctx: &Self::Context, blocks: InOutBuf<'_, '_, u8>) {
        let out = blocks.into_out_with_copied_in();
        for chunk in out.as_chunks_mut::<16>().0 {
            let inp = *chunk;
            aes128_ecb_block(&ctx.key, &inp, chunk, false);
        }
    }

    fn decrypt_blocks(ctx: &Self::Context, blocks: InOutBuf<'_, '_, u8>) {
        let out = blocks.into_out_with_copied_in();
        for chunk in out.as_chunks_mut::<16>().0 {
            let inp = *chunk;
            aes128_ecb_block(&ctx.key, &inp, chunk, true);
        }
    }
}

embassy_crypto::aes128_ecb_impl!(BlAes128Ecb);

/// Streaming RFC 4493 AES-128-CMAC context backed by `SE_AES_0`.
#[derive(Clone)]
pub struct BlAes128CmacCtx {
    key: [u8; 16],
    state: [u8; 16],
    buf: [u8; 16],
    buf_len: u8,
}

impl Drop for BlAes128CmacCtx {
    fn drop(&mut self) {
        scrub_bytes(&mut self.key);
        scrub_bytes(&mut self.state);
        scrub_bytes(&mut self.buf);
    }
}

/// Hardware `SE_AES_0` implementation of [`Aes128Cmac`].
pub struct BlAes128Cmac;

impl Aes128Cmac for BlAes128Cmac {
    type Context = BlAes128CmacCtx;

    fn init(key: &[u8; 16]) -> Self::Context {
        BlAes128CmacCtx {
            key: *key,
            state: [0; 16],
            buf: [0; 16],
            buf_len: 0,
        }
    }

    fn update(ctx: &mut Self::Context, data: &[u8]) {
        for &b in data {
            if ctx.buf_len == 16 {
                for i in 0..16 {
                    ctx.state[i] ^= ctx.buf[i];
                }
                let block = ctx.state;
                aes128_ecb_block(&ctx.key, &block, &mut ctx.state, false);
                ctx.buf_len = 0;
            }
            ctx.buf[usize::from(ctx.buf_len)] = b;
            ctx.buf_len += 1;
        }
    }

    fn finalize(ctx: Self::Context, out: &mut [u8; 16]) {
        let mut l = [0u8; 16];
        aes128_ecb_block(&ctx.key, &[0u8; 16], &mut l, false);
        let mut k1 = cmac_dbl(&l);
        let mut k2 = cmac_dbl(&k1);
        scrub_bytes(&mut l);

        let mut last = [0u8; 16];
        if ctx.buf_len == 16 {
            for i in 0..16 {
                last[i] = ctx.buf[i] ^ k1[i] ^ ctx.state[i];
            }
        } else {
            let n = usize::from(ctx.buf_len);
            last[..n].copy_from_slice(&ctx.buf[..n]);
            last[n] = 0x80;
            for i in 0..16 {
                last[i] ^= k2[i] ^ ctx.state[i];
            }
        }
        scrub_bytes(&mut k1);
        scrub_bytes(&mut k2);
        aes128_ecb_block(&ctx.key, &last, out, false);
        scrub_bytes(&mut last);
    }

    fn reset(ctx: &mut Self::Context) {
        scrub_bytes(&mut ctx.state);
        scrub_bytes(&mut ctx.buf);
        ctx.buf_len = 0;
    }
}

embassy_crypto::aes128_cmac_impl!(BlAes128Cmac);

/// Hardware `SE_PKA_0` implementation of [`P256Ecdh`].
pub struct BlP256Ecdh;

fn with_pka<R>(f: impl FnOnce(&mut Pka<'static>) -> Result<R, CryptoError>) -> Result<R, Error> {
    if !PKA_SLOT.installed.load(Ordering::Acquire) {
        panic!("embassy_crypto::install must be called before use");
    }
    if PKA_SLOT
        .busy
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return Err(Error::HardwareError);
    }
    let res = {
        // Safety: `installed` is true and `busy` CAS gives us exclusive access.
        let pka = unsafe { (*PKA_SLOT.inner.get()).as_mut().unwrap() };
        f(pka)
    };
    PKA_SLOT.busy.store(false, Ordering::Release);
    match res {
        Ok(v) => Ok(v),
        Err(CryptoError::InvalidLength) => Err(Error::InvalidKey),
        Err(CryptoError::Timeout) => Err(Error::HardwareError),
    }
}

impl P256Ecdh for BlP256Ecdh {
    fn public_key(k: &P256Scalar) -> Result<P256Point, Error> {
        if !ct_is_valid_p256_scalar(&k.0) {
            return Err(Error::InvalidKey);
        }
        let (x, y) = with_pka(|pka| pka.p256_public_key(&k.0))?;
        Ok(P256Point { x, y })
    }

    fn shared_secret(k: &P256Scalar, peer: &P256Point) -> Result<[u8; 32], Error> {
        if !ct_is_valid_p256_scalar(&k.0) {
            return Err(Error::InvalidKey);
        }
        with_pka(|pka| pka.p256_shared_secret(&k.0, &peer.x, &peer.y))
    }
}

embassy_crypto::p256_ecdh_impl!(BlP256Ecdh);
