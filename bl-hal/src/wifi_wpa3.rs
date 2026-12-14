//! Pure-Rust IEEE 802.11-2020 WPA3-SAE (Group 19 NIST P-256 Dragonfly), AKM 8
//! KDF-SHA256 key derivation, and Protected Management Frames (PMF / BIP-CMAC-128).

use aes::Aes128;
use cmac::{Cmac, Mac as CmacMac};
use hmac::{Hmac, Mac as HmacMac};
use p256::elliptic_curve::Field;
use p256::elliptic_curve::ops::Reduce;
use p256::elliptic_curve::sec1::{FromEncodedPoint, ToEncodedPoint};
use p256::{AffinePoint, EncodedPoint, NonZeroScalar, ProjectivePoint, Scalar, U256};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::wifi_wpa2::Ptk;

type HmacSha256 = Hmac<Sha256>;
type Aes128Cmac = Cmac<Aes128>;

/// IEEE 802.11 SAE finite cyclic group 19 (NIST P-256 / secp256r1).
pub const SAE_GROUP_P256: u16 = 19;
/// RSN AKM suite selector for SAE (`00-0F-AC-08`).
pub const AKM_SAE: [u8; 4] = [0x00, 0x0F, 0xAC, 0x08];
/// RSN group management cipher suite selector for BIP-CMAC-128 (`00-0F-AC-06`).
pub const CIPHER_BIP_CMAC_128: [u8; 4] = [0x00, 0x0F, 0xAC, 0x06];
/// Management MIC Element (MMIE) Element ID.
pub const IE_MMIE: u8 = 76;

/// NIST P-256 field prime `p` in big-endian bytes.
const P256_PRIME_BE: [u8; 32] = [
    0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
];

/// IEEE 802.11-2020 §12.7.1.7.2 `KDF-Hash-Length` with HMAC-SHA-256, using `SEC_ENG`
/// hardware SHA-256 when `hw_sha` is `Some`.
pub fn kdf_sha256_hw(
    key: &[u8],
    label: &[u8],
    context: &[u8],
    out: &mut [u8],
    mut hw_sha: Option<&mut crate::crypto::Sha256<'_>>,
) {
    let length_bits = (out.len() as u16).saturating_mul(8).to_le_bytes();
    let msg_len = 2 + label.len() + context.len() + 2;
    let mut written = 0usize;
    let mut counter = 1u16;
    while written < out.len() {
        let block = if let Some(sha) = hw_sha.as_deref_mut()
            && msg_len <= 256
        {
            let mut msg = [0u8; 256];
            msg[0..2].copy_from_slice(&counter.to_le_bytes());
            msg[2..2 + label.len()].copy_from_slice(label);
            let ctx_off = 2 + label.len();
            msg[ctx_off..ctx_off + context.len()].copy_from_slice(context);
            msg[ctx_off + context.len()..msg_len].copy_from_slice(&length_bits);
            sha.hmac_sha256(key, &msg[..msg_len]).unwrap_or_else(|_| {
                let mut mac = <HmacSha256 as HmacMac>::new_from_slice(key).expect("HMAC key");
                mac.update(&msg[..msg_len]);
                mac.finalize().into_bytes().into()
            })
        } else {
            let mut mac = <HmacSha256 as HmacMac>::new_from_slice(key).expect("HMAC key");
            mac.update(&counter.to_le_bytes());
            mac.update(label);
            mac.update(context);
            mac.update(&length_bits);
            mac.finalize().into_bytes().into()
        };
        let take = (out.len() - written).min(32);
        out[written..written + take].copy_from_slice(&block[..take]);
        written += take;
        counter += 1;
    }
}

/// IEEE 802.11-2020 §12.7.1.7.2 `KDF-Hash-Length` with HMAC-SHA-256.
pub fn kdf_sha256(key: &[u8], label: &[u8], context: &[u8], out: &mut [u8]) {
    kdf_sha256_hw(key, label, context, out, None);
}

/// Compute `p - y` for a big-endian 256-bit field element `0 < y < p`.
fn p256_neg_field_be(y: &[u8; 32]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let mut borrow = 0u16;
    let mut i = 32;
    while i > 0 {
        i -= 1;
        let diff = u16::from(P256_PRIME_BE[i])
            .wrapping_sub(u16::from(y[i]))
            .wrapping_sub(borrow);
        out[i] = diff as u8;
        borrow = (diff >> 8) & 1;
    }
    out
}

