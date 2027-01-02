//! Test host equivalents for a small subset of the GL JS harness's WebGL draws.

use ml2d_render::{LayerEdit, Renderer};
use serde_json::{Value, json};
use std::path::Path;

const TILES: &str = "local://tiles/";
const CONVERTED: &str = "local://tiles/converted/";

/// Only accept local templates for which prepare-mlt.mjs builds a sidecar.
pub(super) fn use_converted_tiles(style: &mut Value) {
    let Some(sources) = style.get_mut("sources").and_then(Value::as_object_mut) else { return };
    for src in sources.values_mut() {
        if src["type"] != "vector" || src["encoding"] != "mlt" {
            continue;
        }
        let Some([url]) = src["tiles"].as_array().map(Vec::as_slice) else { continue };
        let Some(path) = url.as_str().and_then(|s| s.strip_prefix(TILES)) else { continue };
        if matches!(path, "mlt/{z}/{x}/{y}.mlt" | "mlt-untessellated/{z}/{x}/{y}.mlt") {
            src["tiles"] = json!([format!("{CONVERTED}{path}.mvt")]);
            src.as_object_mut().unwrap().remove("encoding");
        }
    }
}

pub(super) fn original_tile(url: &str) -> Option<String> {
    let path = url.strip_prefix(CONVERTED)?.strip_suffix(".mvt")?;
    Some(format!("{TILES}{path}"))
}

pub(super) struct Borders {
    width: usize,
    tiles: Vec<(Option<String>, [f64; 2])>,
}

/// GL JS draws the tile ID and size near the top left, then a one-pixel
/// outline. Handle a single row of tiles when all label ink is off screen.
/// Keep views with visible labels, multiple sources or camera edits excluded.
pub(super) fn borders(style: &Value) -> Option<Borders> {
    let t = &style["metadata"]["test"];
    if t["debug"] != true
        || !t["operations"].is_null()
        || !unrotated(style)
        || t["pixelRatio"].as_f64().unwrap_or(1.) != 1.
        || !t["maxZoom"].is_null()
        || t["antialias"] == true
    {
        return None;
    }
    let sources = style["sources"].as_object()?;
    let (id, src) = sources.iter().next()?;
    if sources.len() != 1
        || !style["layers"].as_array()?.iter().any(|l| {
            l["source"] == *id
                && l["layout"]["visibility"].is_null()
                && l["minzoom"].is_null()
                && l["maxzoom"].is_null()
        })
        || !src["bounds"].is_null()
        || src["scheme"] == "tms"
        || src["tileSize"].as_f64().unwrap_or(512.) != 512.
    {
        return None;
    }
    let (template, maxzoom) = match src["type"].as_str()? {
        "geojson" => (None, 18.),
        "vector" => (Some(original_tile(src["tiles"][0].as_str()?)?), 22.),
        _ => return None,
    };
    let zoom = style["zoom"].as_f64()?;
    let z = zoom.floor().min(src["maxzoom"].as_f64().unwrap_or(maxzoom));
    let w = t["width"].as_u64().unwrap_or(512);
    let h = t["height"].as_u64().unwrap_or(512);
    if !(1.0..=22.).contains(&zoom)
        || z.fract() != 0.
        || z < src["minzoom"].as_f64().unwrap_or(0.)
        || !(1..=8192).contains(&w)
        || !(1..=8192).contains(&h)
    {
        return None;
    }
    let n = z.exp2();
    let side = 512. * (zoom - z).exp2();
    let lng = style["center"][0].as_f64()?;
    let lat = style["center"][1].as_f64()?;
    let x = (0.5 + lng / 360.) * n;
    let y = (0.5 - lat.to_radians().tan().asinh() / std::f64::consts::TAU) * n;
    let top = h as f64 * 0.5 - y.fract() * side;
    // Allow a generous 128 canvas pixels for 36px type, stroke and shadow.
    // GL JS scales its 512px overlay by 0.5 * overscaledZ / zoom.
    if !(0.0..n).contains(&y) || top + side * 0.125 >= 0. || top + side <= h as f64 {
        return None;
    }
    let mut tiles = Vec::new();
    let lo = (x - w as f64 * 0.5 / side).floor();
    let hi = (x + w as f64 * 0.5 / side).ceil();
    if lo < 0. || hi > n {
        return None;
    }
    for col in lo as u32..hi as u32 {
        let left = w as f64 * 0.5 + (col as f64 - x) * side;
        let url = template.as_ref().map(|s| {
            s.replace("{z}", &(z as u32).to_string())
                .replace("{x}", &col.to_string())
                .replace("{y}", &(y as u32).to_string())
        });
        tiles.push((url, [left, left + side]));
    }
    Some(Borders { width: w as usize, tiles })
}

