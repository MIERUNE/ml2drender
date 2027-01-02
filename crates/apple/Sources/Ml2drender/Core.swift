// The C-ABI (`Ml2drenderFFI`) wrapped for the rest of the package; not public.

import Foundation
import Ml2drenderFFI

func lastError() -> String { String(cString: ml2d_last_error()) }

/// The bytes of `text` for a call that takes a pointer and a length.
func withUTF8<T>(_ text: String, _ body: (UnsafePointer<UInt8>?, Int) throws -> T) rethrows -> T {
    var text = text
    return try text.withUTF8 { try body($0.baseAddress, $0.count) }
}

/// Takes ownership of `bytes`; a null pointer is the error `ml2d_last_error` names.
func take(_ bytes: Ml2dBytes, _ error: (String) -> Ml2drenderError = Ml2drenderError.renderFailed) throws -> Data {
    guard let ptr = bytes.ptr else { throw error(lastError()) }
    // Empty Rust slices can have a dangling, non-null pointer.
    guard bytes.len > 0 else {
        ml2d_bytes_free(bytes)
        return Data()
    }
    // The boxed slice belongs to this result independently of the renderer.
    return Data(bytesNoCopy: ptr, count: bytes.len, deallocator: .custom { buffer, count in
        ml2d_bytes_free(Ml2dBytes(ptr: buffer.assumingMemoryBound(to: UInt8.self), len: count))
    })
}

/// A checked view, as the core takes it: a Mercator camera, or a box of a CRS (`projected`) turned around its
/// center by `bearing`.
struct CoreView {
    var projected: (projjson: String, bbox: [Double])?
    var lng = 0.0, lat = 0.0, zoom = 0.0
    var bearing: Double
    var pitch = 0.0
    var width: Int
    var height: Int
    var pixelRatio: Double
    var margin: Int
    var tiled: Bool
}

/// An immutable, thread-safe compiled style handle, freed with the last reference.
final class StyleHandle: @unchecked Sendable {
    fileprivate let handle: OpaquePointer

    init(style: String) throws {
        guard let handle = withUTF8(style, { ml2d_style_compile($0, $1) }) else {
            throw Ml2drenderError.renderFailed(lastError())
        }
        self.handle = handle
    }

    deinit { ml2d_style_free(handle) }
}

/// A renderer of the core, freed with the last reference.
final class Core {
    private let handle: OpaquePointer

    init(style: String) throws {
        guard let handle = withUTF8(style, { ml2d_renderer_new($0, $1) }) else { throw Ml2drenderError.renderFailed(lastError()) }
        self.handle = handle
    }

    init(compiled: StyleHandle) throws {
        guard let handle = ml2d_renderer_from_style(compiled.handle) else { throw Ml2drenderError.renderFailed(lastError()) }
        self.handle = handle
    }

    deinit { ml2d_renderer_free(handle) }

    func setView(_ v: CoreView) throws {
        let (w, h, m) = (UInt32(v.width), UInt32(v.height), UInt32(v.margin))
        guard ml2d_renderer_set_pitch(handle, v.pitch) else {
            throw Ml2drenderError.invalidArgument("pitch must be between 0 and 85")
        }
        guard let projected = v.projected else {
            return ml2d_renderer_set_view(handle, v.lng, v.lat, v.zoom, v.bearing, w, h, v.pixelRatio, m, v.tiled)
        }
        let b = projected.bbox
        let ok = withUTF8(projected.projjson) {
            ml2d_renderer_set_projected_view(handle, $0, $1, b[0], b[1], b[2], b[3], v.bearing, w, h, v.pixelRatio, m, v.tiled)
        }
        if !ok { throw Ml2drenderError.renderFailed(lastError()) }
    }

    func setExportSource(_ source: String?) throws {
        if !withUTF8(source ?? "", { ml2d_renderer_set_export_source(handle, $0, $1) }) {
            throw Ml2drenderError.renderFailed(lastError())
        }
    }

