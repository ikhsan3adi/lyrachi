#!/usr/bin/env python3
"""Build assets/glyphs8.bin from the Fusion Pixel 8px monospaced BDF.

Usage:
    tools/gen_glyphs.py [--bdf PATH] [--archive ZIP] [--out PATH]

The font comes from the fusion-pixel release archive named in SOURCE_URL. The
script checks the BDF SHA-256, and the archive SHA-256 too when --archive is
given, so a regenerated binary always traces back to the same upstream glyphs.
"""

from __future__ import annotations

import argparse
import hashlib
import struct
import sys
import zipfile
from pathlib import Path

SOURCE_URL = (
    "https://github.com/TakWolf/fusion-pixel-font/releases/download/"
    "2026.11.10/fusion-pixel-font-8px-monospaced-bdf-v2026.11.10.zip"
)
ARCHIVE_SHA256 = "f4eb1511153c43019883bd4402457e52ba8ef2062a1445ad9d7cf8ab0e6c5dd3"
BDF_NAME = "fusion-pixel-8px-monospaced-ja.bdf"
BDF_SHA256 = "101ebf15a1b8b500742d7e2282dc1e343cb69cf8aec46b249b747cd2e880230a"

# FONT_ASCENT from the BDF header. The cell is 8 rows tall with one descent row,
# so the top row of a glyph is `7 - height - y_offset`.
CELL_ROWS = 8
BASELINE_ROW = 6

# Codepoints the font8x8 lookup paths already answer (basic, latin, greek).
# Hiragana is left out on purpose: `source_bitmap` never consults it, and the
# Fusion kana are wider and cleaner than font8x8's.
FONT8X8_RANGES = [
    (0x0000, 0x007F),
    (0x00A0, 0x00B2),
    (0x00B5, 0x00FF),
    (0x0390, 0x03C9),
]

HEADER = struct.Struct("<I")
CODE = struct.Struct("<H")


def covered_by_font8x8(cp: int) -> bool:
    return any(lo <= cp <= hi for lo, hi in FONT8X8_RANGES)


def parse_bdf(text: str) -> dict[int, list[int]]:
    glyphs: dict[int, list[int]] = {}
    encoding: int | None = None
    width = height = x_offset = y_offset = 0
    rows: list[int] = []
    in_bitmap = False

    for line in text.splitlines():
        if line.startswith("ENCODING "):
            encoding = int(line.split()[1])
        elif line.startswith("BBX "):
            width, height, x_offset, y_offset = (int(v) for v in line.split()[1:5])
        elif line.startswith("BITMAP"):
            in_bitmap = True
            rows = []
        elif in_bitmap:
            if line.startswith("ENDCHAR"):
                in_bitmap = False
                if encoding is not None:
                    glyphs[encoding] = compose(width, height, x_offset, y_offset, rows)
            else:
                rows.append(int(line.strip(), 16))

    return glyphs


def compose(
    width: int, height: int, x_offset: int, y_offset: int, rows: list[int]
) -> list[int]:
    """Place a BDF glyph in the 8x8 cell with bit 0 as the leftmost pixel."""
    cell = [0] * CELL_ROWS
    top = BASELINE_ROW - (height - 1) - y_offset
    for index, row in enumerate(rows):
        cell_y = top + index
        if not 0 <= cell_y < CELL_ROWS:
            continue
        for x in range(width):
            # BDF rows are MSB-first inside the BBX box.
            if row & (0x80 >> x):
                cell_x = x_offset + x
                if 0 <= cell_x < 8:
                    cell[cell_y] |= 1 << cell_x
    return cell


def build(glyphs: dict[int, list[int]]) -> tuple[bytes, list[int]]:
    keep = {
        cp: cell
        for cp, cell in glyphs.items()
        if 0 < cp <= 0xFFFF and not covered_by_font8x8(cp) and any(cell)
    }
    codes = sorted(keep)
    out = bytearray(HEADER.pack(len(codes)))
    for cp in codes:
        out += CODE.pack(cp)
    for cp in codes:
        out += bytes(keep[cp])
    return bytes(out), codes


def check_hash(path: Path, expected: str, label: str) -> str | None:
    digest = hashlib.sha256(path.read_bytes()).hexdigest()
    if digest != expected:
        return f"sha256 mismatch for {label} {path}: {digest}"
    return None


def main() -> int:
    root = Path(__file__).resolve().parent.parent
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--bdf",
        type=Path,
        help=f"extracted {BDF_NAME}; default: ./{BDF_NAME}",
    )
    parser.add_argument(
        "--archive",
        type=Path,
        help="downloaded release zip, verified and read instead of --bdf",
    )
    parser.add_argument("--out", type=Path, default=root / "assets" / "glyphs8.bin")
    args = parser.parse_args()

    bdf_path = args.bdf or Path.cwd() / BDF_NAME
    bdf_text: str | None = None

    if args.archive:
        error = check_hash(args.archive, ARCHIVE_SHA256, "archive")
        if error:
            print(error, file=sys.stderr)
            return 1
        with zipfile.ZipFile(args.archive) as archive:
            names = [name for name in archive.namelist() if name.endswith(BDF_NAME)]
            if not names:
                print(f"{args.archive} does not contain {BDF_NAME}", file=sys.stderr)
                return 1
            bdf_text = archive.read(names[0]).decode("latin-1")
        bdf_path = args.archive
    elif bdf_path.is_file():
        error = check_hash(bdf_path, BDF_SHA256, "BDF")
        if error:
            print(error, file=sys.stderr)
            return 1
    else:
        print(
            f"missing BDF: {bdf_path}\n"
            f"download {SOURCE_URL}\n"
            f"(sha256 {ARCHIVE_SHA256}), then pass --archive or extract {BDF_NAME}",
            file=sys.stderr,
        )
        return 1

    if bdf_text is None:
        bdf_text = bdf_path.read_text(encoding="latin-1")

    data, codes = build(parse_bdf(bdf_text))
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_bytes(data)
    print(f"wrote {args.out} ({len(data)} bytes, {len(codes)} glyphs)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
