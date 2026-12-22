//! Unified BL616/BL618 2.4 GHz wireless block (`WB`) ownership and coexistence typestate.
//!
//! Wi-Fi (`NXMAC` + PHY + WRAM), BLE (`RW-DM`/`RW-BLE` + `EM_32K` + BZ modem), and IEEE 802.15.4
//! (`M154` + BZ modem) share the 2.4 GHz RF front-end, PTA arbiter (`0x2492_xxxx`), Exchange
//! Memory partition (`GLB_SRAM_CFG3.EM_SEL`), and `WB` power domain (powered down in `PDS1`).
//!
//! [`Wb<L, S>`] encodes these hardware constraints in the type system:
//! - Only [`Wb<layout::Em32, state::Ready>`] can start [`Ble`] or Wi-Fi + BLE coexistence.
//! - [`Ble`] and [`m154::Radio`] share the BZ modem and can never be constructed simultaneously.
//! - Profile constructors consume `Wb` and return owned `'static` radio drivers plus a reunion
//!   handle, allowing drivers to move into independent Embassy tasks while still allowing clean
//!   recovery of the idle `Wb` domain for profile switches or [`crate::pm::sleep_pds1`].
//! - [`crate::pm::sleep_pds1`] consumes an idle `Wb<L, S>` and returns `Wb<L, state::Cold>`,
//!   proving at compile time that no radio is active during `WB` power-down and forcing RF
//!   re-calibration before reuse.

use core::marker::PhantomData;

use crate::Peri;
use crate::ble::{BdAddr, Ble, BleError};
use crate::efuse::Package;
use crate::interrupt::typelevel::{Binding, M154_INT};
use crate::m154;
use crate::mode::{Async, Blocking};
use crate::pac;
use crate::pac::glb::vals::ExchangeMemory;
use crate::peripherals::WB;
use crate::rf::{self, CalSummary, RfError};
use crate::wifi::{self, Wifi};

/// Exchange Memory / WRAM partition typestate markers.
pub mod layout {
    pub(crate) trait SealedLayout {
        const EM_SEL: crate::pac::glb::vals::ExchangeMemory;
    }

    /// `EM_0K`: full 160 KiB Wi-Fi WRAM, no BLE Exchange Memory.
    pub struct Em0;
    /// `EM_32K`: 128 KiB Wi-Fi WRAM + 32 KiB BLE Exchange Memory (`0x2801_0000`).
    pub struct Em32;

    impl SealedLayout for Em0 {
        const EM_SEL: crate::pac::glb::vals::ExchangeMemory =
            crate::pac::glb::vals::ExchangeMemory::EM_0K;
    }
    impl SealedLayout for Em32 {
        const EM_SEL: crate::pac::glb::vals::ExchangeMemory =
            crate::pac::glb::vals::ExchangeMemory::EM_32K;
    }
}

/// Marker trait for valid [`Wb`] Exchange Memory layouts ([`layout::Em0`], [`layout::Em32`]).
#[allow(private_bounds)]
pub trait EmLayout: layout::SealedLayout {}
impl<T: layout::SealedLayout> EmLayout for T {}

/// Calibration / power state typestate markers for [`Wb`].
pub mod state {
    pub(crate) trait SealedState {}

    /// RF front-end is uncalibrated (after boot or `PDS1` `WB` power-down).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Cold;
    /// 40 MHz RF front-end and VCO LO calibration have completed.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Ready(pub(crate) crate::rf::CalSummary);

    impl SealedState for Cold {}
    impl SealedState for Ready {}
}

/// Marker trait for [`Wb`] power/calibration states ([`state::Cold`], [`state::Ready`]).
#[allow(private_bounds)]
pub trait WbState: state::SealedState {}
impl<T: state::SealedState> WbState for T {}

/// Error returned when bringing up concurrent Wi-Fi + BLE coexistence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoexError {
    Wifi(wifi::Error),
    Ble(BleError),
}

/// Owned handle to the BL616/BL618 2.4 GHz wireless block (`WB`).
pub struct Wb<L: EmLayout = layout::Em0, S: WbState = state::Cold> {
    peri: Peri<'static, WB>,
    state: S,
    _layout: PhantomData<L>,
}

impl<L: EmLayout, S: WbState + core::fmt::Debug> core::fmt::Debug for Wb<L, S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Wb").field("state", &self.state).finish()
    }
}

impl Wb<layout::Em0, state::Cold> {
    /// Take exclusive ownership of the wireless block (`WB`) in the uncalibrated `EM_0K` state.
    pub fn new(peri: Peri<'static, WB>) -> Self {
        Self {
            peri,
            state: state::Cold,
            _layout: PhantomData,
        }
    }
}

