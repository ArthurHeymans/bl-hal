//! Clock configuration and live frequency queries for BL616/BL618.

use core::sync::atomic::{AtomicU32, Ordering};

use crate::pac;
use crate::pac::hbn::vals::RootClkSel1;

static XCLK_HZ: AtomicU32 = AtomicU32::new(crate::XTAL_HZ);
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
    let xclk_hz = match pac::HBN.glb().read().root_clk_sel1() {
        RootClkSel1::RC32M => 32_000_000,
        RootClkSel1::XTAL => config.xtal_hz,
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
