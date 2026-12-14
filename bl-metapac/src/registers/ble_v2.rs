#![allow(clippy::missing_safety_doc)]
#![allow(clippy::identity_op)]
#![allow(clippy::unnecessary_cast)]
#![allow(clippy::erasing_op)]
#![allow(clippy::len_without_is_empty)]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(unused)]
//!Peripheral access API (generated using chiptool v0.1.0 (305bd6e 2024-05-06))
///RivieraWaves RW-DM (0x2800_0000) and RW-BLE 5.2 (0x2800_0800) baseband controller.
#[derive(Copy, Clone, Eq, PartialEq)]
pub struct Ble {
    ptr: *mut u8,
}
unsafe impl Send for Ble {}
unsafe impl Sync for Ble {}
impl Ble {
    #[inline(always)]
    pub const unsafe fn from_ptr(ptr: *mut ()) -> Self {
        Self { ptr: ptr as _ }
    }
    #[inline(always)]
    pub const fn as_ptr(&self) -> *mut () {
        self.ptr as _
    }
    ///RW-DM core control (bit 31 = master_soft_rst).
    #[inline(always)]
    pub const fn dm_cntl(self) -> crate::common::Reg<regs::DmCntl, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0usize) as _) }
    }
    ///RW-DM interrupt enable mask (bit 15 = fifo_int, bits 3..1 = timers).
    #[inline(always)]
    pub const fn dm_int_cntl1(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x18usize) as _) }
    }
    ///RW-DM masked interrupt status.
    #[inline(always)]
    pub const fn dm_int_stat1(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x1cusize) as _) }
    }
    ///RW-DM interrupt acknowledge (write 1 to clear).
    #[inline(always)]
    pub const fn dm_int_ack1(self) -> crate::common::Reg<u32, crate::common::W> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x20usize) as _) }
    }
    ///Activity FIFO status (bit 1 = end, 2 = skip, 3 = tx, 4 = rx, 27..24 = curr_et, 31..28 = skip_et).
    #[inline(always)]
    pub const fn dm_act_fifo_stat(
        self,
    ) -> crate::common::Reg<regs::ActFifoStat, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x24usize) as _) }
    }
    ///Deep sleep control.
    #[inline(always)]
    pub const fn dm_deepsl_cntl(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x30usize) as _) }
    }
    ///Oscillator / radio wakeup timing preset.
    #[inline(always)]
    pub const fn dm_enb_preset(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x3cusize) as _) }
    }
    ///Prefetch (bits 8..0) and prefetch-abort (bits 25..16) timing in microseconds.
    #[inline(always)]
    pub const fn dm_timgen_cntl(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0xe0usize) as _) }
    }
    ///Half-slot (312.5 us) clock counter (write bit 31 to sample; read bits 27..0).
    #[inline(always)]
    pub const fn dm_slot_clk(
        self,
    ) -> crate::common::Reg<regs::SlotClk, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0100usize) as _) }
    }
    ///Half-microsecond down-counter within current half-slot (0..624).
    #[inline(always)]
    pub const fn dm_fine_time_cnt(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0104usize) as _) }
    }
    ///Activity scheduler trigger (bit 31 = start_act, bits 3..0 = et_idx).
    #[inline(always)]
    pub const fn dm_act_sch_cntl(
        self,
    ) -> crate::common::Reg<regs::ActSchCntl, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0110usize) as _) }
    }
    ///RW-BLE core control (bit 8 = rwble_en, bit 31 = master_soft_rst).
    #[inline(always)]
    pub const fn ble_cntl(self) -> crate::common::Reg<regs::BleCntl, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0800usize) as _) }
    }
    ///RW-BLE interrupt enable mask.
    #[inline(always)]
    pub const fn ble_int_cntl0(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x080cusize) as _) }
    }
    ///RW-BLE masked interrupt status.
    #[inline(always)]
    pub const fn ble_int_stat0(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0810usize) as _) }
    }
    ///RW-BLE interrupt acknowledge (write 1 to clear).
    #[inline(always)]
    pub const fn ble_int_ack0(self) -> crate::common::Reg<u32, crate::common::W> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0814usize) as _) }
    }
    ///Exchange memory 32-bit word offset of current RX descriptor.
    #[inline(always)]
    pub const fn ble_curr_rx_desc_ptr(
        self,
    ) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0828usize) as _) }
    }
    ///Advertising timing control.
    #[inline(always)]
    pub const fn ble_adv_tim(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x082cusize) as _) }
    }
    ///1M PHY radio TX/RX path delay timing.
    #[inline(always)]
    pub const fn ble_radio_txrx_tim0(
        self,
    ) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0880usize) as _) }
    }
    ///2M PHY radio TX/RX path delay timing.
    #[inline(always)]
    pub const fn ble_radio_txrx_tim1(
        self,
    ) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0884usize) as _) }
    }
    ///Coded PHY radio TX/RX path delay timing.
    #[inline(always)]
    pub const fn ble_radio_txrx_tim2(
        self,
    ) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0888usize) as _) }
    }
    ///Radio TX/RX timing 3.
    #[inline(always)]
    pub const fn ble_radio_txrx_tim3(
        self,
    ) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x088cusize) as _) }
    }
    ///1M PHY radio power-up/down timing.
    #[inline(always)]
    pub const fn ble_radio_pwrup_dn0(
        self,
    ) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0890usize) as _) }
    }
    ///2M PHY radio power-up/down timing.
    #[inline(always)]
    pub const fn ble_radio_pwrup_dn1(
        self,
    ) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0894usize) as _) }
    }
    ///Coded S=8 PHY radio power-up/down timing.
    #[inline(always)]
    pub const fn ble_radio_pwrup_dn2(
        self,
    ) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0898usize) as _) }
    }
    ///Coded S=2 PHY radio power-up/down timing.
    #[inline(always)]
    pub const fn ble_radio_pwrup_dn3(
        self,
    ) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x089cusize) as _) }
    }
    ///BLE timing generator control.
    #[inline(always)]
    pub const fn ble_timgen_cntl(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0930usize) as _) }
    }
    ///Whitelist control (entry count in bits 23..16, EM word pointer in bits 13..0).
    #[inline(always)]
    pub const fn ble_wl_cntl(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0940usize) as _) }
    }
    ///Whitelist base EM word pointer.
    #[inline(always)]
    pub const fn ble_wl_ptr(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0944usize) as _) }
    }
    ///Whitelist device count / scan backoff.
    #[inline(always)]
    pub const fn ble_wl_nbdev(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0948usize) as _) }
    }
    ///BLE/WLAN PTA coexistence interface control 0.
    #[inline(always)]
    pub const fn ble_coex_if_cntl0(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0950usize) as _) }
    }
    ///Resolving address list control.
    #[inline(always)]
    pub const fn ble_ral_cntl(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0970usize) as _) }
    }
    ///Resolving address list base EM word pointer.
    #[inline(always)]
    pub const fn ble_ral_ptr(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0974usize) as _) }
    }
    ///Local RPA PRAND seed (bit 31 = init).
    #[inline(always)]
    pub const fn ble_ral_local_rnd(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0978usize) as _) }
    }
    ///Peer RPA PRAND seed (bit 31 = init).
    #[inline(always)]
    pub const fn ble_ral_peer_rnd(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x097cusize) as _) }
    }
    ///Extended radio TX/RX timing 0.
    #[inline(always)]
    pub const fn ble_radio_txrx_tim_ext0(
        self,
    ) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0980usize) as _) }
    }
    ///Extended radio TX/RX timing 1.
    #[inline(always)]
    pub const fn ble_radio_txrx_tim_ext1(
        self,
    ) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0984usize) as _) }
    }
    ///Extended radio TX/RX timing 2.
    #[inline(always)]
    pub const fn ble_radio_txrx_tim_ext2(
        self,
    ) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0988usize) as _) }
    }
    ///Extended radio TX/RX timing 3.
    #[inline(always)]
    pub const fn ble_radio_txrx_tim_ext3(
        self,
    ) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x098cusize) as _) }
    }
    ///BLE coexistence control 0.
    #[inline(always)]
    pub const fn ble_coex_cntl0(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x09c0usize) as _) }
    }
    ///Search timeout / coexistence control 1.
    #[inline(always)]
    pub const fn ble_search_timeout(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x09e0usize) as _) }
    }
}
pub mod regs {
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct ActFifoStat(pub u32);
    impl ActFifoStat {
        #[inline(always)]
        pub const fn start_act(&self) -> bool {
            let val = (self.0 >> 0usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_start_act(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 0usize)) | (((val as u32) & 0x01) << 0usize);
        }
        #[inline(always)]
        pub const fn end_act(&self) -> bool {
            let val = (self.0 >> 1usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_end_act(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 1usize)) | (((val as u32) & 0x01) << 1usize);
        }
        #[inline(always)]
        pub const fn skip_act(&self) -> bool {
            let val = (self.0 >> 2usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_skip_act(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 2usize)) | (((val as u32) & 0x01) << 2usize);
        }
        #[inline(always)]
        pub const fn tx_int(&self) -> bool {
            let val = (self.0 >> 3usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_tx_int(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 3usize)) | (((val as u32) & 0x01) << 3usize);
        }
        #[inline(always)]
        pub const fn rx_int(&self) -> bool {
            let val = (self.0 >> 4usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_rx_int(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 4usize)) | (((val as u32) & 0x01) << 4usize);
        }
        #[inline(always)]
        pub const fn curr_et_idx(&self) -> u8 {
            let val = (self.0 >> 24usize) & 0x0f;
            val as u8
        }
        #[inline(always)]
        pub fn set_curr_et_idx(&mut self, val: u8) {
            self.0 = (self.0 & !(0x0f << 24usize)) | (((val as u32) & 0x0f) << 24usize);
        }
        #[inline(always)]
        pub const fn skip_et_idx(&self) -> u8 {
            let val = (self.0 >> 28usize) & 0x0f;
            val as u8
        }
        #[inline(always)]
        pub fn set_skip_et_idx(&mut self, val: u8) {
            self.0 = (self.0 & !(0x0f << 28usize)) | (((val as u32) & 0x0f) << 28usize);
        }
    }
    impl Default for ActFifoStat {
        #[inline(always)]
        fn default() -> ActFifoStat {
            ActFifoStat(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct ActSchCntl(pub u32);
    impl ActSchCntl {
        #[inline(always)]
        pub const fn entry_idx(&self) -> u8 {
            let val = (self.0 >> 0usize) & 0x0f;
            val as u8
        }
        #[inline(always)]
        pub fn set_entry_idx(&mut self, val: u8) {
            self.0 = (self.0 & !(0x0f << 0usize)) | (((val as u32) & 0x0f) << 0usize);
        }
        #[inline(always)]
        pub const fn start_act(&self) -> bool {
            let val = (self.0 >> 31usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_start_act(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 31usize)) | (((val as u32) & 0x01) << 31usize);
        }
    }
    impl Default for ActSchCntl {
        #[inline(always)]
        fn default() -> ActSchCntl {
            ActSchCntl(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct BleCntl(pub u32);
    impl BleCntl {
        #[inline(always)]
        pub const fn rwble_en(&self) -> bool {
            let val = (self.0 >> 8usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_rwble_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 8usize)) | (((val as u32) & 0x01) << 8usize);
        }
        #[inline(always)]
        pub const fn advertfilt_en(&self) -> bool {
            let val = (self.0 >> 22usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_advertfilt_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 22usize)) | (((val as u32) & 0x01) << 22usize);
        }
        #[inline(always)]
        pub const fn master_soft_rst(&self) -> bool {
            let val = (self.0 >> 31usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_master_soft_rst(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 31usize)) | (((val as u32) & 0x01) << 31usize);
        }
    }
    impl Default for BleCntl {
        #[inline(always)]
        fn default() -> BleCntl {
            BleCntl(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct DmCntl(pub u32);
    impl DmCntl {
        #[inline(always)]
        pub const fn master_soft_rst(&self) -> bool {
            let val = (self.0 >> 31usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_master_soft_rst(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 31usize)) | (((val as u32) & 0x01) << 31usize);
        }
    }
    impl Default for DmCntl {
        #[inline(always)]
        fn default() -> DmCntl {
            DmCntl(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct SlotClk(pub u32);
    impl SlotClk {
        #[inline(always)]
        pub const fn sclk(&self) -> u32 {
            let val = (self.0 >> 0usize) & 0x0fff_ffff;
            val as u32
        }
        #[inline(always)]
        pub fn set_sclk(&mut self, val: u32) {
            self.0 = (self.0 & !(0x0fff_ffff << 0usize))
                | (((val as u32) & 0x0fff_ffff) << 0usize);
        }
        #[inline(always)]
        pub const fn samp(&self) -> bool {
            let val = (self.0 >> 31usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_samp(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 31usize)) | (((val as u32) & 0x01) << 31usize);
        }
    }
    impl Default for SlotClk {
        #[inline(always)]
        fn default() -> SlotClk {
            SlotClk(0)
        }
    }
}
