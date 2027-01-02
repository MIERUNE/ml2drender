# @ml2drender/react

`<Map>`, `<Overlay>` and `<Marker>` for React 19 over `createBrowserSession` of `@ml2drender/wasm`, which draws in a worker. **Not published yet**, and the API may change.

```tsx
<Map style={style} view={view} projection={projection} onViewChange={setView} slots={{ belowGrid: 'grid' }}>
  <Overlay scope="route" slot="belowGrid" order={10} sources={sources} layers={layers} />
  <Marker lngLat={[139.69, 35.69]}>Tokyo</Marker>
</Map>
```

- One React commit makes one submission, so the base style, view and overlays change together.
- Give overlays that come and go an `order`. Without it, a later mount draws on top wherever it is in the JSX.
- Keep `style`, `sources` and `layers` stable with constants or `useMemo`, and replace changed objects. The session treats them as immutable.
- Keep the view in a small component around `<Map>`. A view held higher up re-renders everything below it while panning.
- `usePresentedMap()` gives components inside `<Map>` the displayed frame, for projecting coordinates and querying features. It re-renders them on every frame.
- When only `view` changes, `<Map>` uses `session.submitView()` and never reads the sources.
- `projection` sets the camera of gestures and motion. Switch it together with the `projection` of the style, for example to `'globe'`. The map does not remount, and markers behind the horizon hide.
- `onClick` and `onHover` report the position and the features there, topmost first. `pickLayers` limits which layers count. A drag is not a click, and hover is checked again when the map comes to rest under the pointer.
- A `ref` on `<Map>`, or `useMap()` inside it, gives `flyTo`, `easeTo` and `getSession()`. Camera moves go through `onViewChange`, and the next gesture takes over.
- An invalid overlay keeps its last valid version, is logged once, and leaves the other overlays, the base style and the camera working. For the strict behavior pass `sessionOptions={{ overlayErrorPolicy: 'reject' }}`.
- To request WebGPU, mount `<Map>` with `sessionOptions={{ renderer: 'webgpu' }}`. The session uses the CPU when WebGPU is unavailable. When supplying a precompiled module, use `@ml2drender/wasm/webgpu.wasm`. A custom `createSession` must pass the renderer option itself.
- `sessionOptions` also takes `loadResource`, `onError` and the other options of `createBrowserSession`. Set `queryable: true` there to query features without `onClick` or `onHover`, or when adding them after mount.
- Without `onViewChange` when it mounts, the map takes no gestures and the page scrolls over it.

Tests, from the repository root after `pnpm build:wasm`. They need Chrome, or set `CHROME` to an executable:

```sh
pnpm --filter @ml2drender/react test
```

See the [example](https://github.com/MIERUNE/ml2drender/tree/main/examples/react) for a complete page.
