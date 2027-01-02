//! A renderer that draws tiles once keeps only the features it draws. That must not show, whatever it draws next.

use super::cases;
use crate::expression::{Properties, Value};
use crate::{Renderer, View, mvt};
use proptest::prelude::*;
use serde_json::json;
use std::sync::Arc;

fn style() -> String {
    let layer = |id: &str, kind: &str, source_layer: &str, filter: serde_json::Value, rest: serde_json::Value| {
        let mut layer = json!({"id": id, "type": kind, "source": "s", "source-layer": source_layer});
        let extra = rest.as_object().unwrap().clone();
        layer.as_object_mut().unwrap().extend(extra);
        if !filter.is_null() {
            layer["filter"] = filter;
        }
        layer
    };
    let circle = |color: &str| json!({"circle-color": color, "circle-radius": 5});
    json!({
        "version": 8,
        "state": {"kind": {"default": 1}},
        "sources": {"s": {"type": "vector", "tiles": ["/{z}/{x}/{y}"], "maxzoom": 2}},
        "layers": [
            layer("area", "fill", "mixed", json!(["==", ["geometry-type"], "Polygon"]),
                json!({"maxzoom": 2.5, "paint": {"fill-color": "#8f8"}})),
            layer("line", "line", "mixed", json!(["all", ["==", ["geometry-type"], "LineString"], [">", ["get", "rank"], 2]]),
                json!({"minzoom": 1, "paint": {"line-color": "#00f", "line-width": 5}})),
            layer("far", "circle", "dots", json!(["<", ["get", "rank"], 2]), json!({"paint": circle("red")})),
            layer("near", "circle", "dots", json!(["==", ["%", ["length", ["get", "name"]], 4], 3]),
                json!({"minzoom": 2, "paint": circle("lime")})),
            layer("step", "circle", "dots", json!(["==", ["get", "rank"], ["step", ["zoom"], 4, 2, 5, 3, 6]]),
                json!({"paint": circle("blue")})),
            layer("state", "circle", "dots", json!(["==", ["get", "rank"], ["global-state", "kind"]]),
                json!({"maxzoom": 3, "paint": {"circle-radius": 3, "circle-color": "black"}})),
            layer("all", "circle", "whole", json!(null),
                json!({"minzoom": 1.5, "paint": {"circle-radius": 2, "circle-color": ["case", [">", ["get", "rank"], 3], "red", "gray"]}})),
        ]
    })
    .to_string()
}

/// Enough of each layer for every part of a tile to show some.
const FEATURES: u32 = 70;

/// Every feature has a rank and a name of its own, so that dropped ones leave gaps in the values.
fn response(url: &str) -> Vec<u8> {
    let seed = url.bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b.into()));
    let at = |n: u32| 200 + (seed.wrapping_mul(n * 2 + 1) >> 7) as i32 % 3700;
    let layer = |name: &str, kinds: &[mvt::GeomType]| mvt::Layer {
        name: name.into(),
        extent: 4096,
        features: (0..FEATURES)
            .map(|i| {
                let ty = kinds[i as usize % kinds.len()];
                let [x, y] = [at(i + 1), at(i + 500)];
                let path = match ty {
                    mvt::GeomType::Point => vec![[x, y]],
                    mvt::GeomType::LineString => vec![[x, y], [at(i + 900), at(i + 1300)]],
                    _ => vec![[x, y], [x + 300, y], [x + 300, y + 300], [x, y]],
                };
                let object = [("rank", Value::Number(f64::from(i % 7))), ("name", Value::from(format!("n{i}")))];
                mvt::Feature {
                    id: None,
                    ty,
                    properties: Properties::Object(Arc::new(object.into_iter().map(|(k, v)| (k.into(), v)).collect())),
                    geometry: mvt::Geometry::from_paths(vec![path]),
                }
            })
            .collect(),
    };
    use mvt::GeomType::{LineString, Point, Polygon};
    mvt::encode(&[layer("mixed", &[LineString, Polygon]), layer("dots", &[Point]), layer("whole", &[Point])])
}

#[derive(Debug, Clone, PartialEq)]
struct Draw {
    view: View,
    pitch: f64,
    kind: Option<f64>,
}

impl Draw {
    fn set(&self, r: &mut Renderer) {
        r.set_pitch(self.pitch);
        r.set_global_state_json(self.kind.map(|k| json!({"kind": k}).to_string()).as_deref()).unwrap();
        r.set_view(self.view);
    }

