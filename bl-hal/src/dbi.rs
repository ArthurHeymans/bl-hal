//! MIPI Display Bus Interface (DBI-C 4-wire / 3-wire) driver for BL616/BL618.
//!
//! Hardware notes (ref: `bouffalo_sdk` `bflb_dbi.c`, `dbi_reg.h`, `bl616_glb.c`):
//! - Base address `0x2000_A800`, CLIC IRQ `DBI` (18), AHB gate `GLB.cgen_cfg1.dbi` (bit 24).
//! - Clocked from `XCLK / (dbi_clk_div + 1)` (`GLB.dbi_cfg0`, `clk_sel = 1`), divided
//!   further by `DBI.prd` (`prd_d_ph_0 + prd_d_ph_1 + 2`).
//! - Supports command + up to 256 data bytes (`write_cmd_data` / `blocking_write_cmd_data`)
//!   and RGB565 pixel streaming (`write_cmd_pixels_rgb565` / `blocking_write_cmd_pixels_rgb565`)
//!   with interrupt-driven async completion on `DBI_END_INT` + `DBI_TXF_INT`.

use core::future::poll_fn;
use core::marker::PhantomData;
use core::task::Poll;

use embassy_hal_internal::Peri;
use embassy_sync::waitqueue::AtomicWaker;

use crate::gpio::Pin;
use crate::interrupt::typelevel::{Binding, DBI as DbiIrq, Handler, Interrupt};
use crate::mode::{Async, Blocking, Mode};
use crate::pac;
use crate::pac::dbi::vals::DbiMode;
use crate::pac::glb::vals::GpioFunc;
use crate::peripherals::DBI;

static WAKER: AtomicWaker = AtomicWaker::new();

pub(crate) trait SealedDbiSclPin: Pin {}
pub(crate) trait SealedDbiCsPin: Pin {}
pub(crate) trait SealedDbiSdaPin: Pin {}
pub(crate) trait SealedDbiDcPin: Pin {}

/// GPIO pin routable to `DBI_C_SCL` (`P4, P8, P12`).
#[allow(private_bounds)]
pub trait DbiSclPin: SealedDbiSclPin {}

/// GPIO pin routable to `DBI_C_CS` (`P5, P9, P13`).
#[allow(private_bounds)]
pub trait DbiCsPin: SealedDbiCsPin {}

/// GPIO pin routable to `DBI_C_SDA` (`P6, P10, P14`).
#[allow(private_bounds)]
pub trait DbiSdaPin: SealedDbiSdaPin {}

/// GPIO pin routable to `DBI_C_DC` (`P7, P11, P15`).
#[allow(private_bounds)]
pub trait DbiDcPin: SealedDbiDcPin {}

/// Maximum bytes in a single [`Dbi::write_cmd_data`] / [`Dbi::blocking_write_cmd_data`] call.
pub const MAX_CMD_DATA_BYTES: usize = 256;

/// Maximum pixels in a single pixel-stream transfer (`24-bit` counter).
pub const MAX_PIXELS: usize = 0x00FF_FFFF;

/// SPI-style clock polarity and phase mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClockMode {
    /// CPOL = 0, CPHA = 0.
    #[default]
    Mode0,
    /// CPOL = 0, CPHA = 1.
    Mode1,
    /// CPOL = 1, CPHA = 0.
    Mode2,
    /// CPOL = 1, CPHA = 1.
    Mode3,
}

/// DBI configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    pub clock_mode: ClockMode,
    /// Target SCL frequency in Hz (default `1_000_000` Hz).
    pub freq_hz: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            clock_mode: ClockMode::Mode0,
            freq_hz: 1_000_000,
        }
    }
}

/// DBI configuration error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    /// Requested `freq_hz` is zero or outside the divider range for `XCLK`.
    ClockOutOfRange,
}

/// DBI transfer error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Data slice exceeds [`MAX_CMD_DATA_BYTES`] (`256` bytes).
    DataTooLong,
    /// Pixel slice is empty or exceeds [`MAX_PIXELS`].
    InvalidPixelCount,
}

