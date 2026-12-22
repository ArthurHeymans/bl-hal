//! Immediate compressed Block Ack, with independent receive agreements.
//! NXMAC sends the on-air ACKs. Only authenticated unicast data enters the
//! software window. Sequence numbers are 12 bits; comparisons span < 2048.
use super::wire::block_ack::{
    self, ActionFrame, AddbaRequest, AddbaResponse, Delba, Params, Variant, action,
};
use super::wire::ie::{self, HtCapabilities, elements};
#[cfg(feature = "wifi-he")]
use super::wire::ie::{HeCapabilities, HeOperation};
use super::wire::{Flags, Header, Kind, Writer};
use super::{Error, RATE_6M_OFDM, Wifi, now_us, pac};
use crate::mtime::Deadline;
use crate::wifi_wpa2::{CcmpSession, RxPn};
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use zerocopy::byteorder::little_endian::{U16, U32};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

// Reserve enough room for every full-sized frame we acknowledge. Traffic on
// the secondary TID must never consume best-effort reorder capacity.
const BEST_EFFORT: usize = 24;
const OTHER: usize = 4;
// Match the TX ADDBA response deadline. Never install an old proposal after
// a delayed EAPOL exchange: the AP may already have abandoned this setup.
const SETUP_TIMEOUT_US: u64 = 500_000;
// Vendor reorder timeout: 50 ms, in the same units as schedule_wake.
const GAP_TICKS: u64 = embassy_time_driver::TICK_HZ.div_ceil(20);
#[cfg(feature = "wifi-he")]
fn supports_he() -> bool {
    pac::WIFI.mac_capabilities().read().he() && pac::WIFI.hdm_config().read().he()
}
const MAX_FRAME: usize = 1536;
const HALF: u16 = 2048;
const MASK: u16 = 4095;
// Microsoft OUI, WMM, information element, version 1, no U-APSD.
const WMM_INFORMATION: [u8; 7] = [0, 0x50, 0xf2, 2, 0, 1, 0];

pub(super) static HE_RX: AtomicU32 = AtomicU32::new(0);
pub(super) static HE_TX: AtomicU32 = AtomicU32::new(0);
pub(super) static ACCEPTED: AtomicU32 = AtomicU32::new(0);
// Per-association evidence. No request, an expired request and a lost
// response all require different follow-up when throughput falls.
static REQUESTS: AtomicU32 = AtomicU32::new(0);
static EXPIRED: AtomicU32 = AtomicU32::new(0);
static DECLINED: AtomicU32 = AtomicU32::new(0);
static UNACKED: AtomicU32 = AtomicU32::new(0);
static UNKNOWN_BAR: AtomicU32 = AtomicU32::new(0);
static INSTALLED: AtomicU32 = AtomicU32::new(0);

/// Receive Block Ack setup since the last peer registration. The TID mask
/// records installations, not currently active agreements.
#[derive(Debug, Clone, Copy)]
pub struct RxSetup {
    pub requests: u32,
    pub expired: u32,
    pub declined: u32,
    pub unacked_responses: u32,
    pub unknown_bars: u32,
    pub installed_tids: u32,
}

pub(super) fn setup() -> RxSetup {
    RxSetup {
        requests: REQUESTS.load(Relaxed),
        expired: EXPIRED.load(Relaxed),
        declined: DECLINED.load(Relaxed),
        unacked_responses: UNACKED.load(Relaxed),
        unknown_bars: UNKNOWN_BAR.load(Relaxed),
        installed_tids: INSTALLED.load(Relaxed),
    }
}
pub(super) static RELEASED: AtomicU32 = AtomicU32::new(0);
pub(super) static BUFFERED: AtomicU32 = AtomicU32::new(0);
pub(super) static RECOVERED: AtomicU32 = AtomicU32::new(0);
pub(super) static SKIPPED: AtomicU32 = AtomicU32::new(0);
pub(super) static FULL: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy)]
struct Packet {
    pn: RxPn,
    arrived: u64,
    seq: u16,
    len: u16,
    sub: u8,
    last: bool,
}
type Payload = [u8; MAX_FRAME];

