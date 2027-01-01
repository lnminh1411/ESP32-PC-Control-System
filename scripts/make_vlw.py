"""
Convert a TrueType/OpenType font to the smooth (anti-aliased) VLW format the
firmware reads in place from flash (firmware-rs/gfx/fonts/*.vlw).

VLW layout (all int32 big-endian), as parsed by firmware-rs/gfx/src/font.rs:
  header  : glyph count, version (11), size, 0, ascent, descent
  glyphs  : per glyph unicode, height, width, xAdvance, dY (top above
            baseline), dX (left offset), 0 -- sorted by unicode
  bitmaps : per glyph width*height bytes of 8-bit alpha, same order

    python scripts/make_vlw.py FONT.otf SIZE OUT.vlw [--extra U+00B0,U+F2C9] [--chars "0123456789:"]

The default charset is printable ASCII plus the degree and micro signs. The reader
keeps code points in 16 bits, so --extra glyphs must be in the BMP
(Nerd Font's older icon sets are; the U+F0000 MDI range is not).
"""
import argparse
import struct

from PIL import ImageFont

DEFAULT_CHARS = [*range(0x20, 0x7F), 0xB0, 0xB5]


def parse_extra(s):
    out = []
    for part in filter(None, (p.strip() for p in s.split(","))):
        cp = int(part[2:] if part.upper().startswith("U+") else part, 16)
        if cp > 0xFFFF:
            raise SystemExit(f"U+{cp:X} is outside the BMP; the firmware cannot index it")
        out.append(cp)
    return out


def build_vlw(path, size, chars):
    font = ImageFont.truetype(path, size)
    ascent, descent = font.getmetrics()
    records, bitmaps = [], []
    for cp in sorted(set(chars)):
        ch = chr(cp)
        adv = round(font.getlength(ch))
        mask, (ox, oy) = font.getmask2(ch, mode="L")   # anchored at the ascender line
        w, h = mask.size
        if w == 0 or h == 0:
            w = h = 0
            data = b""
        else:
            data = bytes(mask)
        dy = ascent - oy                              # top of bitmap above the baseline
        records.append(struct.pack(">7i", cp, h, w, adv, dy, ox, 0))
        bitmaps.append(data)
    header = struct.pack(">6i", len(records), 11, size, 0, ascent, descent)
    return header + b"".join(records) + b"".join(bitmaps), ascent, descent


def main():
    ap = argparse.ArgumentParser(description="TTF/OTF -> VLW font")
    ap.add_argument("font")
    ap.add_argument("size", type=int, help="pixel size (em)")
    ap.add_argument("out", help="output .vlw")
    ap.add_argument("--extra", default="", help="extra code points, e.g. U+F2C9,U+F108")
    ap.add_argument("--chars", default=None,
                    help="literal characters to use instead of the default set (big digit fonts, icon-only fonts)")
    args = ap.parse_args()
    base = [ord(c) for c in args.chars] if args.chars is not None else DEFAULT_CHARS
    blob, asc, desc = build_vlw(args.font, args.size, base + parse_extra(args.extra))
    with open(args.out, "wb") as f:
        f.write(blob)
    print(f"{args.out}: {len(blob)} bytes, ascent {asc}, descent {desc}")


if __name__ == "__main__":
    main()
