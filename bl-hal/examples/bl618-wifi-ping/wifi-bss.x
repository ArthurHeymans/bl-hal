/* Zero-initialized CPU-only Wi-Fi storage in WRAM.
 * Inserted after .bss so riscv-rt's startup loop zeros it (it pushes __ebss).
 * OCRAM ends where WRAM starts, so __sbss..__ebss is one contiguous range. */
SECTIONS {
    .wifi_bss (NOLOAD) : ALIGN(32) {
        *(.wifi_bss)
        . = ALIGN(32);
    } > WRAM
} INSERT AFTER .bss;

ASSERT(ORIGIN(OCRAM) + LENGTH(OCRAM) == ORIGIN(WRAM), "noncontiguous BSS");
/* __sbss..__ebss now also covers .uninit and the stack; .uninit would be zeroed. */
ASSERT(SIZEOF(.uninit) == 0, ".uninit is zeroed in this layout; move it or zero .wifi_bss separately");
/* Startup zeros __sbss..__ebss before main() switches EM_SEL to EM_0K. */
ASSERT(__ebss <= ORIGIN(WRAM) + 96K, ".wifi_bss exceeds the minimum boot-time WRAM partition");
/* main() reclaims the 32 KiB exchange memory partition before Wifi::new(). */
ASSERT(ADDR(.wifi_ram) + SIZEOF(.wifi_ram) <= ORIGIN(WRAM) + 160K,
       "Wi-Fi buffers exceed the 160 KiB WRAM partition");
