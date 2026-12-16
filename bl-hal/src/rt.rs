//! E907 runtime glue on top of `riscv-rt`: CLIC setup, the trap entry, and dispatch.
//!
//! `riscv-rt` owns startup, `.data`/`.bss` init and the linker script. This module owns the
//! trap path, because the E907 CLIC differs from what riscv-rt's direct mode expects:
//!
//! - `mtvec` must be 64-byte aligned with mode `0b11`.
//! - `mcause` carries MPP/MPIE/MPIL above the exception code ([`Mcause`]).
//! - Interrupt handlers may re-enable `MIE` so higher-level IRQs preempt them (the BLE IRQ
//!   executor does). A nested trap overwrites `mepc` and `mcause`, and `mret` restores the
//!   interrupt level from `mcause`, so both live in the [`TrapFrame`] and are restored from
//!   it on every return.
//!
//! Exceptions go to the handler registered with [`crate::exception_handler!`]; without one
//! they loop forever. Returning resumes at [`TrapFrame::mepc`], which the handler may advance.
//! The live `mepc` CSR is overwritten on return, so handlers written for riscv-rt that advance
//! the CSR must move to the frame. Per-cause `#[riscv_rt::exception]` /
//! `#[riscv_rt::core_interrupt]` handlers are not dispatched; bind peripheral interrupts with
//! [`crate::bind_interrupts!`].
//!
//! `__pre_init` clears `mstatus.MIE` (riscv-rt only clears `mie`, which the CLIC ignores) and
//! zeroes `__swram_bss..__ewram_bss`, the `.wram_bss` section of the `memory-x` layout. A
//! custom layout must define both symbols: 4-byte aligned around its `.wram_bss`, or both 0.
//!
//! The trap entry saves integer registers only, so `build.rs` rejects targets with the F or D
//! extension (riscv-rt would enable the FPU and ISRs could clobber FP state).

use core::fmt;

/// Caller-saved integer registers, in the order of `riscv_rt::TrapFrame` on RV32I.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
#[allow(missing_docs)]
pub struct Registers {
    pub ra: usize,
    pub t0: usize,
    pub t1: usize,
    pub t2: usize,
    pub t3: usize,
    pub t4: usize,
    pub t5: usize,
    pub t6: usize,
    pub a0: usize,
    pub a1: usize,
    pub a2: usize,
    pub a3: usize,
    pub a4: usize,
    pub a5: usize,
    pub a6: usize,
    pub a7: usize,
}

/// State saved by the trap entry and restored before `mret`.
///
/// Starts with [`Registers`], the same layout as `riscv_rt::TrapFrame` on RV32I.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TrapFrame {
    /// Interrupted integer registers.
    pub regs: Registers,
    /// Return address. An exception handler that returns may advance it, for example past an
    /// `ecall` (4 bytes) or a compressed instruction (2 bytes).
    pub mepc: usize,
    // Restored on return; `mret` takes MPIE/MPIL/MPP from it, so handlers only read it.
    mcause: Mcause,
}

impl TrapFrame {
    /// Trap cause.
    pub const fn mcause(&self) -> Mcause {
        self.mcause
    }
}

/// Register `handler` as the exception handler.
///
/// `handler` must be a `fn(&mut bl_hal::rt::TrapFrame)`. Returning resumes at `frame.mepc`;
/// advance it to skip the faulting instruction (4 bytes, or 2 if compressed). Without a
/// registered handler, exceptions loop forever.
///
/// ```ignore
/// fn on_exception(frame: &mut bl_hal::rt::TrapFrame) {
///     if frame.mcause().exception() == Some(riscv::interrupt::Exception::MachineEnvCall) {
///         frame.mepc += 4; // step over `ecall`
///         return;
///     }
///     loop {}
/// }
/// bl_hal::exception_handler!(on_exception);
/// ```
#[macro_export]
macro_rules! exception_handler {
    ($handler:path) => {
        const _: () = {
            #[unsafe(export_name = "ExceptionHandler")]
            extern "C" fn __bl_hal_exception_handler(frame: &mut $crate::rt::TrapFrame) {
                let handler: fn(&mut $crate::rt::TrapFrame) = $handler;
                handler(frame)
            }
        };
    };
}

