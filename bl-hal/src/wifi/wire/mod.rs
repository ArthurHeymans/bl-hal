//! IEEE 802.11 and EAPOL wire formats, independent of the radio.
//!
//! Fixed layouts are `zerocopy` structs viewed in place over CPU-owned buffers. Variable parts
//! go through [`Writer`] and [`ie::elements`], which never read or write out of bounds. Lengths
//! here never include the frame check sequence: the receive path strips it once.

use zerocopy::byteorder::little_endian::{U16, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

#[cfg(feature = "wifi-ht")]
pub(crate) mod block_ack;
#[cfg(feature = "wifi-net")]
pub(crate) mod ccmp;
#[cfg(feature = "wifi-net")]
pub(crate) mod eapol;
pub(crate) mod ie;
#[cfg(feature = "wifi-net")]
pub(crate) mod kde;

pub(crate) type MacAddr = [u8; 6];

pub(crate) const BROADCAST: MacAddr = [0xFF; 6];

/// LLC/SNAP header of an encapsulated Ethernet II frame (RFC 1042). The EtherType follows.
pub(crate) const LLC_SNAP: [u8; 6] = [0xAA, 0xAA, 0x03, 0, 0, 0];

/// Length of the frame check sequence that ends every received frame.
pub(crate) const FCS_LEN: usize = 4;

/// Addresses of an Ethernet II frame. The EtherType and payload that follow are carried over
/// the air unchanged, behind [`LLC_SNAP`].
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(crate) struct EthernetAddrs {
    pub dst: MacAddr,
    pub src: MacAddr,
}

/// Widen a 48-bit packet number, least significant octet first.
#[cfg(feature = "wifi-net")]
pub(crate) const fn packet_number([a, b, c, d, e, f]: [u8; 6]) -> u64 {
    u64::from_le_bytes([a, b, c, d, e, f, 0, 0])
}

/// Take the EtherType and payload out of an LLC frame. `None` unless it is an encapsulated
/// Ethernet II frame.
pub(crate) fn strip_snap(llc: &[u8]) -> Option<&[u8]> {
    llc.strip_prefix(&LLC_SNAP)
        .filter(|payload| payload.len() >= 2)
}

/// Whether `addr` is a broadcast or multicast address.
pub(crate) const fn is_group(addr: &MacAddr) -> bool {
    addr[0] & 1 != 0
}

/// First octet of Frame Control: protocol version 0, type and subtype.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned,
)]
#[repr(transparent)]
pub(crate) struct Kind(u8);

impl Kind {
    pub(crate) const ASSOC_REQ: Self = Self(0x00);
    pub(crate) const ASSOC_RESP: Self = Self(0x10);
    pub(crate) const PROBE_REQ: Self = Self(0x40);
    pub(crate) const PROBE_RESP: Self = Self(0x50);
    pub(crate) const BEACON: Self = Self(0x80);
    pub(crate) const DISASSOC: Self = Self(0xA0);
    pub(crate) const AUTH: Self = Self(0xB0);
    pub(crate) const DEAUTH: Self = Self(0xC0);
    pub(crate) const DATA: Self = Self(0x08);
    pub(crate) const NULL: Self = Self(0x48);
    pub(crate) const QOS_DATA: Self = Self(0x88);
    #[cfg(feature = "wifi-ht")]
    pub(crate) const BLOCK_ACK_REQ: Self = Self(0x84);
    #[cfg(feature = "wifi-ht")]
    pub(crate) const BLOCK_ACK: Self = Self(0x94);
    #[cfg(feature = "wifi-ht")]
    pub(crate) const ACTION: Self = Self(0xD0);

    #[cfg(feature = "wifi-net")]
    pub(crate) const fn is_mgmt(self) -> bool {
        self.0 & 0x0C == 0
    }

    /// The value CCMP authenticates: data frames may change subtype on retransmission.
    #[cfg(feature = "wifi-net")]
    const fn authenticated(self) -> Self {
        Self(if self.is_mgmt() {
            self.0
        } else {
            self.0 & 0x8F
        })
    }

