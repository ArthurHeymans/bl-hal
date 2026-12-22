//! SD/MMC Host Controller (SDH / SDHCI) async driver for BL616/BL618.
//!
//! Hardware notes (ref: `bouffalo_sdk` `bl616_sdh.c`, `sdh_reg.h`, `board_gpio.c`, BL618 datasheet
//! Table 3.1):
//! - Base address `0x2006_0000`, CLIC IRQ `SDH` (33), AHB gate `GLB.cgen_cfg2.sdh` (bit 22).
//! - Clocked from `WIFIPLL_96M` via `GLB.sdh_cfg0` (`/2` => `48 MHz` base clock; relies on
//!   BootROM leaving `WIFIPLL` powered on, matching `usb.rs`).
//! - Supports Default Speed up to `25 MHz` (no `CMD6` High-Speed switch yet).
//! - Fixed GPIO pin mapping (`GpioFunc::SDH = 0`, `Pull::Up`, `drv = 1`):
//!   - `P12`: `SDH_CLK`
//!   - `P13`: `SDH_CMD`
//!   - `P11`: `SDH_DAT0`
//!   - `P10`: `SDH_DAT1` (4-bit mode)
//!   - `P15`: `SDH_DAT2` (4-bit mode)
//!   - `P14`: `SDH_DAT3` (4-bit mode)

use core::future::poll_fn;
use core::marker::PhantomData;
use core::task::Poll;

use embassy_hal_internal::Peri;
use embassy_sync::waitqueue::AtomicWaker;

use crate::interrupt::typelevel::{Binding, Handler, Interrupt, SDH as SdhIrq};
use crate::pac;
use crate::pac::glb::vals::GpioFunc;
use crate::pac::sdh::regs::IntStatus;
use crate::peripherals::{P10, P11, P12, P13, P14, P15, SDH};

static WAKER: AtomicWaker = AtomicWaker::new();

/// Base clock fed to SDHCI (`WIFIPLL_96M / 2 = 48 MHz`).
const SDH_SRC_CLK_HZ: u32 = 48_000_000;
/// Maximum supported Default-Speed SD bus clock (`25 MHz`; `CMD6` High Speed not implemented).
const MAX_BUS_CLK_HZ: u32 = 25_000_000;
/// Standard SD card identification clock (`400 kHz`).
const SD_INIT_CLK_HZ: u32 = 400_000;
/// Standard SD sector size in bytes.
pub const BLOCK_SIZE: usize = 512;

/// R1 card status error bit mask (includes bit 25 `CARD_IS_LOCKED`, rejecting locked cards).
const R1_ERR_MASK: u32 = 0xFFF9_8008;

pub(crate) trait SealedBusWidth {
    const IS_4BIT: bool;
}

/// Typestate marker for SD bus width ([`Bus1Bit`] vs [`Bus4Bit`]).
#[allow(private_bounds)]
pub trait BusWidth: SealedBusWidth {}

/// 1-bit SD bus (`P12` CLK, `P13` CMD, `P11` DAT0).
pub struct Bus1Bit;
/// 4-bit SD bus (`P12` CLK, `P13` CMD, `P11` DAT0, `P10` DAT1, `P15` DAT2, `P14` DAT3).
pub struct Bus4Bit;

impl SealedBusWidth for Bus1Bit {
    const IS_4BIT: bool = false;
}
impl BusWidth for Bus1Bit {}

impl SealedBusWidth for Bus4Bit {
    const IS_4BIT: bool = true;
}
impl BusWidth for Bus4Bit {}

/// SDH controller configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// Target SD clock frequency in Hz after card initialization (`24_000..=25_000_000`, default `24 MHz`).
    pub bus_freq_hz: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bus_freq_hz: 24_000_000,
        }
    }
}

/// SDH configuration error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    /// Requested `bus_freq_hz` is zero, exceeds the 25 MHz Default-Speed limit, or is outside
    /// the 10-bit SDHCI divider range.
    InvalidBusFreq,
}

/// SDH / SD card transfer error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Card did not respond to command (timeout — no card or wiring issue).
    CmdTimeout,
    /// Command CRC, end-bit, index, or Auto-CMD12 error.
    CmdError,
    /// Data line timeout.
    DataTimeout,
    /// Data CRC, end-bit, or CRC status error.
    DataError,
    /// Controller CMD/DAT line remained busy or software reset timed out.
    BusyTimeout,
    /// Card rejected voltage range or failed to exit idle (`ACMD41` timeout).
    CardInitFailed,
    /// Card returned an error bit in R1 status (including `CARD_IS_LOCKED`).
    CardStatus(u32),
    /// Card has `PERM_WRITE_PROTECT` or `TMP_WRITE_PROTECT` set in its CSD register.
    WriteProtected,
    /// Block count exceeds hardware limit (`1..=65535`), LBA range exceeds card capacity, or
    /// LBA overflows SDSC byte addressing.
    InvalidArg,
}

