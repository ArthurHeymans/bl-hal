//! Pure-Rust IEEE 802.11 SoftAP (Access Point) state machine supporting Open and
//! WPA2-PSK (AES-CCMP) networks with up to four concurrent stations.

use super::{Error, RATE_1M_DSSS, RATE_24M_OFDM, SUPPORTED_RATES_IE, Wifi, mtime_now_us, pac, rf};
#[cfg(feature = "wifi-net")]
use crate::wifi_wpa2::{
    CIPHER_CCMP, CcmpSession, Pairwise, Ptk, SoftCrypto, aes_key_wrap, build_rsn_ie, derive_pmk,
    derive_ptk, eapol_key_mic, verify_eapol_key_mic,
};

/// Maximum number of concurrently associated SoftAP stations.
pub const MAX_STATIONS: usize = 4;
/// Expire incomplete authentication/handshake entries after 10 seconds.
const HANDSHAKE_TIMEOUT_US: u64 = 10_000_000;
/// Expire silent authorized stations after 5 minutes of inactivity.
const IDLE_TIMEOUT_US: u64 = 300_000_000;
/// Retransmit unacknowledged EAPOL-Key M1/M3 every 1 second, up to 3 retries.
#[cfg(feature = "wifi-net")]
const HANDSHAKE_RETRY_US: u64 = 1_000_000;
#[cfg(feature = "wifi-net")]
const MAX_HANDSHAKE_RETRIES: u8 = 3;

/// Configuration for starting a SoftAP BSS.
#[derive(Clone, Copy)]
pub struct SoftApConfig<'a> {
    /// Network name (1..=32 bytes).
    pub ssid: &'a [u8],
    /// 2.4 GHz channel (`1..=13`).
    pub channel: u8,
    /// Beacon interval in TUs (1 TU = 1024 µs; typically 100).
    pub beacon_interval_tu: u16,
    /// Optional WPA2-PSK passphrase (`None` = Open AP).
    pub passphrase: Option<&'a [u8]>,
}

/// Security state of a single SoftAP client.
#[allow(clippy::large_enum_variant)]
enum StationState {
    Idle,
    Authenticated,
    #[cfg(feature = "wifi-net")]
    WaitM2 {
        anonce: [u8; 32],
        replay: u64,
        last_tx_us: u64,
        retries: u8,
    },
    #[cfg(feature = "wifi-net")]
    WaitM4 {
        anonce: [u8; 32],
        ptk: Ptk,
        replay: u64,
        last_tx_us: u64,
        retries: u8,
    },
    Authorized {
        #[cfg(feature = "wifi-net")]
        ccmp: Option<CcmpSession>,
    },
}

struct Station {
    mac: [u8; 6],
    aid: u16,
    last_seen_us: u64,
    state: StationState,
}

impl Station {
    const fn empty(aid: u16) -> Self {
        Self {
            mac: [0; 6],
            aid,
            last_seen_us: 0,
            state: StationState::Idle,
        }
    }

    fn is_active(&self) -> bool {
        !matches!(self.state, StationState::Idle)
    }
}

/// Outcome of processing one received 802.11 MPDU in SoftAP mode.
#[derive(Debug, PartialEq, Eq)]
pub enum SoftApEvent {
    None,
    /// Transmit one management/EAPOL response written into `tx_mpdu[..len]`.
    TxMgmt(usize),
    /// Transmit two frames in sequence (e.g. Assoc Resp followed by EAPOL-Key M1).
    TxMgmtPair(usize, usize),
    /// Decapsulated Ethernet II frame from an authorized client written into `rx_eth[..len]`.
    RxEthernet(usize),
}

/// Pure-Rust SoftAP BSS state (beacon timer, client table, and optional WPA2-PSK keys).
pub struct SoftAp {
    bssid: [u8; 6],
    ssid: [u8; 32],
    ssid_len: u8,
    channel: u8,
    beacon_interval_tu: u16,
    last_beacon_us: u64,
    seq: u16,
    #[cfg(feature = "wifi-net")]
    pmk: Option<crate::crypto::SecretBuf<32>>,
    #[cfg(feature = "wifi-net")]
    gtk: crate::crypto::SecretBuf<16>,
    #[cfg(feature = "wifi-net")]
    nonce_counter: u64,
    stations: [Station; MAX_STATIONS],
}

impl SoftAp {
    /// Initialize SoftAP state. For WPA2-PSK, precomputes PMK (PBKDF2-HMAC-SHA1)
    /// and uses `gtk` as the Group Temporal Key (pass random bytes from TRNG).
    pub fn new(bssid: [u8; 6], cfg: &SoftApConfig<'_>, gtk: [u8; 16]) -> Result<Self, Error> {
        if cfg.ssid.is_empty() || cfg.ssid.len() > 32 || !(1..=13).contains(&cfg.channel) {
            return Err(Error::InvalidChannel);
        }
        let mut ssid = [0u8; 32];
        ssid[..cfg.ssid.len()].copy_from_slice(cfg.ssid);
        #[cfg(feature = "wifi-net")]
        let pmk = cfg.passphrase.map(|pass| {
            crate::crypto::SecretBuf::new(
                derive_pmk(pass, cfg.ssid, &mut SoftCrypto).expect("soft pbkdf2"),
            )
        });
        #[cfg(not(feature = "wifi-net"))]
        let _ = gtk;

        Ok(Self {
            bssid,
            ssid,
            ssid_len: cfg.ssid.len() as u8,
            channel: cfg.channel,
            beacon_interval_tu: cfg.beacon_interval_tu.max(20),
            last_beacon_us: 0,
            seq: 1,
            #[cfg(feature = "wifi-net")]
            pmk,
            #[cfg(feature = "wifi-net")]
            gtk: crate::crypto::SecretBuf::new(gtk),
            #[cfg(feature = "wifi-net")]
            nonce_counter: 1,
            stations: [
                Station::empty(1),
                Station::empty(2),
                Station::empty(3),
                Station::empty(4),
            ],
        })
    }

