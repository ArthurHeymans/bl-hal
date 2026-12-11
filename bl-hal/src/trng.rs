//! Hardware True Random Number Generator (`SEC_ENG` TRNG) driver for BL616/BL618.

use crate::Peri;
use crate::pac;
use crate::peripherals::SEC_ENG;

const TIMEOUT_SPINS: u32 = 2_000_000;

/// TRNG error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Hardware TRNG timed out waiting for completion.
    Timeout,
    /// Hardware TRNG health-test error bit was set.
    HealthTest,
}

/// BL616/BL618 hardware True Random Number Generator (`SEC_ENG` TRNG0).
pub struct Trng<'d> {
    _marker: core::marker::PhantomData<&'d mut SEC_ENG>,
}

impl<'d> Trng<'d> {
    /// Enable the security engine clock gate and initialize TRNG0.
    pub fn new(_peri: Peri<'d, SEC_ENG>) -> Self {
        Self::new_unchecked()
    }

    pub(crate) fn new_unchecked() -> Self {
        critical_section::with(|_| {
            pac::GLB.cgen_cfg1().modify(|w| w.set_sec_eng(true));
        });
        pac::SEC_ENG
            .se_trng_0_ctrl_0()
            .modify(|w| w.set_en(true));
        Self {
            _marker: core::marker::PhantomData,
        }
    }

    fn wait_idle() -> Result<(), Error> {
        // 4-cycle gap after trigger before BUSY asserts (per bflb_sec_trng.c).
        for _ in 0..4 {
            core::hint::spin_loop();
        }
        let regs = pac::SEC_ENG;
        for _ in 0..TIMEOUT_SPINS {
            let ctrl = regs.se_trng_0_ctrl_0().read();
            if !ctrl.busy() {
                if ctrl.ht_error() {
                    return Err(Error::HealthTest);
                }
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(Error::Timeout)
    }

    /// Generate one 256-bit (32-byte) hardware entropy block.
    pub fn read_block(&mut self, out: &mut [u8; 32]) -> Result<(), Error> {
        let regs = pac::SEC_ENG;
        regs.se_trng_0_ctrl_0().modify(|w| {
            w.set_en(true);
            w.set_int_clr_1t(true);
        });
        Self::wait_idle()?;

        regs.se_trng_0_ctrl_0().modify(|w| {
            w.set_int_clr_1t(true);
            w.set_trig_1t(true);
        });
        Self::wait_idle()?;

        for i in 0..8 {
            let word = regs.se_trng_0_dout(i).read();
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_le_bytes());
        }
        // Match bouffalo_sdk bflb_sec_trng.c tail: explicitly clear trig_1t, pulse dout_clr_1t,
        // disable TRNG, and pulse int_clr_1t so latched bits never leak into the next read.
        regs.se_trng_0_ctrl_0().modify(|w| w.set_trig_1t(false));
        regs.se_trng_0_ctrl_0().modify(|w| w.set_dout_clr_1t(true));
        regs.se_trng_0_ctrl_0().modify(|w| w.set_dout_clr_1t(false));
        regs.se_trng_0_ctrl_0().modify(|w| w.set_en(false));
        regs.se_trng_0_ctrl_0().modify(|w| w.set_int_clr_1t(true));
        regs.se_trng_0_ctrl_0().modify(|w| w.set_int_clr_1t(false));
        Ok(())
    }

    /// Fill `dest` with hardware-generated random bytes.
    pub fn fill_bytes(&mut self, mut dest: &mut [u8]) -> Result<(), Error> {
        let mut block = [0u8; 32];
        while !dest.is_empty() {
            self.read_block(&mut block)?;
            let n = dest.len().min(block.len());
            dest[..n].copy_from_slice(&block[..n]);
            dest = &mut dest[n..];
        }
        Ok(())
    }

    /// Generate a random `u32`.
    pub fn next_u32(&mut self) -> Result<u32, Error> {
        let mut buf = [0u8; 4];
        self.fill_bytes(&mut buf)?;
        Ok(u32::from_le_bytes(buf))
    }

    /// Generate a random `u64`.
    pub fn next_u64(&mut self) -> Result<u64, Error> {
        let mut buf = [0u8; 8];
        self.fill_bytes(&mut buf)?;
        Ok(u64::from_le_bytes(buf))
    }
}

impl rand_core::RngCore for Trng<'_> {
    fn next_u32(&mut self) -> u32 {
        Trng::next_u32(self).expect("TRNG hardware failure")
    }

    fn next_u64(&mut self) -> u64 {
        Trng::next_u64(self).expect("TRNG hardware failure")
    }

    fn fill_bytes(&mut self, dest: &mut [u8]) {
        Trng::fill_bytes(self, dest).expect("TRNG hardware failure");
    }

    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
        Trng::fill_bytes(self, dest).map_err(|_| {
            // Non-zero custom error code per rand_core convention.
            core::num::NonZeroU32::new(rand_core::Error::CUSTOM_START)
                .unwrap()
                .into()
        })
    }
}

impl rand_core::CryptoRng for Trng<'_> {}
