//! Edited features replace their old geometry in fill and line buckets, and match a new renderer.

use crate::{Renderer, View, cache_profile::WORK, render::BucketKey};
use serde_json::{Value as J, json};
use std::rc::Rc;

fn square(x: f64, y: f64, s: f64) -> J {
    json!([[x, y], [x + s, y], [x + s, y + s], [x, y + s], [x, y]])
}

fn feature(id: usize, rings: J) -> J {
    json!({"type":"Feature","id":id,"properties":{"k":id % 3,"keep":true},
        "geometry":{"type":"Polygon","coordinates":rings}})
}

/// Overlapping parcels, so that the drawing order shows, and small ones in the middle that give
/// every tile there enough features to be patched.
fn parcels() -> Vec<J> {
    let large = |i| square(-40. + (i % 6) as f64 * 12., -40. + (i / 6) as f64 * 14., 16.);
    let small = |i| square((i % 20) as f64 * 0.3 - 3.5, (i / 20) as f64 * 0.3 - 3., 1.);
    (0..330).map(|i| feature(i, json!([if i < 30 { large(i) } else { small(i - 30) }]))).collect()
}

fn style(features: &[J], doc: &J) -> String {
    let mut doc = doc.clone();
    doc["version"] = json!(8);
    doc["sources"] = json!({"s":{"type":"geojson","data":{"type":"FeatureCollection","features":features}}});
    doc.to_string()
}

fn doc() -> J {
    json!({"layers":[{"id":"a","type":"fill","source":"s","filter":["get","keep"],"paint":{"fill-opacity":0.7,
        "fill-outline-color":"black","fill-color":["match",["get","k"],0,"red",1,"lime","blue"]}},
        {"id":"b","type":"fill","source":"s","filter":["get","keep"],
            "paint":{"fill-color":"yellow","fill-opacity":0.2,"fill-translate":[3,3]}}]})
}

fn view() -> View {
    View { tiled: false, ..View::tile(0, 0, 0, 256) }
}

fn open(features: &[J], doc: &J, view: View) -> Renderer {
    let mut r = Renderer::new(&style(features, doc), view).unwrap();
    r.enable_feature_queries();
    r
}

/// The pixels, and every feature that a grid of points hits, in order.
fn draw(r: &mut Renderer) -> (Vec<u8>, Vec<Vec<J>>) {
    let pixels = r.render().unwrap();
    let index = r.take_feature_index().unwrap();
    let hits = (0..256)
        .step_by(16)
        .flat_map(|x| (0..256).step_by(16).map(move |y| [x, y]))
        .map(|[x, y]| index.query_json(&json!({"bounds":[x, y, x + 1, y + 1]}).to_string()).unwrap())
        .map(|hits| crate::query::hits_without_index(&hits))
        .collect();
    (pixels, hits)
}

struct Editor {
    features: Vec<J>,
    doc: J,
    view: View,
    r: Renderer,
}

impl Editor {
    fn new(doc: J, view: View) -> Self {
        let features = parcels();
        let mut r = open(&features, &doc, view);
        // Tiles record where their features come from once a source has been edited.
        r.update_geojson("s", &features[..1], &[]).unwrap();
        draw(&mut r);
        Self { features, doc, view, r }
    }

    /// Edit features, compare with a new renderer, and return the buckets built and patched.
    #[track_caller]
    fn edit(&mut self, edited: &[J]) -> (usize, usize) {
        self.update(edited);
        self.check()
    }

    fn update(&mut self, edited: &[J]) {
        self.r.update_geojson("s", edited, &[]).unwrap();
        for f in edited {
            match self.features.iter_mut().find(|old| old["id"] == f["id"]) {
                Some(old) => *old = f.clone(),
                None => self.features.push(f.clone()),
            }
        }
    }

    #[track_caller]
    fn remove(&mut self, ids: &[usize]) -> (usize, usize) {
        let gone: Vec<J> = ids.iter().map(|&id| json!(id)).collect();
        self.r.update_geojson("s", &[], &gone).unwrap();
        self.features.retain(|f| !gone.contains(&f["id"]));
        self.check()
    }

    #[track_caller]
    fn check(&mut self) -> (usize, usize) {
        WORK.take();
        let actual = draw(&mut self.r);
        let work = WORK.take();
        let expected = draw(&mut open(&self.features, &self.doc, self.view));
        assert!(actual.0 == expected.0, "pixels differ from a new renderer");
        assert_eq!(actual.1, expected.1);
        (work.builds, work.patches)
    }
}

