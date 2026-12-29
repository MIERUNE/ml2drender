---
type: Measurement
title: "Browser demo startup in Web Mercator"
status: stable
---

# Browser demo startup in Web Mercator

Deferring proj4 and the GL worker projection handler reduced the JavaScript needed for the initial Web Mercator view by 264,216 bytes, or 86,915 bytes (15.9%) with gzip. The first custom CRS selection now pays the loading cost. These figures measure asset size. They do not measure time to first tile.

| Production build | JS bytes | gzip bytes |
| --- | ---: | ---: |
| 2e3bf42 | 2,013,413 | 547,613 |
| Deferred projections | 1,749,197 | 460,698 |

## Reproduction

Build each revision with the locked dependencies, `pnpm build:wasm` and `pnpm --filter demo-browser build`. The comparison used Vite 8.3.5 and Node 26.13.0 on macOS arm64. Count each initial JavaScript asset once, including worker scripts and preloaded modules. Exclude WASM, CSS, HTML and map data. Run the following from the repository root, setting `deferred` to `False` for the baseline, which loads its handler at startup.

```python
import gzip
from pathlib import Path

deferred = True
files = [p for p in Path("examples/browser/dist/assets").glob("*.js")
         if not deferred or "projection" not in p.name]
print(sum(p.stat().st_size for p in files))
print(sum(len(gzip.compress(p.read_bytes(), compresslevel=6)) for p in files))
```

## Browser check

Serve the production build locally. In a fresh Chrome session, replace the initial editor style before the first apply with a v8 style containing only a red background layer and no sources. Supply a one-point GeoJSON overlay locally to avoid external network dependencies. Record requests including worker traffic in the server log.

1. Wait for Web Mercator to finish rendering. Neither `projections-*.js` nor `gl-projection-handler-*.js` was requested.
2. Select Equal Earth (Greenwich). Both scripts were requested once and rendering completed.
3. Return to Web Mercator and select WGS84. Both views completed without further requests for either script.
