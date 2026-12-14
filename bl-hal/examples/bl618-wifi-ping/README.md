# BL616/BL618 Embassy Wi-Fi station

The example scans for `WIFI_SSID`, joins the strongest match, and runs an
`embassy-net` stack with DHCPv4 and ICMP echo. Set `WIFI_PASSWORD` for WPA2-PSK.
An empty password selects an open network. The build embeds these settings in
the firmware. Keep the ELF, binary and Cargo build directory private.

For repeatable tests on a multi-AP network, set `WIFI_BSSID` to the selected
radio's twelve hex digits without separators, for example `020000000001`.
The station checks SSID and security mode as well. If the selected radio is
absent it retries discovery rather than switching to another AP. Unset
`WIFI_BSSID` for the strongest matching AP. UART reports the selected BSSID,
channel and RSSI. Compare results on the same radio, not just the same SSID.

## Check UDP delivery and TCP echo

Build from this directory with `WIFI_SSID` and `WIFI_PASSWORD` already in the
environment. Set `UDP_PEER` to the wired test host's IPv4 address. Use the
board's DHCP reservation or the address reported on UART for `BOARD_IP`.

```sh
cargo build --release --features udp-bench,tcp-echo
python3 peer.py "$BOARD_IP" 22
```

Start the peer before loading the image through the RAM loader. UDP uses port
5001. The board sends 1472-byte datagrams for ten seconds. The peer reports
unique delivered packets and throughput. It then offers 22 Mbps for ten
seconds. Multiply the UART `received_in_order` count by the factor printed by
the peer to get delivered Mbps. The count excludes duplicates and packets
arriving behind the highest sequence number seen. Report loss as well as
throughput. The two directions run separately.

After the UART prints the UDP result, check the same image without rebooting:

```sh
python3 echo.py "$BOARD_IP"
ping -c 3 -s 1472 "$BOARD_IP"
```

The optional TCP service listens on port 5002 on the local network. Use it
only on a trusted test LAN. The peer sends and verifies random bytes on four
successive connections, including a 4 MiB full-duplex transfer. The rate is
bytes echoed once divided by wall time, not the sum of both directions.
Build with just `tcp-echo` to skip UDP, or omit both features for ping only.

To measure one-way TCP, enable `tcp-bench`. After DHCP and any UDP run,
run `python3 stream.py "$BOARD_IP"`. The listener on port 5003 verifies
8 MiB of numbered blocks before returning them. The host times upload until
the first response byte and download until EOF. This includes turnaround in
the upload time. Use only on a trusted LAN. The benchmark reuses the UDP
benchmark's memory after its socket closes.

With both TCP features enabled, run `python3 stream.py "$BOARD_IP" --mixed`
to verify ten upload/download connections alongside 120 echo connections.
The client does not retry refused connections. A second listener on port
5003 accepts a new SYN while the primary waits for its last FIN ACK. The
spare has 4 KiB per direction, so a connection that uses it can be slower.
With both services enabled, each echo socket uses 10 KiB per direction
instead of 16 KiB. Measure throughput without `--mixed`.

To check for intermittent TCP stalls, run:

```sh
python3 stream.py "$BOARD_IP" --repeat 15 --max-gap-ms 100
```

This measures the longest interval between successful host reads after the
first download byte. It excludes connection setup, upload and EOF. Host
scheduling and the wired path can contribute to the interval. The command
reports every transfer before checking the limit.

On Linux, add `--trace` to sample `TCP_INFO` during waits of at least 50 ms.
The host prints the local port, received byte offset, time since the last
successful read, and kernel counters. `data_in` and `ooo` count incoming data
segments and out-of-order packets. If both increase during a read gap, data
is reaching the host out of order. Unchanged counters alone cannot distinguish
a sender pause from a path outage. `rcv_wnd` is the local receive window in
bytes. Older kernels omit some counters. Trace mode also logs waits for EOF.

Build with `profile,he,tcp-bench` and keep UART open through the stream test.
Both listeners queue the longest write or final flush wait after each
transfer. A separate UART task prints the sample so logging cannot delay
reopening the socket. Match `port` to the host port and use `capacity` to
distinguish the primary and spare send buffers. `submitted - queued` estimates the
acknowledged offset at the start of the wait. `batches`, `retries`, `rx`,
`idle` and `irq` are differences in the device-wide aggregate, MPDU retry,
authenticated RX, idle entry and IRQ counters across the wait. They include
other traffic. A blocked write is not necessarily the host's longest read
gap. If the two-entry report queue fills, diagnostics drop rather than
blocking the network. Compare with profiling off
before attributing any change in throughput to the driver.

