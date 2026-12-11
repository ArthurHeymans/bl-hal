//! PWM controller driver (`embedded-hal` 1.0 `SetDutyCycle`) for BL616/BL618 PWM v2.

use core::convert::Infallible;
use core::marker::PhantomData;

use embedded_hal::pwm::{ErrorType, SetDutyCycle};

use crate::gpio::{self, PadDirection, Pin, Pull};
use crate::pac;
use crate::pac::glb::vals::GpioFunc;
use crate::pac::pwm::vals::ClkSel;
use crate::{Peri, PeripheralType};

const STOP_WAIT_SPINS: u32 = 1_000_000;

/// PWM configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// Target PWM carrier frequency in Hz.
    pub frequency: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self { frequency: 1_000 }
    }
}

/// PWM configuration error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    FrequencyOutOfRange,
}

pub(crate) trait SealedInstance {
    fn regs() -> pac::pwm::Pwm;
    fn gpio_func() -> GpioFunc;
}

/// Sealed trait implemented by PWM peripheral singletons (`PWM0`).
#[allow(private_bounds)]
pub trait Instance: PeripheralType + SealedInstance + 'static {}

pub(crate) trait SealedPwmPin<const CH: u8> {}

/// Sealed marker trait implemented by GPIO pins that map to PWM channel `CH` (`pin % 4 == CH`).
#[allow(private_bounds)]
pub trait PwmPin<const CH: u8>: Pin + SealedPwmPin<CH> {}

/// Compute `(clk_div, period)` in `1..=65535` maximizing duty resolution for `freq_hz`.
fn compute_div_period(clk_hz: u32, freq_hz: u32) -> Result<(u16, u16), ConfigError> {
    if freq_hz == 0 {
        return Err(ConfigError::FrequencyOutOfRange);
    }
    let total = u64::from(clk_hz) / u64::from(freq_hz);
    if total == 0 {
        return Err(ConfigError::FrequencyOutOfRange);
    }
    let div = total.div_ceil(u64::from(u16::MAX));
    if div == 0 || div > u64::from(u16::MAX) {
        return Err(ConfigError::FrequencyOutOfRange);
    }
    let period = total / div;
    if period == 0 || period > u64::from(u16::MAX) {
        return Err(ConfigError::FrequencyOutOfRange);
    }
    Ok((div as u16, period as u16))
}

fn enable_pwm_clock() {
    critical_section::with(|_| {
        pac::GLB.cgen_cfg1().modify(|w| w.set_pwm(true));
    });
}

fn stop_hw(regs: pac::pwm::Pwm) {
    regs.mc0_config0().modify(|w| w.set_stop_en(true));
    for _ in 0..STOP_WAIT_SPINS {
        if regs.mc0_config0().read().sts_stop() {
            break;
        }
        core::hint::spin_loop();
    }
}

fn start_hw(regs: pac::pwm::Pwm) {
    regs.mc0_config0().modify(|w| w.set_stop_en(false));
    for _ in 0..STOP_WAIT_SPINS {
        if !regs.mc0_config0().read().sts_stop() {
            break;
        }
        core::hint::spin_loop();
    }
}

fn set_positive_channel(regs: pac::pwm::Pwm, ch: u8, enable: bool) {
    critical_section::with(|_| {
        regs.mc0_config1().modify(|w| match ch {
            0 => {
                w.set_ch0_ppl(true);
                w.set_ch0_psi(false);
                w.set_ch0_pen(enable);
            }
            1 => {
                w.set_ch1_ppl(true);
                w.set_ch1_psi(false);
                w.set_ch1_pen(enable);
            }
            2 => {
                w.set_ch2_ppl(true);
                w.set_ch2_psi(false);
                w.set_ch2_pen(enable);
            }
            3 => {
                w.set_ch3_ppl(true);
                w.set_ch3_psi(false);
                w.set_ch3_pen(enable);
            }
            _ => unreachable!(),
        });
    });
}

fn set_channel_duty(regs: pac::pwm::Pwm, ch: u8, duty: u16) {
    regs.mc0_ch_thre(usize::from(ch)).write(|w| {
        w.set_threl(0);
        w.set_threh(duty);
    });
}

/// All four typed channels produced by [`Pwm::split`].
pub struct PwmChannels<'d, T: Instance> {
    pub ch0: PwmChannel<'d, T, 0>,
    pub ch1: PwmChannel<'d, T, 1>,
    pub ch2: PwmChannel<'d, T, 2>,
    pub ch3: PwmChannel<'d, T, 3>,
}

/// Typed PWM channel (`CH` in `0..4`) implementing `embedded_hal::pwm::SetDutyCycle`.
pub struct PwmChannel<'d, T: Instance, const CH: u8> {
    period: u16,
    _marker: PhantomData<&'d mut T>,
}

