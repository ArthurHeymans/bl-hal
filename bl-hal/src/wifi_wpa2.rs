//! Pure-Rust IEEE 802.11i WPA2-PSK (RSN, PBKDF2-SHA1, PRF-384, EAPOL-Key 4-way handshake,
//! RFC 3394 AES Key Unwrap, and AES-128-CCM CCMP) using audited RustCrypto primitives.

use aes::Aes128;
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit, generic_array::GenericArray};
use ccm::Ccm;
use ccm::aead::AeadInPlace;
use ccm::consts::{U8, U13};
use hmac::{Hmac, Mac};
use pbkdf2::pbkdf2_hmac;
use sha1::Sha1;
use subtle::ConstantTimeEq;

use crate::crypto::{Aes, AesKey, Error as CryptoError, Sha256};
#[cfg(feature = "wifi-wpa3")]
use crate::pka::Pka;

type HmacSha1 = Hmac<Sha1>;
type Aes128Ccm = Ccm<Aes128, U8, U13>;

/// Unified cryptographic backend for WPA2/WPA3 protocol operations.
///
/// Protocol logic is written once against this trait and executes on either
/// [`SoftCrypto`] (host tests / default) or `SEC_ENG` hardware via [`WifiCrypto::Hw`],
/// propagating hardware errors instead of silently falling back.
pub trait CryptoBackend {
    fn pbkdf2_sha1(
        &mut self,
        passphrase: &[u8],
        ssid: &[u8],
        out: &mut [u8; 32],
    ) -> Result<(), CryptoError>;

    fn hmac_sha1(&mut self, key: &[u8], data: &[u8]) -> Result<[u8; 20], CryptoError>;

    fn aes128_decrypt_block(
        &mut self,
        key: &[u8; 16],
        inp: &[u8; 16],
        out: &mut [u8; 16],
    ) -> Result<(), CryptoError>;

    fn ccm_encrypt_128(
        &mut self,
        key: &[u8; 16],
        nonce: &[u8; 13],
        aad: &[u8],
        payload: &mut [u8],
    ) -> Result<[u8; 8], CryptoError>;

    fn ccm_decrypt_128(
        &mut self,
        key: &[u8; 16],
        nonce: &[u8; 13],
        aad: &[u8],
        payload: &mut [u8],
        tag: &[u8; 8],
    ) -> Result<bool, CryptoError>;

    #[cfg(feature = "wifi-wpa3")]
    fn hmac_sha256(&mut self, key: &[u8], data: &[u8]) -> Result<[u8; 32], CryptoError>;

    #[cfg(feature = "wifi-wpa3")]
    fn aes128_cmac(&mut self, key: &[u8; 16], data: &[u8]) -> Result<[u8; 16], CryptoError>;

    #[cfg(feature = "wifi-wpa3")]
    fn p256_rhs_sqrt_ct(&mut self, x_be: &[u8; 32]) -> Result<(u8, [u8; 32]), CryptoError>;

    #[cfg(feature = "wifi-wpa3")]
    fn p256_point_mul(
        &mut self,
        scalar_be: &[u8; 32],
        px_be: &[u8; 32],
        py_be: &[u8; 32],
    ) -> Result<([u8; 32], [u8; 32]), CryptoError>;
}

/// Pure-software [`CryptoBackend`] implementation (used for host tests and unaccelerated links).
pub struct SoftCrypto;

impl CryptoBackend for SoftCrypto {
    fn pbkdf2_sha1(
        &mut self,
        passphrase: &[u8],
        ssid: &[u8],
        out: &mut [u8; 32],
    ) -> Result<(), CryptoError> {
        pbkdf2_hmac::<Sha1>(passphrase, ssid, 4096, out);
        Ok(())
    }

    fn hmac_sha1(&mut self, key: &[u8], data: &[u8]) -> Result<[u8; 20], CryptoError> {
        let mut mac = <HmacSha1 as Mac>::new_from_slice(key).expect("HMAC key size");
        mac.update(data);
        Ok(mac.finalize().into_bytes().into())
    }

    fn aes128_decrypt_block(
        &mut self,
        key: &[u8; 16],
        inp: &[u8; 16],
        out: &mut [u8; 16],
    ) -> Result<(), CryptoError> {
        let cipher = Aes128::new(GenericArray::from_slice(key));
        let mut ga = GenericArray::clone_from_slice(inp);
        cipher.decrypt_block(&mut ga);
        out.copy_from_slice(&ga);
        Ok(())
    }

