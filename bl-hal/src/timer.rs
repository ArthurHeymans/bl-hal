//! Hardware Timer (`TIMER0` CH0/CH1, blocking + async match IRQ) and Watchdog (`WDT`) driver for BL616/BL618.

use core::future::poll_fn;
use core::marker::PhantomData;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::Poll;

use embassy_sync::waitqueue::AtomicWaker;

use crate::Peri;
use crate::interrupt::typelevel::{
    Binding, Handler, Interrupt as _, TIMER0_CH0, TIMER0_CH1, TIMER0_WDT,
};
use crate::pac;
use crate::pac::timer::vals::ClkSrc;
use crate::peripherals::TIMER0;

const WDT_KEY1: u16 = 0xBABA;
const WDT_KEY2: u16 = 0xEB10;

static CH0_WAKER: AtomicWaker = AtomicWaker::new();
static CH1_WAKER: AtomicWaker = AtomicWaker::new();
static WDT_WAKER: AtomicWaker = AtomicWaker::new();
static CH0_FIRED: AtomicBool = AtomicBool::new(false);
static CH1_FIRED: AtomicBool = AtomicBool::new(false);
static WDT_FIRED: AtomicBool = AtomicBool::new(false);

/// Interrupt handler for `TIMER0` channel 0 (`TIMER0_CH0`, IRQ 52).
pub struct Ch0InterruptHandler;

impl Handler<TIMER0_CH0> for Ch0InterruptHandler {
    unsafe fn on_interrupt() {
        let regs = pac::TIMER0;
        regs.tier0().modify(|w| w.set_m0(false));
        regs.ticr0().write(|w| w.set_m0(true));
        CH0_FIRED.store(true, Ordering::Release);
        CH0_WAKER.wake();
    }
}

/// Interrupt handler for `TIMER0` channel 1 (`TIMER0_CH1`, IRQ 53).
pub struct Ch1InterruptHandler;

impl Handler<TIMER0_CH1> for Ch1InterruptHandler {
    unsafe fn on_interrupt() {
        let regs = pac::TIMER0;
        regs.tier1().modify(|w| w.set_m0(false));
        regs.ticr1().write(|w| w.set_m0(true));
        CH1_FIRED.store(true, Ordering::Release);
        CH1_WAKER.wake();
    }
}

/// Interrupt handler for `TIMER0` watchdog (`TIMER0_WDT`, IRQ 54).
pub struct WdtInterruptHandler;

impl Handler<TIMER0_WDT> for WdtInterruptHandler {
    unsafe fn on_interrupt() {
        let regs = pac::TIMER0;
        regs.wfar().write(|w| w.set_key(WDT_KEY1));
        regs.wsar().write(|w| w.set_key(WDT_KEY2));
        regs.wicr().write(|w| w.set_wiclr(true));
        WDT_FIRED.store(true, Ordering::Release);
        WDT_WAKER.wake();
    }
}

/// Sealed typestate markers for [`Watchdog`].
pub mod wdt_state {
    pub(crate) trait SealedState {}
    pub(crate) trait SealedInactive: SealedState {}
    pub(crate) trait SealedRunning: SealedState {}

    /// Watchdog state before software has configured or stopped it.
    pub struct Unconfigured;
    /// Watchdog explicitly stopped by software.
    pub struct Stopped;
    /// Watchdog running in chip-reset mode.
    pub struct Reset;
    /// Watchdog running in interrupt mode (`TIMER0_WDT` bound).
    pub struct Interrupt;

    impl SealedState for Unconfigured {}
    impl SealedInactive for Unconfigured {}
    impl SealedState for Stopped {}
    impl SealedInactive for Stopped {}
    impl SealedState for Reset {}
    impl SealedRunning for Reset {}
    impl SealedState for Interrupt {}
    impl SealedRunning for Interrupt {}
}

/// Marker trait for all [`Watchdog`] typestates.
#[allow(private_bounds)]
pub trait WdtState: wdt_state::SealedState {}
impl<T: wdt_state::SealedState> WdtState for T {}

/// Marker trait for inactive/configurable [`Watchdog`] states (`Unconfigured`, `Stopped`).
#[allow(private_bounds)]
pub trait WdtInactive: wdt_state::SealedInactive {}
impl<T: wdt_state::SealedInactive> WdtInactive for T {}

/// Marker trait for running [`Watchdog`] states (`Reset`, `Interrupt`).
#[allow(private_bounds)]
pub trait WdtRunning: wdt_state::SealedRunning {}
impl<T: wdt_state::SealedRunning> WdtRunning for T {}

