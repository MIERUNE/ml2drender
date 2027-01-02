//! Compare updating one moving point with rebuilding the same one-source style.
//! cargo run --locked --release -p ml2d-render --example geojson_updates
use ml2d_render::{CompiledStyle, Renderer, View};
use serde_json::{Value, json};
use std::time::Instant;

fn point(id: usize, offset: f64) -> Value {
    let x = (id % 100) as f64 * 3.0 - 150.0 + offset;
    let y = (id / 100) as f64 * 1.4 - 70.0;
    json!({"type":"Feature","id":id,"properties":{},"geometry":{"type":"Point","coordinates":[x,y]}})
}

fn source(offset: f64) -> Value {
    let features: Vec<_> = (0..10_000).map(|i| point(i, if i == 5050 { offset } else { 0.0 })).collect();
    json!({"type":"geojson","data":{"type":"FeatureCollection","features":features}})
}

fn median(mut sample: impl FnMut(usize) -> f64) -> f64 {
    for i in 0..6 {
        sample(i);
    }
    let mut times: Vec<_> = (0..31).map(&mut sample).collect();
    times.sort_by(f64::total_cmp);
    times[15]
}

fn main() {
    let view = View::tile(4, 8, 8, 512);
    let doc = json!({"version":8,"sources":{"g":source(0.)},
        "layers":[{"id":"points","source":"g","type":"circle","paint":{"circle-radius":5}}]});
    let compiled = CompiledStyle::compile(&doc.to_string()).unwrap();
    let patches = [0.5, 0.].map(|dx| json!([{"type":"update-geojson","id":"g","upsert":[point(5050,dx)]}]).to_string());
    let full = [0.5, 0.].map(|dx| {
        let mut next = doc.clone();
        next["sources"]["g"] = source(dx);
        next.to_string()
    });
    let mut a = Renderer::from_style(&compiled, view);
    let first = a.render().unwrap();
    for i in [0, 1] {
        a.apply_layer_edits_json(&patches[i]).unwrap();
        let image = a.render().unwrap();
        assert!(image == Renderer::new(&full[i], view).unwrap().render().unwrap());
        assert_eq!(first == image, i == 1);
    }
    for (name, edits) in [("feature", &patches), ("style", &full)] {
        let apply = |renderer: &mut Renderer, i: usize| {
            if name == "feature" {
                renderer.apply_layer_edits_json(&edits[i]).unwrap();
            } else {
                *renderer = Renderer::new(&edits[i], view).unwrap();
            }
        };
        let cold = median(|_| {
            let mut renderer = Renderer::from_style(&compiled, view);
            let start = Instant::now();
            apply(&mut renderer, 0);
            start.elapsed().as_secs_f64() * 1e6
        });
        let mut renderer = Renderer::from_style(&compiled, view);
        let mut measure = |draw| {
            median(|i| {
                let start = Instant::now();
                apply(&mut renderer, i % 2);
                if draw {
                    std::hint::black_box(renderer.render().unwrap());
                }
                start.elapsed().as_secs_f64() * 1e6
            })
        };
        println!(
            "{name}: {} bytes, first {cold:.1} us, warm {:.1} us, warm + render {:.1} us",
            edits[0].len(),
            measure(false),
            measure(true)
        );
    }
}
