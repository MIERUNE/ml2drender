# React prototype

`<Map>`, `<Overlay>` and `<Marker>` over `createBrowserSession`, which draws in a worker. It tests the session API from React and is not a published package.

```tsx
<Map style={style} view={view} onViewChange={setView} slots={{ belowGrid: 'grid' }}>
  <Overlay scope="route" slot="belowGrid" order={10} sources={sources} layers={layers} />
  <Marker lngLat={[139.69, 35.69]}>Tokyo</Marker>
</Map>
```

- One React commit makes one submission, so the base style, view and overlays change together.
- Give overlays that come and go an `order`. Without it, a later mount draws on top wherever it is in the JSX.
- Keep `style`, `sources` and `layers` stable with constants or `useMemo`, and replace changed objects. The session treats them as immutable.
- Keep the view in a small component around `<Map>`. A view held higher up re-renders everything below it while panning.

From the repository root, after `pnpm build:wasm`:

```sh
pnpm --filter demo-react dev
pnpm --filter demo-react test   # needs Chrome, or set CHROME to an executable
```
