// A port of crates/python/tests/test_render.py (without its HTTP server tests).

import Foundation
import Ml2drender
import XCTest

func json(_ object: Any) -> Data { try! JSONSerialization.data(withJSONObject: object) }

let pointsLayer: [String: Any] = ["id": "points", "type": "circle", "source": "points", "paint": ["circle-color": "#ff0000"]]
let styleObject: [String: Any] = [
    "version": 8,
    "sources": ["points": ["type": "geojson", "data": "test://points.geojson"]],
    "layers": [["id": "bg", "type": "background", "paint": ["background-color": "#ffffff"]], pointsLayer],
]
let style = json(styleObject)
let points = json([
    "type": "FeatureCollection",
    "features": [["type": "Feature", "properties": [:], "geometry": ["type": "Point", "coordinates": [140.0, 37.0]]]],
])
let loadPoints: MapRenderer.Loader = { $0 == "test://points.geojson" ? points : nil }

let red: [UInt8] = [255, 0, 0, 255]
let white: [UInt8] = [255, 255, 255, 255]

func at(_ image: RenderedImage, _ x: Int, _ y: Int) -> [UInt8] {
    let i = (y * image.width + x) * 4
    return Array(image.data[i..<i + 4])
}

func twoSources(_ first: String, _ second: String) -> Data {
    var object = styleObject
    object["sources"] = ["points": ["type": "geojson", "data": first], "other": ["type": "geojson", "data": second]]
    var other = pointsLayer
    other["id"] = "other"
    other["source"] = "other"
    object["layers"] = (object["layers"] as! [Any]) + [other]
    return json(object)
}

/// Asserts that `body` throws an error `matches` accepts.
func assertThrows<T>(
    _ body: () async throws -> T, _ matches: (Error) -> Bool = { _ in true }, file: StaticString = #filePath,
    line: UInt = #line
) async {
    do {
        _ = try await body()
        XCTFail("did not throw", file: file, line: line)
    } catch {
        XCTAssert(matches(error), "unexpected error \(error)", file: file, line: line)
    }
}

func invalidArgument(_ error: Error) -> Bool {
    if case .invalidArgument = error as? Ml2drenderError { return true }
    return false
}

func renderFailed(_ error: Error) -> Bool {
    if case .renderFailed = error as? Ml2drenderError { return true }
    return false
}

/// URLs a loader was asked for.
actor Calls {
    var urls: [String] = []
    func add(_ url: String) { urls.append(url) }
}

final class RenderTests: XCTestCase {
    func testPitch() async throws {
        let renderer = try MapRenderer(style: style, loadResource: loadPoints)
        let view = View(center: LngLat(140, 36), zoom: 4, width: 96, height: 96)
        var tilted = view
        tilted.pitch = 85
        let flat = try await renderer.renderView(view)
        let result = try await renderer.renderView(tilted)
        let again = try await renderer.renderView(view)
        XCTAssertNotEqual(result.data, flat.data)
        XCTAssertEqual(again.data, flat.data)
        for pitch in [-1.0, 86, .nan] {
            var invalid = view
            invalid.pitch = pitch
            await assertThrows({ try await renderer.renderView(invalid) }, invalidArgument)
        }
    }

    func testAttributionsBelongToEachImage() async throws {
        var object = styleObject
        let html = "<b>© 地図</b>"
        object["sources"] = ["points": ["type": "geojson", "data": "test://points.geojson", "attribution": html]]
        var layer = pointsLayer
        layer["minzoom"] = 2
        object["layers"] = [layer]
        let renderer = try MapRenderer(style: json(object), loadResource: loadPoints)
        let near = try await renderer.renderTile(Tile(z: 4, x: 1, y: 1))
        let far = try await renderer.renderTile(Tile(z: 1, x: 0, y: 0))
        XCTAssertEqual(near.attributions.map { $0.source }, ["points"])
        XCTAssertEqual(near.attributions.map { $0.html }, [html])
        XCTAssert(far.attributions.isEmpty)
    }

    func testRenderTile() async throws {
        let renderer = try MapRenderer(style: style, loadResource: loadPoints)
        let image = try await renderer.renderTile(Tile(z: 5, x: 28, y: 12, pixelRatio: 2))
        XCTAssertEqual([image.width, image.height, image.data.count], [512, 512, 512 * 512 * 4])
        let pixels = Set(stride(from: 0, to: image.data.count, by: 4).map { Array(image.data[$0..<$0 + 4]) })
        XCTAssert(pixels.contains(white))  // background
        XCTAssert(pixels.contains(red))  // the circle
        let png = try await image.pngData()
        let encoded = try await renderer.renderEncoded(Tile(z: 5, x: 28, y: 12, pixelRatio: 2), format: .png)
        XCTAssertEqual(encoded, png)
        XCTAssertEqual(Array(png.prefix(4)), [0x89, 0x50, 0x4E, 0x47])
        let webp = try await image.webpData()
        XCTAssertEqual(Array(webp[12..<16]), Array("VP8L".utf8))
        let lossy = try await image.webpData(quality: 0)
        XCTAssertEqual(Array(lossy[12..<16]), Array("VP8 ".utf8))
        let jpeg = try await image.jpegData(quality: 90)
        XCTAssertEqual(Array(jpeg.prefix(2)), [0xFF, 0xD8])
        let clamped = try await image.jpegData(quality: 1000)
        let best = try await image.jpegData(quality: 100)
        XCTAssertEqual(clamped, best)
        await assertThrows({ try await image.jpegData(quality: Double.nan) }, invalidArgument)
        for bad in [Tile(z: 31, x: 0, y: 0), Tile(z: 2, x: 4, y: 0), Tile(z: 2, x: 0, y: 0, tileSize: 0)] {
            await assertThrows({ try await renderer.renderTile(bad) }, invalidArgument)
        }
        // A longitude/latitude box: the point is in the middle of 130..150 E, 32..42 N.
        let box = try await renderer.render(LngLatBox(west: 130, south: 32, east: 150, north: 42, size: 64))
        XCTAssertEqual(box.width, 64)
        XCTAssertEqual(at(box, 32, box.height / 2), red)
        await assertThrows({ try await renderer.render(LngLatBox(west: 130, south: 32, east: 150, north: 32, size: 64)) }, invalidArgument)
    }

