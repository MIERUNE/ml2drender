//! Tests of whole renderers, by topic. This file has what they share.

mod cameras;
mod deferred_hits;
mod exports;
mod fades;
mod globe;
mod glyphs;
mod layers;
mod output;
mod projected;
mod redraw;
mod roll;
mod sky;
mod sources;
mod state;
mod symbols;

use super::*;
/// Encode a synthetic solid SDF glyph PBF range containing `chars`, without external font fixtures.
use crate::camera::synthetic_glyph_range;
use crate::projection::test_crs;
use frame_bench::FramePath;

pub(crate) fn raster_fade_fixture(duration: Option<f64>) -> (String, Vec<u8>, Vec<u8>, View) {
    let mut paint = serde_json::Map::new();
    if let Some(d) = duration {
        paint.insert("raster-fade-duration".into(), serde_json::json!(d));
    }
    let style = serde_json::json!({
        "version": 8,
        "sources": {
            "r": { "type": "raster", "tiles": ["/tile/{z}/{x}/{y}"], "tileSize": 512, "maxzoom": 1 }
        },
        "layers": [{ "id": "r", "type": "raster", "source": "r", "paint": paint }]
    })
    .to_string();
    let red = encode_png(&[255, 0, 0, 255].repeat(16), 4, 4).unwrap();
    let blue = encode_png(&[0, 0, 255, 255].repeat(16), 4, 4).unwrap();
    let view = View {
        center: [-90.0, 60.0],
        zoom: 0.0,
        bearing: 0.0,
        width: 128,
        height: 128,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    (style, red, blue, view)
}