/// Compute `(glb_div, ph0, ph1, actual_hz)` from `xclk_hz` and `target_hz`.
pub const fn clock_dividers(
    xclk_hz: u32,
    target_hz: u32,
) -> Result<(u8, u8, u8, u32), ConfigError> {
    if target_hz == 0 || xclk_hz == 0 || target_hz > xclk_hz / 2 {
        return Err(ConfigError::ClockOutOfRange);
    }
    // Choose smallest 5-bit GLB divider (0..=31) such that DBI period fits in 2..=512.
    let mut glb_div = 0u32;
    while glb_div <= 31 {
        let peri_hz = xclk_hz / (glb_div + 1);
        let total = (peri_hz as u64 * 2 + target_hz as u64) / (target_hz as u64 * 2);
        if total >= 2 && total <= 512 {
            let ph0 = total.div_ceil(2).saturating_sub(1);
            let ph1 = (total / 2).saturating_sub(1);
            if ph0 <= 0xFF && ph1 <= 0xFF {
                let actual = peri_hz / (ph0 as u32 + ph1 as u32 + 2);
                return Ok((glb_div as u8, ph0 as u8, ph1 as u8, actual));
            }
        }
        glb_div += 1;
    }
    Err(ConfigError::ClockOutOfRange)
}

/// Interrupt handler for [`Dbi`] in [`Async`] mode, bound to `DBI` (IRQ 18).
pub struct InterruptHandler;

impl Handler<DbiIrq> for InterruptHandler {
    unsafe fn on_interrupt() {
        pac::DBI.int_sts().modify(|w| {
            // `end_clr` is W1C; keep it cleared so the async task observes `end_int`.
            w.set_end_clr(false);
            w.set_end_mask(true);
            w.set_txf_mask(true);
            w.set_fer_mask(true);
        });
        WAKER.wake();
    }
}

fn mask_and_clear_dbi_int(txf_en: bool) {
    critical_section::with(|_| {
        pac::DBI.int_sts().write(|w| {
            w.set_end_mask(true);
            w.set_txf_mask(true);
            w.set_fer_mask(true);
            w.set_end_en(true);
            w.set_txf_en(txf_en);
            w.set_fer_en(false);
            w.set_end_clr(true);
        });
    });
}

struct TxDropGuard {
    active: bool,
}

impl TxDropGuard {
    fn new() -> Self {
        Self { active: true }
    }

    fn defuse(mut self) {
        self.active = false;
    }
}

impl Drop for TxDropGuard {
    fn drop(&mut self) {
        if self.active {
            pac::DBI.config().modify(|w| w.set_en(false));
            mask_and_clear_dbi_int(false);
        }
    }
}

/// Pack up to 4 bytes starting at `offset` in little-endian order into a 32-bit FIFO word.
#[inline]
fn pack_bytes_word(data: &[u8], offset: usize) -> u32 {
    let mut b = [0u8; 4];
    let avail = data.len().saturating_sub(offset).min(4);
    b[..avail].copy_from_slice(&data[offset..offset + avail]);
    u32::from_le_bytes(b)
}

/// Pack 1 or 2 RGB565 pixels into a 32-bit FIFO word (`[p0_lo, p0_hi, p1_lo, p1_hi]`).
#[inline]
fn pack_rgb565_word(pixels: &[u16], offset: usize) -> u32 {
    let p0 = u32::from(pixels[offset]);
    let p1 = if offset + 1 < pixels.len() {
        u32::from(pixels[offset + 1])
    } else {
        0
    };
    p0 | (p1 << 16)
}

/// MIPI Display Bus Interface (DBI-C) driver.
pub struct Dbi<'d, M: Mode> {
    _peri: Peri<'d, DBI>,
    scl_hz: u32,
    _mode: PhantomData<M>,
}

impl<'d> Dbi<'d, Blocking> {
    /// Create a blocking 4-wire DBI-C driver with compile-time verified `P4..=P15` pins.
    pub fn new_blocking_4wire(
        peri: Peri<'d, DBI>,
        cs: Peri<'d, impl DbiCsPin>,
        scl: Peri<'d, impl DbiSclPin>,
        dc: Peri<'d, impl DbiDcPin>,
        sda: Peri<'d, impl DbiSdaPin>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        let this = Self::new_inner(peri, DbiMode::TYPE_C_4WIRE, config)?;
        for pin in [cs.pin(), scl.pin(), dc.pin(), sda.pin()] {
            crate::gpio::configure_pad_with_drive(
                pin,
                GpioFunc::DBI_C,
                crate::gpio::Pull::Up,
                crate::gpio::PadDirection::Alternate,
                2,
            );
        }
        Ok(this)
    }

    /// Create a blocking 3-wire DBI-C driver (no DC pin required).
    pub fn new_blocking_3wire(
        peri: Peri<'d, DBI>,
        cs: Peri<'d, impl DbiCsPin>,
        scl: Peri<'d, impl DbiSclPin>,
        sda: Peri<'d, impl DbiSdaPin>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        let this = Self::new_inner(peri, DbiMode::TYPE_C_3WIRE, config)?;
        for pin in [cs.pin(), scl.pin(), sda.pin()] {
            crate::gpio::configure_pad_with_drive(
                pin,
                GpioFunc::DBI_C,
                crate::gpio::Pull::Up,
                crate::gpio::PadDirection::Alternate,
                2,
            );
        }
        Ok(this)
    }
}

