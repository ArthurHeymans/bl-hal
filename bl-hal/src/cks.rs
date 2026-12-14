//! Hardware 16-bit Internet Checksum (`CKS`, RFC 1071) driver for BL616/BL618.
//!
//! Computes the 16-bit one's-complement checksum (as used by IPv4, TCP, UDP, and ICMP headers)
//! in hardware at `0x2000_A700`.

use crate::Peri;
use crate::pac;
use crate::peripherals::CKS;

/// Byte order used by the hardware checksum engine (`cks_config.byte_swap`).
///
/// For big-endian network headers (e.g., IPv4 RFC 1071), [`ByteOrder::LittleEndian`] (`byte_swap = 0`)
/// yields the standard big-endian 16-bit checksum value (`0xB861`), while [`ByteOrder::BigEndian`]
/// (`byte_swap = 1`) yields the byte-swapped value (`0x61B8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ByteOrder {
    /// Normal byte order (`byte_swap = 0`, matches `CKS_LITTLE_ENDIAN` in `bouffalo_sdk`).
    #[default]
    LittleEndian,
    /// Byte-swapped output (`byte_swap = 1`, matches `CKS_BIG_ENDIAN` in `bouffalo_sdk`).
    BigEndian,
}

/// Hardware 16-bit checksum (`CKS`) peripheral driver.
pub struct Cks<'d> {
    _peri: Peri<'d, CKS>,
    byte_order: ByteOrder,
}

impl<'d> Cks<'d> {
    /// Ungate the CKS AHB clock and initialize the hardware checksum engine.
    pub fn new(peri: Peri<'d, CKS>, byte_order: ByteOrder) -> Self {
        critical_section::with(|_| {
            pac::GLB.cgen_cfg1().modify(|w| w.set_cks(true));
        });
        let mut this = Self {
            _peri: peri,
            byte_order,
        };
        this.reset();
        this
    }

    /// Change the byte-packing order and reset the checksum accumulator.
    pub fn set_byte_order(&mut self, byte_order: ByteOrder) {
        self.byte_order = byte_order;
        self.reset();
    }

    /// Reset the checksum accumulator to its initial state.
    pub fn reset(&mut self) {
        let swap = self.byte_order == ByteOrder::BigEndian;
        pac::CKS.config().write(|w| {
            w.set_clr(true);
            w.set_byte_swap(swap);
        });
        pac::CKS.config().write(|w| {
            w.set_clr(false);
            w.set_byte_swap(swap);
        });
    }

    /// Feed a byte slice into the hardware checksum accumulator.
    pub fn feed(&mut self, data: &[u8]) {
        let regs = pac::CKS;
        for &b in data {
            regs.data_in().write(|w| w.set_data(b));
        }
    }

    /// Read the current 16-bit checksum output register.
    #[inline]
    pub fn checksum(&self) -> u16 {
        pac::CKS.out().read().cks()
    }

    /// Reset the engine, feed `data`, and return the resulting 16-bit checksum.
    pub fn compute(&mut self, data: &[u8]) -> u16 {
        self.reset();
        self.feed(data);
        self.checksum()
    }
}
