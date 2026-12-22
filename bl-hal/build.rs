use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::PathBuf;

use bl_metadata::{
    ALL_CHIPS, ALL_FAMILIES, ALL_PERIPHERAL_NAMES, ALL_PERIPHERAL_VERSIONS, METADATA,
};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};

/// riscv-rt enables the FPU when the target or `-C target-feature` has F/D, but
/// `rt.rs` saves integer registers only. rustc does not report `target_feature = "f"`
/// for riscv32imafc, so decide from the same inputs riscv-rt uses.
fn reject_fpu_targets() {
    if env::var_os("CARGO_FEATURE_RT").is_none() {
        return;
    }
    let target = env::var("TARGET").unwrap();
    let Some(isa) = target
        .strip_prefix("riscv32")
        .and_then(|t| t.split('-').next())
    else {
        return;
    };
    let rustflags = env::var("CARGO_ENCODED_RUSTFLAGS").unwrap_or_default();
    let fpu_flag = rustflags
        .split(['\x1f', ',', '='])
        .any(|f| f == "+f" || f == "+d");
    if isa.contains(['f', 'd', 'g']) || fpu_flag {
        panic!(
            "bl-hal `rt`: the trap entry does not save FP registers; \
             build for riscv32imac-unknown-none-elf (target {target})"
        );
    }
}

