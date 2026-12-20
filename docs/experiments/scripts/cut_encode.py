"""Writes an oakdb.wal.cut by design 0043's layout, apart from the Rust code,
for experiment 0032 E3: old bare bytes, a torn piece, then two whole pieces.

    python3 docs/experiments/scripts/cut_encode.py /tmp/cutdemo
    cargo run -p oakdb --example cut_pieces -- /tmp/cutdemo
"""
import os
import struct
import sys


def crc32c(data):
    crc = 0xFFFFFFFF
    for b in data:
        crc ^= b
        for _ in range(8):
            crc = (crc >> 1) ^ (0x82F63B78 if crc & 1 else 0)
    return crc ^ 0xFFFFFFFF


def piece(time, checkpoint, salt, wal_offset, body):
    head = b"oakdbcut" + struct.pack("<II", 1, 0)
    head += struct.pack("<QQQQQ", time, checkpoint, salt, wal_offset, len(body))
    head += struct.pack("<I", crc32c(body))
    return head + struct.pack("<I", crc32c(head)) + body


def main():
    out = sys.argv[1]
    os.makedirs(out, exist_ok=True)
    first = piece(1800000000, 0, 0x1234, 4182, b"\xab" * 100)
    second = piece(1800000060, 2, 0x5678, 36, b"\xcd" * 30)
    data = b"\x11" * 50 + first[: 64 + 40] + first + second
    with open(os.path.join(out, "oakdb.wal.cut"), "wb") as f:
        f.write(data)


main()
