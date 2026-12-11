# BL616/BL618 Embassy Wi-Fi station

The example scans for `WIFI_SSID`, joins the strongest match, and runs an
`embassy-net` stack with DHCPv4 and ICMP echo. Set `WIFI_PASSWORD` for WPA2-PSK.
An empty password selects an open network. The build embeds these settings in
the firmware. Keep the ELF, binary and Cargo build directory private.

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

## HT20 and Wi-Fi 6

Add `ht` for 802.11n or `he` for 802.11ax. Both are opt-in. For example:

```sh
cargo build --release --features he,amsdu,udp-bench,tcp-echo
python3 peer.py "$BOARD_IP" 32
```

On WPA2, `he` requests a single spatial stream on a 20 MHz channel. Check
`PHY He20` on UART. The driver falls back to HT20 or legacy if the association
response lacks compatible capabilities. Without either feature the example
uses 54 Mbps OFDM. HT and HE start at MCS7. The driver uses hardware retry
counts to lower the rate under sustained loss and probe upward after a clean
32-frame interval. The ceiling is MCS7 for HT and MCS7 or MCS9 for HE,
depending on the AP receive map. `max_mcs` is that ceiling, not a measurement
of the instantaneous PHY rate.

`amsdu` enables the optional two-packet TX path. Call `with_tx_storage` with
a `TxStorage` in `ConstStaticCell` to use it from another Embassy application.
It uses about 7.5 KiB of cached RAM. Two bulk unicast IP packets to the same
MAC can share one encrypted QoS frame and one ACK. An odd tail is sent at
the end of the Embassy egress poll. The software retry uses HT MCS0 for a
pair and 6 Mbps OFDM for a singleton. This is A-MSDU, not TX A-MPDU: no
transmit Block Ack agreement or per-subframe retransmission is involved.
The station cannot join a network that requires SPP A-MSDU.

The HAL features are `wifi-ht` and `wifi-he`. Call `with_rx_window` before
association with an `RxStorage` in `ConstStaticCell`. This reserves 24 KiB
of cached RAM for two eight-frame receive windows, one for TID 0 and one
for another TID. The driver declines additional agreements. It releases
frames in sequence order and skips unresolved gaps after 50 ms. `embassy-net`
schedules the wakeup. Direct polling users must keep polling during gaps.

The UDP run logs cumulative counters since boot:

- `accepted` counts installed receive Block Ack agreements, not active TIDs.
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
covers single-user traffic, not trigger-based uplink or TX A-MPDU.
