use super::*;

fn put(bytes: &mut Vec<u8>, words: &[u32]) {
    bytes.extend(words.iter().flat_map(|v| v.to_le_bytes()));
}

fn text(bytes: &mut Vec<u8>, s: &str) {
    put(bytes, &[s.len() as u32]);
    bytes.extend(s.as_bytes());
}

fn strings(bytes: &mut Vec<u8>, values: &[&str]) {
    bytes.push(3);
    let mut offsets = vec![0];
    for s in values {
        offsets.push(offsets.last().unwrap() + s.len() as u32);
    }
    put(bytes, &[*offsets.last().unwrap()]);
    put(bytes, &offsets);
    bytes.extend(values.concat().as_bytes());
}

fn header(kind: u8, counts: [u32; 4]) -> Vec<u8> {
    let mut b = b"MLC1".to_vec();
    text(&mut b, "s");
    b.push(kind);
    put(&mut b, &counts);
    b
}

fn land() -> Vec<u8> {
    let mut b = header(2, [1, 2, 10, 2]);
    strings(&mut b, &["parcel"]);
    put(&mut b, &[0, 2, 0, 5, 10]);
    for r in [0.04, 0.01] {
        for [dx, dy] in [[-r, -r], [r, -r], [r, r], [-r, r], [-r, -r]] {
            b.extend((X + dx).to_le_bytes());
            b.extend((Y + dy).to_le_bytes());
        }
    }
    text(&mut b, "color");
    b.push(2);
    strings(&mut b, &["#ff0000"]);
    text(&mut b, "width");
    b.extend([2, 2]);
    b.extend(4_f64.to_le_bytes());
    b
}

fn roads() -> (Vec<u8>, Vec<J>) {
    let mut b = header(1, [3, 4, 8, 1]);
    b.push(2);
    for id in [1_f64, 2., 3.] {
        b.extend(id.to_le_bytes());
    }
    put(&mut b, &[0, 2, 3, 4, 0, 2, 4, 6, 8]);
    let lines = [0., 0.004, 0.008, 0.012].map(|dx| [[X + dx, Y - 0.02], [X + dx, Y + 0.02]]);
    for v in lines.into_iter().flatten().flatten() {
        b.extend(v.to_le_bytes());
    }
    text(&mut b, "flag");
    b.extend([0, 1, 2, 1, 0, 0, 1]);
    let rows = [json!({}), json!({"flag":null}), json!({"flag":true})]
        .into_iter()
        .enumerate()
        .map(|(i, props)| {
            let shape = if i == 0 {
                json!({"type":"MultiLineString","coordinates":&lines[..2]})
            } else {
                json!({"type":"LineString","coordinates":lines[i+1]})
            };
            json!({"type":"Feature","id":i+1,"properties":props,"geometry":shape})
        })
        .collect();
    (b, rows)
}

fn begin(r: &mut Renderer, v: &ProjectedView) {
    let json = json!({"source":"s","part":"begin","crs":v.projjson});
    assert_eq!(r.apply_batch_json(json.to_string().as_bytes()).unwrap(), 0);
}

