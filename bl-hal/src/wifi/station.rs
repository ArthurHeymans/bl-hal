//! The station's side of joining a network, from authentication to the group keys.
//!
//! [`Join`] only holds protocol state. It has no radio and no clock: the caller sends what it
//! writes, reports when the access point acknowledged it, and hands in what arrives. That lets
//! the driver join in small steps, and a test join the real access point without a radio.

use zerocopy::FromBytes;

#[cfg(feature = "wifi-net")]
use super::akm::Akm;
#[cfg(feature = "wifi-net")]
use super::wire::eapol::{KeyFrame, KeyHeader, Message};
#[cfg(feature = "wifi-net")]
use super::wire::kde;
use super::wire::{AssocReq, AssocResp, Auth, Capability, Kind, MacAddr, Writer, ie};
use super::{ApInfo, Error, SUPPORTED_RATES_IE};
#[cfg(feature = "wifi-net")]
use crate::crypto::SecretBuf;
#[cfg(feature = "wifi-net")]
use crate::wifi_wpa2::{CryptoBackend, KeyContext, Ptk, aes_key_unwrap, derive_pmk};
#[cfg(feature = "wifi-wpa3")]
use crate::wifi_wpa3::{
    IgtkSession, SaeCommit, SaeKeys, SaeSession, SecretPoint, derive_pt_h2e, derive_pwe_hnp,
};

/// Room for the largest message a join sends, without its MAC or Ethernet header.
pub(super) const MAX_MESSAGE: usize = 192;

/// What a station needs to know to join a network.
///
/// The slow part of turning a passphrase into keys depends only on the network, so it is done
/// once here and not on every reconnect. See `Wifi::wpa2_credentials` and
/// `Wifi::wpa3_credentials`.
pub struct Credentials<'a>(Secret<'a>);

#[allow(clippy::large_enum_variant)]
enum Secret<'a> {
    Open(core::marker::PhantomData<&'a ()>),
    #[cfg(feature = "wifi-net")]
    Psk {
        pmk: SecretBuf<32>,
    },
    #[cfg(feature = "wifi-wpa3")]
    Sae {
        /// Hash-to-element password element.
        pt: SecretPoint,
        /// Access points without hash-to-element need a password element per pair of addresses.
        passphrase: &'a [u8],
    },
}

impl<'a> Credentials<'a> {
    /// An unprotected network.
    pub const OPEN: Self = Self(Secret::Open(core::marker::PhantomData));

    #[cfg(feature = "wifi-ht")]
    pub(super) fn are_protected(&self) -> bool {
        !matches!(self.0, Secret::Open(_))
    }

    #[cfg(feature = "wifi-net")]
    pub(super) fn wpa2(
        ssid: &[u8],
        passphrase: &[u8],
        crypto: &mut impl CryptoBackend,
    ) -> Result<Self, Error> {
        let pmk = derive_pmk(passphrase, ssid, crypto).map_err(|_| Error::ConnectFailed)?;
        Ok(Self(Secret::Psk {
            pmk: SecretBuf::new(pmk),
        }))
    }

    #[cfg(feature = "wifi-wpa3")]
    pub(super) fn wpa3(
        ssid: &[u8],
        passphrase: &'a [u8],
        crypto: &mut impl CryptoBackend,
    ) -> Result<Self, Error> {
        let pt = derive_pt_h2e(passphrase, ssid, b"", crypto).map_err(|_| Error::ConnectFailed)?;
        Ok(Self(Secret::Sae {
            pt: SecretPoint(pt),
            passphrase,
        }))
    }
}

#[cfg(fuzzing)]
impl Credentials<'static> {
    /// Fixed keys, as deriving real ones for each input takes too long.
    pub(super) fn for_fuzzing(which: u8) -> Self {
        Self(match which % 3 {
            0 => Secret::Open(core::marker::PhantomData),
            1 => Secret::Psk {
                pmk: SecretBuf::new([7; 32]),
            },
            _ => Secret::Sae {
                pt: SecretPoint(p256::AffinePoint::GENERATOR),
                passphrase: b"passphrase",
            },
        })
    }
}

/// Random numbers for one attempt to join, for instance from [`crate::trng::Trng`].
///
/// Never use the same value twice: repeating them gives away the password.
pub struct JoinEntropy {
    /// Our nonce of the 4-way handshake.
    pub snonce: [u8; 32],
    /// Secret scalar of SAE.
    pub rand: [u8; 32],
    /// Mask of SAE.
    pub mask: [u8; 32],
}

