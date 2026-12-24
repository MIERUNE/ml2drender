---
type: Measurement
title: "Style updates at the TypeScript session boundary"
status: stable
---

# Style updates at the TypeScript session boundary

On 2026-12-23 we ran [the session probe](session-probe.mjs) with Node 26.13.0 on macOS arm64 and [ml2drender at 250562f](https://github.com/MIERUNE/ml2drender/tree/250562fbb50d22fe93c270d33fda1ef7008c672f). It uses the actual TypeScript session and a recording backend. Each row starts a new session, applies the initial snapshot, then counts the UTF-8 bytes in the JSON arguments of the second submission. A dash means no call.

The synthetic base has 384 background layers. The overlay adds one circle layer, a state declaration and an inline GeoJSON point with a 1 MiB ASCII label. The data update moves the point by one degree. The default and the override are separate inputs. The layer uses a constant radius so the state key has no consumers. All submissions use immutable mode.

| Change | validateOverlay | setStyle | editLayers |
| --- | ---: | ---: | ---: |
| Mount before layer 8 | 224 | 1,076,885 | — |
| Unmount | — | 27,959 | — |
| Move anchor from layer 8 to 16 | — | 1,076,885 | — |
| Change GeoJSON data | 224 | 1,076,885 | — |
| Change declared default | 224 | 1,076,885 | — |
| Change runtime override | — | — | — |
| Change radius | — | — | 86 |
| Remove radius | — | — | 89 |
| Declare a null radius | 227 | 1,076,888 | — |
| Submit identical snapshot | — | — | — |

[Overlay validation](https://github.com/MIERUNE/ml2drender/blob/250562fbb50d22fe93c270d33fda1ef7008c672f/packages/ml2drender/src/overlays.ts#L208-L220) already [replaces inline data with an empty collection](https://github.com/MIERUNE/ml2drender/blob/250562fbb50d22fe93c270d33fda1ef7008c672f/packages/ml2drender/src/api.ts#L866-L882). The [full replacement path](https://github.com/MIERUNE/ml2drender/blob/250562fbb50d22fe93c270d33fda1ef7008c672f/packages/ml2drender/src/session.ts#L249-L266) serializes the entire composed style even for an anchor move. This experiment observes routing and payloads. The backend accepts every call, so it does not establish validation outcomes, actual Wasm traffic, execution time, bucket reuse or pixel equivalence. No draw runs.

A separate control moves one unchanged base layer from index 5 to 378 (zero-based) while reusing the caller's layer objects. The [capture function](https://github.com/MIERUNE/ml2drender/blob/250562fbb50d22fe93c270d33fda1ef7008c672f/packages/ml2drender/src/snapshot.ts#L8-L46) compares array elements by position. Only 10 of 384 captured layer objects retain their identity by ID. This measures JS references only. Overlay anchor changes use a separate composition path.

## Move prototype, 2026-12-23

With the same inputs and the local renderer patch on 250562f, the anchor change sent one 112-byte `editLayers` patch. The direct move kept all 384 captured layer references and avoided a full replacement. The revision envelope increased the radius change from 86 to 126 bytes and removal from 89 to 129 bytes. All other rows stayed the same. In particular, a change to inline data or a default still serialized 1,076,885 bytes, and explicit null still used the full path. The recording backend measures JSON payloads, excluding Rust work and rendering time.

## Inline GeoJSON prototype, 2026-12-23

Repeat the probe with the data patch applied after the move prototype. The small case moves the 1 MiB label into an unchanged base source and leaves an empty label on the moving point. The large case keeps the label in the moving source as in the original table. Both cases use the same local source ID in the overlay. The small case also uses it in the base.

| Change | Original validateOverlay | Original setStyle | Prototype editLayers |
| --- | ---: | ---: | ---: |
| Small data only | 224 | 1,077,062 | 250 |
| Large data only | 224 | 1,076,885 | 1,048,826 |

Each prototype update made one call. The complete replacement payload for the changed source still crosses the binding. Changing only its coordinates does not produce a per-feature delta. A source option, URL or declared default change still uses the complete style. The anchor move stays at 112 bytes. The renderer repository records separate through-render timings in [session measurements](../map-session/README.md).

## State default prototype, 2026-12-23

Apply the state patch on top of the inline data prototype. The overlay declares a `size` key. A simple declaration has exactly one field, `default`. The richer case adds `description` and keeps the full document path.

| Operation | Original validateOverlay | Original setStyle | Prototype editLayers |
| --- | ---: | ---: | ---: |
| Add a declaration | 224 | 1,076,885 | 109 |
| Change the default from 4 to 7 | 224 | 1,076,885 | 109 |
| Set a literal null | 227 | 1,076,888 | 112 |
| Remove the declaration | 204 | 1,076,838 | 106 |

Each of these updates sent exactly one edit batch. The richer record sent 247 bytes to overlay validation and 1,076,908 bytes to style replacement in both versions. Changing the runtime override alone still made no call during submission. This probe measures wire sizes with no reader of `size`. The [VM measurement](https://github.com/MIERUNE/ml-style-vm/blob/833b0280710a728a5d7ed1e4e47be3052ca1dd3f/docs/measurements/structural-edits/README.md) and the renderer's [session measurements](../map-session/README.md) use a visible property reader.

## Overlay membership, 2026-12-23

The `small` cases put the 1 MiB label in an unchanged base source and mount a point with an empty label. The other pair puts it in the overlay itself. All four cases include the same scoped default and anchor.

| Change | Original validateOverlay | Original setStyle | Prototype editLayers |
| --- | ---: | ---: | ---: |
| Small mount | 224 | 1,077,062 | 526 |
| Small unmount | — | 1,076,711 | 216 |
| Mount with a 1 MiB label | 224 | 1,076,885 | 1,049,102 |
| Unmount with a 1 MiB label | — | 27,959 | 216 |

Each revision in the prototype made a single edit call. Adding a source transfers its own payload once. No existing source data crosses the binding for these membership changes. These are serialized JSON byte counts.

## Reproduction

From the ml2drender repository root, set `RENDERER` to a checkout containing the revision above. Node loads the TypeScript files directly.

```sh
work=$(mktemp -d)
git -C "$RENDERER" archive 250562fbb50d22fe93c270d33fda1ef7008c672f \
  packages/ml2drender/src | tar -x -C "$work"
node docs/measurements/structural-edits/session-probe.mjs "$work"
# Repeat with the renderer prototype in the working tree.
node docs/measurements/structural-edits/session-probe.mjs "$RENDERER"
```

For native compilation time on a real style see the [Americana and Liberty measurements](https://github.com/MIERUNE/ml-style-vm/blob/833b0280710a728a5d7ed1e4e47be3052ca1dd3f/docs/measurements/structural-edits/README.md).
