//! Infrared Receiver (IRRX) driver for BL616/BL618.
//!
//! Hardware notes (ref: `bouffalo_sdk` `bflb_ir.c`, `ir_reg.h`, `bl616_glb.c`):
//! - BL616/BL618 implement hardware **IRRX only** (no IRTX block).
//! - Protocol mode is encoded in the type parameter `P`:
//!   - [`Nec`]: hardware NEC protocol decoder (`receive` / `blocking_receive`).
//!   - [`Rc5`]: hardware Philips RC-5 decoder (`receive` / `blocking_receive`).
//!   - [`Swm`]: raw 16-bit pulse-width FIFO capture (`receive_swm` / `blocking_receive_swm`).
//! - Input pad is selected via `GLB.ir_cfg1().ir_rx_gpio_sel` (`1..=15` maps to
//!   `GPIO9..=GPIO23`, enforced at compile time via [`IrRxPin`]).
//! - Clocked from `XCLK / (ir_clk_div + 1)` (`GLB.ir_cfg0`), defaulting to 2 MHz.

use core::future::poll_fn;
use core::marker::PhantomData;
use core::task::Poll;

use embassy_hal_internal::Peri;
use embassy_sync::waitqueue::AtomicWaker;

use crate::gpio::Pin;
use crate::interrupt::typelevel::{Binding, Handler, IRRX, Interrupt};
use crate::mode::{Async, Blocking, Mode};
use crate::pac;
use crate::pac::glb::vals::GpioFunc;
use crate::pac::ir::vals::IrrxMode;
use crate::peripherals::IR;

static WAKER: AtomicWaker = AtomicWaker::new();

/// Sealed marker for GPIO pins routable to IRRX (`P9..=P23`).
pub(crate) trait SealedIrRxPin: Pin {}

/// GPIO pin that can be routed to the BL616/BL618 IRRX input mux (`P9..=P23`).
#[allow(private_bounds)]
pub trait IrRxPin: SealedIrRxPin {}

/// Sealed marker for IRRX hardware protocol modes.
trait SealedProtocol {
    const HW_MODE: IrrxMode;
}

/// Typestate marker for an IRRX protocol ([`Nec`], [`Rc5`], or [`Swm`]).
#[allow(private_bounds)]
pub trait Protocol: SealedProtocol {}

/// Typestate marker for hardware word-decoding protocols ([`Nec`] and [`Rc5`]).
pub trait WordProtocol: Protocol {}

/// Hardware NEC protocol decoder.
pub struct Nec;
impl SealedProtocol for Nec {
    const HW_MODE: IrrxMode = IrrxMode::NEC;
}
impl Protocol for Nec {}
impl WordProtocol for Nec {}

/// Hardware Philips RC-5 protocol decoder.
pub struct Rc5;
impl SealedProtocol for Rc5 {
    const HW_MODE: IrrxMode = IrrxMode::RC5;
}
impl Protocol for Rc5 {}
impl WordProtocol for Rc5 {}

/// Software pulse-width measurement (SWM) mode via the 64-entry 16-bit RX FIFO.
pub struct Swm;
impl SealedProtocol for Swm {
    const HW_MODE: IrrxMode = IrrxMode::SWM;
}
impl Protocol for Swm {}

/// IRRX input signal polarity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Polarity {
    /// Active-low input (standard demodulating IR receiver modules, `in_inv = true`).
    #[default]
    ActiveLow,
    /// Active-high input (`in_inv = false`).
    ActiveHigh,
}

/// Common IRRX receiver configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    pub polarity: Polarity,
    /// Optional hardware deglitch filter count (`1..=15` IR clock cycles).
    pub deglitch: Option<u8>,
    /// Target IR peripheral clock in Hz (default 2 MHz).
    pub target_clk_hz: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            polarity: Polarity::ActiveLow,
            deglitch: None,
            target_clk_hz: 2_000_000,
        }
    }
}

/// SWM pulse-width capture parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwmConfig {
    /// Idle end-of-frame threshold in IR clock cycles.
    pub end_threshold: u16,
    /// FIFO ready interrupt watermark (`0..=63`).
    pub fifo_threshold: u8,
}

impl Default for SwmConfig {
    fn default() -> Self {
        Self {
            end_threshold: 10_000,
            fifo_threshold: 4,
        }
    }
}

