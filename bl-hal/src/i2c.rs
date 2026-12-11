//! I2C controller driver (blocking `embedded-hal` 1.0 `I2c`) for BL616/BL618 I2C v2.

use core::marker::PhantomData;

use embedded_hal::i2c::{ErrorKind, ErrorType, I2c as I2cTrait, NoAcknowledgeSource, Operation, SevenBitAddress};

use crate::gpio::{self, Pin, Pull};
use crate::mode::Blocking;
use crate::pac;
use crate::pac::glb::vals::GpioFunc;
use crate::{Peri, PeripheralType};

/// I2C bus configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// Target SCL frequency in Hz (typically 100_000 or 400_000).
    pub frequency: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            frequency: 100_000,
        }
    }
}

/// I2C configuration error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    FrequencyOutOfRange,
}

/// I2C runtime error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Nack,
    ArbitrationLoss,
    FifoError,
    PacketTooLarge,
}

impl embedded_hal::i2c::Error for Error {
    fn kind(&self) -> ErrorKind {
        match self {
            Self::Nack => ErrorKind::NoAcknowledge(NoAcknowledgeSource::Unknown),
            Self::ArbitrationLoss => ErrorKind::ArbitrationLoss,
            Self::FifoError | Self::PacketTooLarge => ErrorKind::Other,
        }
    }
}

pub(crate) trait SealedInstance {
    fn regs() -> pac::i2c::I2c;
    fn gpio_func() -> GpioFunc;
    fn enable_clock();
}

/// Sealed trait implemented by I2C peripheral singletons (`I2C0`, `I2C1`).
#[allow(private_bounds)]
pub trait Instance: PeripheralType + SealedInstance + 'static {}

/// Marker trait for pins that can serve as I2C SCL (`pin % 2 == 0`).
pub trait SclPin: Pin {}
/// Marker trait for pins that can serve as I2C SDA (`pin % 2 == 1`).
pub trait SdaPin: Pin {}

/// Blocking I2C master driver.
pub struct I2c<'d, T: Instance, M = Blocking> {
    _peri: Peri<'d, T>,
    _mode: PhantomData<M>,
}

impl<'d, T: Instance> I2c<'d, T, Blocking> {
    /// Create a blocking I2C master driver.
    pub fn new_blocking<SCL: SclPin, SDA: SdaPin>(
        peri: Peri<'d, T>,
        scl: Peri<'d, SCL>,
        sda: Peri<'d, SDA>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        if config.frequency == 0 {
            return Err(ConfigError::FrequencyOutOfRange);
        }

        gpio::configure_alternate(scl.pin_number(), T::gpio_func(), Pull::Up, true, false);
        gpio::configure_alternate(sda.pin_number(), T::gpio_func(), Pull::Up, true, false);

        // Route I2C clock from XCLK (div = 0 -> XCLK / 1) and ungate peripheral in GLB.
        T::enable_clock();
        let pclk_hz = crate::clocks::clocks().xclk_hz;

        let regs = T::regs();
        regs.config().write(|w| {
            w.set_m_en(false);
            w.set_ten_bit_addr(false);
            w.set_scl_sync_en(true);
            w.set_sub_addr_en(false);
            w.set_deg_en(true);
            w.set_deg_cnt(0);
        });

        configure_timing(regs, pclk_hz, config.frequency);

        // Enable status flags (bits 24..29), mask hardware IRQs (bits 8..13), clear latched flags.
        regs.int_sts().write(|w| {
            w.set_end_mask(true);
            w.set_txf_mask(true);
            w.set_rxf_mask(true);
            w.set_nack_mask(true);
            w.set_arb_mask(true);
            w.set_fer_mask(true);
            w.set_end_clr(true);
            w.set_nack_clr(true);
            w.set_arb_clr(true);
            w.set_end_en(true);
            w.set_txf_en(true);
            w.set_rxf_en(true);
            w.set_nack_en(true);
            w.set_arb_en(true);
            w.set_fer_en(true);
        });

