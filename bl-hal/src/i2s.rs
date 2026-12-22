//! Inter-IC Sound (I2S) digital audio driver for BL616/BL618.
//!
//! Hardware notes (ref: `bouffalo_sdk` `bflb_i2s.c`, `i2s_reg.h`, `bl616_glb.c`):
//! - Base address `0x2000_AB00`, CLIC IRQ `I2S` (56), AHB gate `GLB.cgen_cfg1.i2s` (bit 27).
//! - Clocked from `AUPLL` (`24.576 MHz`) divided by `GLB.i2s_cfg0.ref_clk_div + 1`
//!   (default `div = 1` -> `12.288 MHz` reference clock), then divided by
//!   `bclk_config.div_l + bclk_config.div_h + 2` in master mode.
//! - Modulo-4 GPIO pin mapping enforced at compile time via [`I2sBclkPin`], [`I2sFsPin`],
//!   [`I2sDiPin`], and [`I2sDoPin`] (BL618 datasheet Table 3.1):
//!   `pin % 4 == 0 => BCLK`, `1 => FS`, `2 => DI`, `3 => DO`.

use core::future::poll_fn;
use core::marker::PhantomData;
use core::task::Poll;

use embassy_hal_internal::Peri;
use embassy_sync::waitqueue::AtomicWaker;

use crate::gpio::Pin;
use crate::interrupt::typelevel::{Binding, Handler, I2S as I2sIrq, Interrupt};
use crate::mode::{Async, Blocking, Mode};
use crate::pac;
use crate::pac::glb::vals::GpioFunc;
use crate::pac::i2s::vals::{I2sFormat, SlotWidth};
use crate::peripherals::I2S;

static WAKER: AtomicWaker = AtomicWaker::new();

pub(crate) trait SealedI2sBclkPin: Pin {}
pub(crate) trait SealedI2sFsPin: Pin {}
pub(crate) trait SealedI2sDoPin: Pin {}
pub(crate) trait SealedI2sDiPin: Pin {}

/// GPIO pin routable to `I2S_BCLK` (`pin % 4 == 0`).
#[allow(private_bounds)]
pub trait I2sBclkPin: SealedI2sBclkPin {}

/// GPIO pin routable to `I2S_FS` (`pin % 4 == 1`).
#[allow(private_bounds)]
pub trait I2sFsPin: SealedI2sFsPin {}

/// GPIO pin routable to `I2S_DI` (`pin % 4 == 2`).
#[allow(private_bounds)]
pub trait I2sDiPin: SealedI2sDiPin {}

/// GPIO pin routable to `I2S_DO` (`pin % 4 == 3`).
#[allow(private_bounds)]
pub trait I2sDoPin: SealedI2sDoPin {}

/// I2S bus role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Bus master generating `BCLK` and `FS` at the target `bclk_freq_hz`.
    Master { bclk_freq_hz: u32 },
    /// Bus slave clocked by external `BCLK` and `FS`.
    Slave,
}

impl Default for Role {
    fn default() -> Self {
        Self::Master {
            bclk_freq_hz: 512_000, // 16 kHz * 16-bit * 2 ch
        }
    }
}

/// I2S serial data framing format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Format {
    /// Standard Philips I2S (left-justified with 1-BCLK FS offset).
    #[default]
    Philips,
    /// Left-justified (0-BCLK FS offset).
    LeftJustified,
    /// Right-justified.
    RightJustified,
    /// DSP / PCM mode with 1-BCLK short frame sync.
    DspShortSync,
    /// DSP / PCM mode with long frame sync.
    DspLongSync,
}

/// Number of audio channels per frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Channels {
    Mono,
    #[default]
    Stereo,
    /// 3-channel TDM (DSP mode only, frame_width == data_width).
    Ch3,
    /// 4-channel TDM (DSP mode only, frame_width == data_width).
    Ch4,
    /// 6-channel TDM (DSP mode only, frame_width == data_width).
    Ch6,
}

/// Slot / sample width.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum WordWidth {
    Bits8 = 0,
    #[default]
    Bits16 = 1,
    Bits24 = 2,
    Bits32 = 3,
}