    func setState(global: Data?, features: Data?) throws {
        let ok = (global ?? Data()).withUnsafeBytes { g in
            (features ?? Data()).withUnsafeBytes { f in
                ml2d_renderer_set_state(handle, g.bindMemory(to: UInt8.self).baseAddress, g.count,
                                        f.bindMemory(to: UInt8.self).baseAddress, f.count)
            }
        }
        if !ok { throw Ml2drenderError.invalidArgument(lastError()) }
    }

    func setKeepBuckets(_ keep: Bool) { ml2d_renderer_set_keep_buckets(handle, keep) }

    func setGlJsLineBreaks(_ enabled: Bool) { ml2d_renderer_set_gl_js_line_breaks(handle, enabled) }

    /// Drops tiles and layer buckets; with `keepParent`, each source keeps one vector tile sliced for the current view.
    func trimTiles(keepParent: Bool) { ml2d_renderer_trim_tiles(handle, keepParent) }

    /// Tiles needed or provided from now on are kept for render `ticket` (see ``render(retaining:)``).
    func setTicket(_ ticket: UInt64) { ml2d_renderer_set_ticket(handle, ticket) }

    /// The render of `ticket` is over: tiles only it needed may go.
    func endTicket(_ ticket: UInt64) { ml2d_renderer_end_ticket(handle, ticket) }

    func attributions() throws -> [Attribution] {
        try JSONDecoder().decode([Attribution].self, from: take(ml2d_renderer_attributions(handle)))
    }

    func needs() throws -> [String] {
        let list = try take(ml2d_renderer_needs(handle))
        return list.isEmpty ? [] : String(decoding: list, as: UTF8.self).components(separatedBy: "\n")
    }

    func provide(_ url: String, _ data: Data?) {
        withUTF8(url) { u, ul in
            guard let data else { return ml2d_renderer_provide(handle, u, ul, nil, 0, false) }
            data.withUnsafeBytes { ml2d_renderer_provide(handle, u, ul, $0.bindMemory(to: UInt8.self).baseAddress, $0.count, true) }
        }
    }

    /// The provided resources that could not be read since the last call.
    func takeFailures() throws -> [ResourceFailure] {
        let failures = try take(ml2d_renderer_take_failures(handle))
        return failures.isEmpty ? [] : try JSONDecoder().decode([ResourceFailure].self, from: failures)
    }

    /// Keeps the tiles of renders with tickets from `oldest` on.
    func render(retaining oldest: UInt64) throws -> Data { try take(ml2d_renderer_render(handle, oldest)) }

    func exportTile(retaining oldest: UInt64) throws -> Data { try take(ml2d_renderer_export_tile(handle, oldest)) }
}

/// Tile z/x/y of `grid` (JSON) of the CRS `projjson`: its box, its height over its width, and the grid's CRS units
/// per CSS pixel at zoom 0. Throws `invalidArgument` for a grid it does not read or a tile not of it.
func tileMatrix(projjson: String, grid: String, z: Int, x: Int, y: Int) throws -> (bbox: [Double], aspect: Double, unit: Double) {
    var out = [Double](repeating: 0, count: 6)
    let ok = withUTF8(projjson) { p, pl in
        withUTF8(grid) { g, gl in ml2d_tile_matrix(p, pl, g, gl, UInt32(z), UInt32(x), UInt32(y), &out) }
    }
    if !ok { throw Ml2drenderError.invalidArgument(lastError()) }
    return (Array(out[0..<4]), out[4], out[5])
}

/// (lng, lat) in the CRS `projjson`; NaN where it has no point. Throws `renderFailed` for an unsupported CRS.
func projectPoint(projjson: String, lng: Double, lat: Double) throws -> (x: Double, y: Double) {
    var out = [0.0, 0.0]
    if !withUTF8(projjson, { ml2d_project($0, $1, lng, lat, &out) }) { throw Ml2drenderError.renderFailed(lastError()) }
    return (out[0], out[1])
}
