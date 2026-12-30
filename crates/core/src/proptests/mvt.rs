use super::cases;
use crate::expression::{Object, Properties, Value};
use crate::mvt::{self, Feature, FeatureId, GeomType, Geometry, Layer};
use crate::tile::TileId;
use proptest::prelude::*;
use std::sync::Arc;

proptest! {
    #![proptest_config(cases(128))]

    #[test]
    fn mvt_decode_never_panics_on_arbitrary_bytes(data in prop::collection::vec(any::<u8>(), 0..512)) {
        let _ = mvt::decode(&data, |_| true);
    }

    #[test]
    fn mvt_encode_decode_roundtrip_preserves_features(
        pts in prop::collection::vec([-4096i32..8192, -4096i32..8192], 1..6),
        line in prop::collection::vec([-4096i32..8192, -4096i32..8192], 2..8),
        x0 in 0i32..2000,
        y0 in 0i32..2000,
        w in 10i32..1000,
        h in 10i32..1000,
        id in 0u64..1_000_000,
        sval in "[a-z0-9_]{0,16}",
        nval in -10_000i32..10_000,
        bval in any::<bool>(),
    ) {
        let mut props = Object::default();
        props.insert("s".into(), Value::String(sval.clone().into()));
        props.insert("n".into(), Value::Number(nval as f64));
        props.insert("b".into(), Value::Bool(bval));
        let props = Properties::Object(Arc::new(props));

        // Deduplicate consecutive identical points in `line` because MVT drops zero-length steps.
        let mut clean_line = Vec::with_capacity(line.len());
        for p in line {
            if clean_line.last() != Some(&p) {
                clean_line.push(p);
            }
        }
        let has_line = clean_line.len() >= 2;

        let mut features = vec![
            Feature {
                id: Some(FeatureId::Mvt(id)),
                ty: GeomType::Point,
                properties: props.clone(),
                geometry: Geometry::from_paths(pts.iter().map(|&p| vec![p]).collect()),
            },
            Feature {
                id: Some(FeatureId::Mvt(id + 1)),
                ty: GeomType::Polygon,
                properties: props.clone(),
                geometry: Geometry::from_paths(vec![vec![
                    [x0, y0],
                    [x0 + w, y0],
                    [x0 + w, y0 + h],
                    [x0, y0 + h],
                    [x0, y0],
                ]]),
            },
        ];
        if has_line {
            features.push(Feature {
                id: Some(FeatureId::Mvt(id + 2)),
                ty: GeomType::LineString,
                properties: props,
                geometry: Geometry::from_paths(vec![clean_line.clone()]),
            });
        }
        let expected_count = features.len();
        let layer = Layer { name: "test".into(), extent: 4096, features };
        let encoded = mvt::encode(&[layer]);
        let decoded = mvt::decode(&encoded, |_| true).expect("encoded MVT must decode");
        prop_assert_eq!(decoded.len(), 1);
        let l = &decoded[0];
        prop_assert_eq!((l.name.as_str(), l.extent, l.features.len()), ("test", 4096, expected_count));
        prop_assert_eq!(l.features[0].geometry.to_vec(), pts.iter().map(|&p| vec![p]).collect::<Vec<_>>());
        prop_assert!(matches!(l.features[0].id, Some(FeatureId::Mvt(v)) if v == id));
        prop_assert!(matches!(l.features[0].properties.get("s").map(|v| v.to_value()), Some(Value::String(s)) if *s == sval));
        prop_assert!(matches!(l.features[0].properties.get("n").map(|v| v.to_value()), Some(Value::Number(v)) if v == nval as f64));
        prop_assert!(matches!(l.features[0].properties.get("b").map(|v| v.to_value()), Some(Value::Bool(v)) if v == bval));
        if has_line {
            prop_assert_eq!(l.features[2].geometry.to_vec(), vec![clean_line]);
        }
    }

    #[test]
    fn mvt_overzoom_slice_maps_interior_points_exactly(
        dz in 1u8..=4,
        cx_off in 0u32..16,
        cy_off in 0u32..16,
        local_x in 64i32..4032,
        local_y in 64i32..4032,
        extra_line in prop::collection::vec([-512i32..4608, -512i32..4608], 2..8),
    ) {
        let scale = 1u32 << dz;
        let dx = cx_off % scale;
        let dy = cy_off % scale;
        let parent = TileId { z: 4, x: 5, y: 6 };
        let child = TileId { z: parent.z + dz, x: parent.x * scale + dx, y: parent.y * scale + dy };
        let extent = 4096i32;
        // Pick a parent-tile point strictly inside `child` so its scaled coordinates stay exact.
        let px = ((dx as i32) * extent + local_x) / scale as i32;
        let py = ((dy as i32) * extent + local_y) / scale as i32;
        let expected_x = px * scale as i32 - (dx as i32) * extent;
        let expected_y = py * scale as i32 - (dy as i32) * extent;

        let layer = Layer {
            name: "l".into(),
            extent: extent as u32,
            features: vec![
                Feature {
                    id: Some(FeatureId::Mvt(1)),
                    ty: GeomType::Point,
                    properties: Properties::Object(Arc::new(Object::default())),
                    geometry: Geometry::Point([px, py]),
                },
                Feature {
                    id: Some(FeatureId::Mvt(2)),
                    ty: GeomType::LineString,
                    properties: Properties::Object(Arc::new(Object::default())),
                    geometry: Geometry::from_paths(vec![extra_line]),
                },
            ],
        };
        let sliced = mvt::slice_layer(&layer, parent, child, Some(1.0));
        let pt_feat = sliced.features.iter().find(|f| f.ty == GeomType::Point).expect("interior point kept");
        let ext_scale = (sliced.extent / extent as u32) as i32;
        prop_assert_eq!(pt_feat.geometry.to_vec(), vec![vec![[expected_x * ext_scale, expected_y * ext_scale]]]);
    }
}
