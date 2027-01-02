// MapLibre style 2D renderer with asynchronous resource fetching. The API is that of the JavaScript packages
// (`@ml2d/render`, `@ml2d/render-node`) and the Python package, with Swift names; this file is a port of their
// `api.ts`.

import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
import Ml2drenderFFI

/// An error of ml2drender.
public enum Ml2drenderError: Error, Equatable, Sendable {
    /// An argument is invalid (JavaScript's `TypeError` or `RangeError`, Python's `TypeError` or `ValueError`).
    case invalidArgument(String)
    /// The renderer failed: an unsupported CRS, resource requests that did not settle, a panic of the core.
    case renderFailed(String)
    /// The default loader got this HTTP status (other than 404, a missing resource) for `url`.
    case httpStatus(Int, url: String)
}

/// A longitude and latitude in degrees.
public struct LngLat: Sendable, Hashable {
    public var lng: Double
    public var lat: Double

    public init(_ lng: Double, _ lat: Double) {
        self.lng = lng
        self.lat = lat
    }
}

/// A camera, of Web Mercator (``MapRenderer/renderView(_:globalState:featureState:)``) or of a CRS (``ProjectedRenderer/renderView(_:globalState:featureState:)``).
///
/// `center` is the image center. `zoom` is the MapLibre GL JS zoom: the world (in a CRS: tile 0/0/0 of its grid) is
/// `512 * 2^zoom` CSS pixels wide. `bearing` is degrees clockwise from north (in a CRS: from its y axis) of the
/// direction that is up. The image is `width` x `height` CSS pixels, times `pixelRatio` in pixels. `margin` CSS
/// pixels are drawn around it and cropped, so that labels near the edge are placed as in a larger map.
public struct View: Sendable, Hashable {
    public var center: LngLat
    public var zoom: Double
    public var width: Int
    public var height: Int
    public var bearing: Double
    /// Camera tilt from 0 through 85 degrees. Projected views require zero.
    public var pitch: Double
    public var pixelRatio: Double
    public var margin: Int

    public init(center: LngLat, zoom: Double, width: Int, height: Int, bearing: Double = 0, pitch: Double = 0, pixelRatio: Double = 1, margin: Int = 0) {
        self.center = center
        self.zoom = zoom
        self.width = width
        self.height = height
        self.bearing = bearing
        self.pitch = pitch
        self.pixelRatio = pixelRatio
        self.margin = margin
    }
}

/// An XYZ tile: `z` in 0...30, `x` from the west and `y` from the north in 0..<2^z, `tileSize` CSS pixels square (in
/// a CRS: wide). `pixelRatio` and `margin` are those of ``View``.
public struct Tile: Sendable, Hashable {
    public var z: Int
    public var x: Int
    public var y: Int
    public var tileSize: Int
    public var pixelRatio: Double
    public var margin: Int

    public init(z: Int, x: Int, y: Int, tileSize: Int = 256, pixelRatio: Double = 1, margin: Int = 0) {
        self.z = z
        self.x = x
        self.y = y
        self.tileSize = tileSize
        self.pixelRatio = pixelRatio
        self.margin = margin
    }
}

/// A longitude/latitude box in Web Mercator. The image has the box's aspect ratio, `size` CSS pixels on its long
/// side, at the zoom that fits the box into it.
///
/// `west > east` crosses the antimeridian. Latitudes are clamped to Web Mercator's ±85.0511°. `pixelRatio` and
/// `margin` are those of ``View``.
public struct LngLatBox: Sendable, Hashable {
    public var west: Double
    public var south: Double
    public var east: Double
    public var north: Double
    public var size: Int
    public var pixelRatio: Double
    public var margin: Int

    public init(west: Double, south: Double, east: Double, north: Double, size: Int, pixelRatio: Double = 1, margin: Int = 0) {
        self.west = west
        self.south = south
        self.east = east
        self.north = north
        self.size = size
        self.pixelRatio = pixelRatio
        self.margin = margin
    }
}

/// A box of a CRS (see ``MapRenderer/projected(_:)``).
///
/// The box is in CRS units (degrees for longlat), easting/longitude as x whatever the CRS's axis order, with the
/// CRS's y axis up. The image has the box's aspect ratio and `size` CSS pixels on its long side, or is `width` x
/// `height` CSS pixels. If the aspect ratio of the latter is not the box's, CRS units are scaled differently in x and
/// y: shapes stretch, while line widths, circles, labels, icons and patterns do not. The style's zoom is that
/// of the geometric mean of the two scales. `pixelRatio` and `margin` are those of ``View``. For a rotated view, use
/// ``ProjectedRenderer/renderView(_:globalState:featureState:)``.
///
/// Vector layers are drawn with projected vertices; raster, hillshade and color-relief are rendered in Web Mercator
/// and warped.
public struct ProjectedBox: Sendable, Hashable {
    public var minX: Double
    public var minY: Double
    public var maxX: Double
    public var maxY: Double
    public var imageSize: ImageSize
    public var pixelRatio: Double
    public var margin: Int

    /// The CSS pixels of the image of a box.
    public enum ImageSize: Sendable, Hashable {
        /// The box's aspect ratio, with this many pixels on the long side.
        case longSide(Int)
        case exact(width: Int, height: Int)
    }

    public init(minX: Double, minY: Double, maxX: Double, maxY: Double, size: Int, pixelRatio: Double = 1, margin: Int = 0) {
        self.init(minX, minY, maxX, maxY, .longSide(size), pixelRatio, margin)
    }

    public init(
        minX: Double, minY: Double, maxX: Double, maxY: Double, width: Int, height: Int, pixelRatio: Double = 1,
        margin: Int = 0
    ) {
        self.init(minX, minY, maxX, maxY, .exact(width: width, height: height), pixelRatio, margin)
    }