## Association recovery and short idle periods

The example retains the selected AP and credentials in the application, not
in the HAL. `with_recovery` checks the link every three seconds. If no beacon
or valid data arrived, the driver probes with a Null Data frame. On link loss
it reports `Down` to Embassy, discards pending frames, then calls `Reassociate`
with exponential backoff from one to 32 seconds. The first attempt uses the
last known AP and channel. After a failure the example rescans channels 1 to
13, yielding between 150 ms dwells. A pinned BSSID can move channels but
cannot be replaced by another AP. Unpinned stations choose the strongest
match. Every WPA2 attempt obtains a fresh nonce. Each dwell and join runs
synchronously on the network task. TCP sessions do not survive link loss.

`power-save` opts into `WifiNetDriver::with_idle_power_save`. After one
second without local TX or unicast RX the station requests AP buffering and
idles NXMAC for 20 ms. The timer or outgoing traffic wakes it. The station
stays awake for at least 100 ms between waits. With `tcp-bench` disabled,
UART prints the cumulative idle count every five seconds. Test with spaced
pings and TCP echo after DHCP. The count proves entry into MAC idle, not
energy savings. The driver requires a fresh TIM and at least 45 ms until
the estimated next DTIM, including a 25 ms wake margin. A DTIM indicating
buffered group traffic keeps the MAC awake until a new beacon. RF clocks stay
on. Scheduling delays or a missed beacon can still cause multicast loss.

## HT20 and Wi-Fi 6

Add `ht` for 802.11n or `he` for 802.11ax. Both are opt-in. For example:

```sh
cargo build --release --features he,amsdu,udp-bench,tcp-echo
python3 peer.py "$BOARD_IP" 70
```

For a 90 Mbps delivery check, build with `--all-features` and offer 91 Mbps
with `peer.py`. Check delivered rates and loss in both directions. Run
`echo.py`, `stream.py` and full-size pings on the same boot. The peer requests
a 4 MiB receive buffer. Linux reports its effective size and, when available,
the UDP socket's drop count. Drops remain in the measured loss. Repeat on three
cold boots of the same binary. A run with no RX Block Ack agreement counts
as a failed run, even if a subsequent boot succeeds.

`profile` enables `udp-bench` and measures E907 cycles spent polling the
Embassy network runner. Divide `Runner cycles tx` by `sent` and `rx` by
`received_in_order` to compare work per datagram. The measurements include
interrupts and synchronous waits inside the runner, but exclude time in the
socket task or asleep. RX includes the short end records and the 12-second
receive window. The 32-bit cycle totals wrap after 13.42 seconds of active
work at 320 MHz. They are not a measure of whole-system CPU utilization.

On WPA2, `he` requests a single spatial stream on a 20 MHz channel. Check
`PHY He20` on UART. The driver falls back to HT20 or legacy if the association
response lacks compatible capabilities. Without either feature the example
uses 54 Mbps OFDM. HT and HE start at MCS7. The driver uses hardware retry
counts to lower the rate under sustained loss and probe upward after a clean
32-frame interval. The ceiling is MCS7 for HT and MCS7 or MCS9 for HE,
depending on the AP receive map. `max_mcs` is that ceiling, not a measurement
of the instantaneous PHY rate.

HT/HE WPA2 installs the pairwise CCMP key in NXMAC peer slot 8. The radio
checks each unicast MIC and encrypts the outgoing MPDUs. The driver checks
RX status, key slot and packet numbers. Group frames and legacy links still
use the host CCMP implementation. The startup SEC_ENG timing is a self-check,
not a measurement of HE unicast encryption.

