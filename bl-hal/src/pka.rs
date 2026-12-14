//! Hardware Public Key Accelerator (`SEC_ENG` `SE_PKA_0`, 256-bit NIST P-256) for BL616/BL618.
//!
//! `SE_PKA_0` modular multiplication/squaring/exponentiation operates in Montgomery form with
//! modulus `P` in register `0` and `PrimeN = (-P)^(-1) mod 2^256` implicitly read from register `1`.

use core::marker::PhantomData;

use crate::crypto::Error;
use crate::pac;
use crate::peripherals::SEC_ENG;

const TIMEOUT_SPINS: u32 = 4_000_000;

/// PKA register bank size selector for 256-bit (32-byte / 8-word) registers.
const REG_SIZE_32: u32 = 3;

// SE_PKA_0 instruction opcodes (bouffalo_sdk bflb_sec_pka.h)
const OP_MINV: u32 = 0x22;
const OP_MEXP: u32 = 0x23;
const OP_MSQR: u32 = 0x24;
const OP_MMUL: u32 = 0x25;
const OP_MSUB: u32 = 0x27;
const OP_MADD: u32 = 0x28;
const OP_MOVDAT: u32 = 0x32;
const OP_CFLIR_BUFFER: u32 = 0x38;
const OP_CTLIR_PLD: u32 = 0x39;

// 256-bit PKA register slots (REG_SIZE_32).
// R0 = P and R1 = PrimeN are fixed by SE_PKA_0 hardware convention (s2 = 0 reads R0 and R1).
const R_P: u8 = 0;
const R_PRIME_N: u8 = 1;
const R_R2: u8 = 2;
const R_ONE: u8 = 3;
const R_PX: u8 = 4;
const R_PY: u8 = 5;
const R_RX: u8 = 6;
const R_RY: u8 = 7;
const R_RZ: u8 = 8;
const R_T1: u8 = 9;
const R_T2: u8 = 10;
const R_T3: u8 = 11;
const R_T4: u8 = 12;
const R_T5: u8 = 13;
const R_T6: u8 = 14;
const R_C3: u8 = 15;
const R_C8: u8 = 16;
const R_B: u8 = 17;

/// NIST P-256 prime `p = 2^256 - 2^224 + 2^192 + 2^96 - 1` (big-endian bytes).
pub const P256_P_BE: [u8; 32] = [
    0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
];

/// Montgomery `PrimeN = (-p)^(-1) mod 2^256` (big-endian bytes).
const P256_PRIME_N_BE: [u8; 32] = [
    0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
];

/// Montgomery `R^2 mod p = 2^512 mod p` (big-endian bytes).
const P256_R2_BE: [u8; 32] = [
    0x00, 0x00, 0x00, 0x04, 0xFF, 0xFF, 0xFF, 0xFD, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFE,
    0xFF, 0xFF, 0xFF, 0xFB, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03,
];

/// Montgomery `1 * R mod p = 2^256 mod p` (big-endian bytes).
const P256_ONE_MONT_BE: [u8; 32] = [
    0x00, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFE, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
];

/// NIST P-256 curve order `n` (big-endian bytes).
pub const P256_N_BE: [u8; 32] = [
    0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    0xBC, 0xE6, 0xFA, 0xAD, 0xA7, 0x17, 0x9E, 0x84, 0xF3, 0xB9, 0xCA, 0xC2, 0xFC, 0x63, 0x25, 0x51,
];

/// Montgomery `(-n)^(-1) mod 2^256` for scalar arithmetic modulo P-256 order `n`.
const P256_N_PRIME_N_BE: [u8; 32] = [
    0x60, 0xD0, 0x66, 0x33, 0xA9, 0xD6, 0x28, 0x1C, 0x50, 0xFE, 0x77, 0xEC, 0xC5, 0x88, 0xC6, 0xF6,
    0x48, 0xC9, 0x44, 0x08, 0x7D, 0x74, 0xD2, 0xE4, 0xCC, 0xD1, 0xC8, 0xAA, 0xEE, 0x00, 0xBC, 0x4F,
];

/// Montgomery `R^2 mod n = 2^512 mod n` for scalar arithmetic modulo P-256 order `n`.
const P256_N_R2_BE: [u8; 32] = [
    0x66, 0xE1, 0x2D, 0x94, 0xF3, 0xD9, 0x56, 0x20, 0x28, 0x45, 0xB2, 0x39, 0x2B, 0x6B, 0xEC, 0x59,
    0x46, 0x99, 0x79, 0x9C, 0x49, 0xBD, 0x6F, 0xA6, 0x83, 0x24, 0x4C, 0x95, 0xBE, 0x79, 0xEE, 0xA2,
];

/// NIST P-256 curve parameter `b` (big-endian bytes).
const P256_B_BE: [u8; 32] = [
    0x5A, 0xC6, 0x35, 0xD8, 0xAA, 0x3A, 0x93, 0xE7, 0xB3, 0xEB, 0xBD, 0x55, 0x76, 0x98, 0x86, 0xBC,
    0x65, 0x1D, 0x06, 0xB0, 0xCC, 0x53, 0xB0, 0xF6, 0x3B, 0xCE, 0x3C, 0x3E, 0x27, 0xD2, 0x60, 0x4B,
];

