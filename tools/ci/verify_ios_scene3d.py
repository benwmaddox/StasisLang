"""Check the daylight River Market scene and animated actors, excluding its HUD."""

import argparse
import json
from pathlib import Path

if __package__:
    from .verify_render_parity import read_capture
else:
    from verify_render_parity import read_capture


def sample(frame, clockwise):
    width, height, pixels = frame
    long_side, short = max(width, height), min(width, height)
    # Sample a square in the center. Avoid safe-area bars and the home indicator.
    for row in range(14, 86):
        y = short * row // 100
        for column in range(100):
            x = long_side // 2 + short * (column - 50) // 100
            if width >= height:
                index = y * width + x
            elif clockwise:
                index = (height - 1 - x) * width + y
            else:
                index = x * width + width - 1 - y
            yield pixels[index * 4:index * 4 + 3]


def landmarks(points):
    # River Market has a turquoise river interrupted by bridges above the
    # centerline. Both banks contain red roofs and green grass. The delivery
    # counter and floating arrow alone must never qualify as a rendered scene.
    # Allow the landscape home indicator to shift the viewport upward.
    water = sum(b > 140 and g > 110 and b > r + 60
                for r, g, b in points[2600:3500])
    if water < 100:
        return False
    for bank in (points[:2800], points[4000:]):
        roofs = sum(r > 115 and r > g + 45 and r > b + 25 for r, g, b in bank)
        grass = sum(g > 85 and g > r + 12 and g > b + 30 for r, g, b in bank)
        if roofs < 70 or grass < 70:
            return False
    return True


def verify(first, second):
    if first[:2] != second[:2]:
        raise ValueError("simulator display changed between captures")
    # simctl can emit either hardware-native portrait or app-oriented pixels.
    for clockwise in ([True, False] if first[0] < first[1] else [False]):
        a, b = list(sample(first, clockwise)), list(sample(second, clockwise))
        if not landmarks(a) or not landmarks(b):
            continue
        changed = sum(max(abs(x - y) for x, y in zip(p, q)) > 30 for p, q in zip(a, b))
        if changed < 8:
            raise ValueError("River Market did not visibly advance between captures")
        return {"result": "passed", "scene": "river_market", "changed_samples": changed,
                "screen": list(first[:2]), "physical_device_qualified": False}
    raise ValueError("River Market river or buildings missing in one or both captures")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("initial", type=Path)
    parser.add_argument("retained", type=Path)
    args = parser.parse_args()
    print(json.dumps(verify(read_capture(args.initial), read_capture(args.retained))))
