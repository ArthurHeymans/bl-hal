//! PWM controller driver (`embedded-hal` 1.0 `SetDutyCycle`) for BL616/BL618 PWM v2.

use core::convert::Infallible;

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
        // Single-ended positive output mode: pin % 4 maps to CH0P..CH3P.
        pac::GLB.pwm_cfg0().modify(|w| w.set_pwm1_io_sel(false));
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

fn enable_positive_channel(regs: pac::pwm::Pwm, ch: u8, enable: bool) {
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
}

fn set_channel_duty(regs: pac::pwm::Pwm, ch: u8, duty: u16) {
    regs.mc0_ch_thre(usize::from(ch)).write(|w| {
        w.set_threl(0);
        w.set_threh(duty);
    });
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

    /// Create a single-pin [`PwmOutput`] implementing `embedded_hal::pwm::SetDutyCycle`.
    pub fn new_output<P: Pin>(
        peri: Peri<'d, T>,
        pin: Peri<'d, P>,
        config: Config,
    ) -> Result<PwmOutput<'d, T>, ConfigError> {
        let mut pwm = Self::new(peri, config)?;
        let ch = pwm.enable_pin(pin);
        Ok(PwmOutput { pwm, ch })
    }

    /// Route `pin` to its fixed PWM channel (`pin % 4`), enable positive output, and return the channel index.
    pub fn enable_pin<P: Pin>(&mut self, pin: Peri<'d, P>) -> u8 {
        let num = pin.pin_number();
        let ch = num % 4;
        let regs = T::regs();
        set_channel_duty(regs, ch, 0);
        enable_positive_channel(regs, ch, true);
        gpio::configure_pad(
            num,
            T::gpio_func(),
            Pull::None,
            PadDirection::AlternateOutput,
        );
        ch
    }

    /// Maximum duty cycle count (`period`).
    #[inline]
    pub fn max_duty_cycle(&self) -> u16 {
        self.period
    }

    /// Set the duty cycle count (`0..=max_duty_cycle()`) for channel `ch` (`0..4`).
    #[inline]
    pub fn set_duty(&mut self, ch: u8, duty: u16) {
        assert!(ch < 4, "PWM channel must be 0..4");
        set_channel_duty(T::regs(), ch, duty.min(self.period));
    }

    /// Disable a PWM channel's positive output.
    #[inline]
    pub fn disable_channel(&mut self, ch: u8) {
        assert!(ch < 4, "PWM channel must be 0..4");
        enable_positive_channel(T::regs(), ch, false);
    }
}

impl<T: Instance> Drop for Pwm<'_, T> {
    fn drop(&mut self) {
        let regs = T::regs();
        for ch in 0..4u8 {
            enable_positive_channel(regs, ch, false);
        }
        stop_hw(regs);
    }
}

/// Single-channel PWM output implementing `embedded_hal::pwm::SetDutyCycle`.
pub struct PwmOutput<'d, T: Instance> {
    pwm: Pwm<'d, T>,
    ch: u8,
}

impl<T: Instance> ErrorType for PwmOutput<'_, T> {
    type Error = Infallible;
}

impl<T: Instance> SetDutyCycle for PwmOutput<'_, T> {
    #[inline]
    fn max_duty_cycle(&self) -> u16 {
        self.pwm.max_duty_cycle()
    }

    #[inline]
    fn set_duty_cycle(&mut self, duty: u16) -> Result<(), Self::Error> {
        self.pwm.set_duty(self.ch, duty);
        Ok(())
    }
}
