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

## Scope

The example selects legacy 54 Mbps OFDM for data with a 6 Mbps retry. It does
not negotiate HT, HE or Block Ack. `WifiNetDriver` owns the station while the
Embassy runner is active. Reopening a TCP socket does not reconnect a lost
Wi-Fi association. The example is not an access point or a WPA3 supplicant.
