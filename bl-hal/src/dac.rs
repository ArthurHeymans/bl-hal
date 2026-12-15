//! General-purpose 12-bit Dual-Channel DAC (GPDAC) driver for BL616/BL618.
//!
//! Hardware notes (ref: `bouffalo_sdk` `bflb_dac.c`, `bl616_glb.c`, `dac_reg.h`):
//! - Two independent 12-bit channels (`Channel::A` on `P3`, `Channel::B` on `P2`)
//!   controlled via `GLB.dac_cfg0..3` (`0x2000_0120..0x12C`) and `GPIP.gpdac_config`
//!   (`0x2000_2040`).
//! - Clocked from `DIG_512K_CLK` (configured from `XCLK` by `clocks::init`) divided by
//!   [`ClkDiv`].
//! - Voltage reference is encoded in the type parameter `V`:
//!   - [`InternalRef`]: internal bandgap reference (`200 mV..=1800 mV` across `0..=4095`).
//!   - [`ExternalRef`]: external reference on `P28` (`0.1 * Vref .. 0.9 * Vref`); requires
//!     claiming `P28` via [`Dac::new_external_vref`].
//! - Both channels support internal loopback to GPADC (`adc::Channel::DacA` /
//!   `adc::Channel::DacB`) without driving external pads.

use core::marker::PhantomData;

use embassy_hal_internal::Peri;

use crate::pac;
use crate::pac::glb::vals::GpioFunc;
use crate::peripherals;

/// Maximum 12-bit DAC code (`4095`).
/// Note: `glb_reg.h` defines 12-bit `a_data`/`b_data` fields and `bflb_dac.h` uses `x = 4096`.
pub const MAX_RAW: u16 = 0x0FFF;

/// Internal reference lower bound in millivolts (`0.2 V`).
pub const INTERNAL_VREF_MIN_MV: u16 = 200;

/// Internal reference upper bound in millivolts (`1.8 V`).
pub const INTERNAL_VREF_MAX_MV: u16 = 1800;

/// DAC output channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// Channel A (external pad `P3`, internal GPADC loopback `adc::Channel::DacA`).
    A,
    /// Channel B (external pad `P2`, internal GPADC loopback `adc::Channel::DacB`).
    B,
}

/// GPDAC clock divider relative to `DIG_512K_CLK` (~512 kHz).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum ClkDiv {
    /// `DIG_512K / 1` (~512 kHz).
    Div1 = 4,
    /// `DIG_512K / 16` (~32 kHz).
    #[default]
    Div16 = 0,
    /// `DIG_512K / 32` (~16 kHz).
    Div32 = 1,
    /// `DIG_512K / 64` (~8 kHz).
    Div64 = 3,
}

/// Sealed trait for DAC voltage reference typestates.
trait SealedVrefKind {
    const EXTERNAL: bool;
}

/// Typestate marker for DAC voltage reference mode.
#[allow(private_bounds)]
pub trait VrefKind: SealedVrefKind {}

/// Internal bandgap voltage reference (`200 mV..=1800 mV`).
pub struct InternalRef;
impl SealedVrefKind for InternalRef {
    const EXTERNAL: bool = false;
}
impl VrefKind for InternalRef {}

/// External voltage reference supplied on `P28` (`0.1 * Vref .. 0.9 * Vref`).
pub struct ExternalRef;
impl SealedVrefKind for ExternalRef {
    const EXTERNAL: bool = true;
}
impl VrefKind for ExternalRef {}

/// GPDAC initialization configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Config {
    pub clk_div: ClkDiv,
}

/// General-purpose 12-bit dual-channel DAC driver.
pub struct Dac<'d, V: VrefKind = InternalRef> {
    _peri: Peri<'d, peripherals::GPDAC>,
    _vref: PhantomData<V>,
}

/// Convert a target millivolt value (`200..=1800 mV`, clamped) to a 12-bit DAC code
/// under [`InternalRef`].
#[inline]
pub const fn internal_mv_to_raw(mv: u16) -> u16 {
    let clamped = if mv < INTERNAL_VREF_MIN_MV {
        INTERNAL_VREF_MIN_MV
    } else if mv > INTERNAL_VREF_MAX_MV {
        INTERNAL_VREF_MAX_MV
    } else {
        mv
    };
    let span = (INTERNAL_VREF_MAX_MV - INTERNAL_VREF_MIN_MV) as u32;
    let raw = ((clamped - INTERNAL_VREF_MIN_MV) as u32 * 4096 + (span / 2)) / span;
    if raw > MAX_RAW as u32 {
        MAX_RAW
    } else {
        raw as u16
    }
}

/// Convert a 12-bit DAC code (`0..=4095`, clamped) to expected output millivolts
/// under [`InternalRef`].
#[inline]
pub const fn raw_to_internal_mv(raw: u16) -> u16 {
    let clamped = if raw > MAX_RAW { MAX_RAW } else { raw } as u32;
    let span = (INTERNAL_VREF_MAX_MV - INTERNAL_VREF_MIN_MV) as u32;
    INTERNAL_VREF_MIN_MV + ((clamped * span + 2048) / 4096) as u16
}

fn configure_analog_pad(pin: usize) {
    pac::GLB.gpio_cfg(pin).modify(|w| {
        w.set_ie(false);
        w.set_oe(false);
        w.set_pu(false);
        w.set_pd(false);
        w.set_smt(true);
        w.set_drv(0);
        w.set_func_sel(GpioFunc::ANALOG);
    });
}

#[inline(always)]
fn reset_nop_delay() {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("nop", "nop", "nop", "nop", options(nomem, nostack));
    }
    #[cfg(not(target_arch = "riscv32"))]
    for _ in 0..4 {
        core::hint::spin_loop();
    }
}