    /// Whether a QoS Control field follows the addresses.
    pub(crate) const fn is_qos(self) -> bool {
        self.0 & 0x8C == 0x88
    }
}

/// Second octet of Frame Control.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned,
)]
#[repr(transparent)]
pub(crate) struct Flags(u8);

bitflags::bitflags! {
    impl Flags: u8 {
        const TO_DS = 1 << 0;
        const FROM_DS = 1 << 1;
        const MORE_FRAGMENTS = 1 << 2;
        const RETRY = 1 << 3;
        const POWER_MANAGEMENT = 1 << 4;
        const MORE_DATA = 1 << 5;
        const PROTECTED = 1 << 6;
        const ORDER = 1 << 7;
        const _ = !0;
    }
}

#[cfg(feature = "wifi-net")]
impl Flags {
    /// Bits that may change when a frame is sent again, so no integrity code covers them.
    pub(crate) const UNAUTHENTICATED: Self = Self::RETRY
        .union(Self::POWER_MANAGEMENT)
        .union(Self::MORE_DATA);
}

/// Sequence Control: a 12-bit sequence number above a 4-bit fragment number.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned,
)]
#[repr(transparent)]
pub(crate) struct SequenceControl(U16);

impl SequenceControl {
    /// The first or only fragment of frame `sequence`.
    pub(crate) const fn new(sequence: u16) -> Self {
        Self(U16::new(sequence << 4))
    }

    #[cfg(feature = "wifi-ht")]
    pub(crate) const fn sequence(self) -> u16 {
        self.0.get() >> 4
    }

    /// This frame without its sequence number.
    #[cfg(feature = "wifi-net")]
    const fn fragment_only(self) -> Self {
        Self(U16::new(self.0.get() & 15))
    }

    pub(crate) const fn fragment(self) -> u8 {
        (self.0.get() & 15) as u8
    }
}

/// The three-address header of management and infrastructure data frames.
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(crate) struct Header {
    pub kind: Kind,
    pub flags: Flags,
    pub duration: U16,
    /// Receiver.
    pub addr1: MacAddr,
    /// Transmitter.
    pub addr2: MacAddr,
    /// BSSID in management frames. The far end of the bridge in data frames.
    pub addr3: MacAddr,
    pub sequence: SequenceControl,
}

const _: () = assert!(size_of::<Header>() == 24);

impl Header {
    /// A header without flags. See the fields for what the addresses mean.
    pub(crate) fn new(
        kind: Kind,
        addr1: MacAddr,
        addr2: MacAddr,
        addr3: MacAddr,
        sequence: SequenceControl,
    ) -> Self {
        Self {
            kind,
            flags: Flags::empty(),
            duration: U16::ZERO,
            addr1,
            addr2,
            addr3,
            sequence,
        }
    }

    /// Split a frame into its header and body.
    pub(crate) fn split(frame: &[u8]) -> Option<(&Self, &[u8])> {
        Self::ref_from_prefix(frame).ok()
    }

    /// Whether this is `kind`, sent to `to` by the access point `bssid`.
    pub(crate) fn is_from_ap(&self, kind: Kind, to: &MacAddr, bssid: &MacAddr) -> bool {
        self.kind == kind && self.addr1 == *to && self.addr2 == *bssid && self.addr3 == *bssid
    }
}

/// QoS Control of a data frame.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned,
)]
#[repr(transparent)]
pub(crate) struct QosControl(U16);

impl QosControl {
    pub(crate) const fn new(tid: u8, amsdu: bool) -> Self {
        Self(U16::new((tid & 15) as u16 | (amsdu as u16) << 7))
    }

    #[cfg(feature = "wifi-net")]
    pub(crate) const fn tid(self) -> u8 {
        (self.0.get() & 15) as u8
    }

    /// The body holds aggregated subframes instead of one LLC frame.
    pub(crate) const fn is_amsdu(self) -> bool {
        self.0.get() & 0x80 != 0
    }
}

/// Header of a QoS data frame.
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(crate) struct QosHeader {
    pub header: Header,
    pub control: QosControl,
}