    /// Number of currently authorized stations.
    pub fn authorized_count(&self) -> usize {
        self.stations
            .iter()
            .filter(|s| matches!(s.state, StationState::Authorized { .. }))
            .count()
    }

    fn is_wpa2(&self) -> bool {
        #[cfg(feature = "wifi-net")]
        {
            self.pmk.is_some()
        }
        #[cfg(not(feature = "wifi-net"))]
        {
            false
        }
    }

    fn next_seq(&mut self) -> [u8; 2] {
        let s = self.seq << 4;
        self.seq = self.seq.wrapping_add(1) & 0x0FFF;
        s.to_le_bytes()
    }

    /// Build a Beacon (`fc0 = 0x80`) or Probe Response (`fc0 = 0x50`) frame into `out`.
    pub fn build_beacon_or_probe_resp(
        &mut self,
        fc0: u8,
        dst: &[u8; 6],
        tsf_us: u64,
        out: &mut [u8],
    ) -> usize {
        out[0..24].fill(0);
        out[0] = fc0;
        out[4..10].copy_from_slice(dst);
        out[10..16].copy_from_slice(&self.bssid);
        out[16..22].copy_from_slice(&self.bssid);
        out[22..24].copy_from_slice(&self.next_seq());
        let mut pos = 24usize;

        // Fixed parameters: Timestamp (8B), Beacon Interval (2B), Capability Info (2B)
        out[pos..pos + 8].copy_from_slice(&tsf_us.to_le_bytes());
        pos += 8;
        out[pos..pos + 2].copy_from_slice(&self.beacon_interval_tu.to_le_bytes());
        pos += 2;
        let cap: u16 = if self.is_wpa2() { 0x0031 } else { 0x0021 };
        out[pos..pos + 2].copy_from_slice(&cap.to_le_bytes());
        pos += 2;

        // SSID IE (0)
        let slen = usize::from(self.ssid_len);
        out[pos] = 0;
        out[pos + 1] = self.ssid_len;
        out[pos + 2..pos + 2 + slen].copy_from_slice(&self.ssid[..slen]);
        pos += 2 + slen;

        // Supported Rates IE (1)
        out[pos] = 1;
        out[pos + 1] = SUPPORTED_RATES_IE.len() as u8;
        out[pos + 2..pos + 2 + SUPPORTED_RATES_IE.len()].copy_from_slice(&SUPPORTED_RATES_IE);
        pos += 2 + SUPPORTED_RATES_IE.len();

        // DS Parameter Set IE (3)
        out[pos..pos + 3].copy_from_slice(&[3, 1, self.channel]);
        pos += 3;

        // TIM IE (5) for beacons
        if fc0 == 0x80 {
            out[pos..pos + 6].copy_from_slice(&[5, 4, 0, 1, 0, 0]);
            pos += 6;
        }

        // RSN IE (48) for WPA2-PSK
        #[cfg(feature = "wifi-net")]
        if self.pmk.is_some() {
            let rsn = build_rsn_ie(CIPHER_CCMP);
            out[pos..pos + rsn.len()].copy_from_slice(&rsn);
            pos += rsn.len();
        }
        pos
    }

    /// Reclaim stations that abandoned authentication/handshake or went silent.
    pub fn expire_stations(&mut self, now_us: u64) {
        for s in &mut self.stations {
            let timeout = match s.state {
                StationState::Idle => continue,
                StationState::Authorized { .. } => IDLE_TIMEOUT_US,
                _ => HANDSHAKE_TIMEOUT_US,
            };
            if now_us.wrapping_sub(s.last_seen_us) >= timeout {
                s.state = StationState::Idle;
            }
        }
    }

    /// Retransmit one pending EAPOL-Key M1 or M3 if its retry interval elapsed,
    /// returning the station to `Idle` once `MAX_HANDSHAKE_RETRIES` are exhausted.
    #[cfg(feature = "wifi-net")]
    pub fn poll_handshake_retransmit(&mut self, now_us: u64, tx_mpdu: &mut [u8]) -> Option<usize> {
        for idx in 0..MAX_STATIONS {
            let mac = self.stations[idx].mac;
            match self.stations[idx].state {
                StationState::WaitM2 {
                    anonce,
                    replay,
                    last_tx_us,
                    retries,
                } if now_us.wrapping_sub(last_tx_us) >= HANDSHAKE_RETRY_US => {
                    if retries >= MAX_HANDSHAKE_RETRIES {
                        self.stations[idx].state = StationState::Idle;
                        continue;
                    }
                    let next_replay = replay + 1;
                    self.stations[idx].state = StationState::WaitM2 {
                        anonce,
                        replay: next_replay,
                        last_tx_us: now_us,
                        retries: retries + 1,
                    };
                    return Some(self.build_eapol_m1(&mac, next_replay, &anonce, tx_mpdu));
                }
                StationState::WaitM4 {
                    last_tx_us,
                    retries,
                    ..
                } if now_us.wrapping_sub(last_tx_us) >= HANDSHAKE_RETRY_US => {
                    if retries >= MAX_HANDSHAKE_RETRIES {
                        self.stations[idx].state = StationState::Idle;
                        continue;
                    }
                    let StationState::WaitM4 {
                        anonce,
                        ptk,
                        replay,
                        retries,
                        ..
                    } = core::mem::replace(&mut self.stations[idx].state, StationState::Idle)
                    else {
                        unreachable!();
                    };
                    let next_replay = replay + 1;
                    let len = self.build_eapol_m3(&mac, &ptk, &anonce, next_replay, tx_mpdu);
                    self.stations[idx].state = StationState::WaitM4 {
                        anonce,
                        ptk,
                        replay: next_replay,
                        last_tx_us: now_us,
                        retries: retries + 1,
                    };
                    return Some(len);
                }
                _ => {}
            }
        }
        None
    }