    fn ccm_encrypt_128(
        &mut self,
        key: &[u8; 16],
        nonce: &[u8; 13],
        aad: &[u8],
        payload: &mut [u8],
    ) -> Result<[u8; 8], CryptoError> {
        let cipher = Aes128Ccm::new(GenericArray::from_slice(key));
        let tag = cipher
            .encrypt_in_place_detached(GenericArray::from_slice(nonce), aad, payload)
            .map_err(|_| CryptoError::InvalidLength)?;
        Ok(tag.into())
    }

    fn ccm_decrypt_128(
        &mut self,
        key: &[u8; 16],
        nonce: &[u8; 13],
        aad: &[u8],
        payload: &mut [u8],
        tag: &[u8; 8],
    ) -> Result<bool, CryptoError> {
        let cipher = Aes128Ccm::new(GenericArray::from_slice(key));
        Ok(cipher
            .decrypt_in_place_detached(
                GenericArray::from_slice(nonce),
                aad,
                payload,
                GenericArray::from_slice(tag),
            )
            .is_ok())
    }

    #[cfg(feature = "wifi-wpa3")]
    fn hmac_sha256(&mut self, key: &[u8], data: &[u8]) -> Result<[u8; 32], CryptoError> {
        type HmacSha256 = Hmac<sha2::Sha256>;
        let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC key");
        mac.update(data);
        Ok(mac.finalize().into_bytes().into())
    }

    #[cfg(feature = "wifi-wpa3")]
    fn aes128_cmac(&mut self, key: &[u8; 16], data: &[u8]) -> Result<[u8; 16], CryptoError> {
        use cmac::{Cmac, Mac as CmacMac};
        let mut mac = <Cmac<Aes128> as CmacMac>::new_from_slice(key).expect("CMAC key");
        mac.update(data);
        Ok(mac.finalize().into_bytes().into())
    }

    #[cfg(feature = "wifi-wpa3")]
    fn p256_rhs_sqrt_ct(&mut self, x_be: &[u8; 32]) -> Result<(u8, [u8; 32]), CryptoError> {
        use p256::elliptic_curve::sec1::{FromEncodedPoint, ToEncodedPoint};
        use p256::{AffinePoint, EncodedPoint};
        use subtle::ConditionallySelectable;
        let mut sec1 = [0u8; 33];
        sec1[0] = 0x02;
        sec1[1..33].copy_from_slice(x_be);
        let ct_pt = EncodedPoint::from_bytes(sec1)
            .map(|ep| AffinePoint::from_encoded_point(&ep))
            .unwrap_or_else(|_| subtle::CtOption::new(AffinePoint::GENERATOR, 0u8.into()));
        let is_some = ct_pt.is_some();
        let pt = AffinePoint::conditional_select(
            &AffinePoint::GENERATOR,
            &ct_pt.unwrap_or(AffinePoint::GENERATOR),
            is_some,
        );
        let enc = pt.to_encoded_point(false);
        let mut y_be = [0u8; 32];
        if let Some(y) = enc.y() {
            y_be.copy_from_slice(y);
        }
        Ok((is_some.unwrap_u8(), y_be))
    }

    #[cfg(feature = "wifi-wpa3")]
    fn p256_point_mul(
        &mut self,
        scalar_be: &[u8; 32],
        px_be: &[u8; 32],
        py_be: &[u8; 32],
    ) -> Result<([u8; 32], [u8; 32]), CryptoError> {
        use p256::elliptic_curve::sec1::{FromEncodedPoint, ToEncodedPoint};
        use p256::{AffinePoint, EncodedPoint, NonZeroScalar, ProjectivePoint};
        let s = Option::<NonZeroScalar>::from(NonZeroScalar::from_repr((*scalar_be).into()))
            .ok_or(CryptoError::InvalidLength)?;
        let mut sec1 = [0u8; 65];
        sec1[0] = 0x04;
        sec1[1..33].copy_from_slice(px_be);
        sec1[33..65].copy_from_slice(py_be);
        let ep = EncodedPoint::from_bytes(sec1).map_err(|_| CryptoError::InvalidLength)?;
        let pt = Option::<AffinePoint>::from(AffinePoint::from_encoded_point(&ep))
            .ok_or(CryptoError::InvalidLength)?;
        let res = (ProjectivePoint::from(pt) * (*s)).to_affine();
        let enc = res.to_encoded_point(false);
        let mut rx = [0u8; 32];
        let mut ry = [0u8; 32];
        rx.copy_from_slice(enc.x().ok_or(CryptoError::InvalidLength)?);
        ry.copy_from_slice(enc.y().ok_or(CryptoError::InvalidLength)?);
        Ok((rx, ry))
    }
}

