//! I2C controller driver (blocking `embedded-hal` 1.0 `I2c`) for BL616/BL618 I2C v2.

use embedded_hal::i2c::{
    ErrorKind, ErrorType, I2c as I2cTrait, NoAcknowledgeSource, Operation, SevenBitAddress,
};

use crate::gpio::{self, PadDirection, Pin, Pull};
use crate::pac;
use crate::pac::glb::vals::GpioFunc;
use crate::{Peri, PeripheralType};

const MAX_PACKET_LEN: usize = 256;
const MAX_SUBADDR_LEN: usize = 4;

/// I2C bus configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// Target SCL frequency in Hz (typically 100_000 or 400_000).
    pub frequency: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self { frequency: 100_000 }
    }
}

/// I2C configuration error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    FrequencyOutOfRange,
}

/// I2C runtime error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Nack,
    ArbitrationLoss,
    FifoError,
    Timeout,
    PacketTooLarge,
    UnsupportedTransaction,
}

impl embedded_hal::i2c::Error for Error {
    fn kind(&self) -> ErrorKind {
        match self {
            Self::Nack => ErrorKind::NoAcknowledge(NoAcknowledgeSource::Unknown),
            Self::ArbitrationLoss => ErrorKind::ArbitrationLoss,
            Self::FifoError
            | Self::Timeout
            | Self::PacketTooLarge
            | Self::UnsupportedTransaction => ErrorKind::Other,
        }
    }
}

pub(crate) trait SealedInstance {
    fn regs() -> pac::i2c::I2c;
    fn gpio_func() -> GpioFunc;
    fn enable_gate();
}

/// Sealed trait implemented by I2C peripheral singletons (`I2C0`, `I2C1`).
#[allow(private_bounds)]
pub trait Instance: PeripheralType + SealedInstance + 'static {}

/// Marker trait for pins that can serve as I2C SCL (`pin % 2 == 0`).
pub trait SclPin: Pin {}
/// Marker trait for pins that can serve as I2C SDA (`pin % 2 == 1`).
pub trait SdaPin: Pin {}

struct TimingRegs {
    d0: u8,
    d1: u8,
    d2: u8,
    d3: u8,
    s1: u8,
    s2: u8,
}

/// Validate and compute I2C 4-phase timing registers matching `bouffalo_sdk` `bflb_i2c_set_frequence`.
fn compute_timing(pclk_hz: u32, freq_hz: u32) -> Result<TimingRegs, ConfigError> {
    if freq_hz == 0 || freq_hz > 1_000_000 {
        return Err(ConfigError::FrequencyOutOfRange);
    }
    let phase = ((pclk_hz + freq_hz / 2) / freq_hz) as i32;
    let (ph0, ph1, ph2, ph3) = if freq_hz <= 100_000 {
        let p0 = (phase + 2) / 4;
        let p1 = p0;
        let p2 = phase / 2 - p0;
        let p3 = phase - p0 - p1 - p2;
        (p0, p1, p2, p3)
    } else {
        let p0 = (phase + 2) / 3;
        let p1 = (phase + 3) / 6;
        let p2 = (phase + 1) / 3 - p1;
        let p3 = phase - p0 - p1 - p2;
        (p0, p1, p2, p3)
    };

    // deg_en=true, deg_cnt=0, scl_sync_en=true => bias = (0 + 1) + 3 = 4.
    const BIAS: i32 = 4;
    if !(1..=256).contains(&ph0)
        || !(BIAS + 2..=256).contains(&ph1)
        || !(1..=256).contains(&ph2)
        || !(1..=256).contains(&ph3)
    {
        return Err(ConfigError::FrequencyOutOfRange);
    }

    let d0 = (ph0 - 1) as u8;
    let d1 = (ph1 - BIAS - 1) as u8;
    let d2 = (ph2 - 1) as u8;
    let d3 = (ph3 - 1) as u8;
    let s1 = (ph0 + ph3 - 1).min(255) as u8;
    let s2 = (ph1 + ph2 - 1).min(255) as u8;

    Ok(TimingRegs {
        d0,
        d1,
        d2,
        d3,
        s1,
        s2,
    })
}