    fn find_or_alloc_station(&mut self, mac: [u8; 6], now_us: u64) -> Option<usize> {
        self.expire_stations(now_us);
        if let Some(i) = self
            .stations
            .iter()
            .position(|s| s.is_active() && s.mac == mac)
        {
            self.stations[i].last_seen_us = now_us;
            return Some(i);
        }
        let slot = self.stations.iter().position(|s| !s.is_active())?;
        self.stations[slot].mac = mac;
        self.stations[slot].last_seen_us = now_us;
        Some(slot)
    }

    fn find_station(&self, mac: &[u8]) -> Option<usize> {
        self.stations
            .iter()
            .position(|s| s.is_active() && s.mac == mac)
    }

    /// Process one received 802.11 MPDU (without 4-byte FCS).
    pub fn handle_rx_frame(
        &mut self,
        mpdu: &[u8],
        tsf_us: u64,
        tx_mgmt: &mut [u8],
        tx_second: &mut [u8],
        rx_eth: &mut [u8],
    ) -> SoftApEvent {
        #[cfg(not(feature = "wifi-net"))]
        let _ = tx_second;
        if mpdu.len() < 24 {
            return SoftApEvent::None;
        }
        let fc0 = mpdu[0];
        let fc1 = mpdu[1];
        let da = &mpdu[4..10];
        let sa: [u8; 6] = mpdu[10..16].try_into().unwrap();

        match fc0 {
            // Probe Request
            0x40 => {
                if da != self.bssid && da != [0xFF; 6] {
                    return SoftApEvent::None;
                }
                // Check SSID IE if present: accept wildcard (len 0) or exact match.
                if mpdu.len() >= 26 && mpdu[24] == 0 {
                    let req_len = usize::from(mpdu[25]);
                    if req_len != 0
                        && (26 + req_len > mpdu.len()
                            || mpdu[26..26 + req_len] != self.ssid[..usize::from(self.ssid_len)])
                    {
                        return SoftApEvent::None;
                    }
                }
                let len = self.build_beacon_or_probe_resp(0x50, &sa, tsf_us, tx_mgmt);
                SoftApEvent::TxMgmt(len)
            }
            // Open System Authentication (algo=0, seq=1)
            0xB0 if mpdu.len() >= 30 && da == self.bssid => {
                let algo = u16::from_le_bytes([mpdu[24], mpdu[25]]);
                let seq = u16::from_le_bytes([mpdu[26], mpdu[27]]);
                if algo != 0 || seq != 1 {
                    return SoftApEvent::None;
                }
                let Some(idx) = self.find_or_alloc_station(sa, tsf_us) else {
                    return SoftApEvent::None;
                };
                self.stations[idx].state = StationState::Authenticated;
                tx_mgmt[0..30].fill(0);
                tx_mgmt[0] = 0xB0;
                tx_mgmt[4..10].copy_from_slice(&sa);
                tx_mgmt[10..16].copy_from_slice(&self.bssid);
                tx_mgmt[16..22].copy_from_slice(&self.bssid);
                tx_mgmt[22..24].copy_from_slice(&self.next_seq());
                tx_mgmt[24..26].copy_from_slice(&0u16.to_le_bytes());
                tx_mgmt[26..28].copy_from_slice(&2u16.to_le_bytes());
                tx_mgmt[28..30].copy_from_slice(&0u16.to_le_bytes());
                SoftApEvent::TxMgmt(30)
            }
            // Association Request
            0x00 if mpdu.len() >= 28 && da == self.bssid => {
                let Some(idx) = self.find_station(&sa) else {
                    return SoftApEvent::None;
                };
                self.stations[idx].last_seen_us = tsf_us;
                let aid = self.stations[idx].aid;
                tx_mgmt[0..30].fill(0);
                tx_mgmt[0] = 0x10; // Assoc Resp
                tx_mgmt[4..10].copy_from_slice(&sa);
                tx_mgmt[10..16].copy_from_slice(&self.bssid);
                tx_mgmt[16..22].copy_from_slice(&self.bssid);
                tx_mgmt[22..24].copy_from_slice(&self.next_seq());
                let cap: u16 = if self.is_wpa2() { 0x0031 } else { 0x0021 };
                tx_mgmt[24..26].copy_from_slice(&cap.to_le_bytes());
                tx_mgmt[26..28].copy_from_slice(&0u16.to_le_bytes()); // Status 0
                tx_mgmt[28..30].copy_from_slice(&(0xC000 | aid).to_le_bytes());
                let mut pos = 30usize;
                tx_mgmt[pos] = 1;
                tx_mgmt[pos + 1] = SUPPORTED_RATES_IE.len() as u8;
                tx_mgmt[pos + 2..pos + 2 + SUPPORTED_RATES_IE.len()]
                    .copy_from_slice(&SUPPORTED_RATES_IE);
                pos += 2 + SUPPORTED_RATES_IE.len();

                #[cfg(feature = "wifi-net")]
                if self.pmk.is_some() {
                    let anonce = self.next_anonce(tsf_us, &sa);
                    let replay = 1u64;
                    self.stations[idx].state = StationState::WaitM2 {
                        anonce,
                        replay,
                        last_tx_us: tsf_us,
                        retries: 0,
                    };
                    let m1_len = self.build_eapol_m1(&sa, replay, &anonce, tx_second);
                    return SoftApEvent::TxMgmtPair(pos, m1_len);
                }

                self.stations[idx].state = StationState::Authorized {
                    #[cfg(feature = "wifi-net")]
                    ccmp: None,
                };
                SoftApEvent::TxMgmt(pos)
            }
            // Deauth / Disassoc
            0xC0 | 0xA0 if da == self.bssid => {
                if let Some(idx) = self.find_station(&sa) {
                    self.stations[idx].state = StationState::Idle;
                }
                SoftApEvent::None
            }
            // Data (ToDS=1, FromDS=0)
            0x08 | 0x88 if (fc1 & 0x03) == 0x01 && da == self.bssid => {
                let is_qos = (fc0 & 0x80) != 0;
                let hdr_len = if is_qos { 26 } else { 24 };
                if mpdu.len() < hdr_len + 8 {
                    return SoftApEvent::None;
                }
                let Some(idx) = self.find_station(&sa) else {
                    return SoftApEvent::None;
                };
                let dst_eth = &mpdu[16..22];
                let protected = (fc1 & 0x40) != 0;

                // Handle WPA2 4-way handshake EAPOL frames before authorization.
                #[cfg(feature = "wifi-net")]
                if !protected
                    && !matches!(self.stations[idx].state, StationState::Authorized { .. })
                {
                    let llc = &mpdu[hdr_len..];
                    if llc.len() >= 8 + 99
                        && llc[0..8] == [0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00, 0x88, 0x8E]
                    {
                        self.stations[idx].last_seen_us = tsf_us;
                        return self.handle_eapol(idx, &sa, &llc[8..], tsf_us, tx_mgmt);
                    }
                    return SoftApEvent::None;
                }

                let mut dec_buf = [0u8; 1600];
                let llc: &[u8] = match &mut self.stations[idx].state {
                    StationState::Authorized {
                        #[cfg(feature = "wifi-net")]
                        ccmp,
                    } => {
                        #[cfg(feature = "wifi-net")]
                        if let Some(session) = ccmp.as_mut() {
                            if !protected || mpdu.len() > dec_buf.len() {
                                return SoftApEvent::None;
                            }
                            dec_buf[..mpdu.len()].copy_from_slice(mpdu);
                            let (hdr, body) = dec_buf[..mpdu.len()].split_at_mut(hdr_len);
                            let Some((plain, pn)) = session.decrypt_data_mpdu(
                                hdr,
                                body,
                                #[cfg(feature = "wifi-ht")]
                                super::RxStatus(0),
                                &mut SoftCrypto,
                            ) else {
                                return SoftApEvent::None;
                            };
                            if session.release(pn).is_none() {
                                return SoftApEvent::None;
                            }
                            plain
                        } else if protected {
                            return SoftApEvent::None;
                        } else {
                            &mpdu[hdr_len..]
                        }
                        #[cfg(not(feature = "wifi-net"))]
                        {
                            let _ = &mut dec_buf;
                            if protected {
                                return SoftApEvent::None;
                            }
                            &mpdu[hdr_len..]
                        }
                    }
                    _ => return SoftApEvent::None,
                };

                if llc.len() < 8 || llc[0..6] != [0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00] {
                    return SoftApEvent::None;
                }
                let eth_len = 12 + (llc.len() - 6);
                if eth_len > rx_eth.len() {
                    return SoftApEvent::None;
                }
                rx_eth[0..6].copy_from_slice(dst_eth);
                rx_eth[6..12].copy_from_slice(&sa);
                rx_eth[12..eth_len].copy_from_slice(&llc[6..]);
                self.stations[idx].last_seen_us = tsf_us;
                SoftApEvent::RxEthernet(eth_len)
            }
            _ => SoftApEvent::None,
        }
    }

