//! Edits to an inline GeoJSON source must give what a new source with the final data gives.

use super::cases;
use crate::{Renderer, View};
use proptest::prelude::*;
use serde_json::{Value as J, json};

/// Numeric and string IDs. The number 3 and the string "3" are the same key.
fn ids() -> impl Strategy<Value = J> {
    prop::sample::select(vec![json!(0), json!(1), json!(2), json!(3), json!("3"), json!("a"), json!("b"), json!(-1)])
}

fn key(id: &J) -> String {
    id.as_str().map_or_else(|| id.to_string(), str::to_owned)
}

fn geometry() -> impl Strategy<Value = J> {
    // World edges and copies matter, as do shapes that simplify away.
    let position = || (-200.0f64..200.0, -80.0f64..80.0).prop_map(|(x, y)| json!([x, y]));
    let ring = || {
        (-190.0f64..150.0, -70.0f64..40.0, 0.001f64..60.0).prop_map(|(x, y, s)| {
            let t = (y + s).min(80.0);
            json!([[x, y], [x + s, y], [x + s, t], [x, t], [x, y]])
        })
    };
    let single = prop_oneof![
        3 => position().prop_map(|p| json!({"type": "Point", "coordinates": p})),
        1 => prop::collection::vec(position(), 0..4).prop_map(|p| json!({"type": "MultiPoint", "coordinates": p})),
        2 => prop::collection::vec(position(), 2..5).prop_map(|p| json!({"type": "LineString", "coordinates": p})),
        3 => ring().prop_map(|r| json!({"type": "Polygon", "coordinates": [r]})),
        1 => prop::collection::vec(ring(), 1..3).prop_map(|r| {
            json!({"type": "MultiPolygon", "coordinates": r.into_iter().map(|r| vec![r]).collect::<Vec<_>>()})
        }),
        1 => Just(J::Null),
    ];
    let single = single.boxed();
    prop_oneof![
        8 => single.clone(),
        1 => prop::collection::vec(single.prop_filter("no null member", |g| !g.is_null()), 1..3)
            .prop_map(|g| json!({"type": "GeometryCollection", "geometries": g})),
    ]
}

fn feature() -> impl Strategy<Value = J> {
    (ids(), geometry(), 0..3).prop_map(
        |(id, geometry, k)| json!({"type": "Feature", "id": id, "properties": {"k": k}, "geometry": geometry}),
    )
}

/// Features with distinct keys, in input order.
fn features(max: usize) -> impl Strategy<Value = Vec<J>> {
    prop::collection::vec(feature(), 0..max).prop_map(|mut list| {
        let mut seen = std::collections::BTreeSet::new();
        list.retain(|f| seen.insert(key(&f["id"])));
        list
    })
}

fn view() -> impl Strategy<Value = View> {
    (-180.0f64..180.0, -60.0f64..60.0, 0.0f64..4.0, prop::sample::select(vec![0.0, 30.0])).prop_map(
        |(lng, lat, zoom, bearing)| View { center: [lng, lat], zoom, bearing, tiled: false, ..View::tile(0, 0, 0, 64) },
    )
}

fn style(features: &[J]) -> String {
    let color = json!([
        "case",
        ["boolean", ["feature-state", "s"], false],
        "black",
        ["match", ["get", "k"], 0, "red", 1, "lime", "blue"]
    ]);
    json!({
        "version": 8, "sprite": "/sprite",
        "sources": {"s": {"type": "geojson", "data": {"type": "FeatureCollection", "features": features}}},
        "layers": [
            {"id": "fill", "type": "fill", "source": "s", "paint": {"fill-color": color, "fill-opacity": 0.6}},
            {"id": "line", "type": "line", "source": "s", "paint": {"line-color": color, "line-width": 2}},
            {"id": "circle", "type": "circle", "source": "s", "filter": ["!=", ["get", "k"], 2], "paint": {"circle-color": color}},
            // Collisions depend on every other icon and on the source order.
            {"id": "icon", "type": "symbol", "source": "s", "layout": {"icon-image": "i", "icon-size": ["+", 1, ["get", "k"]]}}
        ]
    })
    .to_string()
}

