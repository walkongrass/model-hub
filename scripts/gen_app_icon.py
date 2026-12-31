#!/usr/bin/env python3
"""Generate a 1024x1024 source icon (PNG, stdlib only) used by `cargo-tauri icon`.

Design: rounded-square diagonal gradient with a simple "hub" glyph
(central node + four satellites + spokes).
"""
import math
import os
import struct
import sys
import zlib

SIZE = 1024


def lerp(a, b, t):
    return a + (b - a) * t


def blend(dst, src, alpha):
    return tuple(int(round(lerp(d, s, alpha))) for d, s in zip(dst, src))


def rounded_rect_sd(x, y, hw, hh, r):
    """Signed distance to a rounded rectangle centered at origin."""
    dx = abs(x) - (hw - r)
    dy = abs(y) - (hh - r)
    ax, ay = max(dx, 0.0), max(dy, 0.0)
    return math.hypot(ax, ay) + min(max(dx, dy), 0.0) - r


def segment_sd(px, py, ax, ay, bx, by):
    vx, vy = bx - ax, by - ay
    wx, wy = px - ax, py - ay
    t = max(0.0, min(1.0, (wx * vx + wy * vy) / (vx * vx + vy * vy)))
    return math.hypot(px - (ax + t * vx), py - (ay + t * vy))


def build_pixels():
    half = SIZE / 2
    corner = SIZE * 0.22
    # hub glyph geometry, in pixels relative to center
    R = SIZE * 0.085           # central node radius
    r = SIZE * 0.052           # satellite radius
    orbit = SIZE * 0.265       # satellite orbit radius
    spoke = SIZE * 0.020       # spoke half-width
    nodes = [(orbit * math.cos(a), orbit * math.sin(a)) for a in
             (math.radians(-135), math.radians(-45), math.radians(45), math.radians(135))]

    rows = []
    for y in range(SIZE):
        row = bytearray()
        row.append(0)  # PNG filter: None
        py = y + 0.5 - half
        for x in range(SIZE):
            px = x + 0.5 - half
            # background gradient
            t = (x + y) / (2.0 * SIZE)
            bg = (
                int(round(lerp(60, 124, t))),
                int(round(lerp(120, 88, t))),
                int(round(lerp(246, 250, t))),
            )
            # subtle highlight towards top-left
            glow = max(0.0, 1.0 - math.hypot(px + half * 0.55, py + half * 0.65) / (SIZE * 0.9))
            bg = blend(bg, (255, 255, 255), 0.16 * glow ** 2)

            # glyph coverage
            cov = 0.0
            d_center = math.hypot(px, py) - R
            cov = max(cov, min(1.0, max(0.0, 0.5 - d_center)))
            for nx, ny in nodes:
                d_spoke = segment_sd(px, py, 0.0, 0.0, nx, ny) - spoke
                cov = max(cov, min(1.0, max(0.0, 0.5 - d_spoke)))
                d_node = math.hypot(px - nx, py - ny) - r
                cov = max(cov, min(1.0, max(0.0, 0.5 - d_node)))
            fg = blend(bg, (255, 255, 255), 0.94 * cov)

            # rounded-square mask
            sd = rounded_rect_sd(px, py, half - 4, half - 4, corner)
            a = int(round(255 * min(1.0, max(0.0, 0.5 - sd))))
            row += bytes((fg[0], fg[1], fg[2], a))
        rows.append(bytes(row))
    return b"".join(rows)


def write_png(path, raw):
    def chunk(tag, data):
        c = struct.pack(">I", len(data)) + tag + data
        return c + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    ihdr = struct.pack(">IIBBBBB", SIZE, SIZE, 8, 6, 0, 0, 0)
    out = b"\x89PNG\r\n\x1a\n"
    out += chunk(b"IHDR", ihdr)
    out += chunk(b"IDAT", zlib.compress(raw, 9))
    out += chunk(b"IEND", b"")
    with open(path, "wb") as f:
        f.write(out)


def main():
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    out = sys.argv[1] if len(sys.argv) > 1 else os.path.join(root, "apps", "desktop", "app-icon.png")
    write_png(out, build_pixels())
    print("generated", out, os.path.getsize(out), "bytes")


if __name__ == "__main__":
    main()
