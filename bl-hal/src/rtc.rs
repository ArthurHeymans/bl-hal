//! HBN 40-bit 32 kHz Real-Time Clock (`RTC`) driver for BL616/BL618.

use crate::Peri;
use crate::pac;
use crate::peripherals::RTC;

/// 32 kHz RTC clock source.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RtcClock {
    /// Internal 32 kHz RC oscillator (always available).
    #[default]
    Rc32k = 0,
    /// External 32.768 kHz crystal oscillator.
    Xtal32k = 1,
    /// Digital 32 kHz clock divided from XCLK.
    Dig32k = 3,
}

/// BL616/BL618 HBN 40-bit 32 kHz Real-Time Clock.
pub struct Rtc<'d> {
    _peri: Peri<'d, RTC>,
}

impl<'d> Rtc<'d> {
    /// Nominal tick frequency (32,768 Hz).
    pub const TICK_HZ: u64 = 32_768;

    /// Select the 32 kHz clock source and enable the 40-bit RTC counter.
    ///
    /// When [`RtcClock::Xtal32k`] is selected, this powers on the 32.768 kHz crystal oscillator
    /// and buffer before switching `f32k_sel`.
    pub fn new(peri: Peri<'d, RTC>, clock: RtcClock) -> Self {
        let hbn = pac::HBN;
        if matches!(clock, RtcClock::Xtal32k) {
            critical_section::with(|_| {
                hbn.xtal32k().modify(|w| {
                    w.set_hiz_en(false);
                    w.set_inv_stre(3);
                    w.set_pu(true);
                    w.set_pu_buf(true);
                });
            });
            // Match HBN_Power_On_Xtal_32K startup settle (~1.1 ms) using 1 MHz MTIME.
            let lo = core::ptr::without_provenance::<u32>(0xe000_bff8);
            let start = unsafe { lo.read_volatile() };
            while unsafe { lo.read_volatile() }.wrapping_sub(start) < 1100 {
                core::hint::spin_loop();
            }
        }
        critical_section::with(|_| {
            hbn.glb().modify(|w| w.set_f32k_sel(clock as u8));
            hbn.ctl().modify(|w| w.set_rtc_en(true));
        });
        Self { _peri: peri }
    }

    /// Latch and read the current 40-bit RTC counter value (in 32.768 kHz ticks).
    pub fn now_ticks(&self) -> u64 {
        let hbn = pac::HBN;
        critical_section::with(|_| {
            hbn.rtc_time_h().modify(|w| w.set_latch(true));
            hbn.rtc_time_h().modify(|w| w.set_latch(false));
            let lo = u64::from(hbn.rtc_time_l().read());
            let hi = u64::from(hbn.rtc_time_h().read().val());
            (hi << 32) | lo
        })
    }

    /// Current RTC elapsed time in milliseconds (assuming nominal 32,768 Hz).
    #[inline]
    pub fn now_ms(&self) -> u64 {
        (self.now_ticks() * 1000) / Self::TICK_HZ
    }

    /// Program the 40-bit RTC compare alarm to fire `delta_ticks` from now.
    pub fn set_alarm_ticks(&mut self, delta_ticks: u64) {
        let hbn = pac::HBN;
        let target = self.now_ticks().wrapping_add(delta_ticks) & 0x00FF_FFFF_FFFF;
        critical_section::with(|_| {
            hbn.ctl().modify(|w| {
                w.set_rtc_ctl(0);
            });
            hbn.time_l().write_value(target as u32);
            hbn.time_h().write_value((target >> 32) as u32);
            hbn.ctl().modify(|w| {
                w.set_rtc_dly_option(true);
                w.set_rtc_ctl(1); // 40-bit compare enable
                w.set_rtc_en(true);
            });
        });
    }

    /// Disable the RTC counter.
    pub fn disable(&mut self) {
        critical_section::with(|_| {
            pac::HBN.ctl().modify(|w| w.set_rtc_en(false));
        });
    }
}
