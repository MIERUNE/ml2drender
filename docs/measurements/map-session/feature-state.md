---
type: Measurement
title: "Feature state transfers in MapSession"
status: stable
---

# Feature state transfers in MapSession

A map can have thousands of selected features while only one changes at a time. The application still supplies the complete selection on each submission. A session compares it with the last selection successfully applied to the renderer that will draw the frame. Several submissions can occur between draws, and overlapping renders can use different renderers.

## What crosses the boundary

The [probe](feature-state.mjs) draws a local point with ID 42 on a 64 × 64 map. The selection has 1,000 or 10,000 entries, each with a boolean `selected`. It draws the initial snapshot, submits the same references and explicitly redraws, toggles 42, then removes that entry. Each frame matched a fresh full render byte for byte. The center changed from red to blue on the toggle. No feature-state setter ran during submission.

The table shows UTF-8 bytes passed to feature-state setters per draw. Wasm and Node gave the same counts. An overlay named `pins` has longer source names after composition. Zero means no setter call. Every other cell represents one call.

| Selection | Entries | First draw, both | Equal redraw, before → after | Toggle, before → after | Remove, before → after |
| --- | ---: | ---: | ---: | ---: | ---: |
| Base | 1,000 | 49,891 | 49,891 → 0 | 49,892 → 51 | 49,842 → 37 |
| Base | 10,000 | 508,891 | 508,891 → 0 | 508,892 → 51 | 508,842 → 37 |
| Overlay | 1,000 | 65,891 | 65,891 → 0 | 65,892 → 67 | 65,826 → 53 |
| Overlay | 10,000 | 668,891 | 668,891 → 0 | 668,892 → 67 | 668,826 → 53 |

## Time from submission to RGBA

One local run on macOS arm64, Node.js 26.13.0, Rust 1.100.1, compared [`fb986ec`](https://github.com/MIERUNE/ml2drender/tree/fb986ecc87a35c7663c95500859f853475fa7d7b) with this revision. Each process alternated the one-ID toggle on immutable inputs for 12 warm-ups and 100 timed updates per size. Times include JS capture, comparison, transfer and drawing. They exclude input construction, I/O, instrumentation and the pixel assertion. Read these as costs for this small scene. The number of state entries varies independently of the number of visible points.

| Binding and selection | 1,000 p50 / p95 ms before | After | 10,000 p50 / p95 ms before | After |
| --- | ---: | ---: | ---: | ---: |
| Wasm base | 0.892 / 1.023 | 0.081 / 0.118 | 9.112 / 9.649 | 0.537 / 0.793 |
| Wasm overlay | 1.280 / 1.563 | 0.149 / 0.235 | 12.922 / 13.632 | 1.089 / 1.696 |
| Node base | 0.834 / 1.029 | 0.105 / 0.192 | 8.978 / 9.943 | 0.546 / 0.716 |
| Node overlay | 1.230 / 1.427 | 0.164 / 0.292 | 12.865 / 13.775 | 1.195 / 1.639 |

The local Wasm module grew from 4,384,142 to 4,395,283 bytes (+0.25%).

## Bounds and recovery

A changed array still costs a linear scan in JavaScript. Stable key order avoids building another index after the first uniqueness check. Reordering uses scoped source, source layer and stringified ID. A patch replaces the entire record for one key, including property removal. An explicit null state in the internal patch deletes a record. Public snapshots still require objects. Duplicate entries retain the full snapshot's ordered property merge.

Rust validates the whole patch before mutation. A renderer-local revision identifies the base. A mismatch triggers a full retry. New handles, style replacement, duplicate keys, dense changes and older binaries also use full replacement. The direct `MapRenderer` API still serializes mutable inputs synchronously. See the [earlier unchanged JSON optimization](../feature-state-resend.md).

## Reproduce

Build each checkout with the [package checks](README.md#package-checks). Set `PROBE` to the absolute path of this revision's `feature-state.mjs`. Run the following in each checkout root. The script loads the local bindings and binaries from the current working directory.

```sh
node "$PROBE"
node "$PROBE" --overlay
node "$PROBE" --native
node "$PROBE" --native --overlay
```

Repeat with `--time` to disable counters and print timing percentiles.
