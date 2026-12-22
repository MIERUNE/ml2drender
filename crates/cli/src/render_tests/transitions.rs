//! Sample a batch of literal paint transitions at GL JS fixture times.
//! Each sample becomes an ordinary edit batch and draw on the same renderer.
use ml2drender::expression::{
    EvalContext,
    color::{Color, ColorSpace},
    style::{CompiledLayers, LayerType},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Copy)]
struct Timing {
    delay: f64,
    duration: f64,
}

impl Timing {
    fn overlay(mut self, spec: Option<&Value>) -> Option<Self> {
        if let Some(spec) = spec {
            for (key, value) in spec.as_object()? {
                let ms = value.as_f64().filter(|n| *n >= 0.)?;
                match key.as_str() {
                    "duration" => self.duration = ms,
                    "delay" => self.delay = ms,
                    _ => return None,
                }
            }
        }
        Some(self)
    }

    fn progress(self, elapsed: f64) -> f64 {
        if elapsed < self.delay {
            return 0.;
        }
        if self.duration == 0. || elapsed >= self.delay + self.duration {
            return 1.;
        }
        // GL JS easeCubicInOut.
        let t = (elapsed - self.delay) / self.duration;
        if t < 0.5 { 4. * t * t * t } else { 1. - 4. * (1. - t).powi(3) }
    }
}

enum Paint {
    Color(Color, Color),
    Translate([f64; 2], [f64; 2]),
    Outline(Value),
}

impl Paint {
    fn parse(layer: &Value, key: &str, target: &Value) -> Option<Self> {
        let ty = LayerType::parse(layer["type"].as_str()?);
        let defaults = CompiledLayers::with_defaults("", ty, "");
        let default = defaults[0].paint_properties().get(key)?.evaluate(&EvalContext::at_zoom(0.));
        let from = layer["paint"].get(key);
        if key.ends_with("-translate") {
            let pair = |v: &Value| {
                let [x, y] = v.as_array()?.as_slice() else { return None };
                Some([x.as_f64()?, y.as_f64()?])
            };
            let start = match from {
                Some(v) => pair(v)?,
                None => pair(&default.to_json())?,
            };
            return Some(Self::Translate(start, pair(target)?));
        }
        if !key.ends_with("-color") || matches!(key, "heatmap-color" | "color-relief-color") {
            return None;
        }
        let end = Color::parse(target.as_str()?)?;
        let start = match from {
            Some(v) => Color::parse(v.as_str()?)?,
            // GL JS keeps an unset outline tied to fill-color throughout interpolation.
            None if key == "fill-outline-color" => return Some(Self::Outline(target.clone())),
            None => *default.as_color()?,
        };
        Some(Self::Color(start, end))
    }

    fn at(&self, elapsed: f64, timing: Timing) -> Value {
        let t = timing.progress(elapsed);
        match self {
            Self::Color(start, end) => {
                let [r, g, b, a] = Color::interpolate(start, end, t, ColorSpace::Rgb).rgba();
                // Preserve fractional channels until the renderer quantizes the framebuffer.
                json!(["rgba", r * 255., g * 255., b * 255., a])
            }
            Self::Translate(a, b) => json!([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]),
            Self::Outline(end) => {
                // GL JS releases the prior value strictly after the end of a transition.
                let until = timing.delay + timing.duration;
                if until == 0. || elapsed > until { end.clone() } else { Value::Null }
            }
        }
    }
}

