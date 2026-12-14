//! Two-MSDU TX batches. One CCMP packet, one sequence number, one ACK.
//! No TX Block Ack agreement is required for a standalone A-MSDU.
use super::{AlignedFrame, Error, Mode, Wifi};

const MTU: usize = 1514;
// DA + SA + length + LLC/SNAP + IP, with alignment between subframes.
const SUBFRAME: usize = MTU + 8;
const BODY: usize = SUBFRAME.next_multiple_of(4) + SUBFRAME;
pub(super) const MPDU: usize = BODY + 26 + 8 + 8;
/// Maximum RX MPDU length when A-MSDU reception is enabled (HT Cap bit 11 = 0:
/// 3839-byte A-MSDU + 26 QoS + 8 CCMP IV + 8 MIC + 4 FCS = 3885, 32B aligned).
pub(super) const RX_MPDU: usize = 3904;

/// Parse one IEEE 802.11 A-MSDU subframe at the start of `buf`, writing the
/// decapsulated Ethernet II frame into `out` and returning `(eth_len, next_offset)`.
/// Returns `Some((0, next_offset))` for valid subframes filtered by destination MAC
/// or oversized for `out`, and `None` on malformed length/LLC or CVE-2020-24588.
pub(super) fn parse_subframe(
    buf: &[u8],
    local_mac: &[u8; 6],
    out: &mut [u8],
) -> Option<(usize, usize)> {
    if buf.len() < 22 {
        return None;
    }
    let da = &buf[0..6];
    let sa = &buf[6..12];
    // Reject spoofed A-MSDU where an LLC/SNAP header is reinterpreted as DA (CVE-2020-24588).
    if da == [0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00] {
        return None;
    }
    let sub_len = usize::from(u16::from_be_bytes([buf[12], buf[13]]));
    if sub_len < 8 || 14 + sub_len > buf.len() {
        return None;
    }
    let llc = &buf[14..14 + sub_len];
    if llc[0..6] != [0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00] {
        return None;
    }
    let eth_len = 12 + (sub_len - 6);
    let total = 14 + sub_len;
    let next = if total < buf.len() {
        total.next_multiple_of(4).min(buf.len())
    } else {
        buf.len()
    };
    if (da != local_mac && (da[0] & 1) == 0) || eth_len > out.len() {
        return Some((0, next));
    }
    out[0..6].copy_from_slice(da);
    out[6..12].copy_from_slice(sa);
    out[12..eth_len].copy_from_slice(&llc[6..]);
    Some((eth_len, next))
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rx_amsdu_roundtrips_two_subframes_and_rejects_spoofed_llc() {
        let local = [0x7c, 0x3e, 0x82, 0x65, 0xd8, 0x9d];
        let peer = [0x94, 0x83, 0xc4, 0xba, 0x5b, 0x0e];

        let mut eth1 = [0u8; 61]; // non-multiple-of-4 length to exercise padding
        eth1[0..6].copy_from_slice(&local);
        eth1[6..12].copy_from_slice(&peer);
        eth1[12..14].copy_from_slice(&[0x08, 0x00]);
        eth1[14..].fill(0xA1);

        let mut eth2 = [0u8; 64];
        eth2[0..6].copy_from_slice(&local);
        eth2[6..12].copy_from_slice(&peer);
        eth2[12..14].copy_from_slice(&[0x08, 0x06]);
        eth2[14..].fill(0xB2);

        let first = eth1.len() + 8;
        let offset = first.next_multiple_of(4);
        let second = eth2.len() + 8;
        let mut amsdu = [0u8; 256];
        TxStorage::subframe(&mut amsdu[..first], &eth1);
        TxStorage::subframe(&mut amsdu[offset..offset + second], &eth2);
        let body = &amsdu[..offset + second];

        let mut out = [0u8; 1536];
        let (n1, next1) = parse_subframe(body, &local, &mut out).expect("subframe 1");
        assert_eq!(&out[..n1], &eth1);
        assert_eq!(next1, offset);

        let (n2, next2) = parse_subframe(&body[next1..], &local, &mut out).expect("subframe 2");
        assert_eq!(&out[..n2], &eth2);
        assert_eq!(next1 + next2, body.len());

        // CVE-2020-24588: an LLC/SNAP header reinterpreted as DA must be rejected.
        let mut spoofed = [0u8; 40];
        spoofed[0..6].copy_from_slice(&[0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00]);
        spoofed[12..14].copy_from_slice(&16u16.to_be_bytes());
        spoofed[14..20].copy_from_slice(&[0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00]);
        assert!(parse_subframe(&spoofed, &local, &mut out).is_none());

        // Subframe addressed to another unicast MAC is skipped (len=0), not fatal.
        let mut other = eth1;
        other[0..6].copy_from_slice(&[0x02, 0x00, 0x00, 0x00, 0x00, 0x01]);
        let mut buf = [0u8; 128];
        TxStorage::subframe(&mut buf[..first], &other);
        assert_eq!(
            parse_subframe(&buf[..first], &local, &mut out),
            Some((0, first))
        );
    }
}