/// E907 `mcause` in CLIC mode.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Mcause(usize);

impl Mcause {
    /// Raw register value.
    pub const fn bits(self) -> usize {
        self.0
    }
    /// Interrupt (`true`) or exception (`false`).
    pub const fn is_interrupt(self) -> bool {
        self.0 & (1 << 31) != 0
    }
    /// Exception code, or the CLIC interrupt number for interrupts.
    pub const fn code(self) -> usize {
        self.0 & 0xfff
    }
    /// Standard RISC-V exception, or `None` for interrupts and non-standard codes.
    pub fn exception(self) -> Option<riscv::interrupt::Exception> {
        use riscv::ExceptionNumber as _;
        if self.is_interrupt() {
            return None;
        }
        riscv::interrupt::Exception::from_number(self.code()).ok()
    }
    /// Interrupt level before the trap (`MPIL`).
    pub const fn previous_level(self) -> u8 {
        (self.0 >> 16) as u8
    }
    /// `MIE` before the trap (`MPIE`).
    pub const fn previous_interrupt_enable(self) -> bool {
        self.0 & (1 << 27) != 0
    }
    /// Privilege mode before the trap (`MPP`): 0 user, 3 machine.
    pub const fn previous_privilege(self) -> u8 {
        ((self.0 >> 28) & 3) as u8
    }
}

impl fmt::Debug for Mcause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mcause")
            .field("bits", &format_args!("{:#010x}", self.0))
            .field("interrupt", &self.is_interrupt())
            .field("code", &self.code())
            .field("previous_level", &self.previous_level())
            .finish()
    }
}

#[cfg(all(feature = "rt", target_arch = "riscv32"))]
mod e907 {
    use core::arch::{asm, global_asm};
    use core::mem::{offset_of, size_of};

    use xuantie_riscv::register::mexstatus;

    use super::clic::CLIC;
    use super::{Registers, TrapFrame};
    /// Stack bytes per trap; RV32 keeps `sp` 16-byte aligned.
    const FRAME: usize = size_of::<TrapFrame>().next_multiple_of(16);

    // Runs before riscv-rt initializes RAM: no stack use, keep s0-s2 (riscv-rt's saved a0-a2).
    // Every layout must define `__swram_bss` and `__ewram_bss` (both 0 if it has no
    // `.wram_bss`), so a custom layout cannot skip the zeroing silently. A start of 0 skips it.
    global_asm!(
        ".section .init.pre_init, \"ax\"",
        ".global __pre_init",
        "__pre_init:",
        "    csrci mstatus, 8",
        "    lui t0, %hi(__swram_bss)",
        "    addi t0, t0, %lo(__swram_bss)",
        "    beqz t0, 2f",
        "    lui t1, %hi(__ewram_bss)",
        "    addi t1, t1, %lo(__ewram_bss)",
        "1:  bgeu t0, t1, 2f",
        "    sw zero, 0(t0)",
        "    addi t0, t0, 4",
        "    j 1b",
        "2:  ret",
    );

