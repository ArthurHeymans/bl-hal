//! EAPOL-Key frames of the 4-way handshake.

use zerocopy::byteorder::big_endian::{U16, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

/// EtherType of EAPOL.
pub(crate) const ETHERTYPE: [u8; 2] = [0x88, 0x8E];

const PACKET_TYPE_KEY: u8 = 3;
const DESCRIPTOR_RSN: u8 = 2;
/// Octets of the 802.1X header, which `body_len` does not count.
const DOT1X_HEADER: usize = 4;

/// Key Information.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct KeyInfo(u16);

bitflags::bitflags! {
    impl KeyInfo: u16 {
        /// Descriptor version 2: HMAC-SHA1-128 MIC and AES key wrap. SAE uses version 0.
        const HMAC_SHA1_AES = 2;
        const PAIRWISE = 1 << 3;
        const INSTALL = 1 << 6;
        const ACK = 1 << 7;
        const MIC = 1 << 8;
        const SECURE = 1 << 9;
        const ENCRYPTED_KEY_DATA = 1 << 12;
        const _ = !0;
    }
}

impl KeyInfo {
    const M1: Self = Self::PAIRWISE.union(Self::ACK);
    const M2: Self = Self::PAIRWISE.union(Self::MIC);
    const M3: Self = Self::M1
        .union(Self::INSTALL)
        .union(Self::MIC)
        .union(Self::SECURE)
        .union(Self::ENCRYPTED_KEY_DATA);
    const M4: Self = Self::M2.union(Self::SECURE);
}

/// A message of the 4-way handshake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Message {
    M1,
    M2,
    M3,
    M4,
}

impl Message {
    pub(crate) const fn key_info(self) -> KeyInfo {
        match self {
            Self::M1 => KeyInfo::M1,
            Self::M2 => KeyInfo::M2,
            Self::M3 => KeyInfo::M3,
            Self::M4 => KeyInfo::M4,
        }
    }

    /// Tell the messages apart by the bits that define them.
    fn classify(info: KeyInfo) -> Option<Self> {
        if !info.contains(KeyInfo::PAIRWISE) {
            None
        } else if info.contains(KeyInfo::M3) {
            Some(Self::M3)
        } else if info.contains(KeyInfo::ACK) {
            (!info.contains(KeyInfo::MIC)).then_some(Self::M1)
        } else if info.contains(KeyInfo::M4) {
            Some(Self::M4)
        } else {
            info.contains(KeyInfo::MIC).then_some(Self::M2)
        }
    }
}

/// An EAPOL-Key frame up to its key data.
#[derive(Clone, Copy, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(crate) struct KeyHeader {
    /// 802.1X protocol version.
    pub version: u8,
    packet_type: u8,
    body_len: U16,
    descriptor: u8,
    key_info: U16,
    key_len: U16,
    pub replay: U64,
    pub nonce: [u8; 32],
    iv: [u8; 16],
    rsc: [u8; 8],
    reserved: [u8; 8],
    pub mic: [u8; 16],
    data_len: U16,
}

const _: () = {
    assert!(size_of::<KeyHeader>() == 99);
    assert!(core::mem::offset_of!(KeyHeader, mic) == 81);
};

impl KeyHeader {
    /// A header for `data_len` octets of key data, with the MIC still zero.
    ///
    /// `key_len` is the pairwise key length, which message 4 leaves at zero.
    pub(crate) fn new(
        version: u8,
        info: KeyInfo,
        key_len: u16,
        replay: u64,
        data_len: u16,
    ) -> Self {
        let body = (size_of::<Self>() - DOT1X_HEADER) as u16;
        Self {
            version,
            packet_type: PACKET_TYPE_KEY,
            body_len: U16::new(body + data_len),
            descriptor: DESCRIPTOR_RSN,
            key_info: U16::new(info.bits()),
            key_len: U16::new(key_len),
            replay: U64::new(replay),
            nonce: [0; 32],
            iv: [0; 16],
            rsc: [0; 8],
            reserved: [0; 8],
            mic: [0; 16],
            data_len: U16::new(data_len),
        }
    }

    pub(crate) const fn key_len(&self) -> u16 {
        self.key_len.get()
    }
}

/// A received EAPOL-Key frame whose lengths have been checked.
#[derive(Clone, Copy)]
pub(crate) struct KeyFrame<'a> {
    pub message: Message,
    pub header: &'a KeyHeader,
    /// Key data, still wrapped if the message encrypts it.
    pub data: &'a [u8],
    /// The octets the MIC covers.
    pub authenticated: &'a [u8],
}

impl<'a> KeyFrame<'a> {
    /// Parse an EAPOL frame, ignoring link-layer padding after its declared length.
    pub(crate) fn parse(eapol: &'a [u8]) -> Option<Self> {
        let (header, _) = KeyHeader::ref_from_prefix(eapol).ok()?;
        if header.packet_type != PACKET_TYPE_KEY || header.descriptor != DESCRIPTOR_RSN {
            return None;
        }
        let authenticated = eapol.get(..DOT1X_HEADER + usize::from(header.body_len.get()))?;
        let data = authenticated
            .get(size_of::<KeyHeader>()..)?
            .get(..usize::from(header.data_len.get()))?;
        Some(Self {
            message: Message::classify(KeyInfo(header.key_info.get()))?,
            header,
            data,
            authenticated,
        })
    }
}