/// Owned or shared Wi-Fi cryptographic engine: software, owned `SEC_ENG`, or the shared
/// `SEC_ENG` hub installed via [`crate::crypto::install_shared`] (for Wi-Fi + BLE coex).
pub enum WifiCrypto<'d> {
    Soft,
    Hw {
        aes: Aes<'d>,
        sha: Sha256<'d>,
        #[cfg(feature = "wifi-wpa3")]
        pka: Pka<'d>,
    },
    Shared,
}

impl CryptoBackend for WifiCrypto<'_> {
    fn pbkdf2_sha1(
        &mut self,
        passphrase: &[u8],
        ssid: &[u8],
        out: &mut [u8; 32],
    ) -> Result<(), CryptoError> {
        match self {
            Self::Soft => SoftCrypto.pbkdf2_sha1(passphrase, ssid, out),
            Self::Hw { sha, .. } => {
                *out = sha.pbkdf2_hmac_sha1(passphrase, ssid, 4096)?;
                Ok(())
            }
            Self::Shared => {
                *out = crate::crypto::with_sha(|sha| {
                    sha.pbkdf2_hmac_sha1(passphrase, ssid, 4096)
                })?;
                Ok(())
            }
        }
    }

    fn hmac_sha1(&mut self, key: &[u8], data: &[u8]) -> Result<[u8; 20], CryptoError> {
        match self {
            Self::Soft => SoftCrypto.hmac_sha1(key, data),
            Self::Hw { sha, .. } => sha.hmac_sha1(key, data),
            Self::Shared => crate::crypto::with_sha(|sha| sha.hmac_sha1(key, data)),
        }
    }

    fn aes128_decrypt_block(
        &mut self,
        key: &[u8; 16],
        inp: &[u8; 16],
        out: &mut [u8; 16],
    ) -> Result<(), CryptoError> {
        match self {
            Self::Soft => SoftCrypto.aes128_decrypt_block(key, inp, out),
            Self::Hw { aes, .. } => aes.decrypt_ecb(AesKey::Aes128(key), inp, out),
            Self::Shared => {
                crate::crypto::with_aes(|aes| aes.decrypt_ecb(AesKey::Aes128(key), inp, out))
            }
        }
    }

    fn ccm_encrypt_128(
        &mut self,
        key: &[u8; 16],
        nonce: &[u8; 13],
        aad: &[u8],
        payload: &mut [u8],
    ) -> Result<[u8; 8], CryptoError> {
        match self {
            Self::Soft => SoftCrypto.ccm_encrypt_128(key, nonce, aad, payload),
            Self::Hw { aes, .. } => aes.ccm_encrypt_128(key, nonce, aad, payload),
            Self::Shared => {
                crate::crypto::with_aes(|aes| aes.ccm_encrypt_128(key, nonce, aad, payload))
            }
        }
    }

    fn ccm_decrypt_128(
        &mut self,
        key: &[u8; 16],
        nonce: &[u8; 13],
        aad: &[u8],
        payload: &mut [u8],
        tag: &[u8; 8],
    ) -> Result<bool, CryptoError> {
        match self {
            Self::Soft => SoftCrypto.ccm_decrypt_128(key, nonce, aad, payload, tag),
            Self::Hw { aes, .. } => aes.ccm_decrypt_128(key, nonce, aad, payload, tag),
            Self::Shared => {
                crate::crypto::with_aes(|aes| aes.ccm_decrypt_128(key, nonce, aad, payload, tag))
            }
        }
    }

    #[cfg(feature = "wifi-wpa3")]
    fn hmac_sha256(&mut self, key: &[u8], data: &[u8]) -> Result<[u8; 32], CryptoError> {
        match self {
            Self::Soft => SoftCrypto.hmac_sha256(key, data),
            Self::Hw { sha, .. } => sha.hmac_sha256(key, data),
            Self::Shared => crate::crypto::with_sha(|sha| sha.hmac_sha256(key, data)),
        }
    }

    #[cfg(feature = "wifi-wpa3")]
    fn aes128_cmac(&mut self, key: &[u8; 16], data: &[u8]) -> Result<[u8; 16], CryptoError> {
        match self {
            Self::Soft => SoftCrypto.aes128_cmac(key, data),
            Self::Hw { aes, .. } => aes.cmac_128(key, data),
            Self::Shared => crate::crypto::with_aes(|aes| aes.cmac_128(key, data)),
        }
    }

    #[cfg(feature = "wifi-wpa3")]
    fn p256_rhs_sqrt_ct(&mut self, x_be: &[u8; 32]) -> Result<(u8, [u8; 32]), CryptoError> {
        match self {
            Self::Soft => SoftCrypto.p256_rhs_sqrt_ct(x_be),
            Self::Hw { pka, .. } => pka.p256_rhs_sqrt_ct(x_be),
            Self::Shared => crate::crypto::with_pka(|pka| pka.p256_rhs_sqrt_ct(x_be)),
        }
    }

    #[cfg(feature = "wifi-wpa3")]
    fn p256_point_mul(
        &mut self,
        scalar_be: &[u8; 32],
        px_be: &[u8; 32],
        py_be: &[u8; 32],
    ) -> Result<([u8; 32], [u8; 32]), CryptoError> {
        match self {
            Self::Soft => SoftCrypto.p256_point_mul(scalar_be, px_be, py_be),
            Self::Hw { pka, .. } => pka.p256_point_mul(scalar_be, px_be, py_be),
            Self::Shared => {
                crate::crypto::with_pka(|pka| pka.p256_point_mul(scalar_be, px_be, py_be))
            }
        }
    }
}

