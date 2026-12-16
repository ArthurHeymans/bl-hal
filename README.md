# bl-hal

A `no_std` Rust HAL for Bouffalo Lab's BL616 and BL618, with async drivers for
[Embassy](https://embassy.dev/) and blocking `embedded-hal` drivers. The radio
stack runs in Rust without linking Bouffalo's wireless libraries.

## What works on BL616

- [Wi-Fi 6](bl-hal/examples/bl618-wifi-ping) with `embassy-net`. Both station
  and access point modes support WPA2 and WPA3-SAE.
- [Bluetooth LE](bl-hal/examples/bl618-ble-trouble): a TrouBLE GATT peripheral
  with LE Secure Connections pairing. You can also
  [monitor Wi-Fi traffic while connected over BLE](bl-hal/examples/bl618-wifi-ble-coex).
- [IEEE 802.15.4](bl-hal/examples/bl618-openthread): channel scans and beacon
  requests through `openthread-driver`.

Other [drivers](bl-hal/src) include GPIO, UART, SPI, I²C, PWM, DMA, timers,
[USB device](bl-hal/examples/bl618-usb-cdc), ADC, DAC, I²S output, infrared
reception, MJPEG encoding and [hardware crypto](bl-hal/examples/bl618-crypto-kat).
The HAL can read SD cards and program SPI NOR flash when running from RAM.

## Run the Embassy example

The [Embassy example](bl-hal/examples/bl618-embassy) uses the `bl618` feature
and also runs on BL616. It prints timer events and received bytes on UART0 at
115200 baud, with TX on P21 and RX on P22.

With the [USB bootloader](bl-hal/examples/bl618-usb-boot) installed on the board
and `llvm-objcopy` on your `PATH`, run these commands from the repository root:

```sh
rustup target add riscv32imac-unknown-none-elf
(cd tools/bl-usb-load && cargo build --release)
(cd bl-hal/examples/bl618-embassy && cargo run --release)
```

`cargo run` loads the example into RAM over USB. It leaves flash untouched.

## License

Licensed under either [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
