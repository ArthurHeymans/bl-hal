//! Audio DAC (AUDAC) PWM / GPDAC-DSM driver for BL616/BL618.
//!
//! Hardware notes (ref: `bouffalo_sdk` `bflb_audac.c`, `audac_reg.h`, `board_gpio.c`):
//! - Base address `0x2005_5000`, CLIC IRQ `AUDIO` (20), AHB gate `GLB.cgen_cfg2.audio` (bit 21).
//! - Clocked from `AUPLL` (`24.576 MHz` for 8/16/24/32/48 kHz, `22.5792 MHz` for 22.05/44.1 kHz)
//!   with `GLB.audio_cfg0.auto_div_en = true`.
//! - Supports:
//!   - **Differential PWM output** on `P14` / `P15` (`GpioFunc::AUDAC_PWM = 25`), via
//!     [`Audac::new_pwm`] / [`Audac::new_blocking_pwm`].
//!   - **GPDAC DSM analog output** (routed to internal GPADC loopback via
//!     [`Audac::new_gpdac_internal`]).

use core::future::poll_fn;
use core::marker::PhantomData;
use core::task::Poll;

use embassy_hal_internal::Peri;
use embassy_sync::waitqueue::AtomicWaker;

use crate::interrupt::typelevel::{AUDIO, Binding, Handler, Interrupt};
use crate::mode::{Async, Blocking, Mode};
use crate::pac;
use crate::pac::glb::vals::GpioFunc;
use crate::peripherals::{AUDAC, GPDAC, P14, P15};

static WAKER: AtomicWaker = AtomicWaker::new();

/// AUDAC sample rate (`24.576 MHz` `AUPLL` for 8/16/24/32/48 kHz; `22.5792 MHz` for 22.05/44.1 kHz).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum SampleRate {
    Hz8000 = 0,
    #[default]
    Hz16000 = 1,
    Hz32000 = 2,
    Hz24000 = 3,
    Hz48000 = 4,
    Hz22050 = 5,
    Hz44100 = 6,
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
}

/// Stereo-to-mono mixer mode (used when [`Channels::Dual`] is selected).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum MixerMode {
    LeftOnly = 0,
    RightOnly = 1,
    Sum = 2,
    #[default]
    Average = 3,
}

/// Source channel configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Channels {
    #[default]
    Mono,
    Dual(MixerMode),
}

/// AUDAC configuration (16-bit signed PCM stream).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    pub sample_rate: SampleRate,
    pub channels: Channels,
    /// FIFO available interrupt threshold (`0..=7`, default `7` per SDK `IS_AUDAC_THRESHOLD`).
    pub fifo_threshold: u8,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            sample_rate: SampleRate::Hz16000,
            channels: Channels::Mono,
            fifo_threshold: 7,
        }
    }
}

/// AUDAC configuration error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    /// Active system `XCLK` is not supported by the Audio PLL table.
    UnsupportedXclk,
    /// Another active audio peripheral holds `AUPLL` at a different rate family.
    AudioPllConflict,
    /// `fifo_threshold` exceeds the hardware safe range (`0..=7` for the 16-entry FIFO).
    InvalidFifoThreshold,
}

/// Convert volume in 0.5 dB steps (`-191..=36` -> `-95.5 dB .. +18.0 dB`, clamped) to the
/// 9-bit two's-complement register field.
#[inline]
pub const fn volume_half_db_to_reg(half_db: i16) -> u16 {
    let clamped = if half_db < -191 {
        -191
    } else if half_db > 36 {
        36
    } else {
        half_db
    };
    (clamped as u16) & 0x01FF
}

/// Interrupt handler for [`Audac`] in [`Async`] mode, bound to `AUDIO` (IRQ 20).
pub struct InterruptHandler;

