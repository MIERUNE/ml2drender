---
type: Measurement
title: "Render quality limits"
status: stable
---

# Render quality limits

Full runs check [render-coverage.txt](https://github.com/MIERUNE/ml2drender/blob/main/crates/cli/tests/render-coverage.txt). The common list covers 1,694 upstream comparisons at GL JS `e99b5ba` and 11 projected snapshots. Builds with `font-faces` also require the four IDs from [font-faces.json](https://github.com/MIERUNE/ml2drender/blob/main/crates/cli/tests/font-faces.json). Native CI sets `ML2D_IDEOGRAPHS=1` to require five more from [ideographs.json](https://github.com/MIERUNE/ml2drender/blob/main/crates/cli/tests/ideographs.json).

For six cases already on the common list, builds with `font-faces` apply [local glyph limits](https://github.com/MIERUNE/ml2drender/blob/main/crates/cli/tests/local-glyph-limits.json) with the [Rust font table](host-glyphs.md#local-fonts-in-ci). All six must pass upstream. One meets the defaults and five have individual pixelmatch and HyAB limits tighter than their PBF baselines. Removing a fixture, skipping it or losing its rendered image fails the check even if another case starts passing. A filtered run still checks quality limits for the selected tests.

The [16 flat render comparisons](flat-render-tests.md) use the upstream images and tolerances. Eleven satisfy the local defaults. Four MLT comparisons and a video frame have individual pixel and color limits based on the measured results.

After adding support or updating fixtures, compare the sorted IDs from a full default build with this list. Review each removal against the upstream change. Check in new IDs with their tests to protect them on subsequent runs. New comparisons are reported without blocking unrelated additions.

```sh
python3 -c 'import json; print(*sorted(r["id"] for r in json.load(open("target/test-report/render/results.json")) if r.get("hash")), sep="\n")' |
  diff -u crates/cli/tests/render-coverage.txt -
```

The CLI checks the upstream GL JS result and a local regression policy in the same run. Both checks apply to a filtered run as well as full CI. The policy lives in [known-failures.json](https://github.com/MIERUNE/ml2drender/blob/main/crates/cli/tests/known-failures.json). The local limits do not affect the upstream verdict.

- The defaults require zero pixelmatch differences and HyAB RMSE at most 0.005. Pixelmatch uses the fixture threshold and its antialiasing rules. RMSE is the square root of the mean squared OKLab HyAB distance across **all** pixels, including antialiased edges.
- An entry in `overrides` sets one or both limits for a passing upstream test. It cannot excuse an upstream failure. Each omitted limit inherits its default.
- An entry in `known_failures` records the current regression limits for an unresolved upstream failure. The test remains in the upstream failure count. A missing fixture, skip or rendering error cannot satisfy an exception.
- Both limits are inclusive. At least one reference must satisfy both together. For example, a perfect pixelmatch against one image and low RMSE against another do not suffice. Projected snapshots and renderer reuse retain their own checks.

Each known failure requires a nonblank `reason`. For overrides, include a `reason` only when it adds context beyond the limits themselves. Review the measurements against each reference in the CI summary before raising any limit. The summary flags exceptions that meet the defaults again and known failures that now pass upstream. Remove obsolete entries or move them to overrides if only the upstream criterion is met.

After [#868](https://github.com/MIERUNE/ml2drender/pull/868), three `text-pitch-alignment` comparisons and `text-pitch-scaling/line-half` return to the default limits. All four had zero differing pixels and HyAB RMSE below 0.00205 on macOS arm64 and WASI SIMD. The debug overlay still needs its individual limits.

## Static views with no terrain displacement

Compared with `2d7a2e36`, the default CLI runs 12 more GL JS fixtures. Nine use a literal terrain exaggeration of zero. Three test image wrapping at zoom 0 or 2 with a DEM source starting at zoom 7. The [GL JS terrain tile manager](https://github.com/maplibre/maplibre-gl-js/blob/e99b5baab06c25354812490f9565ebd97b0dd8cf/src/tile/terrain_tile_manager.ts#L344-L354) cannot sample elevation below the source minimum. The runner checks that condition only for static, unrotated Mercator views whose tile size and viewport bound the requested zoom. It keeps the style intact, including the separate DEM used by the hillshade layer. These comparisons do not exercise changes in elevation.

Native macOS arm64 and WASI SIMD produced the same pixelmatch counts with the pinned references. The five circles have the same references and rendered pixels as their counterparts without terrain. The two tile overlap tests require a single translucent fill across tile boundaries, including when a line layer draws the polygon edges outside the tile.

| Fixture group | Cases | Differing pixels per case | GL JS limit per case |
| --- | ---: | ---: | ---: |
| `projection/globe/terrain/circle-pitch-alignment` | 4 | 2 | 16 |
| `projection/globe/terrain/circle-planet` | 1 | 5 | 16 |
| `projection/globe/terrain/hillshade` and `hillshade-sky` | 2 | 1,360 | 3,276 |
| `terrain/image-wrap-{eq,higher,lower}-zl` | 3 | 8, 8, 9 | 65 |
| `terrain/tile-transparency-overlap-{fill,line}` | 2 | 0 | 4 |

The two tile overlap cases meet the defaults. Each of the other ten has a pixel limit equal to the measured count and a HyAB RMSE limit rounded up to six decimals. All previously compared images retained their verdicts, RGBA hashes and per-reference measurements in the native runs.

## Local ideographs

The [conformance section](https://github.com/MIERUNE/ml2drender#conformance) gives the commands to prepare the fonts and repeat the native CI run. The installer checks SHA-256 digests for the three Ubuntu packages and for each font file. The CLI uses a fixed set of fallback glyphs from Noto Sans CJK JP, DejaVu Sans, Liberation Sans and the upstream Noto Serif CJK fixture. This checks glyph fallback and placement with reproducible inputs. The five existing pixel and HyAB limits still apply.

| Fixture | Differing pixels | GL JS limit |
| --- | ---: | ---: |
| `text-local-glyphs/cjk` | 55 | 480 |
| `text-local-glyphs/missing` | 46 | 480 |
| `text-local-glyphs/no-glyphs` | 50 | 480 |
| `text-local-ideographs/cjk-symbols` | 55 | 480 |
| `text-local-ideographs/font-fallback` | 214 | 256 |

## Track upstream bugs

Each known failure has a `kind`:

- `ours`: something we lack or get wrong.
- `intended`: we draw something else on purpose, although upstream is not wrong.
- `upstream-bug`: GL JS or Native is wrong and we do not copy it. `upstream` names the bug.
- `reference`: the image depends on the machine that drew it, or is out of date.
- `unexplained`: nobody has found the cause yet.

`upstream_bugs` describes each named bug once and links its GitHub issues and pull requests. Search for a report before adding a bug. Leave `links` empty if there is none. An override can name a bug too.

When the code copies a GL JS bug on purpose, put `GL JS quirk: <link>` in a comment there if the bug has an issue or pull request.

[upstream-bugs.yml](https://github.com/MIERUNE/ml2drender/blob/main/.github/workflows/upstream-bugs.yml) looks up all these links every Monday and fails if an issue was closed or a pull request was merged or closed. An issue closed as not planned does not count. Then check whether a newer fixture commit removes the exception, or whether the code can stop copying the bug. Run `node scripts/check-upstream-bugs.ts` for the same report.

## Run the same checks on WASM

After fetching the fixtures, run `rustup target add wasm32-wasip1` once and `pnpm test:render:wasm` with Node 26. The Rust fixture runner uses WASI for file access. Both targets replay the same camera, style, image and state operations. This includes cases outside the static styles compared by `scripts/compare-wasm.ts`. The WASM run also draws each final view twice.

Compare `target/test-report/wasm/render/` with `target/test-report/render/`. The same image gets the same hash on wasm32 and 64-bit native builds. Look at the per-reference pixel counts and HyAB errors if hashes differ. Each target must meet the same quality limits. Only repeated draws on the same renderer require identical pixels.

This tests the core with SIMD and the CLI's map options. Use the package tests and `pnpm test:parity` to check the JavaScript bindings and the `wasm32-unknown-unknown` build.

## Inspect a regression

Run `cargo run --release --locked -p ml2drender-cli -- render-tests <id>`. The runner writes images in `target/test-report/render/<id>/` when the GL JS comparison fails **or** no reference meets both local limits. A case can still have status `pass` in `results.json` when the local policy fails the run.

- `actual.png` and `expected.png` show the compared region. The diagnostic reference has the fewest mismatches. Ties use the lowest HyAB sum and then reference hash, as in `scripts/hyab.py`. A paired CI report can still use the base commit's reference.
- `diff.png` uses pixelmatch 8 colors. Red pixels count against the GL JS tolerance. Yellow pixels exceed the threshold but are excluded as AA.
- `hyab.png` shows the distance at every pixel including AA. Black means zero or below display precision. Gray is `round(255 × sqrt(distance))`, capped at white. This fixed scale makes small color shifts visible across runs. Use `hyab.json` for unquantized totals and RMSE.

The standalone command `ml2drender compare a.png b.png [threshold]` prints the mismatch count. It exits with status 2 for unreadable inputs, different dimensions or a threshold outside 0 to 1.

## Checking the comparator

Run `cargo test --release --locked -p ml2drender-cli`. The mask tests cover alpha over the checkerboard, cropped edges, a shifted stroke and changes below the pixel threshold. For an upstream upgrade, regenerate the expected masks with the pinned JS pixelmatch package. Pass the two RGBA buffers, a fresh Uint8Array of the same length, the test dimensions and `{threshold}`. Check red and yellow positions separately, including the first and last rows.

For a full comparison, run both builds against the same pinned fixtures with `ML2D_VERIFY_REUSE=1` and save each report before the next run. Compare `results.json`, `hyab.json`, and the existing failure images. The timings in `reuse.json` vary, so compare the case IDs and errors there.

## Initial baseline

On 2026-12-21 the unmodified renderer at 629f45d compared 1,204 upstream fixtures. Another 662 were skipped. Of the 1,193 passes, 964 met both defaults and 229 needed overrides. The 11 known failures were measured separately. The 11 projected snapshots are outside these counts.

The initial overrides preserve the measured 629f45d behavior pending review. The default caught four changes between f6155b0 and 629f45d that still passed upstream. Three had zero mismatched pixels on both commits.

To reproduce, use the pinned GL JS e99b5ba fixtures and run the following on a clean 629f45d checkout with Rust 1.100 on macOS arm64.

```sh
ML2D_VERIFY_REUSE=1 cargo run --locked --release -p ml2drender-cli -- render-tests
```

Compare target/test-report/render/hyab.json with the test-summary artifact from [Linux CI](https://github.com/MIERUNE/ml2drender/actions/runs/50656746127). For each reference, multiply diff by width × height and round to the nearest integer. Compute RMSE from squares divided by that same area. Counts agreed for every reference, and the maximum RMSE difference was below 5e-9. For each case use the reference with fewest differences, breaking ties by the lower of the two-platform worst RMSE values. Round the larger platform RMSE up to six decimal places and store only limits above the default. This is a one-time migration. Replacing the configuration with each new run would hide regressions.