fn open(features: &[J], view: View) -> Renderer {
    let mut r = Renderer::new(&style(features), view).unwrap();
    r.enable_feature_queries();
    r.provide("/sprite.json", Some(br#"{"i":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#));
    r.provide("/sprite.png", Some(&crate::encode_png(&[90, 0, 90, 255].repeat(64), 8, 8).unwrap()));
    r
}

/// The pixels, and everything a query of the whole output finds.
fn draw(r: &mut Renderer) -> (Vec<u8>, String) {
    assert!(r.needs().is_empty());
    let pixels = r.render().unwrap();
    (pixels, r.take_feature_index().unwrap().query_json(r#"{"bounds":[0,0,64,64]}"#).unwrap())
}

/// What `update_geojson` documents: remove first, then replace in place or append.
fn apply(model: &mut Vec<J>, upsert: &[J], remove: &[J]) {
    model.retain(|f| !remove.iter().any(|id| key(id) == key(&f["id"])));
    for f in upsert {
        match model.iter_mut().find(|old| key(&old["id"]) == key(&f["id"])) {
            Some(old) => *old = f.clone(),
            None => model.push(f.clone()),
        }
    }
}

proptest! {
    #![proptest_config(cases(64))]

    #[test]
    fn edited_geojson_matches_a_new_source(
        initial in features(6),
        first in view(),
        steps in prop::collection::vec(
            (features(4), prop::collection::vec(ids(), 0..3), prop::option::of(view()), prop::option::of(ids()), any::<bool>()),
            1..6,
        ),
    ) {
        let mut model = initial;
        let mut view = first;
        let mut states = json!([]).to_string();
        let mut edited = open(&model, view);
        draw(&mut edited);
        let last = steps.len() - 1;
        for (i, (upsert, remove, next_view, selected, check)) in steps.into_iter().enumerate() {
            edited.update_geojson("s", &upsert, &remove).unwrap();
            apply(&mut model, &upsert, &remove);
            if let Some(next) = next_view {
                view = next;
                edited.set_view(view);
            }
            if let Some(id) = selected {
                states = json!([{"source": "s", "id": id, "state": {"s": true}}]).to_string();
                edited.set_feature_states_json(Some(&states)).unwrap();
            }
            // Batch intermediate edits, but always compare the final state.
            if check || i == last {
                let mut fresh = open(&model, view);
                fresh.set_feature_states_json(Some(&states)).unwrap();
                let (actual, expected) = (draw(&mut edited), draw(&mut fresh));
                prop_assert!(actual.0 == expected.0, "pixels differ from a new source: {}", json!(model));
                prop_assert_eq!(actual.1, expected.1);
            }
        }
    }

    #[test]
    fn rejected_geojson_edits_change_nothing(
        initial in features(6),
        view in view(),
        mut upsert in features(4),
        remove in prop::collection::vec(ids(), 0..3),
        broken in prop::sample::select(vec![
            json!({"type": "Feature", "properties": {}, "geometry": null}),
            json!({"type": "Feature", "id": 0.5, "properties": {}, "geometry": null}),
            json!({"type": "Feature", "id": 9, "properties": {}, "geometry": {"type": "Point", "coordinates": ["x"]}}),
            json!({"type": "Point", "coordinates": [0, 0]}),
        ]),
        at in any::<prop::sample::Index>(),
    ) {
        let mut edited = open(&initial, view);
        let before = draw(&mut edited);
        upsert.insert(at.index(upsert.len() + 1), broken);
        prop_assert!(edited.update_geojson("s", &upsert, &remove).is_err());
        prop_assert!(draw(&mut edited) == before, "a rejected edit changed the output");
    }
}