    macro_rules! trap_entry {
        ($($reg:ident),+) => {
            global_asm!(
                ".section .trap.start.bl_clic, \"ax\"",
                ".balign 64",
                ".global _start_trap",
                "_start_trap:",
                "    addi sp, sp, -{frame}",
                $(concat!("    sw ", stringify!($reg), ", {", stringify!($reg), "}(sp)"),)+
                "    csrr t0, mepc",
                "    csrr t1, mcause",
                "    sw t0, {mepc}(sp)",
                "    sw t1, {mcause}(sp)",
                "    mv a0, sp",
                "    call bl_e907_trap",
                // A handler may have re-enabled MIE; no trap may land between restoring
                // mepc/mcause and mret.
                "    csrci mstatus, 8",
                "    lw t0, {mepc}(sp)",
                "    lw t1, {mcause}(sp)",
                "    csrw mepc, t0",
                "    csrw mcause, t1",
                $(concat!("    lw ", stringify!($reg), ", {", stringify!($reg), "}(sp)"),)+
                "    addi sp, sp, {frame}",
                "    mret",
                frame = const FRAME,
                mepc = const offset_of!(TrapFrame, mepc),
                mcause = const offset_of!(TrapFrame, mcause),
                $($reg = const offset_of!(TrapFrame, regs) + offset_of!(Registers, $reg),)+
            );
        };
    }
    trap_entry!(ra, t0, t1, t2, t3, t4, t5, t6, a0, a1, a2, a3, a4, a5, a6, a7);

    // `Registers` mirrors `riscv_rt::TrapFrame` so frames are interchangeable.
    macro_rules! same_layout {
        ($($reg:ident),+) => {
            const _: () = {
                assert!(size_of::<Registers>() == size_of::<riscv_rt::TrapFrame>());
                $(assert!(offset_of!(Registers, $reg) == offset_of!(riscv_rt::TrapFrame, $reg));)+
                assert!(offset_of!(TrapFrame, regs) == 0);
            };
        };
    }
    same_layout!(ra, t0, t1, t2, t3, t4, t5, t6, a0, a1, a2, a3, a4, a5, a6, a7);

    unsafe extern "C" {
        fn _start_trap();
        fn DefaultHandler();
        fn ExceptionHandler(frame: &mut TrapFrame);
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn bl_e907_trap(frame: &mut TrapFrame) {
        let cause = frame.mcause;
        if !cause.is_interrupt() {
            return unsafe { ExceptionHandler(frame) };
        }
        match crate::IRQ_TABLE.get(cause.code()) {
            Some(&handler) => unsafe { handler() },
            None => unsafe { DefaultHandler() },
        }
    }

    // riscv-rt always links `_start_trap_rust`, which calls these. `mtvec` never points at
    // riscv-rt's entry, so they cannot run.
    #[unsafe(no_mangle)]
    extern "C" fn _dispatch_core_interrupt(_code: usize) {
        unreachable_trap()
    }
    #[unsafe(no_mangle)]
    extern "C" fn _dispatch_exception(_frame: *const (), _code: usize) {
        unreachable_trap()
    }
    fn unreachable_trap() -> ! {
        loop {
            core::hint::spin_loop();
        }
    }

    /// Initialize the CLIC in non-vectored mode and point `mtvec` at `_start_trap`.
    #[riscv_rt::setup_interrupts]
    unsafe fn setup_interrupts() {
        let clic = unsafe { &*CLIC };
        let info = clic.info.read();
        let count = usize::from(info.num_interrupt()).min(clic.interrupts.len());

        unsafe {
            for irq in &clic.interrupts[..count] {
                irq.int_ie.modify(|v| v.disable());
                irq.int_ip.modify(|v| v.clear_pending());
            }
            clic.cfg
                .modify(|cfg| cfg.set_nlbits(info.clicctlbits()).disable_vector_mode());
            clic.mint_thresh.modify(|v| v.set_mint_thresh(0));
            // Use the ordinary M-mode stack, not T-Head's automatic push/swap.
            mexstatus::clear_spushen();
            mexstatus::clear_spswapen();
            // riscv's `Mtvec` only models direct and vectored mode; 0b11 selects CLIC mode.
            let trap = _start_trap as *const () as usize;
            asm!("csrw mtvec, {vector}", vector = in(reg) (trap | 3), options(nostack));
            asm!("fence iorw, iorw", options(nostack));
        }
    }
}

/// CLIC line control. These only touch MMIO, so they work with or without the `rt` feature.
#[cfg(target_arch = "riscv32")]
mod clic {
    use core::arch::asm;

    use xuantie_riscv::peripheral::clic::Clic;

