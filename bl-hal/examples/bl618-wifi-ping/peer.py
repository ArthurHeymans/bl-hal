"""Run python3 peer.py BOARD_IP [Mbps] before booting the udp-bench image.

Set UDP_PEER to this host's IPv4 address at build time. Both use UDP 5001.
The board sends for 10 seconds, then receives for 12 seconds. Compare the
UART received_in_order count with the host's offered packet count.
"""

import argparse
import ipaddress
import socket
import struct
import time

SIZE = 1472


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('board', type=ipaddress.IPv4Address)
    parser.add_argument('mbps', type=int, nargs='?', default=20, choices=range(1, 116))
    args = parser.parse_args()
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.bind(('', 5001))
        sock.connect((str(args.board), 5001))
        sock.settimeout(0.25)
        seen = set()
        deadline = time.monotonic() + 60
        while True:
            if time.monotonic() >= deadline:
                raise TimeoutError('No complete board run')
            try:
                if not seen:
                    sock.send(b'start')
                data = sock.recv(SIZE + 1)
            except (TimeoutError, ConnectionRefusedError):
                continue
            if len(data) == SIZE:
                seen.add(struct.unpack_from('!I', data)[0])
            elif len(data) == 8 and seen:
                sent, us = struct.unpack('!II', data)
                break
        received = sum(seq < sent for seq in seen)
        print(f'Board TX: {received}/{sent} packets, {received * SIZE * 8 / us:.3f} Mbps')

        time.sleep(0.2)
        packet = bytearray(SIZE)
        interval = SIZE * 8 / (args.mbps * 1e6)
        start = time.monotonic()
        count = 0
        while time.monotonic() - start < 10:
            struct.pack_into('!I', packet, 0, count)
            sock.send(packet)
            count += 1
            delay = start + count * interval - time.monotonic()
            if delay > 0:
                time.sleep(delay)
        elapsed = time.monotonic() - start
        print(f'Board RX: offered {count} packets in {elapsed:.4f}s. '
              f'Mbps = UART received_in_order * {SIZE * 8 / elapsed / 1e6:.8f}')


if __name__ == '__main__':
    main()
