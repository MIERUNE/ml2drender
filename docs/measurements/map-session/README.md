# MapSession verification

Tested on macOS arm64 with Node.js 26.13.0 and Rust 1.100.1, 2026-12-22.
The implementation covers style, view, state and [displayed coordinates](../../interactive-map-api.md) from
[ADR 0002](https://github.com/MIERUNE/ml-style-vm/blob/89f818d388cba46aed3e89ed041b0593caec16f8/docs/adr/0002-reactive-state-and-control-api.md).
The session also composes scoped overlays and runtime images. The host handles gestures.

## Package checks

The [feature-state probe](feature-state.md) separates submission from drawing.
It compares transfer sizes and rendered pixels for direct and scoped selections.

The [shared tests](../../../packages/ml2drender/tests/session.ts) exercise both backends.
With red applied, submitting blue and red without awaiting blue yields
`superseded` and `unchanged`. Pixels stay red. An invalid batch preserves
the earlier frame and view. An unresolved download cannot delay a replacement.
A late failure from the earlier draw produces no frame.
With cache TTL zero the tests change projection through global state. They
verify the projected point against a red circle in the actual RGBA buffer,
check hidden globe coordinates, retry a throwing draw, and keep saved camera
queries usable after renderer disposal.

The [rendered feature tests](../../../packages/ml2drender/tests/queries.ts) cover
point, box and viewport queries, state-driven radius and stroke, scoped IDs,
cross-tile ordering, translated and hidden circles, repeated worlds, anonymous
features and globe alignment. They keep A queryable after rendering B and
after a failed presentation of B. Wasm also checks a second presentation of
one revision after a resource arrives. Rust tests check vector attributes unused
by paint, source layer, exact 64-bit IDs and promotion after a style change.

Fill tests cover holes, boxes crossing edges, multipolygons, constant paint,
transparent translated overlays and ordering with circles. They compare every
RGBA byte with indexing on and off. For opaque fills with antialiasing disabled,
they also compare hits at pixel centers with the alpha channel on a 96 × 80 grid.
Seven views each in Mercator and globe give 107,520 checks per binding, including
rotated tiles and polygons crossing the horizon. Rust tests enable picking after
an ordinary draw and check buffered vector tiles. A point near the seam matches
one tile while a box across the seam returns both fragments.
For a 32 px `fill-translate` transition over one second, Rust keeps the indexes
from 0, 500 and 1,000 ms. After the transition ends, each index must still match
the pixels from its own frame at offsets 0, 16 and 32 px respectively.

Line tests compare RGBA bytes with picking on and off. They exercise a thin
line that grows with feature state and shrinks again, disconnected paths,
polygon outlines, scoped transparent strokes and ordering with fills and
circles. For a 6 px stroke with a 4 px offset and viewport translation, they
sample the center and 0.05 px on either side of both edges at seven bearings
and three pixel ratios (105 checks per binding).
Rust also checks tile ownership at a seam and compares the query
buffer to the drawn stroke at 0, 500 and 1,000 ms as width changes from 4
to 12 px and offset from 0 to 16 px. A globe test picks a line crossing
the antimeridian with the camera centered at 180°, −180° and 165°.

Symbol tests use an [in-memory sprite and glyph](../../../packages/ml2drender/tests/symbol-resources.ts).
They check collision rejection, ignored placement, shared layout, sort keys,
viewport order after rotation, optional icons blocked by an overlay,
icon and text deduplication, variable anchors, line labels and translated
icons on Mercator and globe views. Each draw is compared byte for byte with
queries disabled. Rust tests verify promoted IDs and unstyled attributes on
a vector tile, then sample a symbol entering and leaving its zoom range during
100 ms fades. Only the current placement receives hits.

The [Wasm tests](../../../packages/ml2drender/tests/ergonomics.ts) count calls
through the module exports. They check one initializer for overlapping
submissions, zero calls for 100 equal inputs and a view/state update,
one batch for two paint changes, one batch for a reorder, and full
replacement when a patch arrives with a stale base revision.
They also check clock forwarding and a replacement source with the same URL,
and that a camera change during a draw shares its download on the same renderer.

```sh
pnpm install --frozen-lockfile
pnpm build:wasm
pnpm build:native
cargo test --release --locked -p ml2drender --lib screen::tests
cargo test --release --locked -p ml2drender --lib circle_queries
cargo test --release --locked -p ml2drender --lib fill_queries
cargo test --release --locked -p ml2drender --lib line_queries
cargo test --release --locked -p ml2drender --lib symbol_queries
pnpm --filter @ml2drender/wasm test
pnpm test:node
pnpm test:parity
```

## Runtime images

The [shared image tests](../../../packages/ml2drender/tests/images.ts) run in
both packages with cache TTLs of zero and infinity. A computed icon name and
an image fallback drive actual pixels and symbol hits through updates, SDF
coloring, density changes, omission and invalid batches. The tests release
an old sprite response after a newer style and override are visible. Rust
tests cover both arrival orders and restoration at two sheet densities.
The shared tests also mount a scoped symbol with its image, reject removal
combined with a malformed image and verify the previous pixels and hit.
They then remove and remount the overlay with an unchanged image.

The [Wasm boundary test](../../../packages/ml2drender/tests/ergonomics.ts)
counts calls and binary payload lengths at `renderer_sync_images`. A 16 × 16
and a 2 × 2 RGBA image initially transfer 1,040 bytes. Recreating equal inputs
100 times and moving the camera make zero Wasm calls during submission.
Changing the smaller image transfers 16 bytes. Simulating a stale base on
the next change yields a 16-byte attempt and a full 1,040-byte retry. Removing
the small image transfers only metadata. These counts exclude JSON metadata.

After building both bindings, run the following from the repository root.

```sh
cargo test --release --locked -p ml2drender --lib sprite::tests
pnpm --filter @ml2drender/wasm test
pnpm test:node
```

The framework checks below with `--symbol` also replace a sprite with an
app image and restore the sprite by omission. React recreates equal bytes.
Svelte updates a nested `data` property and deletes the key. Both paths run
against the base and a scoped overlay.

## Controlled drag

[gestures.mjs](gestures.mjs) replays a horizontal drag at zoom 4 over a
320 × 200 Mercator map with one queryable circle. A direct longitude update
and `transformMercatorView` use the same positions and alternate which runs
first. Each has its own immutable session. Each sample checks the projected
point, hit count and red pixel after timing. The first interval runs from
input through view calculation and `submit` settlement. The second covers
`render` through synchronous `present` with an empty draw callback.
These timings exclude browser event handling, canvas upload and display refresh.

One local run on macOS arm64 with Node 26.13.0 on 2026-12-23 used 20 warm-ups
and 200 samples per method. Each column shows p50 / p95 in microseconds.

| Binding | View calculation | Input to acceptance | Acceptance to presentation | Total |
| --- | --- | ---: | ---: | ---: |
| Wasm | Direct | 3.4 / 7.5 | 36.0 / 54.6 | 39.5 / 58.6 |
| Wasm | Gesture | 5.5 / 14.4 | 36.0 / 72.4 | 42.2 / 83.8 |
| Node | Direct | 2.8 / 7.6 | 41.4 / 90.9 | 44.6 / 93.3 |
| Node | Gesture | 4.2 / 12.4 | 41.6 / 93.6 | 45.8 / 103.2 |

After building both bindings, run `node docs/measurements/map-session/gestures.mjs`.
The [package tests](../../../packages/ml2drender/tests/camera.ts) also project the
anchor through a combined pan, rotation and zoom, and check all four fitted
corners with asymmetric padding on an odd-sized viewport at four pixel ratios.

## Moving a scoped layer, 2026-12-23

[moves.mjs](moves.mjs) compares the session in 250562f with the prototype
on that revision. Both sessions use the same prototype binary for each
binding. The control submits the complete style. The trial submits a
revisioned move. Both reuse immutable inputs and keep a warm renderer
with infinite TTL.

The base contains 383 hidden backgrounds and one red circle at index 12.
An overlay with one green circle and a 1 MiB GeoJSON label alternates
between anchors 8 and 16. After each move the probe checks every RGBA byte
against the control and checks the expected center color in a 64 × 64 view.
The workload emphasizes style replacement and transfer. It has no resource
requests, visible labels or expensive geometry.

On macOS arm64 with Node 26.13.0 and Rust 1.100.1, each process ran 10
warmups and 40 measured pairs per binding. The first session in each pair
alternated every two iterations. Each cell gives wall-clock p50 / p95 in
milliseconds, using nearest ranks. The final column starts before submit
and ends when the next render resolves. It excludes presentation.

| Binding | Run | Session | Submit | Through render |
| --- | ---: | --- | ---: | ---: |
| Wasm | 1 | Control | 2.870 / 63.474 | 2.961 / 63.638 |
| Wasm | 1 | Patch | 0.256 / 0.982 | 0.320 / 15.064 |
| Wasm | 2 | Control | 4.675 / 17.451 | 4.876 / 17.626 |
| Wasm | 2 | Patch | 0.283 / 4.222 | 0.360 / 8.248 |
| Wasm | 3 | Control | 2.761 / 23.237 | 2.846 / 23.364 |
| Wasm | 3 | Patch | 0.213 / 0.882 | 0.270 / 1.243 |
| Node | 1 | Control | 3.374 / 10.921 | 4.571 / 22.761 |
| Node | 1 | Patch | 0.430 / 1.045 | 0.958 / 10.436 |
| Node | 2 | Control | 2.459 / 5.670 | 3.110 / 7.661 |
| Node | 2 | Patch | 0.479 / 0.740 | 0.859 / 5.888 |
| Node | 3 | Control | 2.242 / 4.826 | 2.658 / 5.198 |
| Node | 3 | Patch | 0.326 / 0.574 | 0.660 / 1.883 |

The medians improved in all six comparisons. Tail latencies varied widely
between processes. Treat these as local measurements for the specified
fixture. The [shared tests](../../../packages/ml2drender/tests/moves.ts)
also check warm and expired handles, query order across presentations,
rejected mixed batches and replay over 120 permutations.

Run from the renderer root after building both bindings. Cargo pins
the editor revision. The move, membership, data and default measurements
used the prototype on 250562f. Repeating the commands on a later branch
also exercises subsequent renderer changes.

```sh
control=$(mktemp -d)
git archive 250562fbb50d22fe93c270d33fda1ef7008c672f \
  packages/ml2drender/src packages/ml2drender/package.json \
  packages/ml2drender-node/src packages/ml2drender-node/package.json | tar -x -C "$control"
ln -s "$PWD/packages/ml2drender-node/native" "$control/packages/ml2drender-node/native"
for pass in 1 2 3; do
  node docs/measurements/map-session/moves.mjs "$control"
done
```

## Overlay membership, 2026-12-23

Use the same control checkout and bindings as in the [move comparison](#moving-a-scoped-layer-2026-12-23).
Run the following command from the patched renderer root.

```sh
for pass in 1 2 3; do
  node docs/measurements/map-session/moves.mjs "$control" membership
done
```

The 384-layer synthetic base contains one red circle and 383 hidden
backgrounds. Its unchanged point has a 1 MiB ASCII label. Each mount
adds an independent inline point, a scoped default for the circle color
and one circle before base16. The expected center switches between red
and green. Every frame matched the control byte for byte on both bindings.
The 64 × 64 view uses immutable inputs, a warm handle and no network I/O.

Both sessions use the same patched renderer binaries. The control runs
the JS from 250562f and replaces the document. The trial sends a batch.
Each run uses 10 warmups and 40 measured pairs of control and trial
submissions, alternating between mount and unmount. Each row
reports the median of three per-process p50s and p95s in milliseconds.
Through render includes submission and excludes presentation.

| Binding | Session | Submit p50 / p95 | Through render p50 / p95 |
| --- | --- | ---: | ---: |
| Wasm | Control | 2.082 / 2.354 | 2.135 / 2.424 |
| Wasm | Patch | 0.374 / 0.543 | 0.422 / 0.604 |
| Node | Control | 1.327 / 1.468 | 1.387 / 1.604 |
| Node | Patch | 0.279 / 0.376 | 0.334 / 0.515 |

A [separate Rust test](../../../crates/core/src/edits/source_tests.rs)
renders 384 translucent fills with different valid filters on a single
tile. It inserts an overlay at position 8 and removes it twice. All 384
cached meshes and the base GeoJSON index kept pointer identity at every
step. The overlay got fresh layer and bucket IDs on remount. Tests also
remove a shared group's leader, replace a same-name layer, check active
transitions, widen vector decode inputs and reject invalid mixed batches.

[Session tests](../../../packages/ml2drender/tests/membership.ts) cover
expiry, warm draws, displayed query results and selection restoration
after removing and re-adding a source between draws. Replay retains live
additions and final field writes. Removing a transient layer or source
drops its data and edits. Replacing an original name emits a removal
followed by an insertion on a fresh handle.

On the integration branch based on 65b6e20, the [session probe](https://github.com/MIERUNE/ml-style-vm/blob/35d717371f2fa7efc62532dce88deb51cd685f2e/docs/measurements/structural-edits/session.md#overlay-membership-2026-12-23)
gave the same JSON sizes as the original prototype. For an overlay with a
small point and a 1 MiB label in an unchanged base source, the mount sent
526 bytes and the unmount sent 216 bytes. Each made one edit call.
The membership tests also mount a line and a symbol in the same scope,
remove the symbol, remove the source and then mount both layers again.
They check hit order and properties at each step. On 65b6e20, the five
comparison modes above and below also matched all RGBA bytes on both
bindings with the updated runtime image support. Use 65b6e20 for the
control checkout to repeat those comparisons.

The fast path accepts non-ref layers and inline GeoJSON membership with
optional boolean `generateId`, boolean `lineMetrics` and string `promoteId`.
Source option changes, URL and clustered source membership, rich state
declarations and ambiguous changes in reserved name escaping use the full
document. A new vector consumer may require decoding extra attributes.
The timings above do not predict the cost of loading those tiles.

## Inline GeoJSON replacement, 2026-12-23

Use the [same comparison](#moving-a-scoped-layer-2026-12-23) with fixed
layer order. The overlay point now alternates between longitudes 2.8125
and 0. Both cases use a red base point and a green overlay point with the
same local source name. The 1 MiB ASCII label belongs to the static
base in `small-update` and to the moving point in `large-update`.
Both sessions use the same binary with the data patch. The control runs
the JS code at 250562f and sends the full style. Each frame is compared
byte for byte and the center pixel must alternate between red and green.

With the same machine, runtime, warmups and pairing as above, each cell
shows p50 / p95 in milliseconds. Each percentile is the median of the
three per-process estimates, with 40 measured updates per process.

| Payload | Binding | Session | Submit | Through render |
| --- | --- | --- | ---: | ---: |
| small-update | Wasm | control | 2.148 / 2.411 | 2.237 / 2.520 |
| small-update | Wasm | patch | 0.108 / 0.153 | 0.155 / 0.214 |
| small-update | Node | control | 1.456 / 1.612 | 1.565 / 1.776 |
| small-update | Node | patch | 0.096 / 0.149 | 0.190 / 0.582 |
| large-update | Wasm | control | 2.228 / 2.324 | 2.287 / 2.417 |
| large-update | Wasm | patch | 1.121 / 1.261 | 1.190 / 1.357 |
| large-update | Node | control | 1.371 / 1.541 | 1.432 / 1.652 |
| large-update | Node | patch | 0.534 / 0.666 | 0.605 / 0.748 |

The unchanged base never crosses the binding in a data patch. The full
changed source still crosses it and is indexed again. A 1 MiB property
on one point measures payload overhead. A large collection of geometries
can cost more to tile. Expiring a handle also has a separate cost because
the new core loads the original style before replaying the latest data.

Use the control directory created above and run

```sh
for pass in 1 2 3; do
  for mode in small-update large-update; do
    node docs/measurements/map-session/moves.mjs "$control" "$mode"
  done
done
```

[Rust checks](../../../crates/core/src/edits/source_tests.rs) cover shared
styles, unrelated buckets, source filters, clusters, generated IDs, glyph
needs and rollback. The [shared session tests](../../../packages/ml2drender/tests/source-data.ts)
cover promoted IDs and feature state, displayed queries, mutable inputs,
expiry and mixed edits. A replay after 100 updates contains one payload
for the source. The Wasm tests also check that returning to a URL after
an inline update ignores a response to the first request.

## Changing a declared state default, 2026-12-23

The `default` mode in [moves.mjs](moves.mjs) uses the same pair of sessions
and warm renderer settings as the anchor comparison. The 384-layer base
and the overlay's inline GeoJSON point with a 1 MiB ASCII property stay
fixed. One circle reads `["global-state", "ink"]`. Alternate its scoped
default between red and green. Both backends must match every RGBA byte
of the control and display the expected center pixel on every update.

The control uses the session code at 250562f with complete style replacement.
Both sessions use the same Rust binary with default edits enabled. On macOS
arm64 with Node 26.13.0 and Rust 1.100.1, each process ran 10 warmups and
40 measured pairs. Each cell gives p50 / p95 in milliseconds, taking
the median of the three estimates for each percentile. Through-render time
starts before submission and ends at the completion of the next draw.

| Binding | Session | Submit | Through render |
| --- | --- | ---: | ---: |
| Wasm | control | 3.417 / 7.646 | 3.846 / 7.974 |
| Wasm | patch | 0.179 / 0.725 | 0.240 / 1.050 |
| Node | control | 2.432 / 4.760 | 3.169 / 8.017 |
| Node | patch | 0.202 / 0.535 | 0.575 / 3.320 |

These results reflect a warm 64 × 64 view with one visible overlay,
no downloads and one reader. Measure the actual workload separately
when many layers depend on the key or it changes layout or projection.
With the control directory from the move comparison, run

```sh
for pass in 1 2 3; do
  node docs/measurements/map-session/moves.mjs "$control" default
done
```

The [shared checks](../../../packages/ml2drender/tests/state-defaults.ts)
cover mutable input, scoped keys, an override hiding a new default, null,
removal, rejected mixed edits, bounded replay, zero TTL and projection
changes. The Wasm test counts one batch per add, update and removal.
The Rust checks also cover filter results, visibility, retained fill
geometry, atmosphere and multiple renderers sharing an initial style.

## Camera updates during a draw

[camera.mjs](camera.mjs) submits a new zoom every 16 ms for 120 updates while
the host draws back to back. Liberty from
`https://tiles.openfreemap.org/styles/liberty` (SHA-256 `40824546…eee2a`)
renders 1024×768 at Tokyo with `cache: { ttlMs: Infinity, tiles: 'lru' }`.
`LATENCY` delays the first load of each URL. Later loads of a URL return the
cached bytes at once. "Repeated loads" counts `loadResource` calls after the
first for each URL. All 120 submissions settled as `applied` in every run.

| Draw mode | Latency | Before: instances / repeated loads | After: instances / repeated loads |
| --- | ---: | ---: | ---: |
| Default | 0 ms | 1 / 285 | 0 / 125 |
| Default | 100 ms | 26 / 2,599 | 0 / 125 |
| Default | 300 ms | 54 / 3,144 | 0 / 125 |
| Progressive | 300 ms | 1 / 124 | 0 / 121 |

Before, a view or state update while a draw waited on I/O staged a new Wasm
instance, and its draw downloaded every resource again. Now an unchanged style
keeps the Wasm backend, whose draws can overlap. The older draw is cancelled
only after the newer draw has joined its downloads. The native backend draws
one at a time, so a draw blocked on I/O would delay the next one. It still
stages a replacement. The longest gap between presented frames stays about the
same (642 ms against 662 ms at 300 ms), because default draws still wait for
new tiles. "Before" is `6497f4d`.

```sh
mkdir -p "$CACHE"
LATENCY=300 node docs/measurements/map-session/camera.mjs "$PWD" "$STYLE" "$CACHE"
PROGRESSIVE=1 LATENCY=300 node docs/measurements/map-session/camera.mjs "$PWD" "$STYLE" "$CACHE"
```

## Frameworks

[frameworks.mjs](frameworks.mjs) mounts a React component in Strict Mode and
a [Svelte 5 component](Map.svelte) in jsdom. The React cleanup disposes the
first session. Recreating equivalent inputs 100 times causes no additional
notifications. Two writes into a Svelte filter array before the first
publication produce one applied snapshot with the final value. Both tests
check center pixels and disposal on unmount. A marker reads the displayed
camera through React's `useSyncExternalStore` or Svelte's `$presented`.
Moving the center east by four CSS pixels leaves the marker at (8, 8)
until presentation. It then moves to (4, 8) without another submission.
React delays the accepted drag by one presentation and discards an earlier
proposal. Svelte assigns two proposed centers to its nested state before
flushing. Both start each sample from the same displayed view.
React then replaces a pending glide with a flight and discards the delayed
proposal. Svelte overwrites a glide with an external center in one flush.
Both return the marker to (8, 8) in one submission and cancel a new command
on unmount. The shared package tests also interrupt inertia with a resize
and bounds fit, rejecting both a pending proposal and a rendered frame.
Both components also derive the hit at a stationary (8, 8) pointer from
the displayed snapshot. The hit disappears when the new filter is presented.
Use `--overlays` to repeat with the same IDs on a scoped layer and the base.
Use `--fill` to run the same components with a polygon under the pointer.
Use `--line` to repeat with a line across the pointer.
Use `--symbol` for a placed icon from an in-memory sprite sheet.
The framework dependencies are local to this optional check.

```sh
D=docs/measurements/map-session
npm install --prefix "$D" --no-save --package-lock=false --ignore-scripts \
  react@19.3.1 react-dom@19.3.1 svelte@5.60.2 jsdom@31.0.1
node --conditions=browser "$D/frameworks.mjs"
node --conditions=browser "$D/frameworks.mjs" --native
node --conditions=browser "$D/frameworks.mjs" --overlays
node --conditions=browser "$D/frameworks.mjs" --native --overlays
node --conditions=browser "$D/frameworks.mjs" --fill
node --conditions=browser "$D/frameworks.mjs" --fill --native
node --conditions=browser "$D/frameworks.mjs" --fill --overlays
node --conditions=browser "$D/frameworks.mjs" --fill --native --overlays
node --conditions=browser "$D/frameworks.mjs" --line
node --conditions=browser "$D/frameworks.mjs" --line --native
node --conditions=browser "$D/frameworks.mjs" --line --overlays
node --conditions=browser "$D/frameworks.mjs" --line --native --overlays
node --conditions=browser "$D/frameworks.mjs" --symbol
node --conditions=browser "$D/frameworks.mjs" --symbol --native
node --conditions=browser "$D/frameworks.mjs" --symbol --overlays
node --conditions=browser "$D/frameworks.mjs" --symbol --native --overlays
```

## Coordinate comparison

[coordinates.mjs](coordinates.mjs) loads the camera math behind `Map.project`
and `Map.unproject` from a checkout of
[MapLibre GL JS 6.23.0](https://github.com/maplibre/maplibre-gl-js/blob/af818e1b7628f6282aae95a921f033f2a89af543/src/ui/map.ts#L2180).
Pass a checkout of that revision with its JS dependencies installed.
Build both bindings as above, then run from the renderer root.

```sh
node docs/measurements/map-session/coordinates.mjs "$GL_JS"
```

For Web Mercator gestures the script compares against the GL JS
[camera solver](https://github.com/maplibre/maplibre-gl-js/blob/af818e1b7628f6282aae95a921f033f2a89af543/src/camera/mercator_camera_solver.ts#L43-L75)
and [bounds fit](https://github.com/maplibre/maplibre-gl-js/blob/af818e1b7628f6282aae95a921f033f2a89af543/src/camera/mercator_camera_motions.ts#L69-L139).
Each binding covers 288 transforms and 64 fits with a 720 × 480 viewport.
Cases include a changing anchor, asymmetric padding, antimeridian crossing
and a point capped at maximum zoom. Longitudes are compared modulo 360°.
The maximum center error was 6.03e-12 degrees and maximum zoom error
6.22e-15, below the respective tolerances of 1e-7 and 1e-9.

The same script advances the GL JS
[camera](https://github.com/maplibre/maplibre-gl-js/blob/af818e1b7628f6282aae95a921f033f2a89af543/src/ui/camera.ts#L1298)
and its frame queue on a fixed clock. Each binding samples 28 commands at
10 timestamps each, including the endpoints. Six camera pairs cover
`easeTo` and `flyTo` with automatic and explicit durations, antimeridian
crossing, rotation, zoom in place and long flights. Four pans use the
[inertia handler](https://github.com/maplibre/maplibre-gl-js/blob/af818e1b7628f6282aae95a921f033f2a89af543/src/ui/handler_inertia.ts#L143)
with two bearings and velocities below and above the speed cap. The maximum
error over the 280 samples per binding was 1.23e-10 degrees for center and
bearing (modulo 360° for longitude and bearing), and 1.48e-12 for zoom.
This comparison starts at release and excludes input velocity estimation.

Each projection uses nine positions near each of three centers at zooms
0, 5.25 and 9.5, with bearings 90°, 37° and −58°. The viewport is 256 × 192
CSS pixels at 1.5× with a 5 px margin. The forward error is the Euclidean
distance in CSS pixels. Inverse queries use the GL JS point as input and
measure the larger absolute error in longitude or latitude.

| Projection | Points per binding | Max forward error, Wasm / Node (px) | Max inverse error, Wasm / Node (°) |
| --- | ---: | ---: | ---: |
| Mercator | 27 | 1.71e-11 / 1.71e-11 | 2.54e-12 / 2.53e-12 |
| Globe | 27 | 1.05e-11 / 1.05e-11 | 4.83e-13 / 4.83e-13 |

The check fails at 1e-6 px or 1e-7 degrees. It samples visible points on
zero-pitch cameras. It does not compare horizon behavior, camera constraints,
the projection transition or GL JS rendering. Rust checks the transition at
zoom 11.5 against the actual output transform with rounded device dimensions.

The same script compares the [GL JS circle intersection predicate](https://github.com/maplibre/maplibre-gl-js/blob/af818e1b7628f6282aae95a921f033f2a89af543/src/util/intersection_tests.ts#L24-L29)
with a presented Mercator circle of radius 4 CSS pixels and stroke width 2.
Each point of a 21 × 21 grid centered on the circle defines both a point query
and a 3 × 2 box. All 882 checks per binding matched at 1.5× with an 11 px
margin, including exact tangencies.

For fills, the script tiles a polygon with a hole at zoom 0 using GL JS's
`@maplibre/geojson-vt` with extent 8192. It applies the
[GL JS polygon intersection predicate](https://github.com/maplibre/maplibre-gl-js/blob/af818e1b7628f6282aae95a921f033f2a89af543/src/util/intersection_tests.ts#L29-L49)
to those rings in tile coordinates. Each point of a 33 × 29 grid spaced two CSS
pixels apart defines a point query and a 6 × 4 box. The session receives the box
corners in reverse order. All 1,914 checks per binding matched at 1.5× with an
11 px margin, including points on the outer ring and hole boundary.

For lines, the script uses [GL JS offset and translation](https://github.com/maplibre/maplibre-gl-js/blob/af818e1b7628f6282aae95a921f033f2a89af543/src/style/query_utils.ts#L41-L103)
and the [buffered line predicate](https://github.com/maplibre/maplibre-gl-js/blob/af818e1b7628f6282aae95a921f033f2a89af543/src/util/intersection_tests.ts#L52-L66).
The zoom 0 path has a right angle and a diagonal segment. Three cap and join
combinations exercise positive and negative offsets, a double line and
translation. Each uses 37 × 33 points and 6 × 4 boxes with reversed corners.
All 7,326 checks per binding matched at 1.5× with an 11 px margin.
The script calls `render()` to compare settled styles. Passing `0` would
sample the start of a paint transition from the previous style.

For symbols, the script calls [`CollisionIndex.queryRenderedSymbols`](https://github.com/maplibre/maplibre-gl-js/blob/af818e1b7628f6282aae95a921f033f2a89af543/src/symbol/collision_index.ts#L376-L431).
It inserts a 12 × 12 px box in the ignored grid and, in a separate run,
a circle of radius 15 px in the regular grid. The renderer lays out the
matching 8 px icon with 2 px padding and a centered glyph on a line with
24 px line height and 3 px padding. Each point in a 41 × 41 grid defines
a point query and a 3 × 2 box. The 11 px margin at 1.5× produces a fractional
CSS offset, so queries exactly on a box edge also check rounding.
All 20,172 checks per binding matched at 1×, 1.5× and 2×.

These comparisons cover the intersection predicates with known geometry.
The package tests cover sorting, deduplication and placement changes.
Comparing full-map label placement with GL JS remains open.

## Equal submissions

[updates.mjs](updates.mjs) recreates the paint and filter objects while sharing
unchanged layers. The default mode reads every branch to detect in-place
mutations. With `immutable: true` the caller replaces every changed ancestor,
so the session can skip unchanged references. Each cell shows p50 / p95
microseconds in one local run with 12 warm-ups and 100 samples, from submit
through settlement. These timings exclude building the input, drawing and I/O.

| Style | Default | Immutable |
| --- | ---: | ---: |
| Liberty | 72.6 / 104.0 | 6.5 / 29.2 |
| Americana | 1730.3 / 2014.6 | 6.8 / 8.7 |

Each configuration also changed a radius and filter and then reverted them.
All three frames matched fresh renders byte for byte. The loader returns
missing for external resources. Only the local point layer needs to render for this check.

Use absolute paths for `VM`, a checkout of ml-style-vm at `89f818d`, and
`ASSETS`, the directory containing the [two pinned styles](https://github.com/MIERUNE/ml-style-vm/blob/89f818d388cba46aed3e89ed041b0593caec16f8/docs/measurements/layer-edits/styles.sha256).
Run after building Wasm.

```sh
(cd "$ASSETS" && shasum -a 256 -c "$VM/docs/measurements/layer-edits/styles.sha256")
node docs/measurements/map-session/updates.mjs "$VM" "$ASSETS"
```

## Scoped overlays

The overlay runs use the same layer and source names in the base and the
fragment, with only the overlay filter reacting to changes. They repeat
the mount, equality, pixel and cleanup checks on Wasm and Node.

After installing the optional dependencies under [Frameworks](#frameworks), run

```sh
D=docs/measurements/map-session
node --conditions=browser "$D/frameworks.mjs" --overlays
node --conditions=browser "$D/frameworks.mjs" --overlays --native
```

The shared TypeScript session composes one document for the renderer. This
keeps label collision, layer ordering and the existing atomic edit batch in
one renderer. The app supplies ordinary Style Spec IDs. The session encodes
scope and ID as a tuple and escapes the reserved prefix on base IDs. It
qualifies local `ref`, layer sources, feature-state sources, state defaults,
overrides and literal `global-state` keys. Source data, expression literals,
match labels and sprite names stay unchanged. Image expressions resolve
against the shared runtime image set and base sprite.

Rust validates a fragment before structural publication. The session
suspends a layer with an undeclared source and its referring children.
Successful active paint and filter changes use the existing edit validator.
The [Wasm call checks](../../../packages/ml2drender/tests/ergonomics.ts)
observe zero calls on 100 fresh equal submissions and a view/state change,
then one edit batch for two paint changes. The
[shared overlay tests](../../../packages/ml2drender/tests/overlays.ts)
cover colliding names, local state, failed edits, anchor removal and recovery,
and a late resource from the first base in A → B → A.

Use the same `VM` and `ASSETS` as above. [overlays.mjs](overlays.mjs)
moves the local point layer, source and state into one overlay and checks
three frames byte for byte against freshly rendered flat styles. With
immutable inputs it then alternates radius and filter for 12 warm-ups and
100 timed updates. Times run from submission through settlement, excluding
input construction, drawing and resource I/O.

```sh
node docs/measurements/map-session/overlays.mjs "$VM" "$ASSETS"
```

| Base style | p50 µs | p95 µs |
| --- | ---: | ---: |
| Liberty | 127.1 | 1628.7 |
| Americana | 182.0 | 742.3 |

These are observations from one local run on the machine above. The base
layer mappings are cached by captured object identity. The session still
walks the layer order when a fragment's declarations change.