    func testTilesJoin() async throws {
        // Tiles place labels so that they join: an icon crossing the right border of tile 2/1/1 (at 0 E) is placed
        // before one 12 px inside the tile, which it hides, while a view of the same area places the inner one.
        let redStyle = json(["version": 8, "sources": [:], "layers": [["id": "b", "type": "background", "paint": ["background-color": "#f00"]]]])
        let sprite = try await MapRenderer(style: redStyle).renderView(View(center: LngLat(0, 0), zoom: 0, width: 16, height: 16)).pngData()
        func icon(_ lng: Double) -> Any {
            ["type": "Feature", "properties": [:], "geometry": ["type": "Point", "coordinates": [lng, 40]]]
        }
        let sprites: MapRenderer.Loader = { url in
            if url.hasSuffix(".json") { return json(["dot": ["x": 0, "y": 0, "width": 16, "height": 16, "pixelRatio": 1]]) }
            return url.hasSuffix(".png") ? sprite : nil
        }
        let icons = try MapRenderer(
            style: json([
                "version": 8,
                "sprite": "test://sprite",
                "sources": ["g": ["type": "geojson", "data": ["type": "FeatureCollection", "features": [icon(-12 * 90 / 256), icon(0)]]]],
                "layers": [
                    ["id": "bg", "type": "background", "paint": ["background-color": "#fff"]],
                    ["id": "s", "type": "symbol", "source": "g", "layout": ["icon-image": "dot"]],
                ],
            ]),
            loadResource: sprites
        )
        func reds(_ image: RenderedImage) -> Int { stride(from: 1, to: image.data.count, by: 4).filter { image.data[$0] < 128 }.count }
        let tileLat = atan(sinh(Double.pi * (1 - 2 * 1.5 / 4))) * 180 / .pi
        let tile = try await icons.renderTile(Tile(z: 2, x: 1, y: 1))
        XCTAssertEqual(reds(tile), 8 * 16)
        let view = try await icons.renderView(View(center: LngLat(-45, tileLat), zoom: 1, width: 256, height: 256))
        XCTAssertEqual(reds(view), 16 * 16)
    }

    func testCacheTTL() async throws {
        let view = View(center: LngLat(140, 37), zoom: 4, width: 64, height: 32)
        for (ttl, loads) in [(0.0, 2), (.infinity, 1)] {
            let calls = Calls()
            let renderer = try MapRenderer(style: style, loadResource: { await calls.add($0); return try await loadPoints($0) }, cacheTTL: ttl)
            let first = try await renderer.renderView(view)
            let second = try await renderer.renderView(view)
            XCTAssertEqual(second.data, first.data)
            let count = await calls.urls.count
            XCTAssertEqual(count, loads)
        }
        XCTAssertThrowsError(try MapRenderer(style: style, cacheTTL: -1)) { XCTAssert(invalidArgument($0)) }
    }

    func testCacheTiles() async throws {
        // Tiles 2/x/0 are overzoomed from 1/0/0 (x < 2) or 1/1/0 (x = 2).
        let remote = json([
            "version": 8,
            "sources": ["v": ["type": "vector", "url": "metadata"]],
            "layers": [["id": "f", "type": "fill", "source": "v", "source-layer": "l"]],
        ])
        let metadata = json(["tiles": ["t/{z}/{x}/{y}"], "maxzoom": 1])
        let tile = Data([26, 5, 10, 1, 108, 120, 2])
        func child(_ x: Int) -> Tile { Tile(z: 2, x: x, y: 0, tileSize: 512) }
        for (tiles, parentLoads) in [(TileRetention.none, 3), (.parent, 2), (.lru, 1)] {
            let calls = Calls()
            let renderer = try MapRenderer(
                style: remote,
                loadResource: {
                    await calls.add($0)
                    guard $0 == "metadata" else { return tile }
                    // Long enough for the second render to start, so that the two overlap.
                    try await Task.sleep(nanoseconds: 200_000_000)
                    return metadata
                },
                cacheTiles: tiles
            )
            async let first = renderer.renderTile(child(0))
            async let second = renderer.renderTile(child(1))
            _ = try await (first, second)
            let overlapping = await calls.urls
            XCTAssertEqual(overlapping, ["metadata", "t/1/0/0"])
            for x in [1, 2, 0] { _ = try await renderer.renderTile(child(x)) }
            let urls = await calls.urls
            XCTAssertEqual(urls.filter { $0 == "metadata" }.count, 1, "\(tiles)")
            XCTAssertEqual(urls.filter { $0 == "t/1/0/0" }.count, parentLoads, "\(tiles)")
            XCTAssertEqual(urls.filter { $0 == "t/1/1/0" }.count, 1, "\(tiles)")
        }
    }

