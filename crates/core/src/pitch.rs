//! CPU snapshots of a pitched Mercator map. Flat layers share a ground image up to
//! the next extrusion. Roofs and walls rasterize directly into the output.

use crate::{
    Error, FrameTiles, LayerPass, LayerType, Renderer, Resource, View, layer_draw::FullDraw, render::raster::Target,
};

/// Experimental CPU renderer for static Web Mercator views with camera pitch.
///
/// Uses the same resource loop as [Renderer]. The camera tilts away from vertical
/// towards the top of the map. Labels and circles are painted on the ground.
/// For independent XYZ tiles, use [Renderer] at zero pitch.
pub struct PitchedRenderer {
    inner: Renderer,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Camera {
    pub size: [usize; 2],
    pub degrees: f64,
    pub sin: f64,
    pub cos: f64,
    pub focal: f64,
    /// Camera target in the output and in the larger, flat ground image.
    pub center: [f64; 2],
    pub focus: [f64; 2],
}

impl Camera {
    fn new(size: [usize; 2], degrees: f64, margin: f64) -> Result<Self, Error> {
        let (sin, cos) = degrees.to_radians().sin_cos();
        let center = size.map(|n| n as f64 * 0.5);
        let focal = 3. * center[1];
        // The top edge is farthest away. Include a texel for bilinear filtering
        // and retain the original pixel phase even for odd viewport dimensions.
        let scale = 1. / (1. - sin / (3. * cos));
        let far = [center[0] * scale, center[1] * scale / cos];
        let focus = [0, 1].map(|i| center[i] + (far[i] - center[i] + margin).ceil() + 1.);
        // Bound the extra premultiplied ground buffer to 64 MiB on Wasm as well as native.
        if size.contains(&0) || 4. * focus[0] * focus[1] > 16_777_216. {
            return Err(Error::Unsupported("CPU pitch needs a nonempty ground image of at most 16 megapixels".into()));
        }
        Ok(Self { size, degrees, sin, cos, focal, center, focus })
    }

    /// Ground intercepts in a screen row form an arithmetic progression.
    pub fn row(&self, y: f64) -> ([f64; 2], f64) {
        let dy = y - self.center[1];
        let scale = self.cos / (self.cos + dy * self.sin / self.focal);
        ([self.focus[0] - self.center[0] * scale, self.focus[1] + dy * scale / self.cos], scale)
    }

    /// Ground positions that can receive shadows. A point on a visible wall
    /// lies on the ray between the camera and its intercept with the ground.
    pub(crate) fn receivers(&self) -> [[f64; 2]; 5] {
        let ([l, top], _) = self.row(0.);
        let ([r, bottom], _) = self.row(self.size[1] as f64);
        let [x, y] = self.focus;
        let eye = (y + self.focal * self.sin).max(bottom);
        [[l, top], [2. * x - l, top], [2. * x - r, bottom], [x, eye], [r, bottom]]
    }

    fn composite(&self, ground: &Target, out: &mut Target) {
        for (y, row) in out.px.chunks_exact_mut(out.w).enumerate() {
            let ([left, v], step) = self.row(y as f64 + 0.5);
            let start = if cfg!(simd) { row.len() / 4 * 4 } else { 0 };
            #[cfg(simd)]
            {
                let groups = row.as_chunks_mut::<4>().0;
                fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                    crate::render::pitch_row(simd,ground,groups,left,step,v-0.5);
                });
            }
            for (x, p) in row.iter_mut().enumerate().skip(start) {
                let u = left + (x as f64 + 0.5) * step;
                *p = crate::render::raster::blend_pixel(*p, crate::reproject::sample(ground, u - 0.5, v - 0.5));
            }
        }
    }
}

impl PitchedRenderer {
    /// Create a static camera. Pitch is measured in degrees in 0..=60.
    pub fn new(style_json: &str, view: View, pitch: f64) -> Result<Self, Error> {
        if !(0.0..=60.).contains(&pitch) {
            return Err(Error::Unsupported("CPU pitch must be in 0..=60 degrees".into()));
        }
        if pitch != 0. && (view.tiled || !view.pixel_ratio.is_finite() || view.pixel_ratio <= 0.) {
            return Err(Error::Unsupported("CPU pitch requires a non-tiled view with positive pixel ratio".into()));
        }
        let mut inner = Renderer::new(style_json, view)?;
        if pitch != 0. {
            if inner.active_warp().is_some() || inner.transform.identity {
                return Err(Error::Unsupported("CPU pitch requires Web Mercator".into()));
            }
            let ratio = view.pixel_ratio;
            let size = [view.width, view.height].map(|n| (f64::from(n) * ratio).round() as usize);
            let camera = Camera::new(size, pitch, (f64::from(view.margin) * ratio).round())?;
            inner.transform.cover_ground(camera);
            inner.set_keep_buckets(false);
        }
        Ok(Self { inner })
    }