#[cfg(feature = "wifi-net")]
impl Drop for JoinEntropy {
    fn drop(&mut self) {
        crate::crypto::scrub_bytes(&mut self.rand);
        crate::crypto::scrub_bytes(&mut self.mask);
    }
}

/// A list of information elements that is sent more than once.
struct Elements<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Elements<N> {
    fn new(write: impl FnOnce(&mut Writer<'_>)) -> Result<Self, Error> {
        let mut bytes = [0; N];
        let mut w = Writer::new(&mut bytes);
        write(&mut w);
        let len = w.finish().ok_or(Error::InvalidFrame)?;
        Ok(Self { bytes, len })
    }

    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// What to do after a frame was handled.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Step<'f> {
    /// Keep waiting. The frame was not for this join, or not genuine.
    Wait,
    /// Send this many octets as the body of a management frame, then wait for the answer.
    Management(Kind, usize),
    /// Association is complete. A protected network now starts the 4-way handshake.
    Associated {
        aid: u16,
        /// Elements of the association response.
        elements: &'f [u8],
        /// There is no handshake to wait for.
        open: bool,
    },
    /// Send this many octets as an EAPOL frame.
    #[cfg(feature = "wifi-net")]
    Eapol(usize),
}

/// Everything the 4-way handshake produced.
#[cfg(feature = "wifi-net")]
pub(super) struct SessionKeys {
    pub tk: SecretBuf<16>,
    pub gtk_id: u8,
    pub gtk: SecretBuf<16>,
    /// Present if management frames are protected.
    #[cfg(feature = "wifi-wpa3")]
    pub igtk: Option<IgtkSession>,
}

/// What the station waits for next.
#[allow(clippy::large_enum_variant)]
enum State {
    OpenAuth {
        #[cfg(feature = "wifi-net")]
        pmk: Option<SecretBuf<32>>,
    },
    #[cfg(feature = "wifi-wpa3")]
    SaeCommit { sae: SaeSession },
    #[cfg(feature = "wifi-wpa3")]
    SaeConfirm {
        sae: SaeSession,
        peer: SaeCommit,
        keys: SaeKeys,
    },
    Association {
        #[cfg(feature = "wifi-net")]
        secret: Option<(Akm, SecretBuf<32>)>,
    },
    #[cfg(feature = "wifi-net")]
    Message1 { akm: Akm, pmk: SecretBuf<32> },
    #[cfg(feature = "wifi-net")]
    Message3 { akm: Akm, ptk: Ptk, replay: u64 },
    /// Message 4 is on its way. The keys count once the access point has it.
    #[cfg(feature = "wifi-net")]
    Message4 { keys: SessionKeys },
    /// Joined, or failed.
    Over,
}

/// One attempt to join an access point.
pub(super) struct Join {
    ap: ApInfo,
    #[cfg(feature = "wifi-net")]
    mac: MacAddr,
    /// RSN elements, sent with the association request and again in message 2.
    security: Elements<32>,
    /// HT, HE and WMM elements.
    capabilities: Elements<64>,
    #[cfg(feature = "wifi-net")]
    snonce: [u8; 32],
    state: State,
}

/// Status of an SAE commit to `ap`. It says how the password element was derived.
#[cfg(feature = "wifi-wpa3")]
fn commit_status(ap: &ApInfo) -> u16 {
    if ap.sae_h2e {
        Auth::SAE_HASH_TO_ELEMENT
    } else {
        0
    }
}

impl Join {
    /// Prepare to join `ap` as `mac`. `capabilities` writes the HT, HE and WMM elements.
    pub(super) fn new(
        ap: &ApInfo,
        mac: MacAddr,
        credentials: &Credentials<'_>,
        entropy: &JoinEntropy,
        capabilities: impl FnOnce(&mut Writer<'_>),
        #[cfg(feature = "wifi-net")] crypto: &mut impl CryptoBackend,
    ) -> Result<Self, Error> {
        #[cfg(feature = "wifi-net")]
        let group_cipher = ap.rsn_group_cipher.unwrap_or(ie::CIPHER_CCMP);
        let (state, security) = match &credentials.0 {
            Secret::Open(_) => (
                State::OpenAuth {
                    #[cfg(feature = "wifi-net")]
                    pmk: None,
                },
                Elements::new(|_| {})?,
            ),
            // We cannot protect A-MSDU headers.
            #[cfg(feature = "wifi-net")]
            _ if ap.spp_amsdu_required => return Err(Error::ConnectFailed),
            #[cfg(feature = "wifi-net")]
            Secret::Psk { pmk } => (
                State::OpenAuth {
                    pmk: Some(SecretBuf::new(**pmk)),
                },
                Elements::new(|w| Akm::Psk.write_rsn(group_cipher, w))?,
            ),
            #[cfg(feature = "wifi-wpa3")]
            Secret::Sae { pt, passphrase } => {
                let (rand, mask) = (entropy.rand, entropy.mask);
                let sae = if ap.sae_h2e {
                    SaeSession::from_pt(&pt.0, &mac, &ap.bssid, rand, mask, crypto)
                } else {
                    derive_pwe_hnp(passphrase, &mac, &ap.bssid, crypto)
                        .ok()
                        .flatten()
                        .and_then(|pwe| SaeSession::new(pwe, rand, mask, crypto))
                };
                let security = Elements::new(|w| {
                    Akm::Sae.write_rsn(group_cipher, w);
                    if ap.sae_h2e {
                        super::akm::write_h2e(w);
                    }
                })?;
                let sae = sae.ok_or(Error::ConnectFailed)?;
                (State::SaeCommit { sae }, security)
            }
        };
        #[cfg(all(feature = "wifi-net", not(feature = "wifi-wpa3")))]
        let _ = crypto;
        #[cfg(not(feature = "wifi-net"))]
        let _ = (entropy, mac);
        Ok(Self {
            ap: *ap,
            #[cfg(feature = "wifi-net")]
            mac,
            security,
            capabilities: Elements::new(capabilities)?,
            #[cfg(feature = "wifi-net")]
            snonce: entropy.snonce,
            state,
        })
    }

    pub(super) fn ap(&self) -> &ApInfo {
        &self.ap
    }

    /// Write the body of the first authentication frame.
    pub(super) fn start(&self, out: &mut [u8]) -> Result<Step<'static>, Error> {
        let mut w = Writer::new(out);
        match &self.state {
            #[cfg(feature = "wifi-wpa3")]
            State::SaeCommit { sae } => {
                w.put(&Auth::new(Auth::SAE, 1, commit_status(&self.ap)));
                w.put(&sae.own_commit().to_bytes());
            }
            _ => {
                w.put(&Auth::new(Auth::OPEN_SYSTEM, 1, 0));
            }
        }
        management(Kind::AUTH, &w)
    }