fn ensure_shared_i2c_clock() {
    critical_section::with(|_| {
        if !pac::GLB.i2c_cfg0().read().clk_en() {
            pac::GLB.i2c_cfg0().modify(|w| {
                w.set_clk_sel(true); // XCLK
                w.set_clk_div(0);
            });
            pac::GLB.i2c_cfg0().modify(|w| w.set_clk_en(true));
        }
    });
}

struct Deadline {
    #[cfg(feature = "time-driver-mtime")]
    end_ticks: u64,
    #[cfg(not(feature = "time-driver-mtime"))]
    remaining_spins: u32,
}

impl Deadline {
    fn ms(ms: u64) -> Self {
        #[cfg(feature = "time-driver-mtime")]
        {
            let ticks = ms * (embassy_time_driver::TICK_HZ / 1000);
            Self {
                end_ticks: embassy_time_driver::now().saturating_add(ticks),
            }
        }
        #[cfg(not(feature = "time-driver-mtime"))]
        {
            Self {
                remaining_spins: (ms as u32).saturating_mul(20_000),
            }
        }
    }

    fn expired(&mut self) -> bool {
        #[cfg(feature = "time-driver-mtime")]
        {
            embassy_time_driver::now() >= self.end_ticks
        }
        #[cfg(not(feature = "time-driver-mtime"))]
        {
            if self.remaining_spins == 0 {
                true
            } else {
                self.remaining_spins -= 1;
                false
            }
        }
    }
}

/// Hardware-supported I2C transaction shapes validated before touching the bus.
enum TransactionPlan {
    /// One or more coalesced `Operation::Write` buffers (1..=256 bytes total).
    Write { total_len: usize },
    /// One or more coalesced `Operation::Read` buffers (1..=256 bytes total).
    Read { total_len: usize },
    /// Coalesced `Write` (1..=4 bytes) followed by coalesced `Read` (1..=256 bytes)
    /// using the hardware sub-address engine (emits a repeated START).
    WriteRead {
        sub_addr: u32,
        sub_len: u8,
        read_len: usize,
    },
}

fn plan_transaction(operations: &[Operation<'_>]) -> Result<TransactionPlan, Error> {
    if operations.is_empty() {
        return Err(Error::UnsupportedTransaction);
    }

    let mut write_len = 0usize;
    let mut read_len = 0usize;
    let mut seen_read = false;
    let mut sub_bytes = [0u8; MAX_SUBADDR_LEN];

    for op in operations {
        match op {
            Operation::Write(buf) => {
                if buf.is_empty() {
                    return Err(Error::UnsupportedTransaction);
                }
                if seen_read {
                    return Err(Error::UnsupportedTransaction);
                }
                for &b in *buf {
                    if write_len < MAX_SUBADDR_LEN {
                        sub_bytes[write_len] = b;
                    }
                    write_len += 1;
                }
                if write_len > MAX_PACKET_LEN {
                    return Err(Error::PacketTooLarge);
                }
            }
            Operation::Read(buf) => {
                if buf.is_empty() {
                    return Err(Error::UnsupportedTransaction);
                }
                seen_read = true;
                read_len += buf.len();
                if read_len > MAX_PACKET_LEN {
                    return Err(Error::PacketTooLarge);
                }
            }
        }
    }

    match (write_len, read_len) {
        (w, 0) if w > 0 => Ok(TransactionPlan::Write { total_len: w }),
        (0, r) if r > 0 => Ok(TransactionPlan::Read { total_len: r }),
        (w, r) if w <= MAX_SUBADDR_LEN && r > 0 => Ok(TransactionPlan::WriteRead {
            sub_addr: u32::from_le_bytes(sub_bytes),
            sub_len: w as u8,
            read_len: r,
        }),
        _ => Err(Error::UnsupportedTransaction),
    }
}

/// Blocking I2C master driver.
pub struct I2c<'d, T: Instance> {
    _peri: Peri<'d, T>,
}