The station requests an immediate TX Block Ack agreement for TID 0. With
an agreement, Embassy can collect up to ten MPDUs per transmission, subject
to the peer's window and byte limit. Two WRAM banks allow the CPU to prepare
data while the other bank transmits. The example binds `MAC_INT_TX_TRIGGER`
to `wifi::InterruptHandler` and calls `with_tx_irq` for HT and HE. This lets
the runner yield when both banks are occupied. Drivers with only the `WIFI`
binding still use a timer to check for completion.
The Block Ack bitmap determines which MPDUs to retry. The driver preserves
the sequence and packet numbers on retry. Only Embassy egress batches data;
`send_ethernet` still waits for the ACK for that specific frame.

`amsdu` enables pairing two bulk UDP datagrams to the same MAC in
one QoS frame. Use `with_tx_storage` with a `TxStorage` in `ConstStaticCell`
for this option. It costs about 4.5 KiB of cached RAM. Pairing is disabled
when the Block Ack agreement disallows it. The station cannot join a network
that requires SPP A-MSDU.

The HAL features are `wifi-ht` and `wifi-he`. Call `with_rx_window` before
association with an `RxStorage` in `ConstStaticCell`. This reserves about 43 KiB
of cached RAM for 24 frames on best-effort TID 0 and four frames on one
secondary TID. Setup requests that arrive during the WPA2 handshake wait for
installation of the pairwise key. The example places these windows in
`.wifi_bss` in cached WRAM. Startup clears this section before enabling caches.
The DMA ring uses a separate uncached region. HT and HE use a 38 KiB data ring
and advertise 64 KiB RX aggregates. The driver declines additional agreements.
It releases frames in sequence order and skips unresolved gaps after 50 ms.
`embassy-net` schedules the wakeup. Direct polling users must keep polling
during gaps.

The linker describes 160 KiB of physical WRAM. The boot configuration can
reserve part of it as exchange memory. `profile` prints `GLB SRAM_CFG3 EM_SEL`:
`0x0`, `0x3` and `0xf` leave 160, 128 and 96 KiB respectively. This Wi-Fi-only
example switches `EM_SEL` to `0x0` at startup before `Wifi::new`, giving it all
160 KiB of WRAM. The all-feature example uses 43,712 bytes of `.wifi_bss` and
110,240 bytes of `.wifi_ram`. Check these sections with `llvm-size -A` before
growing either buffer. The example linker script checks the 160 KiB budget.
`Wifi::new` also checks the active partition and returns `InvalidDmaMemory` if
the complete DMA allocation does not fit. Applications sharing WRAM with
another radio can keep the default 128 KiB partition and place `RxStorage` in
OCRAM. Keep the partition fixed while Wi-Fi is active.

The UDP run logs cumulative counters since boot:

- `TX A-MPDU batches` counts completed aggregate transmissions. `retried`
  counts MPDUs missing from the Block Ack, not UDP datagrams. `prefix` counts
  sequence numbers preceding a bitmap whose start falls inside the batch.
  A missing prefix is retried, not treated as an implicit acknowledgement.
  `errors` counts failed asynchronous TX operations. `unacked` counts unicast
  MPDUs still unacknowledged after the final retry.
- `near_full` samples the RX data ring with less than one full frame of
  headroom, not hardware overflows. `resyncs` counts invalid ring positions
  and descriptor markers on either ring. `reorder_full` counts failed slot
  allocations. `skipped` counts missing sequence positions skipped during
  reordering, not necessarily lost IP packets.
- `RX setup` counts requests, expired pre-key proposals, declines, responses
  without an ACK and BARs for unknown windows since the last peer registration.
  `tids` is the mask of installed TIDs, not a count. Record the selected BSSID
  and this line together before classifying a zero-agreement run.
- `accepted` counts installed receive Block Ack agreements, not active TIDs.
  If it stays zero, report the run separately: the AP may send singletons.
- `released` counts delivered MSDUs from those windows. `buffered` counts
  arrivals ahead of the expected sequence, `recovered` arrivals that filled
  a gap with later packets waiting.
- `he_rx` counts authenticated unicast traffic with an HE receive vector.
  `he_tx` counts successful transmissions under the HE policy, not an
  independent over-the-air TX rate measurement.
- `ccmp_fail` includes replay rejects and is not a UDP loss count. Use the
  peer sequence counts for delivered throughput.

The TCP example keeps a second listener ready while the previous connection
closes. Reopening a TCP socket does not reconnect a lost Wi-Fi association.
This is a WPA2 station, not an access point or WPA3 supplicant. HE support
covers single-user traffic, not trigger-based uplink.