/// Derive the Group 19 (NIST P-256) Password Element (PWE) via Hunting-and-Pecking
/// (IEEE 802.11-2020 §12.4.4.2.2), using `SEC_ENG` SHA-256 and `SE_PKA_0` when provided.
pub fn derive_pwe_hnp_hw(
    passphrase: &[u8],
    mac_a: &[u8; 6],
    mac_b: &[u8; 6],
    mut hw_sha: Option<&mut crate::crypto::Sha256<'_>>,
    mut hw_pka: Option<&mut crate::pka::Pka<'_>>,
) -> Option<AffinePoint> {
    let (mac_max, mac_min) = if mac_a >= mac_b {
        (mac_a, mac_b)
    } else {
        (mac_b, mac_a)
    };
    let mut mac_key = [0u8; 12];
    mac_key[..6].copy_from_slice(mac_max);
    mac_key[6..12].copy_from_slice(mac_min);

    let mut found: Option<AffinePoint> = None;
    for counter in 1u8..=40 {
        let pwd_seed: [u8; 32] = if let Some(sha) = hw_sha.as_deref_mut()
            && passphrase.len() < 128
        {
            let mut msg = [0u8; 128];
            msg[..passphrase.len()].copy_from_slice(passphrase);
            msg[passphrase.len()] = counter;
            sha.hmac_sha256(&mac_key, &msg[..passphrase.len() + 1])
                .unwrap_or_else(|_| {
                    let mut h = <HmacSha256 as HmacMac>::new_from_slice(&mac_key).expect("HMAC key");
                    h.update(&msg[..passphrase.len() + 1]);
                    h.finalize().into_bytes().into()
                })
        } else {
            let mut h = <HmacSha256 as HmacMac>::new_from_slice(&mac_key).expect("HMAC key");
            h.update(passphrase);
            h.update(&[counter]);
            h.finalize().into_bytes().into()
        };

        let mut pwd_value = [0u8; 32];
        kdf_sha256_hw(
            &pwd_seed,
            b"SAE Hunting and Pecking",
            &P256_PRIME_BE,
            &mut pwd_value,
            hw_sha.as_deref_mut(),
        );
        if pwd_value >= P256_PRIME_BE {
            continue;
        }
        if let Some(pka) = hw_pka.as_deref_mut() {
            if let Ok(Some(mut y)) = pka.p256_rhs_sqrt(&pwd_value) {
                if (y[31] & 1) != (pwd_seed[31] & 1) && y != [0u8; 32] {
                    y = p256_neg_field_be(&y);
                }
                let mut sec1 = [0u8; 65];
                sec1[0] = 0x04;
                sec1[1..33].copy_from_slice(&pwd_value);
                sec1[33..65].copy_from_slice(&y);
                if let Ok(ep) = EncodedPoint::from_bytes(sec1) {
                    let ct_pt = AffinePoint::from_encoded_point(&ep);
                    if bool::from(ct_pt.is_some()) && found.is_none() {
                        found = Some(ct_pt.unwrap());
                    }
                }
            }
        } else {
            // Compressed SEC1 prefix: 0x02 for even y, 0x03 for odd y, matching LSB of pwd_seed.
            let mut sec1 = [0u8; 33];
            sec1[0] = 0x02 | (pwd_seed[31] & 1);
            sec1[1..33].copy_from_slice(&pwd_value);
            if let Ok(ep) = EncodedPoint::from_bytes(sec1) {
                let ct_pt = AffinePoint::from_encoded_point(&ep);
                if bool::from(ct_pt.is_some()) && found.is_none() {
                    found = Some(ct_pt.unwrap());
                }
            }
        }
    }
    found
}

/// Derive the Group 19 (NIST P-256) Password Element (PWE) via Hunting-and-Pecking
/// (IEEE 802.11-2020 §12.4.4.2.2).
pub fn derive_pwe_hnp(passphrase: &[u8], mac_a: &[u8; 6], mac_b: &[u8; 6]) -> Option<AffinePoint> {
    derive_pwe_hnp_hw(passphrase, mac_a, mac_b, None, None)
}

/// Wire representation of a Group 19 SAE Commit message (98 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SaeCommit {
    pub scalar: [u8; 32],
    pub element_x: [u8; 32],
    pub element_y: [u8; 32],
}

impl SaeCommit {
    /// Encode `group_id (LE16) || scalar (32B) || element_x (32B) || element_y (32B)`.
    pub fn to_bytes(&self) -> [u8; 98] {
        let mut out = [0u8; 98];
        out[0..2].copy_from_slice(&SAE_GROUP_P256.to_le_bytes());
        out[2..34].copy_from_slice(&self.scalar);
        out[34..66].copy_from_slice(&self.element_x);
        out[66..98].copy_from_slice(&self.element_y);
        out
    }