#[test]
fn an_edited_parcel_is_replaced_in_its_bucket() {
    let mut e = Editor::new(doc(), view());
    let original = e.features[8].clone();
    let before = draw(&mut e.r).0;
    // One vertex moves, across other parcels.
    let moved = feature(8, json!([[[-16, -26], [30, -30], [0, -10], [-16, -10], [-16, -26]]]));
    assert_eq!(e.edit(std::slice::from_ref(&moved)), (0, 1));
    assert!(draw(&mut e.r).0 != before);
    // More vertices than before, a hole, and fewer vertices.
    let ring: Vec<_> = (0..=40).map(|i| f64::from(i % 40) * std::f64::consts::TAU / 40.).collect();
    let circle: Vec<_> = ring.iter().map(|a| json!([20. * a.cos(), 20. * a.sin()])).collect();
    assert_eq!(e.edit(&[feature(8, json!([circle.clone()]))]), (0, 1));
    assert_eq!(e.edit(&[feature(8, json!([circle, square(-8., -8., 16.)]))]), (0, 1));
    assert_eq!(e.edit(&[feature(8, json!([[[0, 0], [30, 0], [0, 30], [0, 0]]]))]), (0, 1));
    // Paint reads the new properties.
    let mut recolored = moved;
    recolored["properties"]["k"] = json!(1);
    assert_eq!(e.edit(&[recolored]), (0, 1));
    // Undo gives the first image again.
    assert_eq!(e.edit(&[original]), (0, 1));
    assert!(draw(&mut e.r).0 == before);
}

#[test]
fn edits_between_two_frames_are_replaced_together() {
    let mut e = Editor::new(doc(), view());
    for i in [3, 20, 3, 11] {
        e.update(&[feature(i, json!([square(i as f64, -30., 25.)]))]);
    }
    assert_eq!(e.check(), (0, 1));
    assert_eq!(e.check(), (0, 0));
}

#[test]
fn changed_membership_and_fewer_parts_keep_the_bucket() {
    let mut e = Editor::new(doc(), view());
    let mut hidden = e.features[8].clone();
    hidden["properties"]["keep"] = json!(false);
    assert_eq!(e.edit(&[hidden.clone()]), (0, 1));
    // It stays out, whatever its shape.
    hidden["geometry"]["coordinates"] = json!([square(0., 0., 30.)]);
    assert_eq!(e.edit(&[hidden.clone()]), (0, 1));
    hidden["properties"]["keep"] = json!(true);
    assert_eq!(e.edit(&[hidden]), (0, 1));
    let mut parts = e.features[8].clone();
    parts["geometry"] = json!({"type":"MultiPolygon","coordinates":[[square(-60., 0., 9.)], [square(50., 0., 9.)]]});
    // Its second polygon has to come before those of the next feature.
    assert_eq!(e.edit(&[parts.clone()]), (1, 0));
    parts["geometry"]["coordinates"][0] = json!([square(-70., 10., 15.)]);
    assert_eq!(e.edit(&[parts.clone()]), (0, 1));
    assert_eq!(e.edit(&[feature(8, json!([square(0., 0., 9.)]))]), (0, 1));
    assert_eq!(e.edit(&[parts]), (0, 1));
}

#[test]
fn added_and_removed_features_keep_the_buckets() {
    let [thin, wide, dashed] = line_docs();
    let mut fills = doc();
    fills["layers"].as_array_mut().unwrap().push(thin["layers"][0].clone());
    let mut constant = doc();
    constant["layers"][0]["paint"]["fill-color"] = json!("red");
    for (doc, buckets) in [(fills, 2), (constant, 1), (wide, 1), (dashed, 1)] {
        let mut e = Editor::new(doc, view());
        let original = e.features.clone();
        let first = draw(&mut e.r).0;
        // On top of the others, also with several polygons.
        let mut parts = feature(501, json!([]));
        parts["geometry"] =
            json!({"type":"MultiPolygon","coordinates":[[square(-30., 5., 9.)], [square(20., -9., 12.)]]});
        assert_eq!(e.edit(&[feature(500, json!([square(-9., -9., 30.)])), parts.clone()]), (0, buckets));
        assert!(draw(&mut e.r).0 != first);
        // The last one can still get more.
        parts["geometry"]["coordinates"].as_array_mut().unwrap().push(json!([square(0., 20., 15.)]));
        assert_eq!(e.edit(&[parts]), (0, buckets));
        assert_eq!(e.remove(&[8, 500, 17]), (0, buckets));
        // One that comes and goes between two frames.
        e.update(&[feature(502, json!([square(-9., -9., 30.)]))]);
        assert_eq!(e.remove(&[502]), (0, buckets));
        // Put back, they come last.
        assert_eq!(e.edit(&[original[8].clone(), original[17].clone()]), (0, buckets));
        assert_eq!(e.remove(&[501, 8, 17]), (0, buckets));
        // Too many gaps are closed.
        let many: Vec<usize> = (40..320).collect();
        assert_eq!(e.remove(&many), (buckets, 0));
        e.edit(&original[40..320]);
    }
}

