#![no_std]
#![allow(non_camel_case_types)]
#![allow(unused)]
pub mod common;
pub mod registers {
    pub mod auadc_v2;
    pub mod audac_v2;
    pub mod ble_v2;
    pub mod cci_v2;
    pub mod cks_v2;
    pub mod dbi_v2;
    pub mod dma_v2;
    pub mod ef_data_v2;
    pub mod glb_v2;
    pub mod gpadc_v2;
    pub mod gpip_v2;
    pub mod hbn_v2;
    pub mod i2c_v2;
    pub mod i2s_v2;
    pub mod ir_v2;
    pub mod m154_v2;
    pub mod mcu_misc_v2;
    pub mod mjpeg_v2;
    pub mod pds_v2;
    pub mod pwm_v2;
    pub mod sdh_v2;
    pub mod sec_eng_v2;
    pub mod spi_v2;
    pub mod timer_v2;
    pub mod uart_v2;
    pub mod usb_v2;
    pub mod wifi_v2;
}
pub mod chips {
    #[cfg(feature = "bl616")]
    pub mod bl616;
    #[cfg(feature = "bl618")]
    pub mod bl618;
}
#[cfg(feature = "bl616")]
pub use chips::bl616::*;
#[cfg(feature = "bl618")]
pub use chips::bl618::*;
