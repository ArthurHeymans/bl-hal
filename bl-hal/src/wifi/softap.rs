//! Pure-Rust IEEE 802.11 SoftAP (Access Point) state machine supporting Open and
//! WPA2-PSK (AES-CCMP) networks with up to four concurrent stations.

use zerocopy::FromBytes;
#[cfg(feature = "wifi-net")]
use zerocopy::IntoBytes;

#[cfg(feature = "wifi-net")]
use super::akm::Akm;
#[cfg(feature = "wifi-net")]
use super::wire::eapol::{self, KeyFrame, KeyHeader, Message};
use super::wire::ie::{self, elements};
#[cfg(feature = "wifi-net")]
use super::wire::kde;
use super::wire::{
    AssocReq, AssocResp, Auth, BROADCAST, Beacon, Capability, EthernetAddrs, Flags, Header, Kind,
    LLC_SNAP, MacAddr, QosControl, SequenceControl, Writer, is_group, strip_snap,
};
use super::{Error, RATE_1M_DSSS, RATE_24M_OFDM, SUPPORTED_RATES_IE, Wifi, now_us, pac, rf};
#[cfg(feature = "wifi-net")]
use crate::crypto::SecretBuf;
#[cfg(feature = "wifi-net")]
use crate::wifi_wpa2::{
    CcmpSession, CryptoBackend, KeyContext, Pairwise, Ptk, SoftCrypto, aes_key_wrap, derive_pmk,
};
#[cfg(all(feature = "wifi-net", feature = "wifi-wpa3"))]
use crate::wifi_wpa3::{SaeCommit, SaeKeys, SaeSession, derive_pt_h2e, derive_pwe_hnp};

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

/// Offset of the EAPOL frame in the plaintext data frames we send.
#[cfg(feature = "wifi-net")]
const EAPOL_OFFSET: usize = size_of::<Header>() + LLC_SNAP.len() + eapol::ETHERTYPE.len();
/// Key ID of the group key. IDs 1 and 2 alternate on rekeying, which we do not do.
#[cfg(feature = "wifi-net")]
const GTK_KEY_ID: u8 = 1;
/// Key ID of the integrity group key, 4 or 5.
#[cfg(all(feature = "wifi-net", feature = "wifi-wpa3"))]
const IGTK_KEY_ID: u16 = 4;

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
        pmk: SecretBuf<32>,
        pmkid: [u8; 16],
    },
}

