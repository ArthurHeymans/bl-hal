//! AC1 immediate compressed Block Ack for TID 0. While NXMAC owns one
//! bank, Embassy can build the next one. Only one bank is ever on air:
//! missing sequence numbers are retried before advancing the TX window.
use super::wire::block_ack::{
    self, ActionFrame, AddbaRequest, AddbaResponse, Delba, Params, Variant,
};
use super::*;
use core::ptr::{addr_of_mut, with_exposed_provenance_mut};

const N: usize = 10;
const CAP: usize = 3104;
const MIC_FCS: usize = 12;
const REQUESTED: u16 = 16;
const ACK_BA: u32 = 3 << 9;
const INTERRUPT: u32 = 1 << 8;
const UNDER_BA: u32 = 1 << 22;
const EXTRA: u32 = (4 << 19) | INTERRUPT;
const FIRST: u32 = UNDER_BA | (5 << 19);
const MIDDLE: u32 = UNDER_BA | (6 << 19);
const LAST: u32 = UNDER_BA | (7 << 19) | INTERRUPT;

pub(super) static BATCHES: AtomicU32 = AtomicU32::new(0);
pub(super) static RETRIED: AtomicU32 = AtomicU32::new(0);
pub(super) static PREFIX: AtomicU32 = AtomicU32::new(0);

#[derive(Default)]
enum Agreement {
    #[default]
    Idle,
    Requested {
        token: u8,
        sent: u64,
    },
    Active {
        limit: usize,
        paired: bool,
        timeout_us: u64,
        last_tx: u64,
    },
}

#[repr(C, align(32))]
pub(super) struct Pool {
    head: TxHd,
    frames: [TxHd; N],
    bar: TxHd,
    request: block_ack::Request,
    policy: TxPolicyTbl,
    bar_policy: TxPolicyTbl,
    payload: [[u8; CAP]; N],
}

const _: () = {
    assert!(offset_of!(Pool, payload).is_multiple_of(align_of::<u32>()));
    assert!(CAP.is_multiple_of(align_of::<u32>()));
};

#[derive(Default)]
struct Building {
    lengths: [u16; N],
    count: usize,
    bytes: usize,
    rate: u32,
    ssn: u16,
}

impl Building {
    fn ack_bitmap(&self, body: &[u8], missing: &mut u16) {
        let Ok((start, bits)) = SequenceControl::read_from_prefix(body) else {
            return;
        };
        let sn = start.sequence();
        let prefix = usize::from(sn.wrapping_sub(self.ssn) & 4095);
        if (1..self.count).contains(&prefix) {
            PREFIX.fetch_add(prefix as u32, Ordering::Relaxed);
        }
        for i in 0..self.count {
            let off = usize::from((self.ssn + i as u16).wrapping_sub(sn) & 4095);
            // The response can start at the first MPDU the AP decoded, not
            // the first one sent. An omitted prefix is not an implicit ACK.
            // Keep those holes for retry with their original SN and PN.
            if bits.get(off / 8).is_some_and(|b| b & (1 << (off % 8)) != 0) {
                *missing &= !(1 << i);
            }
        }
    }

    fn multi_sta(&self, mut body: &[u8], aid: u16, missing: &mut u16) {
        // txl_he_decode_m_ba and fragb2b1_to_bitmap_len.
        while let [lo, hi, rest @ ..] = body {
            let info = u16::from_le_bytes([*lo, *hi]);
            let id = info & 0x7ff;
            let ours = id == aid && info >> 12 == 0;
            if id == 2045 {
                let Some(tail) = rest.get(10..) else { return };
                body = tail;
                continue;
            }
            if info & 0x800 != 0 {
                if ours {
                    *missing = 0;
                    return;
                }
                body = rest;
                continue;
            }
            let Some(&ssc) = rest.first() else { return };
            let Some(&size) = [8, 16, 32, 4].get(usize::from((ssc >> 1) & 7)) else {
                return;
            };
            let Some((entry, tail)) = rest.split_at_checked(2 + size) else {
                return;
            };
            if ours {
                self.ack_bitmap(entry, missing);
                return;
            }
            body = tail;
        }
    }
}

