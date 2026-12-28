//! raster-dem layers: `DEMData` (2px padded, backfilled from neighbors); hillshade (the
//! `hillshadePrepare` pass into an 8-bit slope texture, in f32 like the GPU, and the `hillshade`
//! shader with its five methods); color-relief (elevation stops and color ramp textures).

use super::raster::{self, Mask, Rgba, Target};
use super::{Ctx, EXTENT, color, num};
use crate::expression::Value;
use crate::image::{Decoded, Filter, Image, Texture};
use crate::style::Layer;
use crate::tile::RenderTile;
use std::cell::OnceCell;
use std::f32::consts::PI;

/// Decoded DEM tile: RGB texels with a 2px border (edge-replicated until backfilled).
#[derive(Clone)]
pub struct Dem {
    dim: usize,
    stride: usize,
    data: Vec<[u8; 4]>,
    /// red, green, blue factors and base shift.
    unpack: [f32; 4],
}

impl Dem {
    /// `encoding`: "mapbox" (default), "terrarium" or "custom" with `factors`
    /// (red, green, blue, baseShift).
    pub fn new(img: &Image, encoding: &str, factors: [f64; 4]) -> Option<Dem> {
        Self::from_rgba(img.w, img.h, &img.data, encoding, factors)
    }

    pub(crate) fn from_decoded(p: Decoded<'_>, encoding: &str, factors: [f64; 4]) -> Option<Dem> {
        Self::from_rgba(p.w, p.h, p.data, encoding, factors)
    }

    fn from_rgba(w: usize, h: usize, rgba: &[u8], encoding: &str, factors: [f64; 4]) -> Option<Dem> {
        if w != h || w == 0 || rgba.len() != w * h * 4 {
            return None;
        }
        let unpack = match encoding {
            "terrarium" => [256.0, 1.0, 1.0 / 256.0, 32768.0],
            "custom" => factors.map(|f| f as f32),
            _ => [6553.6, 25.6, 0.1, 10000.0],
        };
        let dim = w;
        let stride = dim + 4;
        let mut data = Vec::with_capacity(stride * stride);
        for y in 0..stride {
            for x in 0..stride {
                let (sx, sy) = (
                    (x as isize - 2).clamp(0, dim as isize - 1) as usize,
                    (y as isize - 2).clamp(0, dim as isize - 1) as usize,
                );
                let i = (sy * dim + sx) * 4;
                data.push([rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]);
            }
        }
        Some(Dem { dim, stride, data, unpack })
    }

    fn idx(&self, x: isize, y: isize) -> usize {
        ((y + 2) as usize) * self.stride + (x + 2) as usize
    }

    /// `backfillBorder`: copy the neighbor's edge into this tile's border (`dx`, `dy` in -1..=1).
    pub fn backfill(&mut self, border: &Dem, dx: isize, dy: isize) {
        if self.dim != border.dim {
            return;
        }
        let d = self.dim as isize;
        let (mut x0, mut x1, mut y0, mut y1) = (dx * d, dx * d + d, dy * d, dy * d + d);
        match dx {
            -1 => x0 = x1 - 2,
            1 => x1 = x0 + 2,
            _ => {}
        }
        match dy {
            -1 => y0 = y1 - 2,
            1 => y1 = y0 + 2,
            _ => {}
        }
        let (ox, oy) = (-dx * d, -dy * d);
        for y in y0..y1 {
            for x in x0..x1 {
                let v = border.data[border.idx(x + ox, y + oy)];
                let i = self.idx(x, y);
                self.data[i] = v;
            }
        }
    }

    /// Side in texels, without the border.
    pub fn dim(&self) -> usize {
        self.dim
    }

    /// Elevation (meters) at a position in texels from the tile's top-left corner, interpolated
    /// bilinearly between texel centers, across the border near the edges.
    pub fn elevation_at(&self, x: f64, y: f64) -> f64 {
        let u = self.unpack;
        let at = |x: isize, y: isize| {
            let p = self.data[self.idx(x, y)];
            p[0] as f64 * u[0] as f64 + p[1] as f64 * u[1] as f64 + p[2] as f64 * u[2] as f64 - u[3] as f64
        };
        let max = self.dim as f64 + 1.0 - 1e-9;
        let (tx, ty) = ((x - 0.5).clamp(-2.0, max - 1.0), (y - 0.5).clamp(-2.0, max - 1.0));
        let (x0, y0) = (tx.floor(), ty.floor());
        let (fx, fy) = (tx - x0, ty - y0);
        let (x0, y0) = (x0 as isize, y0 as isize);
        let top = at(x0, y0) * (1.0 - fx) + at(x0 + 1, y0) * fx;
        let bottom = at(x0, y0 + 1) * (1.0 - fx) + at(x0 + 1, y0 + 1) * fx;
        top * (1.0 - fy) + bottom * fy
    }

    /// The `hillshadePrepare` pass: slopes as `(dx, dy)` unorm8, `(dim+2)²` texels.
    pub fn prepare(&self, zoom: f64, identity: bool) -> Texture {
        let size = self.dim + 2;
        let u = self.unpack;
        let elevations: Vec<f32> =
            self.data.iter().map(|p| p[0] as f32 * u[0] + p[1] as f32 * u[1] + p[2] as f32 * u[2] - u[3]).collect();
        let elevation = |x: usize, y: usize| elevations[y * self.stride + x];
        let zoom = zoom as f32;
        let factor = if zoom < 2.0 {
            0.4
        } else if zoom < 4.5 {
            0.35
        } else {
            0.3
        };
        let exaggeration = if zoom < 15.0 { (zoom - 15.0) * factor } else { 0.0 };
        // log2 of the world width in CRS units (40075016.69 m for Mercator, 180 for identity).
        let world_log2 = if identity { 180.0_f32.log2() } else { 25.2562 };
        let scale = self.dim as f32 / (exaggeration + (3.0 + world_log2 - zoom)).exp2();
        let unorm = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let mut data = Vec::with_capacity(size * size * 4);
        for py in 0..size {
            for px in 0..size {
                // Texel (px+1, py+1) of the padded DEM and its eight neighbors.
                let e = |dx: usize, dy: usize| elevation(px + dx, py + dy);
                let (a, b, c) = (e(0, 0), e(1, 0), e(2, 0));
                let (d, f) = (e(0, 1), e(2, 1));
                let (g, h, i) = (e(0, 2), e(1, 2), e(2, 2));
                let dx = ((c + f + f + i) - (a + d + d + g)) * scale;
                let dy = ((g + h + h + i) - (a + b + b + c)) * scale;
                data.extend_from_slice(&[unorm(dx / 8.0 + 128.0 / 255.0), unorm(dy / 8.0 + 128.0 / 255.0), 255, 255]);
            }
        }
        Texture::new(&Image { w: size, h: size, data }, false)
    }
}

/// A drawn tile's DEM after `backfillDEM`, shared by its source's layers in one render; the
/// hillshade slopes are prepared on first use (`needsHillshadePrepare`).
pub struct DemTile {
    pub dem: Dem,
    slopes: OnceCell<Texture>,
}

