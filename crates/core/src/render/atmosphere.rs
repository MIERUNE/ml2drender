//! Zero-pitch globe atmosphere. The camera, light and optical constants follow
//! GL JS's draw_sky.ts and atmosphere.fragment.glsl (wwwtyro/glsl-atmosphere).
use super::raster::Target;
use crate::expression::style::{Light, RootProperties, Sky};
use crate::expression::{Environment, Value};
use crate::{View, reproject::Warp};
use std::f32::consts::PI;

pub(crate) struct Atmosphere {
    sky: RootProperties<Sky>,
    light: Option<RootProperties<Light>>,
}

const EARTH: f32 = 6_371_000.;
const AIR: f32 = EARTH + 100_000.;
const RAYLEIGH: [f32; 3] = [5.5e-6, 13e-6, 22.4e-6];
const MIE: f32 = 21e-6;
type Vec3 = [f32; 3];

impl Atmosphere {
    pub fn new(sky: RootProperties<Sky>, light: Option<RootProperties<Light>>) -> Self {
        Self { sky, light }
    }

    fn sun(&self, view: &View, env: &Environment<'_>) -> Vec3 {
        // The normalized sun direction is independent of the light distance.
        let property = |k| self.light.as_ref()?.evaluate(k, env);
        let [azimuth, polar] = match property(Light::Position) {
            Some(Value::NumberArray(p)) if p.len() == 3 => [p[1], p[2]],
            Some(Value::Array(p)) if p.len() == 3 => [p[1].as_f64().unwrap_or(210.), p[2].as_f64().unwrap_or(30.)],
            _ => [210., 30.],
        };
        let (sa, ca) = (azimuth + 90.).to_radians().sin_cos();
        let (sp, cp) = polar.to_radians().sin_cos();
        let (mut x, mut y, mut z) = (-ca * sp, -sa * sp, -cp);
        if property(Light::Anchor).as_ref().and_then(Value::as_str) == Some("map") {
            let (s, c) = (-view.center[0]).to_radians().sin_cos();
            (x, z) = (x * c + z * s, z * c - x * s);
            let (s, c) = view.center[1].to_radians().sin_cos();
            (y, z) = (y * c - z * s, y * s + z * c);
            let (s, c) = view.bearing.to_radians().sin_cos();
            (x, y) = (x * c - y * s, x * s + y * c);
        }
        [x as f32, y as f32, z as f32]
    }

    pub fn draw(&self, target: &mut Target, view: &View, warp: &Warp, env: &Environment<'_>) {
        let Some(Value::Number(blend)) = self.sky.evaluate(Sky::AtmosphereBlend, env) else { return };
        let radius = warp.globe_radius_px();
        let distance = 1.5 * view.height as f64;
        // Altitude in atmosphere heights. GL JS fades in between 1 and 10.
        let h = (distance / radius * EARTH as f64 / f64::from(AIR - EARTH) - 1.) / 9.;
        let t = h.clamp(0., 1.);
        let blend = (blend.clamp(0., 1.) * warp.globeness() * t * t * (3. - 2. * t)) as f32;
        if !blend.is_finite() || blend <= 0. {
            return;
        }
        let sun = self.sun(view, env);
        let camera = [0., 0., (radius + distance) as f32 * EARTH / radius as f32];
        let focal = (distance * view.pixel_ratio) as f32;
        let [x0, y0, x1, y1] = target.clip;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let cx = target.w as f32 * 0.5 - 0.5;
        for y in y0..y1 {
            let dy = target.h as f32 * 0.5 - (y as f32 + 0.5);
            let sample = |x: usize| {
                let ray = normalize([x as f32 - cx, dy, -focal]);
                integrate(camera, ray, sun).map(|(rgba, ground)| (rgba.map(|v| v * blend), ground))
            };
            let row = &mut target.px[y * target.w..(y + 1) * target.w];
            // Distance from the axis is monotone on each half-row, so equal
            // endpoint regions cannot conceal either sphere's silhouette.
            let mid = (target.w / 2).clamp(x0, x1);
            for range in [x0..mid, mid..x1] {
                if range.is_empty() {
                    continue;
                }
                let last = range.end - 1;
                let mut left = sample(range.start);
                for x in (range.start..last).step_by(16) {
                    let end = (x + 16).min(last);
                    let right = sample(end);
                    draw_span(&mut row[x..end], x, left, right, &sample);
                    left = right;
                }
                if let Some((rgba, _)) = left {
                    screen(&mut row[last], rgba);
                }
            }
        }
    }
}

// A ray can miss the air entirely, hit the surface, or just skim the limb.
type Sample = Option<([f32; 4], bool)>;