#[test]
fn many_moved_parcels_keep_the_bucket() {
    let mut e = Editor::new(doc(), view());
    for d in [1., 2., 3.] {
        let moved: Vec<J> =
            (30..230).map(|i| feature(i, json!([square((i % 20) as f64 + d, (i / 20) as f64, 2.)]))).collect();
        assert_eq!(e.edit(&moved), (0, 1));
    }
}

#[test]
fn sorted_and_projected_fills_are_rebuilt() {
    let edited = [feature(8, json!([square(0., 0., 30.)]))];
    let mut sorted = doc();
    for layer in sorted["layers"].as_array_mut().unwrap() {
        layer["layout"] = json!({"fill-sort-key":["get","k"]});
    }
    assert_eq!(Editor::new(sorted, view()).edit(&edited), (1, 0));
    let mut globe = doc();
    globe["projection"] = json!({"type":"globe"});
    let built = Editor::new(globe, View { center: [0., 0.], zoom: 1., ..view() }).edit(&edited);
    assert!(built.0 > 0 && built.1 == 0);
}

#[test]
fn rounded_and_plain_fills_patch_the_same_feature_with_their_own_geometry() {
    let mut rounded = doc();
    rounded["layers"][0]["paint"]["fill-rounded-corner-distance"] = json!(200_000);
    let mut editor = Editor::new(rounded, view());
    for size in [30., 18., 40.] {
        let edited = feature(8, json!([square(0., 0., size), square(5., 5., 10.)]));
        assert_eq!(editor.edit(&[edited]), (0, 2));
    }
}

#[test]
fn parcels_that_cross_tiles_are_replaced_in_each() {
    let view = View { center: [0., 0.], zoom: 1.5, ..view() };
    let mut e = Editor::new(doc(), view);
    let across = |s: f64| [feature(14, json!([square(-s / 2., -s / 2., s)]))];
    e.edit(&across(20.));
    assert_eq!(e.edit(&across(26.)), (0, 4));
    // It leaves three of the tiles, whose features then have other positions.
    e.edit(&[feature(14, json!([square(20., 20., 10.)]))]);
    e.edit(&across(20.));
}

#[test]
fn a_hit_test_before_the_next_frame_sees_the_frame_on_the_screen() {
    let mut e = Editor::new(doc(), view());
    e.r.render().unwrap();
    let index = e.r.take_feature_index().unwrap();
    let all = r#"{"bounds":[0,0,256,256]}"#;
    let shown = index.query_json(all).unwrap();
    e.update(&[feature(8, json!([square(100., 50., 20.)]))]);
    assert_eq!(index.query_json(all).unwrap(), shown);
    e.check();
    assert_eq!(index.query_json(all).unwrap(), shown);
}

#[test]
fn a_long_drag_keeps_the_bucket_small() {
    let mut e = Editor::new(doc(), view());
    let bytes = |r: &Renderer| -> usize {
        let buckets = r.sources["s"].buckets().unwrap().borrow();
        let tile: Vec<Rc<_>> = buckets.values().cloned().collect();
        tile.iter()
            .flat_map(|t| t.borrow().iter().map(|(k, b)| (*k, b.clone())).collect::<Vec<_>>())
            .filter(|(k, _)| matches!(k, BucketKey::Geometry { .. }))
            .map(|(_, b)| crate::render::cache_bytes(b.as_ref()))
            .sum()
    };
    let mut most = 0;
    let mut builds = 0;
    // A star that keeps changing its number of vertices, too long for the short outline test.
    for step in 0..400 {
        let n = 40 + step % 50;
        let mut ring: Vec<_> = (0..n)
            .map(|i| {
                let (a, d) = (i as f64 * std::f64::consts::TAU / n as f64, if i % 2 == 0 { 30. } else { 15. });
                json!([d * a.cos(), d * a.sin()])
            })
            .collect();
        ring.push(ring[0].clone());
        e.update(&[feature(8, json!([ring]))]);
        WORK.take();
        e.r.render().unwrap();
        builds += WORK.take().builds;
        most = most.max(bytes(&e.r));
    }
    assert_eq!(e.check().0, 0);
    assert!(builds < 10, "{builds} builds");
    assert!(most < 400_000, "{most} bytes");
}

