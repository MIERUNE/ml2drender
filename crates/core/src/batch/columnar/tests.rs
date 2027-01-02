use super::*;
use crate::{FeatureIndex, Renderer, View, reproject::ProjectedView};
use serde_json::{Value as J, json};

const X: f64 = -7234.567;
const Y: f64 = -35421.321;

fn view(bearing: f64) -> ProjectedView {
    let projjson = include_str!("../../../../epsg/data/6677.json").to_string();
    ProjectedView {
        projjson,
        bbox: [X - 0.1, Y - 0.1, X + 0.1, Y + 0.1],
        width: 128,
        height: 128,
        pixel_ratio: 1.,
        margin: 8,
        bearing,
        tiled: false,
    }
}

fn start(v: &ProjectedView, style: J) -> Renderer {
    let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 128)).unwrap();
    r.set_projected_view(v).unwrap();
    r.enable_feature_queries();
    r
}

fn query_point(index: &FeatureIndex, x: f64, y: f64) -> Vec<J> {
    serde_json::from_str(&index.query_json(&json!({"bounds": [x, y, x + 1., y + 1.]}).to_string()).unwrap()).unwrap()
}

fn write_str(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
}

fn encode_table(buf: &mut Vec<u8>, batch: &ColumnarBatch<'_>) {
    buf.extend_from_slice(&(batch.feature_count as u32).to_le_bytes());
    let (geom_mode, geom_bytes): (u8, &[u8]) = match batch.geom_types {
        ColumnarGeomTypes::PerFeature(b) => (0, b),
        ColumnarGeomTypes::Uniform(k) => (k as u8, &[]),
    };
    buf.push(geom_mode);
    let flags = u8::from(batch.feature_offsets.is_some()) | (u8::from(batch.polygon_offsets.is_some()) << 1);
    buf.push(flags);
    let id_kind: u8 = if batch.feature_count == 0 {
        0
    } else {
        match batch.ids {
            ColumnarIds::Int64(_) => 1,
            ColumnarIds::Strings { .. } => 2,
        }
    };
    buf.push(id_kind);
    buf.push(0); // reserved
    buf.extend_from_slice(&(batch.columns.len() as u16).to_le_bytes());
    if geom_mode == 0 {
        buf.extend_from_slice(geom_bytes);
    }
    if batch.feature_count > 0 {
        if let Some(fo) = batch.feature_offsets {
            for &v in fo {
                buf.extend_from_slice(&v.to_le_bytes());
            }
        }
        if let Some(po) = batch.polygon_offsets {
            buf.extend_from_slice(&((po.len() - 1) as u32).to_le_bytes());
            for &v in po {
                buf.extend_from_slice(&v.to_le_bytes());
            }
        }
        buf.extend_from_slice(&((batch.path_offsets.len() - 1) as u32).to_le_bytes());
        for &v in batch.path_offsets {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        buf.extend_from_slice(&((batch.coords.len() / 2) as u32).to_le_bytes());
        for &c in batch.coords {
            buf.extend_from_slice(&c.to_le_bytes());
        }
        match batch.ids {
            ColumnarIds::Int64(ids) => {
                for &id in ids {
                    buf.extend_from_slice(&id.to_le_bytes());
                }
            }
            ColumnarIds::Strings { offsets, bytes } => {
                for &o in offsets {
                    buf.extend_from_slice(&o.to_le_bytes());
                }
                buf.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                buf.extend_from_slice(bytes);
            }
        }
    }
    for col in batch.columns {
        write_str(buf, col.name);
        let col_type: u8 = match col.values {
            ColumnarValues::Bool(_) => 1,
            ColumnarValues::Int64(_) => 2,
            ColumnarValues::Float64(_) => 3,
            ColumnarValues::String { .. } => 4,
        };
        buf.push(col_type);
        let cflags = u8::from(col.present.is_some()) | (u8::from(col.nulls.is_some()) << 1);
        buf.push(cflags);
        if let Some(p) = col.present {
            buf.extend_from_slice(p);
        }
        if let Some(nl) = col.nulls {
            buf.extend_from_slice(nl);
        }
        match col.values {
            ColumnarValues::Bool(bits) => buf.extend_from_slice(bits),
            ColumnarValues::Int64(vals) => {
                for &v in vals {
                    buf.extend_from_slice(&v.to_le_bytes());
                }
            }
            ColumnarValues::Float64(vals) => {
                for &v in vals {
                    buf.extend_from_slice(&v.to_le_bytes());
                }
            }
            ColumnarValues::String { offsets, bytes } => {
                if batch.feature_count > 0 {
                    for &o in offsets {
                        buf.extend_from_slice(&o.to_le_bytes());
                    }
                    buf.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                    buf.extend_from_slice(bytes);
                }
            }
        }
    }
}

fn encode_snapshot(source: &str, crs: &str, batch: &ColumnarBatch<'_>) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(MAGIC);
    buf.extend_from_slice(&[VERSION, 1, 0, 0]);
    write_str(&mut buf, source);
    write_str(&mut buf, crs);
    encode_table(&mut buf, batch);
    buf
}

fn encode_patch(source: &str, base: u32, remove: ColumnarIds<'_>, upsert: &ColumnarBatch<'_>) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(MAGIC);
    buf.extend_from_slice(&[VERSION, 2, 0, 0]);
    write_str(&mut buf, source);
    buf.extend_from_slice(&base.to_le_bytes());
    let rem_count = remove.len() as u32;
    buf.extend_from_slice(&rem_count.to_le_bytes());
    if rem_count == 0 {
        buf.push(0);
    } else {
        match remove {
            ColumnarIds::Int64(ids) => {
                buf.push(1);
                for &id in ids {
                    buf.extend_from_slice(&id.to_le_bytes());
                }
            }
            ColumnarIds::Strings { offsets, bytes } => {
                buf.push(2);
                for &o in offsets {
                    buf.extend_from_slice(&o.to_le_bytes());
                }
                buf.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                buf.extend_from_slice(bytes);
            }
        }
    }
    encode_table(&mut buf, upsert);
    buf
}

