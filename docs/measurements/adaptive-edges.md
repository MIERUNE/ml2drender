# Projected path refinement

Base commit `6f4ea91`. The source-space step remains at most 1/32 tile.
The midpoint test alone can miss an inflection or a short visible arc
between two hidden endpoints. Probe quarter points on chords longer than
16 pixels at the default tolerance and when both endpoints are hidden.
Bisect transitions exposed by refinement as well as the original endpoints.
This is a sampling heuristic. Narrow intervals between probes can still be missed.

## Reproduction

Run `cargo test --release -p ml2drender --lib` for the S curve, horizon
and projection boundary cases. The synthetic 32-pixel S curve uses 11
vertices including endpoints, up from two. Sampling 63 interior points
per resulting segment gives a maximum deviation of 0.235 pixels. The
straight control retains two vertices. The globe test uses a parallel
visible only within half a degree of the central meridian.

Run `ML2D_VERIFY_REUSE=1 pnpm test:render` on both revisions with the
same fixtures. All 1,851 verdicts and recorded hashes matched, including
the 11 local projected snapshots. The 30 existing upstream failures remain.

After `pnpm build:wasm` on both revisions, run
`node scripts/bench.ts base=../base pr=. --paired --thread-cpu --filter LAEA --samples 51`
with the base checkout at `../base`. Local WASM results on Node 26.13.0
are paired median changes. Neither shows a clear speed difference.

| Bright LAEA Europe z15 | Base ms | Refined ms | Change | Spread |
|---|---:|---:|---:|---:|
| 1024 square | 112.3 | 111.6 | -0.5% | 2.1% |
| Margin 64 | 22.2 | 22.1 | -0.3% | 5.1% |

These scenes measure overhead away from the horizon. They do not measure
the cost of many hidden edges or changes in appearance at the limb.