    /// Return missing resources for the expanded ground cover.
    pub fn needs(&self) -> Vec<Resource> {
        self.inner.needs()
    }

    /// Supply a requested resource, or None when it is missing.
    pub fn provide(&mut self, url: &str, bytes: Option<&[u8]>) {
        self.inner.provide(url, bytes);
    }

    /// Return straight RGBA8 at the requested output dimensions.
    pub fn render(&mut self) -> Result<Vec<u8>, Error> {
        let r = &mut self.inner;
        if r.transform.pitch.is_none() {
            return r.render();
        }
        if !r.frame_needs().is_empty() {
            return Err(Error::NotReady);
        }
        r.glyphs.store.settle();
        r.evict(r.clock);
        let camera = r.transform.pitch.as_deref().unwrap();
        let [w, h] = camera.size;
        let [gw, gh] = r.transform.pixel_size();
        let mut out = Target::new(w, h);
        let mut ground = None;
        let ctx = r.ctx();
        let mut frame = FrameTiles::default();
        let eval = r.eval_context(r.transform.zoom);
        let visible: Vec<_> = r.style.layers.iter().map(|l| !l.is_hidden(&eval)).collect();
        let placed = r.place_symbols(&ctx, &mut frame, false);
        let mut full = FullDraw {
            opaque: &vec![false; visible.len()],
            placement_margin: 0.,
            warp: None,
            warped_pending: false,
            heatmaps: Vec::new(),
            last_bucket_use: r.last_bucket_use(&visible),
            index: None,
            padding: &mut [],
            #[cfg(feature = "scene-capture")]
            scene: None,
        };
        for (i, layer) in r.style.layers.iter().enumerate() {
            if !visible[i] {
                continue;
            }
            let target = if layer.layer_type() == &LayerType::FillExtrusion {
                // Release the ground before allocating the shadow field.
                if let Some(image) = ground.take() {
                    camera.composite(&image, &mut out);
                }
                &mut out
            } else {
                ground.get_or_insert_with(|| Target::new(gw, gh))
            };
            let raster = if layer.layer_type() == &LayerType::Raster {
                r.raster_input(layer, &ctx).map(|(source, params)| (source, params, r.layer_blend(layer)))
            } else {
                None
            };
            r.draw_layer(
                target,
                &ctx,
                &mut frame,
                &placed,
                i,
                layer,
                None,
                LayerPass::Full { draw: &mut full, raster: raster.as_ref() },
            );
            // No opaque prepass on the ground, so heatmaps never need replay.
            full.heatmaps.clear();
        }
        if let Some(image) = ground {
            camera.composite(&image, &mut out);
        }
        out.finish_clip(false);
        Ok(out.px.into_flattened())
    }
}

