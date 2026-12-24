---
type: Measurement
title: "Reactive map updates over Wasm"
status: stable
---

# Reactive map updates over Wasm

Measured on 2026-12-22 with [ml2drender `bd5e4e1`](https://github.com/MIERUNE/ml2drender/tree/bd5e4e1b2ae04b1a0b1684ed866dd90cefec3201) and its pinned ml-style-vm `23b1c98`. This experiment tests the application boundary proposed in [ADR 0002](https://github.com/MIERUNE/ml-style-vm/blob/833b0280710a728a5d7ed1e4e47be3052ca1dd3f/docs/adr/0002-reactive-state-and-control-api.md). The [native layer measurements](https://github.com/MIERUNE/ml-style-vm/blob/833b0280710a728a5d7ed1e4e47be3052ca1dd3f/docs/measurements/layer-edits/README.md) cover compilation inside the VM.

## What should a binding send?

Keep stable references to unchanged parts of the style. Capture mutable inputs at the component boundary. On these fixtures, comparing an equal snapshot with shared subtrees took 5.54 µs for Liberty and 28.04 µs for Americana. Comparing a fully independent copy took 86.83 and 2,849.63 µs, even with the cost of making the copy excluded. All four cases made zero Wasm calls. Equal values alone do not guarantee a cheap update.

The [prototype](update.mjs) accepts immutable JSON snapshots, one at a time. It submits one `editLayers` batch for paint, layout, filter and zoom changes on fixed layers. Structural changes and edits in styles with legacy `ref` layers use `setStyle` because the [editor freezes inheritance](https://github.com/MIERUNE/ml-style-vm/blob/833b0280710a728a5d7ed1e4e47be3052ca1dd3f/docs/usage.md#apply-a-batch-of-layer-edits). A rejected update leaves the previous comparison base intact.

### Warm renderer

Each cell under the style names shows p50 / p95 in microseconds for the snapshot path. The byte columns are mean input payloads per update.

| Input | Liberty | Americana | Batch bytes, both styles | Full style bytes, Liberty / Americana |
| --- | ---: | ---: | ---: | ---: |
| Equal paint and filter, shared base | 5.54 / 19.37 | 28.04 / 50.87 | 0 | 28,717 / 1,142,017 |
| Equal records, no sharing | 86.83 / 133.25 | 2,849.63 / 19,751.17 | 0 | — |
| Radius 5 ↔ 11 | 21.17 / 44.17 | 78.58 / 394.75 | 67.5 | 28,717.5 / 1,142,017.5 |
| Filter rank 1 ↔ 2 | 21.25 / 47.71 | 101.42 / 463.33 | 64 | 28,717 / 1,142,017 |
| Radius and filter together | 28.37 / 59.75 | 120.88 / 1,030.33 | 130.5 | 28,717.5 / 1,142,017.5 |

For every nonempty change, both the direct batch and the snapshot path submitted the same number of bytes. Each made three calls into Wasm to allocate, apply and release the buffer. Full replacement also made three calls, with the entire style as payload. The two-input change used a single batch. Fractional byte counts average the two directions of a toggle.

### After cache expiry

The [binding retains prior batches](https://github.com/MIERUNE/ml2drender/blob/bd5e4e1b2ae04b1a0b1684ed866dd90cefec3201/packages/ml2drender/src/index.ts#L440-L473) and [replays them on a new handle](https://github.com/MIERUNE/ml2drender/blob/bd5e4e1b2ae04b1a0b1684ed866dd90cefec3201/packages/ml2drender/src/index.ts#L703-L729). In a [separate check](expiry.mjs) with a controlled clock, the radius ended at its original value. Advancing time by the five-minute TTL and drawing once replayed 0, 10, 100 and 1,000 batches respectively after the same number of changes on each style. The last case transferred 67,500 bytes of edit JSON in addition to rebuilding the style. The frames before and after expiry matched the original frame byte for byte. See [counts](expiry.csv).

### Bounded replay

A follow-up compared ml2drender `12e1833` with [ml2drender #271](https://github.com/MIERUNE/ml2drender/pull/271) at `541cbe9` using the same compiled Wasm. The TypeScript bindings now keep the last successful write to each layer field. They discard writes that restore the base value. Legacy `ref` layers retain explicit resets because the inherited value can be absent from the child's JSON. Restoring a handle requires at most one batch.

Both styles gave identical counts. Byte counts cover edit JSON only.

| Radius changes | Final radius | Previous batches / bytes | Updated batches / bytes |
| ---: | ---: | ---: | ---: |
| 0 | 5 | 0 / 0 | 0 / 0 |
| 10 | 5 | 10 / 675 | 0 / 0 |
| 100 | 5 | 100 / 6,750 | 0 / 0 |
| 1,000 | 5 | 1,000 / 67,500 | 0 / 0 |
| 1,001 | 11 | 1,001 / 67,568 | 1 / 68 |

The probe checks the last live frame against the initial frame or a fresh render of radius 11, then checks the rebuilt frame against the live frame. All ten cases passed for [the previous binding](expiry-before.csv) and [the updated binding](expiry-after.csv). The renderer package tests also cover a rejected batch, property removal, shared compiled styles, inherited filters and a zero TTL on both backends. Live edits still reach the active renderer individually. The size of the remaining batch depends on the distinct fields and values that survive.

### Framework checks

[React and Svelte](bindings.mjs) use the same updater and a prewarmed renderer per test. On both styles the following checks passed.

- React Strict Mode ran the mount effect twice. Another 100 renders with fresh equal paint, filter and global state objects made zero Wasm calls. Changing radius sent one batch. Changing only global state changed the color on the next draw without sending a style update.
- The [Svelte effect](binding.svelte.js) captured just the dynamic properties. Two writes to one filter element before a flush sent one 64-byte batch with the final value. A paint and filter change in one flush also sent one batch.
- An invalid paint value in a batch with a valid filter change preserved the original pixels. Removing and restoring the layer exercised full replacement. Updated frames matched fresh renders.

These checks cover sequential updates to a live renderer. Concurrent submissions, handle ownership across mounts, overlay namespaces, animation history and pointer latency remain open.

## Method

Node 26.13.0 on macOS arm64 with Rust 1.100.1, Wasm profile and SIMD enabled. The [fixture](fixture.mjs) adds a small inline GeoJSON source, a circle layer and a global color selector to each style. The view is 96 × 96 at zoom 7. The loader returns missing for all external resources. Only the inline points need to render for the visibility checks. The timing excludes drawing, framework scheduling, network requests and tile workloads.

The [probe](probe.mjs) compares snapshot submission, unconditional full replacement and a hand-written edit batch when the changed keys are known. It rotates the method order every pair of updates. Each process runs 12 warm-ups and 100 timed updates per case, through promise settlement. The unshared case reuses a prebuilt deep copy distinct from the applied snapshot. Each table entry is the median of three per-process nearest-rank percentiles. The raw [first](run-1.csv), [second](run-2.csv) and [third](run-3.csv) runs show substantial timing variability. For example, Americana replacement p50 for a radius change ranged from 31.9 to 82.2 ms. The counts and payloads were stable. Small timing differences between direct and planned edits do not establish a performance ranking.

A separate instrumented instance records calls and actual buffer lengths at the Wasm exports over four updates per case. Counters exclude the draws. The probe compares each resulting frame with a newly initialized renderer and checks that changing the inputs changes pixels. Timed instances run without instrumentation.

## Reproduction

Use a checkout of ml2drender at the revision above for `RENDERER` and a directory containing the two [pinned styles](styles.sha256) for `ASSETS`. Use absolute paths. Run from the ml2drender repository root.

```sh
set -e
D="$PWD/docs/render/measurements/reactive-map"
(cd "$ASSETS" && shasum -a 256 -c "$D/styles.sha256")
(cd "$RENDERER" && cargo build --locked -p ml2drender-wasm \
    --target wasm32-unknown-unknown --profile wasm)
node --test "$D/update.test.mjs"
node "$D/expiry.mjs" "$RENDERER" "$ASSETS"
for run in 1 2 3; do
    node "$D/probe.mjs" "$RENDERER" "$ASSETS"
done
```

To reproduce the replay comparison, run the build and `expiry.mjs` commands with `RENDERER` pointing to each ml2drender checkout in turn. The comparison uses `12e1833f8062474875d67947a60e966d3a54c48f` and `541cbe9969f6c23f483ef5f30684a35b1622e7aa`. The earlier [expiry run](expiry.csv) at `bd5e4e1` predates the 1,001-change case.

The optional framework check uses a temporary directory for dependencies.

```sh
work=$(mktemp -d)
cp "$D"/*.mjs "$D/binding.svelte.js" "$work/"
cd "$work"
npm install --ignore-scripts --no-save --no-audit --no-fund \
    react@19.3.1 react-dom@19.3.1 svelte@5.60.2 jsdom@31.0.1
node --conditions=browser bindings.mjs "$RENDERER" "$ASSETS"
```