/// Caller-owned cached payload storage. Place this in a `StaticCell`, not
/// on the E907 stack. No DMA engine accesses these authenticated frames.
pub struct RxStorage {
    slots: [Option<Packet>; BEST_EFFORT + OTHER],
    data: [Payload; BEST_EFFORT + OTHER],
}

impl RxStorage {
    pub const fn new() -> Self {
        Self {
            slots: [None; BEST_EFFORT + OTHER],
            data: [[0; MAX_FRAME]; BEST_EFFORT + OTHER],
        }
    }
}

// Reserve the first agreement for best effort. Some APs set up a
// high-priority TID before sending any ordinary network traffic.
#[derive(Default)]
pub(super) struct Rx(Option<[Window; 2]>);

impl Rx {
    pub(super) fn enabled(&self) -> bool {
        self.0.is_some()
    }
    pub(super) fn buffered(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|windows| windows.iter().any(|w| w.oldest.is_some()))
    }
    pub(super) fn clear(&mut self) {
        if let Some(windows) = &mut self.0 {
            for w in windows {
                w.clear();
            }
        }
    }
    fn candidate(&mut self, tid: u8) -> Option<&mut Window> {
        let w = &mut self.0.as_mut()?[usize::from(tid != 0)];
        let reserved = match &w.state {
            State::Idle => None,
            State::AwaitingKey(a) | State::Active(a) | State::Draining { old: a, .. } => Some(a),
        };
        reserved.is_none_or(|a| a.tid == tid).then_some(w)
    }
    pub(super) fn active(&mut self, tid: u8) -> Option<&mut Window> {
        self.candidate(tid)
            .filter(|w| matches!(w.state, State::Active(_)))
    }
    pub(super) fn pop(&mut self, session: &mut CcmpSession, out: &mut [u8]) -> Option<usize> {
        self.0
            .as_mut()?
            .iter_mut()
            .find_map(|w| w.pop(session, out))
    }
    pub(super) fn arm(&self, cx: &core::task::Context<'_>) {
        if let Some(windows) = &self.0 {
            for w in windows {
                w.arm(cx);
            }
        }
    }
}
impl Default for RxStorage {
    fn default() -> Self {
        Self::new()
    }
}
struct Agreement {
    tid: u8,
    token: u8,
    size: u16,
    requested_at: u64,
    head: u16,
    // Number of positions to retire, including gaps, after BAR/window advance.
    advance: u16,
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    // The AP may send ADDBA while EAPOL is still in progress. Do not
    // enable hardware BA until the pairwise key has been installed.
    AwaitingKey(Agreement),
    Active(Agreement),
    Draining {
        old: Agreement,
        next: Option<Agreement>,
    },
}

impl State {
    // The AP can already be using the new agreement while the old window drains.
    fn negotiated(&self) -> Option<&Agreement> {
        match self {
            Self::Active(a) => Some(a),
            Self::Draining { next, .. } => next.as_ref(),
            Self::Idle | Self::AwaitingKey(_) => None,
        }
    }
}

pub(super) struct Window {
    state: State,
    slots: &'static mut [Option<Packet>],
    // None on the in-order path. Only buffered frames need a gap timer.
    oldest: Option<u64>,
    data: &'static mut [Payload],
}

impl Window {
    fn new(slots: &'static mut [Option<Packet>], data: &'static mut [Payload]) -> Self {
        Self {
            state: State::Idle,
            slots,
            oldest: None,
            data,
        }
    }

    pub(super) fn clear(&mut self) {
        self.state = State::Idle;
        self.slots.fill(None);
        self.oldest = None;
    }

    // DELBA and renegotiation must deliver already acknowledged packets.
    // poll_rx_ethernet drains ready packets before taking another descriptor.
    fn replace(&mut self, next: Option<Agreement>) {
        self.state = match core::mem::take(&mut self.state) {
            State::Active(old) | State::Draining { old, .. } if self.oldest.is_some() => {
                State::Draining { old, next }
            }
            _ => next.map_or(State::Idle, State::Active),
        };
    }