impl<S: WbState> Wb<layout::Em0, S> {
    /// Switch the idle wireless block partition to `EM_32K` (128 KiB WRAM + 32 KiB BLE EM).
    pub fn em32(self) -> Wb<layout::Em32, S> {
        critical_section::with(|_| {
            pac::GLB
                .sram_cfg3()
                .modify(|w| w.set_em_sel(ExchangeMemory::EM_32K));
        });
        Wb {
            peri: self.peri,
            state: self.state,
            _layout: PhantomData,
        }
    }
}

impl<S: WbState> Wb<layout::Em32, S> {
    /// Switch the idle wireless block partition back to `EM_0K` (full 160 KiB WRAM).
    pub fn em0(self) -> Wb<layout::Em0, S> {
        critical_section::with(|_| {
            pac::GLB
                .sram_cfg3()
                .modify(|w| w.set_em_sel(ExchangeMemory::EM_0K));
        });
        Wb {
            peri: self.peri,
            state: self.state,
            _layout: PhantomData,
        }
    }
}

impl<L: EmLayout, S: WbState> Wb<L, S> {
    pub(crate) fn into_cold(self) -> Wb<L, state::Cold> {
        Wb {
            peri: self.peri,
            state: state::Cold,
            _layout: PhantomData,
        }
    }
}

impl<L: EmLayout> Wb<L, state::Cold> {
    /// Program the selected Exchange Memory partition, power on the 2.4 GHz RF front-end,
    /// and run 40 MHz VCO frequency + amplitude calibration.
    pub fn initialize(self, pkg: Package) -> Result<Wb<L, state::Ready>, (Self, RfError)> {
        critical_section::with(|_| {
            pac::GLB.sram_cfg3().modify(|w| w.set_em_sel(L::EM_SEL));
        });
        match rf::init_40mhz(pkg) {
            Ok(cal) => Ok(Wb {
                peri: self.peri,
                state: state::Ready(cal),
                _layout: PhantomData,
            }),
            Err(err) => Err((self, err)),
        }
    }
}

/// Owned handles returned by [`Wb::into_wifi_m154_async`].
pub type WifiM154Split<L> = (
    Wifi<'static>,
    m154::Radio<'static, Async>,
    WifiM154Reunion<L>,
);

impl<L: EmLayout> Wb<L, state::Ready> {
    /// Calibration summary from the most recent RF bring-up.
    #[inline]
    pub fn cal_summary(&self) -> CalSummary {
        self.state.0
    }

    /// Start Wi-Fi in standalone mode (full Wi-Fi PTA priority).
    pub fn into_wifi(self) -> Result<(Wifi<'static>, WifiReunion<L>), (Self, wifi::Error)> {
        let cal = self.cal_summary();
        let wifi = match Wifi::new_from_wb(cal, false) {
            Ok(w) => w,
            Err(e) => return Err((self, e)),
        };
        // Program Wi-Fi-only PTA AFTER `Wifi::new_from_wb` releases Wi-Fi reset (`0x2000_0540` bit 4),
        // since the PTA block (`0x2492_xxxx`) is inside the Wi-Fi reset domain.
        rf::apply_wifi_only_pta();
        Ok((wifi, WifiReunion { wb: self }))
    }

    /// Start IEEE 802.15.4 (`M154`) in blocking mode.
    pub fn into_m154_blocking(
        self,
        config: m154::Config,
    ) -> (m154::Radio<'static, Blocking>, M154Reunion<L>) {
        let cal = self.cal_summary();
        rf::apply_bz_only_pta();
        let radio = m154::Radio::new_blocking_from_wb(cal, config, false);
        (radio, M154Reunion { wb: self })
    }

    /// Start IEEE 802.15.4 (`M154`) in interrupt-driven async mode.
    pub fn into_m154_async(
        self,
        irq: impl Binding<M154_INT, m154::InterruptHandler>,
        config: m154::Config,
    ) -> (m154::Radio<'static, Async>, M154Reunion<L>) {
        let cal = self.cal_summary();
        rf::apply_bz_only_pta();
        let radio = m154::Radio::new_async_from_wb(cal, irq, config, false);
        (radio, M154Reunion { wb: self })
    }

    /// Start concurrent Wi-Fi + IEEE 802.15.4 (`M154`) with shared PTA arbitration.
    pub fn into_wifi_m154_async(
        self,
        irq: impl Binding<M154_INT, m154::InterruptHandler>,
        m154_config: m154::Config,
    ) -> Result<WifiM154Split<L>, (Self, wifi::Error)> {
        let cal = self.cal_summary();
        let wifi = match Wifi::new_from_wb(cal, false) {
            Ok(w) => w,
            Err(e) => return Err((self, e)),
        };
        // Program shared PTA and NXMAC weight AFTER Wi-Fi reset (`0x2492_xxxx` lives in Wi-Fi domain).
        rf::apply_coex_pta();
        rf::apply_nxmac_coex_weight();
        let radio = m154::Radio::new_async_from_wb(cal, irq, m154_config, true);
        Ok((wifi, radio, WifiM154Reunion { wb: self }))
    }
}

