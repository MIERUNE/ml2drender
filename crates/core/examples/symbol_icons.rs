//! Time RGBA rendering of 4,096 GeoJSON icons on a 512 px tile.
//!
//! Run `cargo run --locked --profile native -p ml2d-render --example symbol_icons`.
//! Copy this example to the comparison checkout and repeat with both builds.
//! Use `--release` in place of `--profile native` to check the non-LTO build.
//! Each row reports the median of 31 renders. Rebuild clears tiles before
//! starting the timer. Cached reuses the last symbol bucket. Style parsing,
//! image registration, eviction and pixel comparisons are outside the timer.
//!
//! On macOS arm64 with rustc 1.100.1, compare cdb97b0 with the VM bump,
//! shared icon inputs and shared paint parameters. Six rounds used all
//! orders of baseline, fixed paint only (including layout changes), and
//! final version. Median paired change in render time vs baseline, in %
//!
//! | Case | Native rebuild | Native cached | Release rebuild | Release cached |
//! | --- | ---: | ---: | ---: | ---: |
//! | Fixed | -13.35 | -2.25 | -9.64 | +3.60 |
//! | Template | -9.38 | -1.75 | -5.62 | +2.58 |
//! | Expression | -10.65 | -2.02 | -8.90 | +1.85 |
//! | Sorted | -11.90 | -3.34 | -10.73 | +2.55 |
//!
//! Output hashes matched across variants. Cached timings are sensitive to
//! the build profile. This workload excludes network, text and camera motion.
use ml2d_render::{CompiledStyle, Renderer, View, encode_png};
use serde_json::json;
use std::time::Instant;

fn main() {
    let points = (0..4096)
        .map(|i| {
            json!({
                "type":"Feature","properties":{"kind":if i%2==0 {"a"} else {"b"},"rank":i%7},
                "geometry":{"type":"Point","coordinates":[(i%64) as f64*5.-157.5,(i/64) as f64*2.-63.]}
            })
        })
        .collect::<Vec<_>>();
    let mut style = json!({"version":8,"sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":points}}},
        "layers":[{"id":"symbols","type":"symbol","source":"s","layout":{"icon-allow-overlap":true}}]});
    for (case, icon) in [
        ("fixed", json!("pin-a")),
        ("template", json!("pin-{kind}")),
        ("expression", json!(["image", ["concat", "pin-", ["get", "kind"]]])),
        ("sorted", json!(["image", ["concat", "pin-", ["get", "kind"]]])),
    ] {
        let layout = &mut style["layers"][0]["layout"];
        layout["icon-image"] = icon;
        if case == "sorted" {
            layout["symbol-sort-key"] = json!(["get", "rank"]);
        }
        let compiled = CompiledStyle::compile(&style.to_string()).unwrap();
        let view = View::tile(0, 0, 0, 512);
        let mut r = Renderer::from_style(&compiled, view);
        for (name, color) in [("pin-a", [255, 0, 0, 255]), ("pin-b", [0, 0, 255, 255])] {
            r.add_image(name, &encode_png(&color.repeat(9), 3, 3).unwrap(), 1., false).unwrap();
        }
        r.set_keep_buckets(false);
        let reference = r.render().unwrap();
        assert!(reference.iter().any(|&v| v != 0));
        for mode in ["rebuild", "cached"] {
            let mut samples = Vec::new();
            for _ in 0..31 {
                if mode == "rebuild" {
                    r.trim_tiles(false);
                }
                let start = Instant::now();
                let pixels = r.render().unwrap();
                samples.push(start.elapsed().as_micros());
                assert!(pixels == reference);
            }
            samples.sort_unstable();
            let hash = reference.iter().fold(0u64, |a, &b| a.wrapping_mul(31).wrapping_add(b as u64));
            println!("{case}-{mode} {} us {hash:016x}", samples[15]);
        }
    }
}
