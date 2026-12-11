//! SPI controller driver (blocking `embedded-hal` 1.0 `SpiBus`) for BL616/BL618 SPI v2.

use embedded_hal::spi::{ErrorKind, ErrorType, Mode, Phase, Polarity, SpiBus};

use crate::gpio::{self, PadDirection, Pin, Pull};
use crate::pac;
use crate::pac::glb::vals::GpioFunc;
use crate::{Peri, PeripheralType};

const TIMEOUT_SPINS: u32 = 2_000_000;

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
    /// Target SCLK frequency in Hz (must be achievable with an 8-bit half-period divider from XCLK).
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
    Timeout,
}

impl embedded_hal::spi::Error for Error {
    fn kind(&self) -> ErrorKind {
        match self {
            Self::Timeout => ErrorKind::Other,
        }
    }
}

pub(crate) trait SealedInstance {
    fn regs() -> pac::spi::Spi;
    fn gpio_func() -> GpioFunc;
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

fn compute_divider(spi_clk_hz: u32, freq_hz: u32) -> Result<u8, ConfigError> {
    if freq_hz == 0 || freq_hz > spi_clk_hz / 2 {
        return Err(ConfigError::FrequencyOutOfRange);
    }
    // Matches bouffalo_sdk bflb_spi.c integer rounding formula.
    let half = u64::from(spi_clk_hz) / 2;
    let div = ((half * 10 / u64::from(freq_hz)) + 5) / 10;
    let reg_div = div.saturating_sub(1);
    u8::try_from(reg_div).map_err(|_| ConfigError::FrequencyOutOfRange)
}

fn enable_spi_clock() {
    critical_section::with(|_| {
        if !pac::GLB.spi_cfg0().read().clk_en() {
            pac::GLB.spi_cfg0().modify(|w| {
                w.set_clk_sel(true); // XCLK
                w.set_clk_div(0);
            });
            pac::GLB.spi_cfg0().modify(|w| w.set_clk_en(true));
        }
        pac::GLB
            .param_cfg0()
            .modify(|w| w.set_spi_0_master_mode(true));
        pac::GLB.cgen_cfg1().modify(|w| w.set_spi(true));
    });
}

/// Blocking SPI master bus driver.
pub struct Spi<'d, T: Instance> {
    _peri: Peri<'d, T>,
}

impl<'d, T: Instance> Spi<'d, T> {
    /// Create a full-duplex blocking SPI master driver.
    pub fn new_blocking<SCK: SckPin, MOSI: MosiPin, MISO: MisoPin>(
        peri: Peri<'d, T>,
        sck: Peri<'d, SCK>,
        mosi: Peri<'d, MOSI>,
        miso: Peri<'d, MISO>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        let spi_clk_hz = crate::clocks::clocks().xclk_hz;
        let div = compute_divider(spi_clk_hz, config.frequency)?;

        let func = T::gpio_func();
        gpio::configure_pad(sck.pin_number(), func, Pull::None, PadDirection::Alternate);
        gpio::configure_pad(mosi.pin_number(), func, Pull::None, PadDirection::Alternate);
        gpio::configure_pad(miso.pin_number(), func, Pull::None, PadDirection::Alternate);

        enable_spi_clock();

        let regs = T::regs();
        regs.config().write(|w| {
            w.set_m_en(false);
            w.set_s_en(false);
            w.set_frame_size(0); // 8-bit frame
            // Bouffalo SPI hardware: SCLK_PH = 1 captures on first edge (CPHA=0 / Mode 0 & 2),
            // SCLK_PH = 0 captures on second edge (CPHA=1 / Mode 1 & 3).
            w.set_sclk_pol(config.mode.polarity == Polarity::IdleHigh);
            w.set_sclk_ph(config.mode.phase == Phase::CaptureOnFirstTransition);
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

        regs.config().modify(|w| w.set_m_en(true));

        Ok(Self { _peri: peri })
    }

    fn exchange_byte(&mut self, tx: u8) -> Result<u8, Error> {
        let regs = T::regs();
        let mut spins = 0u32;
        while regs.fifo_config_1().read().tx_fifo_cnt() == 0 {
            spins += 1;
            if spins >= TIMEOUT_SPINS {
                return Err(Error::Timeout);
            }
            core::hint::spin_loop();
        }
        regs.fifo_wdata().write_value(u32::from(tx));

        spins = 0;
        while regs.fifo_config_1().read().rx_fifo_cnt() == 0 {
            spins += 1;
            if spins >= TIMEOUT_SPINS {
                return Err(Error::Timeout);
            }
            core::hint::spin_loop();
        }
        Ok(regs.fifo_rdata().read() as u8)
    }

    fn run_transfer(
        &mut self,
        len: usize,
        mut step: impl FnMut(&mut Self, usize) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if len == 0 {
            return Ok(());
        }
        for i in 0..len {
            step(self, i)?;
        }
        self.flush()
    }
}

impl<T: Instance> ErrorType for Spi<'_, T> {
    type Error = Error;
}

impl<T: Instance> SpiBus<u8> for Spi<'_, T> {
    fn read(&mut self, words: &mut [u8]) -> Result<(), Self::Error> {
        self.run_transfer(words.len(), |spi, i| {
            words[i] = spi.exchange_byte(0xFF)?;
            Ok(())
        })
    }

    fn write(&mut self, words: &[u8]) -> Result<(), Self::Error> {
        self.run_transfer(words.len(), |spi, i| {
            let _ = spi.exchange_byte(words[i])?;
            Ok(())
        })
    }

    fn transfer(&mut self, read: &mut [u8], write: &[u8]) -> Result<(), Self::Error> {
        let len = read.len().max(write.len());
        self.run_transfer(len, |spi, i| {
            let tx = write.get(i).copied().unwrap_or(0xFF);
            let rx = spi.exchange_byte(tx)?;
            if let Some(slot) = read.get_mut(i) {
                *slot = rx;
            }
            Ok(())
        })
    }

    fn transfer_in_place(&mut self, words: &mut [u8]) -> Result<(), Self::Error> {
        self.run_transfer(words.len(), |spi, i| {
            words[i] = spi.exchange_byte(words[i])?;
            Ok(())
        })
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        let regs = T::regs();
        let mut spins = 0u32;
        while regs.bus_busy().read().busy() {
            spins += 1;
            if spins >= TIMEOUT_SPINS {
                return Err(Error::Timeout);
            }
            core::hint::spin_loop();
        }
        Ok(())
    }
}
