"""Draws the default host-app icon (a ">_" prompt on a dark tile) as PNGs.

Run from this directory: python3 -I make_host_icon.py
Writes host-icon-120.png, host-icon-180.png and host-icon-256.png. Standard library only.
"""

import struct
import zlib

BACKGROUND = (0x24, 0x2B, 0x33)
GLYPH = (0xF2, 0xF4, 0xF6)
STROKE = 0.085  # stroke width as a fraction of the icon size
SEGMENTS = [  # in units of the icon size
    ((0.27, 0.33), (0.47, 0.50)),
    ((0.47, 0.50), (0.27, 0.67)),
    ((0.53, 0.67), (0.75, 0.67)),
]
SUPERSAMPLE = 4


def distance(px, py, a, b):
    (ax, ay), (bx, by) = a, b
    dx, dy = bx - ax, by - ay
    t = max(0.0, min(1.0, ((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)))
    cx, cy = ax + t * dx, ay + t * dy
    return ((px - cx) ** 2 + (py - cy) ** 2) ** 0.5


def coverage(x, y, size):
    hits = 0
    for sy in range(SUPERSAMPLE):
        for sx in range(SUPERSAMPLE):
            px = (x + (sx + 0.5) / SUPERSAMPLE) / size
            py = (y + (sy + 0.5) / SUPERSAMPLE) / size
            if any(distance(px, py, a, b) <= STROKE / 2 for a, b in SEGMENTS):
                hits += 1
    return hits / SUPERSAMPLE**2


def png(size):
    rows = bytearray()
    for y in range(size):
        rows.append(0)  # filter: none
        for x in range(size):
            c = coverage(x, y, size)
            rows.extend(round(b + (g - b) * c) for b, g in zip(BACKGROUND, GLYPH))

    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    header = struct.pack(">IIBBBBB", size, size, 8, 2, 0, 0, 0)  # 8-bit RGB
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(bytes(rows), 9))
        + chunk(b"IEND", b"")
    )


for size in (120, 180, 256):
    with open(f"host-icon-{size}.png", "wb") as out:
        out.write(png(size))
