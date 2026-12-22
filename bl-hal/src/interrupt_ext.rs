//! E907 CLIC line control: [`InterruptExt`] on [`crate::pac::Interrupt`], like Embassy's
//! `InterruptExt` on Cortex-M, plus the typelevel methods in [`crate::interrupt::typelevel`].
//!
//! HAL drivers only call `enable()`/`disable()`, so they rely on every line they use being
//! [`Trigger::LevelHigh`] with a known [`Priority`]. With the `rt` feature the runtime applies
//! [`reset_lines`] at startup, before `main`. A custom runtime owns the CLIC: either call
//! [`reset_lines`] before enabling interrupts, or configure the lines bound to HAL drivers
//! itself. These functions only touch CLIC MMIO, so they work with or without `rt`.

/// Interrupt priority. As in Embassy, `P0` is the most urgent and `P15` the least; an
/// interrupt preempts a running handler of lower priority once that handler re-enables `MIE`.
///
/// The BL616/BL618 E907 implements 4 CLIC level bits (`CLICINTCTLBITS = 4`), so these are all
/// of its levels: `P0` is `CLICINTCTL = 0xFF` and `P15` is `0x0F` (the low bits read as 1).
/// Every level is taken, including `P15`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub enum Priority {
    P0 = 0,
    P1,
    P2,
    P3,
    P4,
    P5,
    P6,
    P7,
    P8,
    P9,
    P10,
    P11,
    P12,
    P13,
    P14,
    P15,
}

impl Priority {
    /// Implemented `CLICINTCTL` level bits.
    pub(crate) const LEVEL_BITS: u8 = 4;

    /// `CLICINTCTL` value: the level in the top bits, unimplemented low bits set.
    const fn clicintctl(self) -> u8 {
        ((15 - self as u8) << 4) | 0x0F
    }

    const fn from_clicintctl(ctl: u8) -> Self {
        // SAFETY: `15 - (ctl >> 4)` is in 0..=15, the discriminant range of `Priority`.
        unsafe { core::mem::transmute::<u8, Self>(15 - (ctl >> 4)) }
    }
}

/// CLIC trigger mode (`CLICINTATTR.TRIG`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Trigger {
    /// Pending while the source is high. Peripheral interrupts use this.
    LevelHigh = 0,
    /// Latched on a rising edge; software-pendable lines such as `CLIC_SOFT_PEND` use this.
    RisingEdge = 1,
    /// Pending while the source is low.
    LevelLow = 2,
    /// Latched on a falling edge.
    FallingEdge = 3,
}

/// Interrupt control for [`crate::pac::Interrupt`].
pub trait InterruptExt: Copy {
    /// Enable the interrupt.
    ///
    /// # Safety
    /// The handler may run as soon as this returns; anything it relies on must be initialized.
    unsafe fn enable(self);
    /// Disable the interrupt.
    fn disable(self);
    /// Whether the interrupt is enabled.
    fn is_enabled(self) -> bool;
    /// Whether the interrupt is pending.
    fn is_pending(self) -> bool;
    /// Set the pending bit. On a level-triggered line, pending follows the source, so this
    /// only latches on edge-triggered lines (see [`Trigger`]).
    fn pend(self);
    /// Clear the pending bit.
    fn unpend(self);
    /// Current priority.
    fn get_priority(self) -> Priority;
    /// Set the priority.
    fn set_priority(self, priority: Priority);
    /// Set the trigger mode. Change it only while the line is disabled, then [`Self::unpend`]
    /// to drop a pending bit latched under the old mode.
    fn set_trigger(self, trigger: Trigger);
}

#[cfg(target_arch = "riscv32")]
mod clic {
    use core::sync::atomic::{Ordering, compiler_fence};

    use xuantie_riscv::peripheral::clic::{self, Clic};

    use super::{InterruptExt, Priority, Trigger};
    use crate::pac::Interrupt;

