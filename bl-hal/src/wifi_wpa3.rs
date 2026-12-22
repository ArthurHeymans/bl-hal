//! IEEE 802.11-2020 WPA3-SAE (Group 19 NIST P-256 Dragonfly), AKM 8
//! KDF-SHA256 key derivation, and Protected Management Frames (PMF / BIP-CMAC-128).

use p256::elliptic_curve::Field;
use p256::elliptic_curve::ops::Reduce;
use p256::elliptic_curve::sec1::{FromEncodedPoint, ToEncodedPoint};
use p256::{AffinePoint, EncodedPoint, FieldElement, NonZeroScalar, ProjectivePoint, Scalar, U256};
use subtle::{ConditionallySelectable, ConstantTimeEq};

use crate::crypto::{Error as CryptoError, scrub_bytes};
use crate::pka::{P256_P_BE, ct_lt_be, ct_select_32};
pub use crate::wifi_wpa2::{CryptoBackend, Ptk, SoftCrypto, WifiCrypto};

/// IEEE 802.11 SAE finite cyclic group 19 (NIST P-256 / secp256r1).
pub const SAE_GROUP_P256: u16 = 19;
/// RSN AKM suite selector for SAE (`00-0F-AC-08`).
pub const AKM_SAE: [u8; 4] = [0x00, 0x0F, 0xAC, 0x08];
/// RSN group management cipher suite selector for BIP-CMAC-128 (`00-0F-AC-06`).
pub const CIPHER_BIP_CMAC_128: [u8; 4] = [0x00, 0x0F, 0xAC, 0x06];
/// Management MIC Element (MMIE) Element ID.
pub const IE_MMIE: u8 = 76;

/// IEEE 802.11-2020 §12.7.1.7.2 `KDF-Hash-Length` with HMAC-SHA-256.
pub fn kdf_sha256(
    key: &[u8],
    label: &[u8],
    context: &[u8],
    out: &mut [u8],
    crypto: &mut impl CryptoBackend,
) -> Result<(), CryptoError> {
    let msg_len = 2 + label.len() + context.len() + 2;
    if msg_len > 256 {
        return Err(CryptoError::InvalidLength);
    }
    let length_bits = (out.len() as u16).saturating_mul(8).to_le_bytes();
    let mut msg = crate::crypto::SecretBuf::<256>::zeroed();
    msg[2..2 + label.len()].copy_from_slice(label);
    let ctx_off = 2 + label.len();
    msg[ctx_off..ctx_off + context.len()].copy_from_slice(context);
    msg[ctx_off + context.len()..msg_len].copy_from_slice(&length_bits);

    let mut written = 0usize;
    let mut counter = 1u16;
    while written < out.len() {
        msg[0..2].copy_from_slice(&counter.to_le_bytes());
        let block = crate::crypto::SecretBuf::new(crypto.hmac_sha256(key, &msg[..msg_len])?);
        let take = (out.len() - written).min(32);
        out[written..written + take].copy_from_slice(&block[..take]);
        written += take;
        counter += 1;
    }
    Ok(())
}

/// Compute `p - y` for a big-endian 256-bit field element `0 < y < p`.
fn p256_neg_field_be(y: &[u8; 32]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let mut borrow = 0u16;
    let mut i = 32;
    while i > 0 {
        i -= 1;
        let diff = u16::from(P256_P_BE[i])
            .wrapping_sub(u16::from(y[i]))
            .wrapping_sub(borrow);
        out[i] = diff as u8;
        borrow = (diff >> 8) & 1;
    }
    out
}

fn ct_is_nonzero_32(v: &[u8; 32]) -> u8 {
    let mut acc = 0u8;
    for &b in v {
        acc |= b;
    }
    ((acc | acc.wrapping_neg()) >> 7) & 1
}