    /// The kind of management frame that answers what was sent last.
    pub(super) fn awaits(&self) -> Option<Kind> {
        match self.state {
            State::OpenAuth { .. } => Some(Kind::AUTH),
            #[cfg(feature = "wifi-wpa3")]
            State::SaeCommit { .. } | State::SaeConfirm { .. } => Some(Kind::AUTH),
            State::Association { .. } => Some(Kind::ASSOC_RESP),
            _ => None,
        }
    }

    /// Handle the body of the awaited management frame. The access point sends each only once,
    /// so an unexpected one ends the attempt.
    pub(super) fn on_management<'f>(
        &mut self,
        body: &'f [u8],
        out: &mut [u8],
        #[cfg(feature = "wifi-net")] crypto: &mut impl CryptoBackend,
    ) -> Result<Step<'f>, Error> {
        #[cfg(all(feature = "wifi-net", not(feature = "wifi-wpa3")))]
        let _ = crypto;
        match core::mem::replace(&mut self.state, State::Over) {
            State::OpenAuth {
                #[cfg(feature = "wifi-net")]
                pmk,
            } => {
                let (auth, _) = Auth::ref_from_prefix(body).map_err(|_| Error::ConnectFailed)?;
                if (auth.transaction.get(), auth.status.get()) != (2, 0) {
                    return Err(Error::ConnectFailed);
                }
                self.state = State::Association {
                    #[cfg(feature = "wifi-net")]
                    secret: pmk.map(|pmk| (Akm::Psk, pmk)),
                };
                self.write_association(out)
            }
            #[cfg(feature = "wifi-wpa3")]
            State::SaeCommit { mut sae } => {
                let (auth, body) = Auth::ref_from_prefix(body).map_err(|_| Error::ConnectFailed)?;
                if *auth != Auth::new(Auth::SAE, 1, commit_status(&self.ap)) {
                    return Err(Error::ConnectFailed);
                }
                let peer = SaeCommit::from_bytes(body).ok_or(Error::ConnectFailed)?;
                let keys = sae
                    .process_peer_commit(&peer, crypto)
                    .ok_or(Error::ConnectFailed)?;
                let confirm = sae
                    .build_confirm(&keys.kck, &peer, crypto)
                    .ok_or(Error::ConnectFailed)?;
                self.state = State::SaeConfirm { sae, peer, keys };
                let mut w = Writer::new(out);
                w.put(&Auth::new(Auth::SAE, 2, 0)).put(&confirm);
                management(Kind::AUTH, &w)
            }
            #[cfg(feature = "wifi-wpa3")]
            State::SaeConfirm { sae, peer, keys } => {
                let (auth, body) = Auth::ref_from_prefix(body).map_err(|_| Error::ConnectFailed)?;
                if *auth != Auth::new(Auth::SAE, 2, 0)
                    || !sae.verify_peer_confirm(&keys.kck, &peer, body, crypto)
                {
                    return Err(Error::ConnectFailed);
                }
                self.state = State::Association {
                    secret: Some((Akm::Sae, SecretBuf::new(keys.pmk))),
                };
                self.write_association(out)
            }
            State::Association {
                #[cfg(feature = "wifi-net")]
                secret,
            } => {
                let (response, elements) =
                    AssocResp::ref_from_prefix(body).map_err(|_| Error::ConnectFailed)?;
                if response.status != 0 {
                    return Err(Error::ConnectFailed);
                }
                #[cfg(feature = "wifi-net")]
                let open = secret.is_none();
                #[cfg(not(feature = "wifi-net"))]
                let open = true;
                #[cfg(feature = "wifi-net")]
                if let Some((akm, pmk)) = secret {
                    self.state = State::Message1 { akm, pmk };
                }
                Ok(Step::Associated {
                    aid: response.aid(),
                    elements,
                    open,
                })
            }
            other => {
                self.state = other;
                Ok(Step::Wait)
            }
        }
    }

    fn write_association(&self, out: &mut [u8]) -> Result<Step<'static>, Error> {
        let security = self.security.as_bytes();
        let mut w = Writer::new(out);
        w.put(&AssocReq {
            capability: Capability::infrastructure(!security.is_empty()),
            listen_interval: 10.into(),
        });
        w.element(ie::SSID, |w| {
            w.put(self.ap.ssid());
        });
        w.element(ie::SUPPORTED_RATES, |w| {
            w.put(&SUPPORTED_RATES_IE);
        });
        w.put(security).put(self.capabilities.as_bytes());
        management(Kind::ASSOC_REQ, &w)
    }

    /// Handle an EAPOL frame. Anyone can send one, so a frame that does not check out is
    /// ignored and the real one can still arrive.
    #[cfg(feature = "wifi-net")]
    pub(super) fn on_eapol(
        &mut self,
        eapol: &[u8],
        out: &mut [u8],
        crypto: &mut impl CryptoBackend,
    ) -> Result<Step<'static>, Error> {
        let Some(frame) = KeyFrame::parse(eapol) else {
            return Ok(Step::Wait);
        };
        let received = frame.header.replay.get();
        match (&self.state, frame.message) {
            (State::Message1 { akm, pmk }, Message::M1) => {
                let akm = *akm;
                let context = KeyContext {
                    authenticator: &self.ap.bssid,
                    supplicant: &self.mac,
                    anonce: &frame.header.nonce,
                    snonce: &self.snonce,
                };
                let ptk = akm
                    .derive_ptk(pmk, &context, crypto)
                    .map_err(|_| Error::ConnectFailed)?;
                let data = self.security.as_bytes();
                let mut key = key_header(akm, Message::M2, ptk.tk.len() as u16, received, data);
                key.nonce = self.snonce;
                let len = write_signed(akm, &ptk, &key, data, out, crypto)?;
                self.state = State::Message3 {
                    akm,
                    ptk,
                    replay: received,
                };
                Ok(Step::Eapol(len))
            }
            (State::Message3 { akm, ptk, replay }, Message::M3) if received > *replay => {
                let Some(keys) = open_message_3(*akm, ptk, &frame, crypto) else {
                    return Ok(Step::Wait);
                };
                let key = key_header(*akm, Message::M4, 0, received, &[]);
                let len = write_signed(*akm, ptk, &key, &[], out, crypto)?;
                self.state = State::Message4 { keys };
                Ok(Step::Eapol(len))
            }
            _ => Ok(Step::Wait),
        }
    }

    /// The access point acknowledged the last frame. Returns the keys if that was message 4.
    #[cfg(feature = "wifi-net")]
    pub(super) fn acknowledged(&mut self) -> Option<SessionKeys> {
        match core::mem::replace(&mut self.state, State::Over) {
            State::Message4 { keys } => Some(keys),
            other => {
                self.state = other;
                None
            }
        }
    }
}