impl Wb<layout::Em32, state::Ready> {
    /// Start BLE in standalone mode (requires `EM_32K` layout).
    pub fn into_ble(self, bd_addr: BdAddr) -> Result<(Ble<'static>, BleReunion), (Self, BleError)> {
        let cal = self.cal_summary();
        rf::apply_bz_only_pta();
        match Ble::new_from_wb(cal, bd_addr) {
            Ok(ble) => Ok((ble, BleReunion { wb: self })),
            Err(e) => Err((self, e)),
        }
    }

    /// Start concurrent Wi-Fi + BLE coexistence with canonical bring-up order and PTA arbitration.
    pub fn into_wifi_ble(
        self,
        bd_addr: BdAddr,
    ) -> Result<(Wifi<'static>, Ble<'static>, WifiBleReunion), (Self, CoexError)> {
        let cal = self.cal_summary();
        let wifi = match Wifi::new_from_wb(cal, true) {
            Ok(w) => w,
            Err(e) => return Err((self, CoexError::Wifi(e))),
        };
        // Program shared PTA (`0x2492_xxxx`) and NXMAC coex weight AFTER Wi-Fi reset completes,
        // then bring up BLE on the already-active Wi-Fi RF/PTA domain.
        rf::apply_coex_pta();
        rf::apply_nxmac_coex_weight();
        let ble = match Ble::new_from_wb(cal, bd_addr) {
            Ok(b) => b,
            Err(e) => {
                drop(wifi);
                return Err((self, CoexError::Ble(e)));
            }
        };
        Ok((wifi, ble, WifiBleReunion { wb: self }))
    }
}

/// Reunion token that recovers [`Wb`] once a standalone [`Wifi`] driver is shut down.
pub struct WifiReunion<L: EmLayout> {
    wb: Wb<L, state::Ready>,
}

fn quiesce_wifi_hw() {
    // Assert and release Wi-Fi hardware reset (GLB_SWRST_CFG0 bit 4) after Drop so NXMAC
    // cannot have an in-flight DMA/TX transaction when switching profiles or entering PDS1.
    critical_section::with(|_| {
        rf::mmio_rmw(0x2000_0540, !0x10, 0x10);
    });
    crate::mtime::delay_us(2);
    critical_section::with(|_| {
        rf::mmio_rmw(0x2000_0540, !0x10, 0x00);
    });
}

impl<L: EmLayout> WifiReunion<L> {
    /// Drop `wifi`, reset Wi-Fi hardware to quiescent state, and recover idle [`Wb`].
    pub fn rejoin(self, wifi: Wifi<'static>) -> Wb<L, state::Ready> {
        drop(wifi);
        quiesce_wifi_hw();
        self.wb
    }
}

/// Reunion token that recovers [`Wb`] once a standalone [`Ble`] driver is shut down.
pub struct BleReunion {
    wb: Wb<layout::Em32, state::Ready>,
}

impl BleReunion {
    /// Drop `ble` and recover the idle [`Wb`] wireless domain.
    pub fn rejoin(self, ble: Ble<'static>) -> Wb<layout::Em32, state::Ready> {
        drop(ble);
        self.wb
    }
}

/// Reunion token that recovers [`Wb`] once a standalone [`m154::Radio`] driver is shut down.
pub struct M154Reunion<L: EmLayout> {
    wb: Wb<L, state::Ready>,
}

impl<L: EmLayout> M154Reunion<L> {
    /// Drop `radio` and recover the idle [`Wb`] wireless domain.
    pub fn rejoin<M: crate::mode::Mode>(
        self,
        radio: m154::Radio<'static, M>,
    ) -> Wb<L, state::Ready> {
        drop(radio);
        self.wb
    }
}

/// Reunion token that recovers [`Wb`] once concurrent [`Wifi`] + [`Ble`] drivers are shut down.
pub struct WifiBleReunion {
    wb: Wb<layout::Em32, state::Ready>,
}

impl WifiBleReunion {
    /// Drop both `wifi` and `ble`, reset Wi-Fi hardware, and recover idle [`Wb`].
    pub fn rejoin(self, wifi: Wifi<'static>, ble: Ble<'static>) -> Wb<layout::Em32, state::Ready> {
        drop(ble);
        drop(wifi);
        quiesce_wifi_hw();
        self.wb
    }
}

/// Reunion token that recovers [`Wb`] once concurrent [`Wifi`] + [`m154::Radio`] drivers are shut down.
pub struct WifiM154Reunion<L: EmLayout> {
    wb: Wb<L, state::Ready>,
}

impl<L: EmLayout> WifiM154Reunion<L> {
    /// Drop both `wifi` and `radio`, reset Wi-Fi hardware, and recover idle [`Wb`].
    pub fn rejoin<M: crate::mode::Mode>(
        self,
        wifi: Wifi<'static>,
        radio: m154::Radio<'static, M>,
    ) -> Wb<L, state::Ready> {
        drop(radio);
        drop(wifi);
        quiesce_wifi_hw();
        self.wb
    }
}
