"""Markdown for the render test summary. Positive deltas mean more error."""
import json
import math
import sys
from pathlib import Path


def best(case):
    refs = case["refs"]
    return min(refs, key=lambda key: (refs[key]["diff"], refs[key]["sum"], key))


def metrics(samples, pixels, levels):
    yield "Mean", math.fsum(s["sum"] for s in samples) / pixels
    yield "RMSE", math.sqrt(math.fsum(s["squares"] for s in samples) / pixels)
    for i, level in enumerate(levels):
        yield f"> {level:g}", sum(s["above"][i] for s in samples) / pixels


def report(head, base=None):
    levels = head["levels"]
    if base and base["levels"] != levels:
        base = None
    old = base["cases"] if base else {}
    rows = []
    for name, case in head["cases"].items():
        w, h = case["size"]
        if not w or not h:
            continue
        prev = old.get(name)
        if prev and prev["size"] == case["size"] and best(prev) in case["refs"]:
            key = best(prev)
            rows.append((name, w*h, case["refs"][key], prev["refs"][key]))
        else:
            rows.append((name, w*h, case["refs"][best(case)], None))

    print("\n### GL JS · OKLab HyAB (including AA)\n")
    paired = [row for row in rows if row[3] is not None]
    if paired:
        print(f"Matched {len(paired):,} fixtures · unpaired base {len(old)-len(paired)} "
              f"· unpaired head {len(rows)-len(paired)}. Positive deltas mean more error.\n")
        rows = paired
    else:
        print("No matching baseline. Showing absolute values.\n")
    pixels = sum(r[1] for r in rows)
    if not pixels:
        print("No comparable pixels.\n")
        return
    print(f"{len(rows):,} fixtures · {pixels:,} pixels · cumulative share above each distance\n")
    previous = dict(metrics([r[3] for r in rows], pixels, levels)) if paired else {}
    print("| Metric | Current | Δ vs base |")
    print("|---|---:|---:|")
    for label, value in metrics([r[2] for r in rows], pixels, levels):
        tail = label.startswith(">")
        current = f"{value:.5%}" if tail else f"{value:.8f}"
        delta = "—"
        if paired:
            d = value - previous[label]
            delta = f"{100*d:+.6f} pp" if tail else f"{d:+.8f}"
        print(f"| {label} | {current} | {delta} |")
    print()
    if paired:
        changes = []
        for name, n, now, before in rows:
            d = math.sqrt(now["squares"]/n) - math.sqrt(before["squares"]/n)
            if d > 0:
                changes.append((d, name, now["above"][0] - before["above"][0]))
        print(f"**RMSE increased in {len(changes)} fixtures** (up to five largest)\n")
        for delta, name, count in sorted(changes, reverse=True)[:5]:
            print(f"- `{name}` +{delta:.8g} RMSE ({count:+,} nonzero pixels)")
        print()


if __name__ == "__main__":
    head, base = map(Path, sys.argv[1:])
    report(json.loads(head.read_text()), json.loads(base.read_text()) if base.exists() else None)
