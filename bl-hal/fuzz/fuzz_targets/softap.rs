//! Sequences of frames from two stations to an access point.
#![no_main]

use std::cell::RefCell;

use bl_hal::wifi::{SoftAp, SoftApConfig, SoftApEntropy, SoftApEvent, SoftApSecurity};
use libfuzzer_sys::fuzz_target;

const BSSID: [u8; 6] = [2, 0, 0, 0, 0, 1];

fn access_point(security: SoftApSecurity<'_>) -> SoftAp {
    let config = SoftApConfig {
        ssid: b"fuzz",
        channel: 6,
        beacon_interval_tu: 100,
        security,
    };
    let entropy = SoftApEntropy {
        gtk: [1; 16],
        igtk: [2; 16],
        secret: [3; 32],
    };
    SoftAp::new(BSSID, &config, entropy).expect("valid configuration")
}

thread_local! {
    // Key derivation is slow, so the access points outlive an input. Expiring every station
    // puts them back into their first state.
    static ACCESS_POINTS: RefCell<([SoftAp; 3], u64)> = RefCell::new((
        [
            access_point(SoftApSecurity::Open),
            access_point(SoftApSecurity::Wpa2Psk(b"password")),
            access_point(SoftApSecurity::Wpa3Sae(b"password")),
        ],
        0,
    ));
}

// Input: which access point, then frames of a length, a station and the frame itself.
fuzz_target!(|data: &[u8]| {
    let Some((&which, mut data)) = data.split_first() else {
        return;
    };
    ACCESS_POINTS.with_borrow_mut(|(aps, now)| {
        let ap = &mut aps[usize::from(which % 3)];
        *now += 1_000_000_000;
        ap.expire_stations(*now);
        assert_eq!(ap.authorized_count(), 0);

        while let [len_low, len_high, station, rest @ ..] = data {
            let len = usize::from(u16::from_le_bytes([*len_low, *len_high]));
            let (frame, rest) = rest.split_at(rest.len().min(len));
            data = rest;
            let mut frame = frame.to_vec();
            // Random addresses would never get past the first check.
            if let Some(addresses) = frame.get_mut(4..16) {
                addresses[..6].copy_from_slice(&BSSID);
                addresses[6..].copy_from_slice(&[2, 0, 0, 0, 1, station & 1]);
            }
            *now += 100_000;
            let (mut first, mut second, mut eth) = ([0; 256], [0; 256], [0; 1536]);
            match ap.handle_rx_frame(&frame, *now, &mut first, &mut second, &mut eth) {
                SoftApEvent::None => {}
                SoftApEvent::TxMgmt(len) => assert!((24..=256).contains(&len)),
                SoftApEvent::TxMgmtPair(a, b) => assert!(a.max(b) <= 256 && a.min(b) >= 24),
                // Only an open network delivers data here, as nobody knows the password.
                SoftApEvent::RxEthernet(len) => assert!(which % 3 == 0 && len >= 14),
            }
            ap.poll_handshake_retransmit(*now, &mut first);
        }
    });
});
