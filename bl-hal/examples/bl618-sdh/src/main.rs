#![no_std]
#![no_main]

use core::fmt::Write as _;

use bl_hal::bind_interrupts;
use bl_hal::peripherals;
use bl_hal::sdh::{self, Sdh};
use bl_hal::uart::{self, Config as UartConfig, Uart};
use embassy_executor::Executor;
use embassy_time::{Duration, with_timeout};
use embedded_io_async::Write as _;
use heapless::String;
use panic_halt as _;
use static_cell::StaticCell;

bind_interrupts!(struct Irqs {
    UART0 => uart::InterruptHandler<peripherals::UART0>;
    SDH => sdh::InterruptHandler;
});

static EXECUTOR: StaticCell<Executor> = StaticCell::new();

#[embassy_executor::task]
async fn sdh_task(p: bl_hal::Peripherals) {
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

    let mut line: String<192> = String::new();
    let _ = writeln!(
        line,
        "=== bl-hal BL616/BL618 SDH (SDHCI) selftest ===\r\n\
         Pins: P12=CLK P13=CMD P11=D0 P10=D1 P15=D2 P14=D3\r"
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    let mut sdh = Sdh::new_4bit(
        p.SDH,
        p.P12,
        p.P13,
        p.P11,
        p.P10,
        p.P15,
        p.P14,
        Irqs,
        sdh::Config::default(),
    )
    .unwrap();

    line.clear();
    let _ = writeln!(
        line,
        "[1] SDH controller init (init_clk={}Hz present_state={:#010x}): PASS\r",
        sdh.clock_hz(),
        sdh.present_state_raw()
    );
    let _ = console.write_all(line.as_bytes()).await;
    let _ = console.flush().await;

    match with_timeout(Duration::from_secs(2), sdh.init_card()).await {
        Ok(Ok(card)) => {
            line.clear();
            let _ = writeln!(
                line,
                "[2] SD card init (rca={:#06x} sdhc={} blocks={} ({} MiB) 4bit={} clk={}Hz): PASS\r",
                card.rca,
                card.high_capacity,
                card.block_count,
                card.capacity_bytes() / (1024 * 1024),
                card.bus_width_4,
                sdh.clock_hz()
            );
            let _ = console.write_all(line.as_bytes()).await;
            let _ = console.flush().await;

            let mut sec0 = [0u8; 512];
            let t0 = embassy_time::Instant::now();
            let rd =
                with_timeout(Duration::from_secs(1), sdh.read_block(&card, 0, &mut sec0)).await;
            let dt_us = t0.elapsed().as_micros();
            let mbr_sig = u16::from_le_bytes([sec0[510], sec0[511]]);
            line.clear();
            let _ = writeln!(
                line,
                "[3] Read LBA 0 (res={:?} dt={}us sig={:#06x} head={:02x?}): {}\r",
                rd,
                dt_us,
                mbr_sig,
                &sec0[..8],
                if matches!(rd, Ok(Ok(()))) {
                    "PASS"
                } else {
                    "FAIL"
                }
            );
            let _ = console.write_all(line.as_bytes()).await;
            let _ = console.flush().await;

            // Multi-block CMD18 + Auto-CMD12 read (8 sectors = 4 KiB) and compare sector 0.
            let mut multi = [[0u8; 512]; 8];
            let t1 = embassy_time::Instant::now();
            let rd_m = with_timeout(
                Duration::from_secs(1),
                sdh.read_blocks(&card, 0, &mut multi),
            )
            .await;
            let dt_m_us = t1.elapsed().as_micros();
            let match0 = multi[0] == sec0;
            line.clear();
            let _ = writeln!(
                line,
                "[4] Multi-block read 8x512B (res={:?} dt={}us match_lba0={}): {}\r",
                rd_m,
                dt_m_us,
                match0,
                if matches!(rd_m, Ok(Ok(()))) && match0 {
                    "PASS"
                } else {
                    "FAIL"
                }
            );
            let _ = console.write_all(line.as_bytes()).await;
            let _ = console.flush().await;

            if card.is_write_protected() {
                let pat = [0xA5u8; 512];
                let wp_res = sdh.write_block(&card, 2000, &pat).await;
                line.clear();
                let _ = writeln!(
                    line,
                    "[5] Card CSD write-protect set (csd0={:#010x} wr={:?}): {}\r",
                    card.csd[0],
                    wp_res,
                    if matches!(wp_res, Err(sdh::Error::WriteProtected)) {
                        "PASS"
                    } else {
                        "FAIL"
                    }
                );
                let _ = console.write_all(line.as_bytes()).await;
                let _ = console.flush().await;
            } else {
                // Single-block CMD24 write + readback + restore on scratch LBA 2000.
                let test_lba = 2000u32;
                let mut orig1 = [0u8; 512];
                let bak1 = with_timeout(
                    Duration::from_secs(1),
                    sdh.read_block(&card, test_lba, &mut orig1),
                )
                .await;
                let mut pat1 = [0u8; 512];
                for (i, b) in pat1.iter_mut().enumerate() {
                    *b = ((i as u8).wrapping_mul(37)) ^ 0xA5;
                }
                let t2 = embassy_time::Instant::now();
                let (wr1, rd1, match1, rest1) = if matches!(bak1, Ok(Ok(()))) {
                    let wr1 = with_timeout(
                        Duration::from_secs(1),
                        sdh.write_block(&card, test_lba, &pat1),
                    )
                    .await;
                    let mut rb1 = [0u8; 512];
                    let rd1 = with_timeout(
                        Duration::from_secs(1),
                        sdh.read_block(&card, test_lba, &mut rb1),
                    )
                    .await;
                    let rest1 = with_timeout(
                        Duration::from_secs(1),
                        sdh.write_block(&card, test_lba, &orig1),
                    )
                    .await;
                    (wr1, rd1, rb1 == pat1, rest1)
                } else {
                    (
                        Ok(Err(sdh::Error::DataError)),
                        Ok(Err(sdh::Error::DataError)),
                        false,
                        Ok(Err(sdh::Error::DataError)),
                    )
                };
                let wr1_us = t2.elapsed().as_micros();
                line.clear();
                let _ = writeln!(
                    line,
                    "[5] Write+verify 1x512B @ LBA {} (wr={:?}/{}us rd={:?} match={} rest={:?}): {}\r",
                    test_lba,
                    wr1,
                    wr1_us,
                    rd1,
                    match1,
                    rest1,
                    if matches!(wr1, Ok(Ok(())))
                        && matches!(rd1, Ok(Ok(())))
                        && matches!(rest1, Ok(Ok(())))
                        && match1
                    {
                        "PASS"
                    } else {
                        "FAIL"
                    }
                );
                let _ = console.write_all(line.as_bytes()).await;
                let _ = console.flush().await;

                // Multi-block CMD25 + Auto-CMD12 write (4x512B) + readback + restore.
                let multi_lba = test_lba + 4;
                let mut orig4 = [[0u8; 512]; 4];
                let bak4 = with_timeout(
                    Duration::from_secs(1),
                    sdh.read_blocks(&card, multi_lba, &mut orig4),
                )
                .await;
                let mut pat4 = [[0u8; 512]; 4];
                for (blk_i, blk) in pat4.iter_mut().enumerate() {
                    for (i, b) in blk.iter_mut().enumerate() {
                        *b = ((i as u8).wrapping_mul(13)).wrapping_add((blk_i as u8) * 53) ^ 0x5A;
                    }
                }
                let t3 = embassy_time::Instant::now();
                let (wr4, rd4, match4, rest4) = if matches!(bak4, Ok(Ok(()))) {
                    let wr4 = with_timeout(
                        Duration::from_secs(1),
                        sdh.write_blocks(&card, multi_lba, &pat4),
                    )
                    .await;
                    let mut rb4 = [[0u8; 512]; 4];
                    let rd4 = with_timeout(
                        Duration::from_secs(1),
                        sdh.read_blocks(&card, multi_lba, &mut rb4),
                    )
                    .await;
                    let rest4 = with_timeout(
                        Duration::from_secs(1),
                        sdh.write_blocks(&card, multi_lba, &orig4),
                    )
                    .await;
                    (wr4, rd4, rb4 == pat4, rest4)
                } else {
                    (
                        Ok(Err(sdh::Error::DataError)),
                        Ok(Err(sdh::Error::DataError)),
                        false,
                        Ok(Err(sdh::Error::DataError)),
                    )
                };
                let wr4_us = t3.elapsed().as_micros();
                line.clear();
                let _ = writeln!(
                    line,
                    "[6] Multi-block write+verify 4x512B @ LBA {} (wr={:?}/{}us rd={:?} match={} rest={:?}): {}\r",
                    multi_lba,
                    wr4,
                    wr4_us,
                    rd4,
                    match4,
                    rest4,
                    if matches!(wr4, Ok(Ok(())))
                        && matches!(rd4, Ok(Ok(())))
                        && matches!(rest4, Ok(Ok(())))
                        && match4
                    {
                        "PASS"
                    } else {
                        "FAIL"
                    }
                );
                let _ = console.write_all(line.as_bytes()).await;
                let _ = console.flush().await;
            }
        }
        other => {
            line.clear();
            let _ = writeln!(
                line,
                "[2] SD card init: {:?} (expected CmdTimeout if no SD card wired)\r",
                other
            );
            let _ = console.write_all(line.as_bytes()).await;
            let _ = console.flush().await;
        }
    }

    let _ = console
        .write_all(b"=== sdh selftest complete ===\r\n")
        .await;
    let _ = console.flush().await;
}

#[riscv_rt::entry]
fn main() -> ! {
    let p = bl_hal::init(bl_hal::Config::default());
    let executor = EXECUTOR.init(Executor::new());
    executor.run(|spawner| {
        spawner.spawn(sdh_task(p).unwrap());
    });
}
