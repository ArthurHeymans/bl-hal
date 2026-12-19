//! Clock configuration and live frequency queries for BL616/BL618.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::pac;
use crate::pac::hbn::vals::RootClkSel1;

static XCLK_HZ: AtomicU32 = AtomicU32::new(crate::XTAL_HZ);
static XCLK_IS_RC32M: AtomicBool = AtomicBool::new(false);
static UART_HZ: AtomicU32 = AtomicU32::new(crate::XTAL_HZ);
/// Packed AUPLL lease state: bit 16 = settling, bits 15..8 = rate code, bits 7..0 = refcount.
static AUPLL_STATE: AtomicU32 = AtomicU32::new(0);
const AUPLL_SETTLING: u32 = 1 << 16;

/// Hardware-bounded UART clock divider (1..=8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum UartDiv {
    #[default]
    Div1 = 0,
    Div2 = 1,
    Div3 = 2,
    Div4 = 3,
    Div5 = 4,
    Div6 = 5,
    Div7 = 6,
    Div8 = 7,
}

impl UartDiv {
    #[inline]
    pub const fn divisor(self) -> u32 {
        (self as u32) + 1
    }
}

/// Clock configuration passed to [`crate::init`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// External crystal frequency in Hz (40 MHz on standard BL616/BL618 boards).
    pub xtal_hz: u32,
    /// UART clock divider (`Div1..Div8`).
    pub uart_div: UartDiv,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            xtal_hz: crate::XTAL_HZ,
            uart_div: UartDiv::Div1,
        }
    }
}

/// Active clock frequencies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Clocks {
    pub xclk_hz: u32,
    pub uart_hz: u32,
}

/// Read the live XCLK selection from HBN and route UART clocks from XCLK.
pub(crate) fn init(config: Config) -> Clocks {
    let (xclk_hz, is_rc32m) = match pac::HBN.glb().read().root_clk_sel1() {
        RootClkSel1::RC32M => (32_000_000, true),
        RootClkSel1::XTAL => (config.xtal_hz, false),
    };

    // Select XCLK as the UART clock source (HBN_Set_UART_CLK_Sel: SEL2 = 1, SEL = 0)
    // and enable the UART clock gate inside a critical section.
    critical_section::with(|_| {
        pac::GLB.uart_cfg0().modify(|w| w.set_clk_en(false));
        pac::HBN.glb().modify(|w| {
            w.set_uart_clk_sel2(true);
            w.set_uart_clk_sel(false);
        });
        pac::GLB.uart_cfg0().modify(|w| {
            w.set_clk_div(config.uart_div as u8);
            w.set_clk_en(true);
        });

        // Configure DIG_512K_CLK (used by GPDAC) from XCLK while keeping DIG_32K_CLK accurate.
        // DIG_512K divides by (div + 1): at 40 MHz, div=77 gives 512.8 kHz (closer to 512 kHz
        // than bouffalo_sdk board.c's hard-coded 0x4E = 506.3 kHz).
        // DIG_32K divides by `div` directly per bl616_clock.c (40 MHz / 1250 = 32.000 kHz).
        let dig_512k_div = (xclk_hz / 512_000).saturating_sub(1).min(0x7F) as u8;
        let dig_32k_div = (xclk_hz / 32_000).clamp(1, 0x7FF) as u16;
        let mut prev_32k_en = false;
        pac::GLB.dig_clk_cfg0().modify(|w| {
            prev_32k_en = w.dig_32k_en();
            w.set_dig_512k_en(false);
            w.set_dig_32k_en(false);
        });
        pac::GLB.dig_clk_cfg0().modify(|w| {
            w.set_dig_clk_src_sel(1); // GLB_DIG_CLK_XCLK
            w.set_dig_32k_div(dig_32k_div);
            w.set_dig_512k_div(dig_512k_div);
            w.set_dig_512k_comp(true);
        });
        pac::GLB.dig_clk_cfg0().modify(|w| {
            w.set_dig_32k_en(prev_32k_en);
            w.set_dig_512k_en(true);
        });
    });

    let uart_hz = xclk_hz / config.uart_div.divisor();
    XCLK_HZ.store(xclk_hz, Ordering::Relaxed);
    XCLK_IS_RC32M.store(is_rc32m, Ordering::Relaxed);
    UART_HZ.store(uart_hz, Ordering::Relaxed);

    Clocks { xclk_hz, uart_hz }
}

/// Current active clock frequencies.
#[inline]
pub fn clocks() -> Clocks {
    Clocks {
        xclk_hz: XCLK_HZ.load(Ordering::Relaxed),
        uart_hz: UART_HZ.load(Ordering::Relaxed),
    }
}

#[inline]
fn pll_delay_us(us: u32) {
    #[cfg(target_arch = "riscv32")]
    crate::rf::delay_us(us);
    #[cfg(not(target_arch = "riscv32"))]
    let _ = us;
}