    /// Decode a Group 19 SAE Commit payload (98 bytes starting at `group_id`).
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 98 {
            return None;
        }
        let group = u16::from_le_bytes([bytes[0], bytes[1]]);
        if group != SAE_GROUP_P256 {
            return None;
        }
        let mut scalar = [0u8; 32];
        let mut element_x = [0u8; 32];
        let mut element_y = [0u8; 32];
        scalar.copy_from_slice(&bytes[2..34]);
        element_x.copy_from_slice(&bytes[34..66]);
        element_y.copy_from_slice(&bytes[66..98]);
        Some(Self {
            scalar,
            element_x,
            element_y,
        })
    }
}

/// Keys derived from a completed SAE exchange.
#[derive(Clone, Copy)]
pub struct SaeKeys {
    pub kck: [u8; 32],
    pub pmk: [u8; 32],
    pub pmkid: [u8; 16],
}

/// Active WPA3-SAE Dragonfly session for one STA ↔ AP authentication exchange.
pub struct SaeSession {
    pwe: ProjectivePoint,
    rand: NonZeroScalar,
    own_scalar: Scalar,
    own_commit: SaeCommit,
    send_confirm: u16,
}

impl SaeSession {
    /// Start a new SAE session from a PWE and two 32-byte random seeds (from TRNG),
    /// using `SE_PKA_0` hardware P-256 scalar multiplication when `hw_pka` is `Some`.
    pub fn new_hw(
        pwe: AffinePoint,
        rand_seed: [u8; 32],
        mask_seed: [u8; 32],
        hw_pka: Option<&mut crate::pka::Pka<'_>>,
    ) -> Option<Self> {
        let rand_s = <Scalar as Reduce<U256>>::reduce_bytes(&rand_seed.into());
        let mask_s = <Scalar as Reduce<U256>>::reduce_bytes(&mask_seed.into());
        let rand = Option::<NonZeroScalar>::from(NonZeroScalar::new(rand_s))?;
        let mask = Option::<NonZeroScalar>::from(NonZeroScalar::new(mask_s))?;
        let own_scalar = *rand + *mask;
        if bool::from(own_scalar.is_zero()) {
            return None;
        }
        let pwe_proj = ProjectivePoint::from(pwe);
        // Element = -(mask * PWE) = (-mask) * PWE
        let (element_x, element_y) = if let Some(pka) = hw_pka {
            let pwe_enc = pwe.to_encoded_point(false);
            let mut pwe_x = [0u8; 32];
            let mut pwe_y = [0u8; 32];
            pwe_x.copy_from_slice(pwe_enc.x()?);
            pwe_y.copy_from_slice(pwe_enc.y()?);
            let neg_mask_bytes: [u8; 32] = (-*mask).to_bytes().into();
            pka.p256_point_mul(&neg_mask_bytes, &pwe_x, &pwe_y).ok()?
        } else {
            let elem_affine = (pwe_proj * (-*mask)).to_affine();
            let encoded = elem_affine.to_encoded_point(false);
            let mut x = [0u8; 32];
            let mut y = [0u8; 32];
            x.copy_from_slice(encoded.x()?);
            y.copy_from_slice(encoded.y()?);
            (x, y)
        };
        let mut scalar = [0u8; 32];
        scalar.copy_from_slice(&own_scalar.to_bytes());
        Some(Self {
            pwe: pwe_proj,
            rand,
            own_scalar,
            own_commit: SaeCommit {
                scalar,
                element_x,
                element_y,
            },
            send_confirm: 0,
        })
    }

    /// Start a new SAE session from a PWE and two 32-byte random seeds (from TRNG).
    pub fn new(pwe: AffinePoint, rand_seed: [u8; 32], mask_seed: [u8; 32]) -> Option<Self> {
        Self::new_hw(pwe, rand_seed, mask_seed, None)
    }

    /// Own SAE Commit message to transmit in Auth frame seq 1.
    pub fn own_commit(&self) -> &SaeCommit {
        &self.own_commit
    }