    pub(crate) const CLIC: *const Clic = core::ptr::without_provenance(0xe080_0000);

    fn line(irq: Interrupt) -> &'static clic::Interrupt {
        let num = irq as usize;
        // `pac::Interrupt` only has variants below `MAX_IRQ`.
        debug_assert!(num < crate::MAX_IRQ);
        unsafe { &(*CLIC).interrupts[num] }
    }

    /// Make CLIC writes visible before the next access that depends on them.
    fn fence() {
        unsafe { core::arch::asm!("fence iorw, iorw", options(nostack)) };
    }

    impl InterruptExt for Interrupt {
        unsafe fn enable(self) {
            compiler_fence(Ordering::SeqCst);
            unsafe { line(self).int_ie.modify(|v| v.enable()) };
            fence();
        }
        fn disable(self) {
            unsafe { line(self).int_ie.modify(|v| v.disable()) };
            fence();
            compiler_fence(Ordering::SeqCst);
        }
        fn is_enabled(self) -> bool {
            line(self).int_ie.read().is_enabled()
        }
        fn is_pending(self) -> bool {
            line(self).int_ip.read().is_pending()
        }
        fn pend(self) {
            // `Pending` has no setter; IP is bit 0 of the byte.
            let ip = core::ptr::addr_of!(line(self).int_ip) as *mut u8;
            unsafe { ip.write_volatile(1) };
            fence();
        }
        fn unpend(self) {
            unsafe { line(self).int_ip.modify(|v| v.clear_pending()) };
            fence();
        }
        fn get_priority(self) -> Priority {
            Priority::from_clicintctl(line(self).int_ctl.read())
        }
        fn set_priority(self, priority: Priority) {
            unsafe { line(self).int_ctl.write(priority.clicintctl()) };
            fence();
        }
        fn set_trigger(self, trigger: Trigger) {
            unsafe {
                line(self)
                    .int_attr
                    .modify(|a| a.set_trig(trigger as u8).set_hardware_vector(false))
            };
            fence();
        }
    }

    /// Disable every line, clear its pending bit, and set [`Trigger::LevelHigh`] and
    /// [`Priority::P0`], the configuration HAL drivers expect. The `rt` runtime calls this
    /// at startup; a custom runtime should call it before enabling interrupts.
    pub fn reset_lines() {
        let clic = unsafe { &*CLIC };
        let info = clic.info.read();
        debug_assert_eq!(info.clicctlbits(), Priority::LEVEL_BITS);
        let count = usize::from(info.num_interrupt()).min(clic.interrupts.len());
        for l in &clic.interrupts[..count] {
            unsafe {
                l.int_ie.modify(|v| v.disable());
                l.int_ip.modify(|v| v.clear_pending());
                l.int_attr.modify(|a| {
                    a.set_trig(Trigger::LevelHigh as u8)
                        .set_hardware_vector(false)
                });
                l.int_ctl.write(Priority::P0.clicintctl());
            }
        }
        fence();
    }
}

#[cfg(all(feature = "rt", target_arch = "riscv32"))]
pub(crate) use clic::CLIC;
#[cfg(target_arch = "riscv32")]
pub use clic::reset_lines;

// Host builds (unit tests) have no CLIC.
#[cfg(not(target_arch = "riscv32"))]
impl InterruptExt for crate::pac::Interrupt {
    unsafe fn enable(self) {}
    fn disable(self) {}
    fn is_enabled(self) -> bool {
        false
    }
    fn is_pending(self) -> bool {
        false
    }
    fn pend(self) {}
    fn unpend(self) {}
    fn get_priority(self) -> Priority {
        Priority::P0
    }
    fn set_priority(self, _priority: Priority) {}
    fn set_trigger(self, _trigger: Trigger) {}
}

/// See the riscv32 version; host builds have no CLIC.
#[cfg(not(target_arch = "riscv32"))]
pub fn reset_lines() {}
