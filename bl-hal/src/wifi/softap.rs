//! Pure-Rust IEEE 802.11 SoftAP (Access Point) state machine supporting Open and
//! WPA2-PSK (AES-CCMP) networks with up to four concurrent stations.

use super::{Error, RATE_1M_DSSS, RATE_24M_OFDM, SUPPORTED_RATES_IE, Wifi, mtime_now_us, pac, rf};
#[cfg(feature = "wifi-net")]
use crate::crypto::Error as CryptoError;
#[cfg(feature = "wifi-net")]
use crate::wifi_wpa2::{
    CIPHER_CCMP, CcmpSession, CryptoBackend, Pairwise, Ptk, SoftCrypto, aes_key_wrap, build_rsn_ie,
    derive_pmk, derive_ptk, eapol_key_mic, verify_eapol_key_mic,
};
#[cfg(all(feature = "wifi-net", feature = "wifi-wpa3"))]
use crate::wifi_wpa3::{
    SaeCommit, SaeKeys, SaeSession, build_wpa3_rsn_ie, derive_pt_h2e, derive_ptk_sha256,
    derive_pwe_hnp, eapol_key_mic_cmac, verify_eapol_key_mic_cmac,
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

/// Independent TRNG-sourced secrets for a [`SoftAp`] BSS.
///
/// `secret` must never be derived from `gtk` (which is distributed to all authorized clients).
pub struct SoftApEntropy {
    /// Group Temporal Key (distributed in EAPOL-Key M3).
    pub gtk: [u8; 16],
    /// Integrity Group Temporal Key for PMF/WPA3 (independent of `gtk`).
    pub igtk: [u8; 16],
    /// Private AP-only key used to derive ANonces and SAE ephemeral scalars (never shared).
    pub secret: [u8; 32],
}

/// Security mode for a SoftAP BSS.
#[non_exhaustive]
#[derive(Clone, Copy)]
pub enum SoftApSecurity<'a> {
    /// Open (unencrypted) network.
    Open,
    /// WPA2-Personal (CCMP + PBKDF2-HMAC-SHA1).
    #[cfg(feature = "wifi-net")]
    Wpa2Psk(&'a [u8]),
    /// WPA3-Personal (SAE Group 19 H2E + H&P fallback, AKM 8, PMF required).
    #[cfg(all(feature = "wifi-net", feature = "wifi-wpa3"))]
    Wpa3Sae(&'a [u8]),
    #[cfg(not(feature = "wifi-net"))]
    #[doc(hidden)]
    _Phantom(core::marker::PhantomData<&'a ()>),
}

/// Configuration for starting a SoftAP BSS.
#[derive(Clone, Copy)]
pub struct SoftApConfig<'a> {
    /// Network name (1..=32 bytes).
    pub ssid: &'a [u8],
    /// 2.4 GHz channel (`1..=13`).
    pub channel: u8,
    /// Beacon interval in TUs (1 TU = 1024 µs; typically 100).
    pub beacon_interval_tu: u16,
    /// BSS security mode (`Open`, `Wpa2Psk`, or `Wpa3Sae`).
    pub security: SoftApSecurity<'a>,
}

/// Authenticated AKM state carried from Authentication through the 4-way handshake.
#[cfg(feature = "wifi-net")]
enum StationAkm {
    Psk,
    #[cfg(feature = "wifi-wpa3")]
    Sae {
        pmk: crate::crypto::SecretBuf<32>,
        pmkid: [u8; 16],
    },
}

#[cfg(feature = "wifi-net")]
impl StationAkm {
    #[cfg(feature = "wifi-wpa3")]
    fn is_sae(&self) -> bool {
        matches!(self, Self::Sae { .. })
    }

    #[cfg(not(feature = "wifi-wpa3"))]
    fn is_sae(&self) -> bool {
        false
    }

    fn pmkid(&self) -> Option<[u8; 16]> {
        match self {
            Self::Psk => None,
            #[cfg(feature = "wifi-wpa3")]
            Self::Sae { pmkid, .. } => Some(*pmkid),
        }
    }
}

/// Security state of a single SoftAP client.
#[allow(clippy::large_enum_variant)]
enum StationState {
    Idle,
    #[cfg(all(feature = "wifi-net", feature = "wifi-wpa3"))]
    SaeCommitted {
        sae: SaeSession,
        peer_commit: SaeCommit,
        keys: SaeKeys,
    },
    Authenticated {
        #[cfg(feature = "wifi-net")]
        akm: Option<StationAkm>,
    },
    #[cfg(feature = "wifi-net")]
    WaitM2 {
        anonce: [u8; 32],
        akm: StationAkm,
        replay: u64,
        last_tx_us: u64,
        retries: u8,
    },
    #[cfg(feature = "wifi-net")]
    WaitM4 {
        anonce: [u8; 32],
        ptk: Ptk,
        is_sae: bool,
        replay: u64,
        last_tx_us: u64,
        retries: u8,
    },
    Authorized(Link),
}

/// Protection of an authorized station's frames.
#[allow(clippy::large_enum_variant)]
enum Link {
    Open,
    /// CCMP for data frames only.
    #[cfg(feature = "wifi-net")]
    Ccmp(CcmpSession),
    /// CCMP for data and management frames (PMF).
    #[cfg(feature = "wifi-net")]
    CcmpPmf(CcmpSession),
}

#[cfg(feature = "wifi-net")]
impl Link {
    fn session(&mut self) -> Option<&mut CcmpSession> {
        match self {
            Self::Open => None,
            Self::Ccmp(session) | Self::CcmpPmf(session) => Some(session),
        }
    }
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

    fn is_authorized(&self) -> bool {
        matches!(self.state, StationState::Authorized(_))
    }
}

/// Station slots a frame goes to, as a bit set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Recipients(u8);

const _: () = assert!(MAX_STATIONS <= u8::BITS as usize);

impl Iterator for Recipients {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        if self.0 == 0 {
            return None;
        }
        let idx = self.0.trailing_zeros() as usize;
        self.0 &= self.0 - 1;
        Some(idx)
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

#[cfg(all(feature = "wifi-net", feature = "wifi-wpa3"))]
struct SecretPoint(p256::AffinePoint);

#[cfg(all(feature = "wifi-net", feature = "wifi-wpa3"))]
impl Drop for SecretPoint {
    fn drop(&mut self) {
        self.0 = p256::AffinePoint::IDENTITY;
    }
}

#[allow(clippy::large_enum_variant)]
enum SoftApKeyState {
    Open,
    #[cfg(feature = "wifi-net")]
    Wpa2Psk {
        pmk: crate::crypto::SecretBuf<32>,
    },
    #[cfg(all(feature = "wifi-net", feature = "wifi-wpa3"))]
    Wpa3Sae {
        pt_h2e: SecretPoint,
        passphrase: crate::crypto::SecretBuf<64>,
        pass_len: u8,
        igtk: crate::crypto::SecretBuf<16>,
    },
}

/// Pure-Rust SoftAP BSS state (beacon timer, client table, and optional WPA2/WPA3 keys).
pub struct SoftAp {
    bssid: [u8; 6],
    ssid: [u8; 32],
    ssid_len: u8,
    channel: u8,
    beacon_interval_tu: u16,
    last_beacon_us: u64,
    seq: u16,
    security: SoftApKeyState,
    #[cfg(feature = "wifi-net")]
    gtk: crate::crypto::SecretBuf<16>,
    #[cfg(feature = "wifi-net")]
    ap_secret: crate::crypto::SecretBuf<32>,
    #[cfg(feature = "wifi-net")]
    nonce_counter: u64,
    stations: [Station; MAX_STATIONS],
}

/// Whether a protected Deauth or Disassoc carries a valid, fresh CCMP MIC.
#[cfg(feature = "wifi-net")]
fn authenticate_mgmt(
    session: &mut CcmpSession,
    mpdu: &[u8],
    crypto: &mut impl CryptoBackend,
) -> bool {
    // 42 bytes plus vendor elements. A longer frame is ignored and the station idles out.
    let mut buf = [0u8; 128];
    let Some(frame) = buf.get_mut(..mpdu.len()) else {
        return false;
    };
    frame.copy_from_slice(mpdu);
    let (hdr, body) = frame.split_at_mut(24);
    session
        .decrypt_data_mpdu(
            hdr,
            body,
            #[cfg(feature = "wifi-ht")]
            super::RxStatus(0),
            crypto,
        )
        .is_some_and(|(_, pn)| session.release(pn).is_some())
}

impl SoftAp {
    /// Initialize SoftAP state. For WPA2-PSK, precomputes PMK; for WPA3-SAE, precomputes
    /// the H2E Password Element (`PT`). All fields of `entropy` should come from TRNG.
    pub fn new(
        bssid: [u8; 6],
        cfg: &SoftApConfig<'_>,
        entropy: SoftApEntropy,
    ) -> Result<Self, Error> {
        if cfg.ssid.is_empty() || cfg.ssid.len() > 32 || !(1..=13).contains(&cfg.channel) {
            return Err(Error::InvalidChannel);
        }
        let mut ssid = [0u8; 32];
        ssid[..cfg.ssid.len()].copy_from_slice(cfg.ssid);
        let security = match cfg.security {
            SoftApSecurity::Open => SoftApKeyState::Open,
            #[cfg(not(feature = "wifi-net"))]
            SoftApSecurity::_Phantom(_) => SoftApKeyState::Open,
            #[cfg(feature = "wifi-net")]
            SoftApSecurity::Wpa2Psk(pass) => SoftApKeyState::Wpa2Psk {
                pmk: crate::crypto::SecretBuf::new(
                    derive_pmk(pass, cfg.ssid, &mut SoftCrypto)
                        .map_err(|_| Error::ConnectFailed)?,
                ),
            },
            #[cfg(all(feature = "wifi-net", feature = "wifi-wpa3"))]
            SoftApSecurity::Wpa3Sae(pass) => {
                if pass.is_empty() || pass.len() > 64 {
                    return Err(Error::ConnectFailed);
                }
                let pt_h2e = derive_pt_h2e(pass, cfg.ssid, b"", &mut SoftCrypto)
                    .map_err(|_| Error::ConnectFailed)?;
                let mut pbuf = crate::crypto::SecretBuf::<64>::zeroed();
                pbuf[..pass.len()].copy_from_slice(pass);
                SoftApKeyState::Wpa3Sae {
                    pt_h2e: SecretPoint(pt_h2e),
                    passphrase: pbuf,
                    pass_len: pass.len() as u8,
                    igtk: crate::crypto::SecretBuf::new(entropy.igtk),
                }
            }
        };
        #[cfg(not(feature = "wifi-net"))]
        let _ = entropy;

        Ok(Self {
            bssid,
            ssid,
            ssid_len: cfg.ssid.len() as u8,
            channel: cfg.channel,
            beacon_interval_tu: cfg.beacon_interval_tu.max(20),
            last_beacon_us: 0,
            seq: 1,
            security,
            #[cfg(feature = "wifi-net")]
            gtk: crate::crypto::SecretBuf::new(entropy.gtk),
            #[cfg(feature = "wifi-net")]
            ap_secret: crate::crypto::SecretBuf::new(entropy.secret),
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
        self.stations.iter().filter(|s| s.is_authorized()).count()
    }

    fn is_protected_bss(&self) -> bool {
        !matches!(self.security, SoftApKeyState::Open)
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
        let cap: u16 = if self.is_protected_bss() {
            0x0031
        } else {
            0x0021
        };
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

        // RSN IE (48) for WPA2-PSK or WPA3-SAE (+ RSNXE Element ID 244 bit 5 = H2E)
        match &self.security {
            SoftApKeyState::Open => {}
            #[cfg(feature = "wifi-net")]
            SoftApKeyState::Wpa2Psk { .. } => {
                let rsn = build_rsn_ie(CIPHER_CCMP);
                out[pos..pos + rsn.len()].copy_from_slice(&rsn);
                pos += rsn.len();
            }
            #[cfg(all(feature = "wifi-net", feature = "wifi-wpa3"))]
            SoftApKeyState::Wpa3Sae { .. } => {
                let rsn = build_wpa3_rsn_ie(CIPHER_CCMP);
                out[pos..pos + rsn.len()].copy_from_slice(&rsn);
                pos += rsn.len();
                out[pos..pos + 3].copy_from_slice(&[244, 1, 0x20]);
                pos += 3;
            }
        }
        pos
    }

    /// Reclaim stations that abandoned authentication/handshake or went silent.
    pub fn expire_stations(&mut self, now_us: u64) {
        for s in &mut self.stations {
            let timeout = match s.state {
                StationState::Idle => continue,
                StationState::Authorized(_) => IDLE_TIMEOUT_US,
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
                    last_tx_us,
                    retries,
                    ..
                } if now_us.wrapping_sub(last_tx_us) >= HANDSHAKE_RETRY_US => {
                    if retries >= MAX_HANDSHAKE_RETRIES {
                        self.stations[idx].state = StationState::Idle;
                        continue;
                    }
                    let StationState::WaitM2 {
                        anonce,
                        akm,
                        replay,
                        retries,
                        ..
                    } = core::mem::replace(&mut self.stations[idx].state, StationState::Idle)
                    else {
                        unreachable!();
                    };
                    let next_replay = replay + 1;
                    let len = self.build_eapol_m1(&mac, next_replay, &anonce, akm.pmkid(), tx_mpdu);
                    self.stations[idx].state = StationState::WaitM2 {
                        anonce,
                        akm,
                        replay: next_replay,
                        last_tx_us: now_us,
                        retries: retries + 1,
                    };
                    return Some(len);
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
                        is_sae,
                        replay,
                        retries,
                        ..
                    } = core::mem::replace(&mut self.stations[idx].state, StationState::Idle)
                    else {
                        unreachable!();
                    };
                    let next_replay = replay + 1;
                    let built = self.build_eapol_m3(
                        &mac,
                        &ptk,
                        &anonce,
                        next_replay,
                        is_sae,
                        tx_mpdu,
                        &mut SoftCrypto,
                    );
                    self.stations[idx].state = StationState::WaitM4 {
                        anonce,
                        ptk,
                        is_sae,
                        replay: next_replay,
                        last_tx_us: now_us,
                        retries: retries + 1,
                    };
                    if let Ok(len) = built {
                        return Some(len);
                    }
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

    /// Process one received 802.11 MPDU (without 4-byte FCS) using software crypto.
    pub fn handle_rx_frame(
        &mut self,
        mpdu: &[u8],
        tsf_us: u64,
        tx_mgmt: &mut [u8],
        tx_second: &mut [u8],
        rx_eth: &mut [u8],
    ) -> SoftApEvent {
        #[cfg(feature = "wifi-net")]
        {
            self.handle_rx_frame_with_crypto(
                mpdu,
                tsf_us,
                tx_mgmt,
                tx_second,
                rx_eth,
                &mut SoftCrypto,
            )
        }
        #[cfg(not(feature = "wifi-net"))]
        {
            self.handle_rx_frame_open(mpdu, tsf_us, tx_mgmt, tx_second, rx_eth)
        }
    }

    /// Process one received 802.11 MPDU (without 4-byte FCS) using `crypto` (hardware `SEC_ENG`/PKA
    /// on silicon or `SoftCrypto` in host tests).
    #[cfg(feature = "wifi-net")]
    pub fn handle_rx_frame_with_crypto(
        &mut self,
        mpdu: &[u8],
        tsf_us: u64,
        tx_mgmt: &mut [u8],
        tx_second: &mut [u8],
        rx_eth: &mut [u8],
        crypto: &mut impl CryptoBackend,
    ) -> SoftApEvent {
        self.handle_rx_frame_inner(mpdu, tsf_us, tx_mgmt, tx_second, rx_eth, crypto)
    }

    #[cfg(not(feature = "wifi-net"))]
    fn handle_rx_frame_open(
        &mut self,
        mpdu: &[u8],
        tsf_us: u64,
        tx_mgmt: &mut [u8],
        tx_second: &mut [u8],
        rx_eth: &mut [u8],
    ) -> SoftApEvent {
        let _ = tx_second;
        if mpdu.len() < 24 {
            return SoftApEvent::None;
        }
        let fc0 = mpdu[0];
        let fc1 = mpdu[1];
        let da = &mpdu[4..10];
        let sa: [u8; 6] = mpdu[10..16].try_into().unwrap();
        match fc0 {
            0x40 => {
                if da != self.bssid && da != [0xFF; 6] {
                    return SoftApEvent::None;
                }
                if mpdu.len() >= 26 && mpdu[24] == 0 {
                    let req_len = usize::from(mpdu[25]);
                    if req_len != 0
                        && (26 + req_len > mpdu.len()
                            || mpdu[26..26 + req_len] != self.ssid[..usize::from(self.ssid_len)])
                    {
                        return SoftApEvent::None;
                    }
                }
                SoftApEvent::TxMgmt(self.build_beacon_or_probe_resp(0x50, &sa, tsf_us, tx_mgmt))
            }
            0xB0 if mpdu.len() >= 30 && da == self.bssid => {
                let algo = u16::from_le_bytes([mpdu[24], mpdu[25]]);
                let seq = u16::from_le_bytes([mpdu[26], mpdu[27]]);
                if algo != 0 || seq != 1 {
                    return SoftApEvent::None;
                }
                let Some(idx) = self.find_or_alloc_station(sa, tsf_us) else {
                    return SoftApEvent::None;
                };
                self.stations[idx].state = StationState::Authenticated {};
                tx_mgmt[0..30].fill(0);
                tx_mgmt[0] = 0xB0;
                tx_mgmt[4..10].copy_from_slice(&sa);
                tx_mgmt[10..16].copy_from_slice(&self.bssid);
                tx_mgmt[16..22].copy_from_slice(&self.bssid);
                tx_mgmt[22..24].copy_from_slice(&self.next_seq());
                tx_mgmt[26..28].copy_from_slice(&2u16.to_le_bytes());
                SoftApEvent::TxMgmt(30)
            }
            0x00 if mpdu.len() >= 28 && da == self.bssid => {
                let Some(idx) = self.find_station(&sa) else {
                    return SoftApEvent::None;
                };
                if !matches!(self.stations[idx].state, StationState::Authenticated {}) {
                    return SoftApEvent::None;
                }
                self.stations[idx].last_seen_us = tsf_us;
                let aid = self.stations[idx].aid;
                tx_mgmt[0..30].fill(0);
                tx_mgmt[0] = 0x10;
                tx_mgmt[4..10].copy_from_slice(&sa);
                tx_mgmt[10..16].copy_from_slice(&self.bssid);
                tx_mgmt[16..22].copy_from_slice(&self.bssid);
                tx_mgmt[22..24].copy_from_slice(&self.next_seq());
                tx_mgmt[24..26].copy_from_slice(&0x0021u16.to_le_bytes());
                tx_mgmt[28..30].copy_from_slice(&(0xC000 | aid).to_le_bytes());
                let mut pos = 30usize;
                tx_mgmt[pos] = 1;
                tx_mgmt[pos + 1] = SUPPORTED_RATES_IE.len() as u8;
                tx_mgmt[pos + 2..pos + 2 + SUPPORTED_RATES_IE.len()]
                    .copy_from_slice(&SUPPORTED_RATES_IE);
                pos += 2 + SUPPORTED_RATES_IE.len();
                self.stations[idx].state = StationState::Authorized(Link::Open);
                SoftApEvent::TxMgmt(pos)
            }
            0xC0 | 0xA0 if da == self.bssid => {
                if let Some(idx) = self.find_station(&sa) {
                    self.stations[idx].state = StationState::Idle;
                }
                SoftApEvent::None
            }
            0x08 | 0x88 if (fc1 & 0x03) == 0x01 && da == self.bssid => {
                let hdr_len = if (fc0 & 0x80) != 0 { 26 } else { 24 };
                if mpdu.len() < hdr_len + 8 || (fc1 & 0x40) != 0 {
                    return SoftApEvent::None;
                }
                let Some(idx) = self.find_station(&sa) else {
                    return SoftApEvent::None;
                };
                if !matches!(self.stations[idx].state, StationState::Authorized(_)) {
                    return SoftApEvent::None;
                }
                let dst_eth = &mpdu[16..22];
                let llc = &mpdu[hdr_len..];
                if llc.len() < 8 || llc[0..6] != [0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00] {
                    return SoftApEvent::None;
                }
                let payload = &llc[6..];
                let eth_len = 12 + payload.len();
                if eth_len > rx_eth.len() {
                    return SoftApEvent::None;
                }
                self.stations[idx].last_seen_us = tsf_us;
                rx_eth[0..6].copy_from_slice(dst_eth);
                rx_eth[6..12].copy_from_slice(&sa);
                rx_eth[12..eth_len].copy_from_slice(payload);
                SoftApEvent::RxEthernet(eth_len)
            }
            _ => SoftApEvent::None,
        }
    }

    #[cfg(feature = "wifi-net")]
    fn handle_rx_frame_inner(
        &mut self,
        mpdu: &[u8],
        tsf_us: u64,
        tx_mgmt: &mut [u8],
        tx_second: &mut [u8],
        rx_eth: &mut [u8],
        crypto: &mut impl CryptoBackend,
    ) -> SoftApEvent {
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
            // Authentication (Open System for Open/WPA2; SAE for WPA3-SAE)
            0xB0 if mpdu.len() >= 30 && da == self.bssid => {
                let algo = u16::from_le_bytes([mpdu[24], mpdu[25]]);
                let seq = u16::from_le_bytes([mpdu[26], mpdu[27]]);
                #[cfg(feature = "wifi-wpa3")]
                let status = u16::from_le_bytes([mpdu[28], mpdu[29]]);

                #[cfg(feature = "wifi-wpa3")]
                if matches!(self.security, SoftApKeyState::Wpa3Sae { .. }) {
                    if algo != 3 {
                        return SoftApEvent::None;
                    }
                    if seq == 1 && (status == 126 || status == 0) && mpdu.len() >= 30 + 98 {
                        // Under PMF, never let an unauthenticated Commit clobber a live Authorized station.
                        if let Some(existing) = self.find_station(&sa)
                            && matches!(
                                self.stations[existing].state,
                                StationState::Authorized(Link::CcmpPmf(_))
                            )
                        {
                            return SoftApEvent::None;
                        }
                        let Some(peer_commit) = SaeCommit::from_bytes(&mpdu[30..30 + 98]) else {
                            return SoftApEvent::None;
                        };
                        let sae_h2e = status == 126;
                        let rand_seed =
                            crate::crypto::SecretBuf::new(self.next_anonce(tsf_us, &sa));
                        let mask_seed =
                            crate::crypto::SecretBuf::new(self.next_anonce(tsf_us ^ 0xA5A5, &sa));
                        let sae = match &self.security {
                            SoftApKeyState::Wpa3Sae {
                                pt_h2e,
                                passphrase,
                                pass_len,
                                ..
                            } => {
                                if sae_h2e {
                                    SaeSession::from_pt(
                                        &pt_h2e.0,
                                        &self.bssid,
                                        &sa,
                                        *rand_seed,
                                        *mask_seed,
                                        crypto,
                                    )
                                } else {
                                    let pwe = derive_pwe_hnp(
                                        &passphrase[..usize::from(*pass_len)],
                                        &self.bssid,
                                        &sa,
                                        crypto,
                                    )
                                    .ok()
                                    .flatten();
                                    pwe.and_then(|p| {
                                        SaeSession::new(p, *rand_seed, *mask_seed, crypto)
                                    })
                                }
                            }
                            _ => None,
                        };
                        let Some(sae) = sae else {
                            return SoftApEvent::None;
                        };
                        let Some(keys) = sae.process_peer_commit(&peer_commit, crypto) else {
                            return SoftApEvent::None;
                        };
                        let Some(idx) = self.find_or_alloc_station(sa, tsf_us) else {
                            return SoftApEvent::None;
                        };
                        let own_commit = sae.own_commit().to_bytes();
                        self.stations[idx].state = StationState::SaeCommitted {
                            sae,
                            peer_commit,
                            keys,
                        };
                        tx_mgmt[0..30 + 98].fill(0);
                        tx_mgmt[0] = 0xB0;
                        tx_mgmt[4..10].copy_from_slice(&sa);
                        tx_mgmt[10..16].copy_from_slice(&self.bssid);
                        tx_mgmt[16..22].copy_from_slice(&self.bssid);
                        tx_mgmt[22..24].copy_from_slice(&self.next_seq());
                        tx_mgmt[24..26].copy_from_slice(&3u16.to_le_bytes());
                        tx_mgmt[26..28].copy_from_slice(&1u16.to_le_bytes());
                        tx_mgmt[28..30].copy_from_slice(&status.to_le_bytes());
                        tx_mgmt[30..30 + 98].copy_from_slice(&own_commit);
                        return SoftApEvent::TxMgmt(30 + 98);
                    }
                    if seq == 2 && status == 0 && mpdu.len() >= 30 + 34 {
                        let Some(idx) = self.find_station(&sa) else {
                            return SoftApEvent::None;
                        };
                        // Check state BEFORE taking ownership so duplicate Confirms never clobber
                        // an Authenticated, WaitM2, WaitM4, or Authorized station.
                        if !matches!(self.stations[idx].state, StationState::SaeCommitted { .. }) {
                            return SoftApEvent::None;
                        }
                        let StationState::SaeCommitted {
                            mut sae,
                            peer_commit,
                            keys,
                        } = core::mem::replace(&mut self.stations[idx].state, StationState::Idle)
                        else {
                            unreachable!();
                        };
                        if !sae.verify_peer_confirm(
                            &keys.kck,
                            &peer_commit,
                            &mpdu[30..30 + 34],
                            crypto,
                        ) {
                            return SoftApEvent::None;
                        }
                        let Some(own_confirm) = sae.build_confirm(&keys.kck, &peer_commit, crypto)
                        else {
                            return SoftApEvent::None;
                        };
                        let pmk = crate::crypto::SecretBuf::new(keys.pmk);
                        let pmkid = keys.pmkid;
                        self.stations[idx].last_seen_us = tsf_us;
                        self.stations[idx].state = StationState::Authenticated {
                            akm: Some(StationAkm::Sae { pmk, pmkid }),
                        };
                        tx_mgmt[0..30 + 34].fill(0);
                        tx_mgmt[0] = 0xB0;
                        tx_mgmt[4..10].copy_from_slice(&sa);
                        tx_mgmt[10..16].copy_from_slice(&self.bssid);
                        tx_mgmt[16..22].copy_from_slice(&self.bssid);
                        tx_mgmt[22..24].copy_from_slice(&self.next_seq());
                        tx_mgmt[24..26].copy_from_slice(&3u16.to_le_bytes());
                        tx_mgmt[26..28].copy_from_slice(&2u16.to_le_bytes());
                        tx_mgmt[28..30].copy_from_slice(&0u16.to_le_bytes());
                        tx_mgmt[30..30 + 34].copy_from_slice(&own_confirm);
                        return SoftApEvent::TxMgmt(30 + 34);
                    }
                    return SoftApEvent::None;
                }

                if algo != 0 || seq != 1 {
                    return SoftApEvent::None;
                }
                let Some(idx) = self.find_or_alloc_station(sa, tsf_us) else {
                    return SoftApEvent::None;
                };
                self.stations[idx].state = StationState::Authenticated {
                    akm: self.is_protected_bss().then_some(StationAkm::Psk),
                };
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
                if !matches!(self.stations[idx].state, StationState::Authenticated { .. }) {
                    return SoftApEvent::None;
                }
                self.stations[idx].last_seen_us = tsf_us;
                let aid = self.stations[idx].aid;
                tx_mgmt[0..30].fill(0);
                tx_mgmt[0] = 0x10; // Assoc Resp
                tx_mgmt[4..10].copy_from_slice(&sa);
                tx_mgmt[10..16].copy_from_slice(&self.bssid);
                tx_mgmt[16..22].copy_from_slice(&self.bssid);
                tx_mgmt[22..24].copy_from_slice(&self.next_seq());
                let cap: u16 = if self.is_protected_bss() {
                    0x0031
                } else {
                    0x0021
                };
                tx_mgmt[24..26].copy_from_slice(&cap.to_le_bytes());
                tx_mgmt[26..28].copy_from_slice(&0u16.to_le_bytes()); // Status 0
                tx_mgmt[28..30].copy_from_slice(&(0xC000 | aid).to_le_bytes());
                let mut pos = 30usize;
                tx_mgmt[pos] = 1;
                tx_mgmt[pos + 1] = SUPPORTED_RATES_IE.len() as u8;
                tx_mgmt[pos + 2..pos + 2 + SUPPORTED_RATES_IE.len()]
                    .copy_from_slice(&SUPPORTED_RATES_IE);
                pos += 2 + SUPPORTED_RATES_IE.len();

                if self.is_protected_bss() {
                    let StationState::Authenticated { akm: Some(akm) } =
                        core::mem::replace(&mut self.stations[idx].state, StationState::Idle)
                    else {
                        return SoftApEvent::None;
                    };
                    let anonce = self.next_anonce(tsf_us, &sa);
                    let replay = 1u64;
                    let m1_len = self.build_eapol_m1(&sa, replay, &anonce, akm.pmkid(), tx_second);
                    self.stations[idx].state = StationState::WaitM2 {
                        anonce,
                        akm,
                        replay,
                        last_tx_us: tsf_us,
                        retries: 0,
                    };
                    return SoftApEvent::TxMgmtPair(pos, m1_len);
                }

                self.stations[idx].state = StationState::Authorized(Link::Open);
                SoftApEvent::TxMgmt(pos)
            }
            // Deauth / Disassoc. Under PMF only a frame that decrypts ends an authorized session.
            0xC0 | 0xA0 if da == self.bssid => {
                if let Some(idx) = self.find_station(&sa) {
                    let station = &mut self.stations[idx];
                    let genuine = match &mut station.state {
                        StationState::Authorized(Link::CcmpPmf(session)) => {
                            authenticate_mgmt(session, mpdu, crypto)
                        }
                        _ => true,
                    };
                    if genuine {
                        station.state = StationState::Idle;
                    }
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

                // Handle WPA2/WPA3 4-way handshake EAPOL frames before authorization.
                if !protected && !matches!(self.stations[idx].state, StationState::Authorized(_)) {
                    let llc = &mpdu[hdr_len..];
                    if llc.len() >= 8 + 99
                        && llc[0..8] == [0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00, 0x88, 0x8E]
                    {
                        self.stations[idx].last_seen_us = tsf_us;
                        return self.handle_eapol(idx, &sa, &llc[8..], tsf_us, tx_mgmt, crypto);
                    }
                    return SoftApEvent::None;
                }

                let mut dec_buf = [0u8; 1600];
                let llc: &[u8] = match &mut self.stations[idx].state {
                    StationState::Authorized(link) => {
                        if let Some(session) = link.session() {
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
                                crypto,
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
        let mut m1 = <Hmac<Sha1> as Mac>::new_from_slice(&self.ap_secret[..]).expect("HMAC key");
        m1.update(&self.bssid);
        m1.update(sta_mac);
        m1.update(&tsf_us.to_le_bytes());
        m1.update(&self.nonce_counter.to_le_bytes());
        let d1 = m1.finalize().into_bytes();
        anonce[0..20].copy_from_slice(&d1);
        let mut m2 = <Hmac<Sha1> as Mac>::new_from_slice(&self.ap_secret[..]).expect("HMAC key");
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
        sae_pmkid: Option<[u8; 16]>,
        out: &mut [u8],
    ) -> usize {
        let kde_len = if sae_pmkid.is_some() { 22usize } else { 0 };
        let body_len = 95 + kde_len;
        let mut ep = [0u8; 4 + 95 + 22];
        ep[0] = 2;
        ep[1] = 3;
        ep[2..4].copy_from_slice(&(body_len as u16).to_be_bytes());
        ep[4] = 2; // RSN
        // Ver=0 for AKM 8 (WPA3-SAE), Ver=2 for AKM 2 (WPA2-PSK).
        let key_info: u16 = if sae_pmkid.is_some() { 0x0088 } else { 0x008A };
        ep[5..7].copy_from_slice(&key_info.to_be_bytes());
        ep[7..9].copy_from_slice(&16u16.to_be_bytes());
        ep[9..17].copy_from_slice(&replay.to_be_bytes());
        ep[17..49].copy_from_slice(anonce);
        if let Some(pmkid) = sae_pmkid {
            ep[97..99].copy_from_slice(&22u16.to_be_bytes());
            ep[99] = 0xDD;
            ep[100] = 20;
            ep[101..105].copy_from_slice(&[0x00, 0x0F, 0xAC, 0x04]);
            ep[105..121].copy_from_slice(&pmkid);
        }
        self.build_eapol_mpdu(dst, &ep[..4 + body_len], out)
    }

    #[cfg(feature = "wifi-net")]
    #[allow(clippy::too_many_arguments)]
    fn build_eapol_m3(
        &mut self,
        dst: &[u8; 6],
        ptk: &Ptk,
        anonce: &[u8; 32],
        replay: u64,
        is_sae: bool,
        out: &mut [u8],
        crypto: &mut impl CryptoBackend,
    ) -> Result<usize, CryptoError> {
        let mut kd_plain = crate::crypto::SecretBuf::<96>::zeroed();
        let mut pos = 0usize;

        #[cfg(feature = "wifi-wpa3")]
        if is_sae && let SoftApKeyState::Wpa3Sae { igtk, .. } = &self.security {
            // Always echo the exact Beacon/ProbeResp RSN IE + RSNXE (even for H&P clients)
            // so supplicants never reject M3 for Beacon/M3 RSNXE mismatch.
            let rsn = build_wpa3_rsn_ie(CIPHER_CCMP);
            kd_plain[pos..pos + rsn.len()].copy_from_slice(&rsn);
            pos += rsn.len();
            kd_plain[pos..pos + 3].copy_from_slice(&[244, 1, 0x20]);
            pos += 3;
            // GTK KDE (24B)
            kd_plain[pos] = 0xDD;
            kd_plain[pos + 1] = 22;
            kd_plain[pos + 2..pos + 6].copy_from_slice(&[0x00, 0x0F, 0xAC, 0x01]);
            kd_plain[pos + 6] = 1; // Key ID 1
            kd_plain[pos + 7] = 0;
            kd_plain[pos + 8..pos + 24].copy_from_slice(&self.gtk[..]);
            pos += 24;
            // IGTK KDE (30B: type=0xDD, len=28, OUI=00:0F:AC:09, KeyID=4, IPN=0, IGTK=16B)
            kd_plain[pos] = 0xDD;
            kd_plain[pos + 1] = 28;
            kd_plain[pos + 2..pos + 6].copy_from_slice(&[0x00, 0x0F, 0xAC, 0x09]);
            kd_plain[pos + 6..pos + 8].copy_from_slice(&4u16.to_le_bytes());
            kd_plain[pos + 8..pos + 14].fill(0); // IPN = 0
            kd_plain[pos + 14..pos + 30].copy_from_slice(&igtk[..]);
            pos += 30;
        } else {
            let rsn = build_rsn_ie(CIPHER_CCMP);
            kd_plain[pos..pos + rsn.len()].copy_from_slice(&rsn);
            pos += rsn.len();
            kd_plain[pos] = 0xDD;
            kd_plain[pos + 1] = 22;
            kd_plain[pos + 2..pos + 6].copy_from_slice(&[0x00, 0x0F, 0xAC, 0x01]);
            kd_plain[pos + 6] = 1;
            kd_plain[pos + 7] = 0;
            kd_plain[pos + 8..pos + 24].copy_from_slice(&self.gtk[..]);
            pos += 24;
        }

        #[cfg(not(feature = "wifi-wpa3"))]
        {
            let _ = is_sae;
            let rsn = build_rsn_ie(CIPHER_CCMP);
            kd_plain[pos..pos + rsn.len()].copy_from_slice(&rsn);
            pos += rsn.len();
            kd_plain[pos] = 0xDD;
            kd_plain[pos + 1] = 22;
            kd_plain[pos + 2..pos + 6].copy_from_slice(&[0x00, 0x0F, 0xAC, 0x01]);
            kd_plain[pos + 6] = 1;
            kd_plain[pos + 7] = 0;
            kd_plain[pos + 8..pos + 24].copy_from_slice(&self.gtk[..]);
            pos += 24;
        }

        // Pad Key Data to an 8-byte multiple with 0xDD followed by 0x00s (IEEE 802.11 §12.7.2).
        if !pos.is_multiple_of(8) {
            kd_plain[pos] = 0xDD;
            pos += 1;
            while !pos.is_multiple_of(8) {
                kd_plain[pos] = 0x00;
                pos += 1;
            }
        }

        let mut kd_wrapped = [0u8; 104];
        let wlen = aes_key_wrap(&ptk.kek, &kd_plain[..pos], &mut kd_wrapped)
            .ok_or(CryptoError::InvalidLength)?;

        let mut ep = [0u8; 4 + 95 + 104];
        ep[0] = 2;
        ep[1] = 3;
        ep[2..4].copy_from_slice(&((95 + wlen) as u16).to_be_bytes());
        ep[4] = 2;
        // Ver=0 for AKM 8 (0x13C8), Ver=2 for WPA2-PSK (0x13CA).
        let key_info: u16 = if is_sae { 0x13C8 } else { 0x13CA };
        ep[5..7].copy_from_slice(&key_info.to_be_bytes());
        ep[7..9].copy_from_slice(&16u16.to_be_bytes());
        ep[9..17].copy_from_slice(&replay.to_be_bytes());
        ep[17..49].copy_from_slice(anonce);
        ep[97..99].copy_from_slice(&(wlen as u16).to_be_bytes());
        ep[99..99 + wlen].copy_from_slice(&kd_wrapped[..wlen]);
        #[cfg(feature = "wifi-wpa3")]
        let mic = if is_sae {
            eapol_key_mic_cmac(&ptk.kck, &ep[..99 + wlen], crypto)?
        } else {
            eapol_key_mic(&ptk.kck, &ep[..99 + wlen], crypto)?
        };
        #[cfg(not(feature = "wifi-wpa3"))]
        let mic = eapol_key_mic(&ptk.kck, &ep[..99 + wlen], crypto)?;
        ep[81..97].copy_from_slice(&mic);
        Ok(self.build_eapol_mpdu(dst, &ep[..99 + wlen], out))
    }

    #[cfg(feature = "wifi-net")]
    fn handle_eapol(
        &mut self,
        idx: usize,
        sta_mac: &[u8; 6],
        eapol: &[u8],
        now_us: u64,
        tx_mgmt: &mut [u8],
        crypto: &mut impl CryptoBackend,
    ) -> SoftApEvent {
        if eapol.len() < 99 || eapol[1] != 3 || eapol[4] != 2 {
            return SoftApEvent::None;
        }
        let key_info = u16::from_be_bytes([eapol[5], eapol[6]]);
        let rx_replay = u64::from_be_bytes(eapol[9..17].try_into().unwrap());

        match self.stations[idx].state {
            StationState::WaitM2 {
                anonce,
                ref akm,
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
                let is_sae = akm.is_sae();

                let ptk = match akm {
                    #[cfg(feature = "wifi-wpa3")]
                    StationAkm::Sae { pmk, .. } => {
                        let Ok(ptk) =
                            derive_ptk_sha256(pmk, &self.bssid, sta_mac, &anonce, &snonce, crypto)
                        else {
                            return SoftApEvent::None;
                        };
                        if !verify_eapol_key_mic_cmac(&ptk.kck, eapol, crypto) {
                            return SoftApEvent::None;
                        }
                        ptk
                    }
                    StationAkm::Psk => {
                        let SoftApKeyState::Wpa2Psk { pmk } = &self.security else {
                            return SoftApEvent::None;
                        };
                        let Ok(ptk) =
                            derive_ptk(pmk, &self.bssid, sta_mac, &anonce, &snonce, crypto)
                        else {
                            return SoftApEvent::None;
                        };
                        if !verify_eapol_key_mic(&ptk.kck, eapol, crypto) {
                            return SoftApEvent::None;
                        }
                        ptk
                    }
                };

                // A busy or timed-out engine leaves the station in `WaitM2`, so the M1
                // retry timer asks for another M2.
                let next_replay = replay + 1;
                let Ok(m3_len) = self.build_eapol_m3(
                    sta_mac,
                    &ptk,
                    &anonce,
                    next_replay,
                    is_sae,
                    tx_mgmt,
                    crypto,
                ) else {
                    return SoftApEvent::None;
                };
                self.stations[idx].state = StationState::WaitM4 {
                    anonce,
                    ptk,
                    is_sae,
                    replay: next_replay,
                    last_tx_us: now_us,
                    retries: 0,
                };
                SoftApEvent::TxMgmt(m3_len)
            }
            StationState::WaitM4 {
                ref ptk,
                is_sae,
                replay,
                retries,
                ..
            } if rx_replay <= replay && replay.saturating_sub(rx_replay) <= u64::from(retries) => {
                // M4: Pairwise | MIC | Secure
                if (key_info & 0x0388) != 0x0308 {
                    return SoftApEvent::None;
                }
                #[cfg(feature = "wifi-wpa3")]
                let mic_ok = if is_sae {
                    verify_eapol_key_mic_cmac(&ptk.kck, eapol, crypto)
                } else {
                    verify_eapol_key_mic(&ptk.kck, eapol, crypto)
                };
                #[cfg(not(feature = "wifi-wpa3"))]
                let mic_ok = verify_eapol_key_mic(&ptk.kck, eapol, crypto);
                if !mic_ok {
                    return SoftApEvent::None;
                }
                let tk = crate::crypto::SecretBuf::new(ptk.tk);
                let session = CcmpSession::new(Pairwise::Host(*tk), Some((1, *self.gtk)));
                self.stations[idx].state = StationState::Authorized(if is_sae {
                    Link::CcmpPmf(session)
                } else {
                    Link::Ccmp(session)
                });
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
        let idx = self.find_station(&eth[0..6])?;
        self.build_tx_ethernet_to(idx, eth, out_mpdu)
    }

    /// The authorized stations an Ethernet frame from the AP goes to: its
    /// destination for a unicast frame, every one for a group frame, as there
    /// is no group-key TX path yet. `eth` must hold at least its header.
    fn recipients(&self, eth: &[u8]) -> Recipients {
        let dst = &eth[0..6];
        let group = dst[0] & 1 != 0;
        let mut set = 0;
        for (idx, station) in self.stations.iter().enumerate() {
            if station.is_authorized() && (group || station.mac == dst) {
                set |= 1 << idx;
            }
        }
        Recipients(set)
    }

    /// Encapsulate `eth` for the station in slot `idx`, addressed to that station
    /// (`RA = DA = station`). For a unicast frame that is the frame's own
    /// destination. For a group frame it sends the frame as unicast to one member.
    fn build_tx_ethernet_to(
        &mut self,
        idx: usize,
        eth: &[u8],
        out_mpdu: &mut [u8],
    ) -> Option<usize> {
        // Only an authorized station gets a frame, and a sequence number.
        if !self.stations[idx].is_authorized() {
            return None;
        }
        let ra = self.stations[idx].mac;
        let src = &eth[6..12];
        let payload = &eth[12..];
        let seq = self.next_seq();
        let mut hdr = [0u8; 24];
        hdr[0] = 0x08;
        hdr[1] = 0x02; // FromDS=1
        hdr[4..10].copy_from_slice(&ra);
        hdr[10..16].copy_from_slice(&self.bssid);
        hdr[16..22].copy_from_slice(src);
        hdr[22..24].copy_from_slice(&seq);

        let plain_len = 6 + payload.len();
        match &mut self.stations[idx].state {
            #[cfg_attr(not(feature = "wifi-net"), allow(unused_variables))]
            StationState::Authorized(link) => {
                #[cfg(feature = "wifi-net")]
                if let Some(session) = link.session() {
                    return session.encrypt_data_mpdu(
                        &hdr,
                        plain_len,
                        out_mpdu,
                        &mut SoftCrypto,
                        |body| {
                            body[0..6].copy_from_slice(&[0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00]);
                            body[6..].copy_from_slice(payload);
                        },
                    );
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
        #[cfg(feature = "wifi-net")]
        let ev = ap.handle_rx_frame_with_crypto(
            &rx_buf[..copied - 4],
            now,
            &mut tx1,
            &mut tx2,
            rx_eth,
            &mut self.crypto,
        );
        #[cfg(not(feature = "wifi-net"))]
        let ev = ap.handle_rx_frame(&rx_buf[..copied - 4], now, &mut tx1, &mut tx2, rx_eth);
        match ev {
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
    ///
    /// A broadcast or multicast frame goes out as one unicast copy per authorized
    /// station, encrypted with that station's pairwise key, because there is no
    /// group-key TX path yet. Returns `Ok(true)` if any copy was acknowledged.
    pub fn send_softap_ethernet(&mut self, ap: &mut SoftAp, eth: &[u8]) -> Result<bool, Error> {
        if eth.len() < 14 || eth.len() > 1514 {
            return Ok(false);
        }
        let mut mpdu = [0u8; 1600];
        let mut acked = false;
        for idx in ap.recipients(eth) {
            if let Some(len) = ap.build_tx_ethernet_to(idx, eth, &mut mpdu) {
                acked |= self.send_raw_80211(&mpdu[..len], RATE_24M_OFDM)?;
            }
        }
        Ok(acked)
    }
}

#[cfg(all(feature = "wifi-net", feature = "embassy"))]
mod net {
    use core::task::Context;

    use embassy_net_driver::{Capabilities, Driver, HardwareAddress, LinkState, TxToken};

    use super::super::{InterruptHandler, NET_WAKER, RxBudget, WifiRxToken};
    use super::{Error, SoftAp, Wifi, mtime_now_us};
    use crate::interrupt::typelevel::{Binding, WIFI};

    /// `embassy-net` [`Driver`] for a running [`SoftAp`].
    ///
    /// The runner task drives the access point: each poll sends a due beacon,
    /// retries pending EAPOL-Key messages, expires idle stations and handles at
    /// most one received frame. The `WIFI` interrupt wakes it for received
    /// frames and the embassy time driver wakes it for the next beacon.
    pub struct SoftApNetDriver<'d> {
        wifi: Wifi<'d>,
        ap: SoftAp,
        rx_buf: [u8; 1536],
        rx_budget: RxBudget,
    }

    impl<'d> SoftApNetDriver<'d> {
        /// Put `wifi` into AP mode on the channel `ap` was configured with and
        /// bind CLIC IRQ 70 (`WIFI`) for RX wakeups.
        ///
        /// # Errors
        ///
        /// [`Error::BssidMismatch`] unless `ap` was created with the radio's
        /// MAC address as its BSSID, which AP mode programs into the MAC.
        pub fn new(
            mut wifi: Wifi<'d>,
            ap: SoftAp,
            irq: impl Binding<WIFI, InterruptHandler>,
        ) -> Result<Self, Error> {
            if ap.bssid != wifi.mac {
                return Err(Error::BssidMismatch);
            }
            wifi.set_ap_mode(ap.channel)?;
            wifi.enable_irq(irq);
            Ok(Self {
                wifi,
                ap,
                rx_buf: [0; 1536],
                rx_budget: RxBudget::default(),
            })
        }

        /// The access point state, for example to count authorized stations.
        pub fn soft_ap(&self) -> &SoftAp {
            &self.ap
        }

        /// Unwrap the radio and the access point state.
        pub fn into_inner(self) -> (Wifi<'d>, SoftAp) {
            (self.wifi, self.ap)
        }
    }

    /// Transmit token sending one Ethernet II frame to the associated stations.
    pub struct SoftApTxToken<'a, 'd> {
        wifi: &'a mut Wifi<'d>,
        ap: &'a mut SoftAp,
    }

    impl TxToken for SoftApTxToken<'_, '_> {
        fn consume<R, F>(self, len: usize, f: F) -> R
        where
            F: FnOnce(&mut [u8]) -> R,
        {
            let mut buf = [0u8; 1514];
            let len = len.min(buf.len());
            let res = f(&mut buf[..len]);
            // A frame for a station that has left is dropped, like a lost frame.
            super::super::account_tx(self.wifi.send_softap_ethernet(self.ap, &buf[..len]));
            res
        }
    }

    impl<'d> Driver for SoftApNetDriver<'d> {
        type RxToken<'a>
            = WifiRxToken<'a>
        where
            Self: 'a;
        type TxToken<'a>
            = SoftApTxToken<'a, 'd>
        where
            Self: 'a;

        fn receive(
            &mut self,
            cx: &mut Context<'_>,
        ) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
            if self.rx_budget.exhausted(cx) {
                return None;
            }
            NET_WAKER.register(cx.waker());
            // Management and EAPOL frames are consumed inside `poll_softap`, so
            // keep draining until a data frame turns up or the rings are empty.
            for _ in 0..16 {
                if let Ok(Some(len)) = self.wifi.poll_softap(&mut self.ap, &mut self.rx_buf) {
                    self.rx_budget.delivered();
                    return Some((
                        WifiRxToken::new(&mut self.rx_buf[..len]),
                        SoftApTxToken {
                            wifi: &mut self.wifi,
                            ap: &mut self.ap,
                        },
                    ));
                }
                if !self.wifi.ingress_pending() {
                    break;
                }
            }
            self.rx_budget.drained(&self.wifi, cx);
            // Wake for the next beacon. MTIME is the beacon clock; embassy time
            // may run at another rate from another epoch.
            let interval = u64::from(self.ap.beacon_interval_tu) * 1024;
            let due = self.ap.last_beacon_us.wrapping_add(interval);
            let remaining_us = due.saturating_sub(mtime_now_us());
            let remaining = remaining_us.saturating_mul(embassy_time_driver::TICK_HZ) / 1_000_000;
            embassy_time_driver::schedule_wake(
                embassy_time_driver::now().saturating_add(remaining),
                cx.waker(),
            );
            None
        }

        fn transmit(&mut self, _cx: &mut Context<'_>) -> Option<Self::TxToken<'_>> {
            Some(SoftApTxToken {
                wifi: &mut self.wifi,
                ap: &mut self.ap,
            })
        }

        fn link_state(&mut self, _cx: &mut Context<'_>) -> LinkState {
            LinkState::Up
        }

        fn capabilities(&self) -> Capabilities {
            let mut caps = Capabilities::default();
            caps.max_transmission_unit = 1514;
            caps.max_burst_size = Some(6);
            caps
        }

        fn hardware_address(&self) -> HardwareAddress {
            HardwareAddress::Ethernet(self.wifi.mac)
        }
    }
}

#[cfg(all(feature = "wifi-net", feature = "embassy"))]
pub use net::{SoftApNetDriver, SoftApTxToken};

#[cfg(all(test, feature = "wifi-net"))]
mod tests {
    use super::*;
    use crate::wifi_wpa2::{aes_key_unwrap, parse_gtk_kde};

    /// Deauth sent by wpa_supplicant 2.12 when it left a BL618 WPA3 access point.
    #[test]
    fn pmf_deauth_needs_a_valid_and_fresh_mic() {
        let frame = include_bytes!("../../tests/data/deauth-pmf.bin");
        let tk = 0x59cadf045fcbae62e56d4f19df66cd08u128.to_be_bytes();
        let mut session = CcmpSession::new(Pairwise::Host(tk), None);

        let mut forged = *frame;
        forged[41] ^= 1;
        assert!(!authenticate_mgmt(&mut session, &forged, &mut SoftCrypto));
        assert!(authenticate_mgmt(&mut session, frame, &mut SoftCrypto));
        assert!(!authenticate_mgmt(&mut session, frame, &mut SoftCrypto));
    }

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
            security: SoftApSecurity::Wpa2Psk(pass),
        };
        let mut ap = SoftAp::new(
            bssid,
            &cfg,
            SoftApEntropy {
                gtk,
                igtk: [0x88; 16],
                secret: [0x42; 32],
            },
        )
        .expect("SoftAp init");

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

        // A broadcast frame has no station of its own. It goes to each authorized
        // station as unicast under that station's pairwise key.
        ap_eth[0..6].copy_from_slice(&[0xFF; 6]);
        ap_eth[12..18].copy_from_slice(&[0x08, 0x06, 0x00, 0x01, 0x08, 0x00]);
        assert_eq!(ap.build_tx_ethernet(&ap_eth, &mut ap_mpdu), None);
        let idx = ap.find_station(&sta).expect("joined station");
        let mut recipients = ap.recipients(&ap_eth);
        assert_eq!(recipients.next(), Some(idx));
        assert_eq!(recipients.next(), None);
        // A unicast frame goes to its station only, and nowhere if it left.
        let mut unicast = ap_eth;
        unicast[0..6].copy_from_slice(&sta);
        assert!(ap.recipients(&unicast).eq([idx]));
        unicast[0..6].copy_from_slice(&[0x02, 0, 0, 0, 0, 0x99]);
        assert_eq!(ap.recipients(&unicast).next(), None);
        let blen = ap
            .build_tx_ethernet_to(idx, &ap_eth, &mut ap_mpdu)
            .expect("encrypt broadcast copy");
        let (bhdr, bbody) = ap_mpdu[..blen].split_at_mut(24);
        assert_eq!(&bhdr[4..10], &sta);
        assert_eq!(&bhdr[16..22], &bssid);
        let (plain, pn) = sta_ccmp
            .decrypt_data_mpdu(
                bhdr,
                bbody,
                #[cfg(feature = "wifi-ht")]
                super::super::RxStatus(0),
                &mut SoftCrypto,
            )
            .expect("decrypt broadcast copy");
        assert!(sta_ccmp.release(pn).is_some());
        assert_eq!(&plain[6..12], &[0x08, 0x06, 0x00, 0x01, 0x08, 0x00]);
    }

    #[test]
    fn softap_retransmits_m1_and_reclaims_abandoned_and_idle_stations() {
        let bssid = [0x02, 0xB6, 0x16, 0x11, 0x22, 0x33];
        let cfg = SoftApConfig {
            ssid: b"BL618-Test",
            channel: 6,
            beacon_interval_tu: 100,
            security: SoftApSecurity::Wpa2Psk(b"testpassphrase123"),
        };
        let mut ap = SoftAp::new(
            bssid,
            &cfg,
            SoftApEntropy {
                gtk: [0x55; 16],
                igtk: [0x66; 16],
                secret: [0x77; 32],
            },
        )
        .unwrap();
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

    #[cfg(feature = "wifi-wpa3")]
    #[test]
    fn softap_wpa3_sae_h2e_full_join_and_bidirectional_ccmp_data() {
        use crate::wifi_wpa2::{aes_key_unwrap, parse_gtk_kde};
        use crate::wifi_wpa3::{
            SaeCommit, SaeSession, build_wpa3_rsn_ie, derive_pt_h2e, derive_ptk_sha256,
            eapol_key_mic_cmac, verify_eapol_key_mic_cmac,
        };

        let bssid = [0x02, 0xB6, 0x16, 0xAA, 0xBB, 0xCC];
        let sta = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
        let ssid = b"BL618-WPA3-AP";
        let pass = b"sae-softap-pass";
        let gtk = [0x99u8; 16];

        let cfg = SoftApConfig {
            ssid,
            channel: 6,
            beacon_interval_tu: 100,
            security: SoftApSecurity::Wpa3Sae(pass),
        };
        let mut ap = SoftAp::new(
            bssid,
            &cfg,
            SoftApEntropy {
                gtk,
                igtk: [0xAA; 16],
                secret: [0xBB; 32],
            },
        )
        .expect("WPA3 SoftAp init");
        let mut tx1 = [0u8; 256];
        let mut tx2 = [0u8; 256];
        let mut rx_eth = [0u8; 1536];

        // 1. STA starts SAE H2E Commit (algo=3, seq=1, status=126).
        let pt = derive_pt_h2e(pass, ssid, b"", &mut SoftCrypto).unwrap();
        let mut sta_sae =
            SaeSession::from_pt(&pt, &sta, &bssid, [0x11; 32], [0x22; 32], &mut SoftCrypto)
                .unwrap();
        let mut commit = [0u8; 30 + 98];
        commit[0] = 0xB0;
        commit[4..10].copy_from_slice(&bssid);
        commit[10..16].copy_from_slice(&sta);
        commit[16..22].copy_from_slice(&bssid);
        commit[24..26].copy_from_slice(&3u16.to_le_bytes());
        commit[26..28].copy_from_slice(&1u16.to_le_bytes());
        commit[28..30].copy_from_slice(&126u16.to_le_bytes());
        commit[30..].copy_from_slice(&sta_sae.own_commit().to_bytes());

        let ap_commit_len = match ap.handle_rx_frame(&commit, 1000, &mut tx1, &mut tx2, &mut rx_eth)
        {
            SoftApEvent::TxMgmt(n) => n,
            other => panic!("expected SAE Commit reply, got {other:?}"),
        };
        assert_eq!(ap_commit_len, 30 + 98);
        assert_eq!(u16::from_le_bytes([tx1[28], tx1[29]]), 126);
        let ap_commit = SaeCommit::from_bytes(&tx1[30..30 + 98]).unwrap();
        let sta_keys = sta_sae
            .process_peer_commit(&ap_commit, &mut SoftCrypto)
            .unwrap();

        // 2. STA sends SAE Confirm (algo=3, seq=2, status=0).
        let sta_conf_bytes = sta_sae
            .build_confirm(&sta_keys.kck, &ap_commit, &mut SoftCrypto)
            .unwrap();
        let mut confirm = [0u8; 30 + 34];
        confirm[0] = 0xB0;
        confirm[4..10].copy_from_slice(&bssid);
        confirm[10..16].copy_from_slice(&sta);
        confirm[16..22].copy_from_slice(&bssid);
        confirm[24..26].copy_from_slice(&3u16.to_le_bytes());
        confirm[26..28].copy_from_slice(&2u16.to_le_bytes());
        confirm[30..].copy_from_slice(&sta_conf_bytes);

        let ap_conf_len = match ap.handle_rx_frame(&confirm, 2000, &mut tx1, &mut tx2, &mut rx_eth)
        {
            SoftApEvent::TxMgmt(n) => n,
            other => panic!("expected SAE Confirm reply, got {other:?}"),
        };
        assert_eq!(ap_conf_len, 30 + 34);
        assert!(sta_sae.verify_peer_confirm(
            &sta_keys.kck,
            &ap_commit,
            &tx1[30..30 + 34],
            &mut SoftCrypto
        ));

        // 3. Assoc Req -> Assoc Resp + EAPOL-Key M1 (Ver=0, PMKID KDE).
        let mut assoc = [0u8; 32];
        assoc[0] = 0x00;
        assoc[4..10].copy_from_slice(&bssid);
        assoc[10..16].copy_from_slice(&sta);
        assoc[16..22].copy_from_slice(&bssid);
        let (_, m1_len) = match ap.handle_rx_frame(&assoc, 3000, &mut tx1, &mut tx2, &mut rx_eth) {
            SoftApEvent::TxMgmtPair(a, b) => (a, b),
            other => panic!("expected TxMgmtPair, got {other:?}"),
        };
        let m1_ep = &tx2[32..m1_len];
        assert_eq!(u16::from_be_bytes([m1_ep[5], m1_ep[6]]), 0x0088);
        let mut anonce = [0u8; 32];
        anonce.copy_from_slice(&m1_ep[17..49]);

        // 4. STA sends M2 (AKM 8, AES-CMAC MIC, RSN IE + RSNXE).
        let snonce = [0x44u8; 32];
        let sta_ptk = derive_ptk_sha256(
            &sta_keys.pmk,
            &bssid,
            &sta,
            &anonce,
            &snonce,
            &mut SoftCrypto,
        )
        .unwrap();
        let rsn = build_wpa3_rsn_ie(CIPHER_CCMP);
        let kd_len = rsn.len() + 3;
        let mut m2_mpdu = [0u8; 32 + 99 + 28 + 3];
        m2_mpdu[0] = 0x08;
        m2_mpdu[1] = 0x01;
        m2_mpdu[4..10].copy_from_slice(&bssid);
        m2_mpdu[10..16].copy_from_slice(&sta);
        m2_mpdu[16..22].copy_from_slice(&bssid);
        m2_mpdu[24..32].copy_from_slice(&[0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00, 0x88, 0x8E]);
        let ep2 = &mut m2_mpdu[32..];
        ep2[0] = 2;
        ep2[1] = 3;
        ep2[2..4].copy_from_slice(&((95 + kd_len) as u16).to_be_bytes());
        ep2[4] = 2;
        ep2[5..7].copy_from_slice(&0x0108u16.to_be_bytes());
        ep2[7..9].copy_from_slice(&16u16.to_be_bytes());
        ep2[9..17].copy_from_slice(&m1_ep[9..17]);
        ep2[17..49].copy_from_slice(&snonce);
        ep2[97..99].copy_from_slice(&(kd_len as u16).to_be_bytes());
        ep2[99..99 + rsn.len()].copy_from_slice(&rsn);
        ep2[99 + rsn.len()..99 + kd_len].copy_from_slice(&[244, 1, 0x20]);
        let mic2 = eapol_key_mic_cmac(&sta_ptk.kck, ep2, &mut SoftCrypto).unwrap();
        ep2[81..97].copy_from_slice(&mic2);

        let m3_len = match ap.handle_rx_frame(&m2_mpdu, 4000, &mut tx1, &mut tx2, &mut rx_eth) {
            SoftApEvent::TxMgmt(n) => n,
            other => panic!("expected M3 TxMgmt, got {other:?}"),
        };
        let m3_ep = &tx1[32..m3_len];
        assert!(verify_eapol_key_mic_cmac(
            &sta_ptk.kck,
            m3_ep,
            &mut SoftCrypto
        ));
        let wlen = u16::from_be_bytes([m3_ep[97], m3_ep[98]]) as usize;
        let mut unwrapped = [0u8; 96];
        let ulen = aes_key_unwrap(
            &sta_ptk.kek,
            &m3_ep[99..99 + wlen],
            &mut unwrapped,
            &mut SoftCrypto,
        )
        .expect("unwrap M3");
        assert_eq!(parse_gtk_kde(&unwrapped[..ulen]), Some((1, gtk)));
        // Verify IGTK KDE (OUI 00:0F:AC:09) is present in unwrapped M3 Key Data.
        assert!(
            unwrapped[..ulen]
                .windows(6)
                .any(|w| w == [0xDD, 28, 0x00, 0x0F, 0xAC, 0x09])
        );

        // 5. STA sends M4 (Ver=0, CMAC MIC) -> authorized!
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
        ep4[5..7].copy_from_slice(&0x0308u16.to_be_bytes());
        ep4[9..17].copy_from_slice(&m3_ep[9..17]);
        let mic4 = eapol_key_mic_cmac(&sta_ptk.kck, ep4, &mut SoftCrypto).unwrap();
        ep4[81..97].copy_from_slice(&mic4);
        assert_eq!(
            ap.handle_rx_frame(&m4_mpdu, 5000, &mut tx1, &mut tx2, &mut rx_eth),
            SoftApEvent::None
        );
        assert_eq!(ap.authorized_count(), 1);

        // 6. PMF & state-machine hardening checks:
        // Duplicate SAE Confirm, spoofed Commit, and unprotected Deauth must NOT tear down the live STA.
        assert_eq!(
            ap.handle_rx_frame(&confirm, 5100, &mut tx1, &mut tx2, &mut rx_eth),
            SoftApEvent::None
        );
        assert_eq!(
            ap.handle_rx_frame(&commit, 5200, &mut tx1, &mut tx2, &mut rx_eth),
            SoftApEvent::None
        );
        let mut unprot_deauth = [0u8; 26];
        unprot_deauth[0] = 0xC0;
        unprot_deauth[4..10].copy_from_slice(&bssid);
        unprot_deauth[10..16].copy_from_slice(&sta);
        unprot_deauth[16..22].copy_from_slice(&bssid);
        assert_eq!(
            ap.handle_rx_frame(&unprot_deauth, 5300, &mut tx1, &mut tx2, &mut rx_eth),
            SoftApEvent::None
        );
        assert_eq!(ap.authorized_count(), 1);

        // 7. Bidirectional CCMP data still succeeds after the spoofed management frames.
        let mut sta_ccmp = CcmpSession::new(Pairwise::Host(sta_ptk.tk), Some((1, gtk)));
        let mut sta_data = [0u8; 256];
        let mut hdr = [0u8; 24];
        hdr[0] = 0x08;
        hdr[1] = 0x01;
        hdr[4..10].copy_from_slice(&bssid);
        hdr[10..16].copy_from_slice(&sta);
        hdr[16..22].copy_from_slice(&bssid);
        let dlen = sta_ccmp
            .encrypt_data_mpdu(&hdr, 12, &mut sta_data, &mut SoftCrypto, |b| {
                b[0..6].copy_from_slice(&[0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00]);
                b[6..12].copy_from_slice(&[0x08, 0x00, 0x12, 0x34, 0x56, 0x78]);
            })
            .expect("encrypt STA->AP");
        assert_eq!(
            ap.handle_rx_frame(&sta_data[..dlen], 6000, &mut tx1, &mut tx2, &mut rx_eth),
            SoftApEvent::RxEthernet(18)
        );
        assert_eq!(&rx_eth[12..18], &[0x08, 0x00, 0x12, 0x34, 0x56, 0x78]);

        // 8. Verify M3 RSNXE matches Beacon even for an H&P client (status=0).
        let sta_hnp = [0x02, 0x99, 0x88, 0x77, 0x66, 0x55];
        let pwe_hnp = derive_pwe_hnp(pass, &sta_hnp, &bssid, &mut SoftCrypto)
            .unwrap()
            .unwrap();
        let mut hnp_sae =
            SaeSession::new(pwe_hnp, [0x33; 32], [0x44; 32], &mut SoftCrypto).unwrap();
        let mut hnp_commit = [0u8; 30 + 98];
        hnp_commit[0] = 0xB0;
        hnp_commit[4..10].copy_from_slice(&bssid);
        hnp_commit[10..16].copy_from_slice(&sta_hnp);
        hnp_commit[16..22].copy_from_slice(&bssid);
        hnp_commit[24..26].copy_from_slice(&3u16.to_le_bytes());
        hnp_commit[26..28].copy_from_slice(&1u16.to_le_bytes());
        hnp_commit[30..].copy_from_slice(&hnp_sae.own_commit().to_bytes());
        let SoftApEvent::TxMgmt(n) =
            ap.handle_rx_frame(&hnp_commit, 7000, &mut tx1, &mut tx2, &mut rx_eth)
        else {
            panic!("expected H&P Commit reply");
        };
        assert_eq!(u16::from_le_bytes([tx1[28], tx1[29]]), 0);
        let ap_hnp_commit = SaeCommit::from_bytes(&tx1[30..n]).unwrap();
        let hnp_keys = hnp_sae
            .process_peer_commit(&ap_hnp_commit, &mut SoftCrypto)
            .unwrap();
        let hnp_conf_bytes = hnp_sae
            .build_confirm(&hnp_keys.kck, &ap_hnp_commit, &mut SoftCrypto)
            .unwrap();
        let mut hnp_conf = [0u8; 30 + 34];
        hnp_conf[0] = 0xB0;
        hnp_conf[4..10].copy_from_slice(&bssid);
        hnp_conf[10..16].copy_from_slice(&sta_hnp);
        hnp_conf[16..22].copy_from_slice(&bssid);
        hnp_conf[24..26].copy_from_slice(&3u16.to_le_bytes());
        hnp_conf[26..28].copy_from_slice(&2u16.to_le_bytes());
        hnp_conf[30..].copy_from_slice(&hnp_conf_bytes);
        assert!(matches!(
            ap.handle_rx_frame(&hnp_conf, 7100, &mut tx1, &mut tx2, &mut rx_eth),
            SoftApEvent::TxMgmt(64)
        ));
        let mut hnp_assoc = [0u8; 32];
        hnp_assoc[0] = 0x00;
        hnp_assoc[4..10].copy_from_slice(&bssid);
        hnp_assoc[10..16].copy_from_slice(&sta_hnp);
        hnp_assoc[16..22].copy_from_slice(&bssid);
        let SoftApEvent::TxMgmtPair(_, hnp_m1_len) =
            ap.handle_rx_frame(&hnp_assoc, 7200, &mut tx1, &mut tx2, &mut rx_eth)
        else {
            panic!("expected H&P M1");
        };
        let hnp_m1 = &tx2[32..hnp_m1_len];
        let mut hnp_anonce = [0u8; 32];
        hnp_anonce.copy_from_slice(&hnp_m1[17..49]);
        let hnp_ptk = derive_ptk_sha256(
            &hnp_keys.pmk,
            &bssid,
            &sta_hnp,
            &hnp_anonce,
            &snonce,
            &mut SoftCrypto,
        )
        .unwrap();
        let mut hnp_m2 = [0u8; 32 + 99 + 28];
        hnp_m2[0] = 0x08;
        hnp_m2[1] = 0x01;
        hnp_m2[4..10].copy_from_slice(&bssid);
        hnp_m2[10..16].copy_from_slice(&sta_hnp);
        hnp_m2[16..22].copy_from_slice(&bssid);
        hnp_m2[24..32].copy_from_slice(&[0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00, 0x88, 0x8E]);
        let ep2h = &mut hnp_m2[32..];
        ep2h[0] = 2;
        ep2h[1] = 3;
        ep2h[2..4].copy_from_slice(&((95 + rsn.len()) as u16).to_be_bytes());
        ep2h[4] = 2;
        ep2h[5..7].copy_from_slice(&0x0108u16.to_be_bytes());
        ep2h[7..9].copy_from_slice(&16u16.to_be_bytes());
        ep2h[9..17].copy_from_slice(&hnp_m1[9..17]);
        ep2h[17..49].copy_from_slice(&snonce);
        ep2h[97..99].copy_from_slice(&(rsn.len() as u16).to_be_bytes());
        ep2h[99..99 + rsn.len()].copy_from_slice(&rsn);
        let mic2h = eapol_key_mic_cmac(&hnp_ptk.kck, ep2h, &mut SoftCrypto).unwrap();
        ep2h[81..97].copy_from_slice(&mic2h);
        let SoftApEvent::TxMgmt(hnp_m3_len) =
            ap.handle_rx_frame(&hnp_m2, 7300, &mut tx1, &mut tx2, &mut rx_eth)
        else {
            panic!("expected H&P M3");
        };
        let hnp_m3 = &tx1[32..hnp_m3_len];
        let hnp_wlen = u16::from_be_bytes([hnp_m3[97], hnp_m3[98]]) as usize;
        let mut hnp_unwrapped = [0u8; 96];
        let hnp_ulen = aes_key_unwrap(
            &hnp_ptk.kek,
            &hnp_m3[99..99 + hnp_wlen],
            &mut hnp_unwrapped,
            &mut SoftCrypto,
        )
        .unwrap();
        assert!(
            hnp_unwrapped[..hnp_ulen]
                .windows(3)
                .any(|w| w == [244, 1, 0x20]),
            "H&P M3 must carry the AP's Beacon RSNXE"
        );
    }
}
