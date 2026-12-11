#![allow(clippy::missing_safety_doc)]
#![allow(clippy::identity_op)]
#![allow(clippy::unnecessary_cast)]
#![allow(clippy::erasing_op)]
#![allow(clippy::len_without_is_empty)]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(unused)]
//!Peripheral access API (generated using chiptool v0.1.0 (305bd6e 2024-05-06))
///IEEE 802.15.4 MAC controller (M154, BL616/BL618).
#[derive(Copy, Clone, Eq, PartialEq)]
pub struct M154 {
    ptr: *mut u8,
}
unsafe impl Send for M154 {}
unsafe impl Sync for M154 {}
impl M154 {
    #[inline(always)]
    pub const unsafe fn from_ptr(ptr: *mut ()) -> Self {
        Self { ptr: ptr as _ }
    }
    #[inline(always)]
    pub const fn as_ptr(&self) -> *mut () {
        self.ptr as _
    }
    ///Control and RF channel frequency (MHz in bits 27..16).
    #[inline(always)]
    pub const fn ctrl(self) -> crate::common::Reg<regs::Ctrl, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0usize) as _) }
    }
    ///Interrupt enable mask (1 = enabled).
    #[inline(always)]
    pub const fn int_en(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x20usize) as _) }
    }
    ///Interrupt status clear (write 1 to clear).
    #[inline(always)]
    pub const fn int_clr(self) -> crate::common::Reg<u32, crate::common::W> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x24usize) as _) }
    }
    ///Secondary interrupt enable mask.
    #[inline(always)]
    pub const fn int_en2(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x28usize) as _) }
    }
    ///Interrupt status register.
    #[inline(always)]
    pub const fn int_status(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x30usize) as _) }
    }
    ///Free-running MAC symbol timer (16 us per tick).
    #[inline(always)]
    pub const fn symbol_timer(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x40usize) as _) }
    }
    ///TX CSMA-CA enable register (bit 0 = csma_en).
    #[inline(always)]
    pub const fn tx_csma(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x90usize) as _) }
    }
    ///TX / ACK state register.
    #[inline(always)]
    pub const fn tx_state(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0xb0usize) as _) }
    }
    ///TX control and trigger register (bit 0 = trigger, bit 2 = busy).
    #[inline(always)]
    pub const fn tx_ctrl(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0xb4usize) as _) }
    }
    ///MAC timing and idle state configuration.
    #[inline(always)]
    pub const fn mac_cfg0(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0xbcusize) as _) }
    }
    ///RX state / control register.
    #[inline(always)]
    pub const fn rx_ctrl(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0xc0usize) as _) }
    }
    ///RX frame filter and CRC status register.
    #[inline(always)]
    pub const fn rx_status(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0xc4usize) as _) }
    }
    ///RX filter and auto-ACK configuration.
    #[inline(always)]
    pub const fn rx_filter(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0xc8usize) as _) }
    }
    ///Primary PAN ID (bits 31..16) and short address (bits 15..0).
    #[inline(always)]
    pub const fn pan_short(
        self,
    ) -> crate::common::Reg<regs::PanShort, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0xccusize) as _) }
    }
    ///Primary 64-bit IEEE extended address (low 32 bits).
    #[inline(always)]
    pub const fn ext_addr_lo(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0xd0usize) as _) }
    }
    ///Primary 64-bit IEEE extended address (high 32 bits).
    #[inline(always)]
    pub const fn ext_addr_hi(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0xd4usize) as _) }
    }
    ///Secondary PAN ID (bits 31..16) and short address (bits 15..0).
    #[inline(always)]
    pub const fn pan_short_2(
        self,
    ) -> crate::common::Reg<regs::PanShort, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0xd8usize) as _) }
    }
    ///Secondary 64-bit IEEE extended address (low 32 bits).
    #[inline(always)]
    pub const fn ext_addr2_lo(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0xdcusize) as _) }
    }
    ///Secondary 64-bit IEEE extended address (high 32 bits).
    #[inline(always)]
    pub const fn ext_addr2_hi(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0xe0usize) as _) }
    }
    ///RX enable/disable triggers and promiscuous filter policy.
    #[inline(always)]
    pub const fn rx_cfg(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0xe4usize) as _) }
    }
    ///Hardware ACK wait timeout configuration.
    #[inline(always)]
    pub const fn ack_timeout(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0xfcusize) as _) }
    }
    ///Extended MAC configuration.
    #[inline(always)]
    pub const fn mac_cfg1(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0104usize) as _) }
    }
    ///PTA / Wi-Fi-BLE-15.4 coexistence priority configuration.
    #[inline(always)]
    pub const fn coex_cfg(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0180usize) as _) }
    }
    ///TX MPDU SRAM words (up to 124 bytes; FCS appended by hardware).
    #[inline(always)]
    pub const fn tx_buf(self, n: usize) -> crate::common::Reg<u32, crate::common::RW> {
        assert!(n < 31usize);
        unsafe {
            crate::common::Reg::from_ptr(self.ptr.add(0x0200usize + n * 4usize) as _)
        }
    }
    ///TX frame length metadata (bits 31..24 = psdu_len including 2B FCS).
    #[inline(always)]
    pub const fn tx_meta(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x027cusize) as _) }
    }
    ///TX data rate configuration (bits 9..8 = 0 for 250 kbps O-QPSK).
    #[inline(always)]
    pub const fn tx_rate(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0280usize) as _) }
    }
    ///RX MPDU SRAM words (up to 124 bytes).
    #[inline(always)]
    pub const fn rx_buf(self, n: usize) -> crate::common::Reg<u32, crate::common::R> {
        assert!(n < 31usize);
        unsafe {
            crate::common::Reg::from_ptr(self.ptr.add(0x0400usize + n * 4usize) as _)
        }
    }
    ///RX frame metadata (bits 31..24 = psdu_len including 2B FCS, bits 23..8 = FCS).
    #[inline(always)]
    pub const fn rx_meta(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x047cusize) as _) }
    }
}
pub mod regs {
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct Ctrl(pub u32);
    impl Ctrl {
        #[inline(always)]
        pub const fn en(&self) -> bool {
            let val = (self.0 >> 0usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 0usize)) | (((val as u32) & 0x01) << 0usize);
        }
        #[inline(always)]
        pub const fn rst(&self) -> bool {
            let val = (self.0 >> 1usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_rst(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 1usize)) | (((val as u32) & 0x01) << 1usize);
        }
        ///RF channel frequency in MHz (2405 + 5 * (channel - 11)).
        #[inline(always)]
        pub const fn freq_mhz(&self) -> u16 {
            let val = (self.0 >> 16usize) & 0x0fff;
            val as u16
        }
        ///RF channel frequency in MHz (2405 + 5 * (channel - 11)).
        #[inline(always)]
        pub fn set_freq_mhz(&mut self, val: u16) {
            self.0 = (self.0 & !(0x0fff << 16usize))
                | (((val as u32) & 0x0fff) << 16usize);
        }
    }
    impl Default for Ctrl {
        #[inline(always)]
        fn default() -> Ctrl {
            Ctrl(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct PanShort(pub u32);
    impl PanShort {
        #[inline(always)]
        pub const fn short_addr(&self) -> u16 {
            let val = (self.0 >> 0usize) & 0xffff;
            val as u16
        }
        #[inline(always)]
        pub fn set_short_addr(&mut self, val: u16) {
            self.0 = (self.0 & !(0xffff << 0usize))
                | (((val as u32) & 0xffff) << 0usize);
        }
        #[inline(always)]
        pub const fn pan_id(&self) -> u16 {
            let val = (self.0 >> 16usize) & 0xffff;
            val as u16
        }
        #[inline(always)]
        pub fn set_pan_id(&mut self, val: u16) {
            self.0 = (self.0 & !(0xffff << 16usize))
                | (((val as u32) & 0xffff) << 16usize);
        }
    }
    impl Default for PanShort {
        #[inline(always)]
        fn default() -> PanShort {
            PanShort(0)
        }
    }
}