    #[cfg(feature = "wifi-net")]
    fn next_anonce(&mut self, tsf_us: u64, sta_mac: &[u8; 6]) -> [u8; 32] {
        use hmac::{Hmac, Mac};
        use sha1::Sha1;
        self.nonce_counter = self.nonce_counter.wrapping_add(1);
        let mut anonce = [0u8; 32];
        let mut m1 = <Hmac<Sha1> as Mac>::new_from_slice(&self.gtk[..]).expect("HMAC key");
        m1.update(&self.bssid);
        m1.update(sta_mac);
        m1.update(&tsf_us.to_le_bytes());
        m1.update(&self.nonce_counter.to_le_bytes());
        let d1 = m1.finalize().into_bytes();
        anonce[0..20].copy_from_slice(&d1);
        let mut m2 = <Hmac<Sha1> as Mac>::new_from_slice(&self.gtk[..]).expect("HMAC key");
        m2.update(&d1);
        m2.update(&[1]);
        let d2 = m2.finalize().into_bytes();
        anonce[20..32].copy_from_slice(&d2[..12]);
        anonce
    }

    #[cfg(feature = "wifi-net")]
    fn build_eapol_mpdu(&mut self, dst: &[u8; 6], eapol: &[u8], out: &mut [u8]) -> usize {
        out[0..24].fill(0);
        out[0] = 0x08; // Data
        out[1] = 0x02; // FromDS=1
        out[4..10].copy_from_slice(dst);
        out[10..16].copy_from_slice(&self.bssid);
        out[16..22].copy_from_slice(&self.bssid);
        out[22..24].copy_from_slice(&self.next_seq());
        out[24..32].copy_from_slice(&[0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00, 0x88, 0x8E]);
        out[32..32 + eapol.len()].copy_from_slice(eapol);
        32 + eapol.len()
    }

    #[cfg(feature = "wifi-net")]
    fn build_eapol_m1(
        &mut self,
        dst: &[u8; 6],
        replay: u64,
        anonce: &[u8; 32],
        out: &mut [u8],
    ) -> usize {
        let mut ep = [0u8; 4 + 95];
        ep[0] = 2;
        ep[1] = 3;
        ep[2..4].copy_from_slice(&95u16.to_be_bytes());
        ep[4] = 2; // RSN
        ep[5..7].copy_from_slice(&0x008Au16.to_be_bytes()); // Ver=2, Pairwise, Ack
        ep[7..9].copy_from_slice(&16u16.to_be_bytes());
        ep[9..17].copy_from_slice(&replay.to_be_bytes());
        ep[17..49].copy_from_slice(anonce);
        self.build_eapol_mpdu(dst, &ep, out)
    }

