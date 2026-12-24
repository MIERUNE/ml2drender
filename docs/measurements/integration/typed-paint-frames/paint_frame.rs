use ml2drender::{Renderer, View, paint_probe};
use serde_json::json;
use std::{collections::BTreeMap, hint::black_box, time::Instant};

type Tiles = BTreeMap<String, Vec<u8>>;

fn style(raw: bool) -> String {
    json!({
        "version":8,
        "sources":{"local":{"type":"vector","maxzoom":13,"tiles":["https://tiles.invalid/{z}/{x}/{y}.mvt"]}},
        "layers":[
            {"id":"base","type":"background","paint":{"background-color":"#eef2f5"}},
            {"id":"streets","type":"line","source":"local","source-layer":"road",
             "filter":["==",["geometry-type"],"LineString"],
             "layout":{"line-join":"miter","line-miter-limit":if raw {2} else {5}},
             "paint":{
                 "line-opacity":["case",["has","oneway"],0.8,1.0],
                 "line-width":["match",["get","class"],"motorway",2.5,"primary",2.0,1.25],
                 "line-color":["match",["get","structure"],"bridge","#f0c137","tunnel","#9d76a7","#285772"],
                 "line-blur":["case",["==",["get","type"],"service"],0.1,0.0]
             }}
        ]
    }).to_string()
}

fn main() {
    let root = std::env::args().nth(1).unwrap();
    let mut tiles = Tiles::new();
    for x in 2098..=2102 {
        for y in 3042..=3047 {
            let b = std::fs::read(format!("{root}/13-{x}-{y}.mvt")).unwrap();
            tiles.insert(format!("https://tiles.invalid/13/{x}/{y}.mvt"), b);
        }
    }
    let mut start = View::tile(13, 2099, 3044, 512);
    start.tiled = false;
    let mut path = vec![start; 5];
    for i in 1..=8 {
        let mut v = start;
        v.center[0] += 360. / 8192. * i as f64 * 0.25;
        path.push(v);
    }
    for i in 1..=8 {
        let mut v = path[12];
        v.zoom += 0.25 * i as f64;
        path.push(v);
    }
    let orders = [
        [0, 1, 2],
        [2, 1, 0],
        [1, 2, 0],
        [0, 2, 1],
        [2, 0, 1],
        [1, 0, 2],
    ];
    println!("layout,round,scan_ms,columns_values_ms,columns_direct_ms,rows,requests");
    for raw in [true, false] {
        let style = style(raw);
        let layout = if raw { "raw" } else { "tess" };
        let run = |mode: usize, check: bool| {
            let mut rendered = Vec::new();
            let mut requests = 0;
            paint_probe::start(mode, check);
            let mut renderer = Renderer::new(&style, start).unwrap();
            let t = Instant::now();
            for &v in &path {
                renderer.set_view(v);
                for _ in 0..16 {
                    let needs = renderer.needs();
                    if needs.is_empty() {
                        break;
                    }
                    for item in needs {
                        let data = tiles.get(&item.url).expect("tile outside Chicago fixture");
                        renderer.provide(&item.url, Some(data));
                        requests += 1;
                    }
                }
                let img = renderer.render().unwrap();
                if check {
                    rendered.extend(img);
                } else {
                    black_box(img);
                }
            }
            let ms = t.elapsed().as_secs_f64() * 1000.;
            let (visits, words) = paint_probe::finish();
            (ms, requests, visits, words, rendered)
        };
        let (_, n, counts, words, rgba) = run(0, true);
        assert_eq!(rgba.len(), 21 * 512 * 512 * 4);
        assert!(n > 0 && rgba.chunks_exact(4).any(|p| p != &rgba[0..4]));
        let rows = counts.0 + counts.1;
        assert!(rows > 0 && words.len() as u64 == rows * 11);
        assert_eq!(if raw { counts.1 } else { counts.0 }, 0, "check line path");
        for m in [1, 2] {
            let (_, req, seen, got, pix) = run(m, true);
            assert_eq!((n, counts), (req, seen));
            assert!(words == got, "different paint bits or row order");
            assert!(rgba == pix, "different frame pixels");
        }
        eprintln!("{layout}: {rows} rows, {n} tile requests, identical paint and pixels");
        for i in 0..36 {
            let mut times = [0.; 3];
            for m in orders[i % 6] {
                let (ms, req, _, _, _) = run(m, false);
                assert_eq!(n, req);
                times[m] = ms;
            }
            if i >= 6 {
                println!(
                    "{layout},{},{:.6},{:.6},{:.6},{rows},{n}",
                    i - 5,
                    times[0],
                    times[1],
                    times[2]
                );
            }
        }
    }
}