/// Configuration validation error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    /// Requested `target_clk_hz` is zero or outside the 6-bit divider range for `XCLK`.
    ClockOutOfRange,
    /// Computed NEC/RC-5 pulse-width threshold exceeds the 16-bit register field.
    ThresholdOverflow,
    /// Deglitch filter count is outside `1..=15`.
    InvalidDeglitch,
    /// SWM FIFO threshold exceeds the 6-bit field (`0..=63`).
    InvalidFifoThreshold,
}

/// Error returned by SWM capture when pulse samples were lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwmError {
    /// The 64-entry hardware RX FIFO overflowed before software drained it.
    FifoOverflow,
    /// Caller buffer was too small; `written` samples were stored out of `total` captured.
    Truncated { written: usize, total: usize },
}

/// Decoded NEC or RC-5 frame returned by hardware IRRX.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    /// Number of decoded bits (`0..=64`, typically 32 for NEC, 13 for RC-5).
    pub bits: u8,
    /// Raw decoded bitfield (LSB first).
    pub data: u64,
}

/// Validated standard 32-bit NEC frame (`address`, `command`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NecFrame {
    pub address: u8,
    pub command: u8,
}

impl Frame {
    /// Return the lower 32 bits of the decoded frame.
    #[inline]
    pub const fn data32(&self) -> u32 {
        self.data as u32
    }

    /// Decode a standard 32-bit NEC frame, verifying inverse address and command bytes.
    #[inline]
    pub const fn nec(&self) -> Option<NecFrame> {
        if self.bits != 32 {
            return None;
        }
        let raw = self.data as u32;
        let addr = (raw & 0xFF) as u8;
        let addr_inv = ((raw >> 8) & 0xFF) as u8;
        let cmd = ((raw >> 16) & 0xFF) as u8;
        let cmd_inv = ((raw >> 24) & 0xFF) as u8;
        if (addr ^ addr_inv) == 0xFF && (cmd ^ cmd_inv) == 0xFF {
            Some(NecFrame {
                address: addr,
                command: cmd,
            })
        } else {
            None
        }
    }
}

/// Compute the 6-bit `GLB.ir_cfg0.ir_clk_div` and resulting IR clock Hz from `xclk_hz`.
pub const fn ir_clock_div(xclk_hz: u32, target_hz: u32) -> Result<(u8, u32), ConfigError> {
    if target_hz == 0 || xclk_hz == 0 || target_hz > xclk_hz {
        return Err(ConfigError::ClockOutOfRange);
    }
    let min_hz = xclk_hz / 64;
    if target_hz < min_hz {
        return Err(ConfigError::ClockOutOfRange);
    }
    let div_plus_one = (xclk_hz + target_hz / 2) / target_hz;
    if div_plus_one == 0 || div_plus_one > 64 {
        return Err(ConfigError::ClockOutOfRange);
    }
    let div = (div_plus_one - 1) as u8;
    let actual_hz = xclk_hz / (div as u32 + 1);
    Ok((div, actual_hz))
}

/// Compute checked `(data_th, end_th)` register thresholds for NEC or RC-5.
pub const fn word_pulse_thresholds(
    mode: IrrxMode,
    ir_clk_hz: u32,
) -> Result<(u16, u16), ConfigError> {
    let (data_th, end_th) = match mode {
        IrrxMode::NEC => (
            (ir_clk_hz / 588).saturating_sub(1),
            (ir_clk_hz / 222).saturating_sub(1),
        ),
        IrrxMode::RC5 => (
            (ir_clk_hz / 750).saturating_sub(1),
            (ir_clk_hz / 400).saturating_sub(1),
        ),
        _ => return Ok((0, 0)),
    };
    if data_th > u16::MAX as u32 || end_th > u16::MAX as u32 {
        return Err(ConfigError::ThresholdOverflow);
    }
    Ok((data_th as u16, end_th as u16))
}

/// Interrupt handler for [`IrRx`] in [`Async`] mode, bound to `IRRX` (IRQ 36).
pub struct InterruptHandler;

impl Handler<IRRX> for InterruptHandler {
    unsafe fn on_interrupt() {
        pac::IR.irrx_int_sts().modify(|w| {
            w.set_end_clr(false);
            w.set_end_mask(true);
            w.set_frdy_mask(true);
        });
        WAKER.wake();
    }
}

