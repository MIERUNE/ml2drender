---
type: Measurement
title: "Japanese label benchmarks"
status: stable
---

# Japanese label benchmarks

Build both checkouts with `pnpm build:wasm` and install the usual render fixtures with `pnpm fixtures` in the checkout running the comparison.

```sh
pnpm bench base=../base head=. --filter Japanese --samples 51 --paired --thread-cpu
pnpm bench base=../base head=. --tokyo-mvt /path/to/14-14553-6450.mvt --samples 51 --paired --thread-cpu
```

The default suite includes a synthetic Tokyo grid of 512 labels. It repeats 64 names (131 distinct characters) with overlap allowed. This keeps drawing work high even on redraws. The locations are artificial. All 58 NotoCJK ranges must be available.

The optional case uses an uncompressed OpenMapTiles vector tile at 14/14553/6450 around Akihabara. It draws the poi and place layers with normal collision handling, preferring name:ja and falling back to name. The 510 px view stays just inside the tile. No map data is bundled or downloaded. Use the same file for comparisons and check the reported missing ranges since real names may include other scripts.

Both cases use 12 px NotoCJK. The first render includes loading glyphs from memory, decoding and placing labels. The reuse case primes the renderer once and averages four redraws of that view. Neither case measures network performance. Use `--png <dir>` to inspect the output.

## Initial measurements

WASM on macOS arm64, Node 26.13.0, 51 alternating pairs against 2e3bf42. Each column compares one independent change to the baseline. Entries are median paired changes in thread CPU time. All first-sample RGBA hashes matched. The benchmark found no consistent regression or improvement under its usual agreement rule.

| Workload | d1dd72f (#92) | c333fc1 (#94) |
| --- | ---: | ---: |
| Tokyo grid, first | −2.0% | −1.8% |
| Tokyo grid, reuse | +1.5% | −3.8% |
| Akihabara, first | −0.4% | +0.6% |
| Akihabara, reuse | +0.4% | +1.8% |

The local OpenStreetMap US OpenMapTiles sample (SHA-256 `f42e1567b0742225fe7f7beaba13968706ac479fc4229395a97b78f82105f293`) requested 95 ranges. The fixtures lacked 49408–49663 and 49664–49919, both treated as 404 in every version. All 58 grid ranges were present.

## SDF placement fades

After the same fixture and WASM setup, run `node scripts/bench-symbol-fade.ts`. It switches each Tokyo name to the next name at z14, with normal collision detection and a 1 px halo. The 64-point grid uses four rows and the 512-point grid uses 32. Counts refer to inputs, not placed labels. The animation clock advances explicitly. Each sample times a single `renderView` on the main thread after loading both sets of glyphs.

Median CPU milliseconds over 21 transitions after three warmups, macOS arm64, Node 26.13.0, SIMD WASM. These are absolute times at different phases of the same transition. They do not measure a change between builds.

| Points | 16 ms | 50 ms | 100 ms | 150 ms | 184 ms | Settled (250 ms) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 64 | 2.247 | 2.262 | 2.208 | 2.208 | 2.261 | 0.342 |
| 512 | 3.796 | 3.773 | 3.796 | 3.855 | 3.655 | 2.008 |

The renderer can fall back to ordinary blending above the 1.5 MiB history budget. This benchmark measures either path as selected by the renderer. The Rust tests check the exact block limit independently. Run `node examples/browser/tests/symbol-fade.ts` to check frame coverage including rotated glyphs against the initial image.
