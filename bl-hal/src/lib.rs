//! Embassy-native HAL for Bouffalo Lab BL616/BL618 microcontrollers.
#![no_std]

pub use bl_metapac as pac;
pub use embassy_hal_internal::{Peri, PeripheralType};
pub(crate) use embassy_hal_internal::{peripherals_definition, peripherals_struct};

#[macro_use]
mod macros;

pub mod adc;
pub mod clocks;
pub mod crypto;
pub mod dma;
pub mod efuse;
pub mod exti;
pub mod flash;
pub mod gpio;
pub mod i2c;
pub mod m154;
pub mod pwm;
pub mod rf;
pub mod rt;
pub mod rtc;
pub mod spi;
#[cfg(feature = "time-driver-mtime")]
pub mod time_driver;
pub mod timer;
pub mod trng;
pub mod uart;
pub mod usb;
pub mod wifi;
mod wifi_agcmem;
#[cfg(feature = "wifi-net")]
mod wifi_wpa2;

/// Operating modes for peripherals (blocking vs. interrupt-driven async).
pub mod mode {
    trait SealedMode {}

    #[allow(private_bounds)]
    pub trait Mode: SealedMode {}

    pub struct Blocking;
    pub struct Async;

    impl SealedMode for Blocking {}
    impl Mode for Blocking {}
    impl SealedMode for Async {}
    impl Mode for Async {}
}

include!(concat!(env!("OUT_DIR"), "/_generated.rs"));

/// HAL initialization configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Config {
    pub clocks: clocks::Config,
}

/// Initialize clocks, E907 CLIC, and (when enabled) the Embassy MTIME driver.
///
/// Panics if called more than once.
pub fn init(config: Config) -> Peripherals {
    let p = Peripherals::take();

    #[cfg(target_arch = "riscv32")]
    riscv::interrupt::disable();

    let _clocks = clocks::init(config.clocks);

    unsafe {
        rt::init_clic();
    }

    #[cfg(feature = "time-driver-mtime")]
    time_driver::init(_clocks.xclk_hz);

    #[cfg(target_arch = "riscv32")]
    unsafe {
        riscv::interrupt::enable();
    }

    p
}
