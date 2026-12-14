//! General-Purpose ADC (`GPADC`) driver (blocking and interrupt-driven async) for BL616/BL618.

use core::future::poll_fn;
use core::marker::PhantomData;
use core::task::Poll;

use embassy_sync::waitqueue::AtomicWaker;

use crate::Peri;
use crate::interrupt::typelevel::{Binding, GPADC_DMA, Handler, Interrupt as _};
use crate::mode::{Async, Blocking, Mode};
use crate::pac;
use crate::peripherals::GPADC;

const TIMEOUT_SPINS: u32 = 2_000_000;

static WAKER: AtomicWaker = AtomicWaker::new();

/// GPADC input channel selection (matches `bouffalo_sdk` `bflb_adc.h`).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Ch0 = 0,
    Ch1 = 1,
    Ch2 = 2,
    Ch3 = 3,
    Ch4 = 4,
    Ch5 = 5,
    Ch6 = 6,
    Ch7 = 7,
    Ch8 = 8,
    Ch9 = 9,
    Ch10 = 10,
    DacA = 12,
    DacB = 13,
    TsenP = 14,
    TsenN = 15,
    Vref = 16,
    VbatHalf = 18,
    Gnd = 23,
}

/// GPADC conversion resolution.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Resolution {
    Bits12 = 0,
    Bits14 = 2,
    #[default]
    Bits16 = 4,
}

impl Resolution {
    const fn shift(self) -> u32 {
        match self {
            Self::Bits12 => 4,
            Self::Bits14 => 2,
            Self::Bits16 => 0,
        }
    }

    const fn max_code(self) -> u16 {
        match self {
            Self::Bits12 => 4095,
            Self::Bits14 => 16383,
            Self::Bits16 => 65535,
        }
    }

    const fn full_scale_div(self) -> u32 {
        match self {
            Self::Bits12 => 4096,
            Self::Bits14 => 16384,
            Self::Bits16 => 65536,
        }
    }
}

/// GPADC internal reference voltage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Vref {
    /// 3.2 V reference.
    #[default]
    V3P2,
    /// 2.0 V reference.
    V2P0,
}

impl Vref {
    const fn millivolts(self) -> u32 {
        match self {
            Self::V3P2 => 3200,
            Self::V2P0 => 2000,
        }
    }
}

/// GPADC internal clock divider ratio.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClkDiv {
    Div4 = 1,
    Div8 = 2,
    Div12 = 3,
    Div16 = 4,
    Div20 = 5,
    Div24 = 6,
    #[default]
    Div32 = 7,
}

/// GPADC configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Config {
    pub resolution: Resolution,
    pub vref: Vref,
    pub clk_div: ClkDiv,
}

/// GPADC temperature sensor diode selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TsenMode {
    /// On-die internal temperature diode (`tsext_sel = 0`).
    #[default]
    InternalDiode,
    /// External temperature diode (`tsext_sel = 1`).
    ExternalDiode,
}

/// GPADC conversion error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Timeout,
}

/// Interrupt handler for [`Adc`] in [`Async`] mode, bound to `GPADC_DMA` (IRQ 41).
pub struct InterruptHandler;

impl Handler<GPADC_DMA> for InterruptHandler {
    unsafe fn on_interrupt() {
        pac::GPIP.gpadc_config().modify(|w| w.set_rdy_mask(true));
        WAKER.wake();
    }
}

#[inline]
fn delay_us(us: u64) {
    #[cfg(feature = "time-driver-mtime")]
    {
        let ticks = us
            .saturating_mul(embassy_time_driver::TICK_HZ / 1_000_000)
            .max(1);
        let target = embassy_time_driver::now().saturating_add(ticks);
        while embassy_time_driver::now() < target {
            core::hint::spin_loop();
        }
    }
    #[cfg(not(feature = "time-driver-mtime"))]
    {
        for _ in 0..us.saturating_mul(40) {
            core::hint::spin_loop();
        }
    }
}

fn pulse_clear_gpip_flags(clear_fifo: bool) {
    let cfg = pac::GPIP.gpadc_config();
    cfg.modify(|w| {
        w.set_rdy_clr(false);
        w.set_fifo_overrun_clr(false);
        w.set_fifo_underrun_clr(false);
        w.set_fifo_clr(false);
    });
    cfg.modify(|w| {
        w.set_rdy_clr(true);
        w.set_fifo_overrun_clr(true);
        w.set_fifo_underrun_clr(true);
        w.set_fifo_clr(clear_fifo);
    });
    cfg.modify(|w| {
        w.set_rdy_clr(false);
        w.set_fifo_overrun_clr(false);
        w.set_fifo_underrun_clr(false);
        w.set_fifo_clr(false);
    });
}

