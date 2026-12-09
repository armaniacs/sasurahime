#!/usr/bin/env python3
"""Generate the sasurahime GUI icons with the Python standard library only.

Outputs (committed to the repo, so cargo build never needs Python):
- gui/src-tauri/icons/icon.png  (1024x1024 RGBA)
- gui/src-tauri/icons/icon.icns (ic07 128 / ic08 256 / ic09 512 / ic10 1024)
- gui/src-tauri/icons/icon.ico  (16 / 32 / 64 / 128 / 256 PNG payloads)

Downstream copies (not auto-generated — recopy icon.png by hand after
regenerating, then re-embed the web copy as base64):
- gui/dist/icon.png  (Tauri header, <img src="icon.png">)
- src/web/assets/index.html  (header <img> + favicon <link>, data URI)

No iconutil (it rejects valid PNG iconsets) and no Pillow: pixels are drawn
into a flat RGBA buffer and encoded with zlib + struct.
"""

import struct
import zlib
from pathlib import Path

MASTER = 1024
ROOT = Path(__file__).resolve().parent.parent
ICONS_DIR = ROOT / "gui" / "src-tauri" / "icons"


# --- binary container helpers -------------------------------------------------


def encode_png(width: int, height: int, rgba: bytes) -> bytes:
    def chunk(tag: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)

    raw = bytearray()
    stride = width * 4
    for y in range(height):
        raw.append(0)
        start = y * stride
        raw.extend(rgba[start : start + stride])

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    compressed = zlib.compress(bytes(raw), level=9)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", compressed) + chunk(b"IEND", b"")


def write_icns(path: str, entries: list[tuple[bytes, bytes]]) -> None:
    body = bytearray()
    for tag, png_bytes in entries:
        body.extend(tag)
        body.extend(struct.pack(">I", len(png_bytes) + 8))
        body.extend(png_bytes)
    with open(path, "wb") as f:
        f.write(b"icns" + struct.pack(">I", len(body) + 8))
        f.write(body)


def write_ico(path: str, entries: list[tuple[int, bytes]]) -> None:
    header = struct.pack("<HHH", 0, 1, len(entries))
    offset = 6 + 16 * len(entries)
    directory = bytearray()
    payload = bytearray()
    for size, png_bytes in entries:
        w_byte = 0 if size >= 256 else size
        directory.extend(
            struct.pack("<BBBBHHII", w_byte, w_byte, 0, 0, 1, 32, len(png_bytes), offset)
        )
        payload.extend(png_bytes)
        offset += len(png_bytes)
    with open(path, "wb") as f:
        f.write(header)
        f.write(directory)
        f.write(payload)


# --- drawing ------------------------------------------------------------------


def clamp(v: int) -> int:
    return 0 if v < 0 else 255 if v > 255 else v


def lerp(a: float, b: float, t: float) -> float:
    return a + (b - a) * t