/// Decoded SD card identification and capacity metadata returned by [`Sdh::init_card`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardInfo {
    /// Relative Card Address assigned by `CMD3`.
    pub rca: u16,
    /// `true` for SDHC/SDXC (block-addressed), `false` for SDSC (byte-addressed).
    pub high_capacity: bool,
    /// Total number of 512-byte blocks decoded from CSD.
    pub block_count: u64,
    /// Raw 128-bit CID (SDHCI shifted format: `resp[0..4]`).
    pub cid: [u32; 4],
    /// Raw 128-bit CSD (SDHCI shifted format: `resp[0..4]`).
    pub csd: [u32; 4],
    /// Whether 4-bit bus width was negotiated via `ACMD6`.
    pub bus_width_4: bool,
}

impl CardInfo {
    /// Total capacity in bytes (`block_count * 512`).
    #[inline]
    pub const fn capacity_bytes(&self) -> u64 {
        self.block_count * (BLOCK_SIZE as u64)
    }

    /// `true` if the card's CSD register sets `PERM_WRITE_PROTECT` (CSD bit 13, `csd[0]` bit 5
    /// in SDHCI's right-shifted layout) or `TMP_WRITE_PROTECT` (CSD bit 12, `csd[0]` bit 4).
    #[inline]
    pub const fn is_write_protected(&self) -> bool {
        ((self.csd[0] >> 4) & 0x3) != 0
    }

    #[inline]
    fn checked_block_address(&self, lba: u32, count: usize) -> Result<u32, Error> {
        if count == 0 || count > usize::from(u16::MAX) {
            return Err(Error::InvalidArg);
        }
        let end = u64::from(lba)
            .checked_add(count as u64)
            .ok_or(Error::InvalidArg)?;
        if end > self.block_count {
            return Err(Error::InvalidArg);
        }
        if self.high_capacity {
            Ok(lba)
        } else {
            lba.checked_mul(BLOCK_SIZE as u32).ok_or(Error::InvalidArg)
        }
    }
}

/// Compute the 10-bit SDHCI divided-clock selector for `src_hz -> target_hz` (never exceeding
/// `target_hz`). `0` = `/1`, `d >= 1` = `/(2 * d)`.
pub(crate) const fn sdhci_clock_div(src_hz: u32, target_hz: u32) -> Option<(u16, u32)> {
    if target_hz == 0 || target_hz > src_hz {
        return None;
    }
    if target_hz == src_hz {
        return Some((0, src_hz));
    }
    // src_hz / (2 * div) <= target_hz  =>  div >= ceil(src_hz / (2 * target_hz)).
    let denom = (target_hz as u64) * 2;
    let div = (src_hz as u64).div_ceil(denom);
    if div == 0 || div > 0x3FF {
        return None;
    }
    let actual = src_hz / (2 * (div as u32));
    Some((div as u16, actual))
}

/// Decode total 512-byte block count from SDHCI's 128-bit `resp[0..4]`.
///
/// SDHCI strips CRC7 and right-shifts CSD by 8 bits:
/// `csd[0] = CSD[39:8]`, `csd[1] = CSD[71:40]`, `csd[2] = CSD[103:72]`, `csd[3] = CSD[127:104]`.
pub(crate) const fn decode_csd_block_count(csd: [u32; 4]) -> u64 {
    let csd_structure = (csd[3] >> 22) & 0x3; // CSD[127:126]
    match csd_structure {
        1 => {
            // CSD v2.0 (SDHC/SDXC): C_SIZE = CSD[69:48] -> csd[1] bits [29:8].
            let c_size = ((csd[1] >> 8) & 0x3F_FFFF) as u64;
            (c_size + 1) * 1024
        }
        0 => {
            // CSD v1.0 (SDSC):
            // READ_BL_LEN = CSD[83:80] -> csd[2] bits [11:8]
            // C_SIZE = CSD[73:62] -> csd[2] bits [1:0] (high 2) | csd[1] bits [31:22] (low 10)
            // C_SIZE_MULT = CSD[49:47] -> csd[1] bits [9:7]
            let read_bl_len = (csd[2] >> 8) & 0xF;
            let c_size = (((csd[2] & 0x3) << 10) | ((csd[1] >> 22) & 0x3FF)) as u64;
            let c_size_mult = (csd[1] >> 7) & 0x7;
            let block_len = 1u64 << read_bl_len;
            let mult = 1u64 << (c_size_mult + 2);
            let bytes = (c_size + 1) * mult * block_len;
            bytes / (BLOCK_SIZE as u64)
        }
        _ => 0,
    }
}

/// Interrupt handler for [`Sdh`], bound to `SDH` (IRQ 33).
pub struct InterruptHandler;

impl Handler<SdhIrq> for InterruptHandler {
    unsafe fn on_interrupt() {
        pac::SDH.int_signal_en().write_value(IntStatus(0));
        WAKER.wake();
    }
}

#[derive(Clone, Copy)]
enum RespType {
    None,
    R1,
    R1b,
    R2,
    R3,
}

