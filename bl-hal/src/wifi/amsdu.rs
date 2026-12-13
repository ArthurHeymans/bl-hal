//! Two-MSDU TX batches. One CCMP packet, one sequence number, one ACK.
//! No TX Block Ack agreement is required for a standalone A-MSDU.
use super::{AlignedFrame, Error, Mode, Wifi};

const MTU: usize = 1514;
// DA + SA + length + LLC/SNAP + IP, with alignment between subframes.
const SUBFRAME: usize = MTU + 8;
const BODY: usize = SUBFRAME.next_multiple_of(4) + SUBFRAME;
pub(super) const MPDU: usize = BODY + 26 + 8 + 8;

/// Cached staging area. Allocate in a ConstStaticCell, not on the ISR stack.
pub struct TxStorage {
    first: [u8; MTU],
    held: Option<usize>,
    encrypted: AlignedFrame<MPDU>,
}

impl TxStorage {
    pub const fn new() -> Self {
        Self {
            first: [0; MTU],
            held: None,
            encrypted: AlignedFrame([0; MPDU]),
        }
    }

    fn subframe(out: &mut [u8], eth: &[u8]) {
        let len = eth.len() + 8;
        out[..12].copy_from_slice(&eth[..12]);
        out[12..14].copy_from_slice(&((len - 14) as u16).to_be_bytes());
        out[14..20].copy_from_slice(&[0xaa, 0xaa, 3, 0, 0, 0]);
        out[20..len].copy_from_slice(&eth[12..]);
    }

    fn single(&mut self, wifi: &mut Wifi<'_>, n: usize) -> Result<(), Error> {
        let len = wifi.prepare_data(&self.first[..n], &mut self.encrypted.0)?;
        wifi.submit(&self.encrypted.0[..len], super::TxKind::Single)
    }

    fn pair(&mut self, wifi: &mut Wifi<'_>, n: usize, eth: &[u8]) -> Result<(), Error> {
        let first = n + 8;
        let offset = first.next_multiple_of(4);
        let mut hdr = [0; 26];
        hdr[..2].copy_from_slice(&[0x88, 1]);
        hdr[4..10].copy_from_slice(&wifi.bssid);
        hdr[10..16].copy_from_slice(&wifi.mac);
        // Infrastructure ToDS A-MSDU: addr3 is the BSSID, not an inner DA.
        hdr[16..22].copy_from_slice(&wifi.bssid);
        hdr[22..24].copy_from_slice(&wifi.next_qos_seq());
        hdr[24] = 0x80;
        let len = wifi
            .ccmp
            .as_mut()
            .ok_or(Error::ConnectFailed)?
            .encrypt_data_mpdu(
                &hdr,
                offset + eth.len() + 8,
                &mut self.encrypted.0,
                wifi.hw_aes.as_mut(),
                |body| {
                    Self::subframe(&mut body[..first], &self.first[..n]);
                    body[first..offset].fill(0);
                    Self::subframe(&mut body[offset..], eth);
                },
            )
            .ok_or(Error::InvalidFrame)?;
        wifi.submit(&self.encrypted.0[..len], super::TxKind::Aggregate)
    }
}

impl Default for TxStorage {
    fn default() -> Self {
        Self::new()
    }
}

impl Wifi<'_> {
    /// Allow the Embassy driver to aggregate bulk unicast UDP traffic within
    /// one egress poll. The last, unpaired packet is sent without waiting.
    pub fn with_tx_storage(mut self, storage: &'static mut TxStorage) -> Self {
        self.amsdu = Some(storage);
        self
    }

    pub(super) fn flush_held(&mut self) {
        if let Some(buf) = self.amsdu.take() {
            if let Some(n) = buf.held.take()
                && self.associated
                && self.ccmp.is_some()
            {
                super::account_tx(buf.single(self, n));
            }
            self.amsdu = Some(buf);
        }
    }

    pub(super) fn aggregate(&mut self, eth: &[u8]) -> bool {
        let Some(buf) = self.amsdu.take() else {
            return false;
        };
        let bulk = self.associated
            && self.batch.can_pair()
            && self.mode != Mode::Legacy
            && self.ccmp.is_some()
            && (512..=MTU).contains(&eth.len())
            && eth[0] & 1 == 0
            && eth[6..12] == self.mac
            // Keep TCP segments independently retryable. Losing a pair
            // removes two adjacent segments from the same congestion window.
            && match &eth[12..14] {
                [0x08, 0] => eth[23] == 17,
                [0x86, 0xdd] => eth[20] == 17,
                _ => false,
            };
        let paired = if let Some(n) = buf.held.take() {
            if bulk && buf.first[..6] == eth[..6] {
                super::account_tx(buf.pair(self, n, eth));
                true
            } else {
                super::account_tx(buf.single(self, n));
                false
            }
        } else {
            false
        };
        if bulk && !paired {
            buf.first[..eth.len()].copy_from_slice(eth);
            buf.held = Some(eth.len());
        }
        self.amsdu = Some(buf);
        bulk
    }

    pub(super) fn discard_held(&mut self) {
        if let Some(buf) = &mut self.amsdu {
            buf.held = None;
        }
    }
}