fn encode_detach(source: &str) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(MAGIC);
    buf.extend_from_slice(&[VERSION, 3, 0, 0]);
    write_str(&mut buf, source);
    buf
}

#[test]
fn columnar_distinguishes_missing_values_from_explicit_nulls_and_matches_json() {
    let v = view(0.);
    // Three squares side-by-side:
    //   row 0 (left):   `tag` is missing       -> ["has", "tag"] == false -> red
    //   row 1 (middle): `tag` is explicit null -> ["has", "tag"] == true, ["get", "tag"] == null -> green
    //   row 2 (right):  `tag` is "lot-c"       -> ["has", "tag"] == true, ["get", "tag"] == "lot-c" -> blue
    let style = json!({
        "version": 8,
        "sources": {"s": {"type": "geojson", "data": {"type": "FeatureCollection", "features": []}}},
        "layers": [
            {
                "id": "land",
                "type": "fill",
                "source": "s",
                "paint": {
                    "fill-color": [
                        "case",
                        ["!", ["has", "tag"]], "#ff0000",
                        ["==", ["get", "tag"], null], "#00ff00",
                        ["==", ["get", "tag"], "lot-c"], "#0000ff",
                        "#ffffff"
                    ]
                }
            },
            {
                "id": "edge",
                "type": "line",
                "source": "s",
                "paint": {
                    "line-color": ["case", ["get", "flag"], "#111111", "#888888"],
                    "line-width": ["coalesce", ["get", "w"], 1]
                }
            }
        ]
    });

    let sq = |cx: f64| -> [[f64; 2]; 5] {
        let r = 0.02;
        [[cx - r, Y - r], [cx + r, Y - r], [cx + r, Y + r], [cx - r, Y + r], [cx - r, Y - r]]
    };
    let c0 = sq(X - 0.05);
    let c1 = sq(X);
    let c2 = sq(X + 0.05);
    let coords: Vec<f64> = c0.iter().chain(&c1).chain(&c2).flat_map(|p| *p).collect();
    let path_offsets = [0u32, 5, 10, 15];
    let id_bytes = b"r0r1r2";
    let id_offsets = [0u32, 2, 4, 6];
    let tag_bytes = b"lot-c";
    let tag_offsets = [0u32, 0, 0, 5];
    // row 0: absent (0), row 1: present (1) & null (1), row 2: present (1) & value (0)
    let tag_present = [0b110u8];
    let tag_nulls = [0b010u8];
    let flag_bits = [0b101u8]; // true, false, true
    let w_present = [0b101u8]; // row 1 missing `w`
    let w_vals = [2.0f64, f64::NAN, 3.0]; // NAN ignored when absent
    let rank_vals = [10i64, 20, 30];

    let cols = [
        ColumnarColumn {
            name: "tag",
            present: Some(&tag_present),
            nulls: Some(&tag_nulls),
            values: ColumnarValues::String { offsets: &tag_offsets, bytes: tag_bytes },
        },
        ColumnarColumn { name: "flag", present: None, nulls: None, values: ColumnarValues::Bool(&flag_bits) },
        ColumnarColumn { name: "w", present: Some(&w_present), nulls: None, values: ColumnarValues::Float64(&w_vals) },
        ColumnarColumn { name: "rank", present: None, nulls: None, values: ColumnarValues::Int64(&rank_vals) },
    ];
    let batch = ColumnarBatch {
        feature_count: 3,
        geom_types: ColumnarGeomTypes::Uniform(ColumnarGeometryKind::Polygon),
        feature_offsets: None,
        polygon_offsets: None,
        path_offsets: &path_offsets,
        coords: &coords,
        ids: ColumnarIds::Strings { offsets: &id_offsets, bytes: id_bytes },
        columns: &cols,
    };

    let json_features = json!([
        {"type": "Feature", "id": "r0", "properties": {"flag": true, "w": 2.0, "rank": 10}, "geometry": {"type": "Polygon", "coordinates": [c0]}},
        {"type": "Feature", "id": "r1", "properties": {"tag": null, "flag": false, "rank": 20}, "geometry": {"type": "Polygon", "coordinates": [c1]}},
        {"type": "Feature", "id": "r2", "properties": {"tag": "lot-c", "flag": true, "w": 3.0, "rank": 30}, "geometry": {"type": "Polygon", "coordinates": [c2]}}
    ]);

    let mut r_col = start(&v, style.clone());
    let mut r_bin = start(&v, style.clone());
    let mut r_json = start(&v, style);

    r_col.set_batch_columnar("s", &v.projjson, &batch).unwrap();
    r_bin.apply_batch_columnar(&encode_snapshot("s", &v.projjson, &batch)).unwrap();
    r_json.set_batch("s", &v.projjson, &json_features).unwrap();

    let img_col = r_col.render().unwrap();
    let img_bin = r_bin.render().unwrap();
    let img_json = r_json.render().unwrap();
    assert_eq!(img_col, img_json, "Rust columnar must match JSON byte-for-byte");
    assert_eq!(img_bin, img_json, "Binary MLCB columnar must match JSON byte-for-byte");

    // Verify rendered colors at each square center.
    fn px(img: &[u8], x: usize) -> &[u8] {
        &img[(64 * 128 + x) * 4..(64 * 128 + x) * 4 + 4]
    }
    assert_eq!(px(&img_col, 32), [255, 0, 0, 255], "missing key -> red");
    assert_eq!(px(&img_col, 64), [0, 255, 0, 255], "explicit null -> green");
    assert_eq!(px(&img_col, 96), [0, 0, 255, 255], "string value -> blue");

    // Verify FeatureIndex query JSON preserves missing vs explicit null identically.
    let idx_col = r_col.take_feature_index().unwrap();
    let idx_json = r_json.take_feature_index().unwrap();
    for x in [32., 64., 96.] {
        let hc = query_point(&idx_col, x, 64.);
        let hj = query_point(&idx_json, x, 64.);
        assert_eq!(hc, hj, "query hits at x={x}");
    }
    let h0 = query_point(&idx_col, 32., 64.);
    let h1 = query_point(&idx_col, 64., 64.);
    assert!(h0[0]["properties"].get("tag").is_none(), "missing key omitted in properties");
    assert_eq!(h1[0]["properties"].get("tag"), Some(&J::Null), "explicit null present in properties");
}

