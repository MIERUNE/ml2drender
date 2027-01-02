# ml2drender (Swift)

Swift package of [ml2drender](https://github.com/Kanahiro/ml2drender), a 2D map renderer for MapLibre styles written in pure Rust. It needs no GPU and links no C libraries.

The Swift package is experimental: its API and distribution may change in any release, and it is tested only in CI (no app uses it yet).

Add the package with Swift Package Manager (Xcode: File › Add Package Dependencies) and depend on its `Ml2drender` library:

```swift
dependencies: [
    .package(url: "https://github.com/Kanahiro/ml2drender", from: "1.1.0"),
],
targets: [
    .target(name: "MyApp", dependencies: [.product(name: "Ml2drender", package: "ml2drender")]),
]
```

It runs on iOS 15+ and macOS 12+, arm64 only (iOS devices, iOS simulators on Apple silicon, Apple silicon Macs). The native code is an XCFramework attached to each release, which Swift Package Manager downloads and verifies by checksum.

## Usage

The API is that of the JavaScript packages ([`@ml2d/render` and `@ml2d/render-node`](https://github.com/Kanahiro/ml2drender#javascript-api)) and the [Python package](https://github.com/Kanahiro/ml2drender/tree/main/crates/python#readme), with Swift names.

Swift, Python and Node use the ICU4X dictionary to wrap Thai, Lao, Khmer and Burmese labels. WebAssembly uses the host’s `Intl.Segmenter` when available. Different dictionaries can change line breaks, label collisions and the resulting pixels.

A `MapRenderer` draws images of a style. It is an actor, and fetches the resources the images need (TileJSON, GeoJSON, sprites, tiles, glyph ranges) concurrently with `URLSession.shared`. You can override fetching with an async `loadResource` closure. Styles, PROJJSON and OGC tile grids are JSON `Data`.

```swift
import Foundation
import Ml2drender

let (style, _) = try await URLSession.shared.data(from: URL(string: "https://demotiles.maplibre.org/style.json")!)

let renderer = try MapRenderer(style: style)
let image = try await renderer.renderTile(Tile(z: 5, x: 28, y: 12, tileSize: 512))
for credit in image.attributions { print(credit.source, credit.html) }
// or a camera: try await renderer.renderView(View(center: LngLat(139.767, 35.681), zoom: 5, width: 512, height: 512))
try await image.pngData().write(to: URL(fileURLWithPath: "tile.png"))
```

HTTP 404 means a missing resource (an empty vector tile, or a raster tile replaced by its parent). Other HTTP statuses throw `Ml2drenderError.httpStatus(_:url:)`, and network errors propagate as `URLError`. Redirects are followed and `URLSession.shared`'s cache applies. Resource URLs are used exactly as the style writes them, so make `glyphs`, `sprite` and TileJSON URLs absolute.

Resources within each stage are fetched concurrently. A failed or cancelled render (cancel its `Task`) cancels and awaits its outstanding loads that no other render waits for. Decoding and drawing run on the renderer's actor, one render at a time; the asynchronous API covers resource I/O and encoding (off the caller's actor).

A `MapRenderer` keeps the resources and tiles it has decoded, so later images load only what is missing, for `cacheTTL` seconds. Renders of one renderer overlap: while one waits for resources, others fetch theirs, and a resource several of them need is fetched once. Fetched bytes are not cached (beyond `URLSession`'s own cache).

For authentication, custom timeouts or non-HTTP sources (bundled files, an MBTiles reader…), pass `loadResource`: a `@Sendable (String) async throws -> Data?` returning `nil` for a missing resource. Throw for other failures; the error propagates out of the render. The loader must allow concurrent calls and cancellation. For example, to send a token:

```swift
let session = URLSession(configuration: .default)
let renderer = try MapRenderer(style: style, loadResource: { url in
    var request = URLRequest(url: URL(string: url)!)
    request.setValue("Bearer ...", forHTTPHeaderField: "Authorization")
    let (data, response) = try await session.data(for: request)
    let status = (response as! HTTPURLResponse).statusCode
    if status == 404 { return nil }
    guard (200..<300).contains(status) else { throw URLError(.badServerResponse) }
    return data
})
```

### MapKit

`StyleTileOverlay` is an `MKTileOverlay` drawing a renderer's tiles (`renderTile`, as PNG, at the screen's scale) in place of Apple's map:

```swift
let overlay = StyleTileOverlay(renderer: try MapRenderer(style: style))
mapView.addOverlay(overlay, level: .aboveLabels)
mapView.isRotateEnabled = false  // MapKit turns the tiles, labels included
mapView.isPitchEnabled = false

// in MKMapViewDelegate
func mapView(_ mapView: MKMapView, rendererFor overlay: MKOverlay) -> MKOverlayRenderer {
    MKTileOverlayRenderer(tileOverlay: overlay as! MKTileOverlay)
}
```

## API

All image and encoded output methods, including projected draws, accept optional `globalState:` and `featureState:` arguments as UTF-8 JSON `Data`. The former is an object, the latter an array of entries with a source ID, optional `sourceLayer`, feature ID and state object. Omitting either argument restores its defaults for that draw. Overlapping draws can use different values.

```swift
let image = try await renderer.renderView(
    view,
    globalState: Data(#"{"theme":"dark"}"#.utf8),
    featureState: Data(#"[{"source":"places","id":1,"state":{"selected":true}}]"#.utf8)
)
```

| | |
|---|---|
| `CompiledStyle(style:sourceFilters:)` | Parse and compile `style` (style JSON `Data`, with optional `sourceFilters` JSON `Data`) once into an immutable, `Sendable` handle. Pass it to `MapRenderer(style:)` to skip recompiling across renderers, tasks and cache expirations while keeping each renderer's decoded resources independent. |
| `MapRenderer(style:loadResource:cacheTTL:cacheTiles:sourceFilters:onResourceError:lineBreaking:)` | A renderer of `style` (style JSON `Data` or a `CompiledStyle`), fixed for its life. `loadResource` is an optional `MapRenderer.Loader`, `@Sendable (String) async throws -> Data?`. Decoded resources are reused by renders within `cacheTTL` seconds (default 300) of when they started being kept; `0` disables reuse (and lowers peak memory), `.infinity` never expires. `cacheTiles` (a `TileRetention`) is what is kept when the last overlapping render finishes: the tile cache (`.lru`, default), at most one overzoom vector parent per source (`.parent`) or no tiles (`.none`); the last two release layer buckets and keep the style, TileJSON, sprites and glyphs until `cacheTTL` expires. `sourceFilters` is a JSON object of filters of vector and GeoJSON sources by source ID (as `Data`; pass on `CompiledStyle` when using one): a feature must pass both the source filter and the layer filter. Each can use legacy syntax or expressions. `onResourceError` receives a `ResourceFailure` (`url`, `kind`, `message`) for each downloaded resource that could not be read, such as an HTML page served instead of a tile. The map is still drawn, as if the resource were empty or missing. Throw to fail the renders that wait for it. Not called for `nil` or failed downloads. `lineBreaking` is where labels may break into lines: by UAX #14 (`.unicode`, default) or like GL JS (`.glJs`). An actor: safe to call from any task. |
| `await renderer.dispose()` | Release the cache and reject new draws. Pending draws may finish and existing images remain usable. Repeated calls are safe. |
| `try await renderer.renderView(view)` | A `RenderedImage` of the Web Mercator camera `view`, after loading the resources it needs. |
| `try await renderer.renderTile(tile)` | A `RenderedImage` of the XYZ tile `tile`. Its labels are placed so that tiles join (see below). |
| `try await renderer.render(box)` | A `RenderedImage` of the `LngLatBox` `box`. |
| `try renderer.projected(crs)` | A `ProjectedRenderer`: the renderer drawing in the `Crs` `crs`. One renderer can mix CRSs and Web Mercator views, and they share loaded resources. |
| `View(center:zoom:width:height:bearing:pitch:pixelRatio:margin:)` | A camera. `center` is a `LngLat(lng, lat)` in degrees; `zoom` is the MapLibre zoom (the world is `512 * 2^zoom` CSS pixels wide); `bearing` is degrees clockwise. `pitch` tilts the camera by 0 to 85 degrees (default 0). Projected views require 0. The image is `width` x `height` CSS pixels, times `pixelRatio` in pixels. `margin` CSS pixels are drawn around it and cropped, so labels near the edge are placed as in a larger map. |
| `Tile(z:x:y:tileSize:pixelRatio:margin:)` | An XYZ tile, `tileSize` (default 256) CSS pixels square. |
| `LngLatBox(west:south:east:north:size:pixelRatio:margin:)` | A box in degrees, `size` CSS pixels on its long side; `west > east` crosses the antimeridian. |
| `try await renderer.renderEncoded(target, format: .png)` | File `Data` for a tile, view or box, also on a projected renderer. Formats are `.png`, `.webp`, `.lossyWebp(quality: 80)` and `.jpeg(quality: 85)`. |
| `RenderedImage` | `width` and `height` in pixels, `data` (non-premultiplied RGBA8 `Data`, row by row), and the encoders `try await pngData()` and `try await webpData()` (lossless), `try await webpData(quality:)` (0–100, lossy color with exact alpha) and `try await jpegData(quality:)` (1–100, flattened over black). |
| `image.attributions` | A list of `Attribution` values in first visible layer order. Each has a `source` ID and the original, unsanitized `html` from the style or TileJSON. The style takes precedence. Zoom and layout visibility determine which sources count, even if no features draw. Each source with a nonblank credit appears once. Different sources can have the same text. |
| `Crs(projjson:tileMatrixSet:name:)` | A CRS: `projjson` is the PROJJSON as `Data` (for the supported methods, see [Projected coordinate reference systems](https://github.com/Kanahiro/ml2drender#projected-coordinate-reference-systems)); anything but a JSON object throws `invalidArgument`. `tileMatrixSet` is the CRS's tile grid, which tiles and cameras need. `name` is the name MapLibre GL JS knows it by (`addProjection`), which `toStyle` needs. |
| `TileMatrixSet.quad(originX:originY:extentAtZoom0:)` | MapLibre GL JS's tile grid for a CRS (`addProjection`): tile 0/0/0 is a square of side `extentAtZoom0` whose top-left corner is (`originX`, `originY`) (min x, max y), in CRS units. Each zoom level splits every tile into four. Use it when the tiles are shown by MapLibre GL JS (pass the grid given to `addProjection`). |
| `TileMatrixSet.ogc(json)` | An OGC 2D TileMatrixSet (2.0) as JSON `Data`, for a published grid, or for one `quad` cannot describe: scales not halved at each level, tiles not square or not 2^z × 2^z, a fixed list of levels. |
| `try projected.project(LngLat(lng, lat))` | Degrees to CRS coordinates `(x, y)`, or `nil` outside the domain. No grid is required. |
| `try projected.unproject(x: x, y: y)` | CRS coordinates to `LngLat` in degrees, or `nil` where the inverse has no point. |
| `try await projected.render(box)` | A `RenderedImage` of the `ProjectedBox` `box`. An unsupported CRS throws `renderFailed`. |
| `try await projected.renderTile(tile)` | Tile `z/x/y` of the CRS's grid, `tileSize` CSS pixels wide and as high as the grid's tiles are. Its labels are placed so that tiles join (see below). In an OGC set, `z` is an index of its `tileMatrices`. Without a `tileMatrixSet` it throws `invalidArgument`. |
| `try await projected.renderView(view)` | The camera `view` in the CRS: the same area as MapLibre GL JS draws with that center, zoom and bearing once the CRS is registered with `addProjection`. At zoom 0, a tile of the grid's first level (tile 0/0/0 of a `quad` grid) is 512 CSS pixels wide. Without a `tileMatrixSet` it throws `invalidArgument`. |
| `try await projected.getTile(SourceTile(source:z:x:y:))` | The data of the style's source `source` in tile `z/x/y` of the CRS's grid, for MapLibre GL JS to draw the style in the CRS from: an MVT for vector and GeoJSON sources, a 512 px PNG for raster and image sources, a 512 px terrarium PNG for raster-dem sources. |
| `try projected.toStyle(tiles:)` | The style (JSON `Data`) for MapLibre GL JS to draw in the CRS (registered as `crs.name`) from tiles of `getTile`, whose URL templates `tiles(source)` gives. |
| `ProjectedBox(minX:minY:maxX:maxY:size:pixelRatio:margin:)`, `ProjectedBox(minX:minY:maxX:maxY:width:height:pixelRatio:margin:)` | A box of a CRS, in CRS units (degrees for longlat), easting first, with the CRS's y axis up. The image has the box's aspect ratio and `size` CSS pixels on its long side. Instead of `size`, `width` and `height` give the image's CSS pixels: if its aspect ratio is not the box's, shapes stretch, but line widths, circles, labels, icons and patterns do not. The rest is as in `View`. For a rotated view, use `renderView`. |
| `StyleTileOverlay(renderer:)` | A MapKit `MKTileOverlay` of `renderer`'s tiles (see [MapKit](#mapkit)). |

Tiles (`renderTile`) get their labels placed so that tiles rendered separately join, like MapLibre Native's tile mode: a point label crossing a tile border is drawn whole in both tiles or in neither. Point labels crossing a border are placed first, from the vector tiles' buffers, the same way in both tiles; `symbol-placement: line` labels and `symbol-avoid-edges` labels stay inside the tile, and `line-center` labels may be cut at the border. Render tiles with no `margin`: each then needs only the vector tiles under it, as long as their buffers hold the point labels reaching into it. Other views place labels for the image alone, as MapLibre GL JS does.

The standard build skips `fill-extrusion` layers. Unknown layer types are skipped.

Errors are `Ml2drenderError`: a `style` that is not a JSON object with a `layers` array, and invalid or out-of-range arguments, throw `.invalidArgument(message)` (the JavaScript packages' `TypeError` and `RangeError`); rendering errors throw `.renderFailed(message)`; the default loader throws `.httpStatus(status, url:)`. A panic of the core becomes `.renderFailed` instead of ending the app. The C ABI under the package (`Ml2drenderFFI`, `include/ml2drender.h`) is not a public API.

`Crs.epsg(_:tileMatrixSet:)` takes an integer and returns a CRS named e.g. `EPSG:32654`. `Crs.epsgCodes` lists the available codes. A missing code throws `Ml2drenderError.invalidArgument`. The offline catalog uses the [EPSG Geodetic Parameter Dataset](https://epsg.org/terms-of-use.html) v13.108, © IOGP. The renderer uses east, north coordinates without datum transformations.

In a projected CRS, the renderer projects vector vertices directly and warps raster, hillshade and color-relief layers from Web Mercator.

```swift
let grid = TileMatrixSet.quad(originX: -2_000_000, originY: 6_000_000, extentAtZoom0: 4_000_000)
let utm = try renderer.projected(.epsg(32654, tileMatrixSet: grid))

// a box in CRS units
var image = try await utm.render(ProjectedBox(minX: 300_000, minY: 3_900_000, maxX: 500_000, maxY: 4_100_000, size: 512))
// a tile of the CRS's grid
image = try await utm.renderTile(Tile(z: 3, x: 4, y: 2))
// a camera
image = try await utm.renderView(View(center: LngLat(139.767, 35.681), zoom: 6, width: 800, height: 600, bearing: 30))
```

## Development

The XCFramework is built from this repository with `pnpm build:apple` (Rust only, so it builds on Linux too), and `crates/apple/Package.swift` uses that local build: `swift test --package-path crates/apple` on macOS. The `Package.swift` at the repository root is the one for apps; its URL and checksum of the release's XCFramework are written in each release's tag.

## License

BSD-3-Clause
