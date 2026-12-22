//! The parsers of data from the air, on one input.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| bl_hal::wifi::fuzz::parsers(data));
