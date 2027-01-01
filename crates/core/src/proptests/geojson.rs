use super::cases;
use crate::expression::{Object, Value};
use crate::geojson::{GeoJsonIndex, Options as GeoJsonOptions};
use crate::supercluster::{ClusterIndex, Options as ClusterOptions, Point as ClusterPoint};
use proptest::prelude::*;
use serde_json::json;
use std::sync::Arc;

pub(super) fn index(data: &serde_json::Value) -> GeoJsonIndex {
    GeoJsonIndex::new(
        data,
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
        },
    )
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
}