    func testLineBreaking() async throws {
        func field(_ tag: UInt8, _ data: Data) -> Data {
            let n = data.count
            return Data(n < 128 ? [tag, UInt8(n)] : [tag, UInt8(n & 127 | 128), UInt8(n >> 7)]) + data
        }
        var stack = field(10, Data("T".utf8)) + field(18, Data("0".utf8))
        for c in "12/".utf8 {
            // A solid 12 px box.
            let bitmap = field(18, Data(repeating: 255, count: 324))
            stack += field(26, Data([8, c]) + bitmap + Data([24, 12, 32, 12, 40, 0, 48, 0, 56, 14]))
        }
        let glyphs = field(10, stack)
        let style = json([
            "version": 8, "glyphs": "{fontstack}/{range}",
            "sources": ["p": ["type": "geojson", "data": ["type": "Point", "coordinates": [0, 0]]]],
            "layers": [[
                "id": "l", "type": "symbol", "source": "p",
                "layout": ["text-field": "1111/2222", "text-font": ["T"], "text-max-width": 3],
            ]],
        ])
        func rows(_ mode: LineBreaking) async throws -> Int {
            let renderer = try MapRenderer(style: style, loadResource: { _ in glyphs }, lineBreaking: mode)
            let image = try await renderer.renderView(View(center: LngLat(0, 0), zoom: 0, width: 160, height: 80))
            let bytes = [UInt8](image.data)
            return (0..<80).filter { y in bytes[(y * 640)..<((y + 1) * 640)].contains { $0 != 0 } }.count
        }
        // GL JS breaks after a slash. UAX #14 does not before a digit.
        let (unicode, glJs) = (try await rows(.unicode), try await rows(.glJs))
        XCTAssertGreaterThan(unicode, 0)
        XCTAssertGreaterThan(glJs, unicode + 10)
    }

    func testUnreadableResources() async throws {
        final class Failures: @unchecked Sendable {
            private let lock = NSLock()
            private var list: [ResourceFailure] = []
            var all: [ResourceFailure] { lock.withLock { list } }
            func add(_ failure: ResourceFailure) { lock.withLock { list.append(failure) } }
        }
        let html: MapRenderer.Loader = { _ in Data("<!doctype html>".utf8) }
        let view = View(center: LngLat(140, 37), zoom: 4, width: 64, height: 32)
        let missing = Failures()
        let expected = try await MapRenderer(style: style, loadResource: { _ in nil }, onResourceError: { missing.add($0) })
            .renderView(view)
        XCTAssertEqual(missing.all, [])
        let silent = try await MapRenderer(style: style, loadResource: html).renderView(view)
        XCTAssertEqual(silent.data, expected.data)

        let failures = Failures()
        let reported = try await MapRenderer(style: style, loadResource: html, onResourceError: { failures.add($0) })
            .renderView(view)
        XCTAssertEqual(reported.data, expected.data)
        XCTAssertEqual(failures.all.map(\.url), ["test://points.geojson"])
        XCTAssertEqual(failures.all.map(\.kind), [.geojson])
        XCTAssertEqual(failures.all.map(\.message), [
            "Could not read GeoJSON test://points.geojson: the response is an HTML or XML document",
        ])

        // Every kind of the core decodes, and an error of the handler fails the render.
        let raster = json([
            "version": 8,
            "sources": ["d": ["type": "raster-dem", "tiles": ["d/{z}/{x}/{y}"], "tileSize": 512]],
            "layers": [["id": "h", "type": "hillshade", "source": "d"]],
        ])
        let strict = try MapRenderer(style: raster, loadResource: html, onResourceError: { throw Rejected(kind: $0.kind) })
        await assertThrows({ try await strict.renderView(view) }) { ($0 as? Rejected)?.kind == .rasterDEM }
    }

    func testReuse() async throws {
        let calls = Calls()
        let renderer = try MapRenderer(style: style, loadResource: { await calls.add($0); return try await loadPoints($0) })
        let view = View(center: LngLat(140, 37), zoom: 4, width: 64, height: 32)
        let west = View(center: LngLat(120, 37), zoom: 4, width: 64, height: 32)
        let first = try await renderer.renderView(view)
        // Overlapping renders of one renderer reuse what was loaded.
        async let moved = renderer.renderView(west)
        async let again = renderer.renderView(view)
        let (m, a) = try await (moved, again)
        XCTAssertEqual(a.data, first.data)
        XCTAssertEqual(at(first, 32, 16), red)
        XCTAssertEqual(at(m, 32, 16), white)
        let urls = await calls.urls
        XCTAssertEqual(urls, ["test://points.geojson"])
    }

    func testXYZLatitudeRounding() async throws {
        // A one-ULP change in center latitude can change the rectangle's antialiasing.
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("../../../core/tests/tile-rounding.json")
        let renderer = try MapRenderer(style: Data(contentsOf: url))
        let y = 5375.5 / 16384.0
        let lat = atan(sinh(Double.pi * (1 - 2 * y))) * 180 / .pi
        let tile = try await renderer.renderTile(Tile(z: 14, x: 8802, y: 5375, tileSize: 512))
        let view = try await renderer.renderView(View(center: LngLat(13.414306640625, lat), zoom: 14, width: 512, height: 512))
        XCTAssertEqual(at(tile, 256, 256)[3], 255)
        XCTAssertEqual(tile.data, view.data)
    }

    /// Sides of exactly n.5 px, which the platform's math library must not decide.
    func testBoxSizes() async throws {
        struct Case: Decodable {
            let bbox: [Double]
            let size, width, height: Int
            let projected: Bool?
        }
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("../../../core/tests/box-sizes.json")
        let renderer = try MapRenderer(style: style, loadResource: loadPoints)
        let ellipsoid = ["semi_major_axis": 6378137, "inverse_flattening": 298.257223563]
        let longlat = try renderer.projected(Crs(projjson: json(["type": "GeographicCRS", "datum": ["ellipsoid": ellipsoid]] as [String: Any])))
        for c in try JSONDecoder().decode([Case].self, from: Data(contentsOf: url)) {
            let b = c.bbox
            let image = c.projected == true
                ? try await longlat.render(ProjectedBox(minX: b[0], minY: b[1], maxX: b[2], maxY: b[3], size: c.size))
                : try await renderer.render(LngLatBox(west: b[0], south: b[1], east: b[2], north: b[3], size: c.size))
            XCTAssertEqual([image.width, image.height], [c.width, c.height], "\(b) at \(c.size)")
        }
    }