impl Handler<AUDIO> for InterruptHandler {
    unsafe fn on_interrupt() {
        pac::AUDAC.fifo_ctrl().modify(|w| {
            w.set_txa_int_en(false);
            w.set_txo_int_en(false);
            w.set_txu_int_en(false);
        });
        WAKER.wake();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutputRoute {
    Pwm,
    GpdacInternal,
}

fn stop_audac_hw() {
    critical_section::with(|_| {
        pac::AUDAC.fifo_ctrl().modify(|w| {
            w.set_txa_int_en(false);
            w.set_txo_int_en(false);
            w.set_txu_int_en(false);
            w.set_tx_ch_en(0);
        });
    });
}

struct PlayDropGuard {
    active: bool,
}

impl PlayDropGuard {
    fn new() -> Self {
        Self { active: true }
    }

    fn defuse(mut self) {
        self.active = false;
    }
}

impl Drop for PlayDropGuard {
    fn drop(&mut self) {
        if self.active {
            stop_audac_hw();
        }
    }
}

/// Audio DAC (AUDAC) driver.
pub struct Audac<'d, M: Mode> {
    _peri: Peri<'d, AUDAC>,
    _audio_pll: crate::clocks::AudioPllLease,
    route: OutputRoute,
    tx_ch_en: u8,
    sample_rate: SampleRate,
    _mode: PhantomData<M>,
}

impl<'d> Audac<'d, Blocking> {
    /// Create a blocking AUDAC driver driving differential PWM on `P14` and `P15`.
    pub fn new_blocking_pwm(
        peri: Peri<'d, AUDAC>,
        _pwm_p: Peri<'d, P14>,
        _pwm_n: Peri<'d, P15>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        let this = Self::new_inner(peri, OutputRoute::Pwm, config)?;
        for pin in [14u8, 15u8] {
            crate::gpio::configure_pad_with_drive(
                pin,
                GpioFunc::AUDAC_PWM,
                crate::gpio::Pull::Up,
                crate::gpio::PadDirection::Alternate,
                2,
            );
        }
        Ok(this)
    }

    /// Create a blocking AUDAC driver routed to GPDAC internal loopback (`adc::Channel::DacA/B`).
    pub fn new_blocking_gpdac_internal(
        peri: Peri<'d, AUDAC>,
        _gpdac: Peri<'d, GPDAC>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        Self::new_inner(peri, OutputRoute::GpdacInternal, config)
    }
}

impl<'d> Audac<'d, Async> {
    /// Create an interrupt-driven async AUDAC driver driving differential PWM on `P14` and `P15`.
    pub fn new_pwm(
        peri: Peri<'d, AUDAC>,
        _pwm_p: Peri<'d, P14>,
        _pwm_n: Peri<'d, P15>,
        _irq: impl Binding<AUDIO, InterruptHandler>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        let this = Self::new_inner(peri, OutputRoute::Pwm, config)?;
        for pin in [14u8, 15u8] {
            crate::gpio::configure_pad_with_drive(
                pin,
                GpioFunc::AUDAC_PWM,
                crate::gpio::Pull::Up,
                crate::gpio::PadDirection::Alternate,
                2,
            );
        }
        crate::rt::enable_irq(AUDIO::IRQ);
        Ok(this)
    }

    /// Create an interrupt-driven async AUDAC driver routed to GPDAC internal loopback.
    pub fn new_gpdac_internal(
        peri: Peri<'d, AUDAC>,
        _gpdac: Peri<'d, GPDAC>,
        _irq: impl Binding<AUDIO, InterruptHandler>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        let this = Self::new_inner(peri, OutputRoute::GpdacInternal, config)?;
        crate::rt::enable_irq(AUDIO::IRQ);
        Ok(this)
    }

