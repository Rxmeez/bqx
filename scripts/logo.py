#!/usr/bin/env python3
"""Draws the logo of bqx into docs/logo/: `python3 scripts/logo.py`.

The b and the q are one shape, turned by half a circle around the x. Everything
is a plain path, so it looks the same everywhere and needs no font.
"""

from math import cos, radians, sin, sqrt
from pathlib import Path

OUT = Path(__file__).resolve().parent.parent / "docs" / "logo"
# (b, q, x and the name), on dark and on light ground
DARK, LIGHT = ("#5eead4", "#7c9cff", "#ffffff"), ("#0f9e8a", "#3f5fe0", "#14151a")
TILE = "#0a0c12"
# "bqx" in Fira Code Bold (SIL Open Font License), as outlines: baseline at 0
WORD = (
    "M45.6 -95.3Q50.6 -101.9 57.7 -105.8Q64.7 -109.7 72.8 -109.7Q93.3 -109.7 102.7 -94.5Q112 -79.3 11"
    "2 -53.4Q112 -37 107.2 -24.1Q102.3 -11.3 92.8 -4Q83.3 3.4 69.5 3.4Q52.8 3.4 43.2 -9.6L42 0H14V-14"
    "8.4L45.6 -151.7ZM61.2 -19.6Q69.6 -19.6 74.5 -27.4Q79.4 -35.1 79.4 -53Q79.4 -66.2 77.3 -73.5Q75.3"
    " -80.7 71.5 -83.6Q67.8 -86.4 62.8 -86.4Q57.5 -86.4 53.3 -83.1Q49.1 -79.8 45.6 -74.1V-29.3Q48.6 -"
    "24.6 52.3 -22.1Q56 -19.6 61.2 -19.6ZM163.1 -109.7Q179.4 -109.7 189.2 -97.7L190.6 -106.2H218.2V44"
    ".3L186.6 41V-8.9Q182 -3.4 175.4 0Q168.8 3.4 159.4 3.4Q145.8 3.4 137.2 -3.7Q128.6 -10.7 124.6 -23"
    ".5Q120.6 -36.2 120.6 -53.4Q120.6 -69.8 125.6 -82.5Q130.5 -95.2 140 -102.5Q149.5 -109.7 163.1 -10"
    "9.7ZM171.4 -86.6Q162.7 -86.6 157.9 -78.9Q153.2 -71.1 153.2 -53.2Q153.2 -40.1 155.2 -32.9Q157.2 -"
    "25.7 160.8 -22.9Q164.5 -20 169.4 -20Q174.9 -20 179.1 -23.2Q183.3 -26.4 186.6 -32.1V-77.9Q183.5 -"
    "82 179.9 -84.3Q176.3 -86.6 171.4 -86.6ZM263 0H228.8L265.2 -55.8L232.2 -106.2H267.6L284.6 -72.2L3"
    "01 -106.2H334.6L303.4 -57L340 0H304.2L283.2 -39.7Z"
)
MIDDLE, WIDTH = -53.1, 340  # half the height of the x, and where the name ends


def half(outer, inner, stem, long, gap, tilt=38):
    """The b around (0, 0): a stem and its half of the ring, cut along a leaning line."""
    c, s = cos(radians(tilt)), sin(radians(tilt))

    def cut(r, side):
        t = side * sqrt(r * r - gap * gap / 4)
        return f"{-gap / 2 * c + t * s:.2f} {-gap / 2 * s - t * c:.2f}"

    right = stem - outer
    top = -sqrt(outer**2 - right**2)
    return (
        f"M{cut(outer, 1)}A{outer} {outer} 0 0 0 {right} {top:.2f}V{-long}H{-outer}V0"
        f"A{outer} {outer} 0 0 0 {cut(outer, -1)}L{cut(inner, -1)}A{inner} {inner} 0 0 1 {cut(inner, 1)}Z"
    )


def mark(colours, x=True):
    """232 high around (0, 0). Without the x, which is mush below 32 pixels, all is thicker."""
    b, q, ink = colours
    d = half(80, 44, 36, 116, 10) if x else half(80, 38, 42, 116, 14)
    cross = f'<path d="M-22-22 22 22M22-22-22 22" stroke="{ink}" stroke-width="18.5"/>' if x else ""
    return f'<path d="{d}" fill="{b}"/><path d="{d}" fill="{q}" transform="rotate(180)"/>{cross}'


def save(name, box, body):
    head = f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{box}" role="img" aria-label="bqx">'
    (OUT / name).write_text(f"{head}<title>bqx</title>{body}</svg>\n")


OUT.mkdir(parents=True, exist_ok=True)
for ground, colours in (("dark", DARK), ("light", LIGHT)):
    save(f"mark-{ground}.svg", "-120 -120 240 240", mark(colours))
    name = f'<path transform="translate(112 {-MIDDLE})" d="{WORD}" fill="{colours[2]}"/>'
    save(f"logo-{ground}.svg", f"-84 -120 {84 + 112 + WIDTH + 4} 240", mark(colours) + name)
tile = f'<rect x="-160" y="-160" width="320" height="320" rx="72" fill="{TILE}"/>'
save("icon.svg", "-160 -160 320 320", tile + mark(DARK, x=False))