    func testBindingState() async throws {
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("../../../core/tests/binding-state.json")
        let fixture = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let renderer = try MapRenderer(style: json(fixture["style"]!))
        let v = try XCTUnwrap(fixture["view"] as? [String: Any])
        let center = try XCTUnwrap(v["center"] as? [Double])
        let view = View(center: LngLat(center[0], center[1]), zoom: v["zoom"] as! Double,
                        width: v["width"] as! Int, height: v["height"] as! Int)
        let base = try await renderer.renderView(view)
        let image = try await renderer.renderView(view, globalState: json(fixture["globalState"]!),
                                                  featureState: json(fixture["featureState"]!))
        // The math library may round differently.
        let expected = try XCTUnwrap(Data(base64Encoded: fixture["rgba"] as! String))
        XCTAssertEqual(image.data.count, expected.count)
        XCTAssertLessThanOrEqual(try XCTUnwrap(zip(image.data, expected).map { abs(Int($0) - Int($1)) }.max()), 4)
        XCTAssertNotEqual(image.data, base.data)
        let restored = try await renderer.renderView(view)
        XCTAssertEqual(restored.data, base.data)
        await assertThrows({ try await renderer.renderView(view, featureState: json([1])) }, invalidArgument)
        await renderer.dispose()
        await renderer.dispose()
        await assertThrows({ try await renderer.renderView(view) }, renderFailed)
        let png = try await image.pngData()
        XCTAssertFalse(png.isEmpty)
    }

    func testSharedCameras() async throws {
        struct Camera: Decodable {
            let bbox, center: [Double]
            let size, width, height: Int
            let zoom: Double
        }
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("../../../core/tests/camera-cases.json")
        let renderer = try MapRenderer(style: style, loadResource: loadPoints)
        for c in try JSONDecoder().decode([Camera].self, from: Data(contentsOf: url)) {
            let fitted = try await renderer.render(LngLatBox(
                west: c.bbox[0], south: c.bbox[1], east: c.bbox[2], north: c.bbox[3], size: c.size, pixelRatio: 1.5, margin: 2
            ))
            let explicit = try await renderer.renderView(View(
                center: LngLat(c.center[0], c.center[1]), zoom: c.zoom, width: c.width, height: c.height, pixelRatio: 1.5, margin: 2
            ))
            XCTAssertEqual([fitted.width, fitted.height], [explicit.width, explicit.height])
            XCTAssertEqual(fitted.data, explicit.data)
        }
        for tile in [Tile(z: 0, x: 1, y: 0), Tile(z: 0, x: 1 << 32, y: 0), Tile(z: 0, x: 0, y: 0, tileSize: 1 << 32)] {
            await assertThrows({ try await renderer.renderTile(tile) }, invalidArgument)
        }
    }

    /// Drawn by packages/ml2drender-node/tests/parity.ts. The math library may round differently.
    func testSharedPixels() async throws {
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("../../../core/tests/binding-pixels.json")
        let shared = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        struct Camera: Decodable {
            let center: [Double]
            let zoom, bearing, pixelRatio: Double
            let width, height: Int
        }
        let c = try JSONDecoder().decode(Camera.self, from: json(shared["view"]!))
        let view = View(
            center: LngLat(c.center[0], c.center[1]), zoom: c.zoom, width: c.width, height: c.height, bearing: c.bearing,
            pixelRatio: c.pixelRatio
        )
        let renderer = try MapRenderer(style: json(shared["style"]!))
        struct Grid: Decodable {
            let origin: [Double]
            let extentAtZoom0: Double
        }
        let g = try JSONDecoder().decode(Grid.self, from: json(shared["tileMatrixSet"]!))
        let grid = TileMatrixSet.quad(originX: g.origin[0], originY: g.origin[1], extentAtZoom0: g.extentAtZoom0)
        let projected = try renderer.projected(Crs(projjson: json(shared["projjson"]!), tileMatrixSet: grid))
        let images = [("mercator", try await renderer.renderView(view)), ("projected", try await projected.renderView(view))]
        for (name, image) in images {
            let expected = try XCTUnwrap(Data(base64Encoded: XCTUnwrap(shared[name] as? String)))
            XCTAssertEqual(image.data.count, expected.count, name)
            let worst = zip(image.data, expected).map { abs(Int($0) - Int($1)) }.max()
            XCTAssertLessThanOrEqual(try XCTUnwrap(worst), 4, name)
        }
    }

    func testSourceFilters() async throws {
        let box = LngLatBox(west: 130, south: 32, east: 150, north: 42, size: 64)
        let drawn = try await MapRenderer(style: style, loadResource: loadPoints).render(box)
        for (filter, same) in [(true, true), (false, false)] {
            let renderer = try MapRenderer(style: style, loadResource: loadPoints, sourceFilters: json(["points": filter]))
            let image = try await renderer.render(box)
            XCTAssertEqual(image.data == drawn.data, same)
        }
        XCTAssertThrowsError(try MapRenderer(style: style, sourceFilters: json([]))) { XCTAssert(invalidArgument($0)) }
        let invalid = try MapRenderer(style: style, loadResource: loadPoints, sourceFilters: json(["points": ["unknown"]]))
        await assertThrows({ try await invalid.render(box) }, renderFailed)
    }

