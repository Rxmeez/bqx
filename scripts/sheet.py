#!/usr/bin/env python3
"""Tile screenshots into one image: sheet.py OUT.png A.png B.png ..."""
import sys
from PIL import Image
ims = [Image.open(p) for p in sys.argv[2:]]
w, h = 1280, round(ims[0].height * 1280 / ims[0].width)
out = Image.new("RGB", (w * 2 + 10, (h + 10) * ((len(ims) + 1) // 2)), "#444")
for i, m in enumerate(ims):
    out.paste(m.resize((w, h), Image.LANCZOS), (i % 2 * (w + 10), i // 2 * (h + 10)))
out.save(sys.argv[1])