    /// Process the peer's SAE Commit message and derive `(KCK, PMK, PMKID)`, using
    /// `SEC_ENG` SHA-256 and `SE_PKA_0` P-256 scalar multiplication when provided.
    /// Rejects reflection attacks, out-of-range scalars, invalid curve points,
    /// and identity shared secrets.
    pub fn process_peer_commit_hw(
        &self,
        peer: &SaeCommit,
        mut hw_sha: Option<&mut crate::crypto::Sha256<'_>>,
        hw_pka: Option<&mut crate::pka::Pka<'_>>,
    ) -> Option<SaeKeys> {
        // Reject reflection of our own commit.
        if peer == &self.own_commit {
            return None;
        }
        // Validate peer scalar is strictly in 1..q (not reduced silently).
        let peer_scalar_opt =
            Option::<NonZeroScalar>::from(NonZeroScalar::from_repr(peer.scalar.into()));
        let peer_scalar = *peer_scalar_opt?;

        // Validate peer element is on curve and non-identity.
        let mut sec1 = [0u8; 65];
        sec1[0] = 0x04;
        sec1[1..33].copy_from_slice(&peer.element_x);
        sec1[33..65].copy_from_slice(&peer.element_y);
        let ep = EncodedPoint::from_bytes(sec1).ok()?;
        let peer_elem_aff = Option::<AffinePoint>::from(AffinePoint::from_encoded_point(&ep))?;
        let peer_elem = ProjectivePoint::from(peer_elem_aff);

        // K = rand * (peer_scalar * PWE + peer_element)
        let k_x: [u8; 32] = if let Some(pka) = hw_pka {
            let pwe_enc = self.pwe.to_affine().to_encoded_point(false);
            let mut pwe_x = [0u8; 32];
            let mut pwe_y = [0u8; 32];
            pwe_x.copy_from_slice(pwe_enc.x()?);
            pwe_y.copy_from_slice(pwe_enc.y()?);

            let (t1_x, t1_y) = pka.p256_point_mul(&peer.scalar, &pwe_x, &pwe_y).ok()?;
            let mut t1_sec1 = [0u8; 65];
            t1_sec1[0] = 0x04;
            t1_sec1[1..33].copy_from_slice(&t1_x);
            t1_sec1[33..65].copy_from_slice(&t1_y);
            let t1_ep = EncodedPoint::from_bytes(t1_sec1).ok()?;
            let t1_aff = Option::<AffinePoint>::from(AffinePoint::from_encoded_point(&t1_ep))?;

            let sum_aff = (ProjectivePoint::from(t1_aff) + peer_elem).to_affine();
            let sum_enc = sum_aff.to_encoded_point(false);
            let mut sum_x = [0u8; 32];
            let mut sum_y = [0u8; 32];
            sum_x.copy_from_slice(sum_enc.x()?);
            sum_y.copy_from_slice(sum_enc.y()?);

            let rand_bytes: [u8; 32] = (*self.rand).to_bytes().into();
            let (kx, _ky) = pka.p256_point_mul(&rand_bytes, &sum_x, &sum_y).ok()?;
            kx
        } else {
            let k_proj = (self.pwe * peer_scalar + peer_elem) * (*self.rand);
            let k_aff = k_proj.to_affine();
            let k_enc = k_aff.to_encoded_point(false);
            let mut kx = [0u8; 32];
            kx.copy_from_slice(k_enc.x()?);
            kx
        };

        // keyseed = HMAC-SHA256(0^32, K.x)
        let keyseed: [u8; 32] = if let Some(sha) = hw_sha.as_deref_mut() {
            sha.hmac_sha256(&[0u8; 32], &k_x).unwrap_or_else(|_| {
                let mut h = <HmacSha256 as HmacMac>::new_from_slice(&[0u8; 32]).expect("HMAC key");
                h.update(&k_x);
                h.finalize().into_bytes().into()
            })
        } else {
            let mut h = <HmacSha256 as HmacMac>::new_from_slice(&[0u8; 32]).expect("HMAC key");
            h.update(&k_x);
            h.finalize().into_bytes().into()
        };

        // context = (own_scalar + peer_scalar) mod q
        let scalar_sum = (self.own_scalar + peer_scalar).to_bytes();
        let mut kck_pmk = [0u8; 64];
        kdf_sha256_hw(&keyseed, b"SAE KCK and PMK", &scalar_sum, &mut kck_pmk, hw_sha);

        let mut kck = [0u8; 32];
        let mut pmk = [0u8; 32];
        let mut pmkid = [0u8; 16];
        kck.copy_from_slice(&kck_pmk[0..32]);
        pmk.copy_from_slice(&kck_pmk[32..64]);
        pmkid.copy_from_slice(&scalar_sum[0..16]);
        Some(SaeKeys { kck, pmk, pmkid })
    }

    /// Process the peer's SAE Commit message and derive `(KCK, PMK, PMKID)`.
    /// Rejects reflection attacks, out-of-range scalars, invalid curve points,
    /// and identity shared secrets.
    pub fn process_peer_commit(&self, peer: &SaeCommit) -> Option<SaeKeys> {
        self.process_peer_commit_hw(peer, None, None)
    }

    /// Build our 34-byte SAE Confirm payload (`send_confirm (LE16) || confirm (32B)`).
    pub fn build_confirm(&mut self, kck: &[u8; 32], peer: &SaeCommit) -> [u8; 34] {
        self.send_confirm = self.send_confirm.saturating_add(1);
        let mut out = [0u8; 34];
        out[0..2].copy_from_slice(&self.send_confirm.to_le_bytes());
        let tag = compute_confirm(kck, self.send_confirm, &self.own_commit, peer);
        out[2..34].copy_from_slice(&tag);
        out
    }

