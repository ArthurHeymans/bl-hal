use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::PathBuf;

use bl_metadata::{
    ALL_CHIPS, ALL_FAMILIES, ALL_PERIPHERAL_NAMES, ALL_PERIPHERAL_VERSIONS, METADATA,
};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};

fn main() {
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    let chip_features: Vec<String> = env::vars()
        .filter_map(|(k, _)| {
            k.strip_prefix("CARGO_FEATURE_BL")
                .map(|s| format!("bl{}", s.to_ascii_lowercase()))
        })
        .collect();

    match chip_features.as_slice() {
        [] => panic!("bl-hal: enable a chip feature (e.g. `bl616` or `bl618`)"),
        [_single] => {}
        multiple => panic!("bl-hal: multiple chip features enabled: {multiple:?}"),
    }

    // Declare complete cfg vocabulary so rustc check-cfg stays clean.
    let mut declared = BTreeSet::new();
    for chip in ALL_CHIPS {
        declared.insert((*chip).to_string());
    }
    for family in ALL_FAMILIES {
        declared.insert((*family).to_string());
    }
    for name in ALL_PERIPHERAL_NAMES {
        declared.insert(format!("peri_{}", name.to_ascii_lowercase()));
    }
    for (kind, versions) in ALL_PERIPHERAL_VERSIONS {
        declared.insert((*kind).to_string());
        for version in *versions {
            declared.insert(format!("{kind}_{version}"));
        }
    }
    println!("cargo:rustc-check-cfg=cfg(feature, values(\"defmt\"))");
    for cfg in &declared {
        println!("cargo:rustc-check-cfg=cfg({cfg})");
    }

    // Emit active cfgs for the selected chip.
    println!("cargo:rustc-cfg={}", METADATA.name.to_ascii_lowercase());
    println!("cargo:rustc-cfg={}", METADATA.family);
    for p in METADATA.peripherals {
        println!("cargo:rustc-cfg={}", p.kind);
        println!("cargo:rustc-cfg={}_{}", p.kind, p.version);
        println!("cargo:rustc-cfg=peri_{}", p.name.to_ascii_lowercase());
    }

    // Build singleton list: user-facing peripherals + GPIO pins + UART mux slots.
    // System control blocks (GLB, HBN, MCU_MISC) are owned internally by the HAL.
    let mut singletons: Vec<String> = Vec::new();
    for p in METADATA.peripherals {
        if !matches!(p.kind, "glb" | "hbn" | "mcu_misc") {
            singletons.push(p.name.to_string());
        }
    }
    for pin in 0..METADATA.core.gpio_count {
        singletons.push(format!("P{pin}"));
    }
    for slot in 0..METADATA.core.uart_mux_count {
        singletons.push(format!("UART_MUX{slot}"));
    }

    let singleton_idents: Vec<_> = singletons.iter().map(|s| format_ident!("{s}")).collect();
    let mux_count = METADATA.core.uart_mux_count;
    let pin_impls: TokenStream = (0..METADATA.core.gpio_count)
        .map(|pin| {
            let ident = format_ident!("P{pin}");
            let mux_ident = format_ident!("UART_MUX{}", pin % mux_count);
            let pin_u8 = pin;
            quote! {
                impl crate::gpio::SealedPin for peripherals::#ident {
                    fn pin(&self) -> u8 {
                        #pin_u8
                    }
                }
                impl crate::gpio::Pin for peripherals::#ident {
                    type UartMux = peripherals::#mux_ident;
                }
            }
        })
        .collect();

    let mux_impls: TokenStream = (0..mux_count)
        .map(|slot| {
            let ident = format_ident!("UART_MUX{slot}");
            let slot_u8 = slot;
            quote! {
                impl crate::gpio::SealedUartMuxSlot for peripherals::#ident {
                    fn slot(&self) -> u8 {
                        #slot_u8
                    }
                }
                impl crate::gpio::UartMuxSlot for peripherals::#ident {}
            }
        })
        .collect();

    let irqs: Vec<_> = METADATA
        .interrupts
        .iter()
        .map(|irq| format_ident!("{}", irq.name))
        .collect();

    let xtal_hz = METADATA.core.xtal_hz;
    let gpio_count = usize::from(METADATA.core.gpio_count);

    let generated = quote! {
        pub const XTAL_HZ: u32 = #xtal_hz;
        pub const GPIO_COUNT: usize = #gpio_count;

        crate::peripherals_definition!(#(#singleton_idents),*);
        crate::peripherals_struct!(#(#singleton_idents),*);

        #pin_impls
        #mux_impls

        crate::interrupt_mod!(#(#irqs),*);
    };

    fs::write(out_dir.join("_generated.rs"), generated.to_string()).unwrap();
    println!("cargo:rerun-if-changed=build.rs");
}