fn management(kind: Kind, w: &Writer<'_>) -> Result<Step<'static>, Error> {
    let len = w.finish().ok_or(Error::InvalidFrame)?;
    Ok(Step::Management(kind, len))
}

#[cfg(feature = "wifi-net")]
fn key_header(akm: Akm, message: Message, key_len: u16, replay: u64, data: &[u8]) -> KeyHeader {
    // 802.1X-2001 for WPA2 and 802.1X-2004 for WPA3, which is what access points expect.
    let version = match akm {
        Akm::Psk => 1,
        #[cfg(feature = "wifi-wpa3")]
        Akm::Sae => 2,
    };
    let info = message.key_info() | akm.descriptor();
    KeyHeader::new(version, info, key_len, replay, data.len() as u16)
}

#[cfg(feature = "wifi-net")]
fn write_signed(
    akm: Akm,
    ptk: &Ptk,
    key: &KeyHeader,
    data: &[u8],
    out: &mut [u8],
    crypto: &mut impl CryptoBackend,
) -> Result<usize, Error> {
    let len = Writer::new(out)
        .put(key)
        .put(data)
        .finish()
        .ok_or(Error::InvalidFrame)?;
    akm.sign(&ptk.kck, &mut out[..len], crypto)
        .map_err(|_| Error::ConnectFailed)?;
    Ok(len)
}

/// Check message 3 and take the group keys out of it.
#[cfg(feature = "wifi-net")]
fn open_message_3(
    akm: Akm,
    ptk: &Ptk,
    frame: &KeyFrame<'_>,
    crypto: &mut impl CryptoBackend,
) -> Option<SessionKeys> {
    if usize::from(frame.header.key_len()) != ptk.tk.len() || !akm.verify(&ptk.kck, frame, crypto) {
        return None;
    }
    let mut plain = SecretBuf::<400>::zeroed();
    let len = aes_key_unwrap(&ptk.kek, frame.data, &mut plain[..], crypto)?;
    let gtk: &kde::Gtk = kde::find(&plain[..len])?;
    Some(SessionKeys {
        tk: SecretBuf::new(ptk.tk),
        gtk_id: gtk.key_id(),
        gtk: SecretBuf::new(gtk.key),
        #[cfg(feature = "wifi-wpa3")]
        igtk: match akm {
            Akm::Psk => None,
            Akm::Sae => Some(IgtkSession::new(kde::find(&plain[..len])?)),
        },
    })
}

#[cfg(all(test, feature = "wifi-wpa3"))]
mod tests {
    use super::super::parse_beacon_or_probe_resp;
    use super::super::softap::{SoftAp, SoftApConfig, SoftApEntropy, SoftApEvent, SoftApSecurity};
    use super::super::wire::{Flags, Header, LLC_SNAP, SequenceControl, eapol};
    use super::*;
    use crate::wifi_wpa2::SoftCrypto;

    const BSSID: MacAddr = [2, 0, 0, 0, 0, 1];
    const STATION: MacAddr = [2, 0, 0, 0, 0, 2];
    const SSID: &[u8] = b"network";
    const PASSPHRASE: &[u8] = b"passphrase";

    /// Carry frames between a joining station and an access point until neither has more to say.
    /// Returns whether the station thinks it joined, and what the access point does.
    fn join(
        security: SoftApSecurity<'_>,
        credentials: &Credentials<'_>,
        h2e: bool,
    ) -> (bool, usize) {
        let crypto = &mut SoftCrypto;
        let config = SoftApConfig {
            ssid: SSID,
            channel: 1,
            beacon_interval_tu: 100,
            security,
        };
        let entropy = SoftApEntropy {
            gtk: [1; 16],
            igtk: [2; 16],
            secret: [3; 32],
        };
        let mut access_point = SoftAp::new(BSSID, &config, entropy).unwrap();
        let mut probe = [0; 64];
        let len = Writer::new(&mut probe)
            .put(&Header::new(
                Kind::PROBE_REQ,
                BSSID,
                STATION,
                BSSID,
                SequenceControl::new(0),
            ))
            .element(ie::SSID, |w| {
                w.put(SSID);
            })
            .finish()
            .unwrap();
        let mut response = [0; 256];
        let SoftApEvent::TxMgmt(len) =
            access_point.handle_rx_frame(&probe[..len], 0, &mut response, &mut [], &mut [])
        else {
            panic!("no probe response");
        };
        let mut ap = parse_beacon_or_probe_resp(&response[..len], 1, 0).unwrap();
        // Our access point offers both ways to derive the password element.
        ap.sae_h2e &= h2e;
        let entropy = JoinEntropy {
            snonce: [4; 32],
            rand: [5; 32],
            mask: [6; 32],
        };
        let mut station = Join::new(&ap, STATION, credentials, &entropy, |_| {}, crypto).unwrap();

        let mut message = [0; MAX_MESSAGE];
        let mut step = station.start(&mut message);
        let mut joined = false;
        let mut now = 0;
        loop {
            let mut frame = [0; 256];
            let mut w = Writer::new(&mut frame);
            let sequence = SequenceControl::new(0);
            match step {
                Ok(Step::Management(kind, len)) => {
                    w.put(&Header::new(kind, BSSID, STATION, BSSID, sequence));
                    w.put(&message[..len]);
                }
                Ok(Step::Eapol(len)) => {
                    w.put(&Header {
                        flags: Flags::TO_DS,
                        ..Header::new(Kind::DATA, BSSID, STATION, BSSID, sequence)
                    });
                    w.put(&LLC_SNAP).put(&eapol::ETHERTYPE).put(&message[..len]);
                }
                _ => return (joined, access_point.authorized_count()),
            }
            let len = w.finish().unwrap();
            now += 1000;
            let (mut first, mut second, mut ethernet) = ([0; 256], [0; 256], [0; 1536]);
            let event = access_point.handle_rx_frame(
                &frame[..len],
                now,
                &mut first,
                &mut second,
                &mut ethernet,
            );
            joined |= station.acknowledged().is_some();
            let (first, second) = match event {
                SoftApEvent::TxMgmt(len) => (&first[..len], &[][..]),
                SoftApEvent::TxMgmtPair(a, b) => (&first[..a], &second[..b]),
                _ => (&[][..], &[][..]),
            };
            step = Ok(Step::Wait);
            for frame in [first, second] {
                let Some((header, body)) = Header::split(frame) else {
                    continue;
                };
                step = if header.kind.is_mgmt() {
                    assert_eq!(Some(header.kind), station.awaits());
                    station
                        .on_management(body, &mut message, crypto)
                        .map(|step| match step {
                            Step::Associated { open, .. } => {
                                joined = open;
                                Step::Wait
                            }
                            Step::Management(kind, len) => Step::Management(kind, len),
                            _ => Step::Wait,
                        })
                } else {
                    let eapol = &body[LLC_SNAP.len() + eapol::ETHERTYPE.len()..];
                    station.on_eapol(eapol, &mut message, crypto)
                };
            }
        }
    }

    #[test]
    fn station_joins_our_access_point_with_the_right_password_only() {
        let crypto = &mut SoftCrypto;
        assert_eq!(
            join(SoftApSecurity::Open, &Credentials::OPEN, false),
            (true, 1)
        );

        let wpa2 = Credentials::wpa2(SSID, PASSPHRASE, crypto).unwrap();
        assert_eq!(
            join(SoftApSecurity::Wpa2Psk(PASSPHRASE), &wpa2, false),
            (true, 1)
        );
        assert_eq!(
            join(SoftApSecurity::Wpa2Psk(b"different"), &wpa2, false),
            (false, 0)
        );

        let wpa3 = Credentials::wpa3(SSID, PASSPHRASE, crypto).unwrap();
        for h2e in [true, false] {
            assert_eq!(
                join(SoftApSecurity::Wpa3Sae(PASSPHRASE), &wpa3, h2e),
                (true, 1)
            );
            assert_eq!(
                join(SoftApSecurity::Wpa3Sae(b"different"), &wpa3, h2e),
                (false, 0)
            );
        }
    }
}
