#![allow(clippy::missing_safety_doc)]
#![allow(clippy::identity_op)]
#![allow(clippy::unnecessary_cast)]
#![allow(clippy::erasing_op)]
#![allow(clippy::len_without_is_empty)]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(unused)]
//!Peripheral access API (generated using chiptool v0.1.0 (305bd6e 2024-05-06))
///Infrared receiver peripheral (IRRX, BL616/BL618).
#[derive(Copy, Clone, Eq, PartialEq)]
pub struct Ir {
    ptr: *mut u8,
}
unsafe impl Send for Ir {}
unsafe impl Sync for Ir {}
impl Ir {
    #[inline(always)]
    pub const unsafe fn from_ptr(ptr: *mut ()) -> Self {
        Self { ptr: ptr as _ }
    }
    #[inline(always)]
    pub const fn as_ptr(&self) -> *mut () {
        self.ptr as _
    }
    ///IRRX mode, polarity inversion, deglitch, and enable control.
    #[inline(always)]
    pub const fn irrx_config(
        self,
    ) -> crate::common::Reg<regs::IrrxConfig, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x40usize) as _) }
    }
    ///IRRX interrupt status, mask, clear, and enable register.
    #[inline(always)]
    pub const fn irrx_int_sts(
        self,
    ) -> crate::common::Reg<regs::IrrxIntSts, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x44usize) as _) }
    }
    ///IRRX data bit and end-of-frame pulse width thresholds.
    #[inline(always)]
    pub const fn irrx_pw_config(
        self,
    ) -> crate::common::Reg<regs::IrrxPwConfig, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x48usize) as _) }
    }
    ///Received bit (NEC/RC5) or pulse (SWM) count.
    #[inline(always)]
    pub const fn irrx_data_count(
        self,
    ) -> crate::common::Reg<regs::IrrxDataCount, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x50usize) as _) }
    }
    ///Decoded data bits \[31:0\] (NEC/RC5).
    #[inline(always)]
    pub const fn irrx_data_word0(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x54usize) as _) }
    }
    ///Decoded data bits \[63:32\] (NEC/RC5).
    #[inline(always)]
    pub const fn irrx_data_word1(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x58usize) as _) }
    }
    ///IRRX SWM FIFO clear and overflow/underflow flags.
    #[inline(always)]
    pub const fn ir_fifo_config_0(
        self,
    ) -> crate::common::Reg<regs::IrFifoConfig0, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x80usize) as _) }
    }
    ///IRRX SWM FIFO count and interrupt threshold.
    #[inline(always)]
    pub const fn ir_fifo_config_1(
        self,
    ) -> crate::common::Reg<regs::IrFifoConfig1, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x84usize) as _) }
    }
    ///IRRX SWM pulse-width FIFO read data (16-bit).
    #[inline(always)]
    pub const fn ir_fifo_rdata(
        self,
    ) -> crate::common::Reg<regs::IrFifoRdata, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x8cusize) as _) }
    }
}
pub mod regs {
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct IrFifoConfig0(pub u32);
    impl IrFifoConfig0 {
        #[inline(always)]
        pub const fn rx_fifo_clr(&self) -> bool {
            let val = (self.0 >> 3usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_rx_fifo_clr(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 3usize)) | (((val as u32) & 0x01) << 3usize);
        }
        #[inline(always)]
        pub const fn rx_fifo_overflow(&self) -> bool {
            let val = (self.0 >> 6usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_rx_fifo_overflow(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 6usize)) | (((val as u32) & 0x01) << 6usize);
        }
        #[inline(always)]
        pub const fn rx_fifo_underflow(&self) -> bool {
            let val = (self.0 >> 7usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_rx_fifo_underflow(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 7usize)) | (((val as u32) & 0x01) << 7usize);
        }
    }
    impl Default for IrFifoConfig0 {
        #[inline(always)]
        fn default() -> IrFifoConfig0 {
            IrFifoConfig0(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct IrFifoConfig1(pub u32);
    impl IrFifoConfig1 {
        #[inline(always)]
        pub const fn rx_fifo_cnt(&self) -> u8 {
            let val = (self.0 >> 8usize) & 0x7f;
            val as u8
        }
        #[inline(always)]
        pub fn set_rx_fifo_cnt(&mut self, val: u8) {
            self.0 = (self.0 & !(0x7f << 8usize)) | (((val as u32) & 0x7f) << 8usize);
        }
        #[inline(always)]
        pub const fn rx_fifo_th(&self) -> u8 {
            let val = (self.0 >> 24usize) & 0x3f;
            val as u8
        }
        #[inline(always)]
        pub fn set_rx_fifo_th(&mut self, val: u8) {
            self.0 = (self.0 & !(0x3f << 24usize)) | (((val as u32) & 0x3f) << 24usize);
        }
    }
    impl Default for IrFifoConfig1 {
        #[inline(always)]
        fn default() -> IrFifoConfig1 {
            IrFifoConfig1(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct IrFifoRdata(pub u32);
    impl IrFifoRdata {
        #[inline(always)]
        pub const fn rdata(&self) -> u16 {
            let val = (self.0 >> 0usize) & 0xffff;
            val as u16
        }
        #[inline(always)]
        pub fn set_rdata(&mut self, val: u16) {
            self.0 = (self.0 & !(0xffff << 0usize))
                | (((val as u32) & 0xffff) << 0usize);
        }
    }
    impl Default for IrFifoRdata {
        #[inline(always)]
        fn default() -> IrFifoRdata {
            IrFifoRdata(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct IrrxConfig(pub u32);
    impl IrrxConfig {
        #[inline(always)]
        pub const fn en(&self) -> bool {
            let val = (self.0 >> 0usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 0usize)) | (((val as u32) & 0x01) << 0usize);
        }
        ///Invert input polarity (1 = active-low IR receiver module).
        #[inline(always)]
        pub const fn in_inv(&self) -> bool {
            let val = (self.0 >> 1usize) & 0x01;
            val != 0
        }
        ///Invert input polarity (1 = active-low IR receiver module).
        #[inline(always)]
        pub fn set_in_inv(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 1usize)) | (((val as u32) & 0x01) << 1usize);
        }
        #[inline(always)]
        pub const fn mode(&self) -> super::vals::IrrxMode {
            let val = (self.0 >> 2usize) & 0x03;
            super::vals::IrrxMode::from_bits(val as u8)
        }
        #[inline(always)]
        pub fn set_mode(&mut self, val: super::vals::IrrxMode) {
            self.0 = (self.0 & !(0x03 << 2usize))
                | (((val.to_bits() as u32) & 0x03) << 2usize);
        }
        ///Enable input deglitch filter.
        #[inline(always)]
        pub const fn deg_en(&self) -> bool {
            let val = (self.0 >> 4usize) & 0x01;
            val != 0
        }
        ///Enable input deglitch filter.
        #[inline(always)]
        pub fn set_deg_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 4usize)) | (((val as u32) & 0x01) << 4usize);
        }
        ///Deglitch filter count (0..15).
        #[inline(always)]
        pub const fn deg_cnt(&self) -> u8 {
            let val = (self.0 >> 8usize) & 0x0f;
            val as u8
        }
        ///Deglitch filter count (0..15).
        #[inline(always)]
        pub fn set_deg_cnt(&mut self, val: u8) {
            self.0 = (self.0 & !(0x0f << 8usize)) | (((val as u32) & 0x0f) << 8usize);
        }
    }
    impl Default for IrrxConfig {
        #[inline(always)]
        fn default() -> IrrxConfig {
            IrrxConfig(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct IrrxDataCount(pub u32);
    impl IrrxDataCount {
        #[inline(always)]
        pub const fn data_cnt(&self) -> u8 {
            let val = (self.0 >> 0usize) & 0x7f;
            val as u8
        }
        #[inline(always)]
        pub fn set_data_cnt(&mut self, val: u8) {
            self.0 = (self.0 & !(0x7f << 0usize)) | (((val as u32) & 0x7f) << 0usize);
        }
    }
    impl Default for IrrxDataCount {
        #[inline(always)]
        fn default() -> IrrxDataCount {
            IrrxDataCount(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct IrrxIntSts(pub u32);
    impl IrrxIntSts {
        #[inline(always)]
        pub const fn end_int(&self) -> bool {
            let val = (self.0 >> 0usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_end_int(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 0usize)) | (((val as u32) & 0x01) << 0usize);
        }
        #[inline(always)]
        pub const fn frdy_int(&self) -> bool {
            let val = (self.0 >> 1usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_frdy_int(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 1usize)) | (((val as u32) & 0x01) << 1usize);
        }
        #[inline(always)]
        pub const fn fer_int(&self) -> bool {
            let val = (self.0 >> 2usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_fer_int(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 2usize)) | (((val as u32) & 0x01) << 2usize);
        }
        #[inline(always)]
        pub const fn end_mask(&self) -> bool {
            let val = (self.0 >> 8usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_end_mask(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 8usize)) | (((val as u32) & 0x01) << 8usize);
        }
        #[inline(always)]
        pub const fn frdy_mask(&self) -> bool {
            let val = (self.0 >> 9usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_frdy_mask(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 9usize)) | (((val as u32) & 0x01) << 9usize);
        }
        #[inline(always)]
        pub const fn fer_mask(&self) -> bool {
            let val = (self.0 >> 10usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_fer_mask(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 10usize)) | (((val as u32) & 0x01) << 10usize);
        }
        #[inline(always)]
        pub const fn end_clr(&self) -> bool {
            let val = (self.0 >> 16usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_end_clr(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 16usize)) | (((val as u32) & 0x01) << 16usize);
        }
        #[inline(always)]
        pub const fn end_en(&self) -> bool {
            let val = (self.0 >> 24usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_end_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 24usize)) | (((val as u32) & 0x01) << 24usize);
        }
        #[inline(always)]
        pub const fn frdy_en(&self) -> bool {
            let val = (self.0 >> 25usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_frdy_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 25usize)) | (((val as u32) & 0x01) << 25usize);
        }
        #[inline(always)]
        pub const fn fer_en(&self) -> bool {
            let val = (self.0 >> 26usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_fer_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 26usize)) | (((val as u32) & 0x01) << 26usize);
        }
    }
    impl Default for IrrxIntSts {
        #[inline(always)]
        fn default() -> IrrxIntSts {
            IrrxIntSts(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct IrrxPwConfig(pub u32);
    impl IrrxPwConfig {
        ///Logic 0/1 pulse-width decision threshold in IR clock cycles.
        #[inline(always)]
        pub const fn data_th(&self) -> u16 {
            let val = (self.0 >> 0usize) & 0xffff;
            val as u16
        }
        ///Logic 0/1 pulse-width decision threshold in IR clock cycles.
        #[inline(always)]
        pub fn set_data_th(&mut self, val: u16) {
            self.0 = (self.0 & !(0xffff << 0usize))
                | (((val as u32) & 0xffff) << 0usize);
        }
        ///End-of-frame idle threshold in IR clock cycles.
        #[inline(always)]
        pub const fn end_th(&self) -> u16 {
            let val = (self.0 >> 16usize) & 0xffff;
            val as u16
        }
        ///End-of-frame idle threshold in IR clock cycles.
        #[inline(always)]
        pub fn set_end_th(&mut self, val: u16) {
            self.0 = (self.0 & !(0xffff << 16usize))
                | (((val as u32) & 0xffff) << 16usize);
        }
    }
    impl Default for IrrxPwConfig {
        #[inline(always)]
        fn default() -> IrrxPwConfig {
            IrrxPwConfig(0)
        }
    }
}
pub mod vals {
    #[repr(u8)]
    #[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
    pub enum IrrxMode {
        NEC = 0x0,
        RC5 = 0x01,
        SWM = 0x02,
        _RESERVED_3 = 0x03,
    }
    impl IrrxMode {
        #[inline(always)]
        pub const fn from_bits(val: u8) -> IrrxMode {
            unsafe { core::mem::transmute(val & 0x03) }
        }
        #[inline(always)]
        pub const fn to_bits(self) -> u8 {
            unsafe { core::mem::transmute(self) }
        }
    }
    impl From<u8> for IrrxMode {
        #[inline(always)]
        fn from(val: u8) -> IrrxMode {
            IrrxMode::from_bits(val)
        }
    }
    impl From<IrrxMode> for u8 {
        #[inline(always)]
        fn from(val: IrrxMode) -> u8 {
            IrrxMode::to_bits(val)
        }
    }
}
