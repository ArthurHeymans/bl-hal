//! `embassy-crypto` hardware driver implementations backed by the shared BL616/BL618 `SEC_ENG`.
//!
//! Call [`install`] (or [`crate::crypto::install_shared`]) once with [`CryptoParts`] from
//! [`crate::crypto::split`] before invoking any `embassy-crypto` API (such as `trouble-host`
//! security). All `SEC_ENG` sub-blocks are owned by the shared hub in [`crate::crypto`],
//! allowing `embassy-crypto`, BLE HCI, and Wi-Fi to share hardware crypto safely.

use embassy_crypto::driver::{
    Aes128Cmac, Aes128Ecb, Aes128Gcm, Aes256Gcm, Error, InOutBuf, P256Ecdh, P256Point, P256Scalar,
    Rng,
};

use crate::crypto::{
    AesKey, CryptoParts, Error as CryptoError, cmac_dbl, install_shared, scrub_bytes, with_aes,
    with_pka, with_trng,
};
use crate::pka::ct_is_valid_p256_scalar;

const HW_RETRY_LIMIT: usize = 3;

/// Install the sole owned `SEC_ENG` [`CryptoParts`] for `embassy-crypto` and shared HAL users.
///
/// Alias for [`crate::crypto::install_shared`].
///
/// # Panics
/// Panics if called more than once.
pub fn install(parts: CryptoParts<'static>) {
    install_shared(parts);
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

fn map_pka_err(err: CryptoError) -> Error {
    match err {
        CryptoError::InvalidLength => Error::InvalidKey,
        CryptoError::Timeout | CryptoError::Busy => Error::HardwareError,
    }
}

impl P256Ecdh for BlP256Ecdh {
    fn public_key(k: &P256Scalar) -> Result<P256Point, Error> {
        if !ct_is_valid_p256_scalar(&k.0) {
            return Err(Error::InvalidKey);
        }
        let (x, y) = with_pka(|pka| pka.p256_public_key(&k.0)).map_err(map_pka_err)?;
        Ok(P256Point { x, y })
    }

    fn shared_secret(k: &P256Scalar, peer: &P256Point) -> Result<[u8; 32], Error> {
        if !ct_is_valid_p256_scalar(&k.0) {
            return Err(Error::InvalidKey);
        }
        with_pka(|pka| pka.p256_shared_secret(&k.0, &peer.x, &peer.y)).map_err(map_pka_err)
    }
}

embassy_crypto::p256_ecdh_impl!(BlP256Ecdh);

/// Hardware `SE_AES_0` + `SE_GMAC_0` implementation of [`Aes128Gcm`].
pub struct BlAes128Gcm;

#[derive(Clone)]
pub struct Aes128GcmCtx {
    key: [u8; 16],
}

impl Drop for Aes128GcmCtx {
    fn drop(&mut self) {
        scrub_bytes(&mut self.key);
    }
}

impl Aes128Gcm for BlAes128Gcm {
    type Context = Aes128GcmCtx;

    fn init(key: &[u8; 16]) -> Self::Context {
        Aes128GcmCtx { key: *key }
    }

    fn encrypt(
        ctx: &Self::Context,
        nonce: &[u8; 12],
        aad: &[u8],
        buffer: InOutBuf<'_, '_, u8>,
        tag: &mut [u8; 16],
    ) -> Result<(), Error> {
        let out = buffer.into_out_with_copied_in();
        let t = with_aes(|aes| aes.encrypt_gcm(AesKey::Aes128(&ctx.key), nonce, aad, out))
            .map_err(|_| Error::HardwareError)?;
        *tag = t;
        Ok(())
    }

    fn decrypt(
        ctx: &Self::Context,
        nonce: &[u8; 12],
        aad: &[u8],
        buffer: InOutBuf<'_, '_, u8>,
        tag: &[u8; 16],
    ) -> Result<(), Error> {
        let out = buffer.into_out_with_copied_in();
        let ok = with_aes(|aes| aes.decrypt_gcm(AesKey::Aes128(&ctx.key), nonce, aad, out, tag))
            .map_err(|_| Error::HardwareError)?;
        if ok {
            Ok(())
        } else {
            Err(Error::InvalidSignature)
        }
    }
}

embassy_crypto::aes128_gcm_impl!(BlAes128Gcm);

/// Hardware `SE_AES_0` + `SE_GMAC_0` implementation of [`Aes256Gcm`].
pub struct BlAes256Gcm;

#[derive(Clone)]
pub struct Aes256GcmCtx {
    key: [u8; 32],
}

impl Drop for Aes256GcmCtx {
    fn drop(&mut self) {
        scrub_bytes(&mut self.key);
    }
}

impl Aes256Gcm for BlAes256Gcm {
    type Context = Aes256GcmCtx;

    fn init(key: &[u8; 32]) -> Self::Context {
        Aes256GcmCtx { key: *key }
    }

    fn encrypt(
        ctx: &Self::Context,
        nonce: &[u8; 12],
        aad: &[u8],
        buffer: InOutBuf<'_, '_, u8>,
        tag: &mut [u8; 16],
    ) -> Result<(), Error> {
        let out = buffer.into_out_with_copied_in();
        let t = with_aes(|aes| aes.encrypt_gcm(AesKey::Aes256(&ctx.key), nonce, aad, out))
            .map_err(|_| Error::HardwareError)?;
        *tag = t;
        Ok(())
    }

    fn decrypt(
        ctx: &Self::Context,
        nonce: &[u8; 12],
        aad: &[u8],
        buffer: InOutBuf<'_, '_, u8>,
        tag: &[u8; 16],
    ) -> Result<(), Error> {
        let out = buffer.into_out_with_copied_in();
        let ok = with_aes(|aes| aes.decrypt_gcm(AesKey::Aes256(&ctx.key), nonce, aad, out, tag))
            .map_err(|_| Error::HardwareError)?;
        if ok {
            Ok(())
        } else {
            Err(Error::InvalidSignature)
        }
    }
}

embassy_crypto::aes256_gcm_impl!(BlAes256Gcm);
