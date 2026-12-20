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

    print("\n### Rendering accuracy · GL JS (including AA)\n")
    paired = [row for row in rows if row[3] is not None]
    unpaired = len(rows) - len(paired)
    rows = paired or rows
    pixels = sum(r[1] for r in rows)
    if not pixels:
        print("No comparable pixels.\n")
        return
    current = dict(metrics([r[2] for r in rows], pixels, levels))
    previous = dict(metrics([r[3] for r in rows], pixels, levels)) if paired else {}
    rmse = current["RMSE"]
    baseline = previous.get("RMSE")
    if baseline is None:
        change = "No matching baseline"
    elif rmse == baseline:
        change = "Unchanged vs base"
    elif baseline == 0:
        change = "↑ from zero on base"
    else:
        arrow = "↓" if rmse < baseline else "↑"
        relative = abs(rmse - baseline) / baseline
        percent = f"{relative:.2%}" if relative >= 0.0001 else "<0.01%"
        change = f"{arrow} {percent} vs base ({baseline:.8f})"
    print(f"**HyAB RMSE {rmse:.8f}** · {change} · Lower is better\n")
    print("#### Cumulative histogram · share of pixels above each threshold\n")
    print("| HyAB | Current | Distribution (log scale) | Δ vs base | Δ pixels |")
    print("|---:|---:|:---|---:|---:|")
    for level in levels:
        label = f"> {level:g}"
        share = current[label]
        # Fixed scale in basis points, independent of fixture count.
        width = math.ceil(24 * math.log1p(share * 10000) / math.log1p(10000))
        bar = "█" * width + "·" * (24 - width)
        delta = f"{100 * (share - previous[label]):+.6f} pp" if paired else "—"
        count = f"{round((share - previous[label]) * pixels):+,}" if paired else "—"
        print(f"| {label} | {share:.5%} | `{bar}` | {delta} | {count} |")
    print(f"\n{len(rows):,} fixtures · {pixels:,} pixels · Mean HyAB {current['Mean']:.8f}", end="")
    if paired:
        print(f" ({current['Mean'] - previous['Mean']:+.8f} vs base)")
        print(f"\nUnpaired fixtures excluded · base {len(old) - len(rows)} · head {unpaired}")
    print("\n")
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
