#![cfg(feature = "gpu-prototype")]
use ml2d_edit::{BeginError, Drag, Vertex, VertexStore};
use ml2drender::{FeatureIndex, Renderer, View, reproject::ProjectedView};
use serde_json::{Value, json};

const CRS: &str = include_str!("../../epsg/data/6677.json");
const SOURCE: &str = "lots";
const M: [f64; 2] = [-6032.123456789, -35230.987654321];
const TARGET: [f64; 2] = [M[0] + 4.125, M[1] + 2.75];

fn linked() -> Vec<Vertex> {
    vec![Vertex { id: "1".into(), path: 0, vertex: 0 }, Vertex { id: "east".into(), path: 0, vertex: 1 }]
}

fn parcels(m: [f64; 2]) -> Value {
    let [x, y] = M;
    let bottom = [x, y - 10.];
    let top = [x, y + 10.];
    let ring = |id: Value, ring: [[f64; 2]; 6]| {
        json!({
            "type":"Feature", "id":id, "properties":{"owner":id},
            "geometry":{"type":"Polygon","coordinates":[ring]}
        })
    };
    json!([
        ring(json!(1), [m, top, [x - 10., y + 10.], [x - 10., y - 10.], bottom, m]),
        ring(json!("east"), [bottom, m, top, [x + 10., y + 10.], [x + 10., y - 10.], bottom])
    ])
}

fn start(m: [f64; 2]) -> (Renderer, u32) {
    let style = json!({"version":8,"sources":{"lots":{"type":"geojson",
        "data":{"type":"FeatureCollection","features":[]}}},
        "layers":[{"type":"fill","source":"lots","id":"areas"},{"type":"line","source":"lots","id":"edges"}]});
    let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
    r.enable_feature_queries();
    let revision = r.set_gpu_batch(SOURCE, CRS, &parcels(m)).unwrap();
    let [x, y] = M;
    r.set_projected_view(&ProjectedView {
        projjson: CRS.into(),
        bbox: [x - 16., y - 16., x + 16., y + 16.],
        width: 512,
        height: 512,
        bearing: 0.,
        pixel_ratio: 1.,
        tiled: false,
        margin: 0,
    })
    .unwrap();
    (r, revision)
}

fn draw(r: &mut Renderer) -> Box<FeatureIndex> {
    r.gpu_frame().unwrap();
    r.take_feature_index().unwrap()
}

fn hits(index: &FeatureIndex) -> Value {
    serde_json::from_str(&index.query_json(r#"{"bounds":[0,0,512,512]}"#).unwrap()).unwrap()
}

#[test]
fn shared_corner_preserves_presented_hits_and_undo_is_one_change() {
    let (mut r, rev) = start(M);
    let displayed = draw(&mut r);
    let original = hits(&displayed);
    assert_eq!(original.as_array().unwrap().len(), 4);
    let mut drag = Drag::begin(&r, SOURCE, rev, linked()).unwrap();
    assert_eq!(drag.preview(&mut r, M).unwrap(), rev);
    drag.preview(&mut r, [M[0] + 1., M[1]]).unwrap();
    let moved = drag.preview(&mut r, TARGET).unwrap();
    for v in linked() {
        assert_eq!(r.position(SOURCE, moved, &v).unwrap(), TARGET);
    }
    let expected = hits(&draw(&mut start(TARGET).0));
    assert_ne!(expected, original);
    assert_eq!(hits(&draw(&mut r)), expected);
    assert_eq!(hits(&displayed), original);
    let (base, change) = drag.finish(&r).unwrap();
    assert_eq!(base, moved);
    let change = change.unwrap();
    assert!(change.undo(&mut r, rev).is_err());
    let undone = change.undo(&mut r, base).unwrap();
    assert_eq!(hits(&draw(&mut r)), original);
    let redone = change.redo(&mut r, undone).unwrap();
    assert_eq!(hits(&draw(&mut r)), expected);
    let mut drag = Drag::begin(&r, SOURCE, redone, linked()).unwrap();
    drag.preview(&mut r, M).unwrap();
    drag.cancel(&mut r).unwrap();
    assert_eq!(hits(&draw(&mut r)), expected);
}

#[test]
fn reject_partial_writes_and_stale_drags() {
    let (mut r, rev) = start(M);
    let mut selection = linked();
    selection[1].vertex = 2;
    assert!(matches!(Drag::begin(&r, SOURCE, rev, selection), Err(BeginError::DifferentPositions)));
    let mut stale = Drag::begin(&r, SOURCE, rev, linked()).unwrap();
    for bad in [("east", 0, 5), ("east", 1, 0), ("missing", 0, 0)] {
        assert!(r.set_gpu_batch_vertices(SOURCE, rev, [("1", 0, 0), bad], TARGET).is_err());
    }
    assert!(stale.preview(&mut r, [f64::NAN, 0.]).is_err());
    for v in linked() {
        assert_eq!(r.position(SOURCE, rev, &v).unwrap(), M);
    }
    let pending = Drag::begin(&r, SOURCE, rev, linked()).unwrap();
    let changed = r.set_gpu_batch(SOURCE, CRS, &parcels(TARGET)).unwrap();
    assert!(pending.finish(&r).is_err());
    assert!(stale.preview(&mut r, M).is_err());
    assert!(stale.cancel(&mut r).is_err());
    for v in linked() {
        assert_eq!(r.position(SOURCE, changed, &v).unwrap(), TARGET);
    }
}