/// NIST P-256 generator `Gx` (big-endian bytes).
pub const P256_GX_BE: [u8; 32] = [
    0x6B, 0x17, 0xD1, 0xF2, 0xE1, 0x2C, 0x42, 0x47, 0xF8, 0xBC, 0xE6, 0xE5, 0x63, 0xA4, 0x40, 0xF2,
    0x77, 0x03, 0x7D, 0x81, 0x2D, 0xEB, 0x33, 0xA0, 0xF4, 0xA1, 0x39, 0x45, 0xD8, 0x98, 0xC2, 0x96,
];

/// NIST P-256 generator `Gy` (big-endian bytes).
pub const P256_GY_BE: [u8; 32] = [
    0x4F, 0xE3, 0x42, 0xE2, 0xFE, 0x1A, 0x7F, 0x9B, 0x8E, 0xE7, 0xEB, 0x4A, 0x7C, 0x0F, 0x9E, 0x16,
    0x2B, 0xCE, 0x33, 0x57, 0x6B, 0x31, 0x5E, 0xCE, 0xCB, 0xB6, 0x40, 0x68, 0x37, 0xBF, 0x51, 0xF5,
];

/// `(p + 1) / 4` for P-256 modular square root (`p ≡ 3 (mod 4)`), big-endian bytes.
const P256_SQRT_EXP_BE: [u8; 32] = [
    0x3F, 0xFF, 0xFF, 0xFF, 0xC0, 0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

const ONE_BE: [u8; 32] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
];
const THREE_BE: [u8; 32] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3,
];
const EIGHT_BE: [u8; 32] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8,
];

/// Affine NIST P-256 point `(x_be, y_be)`.
pub type P256Affine = ([u8; 32], [u8; 32]);

/// Hardware Public Key Accelerator (`SEC_ENG` `SE_PKA_0`) handle.
pub struct Pka<'d> {
    _marker: PhantomData<&'d mut SEC_ENG>,
}

impl<'d> Pka<'d> {
    pub(crate) fn from_split() -> Self {
        critical_section::with(|_| {
            pac::GLB.cgen_cfg1().modify(|w| w.set_sec_eng(true));
        });
        Self {
            _marker: PhantomData,
        }
    }

    /// Clear PKA working registers synchronously and disable the PKA engine so no secret
    /// coordinates remain in the register file or command queue.
    fn scrub_regs(&mut self) {
        let zeros = [0u8; 32];
        for reg in [
            R_PX, R_PY, R_RX, R_RY, R_RZ, R_T1, R_T2, R_T3, R_T4, R_T5, R_T6,
        ] {
            self.write_be(reg, &zeros);
        }
        // Flush the PKA instruction queue synchronously before clearing `en`.
        let _ = self.movdat(R_T6, R_T6, true);
        pac::SEC_ENG
            .se_pka_0_ctrl_0()
            .write_value(pac::sec_eng::regs::SePkaCtrl0(0));
    }

    fn reset(&mut self) {
        let regs = pac::SEC_ENG;
        regs.se_pka_0_ctrl_0()
            .write_value(pac::sec_eng::regs::SePkaCtrl0(0));
        regs.se_pka_0_ctrl_0().write(|w| {
            w.set_en(true);
            w.set_endian(true); // Big-endian byte stream (matches bouffalo_sdk BigEndian_Enable)
        });
    }