fn screen(pixel: &mut [u8; 4], scatter: [f32; 4]) {
    for (dst, src) in pixel.iter_mut().zip(scatter) {
        *dst = (*dst as f32 + (255. - *dst as f32) * src).round() as u8;
    }
}

// Draw [x, x + len), sharing the right endpoint with the next span. Check the
// midpoint against the chord in premultiplied RGBA, down to individual pixels
// at a silhouette. At most four splits for the 16 input intervals.
fn draw_span(pixels: &mut [[u8; 4]], x: usize, left: Sample, right: Sample, sample: &impl Fn(usize) -> Sample) {
    if left.is_none() && right.is_none() {
        return;
    }
    if pixels.len() == 1 {
        if let Some((rgba, _)) = left {
            screen(&mut pixels[0], rgba);
        }
        return;
    }
    let mid = pixels.len() / 2;
    let middle = sample(x + mid);
    // Even a one-code difference in premultiplied color can become large
    // after unpremultiplication on the transparent halo. Shade it exactly.
    if let (Some((a, true)), Some((b, true)), Some((m, true))) = (left, right, middle)
        && pixels.iter().all(|p| p[3] == 255)
    {
        let step: [f32; 4] = std::array::from_fn(|c| (b[c] - a[c]) / pixels.len() as f32);
        if (0..4).all(|c| (a[c] + step[c] * mid as f32 - m[c]).abs() <= 0.25 / 255.) {
            for (i, dst) in pixels.iter_mut().enumerate() {
                screen(dst, std::array::from_fn(|c| a[c] + i as f32 * step[c]));
            }
            return;
        }
    }
    let (l, r) = pixels.split_at_mut(mid);
    draw_span(l, x, left, middle, sample);
    draw_span(r, x + mid, middle, right, sample);
}

fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn normalize(a: Vec3) -> Vec3 {
    let r = dot(a, a).sqrt().recip();
    a.map(|v| v * r)
}

fn along(origin: Vec3, dir: Vec3, t: f32) -> Vec3 {
    std::array::from_fn(|i| origin[i] + dir[i] * t)
}

// Distances to the near and far intersections with a concentric sphere.
fn interval(origin: Vec3, ray: Vec3, radius: f32) -> Option<[f32; 2]> {
    let a = dot(ray, ray);
    let b = -dot(origin, ray);
    let d = b * b - a * (dot(origin, origin) - radius * radius);
    if d < 0. {
        return None;
    }
    let s = d.sqrt();
    Some([(b - s) / a, (b + s) / a])
}

fn density(p: Vec3, step: f32) -> [f32; 2] {
    let h = dot(p, p).sqrt() - EARTH;
    [(-h / 8000.).exp() * step, (-h / 1200.).exp() * step]
}