/// Target Audio PLL (`AUPLL`) output rate family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AudioPllRate {
    /// `491.52 MHz / 20 = 24.576 MHz` (for 8/16/24/32/48 kHz audio rates).
    Mhz491P52,
    /// `451.584 MHz / 20 = 22.5792 MHz` (for 11.025/22.05/44.1 kHz audio rates).
    Mhz451P58,
}

impl AudioPllRate {
    #[inline]
    const fn code(self) -> u8 {
        match self {
            Self::Mhz491P52 => 1,
            Self::Mhz451P58 => 2,
        }
    }
}

/// Error returned when acquiring a shared Audio PLL (`AUPLL`) lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AudioPllError {
    /// Active system `XCLK` is not supported by the Audio PLL table.
    UnsupportedXclk,
    /// Another active audio peripheral holds `AUPLL` at a different rate family.
    Conflict,
}

/// Reference-counted lease on the shared `CCI` Audio PLL (`AUPLL`).
///
/// Multiple audio drivers (e.g. `I2s` and `Audac`) may share `AUPLL` concurrently when they
/// use the same [`AudioPllRate`]. Requesting a different rate while any lease is alive fails
/// with [`AudioPllError::Conflict`] instead of silently shifting active peripherals' clocks.
pub(crate) struct AudioPllLease {
    out_hz: u32,
}

impl AudioPllLease {
    #[inline]
    pub(crate) fn out_hz(&self) -> u32 {
        self.out_hz
    }
}

impl Drop for AudioPllLease {
    fn drop(&mut self) {
        let mut cur = AUPLL_STATE.load(Ordering::Acquire);
        loop {
            let users = (cur & 0xFF) as u8;
            // Clear `AUPLL_SETTLING` if the last lease drops so an unwind cannot leak it.
            let next = if users <= 1 {
                0
            } else {
                (cur & (AUPLL_SETTLING | 0xFF00)) | u32::from(users - 1)
            };
            match AUPLL_STATE.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => break,
                Err(v) => cur = v,
            }
        }
    }
}

fn claim_audio_pll_slot(rate: AudioPllRate, out_hz: u32) -> Result<AudioPllLease, AudioPllError> {
    let code = u32::from(rate.code());
    let mut cur = AUPLL_STATE.load(Ordering::Acquire);
    loop {
        let users = (cur & 0xFF) as u8;
        let active_code = (cur >> 8) & 0xFF;
        if users > 0 && active_code != code {
            return Err(AudioPllError::Conflict);
        }
        let next_users = users.checked_add(1).ok_or(AudioPllError::Conflict)?;
        let next = (cur & AUPLL_SETTLING) | (code << 8) | u32::from(next_users);
        match AUPLL_STATE.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return Ok(AudioPllLease { out_hz }),
            Err(v) => cur = v,
        }
    }
}