    /// Verify the peer's 34-byte SAE Confirm payload in constant time.
    pub fn verify_peer_confirm(&self, kck: &[u8; 32], peer: &SaeCommit, payload: &[u8]) -> bool {
        if payload.len() < 34 {
            return false;
        }
        let peer_sc = u16::from_le_bytes([payload[0], payload[1]]);
        let expected = compute_confirm(kck, peer_sc, peer, &self.own_commit);
        bool::from(expected.ct_eq(&payload[2..34]))
    }
}

fn compute_confirm(
    kck: &[u8; 32],
    send_confirm: u16,
    first: &SaeCommit,
    second: &SaeCommit,
) -> [u8; 32] {
    let mut mac = <HmacSha256 as HmacMac>::new_from_slice(kck).expect("HMAC key");
    mac.update(&send_confirm.to_le_bytes());
    mac.update(&first.scalar);
    mac.update(&first.element_x);
    mac.update(&first.element_y);
    mac.update(&second.scalar);
    mac.update(&second.element_x);
    mac.update(&second.element_y);
    let out = mac.finalize().into_bytes();
    let mut tag = [0u8; 32];
    tag.copy_from_slice(&out);
    tag
}

/// Derive the 48-byte PTK (KCK || KEK || TK) for AKM 8 (SAE) via `KDF-Hash-256-384`.
pub fn derive_ptk_sha256(
    pmk: &[u8; 32],
    aa: &[u8; 6],
    spa: &[u8; 6],
    anonce: &[u8; 32],
    snonce: &[u8; 32],
) -> Ptk {
    let (mac_min, mac_max) = if aa <= spa { (aa, spa) } else { (spa, aa) };
    let (nonce_min, nonce_max) = if anonce <= snonce {
        (anonce, snonce)
    } else {
        (snonce, anonce)
    };
    let mut context = [0u8; 76];
    context[0..6].copy_from_slice(mac_min);
    context[6..12].copy_from_slice(mac_max);
    context[12..44].copy_from_slice(nonce_min);
    context[44..76].copy_from_slice(nonce_max);

    let mut ptk_bytes = [0u8; 48];
    kdf_sha256(pmk, b"Pairwise key expansion", &context, &mut ptk_bytes);

    let mut kck = [0u8; 16];
    let mut kek = [0u8; 16];
    let mut tk = [0u8; 16];
    kck.copy_from_slice(&ptk_bytes[0..16]);
    kek.copy_from_slice(&ptk_bytes[16..32]);
    tk.copy_from_slice(&ptk_bytes[32..48]);
    Ptk { kck, kek, tk }
}

/// Compute the 16-byte EAPOL-Key MIC for AKM 8 / SAE (AES-128-CMAC per IEEE 802.11-2020
/// Table 12-11, Key Descriptor Version 0), using `SEC_ENG` hardware AES-128 when `hw_aes` is `Some`.
pub fn eapol_key_mic_cmac_hw(
    kck: &[u8; 16],
    eapol_frame: &[u8],
    hw_aes: Option<&mut crate::crypto::Aes<'_>>,
) -> [u8; 16] {
    if let Some(aes) = hw_aes
        && eapol_frame.len() <= 256
    {
        let mut tmp = [0u8; 256];
        tmp[..eapol_frame.len()].copy_from_slice(eapol_frame);
        if eapol_frame.len() >= 97 {
            tmp[81..97].fill(0);
        }
        if let Ok(mic) = aes.cmac_128(kck, &tmp[..eapol_frame.len()]) {
            return mic;
        }
    }
    eapol_key_mic_cmac(kck, eapol_frame)
}

/// Compute the 16-byte EAPOL-Key MIC for AKM 8 / SAE (AES-128-CMAC per IEEE 802.11-2020
/// Table 12-11, Key Descriptor Version 0).
pub fn eapol_key_mic_cmac(kck: &[u8; 16], eapol_frame: &[u8]) -> [u8; 16] {
    let mut mac = <Aes128Cmac as CmacMac>::new_from_slice(kck).expect("CMAC key");
    if eapol_frame.len() >= 97 {
        mac.update(&eapol_frame[..81]);
        mac.update(&[0u8; 16]);
        mac.update(&eapol_frame[97..]);
    } else {
        mac.update(eapol_frame);
    }
    let full = mac.finalize().into_bytes();
    let mut mic = [0u8; 16];
    mic.copy_from_slice(&full[..16]);
    mic
}