#[inline]
fn all_status_en() -> u32 {
    let mut s = IntStatus(0);
    s.set_cmd_complete(true);
    s.set_xfer_complete(true);
    s.set_tx_rdy(true);
    s.set_rx_rdy(true);
    s.set_cmd_timeout_err(true);
    s.set_cmd_crc_err(true);
    s.set_cmd_end_bit_err(true);
    s.set_cmd_index_err(true);
    s.set_data_timeout_err(true);
    s.set_data_crc_err(true);
    s.set_data_end_bit_err(true);
    s.set_cur_limit_err(true);
    s.set_auto_cmd12_err(true);
    s.set_adma_err(true);
    s.set_tune_err(true);
    s.set_axi_resp_err(true);
    s.set_cpl_timeout_err(true);
    s.set_crc_status_err(true);
    s.0
}

#[inline]
fn cmd_err_mask() -> u32 {
    let mut s = IntStatus(0);
    s.set_cmd_timeout_err(true);
    s.set_cmd_crc_err(true);
    s.set_cmd_end_bit_err(true);
    s.set_cmd_index_err(true);
    s.0
}

#[inline]
fn data_err_mask() -> u32 {
    let mut s = IntStatus(0);
    s.set_data_timeout_err(true);
    s.set_data_crc_err(true);
    s.set_data_end_bit_err(true);
    s.set_cur_limit_err(true);
    s.set_auto_cmd12_err(true);
    s.set_adma_err(true);
    s.set_tune_err(true);
    s.set_axi_resp_err(true);
    s.set_cpl_timeout_err(true);
    s.set_crc_status_err(true);
    s.0
}

fn classify_error(status: u32) -> Error {
    let s = IntStatus(status);
    if s.cmd_timeout_err() {
        Error::CmdTimeout
    } else if (status & cmd_err_mask()) != 0 || s.auto_cmd12_err() {
        Error::CmdError
    } else if s.data_timeout_err() || s.cpl_timeout_err() {
        Error::DataTimeout
    } else {
        Error::DataError
    }
}

fn reset_cmd_dat_lines() {
    pac::SDH.int_signal_en().write_value(IntStatus(0));
    pac::SDH.clock_timeout_rst().modify(|w| {
        w.set_sw_rst_cmd(true);
        w.set_sw_rst_dat(true);
    });
    for _ in 0..100_000 {
        let r = pac::SDH.clock_timeout_rst().read();
        if !r.sw_rst_cmd() && !r.sw_rst_dat() {
            break;
        }
        core::hint::spin_loop();
    }
    pac::SDH.int_status().write_value(IntStatus(0xFFFF_FFFF));
}

/// Synchronously abort an in-flight multi-block transfer by resetting controller lines and
/// sending `CMD12` (`STOP_TRANSMISSION`, abort type, R1b) so the card returns to `TRAN` state.
fn abort_multi_block_transfer() {
    reset_cmd_dat_lines();
    for _ in 0..50_000 {
        if !pac::SDH.present_state().read().cmd_inhibit_cmd() {
            break;
        }
        core::hint::spin_loop();
    }
    pac::SDH.arg().write_value(0);
    pac::SDH.transfer_cmd().write(|w| {
        w.set_dma_en(false);
        w.set_blk_cnt_en(false);
        w.set_auto_cmd_en(0);
        w.set_to_host_dir(false);
        w.set_multi_blk_sel(false);
        w.set_data_present(false);
        w.set_resp_type(3); // R1b
        w.set_crc_chk_en(true);
        w.set_idx_chk_en(true);
        w.set_cmd_type(3); // Abort command
        w.set_cmd_index(12);
    });
    let done_mask = (1 << 0) | cmd_err_mask() | data_err_mask();
    for _ in 0..200_000 {
        if (pac::SDH.int_status().read().0 & done_mask) != 0 {
            break;
        }
        core::hint::spin_loop();
    }
    let xfer_mask = (1 << 1) | data_err_mask();
    for _ in 0..200_000 {
        if (pac::SDH.int_status().read().0 & xfer_mask) != 0 {
            break;
        }
        core::hint::spin_loop();
    }
    reset_cmd_dat_lines();
}

struct TransferDropGuard {
    active: bool,
    multi_block: bool,
}

impl TransferDropGuard {
    fn new(multi_block: bool) -> Self {
        Self {
            active: true,
            multi_block,
        }
    }

    fn defuse(mut self) {
        self.active = false;
    }
}

impl Drop for TransferDropGuard {
    fn drop(&mut self) {
        if self.active {
            if self.multi_block {
                abort_multi_block_transfer();
            } else {
                reset_cmd_dat_lines();
            }
        }
    }
}

#[inline]
fn delay_us(us: u32) {
    #[cfg(target_arch = "riscv32")]
    crate::rf::delay_us(us);
    #[cfg(not(target_arch = "riscv32"))]
    let _ = us;
}

