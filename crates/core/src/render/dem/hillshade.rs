//! Hillshade uniforms and the latitude-dependent scale of each slope.
mod cpu;
#[cfg(feature = "gpu-prototype")]
mod gpu;
#[cfg(simd)]
mod simd;
mod slopes;
#[cfg(test)]
mod tests;

use super::*;
use crate::expression::Value;
use crate::render::color;
use crate::render::coordinates::{mercator_cos_lat_lut, mercator_cos_lat_with};
#[cfg(feature = "scene-capture")]
pub(super) use cpu::capture;
pub(super) use cpu::{draw, draw_direct};
use std::f32::consts::PI;

/// `hillshadeUniformValues`.
pub struct HillshadeParams {
    method: u8,
    exaggeration: f32,
    accent: Rgba,
    /// The first light's azimuth + π (standard, igor).
    azimuth: f32,
    /// Per light: sin(altitude), cos(altitude), and the azimuth's cos, sin as used by `cang`.
    lights: Vec<[f32; 4]>,
    /// Standard: the exaggeration's power base and `base^(π/2) - 1`.
    base: f32,
    base_max: f32,
    shadows: Vec<Rgba>,
    highlights: Vec<Rgba>,
    /// `NUM_ILLUMINATION_SOURCES`: the number of highlight colors.
    sources: usize,
    filter: Filter,
    /// Rotate slopes into the local viewport frame per pixel (`anchor: "viewport"` on non-globe
    /// projected views) instead of using a single global camera bearing.
    local_viewport: bool,
    /// Fallback `(cos(bearing), sin(bearing))` if a projected pixel has no finite neighbors.
    fallback_turn: [f32; 2],
}

impl HillshadeParams {
    pub(super) fn new(layer: &Layer, ctx: &Ctx, allow_local_viewport: bool) -> Option<HillshadeParams> {
        let t = crate::render::dummy_tile();
        let p = |n: crate::expression::style::Paint| ctx.paint(layer, n, None, &t);
        let exaggeration = num(&p(crate::expression::style::Paint::HillshadeExaggeration)) as f32;
        if exaggeration == 0.0 {
            return None;
        }
        let numbers = |v: Value| match v {
            Value::NumberArray(a) => a.to_vec(),
            Value::Number(n) => vec![n],
            _ => vec![],
        };
        let colors = |v: Value| match v {
            Value::ColorArray(a) => a.iter().map(|c| crate::render::rgba_from_color(c, 1.0)).collect(),
            Value::Color(_) => vec![color(&v, 1.0)],
            _ => vec![],
        };
        let mut direction = numbers(p(crate::expression::style::Paint::HillshadeIlluminationDirection));
        let mut altitude = numbers(p(crate::expression::style::Paint::HillshadeIlluminationAltitude));
        let mut highlights: Vec<Rgba> = colors(p(crate::expression::style::Paint::HillshadeHighlightColor));
        let mut shadows: Vec<Rgba> = colors(p(crate::expression::style::Paint::HillshadeShadowColor));
        let sources = highlights.len().max(1);
        let n = direction.len().max(altitude.len()).max(highlights.len()).max(shadows.len()).max(1);
        fn pad<T: Copy>(v: &mut Vec<T>, n: usize, fallback: T) {
            let last = v.last().copied().unwrap_or(fallback);
            v.resize(n, last);
        }
        pad(&mut direction, n, 335.0);
        pad(&mut altitude, n, 45.0);
        pad(&mut highlights, n, [1.0; 4]);
        pad(&mut shadows, n, [0.0, 0.0, 0.0, 1.0]);
        let viewport = p(crate::expression::style::Paint::HillshadeIlluminationAnchor).as_str() != Some("map");
        let bearing = -ctx.transform.heading_rad();
        let local_viewport = allow_local_viewport && viewport;
        let azimuths: Vec<f32> = direction
            .iter()
            .map(|d| (d.to_radians() + if viewport && !local_viewport { bearing } else { 0.0 }) as f32)
            .collect();
        let altitudes: Vec<f32> = altitude.iter().map(|a| a.to_radians() as f32).collect();
        let method = match p(crate::expression::style::Paint::HillshadeMethod).as_str() {
            Some("basic") => 4,
            Some("combined") => 1,
            Some("igor") => 2,
            Some("multidirectional") => 3,
            _ => 0,
        };
        let azimuth = azimuths[0] + PI;
        let lights = (0..if method == 3 { sources } else { 1 })
            .map(|i| {
                let (cos_az, sin_az) =
                    if method == 3 { (-azimuths[i].cos(), -azimuths[i].sin()) } else { (azimuth.cos(), azimuth.sin()) };
                [altitudes[i].sin(), altitudes[i].cos(), cos_az, sin_az]
            })
            .collect();
        let base = 1.875 - exaggeration * 1.75;
        Some(HillshadeParams {
            method,
            exaggeration,
            accent: color(&p(crate::expression::style::Paint::HillshadeAccentColor), 1.0),
            azimuth,
            lights,
            base,
            base_max: base.powf(0.5 * PI) - 1.0,
            shadows,
            highlights,
            sources,
            filter: if p(crate::expression::style::Paint::Resampling).as_str() == Some("nearest") {
                Filter::Nearest
            } else {
                Filter::Linear
            },
            local_viewport,
            fallback_turn: [bearing.cos() as f32, bearing.sin() as f32],
        })
    }

