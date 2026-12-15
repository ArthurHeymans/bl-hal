/* EM_32K reserves the top 32 KiB of WRAM for BLE exchange memory, leaving 128 KiB for Wi-Fi. */
ASSERT(ADDR(.wifi_ram) + SIZEOF(.wifi_ram) <= ORIGIN(WRAM) + 128K,
       "Wi-Fi buffers exceed the 128 KiB EM_32K WRAM partition");
