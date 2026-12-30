# Places

One application written twice, in React and in Svelte, to find out what `@ml2drender/react` and `@ml2drender/svelte` still lack. It has a list and clustered map that select and hover together, filters, three basemaps, a highlighted basemap building, an editable color expression and a retry for failed tiles. The places are made up. The basemaps are from [OpenFreeMap](https://openfreemap.org).

`src/host.ts` holds everything the components do not offer yet. See the [results](https://github.com/MIERUNE/ml2drender/blob/main/docs/issues/reactivity.md#trial-in-an-application).

From the repository root after `pnpm build:wasm`. Open `/react.html` or `/svelte.html`:

```sh
pnpm --filter demo-places dev
pnpm --filter demo-places test   # Chrome, or set CHROME. Offline, with a stand-in for the tile server.
```
