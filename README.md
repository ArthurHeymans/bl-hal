# bl-rust

Embassy-native Rust HAL and chip data workspace for Bouffalo Lab BL616/BL618 microcontrollers, structured after `ch32-data` / `ch32-metapac` / `ch32-hal`.

## Workspace layout

- `bl-data`: YAML chip, interrupt, memory, and `chiptool` register definitions plus the `bl-data-gen` generator.
- `bl-metadata`: Generated chip metadata crate consumed by `bl-hal/build.rs`.
- `bl-metapac`: Generated `no_std` PAC (`chiptool` registers, chip peripheral instances, `Interrupt` enum, and `memory.x`).
- `bl-hal`: Embassy-native HAL (`rt` E907 startup + static CLIC dispatcher + `bind_interrupts!` + `critical-section`, `clocks`, `gpio`, `uart` blocking/async/split, `spi`, `i2c`, `time_driver` MTIME).
- `bl-hal/examples/bl618-embassy`: Standalone BL618 SRAM Embassy demo (two independent timers + async UART0 on GPIO21/22).

## Regenerate `bl-metadata` and `bl-metapac`

```sh
cargo run -p bl-data --bin bl-data-gen
```

## Build the BL618 Embassy example

```sh
cd bl-hal/examples/bl618-embassy
cargo build --release
```
