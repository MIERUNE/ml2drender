import Foundation
@testable import Ml2drender
import Ml2drenderFFI
import XCTest

extension RenderTests {
    func testOwnedRenderBuffer() throws {
        let style = #"{"version":8,"sources":{},"layers":[{"id":"背景","type":"background","paint":{"background-color":"red"}}]}"#
        let pixels: Data
        do {
            guard let renderer = withUTF8(style, ml2d_renderer_new) else {
                XCTFail(lastError())
                return
            }
            defer { ml2d_renderer_free(renderer) }
            ml2d_renderer_set_view(renderer, 0, 0, 0, 0, 512, 512, 1, 0, false)
            let needs = try take(ml2d_renderer_needs(renderer))
            XCTAssert(needs.isEmpty)
            let bytes = ml2d_renderer_render(renderer, 0)
            pixels = try take(bytes)
            pixels.withUnsafeBytes { buffer in
                XCTAssertEqual(buffer.baseAddress, UnsafeRawPointer(bytes.ptr))
            }
        }
        // The renderer is gone. A write to a copy must leave the shared result intact.
        XCTAssertEqual(pixels.count, 512 * 512 * 4)
        var copy = pixels
        copy[0] = 0
        XCTAssertEqual(Array(pixels.prefix(4)), [255, 0, 0, 255])
        XCTAssertEqual(copy[0], 0)
    }
}
