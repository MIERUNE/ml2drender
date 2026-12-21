//! Offline input shared by the test-only cache probe and both timing builds.
use super::{Renderer, View};
use serde_json::json;

pub(crate) fn synthetic_glyph_range(chars: &[char], width: u8, height: u8, top: i8, advance: u8) -> Vec<u8> {
    let varint = |mut v: u64| {
        let mut out = Vec::new();
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
        out
    };
    let bytes_field = |field: u8, data: &[u8]| {
        let mut out = vec![(field << 3) | 2];
        out.extend(varint(data.len() as u64));
        out.extend_from_slice(data);
        out
    };
    let zigzag = |v: i8| ((v as i16 as u16) << 1) ^ ((v as i16 >> 15) as u16);
    let bw = width as usize + 6;
    let bh = height as usize + 6;
    let mut bitmap = vec![0u8; bw * bh];
    for y in 3..3 + height as usize {
        for x in 3..3 + width as usize {
            bitmap[y * bw + x] = 255;
        }
    }
    let mut stack_body = Vec::new();
    for &c in chars {
        let mut g = Vec::new();
        g.push(1 << 3);
        g.extend(varint(c as u64));
        g.extend(bytes_field(2, &bitmap));
        g.extend([3 << 3, width, 4 << 3, height, 5 << 3, 0, 6 << 3]);
        g.extend(varint(zigzag(top) as u64));
        g.extend([7 << 3, advance]);
        stack_body.extend(bytes_field(3, &g));
    }
    bytes_field(1, &stack_body)
}

#[derive(Clone, Copy)]
pub struct Step {
    pub phase: &'static str,
    pub view: View,
    pub state: Option<&'static str>,
    pub time: Option<f64>,
}

pub struct Scene {
    pub style: String,
    pub steps: Vec<Step>,
    glyphs: Vec<u8>,
}

impl Scene {
    pub fn new() -> Self {
        let mut features = Vec::new();
        let mut steps = Vec::new();
        let mut chars = Vec::new();
        // One source tile per stop. A return along the same row outlives the
        // tile budget and distinguishes hits from rebuilds after eviction.
        let view = |i: u32| View { width: 192, height: 160, tiled: false, ..View::tile(5, 9 + i, 15, 512) };
        for i in 0..13 {
            let [x, y] = view(i).center;
            let c = (b'A' + i as u8) as char;
            chars.push(c);
            for (kind, coords) in [
                ("Point", json!([x, y])),
                ("LineString", json!([[x - 1., y - 1.], [x, y], [x + 1., y + 1.]])),
                (
                    "Polygon",
                    json!([[[x - 1., y - 1.], [x + 1., y - 1.], [x + 1., y + 1.], [x - 1., y + 1.], [x - 1., y - 1.]]]),
                ),
            ] {
                features.push(json!({"type":"Feature","geometry":{"type":kind,"coordinates":coords},
                    "properties":{"name":c.to_string()}}));
            }
        }
        let style = json!({
            "version":8, "glyphs":"/font/{fontstack}/{range}",
            "projection":{"type":["step",["zoom"],"vertical-perspective",4,"mercator"]},
            "state":{"ink":{"default":"#34789a"},"unused":{"default":0}},
            "sources":{"g":{"type":"geojson","data":{"type":"FeatureCollection","features":features}}},
            "layers":[
                {"id":"area","source":"g","type":"fill","filter":["==",["geometry-type"],"Polygon"],
                    "paint":{"fill-color":["global-state","ink"]}},
                {"id":"road","source":"g","type":"line","filter":["==",["geometry-type"],"LineString"],
                    "paint":{"line-width":3}},
                {"id":"label","source":"g","type":"symbol","filter":["==",["geometry-type"],"Point"],
                    "layout":{"text-field":["get","name"],"text-font":["Local"],"text-size":18}},
                {"id":"detail","source":"g","type":"symbol","filter":["==",["geometry-type"],"Point"],"minzoom":5.5,
                    "layout":{"text-field":["get","name"],"text-font":["Local"],"text-offset":[0,2],"text-size":16}}
            ]
        })
        .to_string();
        let first = Step { phase: "cold", view: view(0), state: None, time: None };
        steps.push(first);
        steps.push(Step { phase: "warm", ..first });
        steps.push(Step { phase: "unrelated", state: Some(r#"{"unused":1}"#), ..first });
        steps.push(Step { phase: "paint", state: Some(r#"{"ink":"red"}"#), ..first });
        steps.push(Step { phase: "reset", ..first });
        for i in 1..13 {
            steps.push(Step { phase: "pan", view: view(i), ..first });
        }
        for i in (0..12).rev() {
            steps.push(Step { phase: "return", view: view(i), ..first });
        }
        // Monotonic time in fade durations, even when the zoom reverses.
        for (i, z) in [5., 5.6, 5.65, 5.3, 5.1, 5.6, 5.6, 5.6, 5.6, 5.6, 5.6, 5.6, 5.6].into_iter().enumerate() {
            steps.push(Step {
                phase: "fade",
                view: View { zoom: z, ..first.view },
                time: Some(i as f64 / 5.),
                ..first
            });
        }
        for lng in [-10., 0., 10., 0., -10.] {
            steps.push(Step { phase: "globe", view: View { zoom: 2., center: [lng, 5.], ..first.view }, ..first });
        }
        Self { style, steps, glyphs: synthetic_glyph_range(&chars, 16, 16, 16, 18) }
    }

    pub fn renderer(&self) -> Renderer {
        Renderer::new(&self.style, self.steps[0].view).unwrap()
    }

    pub fn frame(&self, r: &mut Renderer, step: Step) -> (Vec<u8>, bool) {
        r.set_view(step.view);
        r.set_global_state_json(step.state).unwrap();
        for request in r.needs() {
            assert!(request.url.starts_with("/font/"));
            r.provide(&request.url, Some(&self.glyphs));
        }
        assert!(r.needs().is_empty());
        r.render_frame(0, step.time).unwrap()
    }
}