#[cfg(feature = "wifi-net")]
impl StationAkm {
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
    // Only WPA3 requires PMF.
    #[cfg_attr(not(feature = "wifi-wpa3"), allow(dead_code))]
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
        pmk: SecretBuf<32>,
    },
    #[cfg(all(feature = "wifi-net", feature = "wifi-wpa3"))]
    Wpa3Sae {
        pt_h2e: SecretPoint,
        passphrase: SecretBuf<64>,
        pass_len: u8,
        igtk: SecretBuf<16>,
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
    gtk: SecretBuf<16>,
    #[cfg(feature = "wifi-net")]
    ap_secret: SecretBuf<32>,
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
    let (hdr, body) = frame.split_at_mut(size_of::<Header>());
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
                pmk: SecretBuf::new(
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
                let mut pbuf = SecretBuf::<64>::zeroed();
                pbuf[..pass.len()].copy_from_slice(pass);
                SoftApKeyState::Wpa3Sae {
                    pt_h2e: SecretPoint(pt_h2e),
                    passphrase: pbuf,
                    pass_len: pass.len() as u8,
                    igtk: SecretBuf::new(entropy.igtk),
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
            gtk: SecretBuf::new(entropy.gtk),
            #[cfg(feature = "wifi-net")]
            ap_secret: SecretBuf::new(entropy.secret),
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

    /// The suite every station of this BSS uses, unless it is open.
    #[cfg(feature = "wifi-net")]
    fn akm(&self) -> Option<Akm> {
        match self.security {
            SoftApKeyState::Open => None,
            SoftApKeyState::Wpa2Psk { .. } => Some(Akm::Psk),
            #[cfg(feature = "wifi-wpa3")]
            SoftApKeyState::Wpa3Sae { .. } => Some(Akm::Sae),
        }
    }

    /// Header of the next frame to `to`.
    fn header(&mut self, kind: Kind, to: &MacAddr) -> Header {
        let sequence = SequenceControl::new(self.seq);
        self.seq = self.seq.wrapping_add(1) & 0x0FFF;
        Header::new(kind, *to, self.bssid, self.bssid, sequence)
    }

    /// Security elements of the BSS. Message 3 has to repeat what the beacon announced.
    #[cfg(feature = "wifi-net")]
    fn write_security(akm: Akm, w: &mut Writer<'_>) {
        akm.write_rsn(ie::CIPHER_CCMP, w);
        match akm {
            Akm::Psk => {}
            #[cfg(feature = "wifi-wpa3")]
            Akm::Sae => super::akm::write_h2e(w),
        }
    }

    /// Build a [`Kind::BEACON`] or [`Kind::PROBE_RESP`] frame into `out`.
    fn build_beacon_or_probe_resp(
        &mut self,
        kind: Kind,
        dst: &MacAddr,
        tsf_us: u64,
        out: &mut [u8],
    ) -> Option<usize> {
        let mut w = Writer::new(out);
        w.put(&self.header(kind, dst)).put(&Beacon {
            timestamp_us: tsf_us.into(),
            interval_tu: self.beacon_interval_tu.into(),
            capability: Capability::infrastructure(self.is_protected_bss()),
        });
        w.element(ie::SSID, |w| {
            w.put(self.ssid());
        });
        w.element(ie::SUPPORTED_RATES, |w| {
            w.put(&SUPPORTED_RATES_IE);
        });
        w.element(ie::DS_PARAMETER, |w| {
            w.put(&self.channel);
        });
        if kind == Kind::BEACON {
            // DTIM count 0, DTIM period 1, no buffered traffic.
            w.element(ie::TIM, |w| {
                w.put(&[0u8, 1, 0, 0]);
            });
        }
        #[cfg(feature = "wifi-net")]
        if let Some(akm) = self.akm() {
            Self::write_security(akm, &mut w);
        }
        w.finish()
    }

    fn ssid(&self) -> &[u8] {
        &self.ssid[..usize::from(self.ssid_len)]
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
                    return len;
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
                    let built = self.build_eapol_m3(
                        &mac,
                        &ptk,
                        &anonce,
                        next_replay,
                        tx_mpdu,
                        &mut SoftCrypto,
                    );
                    self.stations[idx].state = StationState::WaitM4 {
                        anonce,
                        ptk,
                        replay: next_replay,
                        last_tx_us: now_us,
                        retries: retries + 1,
                    };
                    if built.is_some() {
                        return built;
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn find_or_alloc_station(&mut self, mac: MacAddr, now_us: u64) -> Option<usize> {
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

    fn find_station(&self, mac: &MacAddr) -> Option<usize> {
        self.stations
            .iter()
            .position(|s| s.is_active() && s.mac == *mac)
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
        let crypto = &mut SoftCrypto;
        self.receive(
            mpdu,
            tsf_us,
            tx_mgmt,
            tx_second,
            rx_eth,
            #[cfg(feature = "wifi-net")]
            crypto,
        )
        .unwrap_or(SoftApEvent::None)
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
        self.receive(mpdu, tsf_us, tx_mgmt, tx_second, rx_eth, crypto)
            .unwrap_or(SoftApEvent::None)
    }

    /// Dispatch a received frame. `None` means it needs no response and carries no data.
    fn receive(
        &mut self,
        mpdu: &[u8],
        tsf_us: u64,
        tx_mgmt: &mut [u8],
        tx_second: &mut [u8],
        rx_eth: &mut [u8],
        #[cfg(feature = "wifi-net")] crypto: &mut impl CryptoBackend,
    ) -> Option<SoftApEvent> {
        let (header, body) = Header::split(mpdu)?;
        if header.kind == Kind::PROBE_REQ {
            return self.on_probe_req(header, body, tsf_us, tx_mgmt);
        }
        if header.addr1 != self.bssid {
            return None;
        }
        match header.kind {
            Kind::AUTH => {
                let (auth, body) = Auth::ref_from_prefix(body).ok()?;
                #[cfg(feature = "wifi-wpa3")]
                if matches!(self.security, SoftApKeyState::Wpa3Sae { .. }) {
                    return self.on_sae(&header.addr2, auth, body, tsf_us, tx_mgmt, crypto);
                }
                let _ = body;
                self.on_open_auth(&header.addr2, auth, tsf_us, tx_mgmt)
            }
            Kind::ASSOC_REQ => {
                AssocReq::ref_from_prefix(body).ok()?;
                self.on_assoc_req(&header.addr2, tsf_us, tx_mgmt, tx_second)
            }
            Kind::DEAUTH | Kind::DISASSOC => {
                let idx = self.find_station(&header.addr2)?;
                let station = &mut self.stations[idx];
                // Under PMF only a frame that decrypts ends an authorized session.
                #[cfg(feature = "wifi-net")]
                if let StationState::Authorized(Link::CcmpPmf(session)) = &mut station.state
                    && !authenticate_mgmt(session, mpdu, crypto)
                {
                    return None;
                }
                station.state = StationState::Idle;
                None
            }
            Kind::DATA | Kind::QOS_DATA => self.on_data(
                mpdu,
                tsf_us,
                tx_mgmt,
                rx_eth,
                #[cfg(feature = "wifi-net")]
                crypto,
            ),
            _ => None,
        }
    }

    fn on_probe_req(
        &mut self,
        header: &Header,
        body: &[u8],
        tsf_us: u64,
        out: &mut [u8],
    ) -> Option<SoftApEvent> {
        if header.addr1 != self.bssid && header.addr1 != BROADCAST {
            return None;
        }
        let (_, ssid) = elements(body).find(|(id, _)| *id == ie::SSID)?;
        // An empty SSID asks for every network.
        if !ssid.is_empty() && ssid != self.ssid() {
            return None;
        }
        self.build_beacon_or_probe_resp(Kind::PROBE_RESP, &header.addr2, tsf_us, out)
            .map(SoftApEvent::TxMgmt)
    }

    fn on_open_auth(
        &mut self,
        sta: &MacAddr,
        auth: &Auth,
        tsf_us: u64,
        out: &mut [u8],
    ) -> Option<SoftApEvent> {
        if (auth.algorithm.get(), auth.transaction.get()) != (Auth::OPEN_SYSTEM, 1) {
            return None;
        }
        let idx = self.find_or_alloc_station(*sta, tsf_us)?;
        self.stations[idx].state = StationState::Authenticated {
            #[cfg(feature = "wifi-net")]
            akm: self.is_protected_bss().then_some(StationAkm::Psk),
        };
        self.build_auth(sta, Auth::new(Auth::OPEN_SYSTEM, 2, 0), &[], out)
    }

    /// Answer an Authentication frame with `auth` and the SAE payload `body`.
    fn build_auth(
        &mut self,
        sta: &MacAddr,
        auth: Auth,
        body: &[u8],
        out: &mut [u8],
    ) -> Option<SoftApEvent> {
        Writer::new(out)
            .put(&self.header(Kind::AUTH, sta))
            .put(&auth)
            .put(body)
            .finish()
            .map(SoftApEvent::TxMgmt)
    }

    #[cfg(feature = "wifi-wpa3")]
    fn on_sae(
        &mut self,
        sta: &MacAddr,
        auth: &Auth,
        body: &[u8],
        tsf_us: u64,
        out: &mut [u8],
        crypto: &mut impl CryptoBackend,
    ) -> Option<SoftApEvent> {
        if auth.algorithm.get() != Auth::SAE {
            return None;
        }
        match (auth.transaction.get(), auth.status.get()) {
            (1, status @ (0 | Auth::SAE_HASH_TO_ELEMENT)) => {
                self.on_sae_commit(sta, status, body, tsf_us, out, crypto)
            }
            (2, 0) => self.on_sae_confirm(sta, body, tsf_us, out, crypto),
            _ => None,
        }
    }

    #[cfg(feature = "wifi-wpa3")]
    fn on_sae_commit(
        &mut self,
        sta: &MacAddr,
        status: u16,
        body: &[u8],
        tsf_us: u64,
        out: &mut [u8],
        crypto: &mut impl CryptoBackend,
    ) -> Option<SoftApEvent> {
        // Under PMF, never let an unauthenticated Commit clobber a live Authorized station.
        if let Some(idx) = self.find_station(sta)
            && self.stations[idx].is_authorized()
        {
            return None;
        }
        let peer_commit = SaeCommit::from_bytes(body)?;
        let rand_seed = SecretBuf::new(self.next_anonce(tsf_us, sta));
        let mask_seed = SecretBuf::new(self.next_anonce(tsf_us ^ 0xA5A5, sta));
        let SoftApKeyState::Wpa3Sae {
            pt_h2e,
            passphrase,
            pass_len,
            ..
        } = &self.security
        else {
            return None;
        };
        let sae = if status == Auth::SAE_HASH_TO_ELEMENT {
            SaeSession::from_pt(&pt_h2e.0, &self.bssid, sta, *rand_seed, *mask_seed, crypto)?
        } else {
            let passphrase = &passphrase[..usize::from(*pass_len)];
            let pwe = derive_pwe_hnp(passphrase, &self.bssid, sta, crypto).ok()??;
            SaeSession::new(pwe, *rand_seed, *mask_seed, crypto)?
        };
        let keys = sae.process_peer_commit(&peer_commit, crypto)?;
        let idx = self.find_or_alloc_station(*sta, tsf_us)?;
        let own_commit = sae.own_commit().to_bytes();
        self.stations[idx].state = StationState::SaeCommitted {
            sae,
            peer_commit,
            keys,
        };
        self.build_auth(sta, Auth::new(Auth::SAE, 1, status), &own_commit, out)
    }

    #[cfg(feature = "wifi-wpa3")]
    fn on_sae_confirm(
        &mut self,
        sta: &MacAddr,
        body: &[u8],
        tsf_us: u64,
        out: &mut [u8],
        crypto: &mut impl CryptoBackend,
    ) -> Option<SoftApEvent> {
        let confirm = body.first_chunk::<34>()?;
        let idx = self.find_station(sta)?;
        let station = &mut self.stations[idx];
        // A duplicate Confirm must not disturb a station that is already further along.
        if !matches!(station.state, StationState::SaeCommitted { .. }) {
            return None;
        }
        let StationState::SaeCommitted {
            mut sae,
            peer_commit,
            keys,
        } = core::mem::replace(&mut station.state, StationState::Idle)
        else {
            unreachable!();
        };
        if !sae.verify_peer_confirm(&keys.kck, &peer_commit, confirm, crypto) {
            return None;
        }
        let own_confirm = sae.build_confirm(&keys.kck, &peer_commit, crypto)?;
        station.last_seen_us = tsf_us;
        station.state = StationState::Authenticated {
            akm: Some(StationAkm::Sae {
                pmk: SecretBuf::new(keys.pmk),
                pmkid: keys.pmkid,
            }),
        };
        self.build_auth(sta, Auth::new(Auth::SAE, 2, 0), &own_confirm, out)
    }

    /// Accept an association. In a protected BSS message 1 of the 4-way handshake follows.
    fn on_assoc_req(
        &mut self,
        sta: &MacAddr,
        tsf_us: u64,
        out: &mut [u8],
        second: &mut [u8],
    ) -> Option<SoftApEvent> {
        let idx = self.find_station(sta)?;
        if !matches!(self.stations[idx].state, StationState::Authenticated { .. }) {
            return None;
        }
        self.stations[idx].last_seen_us = tsf_us;
        let capability = Capability::infrastructure(self.is_protected_bss());
        let response = Writer::new(out)
            .put(&self.header(Kind::ASSOC_RESP, sta))
            .put(&AssocResp::accept(capability, self.stations[idx].aid))
            .element(ie::SUPPORTED_RATES, |w| {
                w.put(&SUPPORTED_RATES_IE);
            })
            .finish()?;

        #[cfg(feature = "wifi-net")]
        if self.is_protected_bss() {
            let StationState::Authenticated { akm: Some(akm) } =
                core::mem::replace(&mut self.stations[idx].state, StationState::Idle)
            else {
                return None;
            };
            let anonce = self.next_anonce(tsf_us, sta);
            let replay = 1;
            let m1 = self.build_eapol_m1(sta, replay, &anonce, akm.pmkid(), second)?;
            self.stations[idx].state = StationState::WaitM2 {
                anonce,
                akm,
                replay,
                last_tx_us: tsf_us,
                retries: 0,
            };
            return Some(SoftApEvent::TxMgmtPair(response, m1));
        }
        #[cfg(not(feature = "wifi-net"))]
        let _ = second;

        self.stations[idx].state = StationState::Authorized(Link::Open);
        Some(SoftApEvent::TxMgmt(response))
    }

    /// Take a data frame from a station: EAPOL until it is authorized, then Ethernet.
    fn on_data(
        &mut self,
        mpdu: &[u8],
        tsf_us: u64,
        tx_mgmt: &mut [u8],
        rx_eth: &mut [u8],
        #[cfg(feature = "wifi-net")] crypto: &mut impl CryptoBackend,
    ) -> Option<SoftApEvent> {
        let (header, mut body) = Header::split(mpdu)?;
        if header.flags & (Flags::TO_DS | Flags::FROM_DS) != Flags::TO_DS {
            return None;
        }
        if header.kind.is_qos() {
            (_, body) = QosControl::ref_from_prefix(body).ok()?;
        }
        let sta = &header.addr2;
        let idx = self.find_station(sta)?;
        let protected = header.flags.contains(Flags::PROTECTED);

        #[cfg(feature = "wifi-net")]
        if !protected && !self.stations[idx].is_authorized() {
            let eapol = strip_snap(body)?.strip_prefix(&eapol::ETHERTYPE)?;
            let frame = KeyFrame::parse(eapol)?;
            self.stations[idx].last_seen_us = tsf_us;
            return self.on_eapol(idx, sta, &frame, tsf_us, tx_mgmt, crypto);
        }
        #[cfg(not(feature = "wifi-net"))]
        let _ = tx_mgmt;

        let StationState::Authorized(link) = &mut self.stations[idx].state else {
            return None;
        };
        #[cfg(feature = "wifi-net")]
        let mut plain = [0u8; 1600];
        let llc = match link {
            Link::Open if protected => return None,
            Link::Open => body,
            #[cfg(feature = "wifi-net")]
            Link::Ccmp(session) | Link::CcmpPmf(session) => {
                if !protected {
                    return None;
                }
                let frame = plain.get_mut(..mpdu.len())?;
                frame.copy_from_slice(mpdu);
                let (hdr, body) = frame.split_at_mut(mpdu.len() - body.len());
                let (body, pn) = session.decrypt_data_mpdu(
                    hdr,
                    body,
                    #[cfg(feature = "wifi-ht")]
                    super::RxStatus(0),
                    crypto,
                )?;
                session.release(pn)?;
                body
            }
        };

        // What follows the SNAP header is the EtherType and payload of the Ethernet frame.
        let payload = strip_snap(llc)?;
        let len = Writer::new(rx_eth)
            .put(&EthernetAddrs {
                dst: header.addr3,
                src: *sta,
            })
            .put(payload)
            .finish()?;
        self.stations[idx].last_seen_us = tsf_us;
        Some(SoftApEvent::RxEthernet(len))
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

    /// Build a data frame holding an EAPOL-Key frame.
    #[cfg(feature = "wifi-net")]
    fn build_eapol(
        &mut self,
        dst: &MacAddr,
        key: &KeyHeader,
        data: &[u8],
        out: &mut [u8],
    ) -> Option<usize> {
        let header = Header {
            flags: Flags::FROM_DS,
            ..self.header(Kind::DATA, dst)
        };
        Writer::new(out)
            .put(&header)
            .put(&LLC_SNAP)
            .put(&eapol::ETHERTYPE)
            .put(key)
            .put(data)
            .finish()
    }

    /// Header of a message to a station, with `data_len` octets of key data.
    #[cfg(feature = "wifi-net")]
    fn key_header(
        akm: Akm,
        message: Message,
        replay: u64,
        anonce: &[u8; 32],
        data_len: usize,
    ) -> KeyHeader {
        const DOT1X_2004: u8 = 2;
        const CCMP_KEY_LEN: u16 = 16;
        let info = message.key_info() | akm.descriptor();
        let mut key = KeyHeader::new(DOT1X_2004, info, CCMP_KEY_LEN, replay, data_len as u16);
        key.nonce = *anonce;
        key
    }

    /// Build message 1. An SAE station also gets the PMKID it should find.
    #[cfg(feature = "wifi-net")]
    fn build_eapol_m1(
        &mut self,
        dst: &MacAddr,
        replay: u64,
        anonce: &[u8; 32],
        pmkid: Option<[u8; 16]>,
        out: &mut [u8],
    ) -> Option<usize> {
        let mut data = [0u8; 22];
        let mut w = Writer::new(&mut data);
        if let Some(pmkid) = pmkid {
            w.kde(&kde::Pmkid(pmkid));
        }
        let len = w.finish()?;
        let key = Self::key_header(self.akm()?, Message::M1, replay, anonce, len);
        self.build_eapol(dst, &key, &data[..len], out)
    }

    /// Build message 3, which hands out the group keys. `None` if the crypto engine failed.
    #[cfg(feature = "wifi-net")]
    fn build_eapol_m3(
        &mut self,
        dst: &MacAddr,
        ptk: &Ptk,
        anonce: &[u8; 32],
        replay: u64,
        out: &mut [u8],
        crypto: &mut impl CryptoBackend,
    ) -> Option<usize> {
        let akm = self.akm()?;
        let mut plain = SecretBuf::<96>::zeroed();
        let mut w = Writer::new(&mut plain[..]);
        Self::write_security(akm, &mut w);
        w.kde(&kde::Gtk::new(GTK_KEY_ID, *self.gtk));
        #[cfg(feature = "wifi-wpa3")]
        if let SoftApKeyState::Wpa3Sae { igtk, .. } = &self.security {
            w.kde(&kde::Igtk {
                key_id: IGTK_KEY_ID.into(),
                ipn: [0; 6],
                key: **igtk,
            });
        }
        // Key wrap takes multiples of 8 octets. Padding is 0xDD, then zeros (IEEE 802.11 12.7.2).
        let mut len = w.finish()?;
        if !len.is_multiple_of(8) {
            w.put(&ie::VENDOR);
            len = w.finish()?.next_multiple_of(8);
        }

        let mut wrapped = [0u8; 104];
        let len = aes_key_wrap(&ptk.kek, plain.get(..len)?, &mut wrapped)?;
        let key = Self::key_header(akm, Message::M3, replay, anonce, len);
        let len = self.build_eapol(dst, &key, &wrapped[..len], out)?;
        akm.sign(&ptk.kck, &mut out[EAPOL_OFFSET..len], crypto)
            .ok()?;
        Some(len)
    }

    #[cfg(feature = "wifi-net")]
    fn on_eapol(
        &mut self,
        idx: usize,
        sta: &MacAddr,
        frame: &KeyFrame<'_>,
        now_us: u64,
        out: &mut [u8],
        crypto: &mut impl CryptoBackend,
    ) -> Option<SoftApEvent> {
        let bss_akm = self.akm()?;
        let rx_replay = frame.header.replay.get();
        // The answer to any transmission of the current message counts.
        let is_current = |replay: u64, retries: u8| {
            replay
                .checked_sub(rx_replay)
                .is_some_and(|age| age <= u64::from(retries))
        };
        match (&self.stations[idx].state, frame.message) {
            (
                StationState::WaitM2 {
                    anonce,
                    akm,
                    replay,
                    retries,
                    ..
                },
                // A supplicant that already sets Secure makes its message 2 look like message 4.
                // Only a real message 2 passes the MIC, as the key depends on its nonce.
                Message::M2 | Message::M4,
            ) if is_current(*replay, *retries) => {
                let pmk = match (akm, &self.security) {
                    #[cfg(feature = "wifi-wpa3")]
                    (StationAkm::Sae { pmk, .. }, _) => pmk,
                    (StationAkm::Psk, SoftApKeyState::Wpa2Psk { pmk }) => pmk,
                    _ => return None,
                };
                let context = KeyContext {
                    authenticator: &self.bssid,
                    supplicant: sta,
                    anonce,
                    snonce: &frame.header.nonce,
                };
                let ptk = bss_akm.derive_ptk(pmk, &context, crypto).ok()?;
                if !bss_akm.verify(&ptk.kck, frame, crypto) {
                    return None;
                }

                // A busy or timed-out engine leaves the station in `WaitM2`, so the M1
                // retry timer asks for another M2.
                let anonce = *anonce;
                let replay = replay + 1;
                let len = self.build_eapol_m3(sta, &ptk, &anonce, replay, out, crypto)?;
                self.stations[idx].state = StationState::WaitM4 {
                    anonce,
                    ptk,
                    replay,
                    last_tx_us: now_us,
                    retries: 0,
                };
                Some(SoftApEvent::TxMgmt(len))
            }
            (
                StationState::WaitM4 {
                    ptk,
                    replay,
                    retries,
                    ..
                },
                Message::M4,
            ) if is_current(*replay, *retries) => {
                if !bss_akm.verify(&ptk.kck, frame, crypto) {
                    return None;
                }
                let tk = SecretBuf::new(ptk.tk);
                let session = CcmpSession::new(Pairwise::Host(*tk), Some((GTK_KEY_ID, *self.gtk)));
                self.stations[idx].state = StationState::Authorized(match bss_akm {
                    Akm::Psk => Link::Ccmp(session),
                    #[cfg(feature = "wifi-wpa3")]
                    Akm::Sae => Link::CcmpPmf(session),
                });
                None
            }
            _ => None,
        }
    }

    /// Encapsulate (and CCMP-encrypt if WPA2-PSK) an Ethernet II frame for transmission
    /// to an associated station (`FromDS=1, ToDS=0`).
    pub fn build_tx_ethernet(&mut self, eth: &[u8], out_mpdu: &mut [u8]) -> Option<usize> {
        if eth.len() < 14 || eth.len() > 1514 {
            return None;
        }
        let idx = self.find_station(eth.first_chunk()?)?;
        self.build_tx_ethernet_to(idx, eth, out_mpdu)
    }

    /// The authorized stations an Ethernet frame from the AP goes to: its
    /// destination for a unicast frame, every one for a group frame, as there
    /// is no group-key TX path yet. `eth` must hold at least its header.
    fn recipients(&self, eth: &[u8]) -> Recipients {
        let dst: MacAddr = core::array::from_fn(|i| eth[i]);
        let group = is_group(&dst);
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
        let sta = self.stations[idx].mac;
        let (eth, payload) = EthernetAddrs::ref_from_prefix(eth).ok()?;
        let header = Header {
            flags: Flags::FROM_DS,
            addr3: eth.src,
            ..self.header(Kind::DATA, &sta)
        };
        #[cfg(feature = "wifi-net")]
        if let StationState::Authorized(link) = &mut self.stations[idx].state
            && let Some(session) = link.session()
        {
            return session.encrypt_data_mpdu(
                header.as_bytes(),
                LLC_SNAP.len() + payload.len(),
                out_mpdu,
                &mut SoftCrypto,
                |body| {
                    let (snap, rest) = body.split_at_mut(LLC_SNAP.len());
                    snap.copy_from_slice(&LLC_SNAP);
                    rest.copy_from_slice(payload);
                },
            );
        }
        Writer::new(out_mpdu)
            .put(&header)
            .put(&LLC_SNAP)
            .put(payload)
            .finish()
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
        let now = now_us();
        ap.expire_stations(now);
        let interval_us = u64::from(ap.beacon_interval_tu) * 1024;
        if now.wrapping_sub(ap.last_beacon_us) >= interval_us {
            ap.last_beacon_us = now;
            let mut beacon = [0u8; 160];
            if let Some(len) =
                ap.build_beacon_or_probe_resp(Kind::BEACON, &BROADCAST, now, &mut beacon)
            {
                let _ = self.send_raw_80211(&beacon[..len], RATE_1M_DSSS);
            }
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
    use super::{Error, SoftAp, Wifi, now_us};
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
            let remaining_us = due.saturating_sub(now_us());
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
    use crate::wifi_wpa2::{aes_key_unwrap, derive_ptk};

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
        let blen = ap
            .build_beacon_or_probe_resp(Kind::BEACON, &BROADCAST, 1000, &mut beacon)
            .expect("beacon fits");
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
        let context = KeyContext {
            authenticator: &bssid,
            supplicant: &sta,
            anonce: &anonce,
            snonce: &snonce,
        };
        let sta_ptk = derive_ptk(&pmk, &context, &mut SoftCrypto).expect("soft ptk");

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
        Akm::Psk
            .sign(&sta_ptk.kck, ep2, &mut SoftCrypto)
            .expect("soft hmac");

        let m3_len = match ap.handle_rx_frame(&m2_mpdu, 4000, &mut tx1, &mut tx2, &mut rx_eth) {
            SoftApEvent::TxMgmt(n) => n,
            other => panic!("expected M3 TxMgmt, got {other:?}"),
        };
        let m3_ep = &tx1[32..m3_len];
        let m3 = KeyFrame::parse(m3_ep).expect("M3");
        assert!(Akm::Psk.verify(&sta_ptk.kck, &m3, &mut SoftCrypto));
        let kd_len = u16::from_be_bytes([m3_ep[97], m3_ep[98]]) as usize;
        let mut unwrapped = [0u8; 64];
        let ulen = aes_key_unwrap(
            &sta_ptk.kek,
            &m3_ep[99..99 + kd_len],
            &mut unwrapped,
            &mut SoftCrypto,
        )
        .expect("unwrap M3 GTK");
        let group: &kde::Gtk = kde::find(&unwrapped[..ulen]).expect("GTK KDE");
        assert_eq!((group.key_id(), group.key), (1, gtk));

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
        Akm::Psk
            .sign(&sta_ptk.kck, ep4, &mut SoftCrypto)
            .expect("soft hmac");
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
        use crate::wifi_wpa3::derive_ptk_sha256;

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
        let context = KeyContext {
            authenticator: &bssid,
            supplicant: &sta,
            anonce: &anonce,
            snonce: &snonce,
        };
        let sta_ptk = derive_ptk_sha256(&sta_keys.pmk, &context, &mut SoftCrypto).unwrap();
        let mut rsn = [0u8; 28];
        Akm::Sae.write_rsn(ie::CIPHER_CCMP, &mut Writer::new(&mut rsn));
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
        Akm::Sae.sign(&sta_ptk.kck, ep2, &mut SoftCrypto).unwrap();

        let m3_len = match ap.handle_rx_frame(&m2_mpdu, 4000, &mut tx1, &mut tx2, &mut rx_eth) {
            SoftApEvent::TxMgmt(n) => n,
            other => panic!("expected M3 TxMgmt, got {other:?}"),
        };
        let m3_ep = &tx1[32..m3_len];
        let m3 = KeyFrame::parse(m3_ep).expect("M3");
        assert!(Akm::Sae.verify(&sta_ptk.kck, &m3, &mut SoftCrypto));
        let wlen = u16::from_be_bytes([m3_ep[97], m3_ep[98]]) as usize;
        let mut unwrapped = [0u8; 96];
        let ulen = aes_key_unwrap(
            &sta_ptk.kek,
            &m3_ep[99..99 + wlen],
            &mut unwrapped,
            &mut SoftCrypto,
        )
        .expect("unwrap M3");
        let group: &kde::Gtk = kde::find(&unwrapped[..ulen]).expect("GTK KDE");
        assert_eq!((group.key_id(), group.key), (1, gtk));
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
        Akm::Sae.sign(&sta_ptk.kck, ep4, &mut SoftCrypto).unwrap();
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
        let context = KeyContext {
            authenticator: &bssid,
            supplicant: &sta_hnp,
            anonce: &hnp_anonce,
            snonce: &snonce,
        };
        let hnp_ptk = derive_ptk_sha256(&hnp_keys.pmk, &context, &mut SoftCrypto).unwrap();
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
        Akm::Sae.sign(&hnp_ptk.kck, ep2h, &mut SoftCrypto).unwrap();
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