/// Verify an AKM 8 (SAE) AES-128-CMAC EAPOL-Key MIC in constant time, using `SEC_ENG` hardware
/// AES-128 when `hw_aes` is `Some`.
pub fn verify_eapol_key_mic_cmac_hw(
    kck: &[u8; 16],
    eapol_frame: &[u8],
    hw_aes: Option<&mut crate::crypto::Aes<'_>>,
) -> bool {
    if eapol_frame.len() < 97 {
        return false;
    }
    let expected = eapol_key_mic_cmac_hw(kck, eapol_frame, hw_aes);
    bool::from(expected.ct_eq(&eapol_frame[81..97]))
}

/// Verify an AKM 8 (SAE) AES-128-CMAC EAPOL-Key MIC in constant time.
pub fn verify_eapol_key_mic_cmac(kck: &[u8; 16], eapol_frame: &[u8]) -> bool {
    verify_eapol_key_mic_cmac_hw(kck, eapol_frame, None)
}

/// Build the canonical 28-byte WPA3-SAE RSN Information Element (Element ID 48):
/// CCMP-128 pairwise, `group_cipher` group, AKM 8 (SAE), MFPC+MFPR (`0x00C0`),
/// 0 PMKIDs, and explicit BIP-CMAC-128 group management cipher.
pub fn build_wpa3_rsn_ie(group_cipher: [u8; 4]) -> [u8; 28] {
    let mut ie = [0u8; 28];
    ie[0] = 48; // RSN Element ID
    ie[1] = 26; // Length
    ie[2..4].copy_from_slice(&1u16.to_le_bytes());
    ie[4..8].copy_from_slice(&group_cipher);
    ie[8..10].copy_from_slice(&1u16.to_le_bytes());
    ie[10..14].copy_from_slice(&crate::wifi_wpa2::CIPHER_CCMP);
    ie[14..16].copy_from_slice(&1u16.to_le_bytes());
    ie[16..20].copy_from_slice(&AKM_SAE);
    ie[20..22].copy_from_slice(&0x00C0u16.to_le_bytes()); // MFPC | MFPR
    ie[22..24].copy_from_slice(&0u16.to_le_bytes()); // 0 PMKIDs
    ie[24..28].copy_from_slice(&CIPHER_BIP_CMAC_128);
    ie
}

/// Integrity Group Temporal Key (IGTK) state for PMF / BIP-CMAC-128 (IEEE 802.11w).
#[derive(Clone, Copy)]
pub struct IgtkSession {
    pub key: [u8; 16],
    pub key_id: u16,
    pub ipn: u64,
}

impl IgtkSession {
    /// Parse an IGTK KDE (`DD len 00 0F AC 09 key_id[2] ipn[6] igtk[16]`) from
    /// unwrapped EAPOL-Key M3 Key Data.
    pub fn parse_igtk_kde(key_data: &[u8]) -> Option<Self> {
        let mut off = 0usize;
        while off + 2 <= key_data.len() {
            let id = key_data[off];
            let len = usize::from(key_data[off + 1]);
            if off + 2 + len > key_data.len() {
                break;
            }
            if id == 0xDD && len >= 28 {
                let body = &key_data[off + 2..off + 2 + len];
                if body[0..4] == [0x00, 0x0F, 0xAC, 0x09] {
                    let key_id = u16::from_le_bytes([body[4], body[5]]);
                    let ipn = u64::from_le_bytes([
                        body[6], body[7], body[8], body[9], body[10], body[11], 0, 0,
                    ]);
                    let mut key = [0u8; 16];
                    key.copy_from_slice(&body[12..28]);
                    return Some(Self { key, key_id, ipn });
                }
            }
            off += 2 + len;
        }
        None
    }

    /// Compute the 8-byte BIP-CMAC-128 MIC over a group-addressed robust management frame
    /// (without FCS) whose trailing 18 bytes are the MMIE (`76, 16, key_id[2], ipn[6], mic[8]`).
    pub fn compute_bip_mic(key: &[u8; 16], mgmt_frame_with_mmie: &[u8]) -> Option<[u8; 8]> {
        if mgmt_frame_with_mmie.len() < 24 + 18 {
            return None;
        }
        let mmie_start = mgmt_frame_with_mmie.len() - 18;
        if mgmt_frame_with_mmie[mmie_start] != IE_MMIE || mgmt_frame_with_mmie[mmie_start + 1] != 16
        {
            return None;
        }
        // IEEE 802.11-2020 §12.5.4.2 AAD: masked FC (2B) || A1 (6B) || A2 (6B) || A3 (6B).
        // Only Retry (bit 11), PwrMgt (bit 12), and MoreData (bit 13) in FC byte 1 are masked;
        // FC byte 0 (including management subtype) is preserved verbatim.
        let mut aad = [0u8; 20];
        aad[0] = mgmt_frame_with_mmie[0];
        aad[1] = mgmt_frame_with_mmie[1] & 0xC7;
        aad[2..20].copy_from_slice(&mgmt_frame_with_mmie[4..22]);

        let mut cmac = <Aes128Cmac as CmacMac>::new_from_slice(key).expect("CMAC key");
        cmac.update(&aad);
        cmac.update(&mgmt_frame_with_mmie[24..mmie_start + 10]);
        cmac.update(&[0u8; 8]);
        let full = cmac.finalize().into_bytes();
        let mut mic = [0u8; 8];
        mic.copy_from_slice(&full[..8]);
        Some(mic)
    }