/// Derive the Group 19 (NIST P-256) Password Element (PWE) via constant-iteration
/// Hunting-and-Pecking (IEEE 802.11-2020 §12.4.4.2.2).
///
/// Runs all 40 iterations with constant-time square-root, parity selection, and
/// first-match latching so timing does not leak the passphrase.
pub fn derive_pwe_hnp(
    passphrase: &[u8],
    mac_a: &[u8; 6],
    mac_b: &[u8; 6],
    crypto: &mut impl CryptoBackend,
) -> Result<Option<AffinePoint>, CryptoError> {
    if passphrase.len() >= 128 {
        return Err(CryptoError::InvalidLength);
    }
    let (mac_max, mac_min) = if mac_a >= mac_b {
        (mac_a, mac_b)
    } else {
        (mac_b, mac_a)
    };
    let mut mac_key = [0u8; 12];
    mac_key[..6].copy_from_slice(mac_max);
    mac_key[6..12].copy_from_slice(mac_min);

    let mut pass_buf = [0u8; 128];
    pass_buf[..passphrase.len()].copy_from_slice(passphrase);

    let mut found_flag = 0u8;
    let mut best_x = [0u8; 32];
    let mut best_y = [0u8; 32];

    for counter in 1u8..=40 {
        pass_buf[passphrase.len()] = counter;
        let mut pwd_seed = crypto.hmac_sha256(&mac_key, &pass_buf[..passphrase.len() + 1])?;

        let mut pwd_value = [0u8; 32];
        kdf_sha256(
            &pwd_seed,
            b"SAE Hunting and Pecking",
            &P256_P_BE,
            &mut pwd_value,
            crypto,
        )?;
        let in_range = u8::from(ct_lt_be(&pwd_value, &P256_P_BE));
        let (is_qr, y_raw) = crypto.p256_rhs_sqrt_ct(&pwd_value)?;
        let y_neg = p256_neg_field_be(&y_raw);
        let flip = ((y_raw[31] ^ pwd_seed[31]) & 1) & ct_is_nonzero_32(&y_raw);
        let y_adj = ct_select_32(flip, &y_neg, &y_raw);

        let take = in_range & is_qr & (1 ^ found_flag);
        best_x = ct_select_32(take, &pwd_value, &best_x);
        best_y = ct_select_32(take, &y_adj, &best_y);
        found_flag |= take;

        scrub_bytes(&mut pwd_seed);
        scrub_bytes(&mut pwd_value);
    }
    scrub_bytes(&mut pass_buf);

    if found_flag == 0 {
        return Ok(None);
    }
    let mut sec1 = [0u8; 65];
    sec1[0] = 0x04;
    sec1[1..33].copy_from_slice(&best_x);
    sec1[33..65].copy_from_slice(&best_y);
    let ep = EncodedPoint::from_bytes(sec1).map_err(|_| CryptoError::InvalidLength)?;
    Ok(Option::<AffinePoint>::from(
        AffinePoint::from_encoded_point(&ep),
    ))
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
pub struct SaeKeys {
    pub kck: [u8; 32],
    pub pmk: [u8; 32],
    pub pmkid: [u8; 16],
}

impl Drop for SaeKeys {
    fn drop(&mut self) {
        scrub_bytes(&mut self.kck);
        scrub_bytes(&mut self.pmk);
    }
}

/// Active WPA3-SAE Dragonfly session for one STA ↔ AP authentication exchange.
pub struct SaeSession {
    pwe: ProjectivePoint,
    rand: NonZeroScalar,
    own_scalar: Scalar,
    own_commit: SaeCommit,
    send_confirm: u16,
}

impl Drop for SaeSession {
    fn drop(&mut self) {
        use p256::elliptic_curve::zeroize::Zeroize;
        self.pwe.zeroize();
        self.rand.zeroize();
        self.own_scalar.zeroize();
        scrub_bytes(&mut self.own_commit.scalar);
        scrub_bytes(&mut self.own_commit.element_x);
        scrub_bytes(&mut self.own_commit.element_y);
    }
}

impl SaeSession {
    /// Start a new SAE session from a PWE and two 32-byte random seeds (from TRNG).
    pub fn new(
        pwe: AffinePoint,
        rand_seed: [u8; 32],
        mask_seed: [u8; 32],
        crypto: &mut impl CryptoBackend,
    ) -> Option<Self> {
        let rand_s = <Scalar as Reduce<U256>>::reduce_bytes(&rand_seed.into());
        let mask_s = <Scalar as Reduce<U256>>::reduce_bytes(&mask_seed.into());
        let rand = Option::<NonZeroScalar>::from(NonZeroScalar::new(rand_s))?;
        let mask = Option::<NonZeroScalar>::from(NonZeroScalar::new(mask_s))?;
        let own_scalar = *rand + *mask;
        if bool::from(own_scalar.is_zero()) {
            return None;
        }
        let pwe_enc = pwe.to_encoded_point(false);
        let mut pwe_x = [0u8; 32];
        let mut pwe_y = [0u8; 32];
        pwe_x.copy_from_slice(pwe_enc.x()?);
        pwe_y.copy_from_slice(pwe_enc.y()?);
        let mut neg_mask_bytes: [u8; 32] = (-*mask).to_bytes().into();
        let (element_x, element_y) = crypto
            .p256_point_mul(&neg_mask_bytes, &pwe_x, &pwe_y)
            .ok()?;
        scrub_bytes(&mut neg_mask_bytes);

        let mut scalar = [0u8; 32];
        scalar.copy_from_slice(&own_scalar.to_bytes());
        Some(Self {
            pwe: ProjectivePoint::from(pwe),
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

    /// Start a new WPA3-SAE H2E (Hash-to-Element, IEEE 802.11-2020 §12.4.4.2.3) session
    /// from a precomputed password element `pt` (from [`derive_pt_h2e`]).
    ///
    /// Unlike Hunting-and-Pecking, H2E is constant-time by construction (no 40-iteration loop).
    pub fn from_pt(
        pt: &AffinePoint,
        own_mac: &[u8; 6],
        peer_mac: &[u8; 6],
        rand_bytes: [u8; 32],
        mask_bytes: [u8; 32],
        crypto: &mut impl CryptoBackend,
    ) -> Option<Self> {
        let pwe = derive_pwe_h2e(pt, own_mac, peer_mac, crypto).ok()?;
        Self::new(pwe, rand_bytes, mask_bytes, crypto)
    }

    /// Own SAE Commit message to transmit in Auth frame seq 1.
    pub fn own_commit(&self) -> &SaeCommit {
        &self.own_commit
    }

    /// Process the peer's SAE Commit message and derive `(KCK, PMK, PMKID)`.
    /// Rejects reflection attacks, out-of-range scalars, invalid curve points,
    /// and identity shared secrets.
    pub fn process_peer_commit(
        &self,
        peer: &SaeCommit,
        crypto: &mut impl CryptoBackend,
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
        let pwe_enc = self.pwe.to_affine().to_encoded_point(false);
        let mut pwe_x = [0u8; 32];
        let mut pwe_y = [0u8; 32];
        pwe_x.copy_from_slice(pwe_enc.x()?);
        pwe_y.copy_from_slice(pwe_enc.y()?);

        let (t1_x, t1_y) = crypto.p256_point_mul(&peer.scalar, &pwe_x, &pwe_y).ok()?;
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

        let mut rand_bytes: [u8; 32] = (*self.rand).to_bytes().into();
        let (mut k_x, mut k_y) = crypto.p256_point_mul(&rand_bytes, &sum_x, &sum_y).ok()?;
        scrub_bytes(&mut rand_bytes);
        scrub_bytes(&mut k_y);

        // keyseed = HMAC-SHA256(0^32, K.x)
        let mut keyseed = crypto.hmac_sha256(&[0u8; 32], &k_x).ok()?;
        scrub_bytes(&mut k_x);

        // context = (own_scalar + peer_scalar) mod q
        let scalar_sum = (self.own_scalar + peer_scalar).to_bytes();
        let mut kck_pmk = [0u8; 64];
        kdf_sha256(
            &keyseed,
            b"SAE KCK and PMK",
            &scalar_sum,
            &mut kck_pmk,
            crypto,
        )
        .ok()?;
        scrub_bytes(&mut keyseed);

        let mut kck = [0u8; 32];
        let mut pmk = [0u8; 32];
        let mut pmkid = [0u8; 16];
        kck.copy_from_slice(&kck_pmk[0..32]);
        pmk.copy_from_slice(&kck_pmk[32..64]);
        pmkid.copy_from_slice(&scalar_sum[0..16]);
        scrub_bytes(&mut kck_pmk);
        Some(SaeKeys { kck, pmk, pmkid })
    }

    /// Build our 34-byte SAE Confirm payload (`send_confirm (LE16) || confirm (32B)`).
    pub fn build_confirm(
        &mut self,
        kck: &[u8; 32],
        peer: &SaeCommit,
        crypto: &mut impl CryptoBackend,
    ) -> Option<[u8; 34]> {
        self.send_confirm = self.send_confirm.saturating_add(1);
        let mut out = [0u8; 34];
        out[0..2].copy_from_slice(&self.send_confirm.to_le_bytes());
        let tag = compute_confirm(kck, self.send_confirm, &self.own_commit, peer, crypto).ok()?;
        out[2..34].copy_from_slice(&tag);
        Some(out)
    }

    /// Verify the peer's 34-byte SAE Confirm payload in constant time.
    pub fn verify_peer_confirm(
        &self,
        kck: &[u8; 32],
        peer: &SaeCommit,
        payload: &[u8],
        crypto: &mut impl CryptoBackend,
    ) -> bool {
        if payload.len() < 34 {
            return false;
        }
        let peer_sc = u16::from_le_bytes([payload[0], payload[1]]);
        if peer_sc == u16::MAX {
            return false;
        }
        let Ok(expected) = compute_confirm(kck, peer_sc, peer, &self.own_commit, crypto) else {
            return false;
        };
        bool::from(expected.ct_eq(&payload[2..34]))
    }
}

fn compute_confirm(
    kck: &[u8; 32],
    send_confirm: u16,
    first: &SaeCommit,
    second: &SaeCommit,
    crypto: &mut impl CryptoBackend,
) -> Result<[u8; 32], CryptoError> {
    let mut msg = [0u8; 2 + 96 + 96];
    msg[0..2].copy_from_slice(&send_confirm.to_le_bytes());
    msg[2..34].copy_from_slice(&first.scalar);
    msg[34..66].copy_from_slice(&first.element_x);
    msg[66..98].copy_from_slice(&first.element_y);
    msg[98..130].copy_from_slice(&second.scalar);
    msg[130..162].copy_from_slice(&second.element_x);
    msg[162..194].copy_from_slice(&second.element_y);
    crypto.hmac_sha256(kck, &msg)
}

/// Derive the 48-byte PTK (KCK || KEK || TK) for AKM 8 (SAE) via `KDF-Hash-256-384`.
pub fn derive_ptk_sha256(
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
    let mut context = [0u8; 76];
    context[0..6].copy_from_slice(mac_min);
    context[6..12].copy_from_slice(mac_max);
    context[12..44].copy_from_slice(nonce_min);
    context[44..76].copy_from_slice(nonce_max);

    let mut ptk_bytes = crate::crypto::SecretBuf::<48>::zeroed();
    kdf_sha256(
        pmk,
        b"Pairwise key expansion",
        &context,
        &mut ptk_bytes[..],
        crypto,
    )?;

    let mut kck = [0u8; 16];
    let mut kek = [0u8; 16];
    let mut tk = [0u8; 16];
    kck.copy_from_slice(&ptk_bytes[0..16]);
    kek.copy_from_slice(&ptk_bytes[16..32]);
    tk.copy_from_slice(&ptk_bytes[32..48]);
    Ok(Ptk { kck, kek, tk })
}

/// Compute the 16-byte EAPOL-Key MIC for AKM 8 / SAE (AES-128-CMAC per IEEE 802.11-2020
/// Table 12-11, Key Descriptor Version 0).
pub fn eapol_key_mic_cmac(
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
    crypto.aes128_cmac(kck, &tmp[..eapol_frame.len()])
}

/// Verify an AKM 8 (SAE) AES-128-CMAC EAPOL-Key MIC in constant time.
pub fn verify_eapol_key_mic_cmac(
    kck: &[u8; 16],
    eapol_frame: &[u8],
    crypto: &mut impl CryptoBackend,
) -> bool {
    if eapol_frame.len() < 97 {
        return false;
    }
    let Ok(expected) = eapol_key_mic_cmac(kck, eapol_frame, crypto) else {
        return false;
    };
    bool::from(expected.ct_eq(&eapol_frame[81..97]))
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

/// Integrity Group Temporal Key (IGTK) state for PMF / BIP-CMAC-128 (IEEE 802.11w),
/// scrubbed on drop.
pub struct IgtkSession {
    pub key: [u8; 16],
    pub key_id: u16,
    pub ipn: u64,
}

impl Drop for IgtkSession {
    fn drop(&mut self) {
        scrub_bytes(&mut self.key);
    }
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
    pub fn compute_bip_mic(
        key: &[u8; 16],
        mgmt_frame_with_mmie: &[u8],
        crypto: &mut impl CryptoBackend,
    ) -> Option<[u8; 8]> {
        if mgmt_frame_with_mmie.len() < 24 + 18 {
            return None;
        }
        let mmie_start = mgmt_frame_with_mmie.len() - 18;
        if mgmt_frame_with_mmie[mmie_start] != IE_MMIE || mgmt_frame_with_mmie[mmie_start + 1] != 16
        {
            return None;
        }
        let body_len = mmie_start + 10 - 24;
        let total = 20 + body_len + 8;
        if total > 256 {
            return None;
        }
        // IEEE 802.11-2020 §12.5.4.2 AAD: masked FC (2B) || A1 (6B) || A2 (6B) || A3 (6B).
        let mut msg = [0u8; 256];
        msg[0] = mgmt_frame_with_mmie[0];
        msg[1] = mgmt_frame_with_mmie[1] & 0xC7;
        msg[2..20].copy_from_slice(&mgmt_frame_with_mmie[4..22]);
        msg[20..20 + body_len].copy_from_slice(&mgmt_frame_with_mmie[24..mmie_start + 10]);
        let full = crypto.aes128_cmac(key, &msg[..total]).ok()?;
        let mut mic = [0u8; 8];
        mic.copy_from_slice(&full[..8]);
        Some(mic)
    }

    /// Verify the trailing MMIE of a received broadcast/multicast Deauth/Disassoc frame
    /// in constant time and enforce monotonic IPN replay protection.
    pub fn verify_mmie(&mut self, mgmt_frame: &[u8], crypto: &mut impl CryptoBackend) -> bool {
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
        let Some(expected) = Self::compute_bip_mic(&self.key, mgmt_frame, crypto) else {
            return false;
        };
        if bool::from(expected.ct_eq(&mmie[10..18])) {
            self.ipn = ipn;
            true
        } else {
            false
        }
    }
}

/// HKDF-Expand-SHA256 (`L <= 64`) using `CryptoBackend::hmac_sha256`.
fn hkdf_expand_sha256(
    prk: &[u8; 32],
    info: &[u8],
    out: &mut [u8],
    crypto: &mut impl CryptoBackend,
) -> Result<(), CryptoError> {
    let mut written = 0usize;
    let mut counter = 1u8;
    let mut prev = crate::crypto::SecretBuf::<32>::zeroed();
    let mut buf = crate::crypto::SecretBuf::<128>::zeroed();
    while written < out.len() {
        let mut len = 0usize;
        if counter > 1 {
            buf[..32].copy_from_slice(&prev[..]);
            len = 32;
        }
        if len + info.len() + 1 > buf.len() {
            return Err(CryptoError::InvalidLength);
        }
        buf[len..len + info.len()].copy_from_slice(info);
        len += info.len();
        buf[len] = counter;
        len += 1;
        let blk = crypto.hmac_sha256(prk, &buf[..len])?;
        prev.copy_from_slice(&blk);
        let take = (out.len() - written).min(32);
        out[written..written + take].copy_from_slice(&blk[..take]);
        written += take;
        counter = counter.wrapping_add(1);
    }
    Ok(())
}

/// Reduce a 48-byte big-endian unsigned integer modulo P-256 prime `p` into a `FieldElement`
/// in constant time (no secret-dependent branch).
fn reduce_48_mod_p(bytes: &[u8; 48]) -> FieldElement {
    // bytes = hi16 * 2^256 + lo32. 2^256 mod p = 2^224 - 2^192 - 2^96 + 1.
    const TWO_256_MOD_P: [u8; 32] = [
        0x00, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFE, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x01,
    ];
    let mut hi_be = [0u8; 32];
    hi_be[16..32].copy_from_slice(&bytes[0..16]);
    let mut lo_be = [0u8; 32];
    lo_be.copy_from_slice(&bytes[16..48]);

    let hi = FieldElement::from_bytes(&hi_be.into()).unwrap();
    let r_mod_p = FieldElement::from_bytes(&TWO_256_MOD_P.into()).unwrap();
    let mut sub = [0u8; 32];
    let mut borrow = 0u16;
    for i in (0..32).rev() {
        let d = u16::from(lo_be[i])
            .wrapping_sub(u16::from(P256_P_BE[i]))
            .wrapping_sub(borrow);
        sub[i] = d as u8;
        borrow = (d >> 8) & 1;
    }
    let lo_lt_p = u8::from(borrow != 0);
    let lo_reduced = ct_select_32(lo_lt_p, &lo_be, &sub);
    let lo = FieldElement::from_bytes(&lo_reduced.into()).unwrap();
    hi * r_mod_p + lo
}

/// RFC 9380 §6.6.2 / IEEE 802.11-2020 §12.4.4.2.3 constant-time Simplified SWU map to NIST P-256
/// (`a = -3`, `b = P256_B`, `Z = -10`).
fn sswu_map_to_p256(u: FieldElement) -> AffinePoint {
    const P256_B_BE: [u8; 32] = [
        0x5A, 0xC6, 0x35, 0xD8, 0xAA, 0x3A, 0x93, 0xE7, 0xB3, 0xEB, 0xBD, 0x55, 0x76, 0x98, 0x86,
        0xBC, 0x65, 0x1D, 0x06, 0xB0, 0xCC, 0x53, 0xB0, 0xF6, 0x3B, 0xCE, 0x3C, 0x3E, 0x27, 0xD2,
        0x60, 0x4B,
    ];
    let one = FieldElement::ONE;
    let a = -(one + one + one); // -3
    let b = FieldElement::from_bytes(&P256_B_BE.into()).unwrap();
    let two = one + one;
    let ten = (two + two + one) * two;
    let z = -ten; // Z = -10

    let tv1 = u.square() * z;
    let tv2 = tv1.square() + tv1;
    let tv2_zero = tv2.is_zero();
    let inv_tv2 = tv2.invert().unwrap_or(FieldElement::ZERO);
    let a_inv = a.invert().unwrap();
    let x1_nz = (-b * a_inv) * (one + inv_tv2);
    let x1_z = b * (z * a).invert().unwrap();
    let x1 = FieldElement::conditional_select(&x1_nz, &x1_z, tv2_zero);
    let gx1 = x1.square() * x1 + a * x1 + b;

    let x2 = tv1 * x1;
    let gx2 = x2.square() * x2 + a * x2 + b;

    let y1_opt = gx1.sqrt();
    let gx1_is_sq = y1_opt.is_some();
    let y1 = y1_opt.unwrap_or(FieldElement::ZERO);
    let y2 = gx2.sqrt().unwrap_or(FieldElement::ZERO);

    let x = FieldElement::conditional_select(&x2, &x1, gx1_is_sq);
    let mut y = FieldElement::conditional_select(&y2, &y1, gx1_is_sq);

    // Fix sign of y to match parity of u (RFC 9380 §6.6.2 step 11).
    let flip = y.is_odd() ^ u.is_odd();
    y = FieldElement::conditional_select(&y, &(-y), flip);

    let mut sec1 = [0u8; 65];
    sec1[0] = 0x04;
    sec1[1..33].copy_from_slice(&x.to_bytes());
    sec1[33..65].copy_from_slice(&y.to_bytes());
    let pt = EncodedPoint::from_bytes(sec1).expect("valid SSWU SEC1");
    Option::from(AffinePoint::from_encoded_point(&pt)).expect("SSWU point on P-256")
}

/// Derive the Group 19 (NIST P-256) Password Element intermediate `PT` via Hash-to-Element (H2E)
/// per IEEE 802.11-2020 §12.4.4.2.3.
pub fn derive_pt_h2e(
    passphrase: &[u8],
    ssid: &[u8],
    identifier: &[u8],
    crypto: &mut impl CryptoBackend,
) -> Result<AffinePoint, CryptoError> {
    if passphrase.len() + identifier.len() > 256 {
        return Err(CryptoError::InvalidLength);
    }
    let mut ikm = crate::crypto::SecretBuf::<256>::zeroed();
    ikm[..passphrase.len()].copy_from_slice(passphrase);
    ikm[passphrase.len()..passphrase.len() + identifier.len()].copy_from_slice(identifier);
    let pwd_seed = crate::crypto::SecretBuf::new(
        crypto.hmac_sha256(ssid, &ikm[..passphrase.len() + identifier.len()])?,
    );

    let mut val1 = crate::crypto::SecretBuf::<48>::zeroed();
    hkdf_expand_sha256(
        &pwd_seed,
        b"SAE Hash to Element u1 P1",
        &mut val1[..],
        crypto,
    )?;
    let p1 = sswu_map_to_p256(reduce_48_mod_p(&val1));

    let mut val2 = crate::crypto::SecretBuf::<48>::zeroed();
    hkdf_expand_sha256(
        &pwd_seed,
        b"SAE Hash to Element u2 P2",
        &mut val2[..],
        crypto,
    )?;
    let p2 = sswu_map_to_p256(reduce_48_mod_p(&val2));

    Ok((ProjectivePoint::from(p1) + ProjectivePoint::from(p2)).to_affine())
}

/// Derive the Group 19 (NIST P-256) H2E Password Element `PWE = val * PT`
/// per IEEE 802.11-2020 §12.4.4.2.3 (`val = (HKDF-Extract(0^32, max(mac) || min(mac)) mod (n - 1)) + 1`),
/// using `CryptoBackend::p256_point_mul`.
pub fn derive_pwe_h2e(
    pt: &AffinePoint,
    mac_a: &[u8; 6],
    mac_b: &[u8; 6],
    crypto: &mut impl CryptoBackend,
) -> Result<AffinePoint, CryptoError> {
    const P256_N_MINUS_1_BE: [u8; 32] = [
        0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        0xFF, 0xBC, 0xE6, 0xFA, 0xAD, 0xA7, 0x17, 0x9E, 0x84, 0xF3, 0xB9, 0xCA, 0xC2, 0xFC, 0x63,
        0x25, 0x50,
    ];
    let mut addrs = [0u8; 12];
    if mac_a >= mac_b {
        addrs[0..6].copy_from_slice(mac_a);
        addrs[6..12].copy_from_slice(mac_b);
    } else {
        addrs[0..6].copy_from_slice(mac_b);
        addrs[6..12].copy_from_slice(mac_a);
    }
    // HKDF-Extract(salt = 0^32, IKM = max(mac_a, mac_b) || min(mac_a, mac_b))
    let raw_val = crate::crypto::SecretBuf::new(crypto.hmac_sha256(&[0u8; 32], &addrs)?);
    // Constant-time `(raw_val mod (n - 1)) + 1` (since 2^256 < 2*(n - 1), one subtraction suffices).
    let mut sub = [0u8; 32];
    let mut borrow = 0u16;
    for i in (0..32).rev() {
        let d = u16::from(raw_val[i])
            .wrapping_sub(u16::from(P256_N_MINUS_1_BE[i]))
            .wrapping_sub(borrow);
        sub[i] = d as u8;
        borrow = (d >> 8) & 1;
    }
    let mut val_be =
        crate::crypto::SecretBuf::new(ct_select_32(u8::from(borrow != 0), &raw_val, &sub));
    scrub_bytes(&mut sub);
    // Add 1 (guaranteed not to overflow since val_be <= n - 2).
    let mut carry = 1u16;
    for i in (0..32).rev() {
        let s = u16::from(val_be[i]) + carry;
        val_be[i] = s as u8;
        carry = s >> 8;
    }

    let pt_sec1 = pt.to_encoded_point(false);
    let mut pt_x: [u8; 32] = pt_sec1
        .x()
        .ok_or(CryptoError::InvalidLength)?
        .as_slice()
        .try_into()
        .map_err(|_| CryptoError::InvalidLength)?;
    let mut pt_y: [u8; 32] = pt_sec1
        .y()
        .ok_or(CryptoError::InvalidLength)?
        .as_slice()
        .try_into()
        .map_err(|_| CryptoError::InvalidLength)?;

    let mul_res = crypto.p256_point_mul(&val_be, &pt_x, &pt_y);
    scrub_bytes(&mut pt_x);
    scrub_bytes(&mut pt_y);
    let (mut pwe_x, mut pwe_y) = mul_res?;
    let mut sec1 = crate::crypto::SecretBuf::<65>::zeroed();
    sec1[0] = 0x04;
    sec1[1..33].copy_from_slice(&pwe_x);
    sec1[33..65].copy_from_slice(&pwe_y);
    scrub_bytes(&mut pwe_x);
    scrub_bytes(&mut pwe_y);
    let enc = EncodedPoint::from_bytes(&sec1[..]).map_err(|_| CryptoError::InvalidLength)?;
    Option::from(AffinePoint::from_encoded_point(&enc)).ok_or(CryptoError::InvalidLength)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wifi_wpa2::SoftCrypto;

    #[test]
    fn sae_group19_two_party_handshake_agrees_on_pmk_and_confirms() {
        let mut c = SoftCrypto;
        let sta = [0x7c, 0x3e, 0x82, 0x65, 0xd8, 0x9d];
        let ap = [0x94, 0x83, 0xc4, 0xba, 0x5b, 0x0e];
        let pass = b"correct horse battery staple";

        let pwe_sta = derive_pwe_hnp(pass, &sta, &ap, &mut c)
            .expect("STA PWE ok")
            .expect("STA PWE");
        let pwe_ap = derive_pwe_hnp(pass, &ap, &sta, &mut c)
            .expect("AP PWE ok")
            .expect("AP PWE");
        assert_eq!(pwe_sta, pwe_ap);

        let mut sta_sae =
            SaeSession::new(pwe_sta, [0x11; 32], [0x22; 32], &mut c).expect("STA session");
        let mut ap_sae =
            SaeSession::new(pwe_ap, [0x33; 32], [0x44; 32], &mut c).expect("AP session");

        let sta_wire = sta_sae.own_commit().to_bytes();
        let ap_wire = ap_sae.own_commit().to_bytes();
        let sta_commit = SaeCommit::from_bytes(&sta_wire).expect("decode STA commit");
        let ap_commit = SaeCommit::from_bytes(&ap_wire).expect("decode AP commit");

        let sta_keys = sta_sae
            .process_peer_commit(&ap_commit, &mut c)
            .expect("STA keys");
        let ap_keys = ap_sae
            .process_peer_commit(&sta_commit, &mut c)
            .expect("AP keys");
        assert_eq!(sta_keys.kck, ap_keys.kck);
        assert_eq!(sta_keys.pmk, ap_keys.pmk);
        assert_eq!(sta_keys.pmkid, ap_keys.pmkid);

        // Reflection attack must be rejected.
        assert!(sta_sae.process_peer_commit(&sta_commit, &mut c).is_none());

        // Confirm roundtrip + tamper rejection.
        let sta_confirm = sta_sae
            .build_confirm(&sta_keys.kck, &ap_commit, &mut c)
            .expect("STA confirm");
        let ap_confirm = ap_sae
            .build_confirm(&ap_keys.kck, &sta_commit, &mut c)
            .expect("AP confirm");
        assert!(ap_sae.verify_peer_confirm(&ap_keys.kck, &sta_commit, &sta_confirm, &mut c));
        assert!(sta_sae.verify_peer_confirm(&sta_keys.kck, &ap_commit, &ap_confirm, &mut c));

        let mut bad_confirm = ap_confirm;
        bad_confirm[10] ^= 0x01;
        assert!(!sta_sae.verify_peer_confirm(&sta_keys.kck, &ap_commit, &bad_confirm, &mut c));
    }

    #[test]
    fn akm8_ptk_and_eapol_sha256_mic_verify() {
        let mut c = SoftCrypto;
        let pmk = [0x5Au8; 32];
        let aa = [0x94, 0x83, 0xc4, 0xba, 0x5b, 0x0e];
        let spa = [0x7c, 0x3e, 0x82, 0x65, 0xd8, 0x9d];
        let anonce = [0xA1; 32];
        let snonce = [0xB2; 32];

        let ptk1 = derive_ptk_sha256(&pmk, &aa, &spa, &anonce, &snonce, &mut c).expect("ptk1");
        let ptk2 = derive_ptk_sha256(&pmk, &aa, &spa, &anonce, &snonce, &mut c).expect("ptk2");
        assert_eq!(ptk1.kck, ptk2.kck);
        assert_eq!(ptk1.kek, ptk2.kek);
        assert_eq!(ptk1.tk, ptk2.tk);

        let mut eapol = [0u8; 121];
        eapol[0] = 1;
        eapol[1] = 3;
        eapol[4] = 2;
        let mic = eapol_key_mic_cmac(&ptk1.kck, &eapol, &mut c).expect("mic");
        eapol[81..97].copy_from_slice(&mic);
        assert!(verify_eapol_key_mic_cmac(&ptk1.kck, &eapol, &mut c));

        eapol[50] ^= 0x80;
        assert!(!verify_eapol_key_mic_cmac(&ptk1.kck, &eapol, &mut c));
    }

    #[test]
    fn bip_cmac_128_mmie_verifies_and_rejects_replay_or_tamper() {
        let mut c = SoftCrypto;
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
        let mic = IgtkSession::compute_bip_mic(&igtk.key, &frame, &mut c).expect("BIP MIC");
        frame[mmie + 10..mmie + 18].copy_from_slice(&mic);

        // Changing management subtype (0xC0 Deauth -> 0xA0 Disassoc) must change the BIP MIC.
        let mut disassoc = frame;
        disassoc[0] = 0xA0;
        let disassoc_mic =
            IgtkSession::compute_bip_mic(&igtk.key, &disassoc, &mut c).expect("disassoc MIC");
        assert_ne!(mic, disassoc_mic);

        assert!(igtk.verify_mmie(&frame, &mut c));
        assert_eq!(igtk.ipn, 2);
        // Replay with same IPN must fail.
        assert!(!igtk.verify_mmie(&frame, &mut c));

        // Next IPN with tampered reason code must fail.
        frame[mmie + 4] = 3;
        let mic3 = IgtkSession::compute_bip_mic(&igtk.key, &frame, &mut c).expect("BIP MIC 3");
        frame[mmie + 10..mmie + 18].copy_from_slice(&mic3);
        frame[24] ^= 0x01;
        assert!(!igtk.verify_mmie(&frame, &mut c));
    }

    #[test]
    fn sae_h2e_two_party_handshake_agrees_on_pmk_and_confirms() {
        let mut c = SoftCrypto;
        // Independent IEEE 802.11-2020 §12.4.4.2.3 Group 19 H2E vector
        // (ssid="byteme", password="thisisreallysecret", mac1=02:00:00:00:00:01, mac2=02:00:00:00:00:02).
        let pt_vec = derive_pt_h2e(b"thisisreallysecret", b"byteme", b"", &mut c).expect("H2E PT");
        let pt_enc = pt_vec.to_encoded_point(false);
        assert_eq!(
            pt_enc.x().unwrap().as_slice(),
            &[
                0x3b, 0xd1, 0x7b, 0x37, 0x71, 0x23, 0x90, 0x81, 0x4b, 0x60, 0x4f, 0x8f, 0x44, 0x8e,
                0x1d, 0xf0, 0x1c, 0xab, 0x8e, 0xd7, 0x44, 0x71, 0x49, 0x4b, 0x73, 0xcb, 0x12, 0x04,
                0x58, 0xeb, 0x4a, 0xa8,
            ]
        );
        assert_eq!(
            pt_enc.y().unwrap().as_slice(),
            &[
                0x7d, 0x17, 0xb0, 0x42, 0xe4, 0x0d, 0xd6, 0x45, 0xd4, 0x98, 0xf0, 0x90, 0x6a, 0x53,
                0x60, 0x6a, 0xe3, 0x58, 0xd0, 0x16, 0xbd, 0xb5, 0x57, 0xe7, 0x55, 0xa2, 0xa2, 0x09,
                0xe1, 0x05, 0x5d, 0x72,
            ]
        );
        let pwe_vec = derive_pwe_h2e(
            &pt_vec,
            &[0x02, 0x00, 0x00, 0x00, 0x00, 0x01],
            &[0x02, 0x00, 0x00, 0x00, 0x00, 0x02],
            &mut c,
        )
        .expect("H2E PWE");
        let pwe_enc = pwe_vec.to_encoded_point(false);
        assert_eq!(
            pwe_enc.x().unwrap().as_slice(),
            &[
                0x6e, 0x27, 0x7f, 0x9e, 0x5f, 0x70, 0xa4, 0xdb, 0x4a, 0xfd, 0x0c, 0x7d, 0xb4, 0xb1,
                0x55, 0xd8, 0x99, 0x6d, 0x88, 0x8f, 0xc0, 0xd7, 0x65, 0xd5, 0x5a, 0x34, 0x54, 0xe3,
                0x38, 0x7f, 0x8c, 0xa0,
            ]
        );
        assert_eq!(
            pwe_enc.y().unwrap().as_slice(),
            &[
                0xdf, 0x90, 0xbf, 0x29, 0x9b, 0x2d, 0x28, 0xe1, 0x2a, 0x3a, 0x0a, 0x08, 0x4c, 0x79,
                0xc1, 0x8a, 0x42, 0xf9, 0xa6, 0x56, 0xd5, 0x92, 0x09, 0x4a, 0x34, 0x3a, 0xde, 0xc3,
                0x11, 0x24, 0x9b, 0xc0,
            ]
        );

        let sta_mac = [0x7c, 0x3e, 0x82, 0x65, 0xd8, 0x9c];
        let ap_mac = [0x94, 0x83, 0xc4, 0xba, 0x5b, 0x0e];

        let pt = derive_pt_h2e(b"hunter2-h2e", b"TestH2E", b"", &mut c).expect("H2E PT");
        let mut sta =
            SaeSession::from_pt(&pt, &sta_mac, &ap_mac, [0x13u8; 32], [0x29u8; 32], &mut c)
                .expect("STA H2E session");
        let ap = SaeSession::from_pt(&pt, &ap_mac, &sta_mac, [0x37u8; 32], [0x4Bu8; 32], &mut c)
            .expect("AP H2E session");

        let sta_keys = sta
            .process_peer_commit(ap.own_commit(), &mut c)
            .expect("STA keys");
        let ap_keys = ap
            .process_peer_commit(sta.own_commit(), &mut c)
            .expect("AP keys");
        assert_eq!(sta_keys.pmk, ap_keys.pmk);
        assert_eq!(sta_keys.kck, ap_keys.kck);
        assert_eq!(sta_keys.pmkid, ap_keys.pmkid);

        let sta_conf = sta
            .build_confirm(&sta_keys.kck, ap.own_commit(), &mut c)
            .expect("STA confirm");
        assert!(ap.verify_peer_confirm(&ap_keys.kck, sta.own_commit(), &sta_conf, &mut c));
    }
}