const _: () = assert!(size_of::<QosHeader>() == 26);

/// Capability Information.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned,
)]
#[repr(transparent)]
pub(crate) struct Capability(U16);

impl Capability {
    const ESS: u16 = 1 << 0;
    const PRIVACY: u16 = 1 << 4;
    const SHORT_PREAMBLE: u16 = 1 << 5;

    /// What an infrastructure BSS and its stations announce.
    pub(crate) const fn infrastructure(protected: bool) -> Self {
        let privacy = if protected { Self::PRIVACY } else { 0 };
        Self(U16::new(Self::ESS | Self::SHORT_PREAMBLE | privacy))
    }
}

/// Fixed fields of an Authentication frame.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned,
)]
#[repr(C)]
pub(crate) struct Auth {
    pub algorithm: U16,
    pub transaction: U16,
    pub status: U16,
}

impl Auth {
    pub(crate) const OPEN_SYSTEM: u16 = 0;
    #[cfg(feature = "wifi-wpa3")]
    pub(crate) const SAE: u16 = 3;
    /// Status of an SAE Commit whose password element came from hash-to-element.
    #[cfg(feature = "wifi-wpa3")]
    pub(crate) const SAE_HASH_TO_ELEMENT: u16 = 126;

    pub(crate) const fn new(algorithm: u16, transaction: u16, status: u16) -> Self {
        Self {
            algorithm: U16::new(algorithm),
            transaction: U16::new(transaction),
            status: U16::new(status),
        }
    }
}

/// Fixed fields of an Association Request.
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(crate) struct AssocReq {
    pub capability: Capability,
    /// In beacon intervals.
    pub listen_interval: U16,
}

/// Fixed fields of an Association Response.
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(crate) struct AssocResp {
    pub capability: Capability,
    pub status: U16,
    aid: U16,
}

impl AssocResp {
    pub(crate) const fn accept(capability: Capability, aid: u16) -> Self {
        Self {
            capability,
            status: U16::ZERO,
            aid: U16::new(0xC000 | aid),
        }
    }

    /// The association ID without its two always-set bits.
    pub(crate) const fn aid(&self) -> u16 {
        self.aid.get() & 0x3FFF
    }
}

/// Fixed fields of a Beacon or Probe Response.
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(crate) struct Beacon {
    pub timestamp_us: U64,
    /// In time units of 1024 us.
    pub interval_tu: U16,
    pub capability: Capability,
}

/// Bounded frame builder.
///
/// A write that does not fit is dropped and remembered, so a builder reads as a list of fields
/// and only [`Writer::finish`] can fail.
pub(crate) struct Writer<'a> {
    buf: &'a mut [u8],
    len: usize,
    overflow: bool,
}

impl<'a> Writer<'a> {
    pub(crate) fn new(buf: &'a mut [u8]) -> Self {
        Self {
            buf,
            len: 0,
            overflow: false,
        }
    }

    /// Append a field, a fixed layout or a byte slice.
    ///
    /// `Unaligned` rejects native integers, whose size and byte order a literal would leave open.
    pub(crate) fn put<T>(&mut self, field: &T) -> &mut Self
    where
        T: IntoBytes + Immutable + Unaligned + ?Sized,
    {
        let bytes = field.as_bytes();
        match self.buf[self.len..].get_mut(..bytes.len()) {
            Some(slot) if !self.overflow => {
                slot.copy_from_slice(bytes);
                self.len += bytes.len();
            }
            _ => self.overflow = true,
        }
        self
    }

    /// Append an element whose length is only known once `body` has written it.
    pub(crate) fn element(&mut self, id: u8, body: impl FnOnce(&mut Self)) -> &mut Self {
        self.put(&[id, 0]);
        let start = self.len;
        body(self);
        match u8::try_from(self.len - start) {
            Ok(len) if !self.overflow => self.buf[start - 1] = len,
            _ => self.overflow = true,
        }
        self
    }

    /// The number of bytes written, or `None` if they did not all fit.
    pub(crate) fn finish(&self) -> Option<usize> {
        (!self.overflow).then_some(self.len)
    }
}
