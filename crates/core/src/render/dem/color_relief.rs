//! Encode the stops of an elevation color ramp with the source DEM's precision.
mod cpu;
#[cfg(feature = "gpu-prototype")]
mod gpu;
#[cfg(simd)]
mod simd;

use super::*;
use crate::render::ramp_texel;
pub(super) use cpu::{draw, draw_direct};

/// `color-relief-color` as a ramp: elevation stops and their colors (`_createColorRamp`), only
/// from a top-level `interpolate` (anything else draws transparent).
pub struct ColorRamp {
    elevations: Vec<f32>,
    /// Premultiplied on upload, from unpremultiplied bytes (`RGBAImage.setPixel`).
    colors: Vec<[u8; 4]>,
    opacity: f32,
    filter: Filter,
    #[cfg(simd)]
    simd: simd::ColorRampSimd,
}

pub(super) fn opacity(layer: &Layer, ctx: &Ctx) -> f64 {
    num(&ctx.paint(layer, crate::expression::style::Paint::ColorReliefOpacity, None, &crate::render::dummy_tile()))
}

impl ColorRamp {
    pub fn new(layer: &Layer, ctx: &Ctx, dem: &Dem) -> ColorRamp {
        let t = crate::render::dummy_tile();
        let prop = layer.paint(crate::expression::style::Paint::ColorReliefColor);
        let mut elevations = Vec::new();
        let mut colors = Vec::new();
        if prop.is_zoom_constant()
            && let Some(labels) = prop.interpolate_labels()
        {
            for &l in labels {
                let g = ctx.eval_context(ctx.transform.zoom).with_elevation(l);
                let c = prop.evaluate_color(&g).unwrap_or(crate::expression::color::Color::TRANSPARENT);
                // GL JS uploads the stops with the same encoding as the DEM.
                let rgb = pack(l, dem.pack_factors).map(|b| b as f32 / 255.0);
                elevations.push(dem.decode_rgb(rgb));
                colors.push(ramp_texel(&c));
            }
        }
        if elevations.is_empty() {
            elevations.push(0.0);
            colors.push([0; 4]);
        }
        if elevations.len() < 2 {
            elevations.push(elevations[0] + 1.0);
            colors.push(colors[0]);
        }
        let opacity = opacity(layer, ctx) as f32;
        #[cfg(simd)]
        let simd = simd::ColorRampSimd::new(&elevations, &colors, opacity);
        ColorRamp {
            elevations,
            colors,
            opacity,
            filter: if ctx.paint(layer, "resampling", None, &t).as_str() == Some("nearest") {
                Filter::Nearest
            } else {
                Filter::Linear
            },
            #[cfg(simd)]
            simd,
        }
    }

    #[inline]
    fn lookup(&self, el: f32) -> ([u8; 4], [u8; 4], f32) {
        let stops = &self.elevations;
        let n = stops.len();
        // Binary search for the stops around the elevation.
        let (mut l, mut r) = (0usize, n - 1);
        let (mut el_l, mut el_r) = (stops[l], stops[r]);
        while r - l > 1 {
            let m = (l + r) / 2;
            if el < stops[m] {
                r = m;
                el_r = stops[m];
            } else {
                l = m;
                el_l = stops[m];
            }
        }
        let x = (l as f32 + (el - el_l) / (el_r - el_l) + 0.5) / n as f32;
        // Coincident stops produce NaN at the stop and infinities outside.
        // Sample NaN at the first texel and clamp infinities to the texture edges.
        let t = (x * n as f32 - 0.5).max(0.0).min((n - 1) as f32);
        let i = t as usize;
        (self.colors[i], self.colors[(i + 1).min(n - 1)], t - i as f32)
    }

    #[inline]
    fn sample(&self, dem: &Dem, x: f32, y: f32) -> Rgba {
        self.interpolate(dem.decode_rgb(dem.sample_rgb(x, y, self.filter)))
    }

    #[inline]
    fn interpolate(&self, el: f32) -> Rgba {
        let (a, b, f) = self.lookup(el);
        std::array::from_fn(|i| (a[i] as f32 / 255.0 * (1.0 - f) + b[i] as f32 / 255.0 * f) * self.opacity)
    }
}

impl Dem {
    fn decode_rgb(&self, p: [f32; 3]) -> f32 {
        let u = self.unpack;
        p[0] * 255.0 * u[0] + p[1] * 255.0 * u[1] + p[2] * 255.0 * u[2] - u[3]
    }