fn enable_adc_clock() {
    critical_section::with(|_| {
        pac::GLB.cgen_cfg1().modify(|w| w.set_gpip(true));
        pac::GLB.adc_cfg0().modify(|w| w.set_div_en(false));
        pac::GLB.adc_cfg0().modify(|w| {
            w.set_clk_sel(true); // XCLK
            w.set_clk_div(1); // XCLK / 2 = 20 MHz
        });
        pac::GLB.adc_cfg0().modify(|w| w.set_div_en(true));
    });
}

struct CancelGuard {
    active: bool,
}

impl CancelGuard {
    fn new() -> Self {
        Self { active: true }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if self.active {
            pac::GPIP.gpadc_config().modify(|w| w.set_rdy_mask(true));
            pac::GPADC.cmd().modify(|w| w.set_conv_start(false));
        }
    }
}

/// Restores GPADC analog configuration registers after a TSEN measurement (even on timeout/cancel).
struct TsenGuard {
    saved_cmd: pac::gpadc::regs::Cmd,
    saved_cfg1: pac::gpadc::regs::Config1,
    saved_cfg2: pac::gpadc::regs::Config2,
}

impl TsenGuard {
    fn enter(mode: TsenMode) -> Self {
        let adc = pac::GPADC;
        let saved_cmd = adc.cmd().read();
        let saved_cfg1 = adc.config1().read();
        let saved_cfg2 = adc.config2().read();

        adc.cmd().modify(|w| {
            w.set_conv_start(false);
            w.set_pos_sel(Channel::TsenP as u8);
            w.set_neg_sel(Channel::Gnd as u8);
            w.set_neg_gnd(true);
            w.set_dwa_en(false);
            w.set_mic2_diff(true);
            w.set_chip_sen_pu(false);
            w.set_sen_sel(0);
            w.set_sen_test_en(false);
        });
        adc.config1().modify(|w| {
            w.set_cont_conv_en(true);
            w.set_scan_en(false);
            w.set_dither_en(false);
            w.set_res_sel(Resolution::Bits16 as u8);
            w.set_clk_div_ratio(ClkDiv::Div32 as u8);
        });
        adc.config2().modify(|w| {
            w.set_diff_mode(false);
            w.set_vref_sel(true); // 2.0 V reference required by TSEN formula
            w.set_vbat_en(false);
            w.set_ts_en(true);
            w.set_tsext_sel(mode == TsenMode::ExternalDiode);
            w.set_tsvbe_low(false);
            w.set_pga_vcmi_en(false);
            w.set_test_en(false);
            w.set_test_sel(0);
            w.set_chop_mode(1); // Vref AZ
            w.set_dly_sel(2);
            w.set_pga_vcm(1);
            w.set_pga_os_cal(0);
        });
        delay_us(100);

        Self {
            saved_cmd,
            saved_cfg1,
            saved_cfg2,
        }
    }
}

impl Drop for TsenGuard {
    fn drop(&mut self) {
        pac::GPIP.gpadc_config().modify(|w| w.set_rdy_mask(true));
        let adc = pac::GPADC;
        adc.cmd().modify(|w| w.set_conv_start(false));
        adc.config1().write_value(self.saved_cfg1);
        adc.config2().write_value(self.saved_cfg2);
        let mut cmd = self.saved_cmd;
        cmd.set_conv_start(false);
        adc.cmd().write_value(cmd);
        pulse_clear_gpip_flags(true);
    }
}

/// Convert the two TSEN Vbe readings (`v0` high-current, `v1` low-current) and factory eFuse
/// offset into die temperature in milli-degrees Celsius (`( |v0 - v1| - offset ) / 7.753 °C`).
#[inline]
pub(crate) fn tsen_to_milli_c(v0: u16, v1: u16, offset: u16) -> i32 {
    let diff = i64::from(v0.abs_diff(v1));
    let delta = diff - i64::from(offset);
    ((delta * 1_000_000) / 7753) as i32
}

/// General-Purpose ADC driver, parameterized by [`Blocking`] or [`Async`] mode.
pub struct Adc<'d, M: Mode = Blocking> {
    _peri: Peri<'d, GPADC>,
    config: Config,
    gnd_offset_raw16: u16,
    _mode: PhantomData<M>,
}

