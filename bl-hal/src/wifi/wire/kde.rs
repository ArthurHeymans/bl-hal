//! Key data elements (KDEs) of EAPOL-Key frames. They share the layout of information elements.

#[cfg(feature = "wifi-wpa3")]
use zerocopy::byteorder::little_endian::U16;
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::Writer;
use super::ie::{Suite, VENDOR, elements, rsn_suite};

/// The fixed part of a key data element.
pub(crate) trait Kde {
    const TYPE: Suite;
}

/// Name of the pairwise master key.
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(transparent)]
pub(crate) struct Pmkid(pub [u8; 16]);

impl Kde for Pmkid {
    const TYPE: Suite = rsn_suite(4);
}

/// Group key.
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(crate) struct Gtk {
    key_id: u8,
    reserved: u8,
    pub key: [u8; 16],
}

impl Kde for Gtk {
    const TYPE: Suite = rsn_suite(1);
}

impl Gtk {
    pub(crate) const fn new(key_id: u8, key: [u8; 16]) -> Self {
        Self {
            key_id,
            reserved: 0,
            key,
        }
    }

    pub(crate) const fn key_id(&self) -> u8 {
        self.key_id & 3
    }
}

impl Drop for Gtk {
    fn drop(&mut self) {
        crate::crypto::scrub_bytes(&mut self.key);
    }
}

/// Integrity group key.
#[cfg(feature = "wifi-wpa3")]
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(crate) struct Igtk {
    pub key_id: U16,
    /// Packet number of the last frame sent with the key, little-endian.
    pub ipn: [u8; 6],
    pub key: [u8; 16],
}

#[cfg(feature = "wifi-wpa3")]
impl Kde for Igtk {
    const TYPE: Suite = rsn_suite(9);
}

#[cfg(feature = "wifi-wpa3")]
impl Drop for Igtk {
    fn drop(&mut self) {
        crate::crypto::scrub_bytes(&mut self.key);
    }
}

impl Writer<'_> {
    pub(crate) fn kde<T: Kde + IntoBytes + Immutable + Unaligned>(&mut self, kde: &T) -> &mut Self {
        self.element(VENDOR, |w| {
            w.put(&T::TYPE).put(kde);
        })
    }
}

/// View the first element of type `T` in decrypted key data. Padding may only follow the last
/// element, as IEEE 802.11 has it.
pub(crate) fn find<T>(key_data: &[u8]) -> Option<&T>
where
    T: Kde + FromBytes + KnownLayout + Immutable + Unaligned,
{
    elements(key_data)
        .filter(|(id, _)| *id == VENDOR)
        .find_map(|(_, body)| Some(T::ref_from_prefix(body.strip_prefix(&T::TYPE)?).ok()?.0))
}
