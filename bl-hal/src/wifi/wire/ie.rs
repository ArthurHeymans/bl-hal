//! Information elements.

use zerocopy::byteorder::little_endian::U16;
#[cfg(feature = "wifi-ht")]
use zerocopy::byteorder::little_endian::U32;
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

pub(crate) const SSID: u8 = 0;
pub(crate) const SUPPORTED_RATES: u8 = 1;
pub(crate) const DS_PARAMETER: u8 = 3;
pub(crate) const TIM: u8 = 5;
#[cfg(feature = "wifi-ht")]
pub(crate) const HT_CAPABILITIES: u8 = 45;
pub(crate) const RSN: u8 = 48;
#[cfg(feature = "wifi-net")]
pub(crate) const VENDOR: u8 = 221;
pub(crate) const RSNXE: u8 = 244;
/// The first octet of the body extends the element ID.
#[cfg(feature = "wifi-he")]
pub(crate) const EXTENSION: u8 = 255;
#[cfg(feature = "wifi-he")]
pub(crate) const EXT_HE_CAPABILITIES: u8 = 35;
#[cfg(feature = "wifi-he")]
pub(crate) const EXT_HE_OPERATION: u8 = 36;

/// Borrow each complete element as `(id, body)`. Stops at a truncated one.
pub(crate) fn elements(mut rest: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    core::iter::from_fn(move || {
        let [id, len, tail @ ..] = rest else {
            return None;
        };
        let (body, tail) = tail.split_at_checked(usize::from(*len))?;
        rest = tail;
        Some((*id, body))
    })
}

/// A cipher or AKM suite selector: an OUI and a type.
pub(crate) type Suite = [u8; 4];

/// A suite or key data type of the IEEE 802.11 OUI.
pub(super) const fn rsn_suite(kind: u8) -> Suite {
    [0x00, 0x0F, 0xAC, kind]
}

#[cfg(feature = "wifi-net")]
pub(crate) const CIPHER_CCMP: Suite = rsn_suite(4);
#[cfg(feature = "wifi-wpa3")]
pub(crate) const CIPHER_BIP_CMAC: Suite = rsn_suite(6);
#[cfg(feature = "wifi-net")]
pub(crate) const AKM_PSK: Suite = rsn_suite(2);
pub(crate) const AKM_SAE: Suite = rsn_suite(8);

/// RSN Capabilities.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    FromBytes,
    IntoBytes,
    Immutable,
    KnownLayout,
    Unaligned,
)]
#[repr(transparent)]
pub(crate) struct RsnCapabilities(U16);

impl RsnCapabilities {
    const MFP_REQUIRED: u16 = 1 << 6;
    const MFP_CAPABLE: u16 = 1 << 7;
    const SPP_AMSDU_REQUIRED: u16 = 1 << 11;

    pub(crate) const NONE: Self = Self(U16::ZERO);
    #[cfg(feature = "wifi-wpa3")]
    pub(crate) const MFP: Self = Self(U16::new(Self::MFP_REQUIRED | Self::MFP_CAPABLE));

    pub(crate) const fn mfp_required(self) -> bool {
        self.0.get() & Self::MFP_REQUIRED != 0
    }

    pub(crate) const fn mfp_capable(self) -> bool {
        self.0.get() & Self::MFP_CAPABLE != 0
    }

    pub(crate) const fn spp_amsdu_required(self) -> bool {
        self.0.get() & Self::SPP_AMSDU_REQUIRED != 0
    }
}

/// What a peer's RSN element says. Fields after the group cipher are optional on the air, and
/// a malformed list hides everything behind it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rsn {
    pub group_cipher: Suite,
    pub sae: bool,
    pub capabilities: RsnCapabilities,
}

impl Rsn {
    pub(crate) fn parse(body: &[u8]) -> Option<Self> {
        let ([_, _, group_cipher @ ..], rest) = body.split_first_chunk::<6>()?;
        let mut rsn = Self {
            group_cipher: *group_cipher,
            sae: false,
            capabilities: RsnCapabilities::NONE,
        };
        let Some((_pairwise, rest)) = suite_list(rest) else {
            return Some(rsn);
        };
        let Some((akms, rest)) = suite_list(rest) else {
            return Some(rsn);
        };
        rsn.sae = akms.contains(&AKM_SAE);
        if let Ok((capabilities, _)) = RsnCapabilities::read_from_prefix(rest) {
            rsn.capabilities = capabilities;
        }
        Some(rsn)
    }
}

/// Split a counted suite list from the front of `bytes`.
fn suite_list(bytes: &[u8]) -> Option<(&[Suite], &[u8])> {
    let (count, rest) = U16::read_from_prefix(bytes).ok()?;
    <[Suite]>::ref_from_prefix_with_elems(rest, usize::from(count.get())).ok()
}

/// RSNXE octet 0: SAE hash-to-element.
pub(crate) const RSNXE_H2E: u8 = 1 << 5;

/// HT Capabilities element.
#[cfg(feature = "wifi-ht")]
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(crate) struct HtCapabilities {
    pub info: U16,
    /// Maximum A-MPDU length exponent in bits 0..=1, minimum MPDU spacing in bits 2..=4.
    pub ampdu: u8,
    pub mcs_set: [u8; 16],
    pub extended: U16,
    pub beamforming: U32,
    pub antenna_selection: u8,
}

/// HE Capabilities of a 20 MHz device, after the extension ID.
#[cfg(feature = "wifi-he")]
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(crate) struct HeCapabilities {
    pub mac: [u8; 6],
    pub phy: [u8; 11],
    pub rx_mcs: U16,
    pub tx_mcs: U16,
}

#[cfg(feature = "wifi-he")]
impl HeCapabilities {
    /// PHY octet 1: LDPC coding.
    pub(crate) const PHY1_LDPC: u8 = 1 << 5;
    /// PHY octet 1: 1x HE-LTF with a 0.8 us guard interval.
    pub(crate) const PHY1_SHORT_GI: u8 = 1 << 6;
}

/// Start of the HE Operation element, after the extension ID.
#[cfg(feature = "wifi-he")]
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(crate) struct HeOperation {
    pub params: [u8; 3],
    pub bss_color: u8,
    pub basic_mcs: U16,
}

#[cfg(feature = "wifi-he")]
impl HeOperation {
    /// Parameters octet 0: stations must use target wake time.
    pub(crate) const TWT_REQUIRED: u8 = 1 << 3;
}

/// Length of the BIP-CMAC-128 message integrity code.
#[cfg(feature = "wifi-wpa3")]
pub(crate) const BIP_MIC_LEN: usize = 8;

/// Management MIC element with its ID and length. It ends every protected group-addressed
/// management frame.
#[cfg(feature = "wifi-wpa3")]
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(crate) struct Mmie {
    pub id: u8,
    pub len: u8,
    pub key_id: U16,
    /// Little-endian packet number.
    pub ipn: [u8; 6],
    pub mic: [u8; BIP_MIC_LEN],
}

#[cfg(feature = "wifi-wpa3")]
impl Mmie {
    pub(crate) const ID: u8 = 76;
    pub(crate) const LEN: u8 = (size_of::<Self>() - 2) as u8;
}