impl WordWidth {
    #[inline]
    const fn to_pac(self) -> SlotWidth {
        match self {
            Self::Bits8 => SlotWidth::BITS8,
            Self::Bits16 => SlotWidth::BITS16,
            Self::Bits24 => SlotWidth::BITS24,
            Self::Bits32 => SlotWidth::BITS32,
        }
    }
}

/// I2S configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    pub role: Role,
    pub format: Format,
    pub channels: Channels,
    pub frame_width: WordWidth,
    pub data_width: WordWidth,
    /// Optional explicit FS offset in BCLK cycles (overrides `Format::Philips` default of 1).
    pub fs_offset_cycles: Option<u8>,
    /// Merge L/R 8-bit or 16-bit samples into a single 32-bit FIFO word.
    pub lr_merge: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            role: Role::default(),
            format: Format::Philips,
            channels: Channels::Stereo,
            frame_width: WordWidth::Bits16,
            data_width: WordWidth::Bits16,
            fs_offset_cycles: None,
            lr_merge: false,
        }
    }
}

/// I2S configuration validation error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    /// Requested `bclk_freq_hz` is zero or outside the 12-bit divider range.
    InvalidBclkFreq,
    /// Active system `XCLK` is not supported by the Audio PLL table.
    UnsupportedXclk,
    /// Another active audio peripheral (e.g. `Audac` at 22.05/44.1 kHz) holds `AUPLL` at a different rate.
    AudioPllConflict,
    /// 3/4/6-channel TDM requires DSP format and `frame_width == data_width`.
    InvalidChannelFormat,
    /// `data_width` exceeds `frame_width`.
    DataWiderThanFrame,
    /// `lr_merge` is only supported for 8-bit or 16-bit data widths.
    InvalidLrMergeWidth,
    /// `fs_offset_cycles` exceeds the 5-bit register field (`0..=32`).
    InvalidFsOffset,
}

/// I2S transfer error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// TX and RX slices have different lengths in full-duplex transfer.
    LengthMismatch,
    /// Hardware TX or RX FIFO overflow/underflow occurred.
    FifoError,
}

/// Compute `(div_l, div_h)` 12-bit half-period dividers for `bclk_freq_hz` from `ref_clk_hz`.
///
/// Ref: `bflb_i2s.c:87-99`: `total = round(ref_clk / bclk) - 2`, split across `div_l` and `div_h`.
pub const fn bclk_dividers(ref_clk_hz: u32, bclk_freq_hz: u32) -> Result<(u16, u16), ConfigError> {
    if bclk_freq_hz == 0 || ref_clk_hz == 0 || bclk_freq_hz > ref_clk_hz / 2 {
        return Err(ConfigError::InvalidBclkFreq);
    }
    let ratio = (ref_clk_hz as u64 * 2 + bclk_freq_hz as u64) / (bclk_freq_hz as u64 * 2);
    let total = ratio.saturating_sub(2);
    let div_l = total / 2;
    let div_h = total - div_l;
    if div_l > 0x0FFF || div_h > 0x0FFF {
        return Err(ConfigError::InvalidBclkFreq);
    }
    Ok((div_l as u16, div_h as u16))
}

/// Interrupt handler for [`I2s`] in [`Async`] mode, bound to `I2S` (IRQ 56).
pub struct InterruptHandler;

impl Handler<I2sIrq> for InterruptHandler {
    unsafe fn on_interrupt() {
        pac::I2S.int_sts().modify(|w| {
            w.set_txf_mask(true);
            w.set_rxf_mask(true);
            w.set_fer_mask(true);
        });
        WAKER.wake();
    }
}

fn mask_all_i2s_ints() {
    critical_section::with(|_| {
        pac::I2S.int_sts().modify(|w| {
            w.set_txf_mask(true);
            w.set_rxf_mask(true);
            w.set_fer_mask(true);
        });
    });
}

fn stop_i2s_hw() {
    mask_all_i2s_ints();
    pac::I2S.config().modify(|w| {
        w.set_m_en(false);
        w.set_s_en(false);
        w.set_txd_en(false);
        w.set_rxd_en(false);
    });
}

struct StreamDropGuard {
    active: bool,
}

impl StreamDropGuard {
    fn new() -> Self {
        Self { active: true }
    }

    fn defuse(mut self) {
        self.active = false;
    }
}

impl Drop for StreamDropGuard {
    fn drop(&mut self) {
        if self.active {
            stop_i2s_hw();
        }
    }
}

