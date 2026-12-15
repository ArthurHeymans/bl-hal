//! Audio ADC / PDM microphone (AUADC) driver for BL616/BL618.
//!
//! Hardware notes (ref: `bouffalo_sdk` `bflb_auadc.c`, `auadc_reg.h`, `board_gpio.c`):
//! - Base address `0x2000_AC00`, CLIC IRQ `AUPDM` (38), AHB gate `GLB.cgen_cfg2.audio`.
//! - Clocked from shared `AUPLL` (`24.576 MHz` for 8/16/24/32/48 kHz; `22.5792 MHz` for
//!   22.05/44.1 kHz) via [`crate::clocks::acquire_audio_pll`].
//! - Supports:
//!   - **PDM digital microphone** (`GpioFunc::PDM = 4`, `drv = 2`): `PDM_CLK_O` (`P20`/`P26`) +
//!     `PDM_0_IN` (`P21`/`P25`), via [`Auadc::new_pdm`] / [`Auadc::new_blocking_pdm`].
//!   - **Analog microphone** (single-ended or differential PGA + SDM) on verified analog audio
//!     pins (`P20` CH0, `P27` CH4, `P30` CH7), via [`Auadc::new_analog_single`],
//!     [`Auadc::new_analog_diff`], and their blocking counterparts.

use core::future::poll_fn;
use core::marker::PhantomData;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::Poll;

use embassy_hal_internal::Peri;
use embassy_sync::waitqueue::AtomicWaker;

use crate::gpio::Pin;
use crate::interrupt::typelevel::{AUPDM, Binding, Handler, Interrupt};
use crate::mode::{Async, Blocking, Mode};
use crate::pac;
use crate::pac::glb::vals::GpioFunc;
use crate::peripherals::AUADC;

static WAKER: AtomicWaker = AtomicWaker::new();
static OVERFLOW_LATCHED: AtomicBool = AtomicBool::new(false);

pub(crate) trait SealedPdmClkPin {}
pub(crate) trait SealedPdmDataPin {}
pub(crate) trait SealedAnalogPin {
    const CHANNEL: u8;
}

/// Pin supporting `PDM_CLK_O` (`P20`, `P26`).
#[allow(private_bounds)]
pub trait PdmClkPin: Pin + SealedPdmClkPin + 'static {}

/// Pin supporting `PDM_0_IN` (`P21`, `P25`).
#[allow(private_bounds)]
pub trait PdmDataPin: Pin + SealedPdmDataPin + 'static {}

/// Pin wired to a verified AUADC analog input channel (`P20`=CH0, `P27`=CH4, `P30`=CH7).
#[allow(private_bounds)]
pub trait AnalogPin: Pin + SealedAnalogPin + 'static {}

pub(crate) trait SealedInputMode {
    const IS_ANALOG: bool;
}

/// Typestate marker for [`Auadc`] physical input path ([`Analog`] vs [`Pdm`]).
#[allow(private_bounds)]
pub trait InputMode: SealedInputMode {}

/// Analog microphone input path (PGA + SDM).
pub struct Analog;
/// Digital PDM microphone input path.
pub struct Pdm;

impl SealedInputMode for Analog {
    const IS_ANALOG: bool = true;
}
impl InputMode for Analog {}

impl SealedInputMode for Pdm {
    const IS_ANALOG: bool = false;
}
impl InputMode for Pdm {}

/// AUADC sample rate (`24.576 MHz` `AUPLL` for 8/16/24/32/48 kHz; `22.5792 MHz` for 22.05/44.1 kHz).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SampleRate {
    Hz8000,
    #[default]
    Hz16000,
    Hz22050,
    Hz24000,
    Hz32000,
    Hz44100,
    Hz48000,
}