    /// An authenticated frame at the head is already in the caller's
    /// Ethernet buffer. No need to round-trip it through a reorder slot.
    pub(super) fn take_head(&mut self, seq: u16) -> bool {
        let State::Active(a) = &mut self.state else {
            return false;
        };
        if a.head != seq || a.advance != 0 {
            return false;
        }
        if self.oldest.is_some() {
            RECOVERED.fetch_add(1, Relaxed);
        }
        a.head = (a.head + 1) & MASK;
        true
    }

    pub(super) fn has_free_slots(&self, count: usize) -> bool {
        self.slots[..self.data.len()]
            .iter()
            .filter(|s| s.is_none())
            .count()
            >= count
    }

    pub(super) fn is_head(&self, seq: u16) -> bool {
        matches!(&self.state, State::Active(a) if a.head == seq && a.advance == 0)
    }

    pub(super) fn insert(&mut self, seq: u16, pn: RxPn, frame: &[u8]) {
        self.insert_subframe(seq, 0, true, pn, frame);
    }

    pub(super) fn insert_subframe(
        &mut self,
        seq: u16,
        sub: u8,
        last: bool,
        pn: RxPn,
        frame: &[u8],
    ) {
        let State::Active(a) = &mut self.state else {
            return;
        };
        let distance = seq.wrapping_sub(a.head) & MASK;
        if distance >= HALF
            || frame.len() > MAX_FRAME
            || self
                .slots
                .iter()
                .flatten()
                .any(|p| p.seq == seq && p.sub == sub)
        {
            return;
        }
        // Pop all ready packets before taking another MPDU from the ring.
        // There can be at most size-1 packets waiting behind a hole.
        let Some(index) = self.slots[..self.data.len()]
            .iter()
            .position(Option::is_none)
        else {
            FULL.fetch_add(1, Relaxed);
            return;
        };
        self.data[index][..frame.len()].copy_from_slice(frame);
        let arrived = embassy_time_driver::now();
        self.oldest.get_or_insert(arrived);
        self.slots[index] = Some(Packet {
            pn,
            arrived,
            seq,
            len: frame.len() as u16,
            sub,
            last,
        });
        if distance != 0 {
            BUFFERED.fetch_add(1, Relaxed);
        }
        a.advance = a.advance.max((distance + 1).saturating_sub(a.size));
    }

    pub(super) fn pop(&mut self, session: &mut CcmpSession, out: &mut [u8]) -> Option<usize> {
        let (a, draining) = match &mut self.state {
            State::Active(a) if self.oldest.is_some() || a.advance != 0 => (a, false),
            State::Draining { old, .. } => (old, true),
            _ => return None,
        };
        let now = embassy_time_driver::now();
        loop {
            let mut first = None;
            let mut gap = (HALF, u8::MAX);
            for (index, slot) in self.slots[..self.data.len()].iter().enumerate() {
                if let Some(p) = slot {
                    let d = p.seq.wrapping_sub(a.head) & MASK;
                    if draining || now.wrapping_sub(p.arrived) >= GAP_TICKS {
                        a.advance = a.advance.max(d);
                    }
                    let key = (d, p.sub);
                    if key < gap {
                        gap = key;
                        first = Some(index);
                    }
                }
            }
            let skip = gap.0.min(a.advance);
            if skip != 0 {
                SKIPPED.fetch_add(u32::from(skip), Relaxed);
            }
            a.head = (a.head + skip) & MASK;
            a.advance -= skip;
            if gap.0 > skip {
                return None;
            }
            let index = first?;
            let p = self.slots[index].take()?;
            if self.oldest == Some(p.arrived) {
                self.oldest = self.slots.iter().flatten().map(|p| p.arrived).min();
            }
            if p.last {
                a.head = (a.head + 1) & MASK;
                a.advance = a.advance.saturating_sub(1);
            }
            // An undersized caller buffer drops this MSDU, as for non-BA
            // traffic. Keep draining before taking another RX descriptor.
            let len = usize::from(p.len);
            let pn_ok = !p.last || session.release(p.pn).is_some();
            let delivered = len <= out.len() && pn_ok;
            if delivered {
                out[..len].copy_from_slice(&self.data[index][..len]);
                RELEASED.fetch_add(1, Relaxed);
            }
            // A paired TX can process a BAR before the next receive poll.
            // Publish the replacement as soon as the last old slot leaves.
            if draining && self.oldest.is_none() {
                if let State::Draining { next, .. } = core::mem::take(&mut self.state) {
                    self.state = next.map_or(State::Idle, State::Active);
                }
                return delivered.then_some(len);
            }
            if delivered {
                return Some(len);
            }
        }
    }