    func testProjected() async throws {
        // Longitude/latitude: the point is in the middle of 130..150 E, 32..42 N.
        let datum: [String: Any] = ["ellipsoid": ["semi_major_axis": 6378137, "inverse_flattening": 298.257223563]]
        let longlat = json(["type": "GeographicCRS", "datum": datum])
        let renderer = try MapRenderer(style: style, loadResource: loadPoints)
        let crs = try renderer.projected(Crs(projjson: longlat))
        let tilted = View(center: LngLat(140, 37), zoom: 4, width: 96, height: 96, pitch: 1)
        await assertThrows({ try await crs.renderView(tilted) }, invalidArgument)
        let box = ProjectedBox(minX: 130, minY: 32, maxX: 150, maxY: 42, size: 64, pixelRatio: 2)
        var image = try await crs.render(box)
        let encoded = try await crs.renderEncoded(box, format: .jpeg(quality: 79.5))
        let jpeg = try await image.jpegData(quality: 80)
        XCTAssertEqual(encoded, jpeg)
        let lossy = try await crs.renderEncoded(box, format: .lossyWebp(quality: 79.5))
        let webp = try await image.webpData(quality: 80)
        XCTAssertEqual(lossy, webp)
        await assertThrows({ try await image.webpData(quality: Double.nan) }, invalidArgument)
        XCTAssertEqual([image.width, image.height, image.data.count], [128, 64, 128 * 64 * 4])
        XCTAssertEqual(at(image, 64, 32), red)
        XCTAssertEqual(at(image, 0, 0), white)
        // With the box 3.125 degrees further east, the circle (10 pixels in radius) is 20 pixels left of the middle.
        image = try await crs.render(ProjectedBox(minX: 133.125, minY: 32, maxX: 153.125, maxY: 42, size: 64, pixelRatio: 2))
        XCTAssertEqual(at(image, 44, 32), red)
        XCTAssertEqual(at(image, 64, 32), white)
        // An image of another aspect ratio stretches the box, not the circle (10 pixels in radius).
        image = try await crs.render(ProjectedBox(minX: 130, minY: 32, maxX: 150, maxY: 42, width: 64, height: 128))
        XCTAssertEqual([image.width, image.height], [64, 128])
        XCTAssertEqual([at(image, 32, 64), at(image, 32, 76), at(image, 44, 64)], [red, white, white])
        for (maxX, maxY) in [(Double.nan, 1.0), (.infinity, 1), (0, 0), (1, 0), (-1, 1)] {
            await assertThrows({ try await crs.render(ProjectedBox(minX: 0, minY: 0, maxX: maxX, maxY: maxY, size: 64)) }, invalidArgument)
        }
        await assertThrows({ try await crs.render(ProjectedBox(minX: -1e308, minY: 0, maxX: 1e308, maxY: 1, size: 64)) }, invalidArgument)
        // An unsupported CRS throws, and Mercator views still draw afterwards.
        let bonne = try renderer.projected(Crs(projjson: json(["type": "ProjectedCRS", "conversion": ["method": ["name": "Bonne"]]])))
        await assertThrows({ try await bonne.render(ProjectedBox(minX: 0, minY: 0, maxX: 1, maxY: 1, size: 64)) }, renderFailed)
        // PROJJSON is a JSON object, not a PROJ string.
        XCTAssertThrowsError(try renderer.projected(Crs(projjson: Data("+proj=longlat".utf8)))) { XCTAssert(invalidArgument($0)) }
        // Tiles and cameras need a grid.
        await assertThrows({ try await crs.renderTile(Tile(z: 0, x: 0, y: 0)) }, invalidArgument)
        // On a grid whose tile 0/0/0 is 80 degrees wide from 90 E 62 N, tile 2/2/1 is 130..150 E, 22..42 N, and at
        // zoom -1 a 64 x 32 view is the first box.
        let grid = try renderer.projected(Crs(projjson: longlat, tileMatrixSet: .quad(originX: 90, originY: 62, extentAtZoom0: 80), name: "longlat"))
        let tile = try await grid.renderTile(Tile(z: 2, x: 2, y: 1, tileSize: 64))
        // Tiles place labels as tiles; a circle is no label, so the box draws the same.
        let same = try await crs.render(ProjectedBox(minX: 130, minY: 22, maxX: 150, maxY: 42, size: 64))
        XCTAssertEqual(tile.data, same.data)
        let camera = try await grid.renderView(View(center: LngLat(140, 37), zoom: -1, width: 64, height: 32, pixelRatio: 2))
        let first = try await crs.render(box)
        XCTAssertEqual(camera.data, first.data)
        // Turned 90 degrees around the center of the box further east, east is up, so the circle is below the middle.
        image = try await grid.renderView(View(center: LngLat(143.125, 37), zoom: -1, width: 64, height: 32, bearing: 90, pixelRatio: 2))
        XCTAssertEqual([at(image, 64, 52), at(image, 64, 32), at(image, 44, 32)], [red, white, white])
        await assertThrows({ try await grid.renderTile(Tile(z: 2, x: 4, y: 1)) }, invalidArgument)
        // The same tile as an OGC TileMatrixSet's level, latitude first.
        let level: [String: Any] = [
            "cellSize": 20.0 / 64, "pointOfOrigin": [62, 90], "tileWidth": 64, "tileHeight": 64, "matrixWidth": 4, "matrixHeight": 4,
        ]
        let ogc = json(["orderedAxes": ["Lat", "Lon"], "tileMatrices": [level]])
        let ogcTile = try await renderer.projected(Crs(projjson: longlat, tileMatrixSet: .ogc(ogc))).renderTile(Tile(z: 0, x: 2, y: 1, tileSize: 64))
        XCTAssertEqual(ogcTile.data, tile.data)
        let mercator = try await renderer.renderView(View(center: LngLat(140, 37), zoom: 4, width: 64, height: 32))
        XCTAssertEqual(at(mercator, 32, 16), red)
        // A center the CRS has no point for.
        let ortho = json([
            "type": "ProjectedCRS",
            "base_crs": ["type": "GeographicCRS", "datum": datum],
            "conversion": [
                "method": ["name": "Orthographic"],
                "parameters": [
                    ["name": "Latitude of natural origin", "value": 0, "unit": "degree"],
                    ["name": "Longitude of natural origin", "value": 0, "unit": "degree"],
                ],
            ],
        ])
        let farSide = try renderer.projected(Crs(projjson: ortho, tileMatrixSet: .quad(originX: -6.4e6, originY: 6.4e6, extentAtZoom0: 12.8e6)))
        await assertThrows({ try await farSide.renderView(View(center: LngLat(180, 0), zoom: 0, width: 64, height: 64)) }, invalidArgument)
        // Source tiles in the grid, and the style GL JS draws them with.
        let mvt = try await grid.getTile(SourceTile(source: "points", z: 2, x: 2, y: 1))
        XCTAssertGreaterThan(mvt.count, 0)
        await assertThrows({ try await grid.getTile(SourceTile(source: "", z: 2, x: 2, y: 1)) }, invalidArgument)
        let glStyle = try JSONSerialization.jsonObject(with: grid.toStyle { "https://example.com/\($0)/{z}/{x}/{y}.pbf" }) as! [String: Any]
        XCTAssertEqual(glStyle["projection"] as? [String: String], ["type": "longlat"])
        let sources = glStyle["sources"] as! [String: [String: Any]]
        XCTAssertEqual(Array(sources.keys), ["points"])
        let pointsSource = sources["points"] ?? [:]
        XCTAssertEqual(pointsSource["type"] as? String, "vector")
        XCTAssertEqual(pointsSource["tiles"] as? [String], ["https://example.com/points/{z}/{x}/{y}.pbf"])
        XCTAssertEqual((glStyle["layers"] as! [[String: Any]])[1]["source-layer"] as? String, "points")
        // toStyle needs the name GL JS knows the CRS by.
        XCTAssertThrowsError(try crs.toStyle { _ in "" }) { XCTAssert(invalidArgument($0)) }
    }