impl SampleRate {
    /// Sample rate in Hz.
    #[inline]
    pub const fn hz(self) -> u32 {
        match self {
            Self::Hz8000 => 8_000,
            Self::Hz16000 => 16_000,
            Self::Hz22050 => 22_050,
            Self::Hz24000 => 24_000,
            Self::Hz32000 => 32_000,
            Self::Hz44100 => 44_100,
            Self::Hz48000 => 48_000,
        }
    }

    #[inline]
    const fn hw_rate(self) -> u8 {
        match self {
            Self::Hz8000 => 0,
            Self::Hz16000 => 1,
            Self::Hz22050 | Self::Hz24000 => 2,
            Self::Hz32000 => 3,
            Self::Hz44100 | Self::Hz48000 => 4,
        }
    }

    #[inline]
    const fn pll_rate(self) -> crate::clocks::AudioPllRate {
        match self {
            Self::Hz22050 | Self::Hz44100 => crate::clocks::AudioPllRate::Mhz451P58,
            _ => crate::clocks::AudioPllRate::Mhz491P52,
        }
    }
}

/// Left/right PDM microphone channel select.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum PdmChannel {
    #[default]
    Left = 0,
    Right = 1,
}

/// Analog PGA input coupling mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Coupling {
    /// AC-coupled microphone input.
    #[default]
    Ac,
    /// DC-coupled input (enables integrator/bias tuning per `bflb_auadc_adc_init`).
    Dc,
}

/// Analog PGA gain (`6 dB ..= 42 dB` in `3 dB` hardware steps).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum PgaGain {
    Db6 = 2,
    Db9 = 3,
    Db12 = 4,
    Db15 = 5,
    Db18 = 6,
    Db21 = 7,
    #[default]
    Db24 = 8,
    Db27 = 9,
    Db30 = 10,
    Db33 = 11,
    Db36 = 12,
    Db39 = 13,
    Db42 = 14,
}

impl PgaGain {
    /// Gain in dB (`6..=42`).
    #[inline]
    pub const fn db(self) -> u8 {
        (self as u8) * 3
    }
}

/// AUADC capture configuration (16-bit signed PCM stream).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    pub sample_rate: SampleRate,
    /// RX FIFO available interrupt threshold (`0..=7`, default `3` per SDK `IS_AUADC_ADC_THRESHOLD`).
    pub fifo_threshold: u8,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            sample_rate: SampleRate::Hz16000,
            fifo_threshold: 3,
        }
    }
}

/// AUADC configuration error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    /// Active system `XCLK` is not supported by the Audio PLL table.
    UnsupportedXclk,
    /// Another active audio peripheral holds `AUPLL` at a different rate family.
    AudioPllConflict,
    /// `fifo_threshold` exceeds the hardware safe range (`0..=7`).
    InvalidFifoThreshold,
}

/// AUADC capture error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// RX FIFO overflowed while capturing samples.
    FifoOverflow,
}

/// Convert signed volume in 0.5 dB steps (`-191..=36` -> `-95.5 dB .. +18.0 dB`) to the
/// hardware 9-bit two's-complement register field.
#[inline]
const fn volume_half_db_to_reg(half_db: i16) -> u16 {
    let clamped = if half_db < -191 {
        -191
    } else if half_db > 36 {
        36
    } else {
        half_db
    };
    (clamped as u16) & 0x1FF
}

/// Interrupt handler for [`Auadc`] in [`Async`] mode, bound to `AUPDM` (IRQ 38).
pub struct InterruptHandler;

impl Handler<AUPDM> for InterruptHandler {
    unsafe fn on_interrupt() {
        let st = pac::AUADC.rx_fifo_status().read();
        if st.rxo_int() {
            OVERFLOW_LATCHED.store(true, Ordering::Release);
        }
        pac::AUADC.rx_fifo_ctrl().modify(|w| {
            w.set_rxa_int_en(false);
            w.set_rxo_int_en(false);
            w.set_rxu_int_en(false);
        });
        WAKER.wake();
    }
}