impl<'d, T: Instance, const CH: u8> PwmChannel<'d, T, CH> {
    /// Route a matching GPIO pin (`pin % 4 == CH`) to this channel and enable its output.
    pub fn enable_pin<P: PwmPin<CH>>(&mut self, pin: Peri<'d, P>) {
        let regs = T::regs();
        set_channel_duty(regs, CH, 0);
        set_positive_channel(regs, CH, true);
        gpio::configure_pad(
            pin.pin_number(),
            T::gpio_func(),
            Pull::None,
            PadDirection::AlternateOutput,
        );
    }

    /// Enable this channel's positive output.
    #[inline]
    pub fn enable(&mut self) {
        set_positive_channel(T::regs(), CH, true);
    }

    /// Disable this channel's positive output.
    #[inline]
    pub fn disable(&mut self) {
        set_positive_channel(T::regs(), CH, false);
    }

    /// Maximum duty cycle count (`period`).
    #[inline]
    pub fn max_duty(&self) -> u16 {
        self.period
    }

    /// Set the duty cycle count (`0..=max_duty()`).
    #[inline]
    pub fn set_duty(&mut self, duty: u16) {
        set_channel_duty(T::regs(), CH, duty.min(self.period));
    }
}

impl<T: Instance, const CH: u8> Drop for PwmChannel<'_, T, CH> {
    fn drop(&mut self) {
        set_positive_channel(T::regs(), CH, false);
    }
}

impl<T: Instance, const CH: u8> ErrorType for PwmChannel<'_, T, CH> {
    type Error = Infallible;
}

impl<T: Instance, const CH: u8> SetDutyCycle for PwmChannel<'_, T, CH> {
    #[inline]
    fn max_duty_cycle(&self) -> u16 {
        self.period
    }

    #[inline]
    fn set_duty_cycle(&mut self, duty: u16) -> Result<(), Self::Error> {
        self.set_duty(duty);
        Ok(())
    }
}

/// Multi-channel PWM v2 controller driver (4 positive channels: `pin % 4`).
pub struct Pwm<'d, T: Instance> {
    _peri: Peri<'d, T>,
    period: u16,
}

impl<'d, T: Instance> Pwm<'d, T> {
    /// Initialize the PWM controller at `config.frequency` (using `XCLK`).
    pub fn new(peri: Peri<'d, T>, config: Config) -> Result<Self, ConfigError> {
        let clk_hz = crate::clocks::clocks().xclk_hz;
        let (clk_div, period) = compute_div_period(clk_hz, config.frequency)?;

        enable_pwm_clock();

        let regs = T::regs();
        stop_hw(regs);

        regs.mc0_config0().modify(|w| {
            w.set_reg_clk_sel(ClkSel::XCLK);
            w.set_clk_div(clk_div);
            w.set_stop_mode(false);
        });
        regs.mc0_period().write(|w| w.set_period(period));
        for ch in 0..4u8 {
            set_channel_duty(regs, ch, 0);
        }
        start_hw(regs);

        Ok(Self {
            _peri: peri,
            period,
        })
    }

    /// Split the PWM controller into its four independently typed channels (`ch0..ch3`),
    /// each implementing `embedded_hal::pwm::SetDutyCycle`.
    pub fn split(self) -> PwmChannels<'d, T> {
        let period = self.period;
        // Transfer hardware ownership to the four channel handles without stopping the counter.
        core::mem::forget(self);
        PwmChannels {
            ch0: PwmChannel {
                period,
                _marker: PhantomData,
            },
            ch1: PwmChannel {
                period,
                _marker: PhantomData,
            },
            ch2: PwmChannel {
                period,
                _marker: PhantomData,
            },
            ch3: PwmChannel {
                period,
                _marker: PhantomData,
            },
        }
    }

    /// Create a single-pin [`PwmChannel`] implementing `embedded_hal::pwm::SetDutyCycle`.
    pub fn new_output<const CH: u8, P: PwmPin<CH>>(
        peri: Peri<'d, T>,
        pin: Peri<'d, P>,
        config: Config,
    ) -> Result<PwmChannel<'d, T, CH>, ConfigError> {
        let pwm = Self::new(peri, config)?;
        let period = pwm.period;
        core::mem::forget(pwm);
        let mut ch = PwmChannel {
            period,
            _marker: PhantomData,
        };
        ch.enable_pin(pin);
        Ok(ch)
    }

    /// Maximum duty cycle count (`period`).
    #[inline]
    pub fn max_duty_cycle(&self) -> u16 {
        self.period
    }
}

impl<T: Instance> Drop for Pwm<'_, T> {
    fn drop(&mut self) {
        let regs = T::regs();
        for ch in 0..4u8 {
            set_positive_channel(regs, ch, false);
        }
        stop_hw(regs);
    }
}