    pub(super) fn arm(&self, cx: &core::task::Context<'_>) {
        if let Some(oldest) = self.oldest {
            embassy_time_driver::schedule_wake(oldest.saturating_add(GAP_TICKS), cx.waker());
        }
    }
}

/// Write the HT, HE and WMM elements of an association request.
pub(super) fn capabilities(w: &mut Writer<'_>) {
    // HT20, disabled SM power save, 64 KiB A-MPDU, 16 us spacing,
    // one stream, MCS 0..7, identical TX/RX sets.
    let mut mcs_set = [0; 16];
    mcs_set[0] = 0xFF;
    mcs_set[12] = 1;
    w.element(ie::HT_CAPABILITIES, |w| {
        w.put(&HtCapabilities {
            info: 12.into(),
            ampdu: 0x1F,
            mcs_set,
            extended: U16::ZERO,
            beamforming: U32::ZERO,
            antenna_selection: 0,
        });
    });
    #[cfg(feature = "wifi-he")]
    if supports_he() {
        // BL616 WIFI6_HE_MCS=1: one spatial stream, MCS 0..9, 20 MHz only.
        const MCS_0_TO_9: U16 = U16::new(0xFFFD);
        let mut phy = [0; 11];
        phy[1] = HeCapabilities::PHY1_SHORT_GI;
        if pac::WIFI.hdm_config().read().ldpc_rx() {
            phy[1] |= HeCapabilities::PHY1_LDPC;
        }
        phy[9] = 0x80; // nominal packet padding: 16 us
        w.element(ie::EXTENSION, |w| {
            w.put(&ie::EXT_HE_CAPABILITIES).put(&HeCapabilities {
                mac: [0; 6],
                phy,
                rx_mcs: MCS_0_TO_9,
                tx_mcs: MCS_0_TO_9,
            });
        });
    }
    w.element(ie::VENDOR, |w| {
        w.put(&WMM_INFORMATION);
    });
}

/// BSS Color Information from the HE Operation element.
#[cfg(feature = "wifi-he")]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BssColor {
    Disabled,
    Enabled { color: u8, partial: bool },
}

#[cfg(feature = "wifi-he")]
impl BssColor {
    fn decode(info: u8) -> Self {
        if info & 0x80 != 0 {
            Self::Disabled
        } else {
            Self::Enabled {
                color: info & 63,
                partial: info & 64 != 0,
            }
        }
    }

    fn program(self) {
        pac::WIFI.bss_color().write(|w| {
            if let Self::Enabled { color, partial } = self {
                w.set_color(color);
                w.set_partial(partial);
                w.set_enabled(true);
            }
        });
    }
}

/// Maximum HE transmit index shared by our TX map and the peer's RX map.
#[cfg(feature = "wifi-he")]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum HeMaxMcs {
    Mcs7 = 7,
    Mcs9 = 9,
}

/// PHY family agreed upon during association.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Mode {
    Legacy,
    Ht20,
    #[cfg(feature = "wifi-he")]
    He20 {
        color: BssColor,
        short_gi: bool,
        ldpc: bool,
        max_mcs: HeMaxMcs,
    },
}

/// WMM parameters of the four access categories, best effort first.
fn wmm_parameters(ie: &[u8]) -> Option<&[AcParameters; 4]> {
    // Microsoft OUI, WMM, parameter element, version 1. QoS info and a reserved octet follow.
    let (_, records) = ie
        .strip_prefix(&[0, 0x50, 0xf2, 2, 1, 1])?
        .split_first_chunk::<2>()?;
    <[AcParameters; 4]>::ref_from_bytes(records).ok()
}