#[test]
fn a_late_bitmap_start_does_not_ack_the_missing_prefix() {
    // Captured compressed BA: starting sequence control and bitmap only.
    // The AP acknowledged SN 1666, not the seven preceding MPDUs.
    let body = include_bytes!("../../tests/data/ba-1666.bin");
    let frames = Building {
        ssn: 1659,
        count: 10,
        ..Building::default()
    };
    let mut missing = (1 << frames.count) - 1;
    frames.ack_bitmap(body, &mut missing);
    assert_eq!(missing, 0b11_0111_1111);
}

#[cfg(fuzzing)]
pub(super) fn fuzz(data: &[u8]) {
    let frames = Building {
        ssn: 4090,
        count: N,
        ..Building::default()
    };
    let sent = (1 << frames.count) - 1;
    for decode in [
        Building::ack_bitmap,
        |frames: &Building, body: &[u8], missing: &mut u16| frames.multi_sta(body, 1, missing),
    ] {
        let mut missing = sent;
        decode(&frames, data, &mut missing);
        assert_eq!(missing & !sent, 0);
    }
}

pub(super) struct Flight {
    pool: u32,
    frames: Building,
    start: u64,
}

#[derive(Default)]
pub(super) struct Batch {
    base: u32,
    bank: usize,
    agreement: Agreement,
    pub(super) peer_max: usize,
    pub(super) aid: u16,
    attempts: u8,
    building: Building,
}

impl Batch {
    pub(super) fn new(base: u32) -> Self {
        Self {
            base,
            ..Self::default()
        }
    }
    pub(super) fn reset(&mut self) {
        *self = Self::new(self.base);
    }
    pub(super) fn full(&self) -> bool {
        matches!(self.agreement, Agreement::Active { limit, .. } if self.building.count >= limit)
    }

    pub(super) fn can_pair(&self) -> bool {
        !matches!(self.agreement, Agreement::Active { paired: false, .. })
    }
    fn staging(&self) -> *mut Pool {
        with_exposed_provenance_mut(self.base as usize + self.bank * size_of::<Pool>())
    }
}

