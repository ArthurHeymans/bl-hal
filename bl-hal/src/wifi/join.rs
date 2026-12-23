//! Joining a network with the radio: sends what [`Join`] writes and hands it what arrives.

use core::task::Poll;

#[cfg(feature = "wifi-net")]
use super::station::SessionKeys;
use super::station::{Credentials, Join, JoinEntropy, MAX_MESSAGE, Step};
#[cfg(feature = "wifi-net")]
use super::wire::{EthernetAddrs, eapol};
use super::wire::{FCS_LEN, Header, Kind, Writer};
use super::{Ac1, ApInfo, Error, RATE_1M_DSSS, TxKind, Wifi, now_us};
#[cfg(feature = "wifi-ht")]
use super::{Mode, ba};
#[cfg(feature = "wifi-net")]
use super::{RATE_6M_OFDM, TX_BUF_LEN};
use crate::mtime::Deadline;
#[cfg(feature = "wifi-net")]
use crate::wifi_wpa2::{CcmpSession, Pairwise};

/// A join in progress.
pub(super) struct Joining {
    join: Join,
    timeout_ms: u32,
    /// When to give up on the answer, or on the whole 4-way handshake.
    deadline: Deadline,
    /// Our last frame is not acknowledged yet.
    sending: bool,
    aid: u16,
}

