#![allow(clippy::missing_safety_doc)]
#![allow(clippy::identity_op)]
#![allow(clippy::unnecessary_cast)]
#![allow(clippy::erasing_op)]
#![allow(clippy::len_without_is_empty)]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(unused)]
//!Peripheral access API (generated using chiptool v0.1.0 (305bd6e 2024-05-06))
///Dual 32-bit hardware timer and watchdog.
#[derive(Copy, Clone, Eq, PartialEq)]
pub struct Timer {
    ptr: *mut u8,
}
unsafe impl Send for Timer {}
unsafe impl Sync for Timer {}
impl Timer {
    #[inline(always)]
    pub const unsafe fn from_ptr(ptr: *mut ()) -> Self {
        Self { ptr: ptr as _ }
    }
    #[inline(always)]
    pub const fn as_ptr(&self) -> *mut () {
        self.ptr as _
    }
    ///Timer and watchdog clock source select.
    #[inline(always)]
    pub const fn tccr(self) -> crate::common::Reg<regs::Tccr, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0usize) as _) }
    }
    ///Timer 0 match values 0..2.
    #[inline(always)]
    pub const fn tmr0(self, n: usize) -> crate::common::Reg<u32, crate::common::RW> {
        assert!(n < 3usize);
        unsafe {
            crate::common::Reg::from_ptr(self.ptr.add(0x10usize + n * 4usize) as _)
        }
    }
    ///Timer 1 match values 0..2.
    #[inline(always)]
    pub const fn tmr1(self, n: usize) -> crate::common::Reg<u32, crate::common::RW> {
        assert!(n < 3usize);
        unsafe {
            crate::common::Reg::from_ptr(self.ptr.add(0x1cusize + n * 4usize) as _)
        }
    }
    ///Timer 0 counter value.
    #[inline(always)]
    pub const fn tcr0(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x2cusize) as _) }
    }
    ///Timer 1 counter value.
    #[inline(always)]
    pub const fn tcr1(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x30usize) as _) }
    }
    ///Timer 0 match status.
    #[inline(always)]
    pub const fn tsr0(self) -> crate::common::Reg<regs::MatchBits, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x38usize) as _) }
    }
    ///Timer 1 match status.
    #[inline(always)]
    pub const fn tsr1(self) -> crate::common::Reg<regs::MatchBits, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x3cusize) as _) }
    }
    ///Timer 0 match interrupt enable.
    #[inline(always)]
    pub const fn tier0(self) -> crate::common::Reg<regs::MatchBits, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x44usize) as _) }
    }
    ///Timer 1 match interrupt enable.
    #[inline(always)]
    pub const fn tier1(self) -> crate::common::Reg<regs::MatchBits, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x48usize) as _) }
    }
    ///Timer 0 preload value.
    #[inline(always)]
    pub const fn tplvr0(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x50usize) as _) }
    }
    ///Timer 1 preload value.
    #[inline(always)]
    pub const fn tplvr1(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x54usize) as _) }
    }
    ///Timer 0 preload control.
    #[inline(always)]
    pub const fn tplcr0(self) -> crate::common::Reg<regs::Tplcr, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x5cusize) as _) }
    }
    ///Timer 1 preload control.
    #[inline(always)]
    pub const fn tplcr1(self) -> crate::common::Reg<regs::Tplcr, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x60usize) as _) }
    }
    ///Watchdog mode and enable.
    #[inline(always)]
    pub const fn wmer(self) -> crate::common::Reg<regs::Wmer, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x64usize) as _) }
    }
    ///Watchdog match value.
    #[inline(always)]
    pub const fn wmr(self) -> crate::common::Reg<regs::Wmr, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x68usize) as _) }
    }
    ///Watchdog counter value.
    #[inline(always)]
    pub const fn wvr(self) -> crate::common::Reg<regs::Wvr, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x6cusize) as _) }
    }
    ///Watchdog reset status.
    #[inline(always)]
    pub const fn wsr(self) -> crate::common::Reg<regs::Wsr, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x70usize) as _) }
    }
    ///Timer 0 interrupt clear.
    #[inline(always)]
    pub const fn ticr0(self) -> crate::common::Reg<regs::MatchBits, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x78usize) as _) }
    }
    ///Timer 1 interrupt clear.
    #[inline(always)]
    pub const fn ticr1(self) -> crate::common::Reg<regs::MatchBits, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x7cusize) as _) }
    }
    ///Watchdog interrupt clear.
    #[inline(always)]
    pub const fn wicr(self) -> crate::common::Reg<regs::Wicr, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x80usize) as _) }
    }
    ///Timer counter enable and clear.
    #[inline(always)]
    pub const fn tcer(self) -> crate::common::Reg<regs::Tcer, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x84usize) as _) }
    }
    ///Timer counter mode.
    #[inline(always)]
    pub const fn tcmr(self) -> crate::common::Reg<regs::Tcmr, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x88usize) as _) }
    }
    ///Timer 0 interrupt mode.
    #[inline(always)]
    pub const fn tilr0(self) -> crate::common::Reg<regs::MatchBits, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x90usize) as _) }
    }
    ///Timer 1 interrupt mode.
    #[inline(always)]
    pub const fn tilr1(self) -> crate::common::Reg<regs::MatchBits, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x94usize) as _) }
    }
    ///Watchdog counter reset (feed).
    #[inline(always)]
    pub const fn wcr(self) -> crate::common::Reg<regs::Wcr, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x98usize) as _) }
    }
    ///Watchdog first access key (0xBABA).
    #[inline(always)]
    pub const fn wfar(self) -> crate::common::Reg<regs::Wkey, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x9cusize) as _) }
    }
    ///Watchdog second access key (0xEB10).
    #[inline(always)]
    pub const fn wsar(self) -> crate::common::Reg<regs::Wkey, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0xa0usize) as _) }
    }
    ///Timer and watchdog clock dividers (minus one).
    #[inline(always)]
    pub const fn tcdr(self) -> crate::common::Reg<regs::Tcdr, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0xbcusize) as _) }
    }
}
pub mod regs {
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct MatchBits(pub u32);
    impl MatchBits {
        #[inline(always)]
        pub const fn m0(&self) -> bool {
            let val = (self.0 >> 0usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_m0(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 0usize)) | (((val as u32) & 0x01) << 0usize);
        }
        #[inline(always)]
        pub const fn m1(&self) -> bool {
            let val = (self.0 >> 1usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_m1(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 1usize)) | (((val as u32) & 0x01) << 1usize);
        }
        #[inline(always)]
        pub const fn m2(&self) -> bool {
            let val = (self.0 >> 2usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_m2(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 2usize)) | (((val as u32) & 0x01) << 2usize);
        }
    }
    impl Default for MatchBits {
        #[inline(always)]
        fn default() -> MatchBits {
            MatchBits(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct Tccr(pub u32);
    impl Tccr {
        #[inline(always)]
        pub const fn cs_0(&self) -> super::vals::ClkSrc {
            let val = (self.0 >> 0usize) & 0x0f;
            super::vals::ClkSrc::from_bits(val as u8)
        }
        #[inline(always)]
        pub fn set_cs_0(&mut self, val: super::vals::ClkSrc) {
            self.0 = (self.0 & !(0x0f << 0usize))
                | (((val.to_bits() as u32) & 0x0f) << 0usize);
        }
        #[inline(always)]
        pub const fn cs_1(&self) -> super::vals::ClkSrc {
            let val = (self.0 >> 4usize) & 0x0f;
            super::vals::ClkSrc::from_bits(val as u8)
        }
        #[inline(always)]
        pub fn set_cs_1(&mut self, val: super::vals::ClkSrc) {
            self.0 = (self.0 & !(0x0f << 4usize))
                | (((val.to_bits() as u32) & 0x0f) << 4usize);
        }
        #[inline(always)]
        pub const fn cs_wdt(&self) -> super::vals::ClkSrc {
            let val = (self.0 >> 8usize) & 0x0f;
            super::vals::ClkSrc::from_bits(val as u8)
        }
        #[inline(always)]
        pub fn set_cs_wdt(&mut self, val: super::vals::ClkSrc) {
            self.0 = (self.0 & !(0x0f << 8usize))
                | (((val.to_bits() as u32) & 0x0f) << 8usize);
        }
    }
    impl Default for Tccr {
        #[inline(always)]
        fn default() -> Tccr {
            Tccr(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct Tcdr(pub u32);
    impl Tcdr {
        #[inline(always)]
        pub const fn tcdr0(&self) -> u8 {
            let val = (self.0 >> 8usize) & 0xff;
            val as u8
        }
        #[inline(always)]
        pub fn set_tcdr0(&mut self, val: u8) {
            self.0 = (self.0 & !(0xff << 8usize)) | (((val as u32) & 0xff) << 8usize);
        }
        #[inline(always)]
        pub const fn tcdr1(&self) -> u8 {
            let val = (self.0 >> 16usize) & 0xff;
            val as u8
        }
        #[inline(always)]
        pub fn set_tcdr1(&mut self, val: u8) {
            self.0 = (self.0 & !(0xff << 16usize)) | (((val as u32) & 0xff) << 16usize);
        }
        #[inline(always)]
        pub const fn wcdr(&self) -> u8 {
            let val = (self.0 >> 24usize) & 0xff;
            val as u8
        }
        #[inline(always)]
        pub fn set_wcdr(&mut self, val: u8) {
            self.0 = (self.0 & !(0xff << 24usize)) | (((val as u32) & 0xff) << 24usize);
        }
    }
    impl Default for Tcdr {
        #[inline(always)]
        fn default() -> Tcdr {
            Tcdr(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct Tcer(pub u32);
    impl Tcer {
        #[inline(always)]
        pub const fn timer0_en(&self) -> bool {
            let val = (self.0 >> 1usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_timer0_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 1usize)) | (((val as u32) & 0x01) << 1usize);
        }
        #[inline(always)]
        pub const fn timer1_en(&self) -> bool {
            let val = (self.0 >> 2usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_timer1_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 2usize)) | (((val as u32) & 0x01) << 2usize);
        }
        #[inline(always)]
        pub const fn tcr0_cnt_clr(&self) -> bool {
            let val = (self.0 >> 5usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_tcr0_cnt_clr(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 5usize)) | (((val as u32) & 0x01) << 5usize);
        }
        #[inline(always)]
        pub const fn tcr1_cnt_clr(&self) -> bool {
            let val = (self.0 >> 6usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_tcr1_cnt_clr(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 6usize)) | (((val as u32) & 0x01) << 6usize);
        }
    }
    impl Default for Tcer {
        #[inline(always)]
        fn default() -> Tcer {
            Tcer(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct Tcmr(pub u32);
    impl Tcmr {
        #[inline(always)]
        pub const fn timer0_mode(&self) -> bool {
            let val = (self.0 >> 1usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_timer0_mode(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 1usize)) | (((val as u32) & 0x01) << 1usize);
        }
        #[inline(always)]
        pub const fn timer1_mode(&self) -> bool {
            let val = (self.0 >> 2usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_timer1_mode(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 2usize)) | (((val as u32) & 0x01) << 2usize);
        }
        #[inline(always)]
        pub const fn timer0_align(&self) -> bool {
            let val = (self.0 >> 5usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_timer0_align(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 5usize)) | (((val as u32) & 0x01) << 5usize);
        }
        #[inline(always)]
        pub const fn timer1_align(&self) -> bool {
            let val = (self.0 >> 6usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_timer1_align(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 6usize)) | (((val as u32) & 0x01) << 6usize);
        }
    }
    impl Default for Tcmr {
        #[inline(always)]
        fn default() -> Tcmr {
            Tcmr(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct Tplcr(pub u32);
    impl Tplcr {
        #[inline(always)]
        pub const fn mode(&self) -> u8 {
            let val = (self.0 >> 0usize) & 0x03;
            val as u8
        }
        #[inline(always)]
        pub fn set_mode(&mut self, val: u8) {
            self.0 = (self.0 & !(0x03 << 0usize)) | (((val as u32) & 0x03) << 0usize);
        }
    }
    impl Default for Tplcr {
        #[inline(always)]
        fn default() -> Tplcr {
            Tplcr(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct Wcr(pub u32);
    impl Wcr {
        #[inline(always)]
        pub const fn wcr(&self) -> bool {
            let val = (self.0 >> 0usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_wcr(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 0usize)) | (((val as u32) & 0x01) << 0usize);
        }
    }
    impl Default for Wcr {
        #[inline(always)]
        fn default() -> Wcr {
            Wcr(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct Wicr(pub u32);
    impl Wicr {
        #[inline(always)]
        pub const fn wiclr(&self) -> bool {
            let val = (self.0 >> 0usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_wiclr(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 0usize)) | (((val as u32) & 0x01) << 0usize);
        }
    }
    impl Default for Wicr {
        #[inline(always)]
        fn default() -> Wicr {
            Wicr(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct Wkey(pub u32);
    impl Wkey {
        #[inline(always)]
        pub const fn key(&self) -> u16 {
            let val = (self.0 >> 0usize) & 0xffff;
            val as u16
        }
        #[inline(always)]
        pub fn set_key(&mut self, val: u16) {
            self.0 = (self.0 & !(0xffff << 0usize))
                | (((val as u32) & 0xffff) << 0usize);
        }
    }
    impl Default for Wkey {
        #[inline(always)]
        fn default() -> Wkey {
            Wkey(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct Wmer(pub u32);
    impl Wmer {
        #[inline(always)]
        pub const fn we(&self) -> bool {
            let val = (self.0 >> 0usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_we(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 0usize)) | (((val as u32) & 0x01) << 0usize);
        }
        #[inline(always)]
        pub const fn wrie(&self) -> bool {
            let val = (self.0 >> 1usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_wrie(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 1usize)) | (((val as u32) & 0x01) << 1usize);
        }
    }
    impl Default for Wmer {
        #[inline(always)]
        fn default() -> Wmer {
            Wmer(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct Wmr(pub u32);
    impl Wmr {
        #[inline(always)]
        pub const fn wmr(&self) -> u16 {
            let val = (self.0 >> 0usize) & 0xffff;
            val as u16
        }
        #[inline(always)]
        pub fn set_wmr(&mut self, val: u16) {
            self.0 = (self.0 & !(0xffff << 0usize))
                | (((val as u32) & 0xffff) << 0usize);
        }
        #[inline(always)]
        pub const fn align(&self) -> bool {
            let val = (self.0 >> 16usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_align(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 16usize)) | (((val as u32) & 0x01) << 16usize);
        }
    }
    impl Default for Wmr {
        #[inline(always)]
        fn default() -> Wmr {
            Wmr(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct Wsr(pub u32);
    impl Wsr {
        #[inline(always)]
        pub const fn wts(&self) -> bool {
            let val = (self.0 >> 0usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_wts(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 0usize)) | (((val as u32) & 0x01) << 0usize);
        }
    }
    impl Default for Wsr {
        #[inline(always)]
        fn default() -> Wsr {
            Wsr(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct Wvr(pub u32);
    impl Wvr {
        #[inline(always)]
        pub const fn cnt(&self) -> u16 {
            let val = (self.0 >> 0usize) & 0xffff;
            val as u16
        }
        #[inline(always)]
        pub fn set_cnt(&mut self, val: u16) {
            self.0 = (self.0 & !(0xffff << 0usize))
                | (((val as u32) & 0xffff) << 0usize);
        }
    }
    impl Default for Wvr {
        #[inline(always)]
        fn default() -> Wvr {
            Wvr(0)
        }
    }
}
pub mod vals {
    #[repr(u8)]
    #[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
    pub enum ClkSrc {
        BCLK = 0x0,
        CLK_32K = 0x01,
        CLK_1K = 0x02,
        XTAL = 0x03,
        GPIO = 0x04,
        NO_CLOCK = 0x05,
        _RESERVED_6 = 0x06,
        _RESERVED_7 = 0x07,
        _RESERVED_8 = 0x08,
        _RESERVED_9 = 0x09,
        _RESERVED_a = 0x0a,
        _RESERVED_b = 0x0b,
        _RESERVED_c = 0x0c,
        _RESERVED_d = 0x0d,
        _RESERVED_e = 0x0e,
        _RESERVED_f = 0x0f,
    }
    impl ClkSrc {
        #[inline(always)]
        pub const fn from_bits(val: u8) -> ClkSrc {
            unsafe { core::mem::transmute(val & 0x0f) }
        }
        #[inline(always)]
        pub const fn to_bits(self) -> u8 {
            unsafe { core::mem::transmute(self) }
        }
    }
    impl From<u8> for ClkSrc {
        #[inline(always)]
        fn from(val: u8) -> ClkSrc {
            ClkSrc::from_bits(val)
        }
    }
    impl From<ClkSrc> for u8 {
        #[inline(always)]
        fn from(val: ClkSrc) -> u8 {
            ClkSrc::to_bits(val)
        }
    }
}