        Ok(Self {
            _peri: peri,
            _mode: PhantomData,
        })
    }

    fn clear_interrupts(regs: pac::i2c::I2c) {
        regs.int_sts().modify(|w| {
            w.set_end_clr(true);
            w.set_nack_clr(true);
            w.set_arb_clr(true);
        });
    }

    fn clear_and_prepare(&mut self, addr: u8, is_read: bool, len: usize) -> Result<(), Error> {
        if len == 0 || len > 256 {
            return Err(Error::PacketTooLarge);
        }
        let regs = T::regs();
        regs.config().modify(|w| w.set_m_en(false));
        regs.fifo_config_0().modify(|w| {
            w.set_tx_fifo_clr(true);
            w.set_rx_fifo_clr(true);
        });
        Self::clear_interrupts(regs);
        regs.config().modify(|w| {
            w.set_pkt_dir(is_read);
            w.set_slv_addr(u16::from(addr));
            w.set_pkt_len((len - 1) as u8);
            w.set_sub_addr_en(false);
        });
        Ok(())
    }

    fn check_errors(regs: pac::i2c::I2c) -> Result<(), Error> {
        let sts = regs.int_sts().read();
        if sts.arb() {
            regs.config().modify(|w| w.set_m_en(false));
            Self::clear_interrupts(regs);
            return Err(Error::ArbitrationLoss);
        }
        if sts.nack() {
            regs.config().modify(|w| w.set_m_en(false));
            Self::clear_interrupts(regs);
            return Err(Error::Nack);
        }
        if sts.fer() {
            regs.config().modify(|w| w.set_m_en(false));
            Self::clear_interrupts(regs);
            return Err(Error::FifoError);
        }
        Ok(())
    }

    fn wait_end(regs: pac::i2c::I2c) -> Result<(), Error> {
        loop {
            Self::check_errors(regs)?;
            if regs.int_sts().read().end() {
                break;
            }
            core::hint::spin_loop();
        }
        regs.config().modify(|w| w.set_m_en(false));
        Self::clear_interrupts(regs);
        Ok(())
    }

    fn write_packet(&mut self, addr: u8, bytes: &[u8]) -> Result<(), Error> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.clear_and_prepare(addr, false, bytes.len())?;
        let regs = T::regs();
        let mut started = false;

        for chunk in bytes.chunks(4) {
            let mut word = 0u32;
            for (i, &b) in chunk.iter().enumerate() {
                word |= u32::from(b) << (i * 8);
            }
            while regs.fifo_config_1().read().tx_fifo_cnt() == 0 {
                Self::check_errors(regs)?;
                core::hint::spin_loop();
            }
            regs.fifo_wdata().write_value(word);
            if !started {
                regs.config().modify(|w| w.set_m_en(true));
                started = true;
            }
        }
        Self::wait_end(regs)
    }

    fn read_packet(&mut self, addr: u8, buffer: &mut [u8]) -> Result<(), Error> {
        if buffer.is_empty() {
            return Ok(());
        }
        self.clear_and_prepare(addr, true, buffer.len())?;
        let regs = T::regs();
        regs.config().modify(|w| w.set_m_en(true));

        for chunk in buffer.chunks_mut(4) {
            while regs.fifo_config_1().read().rx_fifo_cnt() == 0 {
                Self::check_errors(regs)?;
                core::hint::spin_loop();
            }
            let word = regs.fifo_rdata().read();
            for (i, slot) in chunk.iter_mut().enumerate() {
                *slot = (word >> (i * 8)) as u8;
            }
        }
        Self::wait_end(regs)
    }
}

/// Phase timing calculation matching bouffalo_sdk `bflb_i2c_set_frequence`.
fn configure_timing(regs: pac::i2c::I2c, pclk_hz: u32, freq_hz: u32) {
    let phase = ((pclk_hz + freq_hz / 2) / freq_hz).max(1) as i32;
    let (p0, p1, p2, p3) = if freq_hz <= 100_000 {
        let p0 = (phase + 2) / 4;
        let p1 = p0;
        let p2 = phase / 2 - p0;
        let p3 = phase - p0 - p1 - p2;
        (p0, p1, p2, p3)
    } else {
        let p0 = (phase + 2) / 3;
        let p1 = (phase + 3) / 6;
        let p2 = (phase + 1) / 3 - p1;
        let p3 = phase - p0 - p1 - p2;
        (p0, p1, p2, p3)
    };

    let cfg = regs.config().read();
    let mut bias = if cfg.deg_en() && cfg.scl_sync_en() {
        i32::from(cfg.deg_cnt()) + 1
    } else {
        0
    };
    if cfg.scl_sync_en() {
        bias += 3;
    }

    let ph0 = p0.clamp(1, 256);
    let ph1 = p1.max(bias + 1).clamp(1, 256);
    let ph2 = p2.clamp(1, 256);
    let ph3 = p3.clamp(1, 256);

    let d0 = (ph0 - 1) as u8;
    let d1 = (ph1 - bias - 1).clamp(1, 255) as u8;
    let d2 = (ph2 - 1) as u8;
    let d3 = (ph3 - 1) as u8;

    let s1 = (ph0 + ph3 - 1).min(255) as u8;
    let s2 = (ph1 + ph2 - 1).min(255) as u8;

    regs.prd_data().write(|w| {
        w.set_ph_0(d0);
        w.set_ph_1(d1);
        w.set_ph_2(d2);
        w.set_ph_3(d3);
    });
    regs.prd_start().write(|w| {
        w.set_ph_0(d0);
        w.set_ph_1(s1);
        w.set_ph_2(s2);
        w.set_ph_3(d3);
    });
    regs.prd_stop().write(|w| {
        w.set_ph_0(d0);
        w.set_ph_1(s2);
        w.set_ph_2(d0);
        w.set_ph_3(d3);
    });
}

impl<T: Instance> ErrorType for I2c<'_, T, Blocking> {
    type Error = Error;
}

impl<T: Instance> I2cTrait<SevenBitAddress> for I2c<'_, T, Blocking> {
    fn transaction(
        &mut self,
        address: SevenBitAddress,
        operations: &mut [Operation<'_>],
    ) -> Result<(), Self::Error> {
        for op in operations {
            match op {
                Operation::Read(buf) => self.read_packet(address, buf)?,
                Operation::Write(buf) => self.write_packet(address, buf)?,
            }
        }
        Ok(())
    }
}