/// Inter-IC Sound (I2S) driver.
pub struct I2s<'d, M: Mode> {
    _peri: Peri<'d, I2S>,
    _audio_pll: crate::clocks::AudioPllLease,
    role: Role,
    ref_clk_hz: u32,
    bclk_hz: Option<u32>,
    _mode: PhantomData<M>,
}

impl<'d> I2s<'d, Blocking> {
    /// Create a blocking full-duplex I2S driver with compile-time verified modulo-4 pins.
    pub fn new_blocking(
        peri: Peri<'d, I2S>,
        bclk: Peri<'d, impl I2sBclkPin>,
        fs: Peri<'d, impl I2sFsPin>,
        dout: Peri<'d, impl I2sDoPin>,
        din: Peri<'d, impl I2sDiPin>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        Self::new_inner(peri, bclk.pin(), fs.pin(), dout.pin(), din.pin(), config)
    }
}

impl<'d> I2s<'d, Async> {
    /// Create an interrupt-driven async full-duplex I2S driver bound to `I2S` (IRQ 56).
    pub fn new(
        peri: Peri<'d, I2S>,
        bclk: Peri<'d, impl I2sBclkPin>,
        fs: Peri<'d, impl I2sFsPin>,
        dout: Peri<'d, impl I2sDoPin>,
        din: Peri<'d, impl I2sDiPin>,
        _irq: impl Binding<I2sIrq, InterruptHandler>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        let this = Self::new_inner(peri, bclk.pin(), fs.pin(), dout.pin(), din.pin(), config)?;
        unsafe { I2sIrq::enable() };
        Ok(this)
    }