/// Mask all IRRX interrupt sources and clear any latched END interrupt.
#[inline]
fn mask_and_clear_irrx_int(end_en: bool, frdy_en: bool) {
    critical_section::with(|_| {
        pac::IR.irrx_int_sts().write(|w| {
            w.set_end_mask(true);
            w.set_frdy_mask(true);
            w.set_fer_mask(true);
            w.set_end_en(end_en);
            w.set_frdy_en(frdy_en);
            w.set_fer_en(false);
            w.set_end_clr(true);
        });
    });
}

struct RxDropGuard;

impl Drop for RxDropGuard {
    fn drop(&mut self) {
        pac::IR.irrx_config().modify(|w| w.set_en(false));
        mask_and_clear_irrx_int(false, false);
    }
}

/// Hardware Infrared Receiver (IRRX) driver parameterized by execution [`Mode`] and [`Protocol`].
pub struct IrRx<'d, M: Mode, P: Protocol> {
    peri: Peri<'d, IR>,
    pin: u8,
    config: Config,
    ir_clk_hz: u32,
    _mode: PhantomData<M>,
    _proto: PhantomData<P>,
}

impl<'d> IrRx<'d, Blocking, Nec> {
    /// Create a blocking NEC receiver on a valid `P9..=P23` input pin.
    pub fn new_blocking_nec<P: IrRxPin>(
        peri: Peri<'d, IR>,
        pin: Peri<'d, P>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        Self::new_inner(peri, pin.pin(), config, None)
    }
}

impl<'d> IrRx<'d, Blocking, Rc5> {
    /// Create a blocking RC-5 receiver on a valid `P9..=P23` input pin.
    pub fn new_blocking_rc5<P: IrRxPin>(
        peri: Peri<'d, IR>,
        pin: Peri<'d, P>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        Self::new_inner(peri, pin.pin(), config, None)
    }
}

impl<'d> IrRx<'d, Blocking, Swm> {
    /// Create a blocking SWM pulse-width receiver on a valid `P9..=P23` input pin.
    pub fn new_blocking_swm<P: IrRxPin>(
        peri: Peri<'d, IR>,
        pin: Peri<'d, P>,
        config: Config,
        swm: SwmConfig,
    ) -> Result<Self, ConfigError> {
        Self::new_inner(peri, pin.pin(), config, Some(swm))
    }
}

impl<'d> IrRx<'d, Async, Nec> {
    /// Create an interrupt-driven async NEC receiver on a valid `P9..=P23` input pin.
    pub fn new_nec<P: IrRxPin>(
        peri: Peri<'d, IR>,
        pin: Peri<'d, P>,
        _irq: impl Binding<IRRX, InterruptHandler>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        let this = Self::new_inner(peri, pin.pin(), config, None)?;
        crate::rt::enable_irq(IRRX::IRQ);
        Ok(this)
    }
}

impl<'d> IrRx<'d, Async, Rc5> {
    /// Create an interrupt-driven async RC-5 receiver on a valid `P9..=P23` input pin.
    pub fn new_rc5<P: IrRxPin>(
        peri: Peri<'d, IR>,
        pin: Peri<'d, P>,
        _irq: impl Binding<IRRX, InterruptHandler>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        let this = Self::new_inner(peri, pin.pin(), config, None)?;
        crate::rt::enable_irq(IRRX::IRQ);
        Ok(this)
    }
}

impl<'d> IrRx<'d, Async, Swm> {
    /// Create an interrupt-driven async SWM pulse-width receiver on a valid `P9..=P23` input pin.
    pub fn new_swm<P: IrRxPin>(
        peri: Peri<'d, IR>,
        pin: Peri<'d, P>,
        _irq: impl Binding<IRRX, InterruptHandler>,
        config: Config,
        swm: SwmConfig,
    ) -> Result<Self, ConfigError> {
        let this = Self::new_inner(peri, pin.pin(), config, Some(swm))?;
        crate::rt::enable_irq(IRRX::IRQ);
        Ok(this)
    }
}