impl<'d> Dbi<'d, Async> {
    /// Create an interrupt-driven async 4-wire DBI-C driver bound to `DBI` (IRQ 18).
    pub fn new_4wire(
        peri: Peri<'d, DBI>,
        cs: Peri<'d, impl DbiCsPin>,
        scl: Peri<'d, impl DbiSclPin>,
        dc: Peri<'d, impl DbiDcPin>,
        sda: Peri<'d, impl DbiSdaPin>,
        _irq: impl Binding<DbiIrq, InterruptHandler>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        let this = Self::new_inner(peri, DbiMode::TYPE_C_4WIRE, config)?;
        for pin in [cs.pin(), scl.pin(), dc.pin(), sda.pin()] {
            crate::gpio::configure_pad_with_drive(
                pin,
                GpioFunc::DBI_C,
                crate::gpio::Pull::Up,
                crate::gpio::PadDirection::Alternate,
                2,
            );
        }
        crate::rt::enable_irq(DbiIrq::IRQ);
        Ok(this)
    }

    /// Create an interrupt-driven async 3-wire DBI-C driver (no DC pin required).
    pub fn new_3wire(
        peri: Peri<'d, DBI>,
        cs: Peri<'d, impl DbiCsPin>,
        scl: Peri<'d, impl DbiSclPin>,
        sda: Peri<'d, impl DbiSdaPin>,
        _irq: impl Binding<DbiIrq, InterruptHandler>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        let this = Self::new_inner(peri, DbiMode::TYPE_C_3WIRE, config)?;
        for pin in [cs.pin(), scl.pin(), sda.pin()] {
            crate::gpio::configure_pad_with_drive(
                pin,
                GpioFunc::DBI_C,
                crate::gpio::Pull::Up,
                crate::gpio::PadDirection::Alternate,
                2,
            );
        }
        crate::rt::enable_irq(DbiIrq::IRQ);
        Ok(this)
    }

