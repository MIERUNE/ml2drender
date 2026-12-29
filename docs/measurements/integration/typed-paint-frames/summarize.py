"""Summarize the four paired Chicago replays per engine. Python 3.9+."""

import csv
import math
import statistics as stats
import sys
from pathlib import Path


def load(path):
    with path.open(newline="") as source:
        rows = list(csv.DictReader(source))
    expected = [(layout, n) for layout in ("raw", "tess") for n in range(1, 31)]
    if [(r["layout"], int(r["round"])) for r in rows] != expected:
        raise ValueError(f"{path} has incomplete, duplicate or unordered rounds")
    for r in rows:
        if (int(r["rows"]), int(r["requests"])) != (10669, 3):
            raise ValueError(f"{path} has different work counts")
        for field in ("scan_ms", "columns_values_ms", "columns_direct_ms"):
            r[field] = float(r[field])
            if not (math.isfinite(r[field]) and r[field] > 0):
                raise ValueError(f"{path} has an invalid time")
    return rows


def compare(groups, field, base):
    deltas = [[100 * (r[field] / r[base] - 1) for r in g] for g in groups]
    flat = sum(deltas, [])
    q1, median, q3 = stats.quantiles(flat, method="inclusive")
    per_run = " ".join(f"{stats.median(d):+.2f}" for d in deltas)
    wins = sum(x < 0 for x in flat)
    print(f"  {field} vs {base} {median:+.2f}% [{q1:+.2f}, {q3:+.2f}] "
          f"{wins}/{len(flat)} faster, process medians {per_run}")


def main(directory):
    for engine in ("native", "wasm"):
        runs = [load(directory / f"{engine}-{n}.csv") for n in range(1, 5)]
        for layout in ("raw", "tess"):
            groups = [[r for r in run if r["layout"] == layout] for run in runs]
            times = [stats.median(r[key] for g in groups for r in g)
                     for key in ("scan_ms", "columns_values_ms", "columns_direct_ms")]
            print(engine, layout, "ms per path", *(f"{ms:.3f}" for ms in times))
            compare(groups, "columns_values_ms", "scan_ms")
            compare(groups, "columns_direct_ms", "scan_ms")
            compare(groups, "columns_direct_ms", "columns_values_ms")


if __name__ == "__main__":
    main(Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).parent)
