"""Compare sustained River Market daylight rendering with a desktop reference.

Requires Pillow. Supply a desktop PNG and one or more in-game captures taken
after startup, with no system overlays. The HUD can survive a lost 3D pass.
"""

import argparse
from pathlib import Path

from PIL import Image, ImageChops, ImageStat


def town(path: Path) -> Image.Image:
    with Image.open(path) as source:
        rgb = source.convert("RGB")
    # Android's safe area may give the two black bars different widths.
    bounds = rgb.getbbox()
    if not bounds:
        raise ValueError(f"{path} is blank")
    game = rgb.crop(bounds)
    if abs(game.width / game.height - 1.5) > 0.01:
        raise ValueError(f"{path} has no unobscured 960x640 game viewport")
    # Average small rasterization differences and exclude the HUD and borders.
    return game.resize((96, 64), Image.Resampling.BOX).crop((8, 9, 88, 55))


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", type=Path)
    parser.add_argument("captures", type=Path, nargs="+")
    args = parser.parse_args()
    reference = town(args.reference)
    if max(ImageStat.Stat(reference).stddev) < 20:
        parser.error("desktop reference is missing the town")
    for path in args.captures:
        delta = ImageChops.difference(reference, town(path))
        error = max(ImageStat.Stat(delta).mean)
        print(f"{path} maximum channel mean error {error:.2f}/255")
        # API 35 GLES translation measured 5–6 levels of error, versus 97
        # when retained mesh instances disappeared after the first two frames.
        if error > 15:
            parser.error(f"{path} differs from the reference town")


if __name__ == "__main__":
    main()
