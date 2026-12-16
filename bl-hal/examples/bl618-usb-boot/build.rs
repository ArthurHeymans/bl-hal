//! Select the linker layout: XIP from flash by default, RAM bootstrap with `ram-bootstrap`.
use std::env;

fn main() {
    let dir = env::var("CARGO_MANIFEST_DIR").unwrap();
    let layout = if env::var_os("CARGO_FEATURE_RAM_BOOTSTRAP").is_some() {
        "ram-bootstrap.x"
    } else {
        "flash.x"
    };
    println!("cargo:rustc-link-search={dir}");
    println!("cargo:rustc-link-arg=-T{layout}");
    println!("cargo:rustc-link-arg=-Tlink.x");
    println!("cargo:rerun-if-changed=flash.x");
    println!("cargo:rerun-if-changed=ram-bootstrap.x");
}
