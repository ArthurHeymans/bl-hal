#![allow(clippy::missing_safety_doc)]
#![allow(clippy::identity_op)]
#![allow(clippy::unnecessary_cast)]
#![allow(clippy::erasing_op)]
#![allow(clippy::len_without_is_empty)]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(unused)]
//!Peripheral access API (generated using chiptool v0.1.0 (305bd6e 2024-05-06))
///DMA channel register bank.
#[derive(Copy, Clone, Eq, PartialEq)]
pub struct Channel {
    ptr: *mut u8,
}
unsafe impl Send for Channel {}
unsafe impl Sync for Channel {}
impl Channel {
    #[inline(always)]
    pub const unsafe fn from_ptr(ptr: *mut ()) -> Self {
        Self { ptr: ptr as _ }
    }
    #[inline(always)]
    pub const fn as_ptr(&self) -> *mut () {
        self.ptr as _
    }
    #[inline(always)]
    pub const fn src_addr(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0usize) as _) }
    }
    #[inline(always)]
    pub const fn dst_addr(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x04usize) as _) }
    }
    #[inline(always)]
    pub const fn lli(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x08usize) as _) }
    }
    #[inline(always)]
    pub const fn control(self) -> crate::common::Reg<regs::Control, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0cusize) as _) }
    }
    #[inline(always)]
    pub const fn config(self) -> crate::common::Reg<regs::Config, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x10usize) as _) }
    }
}
///Direct Memory Access controller (DMA v2, BL616/BL618, 4 channels).
#[derive(Copy, Clone, Eq, PartialEq)]
pub struct Dma {
    ptr: *mut u8,
}
unsafe impl Send for Dma {}
unsafe impl Sync for Dma {}
impl Dma {
    #[inline(always)]
    pub const unsafe fn from_ptr(ptr: *mut ()) -> Self {
        Self { ptr: ptr as _ }
    }
    #[inline(always)]
    pub const fn as_ptr(&self) -> *mut () {
        self.ptr as _
    }
    #[inline(always)]
    pub const fn int_status(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0usize) as _) }
    }
    #[inline(always)]
    pub const fn int_tc_status(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x04usize) as _) }
    }
    #[inline(always)]
    pub const fn int_tc_clear(self) -> crate::common::Reg<u32, crate::common::W> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x08usize) as _) }
    }
    #[inline(always)]
    pub const fn int_err_status(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0cusize) as _) }
    }
    #[inline(always)]
    pub const fn int_err_clear(self) -> crate::common::Reg<u32, crate::common::W> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x10usize) as _) }
    }
    #[inline(always)]
    pub const fn raw_int_tc_status(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x14usize) as _) }
    }
    #[inline(always)]
    pub const fn raw_int_err_status(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x18usize) as _) }
    }
    #[inline(always)]
    pub const fn enbld_chns(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x1cusize) as _) }
    }
    #[inline(always)]
    pub const fn soft_breq(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x20usize) as _) }
    }
    #[inline(always)]
    pub const fn soft_sreq(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x24usize) as _) }
    }
    #[inline(always)]
    pub const fn soft_lbreq(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x28usize) as _) }
    }
    #[inline(always)]
    pub const fn soft_lsreq(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x2cusize) as _) }
    }
    #[inline(always)]
    pub const fn top_config(
        self,
    ) -> crate::common::Reg<regs::TopConfig, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x30usize) as _) }
    }
    #[inline(always)]
    pub const fn sync(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x34usize) as _) }
    }
    ///Per-channel control and LLI registers (CH0..CH3).
    #[inline(always)]
    pub const fn ch(self, n: usize) -> Channel {
        assert!(n < 4usize);
        unsafe { Channel::from_ptr(self.ptr.add(0x0100usize + n * 256usize) as _) }
    }
}
pub mod regs {
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct Config(pub u32);
    impl Config {
        ///Channel enable.
        #[inline(always)]
        pub const fn e(&self) -> bool {
            let val = (self.0 >> 0usize) & 0x01;
            val != 0
        }
        ///Channel enable.
        #[inline(always)]
        pub fn set_e(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 0usize)) | (((val as u32) & 0x01) << 0usize);
        }
        #[inline(always)]
        pub const fn src_peripheral(&self) -> u8 {
            let val = (self.0 >> 1usize) & 0x1f;
            val as u8
        }
        #[inline(always)]
        pub fn set_src_peripheral(&mut self, val: u8) {
            self.0 = (self.0 & !(0x1f << 1usize)) | (((val as u32) & 0x1f) << 1usize);
        }
        #[inline(always)]
        pub const fn dst_peripheral(&self) -> u8 {
            let val = (self.0 >> 6usize) & 0x1f;
            val as u8
        }
        #[inline(always)]
        pub fn set_dst_peripheral(&mut self, val: u8) {
            self.0 = (self.0 & !(0x1f << 6usize)) | (((val as u32) & 0x1f) << 6usize);
        }
        #[inline(always)]
        pub const fn flow_cntrl(&self) -> super::vals::Direction {
            let val = (self.0 >> 11usize) & 0x07;
            super::vals::Direction::from_bits(val as u8)
        }
        #[inline(always)]
        pub fn set_flow_cntrl(&mut self, val: super::vals::Direction) {
            self.0 = (self.0 & !(0x07 << 11usize))
                | (((val.to_bits() as u32) & 0x07) << 11usize);
        }
        ///Interrupt error mask (1 = masked, 0 = unmasked).
        #[inline(always)]
        pub const fn ie(&self) -> bool {
            let val = (self.0 >> 14usize) & 0x01;
            val != 0
        }
        ///Interrupt error mask (1 = masked, 0 = unmasked).
        #[inline(always)]
        pub fn set_ie(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 14usize)) | (((val as u32) & 0x01) << 14usize);
        }
        ///Terminal count interrupt mask (1 = masked, 0 = unmasked).
        #[inline(always)]
        pub const fn itc(&self) -> bool {
            let val = (self.0 >> 15usize) & 0x01;
            val != 0
        }
        ///Terminal count interrupt mask (1 = masked, 0 = unmasked).
        #[inline(always)]
        pub fn set_itc(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 15usize)) | (((val as u32) & 0x01) << 15usize);
        }
        ///Bus lock.
        #[inline(always)]
        pub const fn l(&self) -> bool {
            let val = (self.0 >> 16usize) & 0x01;
            val != 0
        }
        ///Bus lock.
        #[inline(always)]
        pub fn set_l(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 16usize)) | (((val as u32) & 0x01) << 16usize);
        }
        ///Active (FIFO has data).
        #[inline(always)]
        pub const fn a(&self) -> bool {
            let val = (self.0 >> 17usize) & 0x01;
            val != 0
        }
        ///Active (FIFO has data).
        #[inline(always)]
        pub fn set_a(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 17usize)) | (((val as u32) & 0x01) << 17usize);
        }
        ///Halt DMA requests.
        #[inline(always)]
        pub const fn h(&self) -> bool {
            let val = (self.0 >> 18usize) & 0x01;
            val != 0
        }
        ///Halt DMA requests.
        #[inline(always)]
        pub fn set_h(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 18usize)) | (((val as u32) & 0x01) << 18usize);
        }
        #[inline(always)]
        pub const fn lli_counter(&self) -> u16 {
            let val = (self.0 >> 20usize) & 0x03ff;
            val as u16
        }
        #[inline(always)]
        pub fn set_lli_counter(&mut self, val: u16) {
            self.0 = (self.0 & !(0x03ff << 20usize))
                | (((val as u32) & 0x03ff) << 20usize);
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
    pub struct Control(pub u32);
    impl Control {
        #[inline(always)]
        pub const fn transfer_size(&self) -> u16 {
            let val = (self.0 >> 0usize) & 0x0fff;
            val as u16
        }
        #[inline(always)]
        pub fn set_transfer_size(&mut self, val: u16) {
            self.0 = (self.0 & !(0x0fff << 0usize))
                | (((val as u32) & 0x0fff) << 0usize);
        }
        #[inline(always)]
        pub const fn sbsize(&self) -> super::vals::BurstSize {
            let val = (self.0 >> 12usize) & 0x03;
            super::vals::BurstSize::from_bits(val as u8)
        }
        #[inline(always)]
        pub fn set_sbsize(&mut self, val: super::vals::BurstSize) {
            self.0 = (self.0 & !(0x03 << 12usize))
                | (((val.to_bits() as u32) & 0x03) << 12usize);
        }
        #[inline(always)]
        pub const fn dst_min_mode(&self) -> bool {
            let val = (self.0 >> 14usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_dst_min_mode(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 14usize)) | (((val as u32) & 0x01) << 14usize);
        }
        #[inline(always)]
        pub const fn dbsize(&self) -> super::vals::BurstSize {
            let val = (self.0 >> 15usize) & 0x03;
            super::vals::BurstSize::from_bits(val as u8)
        }
        #[inline(always)]
        pub fn set_dbsize(&mut self, val: super::vals::BurstSize) {
            self.0 = (self.0 & !(0x03 << 15usize))
                | (((val.to_bits() as u32) & 0x03) << 15usize);
        }
        #[inline(always)]
        pub const fn dst_add_mode(&self) -> bool {
            let val = (self.0 >> 17usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_dst_add_mode(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 17usize)) | (((val as u32) & 0x01) << 17usize);
        }
        #[inline(always)]
        pub const fn swidth(&self) -> super::vals::DataWidth {
            let val = (self.0 >> 18usize) & 0x03;
            super::vals::DataWidth::from_bits(val as u8)
        }
        #[inline(always)]
        pub fn set_swidth(&mut self, val: super::vals::DataWidth) {
            self.0 = (self.0 & !(0x03 << 18usize))
                | (((val.to_bits() as u32) & 0x03) << 18usize);
        }
        #[inline(always)]
        pub const fn dwidth(&self) -> super::vals::DataWidth {
            let val = (self.0 >> 21usize) & 0x03;
            super::vals::DataWidth::from_bits(val as u8)
        }
        #[inline(always)]
        pub fn set_dwidth(&mut self, val: super::vals::DataWidth) {
            self.0 = (self.0 & !(0x03 << 21usize))
                | (((val.to_bits() as u32) & 0x03) << 21usize);
        }
        #[inline(always)]
        pub const fn fix_cnt(&self) -> u8 {
            let val = (self.0 >> 23usize) & 0x07;
            val as u8
        }
        #[inline(always)]
        pub fn set_fix_cnt(&mut self, val: u8) {
            self.0 = (self.0 & !(0x07 << 23usize)) | (((val as u32) & 0x07) << 23usize);
        }
        ///Source address increment enable.
        #[inline(always)]
        pub const fn si(&self) -> bool {
            let val = (self.0 >> 26usize) & 0x01;
            val != 0
        }
        ///Source address increment enable.
        #[inline(always)]
        pub fn set_si(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 26usize)) | (((val as u32) & 0x01) << 26usize);
        }
        ///Destination address increment enable.
        #[inline(always)]
        pub const fn di(&self) -> bool {
            let val = (self.0 >> 27usize) & 0x01;
            val != 0
        }
        ///Destination address increment enable.
        #[inline(always)]
        pub fn set_di(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 27usize)) | (((val as u32) & 0x01) << 27usize);
        }
        #[inline(always)]
        pub const fn prot(&self) -> u8 {
            let val = (self.0 >> 28usize) & 0x07;
            val as u8
        }
        #[inline(always)]
        pub fn set_prot(&mut self, val: u8) {
            self.0 = (self.0 & !(0x07 << 28usize)) | (((val as u32) & 0x07) << 28usize);
        }
        ///Terminal count interrupt enable for this transfer/LLI node.
        #[inline(always)]
        pub const fn i(&self) -> bool {
            let val = (self.0 >> 31usize) & 0x01;
            val != 0
        }
        ///Terminal count interrupt enable for this transfer/LLI node.
        #[inline(always)]
        pub fn set_i(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 31usize)) | (((val as u32) & 0x01) << 31usize);
        }
    }
    impl Default for Control {
        #[inline(always)]
        fn default() -> Control {
            Control(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct TopConfig(pub u32);
    impl TopConfig {
        ///Global DMA controller enable.
        #[inline(always)]
        pub const fn e(&self) -> bool {
            let val = (self.0 >> 0usize) & 0x01;
            val != 0
        }
        ///Global DMA controller enable.
        #[inline(always)]
        pub fn set_e(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 0usize)) | (((val as u32) & 0x01) << 0usize);
        }
        ///AHB master endianness (0 = little-endian).
        #[inline(always)]
        pub const fn m(&self) -> bool {
            let val = (self.0 >> 1usize) & 0x01;
            val != 0
        }
        ///AHB master endianness (0 = little-endian).
        #[inline(always)]
        pub fn set_m(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 1usize)) | (((val as u32) & 0x01) << 1usize);
        }
    }
    impl Default for TopConfig {
        #[inline(always)]
        fn default() -> TopConfig {
            TopConfig(0)
        }
    }
}
pub mod vals {
    #[repr(u8)]
    #[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
    pub enum BurstSize {
        INCR1 = 0x0,
        INCR4 = 0x01,
        INCR8 = 0x02,
        INCR16 = 0x03,
    }
    impl BurstSize {
        #[inline(always)]
        pub const fn from_bits(val: u8) -> BurstSize {
            unsafe { core::mem::transmute(val & 0x03) }
        }
        #[inline(always)]
        pub const fn to_bits(self) -> u8 {
            unsafe { core::mem::transmute(self) }
        }
    }
    impl From<u8> for BurstSize {
        #[inline(always)]
        fn from(val: u8) -> BurstSize {
            BurstSize::from_bits(val)
        }
    }
    impl From<BurstSize> for u8 {
        #[inline(always)]
        fn from(val: BurstSize) -> u8 {
            BurstSize::to_bits(val)
        }
    }
    #[repr(u8)]
    #[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
    pub enum DataWidth {
        BITS8 = 0x0,
        BITS16 = 0x01,
        BITS32 = 0x02,
        _RESERVED_3 = 0x03,
    }
    impl DataWidth {
        #[inline(always)]
        pub const fn from_bits(val: u8) -> DataWidth {
            unsafe { core::mem::transmute(val & 0x03) }
        }
        #[inline(always)]
        pub const fn to_bits(self) -> u8 {
            unsafe { core::mem::transmute(self) }
        }
    }
    impl From<u8> for DataWidth {
        #[inline(always)]
        fn from(val: u8) -> DataWidth {
            DataWidth::from_bits(val)
        }
    }
    impl From<DataWidth> for u8 {
        #[inline(always)]
        fn from(val: DataWidth) -> u8 {
            DataWidth::to_bits(val)
        }
    }
    #[repr(u8)]
    #[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
    pub enum Direction {
        MEM_TO_MEM = 0x0,
        MEM_TO_PERIPH = 0x01,
        PERIPH_TO_MEM = 0x02,
        PERIPH_TO_PERIPH = 0x03,
        _RESERVED_4 = 0x04,
        _RESERVED_5 = 0x05,
        _RESERVED_6 = 0x06,
        _RESERVED_7 = 0x07,
    }
    impl Direction {
        #[inline(always)]
        pub const fn from_bits(val: u8) -> Direction {
            unsafe { core::mem::transmute(val & 0x07) }
        }
        #[inline(always)]
        pub const fn to_bits(self) -> u8 {
            unsafe { core::mem::transmute(self) }
        }
    }
    impl From<u8> for Direction {
        #[inline(always)]
        fn from(val: u8) -> Direction {
            Direction::from_bits(val)
        }
    }
    impl From<Direction> for u8 {
        #[inline(always)]
        fn from(val: Direction) -> u8 {
            Direction::to_bits(val)
        }
    }
}
