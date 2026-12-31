//! Offline CPU snapshot. Pass pitch in degrees, then an output PNG path
//! or --bench to time repeated renders and print the RGBA checksum.
#[path = "support/time.rs"]
mod time;
use ml2drender::{PitchedRenderer, View, encode_png};
use serde_json::json;

fn main() {
    let mut args = std::env::args().skip(1);
    let pitch = args.next().map_or(50., |s| s.parse::<f64>().expect("pitch in degrees"));
    let path = args.next().unwrap_or_else(|| "cpu-pitch.png".into());
    if path == "--bench" {
        benchmark(pitch);
        return;
    }
    let (style, view) = town();
    let mut renderer = PitchedRenderer::new(&style.to_string(), view, pitch).unwrap();
    assert!(renderer.needs().is_empty());
    let rgba = renderer.render().unwrap();
    std::fs::write(path, encode_png(&rgba, view.width, view.height).unwrap()).unwrap();
}

fn town() -> (serde_json::Value, View) {
    let mut houses = Vec::new();
    for j in -5..=6 {
        for i in -5..=5 {
            let (x, y) = (f64::from(i) * 0.00072, f64::from(j) * 0.00062);
            let (w, h) = (0.00042, 0.00032);
            let n = ((i * 37 + j * 17 + 400) % 11) as usize;
            houses.push(json!({"type":"Feature",
                "properties":{"height": ([14,24,30,10,22,12,18,42,18,30,54][n]),
                    "roof": (["hipped","flat","gabled"][n%3]),
                    "color":(["#f3d9b6","#e0e8ef","#a2c3ce","#d58e72"][n%4])},
                "geometry":{"type":"Polygon","coordinates":[[[x,y],[x+w,y],[x+w,y+h],[x,y+h],[x,y]]]}}));
        }
    }
    let style = json!({"version":8,
    "light":{"anchor":"map","position":[1.5,245,52],"intensity":0.55,"shadow-intensity":0.65},
    "sources":{"town":{"type":"geojson","data":{"type":"FeatureCollection","features":houses}}},
    "layers":[
        {"id":"ground","type":"background","paint":{"background-color":"#e7e4dc"}},
        {"id":"lots","type":"line","source":"town","paint":{"line-width":12,"line-color":"#faf9f5"}},
        {"id":"houses","type":"fill-extrusion","source":"town",
            "layout":{"fill-extrusion-roof-shape":["get","roof"]},
            "paint":{"fill-extrusion-height":["get","height"],"fill-extrusion-color":["get","color"],
                "fill-extrusion-ambient-occlusion-ground-radius":4,
                "fill-extrusion-ambient-occlusion-ground-intensity":0.5}}
    ]});
    let view = View {
        center: [0., 0.],
        zoom: 16.7,
        bearing: 23.,
        width: 640,
        height: 420,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    };
    (style, view)
}

// Time only the renderer. Keep the pixels observable and compare them between builds.
fn benchmark(pitch: f64) {
    let cases = ["ground", "buildings", "shadows", "profiles"];
    for case in cases.into_iter().chain((pitch == 0.).then_some("tile-opacity")) {
        let (mut style, mut view) = town();
        match case {
            "ground" => {
                style["layers"].as_array_mut().unwrap().pop();
            }
            "buildings" => {
                style["light"]["shadow-intensity"] = json!(0);
                style["layers"][2]["paint"]["fill-extrusion-ambient-occlusion-ground-intensity"] = json!(0);
            }
            "tile-opacity" => {
                view.tiled = true;
                let layer = &mut style["layers"][2];
                layer["layout"]["fill-extrusion-roof-shape"] = json!("flat");
                layer["paint"]["fill-extrusion-opacity"] = json!(["step", ["get", "height"], 0.2, 24, 0.8]);
            }
            "profiles" => {
                for (i, f) in
                    style["sources"]["town"]["data"]["features"].as_array_mut().unwrap().iter_mut().enumerate()
                {
                    f["properties"]["roof"] = json!((["gambrel", "half_hipped", "mansard"][i % 3]));
                }
            }
            _ => {}
        }
        let mut renderer = PitchedRenderer::new(&style.to_string(), view, pitch).unwrap();
        assert!(renderer.needs().is_empty());
        let reference = renderer.render().unwrap();
        let mut samples = Vec::new();
        for _ in 0..21 {
            let start = time::now();
            let rgba = renderer.render().unwrap();
            samples.push((time::now() - start) / 1000);
            assert!(rgba == reference);
        }
        samples.sort_unstable();
        let hash = reference.iter().fold(0u64, |h, &v| h.wrapping_mul(31).wrapping_add(u64::from(v)));
        println!("{pitch} {case} {} us {hash:016x}", samples[samples.len() / 2]);
    }
}