/// Clip a triangle to positive camera depth before perspective division.
/// The fourth component (a wall or light varying) follows each cut.
pub(crate) fn clip_near(triangle: [[f64; 4]; 3], near: f64, mut emit: impl FnMut([[f64; 4]; 3])) {
    let mut clipped = [[0.; 4]; 4];
    let mut count = 0;
    let mut last = triangle[2];
    for p in triangle {
        if (p[2] >= near) != (last[2] >= near) {
            let t = (near - last[2]) / (p[2] - last[2]);
            clipped[count] = std::array::from_fn(|i| last[i] + t * (p[i] - last[i]));
            count += 1;
        }
        if p[2] >= near {
            clipped[count] = p;
            count += 1;
        }
        last = p;
    }
    for i in 2..count {
        emit([clipped[0], clipped[i - 1], clipped[i]]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn view() -> View {
        View { zoom: 16., tiled: false, ..View::tile(0, 0, 0, 192) }
    }

    fn block(y: f64, h: f64, color: &str) -> Value {
        // Coordinates in ground pixels, centered on the equator at zoom 16.
        let scale = 360. / (512. * 65536.);
        let (w, north, south) = (18. * scale, (8. - y) * scale, (-8. - y) * scale);
        json!({"type":"Feature", "properties":{"h":h,"color":color},
            "geometry":{"type":"Polygon","coordinates":[[[-w,north],[w,north],[w,south],[-w,south],[-w,north]]]}})
    }

    fn town(features: Vec<Value>) -> Value {
        json!({"version":8,
            "sources":{"town":{"type":"geojson","data":{"type":"FeatureCollection","features":features}}},
            "layers":[{"id":"b","type":"fill-extrusion","source":"town","paint":{
                "fill-extrusion-height":["get","h"],"fill-extrusion-color":["get","color"]}}]})
    }

    fn render(style: &Value, view: View, angle: f64) -> Vec<u8> {
        let mut r = PitchedRenderer::new(&style.to_string(), view, angle).unwrap();
        assert!(r.needs().is_empty());
        r.render().unwrap()
    }

    #[test]
    fn ground_rows_match_scalar_bilinear_over_partial_alpha_and_tails() {
        use crate::render::raster::blend_pixel;
        for pitch in [0.1, 32., 50., 60.] {
            for w in [1, 4, 7, 79, 108] {
                let camera = Camera::new([w, 41], pitch, 0.).unwrap();
                let [gw, gh] = camera.focus.map(|v| (v * 2.) as usize);
                let mut src = Target::new(gw, gh);
                for (i, p) in src.px.iter_mut().enumerate() {
                    let a = [0, 67, 128, 255, 255][i / 5 % 5];
                    *p = [(i * 13) as u8 & a, (i * 31) as u8 & a, a / 2, a];
                }
                let bg = [25, 73, 19, 149];
                let mut out = Target::cleared(w, 41, bg);
                camera.composite(&src, &mut out);
                for (y, row) in out.px.chunks_exact(w).enumerate() {
                    let ([left, v], step) = camera.row(y as f64 + 0.5);
                    for (x, &p) in row.iter().enumerate() {
                        let u = left + (x as f64 + 0.5) * step;
                        let expected = blend_pixel(bg, crate::reproject::sample(&src, u - 0.5, v - 0.5));
                        assert_eq!(p, expected, "{pitch}° {w} at {x},{y}");
                    }
                }
            }
        }
    }

    #[test]
    fn all_roof_shapes_have_distinct_pitched_images() {
        let mut style = town(vec![block(0., 40., "#aaccee")]);
        style["layers"][0]["paint"]["fill-extrusion-roof-height"] = json!(12);
        let mut images = Vec::new();
        for shape in [
            "flat",
            "gabled",
            "gambrel",
            "saltbox",
            "hipped",
            "half_hipped",
            "mansard",
            "round",
            "dome",
            "skillion",
            "pyramidal",
        ] {
            style["layers"][0]["layout"] = json!({"fill-extrusion-roof-shape":shape});
            let pixels = render(&style, View { bearing: 23., ..view() }, 50.);
            assert!(!images.contains(&pixels), "{shape}");
            images.push(pixels);
        }
    }

    #[test]
    fn cropped_shadow_strips_match_uncropped_ones() {
        let mut style =
            town(vec![block(-140., 70., "#deb887"), block(-9., 42., "#ccddee"), block(85., 36., "#e8b2ac")]);
        style["layers"][0]["paint"]["fill-extrusion-ambient-occlusion-ground-intensity"] = json!(0.6);
        style["layers"][0]["paint"]["fill-extrusion-ambient-occlusion-ground-radius"] = json!(6);
        style["layers"][0]["layout"] = json!({"fill-extrusion-roof-shape":"mansard"});
        style["layers"]
            .as_array_mut()
            .unwrap()
            .insert(0, json!({"id":"bg","type":"background","paint":{"background-color":"#fff"}}));
        for (angle, bearing, sun) in [(10., 0., 30.), (45., 29., 163.), (60., -43., 220.)] {
            style["light"] = json!({"anchor":"map","position":[1.5,sun,70.],"shadow-intensity":0.8});
            let view = View { bearing, ..view() };
            let mut reference = PitchedRenderer::new(&style.to_string(), view, angle).unwrap();
            reference.inner.set_keep_buckets(true);
            assert!(render(&style, view, angle) == reference.render().unwrap(), "{angle} {bearing} {sun}");
        }
    }

    #[test]
    fn ground_ao_without_cast_shadows_only_darkens_the_ground() {
        let mut style = town(vec![block(0., 36., "#deb887")]);
        style["light"] = json!({"position":[1.5,245.,52.],"shadow-intensity":0.});
        style["layers"][0]["layout"] = json!({"fill-extrusion-roof-shape":"gabled"});
        style["layers"]
            .as_array_mut()
            .unwrap()
            .insert(0, json!({"id":"bg","type":"background","paint":{"background-color":"#fff"}}));
        for angle in [0., 50.] {
            let paint = &mut style["layers"][1]["paint"];
            paint["fill-extrusion-ambient-occlusion-ground-radius"] = json!(8);
            paint["fill-extrusion-ambient-occlusion-ground-intensity"] = json!(0.);
            let plain = render(&style, view(), angle);
            style["layers"][1]["paint"]["fill-extrusion-ambient-occlusion-ground-intensity"] = json!(0.8);
            let shaded = render(&style, view(), angle);
            let mut changed = 0;
            for (&a, &b) in plain.as_chunks::<4>().0.iter().zip(shaded.as_chunks::<4>().0) {
                if a != b {
                    assert_eq!(a, [255; 4]);
                    assert!(b[0] < 255 && b[3] == 255);
                    changed += 1;
                }
            }
            assert!(changed > 0, "pitch {angle}");
        }
    }

    #[test]
    fn straight_down_uses_the_existing_renderer() {
        let style = town(vec![block(50., 45., "red")]);
        for v in [view(), View { tiled: true, ..view() }] {
            let mut r = Renderer::new(&style.to_string(), v).unwrap();
            assert_eq!(r.render().unwrap(), render(&style, v, 0.));
        }
    }

    #[test]
    fn ground_and_buildings_agree_at_the_base_and_the_roof_rises() {
        let style = town(vec![block(0., 60., "red")]);
        let pixels = render(&style, view(), 45.);
        let covered = |y: usize| pixels[4 * (y * 192 + 96) + 3] == 255;
        // The back edge of the roof is 8 px north of the center. 60 m is
        // about 50 px here. With a focal length of 288, it lands at y=50.
        let top = (0..192).find(|&y| covered(y)).unwrap();
        let bottom = (0..192).rfind(|&y| covered(y)).unwrap();
        assert!((49..=52).contains(&top), "{top}");
        assert!((100..=102).contains(&bottom), "{bottom}");
        assert!((top..=bottom).all(covered));
        let mut overlay = style;
        overlay["layers"].as_array_mut().unwrap().push(json!({
            "id":"lot","type":"fill","source":"town","paint":{"fill-color":"#0000ff"}}));
        let pixels = render(&overlay, view(), 45.);
        let at = |y: usize| &pixels[4 * (y * 192 + 96)..][..4];
        assert_eq!(at(96), [0, 0, 255, 255]);
        assert!(at(80)[0] > at(80)[2]);
        assert_eq!(at(105)[3], 0);
    }

    #[test]
    fn depth_and_near_clipping_are_independent_of_feature_order() {
        let blocks = vec![block(-10., 18., "blue"), block(15., 96., "red"), block(350., 700., "green")];
        let forward = render(&town(blocks.clone()), view(), 60.);
        let reverse = render(&town(blocks.into_iter().rev().collect()), view(), 60.);
        assert_eq!(forward, reverse);
        let center = &forward[(96 * 192 + 96) * 4..][..4];
        let near = render(&town(vec![block(15., 96., "red")]), view(), 60.);
        assert_eq!(center, &near[(96 * 192 + 96) * 4..][..4]);
        assert!(center[0] > center[2] && center[0] > center[1], "{center:?}");
    }

    #[test]
    fn crossing_the_near_plane_interpolates_wall_height() {
        let mut output = Vec::new();
        clip_near([[0., 0., 2., 0.], [4., 0., 2., 0.], [0., 4., 0., 1.]], 1., |t| output.push(t));
        assert_eq!(output.len(), 2);
        for [_, _, w, h] in output.into_iter().flatten() {
            assert!(w >= 1.);
            assert_eq!(h, 1. - w / 2.);
        }
    }

    #[test]
    fn rotated_ground_covers_every_output_pixel_and_preserves_alpha() {
        let style = json!({"version":8,"sources":{},"layers":[{"id":"bg","type":"background",
            "paint":{"background-color":"#ff0000","background-opacity":0.5}}]});
        let v = View { width: 101, height: 73, bearing: 27., pixel_ratio: 1.5, margin: 7, ..view() };
        let pixels = render(&style, v, 60.);
        assert_eq!(pixels.len(), 152 * 110 * 4);
        assert!(pixels.as_chunks::<4>().0.iter().all(|p| *p == [255, 0, 0, 128]));
    }

    #[test]
    fn far_edge_requests_more_tiles_and_waits_for_delivery() {
        let style = json!({"version":8,"sources":{"v":{"type":"vector","tiles":["local://{z}/{x}/{y}"]}},
            "layers":[{"id":"land","type":"fill","source":"v","source-layer":"land"}]})
        .to_string();
        let v = View { width: 384, height: 384, ..view() };
        let mut r = PitchedRenderer::new(&style, v, 60.).unwrap();
        let needs = r.needs();
        assert!(needs.len() > Renderer::new(&style, v).unwrap().needs().len());
        assert!(matches!(r.render(), Err(Error::NotReady)));
        for request in needs {
            r.provide(&request.url, None);
        }
        assert!(r.needs().is_empty());
        assert!(r.render().unwrap().iter().all(|v| *v == 0));
    }

    #[test]
    fn unsupported_views_do_not_silently_flatten() {
        let mut style = town(Vec::new());
        for angle in [-1., f64::NAN, 60.1] {
            assert!(PitchedRenderer::new(&style.to_string(), view(), angle).is_err());
        }
        assert!(PitchedRenderer::new(&style.to_string(), View::tile(0, 0, 0, 128), 45.).is_err());
        style["projection"] = json!({"type":"globe"});
        assert!(PitchedRenderer::new(&style.to_string(), View { zoom: 1., ..view() }, 45.).is_err());
    }
}
