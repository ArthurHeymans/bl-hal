//! Clock configuration and live frequency queries for BL616/BL618.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::pac;
use crate::pac::hbn::vals::RootClkSel1;

static XCLK_HZ: AtomicU32 = AtomicU32::new(crate::XTAL_HZ);
static XCLK_IS_RC32M: AtomicBool = AtomicBool::new(false);
static UART_HZ: AtomicU32 = AtomicU32::new(crate::XTAL_HZ);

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

/// Configure and power on the BL616/BL618 Audio PLL (`AUPLL`) for `rate`, returning the
/// output frequency in Hz (or `None` if `xclk_hz` is not a supported XTAL/RC32M rate).
///
/// Ref: `GLB_Config_AUDIO_PLL` / `audioPllCfg_491P52M` / `audioPllCfg_451P58M` in `bl616_glb.c`.
pub(crate) fn ensure_audio_pll(rate: AudioPllRate) -> Option<u32> {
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
        _ => return None,
    };
    const POSTDIV: u8 = 20;

    let mut need_settle = false;
    critical_section::with(|_| {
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
            return;
        }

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
    });

    if need_settle {
        pll_delay_us(75);
    }

    Some(out_hz)
}
