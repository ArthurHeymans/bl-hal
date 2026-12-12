"""Measure TCP upload and download separately: python3 stream.py BOARD_IP."""

import argparse
import ipaddress
import socket
import time


def check(board):
    payload = b''.join(i.to_bytes(4, 'big') + b'Z' * 1020 for i in range(8192))
    with socket.create_connection((str(board), 5003), timeout=15) as sock:
        start = time.monotonic()
        sock.sendall(payload)
        # End the upload without closing the read side.
        sock.shutdown(socket.SHUT_WR)
        # The board only responds after it verifies the complete upload.
        first = sock.recv(1)
        turn = time.monotonic()
        if not first:
            raise ValueError('board did not confirm the upload')
        received = bytearray(first)
        last = turn
        longest = 0.0
        offset = 0
        while chunk := sock.recv(65536):
            now = time.monotonic()
            if now - last > longest:
                longest, offset = now - last, len(received)
            last = now
            received.extend(chunk)
            if len(received) > len(payload):
                raise ValueError('unexpected extra data')
        end = time.monotonic()
    if received != payload:
        raise ValueError(f'download mismatch: received {len(received)} bytes')
    megabits = len(payload) * 8 / 1e6
    print(f'{len(payload)} bytes verified each way, '
          f'board RX {megabits / (turn - start):.3f} Mbps, '
          f'board TX {megabits / (end - turn):.3f} Mbps, '
          f'max download gap {longest * 1000:.2f} ms at byte {offset}', flush=True)
    return longest * 1000


def mixed(board):
    """Exercise both listeners under load, without retrying refused connects."""
    from concurrent.futures import ThreadPoolExecutor
    import echo

    def echoes():
        for _ in range(30):
            for size in (1, 4097, 1024 * 1024, 1472):
                echo.check(board, size)

    with ThreadPoolExecutor(max_workers=1) as pool:
        background = pool.submit(echoes)
        for _ in range(10):
            check(board)
        background.result()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('board', type=ipaddress.IPv4Address)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--mixed', action='store_true',
                      help='run 10 transfers alongside 120 TCP echoes; requires tcp-echo')
    mode.add_argument('--repeat', type=int, default=1, help='number of successive connections')
    parser.add_argument('--max-gap-ms', type=float, help='fail if any download stalls longer')
    args = parser.parse_args()
    if args.repeat < 1:
        parser.error('--repeat must be positive')
    if args.max_gap_ms is not None and (args.mixed or not args.max_gap_ms > 0):
        parser.error('--max-gap-ms requires a positive limit and a standalone transfer')
    if args.mixed:
        mixed(args.board)
    else:
        worst = max(check(args.board) for _ in range(args.repeat))
        if args.max_gap_ms is not None and worst > args.max_gap_ms:
            raise SystemExit(f'worst download gap {worst:.2f} ms exceeded {args.max_gap_ms} ms')