    fn fresh(&self) -> Vec<u8> {
        let mut r = Renderer::new(&style(), self.view).unwrap();
        self.set(&mut r);
        for need in r.needs() {
            r.provide(&need.url, Some(&response(&need.url)));
        }
        r.render().unwrap().to_vec()
    }
}

fn draws() -> impl Strategy<Value = Draw> {
    // Few places and zooms, so that draws often share a tile but not the layers they show of it.
    let zoom = prop_oneof![
        3 => prop::sample::select(vec![0.3, 1.0, 1.2, 1.7, 2.0, 2.2, 2.7, 3.0, 3.4]),
        1 => 0.0f64..4.0,
    ];
    let lng = prop_oneof![4 => prop::sample::select(vec![-60.0, 50.0]), 1 => -150.0f64..150.0];
    let camera = (lng, prop_oneof![4 => Just(30.0), 1 => -50.0f64..50.0], zoom).prop_map(|(lng, lat, zoom)| View {
        center: [lng, lat],
        zoom,
        tiled: false,
        ..View::tile(0, 0, 0, 96)
    });
    let tile = (0u8..4, 0u32..8, 0u32..8).prop_map(|(z, x, y)| View::tile(z, x % (1 << z), y % (1 << z), 96));
    let pitch = prop_oneof![4 => Just(0.0), 1 => Just(55.0)];
    let kind = prop_oneof![4 => Just(None), 1 => (0u8..6).prop_map(|k| Some(f64::from(k)))];
    (prop_oneof![3 => camera, 1 => tile], pitch, kind).prop_map(|(view, pitch, kind)| Draw { view, pitch, kind })
}

proptest! {
    #![proptest_config(cases(96))]

    /// Draws in turn, each alone or with others whose rounds of `needs` and `provide` alternate.
    #[test]
    fn dropped_features_never_show(groups in prop::collection::vec(prop::collection::vec(draws(), 1..4), 1..4)) {
        let mut r = Renderer::new(&style(), groups[0][0].view).unwrap();
        r.set_keep_buckets(false);
        let mut ticket = 0;
        for group in groups {
            let first = ticket + 1;
            let mut open: Vec<_> = group.iter().enumerate().map(|(i, d)| (first + i as u64, d)).collect();
            ticket += open.len() as u64;
            for round in 0.. {
                prop_assert!(round < 6, "the draws take tiles from each other");
                let mut asked = Vec::new();
                let oldest = open.iter().map(|(t, _)| *t).min();
                let mut waiting = Vec::new();
                for (ticket, draw) in open {
                    draw.set(&mut r);
                    r.set_ticket(ticket);
                    let needs = r.needs();
                    if needs.is_empty() {
                        prop_assert!(r.render_retaining(oldest.unwrap()).unwrap() == draw.fresh(), "{draw:?}");
                    } else {
                        asked.extend(needs);
                        waiting.push((ticket, draw));
                    }
                }
                if waiting.is_empty() {
                    break;
                }
                open = waiting;
                // The camera is that of any of them when the tiles arrive.
                for need in asked {
                    r.provide(&need.url, Some(&response(&need.url)));
                }
            }
        }
    }
}

/// The test above is only worth something if features are dropped.
#[test]
fn undrawn_features_are_dropped() {
    let view = View { zoom: 1.2, tiled: false, ..View::tile(1, 0, 0, 256) };
    let count = |keep| {
        let mut r = Renderer::new(&style(), view).unwrap();
        r.set_keep_buckets(keep);
        for need in r.needs() {
            r.provide(&need.url, Some(&response(&need.url)));
        }
        let tiles = r.sources["s"].tiled().unwrap().tiles.values().flatten();
        let layers = tiles.flat_map(|t| match t {
            crate::TileData::Vector(layers) => layers.iter().map(|l| (l.name.clone(), l.features.len())).collect(),
            _ => vec![],
        });
        layers.take(3).collect::<Vec<_>>()
    };
    let named =
        |counts: [usize; 3]| ["mixed", "dots", "whole"].map(str::to_owned).into_iter().zip(counts).collect::<Vec<_>>();
    assert_eq!(count(true), named([70; 3]));
    // Fills and lines keep theirs. Circles draw ranks 0, 1 and 4, and nothing of the last layer before zoom 1.5.
    assert_eq!(count(false), named([70, 30, 0]));
}
