//! `bt-hci` [`Transport`](bt_hci::transport::Transport) and async controller runner bridging
//! [`crate::ble::Ble`] to `trouble-host` via [`bt_hci::controller::ExternalController`].

use core::convert::Infallible;

use bt_hci::ReadHciError;
use bt_hci::controller::ExternalController;
use bt_hci::transport::{PacketKind, PacketToController, PacketToHost, Transport};
use embassy_futures::select::{Either, select};
use embassy_futures::yield_now;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_time::{Duration, Instant, Timer};
use embedded_io::{ErrorKind, ErrorType, Read, Write};

use crate::ble::{
    AddrType, AdvChannels, AdvPacket, AdvPduType, BdAddr, Ble, BleConnection, BleCrypto, BleError,
    ConnectRequest, LLID_CONT_OR_EMPTY, LLID_START, MAX_ADV_DATA_LEN, MAX_DATA_PDU_LEN,
    MAX_DATA_TIME_US, MAX_TX_DATA_OCTETS, OwnedBleCrypto, ScanType, Secured, SharedBleCrypto,
};
use crate::crypto::{Aes, scrub_bytes};
use crate::trng::Trng;

/// Maximum HCI packet body size (3-byte command header + 255-byte params = 258 B, which also
/// covers 4-byte ACL header + 251-byte BLE 5.x payload = 255 B and 2-byte event + 255 B = 257 B).
const MAX_HCI_BODY: usize = 258;
/// Advertised HCI LE ACL packet length (247 B plaintext leaves 4 B for AES-CCM MIC inside 251 B air PDUs).
/// Packets larger than the currently negotiated Link-Layer TX length are segmented automatically.
const LE_ACL_PACKET_LEN: u16 = MAX_TX_DATA_OCTETS;
/// Number of controller ACL TX buffers advertised in `LE_Read_Buffer_Size`.
/// Reserves 2 of the 4 hardware TX descriptors for LLCP responses and `LL_TERMINATE_IND`.
const LE_ACL_BUFFER_COUNT: u8 = 2;
const CONN_HANDLE: u16 = 0x0001;

/// Convenience alias for the `bt-hci` controller passed to `trouble_host::new`.
pub type BleController<'a> = ExternalController<BleHciTransport<'a>, 8>;

/// HCI transport error type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HciError {
    PacketTooLarge,
    Parse(ReadHciError<Infallible>),
}

impl From<ReadHciError<Infallible>> for HciError {
    fn from(e: ReadHciError<Infallible>) -> Self {
        Self::Parse(e)
    }
}

impl core::fmt::Display for HciError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::PacketTooLarge => f.write_str("HCI packet exceeds controller buffer"),
            Self::Parse(_) => f.write_str("HCI packet parse error"),
        }
    }
}

impl core::error::Error for HciError {}

impl embedded_io::Error for HciError {
    fn kind(&self) -> ErrorKind {
        ErrorKind::Other
    }
}

struct HciFrame {
    kind: PacketKind,
    len: u16,
    data: [u8; MAX_HCI_BODY],
}

impl HciFrame {
    const fn empty(kind: PacketKind) -> Self {
        Self {
            kind,
            len: 0,
            data: [0u8; MAX_HCI_BODY],
        }
    }

    fn as_slice(&self) -> &[u8] {
        &self.data[..self.len as usize]
    }
}

/// Static queue storage shared between [`BleHciTransport`] and [`BleHciRunner`].
pub struct HciState {
    to_host: Channel<CriticalSectionRawMutex, HciFrame, 8>,
    from_host: Channel<CriticalSectionRawMutex, HciFrame, 8>,
}

impl Default for HciState {
    fn default() -> Self {
        Self::new()
    }
}

impl HciState {
    pub const fn new() -> Self {
        Self {
            to_host: Channel::new(),
            from_host: Channel::new(),
        }
    }
}

/// Create a paired `bt-hci` [`BleController`] and async [`BleHciRunner`].
///
/// Consumes owned [`Trng`] and [`Aes`] handles (from [`crate::crypto::split`]) so
/// `LE_Rand`, `LE_Encrypt`, and Link-Layer AES-CCM never alias user `SEC_ENG` operations.
pub fn new<'a, 'd>(
    ble: Ble<'d>,
    trng: Trng<'d>,
    aes: Aes<'d>,
    state: &'a mut HciState,
) -> (BleController<'a>, BleHciRunner<'a, 'd, OwnedBleCrypto<'d>>) {
    let transport = BleHciTransport { state };
    let controller = ExternalController::new(transport);
    let runner = BleHciRunner::new_with_crypto(ble, OwnedBleCrypto { trng, aes }, state);
    (controller, runner)
}

/// Create a paired `bt-hci` [`BleController`] and async [`BleHciRunner`] sharing the
/// singleton `SEC_ENG` installed via [`crate::crypto::install_shared`] (or
/// [`crate::embassy_crypto::install`]).
pub fn new_shared<'a, 'd>(
    ble: Ble<'d>,
    state: &'a mut HciState,
) -> (BleController<'a>, BleHciRunner<'a, 'd, SharedBleCrypto>) {
    let transport = BleHciTransport { state };
    let controller = ExternalController::new(transport);
    let runner = BleHciRunner::new_with_crypto(ble, SharedBleCrypto, state);
    (controller, runner)
}

/// Async `bt-hci` [`Transport`] endpoint consumed by [`ExternalController`].
pub struct BleHciTransport<'a> {
    state: &'a HciState,
}

impl ErrorType for BleHciTransport<'_> {
    type Error = HciError;
}

impl Transport for BleHciTransport<'_> {
    async fn read<'a, P: PacketToHost<'a>>(&self, rx: &'a mut [u8]) -> Result<P, Self::Error> {
        let frame = self.state.to_host.receive().await;
        let mut reader = SliceReader {
            buf: frame.as_slice(),
            pos: 0,
        };
        Ok(P::read_hci(frame.kind, &mut reader, rx)?)
    }

    async fn write<P: PacketToController>(&self, tx: &P) -> Result<(), Self::Error> {
        if tx.size() > MAX_HCI_BODY {
            return Err(HciError::PacketTooLarge);
        }
        let mut frame = HciFrame::empty(P::KIND);
        let mut writer = SliceWriter {
            buf: &mut frame.data,
            pos: 0,
        };
        tx.write_hci(&mut writer)?;
        frame.len = writer.pos as u16;
        self.state.from_host.send(frame).await;
        Ok(())
    }
}

struct SliceReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl ErrorType for SliceReader<'_> {
    type Error = Infallible;
}