impl DemTile {
    pub fn new(dem: Dem) -> DemTile {
        DemTile { dem, slopes: OnceCell::new() }
    }

    pub fn slopes(&self, zoom: f64, identity: bool) -> &Texture {
        self.slopes.get_or_init(|| self.dem.prepare(zoom, identity))
    }
}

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
    pub fn new(layer: &Layer, ctx: &Ctx) -> Option<HillshadeParams> {
        Self::new_inner(layer, ctx, false)
    }

    pub fn new_projected(layer: &Layer, ctx: &Ctx, local_viewport: bool) -> Option<HillshadeParams> {
        Self::new_inner(layer, ctx, local_viewport)
    }

    fn new_inner(layer: &Layer, ctx: &Ctx, allow_local_viewport: bool) -> Option<HillshadeParams> {
        let t = super::dummy_tile();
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
            Value::ColorArray(a) => a.iter().map(|c| super::rgba_from_color(c, 1.0)).collect(),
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
        let bearing = -ctx.transform.bearing_rad;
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

/// A tile quad's two triangles, pixel-aligned like rasters: screen corners and the tile
/// fraction (`a_pos / 8192`) as varyings.
fn quad_triangles(ctx: &Ctx, tile: &RenderTile) -> [([[f64; 2]; 3], [[f32; 2]; 3]); 2] {
    let to_world = ctx.tile_to_world(tile);
    let off = ctx.transform.aligned_offset();
    let screen = |p: [f64; 2]| {
        let w = to_world(p);
        ctx.transform.world_to_screen([w[0] + off[0], w[1] + off[1]])
    };
    let corners = [[0.0, 0.0], [EXTENT, 0.0], [0.0, EXTENT], [EXTENT, EXTENT]];
    let pts = corners.map(screen);
    let uv = corners.map(|c| [(c[0] / EXTENT) as f32, (c[1] / EXTENT) as f32]);
    [[1, 0, 2], [1, 2, 3]].map(|tri| (tri.map(|i| pts[i]), tri.map(|i| uv[i])))
}

/// Draw a tile quad; `shade` gets the tile fraction.
fn draw_quad(
    target: &mut Target,
    ctx: &Ctx,
    tile: &RenderTile,
    mask: Option<&Mask>,
    shade: &mut impl FnMut(&[f32; 2]) -> Option<Rgba>,
) {
    for (p, v) in quad_triangles(ctx, tile) {
        raster::triangle(target, mask, p, v, shade);
    }
}

/// Draw one tile's hillshade, preparing its slopes only if a pixel is drawn (a tile in the
/// cropped margin only lends its border to its neighbors).
pub fn draw_hillshade_tile(
    target: &mut Target,
    ctx: &Ctx,
    tile: &RenderTile,
    dem: &DemTile,
    params: &HillshadeParams,
    mask: Option<&Mask>,
) {
    // `u_latrange`: latitudes of the tile's top and bottom edges.
    let identity = ctx.transform.identity;
    let (lat0, lat1) = if identity {
        (0.0, 0.0)
    } else {
        let n = (1u64 << tile.canonical.z) as f64;
        let lat = |y: f64| crate::tile::mercator_lat(y / n);
        (lat(tile.canonical.y as f64) as f32, lat(tile.canonical.y as f64 + 1.0) as f32)
    };
    // The slopes texture is `dim + 2` texels square.
    let (sw, sh) = ((dem.dem.dim + 2) as f32, (dem.dem.dim + 2) as f32);
    // Raster sources are not reparsed when overzoomed: their tiles keep `overscaledZ` = the
    // canonical zoom.
    let zoom = tile.canonical.z as f64;
    let mut shade = |v: &[f32; 2]| {
        let tp = [(v[0] * (sw - 2.0) + 1.0) / sw, (v[1] * (sh - 2.0) + 1.0) / sh];
        let px = dem.slopes(zoom, identity).sample(tp[0], tp[1], params.filter, params.filter, 0.0);
        let scale_factor = ((lat0 - lat1) * (1.0 - v[1]) + lat1).to_radians().cos();
        let deriv = [(px[0] - 128.0 / 255.0) * 8.0 / scale_factor, (px[1] - 128.0 / 255.0) * 8.0 / scale_factor];
        Some(params.shade(deriv))
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if params.method == 0 {
        let s4 = simd::Standard::new(params, lat0, lat1, sw, sh);
        let mut shade4 =
            |v: &[core::arch::wasm32::v128; 2], k: &super::x4::K| s4.shade(dem.slopes(zoom, identity), v, k);
        for (p, v) in quad_triangles(ctx, tile) {
            super::x4::triangle(target, mask, p, v, &mut shade, &mut shade4);
        }
        return;
    }
    draw_quad(target, ctx, tile, mask, &mut shade);
}

/// The standard hillshade for four pixels of a row at once (WASM SIMD): the slope sampling,
/// `scale_factor` and `HillshadeParams::shade` with the same operations in the same order per
/// lane, and musl's trigonometry lane by lane (`libm4`), so the image is bit for bit the scalar one.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
mod simd {
    use super::super::libm4::L4;
    use super::super::x4;
    use super::*;
    use core::arch::wasm32::*;

    fn f(x: f32) -> v128 {
        f32x4_splat(core::hint::black_box(x))
    }

    /// `HillshadeParams` of the standard method, and the tile's latitudes and slope texture
    /// size, as vectors.
    pub struct Standard {
        l: L4,
        filter: Filter,
        sw2: v128,
        inv_sw: v128,
        sh2: v128,
        inv_sh: v128,
        one: v128,
        half: v128,
        two: v128,
        zero: v128,
        dlat: v128,
        lat1: v128,
        rad: v128,
        mid255: v128,
        eight_over_255: v128,
        inv255: v128,
        q: v128,
        q2: v128,
        azimuth: v128,
        inv_pi: v128,
        half_pi: v128,
        k: v128,
        /// `((base^slope - 1) / base_max) * max` unless the exaggeration is 0.5.
        pow: Option<(f32, f32, f32)>,
        accent: [v128; 4],
        shadow: [v128; 4],
        diff: [v128; 4],
        /// The last group's v[1] and scale factor.
        cache: core::cell::Cell<Option<(v128, v128)>>,
    }

    impl Standard {
        pub fn new(p: &HillshadeParams, lat0: f32, lat1: f32, sw: f32, sh: f32) -> Standard {
            let intensity = p.exaggeration;
            let max = 0.5 * PI;
            let (sh0, hi0) = (p.shadows[0], p.highlights[0]);
            Standard {
                l: L4::new(),
                filter: p.filter,
                sw2: f(sw - 2.0),
                inv_sw: f(1.0 / sw),
                sh2: f(sh - 2.0),
                inv_sh: f(1.0 / sh),
                one: f(1.0),
                half: f(0.5),
                two: f(2.0),
                zero: f(0.0),
                dlat: f(lat0 - lat1),
                lat1: f(lat1),
                rad: f(PI / 180.0),
                mid255: f(128.0),
                eight_over_255: f(8.0 / 255.0),
                inv255: f(1.0 / 255.0),
                q: f(0.625),
                q2: f(0.625 * 0.625),
                azimuth: f(p.azimuth),
                inv_pi: f(1.0 / PI),
                half_pi: f(PI / 2.0),
                k: f((intensity * 2.0).clamp(0.0, 1.0)),
                pow: (intensity != 0.5).then_some((p.base, p.base_max, max)),
                accent: p.accent.map(f),
                shadow: sh0.map(f),
                diff: std::array::from_fn(|k| f(hi0[k] - sh0[k])),
                cache: core::cell::Cell::new(None),
            }
        }

        /// The slopes `tex` at tile fractions `v`, shaded.
        pub fn shade(&self, tex: &Texture, v: &[v128; 2], k: &x4::K) -> x4::Shaded {
            let tp0 = f32x4_mul(f32x4_add(f32x4_mul(v[0], self.sw2), self.one), self.inv_sw);
            let tp1 = f32x4_mul(f32x4_add(f32x4_mul(v[1], self.sh2), self.one), self.inv_sh);
            let (lvl, filter) = tex.level(self.filter, self.filter, 0.0);
            let px = x4::sample_pixels_raw::<2>((&lvl.px, lvl.w, lvl.h, filter), tp0, tp1, k);
            // The scale factor depends on v[1] only (constant along rows of an unrotated tile).
            let inv_scale = if let Some((cv, cs)) = self.cache.get()
                && u32x4_all_true(i32x4_eq(cv, v[1]))
            {
                cs
            } else {
                let lat = f32x4_add(f32x4_mul(self.dlat, f32x4_sub(self.one, v[1])), self.lat1);
                let s = f32x4_div(self.eight_over_255, self.l.sin_cos(f32x4_mul(lat, self.rad)).1);
                self.cache.set(Some((v[1], s)));
                s
            };
            let d = [px[0], px[1]].map(|p| f32x4_mul(f32x4_sub(p, self.mid255), inv_scale));
            x4::Shaded { draw: u32x4_splat(u32::MAX), c: self.shade_deriv(d), uniform: None }
        }

        /// Direct projected sampling for four pixels in one tile: pre-scaled `tp0`/`tp1` texture
        /// coordinates, `inv_scale = 8.0 / cos(lat)`, and optional local-viewport rotation `(cos, sin)`.
        #[inline]
        pub fn shade_direct(
            &self,
            tex: &Texture,
            tp0: v128,
            tp1: v128,
            inv_scale: v128,
            rot: Option<(v128, v128)>,
            k: &x4::K,
        ) -> [v128; 4] {
            let (lvl, filter) = tex.level(self.filter, self.filter, 0.0);
            let px = x4::sample_pixels_raw::<2>((&lvl.px, lvl.w, lvl.h, filter), tp0, tp1, k);
            let scale = f32x4_mul(inv_scale, self.inv255);
            let mut d = [px[0], px[1]].map(|p| f32x4_mul(f32x4_sub(p, self.mid255), scale));
            if let Some((cos_t, sin_t)) = rot {
                let (gx, gy) = (d[0], d[1]);
                d = [
                    f32x4_add(f32x4_mul(gx, cos_t), f32x4_mul(gy, sin_t)),
                    f32x4_sub(f32x4_mul(gy, cos_t), f32x4_mul(gx, sin_t)),
                ];
            }
            self.shade_deriv(d)
        }

        #[inline]
        fn shade_deriv(&self, d: [v128; 2]) -> [v128; 4] {
            // `shade`, standard method.
            let len2 = f32x4_add(f32x4_mul(d[0], d[0]), f32x4_mul(d[1], d[1]));
            let (sin, cos) = match self.pow {
                None => {
                    // For exaggeration == 0.5, scaled == atan(q * len), so
                    // cos(atan(t)) = 1 / sqrt(1 + t^2), sin(atan(t)) = t / sqrt(1 + t^2).
                    let t2 = f32x4_mul(self.q2, len2);
                    let inv = f32x4_div(self.one, f32x4_sqrt(f32x4_add(self.one, t2)));
                    (f32x4_mul(f32x4_sqrt(t2), inv), inv)
                }
                Some((base, base_max, max)) => {
                    let slope = self.l.atan(f32x4_mul(self.q, f32x4_sqrt(len2)));
                    let s = [
                        f32x4_extract_lane::<0>(slope),
                        f32x4_extract_lane::<1>(slope),
                        f32x4_extract_lane::<2>(slope),
                        f32x4_extract_lane::<3>(slope),
                    ]
                    .map(|s| base.powf(s));
                    let p = f32x4(s[0], s[1], s[2], s[3]);
                    let scaled = f32x4_mul(f32x4_div(f32x4_sub(p, self.one), f32x4_splat(base_max)), f32x4_splat(max));
                    self.l.sin_cos(scaled)
                }
            };
            let aspect = v128_bitselect(
                self.l.atan2(d[1], f32x4_neg(d[0])),
                v128_bitselect(self.half_pi, f32x4_neg(self.half_pi), f32x4_gt(d[1], self.zero)),
                f32x4_ne(d[0], self.zero),
            );
            // GLSL `mod(x, 2)`.
            let x = f32x4_add(f32x4_mul(f32x4_add(aspect, self.azimuth), self.inv_pi), self.half);
            let m = f32x4_sub(x, f32x4_mul(self.two, f32x4_floor(f32x4_mul(x, self.half))));
            let shade = f32x4_abs(f32x4_sub(m, self.one));
            let ka = f32x4_mul(f32x4_sub(self.one, cos), self.k);
            let ks = f32x4_mul(sin, self.k);
            let sc: [v128; 4] =
                std::array::from_fn(|c| f32x4_mul(f32x4_add(self.shadow[c], f32x4_mul(self.diff[c], shade)), ks));
            let inv = f32x4_sub(self.one, sc[3]);
            std::array::from_fn(|c| f32x4_add(f32x4_mul(f32x4_mul(self.accent[c], ka), inv), sc[c]))
        }
    }
}

/// `color-relief-color` as a ramp: elevation stops and their colors (`_createColorRamp`), only
/// from a top-level `interpolate` (anything else draws transparent).
pub struct ColorRamp {
    elevations: Vec<f64>,
    /// Premultiplied on upload, from unpremultiplied bytes (`RGBAImage.setPixel`).
    colors: Vec<[u8; 4]>,
    opacity: f32,
    filter: Filter,
}

/// `RGBAImage.setPixel` (unpremultiplied bytes) followed by the premultiplying upload.
pub fn ramp_texel(c: &crate::expression::color::Color) -> [u8; 4] {
    let [red, green, blue, alpha] = c.premultiplied_rgba();
    let a = (alpha * 255.0).round();
    let un = |v: f64| if alpha == 0.0 { 0.0 } else { (v * 255.0 / alpha).round() };
    let pm = |v: f64| (un(v) * a / 255.0).round().clamp(0.0, 255.0) as u8;
    [pm(red), pm(green), pm(blue), a as u8]
}

impl ColorRamp {
    pub fn new(layer: &Layer, ctx: &Ctx) -> ColorRamp {
        let t = super::dummy_tile();
        let prop = layer.paint(crate::expression::style::Paint::ColorReliefColor);
        let mut elevations = Vec::new();
        let mut colors = Vec::new();
        if prop.is_zoom_constant()
            && let Some(labels) = prop.interpolate_labels()
        {
            for &l in labels {
                let g = ctx.eval_context(ctx.transform.zoom).with_elevation(l);
                let c = prop.evaluate_color(&g).unwrap_or(crate::expression::color::Color::TRANSPARENT);
                elevations.push(l);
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
        ColorRamp {
            elevations,
            colors,
            opacity: num(&ctx.paint(layer, crate::expression::style::Paint::ColorReliefOpacity, None, &t)) as f32,
            filter: if ctx.paint(layer, "resampling", None, &t).as_str() == Some("nearest") {
                Filter::Nearest
            } else {
                Filter::Linear
            },
        }
    }
}

/// `packDEMData`: an elevation in the DEM's 8-bit encoding.
fn pack(v: f64, u: [f32; 4]) -> [u8; 3] {
    let f = u.map(|x| x as f64);
    let min = [f[0], f[1], f[2]].into_iter().filter(|&x| x != 0.0).fold(f64::INFINITY, f64::min);
    if min == f64::INFINITY {
        return [0; 3];
    }
    let scaled = ((v + f[3]) / min).round();
    let ch = |factor: f64| if factor == 0.0 { 0 } else { ((scaled * min / factor).floor() % 256.0) as i64 as u8 };
    [ch(f[0]), ch(f[1]), ch(f[2])]
}

/// Draw one tile of a color-relief layer.
pub fn draw_color_relief_tile(
    target: &mut Target,
    ctx: &Ctx,
    tile: &RenderTile,
    dem: &Dem,
    ramp: &ColorRamp,
    mask: Option<&Mask>,
) {
    let u = dem.unpack;
    let unpack = |p: [f32; 3]| p[0] * 255.0 * u[0] + p[1] * 255.0 * u[1] + p[2] * 255.0 * u[2] - u[3];
    // Elevation stops round-trip through the 8-bit encoding.
    let stops: Vec<f32> = ramp.elevations.iter().map(|&e| pack(e, u).map(|b| b as f32 / 255.0)).map(unpack).collect();
    let n = stops.len();
    let stride = dem.stride as f32;
    // The DEM texture (`premultiply: false`), filtered on the encoded bytes.
    let texel = |x: i64, y: i64| {
        let (x, y) = (x.clamp(0, dem.stride as i64 - 1) as usize, y.clamp(0, dem.stride as i64 - 1) as usize);
        let p = dem.data[y * dem.stride + x];
        [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0]
    };
    let sample = |s: f32, t: f32| -> [f32; 3] {
        let (x, y) = (s * stride, t * stride);
        if ramp.filter == Filter::Nearest {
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
    };
    let scale = (stride - 4.0) / stride;
    let eps = 2.0 / stride;
    let lookup = |el: f32| {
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
        // GPUs sample a NaN coordinate (equal stops: 0 / 0) as 0.
        let x = if x.is_nan() { 0.0 } else { x };
        let t = x * n as f32 - 0.5;
        let i0 = t.floor();
        let c = |i: i64| ramp.colors[i.clamp(0, n as i64 - 1) as usize];
        (c(i0 as i64), c(i0 as i64 + 1), t - i0)
    };
    let mut shade = |v: &[f32; 2]| {
        let (a, b, f) = lookup(unpack(sample(v[0] * scale + eps, v[1] * scale + eps)));
        Some(std::array::from_fn(|i| (a[i] as f32 / 255.0 * (1.0 - f) + b[i] as f32 / 255.0 * f) * ramp.opacity))
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use super::x4;
        use core::arch::wasm32::*;
        let f = f32x4_splat;
        let op_over_255 = f(ramp.opacity / 255.0);
        let mut shade4 = |v: &[v128; 2], k: &x4::K| {
            let uv = |x| f32x4_add(f32x4_mul(x, f(scale)), f(eps));
            let px =
                x4::sample_pixels_raw::<3>((&dem.data, dem.stride, dem.stride, ramp.filter), uv(v[0]), uv(v[1]), k);
            let part = |i: usize| f32x4_mul(px[i], f(u[i]));
            let el = f32x4_sub(f32x4_add(f32x4_add(part(0), part(1)), part(2)), f(u[3]));
            // Each lane can land in a different interval of the elevation ramp.
            let texels = x4::lanes(el).map(lookup);
            let channels = |pixels: [[u8; 4]; 4]| {
                let [a, b, c, d] = pixels.map(u32::from_ne_bytes);
                k.channels_raw::<4>(u32x4(a, b, c, d))
            };
            let a = channels(texels.map(|t| t.0));
            let b = channels(texels.map(|t| t.1));
            let [f0, f1, f2, f3] = texels.map(|t| t.2);
            let f = f32x4(f0, f1, f2, f3);
            let g = f32x4_sub(f32x4_splat(1.0), f);
            let c = std::array::from_fn(|i| f32x4_mul(f32x4_add(f32x4_mul(a[i], g), f32x4_mul(b[i], f)), op_over_255));
            x4::Shaded { c, draw: u32x4_splat(u32::MAX), uniform: None }
        };
        for (p, v) in quad_triangles(ctx, tile) {
            x4::triangle(target, mask, p, v, &mut shade, &mut shade4);
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    draw_quad(target, ctx, tile, mask, &mut shade);
}

/// Symmetric 512-interval LUT for `cos(mercator_lat(my)) = sech(π(1 - 2·my))`
/// (max error < 5e-6 across `[0, 1]`, avoiding per-pixel transcendental calls).
pub(super) fn mercator_cos_lat_lut() -> &'static [f32; 513] {
    static LUT: std::sync::OnceLock<[f32; 513]> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        std::array::from_fn(|i| {
            let y = i as f64 / 1024.0;
            (1.0 / (std::f64::consts::PI * (1.0 - 2.0 * y)).cosh()).max(1e-4) as f32
        })
    })
}

#[inline(always)]
pub(super) fn mercator_cos_lat_with(lut: &[f32; 513], my: f64) -> f32 {
    let y = if my <= 0.5 { my } else { 1.0 - my };
    let f = (y * 1024.0).clamp(0.0, 512.0);
    let i = (f as usize).min(511);
    let t = (f - i as f64) as f32;
    lut[i] + (lut[i + 1] - lut[i]) * t
}

#[cfg(test)]
#[inline(always)]
fn mercator_cos_lat(my: f64) -> f32 {
    mercator_cos_lat_with(mercator_cos_lat_lut(), my)
}

#[inline(always)]
fn wrap_unit(x: f64) -> f64 {
    if (0.0..1.0).contains(&x) { x } else { x - x.floor() }
}

/// Directly sample DEM tiles for `hillshade` at each output pixel of a projected or globe `warp`,
/// bypassing the intermediate Mercator picture, using exact spherical `sech(π(1-2y))` metric slope
/// scaling, and (for non-globe `anchor: "viewport"`) rotating slopes into the local viewport frame
/// via the polar decomposition of the projection's Jacobian.
pub fn draw_direct_hillshade<'a>(
    dst: &mut Target,
    warp: &crate::reproject::Warp,
    tiles: &[(crate::tile::TileId, &'a DemTile)],
    params: &HillshadeParams,
) -> bool {
    if tiles.is_empty() {
        return false;
    }
    let mut zooms: Vec<u8> = tiles.iter().map(|(id, _)| id.z).collect();
    zooms.sort_unstable();
    zooms.reverse();
    zooms.dedup();
    let mut by_id: crate::hash::HashMap<(u8, u32, u32), &DemTile> = crate::hash::HashMap::default();
    for &(id, dem) in tiles {
        by_id.insert((id.z, id.x, id.y), dem);
    }
    let ([w, h], m) = (warp.size, warp.margin);
    let inner_w = w.saturating_sub(2 * m);
    let inner_h = h.saturating_sub(2 * m);
    if inner_w == 0 || inner_h == 0 {
        return false;
    }
    let globe = warp.is_globe();
    let local_vp = params.local_viewport && !globe;
    let single_zoom = (zooms.len() == 1).then_some(zooms[0]);
    let mut prev: Vec<[f64; 2]> = Vec::new();
    let mut curr: Vec<[f64; 2]> = Vec::with_capacity(inner_w);
    let mut next: Vec<[f64; 2]> = Vec::new();
    if local_vp {
        prev.reserve(inner_w);
        next.reserve(inner_w);
        warp.fill_inner_world_row(m, &mut curr);
    }
    let diff = |a: [f64; 2], b: [f64; 2]| -> [f64; 2] {
        let mut dx = b[0] - a[0];
        if dx > 0.5 {
            dx -= 1.0;
        } else if dx < -0.5 {
            dx += 1.0;
        }
        [dx, b[1] - a[1]]
    };
    let smaller = |a: [f64; 2], b: [f64; 2]| {
        if a[0] * a[0] + a[1] * a[1] <= b[0] * b[0] + b[1] * b[1] { a } else { b }
    };
    let cos_lut = mercator_cos_lat_lut();
    // Cache `(z, tx, ty, slopes_tex, scale_uv, offset_uv)` across consecutive pixels in one tile.
    let mut last_tile: Option<(u8, u32, u32, &Texture, f32, f32)> = None;
    let resolve = |z: u8,
                   mx: f64,
                   my: f64,
                   last_tile: &mut Option<(u8, u32, u32, &'a Texture, f32, f32)>|
     -> Option<(f64, f64, u32, u32, &'a Texture, f32, f32)> {
        let n = 1u32 << z;
        let mask = n - 1;
        let scale = n as f64;
        let fx = mx * scale;
        let fy = my * scale;
        let tx = (fx as u32) & mask;
        let ty = (fy as u32).min(mask);
        if let Some((lz, lx, ly, tex, a, b)) = *last_tile
            && lz == z
            && lx == tx
            && ly == ty
        {
            return Some((fx, fy, tx, ty, tex, a, b));
        }
        let dem = by_id.get(&(z, tx, ty)).copied()?;
        let tex = dem.slopes(z as f64, false);
        let sw = (dem.dem.dim + 2) as f32;
        let (a, b) = ((sw - 2.0) / sw, 1.0 / sw);
        *last_tile = Some((z, tx, ty, tex, a, b));
        Some((fx, fy, tx, ty, tex, a, b))
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let simd_std = (params.method == 0).then(|| (simd::Standard::new(params, 0.0, 0.0, 1.0, 1.0), super::x4::K::new()));
    let local_turn = |row: usize,
                      col: usize,
                      p: [f64; 2],
                      prev: &[[f64; 2]],
                      curr: &[[f64; 2]],
                      next: &[[f64; 2]],
                      has_next: bool|
     -> (f32, f32) {
        if col > 0 && col + 1 < inner_w && row > 0 && has_next {
            let (l, r, u, d) = (curr[col - 1], curr[col + 1], prev[col], next[col]);
            if l[0].is_finite() && r[0].is_finite() && u[0].is_finite() && d[0].is_finite() {
                let dmx = r[0] - l[0];
                let dmy_x = d[0] - u[0];
                if dmx.abs() < 0.5 && dmy_x.abs() < 0.5 {
                    let rx = dmx + (d[1] - u[1]);
                    let ry = (r[1] - l[1]) - dmy_x;
                    let len2 = rx * rx + ry * ry;
                    if len2 > 1e-24 {
                        let inv = 1.0 / len2.sqrt();
                        return ((rx * inv) as f32, (ry * inv) as f32);
                    }
                }
            }
        }
        let dm_dx = match (col > 0 && curr[col - 1][0].is_finite(), col + 1 < inner_w && curr[col + 1][0].is_finite()) {
            (true, true) => smaller(diff(curr[col - 1], p), diff(p, curr[col + 1])),
            (false, true) => diff(p, curr[col + 1]),
            (true, false) => diff(curr[col - 1], p),
            (false, false) => [0.0, 0.0],
        };
        let dm_dy = match (row > 0 && prev[col][0].is_finite(), has_next && next[col][0].is_finite()) {
            (true, true) => smaller(diff(prev[col], p), diff(p, next[col])),
            (false, true) => diff(p, next[col]),
            (true, false) => diff(prev[col], p),
            (false, false) => [0.0, 0.0],
        };
        let rx = dm_dx[0] + dm_dy[1];
        let ry = dm_dx[1] - dm_dy[0];
        let len2 = rx * rx + ry * ry;
        if len2 > 1e-24 {
            let inv = 1.0 / len2.sqrt();
            ((rx * inv) as f32, (ry * inv) as f32)
        } else {
            (params.fallback_turn[0], params.fallback_turn[1])
        }
    };
    for row in 0..inner_h {
        let y = m + row;
        let has_next = local_vp && row + 1 < inner_h;
        if local_vp {
            if has_next {
                warp.fill_inner_world_row(y + 1, &mut next);
            } else {
                next.clear();
            }
        } else {
            warp.fill_inner_world_row(y, &mut curr);
        }
        let row_base = y * dst.w + m;
        let mut col = 0usize;
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        if let Some((ref s4, ref k)) = simd_std {
            use core::arch::wasm32::*;
            while col + 4 <= inner_w {
                let mut ok = true;
                let mut shared: Option<(u8, u32, u32, &'a Texture, f32, f32)> = None;
                let mut tp0 = [0.0f32; 4];
                let mut tp1 = [0.0f32; 4];
                let mut inv = [0.0f32; 4];
                for j in 0..4 {
                    let p = curr[col + j];
                    if !(p[0].is_finite() && p[1].is_finite()) {
                        ok = false;
                        break;
                    }
                    let my = if globe {
                        p[1].clamp(0.0, 1.0 - 1e-12)
                    } else if (0.0..1.0).contains(&p[1]) {
                        p[1]
                    } else {
                        ok = false;
                        break;
                    };
                    let mx = wrap_unit(p[0]);
                    let hit = if let Some(z) = single_zoom {
                        resolve(z, mx, my, &mut last_tile).map(|h| (z, h))
                    } else {
                        zooms.iter().find_map(|&z| resolve(z, mx, my, &mut last_tile).map(|h| (z, h)))
                    };
                    let Some((z, (fx, fy, tx, ty, tex, a, b))) = hit else {
                        ok = false;
                        break;
                    };
                    if let Some((sz, sx, sy, ..)) = shared {
                        if sz != z || sx != tx || sy != ty {
                            ok = false;
                            break;
                        }
                    } else {
                        shared = Some((z, tx, ty, tex, a, b));
                    }
                    let u = (fx - tx as f64).clamp(0.0, 1.0) as f32;
                    let v = (fy - ty as f64).clamp(0.0, 1.0) as f32;
                    tp0[j] = u * a + b;
                    tp1[j] = v * a + b;
                    inv[j] = 8.0 / mercator_cos_lat_with(cos_lut, my);
                }
                if ok && let Some((_, _, _, tex, _, _)) = shared {
                    let rot = local_vp.then(|| {
                        let mut ct = [0.0f32; 4];
                        let mut st = [0.0f32; 4];
                        for j in 0..4 {
                            let (c, s) = local_turn(row, col + j, curr[col + j], &prev, &curr, &next, has_next);
                            ct[j] = c;
                            st[j] = s;
                        }
                        (f32x4(ct[0], ct[1], ct[2], ct[3]), f32x4(st[0], st[1], st[2], st[3]))
                    });
                    let c = s4.shade_direct(
                        tex,
                        f32x4(tp0[0], tp0[1], tp0[2], tp0[3]),
                        f32x4(tp1[0], tp1[1], tp1[2], tp1[3]),
                        f32x4(inv[0], inv[1], inv[2], inv[3]),
                        rot,
                        k,
                    );
                    super::x4::blend_row4(dst, row_base + col, c);
                    col += 4;
                    continue;
                }
                // Boundary/seam quad: fall back to scalar for these 4 pixels.
                for j in 0..4 {
                    let c_idx = col + j;
                    let p = curr[c_idx];
                    if !(p[0].is_finite() && p[1].is_finite()) {
                        continue;
                    }
                    let my = if globe {
                        p[1].clamp(0.0, 1.0 - 1e-12)
                    } else if (0.0..1.0).contains(&p[1]) {
                        p[1]
                    } else {
                        continue;
                    };
                    let mx = wrap_unit(p[0]);
                    let hit = if let Some(z) = single_zoom {
                        resolve(z, mx, my, &mut last_tile)
                    } else {
                        zooms.iter().find_map(|&z| resolve(z, mx, my, &mut last_tile))
                    };
                    let Some((fx, fy, tx, ty, tex, a, b)) = hit else { continue };
                    let u = (fx - tx as f64).clamp(0.0, 1.0) as f32;
                    let v = (fy - ty as f64).clamp(0.0, 1.0) as f32;
                    let px = tex.sample(u * a + b, v * a + b, params.filter, params.filter, 0.0);
                    let inv_scale = 8.0 / mercator_cos_lat_with(cos_lut, my);
                    let mut deriv = [(px[0] - 128.0 / 255.0) * inv_scale, (px[1] - 128.0 / 255.0) * inv_scale];
                    if local_vp {
                        let (cos_t, sin_t) = local_turn(row, c_idx, p, &prev, &curr, &next, has_next);
                        deriv = [deriv[0] * cos_t + deriv[1] * sin_t, -deriv[0] * sin_t + deriv[1] * cos_t];
                    }
                    dst.blend(row_base + c_idx, params.shade(deriv));
                }
                col += 4;
            }
        }
        while col < inner_w {
            let p = curr[col];
            if p[0].is_finite() && p[1].is_finite() {
                let my_opt = if globe {
                    Some(p[1].clamp(0.0, 1.0 - 1e-12))
                } else if (0.0..1.0).contains(&p[1]) {
                    Some(p[1])
                } else {
                    None
                };
                if let Some(my) = my_opt {
                    let mx = wrap_unit(p[0]);
                    let hit = if let Some(z) = single_zoom {
                        resolve(z, mx, my, &mut last_tile)
                    } else {
                        zooms.iter().find_map(|&z| resolve(z, mx, my, &mut last_tile))
                    };
                    if let Some((fx, fy, tx, ty, tex, a, b)) = hit {
                        let u = (fx - tx as f64).clamp(0.0, 1.0) as f32;
                        let v = (fy - ty as f64).clamp(0.0, 1.0) as f32;
                        let px = tex.sample(u * a + b, v * a + b, params.filter, params.filter, 0.0);
                        let inv_scale = 8.0 / mercator_cos_lat_with(cos_lut, my);
                        let mut deriv = [(px[0] - 128.0 / 255.0) * inv_scale, (px[1] - 128.0 / 255.0) * inv_scale];
                        if local_vp {
                            let (cos_t, sin_t) = local_turn(row, col, p, &prev, &curr, &next, has_next);
                            deriv = [deriv[0] * cos_t + deriv[1] * sin_t, -deriv[0] * sin_t + deriv[1] * cos_t];
                        }
                        dst.blend(row_base + col, params.shade(deriv));
                    }
                }
            }
            col += 1;
        }
        if local_vp {
            std::mem::swap(&mut prev, &mut curr);
            std::mem::swap(&mut curr, &mut next);
        }
    }
    true
}

/// Directly sample DEM tiles for `color-relief` at each output pixel of a projected or globe `warp`,
/// bypassing the intermediate Mercator picture and double bilinear resampling.
pub fn draw_direct_color_relief(
    dst: &mut Target,
    warp: &crate::reproject::Warp,
    tiles: &[(crate::tile::TileId, &DemTile)],
    ramp: &ColorRamp,
) -> bool {
    let stops: Vec<f32> = ramp.elevations.iter().map(|&v| v as f32).collect();
    let n_stops = stops.len();
    if tiles.is_empty() || n_stops < 2 || ramp.opacity == 0.0 {
        return false;
    }
    let mut zooms: Vec<u8> = tiles.iter().map(|(id, _)| id.z).collect();
    zooms.sort_unstable();
    zooms.reverse();
    zooms.dedup();
    let mut by_id: crate::hash::HashMap<(u8, u32, u32), &Dem> = crate::hash::HashMap::default();
    for &(id, dem) in tiles {
        by_id.insert((id.z, id.x, id.y), &dem.dem);
    }
    let ([w, h], m) = (warp.size, warp.margin);
    let inner_w = w.saturating_sub(2 * m);
    let inner_h = h.saturating_sub(2 * m);
    if inner_w == 0 || inner_h == 0 {
        return false;
    }
    let globe = warp.is_globe();
    let single_zoom = (zooms.len() == 1).then_some(zooms[0]);
    let mut row_world: Vec<[f64; 2]> = Vec::with_capacity(inner_w);
    let mut last_tile: Option<(u8, u32, u32, &Dem)> = None;
    let lookup = |el: f32| {
        let (mut l, mut r) = (0usize, n_stops - 1);
        let (mut el_l, mut el_r) = (stops[l], stops[r]);
        while r - l > 1 {
            let mid = (l + r) / 2;
            if el < stops[mid] {
                r = mid;
                el_r = stops[mid];
            } else {
                l = mid;
                el_l = stops[mid];
            }
        }
        let x = (l as f32 + (el - el_l) / (el_r - el_l) + 0.5) / n_stops as f32;
        let x = if x.is_nan() { 0.0 } else { x };
        let t = x * n_stops as f32 - 0.5;
        let i0 = t.floor();
        let c = |i: i64| ramp.colors[i.clamp(0, n_stops as i64 - 1) as usize];
        (c(i0 as i64), c(i0 as i64 + 1), t - i0)
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let k_simd = super::x4::K::new();
    for row in 0..inner_h {
        let y = m + row;
        warp.fill_inner_world_row(y, &mut row_world);
        let row_base = y * dst.w + m;
        let mut col = 0usize;
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            use super::x4;
            use core::arch::wasm32::*;
            let f = f32x4_splat;
            while col + 4 <= inner_w {
                let mut ok = true;
                let mut shared: Option<(u8, u32, u32, &Dem)> = None;
                let mut su = [0.0f32; 4];
                let mut sv = [0.0f32; 4];
                for j in 0..4 {
                    let p = row_world[col + j];
                    if !(p[0].is_finite() && p[1].is_finite()) {
                        ok = false;
                        break;
                    }
                    let my = if globe {
                        p[1].clamp(0.0, 1.0 - 1e-12)
                    } else if (0.0..1.0).contains(&p[1]) {
                        p[1]
                    } else {
                        ok = false;
                        break;
                    };
                    let mx = wrap_unit(p[0]);
                    let hit = if let Some(z) = single_zoom {
                        let n = 1u32 << z;
                        let scale = n as f64;
                        let fx = mx * scale;
                        let fy = my * scale;
                        let tx = (fx as u32) & (n - 1);
                        let ty = (fy as u32).min(n - 1);
                        let dem = match last_tile {
                            Some((lz, lx, ly, d)) if lz == z && lx == tx && ly == ty => Some(d),
                            _ => by_id.get(&(z, tx, ty)).copied().inspect(|&d| last_tile = Some((z, tx, ty, d))),
                        };
                        dem.map(|d| (z, fx, fy, tx, ty, d))
                    } else {
                        zooms.iter().find_map(|&z| {
                            let n = 1u32 << z;
                            let scale = n as f64;
                            let fx = mx * scale;
                            let fy = my * scale;
                            let tx = (fx as u32) & (n - 1);
                            let ty = (fy as u32).min(n - 1);
                            let dem = match last_tile {
                                Some((lz, lx, ly, d)) if lz == z && lx == tx && ly == ty => Some(d),
                                _ => by_id.get(&(z, tx, ty)).copied().inspect(|&d| last_tile = Some((z, tx, ty, d))),
                            }?;
                            Some((z, fx, fy, tx, ty, dem))
                        })
                    };
                    let Some((z, fx, fy, tx, ty, dem)) = hit else {
                        ok = false;
                        break;
                    };
                    if let Some((sz, sx, sy, _)) = shared {
                        if sz != z || sx != tx || sy != ty {
                            ok = false;
                            break;
                        }
                    } else {
                        shared = Some((z, tx, ty, dem));
                    }
                    let u = (fx - tx as f64).clamp(0.0, 1.0) as f32;
                    let v = (fy - ty as f64).clamp(0.0, 1.0) as f32;
                    let inv_stride = 1.0 / dem.stride as f32;
                    let dim = dem.dim as f32;
                    su[j] = (u * dim + 2.0) * inv_stride;
                    sv[j] = (v * dim + 2.0) * inv_stride;
                }
                if ok && let Some((_, _, _, dem)) = shared {
                    let px = x4::sample_pixels_raw::<3>(
                        (&dem.data, dem.stride, dem.stride, ramp.filter),
                        f32x4(su[0], su[1], su[2], su[3]),
                        f32x4(sv[0], sv[1], sv[2], sv[3]),
                        &k_simd,
                    );
                    let u = dem.unpack;
                    let part = |i: usize| f32x4_mul(px[i], f(u[i]));
                    let el = f32x4_sub(f32x4_add(f32x4_add(part(0), part(1)), part(2)), f(u[3]));
                    let texels = x4::lanes(el).map(&lookup);
                    let channels = |pixels: [[u8; 4]; 4]| {
                        let [a, b, c, d] = pixels.map(u32::from_ne_bytes);
                        k_simd.channels_raw::<4>(u32x4(a, b, c, d))
                    };
                    let a = channels(texels.map(|t| t.0));
                    let b = channels(texels.map(|t| t.1));
                    let [f0, f1, f2, f3] = texels.map(|t| t.2);
                    let frac = f32x4(f0, f1, f2, f3);
                    let g = f32x4_sub(f(1.0), frac);
                    let op_over_255 = f(ramp.opacity / 255.0);
                    let c = std::array::from_fn(|i| {
                        f32x4_mul(f32x4_add(f32x4_mul(a[i], g), f32x4_mul(b[i], frac)), op_over_255)
                    });
                    x4::blend_row4(dst, row_base + col, c);
                    col += 4;
                    continue;
                }
                for j in 0..4 {
                    let c_idx = col + j;
                    let p = row_world[c_idx];
                    if !(p[0].is_finite() && p[1].is_finite()) {
                        continue;
                    }
                    let my = if globe {
                        p[1].clamp(0.0, 1.0 - 1e-12)
                    } else if (0.0..1.0).contains(&p[1]) {
                        p[1]
                    } else {
                        continue;
                    };
                    let mx = wrap_unit(p[0]);
                    let hit = if let Some(z) = single_zoom {
                        let n = 1u32 << z;
                        let scale = n as f64;
                        let fx = mx * scale;
                        let fy = my * scale;
                        let tx = (fx as u32) & (n - 1);
                        let ty = (fy as u32).min(n - 1);
                        let dem = match last_tile {
                            Some((lz, lx, ly, d)) if lz == z && lx == tx && ly == ty => Some(d),
                            _ => by_id.get(&(z, tx, ty)).copied().inspect(|&d| last_tile = Some((z, tx, ty, d))),
                        };
                        dem.map(|d| (fx, fy, tx, ty, d))
                    } else {
                        zooms.iter().find_map(|&z| {
                            let n = 1u32 << z;
                            let scale = n as f64;
                            let fx = mx * scale;
                            let fy = my * scale;
                            let tx = (fx as u32) & (n - 1);
                            let ty = (fy as u32).min(n - 1);
                            let dem = match last_tile {
                                Some((lz, lx, ly, d)) if lz == z && lx == tx && ly == ty => Some(d),
                                _ => by_id.get(&(z, tx, ty)).copied().inspect(|&d| last_tile = Some((z, tx, ty, d))),
                            }?;
                            Some((fx, fy, tx, ty, dem))
                        })
                    };
                    let Some((fx, fy, tx, ty, dem)) = hit else { continue };
                    let u = (fx - tx as f64).clamp(0.0, 1.0) as f32;
                    let v = (fy - ty as f64).clamp(0.0, 1.0) as f32;
                    let dim = dem.dim as f32;
                    let s = u * dim + 2.0;
                    let t = v * dim + 2.0;
                    let texel = |x: i64, y: i64| {
                        let (x, y) =
                            (x.clamp(0, dem.stride as i64 - 1) as usize, y.clamp(0, dem.stride as i64 - 1) as usize);
                        let px = dem.data[y * dem.stride + x];
                        [px[0] as f32 / 255.0, px[1] as f32 / 255.0, px[2] as f32 / 255.0]
                    };
                    let rgb = if ramp.filter == Filter::Nearest {
                        texel(s.floor() as i64, t.floor() as i64)
                    } else {
                        let (x, y) = (s - 0.5, t - 0.5);
                        let (x0, y0) = (x.floor(), y.floor());
                        let (fx, fy) = (x - x0, y - y0);
                        let (a, b, c, d) = (
                            texel(x0 as i64, y0 as i64),
                            texel(x0 as i64 + 1, y0 as i64),
                            texel(x0 as i64, y0 as i64 + 1),
                            texel(x0 as i64 + 1, y0 as i64 + 1),
                        );
                        std::array::from_fn(|k| {
                            (a[k] * (1.0 - fx) + b[k] * fx) * (1.0 - fy) + (c[k] * (1.0 - fx) + d[k] * fx) * fy
                        })
                    };
                    let up = dem.unpack;
                    let el = rgb[0] * 255.0 * up[0] + rgb[1] * 255.0 * up[1] + rgb[2] * 255.0 * up[2] - up[3];
                    let (a, b, frac) = lookup(el);
                    let out: Rgba = std::array::from_fn(|i| {
                        (a[i] as f32 / 255.0 * (1.0 - frac) + b[i] as f32 / 255.0 * frac) * ramp.opacity
                    });
                    dst.blend(row_base + c_idx, out);
                }
                col += 4;
            }
        }
        while col < inner_w {
            let p = row_world[col];
            if p[0].is_finite() && p[1].is_finite() {
                let my_opt = if globe {
                    Some(p[1].clamp(0.0, 1.0 - 1e-12))
                } else if (0.0..1.0).contains(&p[1]) {
                    Some(p[1])
                } else {
                    None
                };
                if let Some(my) = my_opt {
                    let mx = wrap_unit(p[0]);
                    let hit = if let Some(z) = single_zoom {
                        let n = 1u32 << z;
                        let scale = n as f64;
                        let fx = mx * scale;
                        let fy = my * scale;
                        let tx = (fx as u32) & (n - 1);
                        let ty = (fy as u32).min(n - 1);
                        let dem = match last_tile {
                            Some((lz, lx, ly, d)) if lz == z && lx == tx && ly == ty => Some(d),
                            _ => by_id.get(&(z, tx, ty)).copied().inspect(|&d| last_tile = Some((z, tx, ty, d))),
                        };
                        dem.map(|d| (fx, fy, tx, ty, d))
                    } else {
                        zooms.iter().find_map(|&z| {
                            let n = 1u32 << z;
                            let scale = n as f64;
                            let fx = mx * scale;
                            let fy = my * scale;
                            let tx = (fx as u32) & (n - 1);
                            let ty = (fy as u32).min(n - 1);
                            let dem = match last_tile {
                                Some((lz, lx, ly, d)) if lz == z && lx == tx && ly == ty => Some(d),
                                _ => by_id.get(&(z, tx, ty)).copied().inspect(|&d| last_tile = Some((z, tx, ty, d))),
                            }?;
                            Some((fx, fy, tx, ty, dem))
                        })
                    };
                    if let Some((fx, fy, tx, ty, dem)) = hit {
                        let u = (fx - tx as f64).clamp(0.0, 1.0) as f32;
                        let v = (fy - ty as f64).clamp(0.0, 1.0) as f32;
                        let dim = dem.dim as f32;
                        let s = u * dim + 2.0;
                        let t = v * dim + 2.0;
                        let texel = |x: i64, y: i64| {
                            let (x, y) = (
                                x.clamp(0, dem.stride as i64 - 1) as usize,
                                y.clamp(0, dem.stride as i64 - 1) as usize,
                            );
                            let px = dem.data[y * dem.stride + x];
                            [px[0] as f32 / 255.0, px[1] as f32 / 255.0, px[2] as f32 / 255.0]
                        };
                        let rgb = if ramp.filter == Filter::Nearest {
                            texel(s.floor() as i64, t.floor() as i64)
                        } else {
                            let (x, y) = (s - 0.5, t - 0.5);
                            let (x0, y0) = (x.floor(), y.floor());
                            let (fx, fy) = (x - x0, y - y0);
                            let (a, b, c, d) = (
                                texel(x0 as i64, y0 as i64),
                                texel(x0 as i64 + 1, y0 as i64),
                                texel(x0 as i64, y0 as i64 + 1),
                                texel(x0 as i64 + 1, y0 as i64 + 1),
                            );
                            std::array::from_fn(|k| {
                                (a[k] * (1.0 - fx) + b[k] * fx) * (1.0 - fy) + (c[k] * (1.0 - fx) + d[k] * fx) * fy
                            })
                        };
                        let up = dem.unpack;
                        let el = rgb[0] * 255.0 * up[0] + rgb[1] * 255.0 * up[1] + rgb[2] * 255.0 * up[2] - up[3];
                        let (a, b, frac) = lookup(el);
                        let out: Rgba = std::array::from_fn(|i| {
                            (a[i] as f32 / 255.0 * (1.0 - frac) + b[i] as f32 / 255.0 * frac) * ramp.opacity
                        });
                        dst.blend(row_base + col, out);
                    }
                }
            }
            col += 1;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_dem_has_no_slope() {
        // mapbox encoding of 0 m: 10000 / 0.1 = 100000 = (1, 134, 160).
        let img = Image { w: 4, h: 4, data: [1u8, 134, 160, 255].repeat(16) };
        let dem = Dem::new(&img, "mapbox", [0.0; 4]).unwrap();
        let tex = dem.prepare(10.0, false);
        let p = tex.sample(0.5, 0.5, Filter::Nearest, Filter::Nearest, 0.0);
        assert_eq!((p[0] * 255.0).round(), 128.0);
        assert_eq!((p[1] * 255.0).round(), 128.0);
    }

    #[test]
    fn mercator_cos_lat_matches_trig_identity() {
        for i in 1..1000 {
            let my = i as f64 / 1000.0;
            let expected = crate::tile::mercator_lat(my).to_radians().cos() as f32;
            let actual = mercator_cos_lat(my);
            assert!((actual - expected).abs() < 6e-6, "my={my}: actual={actual} expected={expected}");
        }
    }
}