/// Standard CCMP (AES-128) cipher suite selector (`00-0F-AC-04`).
pub const CIPHER_CCMP: [u8; 4] = [0x00, 0x0F, 0xAC, 0x04];

/// Pairwise Transient Key (PTK) derived via IEEE 802.11i PRF-384 (48 bytes), scrubbed on drop.
pub struct Ptk {
    /// EAPOL-Key Confirmation Key (KCK, 16 bytes) for HMAC-SHA1-128 MIC.
    pub kck: [u8; 16],
    /// EAPOL-Key Encryption Key (KEK, 16 bytes) for RFC 3394 AES Key Unwrap.
    pub kek: [u8; 16],
    /// Temporal Key (TK, 16 bytes) for AES-128-CCM unicast data encryption.
    pub tk: [u8; 16],
}

impl Drop for Ptk {
    fn drop(&mut self) {
        crate::crypto::scrub_bytes(&mut self.kck);
        crate::crypto::scrub_bytes(&mut self.kek);
        crate::crypto::scrub_bytes(&mut self.tk);
    }
}

/// Derive the 32-byte Pairwise Master Key (PMK) from a WPA2-PSK passphrase and SSID
/// (`PBKDF2-HMAC-SHA1`, 4096 iterations).
pub fn derive_pmk(
    passphrase: &[u8],
    ssid: &[u8],
    crypto: &mut impl CryptoBackend,
) -> Result<[u8; 32], CryptoError> {
    let mut pmk = [0u8; 32];
    crypto.pbkdf2_sha1(passphrase, ssid, &mut pmk)?;
    Ok(pmk)
}

/// Derive the 48-byte PTK (KCK || KEK || TK) using IEEE 802.11i PRF-384.
pub fn derive_ptk(
    pmk: &[u8; 32],
    aa: &[u8; 6],
    spa: &[u8; 6],
    anonce: &[u8; 32],
    snonce: &[u8; 32],
    crypto: &mut impl CryptoBackend,
) -> Result<Ptk, CryptoError> {
    let (mac_min, mac_max) = if aa <= spa { (aa, spa) } else { (spa, aa) };
    let (nonce_min, nonce_max) = if anonce <= snonce {
        (anonce, snonce)
    } else {
        (snonce, anonce)
    };

    let mut msg = [0u8; 23 + 12 + 64 + 1];
    msg[..23].copy_from_slice(b"Pairwise key expansion\0");
    msg[23..29].copy_from_slice(mac_min);
    msg[29..35].copy_from_slice(mac_max);
    msg[35..67].copy_from_slice(nonce_min);
    msg[67..99].copy_from_slice(nonce_max);

    let mut ptk_bytes = crate::crypto::SecretBuf::<60>::zeroed();
    for i in 0u8..3 {
        msg[99] = i;
        let out = crate::crypto::SecretBuf::new(crypto.hmac_sha1(pmk, &msg)?);
        let off = usize::from(i) * 20;
        ptk_bytes[off..off + 20].copy_from_slice(&out[..]);
    }

    let mut kck = [0u8; 16];
    let mut kek = [0u8; 16];
    let mut tk = [0u8; 16];
    kck.copy_from_slice(&ptk_bytes[0..16]);
    kek.copy_from_slice(&ptk_bytes[16..32]);
    tk.copy_from_slice(&ptk_bytes[32..48]);
    Ok(Ptk { kck, kek, tk })
}