impl<'d> Dac<'d, InternalRef> {
    /// Initialize the GPDAC peripheral using the internal bandgap voltage reference
    /// (`200 mV..=1800 mV`).
    pub fn new(peri: Peri<'d, peripherals::GPDAC>, config: Config) -> Self {
        Self::init_hw(peri, config)
    }

    /// Set output voltage in millivolts (`200..=1800 mV`, clamped) under the internal
    /// reference, returning the 12-bit code written.
    pub fn set_internal_mv(&mut self, ch: Channel, mv: u16) -> u16 {
        let raw = internal_mv_to_raw(mv);
        self.set_raw(ch, raw);
        raw
    }
}

impl<'d> Dac<'d, ExternalRef> {
    /// Initialize the GPDAC peripheral with an external voltage reference on `P28`.
    pub fn new_external_vref(
        peri: Peri<'d, peripherals::GPDAC>,
        _vref_pin: Peri<'d, peripherals::P28>,
        config: Config,
    ) -> Self {
        configure_analog_pad(28);
        Self::init_hw(peri, config)
    }
}

impl<'d, V: VrefKind> Dac<'d, V> {
    fn init_hw(peri: Peri<'d, peripherals::GPDAC>, config: Config) -> Self {
        pac::GLB.cgen_cfg1().modify(|w| w.set_gpip(true));

        // Analog reset sequence matching bflb_dac_init().
        pac::GLB
            .dac_cfg0()
            .modify(|w| w.set_gpdaca_rstn_ana(false));
        reset_nop_delay();
        pac::GLB
            .dac_cfg0()
            .modify(|w| w.set_gpdacb_rstn_ana(false));
        reset_nop_delay();
        pac::GLB.dac_cfg0().modify(|w| {
            w.set_gpdaca_rstn_ana(true);
            w.set_gpdacb_rstn_ana(true);
            w.set_ref_sel(V::EXTERNAL);
        });

        pac::GPIP.gpdac_config().write(|w| {
            w.set_en(true);
            w.set_mode(config.clk_div as u8);
            w.set_ch_a_sel(0);
            w.set_ch_b_sel(0);
        });
        pac::GPIP
            .gpdac_dma_config()
            .modify(|w| w.set_tx_en(false));

        Self {
            _peri: peri,
            _vref: PhantomData,
        }
    }

    /// Enable a DAC channel routed to the internal GPADC mux (`adc::Channel::DacA` /
    /// `adc::Channel::DacB`) without driving the external GPIO pad.
    pub fn enable_channel_internal(&mut self, ch: Channel) {
        match ch {
            Channel::A => {
                pac::GLB.dac_cfg1().modify(|w| {
                    w.set_a_en(true);
                    w.set_ioa_en(false);
                });
            }
            Channel::B => {
                pac::GLB.dac_cfg2().modify(|w| {
                    w.set_b_en(true);
                    w.set_iob_en(false);
                });
            }
        }
    }

    /// Enable DAC channel A and route it to its external analog pad (`P3`).
    pub fn enable_channel_a_pin(&mut self, _pin: Peri<'d, peripherals::P3>) {
        configure_analog_pad(3);
        pac::GLB.dac_cfg1().modify(|w| {
            w.set_a_en(true);
            w.set_ioa_en(true);
        });
    }

    /// Enable DAC channel B and route it to its external analog pad (`P2`).
    pub fn enable_channel_b_pin(&mut self, _pin: Peri<'d, peripherals::P2>) {
        configure_analog_pad(2);
        pac::GLB.dac_cfg2().modify(|w| {
            w.set_b_en(true);
            w.set_iob_en(true);
        });
    }

    /// Disable a DAC channel (both analog core and external pad output).
    pub fn disable_channel(&mut self, ch: Channel) {
        match ch {
            Channel::A => {
                pac::GLB.dac_cfg1().modify(|w| {
                    w.set_a_en(false);
                    w.set_ioa_en(false);
                });
            }
            Channel::B => {
                pac::GLB.dac_cfg2().modify(|w| {
                    w.set_b_en(false);
                    w.set_iob_en(false);
                });
            }
        }
    }

    /// Write a 12-bit raw code (`0..=4095`, values above `MAX_RAW` are clamped).
    pub fn set_raw(&mut self, ch: Channel, value: u16) {
        let clamped = value.min(MAX_RAW);
        pac::GLB.dac_cfg3().modify(|w| match ch {
            Channel::A => w.set_a_data(clamped),
            Channel::B => w.set_b_data(clamped),
        });
    }

    /// Read back the currently programmed 12-bit code for `ch`.
    pub fn raw(&self, ch: Channel) -> u16 {
        let r = pac::GLB.dac_cfg3().read();
        match ch {
            Channel::A => r.a_data(),
            Channel::B => r.b_data(),
        }
    }
}

impl<V: VrefKind> Drop for Dac<'_, V> {
    fn drop(&mut self) {
        self.disable_channel(Channel::A);
        self.disable_channel(Channel::B);
        pac::GPIP.gpdac_config().modify(|w| w.set_en(false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_mv_round_trip() {
        assert_eq!(internal_mv_to_raw(0), 0);
        assert_eq!(internal_mv_to_raw(200), 0);
        assert_eq!(internal_mv_to_raw(1000), 2048);
        assert_eq!(internal_mv_to_raw(1800), MAX_RAW);
        assert_eq!(internal_mv_to_raw(2500), MAX_RAW);

        assert_eq!(raw_to_internal_mv(0), 200);
        assert_eq!(raw_to_internal_mv(2048), 1000);
        assert_eq!(raw_to_internal_mv(MAX_RAW), 1800);
    }
}
