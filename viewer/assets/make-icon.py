"""Writes gate-view.ico (16-256 px) and, for the Mac app, gate.icns (32-1024 px): an isometric
block (top, left and right faces) on a transparent background, PNG-compressed entries. Run from
this folder: python make-icon.py (a minute or two, the 1024 px one is slow).
No dependencies beyond the standard library."""
import math
import struct
import zlib

TOP = (120, 178, 236)
LEFT = (40, 96, 168)
RIGHT = (70, 132, 206)


def inside(p, poly):
    x, y = p
    n = len(poly)
    c = False
    for i in range(n):
        x1, y1 = poly[i]
        x2, y2 = poly[(i + 1) % n]
        if (y1 > y) != (y2 > y) and x < (x2 - x1) * (y - y1) / (y2 - y1) + x1:
            c = not c
    return c


def faces(s):
    cx, r = s / 2, s * 0.46
    h = r * math.sin(math.radians(30))
    w = r * math.cos(math.radians(30))
    top_y = s / 2 - r
    c = (cx, top_y + 2 * h)  # centre vertex
    top = [(cx, top_y), (cx + w, top_y + h), c, (cx - w, top_y + h)]
    left = [(cx - w, top_y + h), c, (cx, top_y + 2 * h + r), (cx - w, top_y + h + r)]
    right = [c, (cx + w, top_y + h), (cx + w, top_y + h + r), (cx, top_y + 2 * h + r)]
    return [(top, TOP), (left, LEFT), (right, RIGHT)]


def render(s):
    ss = 4  # supersampling
    fs = faces(s)
    rows = []
    for y in range(s):
        row = bytearray([0])  # PNG filter: none
        for x in range(s):
            acc = [0, 0, 0, 0]
            for sy in range(ss):
                for sx in range(ss):
                    p = (x + (sx + 0.5) / ss, y + (sy + 0.5) / ss)
                    for poly, col in fs:
                        if inside(p, poly):
                            acc[0] += col[0]
                            acc[1] += col[1]
                            acc[2] += col[2]
                            acc[3] += 255
                            break
            n = ss * ss
            a = acc[3] // n
            cover = acc[3] / 255 or 1
            row += bytes([int(acc[0] / cover), int(acc[1] / cover), int(acc[2] / cover), a])
        rows.append(bytes(row))
    return b"".join(rows)


def png(s):
    def chunk(t, d):
        return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)

    ihdr = struct.pack(">IIBBBBB", s, s, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(render(s), 9)) + chunk(b"IEND", b"")


def ico(sizes):
    imgs = [png(s) for s in sizes]
    out = struct.pack("<HHH", 0, 1, len(sizes))
    off = 6 + 16 * len(sizes)
    for s, d in zip(sizes, imgs):
        out += struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(d), off)
        off += len(d)
    return out + b"".join(imgs)


def icns():
    # type code -> pixels; ic11-ic14 are the @2x entries of 16, 32, 128 and 256 points
    kinds = [("ic11", 32), ("ic12", 64), ("ic07", 128), ("ic13", 256), ("ic08", 256), ("ic14", 512), ("ic09", 512), ("ic10", 1024)]
    imgs = {s: png(s) for s in {s for _, s in kinds}}
    body = b"".join(k.encode() + struct.pack(">I", 8 + len(imgs[s])) + imgs[s] for k, s in kinds)
    return b"icns" + struct.pack(">I", 8 + len(body)) + body


if __name__ == "__main__":
    with open("gate-view.ico", "wb") as f:
        f.write(ico([16, 24, 32, 48, 64, 256]))
    with open("gate.icns", "wb") as f:
        f.write(icns())