fn stop_auadc_hw() {
    critical_section::with(|_| {
        pac::AUADC.rx_fifo_ctrl().modify(|w| {
            w.set_rxa_int_en(false);
            w.set_rxo_int_en(false);
            w.set_rxu_int_en(false);
            w.set_rx_ch_en(false);
        });
    });
}

struct RecordDropGuard {
    active: bool,
}

impl RecordDropGuard {
    fn new() -> Self {
        Self { active: true }
    }

    fn defuse(mut self) {
        self.active = false;
    }
}

impl Drop for RecordDropGuard {
    fn drop(&mut self) {
        if self.active {
            stop_auadc_hw();
        }
    }
}

#[derive(Clone, Copy)]
enum InputSpec {
    Pdm {
        clk_pin: u8,
        data_pin: u8,
        channel: PdmChannel,
    },
    AnalogSingle {
        pos_pin: u8,
        pos_ch: u8,
        coupling: Coupling,
        pga_gain: PgaGain,
    },
    AnalogDiff {
        pos_pin: u8,
        neg_pin: u8,
        pos_ch: u8,
        neg_ch: u8,
        coupling: Coupling,
        pga_gain: PgaGain,
    },
}

/// Audio ADC / PDM microphone (AUADC) driver.
pub struct Auadc<'d, M: Mode, I: InputMode = Analog> {
    _peri: Peri<'d, AUADC>,
    _audio_pll: crate::clocks::AudioPllLease,
    sample_rate: SampleRate,
    _mode: PhantomData<(M, I)>,
}

impl<'d> Auadc<'d, Blocking, Pdm> {
    /// Create a blocking PDM digital microphone driver on compile-time verified PDM pins.
    pub fn new_blocking_pdm(
        peri: Peri<'d, AUADC>,
        clk: Peri<'d, impl PdmClkPin>,
        data: Peri<'d, impl PdmDataPin>,
        channel: PdmChannel,
        config: Config,
    ) -> Result<Self, ConfigError> {
        Self::new_inner(
            peri,
            InputSpec::Pdm {
                clk_pin: clk.pin_number(),
                data_pin: data.pin_number(),
                channel,
            },
            config,
        )
    }
}

impl<'d> Auadc<'d, Blocking, Analog> {
    /// Create a blocking single-ended analog microphone driver.
    pub fn new_blocking_analog_single<P: AnalogPin>(
        peri: Peri<'d, AUADC>,
        pin: Peri<'d, P>,
        coupling: Coupling,
        pga_gain: PgaGain,
        config: Config,
    ) -> Result<Self, ConfigError> {
        Self::new_inner(
            peri,
            InputSpec::AnalogSingle {
                pos_pin: pin.pin_number(),
                pos_ch: P::CHANNEL,
                coupling,
                pga_gain,
            },
            config,
        )
    }

    /// Create a blocking differential analog microphone driver.
    pub fn new_blocking_analog_diff<P: AnalogPin, N: AnalogPin>(
        peri: Peri<'d, AUADC>,
        pos: Peri<'d, P>,
        neg: Peri<'d, N>,
        coupling: Coupling,
        pga_gain: PgaGain,
        config: Config,
    ) -> Result<Self, ConfigError> {
        Self::new_inner(
            peri,
            InputSpec::AnalogDiff {
                pos_pin: pos.pin_number(),
                neg_pin: neg.pin_number(),
                pos_ch: P::CHANNEL,
                neg_ch: N::CHANNEL,
                coupling,
                pga_gain,
            },
            config,
        )
    }
}