impl Wifi<'_> {
    /// Derive the keys of a WPA2-Personal network. Takes about 0.15 s.
    #[cfg(feature = "wifi-net")]
    pub fn wpa2_credentials(
        &mut self,
        ssid: &[u8],
        passphrase: &[u8],
    ) -> Result<Credentials<'static>, Error> {
        Credentials::wpa2(ssid, passphrase, &mut self.crypto)
    }

    /// Derive the password element of a WPA3-Personal network.
    #[cfg(feature = "wifi-wpa3")]
    pub fn wpa3_credentials<'a>(
        &mut self,
        ssid: &[u8],
        passphrase: &'a [u8],
    ) -> Result<Credentials<'a>, Error> {
        Credentials::wpa3(ssid, passphrase, &mut self.crypto)
    }

    /// Join `ap` and return the association ID. Blocks until that worked or failed.
    ///
    /// `timeout_ms` limits the wait for each answer, and for the 4-way handshake as a whole.
    pub fn join(
        &mut self,
        ap: &ApInfo,
        credentials: &Credentials<'_>,
        entropy: JoinEntropy,
        timeout_ms: u32,
    ) -> Result<u16, Error> {
        self.start_join(ap, credentials, entropy, timeout_ms)?;
        loop {
            if let Poll::Ready(result) = self.poll_join() {
                return result;
            }
            core::hint::spin_loop();
        }
    }

    /// Leave the current network and start to join `ap`. [`Wifi::poll_join`] does the rest.
    pub fn start_join(
        &mut self,
        ap: &ApInfo,
        credentials: &Credentials<'_>,
        entropy: JoinEntropy,
        timeout_ms: u32,
    ) -> Result<(), Error> {
        self.reset_link();
        // The expensive arithmetic of SAE comes first, so the access point does not wait for it.
        #[cfg(feature = "wifi-ht")]
        let offer_ht = self.ba.enabled() && credentials.are_protected();
        let join = Join::new(
            ap,
            self.mac,
            credentials,
            &entropy,
            |_w| {
                #[cfg(feature = "wifi-ht")]
                if offer_ht {
                    ba::capabilities(_w);
                }
            },
            #[cfg(feature = "wifi-net")]
            &mut self.crypto,
        )?;
        self.set_channel(ap.channel)?;
        self.set_bssid(ap.bssid);
        self.set_sta_mode();

        #[cfg(all(feature = "embassy", feature = "wifi-net"))]
        {
            self.last_ap = Some(*ap);
        }

        let mut message = [0; MAX_MESSAGE];
        let step = join.start(&mut message)?;
        self.joining = Some(Joining {
            join,
            timeout_ms,
            deadline: Deadline::after_ms(timeout_ms),
            sending: false,
            aid: 0,
        });
        let sent = self.perform(step, &message);
        if sent.is_err() {
            self.reset_link();
        }
        sent.map(|_| ())
    }

    /// Continue a join. Handles at most one frame and does not wait for the handshake's frames
    /// to be sent or answered.
    ///
    /// Fails if no join was started, or if the access point sent us away meanwhile.
    pub fn poll_join(&mut self) -> Poll<Result<u16, Error>> {
        if self.joining.is_none() {
            return Poll::Ready(Err(Error::ConnectFailed));
        }
        match self.advance_join() {
            Ok(None) => Poll::Pending,
            Ok(Some(aid)) => {
                self.joining = None;
                self.associated = true;
                self.last_rx_us = now_us();
                #[cfg(feature = "wifi-ht")]
                {
                    self.finish_rx_setup();
                    self.request_tx_ba();
                }
                Poll::Ready(Ok(aid))
            }
            Err(e) => {
                self.reset_link();
                Poll::Ready(Err(e))
            }
        }
    }

    /// Continue a join with every frame that has arrived, up to a limit.
    #[cfg(all(feature = "embassy", feature = "wifi-net"))]
    pub(super) fn drain_join(&mut self) -> Poll<Result<u16, Error>> {
        for _ in 0..16 {
            let result = self.poll_join();
            if result.is_ready() || !self.ingress_pending() {
                return result;
            }
        }
        Poll::Pending
    }

    /// Returns the association ID once joined.
    fn advance_join(&mut self) -> Result<Option<u16>, Error> {
        if self.joining.as_ref().is_some_and(|joining| joining.sending) {
            match self.poll_single() {
                Poll::Pending => return Ok(None),
                Poll::Ready(acked) if !acked? => return Err(Error::ConnectFailed),
                Poll::Ready(_) => {}
            }
        }
        // A deauthentication clears this.
        let joining = self.joining.as_mut().ok_or(Error::ConnectFailed)?;
        if core::mem::take(&mut joining.sending) {
            if joining.join.awaits().is_some() {
                joining.deadline = Deadline::after_ms(joining.timeout_ms);
            }
            #[cfg(feature = "wifi-net")]
            if let Some(keys) = joining.join.acknowledged() {
                let aid = joining.aid;
                self.install_keys(keys)?;
                return Ok(Some(aid));
            }
        }
        if joining.deadline.expired() {
            return Err(Error::ConnectFailed);
        }
        match joining.join.awaits() {
            Some(kind) => self.receive_management(kind),
            #[cfg(feature = "wifi-net")]
            None => self.receive_eapol(),
            #[cfg(not(feature = "wifi-net"))]
            None => Err(Error::ConnectFailed),
        }
    }

    fn receive_management(&mut self, kind: Kind) -> Result<Option<u16>, Error> {
        let mut frame = [0; 512];
        let Some((copied, _, _)) = self.poll_rx_raw(&mut frame) else {
            return Ok(None);
        };
        let frame = &frame[..copied.saturating_sub(FCS_LEN)];
        let Some((header, body)) = Header::split(frame) else {
            return Ok(None);
        };
        let joining = self.joining.as_mut().ok_or(Error::ConnectFailed)?;
        if !header.is_from_ap(kind, &self.mac, &joining.join.ap().bssid) {
            return Ok(None);
        }
        let mut message = [0; MAX_MESSAGE];
        let step = joining.join.on_management(
            body,
            &mut message,
            #[cfg(feature = "wifi-net")]
            &mut self.crypto,
        )?;
        self.perform(step, &message)
    }

    #[cfg(feature = "wifi-net")]
    fn receive_eapol(&mut self) -> Result<Option<u16>, Error> {
        let mut frame = [0; 512];
        let Some(len) = self.poll_rx_ethernet(&mut frame) else {
            return Ok(None);
        };
        let joining = self.joining.as_mut().ok_or(Error::ConnectFailed)?;
        let Some(eapol) = frame[size_of::<EthernetAddrs>()..len].strip_prefix(&eapol::ETHERTYPE)
        else {
            return Ok(None);
        };
        let mut message = [0; MAX_MESSAGE];
        let step = joining
            .join
            .on_eapol(eapol, &mut message, &mut self.crypto)?;
        self.perform(step, &message)
    }

    /// Do what the protocol asks for. Returns the association ID of an open network.
    fn perform(&mut self, step: Step<'_>, message: &[u8]) -> Result<Option<u16>, Error> {
        match step {
            Step::Wait => {}
            Step::Management(kind, len) => {
                let mut frame = [0; size_of::<Header>() + MAX_MESSAGE];
                let len = Writer::new(&mut frame)
                    .put(&self.header(kind, self.bssid))
                    .put(&message[..len])
                    .finish()
                    .ok_or(Error::InvalidFrame)?;
                self.send_joining(&frame[..len], RATE_1M_DSSS, TxKind::Raw)?;
            }
            #[cfg(feature = "wifi-net")]
            Step::Eapol(len) => {
                let mut ethernet = [0; size_of::<EthernetAddrs>() + 2 + MAX_MESSAGE];
                let len = Writer::new(&mut ethernet)
                    .put(&EthernetAddrs {
                        dst: self.bssid,
                        src: self.mac,
                    })
                    .put(&eapol::ETHERTYPE)
                    .put(&message[..len])
                    .finish()
                    .ok_or(Error::InvalidFrame)?;
                let mut frame = [0; TX_BUF_LEN];
                let len = self.prepare_data(&ethernet[..len], &mut frame)?;
                // At the rate of a retry, so there is no second attempt to wait for.
                self.send_joining(&frame[..len], RATE_6M_OFDM, TxKind::Single)?;
            }
            Step::Associated {
                aid,
                elements: _elements,
                open,
            } => {
                #[cfg(feature = "wifi-ht")]
                {
                    self.ba.clear();
                    let mode = if self.ba.enabled() && !open {
                        ba::negotiated(_elements)
                    } else {
                        Mode::Legacy
                    };
                    if mode != Mode::Legacy {
                        self.register_peer(aid, mode)?;
                    }
                    self.mode = mode;
                    self.update_bss(_elements);
                }
                if open {
                    return Ok(Some(aid));
                }
                if let Some(joining) = &mut self.joining {
                    joining.aid = aid;
                    joining.deadline = Deadline::after_ms(joining.timeout_ms);
                }
            }
        }
        Ok(None)
    }

    fn send_joining(&mut self, frame: &[u8], rate: u32, kind: TxKind) -> Result<(), Error> {
        self.drain_ac1()?;
        self.ac1 = Ac1::Single(self.start_frame(frame, rate, kind)?);
        if let Some(joining) = &mut self.joining {
            joining.sending = true;
        }
        Ok(())
    }

    /// Protect everything from here on.
    #[cfg(feature = "wifi-net")]
    fn install_keys(&mut self, mut keys: SessionKeys) -> Result<(), Error> {
        let pairwise = Pairwise::Host(*keys.tk);
        #[cfg(feature = "wifi-ht")]
        let pairwise = if self.mode != Mode::Legacy {
            Self::program_peer(Some(self.bssid), Some(&keys.tk))?;
            Pairwise::Nxmac
        } else {
            pairwise
        };
        self.ccmp = Some(CcmpSession::new(pairwise, Some((keys.gtk_id, *keys.gtk))));
        #[cfg(feature = "wifi-wpa3")]
        {
            self.igtk = keys.igtk.take();
            self.pmf = self.igtk.is_some();
        }
        #[cfg(not(feature = "wifi-wpa3"))]
        let _ = &mut keys;
        Ok(())
    }
}
