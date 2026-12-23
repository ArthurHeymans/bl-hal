//! Embassy time driver backed by the E907 machine timer (`MTIME` / `MTIMECMP`) and CLIC IRQ 7.

use core::cell::RefCell;
use core::ptr::without_provenance_mut;
use core::task::Waker;

use critical_section::Mutex;
use embassy_time_driver::{Driver, TICK_HZ};
use embassy_time_queue_utils::Queue;

use crate::interrupt::InterruptExt as _;
use crate::{mtime, pac};

const MTIMECMP: usize = 0xe000_4000;

struct MachineTimer {
    queue: Mutex<RefCell<Queue>>,
}

embassy_time_driver::time_driver_impl!(static TIMER: MachineTimer = MachineTimer {
    queue: Mutex::new(RefCell::new(Queue::new())),
});

impl MachineTimer {
    fn rearm(&self, queue: &mut Queue) {
        set_compare(queue.next_expiration(self.now()));
    }
}

impl Driver for MachineTimer {
    fn now(&self) -> u64 {
        mtime::ticks()
    }

    fn schedule_wake(&self, at: u64, waker: &Waker) {
        critical_section::with(|cs| {
            let mut queue = self.queue.borrow(cs).borrow_mut();
            if queue.schedule_wake(at, waker) {
                self.rearm(&mut queue);
            }
        });
    }
}

fn set_compare(at: u64) {
    let lo = without_provenance_mut::<u32>(MTIMECMP);
    let hi = without_provenance_mut::<u32>(MTIMECMP + 4);
    unsafe {
        lo.write_volatile(u32::MAX);
        hi.write_volatile((at >> 32) as u32);
        lo.write_volatile(at as u32);
        #[cfg(target_arch = "riscv32")]
        core::arch::asm!("fence iorw, iorw", options(nostack));
    }
}

#[unsafe(export_name = "__bl_irq_MTIME")]
extern "C" fn on_mtime_irq() {
    critical_section::with(|cs| TIMER.rearm(&mut TIMER.queue.borrow(cs).borrow_mut()));
}

/// Enable CLIC IRQ 7. [`mtime::init`] has started the counter.
pub(crate) fn init(xclk_hz: u32) {
    assert!(
        u64::from(xclk_hz).is_multiple_of(TICK_HZ),
        "XCLK must be an integer multiple of embassy_time_driver::TICK_HZ"
    );
    set_compare(u64::MAX);

    unsafe { pac::Interrupt::MTIME.enable() };
}
