"""Check TCP echo integrity and reconnects: python3 echo.py BOARD_IP."""

import argparse
import ipaddress
import os
import socket
import time
from concurrent.futures import ThreadPoolExecutor


def send(sock, payload):
    sock.sendall(payload)
    sock.shutdown(socket.SHUT_WR)


def check(board, size):
    payload = os.urandom(size)
    with socket.create_connection((str(board), 5002), timeout=10) as sock:
        start = time.monotonic()
        # Read while sending so the board can use bounded socket buffers.
        with ThreadPoolExecutor(max_workers=1) as pool:
            sender = pool.submit(send, sock, payload)
            offset = 0
            while chunk := sock.recv(65536):
                if chunk != payload[offset:offset + len(chunk)]:
                    raise ValueError(f'echo mismatch at chunk starting at {offset}')
                offset += len(chunk)
            sender.result()
        if offset != size:
            raise ValueError(f'truncated echo: {offset}/{size}')
        elapsed = time.monotonic() - start
        print(f'{size} bytes verified in {elapsed:.3f}s, {8 * size / elapsed / 1e6:.3f} Mbps each way')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('board', type=ipaddress.IPv4Address)
    args = parser.parse_args()
    for size in (1, 4097, 4 * 1024 * 1024, 1472):
        check(args.board, size)