impl<'d, I: InputMode> Auadc<'d, Blocking, I> {
    /// Synchronously capture signed 16-bit PCM samples into `buf`.
    ///
    /// Bails out immediately with [`Error::FifoOverflow`] if the hardware RX FIFO overflows.
    pub fn read_i16_blocking(&mut self, buf: &mut [i16]) -> Result<(), Error> {
        if buf.is_empty() {
            return Ok(());
        }
        self.flush_and_start();
        let guard = RecordDropGuard::new();

        for slot in buf.iter_mut() {
            loop {
                let st = pac::AUADC.rx_fifo_status().read();
                if st.rxo_int() {
                    self.stop();
                    guard.defuse();
                    return Err(Error::FifoOverflow);
                }
                if st.rxa_cnt() > 0 {
                    *slot = pac::AUADC.rx_fifo_data().read() as i16;
                    break;
                }
                core::hint::spin_loop();
            }
        }

        self.stop();
        guard.defuse();
        Ok(())
    }
}

impl<'d> Auadc<'d, Async, Pdm> {
    /// Create an interrupt-driven async PDM digital microphone driver bound to `AUPDM` (IRQ 38).
    pub fn new_pdm(
        peri: Peri<'d, AUADC>,
        clk: Peri<'d, impl PdmClkPin>,
        data: Peri<'d, impl PdmDataPin>,
        channel: PdmChannel,
        _irq: impl Binding<AUPDM, InterruptHandler>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        let this = Self::new_inner(
            peri,
            InputSpec::Pdm {
                clk_pin: clk.pin_number(),
                data_pin: data.pin_number(),
                channel,
            },
            config,
        )?;
        crate::rt::enable_irq(AUPDM::IRQ);
        Ok(this)
    }
}

impl<'d> Auadc<'d, Async, Analog> {
    /// Create an interrupt-driven async single-ended analog microphone driver.
    pub fn new_analog_single<P: AnalogPin>(
        peri: Peri<'d, AUADC>,
        pin: Peri<'d, P>,
        coupling: Coupling,
        pga_gain: PgaGain,
        _irq: impl Binding<AUPDM, InterruptHandler>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        let this = Self::new_inner(
            peri,
            InputSpec::AnalogSingle {
                pos_pin: pin.pin_number(),
                pos_ch: P::CHANNEL,
                coupling,
                pga_gain,
            },
            config,
        )?;
        crate::rt::enable_irq(AUPDM::IRQ);
        Ok(this)
    }

    /// Create an interrupt-driven async differential analog microphone driver.
    pub fn new_analog_diff<P: AnalogPin, N: AnalogPin>(
        peri: Peri<'d, AUADC>,
        pos: Peri<'d, P>,
        neg: Peri<'d, N>,
        coupling: Coupling,
        pga_gain: PgaGain,
        _irq: impl Binding<AUPDM, InterruptHandler>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        let this = Self::new_inner(
            peri,
            InputSpec::AnalogDiff {
                pos_pin: pos.pin_number(),
                neg_pin: neg.pin_number(),
                pos_ch: P::CHANNEL,
                neg_ch: N::CHANNEL,
                coupling,
                pga_gain,
            },
            config,
        )?;
        crate::rt::enable_irq(AUPDM::IRQ);
        Ok(this)
    }
}

