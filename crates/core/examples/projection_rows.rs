//! Compare batched and individual projections, then time the public batch path.
use ml2d_render::reproject::{ProjectedView, Warp};
use serde_json::json;
use std::{hint::black_box, time::Instant};

fn warp(method: &str, parameters: &[(&str, f64)]) -> Warp {
    let params = parameters.iter().map(|(name, value)| json!({"name": name, "value": value})).collect::<Vec<_>>();
    let view = ProjectedView {
        projjson: json!({
            "type": "ProjectedCRS",
            "base_crs": {"datum": {"ellipsoid": {"semi_major_axis": 6378137, "inverse_flattening": 298.257223563}}},
            "conversion": {"method": {"name": method}, "parameters": params}
        })
        .to_string(),
        bbox: [-8e6, -8e6, 8e6, 8e6],
        bearing: 13.0,
        width: 512,
        height: 512,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    Warp::new(&view).unwrap().0
}

fn verify(warp: &Warp, source: &[[f64; 2]]) {
    let mut batch = source.to_vec();
    warp.world_to_screen_batch(&mut batch);
    for (&p, actual) in source.iter().zip(batch) {
        let expected = warp.world_to_screen(p);
        for (a, b) in actual.into_iter().zip(expected) {
            assert!(
                a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan()),
                "{p:?} gave {actual:?}, expected {expected:?}"
            );
        }
    }
}

fn measure(warp: &Warp, source: &[[f64; 2]]) -> f64 {
    const REPEATS: usize = 32;
    let mut work = source.to_vec();
    let mut times = [0.0; 11];
    for t in &mut times {
        let start = Instant::now();
        for _ in 0..REPEATS {
            work.copy_from_slice(source);
            warp.world_to_screen_batch(&mut work);
            black_box(&work);
        }
        *t = start.elapsed().as_secs_f64() * 1e9 / (source.len() * REPEATS) as f64;
    }
    times.sort_unstable_by(f64::total_cmp);
    times[times.len() / 2]
}

fn main() {
    let cone = [
        ("Latitude of 1st standard parallel", 30.0),
        ("Latitude of 2nd standard parallel", 60.0),
        ("Latitude of false origin", 45.0),
    ];
    for (name, warp) in [
        ("aea", warp("Albers Equal Area", &cone)),
        ("lcc", warp("Lambert Conic Conformal (2SP)", &cone)),
        ("laea", warp("Lambert Azimuthal Equal Area", &[("Latitude of natural origin", 52.0)])),
        ("stere", warp("Polar Stereographic (variant A)", &[("Latitude of natural origin", 90.0)])),
    ] {
        let mut edges = (-64..=64).map(|i| [i as f64 / 8.0, 0.25]).collect::<Vec<_>>();
        edges.extend([[1e9, 0.25], [f64::NAN, 0.5], [f64::INFINITY, 0.75], [0.5, f64::NAN]]);
        verify(&warp, &edges);
        for (case, width, rows) in [("world", 1.0, 32), ("local", 0.05, 32), ("varying", 1.0, 4096)] {
            let points = (0..4097)
                .map(|i| {
                    let x = 0.5 + width * ((i * 337 % 4096) as f64 / 4096.0 - 0.5);
                    let y = 0.1 + 0.4 * (i * 37 % rows) as f64 / rows as f64;
                    [x, y]
                })
                .collect::<Vec<_>>();
            verify(&warp, &points);
            println!("{name} {case} {:.2} ns/point", measure(&warp, &points));
        }
    }
}
