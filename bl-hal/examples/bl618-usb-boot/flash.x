/*
 * XIP flash layout for bl618-usb-boot (used with riscv-rt's link.x):
 *   - .text / .rodata execute in-place from XIP_FLASH (0xA000_0000, flash offset 0x1000).
 *   - .data / .bss / stack live in the uncached alias of high OCRAM
 *     (0x2300_0000..0x2301_0000, 64 KiB) so USB VDMA is coherent even when BootROM
 *     XIP boot leaves D-cache enabled, and 0x62FC_0400..0x6300_0000 stays free for apps.
 */
MEMORY {
    XIP_FLASH (rx) : ORIGIN = 0xa0000000, LENGTH = 0x400000
    BOOT_RAM (rw) : ORIGIN = 0x23000000, LENGTH = 0x10000
}

REGION_ALIAS("REGION_TEXT", XIP_FLASH);
REGION_ALIAS("REGION_RODATA", XIP_FLASH);
REGION_ALIAS("REGION_DATA", BOOT_RAM);
REGION_ALIAS("REGION_BSS", BOOT_RAM);
REGION_ALIAS("REGION_HEAP", BOOT_RAM);
REGION_ALIAS("REGION_STACK", BOOT_RAM);

/* Upload staging window: from the start of app OCRAM up to the cached alias of BOOT_RAM. */
__bl_stage_start = 0x62fc0400;
__bl_stage_end = ORIGIN(BOOT_RAM) + 0x40000000;

/* No .wram_bss in this layout; bl-hal requires the bounds anyway. */
__swram_bss = 0;
__ewram_bss = 0;

/* riscv-rt uses the rest of BOOT_RAM; fail the link below 16 KiB of stack. */
_hart_stack_size = 16K;

/* Unwind tables are unused (panic = abort). */
SECTIONS {
    /DISCARD/ : { *(.eh_frame .eh_frame.*) }
} INSERT AFTER .uninit;
