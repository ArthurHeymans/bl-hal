//! The E907 machine timer (`MTIME`), the clock behind every driver delay and timeout.
//!
//! The Embassy time driver runs from the same counter, so `MTIME` ticks at
//! `embassy_time_driver::TICK_HZ` when that driver is enabled and at 1 MHz otherwise.
//! Callers work in microseconds and never see the tick rate.

use crate::pac;

/// `MTIME` tick rate.
#[cfg(feature = "time-driver-mtime")]
pub(crate) const TICK_HZ: u64 = embassy_time_driver::TICK_HZ;
#[cfg(not(feature = "time-driver-mtime"))]
pub(crate) const TICK_HZ: u64 = 1_000_000;

const US_PER_SEC: u64 = 1_000_000;

/// Read the 64-bit counter.
#[cfg(target_arch = "riscv32")]
#[inline]
pub(crate) fn ticks() -> u64 {
    let lo = core::ptr::without_provenance::<u32>(0xE000_BFF8);
    let hi = core::ptr::without_provenance::<u32>(0xE000_BFFC);
    loop {
        // SAFETY: `MTIME` is always mapped, and reading it has no side effect.
        let (high, low, again) =
            unsafe { (hi.read_volatile(), lo.read_volatile(), hi.read_volatile()) };
        if high == again {
            return (u64::from(high) << 32) | u64::from(low);
        }
    }
}

/// Host builds (unit tests) have no machine timer.
#[cfg(not(target_arch = "riscv32"))]
pub(crate) fn ticks() -> u64 {
    0
}

/// Microseconds since `MTIME` started. Constant folding makes this a plain read at 1 MHz.
#[inline]
pub(crate) fn now_us() -> u64 {
    let ticks = ticks();
    if TICK_HZ == US_PER_SEC {
        ticks
    } else {
        // Split off whole seconds so the multiplication cannot overflow.
        ticks / TICK_HZ * US_PER_SEC + ticks % TICK_HZ * US_PER_SEC / TICK_HZ
    }
}

/// Busy-wait for at least `us` microseconds.
#[inline]
pub(crate) fn delay_us(us: u32) {
    #[cfg(target_arch = "riscv32")]
    {
        // One extra tick, as the current one may be about to end.
        let wait = (u64::from(us) * TICK_HZ).div_ceil(US_PER_SEC) + 1;
        let start = ticks();
        while ticks().wrapping_sub(start) < wait {
            core::hint::spin_loop();
        }
    }
    #[cfg(not(target_arch = "riscv32"))]
    let _ = us;
}

/// A [`Deadline`] passed.
#[derive(Debug)]
pub(crate) struct TimedOut;

/// A point in time after which a wait gives up.
#[derive(Clone, Copy)]
pub(crate) struct Deadline {
    end_us: u64,
}

impl Deadline {
    #[inline]
    pub(crate) fn after_us(us: u64) -> Self {
        Self {
            end_us: now_us().saturating_add(us),
        }
    }

    #[inline]
    pub(crate) fn after_ms(ms: u32) -> Self {
        Self::after_us(u64::from(ms) * 1000)
    }

    #[inline]
    pub(crate) fn expired(self) -> bool {
        now_us() >= self.end_us
    }

    /// Spin until `done` returns true or the deadline passes.
    #[inline]
    pub(crate) fn wait(self, mut done: impl FnMut() -> bool) -> Result<(), TimedOut> {
        while !done() {
            if self.expired() {
                // The condition may have come true while an interrupt ran.
                return if done() { Ok(()) } else { Err(TimedOut) };
            }
            core::hint::spin_loop();
        }
        Ok(())
    }
}

/// Start `MTIME` at [`TICK_HZ`] from `XCLK`.
pub(crate) fn init(xclk_hz: u32) {
    let divider = u64::from(xclk_hz) / TICK_HZ;
    assert!(
        (1..=1024).contains(&divider),
        "MTIME divider out of 10-bit hardware range"
    );
    let rtc = pac::MCU_MISC.e907_rtc();
    rtc.modify(|w| w.set_en(false));
    rtc.modify(|w| {
        w.set_rst(false);
        w.set_src_mcu_clk(false);
        w.set_div((divider - 1) as u16);
        w.set_en(true);
    });
}
