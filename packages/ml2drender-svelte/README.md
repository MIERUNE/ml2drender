# @ml2drender/svelte

`<Map>`, `<Overlay>` and `<Marker>` for Svelte 5 over `createBrowserSession` of `@ml2drender/wasm`, which draws in a worker. **Not published yet**, and the API may change.

```svelte
<Map {style} {view} {projection} onViewChange={next => (view = next)} slots={{ belowGrid: 'grid' }}>
  <Overlay scope="route" layerSlot="belowGrid" order={10} sources={routeSources} layers={routeLayers} />
  <Marker lngLat={[139.69, 35.69]}>Tokyo</Marker>
</Map>
```

- One Svelte flush coalesces base style, view, and overlay changes into one `session.submit()`.
- Nested `$state` mutations (such as `view.center[0]` or paint properties) are tracked automatically without forcing callers to clone. Camera updates use `session.submitView()` and never scan the sources. Pass `sourceVersions` for large stable GeoJSON sources so that other updates skip them too.
- `getPresentedMap()` gives components inside `<Map>` the displayed frame, for projecting coordinates and querying features.
- `layerSlot` names one of the `slots` of `<Map>`. It is `slot` in the session API and in React, but Svelte reserves that attribute.
- `<Marker>` subscribes directly to `session.presented` so HTML markers stay aligned with the painted canvas and hide automatically when behind a globe horizon.
- Switching `projection` between `'mercator'` and `'globe'` updates gesture and motion math in place without remounting the canvas.
- Without `onViewChange` when it mounts, the map takes no gestures and the page scrolls over it.

Tests, from the repository root after `pnpm build:wasm`. They need Chrome, or set `CHROME` to an executable:

```sh
pnpm --filter @ml2drender/svelte test
```

See the [example](https://github.com/MIERUNE/ml2drender/tree/main/examples/svelte) for a complete page.
