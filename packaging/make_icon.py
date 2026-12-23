#!/usr/bin/env python3
"""Generate the WayPin 256x256 PNG icon (no external assets needed)."""
import struct
import zlib

W = H = 256
BG = (30, 136, 229)
FG = (255, 255, 255)


def px(x: int, y: int) -> tuple[int, int, int, int]:
    in_rounded = 16 <= x < 240 and 16 <= y < 240
    inner = 56 <= x < 200 and 56 <= y < 200
    dot = (x - 128) ** 2 + (y - 128) ** 2 < 38 ** 2
    if not in_rounded:
        return (0, 0, 0, 0)
    if inner and not dot:
        return (*BG, 255)
    if inner and dot:
        return (*FG, 255)
    return (*BG, 255)


raw = bytearray()
for y in range(H):
    raw.append(0)  # PNG filter: None
    for x in range(W):
        raw.extend(px(x, y))


def chunk(t: bytes, d: bytes) -> bytes:
    c = t + d
    return struct.pack(">I", len(d)) + c + struct.pack(">I", zlib.crc32(c) & 0xFFFFFFFF)


png = (
    b"\x89PNG\r\n\x1a\n"
    + chunk(b"IHDR", struct.pack(">IIBBBBB", W, H, 8, 6, 0, 0, 0))
    + chunk(b"IDAT", zlib.compress(bytes(raw)))
    + chunk(b"IEND", b"")
)

import sys
out = sys.argv[1] if len(sys.argv) > 1 else "waypin.png"
with open(out, "wb") as f:
    f.write(png)
print(f"icon written to {out}")