impl<'d, T: Instance> I2c<'d, T> {
    /// Create a blocking I2C master driver.
    pub fn new_blocking<SCL: SclPin, SDA: SdaPin>(
        peri: Peri<'d, T>,
        scl: Peri<'d, SCL>,
        sda: Peri<'d, SDA>,
        config: Config,
    ) -> Result<Self, ConfigError> {
        let pclk_hz = crate::clocks::clocks().xclk_hz;
        let timing = compute_timing(pclk_hz, config.frequency)?;

        gpio::configure_pad(
            scl.pin_number(),
            T::gpio_func(),
            Pull::Up,
            PadDirection::Alternate,
        );
        gpio::configure_pad(
            sda.pin_number(),
            T::gpio_func(),
            Pull::Up,
            PadDirection::Alternate,
        );

        ensure_shared_i2c_clock();
        T::enable_gate();

        let regs = T::regs();
        regs.config().write(|w| {
            w.set_m_en(false);
            w.set_ten_bit_addr(false);
            w.set_scl_sync_en(true);
            w.set_sub_addr_en(false);
            w.set_deg_en(true);
            w.set_deg_cnt(0);
        });

        regs.prd_data().write(|w| {
            w.set_ph_0(timing.d0);
            w.set_ph_1(timing.d1);
            w.set_ph_2(timing.d2);
            w.set_ph_3(timing.d3);
        });
        regs.prd_start().write(|w| {
            w.set_ph_0(timing.d0);
            w.set_ph_1(timing.s1);
            w.set_ph_2(timing.s2);
            w.set_ph_3(timing.d3);
        });
        regs.prd_stop().write(|w| {
            w.set_ph_0(timing.d0);
            w.set_ph_1(timing.s2);
            w.set_ph_2(timing.d0);
            w.set_ph_3(timing.d3);
        });

        // Enable status flags (bits 24..29), mask hardware IRQs (bits 8..13), clear latched flags.
        regs.int_sts().write(|w| {
            w.set_end_mask(true);
            w.set_txf_mask(true);
            w.set_rxf_mask(true);
            w.set_nack_mask(true);
            w.set_arb_mask(true);
            w.set_fer_mask(true);
            w.set_end_clr(true);
            w.set_nack_clr(true);
            w.set_arb_clr(true);
            w.set_end_en(true);
            w.set_txf_en(true);
            w.set_rxf_en(true);
            w.set_nack_en(true);
            w.set_arb_en(true);
            w.set_fer_en(true);
        });

        Ok(Self { _peri: peri })
    }

    fn clear_interrupts(regs: pac::i2c::I2c) {
        regs.int_sts().modify(|w| {
            w.set_end_clr(true);
            w.set_nack_clr(true);
            w.set_arb_clr(true);
        });
    }

    fn stop_and_recover(regs: pac::i2c::I2c) {
        // Give the controller a short window to finish emitting STOP before disabling m_en.
        let mut deadline = Deadline::ms(10);
        while !regs.int_sts().read().end() && !deadline.expired() {
            core::hint::spin_loop();
        }
        regs.config().modify(|w| w.set_m_en(false));
        if regs.bus_busy().read().busy() {
            regs.bus_busy().modify(|w| w.set_clr(true));
        }
        Self::clear_interrupts(regs);
    }

    fn prepare_packet(
        regs: pac::i2c::I2c,
        addr: u8,
        is_read: bool,
        len: usize,
        sub_addr: Option<(u32, u8)>,
    ) {
        regs.config().modify(|w| w.set_m_en(false));
        regs.fifo_config_0().modify(|w| {
            w.set_tx_fifo_clr(true);
            w.set_rx_fifo_clr(true);
        });
        Self::clear_interrupts(regs);
        if let Some((sub, sub_len)) = sub_addr {
            regs.sub_addr().write_value(sub);
            regs.config().modify(|w| {
                w.set_pkt_dir(is_read);
                w.set_slv_addr(u16::from(addr));
                w.set_pkt_len((len - 1) as u8);
                w.set_sub_addr_en(true);
                w.set_sub_addr_bc(sub_len - 1);
            });
        } else {
            regs.config().modify(|w| {
                w.set_pkt_dir(is_read);
                w.set_slv_addr(u16::from(addr));
                w.set_pkt_len((len - 1) as u8);
                w.set_sub_addr_en(false);
            });
        }
    }

    fn check_errors(regs: pac::i2c::I2c) -> Result<(), Error> {
        let sts = regs.int_sts().read();
        if sts.arb() {
            Self::stop_and_recover(regs);
            return Err(Error::ArbitrationLoss);
        }
        if sts.nack() {
            Self::stop_and_recover(regs);
            return Err(Error::Nack);
        }
        if sts.fer() {
            Self::stop_and_recover(regs);
            return Err(Error::FifoError);
        }
        Ok(())
    }