impl<'d, I: InputMode> Auadc<'d, Async, I> {
    /// Asynchronously capture signed 16-bit PCM samples into `buf` (wakes on `AUPDM` RXA IRQ).
    ///
    /// Bails out immediately with [`Error::FifoOverflow`] if the hardware RX FIFO overflows.
    pub async fn read_i16(&mut self, buf: &mut [i16]) -> Result<(), Error> {
        if buf.is_empty() {
            return Ok(());
        }
        self.flush_and_start();
        let guard = RecordDropGuard::new();
        let mut idx = 0usize;

        while idx < buf.len() {
            let res = poll_fn(|cx| {
                WAKER.register(cx.waker());
                loop {
                    let st = pac::AUADC.rx_fifo_status().read();
                    if st.rxo_int() || OVERFLOW_LATCHED.load(Ordering::Acquire) {
                        return Poll::Ready(Err(Error::FifoOverflow));
                    }
                    if idx >= buf.len() || st.rxa_cnt() == 0 {
                        break;
                    }
                    buf[idx] = pac::AUADC.rx_fifo_data().read() as i16;
                    idx += 1;
                }
                if idx >= buf.len() {
                    return Poll::Ready(Ok(()));
                }
                critical_section::with(|_| {
                    pac::AUADC.rx_fifo_ctrl().modify(|w| {
                        w.set_rxa_int_en(true);
                        w.set_rxo_int_en(true);
                    });
                });
                let st = pac::AUADC.rx_fifo_status().read();
                if st.rxo_int() || OVERFLOW_LATCHED.load(Ordering::Acquire) {
                    critical_section::with(|_| {
                        pac::AUADC.rx_fifo_ctrl().modify(|w| {
                            w.set_rxa_int_en(false);
                            w.set_rxo_int_en(false);
                        });
                    });
                    return Poll::Ready(Err(Error::FifoOverflow));
                }
                if st.rxa_cnt() > 0 {
                    critical_section::with(|_| {
                        pac::AUADC.rx_fifo_ctrl().modify(|w| {
                            w.set_rxa_int_en(false);
                        });
                    });
                    Poll::Ready(Ok(()))
                } else {
                    Poll::Pending
                }
            })
            .await;

            if let Err(e) = res {
                self.stop();
                guard.defuse();
                return Err(e);
            }
        }

        self.stop();
        guard.defuse();
        Ok(())
    }
}

impl<'d, M: Mode> Auadc<'d, M, Analog> {
    /// Update analog PGA gain (`6 dB ..= 42 dB` in `3 dB` steps).
    pub fn set_pga_gain(&mut self, gain: PgaGain) {
        pac::AUADC.audadc_cmd().modify(|w| {
            w.set_pga_gain(gain as u8);
        });
    }
}