    fn wait_and_clear(&mut self) -> Result<(), Error> {
        let regs = pac::SEC_ENG;
        for _ in 0..TIMEOUT_SPINS {
            if regs.se_pka_0_ctrl_0().read().int() {
                regs.se_pka_0_ctrl_0().modify(|w| w.set_int_clr_1t(true));
                regs.se_pka_0_ctrl_0().modify(|w| w.set_int_clr_1t(false));
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(Error::Timeout)
    }

    #[inline]
    fn write_pld_cfg(size_words: u32, reg_idx: u8, op: u32, last_op: bool) {
        let word = (u32::from(last_op) << 31)
            | (op << 24)
            | (REG_SIZE_32 << 20)
            | (u32::from(reg_idx) << 12)
            | (size_words & 0xFFF);
        pac::SEC_ENG.se_pka_0_rw().write_value(word);
    }

    #[inline]
    fn write_op_hdr(d: u8, s0: u8, op: u32, last_op: bool) {
        let word = (u32::from(last_op) << 31)
            | (op << 24)
            | (REG_SIZE_32 << 20)
            | (u32::from(d) << 12)
            | (REG_SIZE_32 << 8)
            | u32::from(s0);
        pac::SEC_ENG.se_pka_0_rw().write_value(word);
    }

    #[inline]
    fn write_op_s1_s2(s1: Option<u8>, s2: Option<u8>) {
        let mut word = 0u32;
        if let Some(r) = s1 {
            word |= (REG_SIZE_32 << 20) | (u32::from(r) << 12);
        }
        if let Some(r) = s2 {
            word |= (REG_SIZE_32 << 8) | u32::from(r);
        }
        pac::SEC_ENG.se_pka_0_rw().write_value(word);
    }

    fn write_be(&mut self, reg: u8, bytes: &[u8; 32]) {
        Self::write_pld_cfg(8, reg, OP_CTLIR_PLD, false);
        let rw = pac::SEC_ENG.se_pka_0_rw();
        for chunk in bytes.as_chunks::<4>().0 {
            rw.write_value(u32::from_le_bytes(*chunk));
        }
    }

    fn read_be(&mut self, reg: u8) -> Result<[u8; 32], Error> {
        Self::write_pld_cfg(8, reg, OP_CFLIR_BUFFER, true);
        pac::SEC_ENG.se_pka_0_rw().write_value(0);
        self.wait_and_clear()?;
        let mut out = [0u8; 32];
        let rw = pac::SEC_ENG.se_pka_0_rw();
        for chunk in out.as_chunks_mut::<4>().0 {
            *chunk = rw.read().to_le_bytes();
        }
        Ok(out)
    }

    fn madd(&mut self, d: u8, s0: u8, s1: u8, last: bool) -> Result<(), Error> {
        Self::write_op_hdr(d, s0, OP_MADD, last);
        Self::write_op_s1_s2(Some(s1), Some(R_P));
        if last {
            self.wait_and_clear()?;
        }
        Ok(())
    }

    fn msub(&mut self, d: u8, s0: u8, s1: u8, last: bool) -> Result<(), Error> {
        Self::write_op_hdr(d, s0, OP_MSUB, last);
        Self::write_op_s1_s2(Some(s1), Some(R_P));
        if last {
            self.wait_and_clear()?;
        }
        Ok(())
    }

    fn mmul(&mut self, d: u8, s0: u8, s1: u8, last: bool) -> Result<(), Error> {
        Self::write_op_hdr(d, s0, OP_MMUL, last);
        Self::write_op_s1_s2(Some(s1), Some(R_P));
        if last {
            self.wait_and_clear()?;
        }
        Ok(())
    }

    fn msqr(&mut self, d: u8, s0: u8, last: bool) -> Result<(), Error> {
        Self::write_op_hdr(d, s0, OP_MSQR, last);
        Self::write_op_s1_s2(None, Some(R_P));
        if last {
            self.wait_and_clear()?;
        }
        Ok(())
    }

    fn minv(&mut self, d: u8, s0: u8, last: bool) -> Result<(), Error> {
        Self::write_op_hdr(d, s0, OP_MINV, last);
        Self::write_op_s1_s2(None, Some(R_P));
        if last {
            self.wait_and_clear()?;
        }
        Ok(())
    }

    fn mexp(&mut self, d: u8, s0: u8, exp_reg: u8, last: bool) -> Result<(), Error> {
        Self::write_op_hdr(d, s0, OP_MEXP, last);
        Self::write_op_s1_s2(Some(exp_reg), Some(R_P));
        if last {
            self.wait_and_clear()?;
        }
        Ok(())
    }

    fn movdat(&mut self, d: u8, s0: u8, last: bool) -> Result<(), Error> {
        Self::write_op_hdr(d, s0, OP_MOVDAT, last);
        pac::SEC_ENG.se_pka_0_rw().write_value(0);
        if last {
            self.wait_and_clear()?;
        }
        Ok(())
    }

    fn init_p256_constants(&mut self) -> Result<(), Error> {
        self.reset();
        self.write_be(R_P, &P256_P_BE);
        self.write_be(R_PRIME_N, &P256_PRIME_N_BE);
        self.write_be(R_R2, &P256_R2_BE);
        self.write_be(R_ONE, &ONE_BE);
        self.write_be(R_C3, &THREE_BE);
        self.write_be(R_C8, &EIGHT_BE);
        self.write_be(R_B, &P256_B_BE);
        // Convert constants 3, 8, B into Montgomery domain.
        self.mmul(R_C3, R_C3, R_R2, true)?;
        self.mmul(R_C8, R_C8, R_R2, true)?;
        self.mmul(R_B, R_B, R_R2, true)?;
        Ok(())
    }

    /// Jacobian point doubling (`a = -3`, `dbl-2001-b`) in Montgomery domain on `(R_RX, R_RY, R_RZ)`.
    fn p256_double(&mut self) -> Result<(), Error> {
        self.msqr(R_T1, R_RZ, true)?; // delta = Z^2
        self.msqr(R_T2, R_RY, true)?; // gamma = Y^2
        self.mmul(R_T3, R_RX, R_T2, true)?; // beta = X * gamma
        self.msub(R_T4, R_RX, R_T1, true)?; // X - delta
        self.madd(R_T5, R_RX, R_T1, true)?; // X + delta

        self.mmul(R_T4, R_T4, R_T5, true)?; // (X-delta)(X+delta)
        self.mmul(R_T4, R_T4, R_C3, true)?; // alpha = 3*(X^2 - Z^4)
        self.msqr(R_T5, R_T4, true)?; // alpha^2
        self.mmul(R_T6, R_T3, R_C8, true)?; // 8*beta
        self.msub(R_T5, R_T5, R_T6, true)?; // T5 = X3

        self.madd(R_T6, R_RY, R_RZ, true)?; // Y + Z
        self.msqr(R_RZ, R_T6, true)?; // (Y+Z)^2
        self.msub(R_RZ, R_RZ, R_T2, true)?; // - gamma
        self.msub(R_RZ, R_RZ, R_T1, true)?; // RZ = Z3

        self.madd(R_T3, R_T3, R_T3, true)?; // 2*beta
        self.madd(R_T3, R_T3, R_T3, true)?; // 4*beta
        self.msub(R_T3, R_T3, R_T5, true)?; // 4*beta - X3
        self.mmul(R_T3, R_T4, R_T3, true)?; // alpha*(4*beta - X3)
        self.msqr(R_T2, R_T2, true)?; // gamma^2

        self.mmul(R_T2, R_T2, R_C8, true)?; // 8*gamma^2
        self.msub(R_RY, R_T3, R_T2, true)?; // RY = Y3
        self.movdat(R_RX, R_T5, true)?; // RX = X3
        Ok(())
    }

    /// Mixed Jacobian + Affine point addition in Montgomery domain (`Z2 = 1`).
    fn p256_add_affine(&mut self) -> Result<(), Error> {
        self.msqr(R_T1, R_RZ, true)?; // Z1Z1 = Z1^2
        self.mmul(R_T2, R_PX, R_T1, true)?; // U2 = X2 * Z1Z1
        self.mmul(R_T3, R_PY, R_RZ, true)?; // Y2 * Z1
        self.mmul(R_T3, R_T3, R_T1, true)?; // S2 = Y2 * Z1^3
        self.msub(R_T2, R_T2, R_RX, true)?; // H = U2 - X1

        self.msqr(R_T4, R_T2, true)?; // HH = H^2
        self.madd(R_T5, R_T4, R_T4, true)?; // 2*HH
        self.madd(R_T5, R_T5, R_T5, true)?; // I = 4*HH
        self.mmul(R_T4, R_T2, R_T5, true)?; // J = H * I
        self.msub(R_T3, R_T3, R_RY, true)?; // S2 - Y1

        self.madd(R_T3, R_T3, R_T3, true)?; // r = 2*(S2 - Y1)
        self.mmul(R_T6, R_RX, R_T5, true)?; // V = X1 * I
        self.msqr(R_RX, R_T3, true)?; // r^2
        self.msub(R_RX, R_RX, R_T4, true)?; // r^2 - J
        self.msub(R_RX, R_RX, R_T6, true)?; // - V
        self.msub(R_RX, R_RX, R_T6, true)?; // RX = X3

        self.msub(R_T6, R_T6, R_RX, true)?; // V - X3
        self.mmul(R_T6, R_T3, R_T6, true)?; // r*(V - X3)
        self.mmul(R_T4, R_RY, R_T4, true)?; // Y1 * J
        self.madd(R_T4, R_T4, R_T4, true)?; // 2*Y1*J
        self.msub(R_RY, R_T6, R_T4, true)?; // RY = Y3

        self.madd(R_RZ, R_RZ, R_T2, true)?; // Z1 + H
        self.msqr(R_RZ, R_RZ, true)?; // (Z1 + H)^2
        self.msub(R_RZ, R_RZ, R_T1, true)?; // - Z1Z1
        self.msqr(R_T2, R_T2, true)?; // HH
        self.msub(R_RZ, R_RZ, R_T2, true)?; // RZ = Z3
        Ok(())
    }

    /// Check whether affine `(x, y)` lies on NIST P-256 (`y^2 == x^3 - 3x + b mod p`).
    /// Leaves `(R_PX, R_PY)` loaded in Montgomery form on return.
    pub fn p256_is_on_curve(&mut self, x: &[u8; 32], y: &[u8; 32]) -> Result<bool, Error> {
        if !ct_lt_be(x, &P256_P_BE) || !ct_lt_be(y, &P256_P_BE) {
            return Ok(false);
        }
        self.init_p256_constants()?;
        self.write_be(R_PX, x);
        self.write_be(R_PY, y);
        self.mmul(R_PX, R_PX, R_R2, true)?;
        self.mmul(R_PY, R_PY, R_R2, true)?;
        // lhs = y^2 (Montgomery)
        self.msqr(R_T1, R_PY, true)?;
        // rhs = x^3 - 3x + b (Montgomery)
        self.msqr(R_T2, R_PX, true)?;
        self.mmul(R_T4, R_T2, R_PX, true)?;
        self.mmul(R_T3, R_PX, R_C3, true)?;
        self.msub(R_T5, R_T4, R_T3, true)?;
        self.madd(R_T6, R_T5, R_B, true)?;
        let lhs = self.read_be(R_T1)?;
        let rhs = self.read_be(R_T6)?;
        Ok(ct_eq_32(&lhs, &rhs) != 0)
    }

    /// Constant-time modular square root of `x^3 - 3x + b mod p` via hardware `MEXP`.
    ///
    /// Always runs the full hardware sequence regardless of whether `x^3 - 3x + b` is a
    /// quadratic residue. Returns `(is_qr, y_be)` where `is_qr` is `1` if `y^2 == rhs (mod p)`
    /// and `0` otherwise.
    pub fn p256_rhs_sqrt_ct(&mut self, x_be: &[u8; 32]) -> Result<(u8, [u8; 32]), Error> {
        let in_range = u8::from(ct_lt_be(x_be, &P256_P_BE));
        let res = (|| {
            self.init_p256_constants()?;
            self.write_be(R_PX, x_be);
            self.mmul(R_PX, R_PX, R_R2, true)?;
            self.write_be(R_T4, &P256_SQRT_EXP_BE);
            // T6 = x^3 - 3x + b (Montgomery)
            self.msqr(R_T2, R_PX, true)?;
            self.mmul(R_T5, R_T2, R_PX, true)?;
            self.mmul(R_T3, R_PX, R_C3, true)?;
            self.msub(R_T5, R_T5, R_T3, true)?;
            self.madd(R_T6, R_T5, R_B, true)?;
            // T1 = T6^((p+1)/4) mod p (Montgomery)
            self.mexp(R_T1, R_T6, R_T4, true)?;
            // Verify T1^2 == T6 mod p
            self.msqr(R_T3, R_T1, true)?;
            let rhs = self.read_be(R_T6)?;
            let check = self.read_be(R_T3)?;
            // Always convert T1 out of Montgomery domain so timing does not depend on residue.
            self.mmul(R_T2, R_T1, R_ONE, true)?;
            let y = self.read_be(R_T2)?;
            let is_qr = in_range & ct_eq_32(&rhs, &check);
            Ok((is_qr, y))
        })();
        self.scrub_regs();
        res
    }

    /// Compute `y = sqrt(x^3 - 3x + b) mod p` on NIST P-256 via hardware `MEXP`.
    /// Returns `Ok(Some(y_be))` if `x^3 - 3x + b` is a quadratic residue, or `Ok(None)` otherwise.
    pub fn p256_rhs_sqrt(&mut self, x_be: &[u8; 32]) -> Result<Option<[u8; 32]>, Error> {
        let (is_qr, y) = self.p256_rhs_sqrt_ct(x_be)?;
        if is_qr != 0 { Ok(Some(y)) } else { Ok(None) }
    }

    /// Constant-time `k * (px, py)` on NIST P-256 using `SE_PKA_0` hardware Jacobian arithmetic.
    ///
    /// Runs a fixed 256-iteration double-and-add-always loop with constant-time selection so
    /// execution time is independent of the secret scalar's bit length and Hamming weight.
    /// Returns `Err(Error::InvalidLength)` if `scalar == 0 || scalar >= n` or `(px, py)` is not on
    /// the curve.
    pub fn p256_point_mul(
        &mut self,
        scalar_be: &[u8; 32],
        px_be: &[u8; 32],
        py_be: &[u8; 32],
    ) -> Result<([u8; 32], [u8; 32]), Error> {
        if !ct_is_valid_p256_scalar(scalar_be) {
            return Err(Error::InvalidLength);
        }
        let res = (|| {
            if !self.p256_is_on_curve(px_be, py_be)? {
                return Err(Error::InvalidLength);
            }

            // `p256_is_on_curve` loaded Montgomery-form (R_PX, R_PY).
            let mut px_mont = self.read_be(R_PX)?;
            let mut py_mont = self.read_be(R_PY)?;
            let mut cur_x = px_mont;
            let mut cur_y = py_mont;
            let mut cur_z = P256_ONE_MONT_BE;

            self.write_be(R_RX, &cur_x);
            self.write_be(R_RY, &cur_y);
            self.write_be(R_RZ, &cur_z);

            let mut seen_one = 0u8;
            for &byte in scalar_be {
                for bit in (0..8).rev() {
                    let b = (byte >> bit) & 1;

                    // D = 2 * R
                    self.p256_double()?;
                    let mut dx = self.read_be(R_RX)?;
                    let mut dy = self.read_be(R_RY)?;
                    let mut dz = self.read_be(R_RZ)?;

                    // A = D + P (always executed)
                    self.p256_add_affine()?;
                    let mut ax = self.read_be(R_RX)?;
                    let mut ay = self.read_be(R_RY)?;
                    let mut az = self.read_be(R_RZ)?;

                    // Constant-time select:
                    //   seen_one == 0 -> keep (px_mont, py_mont, 1_mont)
                    //   seen_one == 1 && b == 0 -> D
                    //   seen_one == 1 && b == 1 -> A
                    let mut da_x = ct_select_32(b, &ax, &dx);
                    let mut da_y = ct_select_32(b, &ay, &dy);
                    let mut da_z = ct_select_32(b, &az, &dz);

                    cur_x = ct_select_32(seen_one, &da_x, &px_mont);
                    cur_y = ct_select_32(seen_one, &da_y, &py_mont);
                    cur_z = ct_select_32(seen_one, &da_z, &P256_ONE_MONT_BE);

                    self.write_be(R_RX, &cur_x);
                    self.write_be(R_RY, &cur_y);
                    self.write_be(R_RZ, &cur_z);

                    seen_one |= b;

                    crate::crypto::scrub_bytes(&mut dx);
                    crate::crypto::scrub_bytes(&mut dy);
                    crate::crypto::scrub_bytes(&mut dz);
                    crate::crypto::scrub_bytes(&mut ax);
                    crate::crypto::scrub_bytes(&mut ay);
                    crate::crypto::scrub_bytes(&mut az);
                    crate::crypto::scrub_bytes(&mut da_x);
                    crate::crypto::scrub_bytes(&mut da_y);
                    crate::crypto::scrub_bytes(&mut da_z);
                }
            }

            crate::crypto::scrub_bytes(&mut px_mont);
            crate::crypto::scrub_bytes(&mut py_mont);
            crate::crypto::scrub_bytes(&mut cur_x);
            crate::crypto::scrub_bytes(&mut cur_y);
            crate::crypto::scrub_bytes(&mut cur_z);

            // Convert Jacobian (R_RX, R_RY, R_RZ) -> affine (x, y) in Montgomery domain
            // (SE_PKA_0 MINV operates directly in Montgomery form, matching ecp_normalize_swst).
            self.minv(R_T1, R_RZ, true)?;
            self.msqr(R_T2, R_T1, true)?;
            self.mmul(R_T3, R_T2, R_T1, true)?;
            self.mmul(R_RX, R_RX, R_T2, true)?;
            self.mmul(R_RY, R_RY, R_T3, true)?;
            // Convert affine (X_mont, Y_mont) out of Montgomery domain.
            self.mmul(R_T1, R_RX, R_ONE, true)?;
            self.mmul(R_T2, R_RY, R_ONE, true)?;

            Ok((self.read_be(R_T1)?, self.read_be(R_T2)?))
        })();
        self.scrub_regs();
        res
    }

    /// Compute the NIST P-256 public key `k * G`.
    pub fn p256_public_key(&mut self, scalar_be: &[u8; 32]) -> Result<([u8; 32], [u8; 32]), Error> {
        self.p256_point_mul(scalar_be, &P256_GX_BE, &P256_GY_BE)
    }

    /// Compute the NIST P-256 ECDH shared secret (X coordinate of `k * peer`).
    pub fn p256_shared_secret(
        &mut self,
        scalar_be: &[u8; 32],
        peer_x_be: &[u8; 32],
        peer_y_be: &[u8; 32],
    ) -> Result<[u8; 32], Error> {
        let (x, mut y) = self.p256_point_mul(scalar_be, peer_x_be, peer_y_be)?;
        crate::crypto::scrub_bytes(&mut y);
        Ok(x)
    }

    /// Add two affine NIST P-256 points `P + Q` on `SE_PKA_0`.
    /// Returns `Ok(None)` if `P + Q = O` (point at infinity), `Err(Error::InvalidLength)` if
    /// either coordinate is out of range.
    pub fn p256_point_add(
        &mut self,
        px_be: &[u8; 32],
        py_be: &[u8; 32],
        qx_be: &[u8; 32],
        qy_be: &[u8; 32],
    ) -> Result<Option<P256Affine>, Error> {
        if !ct_lt_be(px_be, &P256_P_BE)
            || !ct_lt_be(py_be, &P256_P_BE)
            || !ct_lt_be(qx_be, &P256_P_BE)
            || !ct_lt_be(qy_be, &P256_P_BE)
        {
            return Err(Error::InvalidLength);
        }
        if px_be == qx_be {
            if py_be != qy_be {
                // P == -Q -> point at infinity
                return Ok(None);
            }
            // P == Q -> point doubling via Jacobian double
            self.init_p256_constants()?;
            let res = (|| -> Result<Option<P256Affine>, Error> {
                self.write_be(R_T1, px_be);
                self.write_be(R_T2, py_be);
                self.mmul(R_RX, R_T1, R_R2, true)?;
                self.mmul(R_RY, R_T2, R_R2, true)?;
                self.write_be(R_RZ, &P256_ONE_MONT_BE);
                self.p256_double()?;
                self.minv(R_T1, R_RZ, true)?;
                self.msqr(R_T2, R_T1, true)?;
                self.mmul(R_T3, R_T2, R_T1, true)?;
                self.mmul(R_RX, R_RX, R_T2, true)?;
                self.mmul(R_RY, R_RY, R_T3, true)?;
                self.mmul(R_T1, R_RX, R_ONE, true)?;
                self.mmul(R_T2, R_RY, R_ONE, true)?;
                Ok(Some((self.read_be(R_T1)?, self.read_be(R_T2)?)))
            })();
            self.scrub_regs();
            return res;
        }

        self.init_p256_constants()?;
        let res = (|| -> Result<Option<P256Affine>, Error> {
            self.write_be(R_T1, px_be);
            self.write_be(R_T2, py_be);
            self.mmul(R_RX, R_T1, R_R2, true)?;
            self.mmul(R_RY, R_T2, R_R2, true)?;
            self.write_be(R_RZ, &P256_ONE_MONT_BE);
            self.write_be(R_T1, qx_be);
            self.write_be(R_T2, qy_be);
            self.mmul(R_PX, R_T1, R_R2, true)?;
            self.mmul(R_PY, R_T2, R_R2, true)?;
            self.p256_add_affine()?;
            self.minv(R_T1, R_RZ, true)?;
            self.msqr(R_T2, R_T1, true)?;
            self.mmul(R_T3, R_T2, R_T1, true)?;
            self.mmul(R_RX, R_RX, R_T2, true)?;
            self.mmul(R_RY, R_RY, R_T3, true)?;
            self.mmul(R_T1, R_RX, R_ONE, true)?;
            self.mmul(R_T2, R_RY, R_ONE, true)?;
            Ok(Some((self.read_be(R_T1)?, self.read_be(R_T2)?)))
        })();
        self.scrub_regs();
        res
    }

    /// Compute ECDSA verification scalars `(u1 = z * s^-1 mod n, u2 = r * s^-1 mod n)` on `SE_PKA_0`.
    fn p256_ecdsa_u1_u2(
        &mut self,
        digest_be: &[u8; 32],
        r_be: &[u8; 32],
        s_be: &[u8; 32],
    ) -> Result<([u8; 32], [u8; 32]), Error> {
        let z = reduce_mod_n(digest_be);
        self.reset();
        let res = (|| -> Result<([u8; 32], [u8; 32]), Error> {
            let mut one = [0u8; 32];
            one[31] = 1;
            self.write_be(R_P, &P256_N_BE);
            self.write_be(R_PRIME_N, &P256_N_PRIME_N_BE);
            self.write_be(R_R2, &P256_N_R2_BE);
            self.write_be(R_ONE, &one);

            self.write_be(R_T1, s_be);
            self.mmul(R_T2, R_T1, R_R2, true)?; // s_mont
            self.minv(R_T3, R_T2, true)?; // s^-1_mont

            self.write_be(R_T1, &z);
            self.mmul(R_T2, R_T1, R_R2, true)?; // z_mont
            self.mmul(R_T4, R_T2, R_T3, true)?; // u1_mont
            self.mmul(R_T5, R_T4, R_ONE, true)?; // u1
            let u1 = self.read_be(R_T5)?;

            self.write_be(R_T1, r_be);
            self.mmul(R_T2, R_T1, R_R2, true)?; // r_mont
            self.mmul(R_T4, R_T2, R_T3, true)?; // u2_mont
            self.mmul(R_T5, R_T4, R_ONE, true)?; // u2
            let u2 = self.read_be(R_T5)?;

            Ok((u1, u2))
        })();
        self.scrub_regs();
        res
    }

    /// Verify a NIST P-256 ECDSA signature `(r, s)` over `digest` against public key `(qx, qy)`
    /// using `SE_PKA_0`.
    ///
    /// Returns `Err(Error::InvalidLength)` if `(qx, qy)` is not a valid P-256 curve point,
    /// `Ok(true)` if the signature is valid (accepting both low-S and high-S), and `Ok(false)`
    /// otherwise.
    pub fn p256_ecdsa_verify(
        &mut self,
        qx_be: &[u8; 32],
        qy_be: &[u8; 32],
        digest_be: &[u8; 32],
        r_be: &[u8; 32],
        s_be: &[u8; 32],
    ) -> Result<bool, Error> {
        if !ct_lt_be(qx_be, &P256_P_BE) || !ct_lt_be(qy_be, &P256_P_BE) {
            return Err(Error::InvalidLength);
        }
        // Validate Q is on curve even when r/s are invalid (per embassy-crypto contract).
        let (has_sqrt, y_cand) = self.p256_rhs_sqrt_ct(qx_be)?;
        if has_sqrt == 0 {
            return Err(Error::InvalidLength);
        }
        let neg_y = sub_be(&P256_P_BE, &y_cand);
        if qy_be != &y_cand && qy_be != &neg_y {
            return Err(Error::InvalidLength);
        }

        if !ct_is_valid_p256_scalar(r_be) || !ct_is_valid_p256_scalar(s_be) {
            return Ok(false);
        }

        let (u1, u2) = self.p256_ecdsa_u1_u2(digest_be, r_be, s_be)?;
        let p2 = self.p256_point_mul(&u2, qx_be, qy_be)?;
        let r_pt = if ct_is_valid_p256_scalar(&u1) {
            let p1 = self.p256_point_mul(&u1, &P256_GX_BE, &P256_GY_BE)?;
            match self.p256_point_add(&p1.0, &p1.1, &p2.0, &p2.1)? {
                Some(pt) => pt,
                None => return Ok(false),
            }
        } else {
            p2
        };

        let rx_mod_n = reduce_mod_n(&r_pt.0);
        Ok(ct_eq_32(&rx_mod_n, r_be) == 1)
    }

    /// Cooperative async counterpart to [`Pka::p256_point_mul`] that yields between ladder chunks
    /// so other Embassy tasks never starve during ~55 ms P-256 scalar multiplications.
    #[cfg(feature = "embassy")]
    pub async fn p256_point_mul_async(
        &mut self,
        scalar_be: &[u8; 32],
        px_be: &[u8; 32],
        py_be: &[u8; 32],
    ) -> Result<([u8; 32], [u8; 32]), Error> {
        if !ct_is_valid_p256_scalar(scalar_be)
            || !ct_lt_be(px_be, &P256_P_BE)
            || !ct_lt_be(py_be, &P256_P_BE)
        {
            return Err(Error::InvalidLength);
        }
        self.init_p256_constants()?;

        let res = async {
            self.write_be(R_T1, px_be);
            self.write_be(R_T2, py_be);
            self.mmul(R_PX, R_T1, R_R2, true)?;
            self.mmul(R_PY, R_T2, R_R2, true)?;

            self.msqr(R_T1, R_PY, true)?;
            self.msqr(R_T2, R_PX, true)?;
            self.mmul(R_T3, R_T2, R_PX, true)?;
            self.mmul(R_T4, R_C3, R_PX, true)?;
            self.msub(R_T3, R_T3, R_T4, true)?;
            self.madd(R_T3, R_T3, R_B, true)?;
            if self.read_be(R_T1)? != self.read_be(R_T3)? {
                return Err(Error::InvalidLength);
            }

            let mut px_mont = self.read_be(R_PX)?;
            let mut py_mont = self.read_be(R_PY)?;
            let mut cur_x = px_mont;
            let mut cur_y = py_mont;
            let mut cur_z = P256_ONE_MONT_BE;
            self.write_be(R_RX, &cur_x);
            self.write_be(R_RY, &cur_y);
            self.write_be(R_RZ, &cur_z);

            let mut seen_one = 0u8;
            for (byte_idx, &byte) in scalar_be.iter().enumerate() {
                for shift in (0..8).rev() {
                    let b = (byte >> shift) & 1;

                    self.p256_double()?;
                    let mut dx = self.read_be(R_RX)?;
                    let mut dy = self.read_be(R_RY)?;
                    let mut dz = self.read_be(R_RZ)?;

                    self.p256_add_affine()?;
                    let mut ax = self.read_be(R_RX)?;
                    let mut ay = self.read_be(R_RY)?;
                    let mut az = self.read_be(R_RZ)?;

                    let mut da_x = ct_select_32(b, &ax, &dx);
                    let mut da_y = ct_select_32(b, &ay, &dy);
                    let mut da_z = ct_select_32(b, &az, &dz);

                    cur_x = ct_select_32(seen_one, &da_x, &px_mont);
                    cur_y = ct_select_32(seen_one, &da_y, &py_mont);
                    cur_z = ct_select_32(seen_one, &da_z, &P256_ONE_MONT_BE);

                    self.write_be(R_RX, &cur_x);
                    self.write_be(R_RY, &cur_y);
                    self.write_be(R_RZ, &cur_z);

                    seen_one |= b;

                    crate::crypto::scrub_bytes(&mut dx);
                    crate::crypto::scrub_bytes(&mut dy);
                    crate::crypto::scrub_bytes(&mut dz);
                    crate::crypto::scrub_bytes(&mut ax);
                    crate::crypto::scrub_bytes(&mut ay);
                    crate::crypto::scrub_bytes(&mut az);
                    crate::crypto::scrub_bytes(&mut da_x);
                    crate::crypto::scrub_bytes(&mut da_y);
                    crate::crypto::scrub_bytes(&mut da_z);
                }
                if (byte_idx & 1) == 1 {
                    embassy_futures::yield_now().await;
                }
            }

            crate::crypto::scrub_bytes(&mut px_mont);
            crate::crypto::scrub_bytes(&mut py_mont);
            crate::crypto::scrub_bytes(&mut cur_x);
            crate::crypto::scrub_bytes(&mut cur_y);
            crate::crypto::scrub_bytes(&mut cur_z);

            self.minv(R_T1, R_RZ, true)?;
            self.msqr(R_T2, R_T1, true)?;
            self.mmul(R_T3, R_T2, R_T1, true)?;
            self.mmul(R_RX, R_RX, R_T2, true)?;
            self.mmul(R_RY, R_RY, R_T3, true)?;
            self.mmul(R_T1, R_RX, R_ONE, true)?;
            self.mmul(R_T2, R_RY, R_ONE, true)?;

            Ok((self.read_be(R_T1)?, self.read_be(R_T2)?))
        }
        .await;
        self.scrub_regs();
        res
    }
}

fn sub_be(a: &[u8; 32], b: &[u8; 32]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let mut borrow = 0u16;
    for i in (0..32).rev() {
        let diff = u16::from(a[i])
            .wrapping_sub(u16::from(b[i]))
            .wrapping_sub(borrow);
        out[i] = diff as u8;
        borrow = (diff >> 8) & 1;
    }
    out
}

fn reduce_mod_n(x: &[u8; 32]) -> [u8; 32] {
    if ct_lt_be(x, &P256_N_BE) {
        *x
    } else {
        sub_be(x, &P256_N_BE)
    }
}

/// Constant-time check that `0 < scalar_be < n` (NIST P-256 group order).
pub(crate) fn ct_is_valid_p256_scalar(scalar_be: &[u8; 32]) -> bool {
    let mut or_acc = 0u8;
    for &b in scalar_be {
        or_acc |= b;
    }
    let nonzero = ((or_acc | or_acc.wrapping_neg()) >> 7) & 1;
    let lt_n = u8::from(ct_lt_be(scalar_be, &P256_N_BE));
    (nonzero & lt_n) != 0
}

/// Constant-time unsigned big-endian comparison `a < b`.
pub(crate) fn ct_lt_be(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut borrow = 0u16;
    for i in (0..32).rev() {
        let diff = u16::from(a[i])
            .wrapping_sub(u16::from(b[i]))
            .wrapping_sub(borrow);
        borrow = (diff >> 8) & 1;
    }
    borrow != 0
}

/// Constant-time equality returning `1` if `a == b` and `0` otherwise.
pub(crate) fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> u8 {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    let nonzero = ((diff | diff.wrapping_neg()) >> 7) & 1;
    1 ^ nonzero
}

/// Constant-time select: returns `if_one` when `choice == 1`, `if_zero` when `choice == 0`.
pub(crate) fn ct_select_32(choice: u8, if_one: &[u8; 32], if_zero: &[u8; 32]) -> [u8; 32] {
    let mask = 0u8.wrapping_sub(choice & 1);
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = (if_one[i] & mask) | (if_zero[i] & !mask);
    }
    out
}