    func testExtrusionAndUnknownLayerSkipped() async throws {
        let box = [[[130, 30], [150, 30], [150, 45], [130, 45], [130, 30]]]
        let renderer = try MapRenderer(style: json([
            "version": 8,
            "sources": ["box": ["type": "geojson", "data": ["type": "Feature", "properties": [:], "geometry": ["type": "Polygon", "coordinates": box]]]],
            "layers": [
                ["id": "bg", "type": "background", "paint": ["background-color": "#ffffff"]],
                ["id": "box", "type": "fill-extrusion", "source": "box", "paint": ["fill-extrusion-color": "#0000ff", "fill-extrusion-height": 10]],
                ["id": "future", "type": "unknown"],
            ],
        ]))
        let image = try await renderer.renderView(View(center: LngLat(140, 37), zoom: 4, width: 64, height: 32))
        // Both unsupported layers leave the white background intact.
        XCTAssertEqual(at(image, 32, 16), [255, 255, 255, 255])
    }

    func testCustomMissing() async throws {
        let image = try await MapRenderer(style: style, loadResource: { _ in nil })
            .renderView(View(center: LngLat(140, 37), zoom: 4, width: 64, height: 32))
        XCTAssertEqual(image.data, Data(repeating: 255, count: 64 * 32 * 4))
    }

    func testErrors() async throws {
        // A JSON string is not a style.
        XCTAssertThrowsError(try MapRenderer(style: json([String(decoding: style, as: UTF8.self)]))) { XCTAssert(invalidArgument($0)) }
        struct Offline: Error {}
        let renderer = try MapRenderer(style: style, loadResource: { _ in throw Offline() })
        await assertThrows({ try await renderer.renderTile(Tile(z: 5, x: 28, y: 12)) }, { $0 is Offline })
    }

    func testConcurrentLoads() async throws {
        // Both loads start before either returns.
        actor Gate {
            var started: Set<String> = []
            var waiters: [CheckedContinuation<Void, Never>] = []
            func arrive(_ url: String) async {
                started.insert(url)
                if started.count == 2 {
                    waiters.forEach { $0.resume() }
                    waiters = []
                } else {
                    await withCheckedContinuation { waiters.append($0) }
                }
            }
        }
        let gate = Gate()
        let renderer = try MapRenderer(style: twoSources("test://first", "test://second"), loadResource: { await gate.arrive($0); return points })
        let image = try await renderer.renderTile(Tile(z: 0, x: 0, y: 0, tileSize: 32))
        let started = await gate.started
        XCTAssertEqual(started, ["test://first", "test://second"])
        XCTAssertEqual(image.data.count, 32 * 32 * 4)
    }

    func testOverlappingRenders() async throws {
        // The renders of two tiles fetch at once (each tile's load waits for the other's), and a tile they both need
        // is fetched once.
        actor Gate {
            var urls: [String] = []
            var overlapped = false
            var waiters: [CheckedContinuation<Void, Never>] = []
            func arrive(_ url: String) async {
                urls.append(url)
                if Set(urls).isSuperset(of: ["test://1/0/0", "test://1/1/0"]) {
                    overlapped = true
                    open()
                } else if !overlapped {
                    await withCheckedContinuation { waiters.append($0) }
                }
            }
            func open() {
                waiters.forEach { $0.resume() }
                waiters = []
            }
        }
        let gate = Gate()
        var object = styleObject
        object["sources"] = ["points": ["type": "vector", "tiles": ["test://{z}/{x}/{y}"]]]
        var layer = pointsLayer
        layer["source-layer"] = "points"
        object["layers"] = [layer]
        let renderer = try MapRenderer(style: json(object), loadResource: { await gate.arrive($0); return nil })
        // Rendering one tile at a time, the first load never returns: give up after a while.
        let timeout = Task {
            try await Task.sleep(nanoseconds: 5_000_000_000)
            await gate.open()
        }
        async let west = renderer.renderTile(Tile(z: 1, x: 0, y: 0, tileSize: 512))
        async let east = renderer.renderTile(Tile(z: 1, x: 1, y: 0, tileSize: 512))
        async let again = renderer.renderTile(Tile(z: 1, x: 0, y: 0, tileSize: 512, pixelRatio: 2))
        _ = try await (west, east, again)
        timeout.cancel()
        let (overlapped, urls) = await (gate.overlapped, gate.urls)
        XCTAssert(overlapped, "\(urls)")
        XCTAssertEqual(urls.count, Set(urls).count)
    }