impl Borders {
    pub(super) fn draw(&self, rgba: &mut [u8], assets: &Path) {
        for (url, edges) in &self.tiles {
            if let Some(url) = url
                && !super::local_path(url, assets).is_some_and(|p| p.is_file())
            {
                continue;
            }
            for &x in edges {
                if (0.0..self.width as f64).contains(&x) {
                    let i = 4 * x.floor() as usize;
                    for row in rgba.chunks_exact_mut(self.width * 4) {
                        row[i..i + 4].copy_from_slice(&[255, 0, 0, 255]);
                    }
                }
            }
        }
    }
}

fn unrotated(style: &Value) -> bool {
    ["bearing", "pitch", "roll"].iter().all(|k| style[k].is_null() || style[k].as_f64() == Some(0.))
        && (style["projection"].is_null() || style["projection"]["type"] == "mercator")
}

/// Static views where the terrain cannot displace the surface. Leave the
/// document intact so layers such as hillshade still use their own DEM.
pub(super) fn level_terrain(style: &Value) -> bool {
    let terrain = &style["terrain"];
    let Some(id) = terrain["source"].as_str().filter(|s| !s.is_empty()) else { return false };
    let dem = &style["sources"][id];
    if dem["type"] != "raster-dem" {
        return false;
    }
    if let Some(value) = terrain.get("exaggeration") {
        let Some(scale) = value.as_f64() else { return false };
        if scale <= 0. {
            return scale == 0.;
        }
    }

    // GL JS terrain tiles span twice the DEM tile size. For a top-down
    // Mercator view and DEM tiles >= 256 px, even the closest tile is at
    // most one zoom above the camera. Below minzoom there is no DEM to
    // sample. Require the viewport to fit without a minimum zoom clamp.
    let test = &style["metadata"]["test"];
    let Some(zoom) = style["zoom"].as_f64() else { return false };
    unrotated(style)
        && dem.get("url").is_none()
        && dem["tiles"].as_array().is_some_and(|tiles| !tiles.is_empty())
        && dem["tileSize"].as_f64().is_some_and(|size| size >= 256.)
        && zoom >= 0.
        && dem["minzoom"].as_f64().is_some_and(|min| zoom + 1. < min)
        && ["width", "height"].iter().all(|k| test[k].as_f64().unwrap_or(512.) <= 512. * zoom.exp2())
}

/// The harness's NullIsland shader draws one opaque red 20-device-pixel GL point.
/// Use a hard-edged polygon at the requested stack position. Limit this to a
/// centered, flat view showing at most one world, with no subsequent camera edits.
pub(super) fn null_island(style: &Value) -> Option<Value> {
    const ID: &str = "null-island";
    let t = &style["metadata"]["test"];
    let [op] = t["operations"].as_array()?.as_slice() else { return None };
    if op[0] != "addCustomLayer"
        || op[1] != ID
        || op.as_array()?.len() > 3
        || !unrotated(style)
        || !style["center"].is_null()
            && !matches!(style["center"].as_array().map(Vec::as_slice), Some([x,y])
                if x.as_f64() == Some(0.) && y.as_f64() == Some(0.))
        || !t["maxZoom"].is_null()
        || style["sources"].as_object()?.contains_key(ID)
    {
        return None;
    }
    let zoom = style["zoom"].as_f64().unwrap_or(0.);
    if !(0.0..=22.0).contains(&zoom) {
        return None;
    }
    let world = 512. * zoom.exp2();
    let ratio = t["pixelRatio"].as_f64().unwrap_or(1.);
    if ratio <= 0.
        || ["width", "height"].iter().any(|k| {
            let size = t[k].as_f64().unwrap_or(512.);
            size > world || size * ratio > 8192.
        })
    {
        return None;
    }
    let half = 10. / (world * ratio);
    let lon = 360. * half;
    let lat = (std::f64::consts::TAU * half).sinh().atan().to_degrees();
    let mut next = style.clone();
    next["metadata"]["test"].as_object_mut()?.remove("operations");
    next["sources"][ID] = json!({"type":"geojson","data":{"type":"Polygon",
        "coordinates":[[[-lon,-lat],[lon,-lat],[lon,lat],[-lon,lat],[-lon,-lat]]] }});
    let layers = next["layers"].as_array_mut()?;
    if layers.iter().any(|layer| layer["id"] == ID) {
        return None;
    }
    let index = match op.get(2) {
        Some(before) => layers.iter().position(|layer| layer["id"] == *before)?,
        None => layers.len(),
    };
    layers.insert(
        index,
        json!({"id":ID,"type":"fill","source":ID,
        "paint":{"fill-antialias":false,"fill-color":"red"}}),
    );
    Some(next)
}