    /// The fragment shader for slopes `deriv`.
    fn shade(&self, deriv: [f32; 2]) -> Rgba {
        let mix = |a: Rgba, b: Rgba, t: f32| -> Rgba { std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t) };
        let scale = |c: Rgba, s: f32| -> Rgba { c.map(|v| v * s) };
        let add = |a: Rgba, b: Rgba| -> Rgba { std::array::from_fn(|k| a[k] + b[k]) };
        let len = |d: [f32; 2]| (d[0] * d[0] + d[1] * d[1]).sqrt();
        let aspect =
            |d: [f32; 2]| if d[0] != 0.0 { d[1].atan2(-d[0]) } else { PI / 2.0 * if d[1] > 0.0 { 1.0 } else { -1.0 } };
        // GLSL `mod`.
        let gmod = |x: f32, y: f32| x - y * (x / y).floor();
        let boosted = [deriv[0] * self.exaggeration * 2.0, deriv[1] * self.exaggeration * 2.0];
        let cang = |d: [f32; 2], [sin_alt, cos_alt, cos_az, sin_az]: [f32; 4]| {
            (sin_alt - (d[1] * cos_az * cos_alt - d[0] * sin_az * cos_alt)) / (1.0 + d[0] * d[0] + d[1] * d[1]).sqrt()
        };
        let lit = |shade: f32, hi: Rgba, sh: Rgba| {
            if shade > 0.5 { scale(hi, 2.0 * shade - 1.0) } else { scale(sh, 1.0 - 2.0 * shade) }
        };
        match self.method {
            // igor
            2 => {
                let d = boosted;
                let slope = len(d).atan() * 2.0 / PI;
                let aspect_strength = 1.0 - (gmod((aspect(d) + self.azimuth) / PI + 0.5, 2.0) - 1.0).abs();
                add(
                    scale(self.shadows[0], slope * aspect_strength),
                    scale(self.highlights[0], slope * (1.0 - aspect_strength)),
                )
            }
            // basic
            4 => {
                let shade = cang(boosted, self.lights[0]).clamp(0.0, 1.0);
                lit(shade, self.highlights[0], self.shadows[0])
            }
            // multidirectional
            3 => {
                let n = self.sources as f32;
                let mut out = [0.0; 4];
                for i in 0..self.sources {
                    let shade = cang(boosted, self.lights[i]).clamp(0.0, 1.0);
                    out = add(out, scale(lit(shade, self.highlights[i], self.shadows[i]), 1.0 / n));
                }
                out
            }
            // combined
            1 => {
                let c = cang(boosted, self.lights[0]).clamp(0.0, 1.0).acos();
                let s = len(boosted).atan() * 4.0 / PI / PI;
                add(scale(self.shadows[0], c * s), scale(self.highlights[0], (PI / 2.0 - c) * s))
            }
            // standard
            _ => {
                let slope = (0.625 * len(deriv)).atan();
                let intensity = self.exaggeration;
                let max = 0.5 * PI;
                let scaled =
                    if intensity != 0.5 { ((self.base.powf(slope) - 1.0) / self.base_max) * max } else { slope };
                let k = (intensity * 2.0).clamp(0.0, 1.0);
                let accent = scale(self.accent, (1.0 - scaled.cos()) * k);
                let shade = (gmod((aspect(deriv) + self.azimuth) / PI + 0.5, 2.0) - 1.0).abs();
                let shade_color = scale(mix(self.shadows[0], self.highlights[0], shade), scaled.sin() * k);
                add(scale(accent, 1.0 - shade_color[3]), shade_color)
            }
        }
    }
}

/// How long a Mercator unit is on the ground along a tile's rows, relative to the equator.
#[derive(Clone, Copy)]
struct RowScale {
    lut: &'static [f32; 513],
    top: f64,
    height: f64,
}

impl RowScale {
    fn new(tile: crate::tile::TileId) -> Self {
        let height = 0.5f64.powi(tile.z.into());
        Self { lut: mercator_cos_lat_lut(), top: tile.y as f64 * height, height }
    }

    #[inline]
    fn at(&self, v: f32) -> f32 {
        mercator_cos_lat_with(self.lut, self.top + f64::from(v) * self.height)
    }
}
