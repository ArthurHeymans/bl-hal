//! Everything in the 4-way handshake that depends on the authentication and key management
//! suite. Both the station and the access point go through here.

use subtle::ConstantTimeEq;
use zerocopy::FromBytes;
use zerocopy::byteorder::little_endian::U16;

use super::wire::Writer;
use super::wire::eapol::{KeyFrame, KeyHeader, KeyInfo};
use super::wire::ie::{self, RsnCapabilities, Suite};
use crate::crypto::Error as CryptoError;
use crate::wifi_wpa2::{CryptoBackend, KeyContext, Ptk, derive_ptk};
#[cfg(feature = "wifi-wpa3")]
use crate::wifi_wpa3::derive_ptk_sha256;

/// Longest EAPOL-Key frame whose MIC we check.
const MAX_EAPOL: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Akm {
    /// WPA2-Personal.
    Psk,
    /// WPA3-Personal.
    #[cfg(feature = "wifi-wpa3")]
    Sae,
}

impl Akm {
    /// Write the RSN element both sides send for this suite: CCMP and one AKM. SAE requires
    /// management frame protection.
    pub(crate) fn write_rsn(self, group_cipher: Suite, w: &mut Writer<'_>) {
        const VERSION: U16 = U16::new(1);
        const ONE: U16 = U16::new(1);
        w.element(ie::RSN, |w| {
            w.put(&VERSION).put(&group_cipher);
            w.put(&ONE).put(&ie::CIPHER_CCMP);
            match self {
                Self::Psk => {
                    w.put(&ONE).put(&ie::AKM_PSK);
                    w.put(&RsnCapabilities::NONE);
                }
                #[cfg(feature = "wifi-wpa3")]
                Self::Sae => {
                    let no_pmkids = U16::ZERO;
                    w.put(&ONE).put(&ie::AKM_SAE).put(&RsnCapabilities::MFP);
                    w.put(&no_pmkids).put(&ie::CIPHER_BIP_CMAC);
                }
            }
        });
    }

    /// Descriptor version bits of Key Information.
    pub(crate) const fn descriptor(self) -> KeyInfo {
        match self {
            Self::Psk => KeyInfo::HMAC_SHA1_AES,
            #[cfg(feature = "wifi-wpa3")]
            Self::Sae => KeyInfo::empty(),
        }
    }

    pub(crate) fn derive_ptk(
        self,
        pmk: &[u8; 32],
        context: &KeyContext<'_>,
        crypto: &mut impl CryptoBackend,
    ) -> Result<Ptk, CryptoError> {
        match self {
            Self::Psk => derive_ptk(pmk, context, crypto),
            #[cfg(feature = "wifi-wpa3")]
            Self::Sae => derive_ptk_sha256(pmk, context, crypto),
        }
    }

    /// MIC over a frame whose MIC field is zero.
    fn mic(
        self,
        kck: &[u8; 16],
        frame: &[u8],
        crypto: &mut impl CryptoBackend,
    ) -> Result<[u8; 16], CryptoError> {
        match self {
            Self::Psk => {
                let digest = crypto.hmac_sha1(kck, frame)?;
                Ok(core::array::from_fn(|i| digest[i]))
            }
            #[cfg(feature = "wifi-wpa3")]
            Self::Sae => crypto.aes128_cmac(kck, frame),
        }
    }

    /// Fill in the MIC of a complete EAPOL-Key frame.
    pub(crate) fn sign(
        self,
        kck: &[u8; 16],
        frame: &mut [u8],
        crypto: &mut impl CryptoBackend,
    ) -> Result<(), CryptoError> {
        let mic = self.mic(kck, frame, crypto)?;
        let (header, _) =
            KeyHeader::mut_from_prefix(frame).map_err(|_| CryptoError::InvalidLength)?;
        header.mic = mic;
        Ok(())
    }

    /// Check the MIC of a received frame in constant time. An engine error counts as a mismatch,
    /// so the peer's retransmission gets another try.
    pub(crate) fn verify(
        self,
        kck: &[u8; 16],
        frame: &KeyFrame<'_>,
        crypto: &mut impl CryptoBackend,
    ) -> bool {
        let mut copy = [0u8; MAX_EAPOL];
        let Some(copy) = copy.get_mut(..frame.authenticated.len()) else {
            return false;
        };
        copy.copy_from_slice(frame.authenticated);
        let Ok((header, _)) = KeyHeader::mut_from_prefix(copy) else {
            return false;
        };
        header.mic = [0; 16];
        self.mic(kck, copy, crypto)
            .is_ok_and(|mic| bool::from(mic.ct_eq(&frame.header.mic)))
    }
}

