//! Block Ack agreements and control frames.

use zerocopy::byteorder::little_endian::U16;
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::{Flags, Kind, MacAddr, SequenceControl};

/// Action category of the frames in this module.
pub(crate) const CATEGORY: u8 = 3;

/// An action frame of this module.
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(crate) struct ActionFrame<T> {
    pub header: super::Header,
    pub body: T,
}

/// Which Block Ack action follows [`CATEGORY`].
pub(crate) mod action {
    pub(crate) const ADDBA_REQUEST: u8 = 0;
    pub(crate) const ADDBA_RESPONSE: u8 = 1;
    pub(crate) const DELBA: u8 = 2;
}

/// Block Ack Parameter Set.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned,
)]
#[repr(transparent)]
pub(crate) struct Params(U16);

impl Params {
    const AMSDU: u16 = 1 << 0;
    const IMMEDIATE: u16 = 1 << 1;

    /// An immediate Block Ack agreement over a window of `size` frames.
    pub(crate) const fn immediate(tid: u8, size: u16, amsdu: bool) -> Self {
        let amsdu = if amsdu { Self::AMSDU } else { 0 };
        Self(U16::new(
            amsdu | Self::IMMEDIATE | ((tid & 15) as u16) << 2 | size << 6,
        ))
    }

    /// The same agreement with a window of `size` frames and no A-MSDUs.
    pub(crate) const fn accept(self, size: u16) -> Self {
        Self(U16::new(self.0.get() & 0x3E | size << 6))
    }

    pub(crate) const fn amsdu(self) -> bool {
        self.0.get() & Self::AMSDU != 0
    }

    pub(crate) const fn is_immediate(self) -> bool {
        self.0.get() & Self::IMMEDIATE != 0
    }

    pub(crate) const fn tid(self) -> u8 {
        (self.0.get() >> 2 & 15) as u8
    }

    /// Window size. Zero leaves the choice to the other side.
    pub(crate) const fn size(self) -> u16 {
        self.0.get() >> 6
    }
}

/// Body of an ADDBA Request.
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(crate) struct AddbaRequest {
    pub category: u8,
    pub action: u8,
    pub token: u8,
    pub params: Params,
    /// In time units of 1024 us. Zero disables the timeout.
    pub timeout_tu: U16,
    pub start: SequenceControl,
}

/// Body of an ADDBA Response.
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(crate) struct AddbaResponse {
    pub category: u8,
    pub action: u8,
    pub token: u8,
    pub status: U16,
    pub params: Params,
    pub timeout_tu: U16,
}

impl AddbaResponse {
    pub(crate) const DECLINED: u16 = 37;
}

/// Body of a DELBA.
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(crate) struct Delba {
    category: u8,
    action: u8,
    params: U16,
    reason: U16,
}

impl Delba {
    /// Whether the sender is the side that transmits data.
    pub(crate) const fn by_originator(&self) -> bool {
        self.params.get() & 1 << 11 != 0
    }

    pub(crate) const fn tid(&self) -> u8 {
        (self.params.get() >> 12) as u8
    }
}

/// Layout of a Block Ack or Block Ack Request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Variant {
    Compressed,
    MultiSta,
}

/// Common start of Block Ack and Block Ack Request frames.
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(crate) struct Header {
    pub kind: Kind,
    pub flags: Flags,
    pub duration: U16,
    pub receiver: MacAddr,
    pub transmitter: MacAddr,
    control: U16,
}

impl Header {
    pub(crate) const fn variant(&self) -> Option<Variant> {
        match self.control.get() >> 1 & 15 {
            2 => Some(Variant::Compressed),
            11 => Some(Variant::MultiSta),
            _ => None,
        }
    }

    pub(crate) const fn tid(&self) -> u8 {
        (self.control.get() >> 12) as u8
    }
}

/// Compressed Block Ack Request.
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(crate) struct Request {
    pub header: Header,
    pub start: SequenceControl,
}

const _: () = assert!(size_of::<Request>() == 20);

impl Request {
    /// Ask for the state of the TID 0 window that starts at `start`.
    pub(crate) const fn new(
        receiver: MacAddr,
        transmitter: MacAddr,
        start: SequenceControl,
    ) -> Self {
        Self {
            header: Header {
                kind: Kind::BLOCK_ACK_REQ,
                flags: Flags::empty(),
                duration: U16::new(0x0500),
                receiver,
                transmitter,
                control: U16::new(2 << 1),
            },
            start,
        }
    }
}
