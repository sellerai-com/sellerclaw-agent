#!/usr/bin/python3
"""Draws every icon of the program from the brand mark. Run it after changing the mark:

    apt install python3-gi gir1.2-rsvg-2.0 python3-pil
    ./make.py
"""

from __future__ import annotations

from pathlib import Path

import gi
from PIL import Image

gi.require_version("Rsvg", "2.0")
from gi.repository import Rsvg  # noqa: E402

HERE = Path(__file__).parent

# The mark on its 50 x 50 board: the lower shape, the upper one, and where they overlap.
LOWER = "M33.27 19.82a13.7 13.7 0 0 1 0 27.4H0l.03-.11 21.5-27.29h11.74Z"
UPPER = "M16.23 31.57a13.7 13.7 0 0 1 0-27.4H49.5l-.03.11-21.5 27.29H16.23Z"
OVERLAP = "M33.25 19.82c1.22 0 2.42.17 3.58.48l-8.88 11.27H16.2c-1.22 0-2.42-.17-3.57-.48l8.88-11.27h11.74Z"


def tile(margin: float) -> str:
    """The mark on its dark tile, the same as the site's icon. macOS wants air around the tile."""
    scale = (100 - 2 * margin) / 100
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
      <g transform="translate({margin} {margin}) scale({scale})">
        <rect width="100" height="100" rx="{18 if margin == 0 else 22.5}" fill="#151414"/>
        <g transform="translate(15 14) scale(1.4)">
          <path d="{LOWER}" fill="#fff"/><path d="{UPPER}" fill="#C5E756"/><path d="{OVERLAP}" fill="#555848"/>
        </g>
      </g></svg>"""


def template() -> str:
    """One colour and transparency: macOS paints it to fit a light or a dark menu bar."""
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="-1 -1 52 52">
      <mask id="m" maskUnits="userSpaceOnUse" x="-1" y="-1" width="52" height="52">
        <rect x="-1" y="-1" width="52" height="52" fill="#fff"/><path d="{OVERLAP}" fill="#000"/></mask>
      <g mask="url(#m)"><path d="{LOWER}"/><path d="{UPPER}"/></g>
      <path d="{OVERLAP}" fill-opacity=".45"/></svg>"""


def draw(svg: str, size: int) -> Image.Image:
    svg = svg.replace("<svg ", f'<svg width="{size}" height="{size}" ', 1)
    picture = Rsvg.Handle.new_from_data(svg.encode()).get_pixbuf()
    return Image.frombytes("RGBA", (size, size), picture.get_pixels(), "raw", "RGBA", picture.get_rowstride())


def main() -> None:
    plain, mac = tile(0), tile(9.8)
    for name, size in {"32x32": 32, "128x128": 128, "128x128@2x": 256, "icon": 512, "tray": 64}.items():
        draw(plain, size).save(HERE / f"{name}.png", optimize=True)
    draw(template(), 44).save(HERE / "tray-mac.png", optimize=True)

    # Every size is drawn, not scaled down from the largest.
    sizes = [256, 64, 48, 32, 24, 16]
    first, *others = [draw(plain, size) for size in sizes]
    first.save(HERE / "icon.ico", sizes=[(s, s) for s in sizes], append_images=others)
    sizes = [1024, 512, 256, 128, 64, 32]
    first, *others = [draw(mac, size) for size in sizes]
    first.save(HERE / "icon.icns", append_images=others)


if __name__ == "__main__":
    main()