    func testStalledRenderKeepsOnlyItsOwnTiles() async throws {
        // Including one shared with a render that finished since, but not those of every later render.
        actor Loads {
            var counts: [String: Int] = [:]
            var stalled: CheckedContinuation<Void, Never>?
            func arrive(_ url: String) async {
                counts[url, default: 0] += 1
                if url == "test://3/1/3" { await withCheckedContinuation { stalled = $0 } }
            }
            func open() { stalled?.resume() }
        }
        let loads = Loads()
        var object = styleObject
        object["sources"] = ["points": ["type": "vector", "tiles": ["test://{z}/{x}/{y}"]]]
        var layer = pointsLayer
        layer["source-layer"] = "points"
        object["layers"] = [layer]
        let renderer = try MapRenderer(style: json(object), loadResource: { await loads.arrive($0); return nil })
        async let slow = renderer.renderView(
            View(center: LngLat(-135, 21.9), zoom: 3, width: 500, height: 300))
        while await loads.stalled == nil { try await Task.sleep(nanoseconds: 1_000_000) }
        for (x, y) in [(0, 3)] + (0..<24).map({ (2 + $0 % 6, $0 / 6) }) + [(2, 0)] {
            _ = try await renderer.renderTile(Tile(z: 3, x: x, y: y, tileSize: 512))
        }
        let evicted = await loads.counts["test://3/2/0"]
        XCTAssertEqual(evicted, 2)
        await loads.open()
        _ = try await slow
        let kept = await loads.counts["test://3/0/3"]
        XCTAssertEqual(kept, 1)
    }

    func testFailureCancelsOtherLoads() async throws {
        struct Offline: Error {}
        actor Flags {
            var finished = false
            func finish() { finished = true }
        }
        let flags = Flags()
        // Whichever of the two loads comes first.
        for order in [("test://fail", "test://pending"), ("test://pending", "test://fail")] {
        let renderer = try MapRenderer(style: twoSources(order.0, order.1), loadResource: { url in
            if url == "test://fail" { throw Offline() }
            do {
                try await Task.sleep(nanoseconds: 10_000_000_000)
            } catch {
                await flags.finish()
                throw error
            }
            return nil
        })
        await assertThrows({ try await renderer.renderTile(Tile(z: 0, x: 0, y: 0, tileSize: 32)) }, { $0 is Offline })
        let finished = await flags.finished
        XCTAssert(finished)
        }
    }

    func testCancelStopsLoads() async throws {
        actor Flags {
            var cancelled = false
            func cancel() { cancelled = true }
        }
        let flags = Flags()
        let renderer = try MapRenderer(style: style, loadResource: { _ in
            do {
                try await Task.sleep(nanoseconds: 10_000_000_000)
            } catch {
                await flags.cancel()
                throw error
            }
            return nil
        })
        let render = Task { try await renderer.renderTile(Tile(z: 0, x: 0, y: 0, tileSize: 32)) }
        try await Task.sleep(nanoseconds: 100_000_000)
        render.cancel()
        await assertThrows({ try await render.value }, { $0 is CancellationError })
        let cancelled = await flags.cancelled
        XCTAssert(cancelled)
    }

    func testDefaultLoaderReadsFiles() async throws {
        #if !canImport(Darwin)
        throw XCTSkip("URLSession reads file URLs on Apple platforms only")
        #endif
        let file = FileManager.default.temporaryDirectory.appendingPathComponent("ml2drender-points.geojson")
        try points.write(to: file)
        var object = styleObject
        object["sources"] = ["points": ["type": "geojson", "data": file.absoluteString]]
        let view = View(center: LngLat(140, 37), zoom: 4, width: 64, height: 32)
        let image = try await MapRenderer(style: json(object)).renderView(view)
        let expected = try await MapRenderer(style: style, loadResource: loadPoints).renderView(view)
        XCTAssertEqual(image.data, expected.data)
    }

    func testFetchErrorAndCancellationPreserveCachedTiles() async throws {
        struct TransientError: Error {}
        actor State {
            var calls: [String] = []
            var failNext = false
            var started: CheckedContinuation<Void, Never>?
            func record(_ url: String) -> Bool {
                calls.append(url)
                return failNext
            }
            func setFail(_ v: Bool) { failNext = v }
            func waitForStart() async {
                await withCheckedContinuation { started = $0 }
            }
            func signalStart() {
                started?.resume()
                started = nil
            }
        }
        let state = State()
        var object = styleObject
        object["sources"] = ["points": ["type": "vector", "tiles": ["test://{z}/{x}/{y}"]]]
        var layer = pointsLayer
        layer["source-layer"] = "points"
        object["layers"] = [layer]
        let renderer = try MapRenderer(style: json(object), loadResource: { url in
            let shouldFail = await state.record(url)
            if url == "test://1/1/0" {
                if shouldFail { throw TransientError() }
                await state.signalStart()
                try await Task.sleep(nanoseconds: 10_000_000_000)
            }
            return nil
        })

        // Warm tile 1/0/0 into the live renderer cache.
        _ = try await renderer.renderTile(Tile(z: 1, x: 0, y: 0, tileSize: 512))
        var calls = await state.calls
        XCTAssertEqual(calls, ["test://1/0/0"])

        // A transient fetch error on tile 1/1/0 must not evict tile 1/0/0.
        await state.setFail(true)
        await assertThrows({ try await renderer.renderTile(Tile(z: 1, x: 1, y: 0, tileSize: 512)) }, { $0 is TransientError })
        _ = try await renderer.renderTile(Tile(z: 1, x: 0, y: 0, tileSize: 512))
        calls = await state.calls
        XCTAssertEqual(calls, ["test://1/0/0", "test://1/1/0"])

        // Cancelling tile 1/1/0 mid-flight must not evict tile 1/0/0 either.
        await state.setFail(false)
        let started = Task { await state.waitForStart() }
        let render = Task { try await renderer.renderTile(Tile(z: 1, x: 1, y: 0, tileSize: 512)) }
        await started.value
        render.cancel()
        await assertThrows({ try await render.value }, { $0 is CancellationError })
        _ = try await renderer.renderTile(Tile(z: 1, x: 0, y: 0, tileSize: 512))
        calls = await state.calls
        XCTAssertEqual(calls, ["test://1/0/0", "test://1/1/0", "test://1/1/0"])
    }

