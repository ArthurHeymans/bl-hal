"""Measure TCP upload and download separately: python3 stream.py BOARD_IP."""

import argparse
import ipaddress
import socket
import struct
import sys
import time


def tcp_info(sock):
    # Linux uapi/linux/tcp.h, struct tcp_info. The kernel appends fields;
    # older kernels may not return tcpi_rcv_wnd or tcpi_rcv_ooopack.
    raw = sock.getsockopt(socket.IPPROTO_TCP, socket.TCP_INFO, 256)
    fields = [('last_data_ms', 52), ('out', 136), ('data_in', 152),
              ('ooo', 224), ('rcv_wnd', 232)]
    return ' '.join(f'{name}={struct.unpack_from("=I", raw, pos)[0]}'
                    for name, pos in fields if len(raw) >= pos + 4)


def check(board, trace=False):
    payload = b''.join(i.to_bytes(4, 'big') + b'Z' * 1020 for i in range(8192))
    with socket.create_connection((str(board), 5003), timeout=15) as sock:
        port = sock.getsockname()[1]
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
        samples = []
        if trace:
            sock.settimeout(0.05)
        while True:
            try:
                chunk = sock.recv(65536)
            except TimeoutError:
                elapsed = time.monotonic() - last
                if not trace or elapsed >= 15:
                    raise
                samples.append((elapsed, len(received), tcp_info(sock)))
                continue
            if not chunk:
                break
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
    for elapsed, pos, info in samples:
        print(f'TCP port={port} offset={pos} waiting_ms={elapsed * 1000:.1f} {info}')
    print(f'{len(payload)} bytes verified each way, port={port}, '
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
    parser.add_argument('--trace', action='store_true',
                        help='sample Linux TCP_INFO every 50 ms during download waits')
    args = parser.parse_args()
    if args.trace and (args.mixed or not sys.platform.startswith('linux')):
        parser.error('--trace requires a standalone Linux run')
    if args.repeat < 1:
        parser.error('--repeat must be positive')
    if args.max_gap_ms is not None and (args.mixed or not args.max_gap_ms > 0):
        parser.error('--max-gap-ms requires a positive limit and a standalone transfer')
    if args.mixed:
        mixed(args.board)
    else:
        worst = max(check(args.board, args.trace) for _ in range(args.repeat))
        if args.max_gap_ms is not None and worst > args.max_gap_ms:
            raise SystemExit(f'worst download gap {worst:.2f} ms exceeded {args.max_gap_ms} ms')
