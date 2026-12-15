#![allow(clippy::missing_safety_doc)]
#![allow(clippy::identity_op)]
#![allow(clippy::unnecessary_cast)]
#![allow(clippy::erasing_op)]
#![allow(clippy::len_without_is_empty)]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(unused)]
//!Peripheral access API (generated using chiptool v0.1.0 (305bd6e 2024-05-06))
///Global configuration peripheral (GLB v2, BL616/BL618/BL808).
#[derive(Copy, Clone, Eq, PartialEq)]
pub struct Glb {
    ptr: *mut u8,
}
unsafe impl Send for Glb {}
unsafe impl Sync for Glb {}
impl Glb {
    #[inline(always)]
    pub const unsafe fn from_ptr(ptr: *mut ()) -> Self {
        Self { ptr: ptr as _ }
    }
    #[inline(always)]
    pub const fn as_ptr(&self) -> *mut () {
        self.ptr as _
    }
    ///System clock configuration 0.
    #[inline(always)]
    pub const fn sys_cfg0(self) -> crate::common::Reg<regs::SysCfg0, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x90usize) as _) }
    }
    ///GPADC clock divider, source, and gate configuration.
    #[inline(always)]
    pub const fn adc_cfg0(self) -> crate::common::Reg<regs::AdcCfg0, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0110usize) as _) }
    }
    ///GPDAC analog reset, voltage reference, and clock/data mux control.
    #[inline(always)]
    pub const fn dac_cfg0(self) -> crate::common::Reg<regs::DacCfg0, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0120usize) as _) }
    }
    ///GPDAC channel A enable, pad output, range, and mux control.
    #[inline(always)]
    pub const fn dac_cfg1(self) -> crate::common::Reg<regs::DacCfg1, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0124usize) as _) }
    }
    ///GPDAC channel B enable, pad output, range, and mux control.
    #[inline(always)]
    pub const fn dac_cfg2(self) -> crate::common::Reg<regs::DacCfg2, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0128usize) as _) }
    }
    ///GPDAC 12-bit register data for channels A and B.
    #[inline(always)]
    pub const fn dac_cfg3(self) -> crate::common::Reg<regs::DacCfg3, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x012cusize) as _) }
    }
    ///IR clock divider and gate configuration.
    #[inline(always)]
    pub const fn ir_cfg0(self) -> crate::common::Reg<regs::IrCfg0, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0140usize) as _) }
    }
    ///IR receiver GPIO pad selection (GPIO9..GPIO23).
    #[inline(always)]
    pub const fn ir_cfg1(self) -> crate::common::Reg<regs::IrCfg1, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0144usize) as _) }
    }
    ///UART clock divider and gate configuration.
    #[inline(always)]
    pub const fn uart_cfg0(
        self,
    ) -> crate::common::Reg<regs::UartCfg0, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0150usize) as _) }
    }
    ///UART signal multiplexer group 0 (signals 0..7).
    #[inline(always)]
    pub const fn uart_cfg1(
        self,
    ) -> crate::common::Reg<regs::UartMux, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0154usize) as _) }
    }
    ///UART signal multiplexer group 1 (signals 8..11).
    #[inline(always)]
    pub const fn uart_cfg2(
        self,
    ) -> crate::common::Reg<regs::UartMuxHi, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0158usize) as _) }
    }
    ///I2C clock divider, source, and gate configuration.
    #[inline(always)]
    pub const fn i2c_cfg0(self) -> crate::common::Reg<regs::I2cCfg0, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0180usize) as _) }
    }
    ///I2S reference clock divider, enable, and DI/DO clock mux.
    #[inline(always)]
    pub const fn i2s_cfg0(self) -> crate::common::Reg<regs::I2sCfg0, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0190usize) as _) }
    }
    ///SPI clock divider, source, and gate configuration.
    #[inline(always)]
    pub const fn spi_cfg0(self) -> crate::common::Reg<regs::SpiCfg0, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x01b0usize) as _) }
    }
    ///PWM I/O single-ended vs differential selection.
    #[inline(always)]
    pub const fn pwm_cfg0(self) -> crate::common::Reg<regs::PwmCfg0, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x01d0usize) as _) }
    }
    ///DBI clock divider, source, and gate configuration.
    #[inline(always)]
    pub const fn dbi_cfg0(self) -> crate::common::Reg<regs::DbiCfg0, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x01f0usize) as _) }
    }
    ///Digital 32 kHz and 512 kHz clock divider and source configuration.
    #[inline(always)]
    pub const fn dig_clk_cfg0(
        self,
    ) -> crate::common::Reg<regs::DigClkCfg0, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0250usize) as _) }
    }
    ///Audio subsystem ADC clock divider and auto-divider enable.
    #[inline(always)]
    pub const fn audio_cfg0(
        self,
    ) -> crate::common::Reg<regs::AudioCfg0, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0340usize) as _) }
    }
    ///Audio solo (AUDAC) clock divider and enable.
    #[inline(always)]
    pub const fn audio_cfg1(
        self,
    ) -> crate::common::Reg<regs::AudioCfg1, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0344usize) as _) }
    }
    ///SDH clock divider, source, and enable.
    #[inline(always)]
    pub const fn sdh_cfg0(self) -> crate::common::Reg<regs::SdhCfg0, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0430usize) as _) }
    }
    ///Peripheral parameter configuration (includes SPI0 master/slave select).
    #[inline(always)]
    pub const fn param_cfg0(
        self,
    ) -> crate::common::Reg<regs::ParamCfg0, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0510usize) as _) }
    }
    ///AHB MCU software reset configuration 0.
    #[inline(always)]
    pub const fn swrst_cfg0(
        self,
    ) -> crate::common::Reg<regs::SwrstCfg0, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0540usize) as _) }
    }
    ///Clock generation gate 0.
    #[inline(always)]
    pub const fn cgen_cfg0(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0580usize) as _) }
    }
    ///Clock generation gate 1.
    #[inline(always)]
    pub const fn cgen_cfg1(
        self,
    ) -> crate::common::Reg<regs::CgenCfg1, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0584usize) as _) }
    }
    ///Clock generation gate 2.
    #[inline(always)]
    pub const fn cgen_cfg2(
        self,
    ) -> crate::common::Reg<regs::CgenCfg2, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0588usize) as _) }
    }
    ///Clock generation gate 3.
    #[inline(always)]
    pub const fn cgen_cfg3(self) -> crate::common::Reg<u32, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x058cusize) as _) }
    }
    ///Wireless RAM and exchange memory partition.
    #[inline(always)]
    pub const fn sram_cfg3(
        self,
    ) -> crate::common::Reg<regs::SramCfg3, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x060cusize) as _) }
    }
    ///Wi-Fi PLL USB clock divider control.
    #[inline(always)]
    pub const fn wifi_pll_cfg10(
        self,
    ) -> crate::common::Reg<regs::WifiPllCfg10, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0838usize) as _) }
    }
    ///LDO18IO power regulator control (embedded SiP flash supply).
    #[inline(always)]
    pub const fn ldo18io(self) -> crate::common::Reg<regs::Ldo18io, crate::common::RW> {
        unsafe { crate::common::Reg::from_ptr(self.ptr.add(0x0884usize) as _) }
    }
    ///Per-pad GPIO configuration registers (GPIO0..34).
    #[inline(always)]
    pub const fn gpio_cfg(
        self,
        n: usize,
    ) -> crate::common::Reg<regs::GpioCfg, crate::common::RW> {
        assert!(n < 35usize);
        unsafe {
            crate::common::Reg::from_ptr(self.ptr.add(0x08c4usize + n * 4usize) as _)
        }
    }
    ///GPIO input value banks.
    #[inline(always)]
    pub const fn gpio_input(
        self,
        n: usize,
    ) -> crate::common::Reg<u32, crate::common::R> {
        assert!(n < 2usize);
        unsafe {
            crate::common::Reg::from_ptr(self.ptr.add(0x0ac4usize + n * 4usize) as _)
        }
    }
    ///GPIO output value banks.
    #[inline(always)]
    pub const fn gpio_output(
        self,
        n: usize,
    ) -> crate::common::Reg<u32, crate::common::RW> {
        assert!(n < 2usize);
        unsafe {
            crate::common::Reg::from_ptr(self.ptr.add(0x0ae4usize + n * 4usize) as _)
        }
    }
    ///GPIO atomic set banks.
    #[inline(always)]
    pub const fn gpio_set(self, n: usize) -> crate::common::Reg<u32, crate::common::W> {
        assert!(n < 2usize);
        unsafe {
            crate::common::Reg::from_ptr(self.ptr.add(0x0aecusize + n * 4usize) as _)
        }
    }
    ///GPIO atomic clear banks.
    #[inline(always)]
    pub const fn gpio_clear(
        self,
        n: usize,
    ) -> crate::common::Reg<u32, crate::common::W> {
        assert!(n < 2usize);
        unsafe {
            crate::common::Reg::from_ptr(self.ptr.add(0x0af4usize + n * 4usize) as _)
        }
    }
}
pub mod regs {
    ///GPADC clock divider, source, and enable.
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct AdcCfg0(pub u32);
    impl AdcCfg0 {
        #[inline(always)]
        pub const fn clk_div(&self) -> u8 {
            let val = (self.0 >> 0usize) & 0x3f;
            val as u8
        }
        #[inline(always)]
        pub fn set_clk_div(&mut self, val: u8) {
            self.0 = (self.0 & !(0x3f << 0usize)) | (((val as u32) & 0x3f) << 0usize);
        }
        ///0 = 32M/AUPLL, 1 = XCLK.
        #[inline(always)]
        pub const fn clk_sel(&self) -> bool {
            let val = (self.0 >> 7usize) & 0x01;
            val != 0
        }
        ///0 = 32M/AUPLL, 1 = XCLK.
        #[inline(always)]
        pub fn set_clk_sel(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 7usize)) | (((val as u32) & 0x01) << 7usize);
        }
        #[inline(always)]
        pub const fn div_en(&self) -> bool {
            let val = (self.0 >> 8usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_div_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 8usize)) | (((val as u32) & 0x01) << 8usize);
        }
    }
    impl Default for AdcCfg0 {
        #[inline(always)]
        fn default() -> AdcCfg0 {
            AdcCfg0(0)
        }
    }
    ///Audio clock configuration 0 (GLB 0x340).
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct AudioCfg0(pub u32);
    impl AudioCfg0 {
        #[inline(always)]
        pub const fn adc_clk_div(&self) -> u8 {
            let val = (self.0 >> 8usize) & 0x3f;
            val as u8
        }
        #[inline(always)]
        pub fn set_adc_clk_div(&mut self, val: u8) {
            self.0 = (self.0 & !(0x3f << 8usize)) | (((val as u32) & 0x3f) << 8usize);
        }
        #[inline(always)]
        pub const fn adc_clk_en(&self) -> bool {
            let val = (self.0 >> 15usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_adc_clk_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 15usize)) | (((val as u32) & 0x01) << 15usize);
        }
        #[inline(always)]
        pub const fn auto_div_en(&self) -> bool {
            let val = (self.0 >> 31usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_auto_div_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 31usize)) | (((val as u32) & 0x01) << 31usize);
        }
    }
    impl Default for AudioCfg0 {
        #[inline(always)]
        fn default() -> AudioCfg0 {
            AudioCfg0(0)
        }
    }
    ///Audio solo (AUDAC) clock configuration 1 (GLB 0x344).
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct AudioCfg1(pub u32);
    impl AudioCfg1 {
        #[inline(always)]
        pub const fn solo_clk_div(&self) -> u8 {
            let val = (self.0 >> 16usize) & 0xff;
            val as u8
        }
        #[inline(always)]
        pub fn set_solo_clk_div(&mut self, val: u8) {
            self.0 = (self.0 & !(0xff << 16usize)) | (((val as u32) & 0xff) << 16usize);
        }
        #[inline(always)]
        pub const fn solo_clk_en(&self) -> bool {
            let val = (self.0 >> 24usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_solo_clk_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 24usize)) | (((val as u32) & 0x01) << 24usize);
        }
    }
    impl Default for AudioCfg1 {
        #[inline(always)]
        fn default() -> AudioCfg1 {
            AudioCfg1(0)
        }
    }
    ///Clock generation gate 1.
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct CgenCfg1(pub u32);
    impl CgenCfg1 {
        #[inline(always)]
        pub const fn gpip(&self) -> bool {
            let val = (self.0 >> 2usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_gpip(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 2usize)) | (((val as u32) & 0x01) << 2usize);
        }
        ///Security engine (TRNG/AES/SHA) AHB clock gate.
        #[inline(always)]
        pub const fn sec_eng(&self) -> bool {
            let val = (self.0 >> 4usize) & 0x01;
            val != 0
        }
        ///Security engine (TRNG/AES/SHA) AHB clock gate.
        #[inline(always)]
        pub fn set_sec_eng(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 4usize)) | (((val as u32) & 0x01) << 4usize);
        }
        ///eFuse controller AHB clock gate (read-only shadow access).
        #[inline(always)]
        pub const fn ef_ctrl(&self) -> bool {
            let val = (self.0 >> 7usize) & 0x01;
            val != 0
        }
        ///eFuse controller AHB clock gate (read-only shadow access).
        #[inline(always)]
        pub fn set_ef_ctrl(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 7usize)) | (((val as u32) & 0x01) << 7usize);
        }
        ///Serial flash controller AHB clock gate.
        #[inline(always)]
        pub const fn sf_ctrl(&self) -> bool {
            let val = (self.0 >> 11usize) & 0x01;
            val != 0
        }
        ///Serial flash controller AHB clock gate.
        #[inline(always)]
        pub fn set_sf_ctrl(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 11usize)) | (((val as u32) & 0x01) << 11usize);
        }
        #[inline(always)]
        pub const fn dma(&self) -> bool {
            let val = (self.0 >> 12usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_dma(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 12usize)) | (((val as u32) & 0x01) << 12usize);
        }
        ///USB 2.0 / SDU AHB clock gate (GLB_AHB_CLOCK_IP_USB20_SDU in bl616_glb.c).
        #[inline(always)]
        pub const fn usb(&self) -> bool {
            let val = (self.0 >> 13usize) & 0x01;
            val != 0
        }
        ///USB 2.0 / SDU AHB clock gate (GLB_AHB_CLOCK_IP_USB20_SDU in bl616_glb.c).
        #[inline(always)]
        pub fn set_usb(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 13usize)) | (((val as u32) & 0x01) << 13usize);
        }
        #[inline(always)]
        pub const fn spi(&self) -> bool {
            let val = (self.0 >> 18usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_spi(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 18usize)) | (((val as u32) & 0x01) << 18usize);
        }
        #[inline(always)]
        pub const fn i2c0(&self) -> bool {
            let val = (self.0 >> 19usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_i2c0(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 19usize)) | (((val as u32) & 0x01) << 19usize);
        }
        #[inline(always)]
        pub const fn pwm(&self) -> bool {
            let val = (self.0 >> 20usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_pwm(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 20usize)) | (((val as u32) & 0x01) << 20usize);
        }
        ///Timer0 / Watchdog AHB clock gate.
        #[inline(always)]
        pub const fn timer(&self) -> bool {
            let val = (self.0 >> 21usize) & 0x01;
            val != 0
        }
        ///Timer0 / Watchdog AHB clock gate.
        #[inline(always)]
        pub fn set_timer(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 21usize)) | (((val as u32) & 0x01) << 21usize);
        }
        ///IR receiver (IRRX) AHB clock gate (GLB_CGEN_S1A_IR).
        #[inline(always)]
        pub const fn ir(&self) -> bool {
            let val = (self.0 >> 22usize) & 0x01;
            val != 0
        }
        ///IR receiver (IRRX) AHB clock gate (GLB_CGEN_S1A_IR).
        #[inline(always)]
        pub fn set_ir(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 22usize)) | (((val as u32) & 0x01) << 22usize);
        }
        ///Hardware checksum (CKS) AHB clock gate.
        #[inline(always)]
        pub const fn cks(&self) -> bool {
            let val = (self.0 >> 23usize) & 0x01;
            val != 0
        }
        ///Hardware checksum (CKS) AHB clock gate.
        #[inline(always)]
        pub fn set_cks(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 23usize)) | (((val as u32) & 0x01) << 23usize);
        }
        ///MIPI DBI AHB clock gate (GLB_CGEN_S1A_DBI).
        #[inline(always)]
        pub const fn dbi(&self) -> bool {
            let val = (self.0 >> 24usize) & 0x01;
            val != 0
        }
        ///MIPI DBI AHB clock gate (GLB_CGEN_S1A_DBI).
        #[inline(always)]
        pub fn set_dbi(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 24usize)) | (((val as u32) & 0x01) << 24usize);
        }
        #[inline(always)]
        pub const fn i2c1(&self) -> bool {
            let val = (self.0 >> 25usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_i2c1(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 25usize)) | (((val as u32) & 0x01) << 25usize);
        }
        ///I2S AHB clock gate (GLB_AHB_CLOCK_IP_I2S, bit 27 in bl616_glb.c).
        #[inline(always)]
        pub const fn i2s(&self) -> bool {
            let val = (self.0 >> 27usize) & 0x01;
            val != 0
        }
        ///I2S AHB clock gate (GLB_AHB_CLOCK_IP_I2S, bit 27 in bl616_glb.c).
        #[inline(always)]
        pub fn set_i2s(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 27usize)) | (((val as u32) & 0x01) << 27usize);
        }
        ///Audio solo (AUDAC) AHB clock gate (GLB_AHB_CLOCK_IP_AUSOLO_TOP, bit 28).
        #[inline(always)]
        pub const fn ausolo_top(&self) -> bool {
            let val = (self.0 >> 28usize) & 0x01;
            val != 0
        }
        ///Audio solo (AUDAC) AHB clock gate (GLB_AHB_CLOCK_IP_AUSOLO_TOP, bit 28).
        #[inline(always)]
        pub fn set_ausolo_top(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 28usize)) | (((val as u32) & 0x01) << 28usize);
        }
    }
    impl Default for CgenCfg1 {
        #[inline(always)]
        fn default() -> CgenCfg1 {
            CgenCfg1(0)
        }
    }
    ///Clock generation gate 2.
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct CgenCfg2(pub u32);
    impl CgenCfg2 {
        ///Bluetooth / BLE2 baseband AHB clock gate (GLB_CGEN_S3_BT_BLE2).
        #[inline(always)]
        pub const fn bt_ble2(&self) -> bool {
            let val = (self.0 >> 10usize) & 0x01;
            val != 0
        }
        ///Bluetooth / BLE2 baseband AHB clock gate (GLB_CGEN_S3_BT_BLE2).
        #[inline(always)]
        pub fn set_bt_ble2(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 10usize)) | (((val as u32) & 0x01) << 10usize);
        }
        ///External / MM subsystem clock gate (GLB_CGEN_S1_EXT_EMI_MISC).
        #[inline(always)]
        pub const fn emi_misc(&self) -> bool {
            let val = (self.0 >> 16usize) & 0x01;
            val != 0
        }
        ///External / MM subsystem clock gate (GLB_CGEN_S1_EXT_EMI_MISC).
        #[inline(always)]
        pub fn set_emi_misc(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 16usize)) | (((val as u32) & 0x01) << 16usize);
        }
        ///USB 2.0 controller AHB clock gate (GLB_CGEN_S1_EXT_USB).
        #[inline(always)]
        pub const fn usb(&self) -> bool {
            let val = (self.0 >> 19usize) & 0x01;
            val != 0
        }
        ///USB 2.0 controller AHB clock gate (GLB_CGEN_S1_EXT_USB).
        #[inline(always)]
        pub fn set_usb(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 19usize)) | (((val as u32) & 0x01) << 19usize);
        }
        ///Audio DAC/ADC AHB clock gate (GLB_CGEN_S1_EXT_AUDIO).
        #[inline(always)]
        pub const fn audio(&self) -> bool {
            let val = (self.0 >> 21usize) & 0x01;
            val != 0
        }
        ///Audio DAC/ADC AHB clock gate (GLB_CGEN_S1_EXT_AUDIO).
        #[inline(always)]
        pub fn set_audio(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 21usize)) | (((val as u32) & 0x01) << 21usize);
        }
        ///SD/MMC host controller AHB clock gate (GLB_CGEN_S1_EXT_SDH).
        #[inline(always)]
        pub const fn sdh(&self) -> bool {
            let val = (self.0 >> 22usize) & 0x01;
            val != 0
        }
        ///SD/MMC host controller AHB clock gate (GLB_CGEN_S1_EXT_SDH).
        #[inline(always)]
        pub fn set_sdh(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 22usize)) | (((val as u32) & 0x01) << 22usize);
        }
    }
    impl Default for CgenCfg2 {
        #[inline(always)]
        fn default() -> CgenCfg2 {
            CgenCfg2(0)
        }
    }
    ///GPDAC analog reset, reference, and test control (GLB 0x120).
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct DacCfg0(pub u32);
    impl DacCfg0 {
        #[inline(always)]
        pub const fn gpdaca_rstn_ana(&self) -> bool {
            let val = (self.0 >> 0usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_gpdaca_rstn_ana(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 0usize)) | (((val as u32) & 0x01) << 0usize);
        }
        #[inline(always)]
        pub const fn gpdacb_rstn_ana(&self) -> bool {
            let val = (self.0 >> 1usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_gpdacb_rstn_ana(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 1usize)) | (((val as u32) & 0x01) << 1usize);
        }
        #[inline(always)]
        pub const fn test_en(&self) -> bool {
            let val = (self.0 >> 7usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_test_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 7usize)) | (((val as u32) & 0x01) << 7usize);
        }
        ///0 = internal reference (0.2V..1.8V), 1 = external reference (GPIO28).
        #[inline(always)]
        pub const fn ref_sel(&self) -> bool {
            let val = (self.0 >> 8usize) & 0x01;
            val != 0
        }
        ///0 = internal reference (0.2V..1.8V), 1 = external reference (GPIO28).
        #[inline(always)]
        pub fn set_ref_sel(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 8usize)) | (((val as u32) & 0x01) << 8usize);
        }
        #[inline(always)]
        pub const fn test_sel(&self) -> u8 {
            let val = (self.0 >> 9usize) & 0x07;
            val as u8
        }
        #[inline(always)]
        pub fn set_test_sel(&mut self, val: u8) {
            self.0 = (self.0 & !(0x07 << 9usize)) | (((val as u32) & 0x07) << 9usize);
        }
        #[inline(always)]
        pub const fn ana_clk_sel(&self) -> bool {
            let val = (self.0 >> 12usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_ana_clk_sel(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 12usize)) | (((val as u32) & 0x01) << 12usize);
        }
        #[inline(always)]
        pub const fn dat_cha_sel(&self) -> bool {
            let val = (self.0 >> 13usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_dat_cha_sel(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 13usize)) | (((val as u32) & 0x01) << 13usize);
        }
        #[inline(always)]
        pub const fn dat_chb_sel(&self) -> bool {
            let val = (self.0 >> 14usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_dat_chb_sel(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 14usize)) | (((val as u32) & 0x01) << 14usize);
        }
    }
    impl Default for DacCfg0 {
        #[inline(always)]
        fn default() -> DacCfg0 {
            DacCfg0(0)
        }
    }
    ///GPDAC channel A enable and output control (GLB 0x124).
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct DacCfg1(pub u32);
    impl DacCfg1 {
        #[inline(always)]
        pub const fn a_en(&self) -> bool {
            let val = (self.0 >> 0usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_a_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 0usize)) | (((val as u32) & 0x01) << 0usize);
        }
        #[inline(always)]
        pub const fn ioa_en(&self) -> bool {
            let val = (self.0 >> 1usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_ioa_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 1usize)) | (((val as u32) & 0x01) << 1usize);
        }
        #[inline(always)]
        pub const fn a_rng(&self) -> u8 {
            let val = (self.0 >> 18usize) & 0x03;
            val as u8
        }
        #[inline(always)]
        pub fn set_a_rng(&mut self, val: u8) {
            self.0 = (self.0 & !(0x03 << 18usize)) | (((val as u32) & 0x03) << 18usize);
        }
        #[inline(always)]
        pub const fn a_outmux(&self) -> u8 {
            let val = (self.0 >> 20usize) & 0x07;
            val as u8
        }
        #[inline(always)]
        pub fn set_a_outmux(&mut self, val: u8) {
            self.0 = (self.0 & !(0x07 << 20usize)) | (((val as u32) & 0x07) << 20usize);
        }
    }
    impl Default for DacCfg1 {
        #[inline(always)]
        fn default() -> DacCfg1 {
            DacCfg1(0)
        }
    }
    ///GPDAC channel B enable and output control (GLB 0x128).
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct DacCfg2(pub u32);
    impl DacCfg2 {
        #[inline(always)]
        pub const fn b_en(&self) -> bool {
            let val = (self.0 >> 0usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_b_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 0usize)) | (((val as u32) & 0x01) << 0usize);
        }
        #[inline(always)]
        pub const fn iob_en(&self) -> bool {
            let val = (self.0 >> 1usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_iob_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 1usize)) | (((val as u32) & 0x01) << 1usize);
        }
        #[inline(always)]
        pub const fn b_rng(&self) -> u8 {
            let val = (self.0 >> 18usize) & 0x03;
            val as u8
        }
        #[inline(always)]
        pub fn set_b_rng(&mut self, val: u8) {
            self.0 = (self.0 & !(0x03 << 18usize)) | (((val as u32) & 0x03) << 18usize);
        }
        #[inline(always)]
        pub const fn b_outmux(&self) -> u8 {
            let val = (self.0 >> 20usize) & 0x07;
            val as u8
        }
        #[inline(always)]
        pub fn set_b_outmux(&mut self, val: u8) {
            self.0 = (self.0 & !(0x07 << 20usize)) | (((val as u32) & 0x07) << 20usize);
        }
    }
    impl Default for DacCfg2 {
        #[inline(always)]
        fn default() -> DacCfg2 {
            DacCfg2(0)
        }
    }
    ///GPDAC 12-bit register data for channels A and B (GLB 0x12C).
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct DacCfg3(pub u32);
    impl DacCfg3 {
        #[inline(always)]
        pub const fn b_data(&self) -> u16 {
            let val = (self.0 >> 0usize) & 0x0fff;
            val as u16
        }
        #[inline(always)]
        pub fn set_b_data(&mut self, val: u16) {
            self.0 = (self.0 & !(0x0fff << 0usize))
                | (((val as u32) & 0x0fff) << 0usize);
        }
        #[inline(always)]
        pub const fn a_data(&self) -> u16 {
            let val = (self.0 >> 16usize) & 0x0fff;
            val as u16
        }
        #[inline(always)]
        pub fn set_a_data(&mut self, val: u16) {
            self.0 = (self.0 & !(0x0fff << 16usize))
                | (((val as u32) & 0x0fff) << 16usize);
        }
    }
    impl Default for DacCfg3 {
        #[inline(always)]
        fn default() -> DacCfg3 {
            DacCfg3(0)
        }
    }
    ///DBI clock divider, source, and gate (GLB 0x1F0).
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct DbiCfg0(pub u32);
    impl DbiCfg0 {
        #[inline(always)]
        pub const fn clk_div(&self) -> u8 {
            let val = (self.0 >> 0usize) & 0x1f;
            val as u8
        }
        #[inline(always)]
        pub fn set_clk_div(&mut self, val: u8) {
            self.0 = (self.0 & !(0x1f << 0usize)) | (((val as u32) & 0x1f) << 0usize);
        }
        #[inline(always)]
        pub const fn clk_en(&self) -> bool {
            let val = (self.0 >> 8usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_clk_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 8usize)) | (((val as u32) & 0x01) << 8usize);
        }
        ///0 = MUX_PLL_160M, 1 = XCLK.
        #[inline(always)]
        pub const fn clk_sel(&self) -> bool {
            let val = (self.0 >> 9usize) & 0x01;
            val != 0
        }
        ///0 = MUX_PLL_160M, 1 = XCLK.
        #[inline(always)]
        pub fn set_clk_sel(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 9usize)) | (((val as u32) & 0x01) << 9usize);
        }
    }
    impl Default for DbiCfg0 {
        #[inline(always)]
        fn default() -> DbiCfg0 {
            DbiCfg0(0)
        }
    }
    ///Digital 32 kHz / 512 kHz clock configuration (GLB 0x250).
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct DigClkCfg0(pub u32);
    impl DigClkCfg0 {
        #[inline(always)]
        pub const fn dig_32k_div(&self) -> u16 {
            let val = (self.0 >> 0usize) & 0x07ff;
            val as u16
        }
        #[inline(always)]
        pub fn set_dig_32k_div(&mut self, val: u16) {
            self.0 = (self.0 & !(0x07ff << 0usize))
                | (((val as u32) & 0x07ff) << 0usize);
        }
        #[inline(always)]
        pub const fn dig_32k_en(&self) -> bool {
            let val = (self.0 >> 12usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_dig_32k_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 12usize)) | (((val as u32) & 0x01) << 12usize);
        }
        #[inline(always)]
        pub const fn dig_32k_comp(&self) -> bool {
            let val = (self.0 >> 13usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_dig_32k_comp(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 13usize)) | (((val as u32) & 0x01) << 13usize);
        }
        #[inline(always)]
        pub const fn dig_512k_div(&self) -> u8 {
            let val = (self.0 >> 16usize) & 0x7f;
            val as u8
        }
        #[inline(always)]
        pub fn set_dig_512k_div(&mut self, val: u8) {
            self.0 = (self.0 & !(0x7f << 16usize)) | (((val as u32) & 0x7f) << 16usize);
        }
        #[inline(always)]
        pub const fn dig_512k_en(&self) -> bool {
            let val = (self.0 >> 24usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_dig_512k_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 24usize)) | (((val as u32) & 0x01) << 24usize);
        }
        #[inline(always)]
        pub const fn dig_512k_comp(&self) -> bool {
            let val = (self.0 >> 25usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_dig_512k_comp(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 25usize)) | (((val as u32) & 0x01) << 25usize);
        }
        ///0 = WIFIPLL_32M, 1 = XCLK, 2 = AUPLL.
        #[inline(always)]
        pub const fn dig_clk_src_sel(&self) -> u8 {
            let val = (self.0 >> 28usize) & 0x03;
            val as u8
        }
        ///0 = WIFIPLL_32M, 1 = XCLK, 2 = AUPLL.
        #[inline(always)]
        pub fn set_dig_clk_src_sel(&mut self, val: u8) {
            self.0 = (self.0 & !(0x03 << 28usize)) | (((val as u32) & 0x03) << 28usize);
        }
    }
    impl Default for DigClkCfg0 {
        #[inline(always)]
        fn default() -> DigClkCfg0 {
            DigClkCfg0(0)
        }
    }
    ///Per-pad GPIO configuration.
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct GpioCfg(pub u32);
    impl GpioCfg {
        ///Input enable.
        #[inline(always)]
        pub const fn ie(&self) -> bool {
            let val = (self.0 >> 0usize) & 0x01;
            val != 0
        }
        ///Input enable.
        #[inline(always)]
        pub fn set_ie(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 0usize)) | (((val as u32) & 0x01) << 0usize);
        }
        ///Schmitt trigger enable.
        #[inline(always)]
        pub const fn smt(&self) -> bool {
            let val = (self.0 >> 1usize) & 0x01;
            val != 0
        }
        ///Schmitt trigger enable.
        #[inline(always)]
        pub fn set_smt(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 1usize)) | (((val as u32) & 0x01) << 1usize);
        }
        ///Drive strength (0..3).
        #[inline(always)]
        pub const fn drv(&self) -> u8 {
            let val = (self.0 >> 2usize) & 0x03;
            val as u8
        }
        ///Drive strength (0..3).
        #[inline(always)]
        pub fn set_drv(&mut self, val: u8) {
            self.0 = (self.0 & !(0x03 << 2usize)) | (((val as u32) & 0x03) << 2usize);
        }
        ///Pull-up enable.
        #[inline(always)]
        pub const fn pu(&self) -> bool {
            let val = (self.0 >> 4usize) & 0x01;
            val != 0
        }
        ///Pull-up enable.
        #[inline(always)]
        pub fn set_pu(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 4usize)) | (((val as u32) & 0x01) << 4usize);
        }
        ///Pull-down enable.
        #[inline(always)]
        pub const fn pd(&self) -> bool {
            let val = (self.0 >> 5usize) & 0x01;
            val != 0
        }
        ///Pull-down enable.
        #[inline(always)]
        pub fn set_pd(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 5usize)) | (((val as u32) & 0x01) << 5usize);
        }
        ///Output enable.
        #[inline(always)]
        pub const fn oe(&self) -> bool {
            let val = (self.0 >> 6usize) & 0x01;
            val != 0
        }
        ///Output enable.
        #[inline(always)]
        pub fn set_oe(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 6usize)) | (((val as u32) & 0x01) << 6usize);
        }
        ///Alternate function selector.
        #[inline(always)]
        pub const fn func_sel(&self) -> super::vals::GpioFunc {
            let val = (self.0 >> 8usize) & 0x1f;
            super::vals::GpioFunc::from_bits(val as u8)
        }
        ///Alternate function selector.
        #[inline(always)]
        pub fn set_func_sel(&mut self, val: super::vals::GpioFunc) {
            self.0 = (self.0 & !(0x1f << 8usize))
                | (((val.to_bits() as u32) & 0x1f) << 8usize);
        }
        #[inline(always)]
        pub const fn int_mode_set(&self) -> super::vals::GpioIntMode {
            let val = (self.0 >> 16usize) & 0x0f;
            super::vals::GpioIntMode::from_bits(val as u8)
        }
        #[inline(always)]
        pub fn set_int_mode_set(&mut self, val: super::vals::GpioIntMode) {
            self.0 = (self.0 & !(0x0f << 16usize))
                | (((val.to_bits() as u32) & 0x0f) << 16usize);
        }
        #[inline(always)]
        pub const fn int_clr(&self) -> bool {
            let val = (self.0 >> 20usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_int_clr(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 20usize)) | (((val as u32) & 0x01) << 20usize);
        }
        #[inline(always)]
        pub const fn int_stat(&self) -> bool {
            let val = (self.0 >> 21usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_int_stat(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 21usize)) | (((val as u32) & 0x01) << 21usize);
        }
        #[inline(always)]
        pub const fn int_mask(&self) -> bool {
            let val = (self.0 >> 22usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_int_mask(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 22usize)) | (((val as u32) & 0x01) << 22usize);
        }
        ///Direct output level.
        #[inline(always)]
        pub const fn o(&self) -> bool {
            let val = (self.0 >> 24usize) & 0x01;
            val != 0
        }
        ///Direct output level.
        #[inline(always)]
        pub fn set_o(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 24usize)) | (((val as u32) & 0x01) << 24usize);
        }
        ///Set output high.
        #[inline(always)]
        pub const fn set(&self) -> bool {
            let val = (self.0 >> 25usize) & 0x01;
            val != 0
        }
        ///Set output high.
        #[inline(always)]
        pub fn set_set(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 25usize)) | (((val as u32) & 0x01) << 25usize);
        }
        ///Clear output low.
        #[inline(always)]
        pub const fn clr(&self) -> bool {
            let val = (self.0 >> 26usize) & 0x01;
            val != 0
        }
        ///Clear output low.
        #[inline(always)]
        pub fn set_clr(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 26usize)) | (((val as u32) & 0x01) << 26usize);
        }
        ///Sampled input level.
        #[inline(always)]
        pub const fn i(&self) -> bool {
            let val = (self.0 >> 28usize) & 0x01;
            val != 0
        }
        ///Sampled input level.
        #[inline(always)]
        pub fn set_i(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 28usize)) | (((val as u32) & 0x01) << 28usize);
        }
        ///GPIO output control mode.
        #[inline(always)]
        pub const fn mode(&self) -> super::vals::GpioMode {
            let val = (self.0 >> 30usize) & 0x03;
            super::vals::GpioMode::from_bits(val as u8)
        }
        ///GPIO output control mode.
        #[inline(always)]
        pub fn set_mode(&mut self, val: super::vals::GpioMode) {
            self.0 = (self.0 & !(0x03 << 30usize))
                | (((val.to_bits() as u32) & 0x03) << 30usize);
        }
    }
    impl Default for GpioCfg {
        #[inline(always)]
        fn default() -> GpioCfg {
            GpioCfg(0)
        }
    }
    ///I2C clock divider, source, and gate.
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct I2cCfg0(pub u32);
    impl I2cCfg0 {
        #[inline(always)]
        pub const fn clk_div(&self) -> u8 {
            let val = (self.0 >> 16usize) & 0xff;
            val as u8
        }
        #[inline(always)]
        pub fn set_clk_div(&mut self, val: u8) {
            self.0 = (self.0 & !(0xff << 16usize)) | (((val as u32) & 0xff) << 16usize);
        }
        #[inline(always)]
        pub const fn clk_en(&self) -> bool {
            let val = (self.0 >> 24usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_clk_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 24usize)) | (((val as u32) & 0x01) << 24usize);
        }
        ///0 = BCLK, 1 = XCLK.
        #[inline(always)]
        pub const fn clk_sel(&self) -> bool {
            let val = (self.0 >> 25usize) & 0x01;
            val != 0
        }
        ///0 = BCLK, 1 = XCLK.
        #[inline(always)]
        pub fn set_clk_sel(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 25usize)) | (((val as u32) & 0x01) << 25usize);
        }
    }
    impl Default for I2cCfg0 {
        #[inline(always)]
        fn default() -> I2cCfg0 {
            I2cCfg0(0)
        }
    }
    ///I2S reference clock configuration (GLB 0x190).
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct I2sCfg0(pub u32);
    impl I2sCfg0 {
        #[inline(always)]
        pub const fn ref_clk_div(&self) -> u8 {
            let val = (self.0 >> 0usize) & 0x3f;
            val as u8
        }
        #[inline(always)]
        pub fn set_ref_clk_div(&mut self, val: u8) {
            self.0 = (self.0 & !(0x3f << 0usize)) | (((val as u32) & 0x3f) << 0usize);
        }
        ///0 = I2S DI input, 1 = I2S DO output.
        #[inline(always)]
        pub const fn di_ref_clk_sel(&self) -> bool {
            let val = (self.0 >> 6usize) & 0x01;
            val != 0
        }
        ///0 = I2S DI input, 1 = I2S DO output.
        #[inline(always)]
        pub fn set_di_ref_clk_sel(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 6usize)) | (((val as u32) & 0x01) << 6usize);
        }
        #[inline(always)]
        pub const fn ref_clk_en(&self) -> bool {
            let val = (self.0 >> 7usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_ref_clk_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 7usize)) | (((val as u32) & 0x01) << 7usize);
        }
        ///0 = I2S DO output, 1 = I2S DI input.
        #[inline(always)]
        pub const fn do_ref_clk_sel(&self) -> bool {
            let val = (self.0 >> 8usize) & 0x01;
            val != 0
        }
        ///0 = I2S DO output, 1 = I2S DI input.
        #[inline(always)]
        pub fn set_do_ref_clk_sel(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 8usize)) | (((val as u32) & 0x01) << 8usize);
        }
    }
    impl Default for I2sCfg0 {
        #[inline(always)]
        fn default() -> I2sCfg0 {
            I2sCfg0(0)
        }
    }
    ///IR clock divider and enable (GLB 0x140).
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct IrCfg0(pub u32);
    impl IrCfg0 {
        #[inline(always)]
        pub const fn ir_clk_div(&self) -> u8 {
            let val = (self.0 >> 16usize) & 0x3f;
            val as u8
        }
        #[inline(always)]
        pub fn set_ir_clk_div(&mut self, val: u8) {
            self.0 = (self.0 & !(0x3f << 16usize)) | (((val as u32) & 0x3f) << 16usize);
        }
        #[inline(always)]
        pub const fn ir_clk_en(&self) -> bool {
            let val = (self.0 >> 23usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_ir_clk_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 23usize)) | (((val as u32) & 0x01) << 23usize);
        }
    }
    impl Default for IrCfg0 {
        #[inline(always)]
        fn default() -> IrCfg0 {
            IrCfg0(0)
        }
    }
    ///IRRX GPIO selection (GLB 0x144; 0=disabled, 1..15 = GPIO9..GPIO23).
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct IrCfg1(pub u32);
    impl IrCfg1 {
        #[inline(always)]
        pub const fn ir_rx_gpio_sel(&self) -> u8 {
            let val = (self.0 >> 8usize) & 0x0f;
            val as u8
        }
        #[inline(always)]
        pub fn set_ir_rx_gpio_sel(&mut self, val: u8) {
            self.0 = (self.0 & !(0x0f << 8usize)) | (((val as u32) & 0x0f) << 8usize);
        }
    }
    impl Default for IrCfg1 {
        #[inline(always)]
        fn default() -> IrCfg1 {
            IrCfg1(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct Ldo18io(pub u32);
    impl Ldo18io {
        ///Power up LDO18IO regulator.
        #[inline(always)]
        pub const fn pu(&self) -> bool {
            let val = (self.0 >> 0usize) & 0x01;
            val != 0
        }
        ///Power up LDO18IO regulator.
        #[inline(always)]
        pub fn set_pu(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 0usize)) | (((val as u32) & 0x01) << 0usize);
        }
    }
    impl Default for Ldo18io {
        #[inline(always)]
        fn default() -> Ldo18io {
            Ldo18io(0)
        }
    }
    ///Peripheral parameter configuration.
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct ParamCfg0(pub u32);
    impl ParamCfg0 {
        ///0 = Slave, 1 = Master.
        #[inline(always)]
        pub const fn spi_0_master_mode(&self) -> bool {
            let val = (self.0 >> 12usize) & 0x01;
            val != 0
        }
        ///0 = Slave, 1 = Master.
        #[inline(always)]
        pub fn set_spi_0_master_mode(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 12usize)) | (((val as u32) & 0x01) << 12usize);
        }
    }
    impl Default for ParamCfg0 {
        #[inline(always)]
        fn default() -> ParamCfg0 {
            ParamCfg0(0)
        }
    }
    ///PWM I/O mode selection.
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct PwmCfg0(pub u32);
    impl PwmCfg0 {
        ///0 = single-ended positive outputs (CH0P..CH3P), 1 = differential.
        #[inline(always)]
        pub const fn pwm1_io_sel(&self) -> bool {
            let val = (self.0 >> 0usize) & 0x01;
            val != 0
        }
        ///0 = single-ended positive outputs (CH0P..CH3P), 1 = differential.
        #[inline(always)]
        pub fn set_pwm1_io_sel(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 0usize)) | (((val as u32) & 0x01) << 0usize);
        }
    }
    impl Default for PwmCfg0 {
        #[inline(always)]
        fn default() -> PwmCfg0 {
            PwmCfg0(0)
        }
    }
    ///SDH clock configuration 0 (GLB 0x430).
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct SdhCfg0(pub u32);
    impl SdhCfg0 {
        #[inline(always)]
        pub const fn clk_div(&self) -> u8 {
            let val = (self.0 >> 9usize) & 0x07;
            val as u8
        }
        #[inline(always)]
        pub fn set_clk_div(&mut self, val: u8) {
            self.0 = (self.0 & !(0x07 << 9usize)) | (((val as u32) & 0x07) << 9usize);
        }
        ///0 = WIFIPLL_96M, 1 = TOP_AUPLL_DIV5.
        #[inline(always)]
        pub const fn clk_sel(&self) -> bool {
            let val = (self.0 >> 12usize) & 0x01;
            val != 0
        }
        ///0 = WIFIPLL_96M, 1 = TOP_AUPLL_DIV5.
        #[inline(always)]
        pub fn set_clk_sel(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 12usize)) | (((val as u32) & 0x01) << 12usize);
        }
        #[inline(always)]
        pub const fn clk_en(&self) -> bool {
            let val = (self.0 >> 13usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_clk_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 13usize)) | (((val as u32) & 0x01) << 13usize);
        }
    }
    impl Default for SdhCfg0 {
        #[inline(always)]
        fn default() -> SdhCfg0 {
            SdhCfg0(0)
        }
    }
    ///SPI clock divider, source, and gate.
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct SpiCfg0(pub u32);
    impl SpiCfg0 {
        #[inline(always)]
        pub const fn clk_div(&self) -> u8 {
            let val = (self.0 >> 0usize) & 0x1f;
            val as u8
        }
        #[inline(always)]
        pub fn set_clk_div(&mut self, val: u8) {
            self.0 = (self.0 & !(0x1f << 0usize)) | (((val as u32) & 0x1f) << 0usize);
        }
        #[inline(always)]
        pub const fn clk_en(&self) -> bool {
            let val = (self.0 >> 8usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_clk_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 8usize)) | (((val as u32) & 0x01) << 8usize);
        }
        ///0 = MUX_PLL_160M, 1 = XCLK.
        #[inline(always)]
        pub const fn clk_sel(&self) -> bool {
            let val = (self.0 >> 9usize) & 0x01;
            val != 0
        }
        ///0 = MUX_PLL_160M, 1 = XCLK.
        #[inline(always)]
        pub fn set_clk_sel(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 9usize)) | (((val as u32) & 0x01) << 9usize);
        }
    }
    impl Default for SpiCfg0 {
        #[inline(always)]
        fn default() -> SpiCfg0 {
            SpiCfg0(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct SramCfg3(pub u32);
    impl SramCfg3 {
        ///Exchange memory reserved at the top of WRAM.
        #[inline(always)]
        pub const fn em_sel(&self) -> super::vals::ExchangeMemory {
            let val = (self.0 >> 0usize) & 0x0f;
            super::vals::ExchangeMemory::from_bits(val as u8)
        }
        ///Exchange memory reserved at the top of WRAM.
        #[inline(always)]
        pub fn set_em_sel(&mut self, val: super::vals::ExchangeMemory) {
            self.0 = (self.0 & !(0x0f << 0usize))
                | (((val.to_bits() as u32) & 0x0f) << 0usize);
        }
    }
    impl Default for SramCfg3 {
        #[inline(always)]
        fn default() -> SramCfg3 {
            SramCfg3(0)
        }
    }
    ///AHB MCU software reset configuration 0.
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct SwrstCfg0(pub u32);
    impl SwrstCfg0 {
        ///Bluetooth / BLE dual-mode (BTDM) software reset (GLB_AHB_MCU_SW_BTDM = 8).
        #[inline(always)]
        pub const fn btdm(&self) -> bool {
            let val = (self.0 >> 8usize) & 0x01;
            val != 0
        }
        ///Bluetooth / BLE dual-mode (BTDM) software reset (GLB_AHB_MCU_SW_BTDM = 8).
        #[inline(always)]
        pub fn set_btdm(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 8usize)) | (((val as u32) & 0x01) << 8usize);
        }
        ///IEEE 802.15.4 MAC (M154) software reset (GLB_AHB_MCU_SW_M154 = 9).
        #[inline(always)]
        pub const fn m154(&self) -> bool {
            let val = (self.0 >> 9usize) & 0x01;
            val != 0
        }
        ///IEEE 802.15.4 MAC (M154) software reset (GLB_AHB_MCU_SW_M154 = 9).
        #[inline(always)]
        pub fn set_m154(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 9usize)) | (((val as u32) & 0x01) << 9usize);
        }
        ///BLE2 baseband software reset (GLB_AHB_MCU_SW_BLE2 = 10).
        #[inline(always)]
        pub const fn ble2(&self) -> bool {
            let val = (self.0 >> 10usize) & 0x01;
            val != 0
        }
        ///BLE2 baseband software reset (GLB_AHB_MCU_SW_BLE2 = 10).
        #[inline(always)]
        pub fn set_ble2(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 10usize)) | (((val as u32) & 0x01) << 10usize);
        }
    }
    impl Default for SwrstCfg0 {
        #[inline(always)]
        fn default() -> SwrstCfg0 {
            SwrstCfg0(0)
        }
    }
    ///System clock configuration 0.
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct SysCfg0(pub u32);
    impl SysCfg0 {
        #[inline(always)]
        pub const fn pll_en(&self) -> bool {
            let val = (self.0 >> 0usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_pll_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 0usize)) | (((val as u32) & 0x01) << 0usize);
        }
        #[inline(always)]
        pub const fn fclk_en(&self) -> bool {
            let val = (self.0 >> 1usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_fclk_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 1usize)) | (((val as u32) & 0x01) << 1usize);
        }
        #[inline(always)]
        pub const fn hclk_en(&self) -> bool {
            let val = (self.0 >> 2usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_hclk_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 2usize)) | (((val as u32) & 0x01) << 2usize);
        }
        #[inline(always)]
        pub const fn bclk_en(&self) -> bool {
            let val = (self.0 >> 3usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_bclk_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 3usize)) | (((val as u32) & 0x01) << 3usize);
        }
        #[inline(always)]
        pub const fn hbn_root_clk_sel(&self) -> u8 {
            let val = (self.0 >> 6usize) & 0x03;
            val as u8
        }
        #[inline(always)]
        pub fn set_hbn_root_clk_sel(&mut self, val: u8) {
            self.0 = (self.0 & !(0x03 << 6usize)) | (((val as u32) & 0x03) << 6usize);
        }
        #[inline(always)]
        pub const fn hclk_div(&self) -> u8 {
            let val = (self.0 >> 8usize) & 0xff;
            val as u8
        }
        #[inline(always)]
        pub fn set_hclk_div(&mut self, val: u8) {
            self.0 = (self.0 & !(0xff << 8usize)) | (((val as u32) & 0xff) << 8usize);
        }
        #[inline(always)]
        pub const fn bclk_div(&self) -> u8 {
            let val = (self.0 >> 16usize) & 0xff;
            val as u8
        }
        #[inline(always)]
        pub fn set_bclk_div(&mut self, val: u8) {
            self.0 = (self.0 & !(0xff << 16usize)) | (((val as u32) & 0xff) << 16usize);
        }
    }
    impl Default for SysCfg0 {
        #[inline(always)]
        fn default() -> SysCfg0 {
            SysCfg0(0)
        }
    }
    ///UART clock divider and gate.
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct UartCfg0(pub u32);
    impl UartCfg0 {
        #[inline(always)]
        pub const fn clk_div(&self) -> u8 {
            let val = (self.0 >> 0usize) & 0x07;
            val as u8
        }
        #[inline(always)]
        pub fn set_clk_div(&mut self, val: u8) {
            self.0 = (self.0 & !(0x07 << 0usize)) | (((val as u32) & 0x07) << 0usize);
        }
        #[inline(always)]
        pub const fn clk_en(&self) -> bool {
            let val = (self.0 >> 4usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_clk_en(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 4usize)) | (((val as u32) & 0x01) << 4usize);
        }
    }
    impl Default for UartCfg0 {
        #[inline(always)]
        fn default() -> UartCfg0 {
            UartCfg0(0)
        }
    }
    ///UART signal multiplexer group 0 (8 x 4-bit signal slots).
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct UartMux(pub u32);
    impl UartMux {
        #[inline(always)]
        pub const fn sig(&self, n: usize) -> super::vals::UartSignal {
            assert!(n < 8usize);
            let offs = 0usize + n * 4usize;
            let val = (self.0 >> offs) & 0x0f;
            super::vals::UartSignal::from_bits(val as u8)
        }
        #[inline(always)]
        pub fn set_sig(&mut self, n: usize, val: super::vals::UartSignal) {
            assert!(n < 8usize);
            let offs = 0usize + n * 4usize;
            self.0 = (self.0 & !(0x0f << offs))
                | (((val.to_bits() as u32) & 0x0f) << offs);
        }
    }
    impl Default for UartMux {
        #[inline(always)]
        fn default() -> UartMux {
            UartMux(0)
        }
    }
    ///UART signal multiplexer group 1 (4 x 4-bit signal slots, 8..11).
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct UartMuxHi(pub u32);
    impl UartMuxHi {
        #[inline(always)]
        pub const fn sig(&self, n: usize) -> super::vals::UartSignal {
            assert!(n < 4usize);
            let offs = 0usize + n * 4usize;
            let val = (self.0 >> offs) & 0x0f;
            super::vals::UartSignal::from_bits(val as u8)
        }
        #[inline(always)]
        pub fn set_sig(&mut self, n: usize, val: super::vals::UartSignal) {
            assert!(n < 4usize);
            let offs = 0usize + n * 4usize;
            self.0 = (self.0 & !(0x0f << offs))
                | (((val.to_bits() as u32) & 0x0f) << offs);
        }
    }
    impl Default for UartMuxHi {
        #[inline(always)]
        fn default() -> UartMuxHi {
            UartMuxHi(0)
        }
    }
    #[repr(transparent)]
    #[derive(Copy, Clone, Eq, PartialEq)]
    pub struct WifiPllCfg10(pub u32);
    impl WifiPllCfg10 {
        #[inline(always)]
        pub const fn usbpll_rstb(&self) -> bool {
            let val = (self.0 >> 28usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_usbpll_rstb(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 28usize)) | (((val as u32) & 0x01) << 28usize);
        }
        #[inline(always)]
        pub const fn pu_usbpll_mmdiv(&self) -> bool {
            let val = (self.0 >> 29usize) & 0x01;
            val != 0
        }
        #[inline(always)]
        pub fn set_pu_usbpll_mmdiv(&mut self, val: bool) {
            self.0 = (self.0 & !(0x01 << 29usize)) | (((val as u32) & 0x01) << 29usize);
        }
    }
    impl Default for WifiPllCfg10 {
        #[inline(always)]
        fn default() -> WifiPllCfg10 {
            WifiPllCfg10(0)
        }
    }
}
pub mod vals {
    #[repr(u8)]
    #[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
    pub enum ExchangeMemory {
        EM_0K = 0x0,
        _RESERVED_1 = 0x01,
        _RESERVED_2 = 0x02,
        EM_32K = 0x03,
        _RESERVED_4 = 0x04,
        _RESERVED_5 = 0x05,
        _RESERVED_6 = 0x06,
        _RESERVED_7 = 0x07,
        _RESERVED_8 = 0x08,
        _RESERVED_9 = 0x09,
        _RESERVED_a = 0x0a,
        _RESERVED_b = 0x0b,
        _RESERVED_c = 0x0c,
        _RESERVED_d = 0x0d,
        _RESERVED_e = 0x0e,
        EM_64K = 0x0f,
    }
    impl ExchangeMemory {
        #[inline(always)]
        pub const fn from_bits(val: u8) -> ExchangeMemory {
            unsafe { core::mem::transmute(val & 0x0f) }
        }
        #[inline(always)]
        pub const fn to_bits(self) -> u8 {
            unsafe { core::mem::transmute(self) }
        }
    }
    impl From<u8> for ExchangeMemory {
        #[inline(always)]
        fn from(val: u8) -> ExchangeMemory {
            ExchangeMemory::from_bits(val)
        }
    }
    impl From<ExchangeMemory> for u8 {
        #[inline(always)]
        fn from(val: ExchangeMemory) -> u8 {
            ExchangeMemory::to_bits(val)
        }
    }
    #[repr(u8)]
    #[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
    pub enum GpioFunc {
        SDH = 0x0,
        SPI0 = 0x01,
        FLASH = 0x02,
        I2S = 0x03,
        PDM = 0x04,
        I2C0 = 0x05,
        I2C1 = 0x06,
        UART = 0x07,
        EMAC = 0x08,
        CAM = 0x09,
        ANALOG = 0x0a,
        GPIO = 0x0b,
        _RESERVED_c = 0x0c,
        _RESERVED_d = 0x0d,
        _RESERVED_e = 0x0e,
        _RESERVED_f = 0x0f,
        PWM0 = 0x10,
        PWM1 = 0x11,
        SPI1 = 0x12,
        _RESERVED_13 = 0x13,
        _RESERVED_14 = 0x14,
        _RESERVED_15 = 0x15,
        DBI_B = 0x16,
        DBI_C = 0x17,
        DISP_QSPI = 0x18,
        AUDAC_PWM = 0x19,
        _RESERVED_1a = 0x1a,
        _RESERVED_1b = 0x1b,
        _RESERVED_1c = 0x1c,
        _RESERVED_1d = 0x1d,
        _RESERVED_1e = 0x1e,
        CLOCK_OUT = 0x1f,
    }
    impl GpioFunc {
        #[inline(always)]
        pub const fn from_bits(val: u8) -> GpioFunc {
            unsafe { core::mem::transmute(val & 0x1f) }
        }
        #[inline(always)]
        pub const fn to_bits(self) -> u8 {
            unsafe { core::mem::transmute(self) }
        }
    }
    impl From<u8> for GpioFunc {
        #[inline(always)]
        fn from(val: u8) -> GpioFunc {
            GpioFunc::from_bits(val)
        }
    }
    impl From<GpioFunc> for u8 {
        #[inline(always)]
        fn from(val: GpioFunc) -> u8 {
            GpioFunc::to_bits(val)
        }
    }
    #[repr(u8)]
    #[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
    pub enum GpioIntMode {
        SYNC_FALLING_EDGE = 0x0,
        SYNC_RISING_EDGE = 0x01,
        SYNC_LOW_LEVEL = 0x02,
        SYNC_HIGH_LEVEL = 0x03,
        SYNC_BOTH_EDGES = 0x04,
        _RESERVED_5 = 0x05,
        _RESERVED_6 = 0x06,
        _RESERVED_7 = 0x07,
        ASYNC_FALLING_EDGE = 0x08,
        ASYNC_RISING_EDGE = 0x09,
        ASYNC_LOW_LEVEL = 0x0a,
        ASYNC_HIGH_LEVEL = 0x0b,
        _RESERVED_c = 0x0c,
        _RESERVED_d = 0x0d,
        _RESERVED_e = 0x0e,
        _RESERVED_f = 0x0f,
    }
    impl GpioIntMode {
        #[inline(always)]
        pub const fn from_bits(val: u8) -> GpioIntMode {
            unsafe { core::mem::transmute(val & 0x0f) }
        }
        #[inline(always)]
        pub const fn to_bits(self) -> u8 {
            unsafe { core::mem::transmute(self) }
        }
    }
    impl From<u8> for GpioIntMode {
        #[inline(always)]
        fn from(val: u8) -> GpioIntMode {
            GpioIntMode::from_bits(val)
        }
    }
    impl From<GpioIntMode> for u8 {
        #[inline(always)]
        fn from(val: GpioIntMode) -> u8 {
            GpioIntMode::to_bits(val)
        }
    }
    #[repr(u8)]
    #[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
    pub enum GpioMode {
        NORMAL = 0x0,
        SET_CLEAR = 0x01,
        PROGRAMMABLE = 0x02,
        BUFFERED_SET_CLEAR = 0x03,
    }
    impl GpioMode {
        #[inline(always)]
        pub const fn from_bits(val: u8) -> GpioMode {
            unsafe { core::mem::transmute(val & 0x03) }
        }
        #[inline(always)]
        pub const fn to_bits(self) -> u8 {
            unsafe { core::mem::transmute(self) }
        }
    }
    impl From<u8> for GpioMode {
        #[inline(always)]
        fn from(val: u8) -> GpioMode {
            GpioMode::from_bits(val)
        }
    }
    impl From<GpioMode> for u8 {
        #[inline(always)]
        fn from(val: GpioMode) -> u8 {
            GpioMode::to_bits(val)
        }
    }
    #[repr(u8)]
    #[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
    pub enum UartSignal {
        RTS0 = 0x0,
        CTS0 = 0x01,
        TXD0 = 0x02,
        RXD0 = 0x03,
        RTS1 = 0x04,
        CTS1 = 0x05,
        TXD1 = 0x06,
        RXD1 = 0x07,
        _RESERVED_8 = 0x08,
        _RESERVED_9 = 0x09,
        _RESERVED_a = 0x0a,
        _RESERVED_b = 0x0b,
        _RESERVED_c = 0x0c,
        _RESERVED_d = 0x0d,
        _RESERVED_e = 0x0e,
        NONE = 0x0f,
    }
    impl UartSignal {
        #[inline(always)]
        pub const fn from_bits(val: u8) -> UartSignal {
            unsafe { core::mem::transmute(val & 0x0f) }
        }
        #[inline(always)]
        pub const fn to_bits(self) -> u8 {
            unsafe { core::mem::transmute(self) }
        }
    }
    impl From<u8> for UartSignal {
        #[inline(always)]
        fn from(val: u8) -> UartSignal {
            UartSignal::from_bits(val)
        }
    }
    impl From<UartSignal> for u8 {
        #[inline(always)]
        fn from(val: UartSignal) -> u8 {
            UartSignal::to_bits(val)
        }
    }
}