impl<'d, M: Mode, I: InputMode> Auadc<'d, M, I> {
    fn new_inner(
        peri: Peri<'d, AUADC>,
        input: InputSpec,
        config: Config,
    ) -> Result<Self, ConfigError> {
        if config.fifo_threshold > 7 {
            return Err(ConfigError::InvalidFifoThreshold);
        }
        let audio_pll = crate::clocks::acquire_audio_pll(config.sample_rate.pll_rate()).map_err(
            |e| match e {
                crate::clocks::AudioPllError::UnsupportedXclk => ConfigError::UnsupportedXclk,
                crate::clocks::AudioPllError::Conflict => ConfigError::AudioPllConflict,
            },
        )?;

        // Configure pads after validation/lease acquisition and before enabling hardware.
        match input {
            InputSpec::Pdm {
                clk_pin, data_pin, ..
            } => {
                for pin in [clk_pin, data_pin] {
                    crate::gpio::configure_pad_with_drive(
                        pin,
                        GpioFunc::PDM,
                        crate::gpio::Pull::None,
                        crate::gpio::PadDirection::Alternate,
                        2,
                    );
                }
            }
            InputSpec::AnalogSingle { pos_pin, .. } => {
                crate::gpio::configure_pad(
                    pos_pin,
                    GpioFunc::ANALOG,
                    crate::gpio::Pull::None,
                    crate::gpio::PadDirection::Analog,
                );
            }
            InputSpec::AnalogDiff {
                pos_pin, neg_pin, ..
            } => {
                for pin in [pos_pin, neg_pin] {
                    crate::gpio::configure_pad(
                        pin,
                        GpioFunc::ANALOG,
                        crate::gpio::Pull::None,
                        crate::gpio::PadDirection::Analog,
                    );
                }
            }
        }

        pac::GLB.cgen_cfg2().modify(|w| w.set_audio(true));
        pac::GLB.audio_cfg0().modify(|w| {
            w.set_auto_div_en(true);
            w.set_adc_clk_en(true);
        });

        pac::AUADC.audpdm_top().modify(|w| {
            w.set_audio_ckg_en(true);
            w.set_adc_rate(config.sample_rate.hw_rate());
        });

        pac::AUADC.audpdm_itf().modify(|w| {
            w.set_adc_0_en(false);
            w.set_adc_itf_en(true);
        });

        let is_pdm = matches!(input, InputSpec::Pdm { .. });
        pac::AUADC
            .pdm_dac_0()
            .modify(|w| w.set_adc_0_src(is_pdm));

        match input {
            InputSpec::Pdm { channel, .. } => {
                pac::AUADC.pdm_pdm_0().modify(|w| {
                    w.set_pdm_0_en(true);
                    w.set_adc_0_pdm_sel(channel as u8);
                });
                let osr_64 = matches!(
                    config.sample_rate,
                    SampleRate::Hz32000 | SampleRate::Hz44100 | SampleRate::Hz48000
                );
                pac::AUADC.audadc_cmd().modify(|w| {
                    w.set_audio_osr_sel(osr_64);
                    w.set_pga_pu(false);
                    w.set_sdm_pu(false);
                    w.set_channel_en(0);
                    w.set_conv(false);
                });
            }
            InputSpec::AnalogSingle {
                pos_ch,
                coupling,
                pga_gain,
                ..
            } => {
                pac::AUADC.pdm_pdm_0().modify(|w| w.set_pdm_0_en(false));
                let pga_mode = match coupling {
                    Coupling::Ac => 1u8,
                    Coupling::Dc => 3u8,
                };
                Self::init_analog_frontend(pos_ch, 0, pga_mode, 0x2, pga_gain, coupling);
            }
            InputSpec::AnalogDiff {
                pos_ch,
                neg_ch,
                coupling,
                pga_gain,
                ..
            } => {
                pac::AUADC.pdm_pdm_0().modify(|w| w.set_pdm_0_en(false));
                let pga_mode = match coupling {
                    Coupling::Ac => 0u8,
                    Coupling::Dc => 2u8,
                };
                Self::init_analog_frontend(pos_ch, neg_ch, pga_mode, 0x3, pga_gain, coupling);
            }
        }

        // Configure RX FIFO: 16-bit signed PCM (`rx_data_mode = 3`), 24-bit internal resolution
        // (`rx_data_res = 2`, per `bflb_auadc_init`).
        pac::AUADC.rx_fifo_ctrl().write(|w| {
            w.set_rx_data_mode(3);
            w.set_rx_trg_level(config.fifo_threshold);
            w.set_rx_drq_cnt(0);
            w.set_rx_ch_en(false);
            w.set_rx_data_res(2);
            w.set_rx_drq_en(false);
            w.set_rxa_int_en(false);
            w.set_rxu_int_en(false);
            w.set_rxo_int_en(false);
            w.set_rx_fifo_flush(true);
        });
        pac::AUADC
            .rx_fifo_ctrl()
            .modify(|w| w.set_rx_fifo_flush(false));

        // Default 0.0 dB digital gain.
        pac::AUADC.pdm_adc_s0().modify(|w| w.set_volume(0));

        // Enable ADC channel 0 digital path.
        pac::AUADC.audpdm_itf().modify(|w| w.set_adc_0_en(true));

        Ok(Self {
            _peri: peri,
            _audio_pll: audio_pll,
            sample_rate: config.sample_rate,
            _mode: PhantomData,
        })
    }

