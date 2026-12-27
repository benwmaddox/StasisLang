"""Summarize STASIS_SCENE3D_TRACE logs from the Beacon Island GPU sweep."""

import csv
import math
import sys
from collections import defaultdict
from pathlib import Path


def percentile(values, fraction):
    return round(sorted(values)[math.ceil(len(values) * fraction) - 1], 6)


def summarize(paths):
    samples = defaultdict(list)
    for path in paths:
        previous = None
        for line in Path(path).read_text(encoding="utf-8", errors="replace").splitlines():
            if "scene3d " not in line:
                continue
            fields = line.split("scene3d ", 1)[1].split()
            if len(fields) != 5:
                continue
            stamp, triangles, sprites, gpu, sprite = fields
            key = (int(triangles), int(sprites))
            if key != previous:
                previous = key
                seen = 0
            seen += 1
            if seen > 20:
                samples[key].append((float(gpu), float(sprite)))
    return samples


def main(paths):
    if not paths:
        raise SystemExit("Pass one or more native sweep log paths.")
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(["mesh_triangles", "billboards", "samples", "gpu_median_ms",
                     "gpu_p95_ms", "billboard_median_ms", "billboard_p95_ms",
                     "gpu_over_60hz_budget_pct"])
    for key, pairs in summarize(paths).items():
        times, draw = zip(*pairs)
        draw = [v for v in draw if v >= 0 and key[1]]
        writer.writerow([*key, len(times), percentile(times, .5), percentile(times, .95),
                         percentile(draw, .5) if draw else "",
                         percentile(draw, .95) if draw else "",
                         round(100 * sum(v > 1000 / 60 for v in times) / len(times), 1)])


if __name__ == "__main__":
    main(sys.argv[1:])