    fn sample_rgb(&self, x: f32, y: f32, filter: Filter) -> [f32; 3] {
        // The DEM texture (`premultiply: false`), filtered on the encoded bytes.
        let texel = |x: i64, y: i64| {
            let (x, y) = (x.clamp(0, self.stride as i64 - 1) as usize, y.clamp(0, self.stride as i64 - 1) as usize);
            let p = self.data[y * self.stride + x];
            [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0]
        };

        if filter == Filter::Nearest {
            return texel(x.floor() as i64, y.floor() as i64);
        }
        let (x, y) = (x - 0.5, y - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (a, b, c, d) = (
            texel(x0 as i64, y0 as i64),
            texel(x0 as i64 + 1, y0 as i64),
            texel(x0 as i64, y0 as i64 + 1),
            texel(x0 as i64 + 1, y0 as i64 + 1),
        );
        std::array::from_fn(|k| (a[k] * (1.0 - fx) + b[k] * fx) * (1.0 - fy) + (c[k] * (1.0 - fx) + d[k] * fx) * fy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(simd)]
    #[test]
    fn opaque_ramp_rounds_after_interpolation() {
        use crate::render::{v128::*, x4};
        for n in [3, 4] {
            let elevations = [0., 10., 30., 40.][..n].to_vec();
            let colors = [[1, 255, 11, 255], [0, 0, 100, 255], [255, 255, 0, 255], [60, 20, 0, 255]][..n].to_vec();
            let ramp = ColorRamp {
                simd: simd::ColorRampSimd::new(&elevations, &colors, 1.),
                elevations,
                colors,
                opacity: 1.,
                filter: Filter::Linear,
            };
            let mut target = Target::new(4, 1);
            let mut last = 0;
            let k = x4::K::new();
            for els in [
                [5_f32.next_down(), 5., 5_f32.next_up(), 9.],
                [11., 19., 20., 27.],
                [0., 5., 20., 30.],
                [30., 31., 35., 40_f32.next_down()],
            ] {
                let [a, b, c, d] = els;
                ramp.store_opaque_el4(
                    &mut target,
                    0,
                    f32x4(a, b, c, d),
                    &mut last,
                    f32x4_splat(0.5_f32.next_down()),
                    &k,
                );
                assert_eq!(target.px.data, els.map(|el| raster::opaque_pixel(ramp.interpolate(el)).unwrap()));
            }
        }
    }

    #[cfg(simd)]
    proptest::proptest! {
        #![proptest_config(crate::proptests::cases(256))]

        /// Four pixels at a time must get the colors that `interpolate` gives each of them.
        #[test]
        fn ramp_lanes_match_single_elevations(
            // Equal neighbors are stops that coincide.
            steps in proptest::collection::vec((0u32..4000, proptest::prelude::any::<[u8; 4]>()), 2..9),
            opaque in proptest::prelude::any::<bool>(),
            opacity in 0.0f32..=1.0,
            lanes in proptest::collection::vec([-0.2f32..1.2, -0.2f32..1.2, -0.2f32..1.2, -0.2f32..1.2], 32),
            spread in proptest::sample::select(vec![1.0f32, 0.05]),
        ) {
            use crate::render::{v128::*, x4};
            let mut at = -500.0;
            let (elevations, colors): (Vec<f32>, Vec<[u8; 4]>) = steps
                .into_iter()
                .map(|(step, [r, g, b, a])| {
                    at += step.saturating_sub(400) as f32 / 8.0;
                    (at, [r, g, b, if opaque { 255 } else { a }])
                })
                .unzip();
            let opacity = if opaque { 1.0 } else { opacity };
            let ramp = ColorRamp {
                simd: simd::ColorRampSimd::new(&elevations, &colors, opacity),
                elevations,
                colors,
                opacity,
                filter: Filter::Linear,
            };
            let (low, high) = (ramp.elevations[0], at);
            let (k, mut last) = (x4::K::new(), 0);
            for lanes in lanes {
                // Lanes close to each other usually share an interval, which is the fast path.
                let els = lanes.map(|v| low + (high - low) * (lanes[0] + (v - lanes[0]) * spread));
                let el = f32x4(els[0], els[1], els[2], els[3]);
                let expected = els.map(|el| ramp.interpolate(el));
                if opaque {
                    let mut target = Target::new(4, 1);
                    ramp.store_opaque_el4(&mut target, 0, el, &mut last, f32x4_splat(0.5f32.next_down()), &k);
                    let expected = expected.map(|c| raster::opaque_pixel(c).unwrap());
                    proptest::prop_assert_eq!(&target.px.data[..], &expected[..], "{:?}", els);
                } else {
                    let channels = ramp.shade_el4::<false>(el, &mut last, &k).c.map(x4::lanes);
                    let actual: [Rgba; 4] = std::array::from_fn(|i| channels.map(|c| c[i]));
                    proptest::prop_assert_eq!(actual, expected, "{:?}", els);
                }
            }
        }
    }

    #[test]
    fn pack_dem_rounds_negative_half_steps_toward_positive_infinity() {
        let factors = [0., 0., 1., 0.];
        assert_eq!(pack(-1.5, factors), [0, 0, 255]);
        assert_eq!(pack(-1.51, factors), [0, 0, 254]);
        assert_eq!(pack(1.5, factors), [0, 0, 2]);
    }
}
