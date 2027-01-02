#![no_main]
//! Feeds arbitrary bytes to every resource decoder and draws the result.
//! The first byte selects the resource. The rest is its content.

use ml2d_render::{Renderer, View};
use serde_json::{Value, json};
use std::sync::LazyLock;

const SIZE: u32 = 32;

struct Case {
    style: String,
    /// The response under test. Every other request gets a valid answer from `reply`.
    target: &'static str,
}

fn style(sources: Value, layers: Value) -> String {
    json!({"version": 8, "sprite": "/sprite", "glyphs": "/glyphs/{fontstack}/{range}", "sources": sources, "layers": layers})
        .to_string()
}

static CASES: LazyLock<Vec<Case>> = LazyLock::new(|| {
    let label =
        json!({"text-field": ["concat", "Ab", ["get", "name"]], "text-font": ["f"], "text-allow-overlap": true});
    let vector = json!([
        {"id": "fill", "type": "fill", "source": "s", "source-layer": "l", "paint": {"fill-color": ["to-color", ["get", "color"], "red"]}},
        {"id": "line", "type": "line", "source": "s", "source-layer": "l", "layout": {"line-join": "round"}, "paint": {"line-width": 3, "line-dasharray": [1, 1]}},
        {"id": "circle", "type": "circle", "source": "s", "source-layer": "l"},
        {"id": "label", "type": "symbol", "source": "s", "source-layer": "l", "layout": label},
        {"id": "path", "type": "symbol", "source": "s", "source-layer": "l", "layout": {"symbol-placement": "line", "icon-image": "i"}}
    ]);
    let mut geojson = vector.clone();
    for layer in geojson.as_array_mut().unwrap() {
        layer.as_object_mut().unwrap().remove("source-layer");
    }
    let raster = json!([{"id": "r", "type": "raster", "source": "s"}]);
    let dem = json!([
        {"id": "h", "type": "hillshade", "source": "s"},
        {"id": "c", "type": "color-relief", "source": "s", "paint": {"color-relief-color": ["interpolate", ["linear"], ["elevation"], 0, "red", 1000, "blue"]}}
    ]);
    let icon = json!([
        {"id": "p", "type": "background", "paint": {"background-pattern": "i"}},
        {"id": "s", "type": "symbol", "source": "s", "layout": {"icon-image": "i", "icon-text-fit": "both", "text-field": "A", "text-font": ["f"]}}
    ]);
    let point = json!({"s": {"type": "geojson", "data": {"type": "Point", "coordinates": [0, 0]}}});
    let tiles = |ty: &str| json!({"s": {"type": ty, "tiles": ["/tile"], "maxzoom": 0, "tileSize": 512}});
    vec![
        Case { style: style(tiles("vector"), vector), target: "/tile" },
        Case { style: style(json!({"s": {"type": "geojson", "data": "/data"}}), geojson.clone()), target: "/data" },
        Case {
            style: style(json!({"s": {"type": "geojson", "data": "/data", "cluster": true}}), geojson),
            target: "/data",
        },
        Case { style: style(tiles("raster"), raster.clone()), target: "/tile" },
        Case { style: style(tiles("raster-dem"), dem), target: "/tile" },
        Case {
            style: style(
                json!({"s": {"type": "image", "url": "/image", "coordinates": [[-90, 60], [90, 60], [90, -60], [-90, -60]]}}),
                raster.clone(),
            ),
            target: "/image",
        },
        Case { style: style(json!({"s": {"type": "raster", "url": "/tilejson"}}), raster), target: "/tilejson" },
        Case { style: style(point.clone(), icon.clone()), target: "/sprite.json" },
        Case { style: style(point.clone(), icon.clone()), target: "/sprite.png" },
        Case { style: style(point, icon), target: "/glyphs" },
    ]
});

static PNG: LazyLock<Vec<u8>> = LazyLock::new(|| ml2d_render::encode_png(&[200; 8 * 8 * 4], 8, 8).unwrap());

fn reply(url: &str) -> Option<&'static [u8]> {
    match url {
        "/sprite.json" => {
            Some(br#"{"i":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1,"stretchX":[[2,4]],"content":[1,1,7,7]}}"#)
        }
        "/sprite.png" => Some(&PNG),
        _ => None,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn LLVMFuzzerTestOneInput(data: *const u8, size: usize) -> i32 {
    let input = if size == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(data, size) } };
    let Some((&kind, bytes)) = input.split_first() else { return -1 };
    let Some(case) = CASES.get(kind as usize) else { return -1 };
    let view = View { width: SIZE, height: SIZE, ..View::tile(0, 0, 0, SIZE) };
    let mut renderer = Renderer::new(&case.style, view).unwrap();
    for _ in 0..8 {
        let needs = renderer.needs();
        if needs.is_empty() {
            break;
        }
        for need in needs {
            let target = need.url == case.target || (case.target == "/glyphs" && need.url.starts_with("/glyphs"));
            renderer.provide(&need.url, if target { Some(bytes) } else { reply(&need.url) });
        }
    }
    let first = renderer.render().expect("needs() settled");
    assert_eq!(first.len(), (SIZE * SIZE * 4) as usize);
    // A second draw reads the caches filled by the first.
    assert!(renderer.render().unwrap() == first, "a repeated draw differs");
    0
}