    /// Verify the trailing MMIE of a received broadcast/multicast Deauth/Disassoc frame
    /// in constant time and enforce monotonic IPN replay protection, using `SEC_ENG` hardware
    /// AES-128 when `hw_aes` is `Some`.
    pub fn verify_mmie_hw(
        &mut self,
        mgmt_frame: &[u8],
        hw_aes: Option<&mut crate::crypto::Aes<'_>>,
    ) -> bool {
        if mgmt_frame.len() < 24 + 18 {
            return false;
        }
        let mmie_start = mgmt_frame.len() - 18;
        let mmie = &mgmt_frame[mmie_start..];
        if mmie[0] != IE_MMIE || mmie[1] != 16 {
            return false;
        }
        let key_id = u16::from_le_bytes([mmie[2], mmie[3]]);
        if key_id != self.key_id {
            return false;
        }
        let ipn = u64::from_le_bytes([mmie[4], mmie[5], mmie[6], mmie[7], mmie[8], mmie[9], 0, 0]);
        if ipn <= self.ipn {
            return false;
        }
        let expected = if let Some(aes) = hw_aes
            && 20 + (mmie_start + 10 - 24) + 8 <= 256
        {
            let mut msg = [0u8; 256];
            msg[0] = mgmt_frame[0];
            msg[1] = mgmt_frame[1] & 0xC7;
            msg[2..20].copy_from_slice(&mgmt_frame[4..22]);
            let body_len = mmie_start + 10 - 24;
            msg[20..20 + body_len].copy_from_slice(&mgmt_frame[24..mmie_start + 10]);
            let total = 20 + body_len + 8;
            match aes.cmac_128(&self.key, &msg[..total]) {
                Ok(full) => {
                    let mut mic = [0u8; 8];
                    mic.copy_from_slice(&full[..8]);
                    mic
                }
                Err(_) => return false,
            }
        } else {
            let Some(m) = Self::compute_bip_mic(&self.key, mgmt_frame) else {
                return false;
            };
            m
        };
        if bool::from(expected.ct_eq(&mmie[10..18])) {
            self.ipn = ipn;
            true
        } else {
            false
        }
    }

