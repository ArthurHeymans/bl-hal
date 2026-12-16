# bl-hal

Embassy HAL for Bouffalo Lab BL616/BL618 (T-Head E907 RISC-V, Wi-Fi 6, BLE 5, 802.15.4).

Community project; not affiliated with or endorsed by Bouffalo Lab.

> **Note**
> Under active development. APIs change without notice.

| Crate | Purpose |
|---|---|
| [`bl-hal`](bl-hal) | Async (Embassy) and blocking drivers. Implements `embedded-hal` 1.0, `embedded-hal-async`, `embedded-io(-async)`, `embedded-storage`, `embassy-usb-driver`, `embassy-net-driver` and `bt-hci`. |
| [`bl-metapac`](bl-metapac) | Generated register access, `memory.x` and `device.x`. |
| [`bl-data`](bl-data) | Register, interrupt and memory YAML. Generates `bl-metapac` and `bl-metadata`. |
| [`tools/bl-usb-load`](tools/bl-usb-load) | Host CLI and Cargo runner for the `bl618-usb-boot` USB bootloader. |

## Chips

| Chip | Package | Status |
|---|---|---|
| BL616 | QFN40 | ✅ All hardware results below come from a BL616 board. |
| BL618 | QFN56 | ❓ Builds in CI. Same die as BL616 with more bonded GPIOs; not run on a QFN56 board yet. |

The examples enable the `bl618` feature. Their pins are bonded on both packages.

## Peripherals

- ✅ Tested on hardware
- ❓ Implemented, not tested on hardware
- ❌ Not implemented

"Verified by" names the example that exercises the driver. `selftest` is `bl618-selftest` and `soc-engines` is `bl618-soc-engines`; the bracketed number is the check printed on UART.

### System

| Peripheral | Module | Async | Status | Verified by / notes |
|---|---|---|---|---|
| Runtime: startup, CLIC interrupts | `rt` | – | ✅ | `bl618-embassy`; nested interrupts by `bl618-ble-trouble` (BLE executor preempted by DM and MTIME) |
| Runtime: `ExceptionHandler` | `rt` | – | ✅ | One-off builds (illegal instruction, `ecall` step-over); no example in the repo |
| Clocks | `clocks` | – | ✅ | every example |
| Audio PLL (AUPLL) | `clocks` | – | ✅ | `soc-engines` [9]–[12] |
| Embassy time driver (MTIME) | `time_driver` | ✅ | ✅ | `bl618-embassy` |
| DMA memcpy and peripheral DMA | `dma` | ✅ | ✅ | `selftest` [1b], [1c], [1e] |
| DMA linked lists, ring buffers | – | – | ❌ | |
| Timer, watchdog | `timer` | ✅ | ✅ | `selftest` [1h] |
| RTC (HBN) | `rtc` | – | ✅ | `selftest` [1j] |
| PDS sleep | `pm` | ✅ | ✅ | `selftest` [1l] |
| Brown-out detector | `pm` | – | ❓ | `soc-engines` [6] only checks that it does not trip at normal supply |
| HBN deep sleep | `pm` | – | ❓ | |
| eFuse (MAC, device info, trims) | `efuse` | – | ✅ | `selftest` [1k] |
| SPI NOR flash | `flash` | – | ✅ | `selftest` [1i]. Only while running from RAM; returns `RunningFromXip` otherwise. |
| PSRAM | – | – | ❌ | |

### Digital I/O and buses

| Peripheral | Module | Async | Status | Verified by / notes |
|---|---|---|---|---|
| GPIO | `gpio` | – | ✅ | `selftest` [2], needs P10↔P11 and P12↔P13 jumpers |
| GPIO interrupts | `exti` | ✅ | ✅ | `selftest` [2b], same jumpers |
| UART (DMA optional) | `uart` | ✅ | ✅ | UART0 console in every example, `selftest` [1c] TX DMA, [3] UART1 loopback (jumpers) |
| UART RTS/CTS flow control | – | – | ❌ | |
| LIN (ISO 17987) | – | – | ❌ | |
| SPI master (DMA optional) | `spi` | ✅ | ✅ | `selftest` [1e] |
| SPI slave | – | – | ❌ | |
| I2C master | `i2c` | ✅ | ✅ | `selftest` [1], needs a device at 0x50 |
| I2C target | – | – | ❌ | |
| PWM | `pwm` | – | ✅ | `selftest` [1d] |
| IR receiver, NEC and SWM | `ir` | ✅ | ✅ | `soc-engines` [8] |
| IR receiver, RC5 | `ir` | ✅ | ❓ | |
| SD host (SDHCI) | `sdh` | ✅ | ✅ | `bl618-sdh`, needs an SD card |
| SDIO slave (SDU) | – | – | ❌ | |
| USB 2.0 device, high speed | `usb` | ✅ | ✅ | `bl618-usb-boot` enumerates at 480 Mbit/s |
| USB 2.0 device, full speed | `usb` | ✅ | ✅ | `bl618-usb-cdc` (`high_speed: false`), CDC echo |
| USB host | – | – | ❌ | |
| Ethernet MAC (RMII) | – | – | ❌ | |

