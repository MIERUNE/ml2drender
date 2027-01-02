//! Prototype: bytes, time and memory of features without tiles, next to those of tiles.
use ml2d_render::{GpuFrame, Renderer, View, reproject::ProjectedView};
use serde_json::{Value as J, json};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
    time::Instant,
};

struct Counting;
static HELD: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        PEAK.fetch_max(HELD.fetch_add(l.size(), Relaxed) + l.size(), Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        HELD.fetch_sub(l.size(), Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static A: Counting = Counting;

const CENTER: [f64; 2] = [-7000., -35400.];

static HASH: AtomicUsize = AtomicUsize::new(0);
fn payload(frame: &GpuFrame) -> (usize, J) {
    let bytes = frame.to_bytes();
    HASH.store(bytes.iter().fold(HASH.load(Relaxed), |h, b| (h ^ *b as usize).wrapping_mul(0x100000001b3)), Relaxed);
    let n = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
    (bytes.len() - 4 - n, serde_json::from_slice(&bytes[4..4 + n]).unwrap())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let usage = "measure_batch <batch|tiled|mercator> <feature count, at least 212>";
    let mode = args.get(1).map(String::as_str).expect(usage);
    assert!(matches!(mode, "batch" | "tiled" | "mercator"), "{usage}");
    // All fifteen single edits must refer to existing IDs.
    let n = args.get(2).and_then(|s| s.parse::<usize>().ok()).filter(|&n| n >= 212).expect(usage);
    let projjson = json!({"type":"ProjectedCRS","base_crs":{"datum":{"ellipsoid":{"semi_major_axis":6378137,"inverse_flattening":298.257222101}}},
        "conversion":{"method":{"name":"Transverse Mercator"},"parameters":[
        {"name":"Latitude of natural origin","value":36},{"name":"Longitude of natural origin","value":139.0 + 50.0/60.0},
        {"name":"Scale factor at natural origin","value":0.9999},{"name":"False easting","value":0},{"name":"False northing","value":0}]}}).to_string();
    let proj = ml2d_projection::Projection::parse(&projjson).unwrap();
    let side = (n as f64).sqrt().ceil() as usize;
    let untiled = mode == "batch";
    // Parcels of 12 m with 9 corners each, in rows.
    let feature = |id: usize, r: f64| {
        let [x, y] = [(id % side) as f64, (id / side) as f64].map(|i| (i - side as f64 / 2.) * 15.);
        let ring: Vec<_> = (0..9)
            .chain([0])
            .map(|i| {
                let a = i as f64 / 9. * std::f64::consts::TAU;
                let p = [CENTER[0] + x + r * a.cos(), CENTER[1] + y + r * a.sin()];
                if untiled { p } else { proj.inverse(p).unwrap() }
            })
            .collect();
        json!({"type":"Feature","id":id,"properties":{"kind":id % 3},"geometry":{"type":"Polygon","coordinates":[ring]}})
    };
    let all: Vec<J> = (0..n).map(|id| feature(id, 6.)).collect();
    let collection = |f: &[J]| json!({"type":"FeatureCollection","features":f});
    let color = json!(["match", ["get", "kind"], 0, "#f00", 1, "#0f0", "#00f"]);
    let style = json!({"version":8,"sources":{"s":{"type":"geojson","data":collection(if untiled { &[] } else { &all })}},"layers":[
        {"id":"a","type":"fill","source":"s","paint":{"fill-color":color}},
        {"id":"b","type":"line","source":"s","paint":{"line-width":1.5}}]}).to_string();
    let at = |r: &mut Renderer, step: usize| {
        let [x, y] = [CENTER[0] + step as f64 * 11.3, CENTER[1] - step as f64 * 5.];
        // The whole set is in view.
        let unit = side as f64 * 15. / 1000.;
        if mode == "mercator" {
            let [lng, lat] = proj.inverse([x, y]).unwrap();
            let zoom = (40075016.68 * lat.to_radians().cos() / 512. / unit).log2();
            r.set_view(View {
                center: [lng, lat],
                zoom,
                width: 1024,
                height: 1024,
                tiled: false,
                ..View::tile(0, 0, 0, 512)
            });
        } else {
            let half = 512. * unit;
            r.set_projected_view(&ProjectedView {
                projjson: projjson.clone(),
                bbox: [x - half, y - half, x + half, y + half],
                width: 1024,
                height: 1024,
                pixel_ratio: 1.,
                margin: 0,
                bearing: 0.,
                tiled: false,
            })
            .unwrap();
        }
    };
    // Both paths start with prepared input. Count renderer allocations and
    // the serialized frame, without duplicating the caller's feature array.
    let features = J::Array(all);
    let before = HELD.load(Relaxed);
    PEAK.store(before, Relaxed);
    let mib = |n: usize| (n - before) as f64 / 1048576.;
    let t = Instant::now();
    let mut r = Renderer::new(&style, View::tile(0, 0, 0, 512)).unwrap();
    r.enable_feature_queries();
    let mut revision = 0;
    if untiled {
        revision = r.set_gpu_batch("s", &projjson, &features).unwrap();
    }
    let set = t.elapsed();
    let setup_peak = mib(PEAK.load(Relaxed));
    at(&mut r, 0);
    let t = Instant::now();
    let frame = r.gpu_frame().unwrap();
    let first = t.elapsed();
    let prepared_peak = mib(PEAK.load(Relaxed));
    let prepared = mib(HELD.load(Relaxed));
    let (bytes, header) = payload(&frame);
    assert_eq!(header["skipped"], json!([]));
    drop(frame);
    drop(r.take_feature_index());
    let (held, peak) = (HELD.load(Relaxed) - before, PEAK.load(Relaxed) - before);
    println!(
        "{mode} {n}: set {set:.1?}, first frame {first:.1?}, {bytes} B, held {:.1} MiB, peak {:.1} MiB",
        held as f64 / 1048576.,
        peak as f64 / 1048576.
    );
    println!(
        "  peak through setup {setup_peak:.1} MiB, through preparation {prepared_peak:.1} MiB ({prepared:.1} MiB live)"
    );
    let median = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    let (mut ms, mut sizes, mut asks) = (vec![], vec![], vec![]);
    for step in 1..=15 {
        at(&mut r, step);
        let t = Instant::now();
        let frame = r.gpu_frame().unwrap();
        ms.push(t.elapsed().as_secs_f64() * 1e3);
        sizes.push(payload(&frame).0 as f64);
        let index = r.take_feature_index().unwrap();
        let t = Instant::now();
        index.query_json(r#"{"bounds":[500,500,500,500]}"#).unwrap();
        asks.push(t.elapsed().as_secs_f64() * 1e3);
    }
    println!("  pan: {:.2} ms, {} B; point query {:.3} ms", median(ms), median(sizes), median(asks));
    let (mut ms, mut sizes, mut edits) = (vec![], vec![], vec![]);
    for step in 1..=15 {
        let new = [feature(n / 2 + step * 7, 4. + step as f64 * 0.1)];
        let t = Instant::now();
        if untiled {
            revision = r.edit_gpu_batch("s", revision, &json!(new), &json!([])).unwrap();
        } else {
            r.update_geojson("s", &new, &[]).unwrap();
        }
        edits.push(t.elapsed().as_secs_f64() * 1e3);
        let t = Instant::now();
        let frame = r.gpu_frame().unwrap();
        ms.push(t.elapsed().as_secs_f64() * 1e3);
        sizes.push(payload(&frame).0 as f64);
    }
    println!("  edit one: {:.3} ms + frame {:.2} ms, {} B", median(edits), median(ms), median(sizes));
    // Consecutive features that all outgrow their places.
    let many: Vec<J> = (n / 3..n / 3 + n / 100).map(|id| feature(id, 7.)).collect();
    let many: Vec<J> = many
        .into_iter()
        .map(|mut f| {
            let ring = f["geometry"]["coordinates"][0].as_array_mut().unwrap();
            let dense: Vec<J> = ring.iter().flat_map(|p| [p.clone(), p.clone(), p.clone()]).collect();
            *ring = dense;
            f
        })
        .collect();
    let t = Instant::now();
    if untiled {
        r.edit_gpu_batch("s", revision, &json!(many), &json!([])).unwrap();
    } else {
        r.update_geojson("s", &many, &[]).unwrap();
    }
    let frame = r.gpu_frame().unwrap();
    println!("  edit {}: {:.1} ms, {} B", many.len(), t.elapsed().as_secs_f64() * 1e3, payload(&frame).0);
    println!("  frames {:016x}", HASH.load(Relaxed));
}