#[test]
fn columnar_mixed_geometries_patch_stale_resync_and_interleaved_layers() {
    let v = view(19.);
    let style = json!({
        "version": 8,
        "sources": {
            "base": {
                "type": "geojson",
                "data": {
                    "type": "Feature",
                    "id": "bg-tile",
                    "properties": {},
                    "geometry": {"type": "Polygon", "coordinates": [[[139.6, 35.6], [139.9, 35.6], [139.9, 35.8], [139.6, 35.8], [139.6, 35.6]]]}
                }
            },
            "s": {"type": "geojson", "data": {"type": "FeatureCollection", "features": []}},
            "top": {
                "type": "geojson",
                "data": {
                    "type": "Feature",
                    "id": "top-tile",
                    "properties": {},
                    "geometry": {"type": "LineString", "coordinates": [[139.6, 35.68], [139.9, 35.68]]}
                }
            }
        },
        "layers": [
            {"id": "bg", "type": "fill", "source": "base", "paint": {"fill-color": "#eef2f6"}},
            {"id": "land", "type": "fill", "source": "s", "paint": {"fill-color": ["coalesce", ["get", "color"], "#3388cc"], "fill-opacity": 0.75}},
            {"id": "edge", "type": "line", "source": "s", "paint": {"line-color": "#112233", "line-width": 2}},
            {"id": "top-line", "type": "line", "source": "top", "paint": {"line-color": "#ff8800", "line-width": 1.5}}
        ]
    });

    // Feature 1: Polygon with a hole.
    let outer =
        [[X - 0.06, Y - 0.05], [X - 0.01, Y - 0.05], [X - 0.01, Y + 0.05], [X - 0.06, Y + 0.05], [X - 0.06, Y - 0.05]];
    let hole = [
        [X - 0.045, Y - 0.02],
        [X - 0.025, Y - 0.02],
        [X - 0.025, Y + 0.02],
        [X - 0.045, Y + 0.02],
        [X - 0.045, Y - 0.02],
    ];
    // Feature 2: MultiPolygon (two disjoint squares).
    let mp_a =
        [[X + 0.01, Y - 0.05], [X + 0.05, Y - 0.05], [X + 0.05, Y - 0.01], [X + 0.01, Y - 0.01], [X + 0.01, Y - 0.05]];
    let mp_b =
        [[X + 0.01, Y + 0.01], [X + 0.05, Y + 0.01], [X + 0.05, Y + 0.05], [X + 0.01, Y + 0.05], [X + 0.01, Y + 0.01]];
    // Feature 3: LineString.
    let ls = [[X - 0.07, Y - 0.07], [X + 0.07, Y - 0.07]];
    // Feature 4: MultiLineString.
    let mls_a = [[X - 0.07, Y + 0.07], [X, Y + 0.07]];
    let mls_b = [[X + 0.01, Y + 0.07], [X + 0.07, Y + 0.07]];

    let coords: Vec<f64> = outer
        .iter()
        .chain(&hole)
        .chain(&mp_a)
        .chain(&mp_b)
        .chain(&ls)
        .chain(&mls_a)
        .chain(&mls_b)
        .flat_map(|p| *p)
        .collect();
    let path_offsets = [0u32, 5, 10, 15, 20, 22, 24, 26];
    let polygon_offsets = [0u32, 2, 3, 4, 5, 7];
    let feature_offsets = [0u32, 1, 3, 4, 5];
    let kinds = [
        ColumnarGeometryKind::Polygon as u8,
        ColumnarGeometryKind::MultiPolygon as u8,
        ColumnarGeometryKind::LineString as u8,
        ColumnarGeometryKind::MultiLineString as u8,
    ];
    let ids = [1i64, 2, 3, 4];
    let color_bytes = b"#22aa66#cc4422";
    let color_offsets = [0u32, 7, 14, 14, 14];
    let color_present = [0b0011u8];
    let cols = [ColumnarColumn {
        name: "color",
        present: Some(&color_present),
        nulls: None,
        values: ColumnarValues::String { offsets: &color_offsets, bytes: color_bytes },
    }];
    let batch = ColumnarBatch {
        feature_count: 4,
        geom_types: ColumnarGeomTypes::PerFeature(&kinds),
        feature_offsets: Some(&feature_offsets),
        polygon_offsets: Some(&polygon_offsets),
        path_offsets: &path_offsets,
        coords: &coords,
        ids: ColumnarIds::Int64(&ids),
        columns: &cols,
    };

    let json_init = json!([
        {"type": "Feature", "id": 1, "properties": {"color": "#22aa66"}, "geometry": {"type": "Polygon", "coordinates": [outer, hole]}},
        {"type": "Feature", "id": 2, "properties": {"color": "#cc4422"}, "geometry": {"type": "MultiPolygon", "coordinates": [[mp_a], [mp_b]]}},
        {"type": "Feature", "id": 3, "properties": {}, "geometry": {"type": "LineString", "coordinates": ls}},
        {"type": "Feature", "id": 4, "properties": {}, "geometry": {"type": "MultiLineString", "coordinates": [mls_a, mls_b]}}
    ]);

    let mut r_col = start(&v, style.clone());
    let mut r_json = start(&v, style.clone());
    let rev1 = r_col.apply_batch_columnar(&encode_snapshot("s", &v.projjson, &batch)).unwrap();
    let jrev1 = r_json.set_batch("s", &v.projjson, &json_init).unwrap();
    assert_eq!(r_col.render().unwrap(), r_json.render().unwrap());
    assert_eq!(
        query_point(&r_col.take_feature_index().unwrap(), 40., 64.),
        query_point(&r_json.take_feature_index().unwrap(), 40., 64.)
    );

    // Patch: replace feature 3 with a shifted line, remove feature 4.
    let moved_ls = [[X - 0.07, Y], [X + 0.07, Y]];
    let up_coords: Vec<f64> = moved_ls.iter().flat_map(|p| *p).collect();
    let up_paths = [0u32, 2];
    let up_ids = [3i64];
    let up_batch = ColumnarBatch {
        feature_count: 1,
        geom_types: ColumnarGeomTypes::Uniform(ColumnarGeometryKind::LineString),
        feature_offsets: None,
        polygon_offsets: None,
        path_offsets: &up_paths,
        coords: &up_coords,
        ids: ColumnarIds::Int64(&up_ids),
        columns: &[],
    };
    let rev2 = r_col.apply_batch_columnar(&encode_patch("s", rev1, ColumnarIds::Int64(&[4]), &up_batch)).unwrap();
    assert!(rev2 > rev1);
    r_json
        .edit_batch(
            "s",
            jrev1,
            &json!([{"type": "Feature", "id": 3, "properties": {}, "geometry": {"type": "LineString", "coordinates": moved_ls}}]),
            &json!([4]),
        )
        .unwrap();
    let after_patch = r_col.render().unwrap();
    assert_eq!(after_patch, r_json.render().unwrap());

    // Stale revision patch must fail atomically without modifying the displayed batch.
    assert!(r_col.apply_batch_columnar(&encode_patch("s", rev1, ColumnarIds::Int64(&[1]), &up_batch)).is_err());
    assert_eq!(r_col.render().unwrap(), after_patch);

    // Resynchronize via full snapshot and verify detach restores empty GeoJSON source.
    let rev3 = r_col.apply_batch_columnar(&encode_snapshot("s", &v.projjson, &batch)).unwrap();
    assert!(rev3 > rev2);
    assert_eq!(r_col.apply_batch_columnar(&encode_detach("s")).unwrap(), 0);
    let mut r_empty = start(&v, style);
    assert_eq!(r_col.render().unwrap(), r_empty.render().unwrap());
}

