#![allow(non_camel_case_types)]
#![allow(unused)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum Interrupt {
    MSOFT = 3,
    MTIME = 7,
    MEXT = 11,
    CLIC_SOFT_PEND = 12,
    BMX_MCU_BUS_ERR = 16,
    BMX_MCU_TO = 17,
    DBI = 18,
    SDU_SOFT_RST = 19,
    AUDIO = 20,
    RF_TOP_INT0 = 21,
    RF_TOP_INT1 = 22,
    SDIO = 23,
    WIFI_TBTT_SLEEP = 24,
    SEC_ENG_ID1 = 25,
    SEC_ENG_ID0 = 26,
    SEC_ENG_ID1_CDET = 27,
    SEC_ENG_ID0_CDET = 28,
    SF_CTRL_ID1 = 29,
    SF_CTRL_ID0 = 30,
    DMA0_ALL = 31,
    DVP2BUS_INT0 = 32,
    SDH = 33,
    DVP2BUS_INT1 = 34,
    WIFI_TBTT_WAKEUP = 35,
    IRRX = 36,
    USB = 37,
    AUPDM = 38,
    MJPEG = 39,
    EMAC = 40,
    GPADC_DMA = 41,
    EFUSE = 42,
    SPI0 = 43,
    UART0 = 44,
    UART1 = 45,
    GPIO_DMA = 47,
    I2C0 = 48,
    PWM = 49,
    TIMER0_CH0 = 52,
    TIMER0_CH1 = 53,
    TIMER0_WDT = 54,
    I2C1 = 55,
    I2S = 56,
    GPIO_INT0 = 60,
    DM = 61,
    BT = 62,
    M154_REQ_ACK = 63,
    M154_INT = 64,
    M154_AES = 65,
    PDS_WAKEUP = 66,
    HBN_OUT0 = 67,
    HBN_OUT1 = 68,
    BOD = 69,
    WIFI = 70,
    BZ_PHY_INT = 71,
    BLE = 72,
    MAC_INT_TIMER = 73,
    MAC_INT_MISC = 74,
    MAC_INT_RX_TRIGGER = 75,
    MAC_INT_TX_TRIGGER = 76,
    MAC_INT_GEN = 77,
    MAC_INT_PROT_TRIGGER = 78,
    WIFI_IPC = 79,
}
pub use crate::registers::glb_v2 as glb;
pub use crate::registers::hbn_v2 as hbn;
pub use crate::registers::mcu_misc_v2 as mcu_misc;
pub use crate::registers::cci_v2 as cci;
pub use crate::registers::uart_v2 as uart;
pub use crate::registers::spi_v2 as spi;
pub use crate::registers::i2c_v2 as i2c;
pub use crate::registers::dma_v2 as dma;
pub use crate::registers::pwm_v2 as pwm;
pub use crate::registers::gpadc_v2 as gpadc;
pub use crate::registers::gpip_v2 as gpip;
pub use crate::registers::pds_v2 as pds;
pub use crate::registers::usb_v2 as usb;
pub use crate::registers::sec_eng_v2 as sec_eng;
pub use crate::registers::timer_v2 as timer;
pub use crate::registers::ef_data_v2 as ef_data;
pub use crate::registers::cks_v2 as cks;
pub use crate::registers::ir_v2 as ir;
pub use crate::registers::i2s_v2 as i2s;
pub use crate::registers::audac_v2 as audac;
pub use crate::registers::auadc_v2 as auadc;
pub use crate::registers::dbi_v2 as dbi;
pub use crate::registers::mjpeg_v2 as mjpeg;
pub use crate::registers::sdh_v2 as sdh;
pub use crate::registers::m154_v2 as m154;
pub use crate::registers::wifi_v2 as wifi;
pub use crate::registers::ble_v2 as ble;
pub const GLB: glb::Glb = unsafe { glb::Glb::from_ptr(0x20000000 as *mut ()) };
pub const HBN: hbn::Hbn = unsafe { hbn::Hbn::from_ptr(0x2000f000 as *mut ()) };
pub const MCU_MISC: mcu_misc::McuMisc = unsafe {
    mcu_misc::McuMisc::from_ptr(0x20009000 as *mut ())
};
pub const CCI: cci::Cci = unsafe { cci::Cci::from_ptr(0x20008000 as *mut ()) };
pub const UART0: uart::Uart = unsafe { uart::Uart::from_ptr(0x2000a000 as *mut ()) };
pub const UART1: uart::Uart = unsafe { uart::Uart::from_ptr(0x2000a100 as *mut ()) };
pub const SPI0: spi::Spi = unsafe { spi::Spi::from_ptr(0x2000a200 as *mut ()) };
pub const I2C0: i2c::I2c = unsafe { i2c::I2c::from_ptr(0x2000a300 as *mut ()) };
pub const I2C1: i2c::I2c = unsafe { i2c::I2c::from_ptr(0x2000a900 as *mut ()) };
pub const DMA0: dma::Dma = unsafe { dma::Dma::from_ptr(0x2000c000 as *mut ()) };
pub const PWM0: pwm::Pwm = unsafe { pwm::Pwm::from_ptr(0x2000a400 as *mut ()) };
pub const GPADC: gpadc::Gpadc = unsafe { gpadc::Gpadc::from_ptr(0x2000f90c as *mut ()) };
pub const GPIP: gpip::Gpip = unsafe { gpip::Gpip::from_ptr(0x20002000 as *mut ()) };
pub const PDS: pds::Pds = unsafe { pds::Pds::from_ptr(0x2000e000 as *mut ()) };
pub const USB: usb::Usb = unsafe { usb::Usb::from_ptr(0x20072000 as *mut ()) };
pub const SEC_ENG: sec_eng::SecEng = unsafe {
    sec_eng::SecEng::from_ptr(0x20004000 as *mut ())
};
pub const TIMER0: timer::Timer = unsafe {
    timer::Timer::from_ptr(0x2000a500 as *mut ())
};
pub const EFUSE: ef_data::EfData = unsafe {
    ef_data::EfData::from_ptr(0x20056000 as *mut ())
};
pub const CKS: cks::Cks = unsafe { cks::Cks::from_ptr(0x2000a700 as *mut ()) };
pub const IR: ir::Ir = unsafe { ir::Ir::from_ptr(0x2000a600 as *mut ()) };
pub const I2S: i2s::I2s = unsafe { i2s::I2s::from_ptr(0x2000ab00 as *mut ()) };
pub const AUDAC: audac::Audac = unsafe { audac::Audac::from_ptr(0x20055000 as *mut ()) };
pub const AUADC: auadc::Auadc = unsafe { auadc::Auadc::from_ptr(0x2000ac00 as *mut ()) };
pub const DBI: dbi::Dbi = unsafe { dbi::Dbi::from_ptr(0x2000a800 as *mut ()) };
pub const MJPEG: mjpeg::Mjpeg = unsafe { mjpeg::Mjpeg::from_ptr(0x20059000 as *mut ()) };
pub const SDH: sdh::Sdh = unsafe { sdh::Sdh::from_ptr(0x20060000 as *mut ()) };
pub const M154: m154::M154 = unsafe { m154::M154::from_ptr(0x2c000000 as *mut ()) };
pub const WIFI: wifi::Wifi = unsafe { wifi::Wifi::from_ptr(0x24b00000 as *mut ()) };
pub const BLE: ble::Ble = unsafe { ble::Ble::from_ptr(0x28000000 as *mut ()) };