    func testToStyleResolvesRefLayers() throws {
        let datum: [String: Any] = [
            "type": "GeodeticReferenceFrame", "name": "WGS 84",
            "ellipsoid": ["name": "WGS 84", "semi_major_axis": 6_378_137, "inverse_flattening": 298.257223563],
        ]
        let longlat = json(["type": "GeographicCRS", "name": "WGS 84", "datum": datum])
        let refStyle = json([
            "version": 8,
            "sources": [
                "pts": ["type": "geojson", "data": ["type": "FeatureCollection", "features": []]],
                "vid": ["type": "video", "urls": ["https://example.com/v.mp4"], "coordinates": [[0, 1], [1, 1], [1, 0], [0, 0]]],
            ],
            "layers": [
                ["id": "bg", "type": "background", "paint": ["background-color": "#fff"]],
                ["id": "parent", "type": "circle", "source": "pts", "paint": ["circle-color": "#f00"]],
                ["id": "child", "ref": "parent", "paint": ["circle-color": "#00f"]],
                ["id": "vid-parent", "type": "raster", "source": "vid"],
                ["id": "vid-child", "ref": "vid-parent", "paint": ["raster-opacity": 0.5]],
            ],
        ])
        let outData = try MapRenderer(style: refStyle).projected(Crs(projjson: longlat, name: "longlat")).toStyle {
            "https://example.com/\($0)/{z}/{x}/{y}.pbf"
        }
        let out = try JSONSerialization.jsonObject(with: outData) as! [String: Any]
        let layers = out["layers"] as! [[String: Any]]
        XCTAssertEqual(layers.compactMap { $0["id"] as? String }, ["bg", "parent", "child"])
        XCTAssertEqual(layers[2]["source"] as? String, "pts")
        XCTAssertEqual(layers[2]["source-layer"] as? String, "pts")
        XCTAssertNil(layers[2]["ref"])
        XCTAssertEqual((layers[2]["paint"] as? [String: String])?["circle-color"], "#00f")
    }

    func testCompiledStyleSharedAcrossRenderers() async throws {
        var filtered = styleObject
        filtered["sources"] = [
            "points": [
                "type": "geojson",
                "data": [
                    "type": "Feature",
                    "properties": ["start": 1900],
                    "geometry": ["type": "Point", "coordinates": [140.0, 37.0]],
                ] as [String: Any],
            ] as [String: Any]
        ]
        let styleData = json(filtered)
        let sourceFilters = Data(#"{"points":["<=",["get","start"],["global-state","year"]]}"#.utf8)
        let view = View(center: LngLat(140, 37), zoom: 3, width: 32, height: 32)
        let year1900 = Data(#"{"year":1900}"#.utf8)
        let year1899 = Data(#"{"year":1899}"#.utf8)

        let baseline = try MapRenderer(style: styleData, sourceFilters: sourceFilters)
        let expected1900 = try await baseline.renderView(view, globalState: year1900).data
        let expected1899 = try await baseline.renderView(view, globalState: year1899).data
        XCTAssertNotEqual(expected1900, expected1899)

        XCTAssertThrowsError(try CompiledStyle(style: json(["version": 8]))) { XCTAssert(invalidArgument($0)) }
        XCTAssertThrowsError(try CompiledStyle(style: styleData, sourceFilters: json([]))) { XCTAssert(invalidArgument($0)) }
        XCTAssertThrowsError(try CompiledStyle(style: styleData, sourceFilters: json(["points": ["unknown"]]))) {
            XCTAssert(renderFailed($0))
        }

        let compiled = try CompiledStyle(style: styleData, sourceFilters: sourceFilters)
        let results = try await withThrowingTaskGroup(of: (Int, Data).self) { group in
            let states = [year1900, year1899, year1900, year1899]
            for (index, state) in states.enumerated() {
                group.addTask {
                    let renderer = try MapRenderer(style: compiled, cacheTTL: 0)
                    let img = try await renderer.renderView(view, globalState: state)
                    return (index, img.data)
                }
            }
            var out = Array(repeating: Data(), count: states.count)
            for try await (index, data) in group { out[index] = data }
            return out
        }
        XCTAssertEqual(results[0], expected1900)
        XCTAssertEqual(results[1], expected1899)
        XCTAssertEqual(results[2], expected1900)
        XCTAssertEqual(results[3], expected1899)

        let datum: [String: Any] = [
            "type": "GeodeticReferenceFrame", "name": "WGS 84",
            "ellipsoid": ["name": "WGS 84", "semi_major_axis": 6_378_137, "inverse_flattening": 298.257223563],
        ]
        let longlat = json(["type": "GeographicCRS", "name": "WGS 84", "datum": datum])
        let outData = try MapRenderer(style: compiled).projected(Crs(projjson: longlat, name: "longlat")).toStyle {
            "https://example.com/\($0)/{z}/{x}/{y}.pbf"
        }
        let out = try JSONSerialization.jsonObject(with: outData) as! [String: Any]
        XCTAssertNil(out["ml2drender:source-filters"])
    }
}

struct Rejected: Error { let kind: ResourceFailure.Kind }
