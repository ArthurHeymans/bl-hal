#![allow(clippy::missing_safety_doc)]
#![allow(clippy::identity_op)]
#![allow(clippy::unnecessary_cast)]
#![allow(clippy::erasing_op)]
#![allow(clippy::len_without_is_empty)]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(unused)]
//!Peripheral access API (generated using chiptool v0.1.0 (305bd6e 2024-05-06))
///RivieraWaves NXMAC 802.11 Wi-Fi MAC controller (0x24B0_0000).
#[derive(Copy, Clone, Eq, PartialEq)]
pub struct Wifi {
    ptr: *mut u8,
}
unsafe impl Send for Wifi {}
unsafe impl Sync for Wifi {}
impl Wifi {
    #[inline(always)]
    pub const unsafe fn from_ptr(ptr: *mut ()) -> Self {
        Self { ptr: ptr as _ }
    }
    #[inline(always)]
    pub const fn as_ptr(&self) -> *mut () {
        self.ptr as _
    }
    #[inline(always)]
    pub const fn mac_capabilities(
        self,
    ) -> crate::common::Reg<regs::MacCapabilities, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x04usize) as _) }
    }
    ///Station MAC address low 32 bits (bytes 0..3, 0x24B0_0010, confirmed mm_hw_info_set).
    #[inline(always)]
    pub const fn mac_addr_lo(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x10usize) as _) }
    }
    ///Station MAC address high 16 bits (bytes 4..5, 0x24B0_0014, confirmed mm_hw_info_set).
    #[inline(always)]
    pub const fn mac_addr_hi(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x14usize) as _) }
    }
    ///Associated BSSID low 32 bits (bytes 0..3, 0x24B0_0020, confirmed mm_hw_config_handler).
    #[inline(always)]
    pub const fn bssid_lo(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x20usize) as _) }
    }
    ///Associated BSSID high 16 bits (bytes 4..5, 0x24B0_0024, confirmed mm_hw_config_handler).
    #[inline(always)]
    pub const fn bssid_hi(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x24usize) as _) }
    }
    #[inline(always)]
    pub const fn bss_color(
        self,
    ) -> crate::common::Reg<regs::BssColor, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x34usize) as _) }
    }
    ///MAC state control (bits 3..0 = current state, bits 7..4 = next state, 0=IDLE, 3=ACTIVE).
    #[inline(always)]
    pub const fn state_cntrl(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x38usize) as _) }
    }
    ///MAC control 1 (RX/TX/ACK/CTS/BAR/HE enable bits).
    #[inline(always)]
    pub const fn mac_cntrl_1(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x4cusize) as _) }
    }
    ///MAC control 2 (Block Ack enable and software reset triggers).
    #[inline(always)]
    pub const fn mac_cntrl_2(
        self,
    ) -> crate::common::Reg<regs::MacControl2, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x54usize) as _) }
    }
    ///RX frame filter control (0x7FFF_FFDE for monitor/promiscuous).
    #[inline(always)]
    pub const fn rx_cntrl(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x60usize) as _) }
    }
    ///RX filter control 2.
    #[inline(always)]
    pub const fn rx_cntrl_2(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x64usize) as _) }
    }
    #[inline(always)]
    pub const fn beacon_control(
        self,
    ) -> crate::common::Reg<regs::BeaconControl, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x68usize) as _) }
    }
    #[inline(always)]
    pub const fn peer_data_lo(
        self,
        n: usize,
    ) -> crate::common::Reg<u32, crate::common::RW> {
        assert!(n < 4usize);
        unsafe {
            crate::common::Reg::from_ptr(self.ptr.add(0xacusize + n * 4usize) as _)
        }
    }
    #[inline(always)]
    pub const fn peer_addr_lo(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0xbcusize) as _) }
    }
    #[inline(always)]
    pub const fn peer_addr_hi(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0xc0usize) as _) }
    }
    #[inline(always)]
    pub const fn peer_command(
        self,
    ) -> crate::common::Reg<regs::PeerCommand, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0xc4usize) as _) }
    }
    #[inline(always)]
    pub const fn peer_data_hi(
        self,
        n: usize,
    ) -> crate::common::Reg<u32, crate::common::RW> {
        assert!(n < 4usize);
        unsafe {
            crate::common::Reg::from_ptr(self.ptr.add(0xc8usize + n * 4usize) as _)
        }
    }
    ///Local TSF timer low 32 bits (microseconds).
    #[inline(always)]
    pub const fn tsf_lo(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0120usize) as _) }
    }
    ///EDCA AC1 (Best Effort) parameters (AIFSN/CWmin/CWmax/TXOP, 0x24B0_0204).
    #[inline(always)]
    pub const fn edca_ac1(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0204usize) as _) }
    }
    ///Platform DMA / MAC software reset (self-clearing, 0x24B0_8050).
    #[inline(always)]
    pub const fn dma_sw_rst(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x8050usize) as _) }
    }
    ///General MAC interrupt status (0x24B0_806C).
    #[inline(always)]
    pub const fn gen_int_status(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x806cusize) as _) }
    }
    ///General MAC interrupt acknowledge (0x24B0_8070, W1C).
    #[inline(always)]
    pub const fn gen_int_ack(self) -> crate::common::Reg<u32, crate::common::W> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x8070usize) as _) }
    }
    ///General MAC interrupt enable mask (0x24B0_8074).
    #[inline(always)]
    pub const fn gen_int_enable(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x8074usize) as _) }
    }
    ///TX/RX interrupt status (0x24B0_8078).
    #[inline(always)]
    pub const fn txrx_int_status(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x8078usize) as _) }
    }
    ///TX/RX interrupt acknowledge (0x24B0_807C, W1C).
    #[inline(always)]
    pub const fn txrx_int_ack(self) -> crate::common::Reg<u32, crate::common::W> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x807cusize) as _) }
    }
    ///TX/RX interrupt enable mask (0x24B0_8080).
    #[inline(always)]
    pub const fn txrx_int_enable(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x8080usize) as _) }
    }
    ///Secondary MAC/VIF address mask low (zeroed in mm_hw_info_set, 0x24B0_80A4).
    #[inline(always)]
    pub const fn bss_addr_mask_lo(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x80a4usize) as _) }
    }
    ///Secondary MAC/VIF address mask high (zeroed in mm_hw_info_set, 0x24B0_80A8).
    #[inline(always)]
    pub const fn bss_addr_mask_hi(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x80a8usize) as _) }
    }
    ///TX/RX DMA control set (newhead/newtail/halt triggers, 0x24B0_8180).
    #[inline(always)]
    pub const fn dma_cntrl_set(self) -> crate::common::Reg<u32, crate::common::W> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x8180usize) as _) }
    }
    ///TX/RX DMA control clear (clear halt/status bits, 0x24B0_8184).
    #[inline(always)]
    pub const fn dma_cntrl_clear(self) -> crate::common::Reg<u32, crate::common::W> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x8184usize) as _) }
    }
    ///TX DMA channel states (2 bits per queue: BCN/AC0/AC1/AC2/AC3, 0x24B0_8188).
    #[inline(always)]
    pub const fn dma_status_2(self) -> crate::common::Reg<u32, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x8188usize) as _) }
    }
    ///Beacon queue TX header descriptor pointer (0x24B0_8198).
    #[inline(always)]
    pub const fn tx_bcn_head_ptr(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x8198usize) as _) }
    }
    ///AC0 (BK) TX header descriptor pointer (0x24B0_819C).
    #[inline(always)]
    pub const fn tx_ac0_head_ptr(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x819cusize) as _) }
    }
    ///AC1 (BE) TX header descriptor pointer (0x24B0_81A0).
    #[inline(always)]
    pub const fn tx_ac1_head_ptr(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x81a0usize) as _) }
    }
    ///AC2 (VI) TX header descriptor pointer (0x24B0_81A4).
    #[inline(always)]
    pub const fn tx_ac2_head_ptr(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x81a4usize) as _) }
    }
    ///AC3 (VO) TX header descriptor pointer (0x24B0_81A8).
    #[inline(always)]
    pub const fn tx_ac3_head_ptr(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x81a8usize) as _) }
    }
    ///Hardware RX ring buffer 1 start pointer (0x24B0_81C8).
    #[inline(always)]
    pub const fn rx_buf1_start(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x81c8usize) as _) }
    }
    ///Hardware RX ring buffer 1 end pointer (inclusive last word, 0x24B0_81CC).
    #[inline(always)]
    pub const fn rx_buf1_end(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x81ccusize) as _) }
    }
    ///Hardware RX ring buffer 1 software read pointer (0x24B0_81D0).
    #[inline(always)]
    pub const fn rx_buf1_rd(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x81d0usize) as _) }
    }
    ///Hardware RX ring buffer 1 write pointer (bit 31 = wrap, 0x24B0_81D4).
    #[inline(always)]
    pub const fn rx_buf1_wr(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x81d4usize) as _) }
    }
    ///Hardware RX ring buffer 2 start pointer (0x24B0_81D8).
    #[inline(always)]
    pub const fn rx_buf2_start(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x81d8usize) as _) }
    }
    ///Hardware RX ring buffer 2 end pointer (0x24B0_81DC).
    #[inline(always)]
    pub const fn rx_buf2_end(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x81dcusize) as _) }
    }
    ///Hardware RX ring buffer 2 software read pointer (0x24B0_81E0).
    #[inline(always)]
    pub const fn rx_buf2_rd(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x81e0usize) as _) }
    }
    ///Hardware RX ring buffer 2 write pointer (0x24B0_81E4).
    #[inline(always)]
    pub const fn rx_buf2_wr(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x81e4usize) as _) }
    }
    ///Hardware RX ring buffer configuration (0x24B0_81E8).
    #[inline(always)]
    pub const fn rx_buf_cfg(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x81e8usize) as _) }
    }
    ///PHY hardware capabilities (HDMCONFIG at 0x24C0_0000).
    #[inline(always)]
    pub const fn hdm_config(
        self,
    ) -> crate::common::Reg<regs::HdmConfig, crate::common::R> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0010_0000usize) as _) }
    }
    ///PHY receive user IDs (assigned, unassigned and broadcast).
    #[inline(always)]
    pub const fn phy_aid(self, n: usize) -> crate::common::Reg<u32, crate::common::RW> {
        assert!(n < 3usize);
        unsafe {
            crate::common::Reg::from_ptr(
                self.ptr.add(0x0010_08c0usize + n * 4usize) as _,
            )
        }
    }
}
pub mod regs {
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct BeaconControl(pub u32);
    impl BeaconControl {
        #[inline(always)]
        pub const fn aid(&self) -> u16 {
            let val = (self.0 >> 16usize) & 0xffff;
            val as u16
        }
        #[inline(always)]
        pub fn set_aid(&mut self, val: u16) {
            self.0 = (self.0 & !(0xffff << 16usize))
                | (((val as u32) & 0xffff) << 16usize);
        }
    }
    impl Default for BeaconControl {
        #[inline(always)]
        fn default() -> BeaconControl {
            BeaconControl(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct BssColor(pub u32);
    impl BssColor {
        #[inline(always)]
        pub const fn color(&self) -> u8 {
            let val = (self.0 >> 0usize) & 0x3f;
            val as u8
        }
        #[inline(always)]
        pub fn set_color(&mut self, val: u8) {
            self.0 = (self.0 & !(0x3f << 0usize)) | (((val as u32) & 0x3f) << 0usize);
        }
        #[inline(always)]
        pub const fn enabled(&self) -> bool {
            let val = (self.0 >> 8usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_enabled(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 8usize)) | (((val as u32) & 0x01) << 8usize);
        }
        #[inline(always)]
        pub const fn partial(&self) -> bool {
            let val = (self.0 >> 9usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_partial(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 9usize)) | (((val as u32) & 0x01) << 9usize);
        }
    }
    impl Default for BssColor {
        #[inline(always)]
        fn default() -> BssColor {
            BssColor(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct HdmConfig(pub u32);
    impl HdmConfig {
        #[inline(always)]
        pub const fn he(&self) -> bool {
            let val = (self.0 >> 21usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_he(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 21usize)) | (((val as u32) & 0x01) << 21usize);
        }
        #[inline(always)]
        pub const fn ldpc_tx(&self) -> bool {
            let val = (self.0 >> 26usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_ldpc_tx(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 26usize)) | (((val as u32) & 0x01) << 26usize);
        }
        #[inline(always)]
        pub const fn ldpc_rx(&self) -> bool {
            let val = (self.0 >> 27usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_ldpc_rx(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 27usize)) | (((val as u32) & 0x01) << 27usize);
        }
        #[inline(always)]
        pub const fn mu_mimo_rx(&self) -> bool {
            let val = (self.0 >> 30usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_mu_mimo_rx(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 30usize)) | (((val as u32) & 0x01) << 30usize);
        }
    }
    impl Default for HdmConfig {
        #[inline(always)]
        fn default() -> HdmConfig {
            HdmConfig(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct MacCapabilities(pub u32);
    impl MacCapabilities {
        #[inline(always)]
        pub const fn he(&self) -> bool {
            let val = (self.0 >> 15usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_he(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 15usize)) | (((val as u32) & 0x01) << 15usize);
        }
    }
    impl Default for MacCapabilities {
        #[inline(always)]
        fn default() -> MacCapabilities {
            MacCapabilities(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct MacControl2(pub u32);
    impl MacControl2 {
        #[inline(always)]
        pub const fn ba_enable(&self) -> bool {
            let val = (self.0 >> 7usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_ba_enable(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 7usize)) | (((val as u32) & 0x01) << 7usize);
        }
    }
    impl Default for MacControl2 {
        #[inline(always)]
        fn default() -> MacControl2 {
            MacControl2(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct PeerCommand(pub u32);
    impl PeerCommand {
        #[inline(always)]
        pub const fn address_only(&self) -> bool {
            let val = (self.0 >> 1usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_address_only(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 1usize)) | (((val as u32) & 0x01) << 1usize);
        }
        #[inline(always)]
        pub const fn cipher(&self) -> u8 {
            let val = (self.0 >> 8usize) & 0x0f;
            val as u8
        }
        #[inline(always)]
        pub fn set_cipher(&mut self, val: u8) {
            self.0 = (self.0 & !(0x0f << 8usize)) | (((val as u32) & 0x0f) << 8usize);
        }
        #[inline(always)]
        pub const fn slot(&self) -> u8 {
            let val = (self.0 >> 16usize) & 0xff;
            val as u8
        }
        #[inline(always)]
        pub fn set_slot(&mut self, val: u8) {
            self.0 = (self.0 & !(0xff << 16usize)) | (((val as u32) & 0xff) << 16usize);
        }
        #[inline(always)]
        pub const fn write(&self) -> bool {
            let val = (self.0 >> 30usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_write(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 30usize)) | (((val as u32) & 0x01) << 30usize);
        }
    }
    impl Default for PeerCommand {
        #[inline(always)]
        fn default() -> PeerCommand {
            PeerCommand(0)
        }
    }
}
