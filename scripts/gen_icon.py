#!/usr/bin/env python3
"""Generate a simple 32x32 Windows ICO using only the Python standard library."""
import os
import struct
import sys

SIZE = 32


def make_image():
    header = struct.pack(
        "<IiiHHIIiiII", 40, SIZE, SIZE * 2, 1, 32, 0,
        SIZE * SIZE * 4 + SIZE * SIZE // 8, 0, 0, 0, 0,
    )
    pixels = bytearray()
    for y in range(SIZE - 1, -1, -1):  # bottom-up
        for x in range(SIZE):
            t = (x + y) / (2 * SIZE)
            r = int(79 * (1 - t) + 127 * t)
            g = int(140 * (1 - t) + 91 * t)
            b = int(255 * (1 - t) + 255 * t)
            # rounded corners -> transparent
            dx = min(x, SIZE - 1 - x)
            dy = min(y, SIZE - 1 - y)
            a = 0 if dx < 4 and dy < 4 and (4 - dx) ** 2 + (4 - dy) ** 2 > 12 else 255
            pixels += bytes((b, g, r, a))  # BGRA
    mask = bytes(SIZE * SIZE // 8)
    return header + bytes(pixels) + mask


def main():
    out = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))),
                       "apps", "desktop", "icons", "icon.ico")
    os.makedirs(os.path.dirname(out), exist_ok=True)
    img = make_image()
    icondir = struct.pack("<HHH", 0, 1, 1)
    entry = struct.pack("<BBBBHHII", SIZE, SIZE, 0, 0, 1, 32, len(img), 22)
    with open(out, "wb") as f:
        f.write(icondir + entry + img)
    print("generated", out, len(img) + 22, "bytes")


if __name__ == "__main__":
    main()