    fn wait_end(regs: pac::i2c::I2c) -> Result<(), Error> {
        let mut deadline = Deadline::ms(100);
        loop {
            Self::check_errors(regs)?;
            if regs.int_sts().read().end() {
                break;
            }
            if deadline.expired() {
                Self::stop_and_recover(regs);
                return Err(Error::Timeout);
            }
            core::hint::spin_loop();
        }
        regs.config().modify(|w| w.set_m_en(false));
        Self::clear_interrupts(regs);
        Ok(())
    }

    fn execute_write(
        regs: pac::i2c::I2c,
        addr: u8,
        total_len: usize,
        operations: &[Operation<'_>],
    ) -> Result<(), Error> {
        Self::prepare_packet(regs, addr, false, total_len, None);
        let mut started = false;
        let mut word = 0u32;
        let mut byte_in_word = 0usize;

        for op in operations {
            if let Operation::Write(bytes) = op {
                for &b in *bytes {
                    word |= u32::from(b) << (byte_in_word * 8);
                    byte_in_word += 1;
                    if byte_in_word == 4 {
                        Self::push_tx_word(regs, word, &mut started)?;
                        word = 0;
                        byte_in_word = 0;
                    }
                }
            }
        }
        if byte_in_word > 0 {
            Self::push_tx_word(regs, word, &mut started)?;
        }
        Self::wait_end(regs)
    }

    fn push_tx_word(regs: pac::i2c::I2c, word: u32, started: &mut bool) -> Result<(), Error> {
        let mut deadline = Deadline::ms(100);
        while regs.fifo_config_1().read().tx_fifo_cnt() == 0 {
            Self::check_errors(regs)?;
            if deadline.expired() {
                Self::stop_and_recover(regs);
                return Err(Error::Timeout);
            }
            core::hint::spin_loop();
        }
        regs.fifo_wdata().write_value(word);
        if !*started {
            regs.config().modify(|w| w.set_m_en(true));
            *started = true;
        }
        Ok(())
    }

    fn execute_read(
        regs: pac::i2c::I2c,
        addr: u8,
        total_len: usize,
        sub_addr: Option<(u32, u8)>,
        operations: &mut [Operation<'_>],
    ) -> Result<(), Error> {
        Self::prepare_packet(regs, addr, true, total_len, sub_addr);
        regs.config().modify(|w| w.set_m_en(true));

        let mut word = 0u32;
        let mut remaining_in_word = 0usize;

        for op in operations {
            if let Operation::Read(buf) = op {
                for slot in buf.iter_mut() {
                    if remaining_in_word == 0 {
                        let mut deadline = Deadline::ms(100);
                        while regs.fifo_config_1().read().rx_fifo_cnt() == 0 {
                            Self::check_errors(regs)?;
                            if deadline.expired() {
                                Self::stop_and_recover(regs);
                                return Err(Error::Timeout);
                            }
                            core::hint::spin_loop();
                        }
                        word = regs.fifo_rdata().read();
                        remaining_in_word = 4;
                    }
                    *slot = word as u8;
                    word >>= 8;
                    remaining_in_word -= 1;
                }
            }
        }
        Self::wait_end(regs)
    }
}

impl<T: Instance> ErrorType for I2c<'_, T> {
    type Error = Error;
}

impl<T: Instance> I2cTrait<SevenBitAddress> for I2c<'_, T> {
    fn transaction(
        &mut self,
        address: SevenBitAddress,
        operations: &mut [Operation<'_>],
    ) -> Result<(), Self::Error> {
        let plan = plan_transaction(operations)?;
        let regs = T::regs();
        match plan {
            TransactionPlan::Write { total_len } => {
                Self::execute_write(regs, address, total_len, operations)
            }
            TransactionPlan::Read { total_len } => {
                Self::execute_read(regs, address, total_len, None, operations)
            }
            TransactionPlan::WriteRead {
                sub_addr,
                sub_len,
                read_len,
            } => Self::execute_read(
                regs,
                address,
                read_len,
                Some((sub_addr, sub_len)),
                operations,
            ),
        }
    }
}