    /// Asynchronously write FIFO words to the I2S transmitter (wakes on `I2S` TXF IRQ).
    pub async fn write(&mut self, tx: &[u32]) -> Result<(), Error> {
        if tx.is_empty() {
            return Ok(());
        }
        self.clear_fifos();
        let mut idx = self.prefill_tx(tx);
        self.enable_stream(true, false);
        let guard = StreamDropGuard::new();

        while idx < tx.len() {
            poll_fn(|cx| {
                WAKER.register(cx.waker());
                while idx < tx.len() && pac::I2S.fifo_config_1().read().tx_fifo_cnt() > 0 {
                    pac::I2S.fifo_wdata().write_value(tx[idx]);
                    idx += 1;
                }
                if idx >= tx.len() {
                    return Poll::Ready(());
                }
                critical_section::with(|_| {
                    pac::I2S.int_sts().modify(|w| w.set_txf_mask(false));
                });
                if pac::I2S.fifo_config_1().read().tx_fifo_cnt() > 0 {
                    mask_all_i2s_ints();
                    while idx < tx.len() && pac::I2S.fifo_config_1().read().tx_fifo_cnt() > 0 {
                        pac::I2S.fifo_wdata().write_value(tx[idx]);
                        idx += 1;
                    }
                    if idx >= tx.len() {
                        return Poll::Ready(());
                    }
                    critical_section::with(|_| {
                        pac::I2S.int_sts().modify(|w| w.set_txf_mask(false));
                    });
                }
                Poll::Pending
            })
            .await;
        }

        // Wait for TX FIFO to drain completely (16 empty slots).
        poll_fn(|cx| {
            WAKER.register(cx.waker());
            if pac::I2S.fifo_config_1().read().tx_fifo_cnt() >= 16 {
                return Poll::Ready(());
            }
            critical_section::with(|_| {
                pac::I2S.int_sts().modify(|w| w.set_txf_mask(false));
            });
            if pac::I2S.fifo_config_1().read().tx_fifo_cnt() >= 16 {
                mask_all_i2s_ints();
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;

        self.stop_stream();
        guard.defuse();
        Ok(())
    }

    /// Asynchronously perform a full-duplex I2S transfer of equal-length TX and RX slices.
    pub async fn transfer(&mut self, tx: &[u32], rx: &mut [u32]) -> Result<(), Error> {
        if tx.len() != rx.len() {
            return Err(Error::LengthMismatch);
        }
        if tx.is_empty() {
            return Ok(());
        }
        self.clear_fifos();
        let mut tx_idx = self.prefill_tx(tx);
        let mut rx_idx = 0usize;
        self.enable_stream(true, true);
        let guard = StreamDropGuard::new();

        let mut tx_underflow = false;
        while rx_idx < rx.len() {
            poll_fn(|cx| {
                WAKER.register(cx.waker());
                if tx_idx < tx.len() && pac::I2S.fifo_config_0().read().tx_fifo_underflow() {
                    tx_underflow = true;
                }
                while tx_idx < tx.len() && pac::I2S.fifo_config_1().read().tx_fifo_cnt() > 0 {
                    pac::I2S.fifo_wdata().write_value(tx[tx_idx]);
                    tx_idx += 1;
                }
                while rx_idx < rx.len() && pac::I2S.fifo_config_1().read().rx_fifo_cnt() > 0 {
                    rx[rx_idx] = pac::I2S.fifo_rdata().read();
                    rx_idx += 1;
                }
                if rx_idx >= rx.len() {
                    return Poll::Ready(());
                }
                critical_section::with(|_| {
                    pac::I2S.int_sts().modify(|w| {
                        w.set_txf_mask(tx_idx >= tx.len());
                        w.set_rxf_mask(false);
                    });
                });
                let f1 = pac::I2S.fifo_config_1().read();
                if f1.rx_fifo_cnt() > 0 || (tx_idx < tx.len() && f1.tx_fifo_cnt() > 0) {
                    mask_all_i2s_ints();
                    while tx_idx < tx.len() && pac::I2S.fifo_config_1().read().tx_fifo_cnt() > 0 {
                        pac::I2S.fifo_wdata().write_value(tx[tx_idx]);
                        tx_idx += 1;
                    }
                    while rx_idx < rx.len() && pac::I2S.fifo_config_1().read().rx_fifo_cnt() > 0 {
                        rx[rx_idx] = pac::I2S.fifo_rdata().read();
                        rx_idx += 1;
                    }
                    if rx_idx >= rx.len() {
                        return Poll::Ready(());
                    }
                    critical_section::with(|_| {
                        pac::I2S.int_sts().modify(|w| {
                            w.set_txf_mask(tx_idx >= tx.len());
                            w.set_rxf_mask(false);
                        });
                    });
                }
                Poll::Pending
            })
            .await;
        }

        let err = tx_underflow || pac::I2S.fifo_config_0().read().rx_fifo_overflow();
        self.stop_stream();
        guard.defuse();
        if err { Err(Error::FifoError) } else { Ok(()) }
    }
}

impl<'d, M: Mode> I2s<'d, M> {
    fn new_inner(
        peri: Peri<'d, I2S>,
        bclk: u8,
        fs: u8,
        dout: u8,
        din: u8,
        config: Config,
    ) -> Result<Self, ConfigError> {
        if (config.data_width as u8) > (config.frame_width as u8) {
            return Err(ConfigError::DataWiderThanFrame);
        }
        if config.lr_merge && !matches!(config.data_width, WordWidth::Bits8 | WordWidth::Bits16) {
            return Err(ConfigError::InvalidLrMergeWidth);
        }
        let is_dsp = matches!(config.format, Format::DspShortSync | Format::DspLongSync);
        if matches!(
            config.channels,
            Channels::Ch3 | Channels::Ch4 | Channels::Ch6
        ) && (!is_dsp || config.frame_width != config.data_width)
        {
            return Err(ConfigError::InvalidChannelFormat);
        }
        let fs_offset = match config.fs_offset_cycles {
            Some(c) if c > 32 => return Err(ConfigError::InvalidFsOffset),
            Some(c) => c,
            None => match config.format {
                Format::Philips => 1,
                _ => 0,
            },
        };

        // Power on AUPLL at 24.576 MHz and divide by 2 -> 12.288 MHz I2S reference clock.
        let audio_pll = crate::clocks::acquire_audio_pll(crate::clocks::AudioPllRate::Mhz491P52)
            .map_err(|e| match e {
                crate::clocks::AudioPllError::UnsupportedXclk => ConfigError::UnsupportedXclk,
                crate::clocks::AudioPllError::Conflict => ConfigError::AudioPllConflict,
            })?;
        const I2S_REF_DIV: u8 = 1; // /2 => 12.288 MHz
        let ref_clk_hz = audio_pll.out_hz() / (u32::from(I2S_REF_DIV) + 1);
        let (div_l, div_h, actual_bclk_hz) = match config.role {
            Role::Master { bclk_freq_hz } => {
                let (l, h) = bclk_dividers(ref_clk_hz, bclk_freq_hz)?;
                (l, h, Some(ref_clk_hz / (u32::from(l) + u32::from(h) + 2)))
            }
            Role::Slave => (0, 0, None),
        };

        // Enable AHB clock gate and I2S reference clock.
        pac::GLB.cgen_cfg1().modify(|w| w.set_i2s(true));
        pac::GLB.i2s_cfg0().modify(|w| {
            w.set_ref_clk_div(I2S_REF_DIV);
            w.set_di_ref_clk_sel(false);
            w.set_do_ref_clk_sel(false);
            w.set_ref_clk_en(true);
        });

        for pin in [bclk, fs, dout, din] {
            crate::gpio::configure_pad_with_drive(
                pin,
                GpioFunc::I2S,
                crate::gpio::Pull::None,
                crate::gpio::PadDirection::Alternate,
                1,
            );
        }

        let hw_fmt = match config.format {
            Format::Philips | Format::LeftJustified => I2sFormat::LEFT_JUSTIFIED,
            Format::RightJustified => I2sFormat::RIGHT_JUSTIFIED,
            Format::DspShortSync | Format::DspLongSync => I2sFormat::DSP,
        };
        let (mono, fs_ch_cnt) = match config.channels {
            Channels::Mono => (true, 0u8),
            Channels::Stereo => (false, 0u8),
            Channels::Ch3 => (false, 1u8),
            Channels::Ch4 => (false, 2u8),
            Channels::Ch6 => (false, 3u8),
        };

        pac::I2S.config().write(|w| {
            w.set_m_en(false);
            w.set_s_en(false);
            w.set_txd_en(false);
            w.set_rxd_en(false);
            w.set_mono_mode(mono);
            w.set_mute_mode(false);
            w.set_fs_1t_mode(matches!(config.format, Format::DspShortSync));
            w.set_fs_ch_cnt(fs_ch_cnt);
            w.set_frame_size(config.frame_width.to_pac());
            w.set_data_size(config.data_width.to_pac());
            w.set_i2s_mode(hw_fmt);
            w.set_endian(false); // MSB first
            w.set_mono_rx_ch(false);
            w.set_ofs_en(fs_offset > 0);
            w.set_ofs_cnt(fs_offset.saturating_sub(1));
        });

        pac::I2S.bclk_config().write(|w| {
            w.set_div_l(div_l);
            w.set_div_h(div_h);
        });

        pac::I2S.fifo_config_1().write(|w| {
            w.set_tx_fifo_th(8);
            w.set_rx_fifo_th(0);
        });
        pac::I2S.fifo_config_0().write(|w| {
            w.set_dma_tx_en(false);
            w.set_dma_rx_en(false);
            w.set_fifo_lr_merge(config.lr_merge);
            w.set_fifo_lr_exchg(false);
            w.set_fifo_24b_lj(false);
            w.set_tx_fifo_clr(true);
            w.set_rx_fifo_clr(true);
        });

        // Per bflb_i2s.c:414, Philips I2S is left-justified + 1-cycle FS offset + inverted FS.
        pac::I2S.io_config().write(|w| {
            w.set_fs_inv(matches!(config.format, Format::Philips));
        });
        pac::I2S.int_sts().write(|w| {
            w.set_txf_mask(true);
            w.set_rxf_mask(true);
            w.set_fer_mask(true);
            w.set_txf_en(true);
            w.set_rxf_en(true);
            w.set_fer_en(false);
        });

        Ok(Self {
            _peri: peri,
            _audio_pll: audio_pll,
            role: config.role,
            ref_clk_hz,
            bclk_hz: actual_bclk_hz,
            _mode: PhantomData,
        })
    }

    /// Reference clock driving the I2S peripheral in Hz (`12_288_000` Hz).
    #[inline]
    pub fn ref_clock_hz(&self) -> u32 {
        self.ref_clk_hz
    }

    /// Actual master BCLK frequency in Hz (`None` in [`Role::Slave`] mode).
    #[inline]
    pub fn bclk_hz(&self) -> Option<u32> {
        self.bclk_hz
    }

    fn clear_fifos(&mut self) {
        pac::I2S.fifo_config_0().modify(|w| {
            w.set_tx_fifo_clr(true);
            w.set_rx_fifo_clr(true);
        });
    }

    fn prefill_tx(&mut self, tx: &[u32]) -> usize {
        let mut idx = 0usize;
        while idx < tx.len() && pac::I2S.fifo_config_1().read().tx_fifo_cnt() > 0 {
            pac::I2S.fifo_wdata().write_value(tx[idx]);
            idx += 1;
        }
        idx
    }

    fn enable_stream(&mut self, tx_en: bool, rx_en: bool) {
        pac::I2S.config().modify(|w| {
            w.set_txd_en(tx_en);
            w.set_rxd_en(rx_en);
            match self.role {
                Role::Master { .. } => {
                    w.set_m_en(true);
                    w.set_s_en(false);
                }
                Role::Slave => {
                    w.set_m_en(false);
                    w.set_s_en(true);
                }
            }
        });
    }

    fn stop_stream(&mut self) {
        stop_i2s_hw();
    }

    /// Blocking write of FIFO words to the I2S transmitter.
    pub fn blocking_write(&mut self, tx: &[u32]) -> Result<(), Error> {
        if tx.is_empty() {
            return Ok(());
        }
        self.clear_fifos();
        let start = self.prefill_tx(tx);
        self.enable_stream(true, false);
        for &word in &tx[start..] {
            while pac::I2S.fifo_config_1().read().tx_fifo_cnt() == 0 {
                core::hint::spin_loop();
            }
            pac::I2S.fifo_wdata().write_value(word);
        }
        while pac::I2S.fifo_config_1().read().tx_fifo_cnt() < 16 {
            core::hint::spin_loop();
        }
        self.stop_stream();
        Ok(())
    }

    /// Blocking full-duplex transfer of equal-length TX and RX word slices.
    pub fn blocking_transfer(&mut self, tx: &[u32], rx: &mut [u32]) -> Result<(), Error> {
        if tx.len() != rx.len() {
            return Err(Error::LengthMismatch);
        }
        if tx.is_empty() {
            return Ok(());
        }
        self.clear_fifos();
        let mut tx_idx = self.prefill_tx(tx);
        let mut rx_idx = 0usize;
        self.enable_stream(true, true);
        let mut tx_underflow = false;
        while rx_idx < rx.len() {
            if tx_idx < tx.len() && pac::I2S.fifo_config_0().read().tx_fifo_underflow() {
                tx_underflow = true;
            }
            while tx_idx < tx.len() && pac::I2S.fifo_config_1().read().tx_fifo_cnt() > 0 {
                pac::I2S.fifo_wdata().write_value(tx[tx_idx]);
                tx_idx += 1;
            }
            while rx_idx < rx.len() && pac::I2S.fifo_config_1().read().rx_fifo_cnt() > 0 {
                rx[rx_idx] = pac::I2S.fifo_rdata().read();
                rx_idx += 1;
            }
        }
        let err = tx_underflow || pac::I2S.fifo_config_0().read().rx_fifo_overflow();
        self.stop_stream();
        if err { Err(Error::FifoError) } else { Ok(()) }
    }
}

impl<M: Mode> Drop for I2s<'_, M> {
    fn drop(&mut self) {
        if M::IS_ASYNC {
            I2sIrq::disable();
        }
        self.stop_stream();
        pac::GLB.i2s_cfg0().modify(|w| w.set_ref_clk_en(false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bclk_dividers_for_standard_audio_rates() {
        // 12.288 MHz / 1.536 MHz (48 kHz 16-bit stereo) = 8 => total=6 => (3, 3)
        assert_eq!(bclk_dividers(12_288_000, 1_536_000), Ok((3, 3)));
        // 12.288 MHz / 512 kHz (16 kHz 16-bit stereo) = 24 => total=22 => (11, 11)
        assert_eq!(bclk_dividers(12_288_000, 512_000), Ok((11, 11)));
        assert_eq!(
            bclk_dividers(12_288_000, 0),
            Err(ConfigError::InvalidBclkFreq)
        );
        assert_eq!(
            bclk_dividers(12_288_000, 10_000_000),
            Err(ConfigError::InvalidBclkFreq)
        );
    }
}
