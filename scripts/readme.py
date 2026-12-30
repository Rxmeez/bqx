#!/usr/bin/env python3
"""Make the pictures of the README again, from made-up data and without a network.

    uv run --with pyte --with pillow scripts/readme.py [OUT_DIR]     (default: docs/screenshots)

The scenes are in src/app/e2e/shots.rs. Look at every picture before you commit it.
"""
import os, subprocess, sys, tempfile
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path
import pyte
from PIL import Image
from shot import render


def draw(job):
    src, out = job
    size, screen = src.read_text().split("\n", 1)
    screen_of = pyte.Screen(*map(int, size.split()))
    pyte.Stream(screen_of).feed(screen)
    screen_of.cursor.hidden = True
    png = out / (src.stem + ".png")
    render(screen_of, png)
    # A terminal has few colours, so a palette loses nothing the eye can see.
    Image.open(png).quantize(256, dither=Image.Dither.NONE).save(png, optimize=True)
    return png


def main():
    out = Path(sys.argv[1] if len(sys.argv) > 1 else "docs/screenshots").absolute()
    out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        subprocess.run(["cargo", "test", "--locked", "-q", "readme_shots", "--", "--ignored"], env={**os.environ, "SHOTS": tmp}, check=True)
        with ProcessPoolExecutor() as pool:
            for png in pool.map(draw, [(f, out) for f in sorted(Path(tmp).glob("*.ansi"))]):
                print(png)


if __name__ == "__main__":
    main()