    #[cfg(feature = "wifi-net")]
    fn build_eapol_m3(
        &mut self,
        dst: &[u8; 6],
        ptk: &Ptk,
        anonce: &[u8; 32],
        replay: u64,
        out: &mut [u8],
    ) -> usize {
        let rsn = build_rsn_ie(CIPHER_CCMP);
        // Plain key data: RSN IE (22B) + GTK KDE (24B) + 2B padding (0xDD, 0x00) = 48B (multiple of 8)
        let mut kd_plain = crate::crypto::SecretBuf::<48>::zeroed();
        kd_plain[0..22].copy_from_slice(&rsn);
        kd_plain[22] = 0xDD;
        kd_plain[23] = 22;
        kd_plain[24..28].copy_from_slice(&[0x00, 0x0F, 0xAC, 0x01]);
        kd_plain[28] = 1; // Key ID 1
        kd_plain[29] = 0;
        kd_plain[30..46].copy_from_slice(&self.gtk[..]);
        kd_plain[46] = 0xDD;
        kd_plain[47] = 0x00;

        let mut kd_wrapped = [0u8; 56];
        let wlen = aes_key_wrap(&ptk.kek, &kd_plain[..], &mut kd_wrapped).unwrap();

        let mut ep = [0u8; 4 + 95 + 56];
        ep[0] = 2;
        ep[1] = 3;
        ep[2..4].copy_from_slice(&((95 + wlen) as u16).to_be_bytes());
        ep[4] = 2;
        // Ver=2 | Pairwise | Install | Ack | MIC | Secure | EncryptedKeyData = 0x13CA
        ep[5..7].copy_from_slice(&0x13CAu16.to_be_bytes());
        ep[7..9].copy_from_slice(&16u16.to_be_bytes());
        ep[9..17].copy_from_slice(&replay.to_be_bytes());
        ep[17..49].copy_from_slice(anonce);
        ep[97..99].copy_from_slice(&(wlen as u16).to_be_bytes());
        ep[99..99 + wlen].copy_from_slice(&kd_wrapped[..wlen]);
        let mic = eapol_key_mic(&ptk.kck, &ep[..99 + wlen], &mut SoftCrypto).expect("soft hmac");
        ep[81..97].copy_from_slice(&mic);
        self.build_eapol_mpdu(dst, &ep[..99 + wlen], out)
    }

    #[cfg(feature = "wifi-net")]
    fn handle_eapol(
        &mut self,
        idx: usize,
        sta_mac: &[u8; 6],
        eapol: &[u8],
        now_us: u64,
        tx_mgmt: &mut [u8],
    ) -> SoftApEvent {
        if eapol.len() < 99 || eapol[1] != 3 || eapol[4] != 2 {
            return SoftApEvent::None;
        }
        let key_info = u16::from_be_bytes([eapol[5], eapol[6]]);
        let rx_replay = u64::from_be_bytes(eapol[9..17].try_into().unwrap());
        let pmk = match self.pmk.as_deref() {
            Some(p) => p,
            None => return SoftApEvent::None,
        };

        match self.stations[idx].state {
            StationState::WaitM2 {
                anonce,
                replay,
                retries,
                ..
            } if rx_replay <= replay && replay.saturating_sub(rx_replay) <= u64::from(retries) => {
                // M2: Pairwise (0x0008) | MIC (0x0100), Ack (0x0080) == 0
                if (key_info & 0x0188) != 0x0108 {
                    return SoftApEvent::None;
                }
                let mut snonce = [0u8; 32];
                snonce.copy_from_slice(&eapol[17..49]);
                let ptk = derive_ptk(pmk, &self.bssid, sta_mac, &anonce, &snonce, &mut SoftCrypto)
                    .expect("soft ptk");
                if !verify_eapol_key_mic(&ptk.kck, eapol, &mut SoftCrypto) {
                    return SoftApEvent::None;
                }

                let next_replay = replay + 1;
                let m3_len = self.build_eapol_m3(sta_mac, &ptk, &anonce, next_replay, tx_mgmt);
                self.stations[idx].state = StationState::WaitM4 {
                    anonce,
                    ptk,
                    replay: next_replay,
                    last_tx_us: now_us,
                    retries: 0,
                };
                SoftApEvent::TxMgmt(m3_len)
            }
            StationState::WaitM4 {
                ref ptk,
                replay,
                retries,
                ..
            } if rx_replay <= replay && replay.saturating_sub(rx_replay) <= u64::from(retries) => {
                // M4: Pairwise | MIC | Secure
                if (key_info & 0x0388) != 0x0308
                    || !verify_eapol_key_mic(&ptk.kck, eapol, &mut SoftCrypto)
                {
                    return SoftApEvent::None;
                }
                let tk = crate::crypto::SecretBuf::new(ptk.tk);
                self.stations[idx].state = StationState::Authorized {
                    ccmp: Some(CcmpSession::new(
                        Pairwise::Host(*tk),
                        Some((1, *self.gtk)),
                    )),
                };
                SoftApEvent::None
            }
            _ => SoftApEvent::None,
        }
    }

