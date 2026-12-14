# bl-rust

Embassy-native Rust HAL, PAC, and chip metadata workspace for Bouffalo Lab BL616/BL618 RISC-V (E907) microcontrollers, modeled on `ch32-hal` / `embassy-stm32`.

## Crates

- [`bl-data`](bl-data): YAML chip/register definitions and generator (`bl-data-gen`) producing `bl-metadata` and `bl-metapac`.
- [`bl-metadata`](bl-metadata): Compile-time chip metadata (memory map, interrupts, pin lists, peripheral descriptors).
- [`bl-metapac`](bl-metapac): Typed MMIO register PAC generated from `bl-data`.
- [`bl-hal`](bl-hal): Async (`embassy`) + blocking HAL implementing `embedded-hal` 1.0, `embedded-hal-async`, `embedded-io` / `embedded-io-async`, `embassy-usb-driver`, `embedded-storage`, and `rand_core`.
- [`tools/bl-usb-load`](tools/bl-usb-load): Host CLI and Cargo runner for the persistent XIP USB CDC-ACM bootloader (`bl618-usb-boot`).

## Supported Peripherals (BL616 / BL618)

- **Runtime & Clocks**: E907 startup, static `.rodata` CLIC IRQ dispatch, `bind_interrupts!`, `critical-section`, Embassy `MTIME` 1 MHz time driver (`bl_hal::rt`, `clocks`, `time_driver`).
- **GPIO & EXTI**: `Input`, `Output`, `Flex`, and async `ExtiInput` (`GPIO_INT0` IRQ 60).
- **UART**: `Uart` / `UartTx` / `UartRx` (blocking + async + owned DMA TX/RX) with compile-time `UART_MUXn` slot ownership.
- **I2C**: `I2c` (blocking + async, `sub_addr` repeated-START transaction planner, bounded timeouts).
- **SPI**: `Spi` (blocking + async + owned TX/RX DMA with RX FIFO drain).
- **DMA**: `DmaChannel` (blocking + async PL080 `DMA0_CH0..3`, `DMA0_ALL` IRQ 31).
- **PWM**: `Pwm::split()` into four typed `PwmChannel<T, 0..3>` handles (`SetDutyCycle`) with sealed `PwmPin<CH>` traits.
- **GPADC**: 16-bit oversampled blocking + async `Adc` (`GPADC_DMA` IRQ 41).
- **USB**: High-Speed (480 Mbps) / Full-Speed FOTG210 `embassy-usb-driver` with static uncached DMA buffers (`USB` IRQ 37).
- **Flash**: Internal SPI NOR flash (`embedded-storage` `NorFlash` / `ReadNorFlash`).
- **TRNG & Crypto (`crypto`)**: `SEC_ENG` hardware TRNG (`rand_core::RngCore` + `CryptoRng`), SHA-1/SHA-256 + PBKDF2-HMAC-SHA1, and AES-128-CCM DMA offload.
- **Timer, Watchdog & Power (`timer`, `rtc`, `pm`)**: `TIMER0` split into two 32-bit `HardwareTimer` channels, a 16-bit key-unlocked `Watchdog`, 40-bit 32 kHz HBN `Rtc`, and `PDS`/`HBN` power management (`PDS1` retained sleep with `PDS_WAKEUP` IRQ 66, async `HBN_OUT0` RTC alarm IRQ 67, `HBN0..2` deep hibernation, and `HBN_RSV0..3` retention scratchpad).
- **Wi-Fi 6 (`wifi`)**: Pure-Rust 2.4 GHz driver with passive scan, STA mode (Open, WPA2-PSK, optional WPA3-SAE Group 19 + PMF/BIP-CMAC-128 via `wifi-wpa3`), SoftAP mode (Open & WPA2-PSK), HT20 & HE20 (1SS MCS 0–9, LDPC, 0.8 µs GI, adaptive MCS, TX A-MPDU/A-MSDU, 24-slot RX Block Ack), `embassy-net` driver, channel rediscovery, and DTIM-aware MAC idle.
- **BLE 5.x (`ble`, `ble-hci`)**: Pure-Rust RivieraWaves RW-DM/RW-BLE 5.2 baseband driver (`EM_32K` exchange memory + shared `rf::RadioLease` + concurrent Wi-Fi/BLE PTA coexistence) with legacy/connectable advertising (`ADV_NONCONN_IND`, `ADV_IND` + `SCAN_RSP`), passive scanning with RSSI, peripheral connection Link Layer (CSA #1 & #2 channel hopping, anchor re-sync, LLCP, and L2CAP/ATT framing), RW-DM IRQ-driven async wakeups, and an optional `bt-hci` `Transport` / `ExternalController` adapter (`ble-hci`) tested live with `trouble-host`.
- **IEEE 802.15.4 (`m154`)**: Pure-Rust 2.4 GHz 802.15.4 radio with hardware auto-ACK, extended-address filtering, shared `rf::RadioLease` coexistence arbiter, and optional `openthread-driver` `Radio` implementation.

## Quick Start (BL618)

Regenerate metadata and PAC after editing `bl-data/data/`:

```bash
cargo run -p bl-data -- --data-dir bl-data/data --out-metadata bl-metadata --out-metapac bl-metapac
```

Build the host USB loader and run an example over the XIP USB bootloader (`bl618-usb-boot`):

```bash
(cd tools/bl-usb-load && cargo build --release)
(cd bl-hal/examples/bl618-selftest && cargo build --release)
tools/bl-usb-load/target/release/bl-usb-load load \
  bl-hal/examples/bl618-selftest/target/riscv32imac-unknown-none-elf/release/bl618-selftest \
  --uart /dev/ttyUSB0 --uart-secs 3
```