/// One access category of the WMM parameter element.
#[derive(FromBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
struct AcParameters {
    /// AIFSN, admission control and the category.
    aci_aifsn: u8,
    /// Exponents of the contention window limits, minimum in the low nibble.
    ecw: u8,
    _txop_limit: U16,
}

/// What the access point's elements say about its PHY.
#[derive(Default)]
struct PeerPhy {
    ht: bool,
    wmm: bool,
    #[cfg(feature = "wifi-he")]
    he: Option<PeerHe>,
    #[cfg(feature = "wifi-he")]
    color: Option<BssColor>,
}

#[cfg(feature = "wifi-he")]
struct PeerHe {
    short_gi: bool,
    ldpc: bool,
    max_mcs: HeMaxMcs,
}

impl PeerPhy {
    fn parse(ies: &[u8]) -> Self {
        let mut peer = Self::default();
        for (id, ie) in elements(ies) {
            match id {
                ie::HT_CAPABILITIES => {
                    if let Ok(caps) = HtCapabilities::ref_from_bytes(ie) {
                        peer.ht = caps.mcs_set[0] & 128 != 0;
                    }
                }
                ie::VENDOR => peer.wmm |= wmm_parameters(ie).is_some(),
                #[cfg(feature = "wifi-he")]
                ie::EXTENSION => match ie.split_first() {
                    Some((&ie::EXT_HE_CAPABILITIES, body)) => {
                        peer.he = PeerHe::parse(body).or(peer.he);
                    }
                    Some((&ie::EXT_HE_OPERATION, body)) => {
                        peer.color = usable_bss_color(body).or(peer.color);
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        peer
    }
}

#[cfg(feature = "wifi-he")]
impl PeerHe {
    fn parse(body: &[u8]) -> Option<Self> {
        let (caps, _) = HeCapabilities::ref_from_prefix(body).ok()?;
        // Two bits per spatial stream: MCS 0..7, 0..9, 0..11 or none.
        const NONE: u16 = 3;
        let (rx, tx) = (caps.rx_mcs.get() & 3, caps.tx_mcs.get() & 3);
        if rx == NONE || tx == NONE {
            return None;
        }
        Some(Self {
            short_gi: caps.phy[1] & HeCapabilities::PHY1_SHORT_GI != 0,
            ldpc: caps.phy[1] & HeCapabilities::PHY1_LDPC != 0,
            max_mcs: if rx == 0 {
                HeMaxMcs::Mcs7
            } else {
                HeMaxMcs::Mcs9
            },
        })
    }
}

/// BSS color of an HE Operation element, unless it demands something we cannot do: target wake
/// time, or basic rates above our single-stream MCS 0..9.
#[cfg(feature = "wifi-he")]
fn usable_bss_color(body: &[u8]) -> Option<BssColor> {
    let (operation, _) = HeOperation::ref_from_prefix(body).ok()?;
    (operation.params[0] & HeOperation::TWT_REQUIRED == 0
        && matches!(operation.basic_mcs.get(), 0xfffc | 0xfffd | 0xffff))
    .then(|| BssColor::decode(operation.bss_color))
}

pub(super) fn negotiated(ies: &[u8]) -> Mode {
    let peer = PeerPhy::parse(ies);
    if !peer.ht || !peer.wmm {
        return Mode::Legacy;
    }
    #[cfg(feature = "wifi-he")]
    if let (Some(he), Some(color)) = (peer.he, peer.color)
        && supports_he()
    {
        return Mode::He20 {
            color,
            short_gi: he.short_gi,
            ldpc: he.ldpc && pac::WIFI.hdm_config().read().ldpc_tx(),
            max_mcs: he.max_mcs,
        };
    }
    Mode::Ht20
}

#[cfg(fuzzing)]
pub(super) fn fuzz(data: &[u8]) {
    let _ = PeerPhy::parse(data);
    let _ = block_ack::Request::ref_from_prefix(data);
    let _ = AddbaRequest::ref_from_prefix(data);
    let _ = AddbaResponse::ref_from_prefix(data);
    let _ = Delba::ref_from_prefix(data);
}

impl Wifi<'_> {
    /// Track BSS parameters from the association response and subsequent
    /// beacons. Only AC_BE is used; do not program other ACs or MU-EDCA.
    pub(super) fn update_bss(&mut self, ies: &[u8]) {
        if self.mode == Mode::Legacy {
            return;
        }
        for (id, ie) in elements(ies) {
            match id {
                ie::HT_CAPABILITIES => {
                    if let Ok(caps) = HtCapabilities::ref_from_bytes(ie) {
                        self.batch.peer_max = (8192usize << (caps.ampdu & 3)) - 1;
                    }
                }
                ie::VENDOR => {
                    // Best effort comes first. Skip a category we may not send in.
                    let usable = wmm_parameters(ie).into_iter().flatten().find(|ac| {
                        let (min, max) = (ac.ecw & 15, ac.ecw >> 4);
                        ac.aci_aifsn & 0x70 == 0 && ac.aci_aifsn & 15 >= 2 && min <= max
                    });
                    if let Some(ac) = usable {
                        // AC1 transmits a single PPDU per contention.
                        // Keep TXOP zero, even when the AP permits bursts.
                        let value = u32::from(ac.aci_aifsn & 15) | (u32::from(ac.ecw) << 4);
                        if pac::WIFI.edca_ac1().read() != value {
                            pac::WIFI.edca_ac1().write_value(value);
                        }
                    }
                }
                #[cfg(feature = "wifi-he")]
                ie::EXTENSION => {
                    if let Some((&ie::EXT_HE_OPERATION, body)) = ie.split_first()
                        && let Ok((op, _)) = HeOperation::ref_from_prefix(body)
                        && let Mode::He20 { ref mut color, .. } = self.mode
                    {
                        let announced = BssColor::decode(op.bss_color);
                        if *color != announced {
                            announced.program();
                            *color = announced;
                        }
                    }
                }
                _ => (),
            }
        }
    }

    /// Negotiated PHY family, independent of the rate used for a retry.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Request HT20 and WMM on the next WPA2 association. Without storage
    /// the station stays in legacy mode and never accepts Block Ack.
    pub fn with_rx_window(mut self, storage: &'static mut RxStorage) -> Self {
        let (be_slots, other_slots) = storage.slots.split_at_mut(BEST_EFFORT);
        let (be_data, other_data) = storage.data.split_at_mut(BEST_EFFORT);
        self.ba = Rx(Some([
            Window::new(be_slots, be_data),
            Window::new(other_slots, other_data),
        ]));
        self
    }

    // mm_sta_add -> mm_sec_machwaddr_wr: station 0, VIF 0, address-only
    // match in slot 8. This enables peer recognition for automatic BA.
    // Start address-only. After EAPOL M4 we install the pairwise CCMP key.
    pub(super) fn register_peer(&mut self, aid: u16, _mode: Mode) -> Result<(), Error> {
        if !(1..=2007).contains(&aid) {
            return Err(Error::ConnectFailed);
        }
        for count in [
            &REQUESTS,
            &EXPIRED,
            &DECLINED,
            &UNACKED,
            &UNKNOWN_BAR,
            &INSTALLED,
        ] {
            count.store(0, Relaxed);
        }
        self.batch.aid = aid;
        if let Err(e) = Self::write_peer(Some(self.bssid)) {
            let _ = Self::write_peer(None);
            return Err(e);
        }
        pac::WIFI.beacon_control().modify(|w| w.set_aid(aid));
        #[cfg(feature = "wifi-he")]
        if let Mode::He20 { color, .. } = _mode {
            // me_build_bss_color_reg / mm_set_bss_color_req_handler.
            color.program();
            // phy_set_aid: accept the assigned and broadcast user IDs.
            for (i, id) in [u32::from(aid), 0, 0x7ff].into_iter().enumerate() {
                pac::WIFI.phy_aid(i).write_value(id);
            }
        }
        Ok(())
    }

    pub(super) fn reset_peer(&mut self) {
        self.ba.clear();
        if self.mode != Mode::Legacy {
            pac::WIFI.beacon_control().modify(|w| w.set_aid(0));
            pac::WIFI.mac_cntrl_2().modify(|w| w.set_ba_enable(false));
            #[cfg(feature = "wifi-he")]
            if matches!(self.mode, Mode::He20 { .. }) {
                BssColor::Disabled.program();
                pac::WIFI.phy_aid(0).write_value(0);
            }
            let _ = Self::write_peer(None);
        }
        self.mode = Mode::Legacy;
        self.qos_seq = 0;
    }

    fn write_peer(peer: Option<[u8; 6]>) -> Result<(), Error> {
        Self::program_peer(peer, None)
    }

    pub(super) fn program_peer(peer: Option<[u8; 6]>, tk: Option<&[u8; 16]>) -> Result<(), Error> {
        Self::wait_peer_idle()?;
        let (lo, hi) = match peer {
            Some([a, b, c, d, e, f]) => (
                u32::from_le_bytes([a, b, c, d]),
                u16::from_le_bytes([e, f]) as u32,
            ),
            None => (u32::MAX, u32::MAX),
        };
        pac::WIFI.peer_addr_lo().write_value(lo);
        pac::WIFI.peer_addr_hi().write_value(hi);
        for i in 0..4 {
            pac::WIFI
                .peer_data_lo(i)
                .write_value(tk.map_or(0, |key| u32::from_le_bytes(key.as_chunks::<4>().0[i])));
            pac::WIFI.peer_data_hi(i).write_value(0);
        }
        pac::WIFI.peer_command().write(|w| {
            w.set_slot(8);
            // mm_sec_machwkey_wr: cipher 3, 128-bit pairwise entry.
            if tk.is_some() {
                w.set_cipher(3);
            } else {
                w.set_address_only(peer.is_some());
            }
            w.set_write(true);
        });
        Self::wait_peer_idle()?;
        if tk.is_some() {
            for i in 0..4 {
                pac::WIFI.peer_data_lo(i).write_value(0);
            }
        }
        Ok(())
    }

    fn wait_peer_idle() -> Result<(), Error> {
        Deadline::after_us(10_000)
            .wait(|| !pac::WIFI.peer_command().read().write())
            .map_err(|_| Error::ConnectFailed)
    }

    // Called even while AC1 is retiring a bank. A BAR may advance an RX
    // window, but must never enter the action-frame response path on AC1.
    pub(super) fn block_ack_request(&mut self, frame: &[u8]) {
        let Ok((request, _)) = block_ack::Request::ref_from_prefix(frame) else {
            return;
        };
        let header = &request.header;
        if self.mode == Mode::Legacy
            || header.receiver != self.mac
            || header.transmitter != self.bssid
            || header.variant() != Some(Variant::Compressed)
        {
            return;
        }
        let tid = header.tid();
        // A BAR can arrive on RX2 while we drain the old agreement. It
        // belongs to the negotiated replacement, not the retired window.
        let agreement = self.ba.candidate(tid).and_then(|w| match &mut w.state {
            State::Active(a) | State::Draining { next: Some(a), .. } => Some(a),
            _ => None,
        });
        let Some(a) = agreement else {
            UNKNOWN_BAR.fetch_add(1, Relaxed);
            return;
        };
        let ssn = request.start.sequence();
        let d = ssn.wrapping_sub(a.head) & MASK;
        if d < HALF {
            a.advance = a.advance.max(d);
        }
    }

    pub(super) fn block_ack_action(&mut self, frame: &[u8]) {
        let Some((header, body)) = Header::split(frame) else {
            return;
        };
        let unexpected = Flags::TO_DS | Flags::FROM_DS | Flags::MORE_FRAGMENTS | Flags::PROTECTED;
        if self.mode == Mode::Legacy
            || !header.is_from_ap(Kind::ACTION, &self.mac, &self.bssid)
            || header.flags.intersects(unexpected)
        {
            return;
        }
        let &[block_ack::CATEGORY, action, ..] = body else {
            return;
        };
        match action {
            action::ADDBA_REQUEST => {
                if let Ok((request, _)) = AddbaRequest::ref_from_prefix(body) {
                    self.addba_request(request, header.flags.contains(Flags::RETRY));
                }
            }
            action::ADDBA_RESPONSE => {
                if let Ok((response, _)) = AddbaResponse::ref_from_prefix(body) {
                    self.addba_response(response);
                }
            }
            action::DELBA => match Delba::ref_from_prefix(body) {
                Ok((delba, _)) if delba.by_originator() => self.rx_delba(delba.tid()),
                Ok((delba, _)) => self.tx_delba(delba),
                Err(_) => {}
            },
            _ => {}
        }
    }

    /// The access point ended an agreement on frames it sends.
    fn rx_delba(&mut self, tid: u8) {
        let Some(w) = self.ba.candidate(tid) else {
            return;
        };
        w.replace(None);
        if !self
            .ba
            .0
            .as_ref()
            .is_some_and(|windows| windows.iter().any(|w| w.state.negotiated().is_some()))
        {
            pac::WIFI.mac_cntrl_2().modify(|w| w.set_ba_enable(false));
        }
    }

    fn addba_request(&mut self, request: &AddbaRequest, retry: bool) {
        REQUESTS.fetch_add(1, Relaxed);
        let params = request.params;
        let tid = params.tid();
        let capacity = self.ba.candidate(tid).map_or(0, |w| w.data.len() as u16);
        let size = match params.size() {
            0 => capacity,
            n => n.min(capacity),
        };
        let proposal = Agreement {
            tid,
            token: request.token,
            size,
            requested_at: now_us(),
            head: request.start.sequence(),
            advance: 0,
        };
        let eligible = tid < 8 && params.is_immediate();
        if eligible
            && !self.associated
            && self.ccmp.is_none()
            && let Some(w) = self.ba.candidate(tid)
        {
            w.state = State::AwaitingKey(proposal);
            return;
        }
        self.answer_addba(proposal, params, retry);
    }

    pub(super) fn finish_rx_setup(&mut self) {
        for index in 0..2 {
            let Some(windows) = &mut self.ba.0 else {
                return;
            };
            let state = &mut windows[index].state;
            if matches!(state, State::AwaitingKey(_))
                && let State::AwaitingKey(proposal) = core::mem::take(state)
            {
                if now_us().wrapping_sub(proposal.requested_at) >= SETUP_TIMEOUT_US {
                    EXPIRED.fetch_add(1, Relaxed);
                    continue;
                }
                let params = Params::immediate(proposal.tid, proposal.size, false);
                self.answer_addba(proposal, params, false);
            }
        }
    }

    fn answer_addba(&mut self, proposal: Agreement, params: Params, retry: bool) {
        let Agreement {
            tid, token, size, ..
        } = proposal;
        let accept = self.associated
            && self.ccmp.is_some()
            && tid < 8
            && params.is_immediate()
            && self.ba.candidate(tid).is_some();
        // One MSDU per MPDU guarantees every advertised window slot has dedicated
        // reorder storage without exceeding the E907 stack budget.
        let frame = ActionFrame {
            header: self.header(Kind::ACTION, self.bssid),
            body: AddbaResponse {
                category: block_ack::CATEGORY,
                action: action::ADDBA_RESPONSE,
                token,
                status: if accept { 0 } else { AddbaResponse::DECLINED }.into(),
                params: params.accept(size),
                timeout_tu: 0.into(),
            },
        };
        // The AP can start transmitting even if its ACK to our response is
        // lost. Install before sending, but never rewind on a retry.
        if accept
            && let Some(w) = self.ba.candidate(tid)
            && !w
                .state
                .negotiated()
                .is_some_and(|a| retry && a.token == token)
        {
            pac::WIFI.mac_cntrl_2().modify(|w| w.set_ba_enable(true));
            w.replace(Some(proposal));
            ACCEPTED.fetch_add(1, Relaxed);
            INSTALLED.fetch_or(1 << tid, Relaxed);
        } else if !accept {
            DECLINED.fetch_add(1, Relaxed);
        }
        if !self
            .send_raw_80211(frame.as_bytes(), RATE_6M_OFDM)
            .unwrap_or(false)
        {
            UNACKED.fetch_add(1, Relaxed);
        }
    }
}
