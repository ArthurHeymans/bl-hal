//! `bt-hci` [`Transport`](bt_hci::transport::Transport) and async controller runner bridging
//! [`crate::ble::Ble`] to `trouble-host` via [`bt_hci::controller::ExternalController`].

use core::convert::Infallible;

use bt_hci::controller::ExternalController;
use bt_hci::transport::{PacketKind, PacketToController, PacketToHost, Transport};
use bt_hci::ReadHciError;
use embassy_futures::select::{Either, select};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_time::{Duration, Timer};
use embedded_io::{ErrorKind, ErrorType, Read, Write};

use crate::ble::{
    AddrType, AdvChannels, BdAddr, Ble, BleConnection, ConnectRequest, LLID_CONT_OR_EMPTY,
    LLID_START, MAX_ADV_DATA_LEN, MAX_DATA_PDU_LEN,
};

/// Maximum HCI packet body size (4-byte ACL header + 251-byte BLE 5.x payload).
const MAX_HCI_BODY: usize = 4 + MAX_DATA_PDU_LEN;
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
pub fn new<'a, 'd>(
    ble: Ble<'d>,
    state: &'a mut HciState,
) -> (BleController<'a>, BleHciRunner<'a, 'd>) {
    let transport = BleHciTransport { state };
    let controller = ExternalController::new(transport);
    let runner = BleHciRunner::new(ble, state);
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

/// Async Link Layer runner driving [`Ble`] on behalf of [`BleController`].
pub struct BleHciRunner<'a, 'd> {
    ble: Ble<'d>,
    state: &'a HciState,
    public_addr: BdAddr,
    random_addr: Option<BdAddr>,
    own_addr_type: AddrType,
    adv_connectable: bool,
    adv_interval_ms: u32,
    adv_channels: AdvChannels,
    adv_data: [u8; MAX_ADV_DATA_LEN],
    adv_data_len: usize,
    scan_rsp: [u8; MAX_ADV_DATA_LEN],
    scan_rsp_len: usize,
    advertising: bool,
    prng_state: u64,
}

impl<'a, 'd> BleHciRunner<'a, 'd> {
    fn new(ble: Ble<'d>, state: &'a HciState) -> Self {
        let public_addr = ble.bd_addr();
        let seed = u64::from_le_bytes([
            public_addr.0[0],
            public_addr.0[1],
            public_addr.0[2],
            public_addr.0[3],
            public_addr.0[4],
            public_addr.0[5],
            0xB1,
            0x68,
        ]) | 1;
        Self {
            ble,
            state,
            public_addr,
            random_addr: None,
            own_addr_type: AddrType::Public,
            adv_connectable: true,
            adv_interval_ms: 50,
            adv_channels: AdvChannels::ALL,
            adv_data: [0u8; MAX_ADV_DATA_LEN],
            adv_data_len: 0,
            scan_rsp: [0u8; MAX_ADV_DATA_LEN],
            scan_rsp_len: 0,
            advertising: false,
            prng_state: seed,
        }
    }

    /// Run the HCI command dispatcher, advertising scheduler, and connection loop forever.
    pub async fn run(&mut self) -> ! {
        loop {
            if !self.advertising {
                let frame = self.state.from_host.receive().await;
                self.handle_host_frame_idle(&frame);
                continue;
            }

            // Apply selected own address (Public vs Random) before transmitting.
            let active_addr = match self.own_addr_type {
                AddrType::Public => self.public_addr,
                AddrType::Random => self.random_addr.unwrap_or(self.public_addr),
            };
            self.ble.set_bd_addr(active_addr);

            let connect_req = if self.adv_connectable {
                self.ble
                    .advertise_connectable_once(
                        self.own_addr_type,
                        &self.adv_data[..self.adv_data_len],
                        &self.scan_rsp[..self.scan_rsp_len],
                        self.adv_channels,
                    )
                    .ok()
                    .flatten()
            } else {
                let _ = self.ble.advertise_once(
                    self.own_addr_type,
                    &self.adv_data[..self.adv_data_len],
                    self.adv_channels,
                );
                None
            };

            if let Some(req) = connect_req {
                self.advertising = false;
                self.run_connection(req).await;
                continue;
            }

            // Cooperatively yield between advertising events so `trouble-host` runs smoothly.
            let wait = Duration::from_millis(u64::from(self.adv_interval_ms.clamp(20, 500)));
            if let Either::First(frame) =
                select(self.state.from_host.receive(), Timer::after(wait)).await
            {
                self.handle_host_frame_idle(&frame);
            }
        }
    }

    async fn run_connection(&mut self, req: ConnectRequest) {
        self.emit_le_conn_complete(&req);
        let state = self.state;
        let mut conn = self.ble.accept_connection(&req);
        let mut disconnect_reason: u8 = 0x13; // Remote User Terminated Connection

        loop {
            // Sleep cooperatively until ~2.5 ms before the next connection event, while
            // servicing any host HCI commands or ACL TX packets immediately.
            loop {
                while let Ok(frame) = state.from_host.try_receive() {
                    if Self::handle_host_frame_connected(state, &mut conn, &frame) {
                        disconnect_reason = 0x16; // Connection Terminated By Local Host
                    }
                }
                let rem_us = conn.time_until_next_event_us();
                if rem_us <= 2_500 {
                    break;
                }
                let sleep_us = u64::from(rem_us - 2_000).min(20_000);
                if let Either::First(frame) = select(
                    state.from_host.receive(),
                    Timer::after(Duration::from_micros(sleep_us)),
                )
                .await
                    && Self::handle_host_frame_connected(state, &mut conn, &frame)
                {
                    disconnect_reason = 0x16;
                }
            }

            let res = conn.poll_event(|llid, payload| {
                let pb = if llid == LLID_START { 0x02u16 } else { 0x01u16 };
                let frame = encode_acl_rx(CONN_HANDLE, pb, payload);
                let _ = state.to_host.try_send(frame);
            });

            match res {
                Ok(st) if st.terminated => break,
                Ok(_) => {}
                Err(_) => {
                    disconnect_reason = 0x08; // Connection Timeout
                    break;
                }
            }
        }

        Self::emit_disconnection_complete(state, CONN_HANDLE, disconnect_reason);
    }

    fn handle_host_frame_idle(&mut self, frame: &HciFrame) {
        if frame.kind != PacketKind::Cmd {
            return;
        }
        let body = frame.as_slice();
        if body.len() < 3 {
            return;
        }
        let opcode = u16::from_le_bytes([body[0], body[1]]);
        let plen = body[2] as usize;
        if body.len() < 3 + plen {
            return;
        }
        let params = &body[3..3 + plen];

        match opcode {
            // HCI_Reset
            0x0C03 => {
                self.advertising = false;
                self.adv_data_len = 0;
                self.scan_rsp_len = 0;
                self.own_addr_type = AddrType::Public;
                self.send_cmd_complete(opcode, &[0x00]);
            }
            // SetEventMask / SetEventMaskPage2 / HostBufferSize / LeSetEventMask
            0x0C01 | 0x0C63 | 0x0C33 | 0x2001 => {
                self.send_cmd_complete(opcode, &[0x00]);
            }
            // Read_BD_ADDR
            0x1009 => {
                let mut ret = [0u8; 7];
                ret[0] = 0x00;
                ret[1..7].copy_from_slice(&self.public_addr.0);
                self.send_cmd_complete(opcode, &ret);
            }
            // LE_Read_Buffer_Size
            0x2002 => {
                let len = (MAX_DATA_PDU_LEN as u16).to_le_bytes();
                self.send_cmd_complete(opcode, &[0x00, len[0], len[1], 4]);
            }
            // LE_Read_Local_Supported_Features
            0x2003 => {
                self.send_cmd_complete(opcode, &[0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
            }
            // LE_Set_Random_Address
            0x2005 if params.len() == 6 => {
                let mut a = [0u8; 6];
                a.copy_from_slice(params);
                self.random_addr = Some(BdAddr(a));
                self.send_cmd_complete(opcode, &[0x00]);
            }
            // LE_Set_Advertising_Parameters
            0x2006 if params.len() == 15 => {
                let intv_min = u16::from_le_bytes([params[0], params[1]]);
                let adv_type = params[4];
                let own_type = params[5];
                let ch_map = params[13];
                self.adv_interval_ms = ((u32::from(intv_min) * 5) / 8).clamp(20, 500);
                self.adv_connectable = adv_type == 0x00;
                self.own_addr_type = if own_type == 0x01 {
                    AddrType::Random
                } else {
                    AddrType::Public
                };
                self.adv_channels = AdvChannels::new(ch_map).unwrap_or(AdvChannels::ALL);
                self.send_cmd_complete(opcode, &[0x00]);
            }
            // LE_Set_Advertising_Data
            0x2008 if !params.is_empty() => {
                let len = (params[0] as usize).min(MAX_ADV_DATA_LEN).min(params.len() - 1);
                self.adv_data[..len].copy_from_slice(&params[1..1 + len]);
                self.adv_data_len = len;
                self.send_cmd_complete(opcode, &[0x00]);
            }
            // LE_Set_Scan_Response_Data
            0x2009 if !params.is_empty() => {
                let len = (params[0] as usize).min(MAX_ADV_DATA_LEN).min(params.len() - 1);
                self.scan_rsp[..len].copy_from_slice(&params[1..1 + len]);
                self.scan_rsp_len = len;
                self.send_cmd_complete(opcode, &[0x00]);
            }
            // LE_Set_Advertising_Enable
            0x200A if !params.is_empty() => {
                self.advertising = params[0] != 0;
                self.send_cmd_complete(opcode, &[0x00]);
            }
            // LE_Read_Filter_Accept_List_Size
            0x200F => {
                self.send_cmd_complete(opcode, &[0x00, 8]);
            }
            // LE_Rand
            0x2018 => {
                let r = self.next_rand64().to_le_bytes();
                let mut ret = [0u8; 9];
                ret[0] = 0x00;
                ret[1..9].copy_from_slice(&r);
                self.send_cmd_complete(opcode, &ret);
            }
            // LE_Read_Supported_States
            0x201C => {
                self.send_cmd_complete(opcode, &[0x00, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
            }
            _ => {
                // Unknown HCI Command (0x01)
                self.send_cmd_complete(opcode, &[0x01]);
            }
        }
    }

    /// Handle an HCI packet while connected. Returns `true` if a local Disconnect was requested.
    fn handle_host_frame_connected(
        state: &HciState,
        conn: &mut BleConnection<'_, '_>,
        frame: &HciFrame,
    ) -> bool {
        let body = frame.as_slice();
        match frame.kind {
            PacketKind::AclData if body.len() >= 4 => {
                let hdr = u16::from_le_bytes([body[0], body[1]]);
                let handle = hdr & 0x0FFF;
                let pb = (hdr >> 12) & 0x03;
                let len = u16::from_le_bytes([body[2], body[3]]) as usize;
                if handle == CONN_HANDLE && body.len() >= 4 + len {
                    let llid = if pb == 0x01 {
                        LLID_CONT_OR_EMPTY
                    } else {
                        LLID_START
                    };
                    let _ = conn.queue_tx(llid, &body[4..4 + len]);
                    Self::emit_num_completed_packets(state, CONN_HANDLE, 1);
                }
                false
            }
            PacketKind::Cmd if body.len() >= 3 => {
                let opcode = u16::from_le_bytes([body[0], body[1]]);
                let plen = body[2] as usize;
                let params = if body.len() >= 3 + plen {
                    &body[3..3 + plen]
                } else {
                    &[]
                };
                match opcode {
                    // HCI_Disconnect
                    0x0406 if params.len() >= 3 => {
                        let reason = params[2];
                        conn.disconnect(reason);
                        let _ = state.to_host.try_send(encode_cmd_status(opcode, 0x00));
                        true
                    }
                    // Allow harmless status/mask commands while connected.
                    0x0C01 | 0x0C63 | 0x0C33 | 0x2001 | 0x200A => {
                        let _ = state.to_host.try_send(encode_cmd_complete(opcode, &[0x00]));
                        false
                    }
                    _ => {
                        let _ = state.to_host.try_send(encode_cmd_complete(opcode, &[0x01]));
                        false
                    }
                }
            }
            _ => false,
        }
    }

    fn send_cmd_complete(&self, opcode: u16, ret_params: &[u8]) {
        let _ = self
            .state
            .to_host
            .try_send(encode_cmd_complete(opcode, ret_params));
    }

    fn emit_le_conn_complete(&self, req: &ConnectRequest) {
        let _ = self
            .state
            .to_host
            .try_send(encode_le_conn_complete(CONN_HANDLE, req));
    }

    fn emit_num_completed_packets(state: &HciState, handle: u16, count: u16) {
        let mut f = HciFrame::empty(PacketKind::Event);
        f.data[0] = 0x13; // Number of Completed Packets
        f.data[1] = 5;
        f.data[2] = 1; // Num_Handles
        f.data[3..5].copy_from_slice(&handle.to_le_bytes());
        f.data[5..7].copy_from_slice(&count.to_le_bytes());
        f.len = 7;
        let _ = state.to_host.try_send(f);
    }

    fn emit_disconnection_complete(state: &HciState, handle: u16, reason: u8) {
        let mut f = HciFrame::empty(PacketKind::Event);
        f.data[0] = 0x05; // Disconnection Complete
        f.data[1] = 4;
        f.data[2] = 0x00; // Status = Success
        f.data[3..5].copy_from_slice(&handle.to_le_bytes());
        f.data[5] = reason;
        f.len = 6;
        let _ = state.to_host.try_send(f);
    }

    fn next_rand64(&mut self) -> u64 {
        let mut x = self.prng_state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.prng_state = x;
        x
    }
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
    f.data[20] = 0x00; // Central Clock Accuracy (500 ppm)
    f.len = 21;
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
    fn encode_cmd_complete_and_acl_headers() {
        let cc = encode_cmd_complete(0x0C03, &[0x00]);
        assert_eq!(cc.as_slice(), &[0x0E, 0x04, 0x01, 0x03, 0x0C, 0x00]);

        let acl = encode_acl_rx(0x0001, 0x02, &[0x03, 0x00, 0x04, 0x00, 0x02, 0x17, 0x00]);
        assert_eq!(&acl.as_slice()[0..4], &[0x01, 0x20, 0x07, 0x00]);
        assert_eq!(acl.as_slice().len(), 11);
    }
}
