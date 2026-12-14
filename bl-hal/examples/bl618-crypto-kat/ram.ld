OUTPUT_ARCH(riscv)
ENTRY(_start)

INCLUDE memory.x
INCLUDE device.x

SECTIONS {
    .text : ALIGN(64) {
        KEEP(*(.text.entry))
        *(.text .text.*)
    } > OCRAM

    .rodata : ALIGN(4) {
        *(.rodata .rodata.* .srodata .srodata.*)
    } > OCRAM

    .data : ALIGN(4) {
        sdata = .;
        *(.data .data.* .sdata .sdata.*)
        . = ALIGN(4);
        edata = .;
    } > OCRAM
    sidata = LOADADDR(.data);

    .bss (NOLOAD) : ALIGN(16) {
        *(.bss.uninit)
        sbss = .;
        *(.bss .bss.* .sbss .sbss.*)
        . = ALIGN(4);
        ebss = .;
    } > OCRAM

    .wifi_ram (NOLOAD) : ALIGN(32) {
        *(.wifi_ram .wifi_ram.*)
    } > WRAM

    /DISCARD/ : { *(.eh_frame .eh_frame.*) }
}