/// Only consume the clock when paint is its sole user. Unsupported timelines
/// retain their original operations and go through the ordinary exclusions.
pub(super) fn sample(style: &Value) -> Option<Vec<Value>> {
    let test = &style["metadata"]["test"];
    let ops = test["operations"].as_array()?;
    if test.get("fadeDuration").is_some_and(|v| v.as_f64() != Some(0.)) {
        return None;
    }
    let first = ops.iter().position(|op| op[0] != "wait" || op.get(1).is_some())?;
    let (leading, rest) = ops.split_at(first);
    let count = rest.iter().take_while(|op| op[0] == "setPaintProperty").count();
    let (edits, waits) = rest.split_at(count);
    if edits.is_empty() || waits.first()?[0] != "wait" || waits[0][1].as_f64()? != 0. {
        return None;
    }
    let layers = style["layers"].as_array()?;
    if layers.iter().any(|l| l["type"] == "raster") {
        return None;
    }
    let root = Timing { duration: 300., delay: 0. }.overlay(style.get("transition"))?;
    let mut changes = BTreeMap::new();
    for edit in edits {
        let [_, id, name, value] = edit.as_array()?.as_slice() else { return None };
        let name = name.as_str()?;
        let key = name.strip_suffix("-transition").unwrap_or(name);
        let (target, spec) = changes.entry((id.as_str()?, key)).or_insert((None, None));
        let slot = if name == key { target } else { spec };
        if slot.replace(value).is_some() {
            return None;
        }
    }
    let mut batch = Vec::new();
    for ((id, key), (target, spec)) in changes {
        let layer = layers.iter().find(|l| l["id"] == id && l.get("ref").is_none())?;
        let timing = root.overlay(spec.or_else(|| layer["paint"].get(format!("{key}-transition"))))?;
        batch.push((id, key, Paint::parse(layer, key, target?)?, timing));
    }
    let mut samples = leading.to_vec();
    let mut elapsed = 0.;
    for wait in waits {
        let [op, ms] = wait.as_array()?.as_slice() else { return None };
        if op != "wait" {
            return None;
        }
        elapsed += ms.as_f64().filter(|v| *v >= 0.)?;
        for (id, key, paint, timing) in &batch {
            samples.push(json!(["setPaintProperty", id, key, paint.at(elapsed, *timing)]));
        }
        samples.push(json!(["wait"]));
    }
    Some(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_clock_drives_the_whole_batch_with_per_property_timing() {
        let style = json!({
            "transition":{"delay":10,"duration":400},
            "layers":[{"id":"f","type":"fill","paint":{
                "fill-color-transition":{"duration":100},
                "fill-translate-transition":{"delay":500}
            }}],
            "metadata":{"test":{"operations":[
                ["setPaintProperty","f","fill-translate-transition",{"duration":200}],
                ["setPaintProperty","f","fill-translate",[16,-8]],
                ["setPaintProperty","f","fill-color","red"],
                ["wait",0], ["wait",10], ["wait",25], ["wait",50], ["wait",125]
            ]}}
        });
        let ops = sample(&style).unwrap();
        assert_eq!(ops.len(), 15);
        for [color, translate, wait] in ops.as_chunks::<3>().0 {
            assert_eq!(color[2], "fill-color");
            assert_eq!(translate[2], "fill-translate");
            assert_eq!(wait, &json!(["wait"]));
        }
        assert_eq!(ops[0][3], json!(["rgba", 0.0, 0.0, 0.0, 1.0]));
        assert_eq!(ops[3][3], ops[0][3]);
        assert_eq!(ops[6][3][1], 255. / 16.);
        assert_eq!(ops[9][3][1], 255. * 15. / 16.);
        assert_eq!(ops[7][3], json!([0.125, -0.0625]));
        assert_eq!(ops[13][3], json!([16.0, -8.0]));
    }

    #[test]
    fn unsupported_edits_and_shared_clocks_stay_excluded() {
        let change = json!(["setPaintProperty", "bg", "background-color", "red"]);
        let style = json!({"layers":[{"id":"bg","type":"background"}],
            "metadata":{"test":{"operations":[change,["wait",0],["wait",150]]}}});
        assert!(sample(&style).is_some());
        for ops in [
            json!([change, ["wait", 150]]),
            json!([change, ["wait", 0], ["wait", -1]]),
            json!([change, ["wait", 0], ["setZoom", 4]]),
            json!([change, ["wait", 0], change]),
            json!([change, change, ["wait", 0]]),
            json!([["setPaintProperty", "bg", "background-color", ["get", "color"]], ["wait", 0]]),
            json!([["setPaintProperty","bg","background-color-transition",{"delay":-1}],change,["wait",0]]),
        ] {
            let mut unsupported = style.clone();
            unsupported["metadata"]["test"]["operations"] = ops;
            assert!(sample(&unsupported).is_none());
            assert!(super::super::exclusion(&json!({}), &unsupported).is_some());
        }
        let mut fading = style.clone();
        fading["metadata"]["test"]["fadeDuration"] = json!(300);
        assert!(sample(&fading).is_none());
        let mut raster = style;
        raster["layers"][0]["type"] = json!("raster");
        assert!(sample(&raster).is_none());
    }
}
