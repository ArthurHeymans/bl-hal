OUTPUT_ARCH(riscv)
ENTRY(_start)

INCLUDE memory.x
INCLUDE device.x

/*
 * XIP flash layout for bl618-usb-boot:
 *   - .text / .rodata execute in-place from XIP_FLASH (0xA000_0000, flash offset 0x1000).
 *   - .data / .bss / stack live in the uncached alias of high OCRAM
 *     (0x2300_0000..0x2301_0000, 64 KiB) so USB VDMA is coherent even when BootROM
 *     XIP boot leaves D-cache enabled, and 0x62FC_0400..0x6300_0000 stays free for apps.
 */
MEMORY {
    BOOT_RAM (rw) : ORIGIN = 0x23000000, LENGTH = 0x10000
}

SECTIONS {
    .text : ALIGN(64) {
        KEEP(*(.text.entry))
        *(.text .text.*)
    } > XIP_FLASH

    .rodata : ALIGN(4) {
        *(.rodata .rodata.* .srodata .srodata.*)
    } > XIP_FLASH

    .data : ALIGN(4) {
        sdata = .;
        *(.data .data.* .sdata .sdata.*)
        . = ALIGN(4);
        edata = .;
    } > BOOT_RAM AT > XIP_FLASH
    sidata = LOADADDR(.data);

    .bss (NOLOAD) : ALIGN(16) {
        *(.bss.uninit)
        sbss = .;
        *(.bss .bss.* .sbss .sbss.*)
        . = ALIGN(4);
        ebss = .;
    } > BOOT_RAM

    /DISCARD/ : { *(.eh_frame .eh_frame.*) }
}
