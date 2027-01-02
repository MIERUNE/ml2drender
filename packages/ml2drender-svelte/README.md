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
- Pass the `data` of a `FeatureSet` as it is. It works in `$state` and `$state.raw`, needs no `sourceVersions`, and only the edited features are compared. `$state.snapshot()`, a spread or a clone turns it into ordinary GeoJSON.
- `getPresentedMap()` gives components inside `<Map>` the displayed frame, for projecting coordinates and querying features.
- `layerSlot` names one of the `slots` of `<Map>`. It is `slot` in the session API and in React, but Svelte reserves that attribute.
- `<Marker>` subscribes directly to `session.presented` so HTML markers stay aligned with the painted canvas and hide automatically when behind a globe horizon.
- Switching `projection` between `'mercator'` and `'globe'` updates gesture and motion math in place without remounting the canvas.
- `onClick` and `onHover` report the position and the features there, topmost first. `pickLayers` limits which layers count. A drag is not a click, and hover is checked again when the map comes to rest under the pointer.
- `bind:this` on `<Map>`, or `getMap()` inside it, gives `flyTo`, `easeTo` and `getSession()`. Camera moves go through `onViewChange`, and the next gesture takes over.
- An invalid overlay keeps its last valid version, is logged once, and leaves the other overlays, the base style and the camera working. For the strict behavior pass `sessionOptions={{ overlayErrorPolicy: 'reject' }}`.
- To request WebGPU, mount `<Map>` with `sessionOptions={{ renderer: 'webgpu' }}`. The session uses the CPU when WebGPU is unavailable. When supplying a precompiled module, use `@ml2drender/wasm/webgpu.wasm`. A custom `createSession` must pass the renderer option itself.
- `sessionOptions` also takes `loadResource`, `onError` and the other options of `createBrowserSession`. Set `queryable: true` there to query features without `onClick` or `onHover`, or when adding them after mount.
- Without `onViewChange` when it mounts, the map takes no gestures and the page scrolls over it.

Tests, from the repository root after `pnpm build:wasm`. They need Chrome, or set `CHROME` to an executable:

```sh
pnpm --filter @ml2drender/svelte test
```

See the [example](https://github.com/MIERUNE/ml2drender/tree/main/examples/svelte) for a complete page.