#[test]
fn columnar_streamed_import_matches_single_snapshot() {
    let v = view(0.);
    let style = json!({
        "version": 8,
        "sources": {"s": {"type": "geojson", "data": {"type": "FeatureCollection", "features": []}}},
        "layers": [{"id": "land", "type": "fill", "source": "s", "paint": {"fill-color": "#3a8"}}]
    });
    let sq = |dx: f64| [[X + dx, Y], [X + dx + 0.02, Y], [X + dx + 0.02, Y + 0.02], [X + dx, Y + 0.02], [X + dx, Y]];
    let part = |id: i64, dx: f64| {
        let coords: Vec<f64> = sq(dx).iter().flat_map(|p| *p).collect();
        let path_offsets = [0u32, 5];
        let ids = [id];
        let mut buf = Vec::new();
        buf.extend_from_slice(MAGIC);
        buf.extend_from_slice(&[VERSION, 5, 0, 0]);
        write_str(&mut buf, "s");
        encode_table(
            &mut buf,
            &ColumnarBatch {
                feature_count: 1,
                geom_types: ColumnarGeomTypes::Uniform(ColumnarGeometryKind::Polygon),
                feature_offsets: None,
                polygon_offsets: None,
                path_offsets: &path_offsets,
                coords: &coords,
                ids: ColumnarIds::Int64(&ids),
                columns: &[],
            },
        );
        buf
    };

    let mut r_stream = start(&v, style.clone());
    let mut begin = Vec::new();
    begin.extend_from_slice(MAGIC);
    begin.extend_from_slice(&[VERSION, 4, 0, 0]);
    write_str(&mut begin, "s");
    write_str(&mut begin, &v.projjson);
    assert_eq!(r_stream.apply_batch_columnar(&begin).unwrap(), 0);
    assert_eq!(r_stream.apply_batch_columnar(&part(1, -0.04)).unwrap(), 0);
    assert_eq!(r_stream.apply_batch_columnar(&part(2, 0.02)).unwrap(), 0);
    let mut commit = Vec::new();
    commit.extend_from_slice(MAGIC);
    commit.extend_from_slice(&[VERSION, 6, 0, 0]);
    write_str(&mut commit, "s");
    assert!(r_stream.apply_batch_columnar(&commit).unwrap() > 0);

    let mut r_json = start(&v, style);
    r_json
        .set_batch(
            "s",
            &v.projjson,
            &json!([
                {"type": "Feature", "id": 1, "properties": {}, "geometry": {"type": "Polygon", "coordinates": [sq(-0.04)]}},
                {"type": "Feature", "id": 2, "properties": {}, "geometry": {"type": "Polygon", "coordinates": [sq(0.02)]}}
            ]),
        )
        .unwrap();
    assert_eq!(r_stream.render().unwrap(), r_json.render().unwrap());
}