    private init(
        _ minX: Double, _ minY: Double, _ maxX: Double, _ maxY: Double, _ imageSize: ImageSize, _ pixelRatio: Double,
        _ margin: Int
    ) {
        self.minX = minX
        self.minY = minY
        self.maxX = maxX
        self.maxY = maxY
        self.imageSize = imageSize
        self.pixelRatio = pixelRatio
        self.margin = margin
    }
}

/// The tile grid of a CRS.
public enum TileMatrixSet: Sendable, Hashable {
    /// MapLibre GL JS's `TileMatrixSet` (`addProjection`): tile 0/0/0 is the square of side `extentAtZoom0` whose
    /// top-left corner is (`originX`, `originY`) (min x, max y), in CRS units. Each zoom splits every tile in four;
    /// x grows east, y south. Use it when the tiles are shown by GL JS, with the grid given to its `addProjection`.
    case quad(originX: Double, originY: Double, extentAtZoom0: Double)
    /// An OGC 2D TileMatrixSet (2.0) as JSON, for a published grid (a TileMatrixSet registry, an OGC API - Tiles
    /// server, a national grid) or one `quad` cannot describe. Its `tileMatrices` are the zoom levels
    /// (`cellSize`, `pointOfOrigin` in the CRS's axis order, `cornerOfOrigin`, `tileWidth`, `tileHeight`,
    /// `matrixWidth` and `matrixHeight` are read; `variableMatrixWidths` are not supported).
    case ogc(Data)

    func json() throws -> String {
        switch self {
        case let .quad(x, y, extent):
            let grid: [String: Any] = ["origin": [x, y], "extentAtZoom0": extent]
            return String(decoding: try JSONSerialization.data(withJSONObject: grid), as: UTF8.self)
        case let .ogc(data):
            return String(decoding: data, as: UTF8.self)
        }
    }
}

/// A CRS, with MapLibre GL JS's tile grid and name for it: what `addProjection` registers.
///
/// `projjson` is the PROJJSON (JSON) of a geographic or projected CRS (or of a bound or compound CRS of one).
/// Supported methods: Transverse Mercator, Mercator, Pseudo Mercator, Lambert Conic Conformal, Albers Equal Area,
/// Equidistant Conic, Polar and Oblique Stereographic, Hotine Oblique Mercator, Krovak, Colombia Urban,
/// Cassini-Soldner, American Polyconic, Lambert Azimuthal Equal Area, Azimuthal Equidistant, Lambert Cylindrical Equal
/// Area, Equidistant Cylindrical, Orthographic, Equal Earth, Mollweide, Robinson, Sinusoidal, Natural Earth, Winkel
/// Tripel, Aitoff, Hammer, Eckert IV and VI, Gnomonic, Vertical Perspective (spherical), Miller Cylindrical and PROJ's
/// Geostationary Satellite, without datum shifts. Coordinates are east and north: negate those of a CRS that counts to
/// the west or south.
///
/// `tileMatrixSet` is the CRS's tile grid, which a CRS does not have by itself. Required by `renderTile`, `getTile`
/// and `renderView` (whose zoom is the grid's); `render` of a box works without it. `name` is the name GL JS knows
/// the CRS by (`addProjection`'s `name`, `projection.type` of `toStyle`'s style); required by `toStyle` only.
public struct Crs: Sendable, Hashable {
    /// Available numeric EPSG codes in ascending order.
    public static let epsgCodes: [Int] = {
        let codes = ml2d_epsg_codes()
        return UnsafeBufferPointer(start: codes.ptr, count: codes.len).map { Int($0) }
    }()

    /// Looks up a numeric EPSG code offline and sets the name to e.g. `EPSG:6677`.
    /// Supply a tile grid for tiles and cameras. Throws ``Ml2drenderError/invalidArgument(_:)``
    /// for codes outside the catalog.
    public static func epsg(_ code: Int, tileMatrixSet: TileMatrixSet? = nil) throws -> Crs {
        guard let number = UInt32(exactly: code) else { throw invalid("EPSG:\(code) is not in the offline catalog") }
        let definition = try take(ml2d_epsg(number), Ml2drenderError.invalidArgument)
        return Crs(projjson: definition, tileMatrixSet: tileMatrixSet, name: "EPSG:\(code)")
    }

    public var projjson: Data
    public var tileMatrixSet: TileMatrixSet?
    public var name: String?

    public init(projjson: Data, tileMatrixSet: TileMatrixSet? = nil, name: String? = nil) {
        self.projjson = projjson
        self.tileMatrixSet = tileMatrixSet
        self.name = name
    }
}

/// A source of the style in tile `z/x/y` of a CRS's grid (see ``ProjectedRenderer/getTile(_:)``).
///
/// `source` is a vector, GeoJSON, raster, raster-dem or image source of the style. `z` is a zoom level of the grid
/// (an index of an OGC set's `tileMatrices`); `x` counts from the grid's west edge, `y` from its north edge (south
/// for `cornerOfOrigin: "bottomLeft"`).
public struct SourceTile: Sendable, Hashable {
    public var source: String
    public var z: Int
    public var x: Int
    public var y: Int

    public init(source: String, z: Int, x: Int, y: Int) {
        self.source = source
        self.z = z
        self.x = x
        self.y = y
    }
}

/// The attribution of a single source in a rendered image.
public struct Attribution: Sendable, Hashable, Decodable {
    /// Source ID in the style.
    public let source: String
    /// Original, unsanitized HTML from the style or TileJSON.
    public let html: String
}

/// A resource that arrived but could not be read, such as an HTML page served instead of a tile.
public struct ResourceFailure: Sendable, Hashable, Decodable {
    /// What the resource was to be read as.
    public enum Kind: String, Sendable, Decodable {
        case vector, raster, tilejson, geojson, image, sprite, glyphs
        case rasterDEM = "raster-dem"
    }

    public let url: String
    public let kind: Kind
    /// What was wrong, with the URL.
    public let message: String
}