### Analog, audio and display

| Peripheral | Module | Async | Status | Verified by / notes |
|---|---|---|---|---|
| GPADC (channels, VBAT, temperature) | `adc` | ✅ | ✅ | `selftest` [1f], `soc-engines` [4] |
| GPDAC | `dac` | – | ✅ | `soc-engines` [7], looped back into GPADC |
| Analog comparator (ACOMP) | – | – | ❌ | |
| I2S master | `i2s` | ✅ | ✅ | `soc-engines` [9], TX only; RX is not looped back |
| Audio DAC (PWM, GPDAC) | `audac` | ✅ | ✅ | `soc-engines` [10], PWM output |
| Audio ADC, analog input | `auadc` | ✅ | ✅ | `soc-engines` [12] |
| Audio ADC, PDM microphone | `auadc` | ✅ | ❓ | |
| Display, DBI type C 4-wire | `dbi` | ✅ | ✅ | `soc-engines` [11] |
| Display, DBI type C 3-wire | `dbi` | ✅ | ❓ | |
| Display, QSPI | – | – | ❌ | |
| Camera interface (DVP) | – | – | ❌ | |
| MJPEG encoder | `mjpeg` | ✅ | ✅ | `soc-engines` [1]–[3] |

### Security

| Peripheral | Module | Async | Status | Verified by / notes |
|---|---|---|---|---|
| TRNG | `trng` | – | ✅ | `selftest` [1g] |
| SHA, HMAC, PBKDF2, AES (ECB/CBC/CTR/CMAC/CCM/GCM) | `crypto` | – | ✅ | `bl618-crypto-kat`, compared against RustCrypto |
| PKA (P-256 ECDH, ECDSA verify) | `pka` | – | ✅ | `bl618-crypto-kat` |
| `embassy-crypto` backend | `embassy_crypto` | – | ✅ | `bl618-ble-trouble`, LE Secure Connections pairing from BlueZ |
| IPv4 checksum engine (CKS) | `cks` | – | ✅ | `soc-engines` [5] |

### Radio

| Peripheral | Module | Async | Status | Verified by / notes |
|---|---|---|---|---|
| Wi-Fi scan and probe | `wifi` | ✅ | ✅ | `selftest` [1m], [1n] |
| Wi-Fi STA, WPA2 and WPA3-SAE, `embassy-net` | `wifi` | ✅ | ✅ | `bl618-wifi-ping`, needs an access point |
| Wi-Fi SoftAP (open, WPA2, WPA3-SAE) | `wifi` | ✅ | ✅ | `bl618-wifi-ping` |
| BLE peripheral, `bt-hci` controller for TrouBLE | `ble`, `ble_hci` | ✅ | ✅ | `bl618-ble-trouble`, `bl618-ble-demo` |
| Wi-Fi + BLE coexistence | `wb`, `rf` | ✅ | ✅ | `bl618-wifi-ble-coex` |
| IEEE 802.15.4 (`openthread-driver` radio) | `m154` | ✅ | ✅ | `bl618-openthread`, `selftest` [1o]. RX needs a second 802.15.4 node. |

## Running examples

Prerequisites: `rustup target add riscv32imac-unknown-none-elf`, `llvm-objcopy` on `PATH` (used by `bl-usb-load` to turn the ELF into a binary), and the USB bootloader `bl618-usb-boot` in flash. The examples load into RAM through that bootloader.

The bootloader has two builds. Keep them in separate target directories so the RAM build never ends up in flash (`bl-usb-load flash` also rejects an ELF that is not linked at `0xA0000000`):

```bash
cd bl-hal/examples/bl618-usb-boot
cargo build --release                                              # XIP image for flash
cargo build --release --features ram-bootstrap --target-dir target/ram-bootstrap
```