/// Compute the 16-byte EAPOL-Key MIC (HMAC-SHA1-128, Key Descriptor Version 2) over an EAPOL
/// frame whose MIC field (`bytes[81..97]`) is zeroed.
pub fn eapol_key_mic(
    kck: &[u8; 16],
    eapol_frame: &[u8],
    crypto: &mut impl CryptoBackend,
) -> Result<[u8; 16], CryptoError> {
    if eapol_frame.len() > 512 {
        return Err(CryptoError::InvalidLength);
    }
    let mut tmp = [0u8; 512];
    tmp[..eapol_frame.len()].copy_from_slice(eapol_frame);
    if eapol_frame.len() >= 97 {
        tmp[81..97].fill(0);
    }
    let full = crypto.hmac_sha1(kck, &tmp[..eapol_frame.len()])?;
    let mut mic = [0u8; 16];
    mic.copy_from_slice(&full[..16]);
    Ok(mic)
}

/// Verify an EAPOL-Key MIC in constant time.
pub fn verify_eapol_key_mic(
    kck: &[u8; 16],
    eapol_frame: &[u8],
    crypto: &mut impl CryptoBackend,
) -> bool {
    if eapol_frame.len() < 97 {
        return false;
    }
    let Ok(expected) = eapol_key_mic(kck, eapol_frame, crypto) else {
        return false;
    };
    bool::from(expected.ct_eq(&eapol_frame[81..97]))
}

/// RFC 3394 AES-128 Key Wrap. Returns the wrapped ciphertext length (`plain.len() + 8`)
/// on success, or `None` on invalid length (`plain.len() < 16` or not a multiple of 8).
pub fn aes_key_wrap(kek: &[u8; 16], plain: &[u8], out: &mut [u8]) -> Option<usize> {
    if plain.len() < 16 || !plain.len().is_multiple_of(8) || out.len() < plain.len() + 8 {
        return None;
    }
    let n = plain.len() / 8;
    let cipher = Aes128::new(GenericArray::from_slice(kek));
    let mut a = [0xA6u8; 8];
    out[8..8 + plain.len()].copy_from_slice(plain);

    let mut block = GenericArray::default();
    for j in 0u64..6 {
        for i in 1..=n as u64 {
            let off = (i as usize) * 8;
            block[0..8].copy_from_slice(&a);
            block[8..16].copy_from_slice(&out[off..off + 8]);
            cipher.encrypt_block(&mut block);
            let t = ((n as u64) * j + i).to_be_bytes();
            for k in 0..8 {
                a[k] = block[k] ^ t[k];
            }
            out[off..off + 8].copy_from_slice(&block[8..16]);
        }
    }
    out[0..8].copy_from_slice(&a);
    Some(plain.len() + 8)
}

/// RFC 3394 AES-128 Key Unwrap. Returns the unwrapped plaintext length (`wrapped.len() - 8`) on
/// integrity check success, or `None` on bad length, hardware error, or IV mismatch.
pub fn aes_key_unwrap(
    kek: &[u8; 16],
    wrapped: &[u8],
    out: &mut [u8],
    crypto: &mut impl CryptoBackend,
) -> Option<usize> {
    if wrapped.len() < 24 || !wrapped.len().is_multiple_of(8) {
        return None;
    }
    let n = (wrapped.len() / 8) - 1;
    let out_len = n * 8;
    if out.len() < out_len {
        return None;
    }

    let mut a = [0u8; 8];
    a.copy_from_slice(&wrapped[0..8]);
    out[..out_len].copy_from_slice(&wrapped[8..]);

    let mut blk_in = [0u8; 16];
    let mut blk_out = [0u8; 16];
    for j in (0u64..6).rev() {
        for i in (1..=n as u64).rev() {
            let t = (n as u64) * j + i;
            let t_bytes = t.to_be_bytes();
            for k in 0..8 {
                blk_in[k] = a[k] ^ t_bytes[k];
            }
            let off = ((i - 1) as usize) * 8;
            blk_in[8..16].copy_from_slice(&out[off..off + 8]);
            crypto.aes128_decrypt_block(kek, &blk_in, &mut blk_out).ok()?;
            a.copy_from_slice(&blk_out[0..8]);
            out[off..off + 8].copy_from_slice(&blk_out[8..16]);
        }
    }

    if bool::from(a.ct_eq(&[0xA6u8; 8])) {
        Some(out_len)
    } else {
        out[..out_len].fill(0);
        None
    }
}

