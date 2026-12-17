//! E907 L1 cache control.
//!
//! The boot ROM leaves the caches off, and the SDK turns them on in
//! `SystemInit`. Firmware executing in place from flash wants at least the
//! instruction cache: without it every instruction is a flash read.

/// Turn on the E907 instruction cache, invalidating it first.
///
/// This is the SDK's `csi_icache_enable`. Call it early in firmware that runs
/// from flash. Code that writes instructions to RAM and then runs them (a RAM
/// loader, for instance) must invalidate the cache itself afterwards.
pub fn enable_icache() {
    #[cfg(target_arch = "riscv32")]
    // SAFETY: T-Head `fence`/`fence.i`, `icache.iall` and the `MHCR`
    // read-modify-write only change cache state; the cache is invalidated
    // before it is enabled, so no stale line can be fetched.
    unsafe {
        core::arch::asm!(
            ".word 0x0ff0000f", // fence
            ".word 0x0000100f", // fence.i
            ".word 0x0100000b", // icache.iall
            "csrsi 0x7c1, 1",   // MHCR.IE
            ".word 0x0ff0000f",
            ".word 0x0000100f",
            options(nostack, preserves_flags),
        );
    }
}