/// Announce SAE hash-to-element in an RSN Extension element.
#[cfg(feature = "wifi-wpa3")]
pub(crate) fn write_h2e(w: &mut Writer<'_>) {
    w.element(ie::RSNXE, |w| {
        w.put(&ie::RSNXE_H2E);
    });
}

#[cfg(all(test, feature = "wifi-wpa3"))]
mod tests {
    use super::super::wire::eapol::Message;
    use super::super::wire::kde::{self, Gtk, Igtk};
    use super::*;
    use crate::wifi_wpa2::{SoftCrypto, aes_key_unwrap, derive_pmk};

    /// Follow a handshake between wpa_supplicant 2.12 as access point and a BL618 station.
    /// The expected keys come from an independent decoder. `capture` holds the four EAPOL frames back to back. Returns the decrypted key data.
    fn replay(akm: Akm, pmk: &[u8; 32], capture: &[u8]) -> ([u8; 256], usize) {
        let crypto = &mut SoftCrypto;
        let mut rest = capture;
        let [m1, m2, m3, m4] =
            [Message::M1, Message::M2, Message::M3, Message::M4].map(|expected| {
                let frame = KeyFrame::parse(rest).expect("EAPOL-Key frame");
                assert_eq!(frame.message, expected);
                rest = &rest[frame.authenticated.len()..];
                frame
            });
        assert!(rest.is_empty());

        let context = KeyContext {
            authenticator: &[0x98, 0x5f, 0x41, 0x18, 0x76, 0x17],
            supplicant: &[0x7c, 0x3e, 0x82, 0x65, 0xd8, 0x9d],
            anonce: &m1.header.nonce,
            snonce: &m2.header.nonce,
        };
        let ptk = akm.derive_ptk(pmk, &context, crypto).unwrap();
        for frame in [&m2, &m3, &m4] {
            assert!(akm.verify(&ptk.kck, frame, crypto));
        }
        let mut forged = [0; 256];
        let forged = &mut forged[..m3.authenticated.len()];
        forged.copy_from_slice(m3.authenticated);
        *forged.last_mut().unwrap() ^= 1;
        assert!(!akm.verify(&ptk.kck, &KeyFrame::parse(forged).unwrap(), crypto));

        let mut plain = [0; 256];
        let len = aes_key_unwrap(&ptk.kek, m3.data, &mut plain, crypto).expect("key data");
        (plain, len)
    }

    #[test]
    fn captured_wpa2_handshake_yields_the_group_key() {
        let pmk = derive_pmk(b"hwt-test-pass", b"hwt-host", &mut SoftCrypto).unwrap();
        let capture = include_bytes!("../../tests/data/handshake-wpa2.bin");
        let (plain, len) = replay(Akm::Psk, &pmk, capture);
        let gtk: &Gtk = kde::find(&plain[..len]).expect("GTK");
        assert_eq!(
            (gtk.key_id(), u128::from_be_bytes(gtk.key)),
            (2, 0x37421d3c_4c5afff2_119507b9_7b8e09c5)
        );
    }

    #[test]
    fn captured_wpa3_handshake_yields_both_group_keys() {
        // SAE derives a fresh PMK for each session.
        let pmk = [
            0xce, 0x61, 0xf7, 0xd3, 0xb8, 0x61, 0x7f, 0x12, 0x57, 0x78, 0xed, 0x3a, 0x56, 0x5f,
            0x5e, 0x30, 0x91, 0x30, 0xf5, 0x61, 0xf3, 0xe3, 0xae, 0x85, 0x80, 0xcd, 0x18, 0x60,
            0x0c, 0xdc, 0x5b, 0xf8,
        ];
        let capture = include_bytes!("../../tests/data/handshake-wpa3.bin");
        let (plain, len) = replay(Akm::Sae, &pmk, capture);
        let gtk: &Gtk = kde::find(&plain[..len]).expect("GTK");
        let igtk: &Igtk = kde::find(&plain[..len]).expect("IGTK");
        assert_eq!(
            (gtk.key_id(), u128::from_be_bytes(gtk.key)),
            (2, 0x27e28725_b1e06fb5_c0ca5d0e_b296a74a)
        );
        assert_eq!(
            (igtk.key_id.get(), u128::from_be_bytes(igtk.key)),
            (5, 0x5b76bbab_44c074ec_bed6e45f_169ac3e3)
        );
    }
}