    /// Asynchronously send an 8-bit command followed by `0..=256` data bytes.
    pub async fn write_cmd_data(&mut self, cmd: u8, data: &[u8]) -> Result<(), Error> {
        if data.len() > MAX_CMD_DATA_BYTES {
            return Err(Error::DataTooLong);
        }
        let total_words = data.len().div_ceil(4);
        let mut word_idx = 0usize;

        self.prepare_cmd_data(cmd, data.len());
        let guard = TxDropGuard::new();

        // Pre-fill FIFO before triggering transfer (matches bflb_dbi_send_cmd_data).
        while word_idx < total_words && pac::DBI.fifo_config_1().read().tx_fifo_cnt() > 0 {
            pac::DBI
                .fifo_wdata()
                .write_value(pack_bytes_word(data, word_idx * 4));
            word_idx += 1;
        }
        pac::DBI.config().modify(|w| w.set_en(true));

        poll_fn(|cx| {
            WAKER.register(cx.waker());
            while word_idx < total_words && pac::DBI.fifo_config_1().read().tx_fifo_cnt() > 0 {
                pac::DBI
                    .fifo_wdata()
                    .write_value(pack_bytes_word(data, word_idx * 4));
                word_idx += 1;
            }
            if pac::DBI.int_sts().read().end_int() {
                return Poll::Ready(());
            }
            critical_section::with(|_| {
                pac::DBI.int_sts().modify(|w| {
                    w.set_end_clr(false);
                    w.set_end_mask(false);
                    w.set_txf_mask(word_idx >= total_words);
                });
            });
            if pac::DBI.int_sts().read().end_int() {
                critical_section::with(|_| {
                    pac::DBI.int_sts().modify(|w| {
                        w.set_end_clr(false);
                        w.set_end_mask(true);
                        w.set_txf_mask(true);
                    });
                });
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;

        pac::DBI.config().modify(|w| w.set_en(false));
        mask_and_clear_dbi_int(false);
        guard.defuse();
        Ok(())
    }

    /// Asynchronously send an 8-bit command followed by RGB565 pixel data.
    pub async fn write_cmd_pixels_rgb565(&mut self, cmd: u8, pixels: &[u16]) -> Result<(), Error> {
        if pixels.is_empty() || pixels.len() > MAX_PIXELS {
            return Err(Error::InvalidPixelCount);
        }
        let total_words = pixels.len().div_ceil(2);
        let mut word_idx = 0usize;

        self.prepare_cmd_pixels_rgb565(cmd, pixels.len());
        let guard = TxDropGuard::new();

        while word_idx < total_words && pac::DBI.fifo_config_1().read().tx_fifo_cnt() > 0 {
            pac::DBI
                .fifo_wdata()
                .write_value(pack_rgb565_word(pixels, word_idx * 2));
            word_idx += 1;
        }
        pac::DBI.config().modify(|w| w.set_en(true));

        poll_fn(|cx| {
            WAKER.register(cx.waker());
            while word_idx < total_words && pac::DBI.fifo_config_1().read().tx_fifo_cnt() > 0 {
                pac::DBI
                    .fifo_wdata()
                    .write_value(pack_rgb565_word(pixels, word_idx * 2));
                word_idx += 1;
            }
            if pac::DBI.int_sts().read().end_int() {
                return Poll::Ready(());
            }
            critical_section::with(|_| {
                pac::DBI.int_sts().modify(|w| {
                    w.set_end_clr(false);
                    w.set_end_mask(false);
                    w.set_txf_mask(word_idx >= total_words);
                });
            });
            if pac::DBI.int_sts().read().end_int() {
                critical_section::with(|_| {
                    pac::DBI.int_sts().modify(|w| {
                        w.set_end_clr(false);
                        w.set_end_mask(true);
                        w.set_txf_mask(true);
                    });
                });
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;

        pac::DBI.config().modify(|w| w.set_en(false));
        mask_and_clear_dbi_int(false);
        guard.defuse();
        Ok(())
    }
}

impl<'d, M: Mode> Dbi<'d, M> {
    fn new_inner(peri: Peri<'d, DBI>, hw_mode: DbiMode, config: Config) -> Result<Self, ConfigError> {
        let xclk_hz = crate::clocks::clocks().xclk_hz;
        let (glb_div, ph0, ph1, scl_hz) = clock_dividers(xclk_hz, config.freq_hz)?;

        pac::GLB.cgen_cfg1().modify(|w| w.set_dbi(true));
        pac::GLB.dbi_cfg0().modify(|w| w.set_clk_en(false));
        pac::GLB.dbi_cfg0().modify(|w| {
            w.set_clk_sel(true); // XCLK
            w.set_clk_div(glb_div);
        });
        pac::GLB.dbi_cfg0().modify(|w| w.set_clk_en(true));

        let (scl_pol, scl_ph) = match config.clock_mode {
            ClockMode::Mode0 => (false, true),
            ClockMode::Mode1 => (false, false),
            ClockMode::Mode2 => (true, true),
            ClockMode::Mode3 => (true, false),
        };

        pac::DBI.config().write(|w| {
            w.set_en(false);
            w.set_sel(hw_mode);
            w.set_cmd_en(true);
            w.set_dat_en(false);
            w.set_dat_wr(true);
            w.set_dat_tp(false);
            w.set_scl_pol(scl_pol);
            w.set_scl_ph(scl_ph);
            w.set_cont_en(false);
            w.set_dmy_en(false);
            w.set_cs_stretch(false);
        });

        pac::DBI.prd().write(|w| {
            w.set_prd_s(ph0);
            w.set_prd_i(ph1);
            w.set_prd_d_ph_0(ph0);
            w.set_prd_d_ph_1(ph1);
        });

        pac::DBI.pix_cnt().write(|w| w.set_pix_format(false)); // RGB565
        pac::DBI.fifo_config_0().write(|w| {
            w.set_dma_tx_en(false);
            w.set_fifo_yuv_mode(false);
            w.set_fifo_format(7); // RGB565 input
            w.set_tx_fifo_clr(true);
        });
        pac::DBI.fifo_config_1().write(|w| w.set_tx_fifo_th(4));
        mask_and_clear_dbi_int(false);

        Ok(Self {
            _peri: peri,
            scl_hz,
            _mode: PhantomData,
        })
    }

    /// Actual configured SCL frequency in Hz.
    #[inline]
    pub fn scl_hz(&self) -> u32 {
        self.scl_hz
    }

    fn prepare_cmd_data(&mut self, cmd: u8, data_len: usize) {
        pac::DBI.config().modify(|w| {
            w.set_en(false);
            w.set_cmd_en(true);
            w.set_dat_tp(false); // normal bytes
            w.set_dat_wr(true);
            if data_len > 0 {
                w.set_dat_en(true);
                w.set_dat_bc((data_len - 1) as u8);
            } else {
                w.set_dat_en(false);
            }
        });
        pac::DBI.cmd().write(|w| w.set_cmd(cmd));
        pac::DBI
            .fifo_config_0()
            .modify(|w| w.set_tx_fifo_clr(true));
        mask_and_clear_dbi_int(data_len > 32);
    }

    fn prepare_cmd_pixels_rgb565(&mut self, cmd: u8, pixel_count: usize) {
        pac::DBI.config().modify(|w| {
            w.set_en(false);
            w.set_cmd_en(true);
            w.set_dat_en(true);
            w.set_dat_tp(true); // pixel stream
            w.set_dat_wr(true);
        });
        pac::DBI.cmd().write(|w| w.set_cmd(cmd));
        pac::DBI.pix_cnt().write(|w| {
            w.set_pix_format(false); // RGB565
            w.set_pix_cnt((pixel_count - 1) as u32);
        });
        pac::DBI
            .fifo_config_0()
            .modify(|w| w.set_tx_fifo_clr(true));
        mask_and_clear_dbi_int(pixel_count > 16);
    }

    /// Blocking send of an 8-bit command followed by `0..=256` data bytes.
    pub fn blocking_write_cmd_data(&mut self, cmd: u8, data: &[u8]) -> Result<(), Error> {
        if data.len() > MAX_CMD_DATA_BYTES {
            return Err(Error::DataTooLong);
        }
        let total_words = data.len().div_ceil(4);
        let mut word_idx = 0usize;

        self.prepare_cmd_data(cmd, data.len());
        while word_idx < total_words && pac::DBI.fifo_config_1().read().tx_fifo_cnt() > 0 {
            pac::DBI
                .fifo_wdata()
                .write_value(pack_bytes_word(data, word_idx * 4));
            word_idx += 1;
        }
        pac::DBI.config().modify(|w| w.set_en(true));

        while word_idx < total_words {
            while pac::DBI.fifo_config_1().read().tx_fifo_cnt() == 0 {
                core::hint::spin_loop();
            }
            pac::DBI
                .fifo_wdata()
                .write_value(pack_bytes_word(data, word_idx * 4));
            word_idx += 1;
        }
        while !pac::DBI.int_sts().read().end_int() {
            core::hint::spin_loop();
        }
        pac::DBI.config().modify(|w| w.set_en(false));
        mask_and_clear_dbi_int(false);
        Ok(())
    }

    /// Blocking send of an 8-bit command followed by RGB565 pixel data.
    pub fn blocking_write_cmd_pixels_rgb565(
        &mut self,
        cmd: u8,
        pixels: &[u16],
    ) -> Result<(), Error> {
        if pixels.is_empty() || pixels.len() > MAX_PIXELS {
            return Err(Error::InvalidPixelCount);
        }
        let total_words = pixels.len().div_ceil(2);
        let mut word_idx = 0usize;

        self.prepare_cmd_pixels_rgb565(cmd, pixels.len());
        while word_idx < total_words && pac::DBI.fifo_config_1().read().tx_fifo_cnt() > 0 {
            pac::DBI
                .fifo_wdata()
                .write_value(pack_rgb565_word(pixels, word_idx * 2));
            word_idx += 1;
        }
        pac::DBI.config().modify(|w| w.set_en(true));

        while word_idx < total_words {
            while pac::DBI.fifo_config_1().read().tx_fifo_cnt() == 0 {
                core::hint::spin_loop();
            }
            pac::DBI
                .fifo_wdata()
                .write_value(pack_rgb565_word(pixels, word_idx * 2));
            word_idx += 1;
        }
        while !pac::DBI.int_sts().read().end_int() {
            core::hint::spin_loop();
        }
        pac::DBI.config().modify(|w| w.set_en(false));
        mask_and_clear_dbi_int(false);
        Ok(())
    }
}

impl<M: Mode> Drop for Dbi<'_, M> {
    fn drop(&mut self) {
        if M::IS_ASYNC {
            crate::rt::disable_irq(DbiIrq::IRQ);
        }
        pac::DBI.config().modify(|w| w.set_en(false));
        mask_and_clear_dbi_int(false);
        pac::GLB.dbi_cfg0().modify(|w| w.set_clk_en(false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_dividers_compute_exact_1mhz_and_reject_invalid() {
        let (glb, ph0, ph1, actual) = clock_dividers(40_000_000, 1_000_000).unwrap();
        assert_eq!(glb, 0);
        assert_eq!((ph0, ph1), (19, 19));
        assert_eq!(actual, 1_000_000);

        assert_eq!(clock_dividers(40_000_000, 0), Err(ConfigError::ClockOutOfRange));
        assert_eq!(
            clock_dividers(40_000_000, 30_000_000),
            Err(ConfigError::ClockOutOfRange)
        );
    }
}
