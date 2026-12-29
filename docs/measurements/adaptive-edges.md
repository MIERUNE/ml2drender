---
type: Measurement
title: "Projected path refinement"
status: stable
---

# Projected path refinement

Base commit `6f4ea91`. Smooth projected line and fill buckets start with a step of at most 1/32 world or one canonical tile, whichever is smaller. The buffered tile grid must pass the existing smoothness test. Otherwise the step stays at 1/32 tile. Screen-space fallback clipping retains its conservative spacing too. Interior mesh edges longer than 1/32 tile are split when the projected midpoint exceeds the tolerance or is invalid. The edge test is independent of the triangle that visits it. The midpoint test alone can miss an inflection or a short visible arc between two hidden endpoints. Probe quarter points on chords longer than 16 pixels at the default tolerance and when both endpoints are hidden. Bisect transitions exposed by refinement as well as the original endpoints. This is a sampling heuristic. Narrow intervals between probes can still be missed.

## Reproduction

Run `cargo test --release -p ml2drender --lib` for the S curve, horizon and projection boundary cases. The synthetic 32-pixel S curve uses 11 vertices including endpoints, up from two. Sampling 63 interior points per resulting segment gives a maximum deviation of 0.235 pixels. The straight control retains two vertices. The globe test uses a parallel visible only within half a degree of the central meridian.

Run `ML2D_VERIFY_REUSE=1 pnpm test:render` on both revisions with the same fixtures. All 1,851 verdicts matched. Five hashes changed within tolerance (vertical perspective at z20 and four local projected snapshots). The 30 existing upstream failures remain. The z5 globe test prints the segment count with `-- --nocapture` (32 dense, 10 adaptive on the selected equatorial edge). A tile crossing the horizon retains its dense step.

After `pnpm build:wasm` on both revisions, run `node scripts/bench.ts base=../base pr=. --paired --thread-cpu --filter LAEA --samples 31` with the base checkout at `../base`. Local WASM results on Node 26.13.0 are paired median changes. The 1024 case was faster in all 31 pairs, the margin case in 25.

| Bright LAEA Europe z15 | Base ms | Refined ms | Change | Spread |
|---|---:|---:|---:|---:|
| 1024 square | 112.4 | 61.8 | -45.3% | 6.1% |
| Margin 64 | 21.5 | 20.4 | -5.4% | 5.3% |

Both raw RGBA hashes changed. Repeat with `--png out` and compare the two PNGs per case with `ml2drender compare` at the default 0.1285 threshold. This counted 0 and 2 mismatched pixels respectively against the base renderer. Neither case has a GL JS reference.

These scenes measure performance away from the horizon. They do not measure the cost of many hidden edges or changes in appearance at the limb.

## Projected thin lines

Run `cargo test --locked -p ml2drender --lib render::line::tests::projected_`. The LAEA case uses tile 9/270/169 and a single edge spanning the tile. The projected midpoint differs vertically from the chord by about 0.30 device pixels. The raw bucket already contains the midpoint after `BucketPaths::load` on `0a6222b`. Keeping the quadratic fast path for smooth tiles preserves that subdivision.

The multipath test injects a quadratic that overflows only on the second path. This exercises a defensive fallback. No real projection producing such a certified quadratic was identified. With 50% opacity, the first path's center alpha was 191 before the fix and 127 with a single tessellated draw. Compare the entire first frame with a second draw using the promoted bucket.
