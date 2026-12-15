//! GPIO driver for GLB v2 pads (BL616/BL618).

use core::convert::Infallible;

use crate::pac;
use crate::pac::glb::vals::{GpioFunc, GpioMode};
use crate::{Peri, PeripheralType};

/// Internal pull resistor configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pull {
    None,
    Up,
    Down,
}

/// Digital logic level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Low,
    High,
}

impl From<bool> for Level {
    fn from(val: bool) -> Self {
        if val { Self::High } else { Self::Low }
    }
}

pub(crate) trait SealedPin {
    fn pin(&self) -> u8;
}

pub(crate) trait SealedUartMuxSlot {
    fn slot(&self) -> u8;
}

/// Trait implemented by every UART signal multiplexer slot singleton (`UART_MUX0..11`).
#[allow(private_bounds)]
pub trait UartMuxSlot: PeripheralType + SealedUartMuxSlot + Sized + 'static {
    #[inline]
    fn slot_number(&self) -> u8 {
        self.slot()
    }
}

/// Pad input/output enable mode for GLB v2 pad configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PadDirection {
    Input,
    Output,
    /// Alternate peripheral function where the peripheral controls OE (UART/SPI/I2C).
    Alternate,
    /// Alternate peripheral function requiring pad OE enabled (e.g. PWM), with IE enabled for readback.
    AlternateOutput,
    /// Pure analog pad (`ie=false, oe=false, smt=false`).
    Analog,
}

/// Trait implemented by every bonded GPIO pad singleton (`P0..P34`).
#[allow(private_bounds)]
pub trait Pin: PeripheralType + SealedPin + Sized + 'static {
    /// The UART signal mux slot fixed to this pad (`pin % 12`).
    type UartMux: UartMuxSlot;

    /// Numeric pad index.
    #[inline]
    fn pin_number(&self) -> u8 {
        self.pin()
    }
}

/// Configure a pad for GPIO or a peripheral alternate function with default drive strength (`0`).
pub(crate) fn configure_pad(pin: u8, func: GpioFunc, pull: Pull, dir: PadDirection) {
    configure_pad_with_drive(pin, func, pull, dir, 0);
}

/// Configure a pad for GPIO, analog, or a peripheral alternate function with explicit drive strength (`0..=3`).
pub(crate) fn configure_pad_with_drive(
    pin: u8,
    func: GpioFunc,
    pull: Pull,
    dir: PadDirection,
    drive: u8,
) {
    let (input, output, smt) = match dir {
        PadDirection::Input | PadDirection::Alternate => (true, false, true),
        PadDirection::Output => (false, true, true),
        PadDirection::AlternateOutput => (true, true, true),
        PadDirection::Analog => (false, false, false),
    };
    critical_section::with(|_| {
        pac::GLB.gpio_cfg(usize::from(pin)).modify(|w| {
            w.set_int_mask(true);
            w.set_int_clr(true);
            w.set_func_sel(func);
            w.set_ie(input);
            w.set_oe(output);
            w.set_smt(smt);
            w.set_drv(drive.min(3));
            w.set_pu(pull == Pull::Up);
            w.set_pd(pull == Pull::Down);
            w.set_mode(GpioMode::SET_CLEAR);
        });
        pac::GLB.gpio_cfg(usize::from(pin)).modify(|w| {
            w.set_int_clr(false);
        });
    });
}

/// GPIO input driver.
pub struct Input<'d> {
    pin: u8,
    _lifetime: core::marker::PhantomData<&'d ()>,
}

impl<'d> Input<'d> {
    pub fn new<P: Pin>(pin: Peri<'d, P>, pull: Pull) -> Self {
        let num = pin.pin_number();
        configure_pad(num, GpioFunc::GPIO, pull, PadDirection::Input);
        Self {
            pin: num,
            _lifetime: core::marker::PhantomData,
        }
    }

    #[inline]
    pub fn is_high(&self) -> bool {
        let bank = usize::from(self.pin / 32);
        let bit = self.pin % 32;
        (pac::GLB.gpio_input(bank).read() & (1 << bit)) != 0
    }

    #[inline]
    pub fn is_low(&self) -> bool {
        !self.is_high()
    }

    #[inline]
    pub fn get_level(&self) -> Level {
        Level::from(self.is_high())
    }
}

impl embedded_hal::digital::ErrorType for Input<'_> {
    type Error = Infallible;
}

impl embedded_hal::digital::InputPin for Input<'_> {
    #[inline]
    fn is_high(&mut self) -> Result<bool, Self::Error> {
        Ok(Input::is_high(self))
    }

    #[inline]
    fn is_low(&mut self) -> Result<bool, Self::Error> {
        Ok(Input::is_low(self))
    }
}

/// GPIO push-pull output driver using GLB atomic set/clear registers.
pub struct Output<'d> {
    pin: u8,
    _lifetime: core::marker::PhantomData<&'d ()>,
}

impl<'d> Output<'d> {
    pub fn new<P: Pin>(pin: Peri<'d, P>, initial: Level) -> Self {
        let num = pin.pin_number();
        let mut out = Self {
            pin: num,
            _lifetime: core::marker::PhantomData,
        };
        out.set_level(initial);
        configure_pad(num, GpioFunc::GPIO, Pull::None, PadDirection::Output);
        out
    }

    #[inline]
    pub fn set_high(&mut self) {
        let bank = usize::from(self.pin / 32);
        let bit = self.pin % 32;
        pac::GLB.gpio_set(bank).write_value(1 << bit);
    }

    #[inline]
    pub fn set_low(&mut self) {
        let bank = usize::from(self.pin / 32);
        let bit = self.pin % 32;
        pac::GLB.gpio_clear(bank).write_value(1 << bit);
    }

    #[inline]
    pub fn set_level(&mut self, level: Level) {
        match level {
            Level::High => self.set_high(),
            Level::Low => self.set_low(),
        }
    }

    #[inline]
    pub fn is_set_high(&self) -> bool {
        let bank = usize::from(self.pin / 32);
        let bit = self.pin % 32;
        (pac::GLB.gpio_output(bank).read() & (1 << bit)) != 0
    }

    #[inline]
    pub fn toggle(&mut self) {
        if self.is_set_high() {
            self.set_low();
        } else {
            self.set_high();
        }
    }
}

impl embedded_hal::digital::ErrorType for Output<'_> {
    type Error = Infallible;
}

impl embedded_hal::digital::OutputPin for Output<'_> {
    #[inline]
    fn set_low(&mut self) -> Result<(), Self::Error> {
        Output::set_low(self);
        Ok(())
    }

    #[inline]
    fn set_high(&mut self) -> Result<(), Self::Error> {
        Output::set_high(self);
        Ok(())
    }
}

impl embedded_hal::digital::StatefulOutputPin for Output<'_> {
    #[inline]
    fn is_set_high(&mut self) -> Result<bool, Self::Error> {
        Ok(Output::is_set_high(self))
    }

    #[inline]
    fn is_set_low(&mut self) -> Result<bool, Self::Error> {
        Ok(!Output::is_set_high(self))
    }
}
