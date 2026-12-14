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
        ocram_bss_end = .;
    } > OCRAM

    ASSERT(ORIGIN(OCRAM) + LENGTH(OCRAM) == ORIGIN(WRAM), "noncontiguous BSS")
    .wifi_bss (NOLOAD) : ALIGN(32) {
        *(.wifi_bss)
        . = ALIGN(32);
    } > WRAM
    ebss = SIZEOF(.wifi_bss) ? ADDR(.wifi_bss) + SIZEOF(.wifi_bss) : ocram_bss_end;
    ASSERT(ebss <= ORIGIN(WRAM) + 96K,
           ".wifi_bss exceeds the minimum boot-time WRAM partition")

    .wifi_ram (NOLOAD) : ALIGN(32) {
        *(.wifi_ram .wifi_ram.*)
    } > WRAM

    /* EM_32K reserves the top 32 KiB of WRAM for RW-BLE Exchange Memory, leaving 128 KiB for Wi-Fi. */
    ASSERT(ADDR(.wifi_ram) + SIZEOF(.wifi_ram) <= ORIGIN(WRAM) + 128K,
           "Wi-Fi buffers exceed the 128 KiB EM_32K WRAM partition")

    /DISCARD/ : { *(.eh_frame .eh_frame.*) }
}
