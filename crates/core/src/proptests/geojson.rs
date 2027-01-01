use super::cases;
use crate::expression::{Object, Value};
use crate::geojson::{GeoJsonIndex, Options as GeoJsonOptions};
use crate::supercluster::{ClusterIndex, Options as ClusterOptions, Point as ClusterPoint};
use proptest::prelude::*;
use serde_json::json;
use std::sync::Arc;

fn options() -> GeoJsonOptions {
    GeoJsonOptions {
        maxzoom: 8,
        buffer: 128.0,
        tolerance: 3.0,
        generate_id: false,
        promote_id: None,
        layer_promote_id: None,
        line_metrics: false,
        height_mode: Default::default(),
        cluster: None,
        identity: false,
    }
}

fn cluster_options() -> ClusterOptions {
    ClusterOptions {
        max_zoom: 8,
        min_points: 2,
        radius: 400.0,
        extent: 4096.0,
        generate_id: false,
        identity: false,
        promote_id: None,
        properties: Arc::from([]),
    }
}

pub(super) fn index(data: &serde_json::Value) -> GeoJsonIndex {
    GeoJsonIndex::new(data, options())
}

/// Positions on, next to and beyond the edges of the identity square are as likely as others.
fn bounds() -> impl Strategy<Value = f64> {
    prop_oneof![4 => -90.0f64..90.0, 2 => Just(-90.0), 2 => Just(90.0), 1 => -120.0f64..120.0]
}

proptest! {
    #![proptest_config(cases(128))]

    #[test]
    fn geojson_and_supercluster_never_panic_on_random_features(
        coords in prop::collection::vec((-180.0f64..180.0, -85.0f64..85.0), 1..24),
        z in 0u8..=8,
    ) {
        let features: Vec<_> = coords
            .iter()
            .enumerate()
            .map(|(i, &(lng, lat))| {
                json!({
                    "type": "Feature",
                    "id": i,
                    "properties": {"v": i},
                    "geometry": {"type": "Point", "coordinates": [lng, lat]}
                })
            })
            .collect();
        let fc = json!({"type": "FeatureCollection", "features": features});
        let idx = index(&fc);
        let n = 1u32 << z;
        let _ = idx.tile(z, 0, 0);
        let _ = idx.tile(z, n - 1, n - 1);

        let cluster_pts: Vec<_> = coords
            .iter()
            .enumerate()
            .map(|(i, &(lng, lat))| ClusterPoint {
                xy: [crate::tile::mercator_x(lng), crate::tile::mercator_y(lat)],
                id: Some(Value::Number(i as f64)),
                props: Arc::new(Object::default()),
            })
            .collect();
        let clusters = ClusterIndex::new(
            cluster_pts,
            ClusterOptions {
                max_zoom: 8,
                min_points: 2,
                radius: 40.0,
                extent: 512.0,
                generate_id: false,
                identity: false,
                promote_id: None,
                properties: std::sync::Arc::from([]),
            },
        );
        let _ = clusters.tile(z, 0, 0);
        let _ = clusters.tile(z, n - 1, n - 1);
    }

    /// The identity square has no neighbors. Every point in it belongs to one tile, and nothing comes in from outside
    /// or from the opposite edge. Mercator repeats.
    #[test]
    fn clusters_stay_in_their_world(
        positions in prop::collection::vec([bounds(), bounds()], 1..24),
        z in 0u8..4,
        identity in any::<bool>(),
    ) {
        let data = json!({"type": "MultiPoint", "coordinates": positions});
        let mut options = options();
        options.identity = identity;
        options.cluster = Some(ClusterOptions { identity, ..cluster_options() });
        let index = GeoJsonIndex::new(&data, options);
        let n = 1u32 << z;
        let edge = |i: u32, v: i32| (0..4096).contains(&v) || i + 1 == n && v == 4096;
        let mut count = 0.0;
        for (x, y) in (0..n).flat_map(|x| (0..n).map(move |y| (x, y))) {
            for f in index.tile(z, x, y).features {
                let [px, py] = f.geometry.points()[0];
                if identity {
                    let world = |i: u32, v: i32| i64::from(i) * 4096 + i64::from(v);
                    let all = 0..=i64::from(n) * 4096;
                    prop_assert!(all.contains(&world(x, px)) && all.contains(&world(y, py)), "{z}/{x}/{y}: {px},{py}");
                }
                if edge(x, px) && edge(y, py) {
                    count += f.properties.get("point_count").and_then(|v| v.as_f64()).unwrap_or(1.0);
                }
            }
        }
        if identity {
            let inside = |p: &&[f64; 2]| p.iter().all(|v| v.abs() <= 90.0);
            prop_assert_eq!(count, positions.iter().filter(inside).count() as f64);
        }
    }
}
