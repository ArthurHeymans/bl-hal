OUTPUT_ARCH(riscv)
ENTRY(_start)

INCLUDE memory.x
INCLUDE device.x

/*
 * One-time RAM bootstrap layout: runs from upper OCRAM (0x62FE_8000..0x6301_0000)
 * so 0x62FC_0400..0x62FE_8000 (159 KiB) stays free as the flash-staging buffer.
 */
MEMORY {
    BOOT_RAM (rwx) : ORIGIN = 0x62fe8000, LENGTH = 0x28000
}

SECTIONS {
    .text : ALIGN(64) {
        KEEP(*(.text.entry))
        *(.text .text.*)
    } > BOOT_RAM

    .rodata : ALIGN(4) {
        *(.rodata .rodata.* .srodata .srodata.*)
    } > BOOT_RAM

    .data : ALIGN(4) {
        sdata = .;
        *(.data .data.* .sdata .sdata.*)
        . = ALIGN(4);
        edata = .;
    } > BOOT_RAM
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
