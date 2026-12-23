use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct ChipYaml {
    pub name: String,
    pub include_family: String,
    pub pins: Vec<u8>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FamilyYaml {
    pub family: String,
    pub core: CoreYaml,
    pub memory_file: String,
    pub interrupts_file: String,
    pub pin_functions: Vec<PinFunctionYaml>,
    pub peripherals: Vec<PeripheralYaml>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CoreYaml {
    pub name: String,
    pub arch: String,
    pub xtal_hz: u32,
    pub uart_mux_count: u8,
}

/// The pads one peripheral signal can be routed to.
#[derive(Debug, Clone, Deserialize)]
pub struct PinFunctionYaml {
    pub peripheral: String,
    pub signal: String,
    pub pins: Vec<u8>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PeripheralYaml {
    pub name: String,
    pub address: u64,
    pub kind: String,
    pub version: String,
    pub block: String,
    #[serde(default)]
    pub interrupts: Vec<PeripheralInterruptYaml>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PeripheralInterruptYaml {
    pub signal: String,
    pub interrupt: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct InterruptYaml {
    pub name: String,
    pub number: u16,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MemoryRegionYaml {
    pub name: String,
    pub kind: MemoryKind,
    pub address: u64,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryKind {
    Ram,
    Flash,
}

#[derive(Debug, Clone)]
pub struct ResolvedChip {
    pub name: String,
    pub feature: String,
    pub family: String,
    pub core: CoreYaml,
    pub pins: Vec<u8>,
    pub pin_functions: Vec<PinFunctionYaml>,
    pub memory: Vec<MemoryRegionYaml>,
    pub interrupts: Vec<InterruptYaml>,
    pub peripherals: Vec<PeripheralYaml>,
}