// Integrate through the visible atmosphere. Five midpoint samples along the
// camera ray each use three samples toward the sun to estimate optical depth.
fn integrate(camera: Vec3, ray: Vec3, sun: Vec3) -> Sample {
    let [near, mut far] = interval(camera, ray, AIR)?;
    let near = near.max(0.);
    let surface = interval(camera, ray, EARTH).filter(|t| t[0] > 0.);
    if let Some([ground, _]) = surface {
        far = far.min(ground);
    }
    let step = (far - near) / 5.;
    let mut time = near + step * 0.5;
    let mut depth = [0., 0.];
    let mut molecular = [0.; 3];
    let mut aerosol = [0.; 3];
    for _ in 0..5 {
        let p = along(camera, ray, time);
        let [dr, dm] = density(p, step);
        depth[0] += dr;
        depth[1] += dm;
        let light_step = interval(p, sun, AIR)?[1] / 3.;
        let mut light_time = light_step * 0.5;
        let mut light_depth = [0., 0.];
        for _ in 0..3 {
            let [r, m] = density(along(p, sun, light_time), light_step);
            light_depth[0] += r;
            light_depth[1] += m;
            light_time += light_step;
        }
        for i in 0..3 {
            let transmission = (-MIE * (depth[1] + light_depth[1]) - RAYLEIGH[i] * (depth[0] + light_depth[0])).exp();
            molecular[i] += dr * transmission;
            aerosol[i] += dm * transmission;
        }
        time += step;
    }
    const G: f32 = 0.758;
    let mu = dot(ray, sun);
    let phase = 3. / (16. * PI) * (1. + mu * mu);
    let mie = 2. * phase * (1. - G * G) / ((1. + G * G - 2. * G * mu).powf(1.5) * (2. + G * G));
    let depth = dot(RAYLEIGH, RAYLEIGH).sqrt() * dot(molecular, molecular).sqrt() + MIE * dot(aerosol, aerosol).sqrt();
    let mut out = [0.; 4];
    out[3] = 1. - (-depth).exp().powf(1. / 2.2);
    for i in 0..3 {
        let radiance = 22. * (phase * RAYLEIGH[i] * molecular[i] + mie * MIE * aerosol[i]);
        out[i] = (1. - (-radiance).exp()).powf(1. / 2.2);
        out[3] = out[3].max(out[i]);
    }
    Some((out, surface.is_some()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Renderer;
    use serde_json::json;

    #[test]
    fn globe_blend_tracks_state_zoom_and_camera_changes() {
        let base = json!({
            "version":8,"sources":{},"projection":{"type":"globe"},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"black"}}],
            "light":{"anchor":"viewport","position":[1.5,0,180]},
            "state":{"amount":{"default":0.0}}
        });
        let mut sky = base.clone();
        sky["sky"] = json!({"atmosphere-blend":["global-state","amount"]});
        let view =
            View { zoom: 0.0, width: 97, height: 73, tiled: false, pixel_ratio: 1.5, ..View::tile(0, 0, 0, 512) };
        let mut r = Renderer::new(&sky.to_string(), view).unwrap();
        let clear = Renderer::new(&base.to_string(), view).unwrap().render().unwrap();
        assert!(r.render().unwrap() == clear);
        r.set_global_state_json(Some(r#"{"amount":1}"#)).unwrap();
        let lit = r.render().unwrap();
        assert!(lit != clear);
        assert_eq!(&lit[..4], &[0, 0, 0, 0]);
        r.set_view(View { margin: 16, ..view });
        assert!(r.render().unwrap() == lit);
        for zoom in [9., 12.] {
            let close = View { zoom, ..view };
            r.set_view(close);
            assert!(r.render().unwrap() == Renderer::new(&base.to_string(), close).unwrap().render().unwrap());
        }
        r.set_view(view);
        assert!(r.render().unwrap() == lit);
        r.set_global_state_json(None).unwrap();
        assert!(r.render().unwrap() == clear);
    }

    #[test]
    fn atmosphere_requires_an_explicit_blend_even_with_sky_defaults() {
        let style = |sky| crate::style::Style::parse(json!({"version":8,"sky":sky,"sources":{},"layers":[]}));
        assert!(style(json!({})).atmosphere.is_none());
        assert!(style(json!({"atmosphere-blend":0})).atmosphere.is_some());
    }

    #[test]
    fn light_anchor_selects_camera_or_rotating_map() {
        let view = View { bearing: 90., ..View::tile(0, 0, 0, 512) };
        let env = Environment::at_zoom(0.);
        for (anchor, expected) in [("map", [0., 1., 0.]), ("viewport", [1., 0., 0.])] {
            let sky = crate::style::Style::parse(json!({"version":8,"sky":{"atmosphere-blend":1.0},
                "light":{"anchor":anchor,"position":[1.5,90,90]}}))
            .atmosphere
            .unwrap();
            let sun = sky.sun(&view, &env);
            assert!(sun.into_iter().zip(expected).all(|(a, b)| (a - b).abs() < 1e-6), "{anchor} {sun:?}");
        }
    }

    #[test]
    fn smooth_opaque_spans_need_only_three_samples_but_low_alpha_is_exact() {
        use std::cell::Cell;
        let calls = Cell::new(0);
        let sample = |x: usize| {
            calls.set(calls.get() + 1);
            Some(([x as f32 / 32.; 4], true))
        };
        let mut row = [[0, 0, 0, 255]; 16];
        draw_span(&mut row, 0, sample(0), sample(16), &sample);
        assert_eq!(calls.get(), 3);
        for (i, pixel) in row.into_iter().enumerate() {
            assert_eq!(pixel, [(i * 8) as u8, (i * 8) as u8, (i * 8) as u8, 255]);
        }
        let mut translucent = [[0, 0, 0, 1]; 16];
        calls.set(0);
        draw_span(&mut translucent, 0, sample(0), sample(16), &sample);
        assert_eq!(calls.get(), 17);
    }

    #[test]
    fn interpolation_respects_both_silhouettes_and_the_exclusive_end() {
        let sample = |i| match i {
            0..=2 => None,
            3..=4 => Some(([0.3; 4], false)),
            _ => Some(([0.7; 4], true)),
        };
        for length in 1..=16 {
            let mut row = vec![[0; 4]; length];
            draw_span(&mut row, 0, sample(0), sample(length), &sample);
            for (i, px) in row.into_iter().enumerate() {
                let mut expected = [0; 4];
                if let Some((color, _)) = sample(i) {
                    screen(&mut expected, color);
                }
                assert_eq!(px, expected, "width {length}, pixel {i}");
            }
        }
    }
}