/// Async SD/MMC Host Controller (SDH) driver.
pub struct Sdh<'d, W: BusWidth = Bus4Bit> {
    _peri: Peri<'d, SDH>,
    bus_freq_hz: u32,
    actual_clk_hz: u32,
    _marker: PhantomData<W>,
}

impl<'d> Sdh<'d, Bus1Bit> {
    /// Create an async 1-bit SDH driver bound to `SDH` (IRQ 33) (`P12`=CLK, `P13`=CMD, `P11`=DAT0).
    pub fn new_1bit(
        peri: Peri<'d, SDH>,
        _clk: Peri<'d, P12>,
        _cmd: Peri<'d, P13>,
        _d0: Peri<'d, P11>,
        _irq: impl Binding<SdhIrq, InterruptHandler>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        let this = Self::new_inner(peri, &[12, 13, 11], config)?;
        unsafe { SdhIrq::enable() };
        Ok(this)
    }
}

impl<'d> Sdh<'d, Bus4Bit> {
    /// Create an async 4-bit SDH driver bound to `SDH` (IRQ 33)
    /// (`P12`=CLK, `P13`=CMD, `P11`=D0, `P10`=D1, `P15`=D2, `P14`=D3).
    #[allow(clippy::too_many_arguments)]
    pub fn new_4bit(
        peri: Peri<'d, SDH>,
        _clk: Peri<'d, P12>,
        _cmd: Peri<'d, P13>,
        _d0: Peri<'d, P11>,
        _d1: Peri<'d, P10>,
        _d2: Peri<'d, P15>,
        _d3: Peri<'d, P14>,
        _irq: impl Binding<SdhIrq, InterruptHandler>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        let this = Self::new_inner(peri, &[12, 13, 11, 10, 15, 14], config)?;
        unsafe { SdhIrq::enable() };
        Ok(this)
    }
}

impl<'d, W: BusWidth> Sdh<'d, W> {
    fn new_inner(peri: Peri<'d, SDH>, pins: &[u8], config: Config) -> Result<Self, ConfigError> {
        // Validate target data frequency (Default Speed <= 25 MHz) before touching hardware.
        if config.bus_freq_hz > MAX_BUS_CLK_HZ
            || sdhci_clock_div(SDH_SRC_CLK_HZ, config.bus_freq_hz).is_none()
        {
            return Err(ConfigError::InvalidBusFreq);
        }

        for &pin in pins {
            crate::gpio::configure_pad_with_drive(
                pin,
                GpioFunc::SDH,
                crate::gpio::Pull::Up,
                crate::gpio::PadDirection::Alternate,
                1,
            );
        }

        // Enable SDH AHB clock gate and configure 48 MHz source clock (`WIFIPLL_96M / 2`).
        critical_section::with(|_| {
            pac::GLB.cgen_cfg2().modify(|w| w.set_sdh(true));
            pac::GLB.sdh_cfg0().modify(|w| w.set_clk_en(false));
            pac::GLB.sdh_cfg0().modify(|w| {
                w.set_clk_sel(false); // WIFIPLL_96M
                w.set_clk_div(1); // /2 => 48 MHz
            });
            pac::GLB.sdh_cfg0().modify(|w| w.set_clk_en(true));
        });

        // Full controller software reset.
        pac::SDH
            .clock_timeout_rst()
            .modify(|w| w.set_sw_rst_all(true));
        for _ in 0..100_000 {
            if !pac::SDH.clock_timeout_rst().read().sw_rst_all() {
                break;
            }
            core::hint::spin_loop();
        }

        // Power on SD bus at 3.3V, 1-bit width initially, max data timeout (0xE).
        pac::SDH.host_ctrl().write(|w| {
            w.set_data_width_4(false);
            w.set_hi_speed_en(false);
            w.set_dma_sel(0);
            w.set_sd_bus_vlt(7); // 3.3V
            w.set_sd_bus_power(true);
        });
        pac::SDH
            .clock_timeout_rst()
            .modify(|w| w.set_timeout_value(0xE));

        // BL616 vendor TX internal clock select (matches `SDH_Ctrl_Init` in `bl616_sdh.c:707`).
        pac::SDH.tx_cfg().modify(|w| w.set_tx_int_clk_sel(true));

        // Enable normal + error status flags; keep IRQ signal masked until async waits.
        pac::SDH
            .int_status_en()
            .write_value(IntStatus(all_status_en()));
        pac::SDH.int_signal_en().write_value(IntStatus(0));
        pac::SDH.int_status().write_value(IntStatus(0xFFFF_FFFF));

        let mut this = Self {
            _peri: peri,
            bus_freq_hz: config.bus_freq_hz,
            actual_clk_hz: 0,
            _marker: PhantomData,
        };
        this.set_sd_clock(SD_INIT_CLK_HZ);
        Ok(this)
    }

    /// Current active SD bus clock frequency in Hz.
    #[inline]
    pub fn clock_hz(&self) -> u32 {
        self.actual_clk_hz
    }

