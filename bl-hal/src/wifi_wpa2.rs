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

type HmacSha1 = Hmac<Sha1>;
type Aes128Ccm = Ccm<Aes128, U8, U13>;

/// Standard CCMP (AES-128) cipher suite selector (`00-0F-AC-04`).
pub const CIPHER_CCMP: [u8; 4] = [0x00, 0x0F, 0xAC, 0x04];

/// Pairwise Transient Key (PTK) derived via IEEE 802.11i PRF-384 (48 bytes).
#[derive(Clone, Copy)]
pub struct Ptk {
    /// EAPOL-Key Confirmation Key (KCK, 16 bytes) for HMAC-SHA1-128 MIC.
    pub kck: [u8; 16],
    /// EAPOL-Key Encryption Key (KEK, 16 bytes) for RFC 3394 AES Key Unwrap.
    pub kek: [u8; 16],
    /// Temporal Key (TK, 16 bytes) for AES-128-CCM unicast data encryption.
    pub tk: [u8; 16],
}

/// Derive the 32-byte Pairwise Master Key (PMK) from a WPA2-PSK passphrase and SSID
/// (`PBKDF2-HMAC-SHA1`, 4096 iterations).
pub fn derive_pmk(passphrase: &[u8], ssid: &[u8]) -> [u8; 32] {
    let mut pmk = [0u8; 32];
    pbkdf2_hmac::<Sha1>(passphrase, ssid, 4096, &mut pmk);
    pmk
}

/// Derive the 48-byte PTK (KCK || KEK || TK) using IEEE 802.11i PRF-384.
pub fn derive_ptk(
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

    let mut ptk_bytes = [0u8; 60];
    for i in 0u8..3 {
        let mut mac = <HmacSha1 as Mac>::new_from_slice(pmk).expect("HMAC key size");
        mac.update(b"Pairwise key expansion\0");
        mac.update(mac_min);
        mac.update(mac_max);
        mac.update(nonce_min);
        mac.update(nonce_max);
        mac.update(&[i]);
        let out = mac.finalize().into_bytes();
        let off = usize::from(i) * 20;
        ptk_bytes[off..off + 20].copy_from_slice(&out);
    }

    let mut kck = [0u8; 16];
    let mut kek = [0u8; 16];
    let mut tk = [0u8; 16];
    kck.copy_from_slice(&ptk_bytes[0..16]);
    kek.copy_from_slice(&ptk_bytes[16..32]);
    tk.copy_from_slice(&ptk_bytes[32..48]);
    Ptk { kck, kek, tk }
}

/// Compute the 16-byte EAPOL-Key MIC (HMAC-SHA1-128, Key Descriptor Version 2) over an EAPOL
/// frame whose MIC field (`bytes[81..97]`) is zeroed. Uses `SEC_ENG` hardware SHA-1 when
/// `hw_sha` is `Some`.
pub fn eapol_key_mic_hw(
    kck: &[u8; 16],
    eapol_frame: &[u8],
    hw_sha: Option<&mut crate::crypto::Sha256<'_>>,
) -> [u8; 16] {
    if let Some(sha) = hw_sha
        && eapol_frame.len() <= 256
    {
        let mut tmp = [0u8; 256];
        tmp[..eapol_frame.len()].copy_from_slice(eapol_frame);
        if eapol_frame.len() >= 97 {
            tmp[81..97].fill(0);
        }
        if let Ok(full) = sha.hmac_sha1(kck, &tmp[..eapol_frame.len()]) {
            let mut mic = [0u8; 16];
            mic.copy_from_slice(&full[..16]);
            return mic;
        }
    }
    eapol_key_mic(kck, eapol_frame)
}

