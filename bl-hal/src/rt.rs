//! E907 startup, static CLIC interrupt dispatch, and critical-section implementation.

#[cfg(all(feature = "rt", target_arch = "riscv32"))]
mod e907 {
    use core::arch::{asm, global_asm, naked_asm};

    use xuantie_riscv::peripheral::clic::Clic;

    const CLIC: *const Clic = core::ptr::without_provenance(0xe080_0000);

    /// Default 16 KiB stack in `.bss.uninit` (16-byte aligned for RV32 ABI).
    #[repr(C, align(16))]
    struct Stack<const N: usize>([u8; N]);

    const STACK_SIZE: usize = 16 * 1024;
    #[unsafe(link_section = ".bss.uninit")]
    static mut STACK: Stack<STACK_SIZE> = Stack([0; STACK_SIZE]);

    #[unsafe(naked)]
    #[unsafe(link_section = ".text.entry")]
    #[unsafe(export_name = "_start")]
    unsafe extern "C" fn start() -> ! {
        naked_asm!(
            "   csrci   mstatus, 8",
            "   la      sp, {stack}",
            "   li      t0, {stack_size}",
            "   add     sp, sp, t0",
            "   la      t1, sbss",
            "   la      t2, ebss",
            "1: bgeu    t1, t2, 2f",
            "   sw      zero, 0(t1)",
            "   addi    t1, t1, 4",
            "   j       1b",
            "2: la      t3, sidata",
            "   la      t4, sdata",
            "   la      t5, edata",
            "3: bgeu    t4, t5, 4f",
            "   lw      t6, 0(t3)",
            "   sw      t6, 0(t4)",
            "   addi    t3, t3, 4",
            "   addi    t4, t4, 4",
            "   j       3b",
            "4: call    {main}",
            "5: j       5b",
            stack = sym STACK,
            stack_size = const STACK_SIZE,
            main = sym main,
        );
    }

    unsafe extern "Rust" {
        fn main() -> !;
    }

    global_asm!(
        ".section .text.bl_e907_trap, \"ax\", @progbits",
        ".balign 64",
        ".global bl_e907_trap",
        ".type bl_e907_trap, @function",
        "bl_e907_trap:",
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
        "    csrr a0, mcause",
        "    sw t0, 64(sp)",
        "    sw a0, 68(sp)",
        "    bgez a0, bl_unexpected_trap",
        "    slli a0, a0, 20",
        "    srli a0, a0, 20",
        "    call bl_e907_dispatch_irq",
        "    csrci mstatus, 8",
        "    lw t0, 64(sp)",
        "    lw t1, 68(sp)",
        "    csrw mepc, t0",
        "    csrw mcause, t1",
        "    lw ra, 0(sp)",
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
        ".size bl_e907_trap, . - bl_e907_trap",
        ".global bl_unexpected_trap",
        "bl_unexpected_trap:",
        "    j bl_unexpected_trap",
    );

    unsafe extern "C" {
        fn bl_e907_trap();
        fn bl_unexpected_trap();
    }

    #[unsafe(no_mangle)]
    extern "C" fn bl_e907_dispatch_irq(irq_num: usize) {
        if let Some(&handler) = crate::IRQ_TABLE.get(irq_num) {
            unsafe { handler() };
        } else {
            unsafe { bl_unexpected_trap() };
        }
    }

    /// Initialize E907 CLIC in non-vectored mode and install the shared trap handler.
    ///
    /// # Safety
    /// Must be called once during early machine-mode boot with interrupts disabled.
    pub unsafe fn init_clic() {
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
            let trap = bl_e907_trap as *const () as usize;
            asm!("csrw mtvec, {vector}", vector = in(reg) (trap | 3), options(nostack));
            asm!("fence iorw, iorw", options(nostack));
        }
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

    struct SingleHartCriticalSection;
    critical_section::set_impl!(SingleHartCriticalSection);

    unsafe impl critical_section::Impl for SingleHartCriticalSection {
        unsafe fn acquire() -> critical_section::RawRestoreState {
            let was_enabled = riscv::register::mstatus::read().mie();
            riscv::interrupt::disable();
            was_enabled
        }

        unsafe fn release(was_enabled: critical_section::RawRestoreState) {
            if was_enabled {
                unsafe { riscv::interrupt::enable() };
            }
        }
    }
}

#[cfg(all(feature = "rt", target_arch = "riscv32"))]
pub use e907::{clear_irq_pending, enable_sw_irq, pend_irq};
#[cfg(all(feature = "rt", target_arch = "riscv32"))]
pub(crate) use e907::{disable_irq, enable_irq, init_clic};

#[cfg(not(all(feature = "rt", target_arch = "riscv32")))]
pub fn enable_sw_irq(_irq: crate::pac::Interrupt, _priority: u8) {}

#[cfg(not(all(feature = "rt", target_arch = "riscv32")))]
pub fn pend_irq(_irq: crate::pac::Interrupt) {}

#[cfg(not(all(feature = "rt", target_arch = "riscv32")))]
pub fn clear_irq_pending(_irq: crate::pac::Interrupt) {}

#[cfg(not(all(feature = "rt", target_arch = "riscv32")))]
pub(crate) unsafe fn init_clic() {}

#[cfg(not(all(feature = "rt", target_arch = "riscv32")))]
pub(crate) fn enable_irq(_irq: crate::pac::Interrupt) {}

#[cfg(not(all(feature = "rt", target_arch = "riscv32")))]
pub(crate) fn disable_irq(_irq: crate::pac::Interrupt) {}