/// Parse a 16-byte CCMP GTK KDE (`DD <len> 00-0F-AC 01 <key_id_flags> 00 <gtk[16]>`) from
/// unwrapped EAPOL-Key Message 3 Key Data.
pub fn parse_gtk_kde(key_data: &[u8]) -> Option<(u8, [u8; 16])> {
    let mut pos = 0usize;
    while pos + 2 <= key_data.len() {
        let tag = key_data[pos];
        if tag == 0xDD {
            let len = usize::from(key_data[pos + 1]);
            if pos + 2 + len > key_data.len() {
                break;
            }
            let body = &key_data[pos + 2..pos + 2 + len];
            // OUI 00-0F-AC, Data Type 01 (GTK), 2-byte header (key_id & 3, reserved) + 16-byte key
            if body.len() >= 22 && body[0..4] == [0x00, 0x0F, 0xAC, 0x01] {
                let key_id = body[4] & 0x03;
                let mut gtk = [0u8; 16];
                gtk.copy_from_slice(&body[6..22]);
                return Some((key_id, gtk));
            }
            pos += 2 + len;
        } else if tag == 0x00 {
            // Padding byte
            pos += 1;
        } else {
            let len = usize::from(key_data[pos + 1]);
            if pos + 2 + len > key_data.len() {
                break;
            }
            pos += 2 + len;
        }
    }
    None
}

/// Build a 22-byte WPA2-PSK RSN Information Element for Association Request and EAPOL Message 2.
///
/// `group_cipher` should match the AP's advertised Group Data Cipher Suite (usually `CIPHER_CCMP`).
pub fn build_rsn_ie(group_cipher: [u8; 4]) -> [u8; 22] {
    [
        0x30,
        0x14, // Element ID = 48 (RSN), Length = 20
        0x01,
        0x00, // Version = 1
        group_cipher[0],
        group_cipher[1],
        group_cipher[2],
        group_cipher[3], // Group Cipher
        0x01,
        0x00, // Pairwise Cipher Suite Count = 1
        0x00,
        0x0F,
        0xAC,
        0x04, // Pairwise Cipher = CCMP-128
        0x01,
        0x00, // AKM Suite Count = 1
        0x00,
        0x0F,
        0xAC,
        0x02, // AKM = PSK
        0x00,
        0x00, // RSN Capabilities
    ]
}

/// Pairwise CCMP is either performed by the host or by the installed
/// NXMAC peer slot. Never keep a second copy of the offloaded key here.
pub(crate) enum Pairwise {
    Host([u8; 16]),
    #[cfg(feature = "wifi-ht")]
    Nxmac,
}

impl Drop for Pairwise {
    fn drop(&mut self) {
        match self {
            Self::Host(key) => crate::crypto::scrub_bytes(key),
            #[cfg(feature = "wifi-ht")]
            Self::Nxmac => {}
        }
    }
}

/// Replay-counter slots: QoS TIDs `0..=15`, non-QoS data (`16`), and PMF management (`17`).
const RX_QUEUES: usize = 18;

#[derive(Clone, Copy)]
enum RxQueue {
    Qos(u8),
    NonQosData,
    Mgmt,
}

impl RxQueue {
    fn index(self) -> usize {
        match self {
            Self::Qos(tid) => usize::from(tid & 15),
            Self::NonQosData => 16,
            Self::Mgmt => 17,
        }
    }
}

/// Active WPA2 AES-128-CCM (CCMP) encryption/decryption session state, scrubbed on drop.
pub struct CcmpSession {
    pub(crate) pairwise: Pairwise,
    tx_pn: u64,
    rx_ptk_pn: [u64; RX_QUEUES],
    gtk: Option<(u8, [u8; 16])>,
    rx_gtk_pn: [u64; RX_QUEUES],
}

impl Drop for CcmpSession {
    fn drop(&mut self) {
        if let Some((_, ref mut key)) = self.gtk {
            crate::crypto::scrub_bytes(key);
        }
    }
}

/// Authenticated but not yet released from the RX reorder window.
#[derive(Clone, Copy)]
pub(crate) struct RxPn {
    group: bool,
    queue: RxQueue,
    pn: u64,
}

