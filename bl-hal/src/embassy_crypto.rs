//! `embassy-crypto` hardware driver implementations backed by BL616/BL618 `SEC_ENG`.
//!
//! Enabling the `embassy-crypto` feature registers the global `unitrait` drivers for:
//! - [`embassy_crypto::driver::Rng`] via `SE_TRNG_0`
//! - [`embassy_crypto::driver::Aes128Ecb`] via `SE_AES_0`
//! - [`embassy_crypto::driver::Aes128Cmac`] via `SE_AES_0`
//! - [`embassy_crypto::driver::P256Ecdh`] via `SE_PKA_0`
//!
//! `SE_PKA_0` (`0x2000_4300`) is physically independent of `SE_AES_0` (`0x2000_4100`) and
//! `SE_TRNG_0` (`0x2000_4200`), so P-256 ECDH runs with interrupts enabled while short
//! 16-byte AES-ECB blocks and TRNG reads are serialized with a brief `critical_section`.

use core::sync::atomic::{AtomicBool, Ordering};

use embassy_crypto::driver::{
    Aes128Cmac, Aes128Ecb, Error, InOutBuf, P256Ecdh, P256Point, P256Scalar, Rng,
};

use crate::crypto::{Aes, AesKey, Error as CryptoError};
use crate::pka::Pka;
use crate::trng::Trng;

/// NIST P-256 group order `n` in big-endian bytes.
const P256_ORDER_BE: [u8; 32] = [
    0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    0xBC, 0xE6, 0xFA, 0xAD, 0xA7, 0x17, 0x9E, 0x84, 0xF3, 0xB9, 0xCA, 0xC2, 0xFC, 0x63, 0x25, 0x51,
];

static PKA_BUSY: AtomicBool = AtomicBool::new(false);

fn is_valid_p256_scalar(k: &[u8; 32]) -> bool {
    *k != [0u8; 32] && *k < P256_ORDER_BE
}

fn aes128_ecb_block(key: &[u8; 16], input: &[u8; 16], output: &mut [u8; 16], decrypt: bool) {
    critical_section::with(|_| {
        let mut aes = Aes::from_split();
        let res = if decrypt {
            aes.decrypt_ecb(AesKey::Aes128(key), input, output)
        } else {
            aes.encrypt_ecb(AesKey::Aes128(key), input, output)
        };
        debug_assert!(res.is_ok());
    });
}

fn cmac_dbl(block: &[u8; 16]) -> [u8; 16] {
    let mut out = [0u8; 16];
    let msb = block[0] & 0x80;
    let mut carry = 0u8;
    let mut i = 16;
    while i > 0 {
        i -= 1;
        out[i] = (block[i] << 1) | carry;
        carry = block[i] >> 7;
    }
    if msb != 0 {
        out[15] ^= 0x87;
    }
    out
}

/// Hardware `SE_TRNG_0` implementation of [`Rng`].
pub struct BlRng;

impl Rng for BlRng {
    fn fill_bytes(buf: &mut [u8]) {
        if buf.is_empty() {
            return;
        }
        critical_section::with(|_| {
            let mut trng = Trng::from_split();
            let res = trng.fill_bytes(buf);
            debug_assert!(res.is_ok());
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
        for b in &mut self.key {
            unsafe { core::ptr::write_volatile(b, 0) };
        }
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
        for b in self
            .key
            .iter_mut()
            .chain(self.state.iter_mut())
            .chain(self.buf.iter_mut())
        {
            unsafe { core::ptr::write_volatile(b, 0) };
        }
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
        let k1 = cmac_dbl(&l);
        let k2 = cmac_dbl(&k1);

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
        aes128_ecb_block(&ctx.key, &last, out, false);
    }

    fn reset(ctx: &mut Self::Context) {
        ctx.state = [0; 16];
        ctx.buf = [0; 16];
        ctx.buf_len = 0;
    }
}

embassy_crypto::aes128_cmac_impl!(BlAes128Cmac);

/// Hardware `SE_PKA_0` implementation of [`P256Ecdh`].
pub struct BlP256Ecdh;

impl P256Ecdh for BlP256Ecdh {
    fn public_key(k: &P256Scalar) -> Result<P256Point, Error> {
        if !is_valid_p256_scalar(&k.0) {
            return Err(Error::InvalidKey);
        }
        if PKA_BUSY
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return Err(Error::HardwareError);
        }
        let mut pka = Pka::from_split();
        let res = pka.p256_public_key(&k.0);
        PKA_BUSY.store(false, Ordering::Release);
        match res {
            Ok((x, y)) => Ok(P256Point { x, y }),
            Err(CryptoError::InvalidLength) => Err(Error::InvalidKey),
            Err(CryptoError::Timeout) => Err(Error::HardwareError),
        }
    }

    fn shared_secret(k: &P256Scalar, peer: &P256Point) -> Result<[u8; 32], Error> {
        if !is_valid_p256_scalar(&k.0) {
            return Err(Error::InvalidKey);
        }
        if PKA_BUSY
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return Err(Error::HardwareError);
        }
        let mut pka = Pka::from_split();
        let res = pka.p256_shared_secret(&k.0, &peer.x, &peer.y);
        PKA_BUSY.store(false, Ordering::Release);
        match res {
            Ok(x) => Ok(x),
            Err(CryptoError::InvalidLength) => Err(Error::InvalidKey),
            Err(CryptoError::Timeout) => Err(Error::HardwareError),
        }
    }
}

embassy_crypto::p256_ecdh_impl!(BlP256Ecdh);