    /// Asynchronously stream signed 16-bit PCM samples (wakes on `AUDIO` TXA FIFO IRQ).
    pub async fn write_i16(&mut self, samples: &[i16]) {
        if samples.is_empty() {
            return;
        }
        self.flush_and_start();
        let guard = PlayDropGuard::new();
        let mut idx = 0usize;

        while idx < samples.len() {
            poll_fn(|cx| {
                WAKER.register(cx.waker());
                while idx < samples.len() && pac::AUDAC.fifo_status().read().txa_cnt() > 0 {
                    pac::AUDAC
                        .fifo_data()
                        .write_value(u32::from(samples[idx] as u16));
                    idx += 1;
                }
                if idx >= samples.len() {
                    return Poll::Ready(());
                }
                critical_section::with(|_| {
                    pac::AUDAC.fifo_ctrl().modify(|w| w.set_txa_int_en(true));
                });
                if pac::AUDAC.fifo_status().read().txa_cnt() > 0 {
                    critical_section::with(|_| {
                        pac::AUDAC.fifo_ctrl().modify(|w| w.set_txa_int_en(false));
                    });
                    while idx < samples.len() && pac::AUDAC.fifo_status().read().txa_cnt() > 0 {
                        pac::AUDAC
                            .fifo_data()
                            .write_value(u32::from(samples[idx] as u16));
                        idx += 1;
                    }
                    if idx >= samples.len() {
                        return Poll::Ready(());
                    }
                    critical_section::with(|_| {
                        pac::AUDAC.fifo_ctrl().modify(|w| w.set_txa_int_en(true));
                    });
                }
                Poll::Pending
            })
            .await;
        }

        // Wait for the TX FIFO to drain (txa_cnt reaches >= 16 free slots).
        poll_fn(|cx| {
            WAKER.register(cx.waker());
            if pac::AUDAC.fifo_status().read().txa_cnt() >= 16 {
                return Poll::Ready(());
            }
            critical_section::with(|_| {
                pac::AUDAC.fifo_ctrl().modify(|w| w.set_txa_int_en(true));
            });
            if pac::AUDAC.fifo_status().read().txa_cnt() >= 16 {
                critical_section::with(|_| {
                    pac::AUDAC.fifo_ctrl().modify(|w| w.set_txa_int_en(false));
                });
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;

        self.stop();
        guard.defuse();
    }
}

impl<'d, M: Mode> Audac<'d, M> {
    fn new_inner(
        peri: Peri<'d, AUDAC>,
        route: OutputRoute,
        config: Config,
    ) -> Result<Self, ConfigError> {
        if config.fifo_threshold > 7 {
            return Err(ConfigError::InvalidFifoThreshold);
        }
        let pll_rate = match config.sample_rate {
            SampleRate::Hz22050 | SampleRate::Hz44100 => crate::clocks::AudioPllRate::Mhz451P58,
            _ => crate::clocks::AudioPllRate::Mhz491P52,
        };
        let audio_pll = crate::clocks::acquire_audio_pll(pll_rate).map_err(|e| match e {
            crate::clocks::AudioPllError::UnsupportedXclk => ConfigError::UnsupportedXclk,
            crate::clocks::AudioPllError::Conflict => ConfigError::AudioPllConflict,
        })?;
        pac::GLB.cgen_cfg1().modify(|w| w.set_ausolo_top(true));
        pac::GLB.cgen_cfg2().modify(|w| w.set_audio(true));
        pac::GLB.audio_cfg0().modify(|w| w.set_auto_div_en(true));
        pac::GLB.audio_cfg1().modify(|w| {
            w.set_solo_clk_div(0);
            w.set_solo_clk_en(true);
        });

        let pwm_mode = match route {
            OutputRoute::Pwm => config.sample_rate as u8,
            OutputRoute::GpdacInternal => (config.sample_rate as u8).saturating_add(8),
        };
        pac::AUDAC.audac_0().modify(|w| {
            w.set_ckg_ena(true);
            w.set_dac_itf_en(true);
            w.set_dac_0_en(true);
            w.set_au_pwm_mode(pwm_mode);
        });

        let (tx_ch_en, mix_sel) = match config.channels {
            Channels::Mono => (0x1u8, 0u8),
            Channels::Dual(m) => (0x3u8, m as u8),
        };
        pac::AUDAC.audac_1().modify(|w| {
            w.set_dsm_scaling_mode(3);
            w.set_dsm_order(1);
            w.set_mix_sel(mix_sel);
        });

        pac::AUDAC.fifo_ctrl().write(|w| {
            w.set_tx_data_mode(3); // 16-bit signed PCM (AUDAC_DATA_FORMAT_16BIT)
            w.set_tx_trg_level(config.fifo_threshold);
            w.set_tx_drq_cnt(0);
            w.set_tx_drq_en(false);
            w.set_tx_ch_en(0);
            w.set_txo_int_en(false);
            w.set_txu_int_en(false);
            w.set_txa_int_en(false);
            w.set_tx_fifo_flush(false);
        });

        // Enable zero-detect auto-mute and clear stale volume interrupt (matches bflb_audac_init).
        pac::AUDAC.zd_0().modify(|w| {
            w.set_zd_en(true);
            w.set_zd_time(512);
        });
        pac::AUDAC.status().modify(|w| w.set_dac_s0_int_clr(true));

        // Direct volume update at 0 dB, unmuted.
        pac::AUDAC.s0().modify(|w| {
            w.set_ctrl_mode(0);
            w.set_mute_softmode(false);
            w.set_mute(false);
            w.set_volume(volume_half_db_to_reg(0));
            w.set_volume_update(true);
        });

        if route == OutputRoute::GpdacInternal {
            pac::GLB.cgen_cfg1().modify(|w| w.set_gpip(true));
            pac::GLB.dac_cfg0().modify(|w| {
                w.set_gpdaca_rstn_ana(true);
                w.set_gpdacb_rstn_ana(true);
                w.set_ref_sel(false); // Internal Vref
                w.set_ana_clk_sel(true);
                w.set_dat_cha_sel(true);
                w.set_dat_chb_sel(true);
            });
            pac::GLB.dac_cfg1().modify(|w| {
                w.set_a_en(true);
                w.set_ioa_en(false);
            });
            pac::GLB.dac_cfg2().modify(|w| {
                w.set_b_en(true);
                w.set_iob_en(false);
            });
        }

        Ok(Self {
            _peri: peri,
            _audio_pll: audio_pll,
            route,
            tx_ch_en,
            sample_rate: config.sample_rate,
            _mode: PhantomData,
        })
    }

    /// Configured sample rate.
    #[inline]
    pub fn sample_rate(&self) -> SampleRate {
        self.sample_rate
    }

    /// Set digital volume in 0.5 dB steps (`-191..=36` -> `-95.5 dB .. +18.0 dB`).
    pub fn set_volume_half_db(&mut self, half_db: i16) {
        pac::AUDAC.s0().modify(|w| {
            w.set_volume(volume_half_db_to_reg(half_db));
            w.set_volume_update(true);
        });
    }

    /// Mute or unmute audio output.
    pub fn set_mute(&mut self, mute: bool) {
        pac::AUDAC.s0().modify(|w| w.set_mute(mute));
    }

    fn flush_and_start(&mut self) {
        pac::AUDAC.fifo_ctrl().modify(|w| w.set_tx_fifo_flush(true));
        pac::AUDAC.fifo_ctrl().modify(|w| {
            w.set_tx_fifo_flush(false);
            w.set_tx_ch_en(self.tx_ch_en);
        });
    }

    fn stop(&mut self) {
        stop_audac_hw();
    }

    /// Blocking write of signed 16-bit PCM samples.
    pub fn blocking_write_i16(&mut self, samples: &[i16]) {
        if samples.is_empty() {
            return;
        }
        self.flush_and_start();
        for &s in samples {
            while pac::AUDAC.fifo_status().read().txa_cnt() == 0 {
                core::hint::spin_loop();
            }
            pac::AUDAC.fifo_data().write_value(u32::from(s as u16));
        }
        while pac::AUDAC.fifo_status().read().txa_cnt() < 16 {
            core::hint::spin_loop();
        }
        self.stop();
    }
}

impl<M: Mode> Drop for Audac<'_, M> {
    fn drop(&mut self) {
        if M::IS_ASYNC {
            crate::rt::disable_irq(AUDIO::IRQ);
        }
        self.stop();
        pac::AUDAC.audac_0().modify(|w| {
            w.set_dac_0_en(false);
            w.set_dac_itf_en(false);
            w.set_ckg_ena(false);
        });
        if self.route == OutputRoute::GpdacInternal {
            pac::GLB.dac_cfg1().modify(|w| {
                w.set_a_en(false);
                w.set_ioa_en(false);
            });
            pac::GLB.dac_cfg2().modify(|w| {
                w.set_b_en(false);
                w.set_iob_en(false);
            });
            pac::GLB.dac_cfg0().modify(|w| {
                w.set_ana_clk_sel(false);
                w.set_dat_cha_sel(false);
                w.set_dat_chb_sel(false);
            });
        }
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
}