impl CcmpSession {
    /// Create a new CCMP session from the negotiated PTK TK and optional GTK.
    pub fn new(pairwise: Pairwise, gtk: Option<(u8, [u8; 16])>) -> Self {
        Self {
            pairwise,
            tx_pn: 0,
            rx_ptk_pn: [0; RX_QUEUES],
            gtk,
            rx_gtk_pn: [0; RX_QUEUES],
        }
    }

    /// Build the 13-byte CCMP nonce (`priority || A2[0..6] || PN[5..0]`).
    fn build_nonce(priority: u8, a2: &[u8], pn: u64) -> [u8; 13] {
        [
            priority,
            a2[0],
            a2[1],
            a2[2],
            a2[3],
            a2[4],
            a2[5],
            ((pn >> 40) & 0xFF) as u8,
            ((pn >> 32) & 0xFF) as u8,
            ((pn >> 24) & 0xFF) as u8,
            ((pn >> 16) & 0xFF) as u8,
            ((pn >> 8) & 0xFF) as u8,
            (pn & 0xFF) as u8,
        ]
    }

    /// Build the CCMP Additional Authentication Data (AAD, 22 bytes for non-QoS / Management or
    /// 24 bytes for QoS 3-address Data frames, per IEEE 802.11-2020 §12.5.3.3.3).
    fn build_aad(hdr: &[u8], is_mgmt: bool, is_qos: bool) -> ([u8; 24], usize) {
        let mut aad = [0u8; 24];
        // Mask Frame Control: zero subtype bits 6:4 only for Data frames (Management frames retain
        // subtype); zero Retry/PwrMgt/MoreData, set Protected=1, and clear Order for QoS Data.
        aad[0] = if is_mgmt { hdr[0] } else { hdr[0] & 0x8F };
        aad[1] = (hdr[1] & if is_qos { 0x47 } else { 0xC7 }) | 0x40;
        // A1, A2, A3
        aad[2..20].copy_from_slice(&hdr[4..22]);
        // Sequence Control: keep fragment number (bits 3:0), zero sequence number (bits 15:4)
        aad[20] = hdr[22] & 0x0F;
        aad[21] = 0x00;
        if is_qos {
            aad[22] = hdr[24] & 0x0F;
            aad[23] = 0x00;
            (aad, 24)
        } else {
            (aad, 22)
        }
    }

    /// Build the plaintext in its final MPDU slot, then protect it in place.
    /// NXMAC adds the MIC during transmission, so its returned length excludes it.
    pub fn encrypt_data_mpdu(
        &mut self,
        hdr: &[u8],
        payload_len: usize,
        out: &mut [u8],
        crypto: &mut impl CryptoBackend,
        write_payload: impl FnOnce(&mut [u8]),
    ) -> Option<usize> {
        let is_mgmt = (hdr[0] & 0x0C) == 0x00;
        let is_qos = (hdr[0] & 0x0C) == 0x08 && (hdr[0] & 0x80) != 0;
        let hdr_len = if is_qos { 26 } else { 24 };
        if hdr.len() != hdr_len {
            return None;
        }
        let payload_start = hdr_len + 8;
        let payload_end = payload_start + payload_len;
        let total_len = payload_end + 8;
        if out.len() < total_len {
            return None;
        }

        if self.tx_pn == (1 << 48) - 1 {
            return None;
        }
        self.tx_pn += 1;
        let pn = self.tx_pn;

        out[..hdr_len].copy_from_slice(hdr);
        out[1] |= 0x40; // Set Protected Frame bit

        // 8-byte CCMP header: PN0, PN1, 0, ExtIV(0x20) | KeyID(0), PN2, PN3, PN4, PN5
        out[hdr_len] = (pn & 0xFF) as u8;
        out[hdr_len + 1] = ((pn >> 8) & 0xFF) as u8;
        out[hdr_len + 2] = 0;
        out[hdr_len + 3] = 0x20;
        out[hdr_len + 4] = ((pn >> 16) & 0xFF) as u8;
        out[hdr_len + 5] = ((pn >> 24) & 0xFF) as u8;
        out[hdr_len + 6] = ((pn >> 32) & 0xFF) as u8;
        out[hdr_len + 7] = ((pn >> 40) & 0xFF) as u8;

        write_payload(&mut out[payload_start..payload_end]);
        #[cfg(not(feature = "wifi-ht"))]
        let Pairwise::Host(tk) = &self.pairwise;
        #[cfg(feature = "wifi-ht")]
        let tk = match &self.pairwise {
            Pairwise::Host(tk) => tk,
            #[cfg(feature = "wifi-ht")]
            Pairwise::Nxmac => return Some(payload_end), // DMA adds the MIC
        };
        let priority = if is_mgmt {
            0x10
        } else if is_qos {
            hdr[24] & 0x0F
        } else {
            0
        };
        let nonce = Self::build_nonce(priority, &out[10..16], pn);
        let (aad, aad_len) = Self::build_aad(&out[..hdr_len], is_mgmt, is_qos);

        let tag = crypto
            .ccm_encrypt_128(
                tk,
                &nonce,
                &aad[..aad_len],
                &mut out[payload_start..payload_end],
            )
            .ok()?;
        out[payload_end..payload_end + 8].copy_from_slice(&tag);
        Some(total_len)
    }

