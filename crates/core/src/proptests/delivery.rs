//! Resources can arrive in any order, in parts, and again after they expire. Only their content may matter.

use super::cases;
use crate::{Renderer, View, encode_png};
use proptest::prelude::*;
use serde_json::json;
use std::collections::BTreeMap;

fn field(out: &mut Vec<u8>, number: u8, value: u8) {
    out.extend([number << 3, value]);
}

fn message(out: &mut Vec<u8>, number: u8, bytes: &[u8]) {
    out.push(number << 3 | 2);
    let mut n = bytes.len();
    while n > 127 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
    out.extend(bytes);
}

/// A glyph range with solid 6 x 8 boxes for A to Z.
pub(super) fn glyphs() -> Vec<u8> {
    let mut stack = Vec::new();
    message(&mut stack, 1, b"f");
    message(&mut stack, 2, b"0-255");
    for id in b'A'..=b'Z' {
        let mut glyph = Vec::new();
        field(&mut glyph, 1, id);
        message(&mut glyph, 2, &[220; 12 * 14]);
        for (number, value) in [(3, 6), (4, 8), (5, 0), (6, 0), (7, 7)] {
            field(&mut glyph, number, value);
        }
        message(&mut stack, 3, &glyph);
    }
    let mut out = Vec::new();
    message(&mut out, 1, &stack);
    out
}

fn style() -> String {
    json!({
        "version": 8, "sprite": "/sprite", "glyphs": "/glyphs/{fontstack}/{range}",
        "sources": {
            "raster": {"type": "raster", "tiles": ["/raster/{z}/{x}/{y}"], "tileSize": 64, "maxzoom": 2},
            "image": {"type": "image", "url": "/image", "coordinates": [[0, 60], [60, 60], [60, 0], [0, 0]]},
            "vector": {"type": "vector", "url": "/tilejson"},
            "points": {"type": "geojson", "data": "/points"}
        },
        "layers": [
            {"id": "raster", "type": "raster", "source": "raster"},
            {"id": "image", "type": "raster", "source": "image", "paint": {"raster-opacity": 0.5}},
            {"id": "circle", "type": "circle", "source": "vector", "source-layer": "p", "paint": {"circle-color": "red"}},
            {"id": "icon", "type": "symbol", "source": "vector", "source-layer": "p", "layout": {"icon-image": "i"}},
            {"id": "label", "type": "symbol", "source": "points", "layout": {"text-field": ["get", "name"], "text-font": ["f"]}}
        ]
    })
    .to_string()
}

/// The server's content. `version` changes everything that can expire, and `missing` selects absent tiles.
fn response(url: &str, version: u8, missing: u8) -> Option<Vec<u8>> {
    let hash = url.bytes().fold(version, |h, b| h.wrapping_mul(31).wrapping_add(b));
    let png = |c: [u8; 4]| encode_png(&c.repeat(64), 8, 8).unwrap();
    match url {
        "/sprite.json" => Some(br#"{"i":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#.to_vec()),
        "/sprite.png" => Some(png([90, 0, 90, 255])),
        "/image" => (missing & 1 == 0).then(|| png([0, 255, version * 80, 255])),
        "/points" => {
            let point = |x: i32, name: &str| json!({"type": "Feature", "properties": {"name": name}, "geometry": {"type": "Point", "coordinates": [x, version * 9]}});
            let features = [point(-60, "AB"), point(0, if version == 0 { "CD" } else { "XYZ" }), point(9, "E")];
            Some(json!({"type": "FeatureCollection", "features": features}).to_string().into_bytes())
        }
        // Some versions move the tiles, the others keep their URLs.
        "/tilejson" => {
            let path = if version == 2 { "/moved/{z}/{x}/{y}" } else { "/vector/{z}/{x}/{y}" };
            Some(json!({"tiles": [path], "maxzoom": 1}).to_string().into_bytes())
        }
        _ if url.starts_with("/glyphs") => Some(glyphs()),
        _ if hash & 7 < missing & 7 => None,
        _ if url.starts_with("/raster") => Some(png([hash, 90, 255 - hash, 255])),
        _ => {
            let at = |n: u8| 256 + i32::from(hash.rotate_left(n.into())) * 14;
            Some(crate::vector_tests::points("p", &[[at(0), at(3)], [at(5), at(1)]]))
        }
    }
}

/// How one pending resource is chosen and sent.
#[derive(Debug, Clone)]
struct Send {
    pick: prop::sample::Index,
    split: Option<prop::sample::Index>,
    /// Draw even though other resources are pending.
    draw: bool,
}

fn sends() -> impl Strategy<Value = Vec<Send>> {
    let send = (any::<prop::sample::Index>(), prop::option::of(any::<prop::sample::Index>()), any::<bool>())
        .prop_map(|(pick, split, draw)| Send { pick, split, draw });
    prop::collection::vec(send, 1..12)
}

fn views() -> impl Strategy<Value = View> {
    (-150.0f64..150.0, -50.0f64..50.0, 0.0f64..2.5).prop_map(|(lng, lat, zoom)| View {
        center: [lng, lat],
        zoom,
        tiled: false,
        ..View::tile(0, 0, 0, 96)
    })
}

fn send(r: &mut Renderer, url: &str, bytes: Option<&[u8]>, split: Option<prop::sample::Index>) {
    match (bytes, split) {
        (Some(bytes), Some(split)) if !bytes.is_empty() => {
            let (a, b) = bytes.split_at(split.index(bytes.len()));
            r.provide_part(url, a, bytes.len());
            r.provide_part(url, b, bytes.len());
        }
        _ => r.provide(url, bytes),
    }
}

/// Answer `list()` until it is empty, following `order` cyclically.
fn load(r: &mut Renderer, order: &[Send], list: fn(&Renderer) -> Vec<crate::Resource>, version: u8, missing: u8) {
    let mut sent = BTreeMap::new();
    for step in order.iter().cycle() {
        let pending = list(r);
        if pending.is_empty() {
            return;
        }
        let url = &pending[step.pick.index(pending.len())].url;
        let count = sent.entry(url.clone()).or_insert(0);
        *count += 1;
        assert!(*count < 4, "{url} is requested again and again");
        send(r, url, response(url, version, missing).as_deref(), step.split);
        if step.draw {
            assert_eq!(r.render().is_ok(), r.needs().is_empty());
        }
    }
}

fn in_order(view: View, version: u8, missing: u8) -> Vec<u8> {
    let mut r = Renderer::new(&style(), view).unwrap();
    while !r.needs().is_empty() {
        for need in r.needs() {
            r.provide(&need.url, response(&need.url, version, missing).as_deref());
        }
    }
    r.render().unwrap()
}

proptest! {
    #![proptest_config(cases(64))]

    #[test]
    fn delivery_order_and_refreshes_do_not_change_the_output(
        rounds in prop::collection::vec((views(), sends(), 0u8..3, any::<bool>()), 1..5),
        missing in 0u8..5,
    ) {
        let mut r = Renderer::new(&style(), rounds[0].0).unwrap();
        let mut version = 0;
        for (view, order, next, refresh) in rounds {
            r.set_view(view);
            load(&mut r, &order, Renderer::needs, version, missing);
            if refresh {
                version = next;
                r.expire();
                r.render().unwrap();
            }
            // Tiles of earlier views stay cached and can be out of date. Replacing one can reveal another.
            while !r.stale().is_empty() {
                load(&mut r, &order, Renderer::stale, version, missing);
                load(&mut r, &order, Renderer::needs, version, missing);
            }
            prop_assert!(r.render().unwrap() == in_order(view, version, missing), "differs from a new renderer");
        }
    }
}
