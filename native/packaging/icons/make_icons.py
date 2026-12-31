"""Rasterises splice.svg (the two strokes on a rounded square) into the PNG sizes and the
Windows .ico the packages use. Run after changing the icon; the outputs are committed.

    python3 native/packaging/icons/make_icons.py

Needs Pillow. The drawing is the SVG's geometry (64-unit square) at 8x supersampling.
"""

from pathlib import Path

from PIL import Image, ImageDraw

HERE = Path(__file__).resolve().parent
SIZES = [16, 24, 32, 48, 64, 128, 256, 512]
BACK = (0x18, 0x1B, 0x1C, 255)
INK = (0xC6, 0xED, 0x77, 255)
# splice.svg: <rect width=64 height=64 rx=14/>, M11 39 30 14h12L23 39z m11 11 20-26h12L34 50z
STROKES = [[(11, 39), (30, 14), (42, 14), (23, 39)], [(22, 50), (42, 24), (54, 24), (34, 50)]]


def render(size: int) -> Image.Image:
    ss = 8
    big = size * ss
    k = big / 64
    img = Image.new("RGBA", (big, big), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    d.rounded_rectangle([0, 0, big - 1, big - 1], radius=14 * k, fill=BACK)
    for poly in STROKES:
        d.polygon([(x * k, y * k) for x, y in poly], fill=INK)
    return img.resize((size, size), Image.LANCZOS)


def main() -> None:
    images = {s: render(s) for s in SIZES}
    for s, img in images.items():
        img.save(HERE / f"splice-{s}.png", optimize=True)
    ico_sizes = [16, 24, 32, 48, 64, 128, 256]
    images[256].save(HERE / "splice.ico", sizes=[(s, s) for s in ico_sizes])


if __name__ == "__main__":
    main()