/// Timer/Watchdog clock source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockSource {
    /// Crystal clock (`XCLK`, 40 MHz on BL618).
    Xtal,
    /// 32 kHz RTC clock.
    Clk32k,
    /// 1 kHz RTC clock.
    Clk1k,
}

impl ClockSource {
    fn to_pac(self) -> ClkSrc {
        match self {
            Self::Xtal => ClkSrc::XTAL,
            Self::Clk32k => ClkSrc::CLK_32K,
            Self::Clk1k => ClkSrc::CLK_1K,
        }
    }
}

/// Split handles for `TIMER0` (two 32-bit hardware timers + 16-bit watchdog).
pub struct TimerParts<'d> {
    pub ch0: HardwareTimer<'d, 0>,
    pub ch1: HardwareTimer<'d, 1>,
    pub wdt: Watchdog<'d, wdt_state::Unconfigured>,
}

/// Split `TIMER0` into its two independent 32-bit timers and the watchdog.
pub fn split<'d>(_peri: Peri<'d, TIMER0>) -> TimerParts<'d> {
    critical_section::with(|_| {
        pac::GLB.cgen_cfg1().modify(|w| w.set_timer(true));
    });
    TimerParts {
        ch0: HardwareTimer {
            _marker: PhantomData,
        },
        ch1: HardwareTimer {
            _marker: PhantomData,
        },
        wdt: Watchdog {
            _marker: PhantomData,
            _state: PhantomData,
        },
    }
}

/// 32-bit hardware timer channel (`CH` = 0 or 1).
pub struct HardwareTimer<'d, const CH: u8> {
    _marker: PhantomData<&'d mut TIMER0>,
}

impl<const CH: u8> HardwareTimer<'_, CH> {
    /// Configure and start this channel as a free-running up-counter.
    ///
    /// `divider` divides the selected clock by `divider + 1` (`0..=255`).
    pub fn start_freerun(&mut self, clock: ClockSource, divider: u8) {
        let regs = pac::TIMER0;
        let src = clock.to_pac();
        critical_section::with(|_| {
            regs.tcer().modify(|w| {
                if CH == 0 {
                    w.set_timer0_en(false);
                } else {
                    w.set_timer1_en(false);
                }
            });
            regs.tccr().modify(|w| {
                if CH == 0 {
                    w.set_cs_0(src);
                } else {
                    w.set_cs_1(src);
                }
            });
            regs.tcdr().modify(|w| {
                if CH == 0 {
                    w.set_tcdr0(divider);
                } else {
                    w.set_tcdr1(divider);
                }
            });
            regs.tcmr().modify(|w| {
                if CH == 0 {
                    w.set_timer0_mode(true); // free-run
                } else {
                    w.set_timer1_mode(true);
                }
            });
            if CH == 0 {
                regs.tier0().write(|w| {
                    w.set_m0(false);
                    w.set_m1(false);
                    w.set_m2(false);
                });
                regs.ticr0().write(|w| {
                    w.set_m0(true);
                    w.set_m1(true);
                    w.set_m2(true);
                });
                for i in 0..3 {
                    regs.tmr0(i).write_value(0xFFFF_FFFF);
                }
                regs.tplvr0().write_value(0);
                regs.tplcr0().write(|w| w.set_mode(0));
            } else {
                regs.tier1().write(|w| {
                    w.set_m0(false);
                    w.set_m1(false);
                    w.set_m2(false);
                });
                regs.ticr1().write(|w| {
                    w.set_m0(true);
                    w.set_m1(true);
                    w.set_m2(true);
                });
                for i in 0..3 {
                    regs.tmr1(i).write_value(0xFFFF_FFFF);
                }
                regs.tplvr1().write_value(0);
                regs.tplcr1().write(|w| w.set_mode(0));
            }
            regs.tcer().modify(|w| {
                if CH == 0 {
                    w.set_tcr0_cnt_clr(true);
                } else {
                    w.set_tcr1_cnt_clr(true);
                }
            });
            regs.tcer().modify(|w| {
                if CH == 0 {
                    w.set_tcr0_cnt_clr(false);
                    w.set_timer0_en(true);
                } else {
                    w.set_tcr1_cnt_clr(false);
                    w.set_timer1_en(true);
                }
            });
        });
    }

    /// Read the current 32-bit counter value.
    #[inline]
    pub fn count(&self) -> u32 {
        let regs = pac::TIMER0;
        if CH == 0 {
            regs.tcr0().read()
        } else {
            regs.tcr1().read()
        }
    }

    /// Stop this timer channel.
    pub fn stop(&mut self) {
        critical_section::with(|_| {
            pac::TIMER0.tcer().modify(|w| {
                if CH == 0 {
                    w.set_timer0_en(false);
                } else {
                    w.set_timer1_en(false);
                }
            });
        });
    }
}

