#![allow(clippy::missing_safety_doc)]
#![allow(clippy::identity_op)]
#![allow(clippy::unnecessary_cast)]
#![allow(clippy::erasing_op)]
#![allow(clippy::len_without_is_empty)]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(unused)]
//!Peripheral access API (generated using chiptool v0.1.0 (305bd6e 2024-05-06))
///Hibernation control peripheral (HBN v2, BL616/BL618/BL808).
#[derive(Copy, Clone, Eq, PartialEq)]
pub struct Hbn {
    ptr: *mut u8,
}
unsafe impl Send for Hbn {}
unsafe impl Sync for Hbn {}
impl Hbn {
    #[inline(always)]
    pub const unsafe fn from_ptr(ptr: *mut ()) -> Self {
        Self { ptr: ptr as _ }
    }
    #[inline(always)]
    pub const fn as_ptr(&self) -> *mut () {
        self.ptr as _
    }
    ///Miscellaneous hibernation and RTC control.
    #[inline(always)]
    pub const fn ctl(self) -> crate::common::Reg<regs::HbnCtl, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0usize) as _) }
    }
    ///Low 32 bits of hibernate/RTC alarm compare time.
    #[inline(always)]
    pub const fn time_l(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x04usize) as _) }
    }
    ///High 8 bits of hibernate/RTC alarm compare time.
    #[inline(always)]
    pub const fn time_h(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x08usize) as _) }
    }
    ///Low 32 bits of latched RTC counter.
    #[inline(always)]
    pub const fn rtc_time_l(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0cusize) as _) }
    }
    ///High 8 bits of latched RTC counter and latch trigger.
    #[inline(always)]
    pub const fn rtc_time_h(
        self,
    ) -> crate::common::Reg<regs::RtcTimeH, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x10usize) as _) }
    }
    ///HBN wakeup pin mode, mask, and interrupt enables (0x14).
    #[inline(always)]
    pub const fn irq_mode(
        self,
    ) -> crate::common::Reg<regs::HbnIrqMode, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x14usize) as _) }
    }
    ///HBN wakeup/interrupt status flags (0x18).
    #[inline(always)]
    pub const fn irq_stat(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x18usize) as _) }
    }
    ///HBN wakeup/interrupt clear register (0x1C).
    #[inline(always)]
    pub const fn irq_clr(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x1cusize) as _) }
    }
    ///Brown-out detector (BOD/BOR) configuration and comparator status (0x2C).
    #[inline(always)]
    pub const fn bor_cfg(self) -> crate::common::Reg<regs::BorCfg, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x2cusize) as _) }
    }
    ///Global clock source selection in HBN domain.
    #[inline(always)]
    pub const fn glb(self) -> crate::common::Reg<regs::HbnGlb, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x30usize) as _) }
    }
    ///Always-on 32-bit retention scratchpad registers (HBN_RSV0..3, 0x100..0x10C).
    #[inline(always)]
    pub const fn rsv(self, n: usize) -> crate::common::Reg<u32, crate::common::RW> {
        assert!(n < 4usize);
        unsafe {
            crate::common::Reg::from_ptr(self.ptr.add(0x0100usize + n * 4usize) as _)
        }
    }
    ///32 kHz crystal oscillator control.
    #[inline(always)]
    pub const fn xtal32k(self) -> crate::common::Reg<regs::Xtal32k, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0204usize) as _) }
    }
}
pub mod regs {
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct BorCfg(pub u32);
    impl BorCfg {
        ///0 = POR-independent (interrupt/status only), 1 = POR-relevant (reset on brown-out).
        #[inline(always)]
        pub const fn bod_sel(&self) -> bool {
            let val = (self.0 >> 0usize) & 0x01;
            val != 0
        }
        ///0 = POR-independent (interrupt/status only), 1 = POR-relevant (reset on brown-out).
        #[inline(always)]
        pub fn set_bod_sel(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 0usize)) | (((val as u32) & 0x01) << 0usize);
        }
        ///Brown-out detection voltage threshold (2.05 V .. 2.40 V).
        #[inline(always)]
        pub const fn bod_vth(&self) -> super::vals::BodThreshold {
            let val = (self.0 >> 1usize) & 0x07;
            super::vals::BodThreshold::from_bits(val as u8)
        }
        ///Brown-out detection voltage threshold (2.05 V .. 2.40 V).
        #[inline(always)]
        pub fn set_bod_vth(&mut self, val: super::vals::BodThreshold) {
            self.0 = (self.0 & !(0x07 << 1usize))
                | (((val.to_bits() as u32) & 0x07) << 1usize);
        }
        ///Power up brown-out detector comparator.
        #[inline(always)]
        pub const fn pu_bod(&self) -> bool {
            let val = (self.0 >> 4usize) & 0x01;
            val != 0
        }
        ///Power up brown-out detector comparator.
        #[inline(always)]
        pub fn set_pu_bod(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 4usize)) | (((val as u32) & 0x01) << 4usize);
        }
        ///Read-only BOD comparator output (1 = supply below threshold).
        #[inline(always)]
        pub const fn r_bod_out(&self) -> bool {
            let val = (self.0 >> 5usize) & 0x01;
            val != 0
        }
        ///Read-only BOD comparator output (1 = supply below threshold).
        #[inline(always)]
        pub fn set_r_bod_out(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 5usize)) | (((val as u32) & 0x01) << 5usize);
        }
    }
    impl Default for BorCfg {
        #[inline(always)]
        fn default() -> BorCfg {
            BorCfg(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct HbnCtl(pub u32);
    impl HbnCtl {
        ///Enable 40-bit 32 kHz RTC counter.
        #[inline(always)]
        pub const fn rtc_en(&self) -> bool {
            let val = (self.0 >> 0usize) & 0x01;
            val != 0
        }
        ///Enable 40-bit 32 kHz RTC counter.
        #[inline(always)]
        pub fn set_rtc_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 0usize)) | (((val as u32) & 0x01) << 0usize);
        }
        ///RTC compare mode (1 = 40-bit compare).
        #[inline(always)]
        pub const fn rtc_ctl(&self) -> u8 {
            let val = (self.0 >> 1usize) & 0x07;
            val as u8
        }
        ///RTC compare mode (1 = 40-bit compare).
        #[inline(always)]
        pub fn set_rtc_ctl(&mut self, val: u8) {
            self.0 = (self.0 & !(0x07 << 1usize)) | (((val as u32) & 0x07) << 1usize);
        }
        #[inline(always)]
        pub const fn rtc_dly_option(&self) -> bool {
            let val = (self.0 >> 4usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_rtc_dly_option(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 4usize)) | (((val as u32) & 0x01) << 4usize);
        }
        ///Write 1 to enter HBN deep sleep mode.
        #[inline(always)]
        pub const fn hbn_mode(&self) -> bool {
            let val = (self.0 >> 7usize) & 0x01;
            val != 0
        }
        ///Write 1 to enter HBN deep sleep mode.
        #[inline(always)]
        pub fn set_hbn_mode(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 7usize)) | (((val as u32) & 0x01) << 7usize);
        }
        ///Power down HBN core domain in HBN1/HBN2.
        #[inline(always)]
        pub const fn pwrdn_hbn_core(&self) -> bool {
            let val = (self.0 >> 9usize) & 0x01;
            val != 0
        }
        ///Power down HBN core domain in HBN1/HBN2.
        #[inline(always)]
        pub fn set_pwrdn_hbn_core(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 9usize)) | (((val as u32) & 0x01) << 9usize);
        }
        ///Power down HBN RTC domain in HBN2.
        #[inline(always)]
        pub const fn pwrdn_hbn_rtc(&self) -> bool {
            let val = (self.0 >> 11usize) & 0x01;
            val != 0
        }
        ///Power down HBN RTC domain in HBN2.
        #[inline(always)]
        pub fn set_pwrdn_hbn_rtc(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 11usize)) | (((val as u32) & 0x01) << 11usize);
        }
        #[inline(always)]
        pub const fn sw_rst(&self) -> bool {
            let val = (self.0 >> 12usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_sw_rst(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 12usize)) | (((val as u32) & 0x01) << 12usize);
        }
        #[inline(always)]
        pub const fn ldo11_rt_vout_sel(&self) -> u8 {
            let val = (self.0 >> 15usize) & 0x0f;
            val as u8
        }
        #[inline(always)]
        pub fn set_ldo11_rt_vout_sel(&mut self, val: u8) {
            self.0 = (self.0 & !(0x0f << 15usize)) | (((val as u32) & 0x0f) << 15usize);
        }
        #[inline(always)]
        pub const fn ldo11_aon_vout_sel(&self) -> u8 {
            let val = (self.0 >> 19usize) & 0x0f;
            val as u8
        }
        #[inline(always)]
        pub fn set_ldo11_aon_vout_sel(&mut self, val: u8) {
            self.0 = (self.0 & !(0x0f << 19usize)) | (((val as u32) & 0x0f) << 19usize);
        }
        #[inline(always)]
        pub const fn hbn_state(&self) -> u8 {
            let val = (self.0 >> 28usize) & 0x0f;
            val as u8
        }
        #[inline(always)]
        pub fn set_hbn_state(&mut self, val: u8) {
            self.0 = (self.0 & !(0x0f << 28usize)) | (((val as u32) & 0x0f) << 28usize);
        }
    }
    impl Default for HbnCtl {
        #[inline(always)]
        fn default() -> HbnCtl {
            HbnCtl(0)
        }
    }
    ///HBN global clock configuration.
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct HbnGlb(pub u32);
    impl HbnGlb {
        ///XCLK source (0 = RC32M, 1 = XTAL).
        #[inline(always)]
        pub const fn root_clk_sel1(&self) -> super::vals::RootClkSel1 {
            let val = (self.0 >> 0usize) & 0x01;
            super::vals::RootClkSel1::from_bits(val as u8)
        }
        ///XCLK source (0 = RC32M, 1 = XTAL).
        #[inline(always)]
        pub fn set_root_clk_sel1(&mut self, val: super::vals::RootClkSel1) {
            self.0 = (self.0 & !(0x01 << 0usize))
                | (((val.to_bits() as u32) & 0x01) << 0usize);
        }
        ///MCU root clock source (0 = XCLK, 1 = PLL).
        #[inline(always)]
        pub const fn root_clk_sel2(&self) -> super::vals::RootClkSel2 {
            let val = (self.0 >> 1usize) & 0x01;
            super::vals::RootClkSel2::from_bits(val as u8)
        }
        ///MCU root clock source (0 = XCLK, 1 = PLL).
        #[inline(always)]
        pub fn set_root_clk_sel2(&mut self, val: super::vals::RootClkSel2) {
            self.0 = (self.0 & !(0x01 << 1usize))
                | (((val.to_bits() as u32) & 0x01) << 1usize);
        }
        ///Low bit of UART clock source selector.
        #[inline(always)]
        pub const fn uart_clk_sel(&self) -> bool {
            let val = (self.0 >> 2usize) & 0x01;
            val != 0
        }
        ///Low bit of UART clock source selector.
        #[inline(always)]
        pub fn set_uart_clk_sel(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 2usize)) | (((val as u32) & 0x01) << 2usize);
        }
        #[inline(always)]
        pub const fn f32k_sel(&self) -> u8 {
            let val = (self.0 >> 3usize) & 0x03;
            val as u8
        }
        #[inline(always)]
        pub fn set_f32k_sel(&mut self, val: u8) {
            self.0 = (self.0 & !(0x03 << 3usize)) | (((val as u32) & 0x03) << 3usize);
        }
        ///High bit of UART clock source selector.
        #[inline(always)]
        pub const fn uart_clk_sel2(&self) -> bool {
            let val = (self.0 >> 15usize) & 0x01;
            val != 0
        }
        ///High bit of UART clock source selector.
        #[inline(always)]
        pub fn set_uart_clk_sel2(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 15usize)) | (((val as u32) & 0x01) << 15usize);
        }
    }
    impl Default for HbnGlb {
        #[inline(always)]
        fn default() -> HbnGlb {
            HbnGlb(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct HbnIrqMode(pub u32);
    impl HbnIrqMode {
        #[inline(always)]
        pub const fn pin_wakeup_mode(&self) -> u8 {
            let val = (self.0 >> 0usize) & 0x0f;
            val as u8
        }
        #[inline(always)]
        pub fn set_pin_wakeup_mode(&mut self, val: u8) {
            self.0 = (self.0 & !(0x0f << 0usize)) | (((val as u32) & 0x0f) << 0usize);
        }
        #[inline(always)]
        pub const fn pin_wakeup_mask(&self) -> u8 {
            let val = (self.0 >> 4usize) & 0x0f;
            val as u8
        }
        #[inline(always)]
        pub fn set_pin_wakeup_mask(&mut self, val: u8) {
            self.0 = (self.0 & !(0x0f << 4usize)) | (((val as u32) & 0x0f) << 4usize);
        }
        #[inline(always)]
        pub const fn en_hw_pu_pd(&self) -> bool {
            let val = (self.0 >> 16usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_en_hw_pu_pd(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 16usize)) | (((val as u32) & 0x01) << 16usize);
        }
        #[inline(always)]
        pub const fn irq_bor_en(&self) -> bool {
            let val = (self.0 >> 18usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_irq_bor_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 18usize)) | (((val as u32) & 0x01) << 18usize);
        }
        #[inline(always)]
        pub const fn pin_wakeup_sel(&self) -> u8 {
            let val = (self.0 >> 24usize) & 0x07;
            val as u8
        }
        #[inline(always)]
        pub fn set_pin_wakeup_sel(&mut self, val: u8) {
            self.0 = (self.0 & !(0x07 << 24usize)) | (((val as u32) & 0x07) << 24usize);
        }
        #[inline(always)]
        pub const fn pin_wakeup_en(&self) -> bool {
            let val = (self.0 >> 27usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_pin_wakeup_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 27usize)) | (((val as u32) & 0x01) << 27usize);
        }
    }
    impl Default for HbnIrqMode {
        #[inline(always)]
        fn default() -> HbnIrqMode {
            HbnIrqMode(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct RtcTimeH(pub u32);
    impl RtcTimeH {
        ///High 8 bits of 40-bit RTC counter.
        #[inline(always)]
        pub const fn val(&self) -> u8 {
            let val = (self.0 >> 0usize) & 0xff;
            val as u8
        }
        ///High 8 bits of 40-bit RTC counter.
        #[inline(always)]
        pub fn set_val(&mut self, val: u8) {
            self.0 = (self.0 & !(0xff << 0usize)) | (((val as u32) & 0xff) << 0usize);
        }
        ///Pulse 1 then 0 to latch current RTC counter.
        #[inline(always)]
        pub const fn latch(&self) -> bool {
            let val = (self.0 >> 31usize) & 0x01;
            val != 0
        }
        ///Pulse 1 then 0 to latch current RTC counter.
        #[inline(always)]
        pub fn set_latch(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 31usize)) | (((val as u32) & 0x01) << 31usize);
        }
    }
    impl Default for RtcTimeH {
        #[inline(always)]
        fn default() -> RtcTimeH {
            RtcTimeH(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct Xtal32k(pub u32);
    impl Xtal32k {
        #[inline(always)]
        pub const fn inv_stre(&self) -> u8 {
            let val = (self.0 >> 9usize) & 0x03;
            val as u8
        }
        #[inline(always)]
        pub fn set_inv_stre(&mut self, val: u8) {
            self.0 = (self.0 & !(0x03 << 9usize)) | (((val as u32) & 0x03) << 9usize);
        }
        #[inline(always)]
        pub const fn pu_buf(&self) -> bool {
            let val = (self.0 >> 18usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_pu_buf(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 18usize)) | (((val as u32) & 0x01) << 18usize);
        }
        #[inline(always)]
        pub const fn pu(&self) -> bool {
            let val = (self.0 >> 19usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_pu(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 19usize)) | (((val as u32) & 0x01) << 19usize);
        }
        #[inline(always)]
        pub const fn hiz_en(&self) -> bool {
            let val = (self.0 >> 21usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_hiz_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 21usize)) | (((val as u32) & 0x01) << 21usize);
        }
    }
    impl Default for Xtal32k {
        #[inline(always)]
        fn default() -> Xtal32k {
            Xtal32k(0)
        }
    }
}
pub mod vals {
    #[repr(u8)]
    #[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
    pub enum BodThreshold {
        V2P05 = 0x0,
        V2P10 = 0x01,
        V2P15 = 0x02,
        V2P20 = 0x03,
        V2P25 = 0x04,
        V2P30 = 0x05,
        V2P35 = 0x06,
        V2P40 = 0x07,
    }
    impl BodThreshold {
        #[inline(always)]
        pub const fn from_bits(val: u8) -> BodThreshold {
            unsafe { core::mem::transmute(val & 0x07) }
        }
        #[inline(always)]
        pub const fn to_bits(self) -> u8 {
            unsafe { core::mem::transmute(self) }
        }
    }
    impl From<u8> for BodThreshold {
        #[inline(always)]
        fn from(val: u8) -> BodThreshold {
            BodThreshold::from_bits(val)
        }
    }
    impl From<BodThreshold> for u8 {
        #[inline(always)]
        fn from(val: BodThreshold) -> u8 {
            BodThreshold::to_bits(val)
        }
    }
    #[repr(u8)]
    #[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
    pub enum RootClkSel1 {
        RC32M = 0x0,
        XTAL = 0x01,
    }
    impl RootClkSel1 {
        #[inline(always)]
        pub const fn from_bits(val: u8) -> RootClkSel1 {
            unsafe { core::mem::transmute(val & 0x01) }
        }
        #[inline(always)]
        pub const fn to_bits(self) -> u8 {
            unsafe { core::mem::transmute(self) }
        }
    }
    impl From<u8> for RootClkSel1 {
        #[inline(always)]
        fn from(val: u8) -> RootClkSel1 {
            RootClkSel1::from_bits(val)
        }
    }
    impl From<RootClkSel1> for u8 {
        #[inline(always)]
        fn from(val: RootClkSel1) -> u8 {
            RootClkSel1::to_bits(val)
        }
    }
    #[repr(u8)]
    #[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
    pub enum RootClkSel2 {
        XCLK = 0x0,
        PLL = 0x01,
    }
    impl RootClkSel2 {
        #[inline(always)]
        pub const fn from_bits(val: u8) -> RootClkSel2 {
            unsafe { core::mem::transmute(val & 0x01) }
        }
        #[inline(always)]
        pub const fn to_bits(self) -> u8 {
            unsafe { core::mem::transmute(self) }
        }
    }
    impl From<u8> for RootClkSel2 {
        #[inline(always)]
        fn from(val: u8) -> RootClkSel2 {
            RootClkSel2::from_bits(val)
        }
    }
    impl From<RootClkSel2> for u8 {
        #[inline(always)]
        fn from(val: RootClkSel2) -> u8 {
            RootClkSel2::to_bits(val)
        }
    }
}