    /// Encapsulate (and CCMP-encrypt if WPA2-PSK) an Ethernet II frame for transmission
    /// to an associated station (`FromDS=1, ToDS=0`).
    pub fn build_tx_ethernet(&mut self, eth: &[u8], out_mpdu: &mut [u8]) -> Option<usize> {
        if eth.len() < 14 || eth.len() > 1514 {
            return None;
        }
        let dst = &eth[0..6];
        let src = &eth[6..12];
        let payload = &eth[12..];
        let idx = self.find_station(dst)?;
        let seq = self.next_seq();
        let mut hdr = [0u8; 24];
        hdr[0] = 0x08;
        hdr[1] = 0x02; // FromDS=1
        hdr[4..10].copy_from_slice(dst);
        hdr[10..16].copy_from_slice(&self.bssid);
        hdr[16..22].copy_from_slice(src);
        hdr[22..24].copy_from_slice(&seq);

        let plain_len = 6 + payload.len();
        match &mut self.stations[idx].state {
            StationState::Authorized {
                #[cfg(feature = "wifi-net")]
                ccmp,
            } => {
                #[cfg(feature = "wifi-net")]
                if let Some(session) = ccmp.as_mut() {
                    return session.encrypt_data_mpdu(
                        &hdr,
                        plain_len,
                        out_mpdu,
                        &mut SoftCrypto,
                        |body| {
                        body[0..6].copy_from_slice(&[0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00]);
                        body[6..].copy_from_slice(payload);
                    });
                }
                let total = 24 + plain_len;
                if out_mpdu.len() < total {
                    return None;
                }
                out_mpdu[0..24].copy_from_slice(&hdr);
                out_mpdu[24..30].copy_from_slice(&[0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00]);
                out_mpdu[30..total].copy_from_slice(payload);
                Some(total)
            }
            _ => None,
        }
    }
}

impl Wifi<'_> {
    /// Switch NXMAC into active SoftAP mode on `channel` (`1..=13`), programming
    /// `BSSID = self.mac` and enabling hardware ACK auto-responses for incoming frames.
    pub fn set_ap_mode(&mut self, channel: u8) -> Result<(), Error> {
        self.reset_link();
        self.set_channel(channel)?;
        let mac = self.mac;
        self.set_bssid(mac);
        self.with_mac_idle(|w| {
            // AP = bit 1 (0x02), BSS type = infrastructure (bit 0 = 0x01),
            // clear monitor auto-response disable bits (0x0700).
            pac::WIFI.mac_cntrl_1().modify(|v| {
                *v = (*v & !0x0000_0700) | 0x0000_0003;
            });
            pac::WIFI.bss_addr_mask_lo().write_value(0);
            pac::WIFI.bss_addr_mask_hi().write_value(0);
            pac::WIFI.rx_cntrl().write_value(0x3503_858C);
            rf::mmio_rmw(0x24B0_0324, !(1 << 10), 0);
            rf::mmio_rmw(0x24B0_010C, !(1 << 19), 0);
            w.rx1.reset_hw();
            w.rx2.reset_hw();
            pac::WIFI.edca_ac1().write_value(0x0000_0A43);
        });
        Ok(())
    }

    /// Drive SoftAP periodic beacons and process one incoming RX frame if present.
    /// Returns `Ok(Some(eth_len))` when an authorized station delivers an Ethernet II frame.
    pub fn poll_softap(
        &mut self,
        ap: &mut SoftAp,
        rx_eth: &mut [u8],
    ) -> Result<Option<usize>, Error> {
        let now = mtime_now_us();
        ap.expire_stations(now);
        let interval_us = u64::from(ap.beacon_interval_tu) * 1024;
        if now.wrapping_sub(ap.last_beacon_us) >= interval_us {
            ap.last_beacon_us = now;
            let mut beacon = [0u8; 160];
            let len = ap.build_beacon_or_probe_resp(0x80, &[0xFF; 6], now, &mut beacon);
            let _ = self.send_raw_80211(&beacon[..len], RATE_1M_DSSS);
        }

        let mut tx1 = [0u8; 256];
        #[cfg(feature = "wifi-net")]
        if let Some(n) = ap.poll_handshake_retransmit(now, &mut tx1) {
            let _ = self.send_raw_80211(&tx1[..n], RATE_1M_DSSS);
        }

        let mut rx_buf = [0u8; 1600];
        let Some((copied, frmlen, _)) = self.poll_rx_raw(&mut rx_buf) else {
            return Ok(None);
        };
        if copied < frmlen || copied < 28 {
            return Ok(None);
        }
        let mut tx2 = [0u8; 256];
        match ap.handle_rx_frame(&rx_buf[..copied - 4], now, &mut tx1, &mut tx2, rx_eth) {
            SoftApEvent::None => Ok(None),
            SoftApEvent::TxMgmt(n) => {
                self.send_raw_80211(&tx1[..n], RATE_1M_DSSS)?;
                Ok(None)
            }
            SoftApEvent::TxMgmtPair(n1, n2) => {
                if self.send_raw_80211(&tx1[..n1], RATE_1M_DSSS)? {
                    let _ = self.send_raw_80211(&tx2[..n2], RATE_1M_DSSS);
                }
                Ok(None)
            }
            SoftApEvent::RxEthernet(n) => Ok(Some(n)),
        }
    }

    /// Transmit an Ethernet II frame from the SoftAP to an authorized client station.
    pub fn send_softap_ethernet(&mut self, ap: &mut SoftAp, eth: &[u8]) -> Result<bool, Error> {
        let mut mpdu = [0u8; 1600];
        let Some(len) = ap.build_tx_ethernet(eth, &mut mpdu) else {
            return Ok(false);
        };
        self.send_raw_80211(&mpdu[..len], RATE_24M_OFDM)
    }
}

#[cfg(all(test, feature = "wifi-net"))]
mod tests {
    use super::*;
    use crate::wifi_wpa2::{aes_key_unwrap, parse_gtk_kde};

