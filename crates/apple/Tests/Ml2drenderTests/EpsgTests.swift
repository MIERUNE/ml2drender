import Foundation
import Ml2drender
import XCTest

final class EpsgTests: XCTestCase {
    func testCatalog() throws {
        XCTAssertEqual(Crs.epsgCodes, Set(Crs.epsgCodes).sorted())
        XCTAssertTrue(Crs.epsgCodes.contains(6677))
        for code in Crs.epsgCodes {
            let crs = try Crs.epsg(code)
            XCTAssertEqual(crs.name, "EPSG:\(code)")
            let obj = try JSONSerialization.jsonObject(with: crs.projjson) as? [String: Any]
            let id = obj?["id"] as? [String: Any]
            XCTAssertEqual(id?["authority"] as? String, "EPSG")
            XCTAssertEqual(id?["code"] as? Int, code)
        }
        for missing in [-1, 0, 999999, Int.max] {
            XCTAssertThrowsError(try Crs.epsg(missing)) { XCTAssertTrue(invalidArgument($0)) }
        }
    }

    func testUtmTileAndBox() async throws {
        let renderer = try MapRenderer(style: json([
            "version": 8,
            "sources": ["g": ["type": "geojson", "data": ["type": "Point", "coordinates": [141, 0]]]],
            "layers": [["id": "point", "type": "circle", "source": "g"]],
        ]))
        let utm = try renderer.projected(.epsg(32654))
        let xy = try XCTUnwrap(utm.project(LngLat(141, 0)))
        XCTAssertEqual(xy.x, 500000, accuracy: 1e-7)
        XCTAssertEqual(xy.y, 0, accuracy: 1e-7)
        let point = try XCTUnwrap(utm.unproject(x: xy.x, y: xy.y))
        XCTAssertEqual(point.lng, 141, accuracy: 1e-7)
        XCTAssertEqual(point.lat, 0, accuracy: 1e-7)
        XCTAssertNil(try utm.unproject(x: 1e10, y: 0))
        XCTAssertThrowsError(try utm.project(LngLat(.infinity, 0)))
        XCTAssertThrowsError(try utm.unproject(x: 0, y: .nan))
        let image = try await utm.render(ProjectedBox(minX: 468000, minY: -32000, maxX: 532000, maxY: 32000, size: 64))
        XCTAssertEqual(at(image, 32, 32)[3], 255)
        XCTAssertEqual(at(image, 0, 0)[3], 0)
        let grid = TileMatrixSet.quad(originX: 468000, originY: 32000, extentAtZoom0: 64000)
        let tiled = try renderer.projected(.epsg(32654, tileMatrixSet: grid))
        let tile = try await tiled.renderTile(Tile(z: 0, x: 0, y: 0, tileSize: 64))
        XCTAssertEqual(tile.data, image.data)
    }
}
