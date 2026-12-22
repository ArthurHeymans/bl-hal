//! Two-MSDU TX batches. One CCMP packet, one sequence number, one ACK.
//! No TX Block Ack agreement is required for a standalone A-MSDU.
use super::wire::{
    EthernetAddrs, Flags, Header, Kind, LLC_SNAP, QosControl, QosHeader, Writer, is_group,
    strip_snap,
};
use super::{AlignedFrame, Error, Mode, Wifi};
use zerocopy::byteorder::big_endian::U16;
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

const MTU: usize = 1514;
// DA + SA + length + LLC/SNAP + IP, with alignment between subframes.
const SUBFRAME: usize = MTU + 8;
const BODY: usize = SUBFRAME.next_multiple_of(4) + SUBFRAME;
pub(super) const MPDU: usize = BODY + 26 + 8 + 8;

/// Header of an A-MSDU subframe.
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
struct SubframeHeader {
    addrs: EthernetAddrs,
    /// Length of the LLC frame that follows, without padding.
    len: U16,
}

/// Parse one IEEE 802.11 A-MSDU subframe at the start of `buf`, writing the
/// decapsulated Ethernet II frame into `out` and returning `(eth_len, next_offset)`.
/// Returns `Some((0, next_offset))` for valid subframes filtered by destination MAC
/// or oversized for `out`, and `None` on malformed length/LLC or CVE-2020-24588.
pub(super) fn parse_subframe(
    buf: &[u8],
    local_mac: &[u8; 6],
    out: &mut [u8],
) -> Option<(usize, usize)> {
    let (header, rest) = SubframeHeader::ref_from_prefix(buf).ok()?;
    let addrs = &header.addrs;
    // Reject spoofed A-MSDU where an LLC/SNAP header is reinterpreted as DA (CVE-2020-24588).
    if addrs.dst == LLC_SNAP {
        return None;
    }
    let llc = rest.get(..usize::from(header.len.get()))?;
    let payload = strip_snap(llc)?;
    // Every subframe but the last is padded to a multiple of 4.
    let next = (size_of::<SubframeHeader>() + llc.len())
        .next_multiple_of(4)
        .min(buf.len());
    if addrs.dst != *local_mac && !is_group(&addrs.dst) {
        return Some((0, next));
    }
    let len = Writer::new(out).put(addrs).put(payload).finish();
    Some((len.unwrap_or(0), next))
}

/// Whether an Ethernet II frame holds UDP over IPv4 or IPv6.
fn is_udp(eth: &[u8]) -> bool {
    const UDP: u8 = 17;
    let protocol = match eth.get(size_of::<EthernetAddrs>()..) {
        Some([0x08, 0x00, ip @ ..]) => ip.get(9),
        Some([0x86, 0xDD, ip @ ..]) => ip.get(6),
        _ => None,
    };
    protocol == Some(&UDP)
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

    /// Add `eth` as one subframe.
    fn subframe(w: &mut Writer<'_>, eth: &[u8]) -> Option<()> {
        let (addrs, payload) = EthernetAddrs::ref_from_prefix(eth).ok()?;
        let len = (LLC_SNAP.len() + payload.len()) as u16;
        w.put(&SubframeHeader {
            addrs: *addrs,
            len: len.into(),
        });
        w.put(&LLC_SNAP).put(payload);
        Some(())
    }

    fn single(&mut self, wifi: &mut Wifi<'_>, n: usize) -> Result<(), Error> {
        let len = wifi.prepare_data(&self.first[..n], &mut self.encrypted.0)?;
        wifi.submit(&self.encrypted.0[..len], super::TxKind::Single)
    }

    fn pair(&mut self, wifi: &mut Wifi<'_>, n: usize, eth: &[u8]) -> Result<(), Error> {
        let first = n + 8;
        let offset = first.next_multiple_of(4);
        let sequence = wifi.next_qos_sequence();
        // addr3 of an A-MSDU to the access point is the BSSID, not an inner destination.
        let header = QosHeader {
            header: Header {
                flags: Flags::TO_DS,
                ..Header::new(Kind::QOS_DATA, wifi.bssid, wifi.mac, wifi.bssid, sequence)
            },
            control: QosControl::new(0, true),
        };
        let len = wifi
            .ccmp
            .as_mut()
            .ok_or(Error::ConnectFailed)?
            .encrypt_data_mpdu(
                header.as_bytes(),
                offset + eth.len() + 8,
                &mut self.encrypted.0,
                &mut wifi.crypto,
                |w| {
                    let padding = [0u8; 3];
                    let _ = Self::subframe(w, &self.first[..n]);
                    w.put(&padding[..offset - first]);
                    let _ = Self::subframe(w, eth);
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
            && EthernetAddrs::ref_from_prefix(eth)
                .is_ok_and(|(addrs, _)| !is_group(&addrs.dst) && addrs.src == self.mac)
            // Keep TCP segments independently retryable. Losing a pair
            // removes two adjacent segments from the same congestion window.
            && is_udp(eth);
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
        TxStorage::subframe(&mut Writer::new(&mut amsdu[..first]), &eth1);
        TxStorage::subframe(&mut Writer::new(&mut amsdu[offset..offset + second]), &eth2);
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
        TxStorage::subframe(&mut Writer::new(&mut buf[..first]), &other);
        assert_eq!(
            parse_subframe(&buf[..first], &local, &mut out),
            Some((0, first))
        );
    }
}
