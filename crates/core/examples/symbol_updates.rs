//! Offline symbol workloads. Run with cargo run --locked --profile native -p ml2d-render --example symbol_updates.
//! Compare the same example in both builds. Times include updates and rendering.
//! Hashes cover the two RGBA reference frames, which every timed frame must match.
use ml2d_render::{Renderer, View, encode_png};
use serde_json::json;
use std::time::Instant;
#[expect(dead_code)]
#[path = "support/camera.rs"]
mod camera;

fn main() {
    for case in ["poi", "roads", "rotate", "hover", "rank", "labels"] {
        let roads = case == "roads";
        let mut layout = json!({
            "text-field":["get","name"], "text-font":["Local"],"text-size":12,
            "text-allow-overlap":true,"symbol-z-order":"viewport-y"
        });
        if roads {
            layout["symbol-placement"] = json!("line");
        } else {
            layout["icon-image"] = json!(["image", ["concat", "pin-", ["get", "kind"]]]);
            layout["icon-allow-overlap"] = json!(true);
            layout["text-offset"] = json!([0, 0.7]);
        }
        if case == "labels" {
            layout["text-font"] =
                json!(["case", ["==", ["get", "kind"], "a"], ["literal", ["Local"]], ["literal", ["Other"]]]);
            layout["text-transform"] = json!(["case", ["==", ["get", "kind"], "a"], "uppercase", "lowercase"]);
        }
        if case == "rank" {
            layout["symbol-z-order"] = json!("auto");
            layout["symbol-sort-key"] = json!(["get", "rank"]);
        }
        let features = (0..if roads { 128 } else { 1024 })
            .map(|i| {
                let x = (i % 32) as f64 * 3. - 46.5;
                let y = (i / 32) as f64 * 2. - 31.;
                let geometry = if roads {
                    let y = i as f64 * 0.5 - 32.;
                    json!({"type":"LineString","coordinates":[[-64.,y],[0.,y+0.2],[64.,y]]})
                } else {
                    json!({"type":"Point","coordinates":[x,y]})
                };
                json!({"type":"Feature","id":i,"geometry":geometry,
            "properties":{"name":if roads {"ABA"}else{"A"},"kind":if i%2==0{"a"}else{"b"},"rank":i%11}})
            })
            .collect::<Vec<_>>();
        let mut style = json!({"version":8,"glyphs":"/font/{fontstack}/{range}",
            "sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":features}}},
            "layers":[{"id":"symbols","type":"symbol","source":"s","layout":layout}]});
        if case == "hover" {
            style["layers"][0]["paint"] =
                json!({"icon-opacity":["case",["boolean",["feature-state","hover"],false],0.2,1]});
        }
        let view = View { tiled: false, center: [0., 0.], zoom: 1., ..View::tile(0, 0, 0, 512) };
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        if !roads {
            for (name, color) in [("pin-a", [255, 0, 0, 255]), ("pin-b", [0, 0, 255, 255])] {
                r.add_image(name, &encode_png(&color.repeat(25), 5, 5).unwrap(), 1., false).unwrap();
            }
        }
        let glyphs = camera::synthetic_glyph_range(&['A', 'B', 'a'], 8, 10, 10, 10);
        for request in r.needs() {
            assert!(request.url.starts_with("/font/"));
            r.provide(&request.url, Some(&glyphs));
        }
        assert!(r.needs().is_empty());
        let mut frame = |i: usize| {
            match case {
                "rotate" => r.set_view(View { bearing: [0., 37.][i], ..view }),
                "hover" => {
                    r.sync_feature_states_json(
                        0,
                        if i == 0 { "[]" } else { r#"[{"source":"s","id":"528","state":{"hover":true}}]"# },
                    )
                    .unwrap();
                }
                "rank" | "poi" | "labels" => r.trim_tiles(false),
                _ => {}
            }
            r.render().unwrap()
        };
        let refs = [frame(0), frame(1)];
        assert!(refs[0].iter().any(|&c| c != 0), "{case}");
        assert_eq!(refs[0] != refs[1], matches!(case, "rotate" | "hover"), "{case}");
        let mut samples = Vec::new();
        for i in 0..32 {
            let start = Instant::now();
            let pixels = frame(i % 2);
            samples.push(start.elapsed().as_nanos());
            assert!(pixels == refs[i % 2], "{case}");
        }
        samples.sort_unstable();
        let hash = refs.iter().flatten().fold(0u64, |a, &b| a.wrapping_mul(31).wrapping_add(b as u64));
        println!("{case} {} us {hash:016x}", (samples[15] + samples[16]) / 2000);
    }
}