/// With `memory-x`, write `memory.x` for the selected chip. With `rt` it also carries
/// the riscv-rt RAM-load layout: everything in OCRAM, a 16 KiB minimum stack, no unwind
/// tables, and two WRAM sections: `.wram_bss` (zeroed by `rt.rs`'s `__pre_init`) and
/// `.wifi_ram` (Wi-Fi DMA buffers, checked against the WRAM partition at runtime).
fn emit_memory_x(out_dir: &std::path::Path) {
    if env::var_os("CARGO_FEATURE_MEMORY_X").is_none() {
        return;
    }
    let mut x = String::from("MEMORY {\n");
    for r in METADATA.memory {
        let attrs = match r.kind {
            bl_metadata::MemoryKind::Ram => "rwx",
            bl_metadata::MemoryKind::Flash => "rx",
        };
        x += &format!(
            "    {} ({attrs}) : ORIGIN = {:#010x}, LENGTH = {:#x}\n",
            r.name, r.address, r.size
        );
    }
    x += "}\n";
    if env::var_os("CARGO_FEATURE_RT").is_some() {
        for alias in ["TEXT", "RODATA", "DATA", "BSS", "HEAP", "STACK"] {
            x += &format!("REGION_ALIAS(\"REGION_{alias}\", OCRAM);\n");
        }
        x += "\
_hart_stack_size = 16K;
SECTIONS {
    /DISCARD/ : { *(.eh_frame .eh_frame.*) }
} INSERT AFTER .uninit;
SECTIONS {
    .wram_bss (NOLOAD) : ALIGN(32) {
        __swram_bss = .;
        *(.wram_bss .wram_bss.*)
        . = ALIGN(32);
        __ewram_bss = .;
    } > WRAM
    __wram_bss_zeroed = 1; /* marker required by bl_hal::wram::WramCell */
    .wifi_ram (NOLOAD) : ALIGN(32) {
        *(.wifi_ram .wifi_ram.*)
    } > WRAM
} INSERT AFTER .uninit;
/* __pre_init zeroes .wram_bss at reset; 96 KiB is what the CPU keeps under every EM_SEL setting (EM_64K at most). */
ASSERT(__ewram_bss <= ORIGIN(WRAM) + 96K, \".wram_bss exceeds the 96 KiB boot-time WRAM partition\");
";
    }
    fs::write(out_dir.join("memory.x"), x).unwrap();
    println!("cargo:rustc-link-search={}", out_dir.display());
}

fn main() {
    reject_fpu_targets();
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    emit_memory_x(&out_dir);

    let chip_features: Vec<String> = env::vars()
        .filter_map(|(k, _)| {
            k.strip_prefix("CARGO_FEATURE_BL")
                .filter(|s| s.starts_with(|c: char| c.is_ascii_digit()))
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

    // Build singleton list: user-facing peripherals + DMA channels + bonded GPIO pins + UART mux slots.
    // System control blocks (GLB, HBN, MCU_MISC) are owned internally by the HAL.
    let mut singletons: Vec<String> = Vec::new();
    for p in METADATA.peripherals {
        if p.kind == "dma" {
            for ch in 0..4u8 {
                singletons.push(format!("{}_CH{ch}", p.name));
            }
        } else if !matches!(
            p.kind,
            "glb" | "hbn" | "mcu_misc" | "cci" | "gpip" | "pds" | "wifi" | "ble" | "m154"
        ) {
            singletons.push(p.name.to_string());
        }
    }
    for &pin in METADATA.core.pins {
        singletons.push(format!("P{pin}"));
    }
    for slot in 0..METADATA.core.uart_mux_count {
        singletons.push(format!("UART_MUX{slot}"));
    }
    singletons.push("FLASH".to_string());
    singletons.push("GPDAC".to_string());
    singletons.push("RTC".to_string());
    singletons.push("WB".to_string());

    let singleton_idents: Vec<_> = singletons.iter().map(|s| format_ident!("{s}")).collect();
    let mux_count = METADATA.core.uart_mux_count;
    let pin_impls: TokenStream = METADATA
        .core
        .pins
        .iter()
        .map(|&pin| {
            let ident = format_ident!("P{pin}");
            let mux_ident = format_ident!("UART_MUX{}", pin % mux_count);
            let i2c_trait = if pin % 2 == 0 {
                quote! { impl crate::i2c::SclPin for peripherals::#ident {} }
            } else {
                quote! { impl crate::i2c::SdaPin for peripherals::#ident {} }
            };
            // BL616/BL618 SPI0 modulo mapping (verified on BL618 silicon):
            // 1 = SCLK, 2 = MISO, 3 = MOSI
            let spi_trait = match pin % 4 {
                1 => quote! { impl crate::spi::SckPin for peripherals::#ident {} },
                2 => quote! { impl crate::spi::MisoPin for peripherals::#ident {} },
                3 => quote! { impl crate::spi::MosiPin for peripherals::#ident {} },
                _ => TokenStream::new(),
            };
            let pwm_ch = pin % 4;
            let pwm_trait = quote! {
                impl crate::pwm::SealedPwmPin<#pwm_ch> for peripherals::#ident {}
                impl crate::pwm::PwmPin<#pwm_ch> for peripherals::#ident {}
            };
            let ir_rx_trait = if (9..=23).contains(&pin) {
                quote! {
                    impl crate::ir::SealedIrRxPin for peripherals::#ident {}
                    impl crate::ir::IrRxPin for peripherals::#ident {}
                }
            } else {
                TokenStream::new()
            };
            // BL616/BL618 I2S modulo-4 mapping (BL618 datasheet Table 3.1):
            // 0=BCLK, 1=FS, 2=DI, 3=DO
            let i2s_trait = match pin % 4 {
                0 => quote! {
                    impl crate::i2s::SealedI2sBclkPin for peripherals::#ident {}
                    impl crate::i2s::I2sBclkPin for peripherals::#ident {}
                },
                1 => quote! {
                    impl crate::i2s::SealedI2sFsPin for peripherals::#ident {}
                    impl crate::i2s::I2sFsPin for peripherals::#ident {}
                },
                2 => quote! {
                    impl crate::i2s::SealedI2sDiPin for peripherals::#ident {}
                    impl crate::i2s::I2sDiPin for peripherals::#ident {}
                },
                _ => quote! {
                    impl crate::i2s::SealedI2sDoPin for peripherals::#ident {}
                    impl crate::i2s::I2sDoPin for peripherals::#ident {}
                },
            };
            // BL616/BL618 DBI-C mapping (P4..=P15, BL618 datasheet Table 3.1):
            // 0=SCL, 1=CS, 2=SDA, 3=DC
            let dbi_trait = if (4..=15).contains(&pin) {
                match pin % 4 {
                    0 => quote! {
                        impl crate::dbi::SealedDbiSclPin for peripherals::#ident {}
                        impl crate::dbi::DbiSclPin for peripherals::#ident {}
                    },
                    1 => quote! {
                        impl crate::dbi::SealedDbiCsPin for peripherals::#ident {}
                        impl crate::dbi::DbiCsPin for peripherals::#ident {}
                    },
                    2 => quote! {
                        impl crate::dbi::SealedDbiSdaPin for peripherals::#ident {}
                        impl crate::dbi::DbiSdaPin for peripherals::#ident {}
                    },
                    _ => quote! {
                        impl crate::dbi::SealedDbiDcPin for peripherals::#ident {}
                        impl crate::dbi::DbiDcPin for peripherals::#ident {}
                    },
                }
            } else {
                TokenStream::new()
            };
            // BL616/BL618 PDM (GpioFunc::PDM = 4, BL618 datasheet Table 3.1):
            // PDM_CLK_O on P20/P26, PDM_0_IN on P21/P25.
            let pdm_trait = match pin {
                20 | 26 => quote! {
                    impl crate::auadc::SealedPdmClkPin for peripherals::#ident {}
                    impl crate::auadc::PdmClkPin for peripherals::#ident {}
                },
                21 | 25 => quote! {
                    impl crate::auadc::SealedPdmDataPin for peripherals::#ident {}
                    impl crate::auadc::PdmDataPin for peripherals::#ident {}
                },
                _ => TokenStream::new(),
            };
            // BL616/BL618 AUADC analog channels (ref: bouffalo_sdk board_gpio.c & BL618 docs):
            // CH0=P20, CH4=P27, CH7=P30.
            let auadc_analog_trait = match pin {
                20 => quote! {
                    impl crate::auadc::SealedAnalogPin for peripherals::#ident {
                        const CHANNEL: u8 = 0;
                    }
                    impl crate::auadc::AnalogPin for peripherals::#ident {}
                },
                27 => quote! {
                    impl crate::auadc::SealedAnalogPin for peripherals::#ident {
                        const CHANNEL: u8 = 4;
                    }
                    impl crate::auadc::AnalogPin for peripherals::#ident {}
                },
                30 => quote! {
                    impl crate::auadc::SealedAnalogPin for peripherals::#ident {
                        const CHANNEL: u8 = 7;
                    }
                    impl crate::auadc::AnalogPin for peripherals::#ident {}
                },
                _ => TokenStream::new(),
            };
            quote! {
                impl crate::gpio::SealedPin for peripherals::#ident {
                    fn pin(&self) -> u8 {
                        #pin
                    }
                }
                impl crate::gpio::Pin for peripherals::#ident {
                    type UartMux = peripherals::#mux_ident;
                }
                #i2c_trait
                #spi_trait
                #pwm_trait
                #ir_rx_trait
                #i2s_trait
                #dbi_trait
                #pdm_trait
                #auadc_analog_trait
            }
        })
        .collect();

    let mux_impls: TokenStream = (0..mux_count)
        .map(|slot| {
            let ident = format_ident!("UART_MUX{slot}");
            quote! {
                impl crate::gpio::SealedUartMuxSlot for peripherals::#ident {
                    fn slot(&self) -> u8 {
                        #slot
                    }
                }
                impl crate::gpio::UartMuxSlot for peripherals::#ident {}
            }
        })
        .collect();

    // Generate UART / SPI / I2C Instance impls directly from metadata.
    let mut peri_impls = TokenStream::new();
    for p in METADATA.peripherals {
        if p.kind == "uart" {
            let peri_ident = format_ident!("{}", p.name);
            let idx = p.name.strip_prefix("UART").expect("UART peripheral name");
            let tx_sig = format_ident!("TXD{idx}");
            let rx_sig = format_ident!("RXD{idx}");
            let tx_dma_req = format_ident!("Uart{idx}Tx");
            let rx_dma_req = format_ident!("Uart{idx}Rx");
            let state_ident = format_ident!("{}_STATE", p.name);
            let irq_name = p
                .interrupts
                .first()
                .expect("UART peripheral must have an interrupt")
                .interrupt;
            let irq_ident = format_ident!("{irq_name}");
            peri_impls.extend(quote! {
                static #state_ident: crate::uart::State = crate::uart::State::new();
                impl crate::uart::SealedInstance for peripherals::#peri_ident {
                    fn regs() -> crate::pac::uart::Uart {
                        crate::pac::#peri_ident
                    }
                    fn state() -> &'static crate::uart::State {
                        &#state_ident
                    }
                    fn tx_signal() -> crate::pac::glb::vals::UartSignal {
                        crate::pac::glb::vals::UartSignal::#tx_sig
                    }
                    fn rx_signal() -> crate::pac::glb::vals::UartSignal {
                        crate::pac::glb::vals::UartSignal::#rx_sig
                    }
                    fn tx_dma_request() -> crate::dma::Request {
                        crate::dma::Request::#tx_dma_req
                    }
                    fn rx_dma_request() -> crate::dma::Request {
                        crate::dma::Request::#rx_dma_req
                    }
                }
                impl crate::uart::Instance for peripherals::#peri_ident {
                    type Interrupt = crate::interrupt::typelevel::#irq_ident;
                }
            });
        } else if p.kind == "spi" {
            let peri_ident = format_ident!("{}", p.name);
            let func_ident = format_ident!("{}", p.name);
            let idx = p.name.strip_prefix("SPI").expect("SPI peripheral name");
            let tx_dma_req = format_ident!("Spi{idx}Tx");
            let rx_dma_req = format_ident!("Spi{idx}Rx");
            let state_ident = format_ident!("{}_STATE", p.name);
            let irq_name = p
                .interrupts
                .first()
                .expect("SPI peripheral must have an interrupt")
                .interrupt;
            let irq_ident = format_ident!("{irq_name}");
            peri_impls.extend(quote! {
                static #state_ident: crate::spi::State = crate::spi::State::new();
                impl crate::spi::SealedInstance for peripherals::#peri_ident {
                    fn regs() -> crate::pac::spi::Spi {
                        crate::pac::#peri_ident
                    }
                    fn state() -> &'static crate::spi::State {
                        &#state_ident
                    }
                    fn gpio_func() -> crate::pac::glb::vals::GpioFunc {
                        crate::pac::glb::vals::GpioFunc::#func_ident
                    }
                    fn tx_dma_request() -> crate::dma::Request {
                        crate::dma::Request::#tx_dma_req
                    }
                    fn rx_dma_request() -> crate::dma::Request {
                        crate::dma::Request::#rx_dma_req
                    }
                }
                impl crate::spi::Instance for peripherals::#peri_ident {
                    type Interrupt = crate::interrupt::typelevel::#irq_ident;
                }
            });
        } else if p.kind == "i2c" {
            let peri_ident = format_ident!("{}", p.name);
            let func_ident = format_ident!("{}", p.name);
            let gate_method = format_ident!("set_{}", p.name.to_ascii_lowercase());
            let state_ident = format_ident!("{}_STATE", p.name);
            let irq_name = p
                .interrupts
                .first()
                .expect("I2C peripheral must have an interrupt")
                .interrupt;
            let irq_ident = format_ident!("{irq_name}");
            peri_impls.extend(quote! {
                static #state_ident: crate::i2c::State = crate::i2c::State::new();
                impl crate::i2c::SealedInstance for peripherals::#peri_ident {
                    fn regs() -> crate::pac::i2c::I2c {
                        crate::pac::#peri_ident
                    }
                    fn state() -> &'static crate::i2c::State {
                        &#state_ident
                    }
                    fn gpio_func() -> crate::pac::glb::vals::GpioFunc {
                        crate::pac::glb::vals::GpioFunc::#func_ident
                    }
                    fn enable_gate() {
                        critical_section::with(|_| {
                            crate::pac::GLB.cgen_cfg1().modify(|w| w.#gate_method(true));
                        });
                    }
                }
                impl crate::i2c::Instance for peripherals::#peri_ident {
                    type Interrupt = crate::interrupt::typelevel::#irq_ident;
                }
            });
        } else if p.kind == "pwm" {
            let peri_ident = format_ident!("{}", p.name);
            let func_ident = format_ident!("{}", p.name);
            peri_impls.extend(quote! {
                impl crate::pwm::SealedInstance for peripherals::#peri_ident {
                    fn regs() -> crate::pac::pwm::Pwm {
                        crate::pac::#peri_ident
                    }
                    fn gpio_func() -> crate::pac::glb::vals::GpioFunc {
                        crate::pac::glb::vals::GpioFunc::#func_ident
                    }
                }
                impl crate::pwm::Instance for peripherals::#peri_ident {}
            });
        } else if p.kind == "dma" {
            for ch in 0..4u8 {
                let ch_ident = format_ident!("{}_CH{ch}", p.name);
                peri_impls.extend(quote! {
                    impl crate::dma::SealedChannel for peripherals::#ch_ident {
                        fn number(&self) -> u8 {
                            #ch
                        }
                    }
                    impl crate::dma::Channel for peripherals::#ch_ident {}
                });
            }
        }
    }

    // Generate static CLIC IRQ dispatch table + weak defaults in .rodata.
    let irqs: Vec<_> = METADATA
        .interrupts
        .iter()
        .map(|irq| format_ident!("{}", irq.name))
        .collect();

    let max_irq_num = METADATA
        .interrupts
        .iter()
        .map(|i| usize::from(i.number))
        .max()
        .unwrap_or(0)
        + 1;
    let irq_by_num: BTreeMap<usize, &str> = METADATA
        .interrupts
        .iter()
        .map(|i| (usize::from(i.number), i.name))
        .collect();

    let mut extern_fns = Vec::new();
    let mut table_entries = Vec::with_capacity(max_irq_num);
    for num in 0..max_irq_num {
        if let Some(name) = irq_by_num.get(&num) {
            let sym = format!("__bl_irq_{name}");
            let ident = format_ident!("{sym}");
            extern_fns.push(quote! { fn #ident(); });
            table_entries.push(quote! { #ident });
        } else {
            table_entries.push(quote! { DefaultHandler });
        }
    }

    let xtal_hz = METADATA.core.xtal_hz;

    let generated = quote! {
        pub const XTAL_HZ: u32 = #xtal_hz;
        #[cfg(target_arch = "riscv32")]
        pub(crate) const MAX_IRQ: usize = #max_irq_num;

        crate::peripherals_definition!(#(#singleton_idents),*);
        crate::peripherals_struct!(#(#singleton_idents),*);

        #pin_impls
        #mux_impls
        #peri_impls

        crate::interrupt_mod!(#(#irqs),*);

        #[cfg(all(feature = "rt", target_arch = "riscv32"))]
        mod irq_table {
            unsafe extern "C" {
                fn DefaultHandler();
                #(#extern_fns)*
            }
            pub(crate) static IRQ_TABLE: [unsafe extern "C" fn(); #max_irq_num] = [
                #(#table_entries),*
            ];
        }

        #[cfg(all(feature = "rt", target_arch = "riscv32"))]
        pub(crate) use irq_table::IRQ_TABLE;
    };

    fs::write(out_dir.join("_generated.rs"), generated.to_string()).unwrap();
    println!("cargo:rerun-if-changed=build.rs");
}
