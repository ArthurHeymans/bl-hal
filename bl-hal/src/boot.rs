//! Starting an image elsewhere in flash, for second-stage bootloaders.
//!
//! The flash controller maps flash at [`XIP_BASE`] from an offset. The boot
//! ROM sets that offset from the boot header (`0x1000` for an image right
//! behind its header), so code runs in place without knowing where in flash
//! it is. A bootloader keeping two images, for over-the-air updates, links
//! both to run from [`XIP_BASE`] and picks one by moving the offset before
//! jumping there, as Bouffalo's boot2 does.

/// Where flash is mapped for execution in place.
pub const XIP_BASE: u32 = 0xA000_0000;

/// `SF_CTRL_SF_ID0_OFFSET`: the flash offset mapped at [`XIP_BASE`].
const SF_ID0_OFFSET: usize = 0x2000_B0A0;

/// The flash offset mapped at [`XIP_BASE`], so where the running image is.
pub fn image_offset() -> u32 {
    // SAFETY: a plain read of an SF_CTRL configuration register.
    unsafe { core::ptr::without_provenance::<u32>(SF_ID0_OFFSET).read_volatile() }
}

/// Map flash from `offset` at [`XIP_BASE`] and jump there, as a reset into
/// that image would.
///
/// The image must be linked to run from [`XIP_BASE`] with its entry point
/// there, as an image behind a boot header is. Interrupts are turned off and
/// the caches cleaned and invalidated first, so nothing the caller fetched or
/// wrote through the old mapping survives into the new image.
///
/// Peripherals keep the state the caller left them in: start the image before
/// bringing up anything it would not expect.
pub fn boot_at(offset: u32) -> ! {
    #[cfg(target_arch = "riscv32")]
    // SAFETY: runs from RAM, so remapping flash under it is harmless, and
    // never returns into code fetched through the old mapping.
    unsafe {
        ram::boot_at(offset)
    }
    #[cfg(not(target_arch = "riscv32"))]
    {
        let _ = offset;
        unimplemented!("boot_at only runs on the BL616")
    }
}

#[cfg(target_arch = "riscv32")]
mod ram {
    /// Lives in `.data`, copied to RAM at boot: once the offset changes, flash
    /// at `XIP_BASE` belongs to the other image.
    #[unsafe(link_section = ".data.bl_hal_boot")]
    #[inline(never)]
    pub(super) unsafe fn boot_at(offset: u32) -> ! {
        unsafe {
            core::arch::asm!(
                "csrci mstatus, 8",                  // MIE off
                ".insn i 0x0B, 0, x0, x0, 0x003",    // th.dcache.ciall
                "fence",
                "sw {offset}, 0({reg})",
                "fence",
                ".insn i 0x0B, 0, x0, x0, 0x010",    // th.icache.iall
                "fence.i",
                "jr {entry}",
                offset = in(reg) offset,
                reg = in(reg) super::SF_ID0_OFFSET,
                entry = in(reg) super::XIP_BASE,
                options(noreturn),
            )
        }
    }
}