impl<'d> Adc<'d, Blocking> {
    /// Create a blocking GPADC driver (no interrupt binding required).
    pub fn new_blocking(peri: Peri<'d, GPADC>, config: Config) -> Self {
        Self::new_inner(peri, config)
    }
}

impl<'d> Adc<'d, Async> {
    /// Create an interrupt-driven async GPADC driver bound to `GPADC_DMA`.
    pub fn new(
        peri: Peri<'d, GPADC>,
        _irq: impl Binding<GPADC_DMA, InterruptHandler>,
        config: Config,
    ) -> Self {
        let adc = Self::new_inner(peri, config);
        crate::rt::enable_irq(GPADC_DMA::IRQ);
        adc
    }

    /// Asynchronously convert a single sample on `channel` and return the scaled raw code.
    pub async fn read_raw(&mut self, channel: Channel) -> Result<u16, Error> {
        let mut guard = CancelGuard::new();
        self.start_single(channel);

        poll_fn(|cx| {
            if pac::GPIP.gpadc_config().read().fifo_data_count() > 0 {
                pac::GPIP.gpadc_config().modify(|w| w.set_rdy_mask(true));
                return Poll::Ready(());
            }
            WAKER.register(cx.waker());
            critical_section::with(|_| {
                pac::GPIP.gpadc_config().modify(|w| w.set_rdy_mask(false));
            });
            if pac::GPIP.gpadc_config().read().fifo_data_count() > 0 {
                pac::GPIP.gpadc_config().modify(|w| w.set_rdy_mask(true));
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;

        let raw = pac::GPIP.gpadc_dma_rdata().read();
        pac::GPADC.cmd().modify(|w| w.set_conv_start(false));
        pulse_clear_gpip_flags(false);
        guard.disarm();
        Ok(self.scale_raw(raw))
    }

    /// Asynchronously convert a single sample on `channel` and return the voltage in millivolts.
    pub async fn read_mv(&mut self, channel: Channel) -> Result<u16, Error> {
        let code = self.read_raw(channel).await?;
        Ok(self.code_to_mv(code))
    }

    /// Asynchronously measure the internal VBAT supply rail in millivolts (via VBAT/2 divider).
    pub async fn read_vbat_mv(&mut self) -> Result<u16, Error> {
        struct VbatGuard;
        impl Drop for VbatGuard {
            fn drop(&mut self) {
                pac::GPADC.config2().modify(|w| w.set_vbat_en(false));
            }
        }
        pac::GPADC.config2().modify(|w| w.set_vbat_en(true));
        let _guard = VbatGuard;
        delay_us(1_000);
        // Discard settling samples after enabling internal VBAT/2 divider.
        for _ in 0..4 {
            let _ = self.read_raw(Channel::VbatHalf).await?;
        }
        let code = self.read_raw(Channel::VbatHalf).await?;
        Ok(self.code_to_mv(code).saturating_mul(2))
    }

    async fn async_tsen_phase(&self, tsvbe_low: bool) -> Result<u16, Error> {
        pulse_clear_gpip_flags(true);
        pac::GPADC.config2().modify(|w| w.set_tsvbe_low(tsvbe_low));
        pac::GPADC.cmd().modify(|w| w.set_conv_start(true));

        let mut sum = 0u32;
        for i in 0..24u32 {
            poll_fn(|cx| {
                if pac::GPIP.gpadc_config().read().fifo_data_count() > 0 {
                    pac::GPIP.gpadc_config().modify(|w| w.set_rdy_mask(true));
                    return Poll::Ready(());
                }
                WAKER.register(cx.waker());
                critical_section::with(|_| {
                    pac::GPIP.gpadc_config().modify(|w| w.set_rdy_mask(false));
                });
                if pac::GPIP.gpadc_config().read().fifo_data_count() > 0 {
                    pac::GPIP.gpadc_config().modify(|w| w.set_rdy_mask(true));
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            })
            .await;

            let raw = pac::GPIP.gpadc_dma_rdata().read() & 0xffff;
            if i >= 8 {
                sum += raw;
            }
        }
        pac::GPADC.cmd().modify(|w| w.set_conv_start(false));
        pulse_clear_gpip_flags(false);
        Ok(((sum + 8) / 16) as u16)
    }

    /// Asynchronously read the chip temperature sensor (TSEN) in milli-degrees Celsius.
    ///
    /// Uses factory eFuse TSEN offset trim when programmed (falling back to `2042`) and
    /// restores the prior GPADC configuration before returning or on cancellation.
    pub async fn read_temperature_mc(&mut self, mode: TsenMode) -> Result<i32, Error> {
        let offset = crate::efuse::read_tsen_offset();
        let _guard = TsenGuard::enter(mode);
        let v0 = self.async_tsen_phase(false).await?;
        let v1 = self.async_tsen_phase(true).await?;
        Ok(tsen_to_milli_c(v0, v1, offset))
    }
}

impl<'d, M: Mode> Adc<'d, M> {
    fn new_inner(peri: Peri<'d, GPADC>, config: Config) -> Self {
        enable_adc_clock();

        let adc = pac::GPADC;
        adc.cmd().modify(|w| w.set_global_en(false));
        adc.cmd().modify(|w| w.set_global_en(true));
        adc.cmd().modify(|w| w.set_soft_rst(true));
        delay_us(10);
        adc.cmd().modify(|w| w.set_soft_rst(false));

        adc.config1().write(|w| {
            w.set_v18_sel(2);
            w.set_v11_sel(1);
            w.set_clk_div_ratio(config.clk_div as u8);
            w.set_res_sel(config.resolution as u8);
            w.set_cont_conv_en(false);
            w.set_scan_en(false);
        });
        delay_us(10);

        adc.config2().write(|w| {
            w.set_dly_sel(2);
            w.set_chop_mode(2);
            w.set_pga1_gain(1);
            w.set_pga2_gain(1);
            w.set_pga_en(true);
            w.set_pga_os_cal(8);
            w.set_pga_vcm(1);
            w.set_vref_sel(config.vref == Vref::V2P0);
            w.set_diff_mode(false);
        });

        adc.cmd().modify(|w| {
            w.set_mic2_diff(true);
            w.set_neg_gnd(true);
        });
        adc.define().modify(|w| w.set_os_cal_data(0));

        pac::GPIP.gpadc_config().modify(|w| {
            w.set_dma_en(false);
            w.set_rdy_mask(true);
            w.set_fifo_overrun_mask(true);
            w.set_fifo_underrun_mask(true);
            w.set_fifo_thl(0);
        });
        pulse_clear_gpip_flags(true);

        // Allow internal bandgap, VCM, and PGA decoupling caps to settle after global_en.
        delay_us(10_000);

        let mut this = Self {
            _peri: peri,
            config,
            gnd_offset_raw16: 0,
            _mode: PhantomData,
        };
        // Calibrate single-ended GND offset (os1) matching bouffalo_sdk bflb_update_adc_trim.
        let mut sum = 0u32;
        let mut count = 0u32;
        for i in 0..10 {
            if let Ok(raw16) = this.blocking_read_raw16(Channel::Gnd)
                && i >= 5
            {
                sum += u32::from(raw16);
                count += 1;
            }
        }
        if let Some(avg) = sum.checked_div(count) {
            this.gnd_offset_raw16 = avg as u16;
        }
        this
    }

    fn start_single(&self, channel: Channel) {
        let adc = pac::GPADC;
        adc.cmd().modify(|w| {
            w.set_conv_start(false);
            w.set_pos_sel(channel as u8);
            w.set_neg_sel(Channel::Gnd as u8);
        });
        pulse_clear_gpip_flags(true);
        delay_us(100);
        adc.cmd().modify(|w| w.set_conv_start(true));
    }

    #[inline]
    fn scale_raw(&self, raw: u32) -> u16 {
        let raw16 = (raw & 0xffff) as u16;
        let cal = raw16.saturating_sub(self.gnd_offset_raw16);
        let v = (u32::from(cal) >> self.config.resolution.shift()) as u16;
        v.min(self.config.resolution.max_code())
    }

    #[inline]
    fn code_to_mv(&self, code: u16) -> u16 {
        ((u32::from(code) * self.config.vref.millivolts())
            / self.config.resolution.full_scale_div()) as u16
    }

    fn blocking_read_raw16(&mut self, channel: Channel) -> Result<u16, Error> {
        self.start_single(channel);
        let mut spins = 0u32;
        while pac::GPIP.gpadc_config().read().fifo_data_count() == 0 {
            spins += 1;
            if spins >= TIMEOUT_SPINS {
                pac::GPADC.cmd().modify(|w| w.set_conv_start(false));
                return Err(Error::Timeout);
            }
            core::hint::spin_loop();
        }
        let raw = pac::GPIP.gpadc_dma_rdata().read();
        pac::GPADC.cmd().modify(|w| w.set_conv_start(false));
        pulse_clear_gpip_flags(false);
        Ok((raw & 0xffff) as u16)
    }

    /// Blocking single-shot conversion returning the scaled raw code.
    pub fn blocking_read_raw(&mut self, channel: Channel) -> Result<u16, Error> {
        let raw16 = self.blocking_read_raw16(channel)?;
        Ok(self.scale_raw(u32::from(raw16)))
    }

    /// Blocking single-shot conversion returning millivolts.
    pub fn blocking_read_mv(&mut self, channel: Channel) -> Result<u16, Error> {
        let code = self.blocking_read_raw(channel)?;
        Ok(self.code_to_mv(code))
    }

    /// Blocking measurement of the internal VBAT supply rail in millivolts (via VBAT/2 divider).
    pub fn blocking_read_vbat_mv(&mut self) -> Result<u16, Error> {
        pac::GPADC.config2().modify(|w| w.set_vbat_en(true));
        delay_us(1_000);
        for _ in 0..4 {
            let _ = self.blocking_read_raw(Channel::VbatHalf);
        }
        let res = self.blocking_read_raw(Channel::VbatHalf);
        pac::GPADC.config2().modify(|w| w.set_vbat_en(false));
        res.map(|code| self.code_to_mv(code).saturating_mul(2))
    }

    fn blocking_tsen_phase(&mut self, tsvbe_low: bool) -> Result<u16, Error> {
        pulse_clear_gpip_flags(true);
        pac::GPADC.config2().modify(|w| w.set_tsvbe_low(tsvbe_low));
        pac::GPADC.cmd().modify(|w| w.set_conv_start(true));

        let mut sum = 0u32;
        for i in 0..24u32 {
            let mut spins = 0u32;
            while pac::GPIP.gpadc_config().read().fifo_data_count() == 0 {
                spins += 1;
                if spins >= TIMEOUT_SPINS {
                    pac::GPADC.cmd().modify(|w| w.set_conv_start(false));
                    return Err(Error::Timeout);
                }
                core::hint::spin_loop();
            }
            let raw = pac::GPIP.gpadc_dma_rdata().read() & 0xffff;
            if i >= 8 {
                sum += raw;
            }
        }
        pac::GPADC.cmd().modify(|w| w.set_conv_start(false));
        pulse_clear_gpip_flags(false);
        Ok(((sum + 8) / 16) as u16)
    }

    /// Blocking read of the chip temperature sensor (TSEN) in milli-degrees Celsius.
    ///
    /// Uses factory eFuse TSEN offset trim when programmed (falling back to `2042`) and
    /// restores the prior GPADC configuration before returning.
    pub fn blocking_read_temperature_mc(&mut self, mode: TsenMode) -> Result<i32, Error> {
        let offset = crate::efuse::read_tsen_offset();
        let _guard = TsenGuard::enter(mode);
        let v0 = self.blocking_tsen_phase(false)?;
        let v1 = self.blocking_tsen_phase(true)?;
        Ok(tsen_to_milli_c(v0, v1, offset))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tsen_fixed_point_conversion() {
        // 0 °C when |v0 - v1| == offset
        assert_eq!(tsen_to_milli_c(4042, 2000, 2042), 0);
        // +25.02 °C: diff = 2042 + 194 = 2236 -> 194 / 7.753 = 25.02257 °C
        assert_eq!(tsen_to_milli_c(4236, 2000, 2042), 25_022);
        // Symmetric when v1 > v0
        assert_eq!(tsen_to_milli_c(2000, 4236, 2042), 25_022);
        // Negative temperature: diff = 2042 - 78 = 1964 -> -10.060 °C
        assert_eq!(tsen_to_milli_c(3964, 2000, 2042), -10_060);
    }
}

impl<M: Mode> Drop for Adc<'_, M> {
    fn drop(&mut self) {
        pac::GPIP.gpadc_config().modify(|w| w.set_rdy_mask(true));
        pac::GPADC.config2().modify(|w| w.set_vbat_en(false));
        pac::GPADC.cmd().modify(|w| {
            w.set_conv_start(false);
            w.set_global_en(false);
        });
    }
}
