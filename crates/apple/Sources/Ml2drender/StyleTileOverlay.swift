#if canImport(MapKit)
import MapKit

/// A MapKit tile overlay drawing a ``MapRenderer``'s tiles (``MapRenderer/renderTile(_:)``, as PNG):
///
///     let overlay = StyleTileOverlay(renderer: try MapRenderer(style: styleJSON))
///     mapView.addOverlay(overlay, level: .aboveLabels)
///     mapView.isRotateEnabled = false  // MapKit turns the tiles, labels included
///     mapView.isPitchEnabled = false
///
/// and return `MKTileOverlayRenderer(tileOverlay:)` from `mapView(_:rendererFor:)`. It replaces Apple's map
/// (`canReplaceMapContent`). Tiles are drawn at the screen's scale (`contentScaleFactor`).
public final class StyleTileOverlay: MKTileOverlay {
    /// The renderer drawing the tiles.
    public let renderer: MapRenderer

    /// An overlay of `renderer`'s tiles, `tileSize` (256 by default) CSS pixels square.
    public init(renderer: MapRenderer) {
        self.renderer = renderer
        super.init(urlTemplate: nil)
        canReplaceMapContent = true
    }

    override public func loadTile(at path: MKTileOverlayPath, result: @escaping (Data?, Error?) -> Void) {
        let tile = Tile(z: path.z, x: path.x, y: path.y, tileSize: Int(tileSize.width), pixelRatio: Double(path.contentScaleFactor))
        let renderer = renderer
        Task {
            do {
                result(try await renderer.renderTile(tile).pngData(), nil)
            } catch {
                result(nil, error)
            }
        }
    }
}
#endif
