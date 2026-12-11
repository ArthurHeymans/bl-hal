#![allow(clippy::missing_safety_doc)]
#![allow(clippy::identity_op)]
#![allow(clippy::unnecessary_cast)]
#![allow(clippy::erasing_op)]
#![allow(clippy::len_without_is_empty)]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(unused)]
//!Peripheral access API (generated using chiptool v0.1.0 (305bd6e 2024-05-06))
///MCU miscellaneous control peripheral (BL616/BL618).
#[derive(Copy, Clone, Eq, PartialEq)]
pub struct McuMisc {
    ptr: *mut u8,
}
unsafe impl Send for McuMisc {}
unsafe impl Sync for McuMisc {}
impl McuMisc {
    #[inline(always)]
    pub const unsafe fn from_ptr(ptr: *mut ()) -> Self {
        Self { ptr: ptr as _ }
    }
    #[inline(always)]
    pub const fn as_ptr(&self) -> *mut () {
        self.ptr as _
    }
    ///E907 machine timer (MTIME) clock configuration.
    #[inline(always)]
    pub const fn e907_rtc(self) -> crate::common::Reg<regs::E907rtc, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x14usize) as _) }
    }
}
pub mod regs {
    ///E907 machine timer clock divider and enable.
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct E907rtc(pub u32);
    impl E907rtc {
        ///Clock divider minus one (0..1023 -> divide by 1..1024).
        #[inline(always)]
        pub const fn div(&self) -> u16 {
            let val = (self.0 >> 0usize) & 0x03ff;
            val as u16
        }
        ///Clock divider minus one (0..1023 -> divide by 1..1024).
        #[inline(always)]
        pub fn set_div(&mut self, val: u16) {
            self.0 = (self.0 & !(0x03ff << 0usize))
                | (((val as u32) & 0x03ff) << 0usize);
        }
        ///Clock source (0 = XCLK, 1 = MCU clock).
        #[inline(always)]
        pub const fn src_mcu_clk(&self) -> bool {
            let val = (self.0 >> 29usize) & 0x01;
            val != 0
        }
        ///Clock source (0 = XCLK, 1 = MCU clock).
        #[inline(always)]
        pub fn set_src_mcu_clk(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 29usize)) | (((val as u32) & 0x01) << 29usize);
        }
        ///Reset machine timer counter.
        #[inline(always)]
        pub const fn rst(&self) -> bool {
            let val = (self.0 >> 30usize) & 0x01;
            val != 0
        }
        ///Reset machine timer counter.
        #[inline(always)]
        pub fn set_rst(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 30usize)) | (((val as u32) & 0x01) << 30usize);
        }
        ///Enable machine timer clock.
        #[inline(always)]
        pub const fn en(&self) -> bool {
            let val = (self.0 >> 31usize) & 0x01;
            val != 0
        }
        ///Enable machine timer clock.
        #[inline(always)]
        pub fn set_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 31usize)) | (((val as u32) & 0x01) << 31usize);
        }
    }
    impl Default for E907rtc {
        #[inline(always)]
        fn default() -> E907rtc {
            E907rtc(0)
        }
    }
}
