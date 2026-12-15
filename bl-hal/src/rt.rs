//! E907 CLIC glue for `riscv-rt`: trap vector setup and interrupt/exception dispatch.
//!
//! `riscv-rt` owns startup, `.data`/`.bss` init, the linker script, and the trap frame save.
//! This module adapts its direct-mode trap path to the E907 CLIC:
//!
//! - `mtvec` must be 64-byte aligned with mode `0b11` (CLIC), while `riscv-rt` only
//!   aligns `_default_start_trap` to 4 bytes, so this module provides `_start_trap`.
//! - Handlers may re-enable `MIE` so higher-level IRQs preempt them (the BLE IRQ executor
//!   does). A nested trap overwrites `mepc` and `mcause`, and in CLIC mode `mret` restores
//!   the interrupt level from `mcause`, so `_start_trap` saves both on the stack around
//!   riscv-rt's `_start_trap_rust`. `_default_start_trap` does not.
//!   Exceptions skip that restore, so an `ExceptionHandler` that writes `mepc` (for example
//!   to step over an `ecall`) behaves as with riscv-rt's own entry.
//!   An `ExceptionHandler` must not re-enable `MIE`: a nested IRQ would leave the live
//!   `mepc` pointing into the handler.
//! - In CLIC mode `mcause` also carries MPP/MPIE/MPIL above the exception code, so the
//!   interrupt dispatcher masks it to its low 12 bits. All exceptions go to
//!   `ExceptionHandler`; per-cause `#[riscv_rt::exception]` and `#[riscv_rt::core_interrupt]`
//!   handlers are not dispatched.
//! - `__pre_init` clears `mstatus.MIE`, since riscv-rt only clears `mie`, which the CLIC
//!   ignores. A loader that jumps in with interrupts enabled would otherwise trap early.
//! - The trap entry saves integer registers only, so `build.rs` rejects targets with the
//!   F or D extension (riscv-rt would enable the FPU and ISRs could clobber FP state).

#[cfg(all(feature = "rt", target_arch = "riscv32"))]
mod e907 {
    use core::arch::{asm, global_asm};

    use xuantie_riscv::peripheral::clic::Clic;

    const CLIC: *const Clic = core::ptr::without_provenance(0xe080_0000);
    /// CLIC `mcause.EXCCODE` width.
    const EXCCODE_MASK: usize = 0xfff;

    // Frame: riscv_rt::TrapFrame (ra, t0-t6, a0-a7) at 0..64, then mepc and mcause.
    global_asm!(
        ".section .init.pre_init, \"ax\"",
        ".global __pre_init",
        "__pre_init:",
        "    csrci mstatus, 8",
        "    ret",
    );

    global_asm!(
        ".section .trap.start.bl_clic, \"ax\"",
        ".balign 64",
        ".global _start_trap",
        "_start_trap:",
        "    addi sp, sp, -80",
        "    sw ra, 0(sp)",
        "    sw t0, 4(sp)",
        "    sw t1, 8(sp)",
        "    sw t2, 12(sp)",
        "    sw t3, 16(sp)",
        "    sw t4, 20(sp)",
        "    sw t5, 24(sp)",
        "    sw t6, 28(sp)",
        "    sw a0, 32(sp)",
        "    sw a1, 36(sp)",
        "    sw a2, 40(sp)",
        "    sw a3, 44(sp)",
        "    sw a4, 48(sp)",
        "    sw a5, 52(sp)",
        "    sw a6, 56(sp)",
        "    sw a7, 60(sp)",
        "    csrr t0, mepc",
        "    csrr t1, mcause",
        "    sw t0, 64(sp)",
        "    sw t1, 68(sp)",
        "    mv a0, sp",
        "    call _start_trap_rust",
        // A handler may have re-enabled MIE; no trap may land between restoring mepc/mcause and mret.
        "    csrci mstatus, 8",
        "    lw t1, 68(sp)",
        // Exceptions keep the live mepc/mcause so ExceptionHandler can change the return PC.
        "    bgez t1, 1f",
        "    lw t0, 64(sp)",
        "    csrw mepc, t0",
        "    csrw mcause, t1",
        "1:  lw ra, 0(sp)",
        "    lw t0, 4(sp)",
        "    lw t1, 8(sp)",
        "    lw t2, 12(sp)",
        "    lw t3, 16(sp)",
        "    lw t4, 20(sp)",
        "    lw t5, 24(sp)",
        "    lw t6, 28(sp)",
        "    lw a0, 32(sp)",
        "    lw a1, 36(sp)",
        "    lw a2, 40(sp)",
        "    lw a3, 44(sp)",
        "    lw a4, 48(sp)",
        "    lw a5, 52(sp)",
        "    lw a6, 56(sp)",
        "    lw a7, 60(sp)",
        "    addi sp, sp, 80",
        "    mret",
    );

    unsafe extern "C" {
        fn _start_trap();
        fn DefaultHandler();
        fn ExceptionHandler(trap_frame: &riscv_rt::TrapFrame);
    }

    /// Initialize the CLIC in non-vectored mode and point `mtvec` at [`_start_trap`].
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
            asm!("csrc 0x7e1, {mask}", mask = in(reg) (3u32 << 16), options(nostack));
            let trap = _start_trap as *const () as usize;
            asm!("csrw mtvec, {vector}", vector = in(reg) (trap | 3), options(nostack));
            asm!("fence iorw, iorw", options(nostack));
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn _dispatch_core_interrupt(code: usize) {
        match crate::IRQ_TABLE.get(code & EXCCODE_MASK) {
            Some(&handler) => unsafe { handler() },
            None => unsafe { DefaultHandler() },
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn _dispatch_exception(trap_frame: &riscv_rt::TrapFrame, _code: usize) {
        unsafe { ExceptionHandler(trap_frame) };
    }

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

#[cfg(all(feature = "rt", target_arch = "riscv32"))]
pub use e907::{clear_irq_pending, enable_sw_irq, pend_irq};
#[cfg(all(feature = "rt", target_arch = "riscv32"))]
pub(crate) use e907::{disable_irq, enable_irq};

#[cfg(not(all(feature = "rt", target_arch = "riscv32")))]
pub fn enable_sw_irq(_irq: crate::pac::Interrupt, _priority: u8) {}

#[cfg(not(all(feature = "rt", target_arch = "riscv32")))]
pub fn pend_irq(_irq: crate::pac::Interrupt) {}

#[cfg(not(all(feature = "rt", target_arch = "riscv32")))]
pub fn clear_irq_pending(_irq: crate::pac::Interrupt) {}

#[cfg(not(all(feature = "rt", target_arch = "riscv32")))]
pub(crate) fn enable_irq(_irq: crate::pac::Interrupt) {}

#[cfg(not(all(feature = "rt", target_arch = "riscv32")))]
pub(crate) fn disable_irq(_irq: crate::pac::Interrupt) {}
