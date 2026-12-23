"""Regenerate native Win32 frames with PyMuPDF 1.25.4. Not needed by Cargo."""
from pathlib import Path
import argparse
import pymupdf

root = Path(__file__).resolve().parent
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--check", action="store_true")
args = parser.parse_args()
for size in (16, 20, 24, 32, 40):
    for theme in ("light", "dark"):
        # At 200% the 20-DIP header needs a 40px render of the small vector.
        source_size = min(32, size)
        src = root / f"icon-{source_size}-{theme}.svg"
        with pymupdf.open(stream=src.read_bytes(), filetype="svg") as doc:
            scale = size / source_size
            pixmap = doc[0].get_pixmap(matrix=pymupdf.Matrix(scale, scale), alpha=True)
        if (pixmap.width, pixmap.height, pixmap.n) != (size, size, 4):
            raise ValueError(f"Wrong frame size for {src.name}")
        # MuPDF gives premultiplied RGBA. Both D2D and Win32 take BGRA.
        frame = bytearray(pixmap.samples)
        frame[0::4], frame[2::4] = frame[2::4], frame[0::4]
        dst = root / f"icon-{size}-{theme}.bgra"
        if args.check:
            if dst.read_bytes() != frame:
                raise SystemExit(f"Out of date: {dst.name}")
        else:
            dst.write_bytes(frame)