/// File format for a static map.
public enum ImageFormat: Sendable {
    /// Lossless RGBA8 PNG.
    case png
    /// Lossless WebP.
    case webp
    /// Lossy WebP with lossless alpha. Quality is rounded and clamped to 0–100.
    case lossyWebp(quality: Double)
    /// Quality is rounded and clamped to 1–100. Transparency is flattened over black.
    case jpeg(quality: Double)

    fileprivate func encode(_ image: RenderedImage) async throws -> Data {
        switch self {
        case .png: return try await image.pngData()
        case .webp: return try await image.webpData()
        case .lossyWebp(let quality): return try await image.webpData(quality: quality)
        case .jpeg(let quality): return try await image.jpegData(quality: quality)
        }
    }
}

/// A rendered image: `width` x `height` pixels (CSS pixels times `pixelRatio`) of non-premultiplied RGBA8 `data`,
/// row by row. The encoders run off the caller's actor.
public struct RenderedImage: Sendable, Hashable {
    public let width: Int
    public let height: Int
    public let data: Data
    /// One credit per attributed source in first visible layer order, independent of pixel coverage.
    public let attributions: [Attribution]

    /// Lossless PNG. Opaque images use RGB.
    public func pngData() async throws -> Data {
        try encode { ml2d_encode_png($0, $1, $2, $3) }
    }

    /// Lossless WebP.
    public func webpData() async throws -> Data {
        try encode { ml2d_encode_webp($0, $1, $2, $3) }
    }

    /// Lossy WebP at `quality` (0–100, rounded and clamped) with lossless alpha.
    public func webpData(quality: Double) async throws -> Data {
        guard quality.isFinite else { throw Ml2drenderError.invalidArgument("quality must be finite") }
        let q = UInt8(min(100, max(0, jsRound(quality))))
        return try encode { ml2d_encode_webp_lossy($0, $1, $2, $3, q) }
    }

    /// JPEG of `quality` (1–100, rounded and clamped), flattened over black.
    public func jpegData(quality: Double) async throws -> Data {
        guard quality.isFinite else { throw Ml2drenderError.invalidArgument("quality must be finite") }
        let q = UInt8(min(100, max(1, jsRound(quality))))
        return try encode { ml2d_encode_jpeg($0, $1, $2, $3, q) }
    }

    private func encode(_ encoder: (UnsafePointer<UInt8>?, Int, UInt32, UInt32) -> Ml2dBytes) throws -> Data {
        try data.withUnsafeBytes {
            try take(encoder($0.bindMemory(to: UInt8.self).baseAddress, $0.count, UInt32(width), UInt32(height)))
        }
    }
}

private let uint32Max = Int(UInt32.max)

/// JavaScript's `Math.round` (halves up, as the core rounds sizes), not Swift's (halves away from zero).
func jsRound(_ value: Double) -> Double { (value + 0.5).rounded(.down) }

private func invalid(_ message: String) -> Ml2drenderError { .invalidArgument(message) }

private func checkMargin(_ margin: Int) throws {
    guard (0...uint32Max).contains(margin) else { throw invalid("margin must be a uint32 integer") }
}

private func checkSize(_ width: Int, _ height: Int, _ pixelRatio: Double) throws {
    for (name, value) in [("width", width), ("height", height)] where !(1...uint32Max).contains(value) {
        throw invalid("\(name) must be a positive uint32 integer")
    }
    guard pixelRatio.isFinite, pixelRatio > 0 else { throw invalid("pixelRatio must be finite and positive") }
}

private func coreView(_ view: View, tiled: Bool) throws -> CoreView {
    for (name, value) in [("lng", view.center.lng), ("lat", view.center.lat), ("zoom", view.zoom), ("bearing", view.bearing)]
    where !value.isFinite {
        throw invalid("\(name) must be finite")
    }
    guard (0...85).contains(view.pitch) else { throw invalid("pitch must be between 0 and 85") }
    try checkSize(view.width, view.height, view.pixelRatio)
    try checkMargin(view.margin)
    return CoreView(
        lng: view.center.lng, lat: view.center.lat, zoom: view.zoom, bearing: view.bearing, pitch: view.pitch, width: view.width,
        height: view.height, pixelRatio: view.pixelRatio, margin: view.margin, tiled: tiled
    )
}

private func coreBox(
    projjson: String, bbox: [Double], width: Int, height: Int, pixelRatio: Double, margin: Int, bearing: Double = 0,
    tiled: Bool = false
) throws -> CoreView {
    try checkMargin(margin)
    try checkSize(width, height, pixelRatio)
    guard (bbox + [bearing]).allSatisfy(\.isFinite) else { throw invalid("bbox and bearing must be finite") }
    return CoreView(
        projected: (projjson, bbox), bearing: bearing, width: width, height: height, pixelRatio: pixelRatio,
        margin: margin, tiled: tiled
    )
}

private func tileView(_ tile: Tile) throws -> View {
    guard (0...30).contains(tile.z) else { throw invalid("z must be an integer in 0..=30") }
    guard tile.tileSize >= 1 else { throw invalid("tileSize must be a positive integer") }
    guard let size = UInt32(exactly: tile.tileSize) else { throw invalid("width must be a positive uint32 integer") }
    let boundsError = "x and y must be integers in 0..2^z"
    guard let x = UInt32(exactly: tile.x), let y = UInt32(exactly: tile.y) else { throw invalid(boundsError) }
    let camera = ml2d_tile_camera(UInt32(tile.z), x, y, size)
    guard camera.width > 0 else { throw invalid(boundsError) }
    return cameraView(camera, tile.pixelRatio, tile.margin)
}

private func cameraView(_ camera: Ml2dCamera, _ pixelRatio: Double, _ margin: Int) -> View {
    let lat = atan(sinh(Double.pi * (1 - 2 * camera.y))) * 180 / .pi
    return View(
        center: LngLat(camera.lng, lat), zoom: camera.zoom, width: Int(camera.width), height: Int(camera.height),
        pixelRatio: pixelRatio, margin: margin
    )
}

