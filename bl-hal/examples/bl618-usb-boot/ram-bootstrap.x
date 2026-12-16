/*
 * One-time RAM bootstrap layout (used with riscv-rt's link.x): runs from upper OCRAM
 * (0x62FE_8000..0x6301_0000) so 0x62FC_0400..0x62FE_8000 (159 KiB) stays free as the
 * flash-staging buffer. Build with:
 *   RUSTFLAGS="-C link-arg=-Tram-bootstrap.x -C link-arg=-Tlink.x" cargo build --release
 */
MEMORY {
    BOOT_RAM (rwx) : ORIGIN = 0x62fe8000, LENGTH = 0x28000
}

REGION_ALIAS("REGION_TEXT", BOOT_RAM);
REGION_ALIAS("REGION_RODATA", BOOT_RAM);
REGION_ALIAS("REGION_DATA", BOOT_RAM);
REGION_ALIAS("REGION_BSS", BOOT_RAM);
REGION_ALIAS("REGION_HEAP", BOOT_RAM);
REGION_ALIAS("REGION_STACK", BOOT_RAM);

/* Upload staging window: app OCRAM below this image. */
__bl_stage_start = 0x62fc0400;
__bl_stage_end = ORIGIN(BOOT_RAM);

/* No .wram_bss in this layout; bl-hal requires the bounds anyway. */
__swram_bss = 0;
__ewram_bss = 0;

/* riscv-rt uses the rest of BOOT_RAM; fail the link below 16 KiB of stack. */
_hart_stack_size = 16K;

/* Unwind tables are unused (panic = abort). */
SECTIONS {
    /DISCARD/ : { *(.eh_frame .eh_frame.*) }
} INSERT AFTER .uninit;