fn commit(r: &mut Renderer) -> Result<u32, Error> {
    r.apply_batch_json(br#"{"source":"s","part":"commit"}"#)
}

#[test]
fn mixed_pages_share_rendering_picking_and_edits_with_json() {
    let v = ProjectedView { margin: 0, ..view(1., 0.) };
    let style = json!([
        {"id":"fill","type":"fill","source":"s","filter":["==",["geometry-type"],"Polygon"],
            "paint":{"fill-color":["get","color"]}},
        {"id":"lines","type":"line","source":"s","paint":{"line-width":["coalesce",["get","width"],3],
            "line-color":["case",["has","flag"],"blue","red"]}}
    ]);
    let mut r = start(&v, style.clone());
    let mut reference = start(&v, style);
    let (lines, mut rows) = roads();
    rows.insert(0, parcel(0.));
    begin(&mut r, &v);
    r.append_batch_columns(&land()).unwrap();
    r.append_batch_columns(&lines).unwrap();
    let base = commit(&mut r).unwrap();
    reference.set_batch("s", &v.projjson, &json!(rows)).unwrap();
    r.enable_feature_queries();
    reference.enable_feature_queries();
    assert!(r.render().unwrap() == reference.render().unwrap());
    let shown = r.take_feature_index().unwrap();
    let expected = reference.take_feature_index().unwrap();
    let compare = |index: &FeatureIndex| {
        for x in 0..128 {
            assert_eq!(hits(index, x), hits(&expected, x), "x={x}");
        }
    };
    compare(&shown);
    assert_eq!(hits(&shown, 64)[0]["properties"], json!({}));
    assert_eq!(hits(&shown, 72)[0]["properties"], json!({"flag":null}));
    assert_eq!(hits(&shown, 76)[0]["properties"], json!({"flag":true}));
    #[cfg(feature = "gpu-prototype")]
    {
        r.gpu_frame().unwrap();
        compare(&r.take_feature_index().unwrap());
    }
    rows[0] = parcel(0.02);
    let next = r.edit_batch("s", base, &json!([rows[0]]), &json!([])).unwrap();
    assert!(r.edit_batch("s", base, &json!([]), &json!([1])).is_err());
    assert_eq!(r.batch_revision("s"), next);
    reference.set_batch("s", &v.projjson, &json!(rows)).unwrap();
    assert!(r.render().unwrap() == reference.render().unwrap());
    compare(&shown);
}

#[test]
fn edited_rows_detach_and_old_snapshots_keep_the_page_alive() {
    use crate::batch::Geometry;
    use crate::expression::Properties;
    use std::sync::Arc;
    let v = view(1., 0.);
    let mut r = start(&v, json!([{"id":"road","source":"s","type":"line"}]));
    let (bytes, mut rows) = roads();
    begin(&mut r, &v);
    r.append_batch_columns(&bytes).unwrap();
    let base = commit(&mut r).unwrap();
    let snapshot = r.sources["s"].batch().unwrap().rows.clone();
    let page = |i| {
        let row = snapshot.get(i);
        let Geometry::Page { coords, .. } = &row.geometry else { panic!() };
        let Properties::Tags(tags) = &row.feature().feature.properties else { panic!() };
        (Arc::downgrade(coords), Arc::downgrade(tags.table()))
    };
    let (coords, table) = page(0);
    assert!(coords.ptr_eq(&page(2).0));
    assert!(table.ptr_eq(&page(2).1));
    rows[0]["properties"]["flag"] = json!(false);
    let next = r.edit_batch("s", base, &json!([rows[0]]), &json!([2])).unwrap();
    let current = &r.sources["s"].batch().unwrap().rows;
    assert!(matches!(current.get(0).geometry, Geometry::Owned { .. }));
    assert!(Arc::ptr_eq(snapshot.get(2), current.get(2)));
    r.edit_batch("s", next, &json!([]), &json!([3])).unwrap();
    assert_eq!(snapshot.get(0).paths().len(), 2);
    assert!(table.upgrade().is_some());
    drop(snapshot);
    assert!(coords.upgrade().is_none());
    assert!(table.upgrade().is_none());
}

#[test]
fn malformed_pages_abort_the_whole_import() {
    let v = view(1., 0.);
    let mut r = start(&v, layers());
    let base = r.set_batch("s", &v.projjson, &json!([parcel(0.)])).unwrap();
    let before = r.render().unwrap();
    let page = roads().0;
    assert!(r.append_batch_columns(&page).is_err());
    let mut reject = |bytes: &[u8]| {
        begin(&mut r, &v);
        r.append_batch_columns(&land()).unwrap();
        assert!(r.append_batch_columns(bytes).is_err());
        assert!(commit(&mut r).is_err());
        assert_eq!(r.batch_revision("s"), base);
    };
    for end in 0..page.len() {
        reject(&page[..end]);
    }
    reject(&[page.as_slice(), &[0]].concat());
    // A second column with the same name, even if some rows have no value.
    let mut duplicate = page.clone();
    duplicate[22] = 2;
    duplicate.extend(&page[page.len() - 15..]);
    reject(&duplicate);
    let mut bad_text = land();
    bad_text[39] = 0xff; // first byte of the string ID
    reject(&bad_text);
    let mut open = land();
    open[65] ^= 1; // first ordinate of the exterior ring
    reject(&open);
    // Wrong source, excessive counts, unknown types, invalid states and booleans.
    for at in [8, 9, 10, 14, 18, 22, 26, page.len() - 7, page.len() - 4, page.len() - 1] {
        let mut bad = page.clone();
        bad[at] = 255;
        reject(&bad);
    }
    // IDs start at byte 27, then feature offsets, path offsets and coordinates.
    for (at, n) in [(27, 0.5), (35, 9_007_199_254_740_992.), (87, f64::NAN)] {
        let mut bad = page.clone();
        bad[at..at + 8].copy_from_slice(&n.to_le_bytes());
        reject(&bad);
    }
    for (at, n) in [(51, 1u32), (55, 4), (63, 3), (71, 6), (83, u32::MAX)] {
        let mut bad = page.clone();
        bad[at..at + 4].copy_from_slice(&n.to_le_bytes());
        reject(&bad);
    }
    begin(&mut r, &v);
    for _ in 0..2 {
        r.append_batch_columns(&land()).unwrap();
    }
    assert!(commit(&mut r).is_err());
    assert_eq!(r.batch_revision("s"), base);
    assert!(r.render().unwrap() == before);
}
