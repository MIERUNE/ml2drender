use ml2drender::{Renderer, View, bitmap_probe};
use serde_json::{Value as J, json};
use std::time::Instant;
fn main() {
    let mut args = std::env::args().skip(1);
    let styles = args.next().unwrap();
    let tiles: Vec<_> = args
        .map(|file| {
            let mut parts = file.trim_end_matches(".pbf").rsplit("%2F");
            let y = parts.next().unwrap().parse().unwrap();
            let x = parts.next().unwrap().parse().unwrap();
            (View::tile(14, x, y, 512), format!("https://tiles.invalid/14/{x}/{y}.mvt"), std::fs::read(file).unwrap())
        })
        .collect();
    for name in ["americana", "liberty"] {
        let style: J = serde_json::from_slice(&std::fs::read(format!("{styles}/{name}.json")).unwrap()).unwrap();
        let layers: Vec<_> = style["layers"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|l| {
                l["source-layer"] == "transportation"
                    && l["type"] == "line"
                    && l["minzoom"].as_f64().unwrap_or(0.) <= 14.
                    && l["maxzoom"].as_f64().unwrap_or(25.) > 14.
                    && l["layout"]["visibility"] != "none"
            })
            .collect();
        let doc = json!({"version":8,"sources":{"openmaptiles":{"type":"vector","maxzoom":14,"tiles":["https://tiles.invalid/{z}/{x}/{y}.mvt"]}},"layers":layers});
        bitmap_probe::setup(&doc);
        let spec = doc.to_string();
        let mut reference = Vec::new();
        for round in 0..12 {
            for k in 0..4 {
                let mode = (k + round) % 4;
                bitmap_probe::mode(mode);
                let mut renderer = Renderer::new(&spec, tiles[0].0).unwrap();
                let mut elapsed = [0u128; 2];
                let mut first = [0u128; 2];
                for (i, (view, url, data)) in tiles.iter().enumerate() {
                    let mut crop = *view;
                    crop.width = 510;
                    crop.height = 510;
                    renderer.set_view(crop);
                    let needs = renderer.needs();
                    assert_eq!(needs.len(), 1, "{:?}", needs.iter().map(|r| &r.url).collect::<Vec<_>>());
                    assert_eq!(needs[0].url, *url);
                    renderer.provide(url, Some(data));
                    for (pass, total) in elapsed.iter_mut().enumerate() {
                        let now = Instant::now();
                        let image = renderer.render().unwrap();
                        let duration = now.elapsed().as_nanos();
                        if i == 0 {
                            first[pass] = duration;
                        }
                        *total += duration;
                        if round == 0 && mode == 0 {
                            assert!(image.iter().any(|&x| x != 0));
                            reference.push(image);
                        } else {
                            assert!(image == reference[i * 2 + pass], "{name} {mode} {i} {pass}");
                        }
                    }
                }
                if round >= 4 {
                    println!(
                        "{name},{round},{mode},{},{},{},{}",
                        elapsed[0],
                        elapsed[1],
                        elapsed[0] - first[0],
                        elapsed[1] - first[1]
                    );
                }
            }
        }
    }
}