impl Read for SliceReader<'_> {
    fn read(&mut self, dst: &mut [u8]) -> Result<usize, Self::Error> {
        let rem = self.buf.len().saturating_sub(self.pos);
        let n = rem.min(dst.len());
        dst[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

struct SliceWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl ErrorType for SliceWriter<'_> {
    type Error = HciError;
}

impl Write for SliceWriter<'_> {
    fn write(&mut self, src: &[u8]) -> Result<usize, Self::Error> {
        if self.pos + src.len() > self.buf.len() {
            return Err(HciError::PacketTooLarge);
        }
        self.buf[self.pos..self.pos + src.len()].copy_from_slice(src);
        self.pos += src.len();
        Ok(src.len())
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

/// Controller configuration state separated from [`Ble`] so it can be mutated while a
/// [`BleConnection`] borrows `ble`.
struct ControllerConfig {
    public_addr: BdAddr,
    random_addr: Option<BdAddr>,
    adv_own_addr_type: AddrType,
    scan_own_addr_type: AddrType,
    adv_connectable: bool,
    adv_interval_ms: u32,
    adv_channels: AdvChannels,
    adv_data: [u8; MAX_ADV_DATA_LEN],
    adv_data_len: usize,
    scan_rsp: [u8; MAX_ADV_DATA_LEN],
    scan_rsp_len: usize,
    advertising: bool,
    scanning: bool,
    scan_type: ScanType,
    scan_window_ms: u16,
    scan_interval_ms: u32,
}

impl ControllerConfig {
    fn new(public_addr: BdAddr) -> Self {
        Self {
            public_addr,
            random_addr: None,
            adv_own_addr_type: AddrType::Public,
            scan_own_addr_type: AddrType::Public,
            adv_connectable: true,
            adv_interval_ms: 50,
            adv_channels: AdvChannels::ALL,
            adv_data: [0u8; MAX_ADV_DATA_LEN],
            adv_data_len: 0,
            scan_rsp: [0u8; MAX_ADV_DATA_LEN],
            scan_rsp_len: 0,
            advertising: false,
            scanning: false,
            scan_type: ScanType::Passive,
            scan_window_ms: 25,
            scan_interval_ms: 60,
        }
    }

    fn active_addr(&self, addr_type: AddrType) -> Option<BdAddr> {
        match addr_type {
            AddrType::Public => Some(self.public_addr),
            AddrType::Random => self.random_addr,
        }
    }

    fn reset(&mut self) {
        self.advertising = false;
        self.scanning = false;
        self.scan_type = ScanType::Passive;
        self.adv_data_len = 0;
        self.scan_rsp_len = 0;
        self.adv_own_addr_type = AddrType::Public;
        self.scan_own_addr_type = AddrType::Public;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum AclLlid {
    Cont = LLID_CONT_OR_EMPTY,
    Start = LLID_START,
}

impl AclLlid {
    const fn as_u8(self) -> u8 {
        self as u8
    }
}

#[derive(Clone, Copy)]
struct AclSlot {
    llid: AclLlid,
    off: u16,
    len: u16,
    data: [u8; MAX_DATA_PDU_LEN],
}

impl AclSlot {
    const EMPTY: Self = Self {
        llid: AclLlid::Cont,
        off: 0,
        len: 0,
        data: [0u8; MAX_DATA_PDU_LEN],
    };
}

/// Bounded FIFO of host ACL TX packets buffered while Link-Layer encryption is paused,
/// when segmenting across the current Link-Layer TX PDU length, or when the hardware TX ring
/// is temporarily full. Capacity exceeds `LE_ACL_BUFFER_COUNT` so `from_host` never stalls
/// waiting on ACL backpressure (preventing `WaitingLtk` deadlock).
struct PendingAclQueue {
    slots: [AclSlot; 4],
    head: usize,
    len: usize,
}

impl PendingAclQueue {
    const fn new() -> Self {
        Self {
            slots: [AclSlot::EMPTY; 4],
            head: 0,
            len: 0,
        }
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn push(&mut self, llid: AclLlid, payload: &[u8]) -> bool {
        if self.len >= self.slots.len() || payload.len() > MAX_DATA_PDU_LEN {
            return false;
        }
        let idx = (self.head + self.len) % self.slots.len();
        let slot = &mut self.slots[idx];
        slot.llid = llid;
        slot.off = 0;
        slot.len = payload.len() as u16;
        slot.data[..payload.len()].copy_from_slice(payload);
        self.len += 1;
        true
    }

    /// Return `(llid, chunk, is_final)` for the next fragment of the front ACL packet.
    fn front_chunk(&self, max_chunk: usize) -> Option<(AclLlid, &[u8], bool)> {
        if self.len == 0 {
            return None;
        }
        let slot = &self.slots[self.head];
        let off = usize::from(slot.off);
        let total = usize::from(slot.len);
        let end = (off + max_chunk.max(1)).min(total);
        let llid = if off == 0 { slot.llid } else { AclLlid::Cont };
        Some((llid, &slot.data[off..end], end == total))
    }

    /// Advance the front slot by `consumed` bytes, popping and scrubbing when finished.
    fn advance(&mut self, consumed: usize) {
        if self.len == 0 {
            return;
        }
        let slot = &mut self.slots[self.head];
        slot.off = slot.off.saturating_add(consumed as u16);
        if slot.off >= slot.len {
            scrub_bytes(&mut slot.data[..usize::from(slot.len)]);
            slot.off = 0;
            slot.len = 0;
            self.head = (self.head + 1) % self.slots.len();
            self.len -= 1;
        }
    }

    fn pop(&mut self) {
        if self.len > 0 {
            let slot = &mut self.slots[self.head];
            scrub_bytes(&mut slot.data[..usize::from(slot.len)]);
            slot.off = 0;
            slot.len = 0;
            self.head = (self.head + 1) % self.slots.len();
            self.len -= 1;
        }
    }
}

/// Async Link Layer runner driving [`Ble`] on behalf of [`BleController`].
pub struct BleHciRunner<'a, 'd, C: BleCrypto = OwnedBleCrypto<'d>> {
    ble: Ble<'d>,
    sec: C,
    state: &'a HciState,
    cfg: ControllerConfig,
}

impl<'a, 'd> BleHciRunner<'a, 'd, OwnedBleCrypto<'d>> {
    /// Recover the owned [`Ble`], [`Trng`], and [`Aes`] handles (e.g. for `Wb` reunion / PDS1).
    pub fn into_parts(self) -> (Ble<'d>, Trng<'d>, Aes<'d>) {
        (self.ble, self.sec.trng, self.sec.aes)
    }
}

impl<'a, 'd, C: BleCrypto> BleHciRunner<'a, 'd, C> {
    fn new_with_crypto(ble: Ble<'d>, sec: C, state: &'a HciState) -> Self {
        let public_addr = ble.bd_addr();
        Self {
            ble,
            sec,
            state,
            cfg: ControllerConfig::new(public_addr),
        }
    }

    /// Run the HCI command dispatcher, advertising/scanning scheduler, and connection loop forever.
    pub async fn run(&mut self) -> ! {
        let mut next_adv = Instant::now();
        let mut next_scan = Instant::now();

        loop {
            if !self.cfg.advertising && !self.cfg.scanning {
                let mut frame = self.state.from_host.receive().await;
                Self::handle_cmd_common(self.state, &mut self.cfg, &mut self.sec, &mut frame, None)
                    .await;
                let now = Instant::now();
                next_adv = now;
                next_scan = now;
                continue;
            }

            let now = Instant::now();

            // 1. Service advertising if due.
            if self.cfg.advertising && now >= next_adv {
                if let Some(addr) = self.cfg.active_addr(self.cfg.adv_own_addr_type) {
                    self.ble.set_bd_addr(addr);
                    let connect_req = if self.cfg.adv_connectable {
                        self.ble
                            .advertise_connectable_once_async(
                                self.cfg.adv_own_addr_type,
                                &self.cfg.adv_data[..self.cfg.adv_data_len],
                                &self.cfg.scan_rsp[..self.cfg.scan_rsp_len],
                                self.cfg.adv_channels,
                            )
                            .await
                            .ok()
                            .flatten()
                    } else {
                        let _ = self
                            .ble
                            .advertise_once_async(
                                self.cfg.adv_own_addr_type,
                                &self.cfg.adv_data[..self.cfg.adv_data_len],
                                self.cfg.adv_channels,
                            )
                            .await;
                        None
                    };

                    next_adv = Instant::now()
                        + Duration::from_millis(u64::from(self.cfg.adv_interval_ms.clamp(20, 500)));

                    if let Some(req) = connect_req {
                        self.cfg.advertising = false;
                        self.run_connection(req).await;
                        let after = Instant::now();
                        next_adv = after;
                        next_scan = after;
                        continue;
                    }
                } else {
                    self.cfg.advertising = false;
                }
            }

            // 2. Service passive/active scanning if due.
            if self.cfg.scanning && Instant::now() >= next_scan {
                if let Some(addr) = self.cfg.active_addr(self.cfg.scan_own_addr_type) {
                    self.ble.set_bd_addr(addr);
                    let mut reports = [const { HciFrame::empty(PacketKind::Event) }; 8];
                    let mut report_count = 0usize;
                    let win_ms = self.cfg.scan_window_ms.clamp(5, 50);
                    let _ = self
                        .ble
                        .scan_async(
                            self.cfg.scan_type,
                            self.cfg.scan_own_addr_type,
                            win_ms,
                            |pkt| {
                                if report_count < reports.len() {
                                    reports[report_count] = encode_le_adv_report(pkt);
                                    report_count += 1;
                                }
                            },
                        )
                        .await;
                    for frame in reports.into_iter().take(report_count) {
                        self.state.to_host.send(frame).await;
                    }
                    next_scan = Instant::now()
                        + Duration::from_millis(u64::from(self.cfg.scan_interval_ms.clamp(20, 500)));
                } else {
                    self.cfg.scanning = false;
                }
            }

            // 3. Sleep cooperatively until the next scheduled radio activity or host command.
            let next_wake = match (self.cfg.advertising, self.cfg.scanning) {
                (true, true) => next_adv.min(next_scan),
                (true, false) => next_adv,
                (false, true) => next_scan,
                (false, false) => continue,
            };

            if let Either::First(mut frame) =
                select(self.state.from_host.receive(), Timer::at(next_wake)).await
            {
                let was_adv = self.cfg.advertising;
                let was_scan = self.cfg.scanning;
                Self::handle_cmd_common(self.state, &mut self.cfg, &mut self.sec, &mut frame, None)
                    .await;
                let now = Instant::now();
                if !was_adv && self.cfg.advertising {
                    next_adv = now;
                }
                if !was_scan && self.cfg.scanning {
                    next_scan = now;
                }
            }
        }
    }

    async fn run_connection(&mut self, req: ConnectRequest) {
        let state = self.state;
        let cfg = &mut self.cfg;
        let sec = &mut self.sec;
        let mut conn = self.ble.accept_secured_connection(&req);
        if state
            .to_host
            .try_send(encode_le_conn_complete(CONN_HANDLE, &req))
            .is_err()
        {
            state
                .to_host
                .send(encode_le_conn_complete(CONN_HANDLE, &req))
                .await;
        }
        let mut local_disconnect = false;
        let mut pending_acl_tx = PendingAclQueue::new();

        loop {
            // Flush any backpressured or segmented ACL TX packets once encryption is not paused.
            while !conn.is_encryption_paused() {
                let max_tx = conn.eff_max_tx_octets();
                let Some((llid, chunk, is_final)) = pending_acl_tx.front_chunk(max_tx) else {
                    break;
                };
                let chunk_len = chunk.len();
                match conn.queue_acl_tx_chunk(llid.as_u8(), chunk, is_final, sec) {
                    Ok(()) => pending_acl_tx.advance(chunk_len),
                    Err(BleError::TxQueueFull) => break,
                    Err(_) => {
                        // Unsendable or crypto failure: drop and return credit so host never leaks.
                        pending_acl_tx.pop();
                        state
                            .to_host
                            .send(encode_num_completed_packets(CONN_HANDLE, 1))
                            .await;
                    }
                }
            }

            // Always service host commands/ACL TX cooperatively until close to the next anchor,
            // even while ACL TX is paused for `WaitingLtk`/`Starting`.
            loop {
                while let Ok(mut frame) = state.from_host.try_receive() {
                    if Self::handle_frame_connected(
                        state,
                        cfg,
                        sec,
                        &mut conn,
                        &mut frame,
                        &mut pending_acl_tx,
                    )
                    .await
                    {
                        local_disconnect = true;
                    }
                }

                let rem_us = conn.time_until_next_event_us();
                if rem_us <= 2_500 {
                    // Yield once per connection event so `trouble-host` and app tasks never starve
                    // even at 7.5 ms connection intervals.
                    yield_now().await;
                    break;
                }

                let sleep_us = u64::from(rem_us - 2_000).min(20_000);
                if let Either::First(mut frame) = select(
                    state.from_host.receive(),
                    Timer::after(Duration::from_micros(sleep_us)),
                )
                .await
                    && Self::handle_frame_connected(
                        state,
                        cfg,
                        sec,
                        &mut conn,
                        &mut frame,
                        &mut pending_acl_tx,
                    )
                    .await
                {
                    local_disconnect = true;
                }
            }

            let mut rx_frames = [const { HciFrame::empty(PacketKind::AclData) }; 8];
            let mut rx_count = 0usize;

            let res = conn
                .poll_event_async(sec, |llid, payload| {
                    let pb = if llid == LLID_START { 0x02u16 } else { 0x01u16 };
                    let acl = encode_acl_rx(CONN_HANDLE, pb, payload);
                    if rx_count == 0 {
                        if let Err(embassy_sync::channel::TrySendError::Full(acl)) =
                            state.to_host.try_send(acl)
                        {
                            rx_frames[0] = acl;
                            rx_count = 1;
                        }
                    } else if rx_count < rx_frames.len() {
                        // Preserve FIFO order once an earlier PDU spilled into `rx_frames`.
                        rx_frames[rx_count] = acl;
                        rx_count += 1;
                    }
                })
                .await;

            // Flush any ACL PDUs that did not fit immediately into `to_host`.
            for frame in rx_frames.into_iter().take(rx_count) {
                state.to_host.send(frame).await;
            }

            if let Some(ltk_req) = conn.take_ltk_request() {
                state
                    .to_host
                    .send(encode_le_ltk_request(
                        CONN_HANDLE,
                        &ltk_req.rand,
                        ltk_req.ediv,
                    ))
                    .await;
            }
            if let Some(enc_status) = conn.take_encryption_change() {
                state
                    .to_host
                    .send(encode_encryption_change_v1(enc_status, CONN_HANDLE, 0x01))
                    .await;
            }
            if let Some(kr_status) = conn.take_key_refresh() {
                state
                    .to_host
                    .send(encode_encryption_key_refresh_complete(
                        kr_status,
                        CONN_HANDLE,
                    ))
                    .await;
            }
            if let Some((tx_oct, tx_time, rx_oct, rx_time)) = conn.take_data_length_change() {
                state
                    .to_host
                    .send(encode_le_data_length_change(
                        CONN_HANDLE,
                        tx_oct,
                        tx_time,
                        rx_oct,
                        rx_time,
                    ))
                    .await;
            }
            if let Some((tx_phy, rx_phy)) = conn.take_phy_update() {
                state
                    .to_host
                    .send(encode_le_phy_update_complete(
                        CONN_HANDLE,
                        0x00,
                        tx_phy,
                        rx_phy,
                    ))
                    .await;
            }

            // Reclaim ACL TX descriptors actually completed by RW-BLE hardware (`TXDONE == 1`).
            let completed = conn.reclaim_completed_acl_tx();
            if completed > 0 {
                state
                    .to_host
                    .send(encode_num_completed_packets(CONN_HANDLE, completed))
                    .await;
            }

            match res {
                Ok(st) if st.terminated => {
                    let reason = if local_disconnect {
                        0x16 // Connection Terminated By Local Host
                    } else {
                        conn.remote_terminate_reason().unwrap_or(0x13)
                    };
                    state
                        .to_host
                        .send(encode_disconnection_complete(CONN_HANDLE, reason))
                        .await;
                    break;
                }
                Ok(_) => {}
                Err(_) => {
                    let reason = if local_disconnect { 0x16 } else { 0x08 };
                    state
                        .to_host
                        .send(encode_disconnection_complete(CONN_HANDLE, reason))
                        .await;
                    break;
                }
            }
        }
    }

    async fn handle_frame_connected(
        state: &HciState,
        cfg: &mut ControllerConfig,
        sec: &mut C,
        conn: &mut BleConnection<'_, '_, Secured>,
        frame: &mut HciFrame,
        pending_acl_tx: &mut PendingAclQueue,
    ) -> bool {
        let body = frame.as_slice();
        match frame.kind {
            PacketKind::AclData if body.len() >= 4 => {
                let hdr = u16::from_le_bytes([body[0], body[1]]);
                let handle = hdr & 0x0FFF;
                let pb = (hdr >> 12) & 0x03;
                let bc = (hdr >> 14) & 0x03;
                let len = u16::from_le_bytes([body[2], body[3]]) as usize;
                if handle == CONN_HANDLE
                    && bc == 0
                    && len > 0
                    && len <= MAX_DATA_PDU_LEN
                    && body.len() >= 4 + len
                {
                    let llid = if pb == 0x01 {
                        AclLlid::Cont
                    } else {
                        AclLlid::Start
                    };
                    let payload = &body[4..4 + len];
                    if conn.is_encryption_paused()
                        || !pending_acl_tx.is_empty()
                        || payload.len() > conn.eff_max_tx_octets()
                    {
                        if !pending_acl_tx.push(llid, payload) {
                            state
                                .to_host
                                .send(encode_num_completed_packets(CONN_HANDLE, 1))
                                .await;
                        }
                    } else {
                        match conn.queue_acl_tx_chunk(llid.as_u8(), payload, true, sec) {
                            Ok(()) => {}
                            Err(BleError::TxQueueFull) => {
                                if !pending_acl_tx.push(llid, payload) {
                                    state
                                        .to_host
                                        .send(encode_num_completed_packets(CONN_HANDLE, 1))
                                        .await;
                                }
                            }
                            Err(_) => {
                                // Unsendable payload: return credit so host does not leak.
                                state
                                    .to_host
                                    .send(encode_num_completed_packets(CONN_HANDLE, 1))
                                    .await;
                            }
                        }
                    }
                } else if handle == CONN_HANDLE {
                    // Invalid/ignored ACL frame for active handle: return credit so host does not leak.
                    state
                        .to_host
                        .send(encode_num_completed_packets(CONN_HANDLE, 1))
                        .await;
                }
                false
            }
            PacketKind::Cmd => Self::handle_cmd_common(state, cfg, sec, frame, Some(conn)).await,
            _ => false,
        }
    }

    /// Unified HCI Command handler usable in both idle and connected states.
    /// Returns `true` if `HCI_Disconnect` was requested for the active connection.
    async fn handle_cmd_common(
        state: &HciState,
        cfg: &mut ControllerConfig,
        sec: &mut C,
        frame: &mut HciFrame,
        conn: Option<&mut BleConnection<'_, '_, Secured>>,
    ) -> bool {
        if frame.kind != PacketKind::Cmd {
            return false;
        }
        let body = frame.as_slice();
        if body.len() < 3 {
            return false;
        }
        let opcode = u16::from_le_bytes([body[0], body[1]]);
        let plen = body[2] as usize;
        if body.len() < 3 + plen {
            return false;
        }
        let params = &body[3..3 + plen];

        match opcode {
            // HCI_Disconnect (AsyncCmd -> Command Status)
            0x0406 if params.len() >= 3 => {
                let req_handle = u16::from_le_bytes([params[0], params[1]]);
                if req_handle == CONN_HANDLE
                    && let Some(c) = conn
                {
                    let reason = params[2];
                    c.disconnect_secured(reason, sec);
                    state.to_host.send(encode_cmd_status(opcode, 0x00)).await;
                    return true;
                }
                // Unknown Connection Identifier (0x02)
                state.to_host.send(encode_cmd_status(opcode, 0x02)).await;
            }
            // HCI_Reset
            0x0C03 => {
                cfg.reset();
                let was_connected = conn.is_some();
                if let Some(c) = conn {
                    c.disconnect_secured(0x13, sec);
                }
                state
                    .to_host
                    .send(encode_cmd_complete(opcode, &[0x00]))
                    .await;
                return was_connected;
            }
            // SetEventMask / SetEventMaskPage2 / HostBufferSize / LeSetEventMask /
            // LeClearResolvingList / LeSetAddrResolutionEnable / LeSetResolvablePrivateAddrTimeout
            0x0C01 | 0x0C63 | 0x0C33 | 0x2001 | 0x2029 | 0x202D | 0x202E => {
                state
                    .to_host
                    .send(encode_cmd_complete(opcode, &[0x00]))
                    .await;
            }
            // Read_BD_ADDR
            0x1009 => {
                let mut ret = [0u8; 7];
                ret[0] = 0x00;
                ret[1..7].copy_from_slice(&cfg.public_addr.0);
                state.to_host.send(encode_cmd_complete(opcode, &ret)).await;
            }
            // LE_Read_Buffer_Size (27 B ACL MTU matching LL_LENGTH_RSP, 4 TX buffers)
            0x2002 => {
                let len = LE_ACL_PACKET_LEN.to_le_bytes();
                state
                    .to_host
                    .send(encode_cmd_complete(
                        opcode,
                        &[0x00, len[0], len[1], LE_ACL_BUFFER_COUNT],
                    ))
                    .await;
            }
            // LE_Read_Local_Supported_Features:
            // Byte 0: bit 0 = LE Encryption (0x01), bit 5 = LE DLE (0x20).
            // Byte 1: bit 0 = LE 2M PHY (0x01).
            0x2003 => {
                state
                    .to_host
                    .send(encode_cmd_complete(
                        opcode,
                        &[0x00, 0x21, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
                    ))
                    .await;
            }
            // LE_Set_Random_Address
            0x2005 if params.len() == 6 => {
                let mut a = [0u8; 6];
                a.copy_from_slice(params);
                cfg.random_addr = Some(BdAddr(a));
                state
                    .to_host
                    .send(encode_cmd_complete(opcode, &[0x00]))
                    .await;
            }
            // LE_Set_Advertising_Parameters
            0x2006 if params.len() == 15 => {
                let intv_min = u16::from_le_bytes([params[0], params[1]]);
                let adv_type = params[4];
                let own_type = params[5];
                let ch_map = params[13];
                cfg.adv_interval_ms = ((u32::from(intv_min) * 5) / 8).clamp(20, 500);
                cfg.adv_connectable = adv_type == 0x00;
                cfg.adv_own_addr_type = if own_type == 0x01 {
                    AddrType::Random
                } else {
                    AddrType::Public
                };
                cfg.adv_channels = AdvChannels::new(ch_map).unwrap_or(AdvChannels::ALL);
                state
                    .to_host
                    .send(encode_cmd_complete(opcode, &[0x00]))
                    .await;
            }
            // LE_Set_Advertising_Data
            0x2008 if !params.is_empty() => {
                let len = (params[0] as usize)
                    .min(MAX_ADV_DATA_LEN)
                    .min(params.len() - 1);
                cfg.adv_data[..len].copy_from_slice(&params[1..1 + len]);
                cfg.adv_data_len = len;
                state
                    .to_host
                    .send(encode_cmd_complete(opcode, &[0x00]))
                    .await;
            }
            // LE_Set_Scan_Response_Data
            0x2009 if !params.is_empty() => {
                let len = (params[0] as usize)
                    .min(MAX_ADV_DATA_LEN)
                    .min(params.len() - 1);
                cfg.scan_rsp[..len].copy_from_slice(&params[1..1 + len]);
                cfg.scan_rsp_len = len;
                state
                    .to_host
                    .send(encode_cmd_complete(opcode, &[0x00]))
                    .await;
            }
            // LE_Set_Advertising_Enable
            0x200A if !params.is_empty() => {
                let enable = params[0] != 0;
                if enable && cfg.active_addr(cfg.adv_own_addr_type).is_none() {
                    state
                        .to_host
                        .send(encode_cmd_complete(opcode, &[0x12]))
                        .await;
                } else {
                    cfg.advertising = enable;
                    state
                        .to_host
                        .send(encode_cmd_complete(opcode, &[0x00]))
                        .await;
                }
            }
            // LE_Set_Scan_Parameters
            0x200B if params.len() == 7 => {
                let scan_type = match params[0] {
                    0x00 => ScanType::Passive,
                    0x01 => ScanType::Active,
                    _ => {
                        state
                            .to_host
                            .send(encode_cmd_complete(opcode, &[0x12]))
                            .await;
                        return false;
                    }
                };
                let interval = u16::from_le_bytes([params[1], params[2]]);
                let window = u16::from_le_bytes([params[3], params[4]]);
                let own_type = params[5];
                cfg.scan_type = scan_type;
                cfg.scan_interval_ms = ((u32::from(interval) * 5) / 8).clamp(20, 500);
                cfg.scan_window_ms = ((u32::from(window) * 5) / 8).clamp(5, 50) as u16;
                cfg.scan_own_addr_type = if own_type == 0x01 {
                    AddrType::Random
                } else {
                    AddrType::Public
                };
                state
                    .to_host
                    .send(encode_cmd_complete(opcode, &[0x00]))
                    .await;
            }
            // LE_Set_Scan_Enable
            0x200C if params.len() >= 2 => {
                let enable = params[0] != 0;
                if enable && cfg.active_addr(cfg.scan_own_addr_type).is_none() {
                    state
                        .to_host
                        .send(encode_cmd_complete(opcode, &[0x12]))
                        .await;
                } else {
                    cfg.scanning = enable;
                    state
                        .to_host
                        .send(encode_cmd_complete(opcode, &[0x00]))
                        .await;
                }
            }
            // LE_Read_Filter_Accept_List_Size
            0x200F => {
                state
                    .to_host
                    .send(encode_cmd_complete(opcode, &[0x00, 8]))
                    .await;
            }
            // LE_Clear / Add / Remove Filter Accept List (accepted no-op for now)
            0x2010..=0x2012 => {
                state
                    .to_host
                    .send(encode_cmd_complete(opcode, &[0x00]))
                    .await;
            }
            // LE_Encrypt (16B key + 16B plaintext in LSB-first HCI order -> SEC_ENG AES-128 ECB)
            0x2017 if params.len() == 32 => {
                let mut key = [0u8; 16];
                let mut plain = [0u8; 16];
                let mut cipher = [0u8; 16];
                key.copy_from_slice(&params[0..16]);
                plain.copy_from_slice(&params[16..32]);
                scrub_bytes(&mut frame.data[3..35]);
                key.reverse();
                plain.reverse();
                let ok = sec.encrypt_ecb(&key, &plain, &mut cipher).is_ok();
                scrub_bytes(&mut key);
                scrub_bytes(&mut plain);
                if ok {
                    cipher.reverse();
                    let mut ret = [0u8; 17];
                    ret[0] = 0x00;
                    ret[1..17].copy_from_slice(&cipher);
                    state.to_host.send(encode_cmd_complete(opcode, &ret)).await;
                } else {
                    state
                        .to_host
                        .send(encode_cmd_complete(opcode, &[0x03]))
                        .await; // Hardware Failure
                }
            }
            // LE_Rand (hardware SEC_ENG TRNG)
            0x2018 => {
                let mut r = [0u8; 8];
                if sec.fill_random(&mut r).is_ok() {
                    let mut ret = [0u8; 9];
                    ret[0] = 0x00;
                    ret[1..9].copy_from_slice(&r);
                    state.to_host.send(encode_cmd_complete(opcode, &ret)).await;
                } else {
                    state
                        .to_host
                        .send(encode_cmd_complete(opcode, &[0x03]))
                        .await; // Hardware Failure
                }
            }
            // LE_Long_Term_Key_Request_Reply (handle(2) + ltk(16))
            0x201A if params.len() == 18 => {
                let req_handle = u16::from_le_bytes([params[0], params[1]]);
                let h = req_handle.to_le_bytes();
                let status = if req_handle == CONN_HANDLE
                    && let Some(c) = conn
                {
                    let mut ltk = [0u8; 16];
                    ltk.copy_from_slice(&params[2..18]);
                    let ok = c.reply_ltk(&ltk, sec).is_ok();
                    scrub_bytes(&mut ltk);
                    if ok {
                        0x00
                    } else {
                        0x0C // Command Disallowed
                    }
                } else {
                    0x02 // Unknown Connection Identifier
                };
                scrub_bytes(&mut frame.data[5..21]);
                state
                    .to_host
                    .send(encode_cmd_complete(opcode, &[status, h[0], h[1]]))
                    .await;
            }
            // LE_Long_Term_Key_Request_Negative_Reply (handle(2))
            0x201B if params.len() == 2 => {
                let req_handle = u16::from_le_bytes([params[0], params[1]]);
                let h = req_handle.to_le_bytes();
                let status = if req_handle == CONN_HANDLE
                    && let Some(c) = conn
                {
                    if c.reject_ltk(sec).is_ok() {
                        0x00
                    } else {
                        0x0C
                    }
                } else {
                    0x02
                };
                state
                    .to_host
                    .send(encode_cmd_complete(opcode, &[status, h[0], h[1]]))
                    .await;
            }
            // LE_Read_Supported_States (Core Spec Vol 4, Part E, §7.8.27):
            // Byte 0 (0x95): bit 0 (non-conn adv), bit 2 (connectable adv), bit 4 (passive scan),
            // bit 7 (peripheral connection). Byte 1 (0x05): bits 8, 10 (non-conn/conn adv + passive scan).
            0x201C => {
                state
                    .to_host
                    .send(encode_cmd_complete(
                        opcode,
                        &[0x00, 0xB5, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
                    ))
                    .await;
            }
            // LE_Set_Data_Length (handle(2), tx_octets(2), tx_time(2))
            0x2022 if params.len() == 6 => {
                let req_handle = u16::from_le_bytes([params[0], params[1]]);
                let h = req_handle.to_le_bytes();
                let status = if req_handle == CONN_HANDLE
                    && let Some(c) = conn
                {
                    let tx_oct = u16::from_le_bytes([params[2], params[3]]);
                    let tx_time = u16::from_le_bytes([params[4], params[5]]);
                    if c.request_data_length(tx_oct, tx_time, sec).is_ok() {
                        0x00
                    } else {
                        0x0C // Command Disallowed during encryption handshake
                    }
                } else {
                    0x02 // Unknown Connection Identifier
                };
                state
                    .to_host
                    .send(encode_cmd_complete(opcode, &[status, h[0], h[1]]))
                    .await;
            }
            // LE_Read_Suggested_Default_Data_Length
            0x2023 => {
                let oct = MAX_TX_DATA_OCTETS.to_le_bytes();
                let t = MAX_DATA_TIME_US.to_le_bytes();
                state
                    .to_host
                    .send(encode_cmd_complete(
                        opcode,
                        &[0x00, oct[0], oct[1], t[0], t[1]],
                    ))
                    .await;
            }
            // LE_Write_Suggested_Default_Data_Length
            0x2024 if params.len() == 4 => {
                state
                    .to_host
                    .send(encode_cmd_complete(opcode, &[0x00]))
                    .await;
            }
            // LE_Read_Maximum_Data_Length (247 B TX / 247 B RX so +4B MIC fits 251 B air PDU)
            0x202F => {
                let oct = MAX_TX_DATA_OCTETS.to_le_bytes();
                let t = MAX_DATA_TIME_US.to_le_bytes();
                state
                    .to_host
                    .send(encode_cmd_complete(
                        opcode,
                        &[
                            0x00, oct[0], oct[1], t[0], t[1], oct[0], oct[1], t[0], t[1],
                        ],
                    ))
                    .await;
            }
            // LE_Read_PHY (handle(2))
            0x2030 if params.len() == 2 => {
                let req_handle = u16::from_le_bytes([params[0], params[1]]);
                let h = req_handle.to_le_bytes();
                if req_handle == CONN_HANDLE
                    && let Some(c) = conn
                {
                    let (tx_phy, rx_phy) = c.current_phys();
                    state
                        .to_host
                        .send(encode_cmd_complete(
                            opcode,
                            &[0x00, h[0], h[1], tx_phy, rx_phy],
                        ))
                        .await;
                } else {
                    state
                        .to_host
                        .send(encode_cmd_complete(opcode, &[0x02, h[0], h[1], 1, 1]))
                        .await;
                }
            }
            // LE_Set_Default_PHY
            0x2031 if params.len() == 3 => {
                state
                    .to_host
                    .send(encode_cmd_complete(opcode, &[0x00]))
                    .await;
            }
            // LE_Set_PHY (handle(2), all_phys(1), tx_phys(1), rx_phys(1), phy_options(2))
            0x2032 if params.len() == 7 => {
                let req_handle = u16::from_le_bytes([params[0], params[1]]);
                if req_handle == CONN_HANDLE
                    && let Some(c) = conn
                {
                    let all_phys = params[2];
                    let tx_phys = if all_phys & 0x01 != 0 { 0x03 } else { params[3] };
                    let rx_phys = if all_phys & 0x02 != 0 { 0x03 } else { params[4] };
                    let st = if c.request_phy(tx_phys, rx_phys, sec).is_ok() {
                        0x00
                    } else {
                        0x0C // Command Disallowed during encryption handshake
                    };
                    state.to_host.send(encode_cmd_status(opcode, st)).await;
                } else {
                    state.to_host.send(encode_cmd_status(opcode, 0x02)).await;
                }
            }
            _ => {
                if is_async_hci_cmd(opcode) {
                    state.to_host.send(encode_cmd_status(opcode, 0x01)).await;
                } else {
                    state
                        .to_host
                        .send(encode_cmd_complete(opcode, &[0x01]))
                        .await;
                }
            }
        }
        false
    }
}

/// Returns `true` for standard HCI commands whose completion is acknowledged via
/// `Command_Status` (`0x0F`) rather than `Command_Complete` (`0x0E`).
const fn is_async_hci_cmd(opcode: u16) -> bool {
    matches!(
        opcode,
        0x0406 // HCI_Disconnect
            | 0x200D // LE_Create_Connection
            | 0x2013 // LE_Connection_Update
            | 0x2016 // LE_Read_Remote_Features
            | 0x2019 // LE_Enable_Encryption
            | 0x2032 // LE_Set_PHY
            | 0x2043 // LE_Extended_Create_Connection
    )
}

fn encode_cmd_complete(opcode: u16, ret_params: &[u8]) -> HciFrame {
    let mut f = HciFrame::empty(PacketKind::Event);
    let plen = (3 + ret_params.len()).min(MAX_HCI_BODY - 2);
    f.data[0] = 0x0E; // Command Complete
    f.data[1] = plen as u8;
    f.data[2] = 1; // Num_HCI_Command_Packets
    f.data[3..5].copy_from_slice(&opcode.to_le_bytes());
    f.data[5..5 + (plen - 3)].copy_from_slice(&ret_params[..plen - 3]);
    f.len = (2 + plen) as u16;
    f
}

fn encode_cmd_status(opcode: u16, status: u8) -> HciFrame {
    let mut f = HciFrame::empty(PacketKind::Event);
    f.data[0] = 0x0F; // Command Status
    f.data[1] = 4;
    f.data[2] = status;
    f.data[3] = 1; // Num_HCI_Command_Packets
    f.data[4..6].copy_from_slice(&opcode.to_le_bytes());
    f.len = 6;
    f
}

fn encode_num_completed_packets(handle: u16, count: u16) -> HciFrame {
    let mut f = HciFrame::empty(PacketKind::Event);
    f.data[0] = 0x13; // Number of Completed Packets
    f.data[1] = 5;
    f.data[2] = 1; // Num_Handles
    f.data[3..5].copy_from_slice(&handle.to_le_bytes());
    f.data[5..7].copy_from_slice(&count.to_le_bytes());
    f.len = 7;
    f
}

fn encode_disconnection_complete(handle: u16, reason: u8) -> HciFrame {
    let mut f = HciFrame::empty(PacketKind::Event);
    f.data[0] = 0x05; // Disconnection Complete
    f.data[1] = 4;
    f.data[2] = 0x00; // Status = Success
    f.data[3..5].copy_from_slice(&handle.to_le_bytes());
    f.data[5] = reason;
    f.len = 6;
    f
}

fn encode_encryption_change_v1(status: u8, handle: u16, enabled: u8) -> HciFrame {
    let mut f = HciFrame::empty(PacketKind::Event);
    f.data[0] = 0x08; // Encryption Change (v1)
    f.data[1] = 4;
    f.data[2] = status;
    f.data[3..5].copy_from_slice(&handle.to_le_bytes());
    f.data[5] = enabled;
    f.len = 6;
    f
}

fn encode_le_ltk_request(handle: u16, rand: &[u8; 8], ediv: u16) -> HciFrame {
    let mut f = HciFrame::empty(PacketKind::Event);
    f.data[0] = 0x3E; // LE Meta Event
    f.data[1] = 13;
    f.data[2] = 0x05; // Subevent_Code: LE Long Term Key Request
    f.data[3..5].copy_from_slice(&handle.to_le_bytes());
    f.data[5..13].copy_from_slice(rand);
    f.data[13..15].copy_from_slice(&ediv.to_le_bytes());
    f.len = 15;
    f
}

fn encode_encryption_key_refresh_complete(status: u8, handle: u16) -> HciFrame {
    let mut f = HciFrame::empty(PacketKind::Event);
    f.data[0] = 0x30; // Encryption Key Refresh Complete
    f.data[1] = 3;
    f.data[2] = status;
    f.data[3..5].copy_from_slice(&handle.to_le_bytes());
    f.len = 5;
    f
}

fn encode_le_data_length_change(
    handle: u16,
    max_tx_octets: u16,
    max_tx_time: u16,
    max_rx_octets: u16,
    max_rx_time: u16,
) -> HciFrame {
    let mut f = HciFrame::empty(PacketKind::Event);
    f.data[0] = 0x3E; // LE Meta Event
    f.data[1] = 11;
    f.data[2] = 0x07; // Subevent_Code: LE Data Length Change
    f.data[3..5].copy_from_slice(&handle.to_le_bytes());
    f.data[5..7].copy_from_slice(&max_tx_octets.to_le_bytes());
    f.data[7..9].copy_from_slice(&max_tx_time.to_le_bytes());
    f.data[9..11].copy_from_slice(&max_rx_octets.to_le_bytes());
    f.data[11..13].copy_from_slice(&max_rx_time.to_le_bytes());
    f.len = 13;
    f
}

fn encode_le_phy_update_complete(handle: u16, status: u8, tx_phy: u8, rx_phy: u8) -> HciFrame {
    let mut f = HciFrame::empty(PacketKind::Event);
    f.data[0] = 0x3E; // LE Meta Event
    f.data[1] = 6;
    f.data[2] = 0x0C; // Subevent_Code: LE PHY Update Complete
    f.data[3] = status;
    f.data[4..6].copy_from_slice(&handle.to_le_bytes());
    f.data[6] = tx_phy;
    f.data[7] = rx_phy;
    f.len = 8;
    f
}

fn encode_le_conn_complete(handle: u16, req: &ConnectRequest) -> HciFrame {
    let mut f = HciFrame::empty(PacketKind::Event);
    f.data[0] = 0x3E; // LE Meta Event
    f.data[1] = 19; // Parameter Total Length
    f.data[2] = 0x01; // Subevent_Code: LE Connection Complete
    f.data[3] = 0x00; // Status: Success
    f.data[4..6].copy_from_slice(&handle.to_le_bytes());
    f.data[6] = 0x01; // Role: Peripheral
    f.data[7] = req.init_addr_type as u8;
    f.data[8..14].copy_from_slice(&req.init_addr.0);
    f.data[14..16].copy_from_slice(&req.interval.to_le_bytes());
    f.data[16..18].copy_from_slice(&req.latency.to_le_bytes());
    f.data[18..20].copy_from_slice(&req.timeout.to_le_bytes());
    f.data[20] = req.sca;
    f.len = 21;
    f
}

fn encode_le_adv_report(pkt: &AdvPacket) -> HciFrame {
    let mut f = HciFrame::empty(PacketKind::Event);
    let data = pkt.payload();
    let dlen = data.len().min(MAX_ADV_DATA_LEN);
    let evt_type = match pkt.pdu_type {
        AdvPduType::AdvInd => 0x00,
        AdvPduType::AdvDirectInd => 0x01,
        AdvPduType::AdvScanInd => 0x02,
        AdvPduType::AdvNonConnInd => 0x03,
        AdvPduType::ScanRsp => 0x04,
        _ => 0x03,
    };
    let plen = 12 + dlen;
    f.data[0] = 0x3E; // LE Meta Event
    f.data[1] = plen as u8;
    f.data[2] = 0x02; // Subevent_Code: LE Advertising Report
    f.data[3] = 1; // Num_Reports
    f.data[4] = evt_type;
    f.data[5] = pkt.addr_type as u8;
    f.data[6..12].copy_from_slice(&pkt.addr.0);
    f.data[12] = dlen as u8;
    f.data[13..13 + dlen].copy_from_slice(&data[..dlen]);
    f.data[13 + dlen] = pkt.rssi_dbm as u8;
    f.len = (2 + plen) as u16;
    f
}

fn encode_acl_rx(handle: u16, pb: u16, payload: &[u8]) -> HciFrame {
    let mut f = HciFrame::empty(PacketKind::AclData);
    let len = payload.len().min(MAX_DATA_PDU_LEN);
    let hdr = (handle & 0x0FFF) | ((pb & 0x03) << 12);
    f.data[0..2].copy_from_slice(&hdr.to_le_bytes());
    f.data[2..4].copy_from_slice(&(len as u16).to_le_bytes());
    f.data[4..4 + len].copy_from_slice(&payload[..len]);
    f.len = (4 + len) as u16;
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_cmd_complete_status_and_acl_headers() {
        let cc = encode_cmd_complete(0x0C03, &[0x00]);
        assert_eq!(cc.as_slice(), &[0x0E, 0x04, 0x01, 0x03, 0x0C, 0x00]);

        let cs = encode_cmd_status(0x2016, 0x01);
        assert_eq!(cs.as_slice(), &[0x0F, 0x04, 0x01, 0x01, 0x16, 0x20]);
        assert!(is_async_hci_cmd(0x2016));
        assert!(!is_async_hci_cmd(0x2002));

        let acl = encode_acl_rx(0x0001, 0x02, &[0x03, 0x00, 0x04, 0x00, 0x02, 0x17, 0x00]);
        assert_eq!(&acl.as_slice()[0..4], &[0x01, 0x20, 0x07, 0x00]);
        assert_eq!(acl.as_slice().len(), 11);
    }

    #[test]
    fn encode_adv_report_and_conn_complete_sca() {
        let mut data = [0u8; MAX_ADV_DATA_LEN];
        data[..3].copy_from_slice(&[0x02, 0x01, 0x06]);
        let pkt = AdvPacket {
            pdu_type: AdvPduType::AdvInd,
            addr_type: AddrType::Random,
            addr: BdAddr([0x11, 0x22, 0x33, 0x44, 0x55, 0x66]),
            data,
            data_len: 3,
            rssi_dbm: -55,
        };
        let rep = encode_le_adv_report(&pkt);
        assert_eq!(
            rep.as_slice(),
            &[
                0x3E,
                15,
                0x02,
                1,
                0x00,
                0x01,
                0x11,
                0x22,
                0x33,
                0x44,
                0x55,
                0x66,
                3,
                0x02,
                0x01,
                0x06,
                (-55i8) as u8,
            ]
        );

        let req = ConnectRequest {
            init_addr: BdAddr([1, 2, 3, 4, 5, 6]),
            init_addr_type: AddrType::Public,
            access_addr: 0x5065_5DAB,
            crc_init: 0x123456,
            win_size: 2,
            win_offset: 0,
            interval: 24,
            latency: 0,
            timeout: 200,
            ch_map: [0xFF; 5],
            hop: 7,
            sca: 5,
            ch_sel_2: true,
            rx_hs: 0,
            rx_hus: 0,
        };
        let cc = encode_le_conn_complete(CONN_HANDLE, &req);
        assert_eq!(cc.as_slice()[20], 5);

        let ltk_evt = encode_le_ltk_request(CONN_HANDLE, &[1, 2, 3, 4, 5, 6, 7, 8], 0x1234);
        assert_eq!(
            ltk_evt.as_slice(),
            &[0x3E, 13, 0x05, 0x01, 0x00, 1, 2, 3, 4, 5, 6, 7, 8, 0x34, 0x12]
        );
        let enc_evt = encode_encryption_change_v1(0x00, CONN_HANDLE, 0x01);
        assert_eq!(enc_evt.as_slice(), &[0x08, 4, 0x00, 0x01, 0x00, 0x01]);
    }

    #[test]
    fn acl_queue_segments_and_ble5x_events_encode() {
        let mut q = PendingAclQueue::new();
        let payload = [0xA5u8; 60];
        assert!(q.push(AclLlid::Start, &payload));

        let (llid1, c1, f1) = q.front_chunk(27).unwrap();
        assert_eq!((llid1, c1.len(), f1), (AclLlid::Start, 27, false));
        q.advance(27);

        let (llid2, c2, f2) = q.front_chunk(27).unwrap();
        assert_eq!((llid2, c2.len(), f2), (AclLlid::Cont, 27, false));
        q.advance(27);

        let (llid3, c3, f3) = q.front_chunk(27).unwrap();
        assert_eq!((llid3, c3.len(), f3), (AclLlid::Cont, 6, true));
        q.advance(6);
        assert!(q.is_empty());

        let kr = encode_encryption_key_refresh_complete(0x00, 0x0001);
        assert_eq!(kr.as_slice(), &[0x30, 3, 0x00, 0x01, 0x00]);

        let dlc = encode_le_data_length_change(0x0001, 247, 2120, 251, 2120);
        assert_eq!(
            dlc.as_slice(),
            &[0x3E, 11, 0x07, 0x01, 0x00, 247, 0, 0x48, 0x08, 251, 0, 0x48, 0x08]
        );

        let phy = encode_le_phy_update_complete(0x0001, 0x00, 2, 2);
        assert_eq!(phy.as_slice(), &[0x3E, 6, 0x0C, 0x00, 0x01, 0x00, 2, 2]);
    }
}
