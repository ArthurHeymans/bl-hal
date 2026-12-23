#![no_std]
#![no_main]

use core::fmt::Write as _;

use aes::cipher::{BlockEncrypt, KeyInit, KeyIvInit, StreamCipher};
use aes::{Aes128, Aes256};
use aes_gcm::aead::AeadInPlace;
use aes_gcm::{Aes128Gcm, Aes256Gcm};
use bl_hal::bind_interrupts;
use bl_hal::crypto::{self, AesKey};
use bl_hal::peripherals;
use bl_hal::uart::{self, Config as UartConfig, Uart};
use bl_hal::wifi_wpa3::{SaeSession, SoftCrypto, WifiCrypto, derive_pt_h2e};
use ccm::Ccm;
use ccm::consts::{U4, U8, U13};
use cmac::{Cmac, Mac as _};
use embassy_executor::Executor;
use embassy_time::Instant;
use embedded_io_async::Write as _;
use heapless::String;
use hmac::Hmac;
use p256::ecdsa::signature::hazmat::PrehashSigner;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use panic_halt as _;
use sha1::{Digest as _, Sha1};
use sha2::Sha256;
use static_cell::StaticCell;

bind_interrupts!(struct Irqs {
    UART0 => uart::InterruptHandler<peripherals::UART0>;
});

static EXECUTOR: StaticCell<Executor> = StaticCell::new();

async fn log_line(uart: &mut Uart<'_, peripherals::UART0, bl_hal::mode::Async>, s: &str) {
    let _ = uart.write_all(s.as_bytes()).await;
    let _ = uart.flush().await;
}