    /// Raw SDHCI `present_state` register value (useful for diagnostics).
    #[inline]
    pub fn present_state_raw(&self) -> u32 {
        pac::SDH.present_state().read().0
    }

    fn set_sd_clock(&mut self, target_hz: u32) {
        let Some((div, actual)) = sdhci_clock_div(SDH_SRC_CLK_HZ, target_hz) else {
            return;
        };
        pac::SDH.clock_timeout_rst().modify(|w| {
            w.set_int_clk_en(false);
            w.set_sd_clk_en(false);
        });
        pac::SDH.clock_timeout_rst().modify(|w| {
            w.set_clk_gen_sel(false); // divided clock mode
            w.set_sd_freq_sel_lo((div & 0xFF) as u8);
            w.set_sd_freq_sel_hi(((div >> 8) & 0x3) as u8);
            w.set_int_clk_en(true);
        });
        for _ in 0..100_000 {
            if pac::SDH.clock_timeout_rst().read().int_clk_stable() {
                break;
            }
            core::hint::spin_loop();
        }
        pac::SDH
            .clock_timeout_rst()
            .modify(|w| w.set_sd_clk_en(true));
        self.actual_clk_hz = actual;
    }

    fn wait_inhibit(&self, need_dat: bool) -> Result<(), Error> {
        for _ in 0..200_000 {
            let ps = pac::SDH.present_state().read();
            if !ps.cmd_inhibit_cmd() && (!need_dat || !ps.cmd_inhibit_dat()) {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(Error::BusyTimeout)
    }

    fn issue_command(
        &self,
        cmd_idx: u8,
        arg: u32,
        resp: RespType,
        data: Option<(bool, u16)>, // (is_read, block_count)
    ) -> Result<(), Error> {
        let need_dat = data.is_some() || matches!(resp, RespType::R1b);
        self.wait_inhibit(need_dat)?;

        pac::SDH.int_status().write_value(IntStatus(0xFFFF_FFFF));

        if let Some((_, blocks)) = data {
            pac::SDH.block_cfg().write(|w| {
                w.set_block_size(BLOCK_SIZE as u16);
                w.set_host_dma_bdry(0);
                w.set_block_count(blocks);
            });
        }

        pac::SDH.arg().write_value(arg);

        let (resp_code, crc_en, idx_en) = match resp {
            RespType::None => (0u8, false, false),
            RespType::R2 => (1u8, true, false),
            RespType::R3 => (2u8, false, false),
            RespType::R1 => (2u8, true, true),
            RespType::R1b => (3u8, true, true),
        };

        pac::SDH.transfer_cmd().write(|w| {
            w.set_dma_en(false);
            if let Some((is_read, blocks)) = data {
                w.set_blk_cnt_en(true);
                w.set_to_host_dir(is_read);
                w.set_multi_blk_sel(blocks > 1);
                w.set_auto_cmd_en(if blocks > 1 { 1 } else { 0 }); // Auto-CMD12 for multi-block
                w.set_data_present(true);
            } else {
                w.set_blk_cnt_en(false);
                w.set_to_host_dir(false);
                w.set_multi_blk_sel(false);
                w.set_auto_cmd_en(0);
                w.set_data_present(false);
            }
            w.set_resp_type(resp_code);
            w.set_crc_chk_en(crc_en);
            w.set_idx_chk_en(idx_en);
            w.set_cmd_type(0);
            w.set_cmd_index(cmd_idx & 0x3F);
        });
        Ok(())
    }

    fn read_resp4(&self) -> [u32; 4] {
        [
            pac::SDH.resp(0).read(),
            pac::SDH.resp(1).read(),
            pac::SDH.resp(2).read(),
            pac::SDH.resp(3).read(),
        ]
    }

    async fn wait_status(&self, mask: u32) -> u32 {
        poll_fn(|cx| {
            WAKER.register(cx.waker());
            let st = pac::SDH.int_status().read().0;
            if (st & mask) != 0 {
                return Poll::Ready(st);
            }
            critical_section::with(|_| {
                pac::SDH.int_signal_en().write_value(IntStatus(mask));
            });
            let st = pac::SDH.int_status().read().0;
            if (st & mask) != 0 {
                critical_section::with(|_| {
                    pac::SDH.int_signal_en().write_value(IntStatus(0));
                });
                Poll::Ready(st)
            } else {
                Poll::Pending
            }
        })
        .await
    }

    async fn send_cmd(&mut self, cmd_idx: u8, arg: u32, resp: RespType) -> Result<[u32; 4], Error> {
        let guard = TransferDropGuard::new(false);
        self.issue_command(cmd_idx, arg, resp, None)?;

        let wait_mask = (1 << 0) | cmd_err_mask() | data_err_mask();
        let st = self.wait_status(wait_mask).await;
        if (st & (cmd_err_mask() | data_err_mask())) != 0 {
            let err = classify_error(st);
            reset_cmd_dat_lines();
            guard.defuse();
            return Err(err);
        }
        pac::SDH.int_status().write_value(IntStatus(1 << 0));

        if matches!(resp, RespType::R1b) {
            let xfer_mask = (1 << 1) | data_err_mask();
            let st2 = self.wait_status(xfer_mask).await;
            if (st2 & data_err_mask()) != 0 {
                let err = classify_error(st2);
                reset_cmd_dat_lines();
                guard.defuse();
                return Err(err);
            }
            pac::SDH.int_status().write_value(IntStatus(1 << 1));
        }

        let r = self.read_resp4();
        guard.defuse();
        Ok(r)
    }

    async fn send_acmd(
        &mut self,
        rca: u16,
        acmd_idx: u8,
        arg: u32,
        resp: RespType,
    ) -> Result<[u32; 4], Error> {
        let r1 = self
            .send_cmd(55, u32::from(rca) << 16, RespType::R1)
            .await?[0];
        // Ignore sticky COM_CRC_ERROR (bit 23) from pre-init bus noise if APP_CMD (bit 5) is set.
        let err_mask = if rca == 0 && (r1 & (1 << 5)) != 0 {
            R1_ERR_MASK & !(1 << 23)
        } else {
            R1_ERR_MASK
        };
        if (r1 & err_mask) != 0 {
            return Err(Error::CardStatus(r1));
        }
        self.send_cmd(acmd_idx, arg, resp).await
    }

    /// Initialize an inserted SD/SDHC/SDXC card (`CMD0` -> `CMD8` -> `ACMD41` -> `CMD2` ->
    /// `CMD3` -> `CMD9` -> `CMD7` -> optional `ACMD6` 4-bit -> data clock).
    pub async fn init_card(&mut self) -> Result<CardInfo, Error> {
        // Start in 1-bit mode at 400 kHz.
        pac::SDH.host_ctrl().modify(|w| {
            w.set_data_width_4(false);
            w.set_hi_speed_en(false);
        });
        self.set_sd_clock(SD_INIT_CLK_HZ);
        reset_cmd_dat_lines();
        // Allow card power-up settle + >= 74 SD clocks at 400 kHz.
        delay_us(5_000);

        // CMD0 + CMD8 (SEND_IF_COND, 2.7-3.6V, check pattern 0xAA).
        // Retry CMD0+CMD8 up to 3 times in case the card missed the first command on power-up.
        let mut is_v2 = false;
        for _ in 0..3 {
            self.send_cmd(0, 0, RespType::None).await?;
            delay_us(2_000);
            match self.send_cmd(8, 0x0000_01AA, RespType::R1).await {
                Ok(r) if (r[0] & 0xFFF) == 0x1AA => {
                    is_v2 = true;
                    break;
                }
                Ok(_) => return Err(Error::CardInitFailed),
                Err(Error::CmdTimeout | Error::CmdError) => {
                    delay_us(2_000);
                }
                Err(e) => return Err(e),
            }
        }

        // ACMD41: SD_SEND_OP_COND (2.7-3.6V window = 0x00FF_8000, HCS bit 30 for SD v2.0+)
        let hcs_arg = if is_v2 { 0x40FF_8000 } else { 0x00FF_8000 };
        let mut ocr = 0u32;
        let mut ready = false;
        for _ in 0..1000 {
            let r = self.send_acmd(0, 41, hcs_arg, RespType::R3).await?;
            ocr = r[0];
            if (ocr & (1 << 31)) != 0 {
                ready = true;
                break;
            }
            delay_us(1000);
        }
        if !ready {
            return Err(Error::CardInitFailed);
        }
        let high_capacity = is_v2 && (ocr & (1 << 30)) != 0;

        // CMD2: ALL_SEND_CID (R2)
        let cid = self.send_cmd(2, 0, RespType::R2).await?;

        // CMD3: SEND_RELATIVE_ADDR (R6)
        let r6 = self.send_cmd(3, 0, RespType::R1).await?[0];
        let rca = (r6 >> 16) as u16;

        // CMD9: SEND_CSD (R2)
        let csd = self.send_cmd(9, u32::from(rca) << 16, RespType::R2).await?;
        let block_count = decode_csd_block_count(csd);

        // CMD7: SELECT_CARD (R1b)
        let r1 = self
            .send_cmd(7, u32::from(rca) << 16, RespType::R1b)
            .await?[0];
        if (r1 & R1_ERR_MASK) != 0 {
            return Err(Error::CardStatus(r1));
        }

        // Negotiate 4-bit bus width if constructed as `Bus4Bit`.
        let mut bus_width_4 = false;
        if W::IS_4BIT {
            let r1 = self.send_acmd(rca, 6, 2, RespType::R1).await?[0];
            if (r1 & R1_ERR_MASK) != 0 {
                return Err(Error::CardStatus(r1));
            }
            pac::SDH.host_ctrl().modify(|w| w.set_data_width_4(true));
            bus_width_4 = true;
        }

        // SDSC cards require explicit 512-byte block length.
        if !high_capacity {
            let r1 = self.send_cmd(16, BLOCK_SIZE as u32, RespType::R1).await?[0];
            if (r1 & R1_ERR_MASK) != 0 {
                return Err(Error::CardStatus(r1));
            }
        }

        // Ramp to configured Default-Speed data transfer clock (<= 25 MHz).
        self.set_sd_clock(self.bus_freq_hz);

        Ok(CardInfo {
            rca,
            high_capacity,
            block_count,
            cid,
            csd,
            bus_width_4,
        })
    }

    fn finish_error(&self, multi_block: bool, guard: TransferDropGuard, err: Error) -> Error {
        if multi_block {
            abort_multi_block_transfer();
        } else {
            reset_cmd_dat_lines();
        }
        guard.defuse();
        err
    }

    /// Asynchronously read one 512-byte sector at `lba`.
    pub async fn read_block(
        &mut self,
        card: &CardInfo,
        lba: u32,
        buf: &mut [u8; BLOCK_SIZE],
    ) -> Result<(), Error> {
        self.read_blocks(card, lba, core::slice::from_mut(buf))
            .await
    }

    /// Asynchronously read one or more 512-byte sectors starting at `lba`.
    pub async fn read_blocks(
        &mut self,
        card: &CardInfo,
        lba: u32,
        blocks: &mut [[u8; BLOCK_SIZE]],
    ) -> Result<(), Error> {
        let addr = card.checked_block_address(lba, blocks.len())?;
        let count = blocks.len() as u16;
        let multi = count > 1;
        let cmd = if multi { 18 } else { 17 };

        self.issue_command(cmd, addr, RespType::R1, Some((true, count)))?;
        let guard = TransferDropGuard::new(multi);

        // Wait command complete.
        let st = self
            .wait_status((1 << 0) | cmd_err_mask() | data_err_mask())
            .await;
        if (st & (cmd_err_mask() | data_err_mask())) != 0 {
            return Err(self.finish_error(multi, guard, classify_error(st)));
        }
        let r1 = pac::SDH.resp(0).read();
        pac::SDH.int_status().write_value(IntStatus(1 << 0));
        if (r1 & R1_ERR_MASK) != 0 {
            return Err(self.finish_error(multi, guard, Error::CardStatus(r1)));
        }

        // Drain each 512-byte block via PIO `data_port` on `rx_rdy`.
        for blk in blocks.iter_mut() {
            let st = self.wait_status((1 << 5) | data_err_mask()).await;
            if (st & data_err_mask()) != 0 {
                return Err(self.finish_error(multi, guard, classify_error(st)));
            }
            pac::SDH.int_status().write_value(IntStatus(1 << 5));
            for chunk in blk.as_chunks_mut::<4>().0 {
                let word = pac::SDH.data_port().read();
                *chunk = word.to_le_bytes();
            }
        }

        // Wait transfer complete.
        let st = self.wait_status((1 << 1) | data_err_mask()).await;
        if (st & data_err_mask()) != 0 {
            return Err(self.finish_error(multi, guard, classify_error(st)));
        }
        pac::SDH.int_status().write_value(IntStatus(1 << 1));
        if multi && (pac::SDH.host_ctrl2().read() & 0xFFFF) != 0 {
            return Err(self.finish_error(true, guard, Error::CmdError));
        }
        guard.defuse();
        Ok(())
    }

    /// Asynchronously write one 512-byte sector at `lba`.
    pub async fn write_block(
        &mut self,
        card: &CardInfo,
        lba: u32,
        buf: &[u8; BLOCK_SIZE],
    ) -> Result<(), Error> {
        self.write_blocks(card, lba, core::slice::from_ref(buf))
            .await
    }

    /// Asynchronously write one or more 512-byte sectors starting at `lba`.
    pub async fn write_blocks(
        &mut self,
        card: &CardInfo,
        lba: u32,
        blocks: &[[u8; BLOCK_SIZE]],
    ) -> Result<(), Error> {
        if card.is_write_protected() {
            return Err(Error::WriteProtected);
        }
        let addr = card.checked_block_address(lba, blocks.len())?;
        let count = blocks.len() as u16;
        let multi = count > 1;
        let cmd = if multi { 25 } else { 24 };

        self.issue_command(cmd, addr, RespType::R1, Some((false, count)))?;
        let guard = TransferDropGuard::new(multi);

        // Wait command complete.
        let st = self
            .wait_status((1 << 0) | cmd_err_mask() | data_err_mask())
            .await;
        if (st & (cmd_err_mask() | data_err_mask())) != 0 {
            return Err(self.finish_error(multi, guard, classify_error(st)));
        }
        let r1 = pac::SDH.resp(0).read();
        pac::SDH.int_status().write_value(IntStatus(1 << 0));
        if (r1 & R1_ERR_MASK) != 0 {
            return Err(self.finish_error(multi, guard, Error::CardStatus(r1)));
        }

        // Push each 512-byte block via PIO `data_port`, pacing on `present_state.buf_wr_en()`.
        for blk in blocks.iter() {
            let st = self.wait_status((1 << 4) | data_err_mask()).await;
            if (st & data_err_mask()) != 0 {
                return Err(self.finish_error(multi, guard, classify_error(st)));
            }
            pac::SDH.int_status().write_value(IntStatus(1 << 4));
            for chunk in blk.as_chunks::<4>().0 {
                while !pac::SDH.present_state().read().buf_wr_en() {
                    let st = pac::SDH.int_status().read().0;
                    if (st & data_err_mask()) != 0 {
                        return Err(self.finish_error(multi, guard, classify_error(st)));
                    }
                    core::hint::spin_loop();
                }
                let word = u32::from_le_bytes(*chunk);
                pac::SDH.data_port().write_value(word);
            }
        }

        // Wait transfer complete.
        let st = self.wait_status((1 << 1) | data_err_mask()).await;
        if (st & data_err_mask()) != 0 {
            return Err(self.finish_error(multi, guard, classify_error(st)));
        }
        pac::SDH.int_status().write_value(IntStatus(1 << 1));
        if multi && (pac::SDH.host_ctrl2().read() & 0xFFFF) != 0 {
            return Err(self.finish_error(true, guard, Error::CmdError));
        }
        guard.defuse();

        // Wait for the card to finish internal flash programming (CMD13 -> READY_FOR_DATA & TRAN)
        // and check all R1 error bits reported asynchronously after programming.
        for _ in 0..2000 {
            let r1 = self
                .send_cmd(13, u32::from(card.rca) << 16, RespType::R1)
                .await?[0];
            if (r1 & R1_ERR_MASK) != 0 {
                return Err(Error::CardStatus(r1));
            }
            let ready = (r1 & (1 << 8)) != 0;
            let state = (r1 >> 9) & 0xF;
            if ready && state == 4 {
                return Ok(());
            }
            delay_us(500);
        }
        Err(Error::BusyTimeout)
    }
}

impl<W: BusWidth> Drop for Sdh<'_, W> {
    fn drop(&mut self) {
        SdhIrq::disable();
        pac::SDH.int_signal_en().write_value(IntStatus(0));
        pac::SDH.clock_timeout_rst().modify(|w| {
            w.set_sd_clk_en(false);
            w.set_int_clk_en(false);
        });
        pac::SDH.host_ctrl().modify(|w| w.set_sd_bus_power(false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdhci_clock_div_never_exceeds_target() {
        assert_eq!(sdhci_clock_div(48_000_000, 400_000), Some((60, 400_000)));
        assert_eq!(
            sdhci_clock_div(48_000_000, 24_000_000),
            Some((1, 24_000_000))
        );
        assert_eq!(
            sdhci_clock_div(48_000_000, 25_000_000),
            Some((1, 24_000_000))
        );
        assert_eq!(
            sdhci_clock_div(48_000_000, 48_000_000),
            Some((0, 48_000_000))
        );
        assert_eq!(sdhci_clock_div(48_000_000, 0), None);
        assert_eq!(sdhci_clock_div(48_000_000, 50_000_000), None);
    }

    #[test]
    fn decode_csd_v2_32gb_sdhc_card() {
        // Real 32 GB SDHC CSD v2.0 (CSD_STRUCTURE=1, C_SIZE=0x00EC3F = 60479 => 61,931,520 blocks).
        let csd = [0, 0x00EC3F << 8, 0, 1 << 22];
        assert_eq!(decode_csd_block_count(csd), (60_479 + 1) * 1024);
    }

    #[test]
    fn decode_csd_v1_2gb_sdsc_card() {
        // CSD v1.0: CSD_STRUCTURE=0, READ_BL_LEN=10 (1024 B), C_SIZE=3840, C_SIZE_MULT=7 (mult=512).
        let read_bl_len = 10u32;
        let c_size = 3840u32;
        let c_size_mult = 7u32;
        let csd = [
            0,
            ((c_size & 0x3FF) << 22) | (c_size_mult << 7),
            (read_bl_len << 8) | ((c_size >> 10) & 0x3),
            0,
        ];
        assert_eq!(decode_csd_block_count(csd), 3_933_184);
    }

    #[test]
    fn card_info_write_protect_and_lba_bounds() {
        let wp_card = CardInfo {
            rca: 0x59b4,
            high_capacity: true,
            block_count: 100,
            cid: [0; 4],
            csd: [0x800a_4020, 0, 0, 1 << 22], // real PERM_WRITE_PROTECT CSD[39:8]
            bus_width_4: true,
        };
        assert!(wp_card.is_write_protected());
        assert_eq!(wp_card.checked_block_address(99, 1), Ok(99));
        assert_eq!(wp_card.checked_block_address(99, 2), Err(Error::InvalidArg));
        assert_eq!(wp_card.checked_block_address(0, 0), Err(Error::InvalidArg));
    }
}