    fn init_analog_frontend(
        pos_ch: u8,
        neg_ch: u8,
        pga_mode: u8,
        channel_en: u8,
        pga_gain: PgaGain,
        coupling: Coupling,
    ) {
        // Power up PGA + SDM with conversion held in reset, then enable channels and start conv.
        pac::AUADC.audadc_cmd().modify(|w| {
            w.set_audio_osr_sel(false); // OSR 128
            w.set_pga_pu(true);
            w.set_sdm_pu(true);
            w.set_conv(false);
        });
        pac::AUADC.audadc_cmd().modify(|w| {
            w.set_channel_selp(pos_ch);
            w.set_channel_seln(neg_ch);
            w.set_pga_mode(pga_mode);
            w.set_pga_gain(pga_gain as u8);
            w.set_meas_filter_en(false); // audio mode
            w.set_channel_en(channel_en);
        });
        pac::AUADC.audadc_cmd().modify(|w| w.set_conv(true));

        if coupling == Coupling::Dc {
            // Note: bouffalo_sdk bflb_auadc.c:202 has a shift typo writing `MIC_SHIFT` twice;
            // here we intentionally set both `ictrl_pga_mic` and `ictrl_pga_aaf` to 2 (untested on silicon).
            pac::AUADC.audadc_ana_cfg2().modify(|w| {
                w.set_nctrl_adc1(5);
                w.set_ictrl_adc(2);
            });
            pac::AUADC.audadc_ana_cfg1().modify(|w| {
                w.set_ictrl_pga_mic(2);
                w.set_ictrl_pga_aaf(2);
            });
        }
    }

    /// Configured sample rate.
    #[inline]
    pub fn sample_rate(&self) -> SampleRate {
        self.sample_rate
    }

    /// Set digital volume in 0.5 dB steps (`-191..=36` -> `-95.5 dB .. +18.0 dB`).
    pub fn set_volume_half_db(&mut self, half_db: i16) {
        pac::AUADC.pdm_adc_s0().modify(|w| {
            w.set_volume(volume_half_db_to_reg(half_db));
        });
    }

    fn flush_and_start(&mut self) {
        OVERFLOW_LATCHED.store(false, Ordering::Release);
        pac::AUADC.rx_fifo_ctrl().modify(|w| {
            w.set_rx_ch_en(false);
            w.set_rxo_int_en(false);
            w.set_rx_fifo_flush(true);
        });
        pac::AUADC.rx_fifo_ctrl().modify(|w| {
            w.set_rx_fifo_flush(false);
            // Keep `rxo_int_en` set across the capture so hardware latches `rxo_int` on overrun.
            w.set_rxo_int_en(true);
            w.set_rx_ch_en(true);
        });
    }

    fn stop(&mut self) {
        stop_auadc_hw();
    }
}

impl<M: Mode, I: InputMode> Drop for Auadc<'_, M, I> {
    fn drop(&mut self) {
        if M::IS_ASYNC {
            crate::rt::disable_irq(AUPDM::IRQ);
        }
        self.stop();
        if I::IS_ANALOG {
            pac::AUADC.audadc_cmd().modify(|w| {
                w.set_conv(false);
                w.set_pga_pu(false);
                w.set_sdm_pu(false);
                w.set_channel_en(0);
            });
        } else {
            pac::AUADC.pdm_pdm_0().modify(|w| w.set_pdm_0_en(false));
        }
        pac::AUADC.audpdm_itf().modify(|w| {
            w.set_adc_0_en(false);
            w.set_adc_itf_en(false);
        });
        pac::AUADC
            .audpdm_top()
            .modify(|w| w.set_audio_ckg_en(false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_encoding_clamps_signed_9bit() {
        assert_eq!(volume_half_db_to_reg(0), 0);
        assert_eq!(volume_half_db_to_reg(36), 36);
        assert_eq!(volume_half_db_to_reg(100), 36);
        assert_eq!(volume_half_db_to_reg(-1), 0x1FF);
        assert_eq!(volume_half_db_to_reg(-191), 0x141);
        assert_eq!(volume_half_db_to_reg(-500), 0x141);
    }

    #[test]
    fn pga_gain_and_sample_rate_mappings() {
        assert_eq!(PgaGain::Db6.db(), 6);
        assert_eq!(PgaGain::Db24.db(), 24);
        assert_eq!(PgaGain::Db42.db(), 42);
        assert_eq!(SampleRate::Hz16000.hw_rate(), 1);
        assert_eq!(SampleRate::Hz44100.hw_rate(), 4);
        assert_eq!(SampleRate::Hz48000.hw_rate(), 4);
    }
}
