//! The CCMP header and the additional data its MIC covers.

use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::{Flags, Header, Kind, MacAddr, QosControl, SequenceControl, packet_number};

/// Length of the CCMP message integrity code.
pub(crate) const MIC_LEN: usize = 8;

/// CCMP header, between the MAC header and the ciphertext.
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(crate) struct CcmpHeader {
    pn_low: [u8; 2],
    reserved: u8,
    key: u8,
    pn_high: [u8; 4],
}

const _: () = assert!(size_of::<CcmpHeader>() == 8);

impl CcmpHeader {
    /// Set in every CCMP header.
    const EXT_IV: u8 = 1 << 5;

    /// Header of packet `pn` under the pairwise key.
    pub(crate) const fn pairwise(pn: u64) -> Self {
        let [a, b, c, d, e, f, _, _] = pn.to_le_bytes();
        Self {
            pn_low: [a, b],
            reserved: 0,
            key: Self::EXT_IV,
            pn_high: [c, d, e, f],
        }
    }

    pub(crate) const fn is_valid(&self) -> bool {
        self.key & Self::EXT_IV != 0
    }

    pub(crate) const fn key_id(&self) -> u8 {
        self.key >> 6
    }

    pub(crate) const fn pn(&self) -> u64 {
        let [a, b] = self.pn_low;
        let [c, d, e, f] = self.pn_high;
        packet_number([a, b, c, d, e, f])
    }
}

/// Split a MAC header into its fixed part and QoS Control. `None` if the length is wrong.
pub(crate) fn split_header(bytes: &[u8]) -> Option<(&Header, Option<QosControl>)> {
    let (header, rest) = Header::split(bytes)?;
    if header.kind.is_qos() {
        Some((header, Some(QosControl::read_from_bytes(rest).ok()?)))
    } else {
        rest.is_empty().then_some((header, None))
    }
}

/// Additional authenticated data (IEEE 802.11-2020 12.5.3.3.3).
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
struct Aad {
    kind: Kind,
    flags: Flags,
    addresses: [MacAddr; 3],
    sequence: SequenceControl,
    qos: QosControl,
}

/// The additional authenticated data and its length, which excludes QoS Control if the frame
/// has none.
pub(crate) fn aad(header: &Header, qos: Option<QosControl>) -> ([u8; 24], usize) {
    let (skipped, len) = match qos {
        Some(_) => (Flags::UNAUTHENTICATED | Flags::ORDER, 24),
        None => (Flags::UNAUTHENTICATED, 22),
    };
    let aad = Aad {
        kind: header.kind.authenticated(),
        flags: header.flags.difference(skipped) | Flags::PROTECTED,
        addresses: [header.addr1, header.addr2, header.addr3],
        sequence: header.sequence.fragment_only(),
        qos: QosControl::new(qos.map_or(0, QosControl::tid), false),
    };
    (zerocopy::transmute!(aad), len)
}

/// Nonce of packet `pn`.
pub(crate) fn nonce(header: &Header, qos: Option<QosControl>, pn: u64) -> [u8; 13] {
    const MANAGEMENT: u8 = 1 << 4;
    let priority = if header.kind.is_mgmt() {
        MANAGEMENT
    } else {
        qos.map_or(0, QosControl::tid)
    };
    let [a, b, c, d, e, f] = header.addr2;
    let [_, _, p5, p4, p3, p2, p1, p0] = pn.to_be_bytes();
    [priority, a, b, c, d, e, f, p5, p4, p3, p2, p1, p0]
}
