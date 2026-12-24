---
type: Measurement
title: "Wasm projection batches"
status: stable
---

# Wasm projection batches

Albers Equal Area, Lambert Conic Conformal, nonpolar Lambert Azimuthal Equal Area and Polar Stereographic share a two-lane longitude calculation. The existing exact-key latitude cache still receives points in input order. The scalar path handles odd tails, large or nonfinite angles and reduction ties where rounding to even can disagree with the scalar kernel.

## Measurement

`crates/core/examples/projection_rows.rs` runs `Warp::world_to_screen_batch` on 4,097 points, including input copy and screen mapping. It compares every coordinate with individual projection, also checking quadrant boundaries, extra world copies, large values and nonfinite inputs. Finite values must match bit for bit. The example accepts NaNs in the same positions.

The world and local cases revisit 32 Mercator rows across 360° and 18°. The varying case cycles through 4,096 rows across 360°, putting pressure on the 512-slot cache. Each time is the median of 11 runs of 32 batches. On macOS arm64, Rust 1.100.1, Node 26.13.0, we warmed up both builds and alternated their order over 12 pairs. The entries are the median per-pair throughput ratios relative to `a183e15`. Larger values mean faster processing.

| Projection | World | Local | Varying latitude |
| --- | ---: | ---: | ---: |
| Albers Equal Area | 1.50× | 1.44× | 1.14× |
| Lambert Conic Conformal | 1.42× | 1.37× | 1.05× |
| Lambert Azimuthal Equal Area | 1.28× | 1.22× | 1.05× |
| Polar Stereographic | 1.50× | 1.43× | 1.08× |

The latitude calculation still dominates when most rows miss the cache. These measurements cover the projection batch alone. Frame time also depends on how much geometry reaches the batch and how much rasterization it requires.

## Render checks

With the same fixtures, all 1,407 Wasm render hashes and 1,396 HyAB comparisons matched `a183e15`. All 11 projected snapshots passed. Both native and Wasm reported 1,382 GL JS passes, 14 known failures within the existing baseline and 470 skips. Reuse checks succeeded on all 1,407 renders. Neither coverage nor thresholds changed.

## Reproduction

Run in the repository root with the wasm32-wasip1 target and the render fixtures available. The first round warms up both Wasm modules. Compare times in the remaining rounds by projection and case.

```sh
git worktree add --detach ../rows-before a183e15
cp crates/core/examples/projection_rows.rs ../rows-before/crates/core/examples/
for dir in ../rows-before .; do
  (cd "$dir" && cargo build --locked --profile wasm --target wasm32-wasip1 \
    -p ml2drender --example projection_rows)
done
node --input-type=module <<'JS'
import {readFileSync} from 'node:fs';
import {WASI} from 'node:wasi';
const path = 'target/wasm32-wasip1/wasm/examples/projection_rows.wasm';
const builds = ['../rows-before', '.'].map(dir =>
    [dir, new WebAssembly.Module(readFileSync(dir + '/' + path))]);
for (let i = 0; i < 13; i++) {
    for (const [name, module] of builds) {
        console.log(i, name);
        const wasi = new WASI({version: 'preview1'});
        if (wasi.start(new WebAssembly.Instance(module, wasi.getImportObject()))) throw new Error(name);
    }
    builds.reverse();
}
JS
```

Run the following in both checkouts with the same fixture directory, then compare `results.json` and `hyab.json` by case ID under `target/test-report/wasm/render`. Check each entry of `reuse.json` for errors.

```sh
cargo build --locked -p ml2drender-cli --profile wasm --target wasm32-wasip1
node scripts/render-wasm.ts
ML2D_VERIFY_REUSE=1 cargo run --release --locked -p ml2drender-cli -- render-tests
```
