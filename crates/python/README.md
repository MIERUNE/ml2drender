# ml2drender (Python)

[![Open In Colab](https://colab.research.google.com/assets/colab-badge.svg)](https://colab.research.google.com/github/Kanahiro/ml2drender/blob/main/examples/python/quickstart.ipynb)

Python bindings of [ml2drender](https://github.com/Kanahiro/ml2drender), a 2D map renderer for MapLibre styles written in pure Rust. It needs no GPU and links no C libraries.

```sh
pip install ml2drender
```

Wheels are built for Linux (x86-64, arm64; glibc), macOS (x86-64, arm64) and Windows (x86-64), for CPython 3.11 and later (abi3).

## Usage

The API is that of the JavaScript packages ([`@ml2d/render` and `@ml2d/render-node`](https://github.com/Kanahiro/ml2drender#javascript-api)), with Python names.

Swift, Python and Node use the ICU4X dictionary to wrap Thai, Lao, Khmer and Burmese labels. WebAssembly uses the host’s `Intl.Segmenter` when available. Different dictionaries can change line breaks, label collisions and the resulting pixels.

A `MapRenderer` draws images of a style. It fetches the resources they need (TileJSON, GeoJSON, sprites, tiles, glyph ranges) concurrently with [HTTPX](https://www.python-httpx.org/async/). You can override fetching with an async `load_resource` function.

```python
import asyncio
from pathlib import Path

import httpx
import ml2drender


async def main():
    async with httpx.AsyncClient(follow_redirects=True) as client:
        response = await client.get("https://demotiles.maplibre.org/style.json")
        response.raise_for_status()
        style = response.json()

    renderer = ml2drender.MapRenderer(style)
    image = await renderer.render_tile(ml2drender.Tile(5, 28, 12, tile_size=512))
    for credit in image.attributions:
        print(credit.source, credit.html)
    # or a camera: await renderer.render_view(ml2drender.View((139.767, 35.681), zoom=5, width=512, height=512))
    Path("tile.png").write_bytes(await image.to_png())


asyncio.run(main())
```

HTTP 404 means a missing resource (an empty vector tile, or a raster tile replaced by its parent). Other HTTP and network errors propagate as HTTPX exceptions. Resource URLs are used exactly as the style writes them, so make `glyphs`, `sprite` and TileJSON URLs absolute.

### Threads and event loops

Use `asyncio.gather` to draw several maps on one event loop. Set `max_workers` on the renderer to control where the CPU work runs.

```python
import asyncio

renderer = ml2drender.MapRenderer(style, max_workers=2)
tiles = [ml2drender.Tile(5, x, 12, tile_size=512) for x in range(26, 30)]
images = await asyncio.gather(*(renderer.render_tile(t) for t in tiles))
```

| `max_workers` | Behavior per renderer and event loop |
| --- | --- |
| `0` (default) | Resource requests overlap. Native work runs on the calling thread, avoiding thread dispatch for small draws. |
| `1` | One worker handles native work so the event loop can serve other tasks during a draw. |
| `2` or more | Up to this many workers draw independent images in parallel. A single image still uses one worker. |

Style compilation, resource discovery, decoding, rendering and tile export release the GIL. Workers use the event loop's default thread pool, so its size also limits parallelism. Image encoding runs separately in that pool. A cancelled draw waits for its current native operation to finish before releasing the core.

Workers start on demand. Each keeps its own decoded resources under `cache_ttl` and `cache_tiles`. More workers can increase memory use and repeat decoding. Start with one worker for a responsive application and measure larger batches before increasing the limit.

Loaders always run on the calling loop. Overlapping requests for the same URL on that loop share one download, even across workers. For draws already in progress, workers can also share up to 1 MiB of completed responses across 128 URLs while a slower worker discovers what it needs. A new draw clears those responses. The default loader opens an `httpx.AsyncClient` on the first request and closes it after the loop's last draw. It follows redirects and uses HTTPX's default timeouts and connection limits. A failed or cancelled draw cancels and awaits only the loads that no other draw needs.

You can call a `MapRenderer` or its `ProjectedRenderer` from multiple threads. Concurrent event loops have separate workers and HTTP clients and may fetch the same URL independently. Between batches the renderer can reuse idle cores across threads, keeping at most `max(1, max_workers)` cores in total.

### Custom loaders

If you share a renderer across threads, your loader must work on all calling threads and event loops. Keep loop-bound objects such as an open `httpx.AsyncClient` on their own loop. The example below uses a single loop.

For authentication, caching, custom timeouts or non-HTTP sources, pass an async `load_resource(url)` returning `bytes` or `None` for a missing resource. Raise for other failures; the exception propagates out of the render. The loader must allow concurrent calls and cancellation. For example, inside an async function, to reuse an authenticated client:

```python
async with httpx.AsyncClient(headers={"Authorization": "Bearer ..."}, follow_redirects=True) as client:

    async def load_resource(url):
        response = await client.get(url)
        if response.status_code == 404:
            return None
        response.raise_for_status()
        return response.content

    renderer = ml2drender.MapRenderer(style, load_resource)
    image = await renderer.render_view(view)
```

## API

| | |
|---|---|
| `CompiledStyle(style, *, source_filters=None)` | Parse and compile `style` (a `dict`) once into an immutable, thread-safe handle. Pass it to `MapRenderer` in place of a `dict` to skip recompiling across renderers, workers, threads and cache expirations while keeping each renderer's decoded resources independent. Raises `TypeError` for invalid arguments and `RuntimeError` if compilation fails. |
| `MapRenderer(style, load_resource=None, cache_ttl=300.0, *, cache_tiles="lru", source_filters=None, max_workers=0, on_resource_error=None, line_breaking="unicode")` | A renderer of `style` (a style JSON `dict` or a `CompiledStyle`), fixed for its life. `load_resource` is an optional async `load_resource(url) -> bytes \| None`. Decoded resources are reused by renders within `cache_ttl` seconds of when they started being kept; `0` disables reuse (and lowers peak memory), `math.inf` never expires. `cache_tiles` is what is kept when the last overlapping render finishes: the tile cache (`"lru"`), at most one overzoom vector parent per source (`"parent"`) or no tiles (`"none"`); the last two release layer buckets and keep the style, TileJSON, sprites and glyphs until `cache_ttl` expires. `source_filters` are filters of vector and GeoJSON sources by source ID (a `dict`; pass on `CompiledStyle` when using one): a feature must pass both the source filter and the layer filter. Each can use legacy syntax or expressions. A filter reading `global-state` changes with the renders' `global_state`. `on_resource_error` receives a `ResourceFailure` (`url`, `kind`, `message`) for each downloaded resource that could not be read, such as an HTML page served instead of a tile. The map is still drawn, as if the resource were empty or missing. Raise to fail the renders that wait for it. Not called for `None` or failed downloads. Each worker reports on its own. `line_breaking` is where labels may break into lines: by UAX #14 (`"unicode"`) or like GL JS (`"gl-js"`). Requires asyncio. See [Threads and event loops](#threads-and-event-loops). |
| `renderer.close()` | Release cached cores and reject new draws. Pending draws may finish and existing images remain usable. Repeated calls are safe. |
| `await renderer.render_view(view, *, global_state=None, feature_state=None)` | A `RenderedImage` of the Web Mercator camera `view`, after loading the resources it needs. Optional `global_state` (`dict`) and `feature_state` (sequence of `FeatureState`) override `["global-state", ...]` and `["feature-state", ...]` for this render. |
| `await renderer.render_tile(tile, *, global_state=None, feature_state=None)` | A `RenderedImage` of the XYZ tile `tile`. Its labels are placed so that tiles join (see below). |
| `await renderer.render(box, *, global_state=None, feature_state=None)` | A `RenderedImage` of the `LngLatBox` `box`. |
| `FeatureState(source, id, state, source_layer=None)` | Per-render `["feature-state", ...]` override for a feature in `source` (and `source_layer` for vector sources), matched by stringified `id`. |
| `renderer.projected(crs)` | A `ProjectedRenderer`: the renderer drawing in the `Crs` `crs`. One renderer can mix CRSs and Web Mercator views, and they share loaded resources. |
| `View(center, zoom, width, height, bearing=0.0, pixel_ratio=1.0, margin=0, pitch=0.0)` | A camera. `center` is (lng, lat) in degrees; `zoom` is the MapLibre zoom (the world is `512 * 2**zoom` CSS pixels wide); `bearing` is degrees clockwise. `pitch` tilts the camera by 0 to 85 degrees (default 0). Projected views require 0. The image is `width` x `height` CSS pixels, times `pixel_ratio` in pixels. `margin` CSS pixels are drawn around it and cropped, so labels near the edge are placed as in a larger map. |
| `Tile(z, x, y, tile_size=256, pixel_ratio=1.0, margin=0)` | An XYZ tile, `tile_size` CSS pixels square. |
| `LngLatBox(bbox, size, pixel_ratio=1.0, margin=0)` | A (west, south, east, north) box in degrees, `size` CSS pixels on its long side; `west > east` crosses the antimeridian. |
| `await renderer.render_encoded(target, format)` | File bytes for a tile, view or box, also on a projected renderer. Pass `"png"`, `"webp"`, `{"webp": 80}` or `{"jpeg": 85}`. Accepts the same `global_state` and `feature_state` keywords as the image methods. |
| `RenderedImage` | `width` and `height` in pixels, `data` (non-premultiplied RGBA8 `bytes`, row by row), and the encoders `await to_png()` and `await to_webp()` (lossless), `await to_webp(quality)` (0–100, lossy color with exact alpha) and `await to_jpeg(quality)` (1–100, flattened over black). |
| `image.attributions` | A tuple of `Attribution` objects in first visible layer order. Each has a `source` ID and the original, unsanitized `html` from the style or TileJSON. The style takes precedence. Zoom and layout visibility determine which sources count, even if no features draw. Each source with a nonblank credit appears once. Different sources can have the same text. |
| `Crs(projjson, tile_matrix_set=None, name=None)` | A CRS: `projjson` is the PROJJSON as a `dict` (for the supported methods, see [Projected coordinate reference systems](https://github.com/Kanahiro/ml2drender#projected-coordinate-reference-systems)); anything else raises `TypeError`. `tile_matrix_set` is the CRS's tile grid, which tiles and cameras need: a `TileMatrixSet`, or an OGC 2D TileMatrixSet (2.0) as a `dict`. `name` is the name MapLibre GL JS knows it by (`addProjection`), which `to_style` needs. |
| `TileMatrixSet(origin, extent_at_zoom0)` | MapLibre GL JS's tile grid for a CRS (`addProjection`): tile 0/0/0 is a square of side `extent_at_zoom0` whose top-left corner is `origin` (min x, max y), in CRS units. Each zoom level splits every tile into four. Use it when the tiles are shown by MapLibre GL JS (pass the grid given to `addProjection`). Use an OGC 2D TileMatrixSet `dict` for a published grid, or for one this form cannot describe: scales not halved at each level, tiles not square or not 2^z × 2^z, a fixed list of levels. |
| `projected.project((lng, lat))` | Degrees to CRS coordinates `(x, y)`, or `None` outside the domain. No grid is required. |
| `projected.unproject((x, y))` | CRS coordinates to `(lng, lat)` in degrees, or `None` where the inverse has no point. |
| `await projected.render(box)` | A `RenderedImage` of the `ProjectedBox` `box`. An unsupported CRS raises `RuntimeError`. |
| `await projected.render_tile(tile)` | Tile `z/x/y` of the CRS's grid, `tile_size` CSS pixels wide and as high as the grid's tiles are. Its labels are placed so that tiles join (see below). In an OGC set, `z` is an index of its `tileMatrices`. Without a `tile_matrix_set` it raises `TypeError`. |
| `projected.tile_pixels(tile)` | Output `(width, height)` before rendering a tile on this CRS's grid, including rectangular OGC tiles. Requires a tile matrix set. |
| `await projected.render_view(view)` | The camera `view` in the CRS: the same area as MapLibre GL JS draws with that center, zoom and bearing once the CRS is registered with `addProjection`. At zoom 0, a tile of the grid's first level (tile 0/0/0 of a `TileMatrixSet`) is 512 CSS pixels wide. Without a `tile_matrix_set` it raises `TypeError`. |
| `await projected.get_tile(SourceTile(source, z, x, y))` | The data of the style's source `source` in tile `z/x/y` of the CRS's grid, for MapLibre GL JS to draw the style in the CRS from: an MVT for vector and GeoJSON sources, a 512 px PNG for raster and image sources, a 512 px terrarium PNG for raster-dem sources. |
| `projected.to_style(tiles)` | The style for MapLibre GL JS to draw in the CRS (registered as `crs.name`) from tiles of `get_tile`, whose URL templates `tiles(source)` gives. |
| `ProjectedBox(bbox, size=None, pixel_ratio=1.0, margin=0, *, width=None, height=None)` | A box of a CRS. `bbox` is `(min_x, min_y, max_x, max_y)` in CRS units (degrees for longlat), easting first, with the CRS's y axis up. The image has the box's aspect ratio and `size` CSS pixels on its long side. Instead of `size`, `width` and `height` give the image's CSS pixels: if its aspect ratio is not the box's, shapes stretch, but line widths, circles, labels, icons and patterns do not. The rest is as in `View`. For a rotated view, use `render_view`. |

Read `.pixels` on a `View`, `Tile`, `LngLatBox` or `ProjectedBox` to get the output `(width, height)` without fetching resources or rendering. Dimensions include `pixel_ratio` and exclude the cropped margin. Box sides are rounded to whole CSS pixels (at least one) before applying `pixel_ratio`. Both steps round halves up. `Tile.pixels` assumes square tiles. Use `projected.tile_pixels(tile)` when the grid determines the aspect ratio.

Tiles (`render_tile`) get their labels placed so that tiles rendered separately join, like MapLibre Native's tile mode: a point label crossing a tile border is drawn whole in both tiles or in neither. Point labels crossing a border are placed first, from the vector tiles' buffers, the same way in both tiles; `symbol-placement: line` labels and `symbol-avoid-edges` labels stay inside the tile, and `line-center` labels may be cut at the border. Render tiles with no `margin`: each then needs only the vector tiles under it, as long as their buffers hold the point labels reaching into it. Other views place labels for the image alone, as MapLibre GL JS does.

Buildings (`fill-extrusion`) are drawn in views of flat maps and, as roofs seen from above, in tiles. Globes skip them. Unknown layer types are skipped.

A `style` that is not a JSON-serializable `dict` with a `layers` list raises `TypeError`; out-of-range arguments raise `ValueError` (the JavaScript packages' `RangeError`); rendering errors raise `RuntimeError`. Type hints and docstrings ship with the package (inline Python annotations, `_native.pyi` and `py.typed`). The sans-IO steps (`needs` / `provide` / `render`) stay in `ml2drender._native.Renderer`, which is not a public API.

`Crs.epsg(code, tile_matrix_set=None)` takes an integer and returns a fresh CRS named e.g. `EPSG:32654`. `Crs.epsg_codes()` lists the available codes. A missing code raises `ValueError`. The offline catalog uses the [EPSG Geodetic Parameter Dataset](https://epsg.org/terms-of-use.html) v13.108, © IOGP. The renderer uses east, north coordinates without datum transformations.

In a projected CRS, the renderer projects vector vertices directly and warps raster, hillshade and color-relief layers from Web Mercator.

```python
grid = ml2drender.TileMatrixSet((-2_000_000, 6_000_000), 4_000_000)
utm = renderer.projected(ml2drender.Crs.epsg(32654, tile_matrix_set=grid))

# a box in CRS units
box = ml2drender.ProjectedBox((300_000, 3_900_000, 500_000, 4_100_000), size=512)
width, height = box.pixels  # (512, 512)
image = await utm.render(box)
# a tile of the CRS's grid
image = await utm.render_tile(ml2drender.Tile(3, 4, 2))
# a camera
image = await utm.render_view(ml2drender.View((139.767, 35.681), zoom=6, width=800, height=600, bearing=30))
```

## Migrating from 0.7

| 0.7 | 1.0 |
|---|---|
| `Renderer(style, load=None)` | `MapRenderer(style, load_resource=None, cache_ttl=300.0)` |
| `await renderer.render_view(view)` → RGBA `bytes` | → `RenderedImage` (`.data` is the RGBA `bytes`) |
| `View.tile(z, x, y, tile_size)` with `render_view` | `await renderer.render_tile(Tile(z, x, y, tile_size))` |
| `view.pixels`, `box.pixels` | `image.width`, `image.height` after rendering. The current API also supports `.pixels` before rendering. |
| `encode_png(rgba, w, h)`, `encode_webp`, `encode_jpeg(..., quality)` | `await image.to_png()`, `to_webp()`, `to_jpeg(quality)` |
| `renderer.projected(projjson, tile_matrix_set)` | `renderer.projected(Crs(projjson, tile_matrix_set))` |
| `await projected.render_tile(z, x, y, tile_size, pixel_ratio, margin)` | `await projected.render_tile(Tile(z, x, y, tile_size, pixel_ratio, margin))` |
| `RuntimeError` for a tile not of the grid or a center outside the CRS | `ValueError` |

## License

BSD-3-Clause
