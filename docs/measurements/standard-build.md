---
type: Measurement
title: "Standard Wasm, building layers and camera zoom"
status: stable
---

# Standard Wasm, building layers and camera zoom

Measured on 2027-01-02 on arm64 macOS with Node 26.13.0 and Rust 1.100.1. The source is `ff6331a45` from [#946](https://github.com/MIERUNE/ml2drender/pull/946), which exposes pitch to the Node scripts. The Wasm sources match `684be6831`. All builds used the same Wasm profile, target and linker flags. Gzip is Node's `gzipSync` at level 9.

| Features | Raw bytes | Gzip bytes | Gzip difference |
| --- | ---: | ---: | ---: |
| Standard | 5,177,111 | 1,985,948 | 0 |
| Standard plus `cpu-extrusion` | 5,503,797 | 2,119,419 | +133,471 |
| Without `extra-encoders` | 4,995,875 | 1,930,477 | −55,471 |
| Browser WebGPU with CPU building fallback | 6,755,518 | 2,615,889 | +629,941 |

The standard build leaves 514,052 bytes under the 2,500,000 byte gzip budget. The [artifact check](https://github.com/MIERUNE/ml2drender/pull/943) found no GPU exports. The browser variant exceeds the standard budget by 115,889 bytes.

Removing optional encoders saved 2.8%. A separate encoder would also need a loader and an image transfer. The [projection experiment](../issues/wasm-modules.md#which-bytes-could-move) measured export removal on an earlier build. SVG and GLB writers live in the CLI and contribute no exports to this module.

## What changes when the CPU draws buildings?

Enabling `cpu-extrusion` adds 6.7% compressed. It fits the budget, but styles with building layers can change substantially in appearance, time and memory. A decision about enabling it by default should account for those costs and any subsequent optimizations.

The [comparison](standard-build.mjs) alternates zoom by 0.01, discards three warmup draws and reports the upper median of ten calls in milliseconds. The timings below span two runs on a shared development machine. They are sensitive to system load and compilation, so small differences should be treated as noise. The image comparison uses the last draw at the original zoom. Memory is the final size of Wasm linear memory in MiB. It excludes the JavaScript heap.

| Case | Standard ms | Buildings ms | Standard MiB | Buildings MiB | Changed RGBA pixels |
| --- | ---: | ---: | ---: | ---: | ---: |
| Berlin without a building layer | 1.45–1.95 | 0.75–0.97 | 6.6 | 6.6 | 0 |
| Berlin, level | 0.75–0.79 | 17.90–34.56 | 6.6 | 20.4 | 710,962 |
| Berlin, 60° | 6.57–6.80 | 38.93–91.80 | 11.1 | 54.0 | 712,116 |
| GL JS fill-extrusion-color/default | 0.20–0.28 | 0.73–1.15 | 2.7 | 3.3 | 38,584 |

Berlin uses four local z14 vector tiles, zoom 15, 1024 × 1024 pixels, 25 m buildings and shadow intensity 0.6. Other tile requests return missing. A tilted view of a larger area can need more memory. The GL JS case uses the existing style at zoom 18 and pitch 60°. Changed pixels count the effect of enabling a layer, not errors against a reference image.

## Zoom with the decoded tiles held fixed

The [zoom replay](zoom-passes.mjs) uses the browser WebGPU module for both paths. It moves from zoom 15 to 14.51 over Berlin with fill and line layers at 768 × 768. The first ten frames warm the cache. The last 40 needed no tile requests. Their upper median times in milliseconds were as follows.

| Path | Set view and check resources | Produce and copy frame |
| --- | ---: | ---: |
| CPU, keep buckets | 0.022–0.028 | 4.650–4.999 |
| CPU, rebuild buckets | 0.031–0.033 | 6.218–8.871 |
| WebGPU command preparation | 0.003–0.005 | 0.104–0.131 |

All 40 pairs of CPU pictures were byte-identical. Disabling bucket retention added 1.22 ms and 4.22 ms to the two frame medians, including the cost of retiring the buckets. The command path ends before submission to the GPU. It cannot predict presentation latency. These are local samples with no labels, resource delays or browser queue.

## Reproduce

Use the MapLibre render fixtures under `fixtures/render`. Run on the revision above, before changes to the default feature set. To check a build that should render the same pixels in all four cases, run `node docs/measurements/standard-build.mjs path/to/alternate.wasm --same-rendering`.

Use the local render fixtures. Run each build before copying its artifact since Cargo reuses the output path.

```sh
pnpm build:wasm
cargo rustc --locked -p ml2drender-wasm --features cpu-extrusion --target wasm32-unknown-unknown --profile wasm -- -C link-arg=--compress-relocations
cp target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm target/measure-final-buildings.wasm
node docs/measurements/standard-build.mjs
cargo rustc --locked -p ml2drender-wasm --no-default-features --target wasm32-unknown-unknown --profile wasm -- -C link-arg=--compress-relocations
pnpm build:wasm:webgpu
node --input-type=module -e '
  import { readFileSync } from "node:fs";
  import { gzipSync } from "node:zlib";
  for (const path of process.argv.slice(1)) {
    const bytes = readFileSync(path);
    console.log(path, bytes.length, gzipSync(bytes, { level: 9 }).length);
  }' target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm packages/ml2drender/wasm/ml2drender_webgpu.wasm
node docs/measurements/zoom-passes.mjs
```
