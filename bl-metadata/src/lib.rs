#![no_std]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Metadata {
    pub name: &'static str,
    pub family: &'static str,
    pub core: Core,
    pub memory: &'static [MemoryRegion],
    pub interrupts: &'static [Interrupt],
    pub pin_functions: &'static [PinFunction],
    pub peripherals: &'static [Peripheral],
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Core {
    pub name: &'static str,
    pub arch: &'static str,
    pub xtal_hz: u32,
    pub pins: &'static [u8],
    pub uart_mux_count: u8,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryKind {
    Ram,
    Flash,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryRegion {
    pub name: &'static str,
    pub kind: MemoryKind,
    pub address: u64,
    pub size: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interrupt {
    pub name: &'static str,
    pub number: u16,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeripheralInterrupt {
    pub signal: &'static str,
    pub interrupt: &'static str,
}
/// The bonded pads one peripheral signal can be routed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinFunction {
    pub peripheral: &'static str,
    pub signal: &'static str,
    pub pins: &'static [u8],
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peripheral {
    pub name: &'static str,
    pub address: u64,
    pub kind: &'static str,
    pub version: &'static str,
    pub block: &'static str,
    pub interrupts: &'static [PeripheralInterrupt],
}
pub const ALL_CHIPS: &[&str] = &["bl616", "bl618"];
pub const ALL_FAMILIES: &[&str] = &["bl616"];
pub const ALL_PERIPHERAL_NAMES: &[&str] = &[
    "AUADC",
    "AUDAC",
    "BLE",
    "CCI",
    "CKS",
    "DBI",
    "DMA0",
    "EFUSE",
    "GLB",
    "GPADC",
    "GPIP",
    "HBN",
    "I2C0",
    "I2C1",
    "I2S",
    "IR",
    "M154",
    "MCU_MISC",
    "MJPEG",
    "PDS",
    "PWM0",
    "SDH",
    "SEC_ENG",
    "SPI0",
    "TIMER0",
    "UART0",
    "UART1",
    "USB",
    "WIFI",
];
pub const ALL_PERIPHERAL_VERSIONS: &[(&str, &[&str])] = &[
    ("auadc", &["v2"]),
    ("audac", &["v2"]),
    ("ble", &["v2"]),
    ("cci", &["v2"]),
    ("cks", &["v2"]),
    ("dbi", &["v2"]),
    ("dma", &["v2"]),
    ("ef_data", &["v2"]),
    ("glb", &["v2"]),
    ("gpadc", &["v2"]),
    ("gpip", &["v2"]),
    ("hbn", &["v2"]),
    ("i2c", &["v2"]),
    ("i2s", &["v2"]),
    ("ir", &["v2"]),
    ("m154", &["v2"]),
    ("mcu_misc", &["v2"]),
    ("mjpeg", &["v2"]),
    ("pds", &["v2"]),
    ("pwm", &["v2"]),
    ("sdh", &["v2"]),
    ("sec_eng", &["v2"]),
    ("spi", &["v2"]),
    ("timer", &["v2"]),
    ("uart", &["v2"]),
    ("usb", &["v2"]),
    ("wifi", &["v2"]),
];
pub mod chips {
    pub mod bl616;
    pub mod bl618;
}
#[cfg(feature = "bl616")]
pub use chips::bl616::METADATA;
#[cfg(feature = "bl618")]
pub use chips::bl618::METADATA;
