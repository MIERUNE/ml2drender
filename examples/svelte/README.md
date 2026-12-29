# Svelte 5 prototype

`<Map>`, `<Overlay>` and `<Marker>` over `createBrowserSession` (drawn in a worker), `createOverlayCollector`, and `attachMapCanvas` (including dynamic Mercator / globe projection switching). It tests the session API from Svelte 5 and is not a published package.

```svelte
<Map {style} {view} {projection} onViewChange={next => (view = next)} slots={{ belowGrid: 'grid' }}>
  <Overlay scope="route" slot="belowGrid" order={10} sources={routeSources} layers={routeLayers} />
  <Marker lngLat={[139.69, 35.69]}>Tokyo</Marker>
</Map>
```

- One Svelte flush coalesces base style, view, and overlay changes into one `session.submit()`.
- Nested `$state` mutations (such as `view.center[0]` or paint properties) are tracked automatically without forcing callers to clone. Camera updates use `session.submitView()` and never scan the sources. Pass `sourceVersions` for large stable GeoJSON sources so that other updates skip them too.
- `<Marker>` subscribes directly to `session.presented` so HTML markers stay aligned with the painted canvas and hide automatically when behind a globe horizon.
- Switching `projection` between `'mercator'` and `'globe'` updates gesture and motion math in place without remounting the canvas.

From the repository root, after `pnpm build:wasm`:

```sh
pnpm --filter demo-svelte dev
pnpm --filter demo-svelte test   # needs Chrome, or set CHROME to an executable
```
