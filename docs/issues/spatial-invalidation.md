---
type: Issue
title: Spatial invalidation for interactive maps
status: draft
---

# Spatial invalidation for interactive maps

An edit or a pan should cost what it changes, not what the map contains. The renderer now meets that goal for some edits at a fixed camera. This issue records what it does, when it falls back to a full redraw, and what to try next. [ADR 0004](../decisions/0004-reactivity.md) defines what the user must see and be able to query. [ADR 0008](../decisions/0008-source-access.md) proposes that the cost of an edit follow the change, for any source. The choice of cache, spatial index and redraw strategy stays open.

## What works today

After the first interactive edit the renderer keeps the output pixels (straight RGBA), placed labels and query records of the settled frame. The next small edit marks the old and new footprints of the changed features as dirty rectangles. The renderer clears each rectangle before blending in premultiplied RGBA, replays the layers in style order and converts only that rectangle back to straight RGBA. The Wasm binding [shares the retained pixels](../measurements/edit-in-place.md#retained-output) until JavaScript copies the frame into an independent image. If a host keeps the Wasm output alive across a scroll, the renderer copies the pixels before modifying them.

Changing a global state override read by a filter can make a large set of features appear or disappear. The renderer redraws the whole view on that change. Once a caller changes an existing state override, the renderer can keep the settled frame for repeated draws at the same camera, including its query records. The initial state alone does not enable retention. Rebuilding the camera clears this trigger. The usual eligibility checks still apply, including the limit of 4,194,304 pixels (16 MiB of RGBA).

| Step | Pull request |
| --- | --- |
| Skip circles outside the clip before evaluating them | [#388](https://github.com/MIERUNE/ml2drender/pull/388) |
| Repaint dirty rectangles after an inline GeoJSON edit | [#390](https://github.com/MIERUNE/ml2drender/pull/390) |
| Reuse the query records of untouched layers | [#391](https://github.com/MIERUNE/ml2drender/pull/391) |
| Repaint dirty rectangles after a feature-state change | [#392](https://github.com/MIERUNE/ml2drender/pull/392) |
| Skip fills and lines outside the clip | [#398](https://github.com/MIERUNE/ml2drender/pull/398) |
| Keep pattern outlines inside the clip | [#400](https://github.com/MIERUNE/ml2drender/pull/400) |
| Derive dirty rectangles from painted extents instead of query records | [#402](https://github.com/MIERUNE/ml2drender/pull/402) |
| Accept sizes that vary by feature or by feature state when a state changes | [#403](https://github.com/MIERUNE/ml2drender/pull/403) |
| Update the internal tile and query records of edited features in place | [#408](https://github.com/MIERUNE/ml2drender/pull/408) |
| Find an in-place edit without building a table of all IDs | [#409](https://github.com/MIERUNE/ml2drender/pull/409) |
| Repaint dirty rectangles when a small source is replaced, with or without IDs | [#410](https://github.com/MIERUNE/ml2drender/pull/410) |

In the [fixed-camera replay](../measurements/edit-in-place.md), submitting and rendering a move took about 7 ms for a point in a collection of 100,000 visible points and about 1 ms for a marker in its own source. Both measurements exclude presentation.

### Replacing a small GeoJSON source

A moving marker can be a bare `Feature` without an ID. The session replaces its source data on each move. Since [#410](https://github.com/MIERUNE/ml2drender/pull/410), the renderer can reuse a retained frame by repainting the old and new footprints together. This also works for bare geometries and small collections without stable IDs.

Each version of the source must have at most 32 internal feature bounds, including world copies. Clustering or a symbol layer using the source forces a full redraw. The [usual fallback rules](#when-the-whole-frame-is-drawn) still apply. This limit applies only to whole-source replacements. A patch can change a few rows of a much larger collection.

### Recoloring a layer

Changing only the color or opacity of a fill, line or circle layer moves nothing. The renderer repaints the bounds of the layer's shapes in view. With more than 32 rectangles it follows their common bounds instead. During a `transition` it repaints the same area on each step, plus once more when the transition ends. If the layer covers too much of the frame, every step draws the whole frame and nothing is retained until the transition is over.

This covers `*-color` and `*-opacity` of these layers and the circle stroke. Other paint properties, including `fill-outline-color`, still draw the whole frame.

## When the whole frame is drawn

The renderer redraws everything when it cannot bound the change or when a partial redraw would save little.

- **Camera and output.** The camera changed outside an [eligible pan](#pans), the output size changed, the output is a tile or has a margin, the view uses the globe or another projection, the view extends past the edge of the world, or the frame exceeds 16 million pixels (64 MiB).
- **Style.** Any visible layer is a heatmap, has layer opacity below 1 or uses a blend mode other than normal.
- **Edited layers.** The change reaches a symbol layer or a fill with rounded corners. GeoJSON edits also fall back when a circle or line varies in size by feature.
- **Replaced sources.** Either version exceeds the [limit on internal bounds](#replacing-a-small-geojson-source), or the source is clustered.
- **Animation.** A symbol or raster fade is running, or a paint transition that does more than [recolor layers](#recoloring-a-layer).
- **Extent.** More than 24 feature states changed at once, more than 24 rectangles remain after merging, or they cover more than half of the frame.

Each rectangle repeats some work per layer, about 0.2 ms on a 22-layer city map at 800 × 600. At DPR 1, about 32 scattered rectangles cost as much as a full redraw there. The limit of 24 leaves a margin.

The first interactive edit also draws the whole frame unless an eligible pan has already retained it. Single images and tile servers keep no extra pixels. They do carry the code. The Wasm size deltas reported in #390, #391 and #392 add up to 54,721 bytes before compression.

[Frame reuse](frame-reuse.md) lists every kind of kept pixels and proposes one place to decide between them.

## Rules that must hold

**Painted extent is not query extent.** Queries test a line's buffered centerline. Its miter tips, square caps, blur and antialiasing reach further. Dirty rectangles once came from query records and left stale pixels when a corner lay just outside the view. Compute them from the painted extent and widen them when uncertain.

**Pixels and queries are separate results.** Correct pixels do not prove that queries are current. A fill whose pattern has no image paints nothing and returns no hits, so switching the pattern with feature state must refresh its query records although no size changed. #403 includes that fix. The same switch can arrive in one frame with an in-place edit, whose patch does not list the features the state changed. Compare both results with a fresh renderer.

**Source layout does not decide the redraw region.** The [source abstraction proposal](source-abstraction.md) separates retrieval units and drawing batches. The renderer chooses an index and the frame determines which pixels need work. An XYZ address must not be required to describe an edit. Candidate selection may include extra features but must never omit a contributor or change draw order.

**An index is optional.** A scan that rejects features by their bounds is correct for any collection and often fast enough. In [point experiments](../measurements/spatial-candidates.md) a coordinate scan supplied most of the saving, and building a grid for a single use cost more than scanning.

## What to try next

### Edits inside a large collection

Submission of a mutable collection can still [grow with the collection](../measurements/edit-in-place.md) because the session scans it to find the change. Compare the same edit through a mutable collection and [`FeatureSet`](../../packages/ml2drender/src/feature-set.ts) with stable IDs. Grow the collection tenfold while holding the visible features and the edit fixed. Measure the first edit and subsequent moves separately, including submission, query completion and presentation.

In-place updates apply to tiles with more than 256 features, when an edit changes at most 1,024 rows. A removed feature leaves an empty slot, so that the others keep their index, and an added one goes behind the others. Two cases still make the tile again: a feature that has to come between others, as when an older row enters from a neighboring tile, and empty slots that exceed both 256 and a quarter of the tile. In [moves of 100 and 1,000 parcels](../measurements/browser-map-webgpu.md#other-edits) the first case causes the slowest frames. Measure how often real drags trigger it.

An eligible tile can [replace individual polygons](../measurements/fill-bucket-patches.md) and [update lines](../../crates/core/src/render/line/patch.rs). Both paths need an unwarped view, a constant sort key and a bucket that keeps per-feature data. Fills also need square corners. A feature may gain or lose parts, or start or stop matching the filter. [Point labels](../../crates/core/src/symbol/layout/patch.rs) can reuse layout when the replacement preserves the ordering and the shared icon properties. Placement can still change elsewhere.

During a long drag, distinguish a tile rebuild from a bucket rebuild. The [bucket edit tracker](../../crates/core/src/render/patch.rs) accepts at most 1,024 distinct stale features. Its space check requests a rebuild when unused elements exceed both 4,096 and a quarter of the tracked length.

### Changes shared by several consumers

The GeoJSON update reports changed rows with old and new bounds. [`apply_geojson_update`](../../crates/core/src/source.rs) attempts each affected tile independently. A small neighbor can rebuild while the large tile keeps its [eligible buckets](../../crates/core/src/render/bucket.rs). CPU circles read the source points when drawn.

The WebGPU prototype uses a bounded [change log](../../crates/core/src/render/changes.rs) to update retained geometry. Exercise a drag across a tile boundary with skipped frames, a feature-state change and an undo. Compare RGBA and ordered hits with a fresh renderer after each presented frame. Count tile rebuilds, bucket patches and bytes uploaded, including when a consumer falls behind the log.

### Pans

In the browser demo, a north-up Mercator pan keeps the logical camera exact. While moving, the continuous renderer rounds the cumulative displacement from the last settled view to whole output pixels. At DPR 2 this gives half-CSS-pixel steps and a maximum error of 0.25 CSS pixels per axis. The worker sends the origin and integer displacement to Wasm together with the logical view. Both panes use the driving map's motion state. When motion ends, the renderer uses the exact center again. Ordinary `renderView` calls still use the requested center.

The first eligible shift arms retention. Subsequent shifts can move the overlapping pixels and repaint the exposed strips. For direct pans the core projects from a fixed origin, scales to output pixels, then subtracts the integer offset. Both samples must have the same origin. For ordinary progressive views the core still checks that the projected shift is exactly integral. Even a few billionths of a pixel changed one channel at the edge of a circle.

Direct pans can reuse circles, fills including antialiased and patterned fills, and solid or dashed lines. They compute thin stroke distances independently of the clip and resolve outline ties in the original coordinate system. Ordinary progressive pans retain the narrower eligibility rules for circles and solid fills without antialiasing. Rounded fills, line gradients and patterns, raster layers and patterns on the background still prevent reuse.

Without symbols the renderer checks that neither fade clock has history to advance. If all symbols are above the geometry, the renderer can retain the pixels below them, then place and draw the symbols across the whole viewport. An edit discards the background and any pending shift. The next eligible explicit pixel pan seeds a new background. While seeding or scrolling it, the renderer skips retention of the complete frame. Once the gesture ends, the exact view can retain a settled frame for the next edit.

Ordinary pans skip background reuse after an edit or with queries enabled. Explicit pixel pans with queries rebuild the full viewport index in style order before appending hits from the new symbol placement. See the [Berlin replay after hover](../measurements/pan-regions.md#pixel-pans-after-hover).

The [first fractional DPR replay](../measurements/pan-regions.md#fractional-dpr-and-road-edges) fell back to a full draw whenever the tile cover changed. The [boundary experiment](../measurements/pan-regions.md#crossing-tile-boundaries) widens only the affected edge strips on direct pans. Tile masks clip fills and lines. Circles can reach past a tile edge, so the strips include their radius, stroke and translation. The renderer falls back when it cannot bound the reach, a cached missing tile could expose a parent, or the strips cover more than half the output. A glyph-only preview can preserve the background during motion. Changing geometry still invalidates it.

### Labels, projections and output

Moving a label can change collisions far from the edit, so symbol layers need a rule for how far placement changes spread. Projected views need painted bounds in output space, including both sides of a seam. For stationary edits, `reusePixelBuffer` can patch dirty rectangles into a retained host buffer. On pan frames, reusing the host buffer via `out.set(bytes)` measured faster in V8 than shifting in place with `copyWithin` plus patching vertical strips. The [canvas adapter](../../packages/ml2drender/src/browser.ts) supplies a pan origin to the [Wasm backend](../../packages/ml2drender/src/wasm-backend.ts). The [Canvas replay](../measurements/edit-in-place.md#canvas-updates) uses the changed rectangles to reduce uploads for stationary edits. The [continuous demo](../measurements/edit-in-place.md#continuous-pans) keeps bitmap transfers for navigation.

## Decision criteria

Compare each candidate with a full redraw under identical timed inputs. Include reversals, overlapping features, tile crossings, late resources, rotation and high DPR. Check RGBA, animation flags and the queries of the presented frame after every step. A difference of one channel value fails exact reuse unless it is explained and accepted.

Measure from input to presentation as well as inside Wasm. Report p50 and p95, how often real interactions qualify, peak Wasm memory, retained bytes and the growth of the Wasm binary. Check cold renders and independent tiles for regressions. Keep the full redraw if eligibility is rare or the net gain disappears.

Consider a separate ADR only if several workflows need a common contract for reporting affected regions, retaining surfaces or updating queries. A private drawing path needs only measurements and regression tests.