impl<'d, P: WordProtocol> IrRx<'d, Async, P> {
    /// Asynchronously wait for one NEC or RC-5 frame (wakes on hardware `IRRX_END_INT`).
    pub async fn receive(&mut self) -> Frame {
        self.prepare_rx(false);
        let _guard = RxDropGuard;

        poll_fn(|cx| {
            WAKER.register(cx.waker());
            if pac::IR.irrx_int_sts().read().end_int() {
                Poll::Ready(())
            } else {
                critical_section::with(|_| {
                    pac::IR.irrx_int_sts().modify(|w| {
                        w.set_end_clr(false);
                        w.set_end_mask(false);
                    });
                });
                if pac::IR.irrx_int_sts().read().end_int() {
                    critical_section::with(|_| {
                        pac::IR.irrx_int_sts().modify(|w| {
                            w.set_end_clr(false);
                            w.set_end_mask(true);
                        });
                    });
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            }
        })
        .await;

        self.finish_word_rx()
    }
}

impl<'d> IrRx<'d, Async, Swm> {
    /// Asynchronously capture raw SWM pulse widths (in IR clock ticks) until end-of-frame.
    ///
    /// Returns the number of samples written into `buf`, or [`SwmError`] if the hardware
    /// FIFO overflowed or the capture exceeded `buf.len()`.
    pub async fn receive_swm(&mut self, buf: &mut [u16]) -> Result<usize, SwmError> {
        self.prepare_rx(true);
        let _guard = RxDropGuard;
        let mut written = 0usize;
        let mut discarded = 0usize;

        poll_fn(|cx| {
            WAKER.register(cx.waker());
            drain_swm_fifo(buf, &mut written, &mut discarded);
            if pac::IR.irrx_int_sts().read().end_int() {
                return Poll::Ready(());
            }
            critical_section::with(|_| {
                pac::IR.irrx_int_sts().modify(|w| {
                    w.set_end_clr(false);
                    w.set_end_mask(false);
                    w.set_frdy_mask(false);
                });
            });
            if pac::IR.irrx_int_sts().read().end_int() {
                critical_section::with(|_| {
                    pac::IR.irrx_int_sts().modify(|w| {
                        w.set_end_clr(false);
                        w.set_end_mask(true);
                        w.set_frdy_mask(true);
                    });
                });
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;

        self.finish_swm_rx(buf, written, discarded)
    }
}

impl<'d, M: Mode, P: WordProtocol> IrRx<'d, M, P> {
    /// Blocking receive of one NEC or RC-5 frame.
    pub fn blocking_receive(&mut self) -> Frame {
        self.prepare_rx(false);
        while !pac::IR.irrx_int_sts().read().end_int() {
            core::hint::spin_loop();
        }
        self.finish_word_rx()
    }
}

impl<'d, M: Mode> IrRx<'d, M, Swm> {
    /// Blocking capture of SWM pulse widths (in IR clock ticks) until end-of-frame.
    pub fn blocking_receive_swm(&mut self, buf: &mut [u16]) -> Result<usize, SwmError> {
        self.prepare_rx(true);
        let mut written = 0usize;
        let mut discarded = 0usize;
        while !pac::IR.irrx_int_sts().read().end_int() {
            drain_swm_fifo(buf, &mut written, &mut discarded);
        }
        self.finish_swm_rx(buf, written, discarded)
    }
}

impl<'d, M: Mode, P: Protocol> IrRx<'d, M, P> {
    fn new_inner(
        peri: Peri<'d, IR>,
        pin: u8,
        config: Config,
        swm: Option<SwmConfig>,
    ) -> Result<Self, ConfigError> {
        let ir_clk_hz = apply_config(P::HW_MODE, pin, config, swm)?;
        Ok(Self {
            peri,
            pin,
            config,
            ir_clk_hz,
            _mode: PhantomData,
            _proto: PhantomData,
        })
    }

    /// Switch this receiver into hardware NEC decoding mode, returning `self` untouched on error.
    pub fn into_nec(self) -> Result<IrRx<'d, M, Nec>, (Self, ConfigError)> {
        self.transition(None)
    }

    /// Switch this receiver into hardware RC-5 decoding mode, returning `self` untouched on error.
    pub fn into_rc5(self) -> Result<IrRx<'d, M, Rc5>, (Self, ConfigError)> {
        self.transition(None)
    }

    /// Switch this receiver into raw SWM pulse-width capture mode, returning `self` untouched on error.
    pub fn into_swm(self, swm: SwmConfig) -> Result<IrRx<'d, M, Swm>, (Self, ConfigError)> {
        self.transition(Some(swm))
    }

