# MapSession verification

Tested on macOS arm64 with Node.js 26.13.0 and Rust 1.100.1, 2026-12-22.
The implementation covers the style, view and state subset of
[ADR 0002](https://github.com/MIERUNE/ml-style-vm/blob/89f818d388cba46aed3e89ed041b0593caec16f8/docs/adr/0002-reactive-state-and-control-api.md).
The session also composes scoped overlays. Runtime images and gesture handling remain outside the session.

## Package checks

The [feature-state probe](feature-state.md) separates submission from drawing.
It compares transfer sizes and rendered pixels for direct and scoped selections.

The [shared tests](../../../packages/ml2drender/tests/session.ts) exercise both backends.
With red applied, submitting blue and red without awaiting blue yields
`superseded` and `unchanged`. Pixels stay red. An invalid batch preserves
the earlier frame and view. An unresolved download cannot delay a replacement.
A late failure from the earlier draw produces no frame.

The [Wasm tests](../../../packages/ml2drender/tests/ergonomics.ts) count calls
through the module exports. They check one initializer for overlapping
submissions, zero calls for 100 equal inputs and a view/state update,
one batch for two paint changes, and full replacement on layer reorder.
They also check clock forwarding and a replacement source with the same URL.

```sh
pnpm install --frozen-lockfile
pnpm build:wasm
pnpm build:native
pnpm --filter @ml2drender/wasm test
pnpm test:node
pnpm test:parity
```

## Frameworks

[frameworks.mjs](frameworks.mjs) mounts a React component in Strict Mode and
a [Svelte 5 component](Map.svelte) in jsdom. The React cleanup disposes the
first session. Recreating equivalent inputs 100 times causes no additional
notifications. Two writes into a Svelte filter array before the first
publication produce one applied snapshot with the final value. Both tests
check center pixels on the live Wasm renderer and disposal on unmount.
The framework dependencies are local to this optional check.

```sh
D=docs/measurements/map-session
npm install --prefix "$D" --no-save --package-lock=false --ignore-scripts \
  react@19.3.1 react-dom@19.3.1 svelte@5.60.2 jsdom@31.0.1
node --conditions=browser "$D/frameworks.mjs"
```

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
match labels and sprite names stay unchanged. Image expressions still use
the base sprite. Supporting scoped runtime images will require scope-aware
lookup after evaluating computed names.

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
