//! Async GPIO external interrupt (`ExtiInput`) driver for BL616/BL618 GLB v2.

use core::convert::Infallible;
use core::future::poll_fn;
use core::marker::PhantomData;
use core::sync::atomic::{AtomicU32, Ordering};
use core::task::Poll;

use embassy_sync::waitqueue::AtomicWaker;

use crate::Peri;
use crate::gpio::{self, Level, PadDirection, Pin, Pull};
use crate::interrupt::typelevel::{Binding, GPIO_INT0, Handler, Interrupt as _};
use crate::pac;
use crate::pac::glb::vals::{GpioFunc, GpioIntMode};

const NUM_PINS: usize = 35;

static ARMED_PINS: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];

#[allow(clippy::declare_interior_mutable_const)]
const NEW_WAKER: AtomicWaker = AtomicWaker::new();
static WAKERS: [AtomicWaker; NUM_PINS] = [NEW_WAKER; NUM_PINS];

#[inline]
fn pin_mask_and_clear(pin: usize) {
    let reg = pac::GLB.gpio_cfg(pin);
    reg.modify(|w| w.set_int_mask(true));
    // BL616/BL618 GPIO int_clr must be pulsed 1 then 0 (matches bouffalo_sdk bflb_gpio_int_clear).
    reg.modify(|w| w.set_int_clr(true));
    reg.modify(|w| w.set_int_clr(false));
}

#[inline]
fn is_armed(pin: usize) -> bool {
    let bank = pin / 32;
    let bit = 1u32 << (pin % 32);
    (ARMED_PINS[bank].load(Ordering::Acquire) & bit) != 0
}

#[inline]
fn set_armed(pin: usize) {
    let bank = pin / 32;
    let bit = 1u32 << (pin % 32);
    ARMED_PINS[bank].fetch_or(bit, Ordering::Release);
}

#[inline]
fn clear_armed(pin: usize) {
    let bank = pin / 32;
    let bit = 1u32 << (pin % 32);
    ARMED_PINS[bank].fetch_and(!bit, Ordering::AcqRel);
}

/// Interrupt handler for [`ExtiInput`], bound to `GPIO_INT0` via [`crate::bind_interrupts!`].
pub struct InterruptHandler;

impl Handler<GPIO_INT0> for InterruptHandler {
    unsafe fn on_interrupt() {
        for (bank, armed_word) in ARMED_PINS.iter().enumerate() {
            let mut bits = armed_word.load(Ordering::Acquire);
            while bits != 0 {
                let tz = bits.trailing_zeros() as usize;
                bits &= !(1u32 << tz);
                let pin = bank * 32 + tz;
                if pin >= NUM_PINS {
                    continue;
                }
                if pac::GLB.gpio_cfg(pin).read().int_stat() {
                    pin_mask_and_clear(pin);
                    clear_armed(pin);
                    WAKERS[pin].wake();
                }
            }
        }
    }
}

struct ExtiGuard {
    pin: usize,
    active: bool,
}

impl ExtiGuard {
    fn new(pin: usize) -> Self {
        Self { pin, active: true }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for ExtiGuard {
    fn drop(&mut self) {
        if self.active {
            critical_section::with(|_| {
                pin_mask_and_clear(self.pin);
                clear_armed(self.pin);
            });
        }
    }
}

/// GPIO input driver with async edge/level interrupt waiting (`embedded-hal-async::digital::Wait`).
pub struct ExtiInput<'d> {
    pin: u8,
    _lifetime: PhantomData<&'d ()>,
}

impl<'d> ExtiInput<'d> {
    /// Create an async GPIO input bound to `GPIO_INT0`.
    pub fn new<P: Pin>(
        pin: Peri<'d, P>,
        pull: Pull,
        _irq: impl Binding<GPIO_INT0, InterruptHandler>,
    ) -> Self {
        let num = pin.pin_number();
        gpio::configure_pad(num, GpioFunc::GPIO, pull, PadDirection::Input);
        critical_section::with(|_| {
            pin_mask_and_clear(usize::from(num));
            clear_armed(usize::from(num));
        });
        crate::rt::enable_irq(GPIO_INT0::IRQ);
        Self {
            pin: num,
            _lifetime: PhantomData,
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

    async fn wait_for_mode(&mut self, mode: GpioIntMode) {
        let pin = usize::from(self.pin);
        let mut guard = ExtiGuard::new(pin);
        let mut armed = false;

        poll_fn(|cx| {
            if !armed {
                WAKERS[pin].register(cx.waker());
                critical_section::with(|_| {
                    pin_mask_and_clear(pin);
                    pac::GLB.gpio_cfg(pin).modify(|w| w.set_int_mode_set(mode));
                    set_armed(pin);
                    pac::GLB.gpio_cfg(pin).modify(|w| w.set_int_mask(false));
                });
                armed = true;
                return Poll::Pending;
            }

            if !is_armed(pin) {
                return Poll::Ready(());
            }

            WAKERS[pin].register(cx.waker());
            if !is_armed(pin) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;

        guard.disarm();
    }

    /// Wait until the pin is high. Returns immediately if already high.
    pub async fn wait_for_high(&mut self) {
        if self.is_high() {
            return;
        }
        self.wait_for_mode(GpioIntMode::SYNC_HIGH_LEVEL).await;
    }

    /// Wait until the pin is low. Returns immediately if already low.
    pub async fn wait_for_low(&mut self) {
        if self.is_low() {
            return;
        }
        self.wait_for_mode(GpioIntMode::SYNC_LOW_LEVEL).await;
    }

    /// Wait for a rising edge on the pin.
    pub async fn wait_for_rising_edge(&mut self) {
        self.wait_for_mode(GpioIntMode::SYNC_RISING_EDGE).await;
    }

    /// Wait for a falling edge on the pin.
    pub async fn wait_for_falling_edge(&mut self) {
        self.wait_for_mode(GpioIntMode::SYNC_FALLING_EDGE).await;
    }

    /// Wait for either a rising or falling edge on the pin.
    pub async fn wait_for_any_edge(&mut self) {
        self.wait_for_mode(GpioIntMode::SYNC_BOTH_EDGES).await;
    }
}

impl embedded_hal::digital::ErrorType for ExtiInput<'_> {
    type Error = Infallible;
}

impl embedded_hal::digital::InputPin for ExtiInput<'_> {
    #[inline]
    fn is_high(&mut self) -> Result<bool, Self::Error> {
        Ok(ExtiInput::is_high(self))
    }

    #[inline]
    fn is_low(&mut self) -> Result<bool, Self::Error> {
        Ok(ExtiInput::is_low(self))
    }
}

impl embedded_hal_async::digital::Wait for ExtiInput<'_> {
    async fn wait_for_high(&mut self) -> Result<(), Self::Error> {
        ExtiInput::wait_for_high(self).await;
        Ok(())
    }

    async fn wait_for_low(&mut self) -> Result<(), Self::Error> {
        ExtiInput::wait_for_low(self).await;
        Ok(())
    }

    async fn wait_for_rising_edge(&mut self) -> Result<(), Self::Error> {
        ExtiInput::wait_for_rising_edge(self).await;
        Ok(())
    }

    async fn wait_for_falling_edge(&mut self) -> Result<(), Self::Error> {
        ExtiInput::wait_for_falling_edge(self).await;
        Ok(())
    }

    async fn wait_for_any_edge(&mut self) -> Result<(), Self::Error> {
        ExtiInput::wait_for_any_edge(self).await;
        Ok(())
    }
}
