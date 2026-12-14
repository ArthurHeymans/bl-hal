#![allow(clippy::missing_safety_doc)]
#![allow(clippy::identity_op)]
#![allow(clippy::unnecessary_cast)]
#![allow(clippy::erasing_op)]
#![allow(clippy::len_without_is_empty)]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(unused)]
//!Peripheral access API (generated using chiptool v0.1.0 (305bd6e 2024-05-06))
///Read-only autoloaded eFuse shadow registers (0x00..0x80).
#[derive(Copy, Clone, Eq, PartialEq)]
pub struct EfData {
    ptr: *mut u8,
}
unsafe impl Send for EfData {}
unsafe impl Sync for EfData {}
impl EfData {
    #[inline(always)]
    pub const unsafe fn from_ptr(ptr: *mut ()) -> Self {
        Self { ptr: ptr as _ }
    }
    #[inline(always)]
    pub const fn as_ptr(&self) -> *mut () {
        self.ptr as _
    }
    ///Autoloaded 32-bit eFuse shadow words 0..31.
    #[inline(always)]
    pub const fn words(self, n: usize) -> crate::common::Reg<u32, crate::common::R> {
        assert!(n < 32usize);
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0usize + n * 4usize) as _) }
    }
    ///Factory Wi-Fi MAC address low 32 bits (slot 0).
    #[inline(always)]
    pub const fn wifi_mac_low(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x14usize) as _) }
    }
    ///Factory Wi-Fi MAC high 16 bits, parity, and chip/package/flash/PSRAM info.
    #[inline(always)]
    pub const fn wifi_mac_high(
        self,
    ) -> crate::common::Reg<regs::WifiMacHigh, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x18usize) as _) }
    }
    ///Software usage word 0.
    #[inline(always)]
    pub const fn sw_usage_0(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x5cusize) as _) }
    }
    ///Software usage word 1.
    #[inline(always)]
    pub const fn sw_usage_1(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x60usize) as _) }
    }
    ///Software usage word 2 (MAC slot 1 low).
    #[inline(always)]
    pub const fn sw_usage_2(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x64usize) as _) }
    }
    ///Software usage word 3 (MAC slot 1 high).
    #[inline(always)]
    pub const fn sw_usage_3(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x68usize) as _) }
    }
    ///MAC slot 2 low 32 bits (key_slot_11_w1).
    #[inline(always)]
    pub const fn mac_slot2_low(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x70usize) as _) }
    }
    ///MAC slot 2 high 16 bits + 6-bit zero-count parity (key_slot_11_w2).
    #[inline(always)]
    pub const fn mac_slot2_high(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x74usize) as _) }
    }
    ///Factory GPADC TSEN offset trim (ef_dat_1_rsvd_0 @ 0xF0, read-only shadow).
    #[inline(always)]
    pub const fn tsen_trim(
        self,
    ) -> crate::common::Reg<regs::TsenTrim, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0xf0usize) as _) }
    }
}
pub mod regs {
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct TsenTrim(pub u32);
    impl TsenTrim {
        ///12-bit factory TSEN offset trim value.
        #[inline(always)]
        pub const fn value(&self) -> u16 {
            let val = (self.0 >> 0usize) & 0x0fff;
            val as u16
        }
        ///12-bit factory TSEN offset trim value.
        #[inline(always)]
        pub fn set_value(&mut self, val: u16) {
            self.0 = (self.0 & !(0x0fff << 0usize))
                | (((val as u32) & 0x0fff) << 0usize);
        }
        ///Odd/even popcount parity bit over the 12-bit trim value.
        #[inline(always)]
        pub const fn parity(&self) -> bool {
            let val = (self.0 >> 12usize) & 0x01;
            val != 0
        }
        ///Odd/even popcount parity bit over the 12-bit trim value.
        #[inline(always)]
        pub fn set_parity(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 12usize)) | (((val as u32) & 0x01) << 12usize);
        }
        ///Non-zero when factory TSEN trim is programmed.
        #[inline(always)]
        pub const fn en(&self) -> bool {
            let val = (self.0 >> 13usize) & 0x01;
            val != 0
        }
        ///Non-zero when factory TSEN trim is programmed.
        #[inline(always)]
        pub fn set_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 13usize)) | (((val as u32) & 0x01) << 13usize);
        }
    }
    impl Default for TsenTrim {
        #[inline(always)]
        fn default() -> TsenTrim {
            TsenTrim(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct WifiMacHigh(pub u32);
    impl WifiMacHigh {
        #[inline(always)]
        pub const fn mac_hi(&self) -> u16 {
            let val = (self.0 >> 0usize) & 0xffff;
            val as u16
        }
        #[inline(always)]
        pub fn set_mac_hi(&mut self, val: u16) {
            self.0 = (self.0 & !(0xffff << 0usize))
                | (((val as u32) & 0xffff) << 0usize);
        }
        ///Low 6 bits of total zero-bit count across the 6 MAC bytes.
        #[inline(always)]
        pub const fn mac_parity(&self) -> u8 {
            let val = (self.0 >> 16usize) & 0x3f;
            val as u8
        }
        ///Low 6 bits of total zero-bit count across the 6 MAC bytes.
        #[inline(always)]
        pub fn set_mac_parity(&mut self, val: u8) {
            self.0 = (self.0 & !(0x3f << 16usize)) | (((val as u32) & 0x3f) << 16usize);
        }
        #[inline(always)]
        pub const fn package(&self) -> u8 {
            let val = (self.0 >> 22usize) & 0x03;
            val as u8
        }
        #[inline(always)]
        pub fn set_package(&mut self, val: u8) {
            self.0 = (self.0 & !(0x03 << 22usize)) | (((val as u32) & 0x03) << 22usize);
        }
        #[inline(always)]
        pub const fn psram_info(&self) -> u8 {
            let val = (self.0 >> 24usize) & 0x03;
            val as u8
        }
        #[inline(always)]
        pub fn set_psram_info(&mut self, val: u8) {
            self.0 = (self.0 & !(0x03 << 24usize)) | (((val as u32) & 0x03) << 24usize);
        }
        #[inline(always)]
        pub const fn flash_info(&self) -> u8 {
            let val = (self.0 >> 26usize) & 0x07;
            val as u8
        }
        #[inline(always)]
        pub fn set_flash_info(&mut self, val: u8) {
            self.0 = (self.0 & !(0x07 << 26usize)) | (((val as u32) & 0x07) << 26usize);
        }
        #[inline(always)]
        pub const fn version(&self) -> u8 {
            let val = (self.0 >> 29usize) & 0x07;
            val as u8
        }
        #[inline(always)]
        pub fn set_version(&mut self, val: u8) {
            self.0 = (self.0 & !(0x07 << 29usize)) | (((val as u32) & 0x07) << 29usize);
        }
    }
    impl Default for WifiMacHigh {
        #[inline(always)]
        fn default() -> WifiMacHigh {
            WifiMacHigh(0)
        }
    }
}