The RAM build runs from upper OCRAM and is the only one that programs flash. To install or update the bootloader, start the RAM build (through the BootROM ISP the first time, for example with Bouffalo's `bflb-mcu-tool`; with an existing bootloader, `bl-usb-load load <ram elf> --addr 0x62fe8000`), then write the XIP image with `bl-usb-load flash <xip elf>`.

From the repo root:

```bash
(cd tools/bl-usb-load && cargo build --release)
(cd bl-hal/examples/bl618-embassy && cargo run --release)   # runner: bl-usb-load load
```

UART0 (TX P21, RX P22, 115200 baud) carries the example output. To load and capture it in one step, from the repo root:

```bash
tools/bl-usb-load/target/release/bl-usb-load load <elf> --uart /dev/ttyUSB0 --uart-secs 5
```

A minimal application:

```rust
#![no_std]
#![no_main]

use embassy_executor::Spawner;
use panic_halt as _;

#[embassy_executor::main]
async fn main(_spawner: Spawner) {
    let p = bl_hal::init(bl_hal::Config::default());
    // ...
}
```

Its `Cargo.toml` needs:

- `bl-hal` with `bl618` (or `bl616`) and `memory-x`. The default features already include `rt`, which pulls in riscv-rt.
- `riscv-rt`, so `#[embassy_executor::main]` finds `riscv_rt::entry`.
- `embassy-executor` with `platform-riscv32` and `executor-thread`.
- A panic handler such as `panic-halt`.

Link with `-Tlink.x` and build for `riscv32imac-unknown-none-elf`. The build fails on targets with the F or D extension because the trap entry does not save FP registers.

## Runtime and memory layout

`riscv-rt` handles startup and the linker script. `bl-hal/src/rt.rs` owns the E907 trap path:
- CLIC setup at startup, including `bl_hal::interrupt::reset_lines()`, which gives every line the configuration HAL drivers expect (level trigger, highest priority, disabled). A custom runtime without `rt` must call it, or configure the lines bound to HAL drivers, before enabling interrupts.
- Interrupt dispatch to `bind_interrupts!` handlers. Control lines with `bl_hal::interrupt::InterruptExt` (`enable`, `pend`, `set_priority`, `set_trigger`, ...).
- A trap entry that saves `mepc` and `mcause` in a `bl_hal::rt::TrapFrame` and restores them before `mret`, so interrupt handlers can re-enable `MIE` and be preempted.

Exceptions loop forever unless you register a handler:

```rust
fn on_exception(frame: &mut bl_hal::rt::TrapFrame) {
    // frame.mcause().exception() is the cause. Returning resumes at frame.mepc;
    // advance it to skip the faulting instruction (4 bytes, or 2 if compressed).
    loop {}
}
bl_hal::exception_handler!(on_exception);
```

The trap exit restores `mepc` from the frame, so a handler written for riscv-rt that writes the `mepc` CSR has to update `frame.mepc` instead. Per-cause `#[riscv_rt::exception]` and `#[riscv_rt::core_interrupt]` handlers are not called; bind peripheral interrupts with `bind_interrupts!`.

The `memory-x` feature selects the RAM-load layout:

- Code, data and stack in OCRAM (`0x62FC0400`, 319 KiB). The stack is whatever is left, and the link fails below 16 KiB.
- `.wram_bss` in WRAM, zeroed at reset like `.bss`. Declare large statics there with `bl_hal::wram_bss!`. Take zero-valid types (`bytemuck::Zeroable`) as the zeroed memory, and set others at runtime:

  ```rust
  bl_hal::wram_bss! {
      static BUF: [u8; 32 * 1024];
      static WINDOW: RxStorage;
  }
  let buf: &'static mut [u8; 32 * 1024] = BUF.take_zeroed(); // no copy
  let window = WINDOW.init(RxStorage::new());
  ```

  The link fails past 96 KiB, the WRAM the CPU keeps under every exchange-memory setting (`EM_SEL` gives radio exchange memory at most the top 64 KiB).
- Wi-Fi DMA buffers (`.wifi_ram`) in WRAM after it.

For another layout, drop `memory-x` and pass your own memory script before `link.x`. It must define the riscv-rt `REGION_*` aliases, should set `_hart_stack_size` so a too-small stack fails the link, and, if you use Wi-Fi, must place `.wifi_ram` in WRAM. It must also define `__swram_bss` and `__ewram_bss`: 4-byte aligned around its `.wram_bss`, or both 0 if it has none. The link fails without them. `wram_bss!` additionally needs `__wram_bss_zeroed`, which only a layout that zeroes `.wram_bss` should define. `bl-hal/examples/bl618-usb-boot/flash.x` is an XIP example.

## Regenerating the PAC

```bash
cargo run -p bl-data -- --data-dir bl-data/data --out-metadata bl-metadata --out-metapac bl-metapac
```

## License

MIT or Apache-2.0, at your option.