/// Acquire a shared lease on the BL616/BL618 Audio PLL (`AUPLL`) for `rate`, configuring and
/// powering it on if needed.
///
/// Ref: `GLB_Config_AUDIO_PLL` / `audioPllCfg_491P52M` / `audioPllCfg_451P58M` in `bl616_glb.c`.
pub(crate) fn acquire_audio_pll(rate: AudioPllRate) -> Result<AudioPllLease, AudioPllError> {
    let xclk_hz = clocks().xclk_hz;
    let is_rc32m = XCLK_IS_RC32M.load(Ordering::Relaxed);
    let refclk_sel = if is_rc32m { 3u8 } else { 0u8 };

    let (refdiv_ratio, sdmin, out_hz) = match (rate, xclk_hz, is_rc32m) {
        (AudioPllRate::Mhz491P52, 24_000_000, false) => (2u8, 0x147AEu32, 24_576_000u32),
        (AudioPllRate::Mhz491P52, 26_000_000, false) => (2u8, 0x12E79u32, 24_576_000u32),
        (AudioPllRate::Mhz491P52, 32_000_000, _) => (4u8, 0x1EB85u32, 24_576_000u32),
        (AudioPllRate::Mhz491P52, 38_400_000, false) => (4u8, 0x19999u32, 24_576_000u32),
        (AudioPllRate::Mhz491P52, 40_000_000, false) => (4u8, 0x18937u32, 24_576_000u32),
        (AudioPllRate::Mhz451P58, 24_000_000, false) => (2u8, 0x12D0Du32, 22_579_200u32),
        (AudioPllRate::Mhz451P58, 26_000_000, false) => (2u8, 0x115E5u32, 22_579_200u32),
        (AudioPllRate::Mhz451P58, 32_000_000, _) => (4u8, 0x1C394u32, 22_579_200u32),
        (AudioPllRate::Mhz451P58, 38_400_000, false) => (4u8, 0x17851u32, 22_579_200u32),
        (AudioPllRate::Mhz451P58, 40_000_000, false) => (4u8, 0x16943u32, 22_579_200u32),
        _ => return Err(AudioPllError::UnsupportedXclk),
    };
    const POSTDIV: u8 = 20;

    let mut need_settle = false;
    let mut wait_settle = false;
    let lease = critical_section::with(|_| {
        let lease = claim_audio_pll_slot(rate, out_hz)?;
        let cci = pac::CCI;
        let cfg1 = cci.audio_pll_cfg1().read();
        let cfg8 = cci.audio_pll_cfg8().read();
        if cci.audio_pll_cfg0().read().pu()
            && cfg1.postdiv() == POSTDIV
            && cfg1.refdiv_ratio() == refdiv_ratio
            && cfg1.refclk_sel() == refclk_sel
            && cci.audio_pll_cfg6().read().sdmin() == sdmin
            && cfg8.en_div1()
            && cfg8.en_div2()
            && cfg8.en_div2p5()
            && cfg8.en_div5()
            && cfg8.en_div6()
        {
            wait_settle = (AUPLL_STATE.load(Ordering::Acquire) & AUPLL_SETTLING) != 0;
            return Ok(lease);
        }

        AUPLL_STATE.fetch_or(AUPLL_SETTLING, Ordering::Release);
        cci.audio_pll_cfg0().modify(|w| {
            w.set_pu(false);
            w.set_pu_sfreg(false);
        });

        cci.audio_pll_cfg1().modify(|w| {
            w.set_refclk_sel(refclk_sel);
            w.set_refdiv_ratio(refdiv_ratio);
            w.set_postdiv(POSTDIV);
        });
        cci.audio_pll_cfg2().modify(|w| {
            w.set_int_frac_sw(true);
            w.set_icp_1u(1);
            w.set_icp_5u(0);
        });
        cci.audio_pll_cfg3().modify(|w| {
            w.set_rz(5);
            w.set_cz(2);
            w.set_c3(2);
            w.set_r4_short(false);
            w.set_c4_en(true);
        });
        cci.audio_pll_cfg4().modify(|w| w.set_sel_sample_clk(1));
        cci.audio_pll_cfg5().modify(|w| w.set_vco_speed(3));
        cci.audio_pll_cfg6().modify(|w| {
            w.set_sdm_bypass(false);
            w.set_sdmin(sdmin);
        });

        // Power-up and SDM/FBDV reset sequence matching GLB_Power_On_AUPLL.
        cci.audio_pll_cfg0().modify(|w| w.set_pu_sfreg(true));
        pll_delay_us(3);
        cci.audio_pll_cfg0().modify(|w| w.set_pu(true));
        pll_delay_us(3);

        cci.audio_pll_cfg0().modify(|w| w.set_sdm_rstb(true));
        pll_delay_us(2);
        cci.audio_pll_cfg0().modify(|w| w.set_sdm_rstb(false));
        pll_delay_us(2);
        cci.audio_pll_cfg0().modify(|w| w.set_sdm_rstb(true));

        cci.audio_pll_cfg0().modify(|w| w.set_fbdv_rstb(true));
        pll_delay_us(2);
        cci.audio_pll_cfg0().modify(|w| w.set_fbdv_rstb(false));
        pll_delay_us(2);
        cci.audio_pll_cfg0().modify(|w| w.set_fbdv_rstb(true));
        cci.audio_pll_cfg8().modify(|w| {
            w.set_en_div1(true);
            w.set_en_div2(true);
            w.set_en_div2p5(true);
            w.set_en_div5(true);
            w.set_en_div6(true);
        });
        need_settle = true;
        Ok(lease)
    })?;

    if need_settle {
        let _clear = embassy_hal_internal::drop::OnDrop::new(|| {
            AUPLL_STATE.fetch_and(!AUPLL_SETTLING, Ordering::Release);
        });
        pll_delay_us(75);
    } else if wait_settle {
        // Safe even if preempting the first configurator on a single-hart MCU.
        pll_delay_us(75);
    }

    Ok(lease)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_pll_lease_shares_same_rate_and_rejects_conflict() {
        let a = claim_audio_pll_slot(AudioPllRate::Mhz491P52, 24_576_000).unwrap();
        assert_eq!(a.out_hz(), 24_576_000);
        let b = claim_audio_pll_slot(AudioPllRate::Mhz491P52, 24_576_000).unwrap();
        assert!(matches!(
            claim_audio_pll_slot(AudioPllRate::Mhz451P58, 22_579_200),
            Err(AudioPllError::Conflict)
        ));

        drop(a);
        assert!(matches!(
            claim_audio_pll_slot(AudioPllRate::Mhz451P58, 22_579_200),
            Err(AudioPllError::Conflict)
        ));

        drop(b);
        let c = claim_audio_pll_slot(AudioPllRate::Mhz451P58, 22_579_200).unwrap();
        assert_eq!(c.out_hz(), 22_579_200);
        drop(c);
        assert_eq!(AUPLL_STATE.load(Ordering::Acquire), 0);
    }
}