impl HardwareTimer<'_, 0> {
    /// Asynchronously wait for `ticks` of channel 0 using comparator 0 (`TIMER0_CH0` IRQ 52).
    pub async fn wait_ticks(
        &mut self,
        ticks: u32,
        _irq: impl Binding<TIMER0_CH0, Ch0InterruptHandler>,
    ) {
        if ticks == 0 {
            return;
        }
        let regs = pac::TIMER0;
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                critical_section::with(|_| {
                    let regs = pac::TIMER0;
                    regs.tier0().modify(|w| w.set_m0(false));
                    regs.ticr0().write(|w| w.set_m0(true));
                    let _ = regs.tier0().read();
                    TIMER0_CH0::unpend();
                });
            }
        }
        let _guard = Guard;
        let already_elapsed = critical_section::with(|_| {
            // Mask `tier`, overwrite `tmr(0)` before clearing `ticr` so no stale match latches,
            // then unpend and reset `CH0_FIRED` before unmasking.
            regs.tier0().modify(|w| w.set_m0(false));
            let start = regs.tcr0().read();
            let target = start.wrapping_add(ticks);
            regs.tmr0(0).write_value(target);
            regs.ticr0().write(|w| w.set_m0(true));
            TIMER0_CH0::unpend();
            CH0_FIRED.store(false, Ordering::Release);
            regs.tier0().modify(|w| w.set_m0(true));
            if regs.tcr0().read().wrapping_sub(start) >= ticks {
                regs.tier0().modify(|w| w.set_m0(false));
                regs.ticr0().write(|w| w.set_m0(true));
                let _ = regs.tier0().read();
                TIMER0_CH0::unpend();
                true
            } else {
                unsafe { TIMER0_CH0::enable() };
                false
            }
        });
        if already_elapsed {
            return;
        }
        poll_fn(|cx| {
            CH0_WAKER.register(cx.waker());
            if CH0_FIRED.load(Ordering::Acquire) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }
}

impl HardwareTimer<'_, 1> {
    /// Asynchronously wait for `ticks` of channel 1 using comparator 0 (`TIMER0_CH1` IRQ 53).
    pub async fn wait_ticks(
        &mut self,
        ticks: u32,
        _irq: impl Binding<TIMER0_CH1, Ch1InterruptHandler>,
    ) {
        if ticks == 0 {
            return;
        }
        let regs = pac::TIMER0;
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                critical_section::with(|_| {
                    let regs = pac::TIMER0;
                    regs.tier1().modify(|w| w.set_m0(false));
                    regs.ticr1().write(|w| w.set_m0(true));
                    let _ = regs.tier1().read();
                    TIMER0_CH1::unpend();
                });
            }
        }
        let _guard = Guard;
        let already_elapsed = critical_section::with(|_| {
            // Mask `tier`, overwrite `tmr(0)` before clearing `ticr` so no stale match latches,
            // then unpend and reset `CH1_FIRED` before unmasking.
            regs.tier1().modify(|w| w.set_m0(false));
            let start = regs.tcr1().read();
            let target = start.wrapping_add(ticks);
            regs.tmr1(0).write_value(target);
            regs.ticr1().write(|w| w.set_m0(true));
            TIMER0_CH1::unpend();
            CH1_FIRED.store(false, Ordering::Release);
            regs.tier1().modify(|w| w.set_m0(true));
            if regs.tcr1().read().wrapping_sub(start) >= ticks {
                regs.tier1().modify(|w| w.set_m0(false));
                regs.ticr1().write(|w| w.set_m0(true));
                let _ = regs.tier1().read();
                TIMER0_CH1::unpend();
                true
            } else {
                unsafe { TIMER0_CH1::enable() };
                false
            }
        });
        if already_elapsed {
            return;
        }
        poll_fn(|cx| {
            CH1_WAKER.register(cx.waker());
            if CH1_FIRED.load(Ordering::Acquire) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }
}

impl<const CH: u8> Drop for HardwareTimer<'_, CH> {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 16-bit hardware Watchdog (`TIMER0` WDT) with typestate mode enforcement.
///
/// Dropping a running `Watchdog` intentionally does **not** disable the hardware watchdog;
/// call [`Watchdog::stop`] explicitly to disarm it.
pub struct Watchdog<'d, S: WdtState = wdt_state::Unconfigured> {
    _marker: PhantomData<&'d mut TIMER0>,
    _state: PhantomData<S>,
}