    pub(super) const CLIC: *const Clic = core::ptr::without_provenance(0xe080_0000);

    /// Enable a CLIC interrupt line in non-vectored mode.
    pub fn enable_irq(irq: crate::pac::Interrupt) {
        let num = irq as usize;
        assert!(num < crate::MAX_IRQ, "IRQ number out of range");
        let clic = unsafe { &*CLIC };
        let entry = &clic.interrupts[num];
        unsafe {
            entry
                .int_attr
                .modify(|attr| attr.set_trig(0).set_hardware_vector(false));
            entry.int_ctl.write(u8::MAX);
            entry.int_ie.modify(|v| v.enable());
            asm!("fence iorw, iorw", options(nostack));
        }
    }

    /// Enable a CLIC interrupt line as edge-triggered software-pendable at `priority`
    /// (lower than `u8::MAX` so hardware IRQs like `DM` and `MTIME` can preempt it when `MIE=1`).
    pub fn enable_sw_irq(irq: crate::pac::Interrupt, priority: u8) {
        let num = irq as usize;
        assert!(num < crate::MAX_IRQ, "IRQ number out of range");
        let clic = unsafe { &*CLIC };
        let entry = &clic.interrupts[num];
        unsafe {
            entry.int_ip.modify(|v| v.clear_pending());
            entry
                .int_attr
                .modify(|attr| attr.set_trig(1).set_hardware_vector(false));
            entry.int_ctl.write(priority);
            entry.int_ie.modify(|v| v.enable());
            asm!("fence iorw, iorw", options(nostack));
        }
    }

    /// Pend a software-triggered CLIC interrupt line.
    pub fn pend_irq(irq: crate::pac::Interrupt) {
        let num = irq as usize;
        assert!(num < crate::MAX_IRQ, "IRQ number out of range");
        let clic = unsafe { &*CLIC };
        unsafe {
            let ip_ptr = core::ptr::addr_of!(clic.interrupts[num].int_ip) as *mut u8;
            ip_ptr.write_volatile(1);
            asm!("fence iorw, iorw", options(nostack));
        }
    }

    /// Clear the pending bit on a software-triggered CLIC interrupt line.
    pub fn clear_irq_pending(irq: crate::pac::Interrupt) {
        let num = irq as usize;
        assert!(num < crate::MAX_IRQ, "IRQ number out of range");
        let clic = unsafe { &*CLIC };
        unsafe {
            clic.interrupts[num].int_ip.modify(|v| v.clear_pending());
            asm!("fence iorw, iorw", options(nostack));
        }
    }

    /// Disable a CLIC interrupt line.
    pub fn disable_irq(irq: crate::pac::Interrupt) {
        let num = irq as usize;
        assert!(num < crate::MAX_IRQ, "IRQ number out of range");
        let clic = unsafe { &*CLIC };
        let entry = &clic.interrupts[num];
        unsafe {
            entry.int_ie.modify(|v| v.disable());
            asm!("fence iorw, iorw", options(nostack));
        }
    }
}

#[cfg(target_arch = "riscv32")]
pub use clic::{clear_irq_pending, disable_irq, enable_sw_irq, pend_irq};
#[cfg(target_arch = "riscv32")]
pub(crate) use clic::enable_irq;

// Host builds (unit tests) have no CLIC.
#[cfg(not(target_arch = "riscv32"))]
pub fn enable_sw_irq(_irq: crate::pac::Interrupt, _priority: u8) {}

#[cfg(not(target_arch = "riscv32"))]
pub fn pend_irq(_irq: crate::pac::Interrupt) {}

#[cfg(not(target_arch = "riscv32"))]
pub fn clear_irq_pending(_irq: crate::pac::Interrupt) {}

#[cfg(not(target_arch = "riscv32"))]
pub(crate) fn enable_irq(_irq: crate::pac::Interrupt) {}

#[cfg(not(target_arch = "riscv32"))]
pub fn disable_irq(_irq: crate::pac::Interrupt) {}