def draw_master() -> bytes:
    """1024x1024 RGBA master: rounded-square gradient, a crescent moon and a
    broom — the "hime sweeps the caches" motif, flat two-tone style."""
    rgba = bytearray(MASTER * MASTER * 4)

    # Gradient endpoints (deep indigo -> violet), macOS-ish dark accent.
    top = (58, 62, 122)
    bottom = (108, 74, 182)
    radius = 180  # rounded-square corner radius

    def inside_rounded(x: float, y: float) -> bool:
        if radius <= 0:
            return True
        cx = min(max(x, radius), MASTER - radius)
        cy = min(max(y, radius), MASTER - radius)
        dx = x - cx
        dy = y - cy
        return dx * dx + dy * dy <= radius * radius

    # Broom geometry (drawn in master coordinates).
    # Handle: a rotated bar from upper-right to mid-left.
    hx0, hy0 = 700.0, 240.0  # handle start (top)
    hx1, hy1 = 430.0, 560.0  # handle end (bottom)
    half_w = 34.0
    dxh, dyh = hx1 - hx0, hy1 - hy0
    length_sq = dxh * dxh + dyh * dyh
    # Bristles: a trapezoid fanning out below the handle end.
    bristle_top_w, bristle_bottom_w = 90.0, 250.0
    bristle_len = 250.0

    for y in range(MASTER):
        t_y = y / (MASTER - 1)
        r = int(lerp(top[0], bottom[0], t_y))
        g = int(lerp(top[1], bottom[1], t_y))
        b = int(lerp(top[2], bottom[2], t_y))
        row = y * MASTER * 4
        for x in range(MASTER):
            idx = row + x * 4
            if not inside_rounded(float(x), float(y)):
                rgba[idx + 3] = 0
                continue
            alpha = 255
            color = (r, g, b)

            # Crescent moon (upper-left): full circle minus offset circle.
            mdx, mdy = x - 300, y - 300
            m_dist_sq = mdx * mdx + mdy * mdy
            cdx, cdy = x - 350, y - 260
            c_dist_sq = cdx * cdx + cdy * cdy
            if m_dist_sq <= 150 * 150 and c_dist_sq > 130 * 130:
                color = (245, 238, 214)

            # Broom handle: distance from the segment (hx0,hy0)-(hx1,hy1).
            px, py = float(x) - hx0, float(y) - hy0
            t = (px * dxh + py * dyh) / length_sq
            if 0.0 <= t <= 1.0:
                cx = px - t * dxh
                cy = py - t * dyh
                if cx * cx + cy * cy <= half_w * half_w:
                    color = (222, 205, 160)  # light wood

            # Bristles: trapezoid anchored at the handle end, tilted 45 deg.
            ux, uy = -dyh, dxh  # perpendicular
            inv_len = 1.0 / (length_sq**0.5)
            ux, uy = ux * inv_len, uy * inv_len
            ex = px - dxh  # relative to handle end
            ey = py - dyh
            along = ex * inv_len  # not used directly; use projection on axis
            along = ex * (dxh * inv_len) + ey * (dyh * inv_len)
            side = ex * ux + ey * uy
            if 0.0 <= along <= bristle_len:
                half = lerp(bristle_top_w, bristle_bottom_w, along / bristle_len) / 2.0
                if abs(side) <= half:
                    # Straw yellow with darker streak lines.
                    streak = int(abs(side)) % 48 < 8
                    color = (196, 148, 66) if streak else (222, 178, 92)

            rgba[idx] = clamp(color[0])
            rgba[idx + 1] = clamp(color[1])
            rgba[idx + 2] = clamp(color[2])
            rgba[idx + 3] = alpha

    return bytes(rgba)


def box_downscale(rgba: bytes, factor: int) -> tuple[int, int, bytes]:
    """Integer box-filter downscale of the square master."""
    size = MASTER // factor
    out = bytearray(size * size * 4)
    for y in range(size):
        for x in range(size):
            rs = gs = bs = as_ = 0
            for dy in range(factor):
                src_row = (y * factor + dy) * MASTER * 4
                for dx in range(factor):
                    i = src_row + (x * factor + dx) * 4
                    rs += rgba[i]
                    gs += rgba[i + 1]
                    bs += rgba[i + 2]
                    as_ += rgba[i + 3]
            n = factor * factor
            o = (y * size + x) * 4
            out[o] = rs // n
            out[o + 1] = gs // n
            out[o + 2] = bs // n
            out[o + 3] = as_ // n
    return size, size, bytes(out)


def main() -> None:
    ICONS_DIR.mkdir(parents=True, exist_ok=True)
    master = draw_master()

    png_1024 = encode_png(MASTER, MASTER, master)
    (ICONS_DIR / "icon.png").write_bytes(png_1024)

    icns_sizes = [("ic07", 128, 8), ("ic08", 256, 4), ("ic09", 512, 2), ("ic10", 1024, 1)]
    icns_entries = []
    for tag, size, factor in icns_sizes:
        w, h, scaled = box_downscale(master, factor) if factor > 1 else (MASTER, MASTER, master)
        assert w == size and h == size
        icns_entries.append((tag.encode(), encode_png(w, h, scaled)))
    write_icns(str(ICONS_DIR / "icon.icns"), icns_entries)

    ico_entries = []
    for size in (16, 32, 64, 128, 256):
        factor = MASTER // size
        w, h, scaled = box_downscale(master, factor) if factor > 1 else (MASTER, MASTER, master)
        assert w == size and h == size
        ico_entries.append((size, encode_png(w, h, scaled)))
    write_ico(str(ICONS_DIR / "icon.ico"), ico_entries)

    print(f"icons written to {ICONS_DIR}")


if __name__ == "__main__":
    main()