fn opaque_background(bg: &Value) -> bool {
    bg["type"] == "background"
        && bg["layout"].is_null()
        && bg["minzoom"].is_null()
        && bg["maxzoom"].is_null()
        && bg["paint"].as_object().is_some_and(|p| p.len() == 1)
        && bg["paint"]["background-color"].as_str().is_some_and(|s| {
            s == "white"
                || s.strip_prefix('#')
                    .is_some_and(|hex| matches!(hex.len(), 3 | 6) && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        })
}

/// The inspector replaces the fragment shader and bypasses layer blending.
/// Keep patterns, outlines, fades and other layer kinds on the exclusion list.
pub(super) fn can_count_fragments(style: &Value) -> bool {
    let t = &style["metadata"]["test"];
    let Some((bg, layers)) = style["layers"].as_array().and_then(|ls| ls.split_first()) else { return false };
    t["showOverdrawInspector"] == true
        && t["operations"].is_null()
        && t["antialias"].is_null()
        && t["debug"].is_null()
        && unrotated(style)
        && opaque_background(bg)
        && layers.iter().all(|l| {
            let Some(id) = l["source"].as_str() else { return false };
            matches!(style["sources"][id]["type"].as_str(), Some("vector" | "geojson"))
                && match l["type"].as_str() {
                    Some("fill") => l["paint"]["fill-antialias"] == false && l["paint"]["fill-pattern"].is_null(),
                    Some("line") => {
                        ["line-pattern", "line-gradient", "line-dasharray"].iter().all(|key| l["paint"][key].is_null())
                    }
                    _ => false,
                }
        })
}

/// Only hard fill edges need per-sample coverage here. Require an opaque
/// backdrop so that resolving the rendered RGBA bytes is well defined.
pub(super) fn can_multisample(style: &Value) -> bool {
    let t = &style["metadata"]["test"];
    let Some((bg, layers)) = style["layers"].as_array().and_then(|ls| ls.split_first()) else { return false };
    t["antialias"] == true
        && t["operations"].is_null()
        && unrotated(style)
        && opaque_background(bg)
        && layers.iter().any(|l| l["type"] == "fill")
        && layers.iter().all(|l| {
            let Some(id) = l["source"].as_str() else { return false };
            let source = &style["sources"][id];
            let paint = &l["paint"];
            match l["type"].as_str() {
                Some("fill") => {
                    l["id"].is_string()
                        && source["type"] == "geojson"
                        && paint["fill-antialias"] == false
                        && paint["fill-translate"].is_null()
                        && paint["fill-pattern"].is_null()
                }
                Some("raster") => source["type"] == "raster" && paint["raster-fade-duration"] == 0,
                _ => false,
            }
        })
}

/// The four rotated-grid sample offsets in eighths of a device pixel. Move the
/// fill geometry only, leaving raster texture samples at pixel centers. Edits
/// are absolute so a second render on the same renderer starts at sample one.
pub(super) fn multisample(r: &mut Renderer, style: &Value, ratio: f64) -> Result<Vec<u8>, ml2d_render::Error> {
    let mut sums = Vec::<u16>::new();
    each_sample(r, style, ratio, |r| {
        let pixels = r.render()?;
        sums.resize(pixels.len(), 0);
        for (sum, v) in sums.iter_mut().zip(pixels) {
            *sum += u16::from(v);
        }
        Ok(())
    })?;
    Ok(sums.into_iter().map(|sum| ((sum + 2) / 4) as u8).collect())
}

/// Call `draw` for each of the four samples.
pub(super) fn each_sample(
    r: &mut Renderer,
    style: &Value,
    ratio: f64,
    mut draw: impl FnMut(&mut Renderer) -> Result<(), ml2d_render::Error>,
) -> Result<(), ml2d_render::Error> {
    for (x, y) in [(1, 3), (-3, 1), (3, -1), (-1, -3)] {
        let unit = 1. / (8. * ratio);
        let fills = style["layers"].as_array().unwrap().iter().filter(|l| l["type"] == "fill");
        r.apply_layer_edits(fills.map(|l| LayerEdit::Paint {
            id: l["id"].as_str().unwrap(),
            property: "fill-translate",
            value: json!([x as f64 * unit, y as f64 * unit]),
        }))?;
        draw(r)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_two_local_mlt_templates_are_converted() {
        let mut style = json!({"sources":{
            "a":{"type":"vector","encoding":"mlt","tiles":["local://tiles/mlt/{z}/{x}/{y}.mlt"]},
            "b":{"type":"vector","encoding":"mlt","tiles":["local://tiles/mlt-untessellated/{z}/{x}/{y}.mlt"]},
            "c":{"type":"vector","encoding":"mlt","tiles":["local://other/{z}/{x}/{y}.mlt"]},
            "d":{"type":"vector","tiles":["local://tiles/mlt/{z}/{x}/{y}.mlt"]}
        }});
        let originals = style["sources"].clone();
        use_converted_tiles(&mut style);
        for id in ["a", "b"] {
            let source = &style["sources"][id];
            assert!(source.get("encoding").is_none());
            let url = source["tiles"][0].as_str().unwrap();
            assert_eq!(original_tile(url).as_deref(), originals[id]["tiles"][0].as_str());
        }
        for id in ["c", "d"] {
            assert_eq!(style["sources"][id], originals[id]);
        }
        assert!(original_tile("local://tiles/1-1-1.mvt").is_none());
    }

    #[test]
    fn draw_one_column_and_keep_views_with_visible_labels_excluded() {
        let mut s = json!({"sources":{"data":{"type":"geojson"}},"center":[0.5,30],"zoom":1,
            "metadata":{"test":{"debug":true,"width":64,"height":64}},
            "layers":[{"type":"circle","source":"data"}]});
        let mut pixels = vec![0; 64 * 64 * 4];
        borders(&s).unwrap().draw(&mut pixels, Path::new("."));
        for row in pixels.as_chunks::<{ 64 * 4 }>().0 {
            assert_eq!(row.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count(), 1);
            assert_eq!(&row[30 * 4..31 * 4], &[255, 0, 0, 255]);
        }
        s["center"] = json!([0.5, 0]);
        assert!(borders(&s).is_none());
        s["center"] = json!([0.5, -12]);
        assert!(borders(&s).is_none());
        s["center"] = json!([0.5, 30]);
        s["bearing"] = json!(1);
        assert!(borders(&s).is_none());
    }

    #[test]
    fn reject_overdraw_for_unsupported_shaders_and_edits() {
        let mut s = json!({"sources":{"data":{"type":"vector"}},
            "metadata":{"test":{"showOverdrawInspector":true}},
            "layers":[{"type":"background","paint":{"background-color":"white"}},
                      {"type":"line","id":"l","source":"data"}]});
        assert!(can_count_fragments(&s));
        s["layers"][1]["paint"] = json!({"line-dasharray":[2,1]});
        assert!(!can_count_fragments(&s));
        s["layers"][1] = json!({"type":"fill","id":"f","source":"data"});
        assert!(!can_count_fragments(&s));
        s["layers"][1]["paint"] = json!({"fill-antialias":false,"fill-layer-blend":"multiply"});
        assert!(can_count_fragments(&s));
        s["metadata"]["test"]["operations"] = json!([["setZoom", 1]]);
        assert!(!can_count_fragments(&s));
    }

    #[test]
    fn point_preserves_order_and_rejects_other_custom_draws() {
        let mut s = json!({"sources":{},"layers":[{"id":"a"},{"id":"b"}],
            "metadata":{"test":{"operations":[["addCustomLayer","null-island","b"]]}}});
        let next = null_island(&s).unwrap();
        assert_eq!(next["layers"][1]["id"], "null-island");
        assert_eq!(next["layers"][2]["id"], "b");
        assert!(next["metadata"]["test"]["operations"].is_null());
        for op in [json!(["addCustomLayer", "null-island", "absent"]), json!(["addCustomLayer", "unbind"])] {
            s["metadata"]["test"]["operations"][0] = op;
            assert!(null_island(&s).is_none());
        }
        s["metadata"]["test"]["operations"] = json!([["addCustomLayer", "null-island"], ["setZoom", 1]]);
        assert!(null_island(&s).is_none());
    }

    #[test]
    fn sampling_requires_static_hard_edges_over_opaque_background() {
        let s = json!({"sources":{"data":{"type":"geojson"}},"metadata":{"test":{"antialias":true}},
            "layers":[{"type":"background","paint":{"background-color":"#123456"}},
                      {"type":"fill","source":"data","id":"f","paint":{"fill-antialias":false}}]});
        assert!(can_multisample(&s));
        for (pointer, change) in [
            ("/layers/0/paint/background-color", json!("#fff0")),
            ("/layers/1/paint", json!({"fill-antialias":false,"fill-translate":[1,2]})),
            ("/layers/1/paint/fill-antialias", json!(true)),
            ("/layers/1/type", json!("line")),
        ] {
            let mut other = s.clone();
            *other.pointer_mut(pointer).unwrap() = change;
            assert!(!can_multisample(&other));
        }
    }
}