#[embassy_executor::task]
async fn kat_task(p: bl_hal::Peripherals) {
    let mut uart = Uart::new(
        p.UART0,
        p.P21,
        p.UART_MUX9,
        p.P22,
        p.UART_MUX10,
        Irqs,
        UartConfig::default(),
    )
    .unwrap();

    log_line(
        &mut uart,
        "\r\n=== BL616/BL618 SEC_ENG On-Device KAT vs RustCrypto ===\r\n",
    )
    .await;

    crypto::install_shared(crypto::split(p.SEC_ENG));

    let mut passed = 0u32;
    let mut total = 0u32;
    let mut line = String::<160>::new();

    macro_rules! report {
        ($name:expr, $ok:expr, $hw_us:expr, $sw_us:expr) => {{
            total += 1;
            if $ok {
                passed += 1;
            }
            line.clear();
            let _ = writeln!(
                line,
                "[{}] {:<26} hw={:>7} us  sw={:>7} us\r",
                if $ok { "PASS" } else { "FAIL" },
                $name,
                $hw_us,
                $sw_us
            );
            log_line(&mut uart, &line).await;
        }};
    }

    // 1. SHA-1
    {
        let msg =
            b"The quick brown fox jumps over the lazy dog -- BL616 SEC_ENG KAT 0123456789abcdef";
        let t0 = Instant::now();
        let hw = crypto::with_sha(|s| s.digest_sha1(msg)).unwrap();
        let hw_us = t0.elapsed().as_micros();

        let t1 = Instant::now();
        let sw: [u8; 20] = Sha1::digest(msg).into();
        let sw_us = t1.elapsed().as_micros();
        report!("SHA-1", hw == sw, hw_us, sw_us);
    }

    // 2. SHA-256
    {
        let msg = [0x5Au8; 300];
        let t0 = Instant::now();
        let hw = crypto::with_sha(|s| s.digest(&msg)).unwrap();
        let hw_us = t0.elapsed().as_micros();

        let t1 = Instant::now();
        let sw: [u8; 32] = Sha256::digest(msg).into();
        let sw_us = t1.elapsed().as_micros();
        report!("SHA-256 (300 B)", hw == sw, hw_us, sw_us);
    }

    // 3. HMAC-SHA1 & HMAC-SHA256
    {
        let key = b"bl616-hmac-secret-key-1234567890";
        let data = [0xC3u8; 137];
        let t0 = Instant::now();
        let hw1 = crypto::with_sha(|s| s.hmac_sha1(key, &data)).unwrap();
        let hw2 = crypto::with_sha(|s| s.hmac_sha256(key, &data)).unwrap();
        let hw_us = t0.elapsed().as_micros();

        let t1 = Instant::now();
        let mut m1 = <Hmac<Sha1> as hmac::Mac>::new_from_slice(key).unwrap();
        m1.update(&data);
        let sw1: [u8; 20] = m1.finalize().into_bytes().into();
        let mut m2 = <Hmac<Sha256> as hmac::Mac>::new_from_slice(key).unwrap();
        m2.update(&data);
        let sw2: [u8; 32] = m2.finalize().into_bytes().into();
        let sw_us = t1.elapsed().as_micros();
        report!(
            "HMAC-SHA1 + HMAC-SHA256",
            hw1 == sw1 && hw2 == sw2,
            hw_us,
            sw_us
        );
    }

    // 4. PBKDF2-HMAC-SHA1 (4096 rounds, WPA2-PSK PMK)
    {
        let pass = b"password";
        let ssid = b"IEEE";
        let t0 = Instant::now();
        let hw = crypto::with_sha(|s| s.pbkdf2_hmac_sha1(pass, ssid, 4096)).unwrap();
        let hw_us = t0.elapsed().as_micros();

        let t1 = Instant::now();
        let mut sw = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<Sha1>(pass, ssid, 4096, &mut sw);
        let sw_us = t1.elapsed().as_micros();
        report!("PBKDF2-SHA1 (4096 rds)", hw == sw, hw_us, sw_us);
    }

    // 5. AES-128-ECB & AES-256-ECB
    {
        let k128 = [0x2Bu8; 16];
        let k256 = [0x60u8; 32];
        let pt = [0x11u8; 16];
        let mut hw128 = [0u8; 16];
        let mut hw256 = [0u8; 16];

        let t0 = Instant::now();
        crypto::with_aes(|a| a.encrypt_ecb(AesKey::Aes128(&k128), &pt, &mut hw128)).unwrap();
        crypto::with_aes(|a| a.encrypt_ecb(AesKey::Aes256(&k256), &pt, &mut hw256)).unwrap();
        let hw_us = t0.elapsed().as_micros();

        let t1 = Instant::now();
        let mut sw128 = aes::Block::from(pt);
        Aes128::new(&k128.into()).encrypt_block(&mut sw128);
        let mut sw256 = aes::Block::from(pt);
        Aes256::new(&k256.into()).encrypt_block(&mut sw256);
        let sw_us = t1.elapsed().as_micros();
        report!(
            "AES-128/256-ECB",
            hw128 == sw128.as_slice() && hw256 == sw256.as_slice(),
            hw_us,
            sw_us
        );
    }

    // 6. AES-128-CTR (64 B)
    {
        let key = [0x42u8; 16];
        let iv = [0xF0u8; 16];
        let pt = [0xA7u8; 64];
        let mut hw = [0u8; 64];

        let t0 = Instant::now();
        crypto::with_aes(|a| a.apply_ctr(AesKey::Aes128(&key), &iv, &pt, &mut hw)).unwrap();
        let hw_us = t0.elapsed().as_micros();

        let t1 = Instant::now();
        let mut sw = pt;
        ctr::Ctr128BE::<Aes128>::new(&key.into(), &iv.into()).apply_keystream(&mut sw);
        let sw_us = t1.elapsed().as_micros();
        report!("AES-128-CTR (64 B)", hw == sw, hw_us, sw_us);
    }

    // 7. AES-128-CMAC
    {
        let key = [
            0x2bu8, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ];
        let msg = [0x6bu8; 40];
        let t0 = Instant::now();
        let hw = crypto::with_aes(|a| a.cmac_128(&key, &msg)).unwrap();
        let hw_us = t0.elapsed().as_micros();

        let t1 = Instant::now();
        let mut c = <Cmac<Aes128> as KeyInit>::new(&key.into());
        c.update(&msg);
        let sw: [u8; 16] = c.finalize().into_bytes().into();
        let sw_us = t1.elapsed().as_micros();
        report!("AES-128-CMAC (40 B)", hw == sw, hw_us, sw_us);
    }

    // 8. AES-128-CCM (Wi-Fi M=8 + BLE M=4)
    {
        let key = [0x33u8; 16];
        let nonce = [0x77u8; 13];
        let aad = b"ble-wifi-ccm-aad";
        let orig = [0x3Cu8; 300]; // more than one 256-byte engine run, partial last block

        let t0 = Instant::now();
        let mut hw8 = orig;
        let tag8 = crypto::with_aes(|a| a.ccm_encrypt_128(&key, &nonce, aad, &mut hw8)).unwrap();
        let mut hw4 = orig;
        let tag4 =
            crypto::with_aes(|a| a.ccm_encrypt_128_tag4(&key, &nonce, aad, &mut hw4)).unwrap();
        let hw_us = t0.elapsed().as_micros();

        let t1 = Instant::now();
        let c8 = Ccm::<Aes128, U8, U13>::new(&key.into());
        let mut sw8 = orig;
        let sw_tag8 = c8
            .encrypt_in_place_detached(&nonce.into(), aad, &mut sw8)
            .unwrap();
        let c4 = Ccm::<Aes128, U4, U13>::new(&key.into());
        let mut sw4 = orig;
        let sw_tag4 = c4
            .encrypt_in_place_detached(&nonce.into(), aad, &mut sw4)
            .unwrap();
        let sw_us = t1.elapsed().as_micros();

        let dec_ok = crypto::with_aes(|a| a.ccm_decrypt_128(&key, &nonce, aad, &mut hw8, &tag8))
            .unwrap()
            && hw8 == orig
            && crypto::with_aes(|a| a.ccm_decrypt_128_tag4(&key, &nonce, aad, &mut hw4, &tag4))
                .unwrap()
            && hw4 == orig;
        report!(
            "AES-128-CCM (M=8 & M=4)",
            dec_ok && tag8 == sw_tag8.as_slice() && tag4 == sw_tag4.as_slice(),
            hw_us,
            sw_us
        );
    }

    // 9. AES-128-GCM & AES-256-GCM (SE_AES_0 + SE_GMAC_0)
    {
        let k128 = [0xFEu8; 16];
        let k256 = [0x19u8; 32];
        let nonce = [0xCAu8; 12];
        let aad = b"TLS 1.3 record header AAD";
        let orig = [0x5Du8; 300]; // multi-chunk (>256 B) non-block-aligned payload

        let t0 = Instant::now();
        let mut hw128 = orig;
        let tag128 =
            crypto::with_aes(|a| a.encrypt_gcm(AesKey::Aes128(&k128), &nonce, aad, &mut hw128))
                .unwrap();
        let mut hw256 = orig;
        let tag256 =
            crypto::with_aes(|a| a.encrypt_gcm(AesKey::Aes256(&k256), &nonce, aad, &mut hw256))
                .unwrap();
        let hw_us = t0.elapsed().as_micros();

        let t1 = Instant::now();
        let mut sw128 = orig;
        let sw_t128 = Aes128Gcm::new(&k128.into())
            .encrypt_in_place_detached(&nonce.into(), aad, &mut sw128)
            .unwrap();
        let mut sw256 = orig;
        let sw_t256 = Aes256Gcm::new(&k256.into())
            .encrypt_in_place_detached(&nonce.into(), aad, &mut sw256)
            .unwrap();
        let sw_us = t1.elapsed().as_micros();

        let ct_match = hw128 == sw128 && hw256 == sw256;
        let mut bad_tag = tag128;
        bad_tag[0] ^= 0x01;
        let mut tamper_buf = hw128;
        let tamper_rejected = !crypto::with_aes(|a| {
            a.decrypt_gcm(
                AesKey::Aes128(&k128),
                &nonce,
                aad,
                &mut tamper_buf,
                &bad_tag,
            )
        })
        .unwrap();
        let dec128_ok = crypto::with_aes(|a| {
            a.decrypt_gcm(AesKey::Aes128(&k128), &nonce, aad, &mut hw128, &tag128)
        })
        .unwrap()
            && hw128 == orig;
        let dec256_ok = crypto::with_aes(|a| {
            a.decrypt_gcm(AesKey::Aes256(&k256), &nonce, aad, &mut hw256, &tag256)
        })
        .unwrap()
            && hw256 == orig;

        report!(
            "AES-128/256-GCM (300 B)",
            ct_match
                && tag128 == sw_t128.as_slice()
                && tag256 == sw_t256.as_slice()
                && dec128_ok
                && dec256_ok
                && tamper_rejected,
            hw_us,
            sw_us
        );
    }

    // 10. P-256 Public Key + ECDH (SE_PKA_0 vs p256)
    {
        let sk_a: [u8; 32] = [
            0x3F, 0x49, 0xF6, 0xD4, 0xA3, 0xC5, 0x5F, 0x38, 0x74, 0xC9, 0xB3, 0xE3, 0xD2, 0x10,
            0x3F, 0x50, 0x4A, 0xFF, 0x60, 0x7B, 0xEB, 0x40, 0xB7, 0x99, 0x58, 0x99, 0xB8, 0xA6,
            0xCD, 0x3C, 0x1A, 0xBD,
        ];
        let sk_b: [u8; 32] = [
            0x55, 0x18, 0x8B, 0x3D, 0x32, 0xF6, 0xBB, 0x9A, 0x90, 0x0A, 0xFC, 0xFB, 0xEE, 0xD4,
            0xE7, 0x2A, 0x59, 0xCB, 0x9A, 0xC2, 0xF1, 0x9D, 0x7C, 0xFB, 0x6B, 0x4F, 0xDD, 0x49,
            0xF4, 0x7F, 0xC5, 0xFD,
        ];

        let t0 = Instant::now();
        let (hw_bx, hw_by) = crypto::with_pka(|p| p.p256_public_key(&sk_b)).unwrap();
        let hw_ss = crypto::with_pka(|p| p.p256_shared_secret(&sk_a, &hw_bx, &hw_by)).unwrap();
        let hw_us = t0.elapsed().as_micros();

        let t1 = Instant::now();
        let a_sk = p256::SecretKey::from_bytes(&sk_a.into()).unwrap();
        let b_sk = p256::SecretKey::from_bytes(&sk_b.into()).unwrap();
        let b_pk = b_sk.public_key();
        let sw_ss = p256::ecdh::diffie_hellman(a_sk.to_nonzero_scalar(), b_pk.as_affine());
        let sw_us = t1.elapsed().as_micros();

        let b_pt = b_pk.as_affine().to_encoded_point(false);
        let pk_ok = hw_bx == b_pt.x().unwrap().as_slice() && hw_by == b_pt.y().unwrap().as_slice();
        report!(
            "P-256 PubKey + ECDH",
            pk_ok && hw_ss == sw_ss.raw_secret_bytes().as_slice(),
            hw_us,
            sw_us
        );
    }

    // 11. P-256 ECDSA Verify (SE_PKA_0 vs p256 SigningKey)
    {
        let sk_bytes: [u8; 32] = [0x7Au8; 32];
        let digest: [u8; 32] = Sha256::digest(b"BL616 ECDSA KAT message").into();
        let signer = SigningKey::from_bytes(&sk_bytes.into()).unwrap();
        let sig: Signature = signer.sign_prehash(&digest).unwrap();
        let (r_bytes, s_bytes) = sig.split_bytes();
        let r: [u8; 32] = r_bytes.into();
        let s: [u8; 32] = s_bytes.into();
        let vk_pt = signer.verifying_key().to_encoded_point(false);
        let qx: [u8; 32] = vk_pt.x().unwrap().as_slice().try_into().unwrap();
        let qy: [u8; 32] = vk_pt.y().unwrap().as_slice().try_into().unwrap();

        let t0 = Instant::now();
        let hw_valid =
            crypto::with_pka(|p| p.p256_ecdsa_verify(&qx, &qy, &digest, &r, &s)).unwrap();
        let hw_us = t0.elapsed().as_micros();

        let mut bad_digest = digest;
        bad_digest[0] ^= 0x80;
        let hw_invalid =
            !crypto::with_pka(|p| p.p256_ecdsa_verify(&qx, &qy, &bad_digest, &r, &s)).unwrap();

        let t1 = Instant::now();
        use p256::ecdsa::signature::hazmat::PrehashVerifier;
        let sw_valid = signer.verifying_key().verify_prehash(&digest, &sig).is_ok();
        let sw_us = t1.elapsed().as_micros();

        report!(
            "P-256 ECDSA Verify",
            hw_valid && hw_invalid && sw_valid,
            hw_us,
            sw_us
        );
    }

    // 12. WPA3-SAE H2E (Shared HW vs SoftCrypto)
    {
        let sta_mac = [0x7c, 0x3e, 0x82, 0x65, 0xd8, 0x9c];
        let ap_mac = [0x94, 0x83, 0xc4, 0xba, 0x5b, 0x0e];

        let t0 = Instant::now();
        let mut hw_c = WifiCrypto::Shared;
        let hw_pt = derive_pt_h2e(b"bl616-wpa3-h2e", b"CoexNet", b"", &mut hw_c).unwrap();
        let hw_sta =
            SaeSession::from_pt(&hw_pt, &sta_mac, &ap_mac, [0x13; 32], [0x29; 32], &mut hw_c)
                .unwrap();
        let hw_us = t0.elapsed().as_micros();

        let t1 = Instant::now();
        let mut sw_c = SoftCrypto;
        let sw_pt = derive_pt_h2e(b"bl616-wpa3-h2e", b"CoexNet", b"", &mut sw_c).unwrap();
        let sw_sta =
            SaeSession::from_pt(&sw_pt, &sta_mac, &ap_mac, [0x13; 32], [0x29; 32], &mut sw_c)
                .unwrap();
        let sw_us = t1.elapsed().as_micros();

        report!(
            "WPA3-SAE H2E Commit",
            hw_sta.own_commit() == sw_sta.own_commit(),
            hw_us,
            sw_us
        );
    }

    line.clear();
    let _ = writeln!(line, "=== KAT SUMMARY: {passed}/{total} PASSED ===\r");
    log_line(&mut uart, &line).await;

    loop {
        embassy_time::Timer::after_secs(10).await;
    }
}

#[riscv_rt::entry]
fn main() -> ! {
    let p = bl_hal::init(bl_hal::Config::default());
    EXECUTOR.init(Executor::new()).run(|spawner| {
        spawner.spawn(kat_task(p).unwrap());
    });
}