#[test]
fn columnar_rejects_malformed_offsets_coords_ids_and_buffers() {
    let v = view(0.);
    let style = json!({
        "version": 8,
        "sources": {"s": {"type": "geojson", "data": {"type": "FeatureCollection", "features": []}}},
        "layers": [{"id": "land", "type": "fill", "source": "s"}]
    });
    let mut r = start(&v, style);
    let ok_coords = [X, Y, X + 0.02, Y, X + 0.02, Y + 0.02, X, Y + 0.02, X, Y];
    let ok_paths = [0u32, 5];
    let ok_ids = [1i64];
    let base_batch = ColumnarBatch {
        feature_count: 1,
        geom_types: ColumnarGeomTypes::Uniform(ColumnarGeometryKind::Polygon),
        feature_offsets: None,
        polygon_offsets: None,
        path_offsets: &ok_paths,
        coords: &ok_coords,
        ids: ColumnarIds::Int64(&ok_ids),
        columns: &[],
    };

    // Unclosed polygon ring.
    let unclosed = [X, Y, X + 0.02, Y, X + 0.02, Y + 0.02, X, Y + 0.02, X + 0.001, Y];
    assert!(r.set_batch_columnar("s", &v.projjson, &ColumnarBatch { coords: &unclosed, ..base_batch }).is_err());

    // Non-finite coordinate.
    let nan_coords = [f64::NAN, Y, X + 0.02, Y, X + 0.02, Y + 0.02, X, Y + 0.02, X, Y];
    assert!(r.set_batch_columnar("s", &v.projjson, &ColumnarBatch { coords: &nan_coords, ..base_batch }).is_err());

    // Non-monotonic path offsets.
    assert!(r.set_batch_columnar("s", &v.projjson, &ColumnarBatch { path_offsets: &[0, 5, 3], ..base_batch }).is_err());

    // Unsafe integer ID.
    assert!(
        r.set_batch_columnar(
            "s",
            &v.projjson,
            &ColumnarBatch { ids: ColumnarIds::Int64(&[MAX_SAFE_INT + 1]), ..base_batch }
        )
        .is_err()
    );

    // Duplicate column names.
    let dup_cols = [
        ColumnarColumn { name: "a", present: None, nulls: None, values: ColumnarValues::Int64(&[1]) },
        ColumnarColumn { name: "a", present: None, nulls: None, values: ColumnarValues::Int64(&[2]) },
    ];
    assert!(r.set_batch_columnar("s", &v.projjson, &ColumnarBatch { columns: &dup_cols, ..base_batch }).is_err());

    // Non-finite float64 in present non-null row.
    let bad_f64 =
        [ColumnarColumn { name: "x", present: None, nulls: None, values: ColumnarValues::Float64(&[f64::INFINITY]) }];
    assert!(r.set_batch_columnar("s", &v.projjson, &ColumnarBatch { columns: &bad_f64, ..base_batch }).is_err());

    // Binary wire checks: bad magic, truncated buffer, trailing byte.
    let mut bin = encode_snapshot("s", &v.projjson, &base_batch);
    let mut bad_magic = bin.clone();
    bad_magic[0] = b'X';
    assert!(r.apply_batch_columnar(&bad_magic).is_err());
    assert!(r.apply_batch_columnar(&bin[..bin.len() - 1]).is_err());
    bin.push(0);
    assert!(r.apply_batch_columnar(&bin).is_err());
}