    #[test]
    fn softap_wpa2_full_join_and_bidirectional_ccmp_data() {
        let bssid = [0x02, 0xB6, 0x16, 0xAA, 0xBB, 0xCC];
        let sta = [0x7c, 0x3e, 0x82, 0x65, 0xd8, 0x9d];
        let ssid = b"BL618-SoftAP";
        let pass = b"testpassphrase123";
        let gtk = [0x42u8; 16];

        let cfg = SoftApConfig {
            ssid,
            channel: 6,
            beacon_interval_tu: 100,
            passphrase: Some(pass),
        };
        let mut ap = SoftAp::new(bssid, &cfg, gtk).expect("SoftAp init");

        // 1. Beacon contains SSID, DS channel 6, and RSN IE.
        let mut beacon = [0u8; 160];
        let blen = ap.build_beacon_or_probe_resp(0x80, &[0xFF; 6], 1000, &mut beacon);
        assert!(blen > 60);
        assert_eq!(beacon[0], 0x80);

        let mut tx1 = [0u8; 256];
        let mut tx2 = [0u8; 256];
        let mut rx_eth = [0u8; 1536];

        // 2. Open System Auth seq 1 -> seq 2.
        let mut auth1 = [0u8; 30];
        auth1[0] = 0xB0;
        auth1[4..10].copy_from_slice(&bssid);
        auth1[10..16].copy_from_slice(&sta);
        auth1[16..22].copy_from_slice(&bssid);
        auth1[26..28].copy_from_slice(&1u16.to_le_bytes());
        assert_eq!(
            ap.handle_rx_frame(&auth1, 2000, &mut tx1, &mut tx2, &mut rx_eth),
            SoftApEvent::TxMgmt(30)
        );
        assert_eq!(u16::from_le_bytes([tx1[26], tx1[27]]), 2);

        // 3. Assoc Req -> Assoc Resp + EAPOL-Key M1.
        let mut assoc = [0u8; 32];
        assoc[0] = 0x00;
        assoc[4..10].copy_from_slice(&bssid);
        assoc[10..16].copy_from_slice(&sta);
        assoc[16..22].copy_from_slice(&bssid);
        let (assoc_len, m1_len) =
            match ap.handle_rx_frame(&assoc, 3000, &mut tx1, &mut tx2, &mut rx_eth) {
                SoftApEvent::TxMgmtPair(a, b) => (a, b),
                other => panic!("expected TxMgmtPair, got {other:?}"),
            };
        assert_eq!(tx1[0], 0x10);
        assert!(assoc_len > 30);
        assert_eq!(m1_len, 32 + 99);
        let m1_ep = &tx2[32..m1_len];
        let mut anonce = [0u8; 32];
        anonce.copy_from_slice(&m1_ep[17..49]);

        // 4. STA derives PTK and sends M2 -> AP verifies and returns M3 with wrapped GTK.
        let pmk = derive_pmk(pass, ssid, &mut SoftCrypto).expect("soft pbkdf2");
        let snonce = [0x99u8; 32];
        let sta_ptk =
            derive_ptk(&pmk, &bssid, &sta, &anonce, &snonce, &mut SoftCrypto).expect("soft ptk");

        let mut m2_mpdu = [0u8; 32 + 99];
        m2_mpdu[0] = 0x08;
        m2_mpdu[1] = 0x01; // ToDS=1
        m2_mpdu[4..10].copy_from_slice(&bssid);
        m2_mpdu[10..16].copy_from_slice(&sta);
        m2_mpdu[16..22].copy_from_slice(&bssid);
        m2_mpdu[24..32].copy_from_slice(&[0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00, 0x88, 0x8E]);
        let ep2 = &mut m2_mpdu[32..];
        ep2[0] = 2;
        ep2[1] = 3;
        ep2[2..4].copy_from_slice(&95u16.to_be_bytes());
        ep2[4] = 2;
        ep2[5..7].copy_from_slice(&0x010Au16.to_be_bytes());
        ep2[7..9].copy_from_slice(&16u16.to_be_bytes());
        ep2[9..17].copy_from_slice(&m1_ep[9..17]);
        ep2[17..49].copy_from_slice(&snonce);
        let mic2 = eapol_key_mic(&sta_ptk.kck, ep2, &mut SoftCrypto).expect("soft hmac");
        ep2[81..97].copy_from_slice(&mic2);

        let m3_len = match ap.handle_rx_frame(&m2_mpdu, 4000, &mut tx1, &mut tx2, &mut rx_eth) {
            SoftApEvent::TxMgmt(n) => n,
            other => panic!("expected M3 TxMgmt, got {other:?}"),
        };
        let m3_ep = &tx1[32..m3_len];
        assert!(verify_eapol_key_mic(&sta_ptk.kck, m3_ep, &mut SoftCrypto));
        let kd_len = u16::from_be_bytes([m3_ep[97], m3_ep[98]]) as usize;
        let mut unwrapped = [0u8; 64];
        let ulen = aes_key_unwrap(
            &sta_ptk.kek,
            &m3_ep[99..99 + kd_len],
            &mut unwrapped,
            &mut SoftCrypto,
        )
        .expect("unwrap M3 GTK");
        assert_eq!(parse_gtk_kde(&unwrapped[..ulen]), Some((1, gtk)));

        // 5. STA sends M4 -> AP authorizes station.
        let mut m4_mpdu = [0u8; 32 + 99];
        m4_mpdu[0] = 0x08;
        m4_mpdu[1] = 0x01;
        m4_mpdu[4..10].copy_from_slice(&bssid);
        m4_mpdu[10..16].copy_from_slice(&sta);
        m4_mpdu[16..22].copy_from_slice(&bssid);
        m4_mpdu[24..32].copy_from_slice(&[0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00, 0x88, 0x8E]);
        let ep4 = &mut m4_mpdu[32..];
        ep4[0] = 2;
        ep4[1] = 3;
        ep4[2..4].copy_from_slice(&95u16.to_be_bytes());
        ep4[4] = 2;
        ep4[5..7].copy_from_slice(&0x030Au16.to_be_bytes());
        ep4[9..17].copy_from_slice(&m3_ep[9..17]);
        let mic4 = eapol_key_mic(&sta_ptk.kck, ep4, &mut SoftCrypto).expect("soft hmac");
        ep4[81..97].copy_from_slice(&mic4);
        assert_eq!(
            ap.handle_rx_frame(&m4_mpdu, 5000, &mut tx1, &mut tx2, &mut rx_eth),
            SoftApEvent::None
        );
        assert_eq!(ap.authorized_count(), 1);

        // 6. Bidirectional encrypted CCMP data exchange: STA -> AP and AP -> STA.
        let mut sta_ccmp = CcmpSession::new(Pairwise::Host(sta_ptk.tk), Some((1, gtk)));
        let mut sta_data = [0u8; 256];
        let mut hdr = [0u8; 24];
        hdr[0] = 0x08;
        hdr[1] = 0x01; // ToDS=1
        hdr[4..10].copy_from_slice(&bssid);
        hdr[10..16].copy_from_slice(&sta);
        hdr[16..22].copy_from_slice(&bssid);
        let dlen = sta_ccmp
            .encrypt_data_mpdu(&hdr, 12, &mut sta_data, &mut SoftCrypto, |b| {
                b[0..6].copy_from_slice(&[0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00]);
                b[6..12].copy_from_slice(&[0x08, 0x00, 0xDE, 0xAD, 0xBE, 0xEF]);
            })
            .expect("encrypt STA->AP");
        assert_eq!(
            ap.handle_rx_frame(&sta_data[..dlen], 6000, &mut tx1, &mut tx2, &mut rx_eth),
            SoftApEvent::RxEthernet(18)
        );
        assert_eq!(&rx_eth[12..18], &[0x08, 0x00, 0xDE, 0xAD, 0xBE, 0xEF]);

        let mut ap_eth = [0u8; 18];
        ap_eth[0..6].copy_from_slice(&sta);
        ap_eth[6..12].copy_from_slice(&bssid);
        ap_eth[12..18].copy_from_slice(&[0x08, 0x00, 0xCA, 0xFE, 0xBA, 0xBE]);
        let mut ap_mpdu = [0u8; 256];
        let alen = ap
            .build_tx_ethernet(&ap_eth, &mut ap_mpdu)
            .expect("encrypt AP->STA");
        let (ahdr, abody) = ap_mpdu[..alen].split_at_mut(24);
        let (plain, pn) = sta_ccmp
            .decrypt_data_mpdu(
                ahdr,
                abody,
                #[cfg(feature = "wifi-ht")]
                super::super::RxStatus(0),
                &mut SoftCrypto,
            )
            .expect("decrypt AP->STA");
        assert!(sta_ccmp.release(pn).is_some());
        assert_eq!(&plain[6..12], &[0x08, 0x00, 0xCA, 0xFE, 0xBA, 0xBE]);
    }