/// A side of `side` CSS pixels, rounded, at least 1; throws `name`'s size error where it is no uint32.
private func roundedSide(_ side: Double, _ name: String) throws -> Int {
    let rounded = max(1, jsRound(side))
    guard rounded.isFinite, rounded <= Double(uint32Max) else { throw invalid("\(name) must be a positive uint32 integer") }
    return Int(rounded)
}

private func longSide(_ size: Int) throws -> UInt32 {
    guard let side = UInt32(exactly: size), side > 0 else { throw invalid("size must be a positive uint32 integer") }
    return side
}

private func fitLngLat(_ box: LngLatBox) throws -> View {
    let camera = ml2d_fit_lng_lat(box.west, box.south, box.east, box.north, try longSide(box.size))
    guard camera.width > 0 else { throw invalid("bbox must be (west, south, east, north) with a non-empty area") }
    return cameraView(camera, box.pixelRatio, box.margin)
}

private func prepareCoreStyle(style: Data, sourceFilters: Data?) throws -> Data {
    let json = try? JSONSerialization.jsonObject(with: style)
    guard let object = json as? [String: Any], object["layers"] is [Any] else {
        throw invalid("style must be a JSON object with a layers array")
    }
    if let sourceFilters {
        guard (try? JSONSerialization.jsonObject(with: sourceFilters)) is [String: Any] else {
            throw invalid("sourceFilters must be a JSON object")
        }
        // A member of the style that the core reads them from. The style has at least `layers`.
        let end = style.lastIndex(of: UInt8(ascii: "}"))!
        return style[..<end] + Data(#","ml2drender:source-filters":"#.utf8) + sourceFilters + Data("}".utf8)
    }
    return style
}

/// A MapLibre style parsed and compiled once for reuse across renderers and tasks.
///
/// Pass a ``CompiledStyle`` to ``MapRenderer/init(style:loadResource:cacheTTL:cacheTiles:onResourceError:lineBreaking:)``
/// to skip recompiling the style across renderers and cache expirations while keeping each renderer's decoded tiles,
/// sprites, and glyphs independent. Safe to share across tasks and threads.
public final class CompiledStyle: Sendable {
    /// The original style JSON given at compilation time, for ``ProjectedRenderer/toStyle(tiles:)``.
    public let style: Data
    let handle: StyleHandle

    /// Throws ``Ml2drenderError/invalidArgument(_:)`` if `style` is not a JSON object with a `layers` array (or
    /// `sourceFilters` is not a JSON object), and ``Ml2drenderError/renderFailed(_:)`` if compilation fails.
    public init(style: Data, sourceFilters: Data? = nil) throws {
        let prepared = try prepareCoreStyle(style: style, sourceFilters: sourceFilters)
        self.handle = try StyleHandle(style: String(decoding: prepared, as: UTF8.self))
        self.style = style
    }
}

/// Render a MapLibre style (style JSON) as static 2D RGBA images.
///
/// `loadResource(url)` returns the bytes of a resource, or nil for a missing one (HTTP 404); its errors propagate out
/// of the render. By default resources are fetched with `URLSession.shared` (its cache applies), following redirects;
/// HTTP statuses other than 404 throw ``Ml2drenderError/httpStatus(_:url:)`` and network errors propagate. URLs are
/// passed through as written in the style; use absolute URLs.
///
/// Decoded resources (tiles and their layer geometry, sprites, glyphs) are kept and reused by later renders; the
/// first render `cacheTTL` seconds or more after they started being kept drops them. 0 disables reuse (and drops each
/// layer bucket once drawn, lowering peak memory), `.infinity` never expires. `cacheTiles` is what is kept when the
/// last overlapping render finishes (see ``TileRetention``).
///
/// Renders of one renderer overlap: while one waits for resources, others fetch theirs, and a resource several of them
/// need is fetched once. Decoding and drawing run on the renderer's actor, one at a time; the asynchronous API covers
/// resource I/O.
public actor MapRenderer {
    /// Returns the bytes of the resource at a URL, or nil for a missing one; called concurrently, and cancelled
    /// with the renders that need it.
    public typealias Loader = @Sendable (String) async throws -> Data?

    /// Receives a resource that could not be read. An error it throws fails the renders that wait for the resource.
    public typealias ResourceErrorHandler = @Sendable (ResourceFailure) throws -> Void

    private enum StyleSource: Sendable {
        case json(Data)
        case compiled(StyleHandle)
    }

    /// The style given to the renderer, for ``ProjectedRenderer/toStyle(tiles:)``.
    public nonisolated let style: Data
    private let styleSource: StyleSource
    private let load: Loader
    private let onResourceError: ResourceErrorHandler?
    private let ttl: TimeInterval
    private let tiles: TileRetention
    private let lineBreaking: LineBreaking
    /// The core new renders use, until its TTL expires (with a TTL of 0: until no render uses it, or after
    /// `overlapRenders` renders).
    private var current: Slot?
    private var disposed = false
    private var lastTicket: UInt64 = 0

    /// Throws ``Ml2drenderError/invalidArgument(_:)`` if `style` is not a JSON object with a `layers` array.
    /// `sourceFilters` is a JSON object of filters of vector and GeoJSON sources by source ID. A feature must pass
    /// both the source filter and the layer filter. Each filter is evaluated independently. A
    /// filter is an expression, or one in the older syntax; `pitch`, `bearing`, `distance-from-center` and
    /// `feature-state` are not available. Clusters are filtered like other features, once made. IDs the style does not
    /// have are ignored. ``ProjectedRenderer/getTile(_:)`` and ``ProjectedRenderer/toStyle(tiles:)`` leave the data
    /// and the style as they are.
    ///
    /// `onResourceError` is called on the renderer's actor for each downloaded resource that could not be read. The
    /// map is still drawn, as if the resource were empty or missing, unless it throws. It is not called for nil (HTTP
    /// 404) or for downloads that failed.
    ///
    /// `lineBreaking` is where labels may break into lines (see ``LineBreaking``).
    public init(
        style: Data, loadResource: Loader? = nil, cacheTTL: TimeInterval = 300, cacheTiles: TileRetention = .lru,
        sourceFilters: Data? = nil, onResourceError: ResourceErrorHandler? = nil, lineBreaking: LineBreaking = .unicode
    ) throws {
        guard cacheTTL == .infinity || (cacheTTL.isFinite && cacheTTL >= 0) else {
            throw invalid("cacheTTL must be a finite, non-negative number")
        }
        let prepared = try prepareCoreStyle(style: style, sourceFilters: sourceFilters)
        self.style = style
        self.styleSource = .json(prepared)
        self.load = loadResource ?? defaultLoad
        self.onResourceError = onResourceError
        self.ttl = cacheTTL
        self.tiles = cacheTiles
        self.lineBreaking = lineBreaking
    }

    /// Create a renderer sharing a precompiled ``CompiledStyle`` without recompiling it.
    ///
    /// Pass `sourceFilters` to ``CompiledStyle/init(style:sourceFilters:)`` when compiling the style.
    public init(
        style: CompiledStyle, loadResource: Loader? = nil, cacheTTL: TimeInterval = 300, cacheTiles: TileRetention = .lru,
        onResourceError: ResourceErrorHandler? = nil, lineBreaking: LineBreaking = .unicode
    ) throws {
        guard cacheTTL == .infinity || (cacheTTL.isFinite && cacheTTL >= 0) else {
            throw invalid("cacheTTL must be a finite, non-negative number")
        }
        self.style = style.style
        self.styleSource = .compiled(style.handle)
        self.load = loadResource ?? defaultLoad
        self.onResourceError = onResourceError
        self.ttl = cacheTTL
        self.tiles = cacheTiles
        self.lineBreaking = lineBreaking
    }

    /// Release the cache and reject new draws. In-flight renders can finish. Safe to repeat.
    public func dispose() {
        disposed = true
        current = nil
    }

    /// Draw a tile and return the encoded file.
    public func renderEncoded(_ tile: Tile, format: ImageFormat, globalState: Data? = nil, featureState: Data? = nil) async throws -> Data {
        try await format.encode(renderTile(tile, globalState: globalState, featureState: featureState))
    }

    /// Draw a camera view and return the encoded file.
    public func renderEncoded(_ view: View, format: ImageFormat, globalState: Data? = nil, featureState: Data? = nil) async throws -> Data {
        try await format.encode(renderView(view, globalState: globalState, featureState: featureState))
    }

    /// Draw a bounding box and return the encoded file.
    public func renderEncoded(_ box: LngLatBox, format: ImageFormat, globalState: Data? = nil, featureState: Data? = nil) async throws -> Data {
        try await format.encode(render(box, globalState: globalState, featureState: featureState))
    }

    /// Fetch required resources and return a new RGBA image of a Web Mercator camera.
    /// All drawing methods accept per-draw JSON overrides. Pass an object for `globalState` and an
    /// array of `{source, sourceLayer?, id, state}` entries for `featureState`. Omission restores defaults.
    public func renderView(_ view: View, globalState: Data? = nil, featureState: Data? = nil) async throws -> RenderedImage {
        try await draw(coreView(view, tiled: false), globalState: globalState, featureState: featureState)
    }

    /// ``renderView(_:globalState:featureState:)`` of an XYZ tile of the Web Mercator grid, with labels placed so that tiles rendered
    /// separately join (like MapLibre Native's tile mode).
    ///
    /// A point label crossing the tile's border is drawn whole in both tiles or in neither: point labels crossing a
    /// tile border are placed first, from the vector tiles' buffers, the same way in both tiles;
    /// `symbol-placement: line` labels and `symbol-avoid-edges` labels stay inside the tile, and `line-center` labels
    /// may be cut at the border. No `margin` is needed. Labels near the border may therefore differ from
    /// ``renderView(_:globalState:featureState:)`` of the same area, which places them for that image alone, as GL JS does.
    public func renderTile(_ tile: Tile, globalState: Data? = nil, featureState: Data? = nil) async throws -> RenderedImage {
        try await draw(coreView(tileView(tile), tiled: true), globalState: globalState, featureState: featureState)
    }

    /// ``renderView(_:globalState:featureState:)`` of a longitude/latitude box, `box.size` CSS pixels on the long side.
    public func render(_ box: LngLatBox, globalState: Data? = nil, featureState: Data? = nil) async throws -> RenderedImage {
        try await renderView(fitLngLat(box), globalState: globalState, featureState: featureState)
    }

    /// This renderer drawing in `crs`, on its tile grid. Resources loaded for one CRS serve the others, and Web
    /// Mercator views, too. Throws ``Ml2drenderError/invalidArgument(_:)`` if `crs.projjson` is not a JSON object.
    public nonisolated func projected(_ crs: Crs) throws -> ProjectedRenderer {
        try ProjectedRenderer(renderer: self, crs: crs)
    }

    func draw(_ view: CoreView, globalState: Data?, featureState: Data?) async throws -> RenderedImage {
        let (data, attributions) = try await run(view, exportSource: nil, globalState: globalState, featureState: featureState)
        let (width, height) = (jsRound(Double(view.width) * view.pixelRatio), jsRound(Double(view.height) * view.pixelRatio))
        return RenderedImage(width: Int(width), height: Int(height), data: data, attributions: attributions)
    }

    func run(_ view: CoreView, exportSource: String?, globalState: Data? = nil, featureState: Data? = nil) async throws -> (Data, [Attribution]) {
        try Task.checkCancellation()
        guard !disposed else { throw Ml2drenderError.renderFailed("renderer is disposed") }
        guard globalState?.isEmpty != true, featureState?.isEmpty != true else {
            throw invalid("state must be JSON")
        }
        let slot = try acquire()
        lastTicket += 1
        let ticket = lastTicket
        slot.tickets.append(ticket)
        defer {
            slot.tickets.removeAll { $0 == ticket }
            slot.core.endTicket(ticket)
            release(slot)
        }
        let core = slot.core
        var coreFailed = false
        do {
            // Each batch reveals the next: sources, then tiles, then glyph ranges or raster parents. Other renders
            // move the core's view while this one awaits resources, so each round sets it again.
            for round in 0... {
                coreFailed = true
                try core.setView(view)
                if !slot.stateKnown || slot.globalState != globalState || slot.featureState != featureState {
                    // The global part can succeed before a malformed feature entry fails.
                    // A suspended draw on this retired slot must restore both on resumption.
                    slot.stateKnown = false
                    try core.setState(global: globalState, features: featureState)
                    slot.globalState = globalState
                    slot.featureState = featureState
                    slot.stateKnown = true
                }
                try core.setExportSource(exportSource)
                core.setTicket(ticket)
                let urls = try core.needs()
                coreFailed = false
                if urls.isEmpty { break }
                guard round < 32 else { throw Ml2drenderError.renderFailed("resource requests did not settle") }
                let loads = urls.map { fetch(slot, $0, ticket) }
                // Ends at the first failure, or when this render is cancelled.
                var watcher: AsyncThrowingStream<Void, Error>.Continuation!
                let settled = AsyncThrowingStream<Void, Error> { watcher = $0 }
                for load in loads { load.watchers.append(watcher) }
                do {
                    var left = loads.count
                    for try await _ in settled {
                        left -= 1
                        if left == 0 { break }
                    }
                    try Task.checkCancellation()
                } catch {
                    // Cancel the loads no other render waits for, and wait for them.
                    let abandoned = loads.filter { $0.waiters -= 1; return $0.waiters == 0 }
                    for load in abandoned {
                        slot.pending[load.url] = nil
                        load.task.cancel()
                    }
                    for load in abandoned { _ = try? await load.task.value }
                    throw error
                }
            }
            // Keep the tiles of every render in progress (the first ticket is the oldest).
            let oldest = slot.tickets[0]
            coreFailed = true
            if exportSource != nil { return (try core.exportTile(retaining: oldest), []) }
            return try (core.render(retaining: oldest), core.attributions())
        } catch {
            // Only discard the core if a native call itself failed and may have left it inconsistent.
            if coreFailed, current === slot { current = nil }
            throw error
        }
    }

    /// The load of `url` into `slot`'s core, shared by the renders that need it. It is provided once, for the
    /// newest of them, so that the core keeps it until they have all drawn.
    private func fetch(_ slot: Slot, _ url: String, _ ticket: UInt64) -> Load {
        if let shared = slot.pending[url] {
            shared.ticket = max(shared.ticket, ticket)
            shared.waiters += 1
            return shared
        }
        let shared = Load(url: url, ticket: ticket)
        // On this actor, so it cannot end before the renders waiting for it watch it.
        shared.task = Task { try await self.complete(shared, into: slot) }
        slot.pending[url] = shared
        return shared
    }

    private func complete(_ shared: Load, into slot: Slot) async throws {
        defer { if slot.pending[shared.url] === shared { slot.pending[shared.url] = nil } }
        do {
            let data = try await load(shared.url)
            slot.core.setTicket(shared.ticket)
            slot.core.provide(shared.url, data)
            if let onResourceError {
                for failure in try slot.core.takeFailures() { try onResourceError(failure) }
            }
            for watcher in shared.watchers { watcher.yield() }
        } catch {
            for watcher in shared.watchers { watcher.finish(throwing: error) }
            throw error
        }
    }

    /// The current core, replaced once older than the cache TTL. With a TTL of 0, renders that overlap share one (up
    /// to `overlapRenders`), dropped when the last of them ends.
    private func acquire() throws -> Slot {
        let now = ProcessInfo.processInfo.systemUptime
        if let slot = current, ttl == 0 ? slot.uses >= overlapRenders : now - slot.createdAt >= ttl {
            current = nil
        }
        let slot: Slot
        if let current {
            slot = current
        } else {
            let core: Core
            switch styleSource {
            case .json(let data):
                core = try Core(style: String(decoding: data, as: UTF8.self))
            case .compiled(let handle):
                core = try Core(compiled: handle)
            }
            // A core that discards buckets after each render drops them as soon as they are drawn.
            if ttl == 0 || tiles != .lru { core.setKeepBuckets(false) }
            if lineBreaking == .glJs { core.setGlJsLineBreaks(true) }
            slot = Slot(core: core, createdAt: now)
            current = slot
        }
        slot.active += 1
        slot.uses += 1
        return slot
    }

    private func release(_ slot: Slot) {
        slot.active -= 1
        guard slot.active == 0, current === slot else { return }
        if ttl == 0 {
            current = nil
        } else if tiles != .lru {
            slot.core.trimTiles(keepParent: tiles == .parent)
        }
    }
}

/// The tiles a ``MapRenderer`` keeps when the last overlapping render finishes. ``parent`` and ``none`` release layer
/// buckets and keep the style, TileJSON, sprites and glyphs until `cacheTTL` expires. With a `cacheTTL` of 0
/// everything is dropped, whatever this is.
public enum TileRetention: String, Sendable {
    /// Keep the tile cache.
    case lru
    /// Keep at most one overzoom vector parent per source.
    case parent
    /// Drop all tiles.
    case none
}

/// Where labels may break into lines.
public enum LineBreaking: String, Sendable {
    /// The Unicode line breaking algorithm (UAX #14). A number also stays with the ideograph after it.
    case unicode
    /// Where MapLibre GL JS breaks them. A line can start with a small kana or a closing bracket.
    case glJs
}

/// Zero-TTL renders sharing one core: it keeps what every one of them needs, so too many would raise peak memory.
private let overlapRenders = 16

/// A core and the loads in flight for it; freed with the last render using it.
private final class Slot {
    let core: Core
    let createdAt: TimeInterval
    /// Renders using it, and renders that have used it.
    var active = 0, uses = 0
    var tickets: [UInt64] = []
    var stateKnown = true
    var globalState: Data?
    var featureState: Data?
    var pending: [String: Load] = [:]

    init(core: Core, createdAt: TimeInterval) {
        self.core = core
        self.createdAt = createdAt
    }
}

/// A load shared by renders; `ticket` is the newest of them.
private final class Load {
    let url: String
    var ticket: UInt64
    var waiters = 1
    /// The renders waiting for it, told when it ends.
    var watchers: [AsyncThrowingStream<Void, Error>.Continuation] = []
    var task: Task<Void, Error>!

    init(url: String, ticket: UInt64) {
        self.url = url
        self.ticket = ticket
    }
}

private let defaultLoad: MapRenderer.Loader = { string in
    guard let url = URL(string: string) else { throw invalid("invalid URL: \(string)") }
    let (data, response) = try await URLSession.shared.data(from: url)
    guard let status = (response as? HTTPURLResponse)?.statusCode else { return data }
    if status == 404 { return nil }
    guard (200..<300).contains(status) else { throw Ml2drenderError.httpStatus(status, url: string) }
    return data
}

/// A ``MapRenderer`` drawing in a CRS (see ``MapRenderer/projected(_:)``).
public struct ProjectedRenderer: Sendable {
    /// The CRS drawn in.
    public let crs: Crs
    private let renderer: MapRenderer
    private let projjson: String
    private let grid: String?

    init(renderer: MapRenderer, crs: Crs) throws {
        guard (try? JSONSerialization.jsonObject(with: crs.projjson)) is [String: Any] else {
            throw invalid("crs.projjson must be a PROJJSON object")
        }
        self.crs = crs
        self.renderer = renderer
        projjson = String(decoding: crs.projjson, as: UTF8.self)
        grid = try crs.tileMatrixSet?.json()
    }

    /// Tile z/x/y of the grid (0/0/0 for the grid's scale only): its box, aspect and units per CSS pixel.
    private func tile(_ z: Int, _ x: Int, _ y: Int) throws -> (bbox: [Double], aspect: Double, unit: Double) {
        guard let grid else { throw invalid("crs.tileMatrixSet is required for tiles and cameras") }
        guard [z, x, y].allSatisfy({ (0...uint32Max).contains($0) }) else {
            throw invalid("z, x and y must be non-negative integers")
        }
        return try tileMatrix(projjson: projjson, grid: grid, z: z, x: x, y: y)
    }

    /// Convert degrees to CRS coordinates. Returns nil outside the projection domain.
    public func project(_ point: LngLat) throws -> (x: Double, y: Double)? {
        guard point.lng.isFinite, point.lat.isFinite else { throw invalid("lng and lat must be finite") }
        let xy = try projectPoint(projjson: projjson, lng: point.lng, lat: point.lat)
        return xy.x.isFinite && xy.y.isFinite ? xy : nil
    }

    /// Convert CRS coordinates to degrees. Returns nil where the inverse has no point.
    public func unproject(x: Double, y: Double) throws -> LngLat? {
        guard x.isFinite, y.isFinite else { throw invalid("x and y must be finite") }
        var out = [0.0, 0.0]
        guard withUTF8(projjson, { ml2d_unproject($0, $1, x, y, &out) }) else {
            throw Ml2drenderError.renderFailed(lastError())
        }
        return out[0].isFinite && out[1].isFinite ? LngLat(out[0], out[1]) : nil
    }

    /// Draw a tile and return the encoded file.
    public func renderEncoded(_ tile: Tile, format: ImageFormat, globalState: Data? = nil, featureState: Data? = nil) async throws -> Data {
        try await format.encode(renderTile(tile, globalState: globalState, featureState: featureState))
    }

    /// Draw a camera view and return the encoded file.
    public func renderEncoded(_ view: View, format: ImageFormat, globalState: Data? = nil, featureState: Data? = nil) async throws -> Data {
        try await format.encode(renderView(view, globalState: globalState, featureState: featureState))
    }

    /// Draw a bounding box and return the encoded file.
    public func renderEncoded(_ box: ProjectedBox, format: ImageFormat, globalState: Data? = nil, featureState: Data? = nil) async throws -> Data {
        try await format.encode(render(box, globalState: globalState, featureState: featureState))
    }

    /// Fetch required resources and return a new RGBA image of `box` (CRS units). Throws
    /// ``Ml2drenderError/renderFailed(_:)`` for a CRS the renderer does not support.
    public func render(_ box: ProjectedBox, globalState: Data? = nil, featureState: Data? = nil) async throws -> RenderedImage {
        let (width, height): (Int, Int)
        switch box.imageSize {
        case .longSide(let size):
            let (dx, dy) = (box.maxX - box.minX, box.maxY - box.minY)
            guard dx > 0, dy > 0, dx.isFinite, dy.isFinite else {
                throw invalid("bbox must be (minX, minY, maxX, maxY) with a finite, non-empty area")
            }
            var dimensions = [UInt32](repeating: 0, count: 2)
            ml2d_fit_size(dx, dy, try longSide(size), &dimensions)
            (width, height) = (Int(dimensions[0]), Int(dimensions[1]))
        case .exact(let w, let h): (width, height) = (w, h)
        }
        let bbox = [box.minX, box.minY, box.maxX, box.maxY]
        return try await renderer.draw(
            coreBox(projjson: projjson, bbox: bbox, width: width, height: height, pixelRatio: box.pixelRatio, margin: box.margin),
            globalState: globalState, featureState: featureState
        )
    }

    /// ``render(_:globalState:featureState:)`` of tile `z/x/y` of the CRS's grid, `tileSize` CSS pixels wide and as high as the grid's tiles
    /// are (square in a ``TileMatrixSet/quad(originX:originY:extentAtZoom0:)``). Zoom levels and ranges of `z`, `x`
    /// and `y` are the grid's. Labels are placed so that tiles rendered separately join, as in
    /// ``MapRenderer/renderTile(_:globalState:featureState:)``. Throws ``Ml2drenderError/invalidArgument(_:)`` without a `tileMatrixSet` and
    /// for a tile not of the grid.
    public func renderTile(_ tile: Tile, globalState: Data? = nil, featureState: Data? = nil) async throws -> RenderedImage {
        guard tile.tileSize >= 1 else { throw invalid("tileSize must be a positive integer") }
        let (bbox, aspect, _) = try self.tile(tile.z, tile.x, tile.y)
        let height = try roundedSide(Double(tile.tileSize) * aspect, "height")
        return try await renderer.draw(
            coreBox(
                projjson: projjson, bbox: bbox, width: tile.tileSize, height: height, pixelRatio: tile.pixelRatio,
                margin: tile.margin, tiled: true
            ),
            globalState: globalState, featureState: featureState
        )
    }

    /// ``render(_:globalState:featureState:)`` of MapLibre GL JS's camera in the CRS (registered with `addProjection`): `center` in degrees, a
    /// tile of the grid's first level (tile 0/0/0 of a `quad` grid) 512 CSS pixels wide at zoom 0, turned around
    /// `center` by `bearing`. Throws ``Ml2drenderError/invalidArgument(_:)`` without a `tileMatrixSet` and for a
    /// center outside the CRS.
    public func renderView(_ view: View, globalState: Data? = nil, featureState: Data? = nil) async throws -> RenderedImage {
        guard view.pitch == 0 else { throw invalid("projected views require pitch 0") }
        guard [view.center.lng, view.center.lat, view.zoom, view.bearing].allSatisfy(\.isFinite) else {
            throw invalid("center, zoom and bearing must be finite")
        }
        guard let (x, y) = try project(view.center) else { throw invalid("center is outside the CRS") }
        let unit = try tile(0, 0, 0).unit
        try checkSize(view.width, view.height, view.pixelRatio)
        var bbox = [Double](repeating: 0, count: 4)
        ml2d_camera_bbox(x, y, view.zoom, unit, UInt32(view.width), UInt32(view.height), &bbox)
        return try await renderer.draw(
            coreBox(
                projjson: projjson, bbox: bbox, width: view.width, height: view.height,
                pixelRatio: view.pixelRatio, margin: view.margin, bearing: view.bearing
            ),
            globalState: globalState, featureState: featureState
        )
    }

    /// Fetch the data of `tile.source` and return it in tile `z/x/y` of the CRS's grid, for MapLibre GL JS to draw the
    /// style in the CRS from (see ``toStyle(tiles:)``), not a picture of the map:
    ///
    /// - vector / GeoJSON: a vector tile (MVT, extent 4096). Layers, features and properties are kept as they are (a
    ///   GeoJSON source's layer is named after the source).
    /// - raster / image: a 512 px PNG of the source as a raster layer with default paint draws it.
    /// - raster-dem: a 512 px PNG of its elevations in the `terrarium` encoding.
    ///
    /// Source data is fetched at the zoom of the tile drawn at 512 CSS pixels.
    public func getTile(_ tile: SourceTile) async throws -> Data {
        guard !tile.source.isEmpty else { throw invalid("source must be a source id") }
        let box = try coreBox(projjson: projjson, bbox: self.tile(tile.z, tile.x, tile.y).bbox, width: 512, height: 512, pixelRatio: 1, margin: 0)
        return try await renderer.run(box, exportSource: tile.source).0
    }

    /// The style (JSON) for MapLibre GL JS to draw in the CRS (registered with `addProjection` as `crs.name`) from
    /// tiles of ``getTile(_:)``, whose URL templates (`{z}/{x}/{y}` of the CRS's grid) `tiles(source)` gives for each
    /// source: vector and GeoJSON sources become vector sources (layers of a GeoJSON source read the layer named
    /// after it), raster and image sources raster sources, raster-dem sources terrarium ones, all of 512 px tiles.
    /// Layers of other sources (video) are left out. The style is the one given to ``MapRenderer``.
    public func toStyle(tiles: (String) -> String) throws -> Data {
        guard let name = crs.name, !name.isEmpty else { throw invalid("crs.name is required for toStyle") }
        var style = try JSONSerialization.jsonObject(with: renderer.style) as? [String: Any] ?? [:]
        let given = style["sources"] as? [String: [String: Any]] ?? [:]
        var sources: [String: Any] = [:]
        for (id, source) in given {
            var common: [String: Any] = ["tiles": [tiles(id)]]
            if let attribution = source["attribution"] as? String, !attribution.isEmpty { common["attribution"] = attribution }
            switch source["type"] as? String {
            case "vector", "geojson": sources[id] = common.merging(["type": "vector"]) { $1 }
            case "raster", "image": sources[id] = common.merging(["type": "raster", "tileSize": 512]) { $1 }
            case "raster-dem":
                sources[id] = common.merging(["type": "raster-dem", "tileSize": 512, "encoding": "terrarium"]) { $1 }
            default: break
            }
        }
        let rawLayers = style["layers"] as? [[String: Any]] ?? []
        var byId: [String: [String: Any]] = [:]
        for layer in rawLayers {
            if let id = layer["id"] as? String { byId[id] = layer }
        }
        let inherited = ["type", "source", "source-layer", "filter", "layout", "minzoom", "maxzoom"]
        let layers = rawLayers.compactMap { rawLayer -> [String: Any]? in
            var layer = rawLayer
            if let ref = layer["ref"] as? String, let parent = byId[ref], parent["ref"] == nil {
                layer.removeValue(forKey: "ref")
                for key in inherited where parent[key] != nil {
                    layer[key] = parent[key]
                }
            }
            guard let source = layer["source"] as? String else { return layer }
            guard sources[source] != nil else { return nil }
            guard given[source]?["type"] as? String == "geojson" else { return layer }
            return layer.merging(["source-layer": source]) { $1 }
        }
        style["projection"] = ["type": name]
        style["sources"] = sources
        style["layers"] = layers
        return try JSONSerialization.data(withJSONObject: style)
    }
}
