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
