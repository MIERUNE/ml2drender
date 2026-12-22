# MapSession verification

Tested on macOS arm64 with Node.js 26.13.0 and Rust 1.100.1, 2026-12-22.
The implementation covers the style, view and state subset of
[ADR 0002](https://github.com/MIERUNE/ml-style-vm/blob/89f818d388cba46aed3e89ed041b0593caec16f8/docs/adr/0002-reactive-state-and-control-api.md).
Scoped overlays, runtime images and gesture handling remain outside the session.

## Package checks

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