#[test]
fn a_small_neighbor_does_not_rebuild_a_large_tile() {
    // Only the northeastern tile has enough features to be patched. The first one lies in all four.
    let grid = |i: usize| square(5. + (i % 20) as f64 * 3., 5. + (i / 20) as f64 * 3., 2.);
    let mut features: Vec<J> = (0..300).map(|i| feature(i, json!([grid(i)]))).collect();
    features[0] = feature(0, json!([square(-20., -20., 40.)]));
    let view = View { center: [0., 0.], zoom: 1., width: 256, height: 256, tiled: false, ..view() };
    let mut r = open(&features, &doc(), view);
    r.update_geojson("s", &features[..1], &[]).unwrap();
    draw(&mut r);
    for size in [30., 44., 36., 50.] {
        features[0] = feature(0, json!([square(-20., -20., size)]));
        r.update_geojson("s", &features[..1], &[]).unwrap();
        WORK.take();
        let drawn = draw(&mut r);
        assert_eq!(WORK.take().patches, 1);
        assert!(drawn == draw(&mut open(&features, &doc(), view)));
    }
}

/// Lines of the same features: thin ones from their source points, and wide ones from triangles.
fn line_docs() -> [J; 3] {
    let doc = |layout: J, paint: J| {
        json!({"layers":[{"id":"l","type":"line","source":"s","filter":["get","keep"],
        "layout":layout,"paint":paint}]})
    };
    let color = json!(["match", ["get", "k"], 0, "red", 1, "lime", "blue"]);
    [
        doc(json!({}), json!({"line-color":color,"line-opacity":0.6})),
        doc(
            json!({"line-join":"round"}),
            json!({"line-color":color,"line-opacity":0.6,"line-width":9,"line-offset":2}),
        ),
        doc(
            json!({"line-join":["match",["get","k"],0,"round","miter"],"line-cap":"round"}),
            json!({"line-color":color,"line-width":["+",2,["*",3,["get","k"]]],"line-dasharray":[2, 1]}),
        ),
    ]
}

#[test]
fn an_edited_line_is_replaced_in_its_bucket() {
    let shape = |ty: &str, coordinates: J| json!({"type":"Feature","id":8,"properties":{"k":2,"keep":true},"geometry":{"type":ty,"coordinates":coordinates}});
    for doc in line_docs() {
        let mut e = Editor::new(doc, view());
        let original = e.features[8].clone();
        let before = draw(&mut e.r).0;
        let zigzag: Vec<_> = (0..40).map(|i| [f64::from(i) * 2. - 40., f64::from(i % 2) * 30.]).collect();
        for edited in [
            shape("Polygon", json!([[[-16, -26], [30, -30], [0, -10], [-16, -10], [-16, -26]]])),
            shape("Polygon", json!([square(-20., -20., 40.), square(-8., -8., 16.)])),
            shape("LineString", json!(zigzag)),
            shape("MultiLineString", json!([[[0, 0], [30, 0], [0, 30]], [[-30, 5], [-5, 30]], [[7, 7], [9, 40]]])),
            shape("LineString", json!([[0, 0], [30, 9]])),
            original,
        ] {
            assert_eq!(e.edit(&[edited]), (0, 1));
        }
        assert!(draw(&mut e.r).0 == before);
        // Several between two frames, and one that leaves the layer.
        e.update(&[feature(3, json!([square(3., -30., 25.)]))]);
        e.update(&[feature(20, json!([square(9., -30., 25.)]))]);
        assert_eq!(e.check(), (0, 1));
        let mut hidden = e.features[8].clone();
        hidden["properties"]["keep"] = json!(false);
        assert_eq!(e.edit(&[hidden.clone()]), (0, 1));
        assert_eq!(e.edit(&[shape("Point", json!([1, 1]))]), (0, 1));
        hidden["properties"]["keep"] = json!(true);
        assert_eq!(e.edit(&[hidden]), (0, 1));
    }
}

#[test]
fn lines_and_fills_of_an_edited_parcel_are_replaced_in_each_tile() {
    let [lines, ..] = line_docs();
    let mut both = doc();
    both["layers"].as_array_mut().unwrap().push(lines["layers"][0].clone());
    let mut e = Editor::new(both, View { center: [0., 0.], zoom: 1.5, ..view() });
    let across = |s: f64| [feature(14, json!([square(-s / 2., -s / 2., s)]))];
    e.edit(&across(20.));
    assert_eq!(e.edit(&across(26.)), (0, 8));
    e.edit(&[feature(14, json!([square(20., 20., 10.)]))]);
    e.edit(&across(20.));
}
