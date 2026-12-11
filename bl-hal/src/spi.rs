//! SPI controller driver (blocking `embedded-hal` 1.0 `SpiBus`) for BL616/BL618 SPI v2.

use core::marker::PhantomData;

use embedded_hal::spi::{ErrorKind, ErrorType, Mode, Phase, Polarity, SpiBus};

use crate::gpio::{self, Pin, Pull};
use crate::mode::Blocking;
use crate::pac;
use crate::pac::glb::vals::GpioFunc;
use crate::{Peri, PeripheralType};

/// SPI bit transmission order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BitOrder {
    #[default]
    MsbFirst,
    LsbFirst,
}

/// SPI bus configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// Target SCLK frequency in Hz.
    pub frequency: u32,
    /// Clock polarity and phase (Mode 0..3).
    pub mode: Mode,
    /// Bit order within each byte.
    pub bit_order: BitOrder,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            frequency: 1_000_000,
            mode: embedded_hal::spi::MODE_0,
            bit_order: BitOrder::MsbFirst,
        }
    }
}

/// SPI configuration error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    FrequencyOutOfRange,
}

/// SPI runtime error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Overrun,
}

impl embedded_hal::spi::Error for Error {
    fn kind(&self) -> ErrorKind {
        match self {
            Self::Overrun => ErrorKind::Overrun,
        }
    }
}

pub(crate) trait SealedInstance {
    fn regs() -> pac::spi::Spi;
    fn enable_clock();
}

/// Sealed trait implemented by SPI peripheral singletons (`SPI0`).
#[allow(private_bounds)]
pub trait Instance: PeripheralType + SealedInstance + 'static {}

/// Marker trait for pins that can serve as SPI SCLK (`pin % 4 == 1`).
pub trait SckPin: Pin {}
/// Marker trait for pins that can serve as SPI MOSI (`pin % 4 == 3`).
pub trait MosiPin: Pin {}
/// Marker trait for pins that can serve as SPI MISO (`pin % 4 == 2`).
pub trait MisoPin: Pin {}
/// Marker trait for pins that can serve as hardware SPI CS (`pin % 4 == 0`).
pub trait CsPin: Pin {}

/// Blocking SPI master bus driver.
pub struct Spi<'d, T: Instance, M = Blocking> {
    _peri: Peri<'d, T>,
    _mode: PhantomData<M>,
}

impl<'d, T: Instance> Spi<'d, T, Blocking> {
    /// Create a full-duplex blocking SPI master driver.
    pub fn new_blocking<SCK: SckPin, MOSI: MosiPin, MISO: MisoPin>(
        peri: Peri<'d, T>,
        sck: Peri<'d, SCK>,
        mosi: Peri<'d, MOSI>,
        miso: Peri<'d, MISO>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        gpio::configure_alternate(sck.pin_number(), GpioFunc::SPI0, Pull::None, true, false);
        gpio::configure_alternate(mosi.pin_number(), GpioFunc::SPI0, Pull::None, true, false);
        gpio::configure_alternate(miso.pin_number(), GpioFunc::SPI0, Pull::None, true, false);
        Self::init_hw(peri, config)
    }

    /// Create a TX-only blocking SPI master driver (no MISO pin).
    pub fn new_blocking_txonly<SCK: SckPin, MOSI: MosiPin>(
        peri: Peri<'d, T>,
        sck: Peri<'d, SCK>,
        mosi: Peri<'d, MOSI>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        gpio::configure_alternate(sck.pin_number(), GpioFunc::SPI0, Pull::None, true, false);
        gpio::configure_alternate(mosi.pin_number(), GpioFunc::SPI0, Pull::None, true, false);
        Self::init_hw(peri, config)
    }

