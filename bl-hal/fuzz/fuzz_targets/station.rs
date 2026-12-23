//! Sequences of answers from an access point to a joining station.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| bl_hal::wifi::fuzz::station(data));