impl<S: WdtState> Watchdog<'_, S> {
    #[inline]
    fn unlock() {
        let regs = pac::TIMER0;
        regs.wfar().write(|w| w.set_key(WDT_KEY1));
        regs.wsar().write(|w| w.set_key(WDT_KEY2));
    }

    /// Returns `true` if the previous chip reset was caused by the watchdog.
    #[inline]
    pub fn was_reset(&self) -> bool {
        pac::TIMER0.wsr().read().wts()
    }
}

impl<'d, S: WdtInactive> Watchdog<'d, S> {
    fn configure_and_start(clock: ClockSource, divider: u8, compare: u16, reset_on_match: bool) {
        let regs = pac::TIMER0;
        critical_section::with(|_| {
            Self::unlock();
            regs.wmer().modify(|w| {
                w.set_we(false);
                w.set_wrie(reset_on_match);
            });

            regs.tccr().modify(|w| w.set_cs_wdt(clock.to_pac()));
            regs.tcdr().modify(|w| w.set_wcdr(divider));

            Self::unlock();
            regs.wcr().write(|w| w.set_wcr(true));

            Self::unlock();
            regs.wmr().modify(|w| w.set_wmr(compare));

            Self::unlock();
            regs.wmer().modify(|w| w.set_we(true));
        });
    }

    /// Configure and start the watchdog in chip-reset mode.
    pub fn start_reset(
        self,
        clock: ClockSource,
        divider: u8,
        compare: u16,
    ) -> Watchdog<'d, wdt_state::Reset> {
        Self::configure_and_start(clock, divider, compare, true);
        Watchdog {
            _marker: PhantomData,
            _state: PhantomData,
        }
    }

    /// Configure and start the watchdog in interrupt mode (`TIMER0_WDT` IRQ 54 bound).
    pub fn start_interrupt(
        self,
        clock: ClockSource,
        divider: u8,
        compare: u16,
        _irq: impl Binding<TIMER0_WDT, WdtInterruptHandler>,
    ) -> Watchdog<'d, wdt_state::Interrupt> {
        critical_section::with(|_| {
            Self::configure_and_start(clock, divider, compare, false);
            Self::unlock();
            pac::TIMER0.wicr().write(|w| w.set_wiclr(true));
            WDT_FIRED.store(false, Ordering::Release);
            unsafe { TIMER0_WDT::enable() };
        });
        Watchdog {
            _marker: PhantomData,
            _state: PhantomData,
        }
    }
}

impl<'d> Watchdog<'d, wdt_state::Unconfigured> {
    /// Explicitly stop the watchdog (e.g. if a bootloader left it running).
    pub fn stop(self) -> Watchdog<'d, wdt_state::Stopped> {
        critical_section::with(|_| {
            Self::unlock();
            pac::TIMER0.wmer().modify(|w| w.set_we(false));
        });
        Watchdog {
            _marker: PhantomData,
            _state: PhantomData,
        }
    }
}

impl<'d, S: WdtRunning> Watchdog<'d, S> {
    /// Reset (feed/pet) the watchdog counter back to 0.
    pub fn feed(&mut self) {
        critical_section::with(|_| {
            Self::unlock();
            pac::TIMER0.wcr().write(|w| w.set_wcr(true));
        });
    }

    /// Read the current 16-bit watchdog counter value.
    #[inline]
    pub fn counter(&self) -> u16 {
        pac::TIMER0.wvr().read().cnt()
    }

    /// Stop and disable the watchdog, transitioning to [`wdt_state::Stopped`].
    pub fn stop(self) -> Watchdog<'d, wdt_state::Stopped> {
        critical_section::with(|_| {
            Self::unlock();
            pac::TIMER0.wmer().modify(|w| w.set_we(false));
            TIMER0_WDT::disable();
        });
        Watchdog {
            _marker: PhantomData,
            _state: PhantomData,
        }
    }
}

impl Watchdog<'_, wdt_state::Interrupt> {
    /// Clear a pending watchdog interrupt (`WICR`).
    pub fn clear_interrupt(&mut self) {
        critical_section::with(|_| {
            Self::unlock();
            pac::TIMER0.wicr().write(|w| w.set_wiclr(true));
            WDT_FIRED.store(false, Ordering::Release);
        });
    }

    /// Asynchronously wait for the watchdog match interrupt (`TIMER0_WDT`).
    pub async fn wait_interrupt(&mut self) {
        poll_fn(|cx| {
            WDT_WAKER.register(cx.waker());
            if WDT_FIRED.swap(false, Ordering::AcqRel) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }
}