    fn transition<P2: Protocol>(
        self,
        swm: Option<SwmConfig>,
    ) -> Result<IrRx<'d, M, P2>, (Self, ConfigError)> {
        let ir_clk_hz = match apply_config(P2::HW_MODE, self.pin, self.config, swm) {
            Ok(hz) => hz,
            Err(e) => return Err((self, e)),
        };
        // Transfer ownership without running Drop on the old typestate wrapper.
        let this = core::mem::ManuallyDrop::new(self);
        // SAFETY: `this` is wrapped in `ManuallyDrop` and never used again, so moving
        // `this.peri` out by value transfers unique ownership without double-drop.
        let peri = unsafe { core::ptr::read(&this.peri) };
        Ok(IrRx {
            peri,
            pin: this.pin,
            config: this.config,
            ir_clk_hz,
            _mode: PhantomData,
            _proto: PhantomData,
        })
    }

    /// Actual IR peripheral clock frequency in Hz.
    #[inline]
    pub fn ir_clock_hz(&self) -> u32 {
        self.ir_clk_hz
    }

    fn prepare_rx(&mut self, clear_fifo: bool) {
        pac::IR.irrx_config().modify(|w| w.set_en(false));
        if clear_fifo {
            pac::IR
                .ir_fifo_config_0()
                .modify(|w| w.set_rx_fifo_clr(true));
        }
        mask_and_clear_irrx_int(true, clear_fifo);
        pac::IR.irrx_config().modify(|w| w.set_en(true));
    }

    fn finish_word_rx(&mut self) -> Frame {
        pac::IR.irrx_config().modify(|w| w.set_en(false));
        mask_and_clear_irrx_int(true, false);
        let bits = pac::IR.irrx_data_count().read().data_cnt();
        let w0 = pac::IR.irrx_data_word0().read();
        let data = if bits <= 32 {
            u64::from(w0)
        } else {
            let w1 = pac::IR.irrx_data_word1().read();
            u64::from(w0) | (u64::from(w1) << 32)
        };
        Frame { bits, data }
    }

    fn finish_swm_rx(
        &mut self,
        buf: &mut [u16],
        mut written: usize,
        mut discarded: usize,
    ) -> Result<usize, SwmError> {
        // Stop capture first, then drain the final FIFO tail before checking status.
        pac::IR.irrx_config().modify(|w| w.set_en(false));
        drain_swm_fifo(buf, &mut written, &mut discarded);
        let overflow = pac::IR.ir_fifo_config_0().read().rx_fifo_overflow();
        let hw_cnt = usize::from(pac::IR.irrx_data_count().read().data_cnt());
        mask_and_clear_irrx_int(true, false);
        if overflow {
            return Err(SwmError::FifoOverflow);
        }
        let total = (written + discarded).max(hw_cnt);
        if discarded > 0 || total > written {
            return Err(SwmError::Truncated { written, total });
        }
        Ok(written)
    }
}

