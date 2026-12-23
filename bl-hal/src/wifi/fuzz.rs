//! Entry points for the fuzz targets in `bl-hal/fuzz`. Only built by `cargo fuzz`.

use super::akm::Akm;
use super::station::{Join, MAX_MESSAGE, Step};
use super::wire::eapol::{KeyFrame, KeyHeader};
use super::wire::{MacAddr, ccmp, ie, kde};
use super::{ApInfo, Credentials, Dtim, JoinEntropy, ampdu, amsdu, ba, parse_beacon_or_probe_resp};
use crate::wifi_wpa2::{SoftCrypto, aes_key_unwrap};
use crate::wifi_wpa3::{IgtkSession, SaeCommit};

const LOCAL: MacAddr = [2, 0, 0, 0, 0, 1];

/// Run the parsers that take bytes from the air on the same input. The ones that need a joined
/// station or a radio are not reachable here.
pub fn parsers(data: &[u8]) {
    if let Some(ap) = parse_beacon_or_probe_resp(data, 1, 0) {
        assert!(usize::from(ap.ssid_len) <= ap.ssid.len());
    }
    let _ = ie::Rsn::parse(data);
    let total: usize = ie::elements(data).map(|(_, body)| 2 + body.len()).sum();
    assert!(total <= data.len());

    if let Some(frame) = KeyFrame::parse(data) {
        assert!(frame.authenticated.len() >= size_of::<KeyHeader>() + frame.data.len());
        for akm in [Akm::Psk, Akm::Sae] {
            let _ = akm.verify(&[0; 16], &frame, &mut SoftCrypto);
        }
        let _ = aes_key_unwrap(&[0; 16], frame.data, &mut [0; 400], &mut SoftCrypto);
    }
    let _: Option<&kde::Gtk> = kde::find(data);
    let _: Option<&kde::Igtk> = kde::find(data);

    if let Some((header, qos)) = ccmp::split_header(data) {
        let (_, len) = ccmp::aad(header, qos);
        assert_eq!(len, if qos.is_some() { 24 } else { 22 });
    }
    let _ = Dtim::from_beacon(data, 0);
    if let Some(commit) = SaeCommit::from_bytes(data) {
        assert_eq!(commit.to_bytes(), data[..98]);
    }
    let mut igtk = IgtkSession {
        // Key of the captured broadcast Deauth among the seeds.
        key: 0x65a1e04df9df7664c6c883b1fe995a27u128.to_be_bytes(),
        key_id: 5,
        ipn: 0,
    };
    let _ = igtk.verify_mmie(data, &mut SoftCrypto);

    ba::fuzz(data);
    ampdu::fuzz(data);

    let mut out = [0; 1536];
    let mut rest = data;
    while let Some((len, next)) = amsdu::parse_subframe(rest, &LOCAL, &mut out) {
        assert!(len <= out.len());
        // Each subframe has to move the walk forward, and stay inside the frame.
        assert!((1..=rest.len()).contains(&next));
        rest = &rest[next..];
    }
}

/// Hand arbitrary answers to a station that joins an access point.
pub fn station(data: &[u8]) {
    const ACCESS_POINT: MacAddr = [2, 0, 0, 0, 0, 2];
    let Some((&which, mut data)) = data.split_first() else {
        return;
    };
    let crypto = &mut SoftCrypto;
    let ap = ApInfo {
        bssid: ACCESS_POINT,
        sae_h2e: which & 4 == 0,
        ..ApInfo::EMPTY
    };
    let entropy = JoinEntropy {
        snonce: [1; 32],
        rand: [2; 32],
        mask: [3; 32],
    };
    let credentials = Credentials::for_fuzzing(which);
    let mut join = Join::new(&ap, LOCAL, &credentials, &entropy, |_| {}, crypto)
        .expect("fixed inputs are valid");
    let mut out = [0; MAX_MESSAGE];
    join.start(&mut out).expect("the first message fits");
    while let [len_low, len_high, rest @ ..] = data {
        let len = usize::from(u16::from_le_bytes([*len_low, *len_high]));
        let (frame, rest) = rest.split_at(rest.len().min(len));
        data = rest;
        let step = if join.awaits().is_some() {
            join.on_management(frame, &mut out, crypto)
        } else {
            join.on_eapol(frame, &mut out, crypto)
        };
        match step {
            Ok(Step::Management(_, len) | Step::Eapol(len)) => assert!(len <= out.len()),
            Ok(Step::Wait | Step::Associated { .. }) => {}
            Err(_) => return,
        }
        let _ = join.acknowledged();
    }
}
