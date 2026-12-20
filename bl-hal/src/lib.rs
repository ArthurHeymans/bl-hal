//! Embassy-native HAL for Bouffalo Lab BL616/BL618 microcontrollers.
#![no_std]

pub use bl_metapac as pac;
pub use embassy_hal_internal::{Peri, PeripheralType};
pub(crate) use embassy_hal_internal::{peripherals_definition, peripherals_struct};

#[macro_use]
mod macros;

pub mod adc;
pub mod auadc;
pub mod audac;
pub mod ble;
#[cfg(feature = "ble-hci")]
pub mod ble_hci;
pub mod boot;
pub mod cache;
pub mod cks;
pub mod clocks;
pub mod crypto;
pub mod dac;
pub mod dbi;
pub mod dma;
pub mod efuse;
#[cfg(feature = "embassy-crypto")]
pub mod embassy_crypto;
pub mod exti;
pub mod flash;
pub mod gpio;
pub mod i2c;
pub mod i2s;
mod interrupt_ext;
pub mod ir;
pub mod m154;
pub mod mjpeg;
pub mod pka;
pub mod pm;
pub mod pwm;
pub mod rf;
pub mod rt;
pub mod rtc;
pub mod sdh;
pub mod spi;
#[cfg(feature = "time-driver-mtime")]
pub mod time_driver;
pub mod timer;
pub mod trng;
pub mod uart;
pub mod usb;
pub mod wb;
pub mod wifi;
pub mod wram;
mod wifi_agcmem;
#[cfg(feature = "wifi-net")]
mod wifi_wpa2;
#[cfg(feature = "wifi-wpa3")]
pub mod wifi_wpa3;

/// Operating modes for peripherals (blocking vs. interrupt-driven async).
pub mod mode {
    pub(crate) trait SealedMode {
        const IS_ASYNC: bool;
    }

    #[allow(private_bounds)]
    pub trait Mode: SealedMode {}

    pub struct Blocking;
    pub struct Async;

    impl SealedMode for Blocking {
        const IS_ASYNC: bool = false;
    }
    impl Mode for Blocking {}
    impl SealedMode for Async {
        const IS_ASYNC: bool = true;
    }
    impl Mode for Async {}
}

include!(concat!(env!("OUT_DIR"), "/_generated.rs"));

/// HAL initialization configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Config {
    pub clocks: clocks::Config,
}

/// Initialize clocks, the E907 machine timer, and (when enabled) the Embassy MTIME driver.
///
/// The CLIC and trap vector are set up by `riscv-rt` before `main` (see [`rt`]).
///
/// Panics if called more than once.
pub fn init(config: Config) -> Peripherals {
    let p = Peripherals::take();

    #[cfg(target_arch = "riscv32")]
    riscv::interrupt::disable();

    let clocks = clocks::init(config.clocks);

    // Always configure E907 MTIME to tick at 1 MHz so microsecond delays and radio timeouts
    // work even when `time-driver-mtime` is disabled.
    let mtime_div = clocks.xclk_hz / 1_000_000;
    if (1..=1024).contains(&mtime_div) {
        pac::MCU_MISC.e907_rtc().modify(|w| w.set_en(false));
        pac::MCU_MISC.e907_rtc().modify(|w| {
            w.set_rst(false);
            w.set_src_mcu_clk(false);
            w.set_div((mtime_div - 1) as u16);
            w.set_en(true);
        });
    }

    #[cfg(feature = "time-driver-mtime")]
    time_driver::init(clocks.xclk_hz);

    #[cfg(target_arch = "riscv32")]
    unsafe {
        riscv::interrupt::enable();
    }

    p
}
