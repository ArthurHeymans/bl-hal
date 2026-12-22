#![no_std]
#![no_main]

use core::fmt::Write as _;

use bl_hal::bind_interrupts;
use bl_hal::ble::{AddrType, AdvChannels, AdvPacket, BdAddr, LLID_START};
use bl_hal::efuse;
use bl_hal::peripherals;
use bl_hal::uart::{self, Config as UartConfig, Uart};
use embassy_executor::Executor;
use embassy_time::{Duration, Timer};
use embedded_io_async::Write as _;
use heapless::String;
use panic_halt as _;
use static_cell::StaticCell;

bind_interrupts!(struct Irqs {
    UART0 => uart::InterruptHandler<peripherals::UART0>;
});

static EXECUTOR: StaticCell<Executor> = StaticCell::new();

/// Minimal ATT/GATT server responder for L2CAP CID 0x0004.
/// Exposes:
/// - Handle 0x0001..0x0003: Generic Access Service (0x1800), Device Name (0x2A00) = "BL618-BLE"
/// - Handle 0x0004..0x0006: Custom Service (0xFFF0), Characteristic (0xFFF1) = "Hello BL618 Rust"
fn handle_att_request(att: &[u8], out: &mut [u8; 32]) -> usize {
    let Some(&op) = att.first() else { return 0 };
    match op {
        // ATT_EXCHANGE_MTU_REQ -> ATT_EXCHANGE_MTU_RSP (MTU = 23)
        0x02 => {
            out[0] = 0x03;
            out[1] = 23;
            out[2] = 0;
            3
        }
        // ATT_READ_BY_GROUP_TYPE_REQ (Primary Services 0x2800, 16-bit UUID = 7 bytes)
        0x10 if att.len() == 7 => {
            let start = u16::from_le_bytes([att[1], att[2]]);
            let end = u16::from_le_bytes([att[3], att[4]]);
            let uuid = u16::from_le_bytes([att[5], att[6]]);
            if uuid != 0x2800 || start == 0 || start > end {
                return att_error(op, start, 0x0A, out);
            }
            let mut pos = 2usize;
            out[0] = 0x11;
            out[1] = 6;
            if start <= 1 && end >= 1 {
                out[pos..pos + 2].copy_from_slice(&1u16.to_le_bytes());
                out[pos + 2..pos + 4].copy_from_slice(&3u16.to_le_bytes());
                out[pos + 4..pos + 6].copy_from_slice(&0x1800u16.to_le_bytes());
                pos += 6;
            }
            if start <= 4 && end >= 4 {
                out[pos..pos + 2].copy_from_slice(&4u16.to_le_bytes());
                out[pos + 2..pos + 4].copy_from_slice(&6u16.to_le_bytes());
                out[pos + 4..pos + 6].copy_from_slice(&0xFFF0u16.to_le_bytes());
                pos += 6;
            }
            if pos > 2 {
                pos
            } else {
                att_error(op, start, 0x0A, out)
            }
        }
        // ATT_READ_BY_TYPE_REQ (Characteristics 0x2803 or Device Name 0x2A00, 16-bit UUID)
        0x08 if att.len() == 7 => {
            let start = u16::from_le_bytes([att[1], att[2]]);
            let end = u16::from_le_bytes([att[3], att[4]]);
            let uuid = u16::from_le_bytes([att[5], att[6]]);
            if uuid == 0x2803 && start <= 2 && end >= 2 {
                // Handle 2: Read(0x02), val_handle=3, UUID=0x2A00
                out[0] = 0x09;
                out[1] = 7;
                out[2..4].copy_from_slice(&2u16.to_le_bytes());
                out[4] = 0x02;
                out[5..7].copy_from_slice(&3u16.to_le_bytes());
                out[7..9].copy_from_slice(&0x2A00u16.to_le_bytes());
                9
            } else if uuid == 0x2803 && start <= 5 && end >= 5 {
                // Handle 5: Read(0x02), val_handle=6, UUID=0xFFF1
                out[0] = 0x09;
                out[1] = 7;
                out[2..4].copy_from_slice(&5u16.to_le_bytes());
                out[4] = 0x02;
                out[5..7].copy_from_slice(&6u16.to_le_bytes());
                out[7..9].copy_from_slice(&0xFFF1u16.to_le_bytes());
                9
            } else if uuid == 0x2A00 && start <= 3 && end >= 3 {
                let name = b"BL618-BLE";
                out[0] = 0x09;
                out[1] = (2 + name.len()) as u8;
                out[2..4].copy_from_slice(&3u16.to_le_bytes());
                out[4..4 + name.len()].copy_from_slice(name);
                4 + name.len()
            } else {
                att_error(op, start, 0x0A, out)
            }
        }
        // ATT_READ_REQ
        0x0A if att.len() >= 3 => {
            let handle = u16::from_le_bytes([att[1], att[2]]);
            let val: &[u8] = match handle {
                3 => b"BL618-BLE",
                6 => b"Hello BL618 Rust",
                _ => return att_error(op, handle, 0x01, out),
            };
            out[0] = 0x0B;
            out[1..1 + val.len()].copy_from_slice(val);
            1 + val.len()
        }
        // ATT_FIND_INFORMATION_REQ -> Attribute Not Found (no CCCD descriptors)
        0x04 if att.len() >= 3 => {
            let start = u16::from_le_bytes([att[1], att[2]]);
            att_error(op, start, 0x0A, out)
        }
        _ => att_error(op, 0, 0x06, out),
    }
}

fn att_error(req_op: u8, handle: u16, code: u8, out: &mut [u8; 32]) -> usize {
    out[0] = 0x01;
    out[1] = req_op;
    out[2..4].copy_from_slice(&handle.to_le_bytes());
    out[4] = code;
    5
}