    #[test]
    fn softap_retransmits_m1_and_reclaims_abandoned_and_idle_stations() {
        let bssid = [0x02, 0xB6, 0x16, 0x11, 0x22, 0x33];
        let cfg = SoftApConfig {
            ssid: b"BL618-Test",
            channel: 6,
            beacon_interval_tu: 100,
            passphrase: Some(b"testpassphrase123"),
        };
        let mut ap = SoftAp::new(bssid, &cfg, [0x55; 16]).unwrap();
        let mut tx1 = [0u8; 256];
        let mut tx2 = [0u8; 256];
        let mut rx_eth = [0u8; 1536];

        // Fill all 4 slots with stations that stop after Auth.
        for i in 0u8..4 {
            let sta = [0x02, 0, 0, 0, 0, i + 1];
            let mut auth = [0u8; 30];
            auth[0] = 0xB0;
            auth[4..10].copy_from_slice(&bssid);
            auth[10..16].copy_from_slice(&sta);
            auth[16..22].copy_from_slice(&bssid);
            auth[26..28].copy_from_slice(&1u16.to_le_bytes());
            assert_eq!(
                ap.handle_rx_frame(&auth, 1_000, &mut tx1, &mut tx2, &mut rx_eth),
                SoftApEvent::TxMgmt(30)
            );
        }
        // A 5th station is rejected while all 4 are fresh, then accepted after HANDSHAKE_TIMEOUT_US.
        let sta5 = [0x02, 0, 0, 0, 0, 5];
        let mut auth5 = [0u8; 30];
        auth5[0] = 0xB0;
        auth5[4..10].copy_from_slice(&bssid);
        auth5[10..16].copy_from_slice(&sta5);
        auth5[16..22].copy_from_slice(&bssid);
        auth5[26..28].copy_from_slice(&1u16.to_le_bytes());
        assert_eq!(
            ap.handle_rx_frame(&auth5, 2_000, &mut tx1, &mut tx2, &mut rx_eth),
            SoftApEvent::None
        );
        let t_expire = 1_000 + HANDSHAKE_TIMEOUT_US;
        assert_eq!(
            ap.handle_rx_frame(&auth5, t_expire, &mut tx1, &mut tx2, &mut rx_eth),
            SoftApEvent::TxMgmt(30)
        );

        // Assoc puts sta5 in WaitM2; verify 3 bounded M1 retransmissions then Idle.
        let mut assoc5 = [0u8; 32];
        assoc5[0] = 0x00;
        assoc5[4..10].copy_from_slice(&bssid);
        assoc5[10..16].copy_from_slice(&sta5);
        assoc5[16..22].copy_from_slice(&bssid);
        assert!(matches!(
            ap.handle_rx_frame(&assoc5, t_expire + 1_000, &mut tx1, &mut tx2, &mut rx_eth),
            SoftApEvent::TxMgmtPair(_, _)
        ));
        for r in 1..=u64::from(MAX_HANDSHAKE_RETRIES) {
            let t = t_expire + 1_000 + r * HANDSHAKE_RETRY_US;
            assert!(ap.poll_handshake_retransmit(t, &mut tx1).is_some());
        }
        // Next tick exhausts retries and returns station to Idle.
        let t_done = t_expire + 1_000 + (u64::from(MAX_HANDSHAKE_RETRIES) + 1) * HANDSHAKE_RETRY_US;
        assert!(ap.poll_handshake_retransmit(t_done, &mut tx1).is_none());
        assert!(ap.find_station(&sta5).is_none());
    }
}
