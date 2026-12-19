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
    {
        riscv::asm::fence();
        riscv::asm::fence_i();
        // SAFETY: `icache.iall` and setting `MHCR.IE` only change cache state;
        // the cache is invalidated before it is enabled, so no stale line can
        // be fetched.
        unsafe {
            xuantie_riscv::asm::icache_iall();
            xuantie_riscv::register::mhcr::set_ie();
        }
        riscv::asm::fence();
        riscv::asm::fence_i();
    }
}
