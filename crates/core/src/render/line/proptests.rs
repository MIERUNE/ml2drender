//! Moving a line must move both the stroke and its local query hits.

use super::{LineBucket, LineGeom};
use crate::{
    Renderer, View, frame_bench::FramePath, projection::test_crs, proptests::cases, reproject::ProjectedView, tile,
};
use proptest::prelude::*;
use serde_json::{Value as J, json};

const SIZE: u32 = 128;

fn line(id: usize, [x, y]: [f64; 2]) -> J {
    json!({"type":"Feature", "id":id, "properties":{}, "geometry":{
        "type":"LineString", "coordinates":[[x - 5., y], [x + 5., y]]
    }})
}

#[derive(Debug, Clone, Copy)]
struct Scene {
    bearing: f64,
    ratio: f64,
    width: f64,
    projected: bool,
}

impl Scene {
    fn open(self, moving: &J, padding: usize) -> Renderer {
        // Put the moving line after a visible feature, so its vertex range starts above zero.
        let mut features = vec![line(0, [0., 24.]), moving.clone()];
        features.extend((0..padding).map(|i| line(i + 2, [100., 0.])));
        let style = json!({
            "version":8,
            "sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":features}}},
            "layers":[{"id":"l","type":"line","source":"s","paint":{"line-width":self.width}}]
        });
        let view = View {
            center: [0., 0.],
            zoom: 0.,
            bearing: self.bearing,
            pixel_ratio: self.ratio,
            width: SIZE,
            height: SIZE,
            tiled: false,
            margin: 0,
        };
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        if self.projected {
            r.set_projected_view(&ProjectedView {
                projjson: test_crs::geographic(),
                bbox: [-45., -45., 45., 45.],
                width: view.width,
                height: view.height,
                pixel_ratio: view.pixel_ratio,
                bearing: view.bearing,
                tiled: false,
                margin: 0,
            })
            .unwrap();
        }
        r.enable_feature_queries();
        r
    }

    fn point(self, r: &Renderer, [x, y]: [f64; 2]) -> [f64; 2] {
        if let Some(warp) = r.active_warp() {
            warp.world_to_screen([tile::mercator_x(x), tile::mercator_y(y)]).map(|p| p / self.ratio)
        } else {
            r.screen_camera().unwrap().project([x, y]).unwrap()
        }
    }
}

fn packed(r: &Renderer) -> bool {
    let buckets = r.sources["s"].buckets().unwrap().borrow();
    let tile = buckets.values().next().unwrap().borrow();
    let bucket = tile.values().find_map(|b| b.downcast_ref::<LineBucket>()).unwrap();
    let geom = bucket.geom.borrow();
    let LineGeom::Raw(raw) = &*geom else { panic!("expected a thin line") };
    raw.points.is_packed()
}

fn compare(scene: Scene, moves: &[[f64; 2]]) -> Result<(), TestCaseError> {
    // Extra offscreen lines on the same z0 tile trigger coordinate packing in projected
    // views or the >256-row in-place edit path in Mercator. The fresh source needs neither.
    let padding = if scene.projected { 18 } else { 256 };
    let mut prev = [0., -10.];
    let mut edited = scene.open(&line(1, prev), padding);
    edited.render().unwrap();
    for (step, &[x, y]) in moves.iter().enumerate() {
        let next = line(1, [x, y]);
        let mut fresh = scene.open(&next, 0);
        edited.update_geojson("s", &[next], &[]).unwrap();
        let actual = edited.render().unwrap();
        let expected = fresh.render().unwrap();
        prop_assert!(actual == expected, "pixels differ at step {step}");
        if scene.projected {
            prop_assert!(packed(&edited));
            prop_assert!(!packed(&fresh));
        } else if step > 0 {
            // The first edit starts retaining pixels and tracking row ordinals.
            prop_assert_eq!(edited.probe.path.get(), FramePath::Repaint);
            let layers = edited.kept.retained().unwrap().query_layers.as_ref().unwrap();
            prop_assert!(layers[0].as_ref().unwrap().delta_base_ptr().is_some());
        }
        let mut a = edited.take_feature_index().unwrap();
        let mut b = fresh.take_feature_index().unwrap();
        if scene.projected {
            a.set_test_viewport([SIZE as f64; 2]);
            b.set_test_viewport([SIZE as f64; 2]);
        }
        for (pos, hit) in [(prev, false), ([x, y], true), ([0., 24.], true)] {
            let [u, v] = scene.point(&fresh, pos);
            let [col, row] = [u, v].map(|p| (p * scene.ratio) as usize);
            let stride = (SIZE as f64 * scene.ratio) as usize;
            let alpha = actual[(row * stride + col) * 4 + 3];
            prop_assert_eq!(alpha > 0, hit, "step {}, pixel ({}, {})", step, col, row);
            for d in [0., 2.] {
                let request = json!({"bounds":[u-d,v-d,u+d,v+d]}).to_string();
                let hits = a.query_json(&request).unwrap();
                prop_assert_eq!(hits != "[]", hit, "step {}, bounds {}", step, request);
                prop_assert_eq!(hits, b.query_json(&request).unwrap(), "step {}, bounds {}", step, request);
            }
        }
        prev = [x, y];
    }
    Ok(())
}

proptest! {
    #![proptest_config(cases(12))]
    #[test]
    fn edited_line_pixels_and_local_hits_match_fresh(
        bearing in -180.0..180.0f64,
        ratio in prop::sample::select(vec![1., 1.5, 2.]),
        width in 1.0..4.0f64,
        positions in prop::collection::vec((-12.0..12.0f64, 5.0..14.0f64), 2..5),
    ) {
        // Alternate sides to keep the old and new query boxes disjoint.
        let moves: Vec<_> = positions.into_iter().enumerate()
            .map(|(i, (x, y))| [x, if i % 2 == 0 { y } else { -y }])
            .collect();
        for projected in [false, true] {
            compare(Scene { bearing, ratio, width, projected }, &moves)?;
        }
    }
}
