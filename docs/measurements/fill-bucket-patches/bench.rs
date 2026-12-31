//! Moves one corner of a parcel and draws the next frame. See ../fill-bucket-patches.md.
use ml2drender::{Renderer, View, edit_bench as b};
use serde_json::{Value, json};
use std::time::Instant;

const Z: u8 = 14;
const X: u32 = 14552;
const Y: u32 = 6452;
fn lnglat(fx: f64, fy: f64) -> [f64; 2] {
    let n = (1u64 << Z) as f64;
    let (x, y) = ((X as f64 + fx) / n, (Y as f64 + fy) / n);
    [x * 360. - 180., (std::f64::consts::PI * (1. - 2. * y)).sinh().atan().to_degrees()]
}
fn hash(i: usize, k: u64) -> f64 {
    let mut h = (i as u64).wrapping_mul(0x9E3779B97F4A7C15) ^ k.wrapping_mul(0xD1B54A32D192ED03);
    h = (h ^ (h >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94D049BB133111EB);
    ((h ^ (h >> 31)) >> 11) as f64 / (1u64 << 53) as f64
}
/// The feature that moves. It stays inside the tile.
fn moving(n: usize) -> usize { n / 2 }
fn feature(kind: &str, i: usize, n: usize, sparse: bool, shift: f64) -> Value {
    let m = i == moving(n);
    let (mut cx, mut cy) = (0.03 + 0.94 * hash(i, 1), 0.03 + 0.94 * hash(i, 2));
    if sparse && !m { cx = cx * 20. - 10.; cy = cy * 20. - 10.; }
    if m { cx = 0.5; cy = 0.5; }
    let r = 0.004 + 0.004 * hash(i, 3);
    let g = match kind {
        "point" => json!({"type":"Point","coordinates":lnglat(cx + if m { shift } else { 0. }, cy)}),
        // Eight vertices along a wavy road. The edit moves one vertex.
        "line" => json!({"type":"LineString","coordinates":(0..8).map(|k| {
            let d = if m && k == 4 { shift } else { 0. };
            lnglat(cx + (k as f64 - 3.5) * r * 0.5, cy + r * (hash(i, 10 + k) - 0.5) + d) }).collect::<Vec<_>>()}),
        // Sixteen vertices of an irregular parcel. The edit moves one vertex.
        "polygon" => { let mut ring: Vec<_> = (0..16).map(|k| {
            let a = -(k as f64) / 16. * std::f64::consts::TAU;
            let q = r * (0.7 + 0.3 * hash(i, 30 + k)) + if m && k == 4 { shift } else { 0. };
            lnglat(cx + q * a.cos(), cy + q * a.sin()) }).collect();
            ring.push(ring[0]); json!({"type":"Polygon","coordinates":[ring]}) }
        _ => unreachable!(),
    };
    json!({"type":"Feature","id":i,"properties":{},"geometry":g})
}
fn collection(kind: &str, n: usize, sparse: bool, shift: f64) -> Value {
    json!({"type":"FeatureCollection","features":(0..n).map(|i| feature(kind, i, n, sparse, shift)).collect::<Vec<_>>()})
}
fn layer(kind: &str) -> Value {
    match kind {
        "point" => json!({"id":"l","source":"g","type":"circle","paint":{"circle-radius":4,"circle-color":"#d7301f"}}),
        "line" => json!({"id":"l","source":"g","type":"line","paint":{"line-width":2,"line-color":"#2b8cbe"}}),
        _ => json!({"id":"l","source":"g","type":"fill","paint":{"fill-color":"#31a354"}}),
    }
}
const SHIFTS: [f64; 2] = [0.002, 0.004];
const CASES: [(usize, bool); 6] = [(1_000, false), (10_000, false), (100_000, false), (1_000, true), (10_000, true), (100_000, true)];
fn median(mut v: Vec<f64>) -> f64 { v.sort_by(f64::total_cmp); v[v.len() / 2] }
fn reps(n: usize) -> usize { if n >= 100_000 { 21 } else { 41 } }

fn style(n: usize, sparse: bool, s: f64) -> String {
    json!({"version":8,"sources":{"g":{"type":"geojson","data":collection("polygon", n, sparse, s)}},"layers":[layer("polygon")]}).to_string()
}
fn open(n: usize, sparse: bool, s: f64, queries: bool) -> Renderer {
    let mut r = Renderer::new(&style(n, sparse, s), View { tiled: std::env::var_os("MAP").is_none(), ..View::tile(Z, X, Y, 512) }).unwrap();
    if queries { r.enable_feature_queries(); }
    r
}
fn hits(r: &mut Renderer, queries: bool) -> String {
    if !queries { return String::new(); }
    r.take_feature_index().unwrap().query_json(r#"{"bounds":[240,240,272,272]}"#).unwrap()
}
fn main() {
    println!("n,in_view,queries,first_draw_ms,update_ms,geometry_ms,edit_to_frame_ms,builds,query_after_frame_ms");
    for queries in [true] { for (n, sparse) in CASES {
        let mut first = vec![];
        for _ in 0..3 {
            let mut r = open(n, sparse, 0., queries);
            let t = Instant::now(); r.render().unwrap(); first.push(t.elapsed().as_secs_f64() * 1e3);
        }
        let mut r = open(n, sparse, 0., queries);
        r.render().unwrap();
        let mut settle = vec![];
        let (mut up, mut geo, mut all, mut last) = (vec![], vec![], vec![], vec![]);
        let count = reps(n) * 2;
        for i in 0..count + 6 {
            if i == 6 { b::BUILDS.set(0); }
            let f = [feature("polygon", moving(n), n, sparse, SHIFTS[i % 2])];
            let t = Instant::now(); if queries { hits(&mut r, true); } settle.push(t.elapsed().as_secs_f64() * 1e3);
            b::NS.set(0);
            let t = Instant::now();
            r.update_geojson("g", &f, &[]).unwrap();
            let u = t.elapsed().as_secs_f64() * 1e3;
            last = r.render().unwrap();
            let a = t.elapsed().as_secs_f64() * 1e3;
            if i >= 6 { up.push(u); geo.push(b::NS.get() as f64 / 1e6); all.push(a); }
        }
        let builds = b::BUILDS.get();
        let mut fresh = open(n, sparse, SHIFTS[(count + 5) % 2], queries);
        assert!(fresh.render().unwrap() == last, "differs from a fresh render");
        assert_eq!(hits(&mut fresh, queries), hits(&mut r, queries));
        println!("{n},{},{queries},{:.3},{:.4},{:.4},{:.4},{builds}/{count},{:.4}", if sparse {"1/400"} else {"all"}, median(first), median(up), median(geo), median(all), median(settle));
    }}
}