impl Wifi<'_> {
    pub(super) fn request_tx_ba(&mut self) {
        if self.mode == Mode::Legacy
            || !self.associated
            || self.ccmp.is_none()
            || self.batch.peer_max == 0
            || self.batch.attempts >= 3
        {
            return;
        }
        self.batch.attempts += 1;
        let header = self.header(Kind::ACTION, self.bssid);
        let token = (self.seq_num as u8).max(1);
        let frame = ActionFrame {
            header,
            body: AddbaRequest {
                category: block_ack::CATEGORY,
                action: block_ack::action::ADDBA_REQUEST,
                token,
                params: Params::immediate(0, REQUESTED, true),
                timeout_tu: 0.into(),
                start: SequenceControl::new(self.qos_seq),
            },
        };
        // Lost ACKs don't imply that the AP missed our request. Only the
        // response with the matching dialog token activates the agreement.
        let _ = self.send_raw_80211(frame.as_bytes(), RATE_6M_OFDM);
        self.batch.agreement = Agreement::Requested {
            token,
            sent: now_us(),
        };
    }

    /// The access point answered our ADDBA request.
    pub(super) fn addba_response(&mut self, response: &AddbaResponse) {
        if !matches!(self.batch.agreement, Agreement::Requested { token, .. } if token == response.token)
        {
            return;
        }
        let params = response.params;
        let usable = params.is_immediate() && params.tid() == 0 && params.size() >= 2;
        self.batch.agreement = if response.status == 0 && usable {
            self.batch.attempts = 0;
            Agreement::Active {
                timeout_us: u64::from(response.timeout_tu.get()) * 1024,
                last_tx: now_us(),
                limit: N.min(usize::from(params.size())),
                paired: params.amsdu(),
            }
        } else {
            Agreement::Idle
        };
    }

    /// The access point ended an agreement on frames we send.
    pub(super) fn tx_delba(&mut self, delba: &Delba) {
        if delba.tid() == 0 {
            // Frames already staged have sequence and packet numbers.
            // Send them with normal ACKs rather than leaving a hole.
            self.batch.agreement = Agreement::Idle;
            let _ = self.drain_ac1();
        }
    }

    pub(super) fn queue_mpdu(&mut self, frame: &[u8], kind: TxKind) -> Result<bool, Error> {
        let now = now_us();
        let (limit, paired) = match &mut self.batch.agreement {
            Agreement::Requested { sent, .. } if now.wrapping_sub(*sent) < 500_000 => {
                return Ok(false);
            }
            Agreement::Active {
                limit,
                paired,
                timeout_us,
                last_tx,
            } if *timeout_us == 0 || now.wrapping_sub(*last_tx) < *timeout_us => {
                *last_tx = now;
                (*limit, *paired)
            }
            _ => {
                self.request_tx_ba();
                return Ok(false);
            }
        };
        let Some((header, _)) = Header::split(frame) else {
            return Ok(false);
        };
        // At least 512 bytes covers even 16 us MPDU start spacing at HE MCS9.
        if !(512..=CAP).contains(&frame.len())
            || header.kind != Kind::QOS_DATA
            || !header.flags.contains(Flags::PROTECTED)
            || (!paired && matches!(kind, TxKind::Aggregate))
        {
            return Ok(false);
        }
        let len = frame.len() + MIC_FCS;
        let padded = len.next_multiple_of(4) + 4;
        let sn = header.sequence.sequence();
        let b = &self.batch.building;
        // Ten full pairs need 30,960 bytes with delimiters. Even at
        // HT20 MCS7, 31,000 bytes take about 3.8 ms before the preamble.
        if b.count != 0
            && (b.count >= limit
                || b.bytes + padded > self.batch.peer_max.min(31_000)
                || sn != (b.ssn + b.count as u16) & 4095)
        {
            self.flush_batch()?;
        }
        if self.batch.building.count == 0 {
            self.finish_data()?;
            // Retiring either kind of transmission can change the rate. Sample
            // after both drains, then keep the bank within its airtime bound.
            let rate = self.tx_rate();
            if rate & 127 < 7 {
                return Ok(false);
            }
            self.batch.building.ssn = sn;
            self.batch.building.rate = rate;
        }
        let p = self.batch.staging();
        let b = &mut self.batch.building;
        let i = b.count;
        // SAFETY: the two aligned pools lie in checked uncached WRAM. The
        // staging index changes only after handing a bank to DMA. No pointer
        // in that chain references the other bank. Each slot is CAP bytes.
        unsafe {
            let dst = addr_of_mut!((*p).payload[i]).cast::<u8>();
            copy_to_uncached(dst, frame);
            let hd = addr_of_mut!((*p).frames[i]);
            hd.write_volatile(TxHd {
                upatterntx: TX_HD_PATTERN,
                datastartptr: dst as u32,
                dataendptr: dst as u32 + frame.len() as u32 - 1,
                frmlen: len as u32,
                macctrlinfo2: if i == 0 { FIRST } else { MIDDLE },
                ..Default::default()
            });
            if i > 0 {
                addr_of_mut!((*p).frames[i - 1].nextmpdudesc_ptr).write_volatile(hd as u32);
            }
        }
        b.lengths[i] = frame.len() as u16;
        b.count += 1;
        b.bytes += padded;
        // When the other bank is on air, leave this bank staged until
        // its completion IRQ. An immediate RX reply can still force a drain.
        if b.count == limit && (self.irqs != Irqs::RxTx || matches!(self.ac1, Ac1::Idle)) {
            self.flush_batch()?;
        }
        Ok(true)
    }

    pub(super) fn flush_batch(&mut self) -> Result<(), Error> {
        if self.batch.building.count == 0 {
            return Ok(());
        }
        let frames = core::mem::take(&mut self.batch.building);
        self.complete_batch()?;
        self.finish_data()?;
        self.wait_idle()?;
        let p = self.batch.staging();
        let rate = frames.rate;
        // SAFETY: staging is CPU-owned until NEW_HEAD. txl_agg_finish
        // links the final MPDU to a BAR, not to the next contention.
        unsafe {
            let first = addr_of_mut!((*p).frames[0]);
            if frames.count == 1 || !matches!(self.batch.agreement, Agreement::Active { .. }) {
                for (i, &len) in frames.lengths[..frames.count].iter().enumerate() {
                    let buf = core::slice::from_raw_parts(
                        addr_of_mut!((*p).payload[i]).cast::<u8>(),
                        usize::from(len),
                    );
                    let is_amsdu =
                        QosHeader::ref_from_prefix(buf).is_ok_and(|(h, _)| h.control.is_amsdu());
                    let kind = if is_amsdu {
                        TxKind::Aggregate
                    } else {
                        TxKind::Single
                    };
                    if i != 0 {
                        self.finish_data()?;
                    }
                    self.ac1 = Ac1::Single(self.start_frame(buf, rate, kind)?);
                }
                return Ok(());
            }
            let bar = addr_of_mut!((*p).bar);
            let last = addr_of_mut!((*p).frames[frames.count - 1]);
            addr_of_mut!((*last).nextmpdudesc_ptr).write_volatile(bar as u32);
            addr_of_mut!((*last).macctrlinfo2).write_volatile(LAST);
            let req =
                block_ack::Request::new(self.bssid, self.mac, SequenceControl::new(frames.ssn));
            let payload = addr_of_mut!((*p).request);
            payload.write_volatile(req);
            let bp = addr_of_mut!((*p).bar_policy);
            bp.write_volatile(TxPolicyTbl {
                upatterntx: TX_POL_PATTERN,
                phycntrlinfo2: 1,
                maccntrlinfo2: 0xffff0000,
                ratecntrlinfo: [0x804, 0, 0, 0],
                powercntrlinfo: [0x1010; 4],
                ..Default::default()
            });
            bar.write_volatile(TxHd {
                upatterntx: TX_HD_PATTERN,
                datastartptr: payload as u32,
                dataendptr: payload as u32 + 19,
                frmlen: 24,
                macctrlinfo1: ACK_BA,
                macctrlinfo2: INTERRUPT | 0x43,
                policyentryaddr: bp as u32,
                ..Default::default()
            });
            let policy = addr_of_mut!((*p).policy);
            policy.write_volatile(self.tx_policy(rate, true));
            let head = addr_of_mut!((*p).head);
            head.write_volatile(TxHd {
                upatterntx: TX_HD_PATTERN,
                nextmpdudesc_ptr: first as u32,
                frmlen: frames.bytes as u32,
                phyctrlinfo: 0x003f0000,
                policyentryaddr: policy as u32,
                macctrlinfo1: 0x2000 | ACK_BA,
                macctrlinfo2: EXTRA,
                ..Default::default()
            });
            self.ac1 = Ac1::Aggregate(Flight {
                pool: p as u32,
                frames,
                start: self.submit_ac1(head as u32),
            });
            self.batch.bank ^= 1;
        }
        Ok(())
    }

    pub(super) fn poll_egress(&mut self, cx: &core::task::Context<'_>) {
        NET_WAKER.register(cx.waker());
        if self.irqs != Irqs::RxTx {
            // Without a TX binding, submit the tail synchronously as before.
            account_tx(self.flush_batch());
            account_tx(self.finish_data());
        }
        self.poll_completion(cx);
        if matches!(self.ac1, Ac1::Idle) && self.batch.building.count != 0 {
            account_tx(self.flush_batch());
            // Arm the new chain's timeout even if no more traffic arrives.
            self.poll_completion(cx);
        }
    }

    fn poll_completion(&mut self, cx: &core::task::Context<'_>) {
        let (terminal, start) = match &self.ac1 {
            Ac1::Idle => return,
            Ac1::Single(tx) => (self.tx_hd_addr, tx.started),
            Ac1::Aggregate(f) => {
                let p = with_exposed_provenance_mut::<Pool>(f.pool as usize);
                (unsafe { addr_of_mut!((*p).bar) } as u32, f.start)
            }
        };
        // The waker was registered before this read. Only inspect the terminal
        // descriptor until the normal completion path takes ownership back.
        let hd = core::ptr::with_exposed_provenance::<TxHd>(terminal as usize);
        let status = unsafe { core::ptr::addr_of!((*hd).statinfo).read_volatile() };
        let elapsed = now_us().wrapping_sub(start);
        if status & TX_STAT_DONE != 0 || elapsed > TX_TIMEOUT_US {
            match self.ac1 {
                Ac1::Aggregate(_) => {
                    account_tx(self.complete_batch());
                }
                Ac1::Single(_) => {
                    account_tx(self.finish_data());
                }
                Ac1::Idle => unreachable!(),
            }
        } else {
            // Only RX-only bindings need a periodic poll. With IRQ 76 the
            // timer guards against a stuck descriptor or missed interrupt.
            let remaining = TX_TIMEOUT_US + 1 - elapsed;
            let delay = if self.irqs == Irqs::RxTx {
                remaining
            } else {
                remaining.min(2_000)
            };
            let ticks = (delay * embassy_time_driver::TICK_HZ).div_ceil(1_000_000);
            embassy_time_driver::schedule_wake(embassy_time_driver::now() + ticks, cx.waker());
        }
    }

    fn missing(&mut self, frames: &Building) -> u16 {
        let mut ba = [0; 512];
        let mut missing = (1u16 << frames.count) - 1;
        // RX2 holds immediate control responses. A descriptor success bit
        // only proves a BA arrived; the peer bitmap decides each MPDU.
        for _ in 0..16 {
            let Some((len, total, _, _, st)) = self.rx2.poll_raw(&mut ba) else {
                break;
            };
            if len != total || st.0 & 0x2200 != 0x2000 {
                continue;
            }
            let frame = &ba[..len.saturating_sub(FCS_LEN)];
            let Ok((header, body)) = block_ack::Header::ref_from_prefix(frame) else {
                continue;
            };
            if header.transmitter != self.bssid {
                continue;
            }
            if header.kind == Kind::BLOCK_ACK_REQ {
                self.block_ack_request(frame);
                continue;
            }
            // Valid immediate response, slot 8, good FCS.
            if header.kind != Kind::BLOCK_ACK || st.0 & 0x03ff8002 != 0x02040002 {
                continue;
            }
            let to_us = header.receiver == self.mac;
            match header.variant() {
                Some(Variant::Compressed)
                    if to_us && header.tid() == 0 && matches!(body.len(), 6 | 10 | 18 | 34) =>
                {
                    frames.ack_bitmap(body, &mut missing)
                }
                Some(Variant::MultiSta) if to_us || header.receiver == BROADCAST => {
                    frames.multi_sta(body, self.batch.aid, &mut missing)
                }
                _ => (),
            }
        }
        missing
    }

    pub(super) fn complete_batch(&mut self) -> Result<(), Error> {
        self.retire_batch(true)
    }

    pub(super) fn retire_batch(&mut self, retry: bool) -> Result<(), Error> {
        let owner = core::mem::take(&mut self.ac1);
        let Ac1::Aggregate(Flight {
            pool,
            frames,
            start,
        }) = owner
        else {
            self.ac1 = owner;
            return Ok(());
        };
        let p = with_exposed_provenance_mut::<Pool>(pool as usize);
        let bar = unsafe { addr_of_mut!((*p).bar) };
        let done = match self.wait_descriptor(bar as u32, start) {
            Ok(done) => done,
            Err(e) => {
                self.batch.agreement = Agreement::Idle;
                return Err(e);
            }
        };
        if !retry {
            return Ok(());
        }
        BATCHES.fetch_add(1, Ordering::Relaxed);
        let missing = if done.acked {
            self.missing(&frames)
        } else {
            (1u16 << frames.count) - 1
        };
        RETRIED.fetch_add(missing.count_ones(), Ordering::Relaxed);
        let ceiling = match self.mode {
            #[cfg(feature = "wifi-he")]
            Mode::He20 { max_mcs, .. } => {
                ba::HE_TX.fetch_add(
                    frames.count as u32 - missing.count_ones(),
                    Ordering::Relaxed,
                );
                max_mcs as u8
            }
            _ => 7,
        };
        // A missing Block Ack is one failed exchange, not ten independent
        // rate samples. Only a received bitmap gives per-MPDU feedback.
        if !done.acked {
            self.rate_control.observe(&done, ceiling);
        }
        for i in 0..frames.count {
            let lost = missing & (1 << i) != 0;
            if done.acked {
                self.rate_control.observe(
                    &Completion {
                        acked: true,
                        retries: u8::from(lost),
                    },
                    ceiling,
                );
            }
            if !lost {
                continue;
            }
            // SAFETY: BAR completion and wait_descriptor's DMA fence return
            // this bank. Lengths are CPU-retained bounds, not DMA input.
            let buf = unsafe {
                core::slice::from_raw_parts_mut(
                    addr_of_mut!((*p).payload[i]).cast::<u8>(),
                    usize::from(frames.lengths[i]),
                )
            };
            buf[1] |= 8;
            let kind = if buf[24] & 128 != 0 {
                TxKind::Aggregate
            } else {
                TxKind::Single
            };
            // Retry just this hole at MCS5, retaining its original PN and SN.
            let tx = self.start_frame(buf, (frames.rate & !127) | 5, kind)?;
            if !self.wait_tx(tx.started)?.acked {
                self.wait_idle()?;
                let last = self.kick(tx.len, true, RATE_HT_MCS0, kind);
                if !self.wait_tx(last.started)?.acked {
                    TX_UNACKED.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        Ok(())
    }
}