fn apply_config(
    hw_mode: IrrxMode,
    pin: u8,
    config: Config,
    swm: Option<SwmConfig>,
) -> Result<u32, ConfigError> {
    if let Some(cnt) = config.deglitch
        && (cnt == 0 || cnt > 15)
    {
        return Err(ConfigError::InvalidDeglitch);
    }
    if let Some(s) = swm
        && s.fifo_threshold > 63
    {
        return Err(ConfigError::InvalidFifoThreshold);
    }

    let xclk_hz = crate::clocks::clocks().xclk_hz;
    let (div, actual_hz) = ir_clock_div(xclk_hz, config.target_clk_hz)?;
    let (data_th, end_th) = match swm {
        Some(s) => (0, s.end_threshold),
        None => word_pulse_thresholds(hw_mode, actual_hz)?,
    };

    // Gate AHB clock to IR peripheral.
    pac::GLB.cgen_cfg1().modify(|w| w.set_ir(true));

    // Configure pad as input with Schmitt trigger and polarity-appropriate bias.
    let active_low = matches!(config.polarity, Polarity::ActiveLow);
    pac::GLB.gpio_cfg(usize::from(pin)).modify(|w| {
        w.set_ie(true);
        w.set_oe(false);
        w.set_smt(true);
        w.set_pu(active_low);
        w.set_pd(!active_low);
        w.set_func_sel(GpioFunc::GPIO);
    });

    // Route GPIO9..=GPIO23 to IRRX input mux (GLB_IR_RX_GPIO_SEL = pin - 8).
    pac::GLB
        .ir_cfg1()
        .modify(|w| w.set_ir_rx_gpio_sel(pin.saturating_sub(8)));

    pac::IR.irrx_config().modify(|w| w.set_en(false));

    pac::GLB.ir_cfg0().modify(|w| w.set_ir_clk_en(false));
    pac::GLB.ir_cfg0().modify(|w| w.set_ir_clk_div(div));
    pac::GLB.ir_cfg0().modify(|w| w.set_ir_clk_en(true));

    pac::IR.irrx_config().modify(|w| {
        w.set_en(false);
        w.set_mode(hw_mode);
        w.set_in_inv(active_low);
        match config.deglitch {
            Some(cnt) => {
                w.set_deg_en(true);
                w.set_deg_cnt(cnt);
            }
            None => {
                w.set_deg_en(false);
                w.set_deg_cnt(0);
            }
        }
    });

    pac::IR.irrx_pw_config().write(|w| {
        w.set_data_th(data_th);
        w.set_end_th(end_th);
    });

    let fifo_th = swm.map_or(0, |s| s.fifo_threshold);
    pac::IR
        .ir_fifo_config_1()
        .modify(|w| w.set_rx_fifo_th(fifo_th));
    pac::IR
        .ir_fifo_config_0()
        .modify(|w| w.set_rx_fifo_clr(true));

    mask_and_clear_irrx_int(true, swm.is_some());

    Ok(actual_hz)
}

fn drain_swm_fifo(buf: &mut [u16], written: &mut usize, discarded: &mut usize) {
    while pac::IR.ir_fifo_config_1().read().rx_fifo_cnt() > 0 {
        let sample = pac::IR.ir_fifo_rdata().read().rdata();
        if *written < buf.len() {
            buf[*written] = sample;
            *written += 1;
        } else {
            *discarded += 1;
        }
    }
}

impl<M: Mode, P: Protocol> Drop for IrRx<'_, M, P> {
    fn drop(&mut self) {
        if M::IS_ASYNC {
            crate::rt::disable_irq(IRRX::IRQ);
        }
        pac::IR.irrx_config().modify(|w| w.set_en(false));
        mask_and_clear_irrx_int(false, false);
        pac::GLB.ir_cfg1().modify(|w| w.set_ir_rx_gpio_sel(0));
        pac::GLB.ir_cfg0().modify(|w| w.set_ir_clk_en(false));
        pac::GLB.gpio_cfg(usize::from(self.pin)).modify(|w| {
            w.set_ie(false);
            w.set_pu(false);
            w.set_pd(false);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ir_clock_div_validates_bounds() {
        assert_eq!(ir_clock_div(40_000_000, 2_000_000), Ok((19, 2_000_000)));
        assert_eq!(ir_clock_div(40_000_000, 0), Err(ConfigError::ClockOutOfRange));
        assert_eq!(
            ir_clock_div(40_000_000, 100_000),
            Err(ConfigError::ClockOutOfRange)
        );
    }

    #[test]
    fn rejects_clock_that_overflows_nec_end_threshold() {
        // At 20 MHz, NEC end_th = 20_000_000 / 222 - 1 = 90_089 > u16::MAX.
        assert_eq!(
            word_pulse_thresholds(IrrxMode::NEC, 20_000_000),
            Err(ConfigError::ThresholdOverflow)
        );
        // At 2 MHz, both NEC thresholds fit comfortably in u16.
        assert!(word_pulse_thresholds(IrrxMode::NEC, 2_000_000).is_ok());
    }

    #[test]
    fn nec_frame_validation() {
        // 0xE916_FF00: addr=0x00, ~addr=0xFF, cmd=0x16, ~cmd=0xE9 (Bouffalo SDK vector).
        let f = Frame {
            bits: 32,
            data: 0xE916_FF00,
        };
        assert_eq!(
            f.nec(),
            Some(NecFrame {
                address: 0x00,
                command: 0x16,
            })
        );
        let bad = Frame {
            bits: 32,
            data: 0xE816_FF00,
        };
        assert_eq!(bad.nec(), None);
    }
}