    /// Verify the trailing MMIE of a received broadcast/multicast Deauth/Disassoc frame
    /// in constant time and enforce monotonic IPN replay protection.
    pub fn verify_mmie(&mut self, mgmt_frame: &[u8]) -> bool {
        self.verify_mmie_hw(mgmt_frame, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sae_group19_two_party_handshake_agrees_on_pmk_and_confirms() {
        let sta = [0x7c, 0x3e, 0x82, 0x65, 0xd8, 0x9d];
        let ap = [0x94, 0x83, 0xc4, 0xba, 0x5b, 0x0e];
        let pass = b"correct horse battery staple";

        let pwe_sta = derive_pwe_hnp(pass, &sta, &ap).expect("STA PWE");
        let pwe_ap = derive_pwe_hnp(pass, &ap, &sta).expect("AP PWE");
        assert_eq!(pwe_sta, pwe_ap);

        let mut sta_sae = SaeSession::new(pwe_sta, [0x11; 32], [0x22; 32]).expect("STA session");
        let mut ap_sae = SaeSession::new(pwe_ap, [0x33; 32], [0x44; 32]).expect("AP session");

        let sta_wire = sta_sae.own_commit().to_bytes();
        let ap_wire = ap_sae.own_commit().to_bytes();
        let sta_commit = SaeCommit::from_bytes(&sta_wire).expect("decode STA commit");
        let ap_commit = SaeCommit::from_bytes(&ap_wire).expect("decode AP commit");

        let sta_keys = sta_sae.process_peer_commit(&ap_commit).expect("STA keys");
        let ap_keys = ap_sae.process_peer_commit(&sta_commit).expect("AP keys");
        assert_eq!(sta_keys.kck, ap_keys.kck);
        assert_eq!(sta_keys.pmk, ap_keys.pmk);
        assert_eq!(sta_keys.pmkid, ap_keys.pmkid);

        // Reflection attack must be rejected.
        assert!(sta_sae.process_peer_commit(&sta_commit).is_none());

        // Confirm roundtrip + tamper rejection.
        let sta_confirm = sta_sae.build_confirm(&sta_keys.kck, &ap_commit);
        let ap_confirm = ap_sae.build_confirm(&ap_keys.kck, &sta_commit);
        assert!(ap_sae.verify_peer_confirm(&ap_keys.kck, &sta_commit, &sta_confirm));
        assert!(sta_sae.verify_peer_confirm(&sta_keys.kck, &ap_commit, &ap_confirm));

        let mut bad_confirm = ap_confirm;
        bad_confirm[10] ^= 0x01;
        assert!(!sta_sae.verify_peer_confirm(&sta_keys.kck, &ap_commit, &bad_confirm));
    }

    #[test]
    fn akm8_ptk_and_eapol_sha256_mic_verify() {
        let pmk = [0x5Au8; 32];
        let aa = [0x94, 0x83, 0xc4, 0xba, 0x5b, 0x0e];
        let spa = [0x7c, 0x3e, 0x82, 0x65, 0xd8, 0x9d];
        let anonce = [0xA1; 32];
        let snonce = [0xB2; 32];

        let ptk1 = derive_ptk_sha256(&pmk, &aa, &spa, &anonce, &snonce);
        let ptk2 = derive_ptk_sha256(&pmk, &aa, &spa, &anonce, &snonce);
        assert_eq!(ptk1.kck, ptk2.kck);
        assert_eq!(ptk1.kek, ptk2.kek);
        assert_eq!(ptk1.tk, ptk2.tk);

        let mut eapol = [0u8; 121];
        eapol[0] = 1;
        eapol[1] = 3;
        eapol[4] = 2;
        let mic = eapol_key_mic_cmac(&ptk1.kck, &eapol);
        eapol[81..97].copy_from_slice(&mic);
        assert!(verify_eapol_key_mic_cmac(&ptk1.kck, &eapol));

        eapol[50] ^= 0x80;
        assert!(!verify_eapol_key_mic_cmac(&ptk1.kck, &eapol));
    }

    #[test]
    fn bip_cmac_128_mmie_verifies_and_rejects_replay_or_tamper() {
        let mut kde = [0u8; 30];
        kde[0] = 0xDD;
        kde[1] = 28;
        kde[2..6].copy_from_slice(&[0x00, 0x0F, 0xAC, 0x09]);
        kde[6..8].copy_from_slice(&4u16.to_le_bytes()); // key_id = 4
        kde[8..14].copy_from_slice(&[1, 0, 0, 0, 0, 0]); // ipn = 1
        kde[14..30].copy_from_slice(&[0x77; 16]);

        let mut igtk = IgtkSession::parse_igtk_kde(&kde).expect("parse IGTK KDE");
        assert_eq!(igtk.key_id, 4);
        assert_eq!(igtk.ipn, 1);

        // Broadcast Deauth (0xC0) with 2-byte reason code + 18-byte MMIE.
        let mut frame = [0u8; 24 + 2 + 18];
        frame[0] = 0xC0;
        frame[4..10].copy_from_slice(&[0xFF; 6]);
        frame[10..16].copy_from_slice(&[0x94, 0x83, 0xc4, 0xba, 0x5b, 0x0e]);
        frame[16..22].copy_from_slice(&[0x94, 0x83, 0xc4, 0xba, 0x5b, 0x0e]);
        frame[24..26].copy_from_slice(&3u16.to_le_bytes()); // reason
        let mmie = 26;
        frame[mmie] = IE_MMIE;
        frame[mmie + 1] = 16;
        frame[mmie + 2..mmie + 4].copy_from_slice(&4u16.to_le_bytes());
        frame[mmie + 4..mmie + 10].copy_from_slice(&[2, 0, 0, 0, 0, 0]); // ipn = 2
        let mic = IgtkSession::compute_bip_mic(&igtk.key, &frame).expect("BIP MIC");
        frame[mmie + 10..mmie + 18].copy_from_slice(&mic);

        // Changing management subtype (0xC0 Deauth -> 0xA0 Disassoc) must change the BIP MIC.
        let mut disassoc = frame;
        disassoc[0] = 0xA0;
        let disassoc_mic = IgtkSession::compute_bip_mic(&igtk.key, &disassoc).expect("disassoc MIC");
        assert_ne!(mic, disassoc_mic);

        assert!(igtk.verify_mmie(&frame));
        assert_eq!(igtk.ipn, 2);
        // Replay with same IPN must fail.
        assert!(!igtk.verify_mmie(&frame));

        // Next IPN with tampered reason code must fail.
        frame[mmie + 4] = 3;
        let mic3 = IgtkSession::compute_bip_mic(&igtk.key, &frame).expect("BIP MIC 3");
        frame[mmie + 10..mmie + 18].copy_from_slice(&mic3);
        frame[24] ^= 0x01;
        assert!(!igtk.verify_mmie(&frame));
    }
}