    /// Authenticate and decrypt the protected body of a three-address MPDU
    /// in place. The body includes the CCMP header and MIC, but not the FCS.
    /// Returns the plaintext and packet number to release in sequence order.
    pub fn decrypt_data_mpdu<'a>(
        &mut self,
        hdr: &[u8],
        body: &'a mut [u8],
        #[cfg(feature = "wifi-ht")] status: crate::wifi::RxStatus,
        crypto: &mut impl CryptoBackend,
    ) -> Option<(&'a [u8], RxPn)> {
        let fc0 = *hdr.first()?;
        let is_mgmt = (fc0 & 0x0C) == 0x00;
        let is_qos = (fc0 & 0x0C) == 0x08 && (fc0 & 0x80) != 0;
        if hdr.len() != (if is_qos { 26 } else { 24 }) {
            return None;
        }
        let (ccmp, rest) = body.split_first_chunk_mut::<8>()?;
        let (payload, tag) = rest.split_last_chunk_mut::<8>()?;
        if (ccmp[3] & 0x20) == 0 {
            return None; // ExtIV must be 1 for CCMP
        }
        let key_id = (ccmp[3] >> 6) & 0x03;
        let pn = u64::from(ccmp[0])
            | (u64::from(ccmp[1]) << 8)
            | (u64::from(ccmp[4]) << 16)
            | (u64::from(ccmp[5]) << 24)
            | (u64::from(ccmp[6]) << 32)
            | (u64::from(ccmp[7]) << 40);

        let queue = if is_mgmt {
            RxQueue::Mgmt
        } else if is_qos {
            RxQueue::Qos(hdr[24])
        } else {
            RxQueue::NonQosData
        };
        let is_group = (hdr[4] & 1) != 0;
        let key: Option<&[u8; 16]> = if is_group {
            let (gtk_id, gtk) = self.gtk.as_ref()?;
            if key_id != *gtk_id || pn <= self.rx_gtk_pn[queue.index()] {
                return None;
            }
            Some(gtk)
        } else {
            if key_id != 0 || pn <= self.rx_ptk_pn[queue.index()] {
                return None;
            }
            match &self.pairwise {
                Pairwise::Host(k) => Some(k),
                #[cfg(feature = "wifi-ht")]
                Pairwise::Nxmac => None,
            }
        };

        let packet = RxPn {
            group: is_group,
            queue,
            pn,
        };

        let key = match key {
            Some(k) => k,
            None => {
                #[cfg(feature = "wifi-ht")]
                return status.pairwise_ccmp().then_some((payload, packet));
                #[cfg(not(feature = "wifi-ht"))]
                return None;
            }
        };
        let priority = if is_mgmt {
            0x10
        } else if is_qos {
            hdr[24] & 0x0F
        } else {
            0
        };
        let nonce = Self::build_nonce(priority, &hdr[10..16], pn);
        let (aad, aad_len) = Self::build_aad(hdr, is_mgmt, is_qos);
        if !crypto
            .ccm_decrypt_128(key, &nonce, &aad[..aad_len], payload, tag)
            .ok()?
        {
            return None;
        }

        Some((payload, packet))
    }

    // Arrival order may differ from sequence order. Only advance the replay
    // counter on delivery, checking again against packets released meanwhile.
    pub(crate) fn release(&mut self, packet: RxPn) -> Option<()> {
        let counters = if packet.group {
            &mut self.rx_gtk_pn
        } else {
            &mut self.rx_ptk_pn
        };
        let last = &mut counters[packet.queue.index()];
        if packet.pn <= *last {
            return None;
        }
        *last = packet.pn;
        Some(())
    }
}