/// Compute the 16-byte EAPOL-Key MIC (HMAC-SHA1-128, Key Descriptor Version 2) over an EAPOL
/// frame whose MIC field (`bytes[81..97]`) is zeroed.
pub fn eapol_key_mic(kck: &[u8; 16], eapol_frame: &[u8]) -> [u8; 16] {
    let mut mac = <HmacSha1 as Mac>::new_from_slice(kck).expect("HMAC key size");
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

/// Verify an EAPOL-Key MIC in constant time, using `SEC_ENG` hardware SHA-1 when `hw_sha` is `Some`.
pub fn verify_eapol_key_mic_hw(
    kck: &[u8; 16],
    eapol_frame: &[u8],
    hw_sha: Option<&mut crate::crypto::Sha256<'_>>,
) -> bool {
    if eapol_frame.len() < 97 {
        return false;
    }
    let expected = eapol_key_mic_hw(kck, eapol_frame, hw_sha);
    bool::from(expected.ct_eq(&eapol_frame[81..97]))
}

/// Verify an EAPOL-Key MIC in constant time.
#[allow(dead_code)]
pub fn verify_eapol_key_mic(kck: &[u8; 16], eapol_frame: &[u8]) -> bool {
    verify_eapol_key_mic_hw(kck, eapol_frame, None)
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

/// RFC 3394 AES-128 Key Unwrap, using `SEC_ENG` hardware AES-128 when `hw_aes` is `Some`.
pub fn aes_key_unwrap_hw(
    kek: &[u8; 16],
    wrapped: &[u8],
    out: &mut [u8],
    mut hw_aes: Option<&mut crate::crypto::Aes<'_>>,
) -> Option<usize> {
    if wrapped.len() < 24 || !wrapped.len().is_multiple_of(8) {
        return None;
    }
    let n = (wrapped.len() / 8) - 1;
    let out_len = n * 8;
    if out.len() < out_len {
        return None;
    }

    let sw_cipher = if hw_aes.is_none() {
        Some(Aes128::new(GenericArray::from_slice(kek)))
    } else {
        None
    };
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
            if let Some(aes) = hw_aes.as_deref_mut() {
                aes.decrypt_ecb(crate::crypto::AesKey::Aes128(kek), &blk_in, &mut blk_out)
                    .ok()?;
            } else if let Some(cipher) = &sw_cipher {
                let mut ga = GenericArray::clone_from_slice(&blk_in);
                cipher.decrypt_block(&mut ga);
                blk_out.copy_from_slice(&ga);
            }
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

/// RFC 3394 AES-128 Key Unwrap. Returns the unwrapped plaintext length (`wrapped.len() - 8`) on
/// integrity check success, or `None` on bad length or IV mismatch.
#[allow(dead_code)]
pub fn aes_key_unwrap(kek: &[u8; 16], wrapped: &[u8], out: &mut [u8]) -> Option<usize> {
    aes_key_unwrap_hw(kek, wrapped, out, None)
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
#[derive(Clone, Copy)]
pub(crate) enum Pairwise {
    Host([u8; 16]),
    #[cfg(feature = "wifi-ht")]
    Nxmac,
}

/// Active WPA2 AES-128-CCM (CCMP) encryption/decryption session state.
#[derive(Clone, Copy)]
pub struct CcmpSession {
    pub(crate) pairwise: Pairwise,
    tx_pn: u64,
    rx_ptk_pn: [u64; 17],
    gtk: Option<(u8, [u8; 16])>,
    rx_gtk_pn: [u64; 17],
}

/// Authenticated but not yet released from the RX reorder window.
#[derive(Clone, Copy)]
pub(crate) struct RxPn {
    group: bool,
    queue: usize,
    pn: u64,
}

impl CcmpSession {
    /// Create a new CCMP session from the negotiated PTK TK and optional GTK.
    pub fn new(pairwise: Pairwise, gtk: Option<(u8, [u8; 16])>) -> Self {
        Self {
            pairwise,
            tx_pn: 0,
            rx_ptk_pn: [0; 17],
            gtk,
            rx_gtk_pn: [0; 17],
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
    ///
    /// Uses `SEC_ENG` hardware AES-128 when `hw_aes` is `Some`, falling back to software AES-128.
    pub fn encrypt_data_mpdu(
        &mut self,
        hdr: &[u8],
        payload_len: usize,
        out: &mut [u8],
        hw_aes: Option<&mut crate::crypto::Aes<'_>>,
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

        if let Some(aes) = hw_aes {
            let tag = aes
                .ccm_encrypt_128(
                    tk,
                    &nonce,
                    &aad[..aad_len],
                    &mut out[payload_start..payload_end],
                )
                .ok()?;
            out[payload_end..payload_end + 8].copy_from_slice(&tag);
        } else {
            let cipher = Aes128Ccm::new(GenericArray::from_slice(tk));
            let tag = cipher
                .encrypt_in_place_detached(
                    GenericArray::from_slice(&nonce),
                    &aad[..aad_len],
                    &mut out[payload_start..payload_end],
                )
                .ok()?;
            out[payload_end..payload_end + 8].copy_from_slice(&tag);
        }
        Some(total_len)
    }

    /// Authenticate and decrypt the protected body of a three-address MPDU
    /// in place. The body includes the CCMP header and MIC, but not the FCS.
    ///
    /// Uses `SEC_ENG` hardware AES-128 when `hw_aes` is `Some`, falling back to software AES-128.
    /// Returns the plaintext and packet number to release in sequence order.
    pub fn decrypt_data_mpdu<'a>(
        &mut self,
        hdr: &[u8],
        body: &'a mut [u8],
        #[cfg(feature = "wifi-ht")] status: crate::wifi::RxStatus,
        hw_aes: Option<&mut crate::crypto::Aes<'_>>,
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

        let queue = if is_qos {
            usize::from(hdr[24] & 15)
        } else {
            16
        };
        let is_group = (hdr[4] & 1) != 0;
        let key = if is_group {
            let (gtk_id, gtk) = self.gtk?;
            if key_id != gtk_id || pn <= self.rx_gtk_pn[queue] {
                return None;
            }
            Pairwise::Host(gtk)
        } else {
            if key_id != 0 || pn <= self.rx_ptk_pn[queue] {
                return None;
            }
            self.pairwise
        };

        let packet = RxPn {
            group: is_group,
            queue,
            pn,
        };

        #[cfg(not(feature = "wifi-ht"))]
        let Pairwise::Host(key) = key;
        #[cfg(feature = "wifi-ht")]
        let key = match key {
            Pairwise::Host(key) => key,
            Pairwise::Nxmac => return status.pairwise_ccmp().then_some((payload, packet)),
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
        if let Some(aes) = hw_aes {
            if !aes
                .ccm_decrypt_128(&key, &nonce, &aad[..aad_len], payload, tag)
                .ok()?
            {
                return None;
            }
        } else {
            let tag = GenericArray::from_slice(tag);
            let cipher = Aes128Ccm::new(GenericArray::from_slice(&key));
            cipher
                .decrypt_in_place_detached(
                    GenericArray::from_slice(&nonce),
                    &aad[..aad_len],
                    payload,
                    tag,
                )
                .ok()?;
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
        let last = &mut counters[packet.queue];
        if packet.pn <= *last {
            return None;
        }
        *last = packet.pn;
        Some(())
    }
}