    fn init_hw(peri: Peri<'d, T>, config: Config) -> Result<Self, ConfigError> {
        if config.frequency == 0 {
            return Err(ConfigError::FrequencyOutOfRange);
        }

        // Enable SPI clock from XCLK (div = 0 -> XCLK / 1) and select master mode in GLB.
        T::enable_clock();
        let spi_clk_hz = crate::clocks::clocks().xclk_hz;

        // Matches bouffalo_sdk bflb_spi.c integer rounding formula.
        let half = u64::from(spi_clk_hz) / 2;
        let freq = u64::from(config.frequency);
        let div = ((half * 10 / freq) + 5) / 10;
        let div = div.saturating_sub(1).min(255) as u8;

        let regs = T::regs();
        regs.config().write(|w| {
            w.set_m_en(false);
            w.set_s_en(false);
            w.set_frame_size(0); // 8-bit frame
            w.set_sclk_pol(config.mode.polarity == Polarity::IdleHigh);
            w.set_sclk_ph(config.mode.phase == Phase::CaptureOnSecondTransition);
            w.set_bit_inv(config.bit_order == BitOrder::LsbFirst);
            w.set_byte_inv(false);
            w.set_rxd_ignr_en(false);
            w.set_m_cont_en(true);
        });

        regs.prd_0().write(|w| {
            w.set_start(div);
            w.set_stop(div);
            w.set_ph_0(div);
            w.set_ph_1(div);
        });
        regs.prd_1().write(|w| w.set_interval(div));

        regs.fifo_config_0().write(|w| {
            w.set_tx_fifo_clr(true);
            w.set_rx_fifo_clr(true);
        });
        regs.fifo_config_1().write(|w| {
            w.set_tx_fifo_th(0);
            w.set_rx_fifo_th(0);
        });

        Ok(Self {
            _peri: peri,
            _mode: PhantomData,
        })
    }

    fn exchange_byte(&mut self, tx: u8) -> Result<u8, Error> {
        let regs = T::regs();
        while regs.fifo_config_1().read().tx_fifo_cnt() == 0 {
            core::hint::spin_loop();
        }
        regs.fifo_wdata().write_value(u32::from(tx));
        while regs.fifo_config_1().read().rx_fifo_cnt() == 0 {
            core::hint::spin_loop();
        }
        if regs.fifo_config_0().read().rx_fifo_overflow() {
            regs.fifo_config_0().modify(|w| w.set_rx_fifo_clr(true));
            return Err(Error::Overrun);
        }
        Ok(regs.fifo_rdata().read() as u8)
    }
}

impl<T: Instance> ErrorType for Spi<'_, T, Blocking> {
    type Error = Error;
}

impl<T: Instance> SpiBus<u8> for Spi<'_, T, Blocking> {
    fn read(&mut self, words: &mut [u8]) -> Result<(), Self::Error> {
        let regs = T::regs();
        regs.config().modify(|w| w.set_m_en(true));
        let res = (|| {
            for slot in words.iter_mut() {
                *slot = self.exchange_byte(0xFF)?;
            }
            Ok(())
        })();
        self.flush()?;
        regs.config().modify(|w| w.set_m_en(false));
        res
    }

    fn write(&mut self, words: &[u8]) -> Result<(), Self::Error> {
        let regs = T::regs();
        regs.config().modify(|w| w.set_m_en(true));
        let res = (|| {
            for &byte in words {
                let _ = self.exchange_byte(byte)?;
            }
            Ok(())
        })();
        self.flush()?;
        regs.config().modify(|w| w.set_m_en(false));
        res
    }

    fn transfer(&mut self, read: &mut [u8], write: &[u8]) -> Result<(), Self::Error> {
        let regs = T::regs();
        regs.config().modify(|w| w.set_m_en(true));
        let len = read.len().max(write.len());
        let res = (|| {
            for i in 0..len {
                let tx = write.get(i).copied().unwrap_or(0xFF);
                let rx = self.exchange_byte(tx)?;
                if let Some(slot) = read.get_mut(i) {
                    *slot = rx;
                }
            }
            Ok(())
        })();
        self.flush()?;
        regs.config().modify(|w| w.set_m_en(false));
        res
    }

    fn transfer_in_place(&mut self, words: &mut [u8]) -> Result<(), Self::Error> {
        let regs = T::regs();
        regs.config().modify(|w| w.set_m_en(true));
        let res = (|| {
            for slot in words.iter_mut() {
                *slot = self.exchange_byte(*slot)?;
            }
            Ok(())
        })();
        self.flush()?;
        regs.config().modify(|w| w.set_m_en(false));
        res
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        let regs = T::regs();
        while regs.bus_busy().read().busy() {
            core::hint::spin_loop();
        }
        Ok(())
    }
}
