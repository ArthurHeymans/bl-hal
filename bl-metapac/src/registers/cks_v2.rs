#![allow(clippy::missing_safety_doc)]
#![allow(clippy::identity_op)]
#![allow(clippy::unnecessary_cast)]
#![allow(clippy::erasing_op)]
#![allow(clippy::len_without_is_empty)]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(unused)]
//!Peripheral access API (generated using chiptool v0.1.0 (305bd6e 2024-05-06))
///Hardware 16-bit one's-complement checksum engine (BL616/BL618).
#[derive(Copy, Clone, Eq, PartialEq)]
pub struct Cks {
    ptr: *mut u8,
}
unsafe impl Send for Cks {}
unsafe impl Sync for Cks {}
impl Cks {
    #[inline(always)]
    pub const unsafe fn from_ptr(ptr: *mut ()) -> Self {
        Self { ptr: ptr as _ }
    }
    #[inline(always)]
    pub const fn as_ptr(&self) -> *mut () {
        self.ptr as _
    }
    ///Checksum clear and byte-order configuration.
    #[inline(always)]
    pub const fn config(self) -> crate::common::Reg<regs::Config, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0usize) as _) }
    }
    ///Byte input register (low 8 bits accumulated per write).
    #[inline(always)]
    pub const fn data_in(self) -> crate::common::Reg<regs::DataIn, crate::common::W> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x04usize) as _) }
    }
    ///Current 16-bit checksum output.
    #[inline(always)]
    pub const fn out(self) -> crate::common::Reg<regs::Out, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x08usize) as _) }
    }
}
pub mod regs {
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct Config(pub u32);
    impl Config {
        ///Write 1 to clear the checksum accumulator.
        #[inline(always)]
        pub const fn clr(&self) -> bool {
            let val = (self.0 >> 0usize) & 0x01;
            val != 0
        }
        ///Write 1 to clear the checksum accumulator.
        #[inline(always)]
        pub fn set_clr(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 0usize)) | (((val as u32) & 0x01) << 0usize);
        }
        ///0 = little-endian byte order, 1 = big-endian (network) byte order.
        #[inline(always)]
        pub const fn byte_swap(&self) -> bool {
            let val = (self.0 >> 1usize) & 0x01;
            val != 0
        }
        ///0 = little-endian byte order, 1 = big-endian (network) byte order.
        #[inline(always)]
        pub fn set_byte_swap(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 1usize)) | (((val as u32) & 0x01) << 1usize);
        }
    }
    impl Default for Config {
        #[inline(always)]
        fn default() -> Config {
            Config(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct DataIn(pub u32);
    impl DataIn {
        #[inline(always)]
        pub const fn data(&self) -> u8 {
            let val = (self.0 >> 0usize) & 0xff;
            val as u8
        }
        #[inline(always)]
        pub fn set_data(&mut self, val: u8) {
            self.0 = (self.0 & !(0xff << 0usize)) | (((val as u32) & 0xff) << 0usize);
        }
    }
    impl Default for DataIn {
        #[inline(always)]
        fn default() -> DataIn {
            DataIn(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct Out(pub u32);
    impl Out {
        #[inline(always)]
        pub const fn cks(&self) -> u16 {
            let val = (self.0 >> 0usize) & 0xffff;
            val as u16
        }
        #[inline(always)]
        pub fn set_cks(&mut self, val: u16) {
            self.0 = (self.0 & !(0xffff << 0usize))
                | (((val as u32) & 0xffff) << 0usize);
        }
    }
    impl Default for Out {
        #[inline(always)]
        fn default() -> Out {
            Out(0)
        }
    }
}