#[embassy_executor::task]
async fn ble_demo_task(p: bl_hal::Peripherals) {
    let mut console = Uart::new(
        p.UART0,
        p.P21,
        p.UART_MUX9,
        p.P22,
        p.UART_MUX10,
        Irqs,
        UartConfig::default(),
    )
    .unwrap();

    let mut line = String::<160>::new();
    let _ = writeln!(line, "=== bl-hal BL618 BLE 5.x Peripheral Demo ===\r");
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    let efuse = efuse::Efuse::new(p.EFUSE);
    let mac = efuse
        .mac_address()
        .unwrap_or([0x7C, 0x3E, 0x82, 0x61, 0x80, 0x01]);
    let bd_addr = BdAddr::from_be_mac(mac);
    let pkg = efuse.device_info().package;

    let wb = bl_hal::wb::Wb::new(p.WB)
        .em32()
        .initialize(pkg)
        .expect("WB init failed");
    let (mut ble, _reunion) = wb.into_ble(bd_addr).expect("BLE init failed");
    let cal = ble.cal_summary();
    line.clear();
    let _ = writeln!(
        line,
        "BLE init OK: BD_ADDR={:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X} cal=({},{})\r",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5], cal.vco_freq_lo, cal.vco_freq_hi
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    // Quick passive scan (5 x 200 ms = 1 s) to verify RX + RSSI.
    let mut samples: heapless::Vec<AdvPacket, 4> = heapless::Vec::new();
    let mut scan_ok = 0u32;
    for _ in 0..5u32 {
        if let Ok(st) = ble.scan_passive(200, |pkt| {
            if !samples.is_full() && !samples.iter().any(|s| s.addr == pkt.addr) {
                let _ = samples.push(*pkt);
            }
        }) {
            scan_ok += st.packets_ok;
        }
    }
    line.clear();
    let _ = writeln!(line, "[SCAN] 1s: ok={scan_ok} unique={}\r", samples.len());
    let _ = console.write_all(line.as_bytes()).await;
    for pkt in &samples {
        let be = pkt.addr.to_be_bytes();
        line.clear();
        let _ = writeln!(
            line,
            "  [RX] {:?} {:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X} rssi={}dBm len={}\r",
            pkt.pdu_type, be[0], be[1], be[2], be[3], be[4], be[5], pkt.rssi_dbm, pkt.data_len
        );
        let _ = console.write_all(line.as_bytes()).await;
    }
    let _ = console.flush().await;

    // Connectable ADV_IND advertising ("BL618-BLE") waiting for CONNECT_IND.
    let adv_data: [u8; 14] = [
        0x02, 0x01, 0x06, 0x0A, 0x09, b'B', b'L', b'6', b'1', b'8', b'-', b'B', b'L', b'E',
    ];
    let scan_rsp: [u8; 4] = [0x03, 0x03, 0xF0, 0xFF]; // Complete List of 16-bit UUIDs: 0xFFF0

    line.clear();
    let _ = writeln!(
        line,
        "[ADV] connectable ADV_IND started (BL618-BLE, 0xFFF0)...\r"
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    loop {
        let req = match ble.advertise_connectable_once(
            AddrType::Public,
            &adv_data,
            &scan_rsp,
            AdvChannels::ALL,
        ) {
            Ok(Some(r)) => r,
            Ok(None) => {
                Timer::after(Duration::from_millis(20)).await;
                continue;
            }
            Err(_) => {
                Timer::after(Duration::from_millis(20)).await;
                continue;
            }
        };

        // Enter the connection immediately without blocking on UART TX so we never miss
        // event 0 when transmitWindowOffset is small (<= 5).
        let mut conn = ble.accept_connection(&req);
        let mut events = 0u32;
        let mut synced_events = 0u32;
        let mut att_reqs = 0u32;
        loop {
            let mut pending_rsp: Option<([u8; 32], usize)> = None;
            let res = conn.poll_event(|llid, payload| {
                if llid == LLID_START && payload.len() >= 4 {
                    let l2_len = u16::from_le_bytes([payload[0], payload[1]]) as usize;
                    let cid = u16::from_le_bytes([payload[2], payload[3]]);
                    if cid == 0x0004 && payload.len() >= 4 + l2_len {
                        att_reqs += 1;
                        let mut out = [0u8; 32];
                        let n = handle_att_request(&payload[4..4 + l2_len], &mut out);
                        if n > 0 {
                            pending_rsp = Some((out, n));
                        }
                    }
                }
            });
            if let Some((out, n)) = pending_rsp {
                let _ = conn.send_l2cap(0x0004, &out[..n]);
            }
            match res {
                Ok(st) => {
                    events += 1;
                    if st.synced {
                        synced_events += 1;
                    }
                    if st.terminated {
                        break;
                    }
                }
                Err(_) => break,
            }
        }

        let peer = req.init_addr.to_be_bytes();
        line.clear();
        let _ = writeln!(
            line,
            "[CONN] {:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X} aa={:#010x} intv={} hop={} csa2={} -> events={events} synced={synced_events} att_reqs={att_reqs}\r",
            peer[0],
            peer[1],
            peer[2],
            peer[3],
            peer[4],
            peer[5],
            req.access_addr,
            req.interval,
            req.hop,
            req.ch_sel_2
        );
        let _ = console.write_all(line.as_bytes()).await;
        let _ = console.flush().await;
    }
}

#[riscv_rt::entry]
fn main() -> ! {
    let p = bl_hal::init(bl_hal::Config::default());
    EXECUTOR.init(Executor::new()).run(|spawner| {
        spawner.spawn(ble_demo_task(p).unwrap());
    });
}
