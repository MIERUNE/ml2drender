//! raster-dem layers: `DEMData` (2px padded, backfilled from neighbors); hillshade (the
//! `hillshadePrepare` pass into an 8-bit slope texture, in f32 like the GPU, and the `hillshade`
//! shader with its five methods); color-relief (elevation stops and color ramp textures).

use super::direct::{DirectTiles, TileCursor, finite_diff_xy, inner_dims, world_unit};
use super::raster::{self, Mask, Rgba, Target};
use super::{Ctx, EXTENT, color, num};
use crate::expression::Value;
use crate::image::{Decoded, Filter, Image, Texture};
use crate::reproject::in_cap;
use crate::style::Layer;
use crate::tile::{RenderTile, TileId};
#[cfg(feature = "gpu-prototype")]
pub(crate) mod gpu;

use std::cell::{OnceCell, RefCell};
use std::f32::consts::PI;
use std::rc::Rc;

/// Decoded DEM tile: RGB texels with a 2px border (edge-replicated until backfilled).
#[derive(Clone)]
pub struct Dem {
    dim: usize,
    stride: usize,
    data: Vec<[u8; 4]>,
    /// GL JS packs ramp stops with JS numbers before the shader samples in f32.
    pack_factors: [f64; 4],
    /// Red, green, blue factors and base shift for pixel sampling.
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
        let pack_factors = match encoding {
            "terrarium" => [256.0, 1.0, 1.0 / 256.0, 32768.0],
            "custom" => factors,
            _ => [6553.6, 25.6, 0.1, 10000.0],
        };
        let unpack = pack_factors.map(|f| f as f32);
        let dim = w;
        let stride = dim + 4;
        let mut data = Vec::with_capacity(stride * stride);
        // Copy the original, unpremultiplied RGB values one scanline
        // at a time. Only the two pixels at each end need replication.
        let pixels = rgba.as_chunks::<4>().0;
        for y in 0..stride {
            let start = y.saturating_sub(2).min(dim - 1) * dim;
            let row = &pixels[start..start + dim];
            data.extend_from_slice(&[row[0]; 2]);
            data.extend_from_slice(row);
            data.extend_from_slice(&[row[dim - 1]; 2]);
        }
        Some(Dem { dim, stride, data, pack_factors, unpack })
    }

    fn idx(&self, x: isize, y: isize) -> usize {
        ((y + 2) as usize) * self.stride + (x + 2) as usize
    }

    /// Repeat the outer texels in the border, for sides without a neighbor.
    fn replicate_border(&mut self) {
        let (stride, end) = (self.stride, self.dim + 1);
        for row in self.data.chunks_exact_mut(stride).skip(2).take(self.dim) {
            let (first, last) = (row[2], row[end]);
            row[..2].fill(first);
            row[end + 1..].fill(last);
        }
        for y in 0..2 {
            self.data.copy_within(2 * stride..3 * stride, y * stride);
            self.data.copy_within(end * stride..(end + 1) * stride, (end + 1 + y) * stride);
        }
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
        let stride = self.stride;
        let u = self.unpack;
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
        let mut r0 = vec![0.0f32; stride];
        let mut r1 = vec![0.0f32; stride];
        let mut r2 = vec![0.0f32; stride];
        let mut px = vec![[0u8; 4]; size * size];
        cfg_select! {
            simd => {
                fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                    super::simd::dem_unpack_row(simd, &self.data[..stride], &mut r0, u);
                    super::simd::dem_unpack_row(simd, &self.data[stride..2 * stride], &mut r1, u);
                    for py in 0..size {
                        let y = py + 2;
                        super::simd::dem_unpack_row(simd, &self.data[y * stride..(y + 1) * stride], &mut r2, u);
                        let out_row = &mut px[py * size..(py + 1) * size];
                        super::simd::dem_slope_row(simd, &r0, &r1, &r2, out_row, scale);
                        std::mem::swap(&mut r0, &mut r1);
                        std::mem::swap(&mut r1, &mut r2);
                    }
                });
            }
            _ => {
                let fill_row = |y: usize, dst: &mut [f32]| {
                    let src = &self.data[y * stride..(y + 1) * stride];
                    for (slot, p) in dst.iter_mut().zip(src) {
                        *slot = p[0] as f32 * u[0] + p[1] as f32 * u[1] + p[2] as f32 * u[2] - u[3];
                    }
                };
                fill_row(0, &mut r0);
                fill_row(1, &mut r1);
                let unorm = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
                for py in 0..size {
                    fill_row(py + 2, &mut r2);
                    let out_row = &mut px[py * size..(py + 1) * size];
                    for (col, slot) in out_row.iter_mut().enumerate() {
                        // Texel (col+1, py+1) of the padded DEM and its eight neighbors.
                        let (a, b, c) = (r0[col], r0[col + 1], r0[col + 2]);
                        let (d, f) = (r1[col], r1[col + 2]);
                        let (g, h, i) = (r2[col], r2[col + 1], r2[col + 2]);
                        let dx = ((c + f + f + i) - (a + d + d + g)) * scale;
                        let dy = ((g + h + h + i) - (a + b + b + c)) * scale;
                        *slot = [unorm(dx / 8.0 + 128.0 / 255.0), unorm(dy / 8.0 + 128.0 / 255.0), 255, 255];
                    }
                    std::mem::swap(&mut r0, &mut r1);
                    std::mem::swap(&mut r1, &mut r2);
                }
            }
        }
        Texture::from_premultiplied(size, size, px, false)
    }
}

/// A loaded DEM tile. Its border is whatever the last drawn tile filled in, so that `backfillDEM`
/// needs no copy of the whole tile.
pub struct SharedDem(RefCell<Rc<Dem>>);

impl SharedDem {
    pub fn new(dem: Dem) -> SharedDem {
        SharedDem(RefCell::new(Rc::new(dem)))
    }

    pub(crate) fn bytes(&self) -> usize {
        crate::vec_bytes(&self.0.borrow().data)
    }
}

/// A drawn tile's DEM, shared by its source's layers in one render.
pub struct DemTile {
    raw: Rc<SharedDem>,
    neighbors: Vec<(Rc<SharedDem>, isize, isize)>,
    /// Kept for layers that read elevations. While it is, its border does not change.
    filled: OnceCell<Rc<Dem>>,
    slopes: OnceCell<Texture>,
}

impl DemTile {
    /// `neighbors` with their `dx` and `dy` in -1..=1.
    pub fn new(raw: Rc<SharedDem>, neighbors: Vec<(Rc<SharedDem>, isize, isize)>) -> DemTile {
        DemTile { raw, neighbors, filled: OnceCell::new(), slopes: OnceCell::new() }
    }

    fn fill(&self) -> Rc<Dem> {
        // A world copy of this tile can be its own neighbor: read them all before writing.
        let neighbors: Vec<_> = self.neighbors.iter().map(|(n, dx, dy)| (Rc::clone(&n.0.borrow()), *dx, *dy)).collect();
        let mut shared = self.raw.0.borrow_mut();
        // This copies the tile if another drawn tile keeps it with its own border.
        let dem = Rc::make_mut(&mut shared);
        dem.replicate_border();
        for (neighbor, dx, dy) in &neighbors {
            dem.backfill(neighbor, *dx, *dy);
        }
        Rc::clone(&shared)
    }

    fn dim(&self) -> usize {
        self.raw.0.borrow().dim
    }

    /// The elevations, with the border from the neighbors.
    pub fn elevations(&self) -> &Dem {
        self.filled.get_or_init(|| self.fill())
    }

    /// The hillshade slopes, prepared on first use (`needsHillshadePrepare`).
    pub fn slopes(&self, zoom: f64, identity: bool) -> &Texture {
        self.slopes.get_or_init(|| match self.filled.get() {
            Some(dem) => dem.prepare(zoom, identity),
            None => self.fill().prepare(zoom, identity),
        })
    }

    /// Bytes retained by derived slope textures on this DEM tile.
    pub(crate) fn bytes(&self) -> usize {
        self.slopes.get().map_or(0, Texture::bytes)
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

/// A tile quad's screen corners, tile-fraction UVs, and two triangles (pixel-aligned like rasters).
fn quad_geometry(ctx: &Ctx, tile: &RenderTile) -> ([[f64; 2]; 4], [[f32; 2]; 4]) {
    let to_world = ctx.tile_to_world(tile);
    let off = ctx.transform.aligned_offset();
    let screen = |p: [f64; 2]| {
        let w = to_world(p);
        ctx.transform.world_to_screen([w[0] + off[0], w[1] + off[1]])
    };
    let corners = [[0.0, 0.0], [EXTENT, 0.0], [0.0, EXTENT], [EXTENT, EXTENT]];
    let pts = corners.map(screen);
    let uv = corners.map(|c| [(c[0] / EXTENT) as f32, (c[1] / EXTENT) as f32]);
    (pts, uv)
}

/// Draw a tile quad; `shade` gets the tile fraction.
#[cfg(not(simd))]
fn draw_quad(
    target: &mut Target,
    ctx: &Ctx,
    tile: &RenderTile,
    mask: Option<&Mask>,
    shade: &mut impl FnMut(&[f32; 2]) -> Option<Rgba>,
) {
    let (pts, uv) = quad_geometry(ctx, tile);
    for tri in [[1, 0, 2], [1, 2, 3]] {
        raster::triangle(target, mask, tri.map(|i| pts[i]), tri.map(|i| uv[i]), shade);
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
    let identity = ctx.transform.identity;
    // GL JS interpolates the latitude across the tile, which makes slopes up to 55% too gentle at
    // low zooms. Take it from the Mercator position, as projected views do.
    let row_scale = (!identity).then(|| RowScale::new(tile.canonical));
    // The slopes texture is `dim + 2` texels square.
    let (sw, sh) = ((dem.dim() + 2) as f32, (dem.dim() + 2) as f32);
    // Raster sources are not reparsed when overzoomed: their tiles keep `overscaledZ` = the
    // canonical zoom.
    let zoom = tile.canonical.z as f64;
    let mut shade = |v: &[f32; 2]| {
        let tp = [(v[0] * (sw - 2.0) + 1.0) / sw, (v[1] * (sh - 2.0) + 1.0) / sh];
        let px = dem.slopes(zoom, identity).sample(tp[0], tp[1], params.filter, params.filter, 0.0);
        let scale_factor = row_scale.as_ref().map_or(1.0, |s| s.at(v[1]));
        let deriv = [(px[0] - 128.0 / 255.0) * 8.0 / scale_factor, (px[1] - 128.0 / 255.0) * 8.0 / scale_factor];
        Some(params.shade(deriv))
    };
    #[cfg(simd)]
    {
        #[cold]
        #[inline(never)]
        fn init_slopes(dem: &DemTile, zoom: f64, identity: bool, filter: Filter) -> (&crate::image::Level, Filter) {
            dem.slopes(zoom, identity).level(filter, filter, 0.0)
        }
        let (pts, uv) = quad_geometry(ctx, tile);
        let (a, b) = ([1, 0, 2], [1, 2, 3]);
        let tri = |t: [usize; 3]| (t.map(|i| pts[i]), t.map(|i| uv[i]));
        let s4 = simd::Standard::new(params, row_scale, sw, sh);
        let level_cache: core::cell::Cell<Option<(&crate::image::Level, Filter)>> = core::cell::Cell::new(None);
        let get_level = || match level_cache.get() {
            Some(l) => l,
            None => {
                let l = init_slopes(dem, zoom, identity, params.filter);
                level_cache.set(Some(l));
                l
            }
        };
        let mut shade4 = |v: &[crate::render::v128::v128; 2], k: &super::x4::K| s4.shade_level(get_level(), v, k);
        if let Some(q) = raster::convex_quad(a, b, &pts) {
            if let Some(quad) = raster::QuadSetup::new(target.clip, q, tri(a), tri(b)) {
                let k = super::x4::K::new();
                quad.setup.runs(|y, x0, x1| {
                    let (cut, l, r) = quad.row(y, x0, x1);
                    if params.method != 4
                        && params.filter == Filter::Linear
                        && l.gx[1] == 0.0
                        && l.row == r.row
                        && l.gx == r.gx
                        && l.p0x == r.p0x
                    {
                        let (x0, x1, row_mask) = match mask.and_then(|m| m.clip_run(y, x0, x1)) {
                            Some(run) if run.is_empty() => return,
                            Some(run) => (run.start, run.end, None),
                            None => (x0, x1, mask),
                        };
                        if row_mask.is_none() {
                            let (lvl, _) = get_level();
                            if lvl.w >= 2 && lvl.h >= 2 && lvl.px.len() >= lvl.w * lvl.h {
                                s4.draw_const_row(target, lvl, y, x0, x1, l, &k, &mut shade);
                                return;
                            }
                        }
                    }
                    super::x4::row_pub(target, mask, &k, y, x0, x1, cut, l, r, &mut shade, &mut shade4);
                });
            }
        } else {
            for t in [a, b] {
                let (p, v) = tri(t);
                super::x4::triangle(target, mask, p, v, &mut shade, &mut shade4);
            }
        }
    }
    #[cfg(not(simd))]
    draw_quad(target, ctx, tile, mask, &mut shade);
}

/// The standard hillshade for four pixels of a row at once (WASM SIMD): the slope sampling,
/// `scale_factor` and `HillshadeParams::shade` with the same operations in the same order per
/// lane, and musl's trigonometry lane by lane (`libm4`), so the image is bit for bit the scalar one.
#[cfg(simd)]
mod simd {
    use super::super::libm4::L4;
    use super::super::x4;
    use super::*;
    use crate::render::v128::*;

    fn f(x: f32) -> v128 {
        f32x4_splat(hoist(x))
    }

    struct PowParams {
        l: L4,
        base: f32,
        base_max: f32,
        max: f32,
    }

    impl PowParams {
        #[cold]
        #[inline(never)]
        fn sin_cos(&self, len2: v128, q: v128, one: v128) -> (v128, v128) {
            let slope = self.l.atan(f32x4_mul(q, f32x4_sqrt(len2)));
            let s = [
                f32x4_extract_lane::<0>(slope),
                f32x4_extract_lane::<1>(slope),
                f32x4_extract_lane::<2>(slope),
                f32x4_extract_lane::<3>(slope),
            ]
            .map(|s| self.base.powf(s));
            let p = f32x4(s[0], s[1], s[2], s[3]);
            let scaled = f32x4_mul(f32x4_div(f32x4_sub(p, one), f32x4_splat(self.base_max)), f32x4_splat(self.max));
            self.l.sin_cos(scaled)
        }
    }

    /// Pre-splatted directional light for `basic`, `multidirectional`, and `combined` hillshade.
    struct LightSimd {
        sin_alt: v128,
        cos_alt: v128,
        cos_az: v128,
        sin_az: v128,
        highlight: [v128; 4],
        shadow: [v128; 4],
    }

    /// `HillshadeParams` and the tile's row scale and slope texture size, as vectors.
    pub struct Standard {
        method: u8,
        skip_flat: bool,
        sw: v128,
        sw2: v128,
        inv_sw: v128,
        sh2: v128,
        inv_sh: v128,
        sw_f: f32,
        sh_f: f32,
        one: v128,
        half: v128,
        quarter: v128,
        two: v128,
        zero: v128,
        sign: v128,
        row_scale: Option<RowScale>,
        mid255: v128,
        eight_over_255: v128,
        inv255: v128,
        q: v128,
        q2: v128,
        exag2: v128,
        pi: v128,
        two_over_pi: v128,
        four_over_pi2: v128,
        half_pi: v128,
        /// Degree-15 Estrin minimax odd polynomial for `atan(t)` on `[0, 1]` (max error < 2e-7 rad).
        atan_c: [v128; 8],
        /// `azimuth / (2π) + 0.25`, pre-scaled for `fast_atan2_over_2pi`.
        az_2pi_q: v128,
        /// Degree-11 odd minimax polynomial for `atan(t) / (2π)` on `[0, 1]` (max error < 3.1e-7).
        atan_2pi_c: [v128; 6],
        k: v128,
        /// `((base^slope - 1) / base_max) * max` unless the exaggeration is 0.5.
        pow: Option<Box<PowParams>>,
        grayscale: bool,
        /// True when `method == 0`, `pow.is_none()`, and default black shadow / white highlight / black accent.
        default_gray: bool,
        accent: [v128; 4],
        shadow: [v128; 4],
        highlight: [v128; 4],
        diff: [v128; 4],
        lights: Vec<LightSimd>,
        /// The last group's v[1] and scale factor.
        cache: core::cell::Cell<Option<(v128, v128)>>,
    }

    impl Standard {
        pub fn new(p: &HillshadeParams, row_scale: Option<RowScale>, sw: f32, sh: f32) -> Standard {
            let intensity = p.exaggeration;
            let max = 0.5 * PI;
            let (sh0, hi0) = (p.shadows[0], p.highlights[0]);
            let grayscale = sh0[0] == sh0[1]
                && sh0[0] == sh0[2]
                && hi0[0] == hi0[1]
                && hi0[0] == hi0[2]
                && p.accent[0] == p.accent[1]
                && p.accent[0] == p.accent[2];
            let weight = if p.method == 3 { 1.0 / p.sources as f32 } else { 1.0 };
            let lights = if matches!(p.method, 1 | 3 | 4) {
                p.lights
                    .iter()
                    .enumerate()
                    .map(|(i, &[sin_alt, cos_alt, cos_az, sin_az])| LightSimd {
                        sin_alt: f(sin_alt),
                        cos_alt: f(cos_alt),
                        cos_az: f(cos_az),
                        sin_az: f(sin_az),
                        highlight: p.highlights[i].map(|c| f(c * weight)),
                        shadow: p.shadows[i].map(|c| f(c * weight)),
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let default_gray = p.method == 0
                && intensity == 0.5
                && sh0 == [0.0, 0.0, 0.0, 1.0]
                && hi0 == [1.0, 1.0, 1.0, 1.0]
                && p.accent == [0.0, 0.0, 0.0, 1.0];
            Standard {
                method: p.method,
                skip_flat: matches!(p.method, 0..=2),
                sw: f(sw),
                sw2: f(sw - 2.0),
                inv_sw: f(1.0 / sw),
                sh2: f(sh - 2.0),
                inv_sh: f(1.0 / sh),
                sw_f: sw,
                sh_f: sh,
                one: f(1.0),
                half: f(0.5),
                quarter: f(0.25),
                two: f(2.0),
                zero: f(0.0),
                sign: u32x4_splat(hoist(0x8000_0000)),
                row_scale,
                mid255: f(128.0),
                eight_over_255: f(8.0 / 255.0),
                inv255: f(1.0 / 255.0),
                q: f(0.625),
                q2: f(0.625 * 0.625),
                exag2: f(intensity * 2.0),
                pi: f(PI),
                two_over_pi: f(2.0 / PI),
                four_over_pi2: f(4.0 / (PI * PI)),
                half_pi: f(PI / 2.0),
                atan_c: [
                    9.999_999e-1,
                    -3.333_181e-1,
                    1.996_696_1e-1,
                    -1.400_329e-1,
                    9.868_865_5e-2,
                    -5.882_975_5e-2,
                    2.378_052e-2,
                    -4.559_792e-3,
                ]
                .map(f),
                az_2pi_q: f(p.azimuth / (2.0 * PI) + 0.25),
                atan_2pi_c: [
                    1.591_508_8e-1,
                    -5.292_989_2e-2,
                    3.075_435_2e-2,
                    -1.841_891_3e-2,
                    8.268_184e-3,
                    -1.824_840_3e-3,
                ]
                .map(f),
                k: f((intensity * 2.0).clamp(0.0, 1.0)),
                pow: (p.method == 0 && intensity != 0.5)
                    .then(|| Box::new(PowParams { l: L4::new(), base: p.base, base_max: p.base_max, max })),
                grayscale,
                default_gray,
                accent: p.accent.map(f),
                shadow: sh0.map(f),
                highlight: hi0.map(f),
                diff: std::array::from_fn(|k| f(hi0[k] - sh0[k])),
                lights,
                cache: core::cell::Cell::new(None),
            }
        }

        /// Fast `atan(t)` for non-negative `t >= 0` (max error < 2e-7 rad).
        #[inline]
        fn fast_atan_pos(&self, t: v128) -> v128 {
            let swap = f32x4_gt(t, self.one);
            let z = v128_bitselect(f32x4_div(self.one, t), t, swap);
            let z2 = f32x4_mul(z, z);
            let z4 = f32x4_mul(z2, z2);
            let z8 = f32x4_mul(z4, z4);
            let c = &self.atan_c;
            let p01 = f32x4_add(c[0], f32x4_mul(z2, c[1]));
            let p23 = f32x4_add(c[2], f32x4_mul(z2, c[3]));
            let p45 = f32x4_add(c[4], f32x4_mul(z2, c[5]));
            let p67 = f32x4_add(c[6], f32x4_mul(z2, c[7]));
            let p03 = f32x4_add(p01, f32x4_mul(z4, p23));
            let p47 = f32x4_add(p45, f32x4_mul(z4, p67));
            let a = f32x4_mul(z, f32x4_add(p03, f32x4_mul(z8, p47)));
            v128_bitselect(f32x4_sub(self.half_pi, a), a, swap)
        }

        /// Fast octant-reduced `atan2(y, x)` for finite `x != 0` (max error < 2e-7 rad).
        #[inline]
        fn fast_atan2(&self, y: v128, x: v128) -> v128 {
            let ax = f32x4_abs(x);
            let ay = f32x4_abs(y);
            let swap = f32x4_gt(ay, ax);
            let mn = v128_bitselect(ax, ay, swap);
            let mx = v128_bitselect(ay, ax, swap);
            let t = f32x4_div(mn, mx);
            let t2 = f32x4_mul(t, t);
            let t4 = f32x4_mul(t2, t2);
            let t8 = f32x4_mul(t4, t4);
            let c = &self.atan_c;
            let p01 = f32x4_add(c[0], f32x4_mul(t2, c[1]));
            let p23 = f32x4_add(c[2], f32x4_mul(t2, c[3]));
            let p45 = f32x4_add(c[4], f32x4_mul(t2, c[5]));
            let p67 = f32x4_add(c[6], f32x4_mul(t2, c[7]));
            let p03 = f32x4_add(p01, f32x4_mul(t4, p23));
            let p47 = f32x4_add(p45, f32x4_mul(t4, p67));
            let mut a = f32x4_mul(t, f32x4_add(p03, f32x4_mul(t8, p47)));
            a = v128_bitselect(f32x4_sub(self.half_pi, a), a, swap);
            a = v128_bitselect(f32x4_sub(self.pi, a), a, f32x4_lt(x, self.zero));
            v128_xor(a, v128_and(y, self.sign))
        }

        /// Fast octant-reduced `atan2(y, x) / (2π)` for finite `x != 0` (max error < 3.1e-7).
        #[inline(always)]
        fn fast_atan2_over_2pi(&self, y: v128, x: v128) -> v128 {
            let ax = f32x4_abs(x);
            let ay = f32x4_abs(y);
            let swap = f32x4_gt(ay, ax);
            let mn = v128_bitselect(ax, ay, swap);
            let mx = v128_bitselect(ay, ax, swap);
            let t = f32x4_div(mn, mx);
            let t2 = f32x4_mul(t, t);
            let t4 = f32x4_mul(t2, t2);
            let c = &self.atan_2pi_c;
            let p01 = f32x4_add(c[0], f32x4_mul(t2, c[1]));
            let p23 = f32x4_add(c[2], f32x4_mul(t2, c[3]));
            let p45 = f32x4_add(c[4], f32x4_mul(t2, c[5]));
            let p = f32x4_add(p01, f32x4_mul(t4, f32x4_add(p23, f32x4_mul(t4, p45))));
            let mut a = f32x4_mul(t, p);
            a = v128_bitselect(f32x4_sub(self.quarter, a), a, swap);
            a = v128_bitselect(f32x4_sub(self.half, a), a, f32x4_lt(x, self.zero));
            v128_xor(a, v128_and(y, self.sign))
        }

        /// Compute `shade_half = |frac(aspect / (2π) + az / (2π) + 0.25) - 0.5|` (`= 0.5 * shade`).
        #[inline(always)]
        fn shade_half(&self, dx: v128, dy: v128) -> v128 {
            let aspect_2pi = v128_bitselect(
                self.fast_atan2_over_2pi(dy, f32x4_neg(dx)),
                v128_bitselect(self.quarter, f32x4_neg(self.quarter), f32x4_gt(dy, self.zero)),
                f32x4_ne(dx, self.zero),
            );
            let u = f32x4_add(aspect_2pi, self.az_2pi_q);
            let frac = f32x4_sub(u, f32x4_floor(u));
            f32x4_abs(f32x4_sub(frac, self.half))
        }

        #[cold]
        #[inline(never)]
        fn eval_inv_scale(&self, y: v128) -> v128 {
            let scale = self.row_scale.as_ref().map_or(self.one, |s| {
                f32x4(
                    s.at(f32x4_extract_lane::<0>(y)),
                    s.at(f32x4_extract_lane::<1>(y)),
                    s.at(f32x4_extract_lane::<2>(y)),
                    s.at(f32x4_extract_lane::<3>(y)),
                )
            });
            let s = if self.method == 4 { scale } else { f32x4_div(self.eight_over_255, scale) };
            self.cache.set(Some((y, s)));
            s
        }

        /// The pre-resolved slopes `level` at tile fractions `v`, shaded.
        #[inline]
        pub fn shade_level(
            &self,
            (lvl, filter): (&crate::image::Level, Filter),
            v: &[v128; 2],
            k: &x4::K,
        ) -> x4::Shaded {
            // The scale factor depends on v[1] only (constant along rows of an unrotated tile).
            let scale = if let Some((cv, cs)) = self.cache.get()
                && u32x4_all_true(i32x4_eq(cv, v[1]))
            {
                cs
            } else {
                self.eval_inv_scale(v[1])
            };
            // Basic lighting is sensitive to byte rounding even on shallow slopes.
            // Match the scalar sampler, including normalization before interpolation.
            if self.method == 4 {
                let tp0 = f32x4_div(f32x4_add(f32x4_mul(v[0], self.sw2), self.one), self.sw);
                let tp1 = f32x4_div(f32x4_add(f32x4_mul(v[1], self.sh2), self.one), f32x4_splat(lvl.h as f32));
                let px = x4::sample_slopes(lvl, filter, tp0, tp1, k);
                let d =
                    px.map(|p| f32x4_div(f32x4_mul(f32x4_sub(p, f32x4_splat(128.0 / 255.0)), f32x4_splat(8.0)), scale));
                return x4::Shaded { draw: k.all_ones, c: self.shade_deriv(d), uniform: None };
            }
            let tp0 = f32x4_mul(f32x4_add(f32x4_mul(v[0], self.sw2), self.one), self.inv_sw);
            let tp1 = f32x4_mul(f32x4_add(f32x4_mul(v[1], self.sh2), self.one), self.inv_sh);
            let px = x4::sample_pixels_raw::<2>((&lvl.px, lvl.w, lvl.h, filter), tp0, tp1, k);
            // Flat pixels (`px == 128`) have zero slope and shade to transparent `[0; 4]`
            // for `standard`, `combined`, and `igor`.
            if self.skip_flat && u32x4_all_true(v128_and(f32x4_eq(px[0], self.mid255), f32x4_eq(px[1], self.mid255))) {
                return x4::Shaded { draw: k.zero, c: [self.zero; 4], uniform: None };
            }
            let d = [px[0], px[1]].map(|p| f32x4_mul(f32x4_sub(p, self.mid255), scale));
            x4::Shaded { draw: k.all_ones, c: self.shade_deriv(d), uniform: None }
        }

        /// Fast path for a north-up unmasked scanline (`gx[1] == 0`, `Filter::Linear`): hoists
        /// vertical texel lookup, row slices, and `inv_scale` once per row and blends inline.
        #[allow(clippy::too_many_arguments)]
        #[inline(never)]
        pub fn draw_const_row(
            &self,
            t: &mut Target,
            lvl: &crate::image::Level,
            y: usize,
            x0: usize,
            x1: usize,
            plane: raster::RowPlane<2>,
            k: &x4::K,
            shade: &mut impl FnMut(&[f32; 2]) -> Option<Rgba>,
        ) {
            let v1 = plane.row[1] as f32;
            let ty = ((v1 * (self.sh_f - 2.0) + 1.0) * (1.0 / self.sh_f)) * (lvl.h as f32);
            let yf = ty - 0.5;
            let y0 = yf.floor();
            let fy_s = yf - y0;
            let yi = (y0 as i32).clamp(-1, lvl.h as i32);
            let r0_idx = yi.clamp(0, lvl.h as i32 - 1) as usize;
            let r1_idx = (yi + 1).clamp(0, lvl.h as i32 - 1) as usize;
            let row0 = &lvl.px[r0_idx * lvl.w..(r0_idx + 1) * lvl.w];
            let row1 = &lvl.px[r1_idx * lvl.w..(r1_idx + 1) * lvl.w];
            let fy = f32x4_splat(fy_s);
            let gy = f32x4_sub(self.one, fy);
            let wmax = i32x4_splat(lvl.w as i32 - 1);
            let scale_s = self.row_scale.as_ref().map_or(1.0, |s| s.at(v1));
            let inv_scale_s = (8.0 / 255.0) / scale_s;
            let inv_scale = f32x4_splat(inv_scale_s);

            // Step texel x directly: `tx = u * (sw - 2) + 1` (exact ratio `(lvl.w / sw)` is 1.0).
            let sw2 = (self.sw_f - 2.0) as f64 * (lvl.w as f64 / self.sw_f as f64);
            let tx_bias = lvl.w as f64 / self.sw_f as f64;
            let row_tx_s = plane.row[0] * sw2 + tx_bias;
            let gx_tx_s = plane.gx[0] * sw2;
            let row_tx = f64x2_splat(row_tx_s);
            let gx_tx = f64x2_splat(gx_tx_s);
            let p0x = f64x2_splat(plane.p0x);
            let left = f64x2_splat(x0 as f64);
            let dx_lo = f64x2_sub(f64x2_add(left, f64x2(0.5, hoist(1.5))), p0x);
            let dx_hi = f64x2_sub(f64x2_add(left, f64x2(2.5, hoist(3.5))), p0x);
            let mut tx_lo = f64x2_add(row_tx, f64x2_mul(gx_tx, dx_lo));
            let mut tx_hi = f64x2_add(row_tx, f64x2_mul(gx_tx, dx_hi));
            let tx_step4 = f64x2_splat(gx_tx_s * 4.0);

            let layer_v = u32x4_splat(t.layer as u32);
            let bias = f32x4_splat(hoist(0.5_f32.next_down()));
            let mask255 = u32x4_splat(hoist(255));
            let row_base = y * t.w;
            let q_inv = 0.625 * inv_scale_s;
            let q_inv2 = f32x4_splat(q_inv * q_inv);

            // Find the largest 4-pixel-aligned strictly interior sub-range `[int_lo, int_hi)`
            // where every lane satisfies `0 <= floor(tx - 0.5) < lvl.w - 1`.
            let vec_end = x1.min(t.px.len().saturating_sub(row_base));
            let (first, end) =
                x4::interior_block_range(row_tx_s, gx_tx_s, plane.p0x, x0, vec_end.saturating_sub(x0) / 4, 1.0, lvl.w);
            let (int_lo, int_hi) = (x0 + first * 4, x0 + end * 4);
            let mut x = x0;
            let step_general = |t: &mut Target, x: &mut usize, tx_lo: &mut v128, tx_hi: &mut v128, limit: usize| {
                while *x < limit && row_base + *x + 4 <= t.px.len() {
                    let i = row_base + *x;
                    let n = (x1 - *x).min(4) as u32;
                    let mut keep = if n == 4 { k.all_ones } else { u32x4_lt(k.lanes, u32x4_splat(n)) };
                    if t.cull {
                        keep = v128_and(keep, u32x4_le(x4::occlusion4(t, i), layer_v));
                    }
                    if v128_any_true(keep) {
                        let tx = u32x4_shuffle::<0, 1, 4, 5>(
                            f32x4_demote_f64x2_zero(*tx_lo),
                            f32x4_demote_f64x2_zero(*tx_hi),
                        );
                        let px = x4::sample_const_row_raw::<2>(row0, row1, wmax, tx, fy, gy, k);
                        if !self.skip_flat
                            || !u32x4_all_true(v128_and(f32x4_eq(px[0], self.mid255), f32x4_eq(px[1], self.mid255)))
                        {
                            let d = [
                                f32x4_mul(f32x4_sub(px[0], self.mid255), inv_scale),
                                f32x4_mul(f32x4_sub(px[1], self.mid255), inv_scale),
                            ];
                            let c = self.shade_deriv(d);
                            x4::blend_unit4(t, i, c, keep, self.one, k.f255, bias, mask255);
                        }
                    }
                    *tx_lo = f64x2_add(*tx_lo, tx_step4);
                    *tx_hi = f64x2_add(*tx_hi, tx_step4);
                    *x += 4;
                }
            };

            step_general(t, &mut x, &mut tx_lo, &mut tx_hi, int_lo);

            if x < int_hi {
                if !t.cull && self.default_gray {
                    while x < int_hi {
                        let tx =
                            u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(tx_lo), f32x4_demote_f64x2_zero(tx_hi));
                        let px = x4::sample_const_row_raw::<2>(row0, row1, wmax, tx, fy, gy, k);
                        let r0 = f32x4_sub(px[0], self.mid255);
                        let r1 = f32x4_sub(px[1], self.mid255);
                        let r2 = f32x4_add(f32x4_mul(r0, r0), f32x4_mul(r1, r1));
                        if !u32x4_all_true(f32x4_eq(r2, self.zero)) {
                            let t2 = f32x4_mul(r2, q_inv2);
                            let inv = f32x4_div(self.one, f32x4_sqrt(f32x4_add(self.one, t2)));
                            let ks = f32x4_mul(f32x4_sqrt(t2), inv);
                            let sh_half = self.shade_half(r0, r1);
                            let src_rgb255 = f32x4_mul(f32x4_mul(f32x4_mul(sh_half, self.two), ks), k.f255);
                            let a = f32x4_add(f32x4_mul(f32x4_sub(self.one, inv), f32x4_sub(self.one, ks)), ks);
                            let inv_a = f32x4_sub(self.one, a);
                            x4::blend_gray_unit4::<true>(t, row_base + x, src_rgb255, inv_a, k.all_ones, bias, k);
                        }
                        tx_lo = f64x2_add(tx_lo, tx_step4);
                        tx_hi = f64x2_add(tx_hi, tx_step4);
                        x += 4;
                    }
                } else if self.default_gray {
                    while x < int_hi {
                        let i = row_base + x;
                        let keep = u32x4_le(x4::occlusion4(t, i), layer_v);
                        if v128_any_true(keep) {
                            let tx = u32x4_shuffle::<0, 1, 4, 5>(
                                f32x4_demote_f64x2_zero(tx_lo),
                                f32x4_demote_f64x2_zero(tx_hi),
                            );
                            let px = x4::sample_const_row_raw::<2>(row0, row1, wmax, tx, fy, gy, k);
                            let r0 = f32x4_sub(px[0], self.mid255);
                            let r1 = f32x4_sub(px[1], self.mid255);
                            let r2 = f32x4_add(f32x4_mul(r0, r0), f32x4_mul(r1, r1));
                            if !u32x4_all_true(f32x4_eq(r2, self.zero)) {
                                let t2 = f32x4_mul(r2, q_inv2);
                                let inv = f32x4_div(self.one, f32x4_sqrt(f32x4_add(self.one, t2)));
                                let ks = f32x4_mul(f32x4_sqrt(t2), inv);
                                let sh_half = self.shade_half(r0, r1);
                                let src_rgb255 = f32x4_mul(f32x4_mul(f32x4_mul(sh_half, self.two), ks), k.f255);
                                let a = f32x4_add(f32x4_mul(f32x4_sub(self.one, inv), f32x4_sub(self.one, ks)), ks);
                                let inv_a = f32x4_sub(self.one, a);
                                x4::blend_gray_unit4::<false>(t, i, src_rgb255, inv_a, keep, bias, k);
                            }
                        }
                        tx_lo = f64x2_add(tx_lo, tx_step4);
                        tx_hi = f64x2_add(tx_hi, tx_step4);
                        x += 4;
                    }
                } else {
                    while x < int_hi {
                        let i = row_base + x;
                        let keep = if t.cull { u32x4_le(x4::occlusion4(t, i), layer_v) } else { k.all_ones };
                        if v128_any_true(keep) {
                            let tx = u32x4_shuffle::<0, 1, 4, 5>(
                                f32x4_demote_f64x2_zero(tx_lo),
                                f32x4_demote_f64x2_zero(tx_hi),
                            );
                            let px = x4::sample_const_row_raw::<2>(row0, row1, wmax, tx, fy, gy, k);
                            if !self.skip_flat
                                || !u32x4_all_true(v128_and(f32x4_eq(px[0], self.mid255), f32x4_eq(px[1], self.mid255)))
                            {
                                let d = [
                                    f32x4_mul(f32x4_sub(px[0], self.mid255), inv_scale),
                                    f32x4_mul(f32x4_sub(px[1], self.mid255), inv_scale),
                                ];
                                let c = self.shade_deriv(d);
                                x4::blend_unit4(t, i, c, keep, self.one, k.f255, bias, mask255);
                            }
                        }
                        tx_lo = f64x2_add(tx_lo, tx_step4);
                        tx_hi = f64x2_add(tx_hi, tx_step4);
                        x += 4;
                    }
                }
            }

            step_general(t, &mut x, &mut tx_lo, &mut tx_hi, x1);
            for x in x..x1 {
                if !t.visible(row_base + x) {
                    continue;
                }
                let dx = x as f64 + 0.5 - plane.p0x;
                let vary = [(plane.row[0] + plane.gx[0] * dx) as f32, v1];
                if let Some(c) = shade(&vary) {
                    t.blend(row_base + x, c);
                }
            }
        }

        /// Direct projected sampling and blending for four pixels in one tile: pre-scaled texel
        /// coordinates `(tx, ty)`, `inv_scale = 8.0 / cos(lat)`, and optional local-viewport
        /// rotation `(cos, sin)`.
        #[allow(clippy::too_many_arguments)]
        #[inline]
        pub fn blend_direct(
            &self,
            lvl: &crate::image::Level,
            filter: crate::image::Filter,
            tx: v128,
            ty: v128,
            inv_scale: v128,
            rot: Option<(v128, v128)>,
            dst: &mut Target,
            i: usize,
            keep: v128,
            bias: v128,
            mask255: v128,
            k: &x4::K,
        ) {
            let mut d = if self.method == 4 {
                x4::sample_slopes_texels(lvl, filter, tx, ty, k)
                    .map(|p| f32x4_mul(f32x4_sub(p, f32x4_splat(128.0 / 255.0)), inv_scale))
            } else {
                let px = x4::sample_texels_raw::<2>((&lvl.px, lvl.w, lvl.h, filter), tx, ty, k);
                let r0 = f32x4_sub(px[0], self.mid255);
                let r1 = f32x4_sub(px[1], self.mid255);
                if self.skip_flat && u32x4_all_true(v128_and(f32x4_eq(r0, self.zero), f32x4_eq(r1, self.zero))) {
                    return;
                }
                let scale = f32x4_mul(inv_scale, self.inv255);
                let d = [f32x4_mul(r0, scale), f32x4_mul(r1, scale)];
                if self.default_gray && rot.is_none() {
                    // Keep the standard method's 0.625 slope factor and rounding order.
                    let len2 = f32x4_add(f32x4_mul(d[0], d[0]), f32x4_mul(d[1], d[1]));
                    let t2 = f32x4_mul(self.q2, len2);
                    let inv = f32x4_div(self.one, f32x4_sqrt(f32x4_add(self.one, t2)));
                    let ks = f32x4_mul(f32x4_sqrt(t2), inv);
                    let sh_half = self.shade_half(d[0], d[1]);
                    let src_rgb255 = f32x4_mul(f32x4_mul(f32x4_mul(sh_half, self.two), ks), k.f255);
                    let a = f32x4_add(f32x4_mul(f32x4_sub(self.one, inv), f32x4_sub(self.one, ks)), ks);
                    let inv_a = f32x4_sub(self.one, a);
                    if !dst.cull {
                        x4::blend_gray_unit4::<true>(dst, i, src_rgb255, inv_a, k.all_ones, bias, k);
                    } else {
                        x4::blend_gray_unit4::<false>(dst, i, src_rgb255, inv_a, keep, bias, k);
                    }
                    return;
                }
                d
            };
            if let Some((cos_t, sin_t)) = rot {
                let (gx, gy) = (d[0], d[1]);
                d = [
                    f32x4_add(f32x4_mul(gx, cos_t), f32x4_mul(gy, sin_t)),
                    f32x4_sub(f32x4_mul(gy, cos_t), f32x4_mul(gx, sin_t)),
                ];
            }
            let c = self.shade_deriv(d);
            x4::blend_unit4(dst, i, c, keep, self.one, k.f255, bias, mask255);
        }

        #[inline]
        fn normal_length(&self, b0: v128, b1: v128) -> v128 {
            f32x4_sqrt(f32x4_add(f32x4_add(self.one, f32x4_mul(b0, b0)), f32x4_mul(b1, b1)))
        }

        // Keep the scalar order through the division. Reassociating the products or
        // multiplying by a reciprocal can move a translucent channel across a byte boundary.
        #[inline]
        fn cang(&self, b0: v128, b1: v128, norm: v128, light: &LightSimd) -> v128 {
            let y = f32x4_mul(f32x4_mul(b1, light.cos_az), light.cos_alt);
            let x = f32x4_mul(f32x4_mul(b0, light.sin_az), light.cos_alt);
            let num = f32x4_sub(light.sin_alt, f32x4_sub(y, x));
            f32x4_min(f32x4_pmax(f32x4_div(num, norm), self.zero), self.one)
        }

        #[inline]
        fn lit(&self, shade: v128, light: &LightSimd) -> [v128; 4] {
            let hi = f32x4_gt(shade, self.half);
            let two_s = f32x4_mul(self.two, shade);
            let w = v128_bitselect(f32x4_sub(two_s, self.one), f32x4_sub(self.one, two_s), hi);
            std::array::from_fn(|c| f32x4_mul(v128_bitselect(light.highlight[c], light.shadow[c], hi), w))
        }

        #[inline]
        pub(super) fn shade_deriv(&self, d: [v128; 2]) -> [v128; 4] {
            match self.method {
                // basic
                4 => {
                    let b0 = f32x4_mul(d[0], self.exag2);
                    let b1 = f32x4_mul(d[1], self.exag2);
                    let norm = self.normal_length(b0, b1);
                    let shade = self.cang(b0, b1, norm, &self.lights[0]);
                    self.lit(shade, &self.lights[0])
                }
                // multidirectional
                3 => {
                    let b0 = f32x4_mul(d[0], self.exag2);
                    let b1 = f32x4_mul(d[1], self.exag2);
                    let norm = self.normal_length(b0, b1);
                    let mut out = [self.zero; 4];
                    for light in &self.lights {
                        let shade = self.cang(b0, b1, norm, light);
                        let contrib = self.lit(shade, light);
                        for c in 0..4 {
                            out[c] = f32x4_add(out[c], contrib[c]);
                        }
                    }
                    out
                }
                // igor
                2 => {
                    let b0 = f32x4_mul(d[0], self.exag2);
                    let b1 = f32x4_mul(d[1], self.exag2);
                    let len = f32x4_sqrt(f32x4_add(f32x4_mul(b0, b0), f32x4_mul(b1, b1)));
                    let slope = f32x4_mul(self.fast_atan_pos(len), self.two_over_pi);
                    let aspect_strength = f32x4_sub(self.one, f32x4_mul(self.shade_half(b0, b1), self.two));
                    let ws = f32x4_mul(slope, aspect_strength);
                    let wh = f32x4_mul(slope, f32x4_sub(self.one, aspect_strength));
                    std::array::from_fn(|c| f32x4_add(f32x4_mul(self.shadow[c], ws), f32x4_mul(self.highlight[c], wh)))
                }
                // combined
                1 => {
                    let b0 = f32x4_mul(d[0], self.exag2);
                    let b1 = f32x4_mul(d[1], self.exag2);
                    let len2 = f32x4_add(f32x4_mul(b0, b0), f32x4_mul(b1, b1));
                    let norm = self.normal_length(b0, b1);
                    let cang = self.cang(b0, b1, norm, &self.lights[0]);
                    // For `cang in [0, 1]`, `acos(cang) == atan2(sqrt(1 - cang^2), cang)`.
                    let sin_c = f32x4_sqrt(f32x4_pmax(f32x4_sub(self.one, f32x4_mul(cang, cang)), self.zero));
                    let c = v128_bitselect(self.fast_atan2(sin_c, cang), self.half_pi, f32x4_ne(cang, self.zero));
                    let s = f32x4_mul(self.fast_atan_pos(f32x4_sqrt(len2)), self.four_over_pi2);
                    let ws = f32x4_mul(c, s);
                    let wh = f32x4_mul(f32x4_sub(self.half_pi, c), s);
                    std::array::from_fn(|i| f32x4_add(f32x4_mul(self.shadow[i], ws), f32x4_mul(self.highlight[i], wh)))
                }
                // standard
                _ => {
                    let len2 = f32x4_add(f32x4_mul(d[0], d[0]), f32x4_mul(d[1], d[1]));
                    let (ka, ks) = match &self.pow {
                        None => {
                            // For exaggeration == 0.5, k == 1.0 and scaled == atan(q * len), so
                            // cos(atan(t)) = 1 / sqrt(1 + t^2), sin(atan(t)) = t / sqrt(1 + t^2).
                            let t2 = f32x4_mul(self.q2, len2);
                            let inv = f32x4_div(self.one, f32x4_sqrt(f32x4_add(self.one, t2)));
                            (f32x4_sub(self.one, inv), f32x4_mul(f32x4_sqrt(t2), inv))
                        }
                        Some(pow) => {
                            let (sin, cos) = pow.sin_cos(len2, self.q, self.one);
                            (f32x4_mul(f32x4_sub(self.one, cos), self.k), f32x4_mul(sin, self.k))
                        }
                    };
                    let shade = f32x4_mul(self.shade_half(d[0], d[1]), self.two);
                    if self.grayscale {
                        let sc0 = f32x4_mul(f32x4_add(self.shadow[0], f32x4_mul(self.diff[0], shade)), ks);
                        let sc3 = f32x4_mul(f32x4_add(self.shadow[3], f32x4_mul(self.diff[3], shade)), ks);
                        let kai = f32x4_mul(ka, f32x4_sub(self.one, sc3));
                        let rgb = f32x4_add(f32x4_mul(self.accent[0], kai), sc0);
                        let a = f32x4_add(f32x4_mul(self.accent[3], kai), sc3);
                        return [rgb, rgb, rgb, a];
                    }
                    let sc: [v128; 4] = std::array::from_fn(|c| {
                        f32x4_mul(f32x4_add(self.shadow[c], f32x4_mul(self.diff[c], shade)), ks)
                    });
                    let kai = f32x4_mul(ka, f32x4_sub(self.one, sc[3]));
                    std::array::from_fn(|c| f32x4_add(f32x4_mul(self.accent[c], kai), sc[c]))
                }
            }
        }
    }

    pub struct RampInterval {
        pub valid: bool,
        pub el_l: v128,
        pub el_r: v128,
        pub span: v128,
        pub index: v128,
        pub base: [v128; 4],
        pub end: [v128; 4],
    }

    pub struct ColorRampSimd {
        pub opacity: v128,
        pub lo_strict: bool,
        pub hi_strict: bool,
        pub lo0: v128,
        pub hi_last: v128,
        pub first_color: [v128; 4],
        pub first_uniform: Option<[u8; 4]>,
        pub last_color: [v128; 4],
        pub last_uniform: Option<[u8; 4]>,
        pub all_opaque: bool,
        pub intervals: Vec<RampInterval>,
    }

    impl ColorRampSimd {
        pub fn new(stops: &[f32], colors: &[[u8; 4]], opacity: f32) -> Self {
            let n = stops.len();
            let color_vec = |c: [u8; 4]| c.map(|b| f(b as f32 / 255.0));
            let intervals = (0..n - 1)
                .map(|idx| {
                    let (a, b) = (stops[idx], stops[idx + 1]);
                    let ca = colors[idx];
                    let cb = colors[idx + 1];
                    RampInterval {
                        valid: a < b,
                        el_l: f(a),
                        el_r: f(b),
                        span: f(b - a),
                        index: f(idx as f32),
                        base: color_vec(ca),
                        end: color_vec(cb),
                    }
                })
                .collect();
            Self {
                opacity: f(opacity),
                lo_strict: stops[0] < stops[1],
                hi_strict: stops[n - 2] < stops[n - 1],
                lo0: f(stops[0]),
                hi_last: f(stops[n - 1]),
                first_color: colors[0].map(|b| f(b as f32 / 255.0 * opacity)),
                first_uniform: raster::opaque_pixel(colors[0].map(|b| b as f32 / 255.0 * opacity)),
                last_color: colors[n - 1].map(|b| f(b as f32 / 255.0 * opacity)),
                last_uniform: raster::opaque_pixel(colors[n - 1].map(|b| b as f32 / 255.0 * opacity)),
                all_opaque: opacity == 1.0 && colors.iter().all(|c| c[3] == 255),
                intervals,
            }
        }
    }
}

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

/// `RGBAImage.setPixel` (unpremultiplied bytes) followed by the premultiplying upload.
pub fn ramp_texel(c: &crate::expression::color::Color) -> [u8; 4] {
    let [red, green, blue, alpha] = c.premultiplied_rgba();
    let a = (alpha * 255.0).round();
    let un = |v: f64| if alpha == 0.0 { 0.0 } else { (v * 255.0 / alpha).round() };
    let pm = |v: f64| (un(v) * a / 255.0).round().clamp(0.0, 255.0) as u8;
    [pm(red), pm(green), pm(blue), a as u8]
}

impl ColorRamp {
    pub fn new(layer: &Layer, ctx: &Ctx, dem: &Dem) -> ColorRamp {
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
        let opacity = num(&ctx.paint(layer, crate::expression::style::Paint::ColorReliefOpacity, None, &t)) as f32;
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

    #[cfg(simd)]
    #[cold]
    #[inline(never)]
    fn shade_mixed4(&self, el: crate::render::v128::v128, k: &super::x4::K) -> super::x4::Shaded {
        use super::x4;
        use crate::render::v128::*;
        let pixels = x4::lanes(el).map(|el| self.interpolate(el));
        let c = std::array::from_fn(|i| f32x4(pixels[0][i], pixels[1][i], pixels[2][i], pixels[3][i]));
        x4::Shaded { c, draw: k.all_ones, uniform: None }
    }

    #[cfg(simd)]
    #[inline(always)]
    fn shade_el4<const OPAQUE: bool>(
        &self,
        el: crate::render::v128::v128,
        last: &mut usize,
        k: &super::x4::K,
    ) -> super::x4::Shaded {
        use super::x4;
        use crate::render::v128::*;
        let s = &self.simd;
        // Fast path 1: all 4 lanes below the first stop or above the last stop.
        if s.lo_strict && u32x4_all_true(f32x4_le(el, s.lo0)) {
            return x4::Shaded { c: s.first_color, draw: k.all_ones, uniform: s.first_uniform };
        }
        if s.hi_strict && u32x4_all_true(f32x4_ge(el, s.hi_last)) {
            return x4::Shaded { c: s.last_color, draw: k.all_ones, uniform: s.last_uniform };
        }
        // Fast path 2: all 4 lanes fall in the same non-degenerate stop interval (check cached
        // `last` first, then lane 0's interval).
        let mut idx = *last;
        let hit = s
            .intervals
            .get(idx)
            .filter(|iv| iv.valid && u32x4_all_true(v128_and(f32x4_ge(el, iv.el_l), f32x4_lt(el, iv.el_r))))
            .or_else(|| {
                let e0 = f32x4_extract_lane::<0>(el);
                let stops = &self.elevations;
                let (mut l, mut r) = (0usize, stops.len() - 1);
                while r - l > 1 {
                    let m = (l + r) / 2;
                    if e0 < stops[m] {
                        r = m;
                    } else {
                        l = m;
                    }
                }
                idx = l;
                s.intervals
                    .get(l)
                    .filter(|iv| iv.valid && u32x4_all_true(v128_and(f32x4_ge(el, iv.el_l), f32x4_lt(el, iv.el_r))))
            });
        if let Some(iv) = hit {
            *last = idx;
            // Match lookup's normalized texture coordinates and interpolate before
            // scaling to bytes. Folding the rounding bias into a stop loses a ULP.
            let count = self.elevations.len();
            let l = iv.index;
            let half = f32x4_splat(0.5);
            let ratio = f32x4_div(f32x4_sub(el, iv.el_l), iv.span);
            let pos = f32x4_add(f32x4_add(l, ratio), half);
            // Scaling by a power of two and back is exact for these texel centers.
            let t = if count.is_power_of_two() && count <= 1 << 23 {
                // All centers and both ends of this interval are exactly
                // representable. The ordered inputs keep t within the interval.
                f32x4_sub(pos, half)
            } else {
                let n = f32x4_splat(count as f32);
                let t = f32x4_sub(f32x4_mul(f32x4_div(pos, n), n), half);
                if !u32x4_all_true(v128_and(f32x4_ge(t, l), f32x4_le(t, f32x4_add(l, k.one)))) {
                    return self.shade_mixed4(el, k);
                }
                t
            };
            let frac = f32x4_sub(t, l);
            let g = f32x4_sub(k.one, frac);
            let c = std::array::from_fn(|i| {
                let value = f32x4_add(f32x4_mul(iv.base[i], g), f32x4_mul(iv.end[i], frac));
                if OPAQUE { value } else { f32x4_mul(value, s.opacity) }
            });
            return x4::Shaded { c, draw: k.all_ones, uniform: None };
        }
        // Mixed stops across the 4 lanes: fall back to per-lane lookup.
        self.shade_mixed4(el, k)
    }

    #[cfg(simd)]
    #[inline(always)]
    fn store_opaque_el4(
        &self,
        t: &mut Target,
        i: usize,
        el: crate::render::v128::v128,
        last: &mut usize,
        bias: crate::render::v128::v128,
        k: &super::x4::K,
    ) {
        use super::x4;
        let shaded = self.shade_el4::<true>(el, last, k);
        if let Some(px) = shaded.uniform {
            t.px[i..i + 4].fill(px);
        } else {
            let [r, g, b, _] = shaded.c;
            x4::store_opaque_rgb4(t, i, [r, g, b], k.f255, bias, k.alpha_ff);
        }
    }

    /// Fast path for a north-up unmasked scanline (`gx[1] == 0`, `Filter::Linear`): hoists
    /// vertical texel lookup and pre-unpacked elevation rows once per source row and stores
    /// opaque colors inline.
    #[cfg(simd)]
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn draw_const_row(
        &self,
        t: &mut Target,
        dem: &Dem,
        el_cache: &mut RowElCache,
        y: usize,
        x0: usize,
        x1: usize,
        plane: raster::RowPlane<2>,
        k: &super::x4::K,
        shade: &mut impl FnMut(&[f32; 2]) -> Option<Rgba>,
    ) {
        use super::x4;
        use crate::render::v128::*;
        let f = |x: f32| f32x4_splat(hoist(x));
        let stride = dem.stride as f32;
        let v1 = plane.row[1] as f32;
        let ty = v1 * (stride - 4.0) + 2.0;
        let yf = ty - 0.5;
        let y0 = yf.floor();
        let fy_s = yf - y0;
        let yi = (y0 as i32).clamp(-1, dem.stride as i32);
        let r0_idx = yi.clamp(0, dem.stride as i32 - 1) as usize;
        let r1_idx = (yi + 1).clamp(0, dem.stride as i32 - 1) as usize;
        let (row0_el, row1_el) = el_cache.rows(dem, r0_idx, r1_idx);
        let row0 = &dem.data[r0_idx * dem.stride..(r0_idx + 1) * dem.stride];
        let row1 = &dem.data[r1_idx * dem.stride..(r1_idx + 1) * dem.stride];
        let fy = f32x4_splat(fy_s);
        let gy = f32x4_sub(k.one, fy);
        let wmax = i32x4_splat(dem.stride as i32 - 1);
        let u = dem.unpack;
        let (u0, u1, u2, u3) = (f(u[0]), f(u[1]), f(u[2]), f(u[3]));
        let bias = f(0.5_f32.next_down());
        let max255 = i32x4_splat(hoist(255));
        let all_opaque = self.simd.all_opaque;
        let layer_v = u32x4_splat(t.layer as u32);

        let dim_f = (dem.stride - 4) as f64;
        let row_tx_s = plane.row[0] * dim_f + 2.0;
        let gx_tx_s = plane.gx[0] * dim_f;
        let row_tx = f64x2_splat(row_tx_s);
        let gx_tx = f64x2_splat(gx_tx_s);
        let p0x = f64x2_splat(plane.p0x);
        let left = f64x2_splat(x0 as f64);
        let dx_lo = f64x2_sub(f64x2_add(left, f64x2(0.5, hoist(1.5))), p0x);
        let dx_hi = f64x2_sub(f64x2_add(left, f64x2(2.5, hoist(3.5))), p0x);
        let mut tx_lo = f64x2_add(row_tx, f64x2_mul(gx_tx, dx_lo));
        let mut tx_hi = f64x2_add(row_tx, f64x2_mul(gx_tx, dx_hi));
        let tx_step4 = f64x2_splat(gx_tx_s * 4.0);

        let row_base = y * t.w;
        let mut row_last = 0usize;
        let vec_end = x1.min(t.px.len().saturating_sub(row_base));
        let (first, end) =
            x4::interior_block_range(row_tx_s, gx_tx_s, plane.p0x, x0, vec_end.saturating_sub(x0) / 4, 1.0, dem.stride);
        let (int_lo, int_hi) = (x0 + first * 4, x0 + end * 4);
        let mut x = x0;
        let step_general =
            |t: &mut Target, x: &mut usize, tx_lo: &mut v128, tx_hi: &mut v128, row_last: &mut usize, limit: usize| {
                while *x < limit && row_base + *x + 4 <= t.px.len() {
                    let i = row_base + *x;
                    let n = (x1 - *x).min(4) as u32;
                    let mut keep = if n == 4 { k.all_ones } else { u32x4_lt(k.lanes, u32x4_splat(n)) };
                    if t.cull {
                        keep = v128_and(keep, u32x4_le(x4::occlusion4(t, i), layer_v));
                    }
                    if v128_any_true(keep) {
                        let tx = u32x4_shuffle::<0, 1, 4, 5>(
                            f32x4_demote_f64x2_zero(*tx_lo),
                            f32x4_demote_f64x2_zero(*tx_hi),
                        );
                        let px = x4::sample_const_row_raw::<3>(row0, row1, wmax, tx, fy, gy, k);
                        let el = f32x4_sub(
                            f32x4_add(f32x4_add(f32x4_mul(px[0], u0), f32x4_mul(px[1], u1)), f32x4_mul(px[2], u2)),
                            u3,
                        );
                        let s = self.shade_el4::<false>(el, row_last, k);
                        let all_keep = u32x4_all_true(keep);
                        match s.uniform {
                            Some(px) if all_keep => t.px[i..i + 4].fill(px),
                            _ if all_opaque && all_keep => {
                                x4::store_opaque_unit4(t, i, s.c, k.f255, bias, max255);
                            }
                            _ => x4::blend(t, i, s.c, keep),
                        }
                    }
                    *tx_lo = f64x2_add(*tx_lo, tx_step4);
                    *tx_hi = f64x2_add(*tx_hi, tx_step4);
                    *x += 4;
                }
            };

        step_general(t, &mut x, &mut tx_lo, &mut tx_hi, &mut row_last, int_lo);

        if x < int_hi {
            if all_opaque && !t.cull {
                while x < int_hi {
                    let tx =
                        u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(tx_lo), f32x4_demote_f64x2_zero(tx_hi));
                    let Some(el) = x4::sample_const_row_f32_interior(row0_el, row1_el, tx, fy, gy, k) else { break };
                    self.store_opaque_el4(t, row_base + x, el, &mut row_last, bias, k);
                    tx_lo = f64x2_add(tx_lo, tx_step4);
                    tx_hi = f64x2_add(tx_hi, tx_step4);
                    x += 4;
                }
            } else {
                while x < int_hi {
                    let i = row_base + x;
                    let keep = if t.cull { u32x4_le(x4::occlusion4(t, i), layer_v) } else { k.all_ones };
                    if v128_any_true(keep) {
                        let tx =
                            u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(tx_lo), f32x4_demote_f64x2_zero(tx_hi));
                        let Some(el) = x4::sample_const_row_f32_interior(row0_el, row1_el, tx, fy, gy, k) else {
                            break;
                        };
                        if all_opaque && u32x4_all_true(keep) {
                            self.store_opaque_el4(t, i, el, &mut row_last, bias, k);
                        } else {
                            let s = self.shade_el4::<false>(el, &mut row_last, k);
                            x4::blend(t, i, s.c, keep);
                        }
                    }
                    tx_lo = f64x2_add(tx_lo, tx_step4);
                    tx_hi = f64x2_add(tx_hi, tx_step4);
                    x += 4;
                }
            }
        }

        step_general(t, &mut x, &mut tx_lo, &mut tx_hi, &mut row_last, x1);
        for x in x..x1 {
            if !t.visible(row_base + x) {
                continue;
            }
            let dx = x as f64 + 0.5 - plane.p0x;
            let vary = [(plane.row[0] + plane.gx[0] * dx) as f32, v1];
            if let Some(c) = shade(&vary) {
                t.blend(row_base + x, c);
            }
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

/// `packDEMData`: an elevation in the DEM's 8-bit encoding.
fn pack(v: f64, f: [f64; 4]) -> [u8; 3] {
    let min = [f[0], f[1], f[2]].into_iter().filter(|&x| x != 0.0).fold(f64::INFINITY, f64::min);
    if min == f64::INFINITY {
        return [0; 3];
    }
    let scaled = (v + f[3]) / min;
    // Math.round chooses the higher integer even for negative ties.
    let scaled = if scaled.fract() == -0.5 { scaled.ceil() } else { scaled.round() };
    let ch = |factor: f64| if factor == 0.0 { 0 } else { ((scaled * min / factor).floor() % 256.0) as i64 as u8 };
    [ch(f[0]), ch(f[1]), ch(f[2])]
}

/// Two-row cache of unpacked `f32` DEM elevations for north-up `color-relief` scanlines.
#[cfg(simd)]
struct RowElCache {
    r0_idx: usize,
    r1_idx: usize,
    r0: Vec<f32>,
    r1: Vec<f32>,
}

#[cfg(simd)]
impl RowElCache {
    fn new(stride: usize) -> Self {
        Self { r0_idx: usize::MAX, r1_idx: usize::MAX, r0: vec![0.0; stride], r1: vec![0.0; stride] }
    }

    fn unpack(dem: &Dem, idx: usize, dst: &mut [f32]) {
        let src = &dem.data[idx * dem.stride..(idx + 1) * dem.stride];
        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
            super::simd::dem_unpack_row(simd, src, dst, dem.unpack));
    }

    #[inline]
    fn rows(&mut self, dem: &Dem, r0_idx: usize, r1_idx: usize) -> (&[f32], &[f32]) {
        if r0_idx == self.r0_idx && r1_idx == self.r1_idx {
            return (&self.r0, &self.r1);
        }
        if r0_idx == self.r1_idx {
            std::mem::swap(&mut self.r0, &mut self.r1);
            self.r0_idx = r0_idx;
            if r1_idx == r0_idx {
                self.r1_idx = usize::MAX;
                return (&self.r0, &self.r0);
            }
            Self::unpack(dem, r1_idx, &mut self.r1);
            self.r1_idx = r1_idx;
            return (&self.r0, &self.r1);
        }
        if r0_idx != self.r0_idx {
            Self::unpack(dem, r0_idx, &mut self.r0);
            self.r0_idx = r0_idx;
        }
        if r1_idx == r0_idx {
            return (&self.r0, &self.r0);
        }
        if r1_idx != self.r1_idx {
            Self::unpack(dem, r1_idx, &mut self.r1);
            self.r1_idx = r1_idx;
        }
        (&self.r0, &self.r1)
    }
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
    let stride = dem.stride as f32;
    let scale = (stride - 4.0) / stride;
    let eps = 2.0 / stride;
    let mut shade = |v: &[f32; 2]| Some(ramp.sample(dem, (v[0] * scale + eps) * stride, (v[1] * scale + eps) * stride));
    #[cfg(simd)]
    {
        use super::x4;
        use crate::render::v128::*;
        let f = |x: f32| f32x4_splat(hoist(x));
        let u = dem.unpack;
        let (scale_v, eps_v) = (f(scale), f(eps));
        let (u0, u1, u2, u3) = (f(u[0]), f(u[1]), f(u[2]), f(u[3]));
        let mut last = 0usize;
        let mut shade4 = |v: &[v128; 2], k: &x4::K| {
            let u_coord = f32x4_add(f32x4_mul(v[0], scale_v), eps_v);
            let v_coord = f32x4_add(f32x4_mul(v[1], scale_v), eps_v);
            let px = x4::sample_pixels_raw::<3>((&dem.data, dem.stride, dem.stride, ramp.filter), u_coord, v_coord, k);
            let el =
                f32x4_sub(f32x4_add(f32x4_add(f32x4_mul(px[0], u0), f32x4_mul(px[1], u1)), f32x4_mul(px[2], u2)), u3);
            ramp.shade_el4::<false>(el, &mut last, k)
        };
        let (pts, uv) = quad_geometry(ctx, tile);
        let (a, b) = ([1, 0, 2], [1, 2, 3]);
        let tri = |t: [usize; 3]| (t.map(|i| pts[i]), t.map(|i| uv[i]));
        if let Some(q) = raster::convex_quad(a, b, &pts) {
            if let Some(quad) = raster::QuadSetup::new(target.clip, q, tri(a), tri(b)) {
                let k = x4::K::new();
                let can_const =
                    ramp.filter == Filter::Linear && dem.stride >= 2 && dem.data.len() >= dem.stride * dem.stride;
                let mut el_cache = can_const.then(|| RowElCache::new(dem.stride));
                quad.setup.runs(|y, x0, x1| {
                    let (cut, l, r) = quad.row(y, x0, x1);
                    if can_const && l.gx[1] == 0.0 && l.row == r.row && l.gx == r.gx && l.p0x == r.p0x {
                        let (x0, x1, row_mask) = match mask.and_then(|m| m.clip_run(y, x0, x1)) {
                            Some(run) if run.is_empty() => return,
                            Some(run) => (run.start, run.end, None),
                            None => (x0, x1, mask),
                        };
                        if row_mask.is_none()
                            && let Some(cache) = el_cache.as_mut()
                        {
                            ramp.draw_const_row(target, dem, cache, y, x0, x1, l, &k, &mut shade);
                            return;
                        }
                    }
                    x4::row_pub(target, mask, &k, y, x0, x1, cut, l, r, &mut shade, &mut shade4);
                });
            }
        } else {
            for t in [a, b] {
                let (p, v) = tri(t);
                x4::triangle(target, mask, p, v, &mut shade, &mut shade4);
            }
        }
    }
    #[cfg(not(simd))]
    draw_quad(target, ctx, tile, mask, &mut shade);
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
    let Some((inner_w, inner_h, m)) = inner_dims(warp) else {
        return false;
    };
    let grid = DirectTiles::build(tiles, |&dem| dem);
    let globe = warp.is_globe();
    let local_vp = params.local_viewport && !globe;
    let mut prev: Vec<[f64; 2]> = Vec::new();
    let mut curr: Vec<[f64; 2]> = Vec::with_capacity(inner_w);
    let mut next: Vec<[f64; 2]> = Vec::new();
    if local_vp {
        prev.reserve(inner_w);
        next.reserve(inner_w);
        warp.fill_inner_world_row(m, &mut curr);
    }
    let cos_lut = mercator_cos_lat_lut();
    // No DEM covers a polar cap. Stretching the slopes of Mercator's last row over it would turn the
    // cliff where the data ends into a dark disc.
    let flat = params.shade([0.0; 2]);
    type SlopeTile<'t> = (&'t Texture, &'t crate::image::Level, crate::image::Filter, f32, f32);
    let mut cursor = TileCursor::<SlopeTile<'a>>::new();
    let load_slope = |id: TileId, dem: &'a DemTile| -> SlopeTile<'a> {
        let tex = dem.slopes(id.z as f64, false);
        let (lvl, filter) = tex.level(params.filter, params.filter, 0.0);
        let sw = (dem.dim() + 2) as f32;
        (tex, lvl, filter, (sw - 2.0) / sw, 1.0 / sw)
    };
    #[cfg(simd)]
    let simd_std = Some((simd::Standard::new(params, None, 1.0, 1.0), super::x4::K::new()));
    #[cfg(simd)]
    let (bias_h, mask255_h, layer_v_h) = {
        use crate::render::v128::*;
        (f32x4_splat(hoist(0.5_f32.next_down())), i32x4_splat(hoist(255)), u32x4_splat(dst.layer as u32))
    };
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
        let (dm_dx, dm_dy) = finite_diff_xy(row, col, inner_w, p, prev, curr, next, has_next);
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
        let blend_scalar = |dst: &mut Target, cursor: &mut TileCursor<SlopeTile<'a>>, c_idx: usize| {
            if !dst.visible(row_base + c_idx) {
                return;
            }
            let p = curr[c_idx];
            let Some((mx, my)) = world_unit(p, globe) else { return };
            let Some(hit) = cursor.resolve(&grid, mx, my, load_slope) else { return };
            if in_cap(p[1]) {
                dst.blend(row_base + c_idx, flat);
                return;
            }
            let (tex, _, _, a, b) = hit.value;
            let (u, v) = hit.uv();
            let px = tex.sample(u * a + b, v * a + b, params.filter, params.filter, 0.0);
            let inv_scale = 8.0 / mercator_cos_lat_with(cos_lut, my);
            let mut deriv = [(px[0] - 128.0 / 255.0) * inv_scale, (px[1] - 128.0 / 255.0) * inv_scale];
            if local_vp {
                let (cos_t, sin_t) = local_turn(row, c_idx, p, &prev, &curr, &next, has_next);
                deriv = [deriv[0] * cos_t + deriv[1] * sin_t, -deriv[0] * sin_t + deriv[1] * cos_t];
            }
            dst.blend(row_base + c_idx, params.shade(deriv));
        };
        #[cfg(simd)]
        if let Some((ref s4, ref k)) = simd_std {
            use crate::render::v128::*;
            while col + 4 <= inner_w {
                let i = row_base + col;
                let keep = if dst.cull { u32x4_le(super::x4::occlusion4(dst, i), layer_v_h) } else { k.all_ones };
                if !v128_any_true(keep) {
                    col += 4;
                    continue;
                }
                let mut ok = true;
                let mut shared: Option<(TileId, &'a crate::image::Level, crate::image::Filter)> = None;
                let mut tx = [0.0f32; 4];
                let mut ty = [0.0f32; 4];
                let mut inv = [0.0f32; 4];
                for j in 0..4 {
                    let p = curr[col + j];
                    let Some((mx, my)) = world_unit(p, globe).filter(|_| !in_cap(p[1])) else {
                        ok = false;
                        break;
                    };
                    let Some(hit) = cursor.resolve(&grid, mx, my, load_slope) else {
                        ok = false;
                        break;
                    };
                    let (_, lvl, filter, a, b) = hit.value;
                    if let Some((id, _, _)) = shared {
                        if id != hit.id {
                            ok = false;
                            break;
                        }
                    } else {
                        shared = Some((hit.id, lvl, filter));
                    }
                    let (u, v) = hit.uv();
                    let w = lvl.w as f32;
                    let h = lvl.h as f32;
                    tx[j] = (u * a + b) * w;
                    ty[j] = (v * a + b) * h;
                    inv[j] = 8.0 / mercator_cos_lat_with(cos_lut, my);
                }
                if ok && let Some((_, lvl, filter)) = shared {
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
                    s4.blend_direct(
                        lvl,
                        filter,
                        f32x4(tx[0], tx[1], tx[2], tx[3]),
                        f32x4(ty[0], ty[1], ty[2], ty[3]),
                        f32x4(inv[0], inv[1], inv[2], inv[3]),
                        rot,
                        dst,
                        i,
                        keep,
                        bias_h,
                        mask255_h,
                        k,
                    );
                    col += 4;
                    continue;
                }
                // Boundary/seam quad: fall back to scalar for these 4 pixels.
                for j in 0..4 {
                    blend_scalar(dst, &mut cursor, col + j);
                }
                col += 4;
            }
        }
        while col < inner_w {
            blend_scalar(dst, &mut cursor, col);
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
pub fn draw_direct_color_relief<'a>(
    dst: &mut Target,
    warp: &crate::reproject::Warp,
    tiles: &[(crate::tile::TileId, &'a DemTile)],
    ramp: &ColorRamp,
) -> bool {
    if tiles.is_empty() || ramp.opacity == 0.0 {
        return false;
    }
    let Some((inner_w, inner_h, m)) = inner_dims(warp) else {
        return false;
    };
    let grid = DirectTiles::build(tiles, |&dem| dem.elevations());
    let globe = warp.is_globe();
    let mut row_world: Vec<[f64; 2]> = Vec::with_capacity(inner_w);
    let mut cursor = TileCursor::<&'a Dem>::new();
    #[cfg(simd)]
    let k_simd = super::x4::K::new();
    #[cfg(simd)]
    let (bias_cr, mask255_cr, layer_v_cr) = {
        use crate::render::v128::*;
        (f32x4_splat(hoist(0.5_f32.next_down())), i32x4_splat(hoist(255)), u32x4_splat(dst.layer as u32))
    };
    for row in 0..inner_h {
        let y = m + row;
        warp.fill_inner_world_row(y, &mut row_world);
        let row_base = y * dst.w + m;
        let mut col = 0usize;
        let blend_scalar = |dst: &mut Target, cursor: &mut TileCursor<&'a Dem>, c_idx: usize| {
            if !dst.visible(row_base + c_idx) {
                return;
            }
            let Some((mx, my)) = world_unit(row_world[c_idx], globe) else { return };
            let Some(hit) = cursor.resolve(&grid, mx, my, |_, d| d) else { return };
            let dem = hit.value;
            let (u, v) = hit.uv();
            let dim = dem.dim as f32;
            let s = u * dim + 2.0;
            let t = v * dim + 2.0;
            dst.blend(row_base + c_idx, ramp.sample(dem, s, t));
        };
        #[cfg(simd)]
        {
            use super::x4;
            use crate::render::v128::*;
            let f = f32x4_splat;
            let mut last = 0usize;
            while col + 4 <= inner_w {
                let i = row_base + col;
                let keep = if dst.cull { u32x4_le(x4::occlusion4(dst, i), layer_v_cr) } else { k_simd.all_ones };
                if !v128_any_true(keep) {
                    col += 4;
                    continue;
                }
                let mut ok = true;
                let mut shared: Option<(TileId, &Dem)> = None;
                let mut tx = [0.0f32; 4];
                let mut ty = [0.0f32; 4];
                for j in 0..4 {
                    let Some((mx, my)) = world_unit(row_world[col + j], globe) else {
                        ok = false;
                        break;
                    };
                    let Some(hit) = cursor.resolve(&grid, mx, my, |_, d| d) else {
                        ok = false;
                        break;
                    };
                    let dem = hit.value;
                    if let Some((id, _)) = shared {
                        if id != hit.id {
                            ok = false;
                            break;
                        }
                    } else {
                        shared = Some((hit.id, dem));
                    }
                    let (u, v) = hit.uv();
                    let dim = dem.dim as f32;
                    tx[j] = u * dim + 2.0;
                    ty[j] = v * dim + 2.0;
                }
                if ok && let Some((_, dem)) = shared {
                    let px = x4::sample_texels_raw::<3>(
                        (&dem.data, dem.stride, dem.stride, ramp.filter),
                        f32x4(tx[0], tx[1], tx[2], tx[3]),
                        f32x4(ty[0], ty[1], ty[2], ty[3]),
                        &k_simd,
                    );
                    let u = dem.unpack;
                    let part = |i: usize| f32x4_mul(px[i], f(u[i]));
                    let el = f32x4_sub(f32x4_add(f32x4_add(part(0), part(1)), part(2)), f(u[3]));
                    if ramp.simd.all_opaque && (!dst.cull || u32x4_all_true(keep)) {
                        ramp.store_opaque_el4(dst, i, el, &mut last, bias_cr, &k_simd);
                    } else {
                        let s = ramp.shade_el4::<false>(el, &mut last, &k_simd);
                        if let Some(px) = s.uniform
                            && (!dst.cull || u32x4_all_true(keep))
                        {
                            dst.px[i..i + 4].fill(px);
                        } else {
                            x4::blend_unit4(dst, i, s.c, keep, k_simd.one, k_simd.f255, bias_cr, mask255_cr);
                        }
                    }
                    col += 4;
                    continue;
                }
                for j in 0..4 {
                    blend_scalar(dst, &mut cursor, col + j);
                }
                col += 4;
            }
        }
        while col < inner_w {
            blend_scalar(dst, &mut cursor, col);
            col += 1;
        }
    }
    true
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
                assert_eq!(target.px, els.map(|el| raster::opaque_pixel(ramp.interpolate(el)).unwrap()));
            }
        }
    }

    #[cfg(simd)]
    #[test]
    fn direct_default_hillshade_matches_standard_shading() {
        use crate::render::{v128::*, x4};
        let style = serde_json::json!({
            "version":8, "sources":{"d":{"type":"raster-dem","tiles":[]}},
            "layers":[{"id":"h","type":"hillshade","source":"d"}],
        });
        let r = crate::Renderer::new(&style.to_string(), crate::View::tile(0, 0, 0, 256)).unwrap();
        let params = HillshadeParams::new(&r.style.layers[0], &r.ctx()).unwrap();
        let s = simd::Standard::new(&params, None, 1., 1.);
        let tex = Texture::from_premultiplied(2, 2, vec![[148, 132, 0, 255]; 4], false);
        let (lvl, filter) = tex.level(params.filter, params.filter, 0.);
        let k = x4::K::new();
        let mut target = Target::new(4, 1);
        target.px.fill([255; 4]);
        let mut reference = Target::new(4, 1);
        reference.px.fill([255; 4]);
        let d = [20., 4.].map(|x| f32x4_splat(x * (9.5 / 255.)));
        x4::blend(&mut reference, 0, s.shade_deriv(d), k.all_ones);
        s.blend_direct(
            lvl,
            filter,
            k.one,
            k.one,
            f32x4_splat(9.5),
            None,
            &mut target,
            0,
            k.all_ones,
            f32x4_splat(0.5_f32.next_down()),
            i32x4_splat(255),
            &k,
        );
        assert_eq!(target.px, reference.px);
    }

    #[test]
    fn pack_dem_rounds_negative_half_steps_toward_positive_infinity() {
        let factors = [0., 0., 1., 0.];
        assert_eq!(pack(-1.5, factors), [0, 0, 255]);
        assert_eq!(pack(-1.51, factors), [0, 0, 254]);
        assert_eq!(pack(1.5, factors), [0, 0, 2]);
    }

    #[test]
    fn webp_terrarium_preserves_fractional_heights_and_border() {
        let rgba = [[127, 255, 128, 255], [128, 0, 1, 255], [128, 17, 32, 128], [129, 3, 255, 0]];
        let bytes = ml2d_webp::encode_rgba8(rgba.as_flattened(), 2, 2).unwrap();
        let image = Image::decode(&bytes).unwrap();
        let dem = Dem::new(&image, "terrarium", [0.; 4]).unwrap();
        for y in -2isize..4 {
            for x in -2isize..4 {
                let i = (y.clamp(0, 1) * 2 + x.clamp(0, 1)) as usize;
                assert_eq!(dem.data[dem.idx(x, y)], rgba[i]);
                let meters = [-0.5, 1. / 256., 17.125, 259. + 255. / 256.][i];
                assert_eq!(dem.elevation_at(x as f64 + 0.5, y as f64 + 0.5), meters);
            }
        }
    }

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
    fn sloping_dem_rolling_prepare_matches_reference() {
        // Non-flat terrarium ramp: elevation increases with x and y.
        let (w, h) = (8, 8);
        let mut data = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let meters = 100.0 + x as f64 * 25.0 + y as f64 * 40.0;
                let v = (meters + 32768.0).round() as u32;
                let r = ((v >> 8) & 0xff) as u8;
                let g = (v & 0xff) as u8;
                data.extend_from_slice(&[r, g, 0, 255]);
            }
        }
        let dem = Dem::new(&Image { w, h, data }, "terrarium", [0.0; 4]).unwrap();
        let tex = dem.prepare(12.0, false);
        // Center texel must have positive dx and dy (above 128/255).
        let center = tex.sample(0.5, 0.5, Filter::Nearest, Filter::Nearest, 0.0);
        assert!(center[0] > 128.0 / 255.0, "expected positive dx slope, got {}", center[0]);
        assert!(center[1] > 128.0 / 255.0, "expected positive dy slope, got {}", center[1]);
        assert_eq!(center[2], 1.0);
        assert_eq!(center[3], 1.0);
    }

    #[test]
    fn dem_prepare_simd_matches_scalar_across_sizes_and_encodings() {
        for dim in [3usize, 4, 5, 17, 32] {
            let mut data = Vec::with_capacity(dim * dim * 4);
            for y in 0..dim {
                for x in 0..dim {
                    let r = ((x * 37 + y * 53 + 120) & 255) as u8;
                    let g = ((x * 91 + y * 19 + 40) & 255) as u8;
                    let b = ((x * 13 + y * 71) & 255) as u8;
                    data.extend_from_slice(&[r, g, b, 255]);
                }
            }
            for (encoding, factors) in
                [("terrarium", [0.0; 4]), ("mapbox", [0.0; 4]), ("custom", [100.0, 1.0, 0.01, 500.0])]
            {
                let dem = Dem::new(&Image { w: dim, h: dim, data: data.clone() }, encoding, factors).unwrap();
                for (zoom, identity) in [(0.5, false), (3.0, false), (12.0, false), (16.0, true)] {
                    let actual = dem.prepare(zoom, identity);
                    let size = dem.dim + 2;
                    let u = dem.unpack;
                    let z = zoom as f32;
                    let factor = if z < 2.0 {
                        0.4
                    } else if z < 4.5 {
                        0.35
                    } else {
                        0.3
                    };
                    let exaggeration = if z < 15.0 { (z - 15.0) * factor } else { 0.0 };
                    let world_log2 = if identity { 180.0_f32.log2() } else { 25.2562 };
                    let scale = dem.dim as f32 / (exaggeration + (3.0 + world_log2 - z)).exp2();
                    let el = |x: usize, y: usize| {
                        let p = dem.data[y * dem.stride + x];
                        p[0] as f32 * u[0] + p[1] as f32 * u[1] + p[2] as f32 * u[2] - u[3]
                    };
                    let unorm = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
                    let (lvl, _) = actual.level(Filter::Nearest, Filter::Nearest, 0.0);
                    assert_eq!((lvl.w, lvl.h), (size, size));
                    for py in 0..size {
                        for col in 0..size {
                            let (a, b, c) = (el(col, py), el(col + 1, py), el(col + 2, py));
                            let (d, f) = (el(col, py + 1), el(col + 2, py + 1));
                            let (g, h, i) = (el(col, py + 2), el(col + 1, py + 2), el(col + 2, py + 2));
                            let dx = ((c + f + f + i) - (a + d + d + g)) * scale;
                            let dy = ((g + h + h + i) - (a + b + b + c)) * scale;
                            let expected = [unorm(dx / 8.0 + 128.0 / 255.0), unorm(dy / 8.0 + 128.0 / 255.0), 255, 255];
                            assert_eq!(
                                lvl.px[py * size + col],
                                expected,
                                "dim={dim} encoding={encoding} zoom={zoom} ({col},{py})"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn hillshade_rows_use_the_latitude_of_their_mercator_position() {
        for (z, y) in [(0, 0), (1, 0), (1, 1), (3, 1), (14, 4000)] {
            let scale = RowScale::new(crate::tile::TileId { z, x: 0, y });
            for v in [0.0f32, 0.25, 0.5, 0.9, 1.0] {
                let lat = crate::tile::mercator_lat((y as f64 + v as f64) / 2f64.powi(z.into()));
                assert!((scale.at(v) as f64 - lat.to_radians().cos()).abs() < 1e-5, "{z}/{y} {v}");
            }
        }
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

    #[cfg(simd)]
    #[test]
    fn hillshade_simd_matches_scalar_across_all_methods() {
        use crate::render::v128::*;
        let slopes: [[f32; 2]; 12] = [
            [0.0, 0.0],
            [0.0, 1.2],
            [0.0, -0.7],
            [0.8, 0.0],
            [-1.5, 0.0],
            [0.3, 0.4],
            [-0.9, 1.7],
            [2.4, -0.5],
            [-3.1, -2.2],
            [0.01, -0.02],
            [6.5, 4.1],
            [-0.15, 3.8],
        ];
        for method in ["standard", "combined", "igor", "multidirectional", "basic"] {
            let paint = if method == "multidirectional" {
                serde_json::json!({
                    "hillshade-method": method,
                    "hillshade-exaggeration": 0.65,
                    "hillshade-illumination-direction": [315, 45, 180],
                    "hillshade-illumination-altitude": [45, 30, 60],
                    "hillshade-highlight-color": ["#fff0c0", "#d0f0ff", "#ffffff"],
                    "hillshade-shadow-color": ["#102040", "#301020", "#000000"],
                })
            } else {
                serde_json::json!({
                    "hillshade-method": method,
                    "hillshade-exaggeration": 0.65,
                    "hillshade-illumination-direction": 315,
                    "hillshade-illumination-altitude": 45,
                    "hillshade-highlight-color": "#fff0c0",
                    "hillshade-shadow-color": "#102040",
                    "hillshade-accent-color": "#204010",
                })
            };
            let style = serde_json::json!({
                "version": 8,
                "sources": {"d": {"type": "raster-dem", "tiles": ["https://example.invalid/{z}/{x}/{y}.png"]}},
                "layers": [{"id": "h", "type": "hillshade", "source": "d", "paint": paint}],
            });
            let r = crate::Renderer::new(&style.to_string(), crate::View::tile(0, 0, 0, 256)).unwrap();
            let params = HillshadeParams::new(&r.style.layers[0], &r.ctx()).unwrap();
            let s4 = simd::Standard::new(&params, None, 1.0, 1.0);
            if method == "basic" {
                let tex = Texture::from_premultiplied(
                    2,
                    2,
                    vec![[128, 128, 0, 255], [129, 128, 0, 255], [127, 129, 0, 255], [128, 127, 0, 255]],
                    false,
                );
                let k = crate::render::x4::K::new();
                let (lvl, filter) = tex.level(params.filter, params.filter, 0.);
                let bias = f32x4_splat(hoist(0.5_f32.next_down()));
                let mask255 = i32x4_splat(hoist(255));
                for u in [0.251, 0.36, 0.475, 0.632] {
                    let v = 0.433;
                    let p = tex.sample(u, v, params.filter, params.filter, 0.);
                    let expected = params.shade([p[0], p[1]].map(|c| (c - 128. / 255.) * 9.5));
                    let mut ref_dst = Target::new(4, 1);
                    ref_dst.blend(0, expected);
                    let mut got_dst = Target::new(4, 1);
                    s4.blend_direct(
                        lvl,
                        filter,
                        f32x4_splat(u * lvl.w as f32),
                        f32x4_splat(v * lvl.h as f32),
                        f32x4_splat(9.5),
                        None,
                        &mut got_dst,
                        0,
                        k.all_ones,
                        bias,
                        mask255,
                        &k,
                    );
                    assert_eq!(got_dst.px[0], ref_dst.px[0]);
                }
            }
            for chunk in slopes.as_chunks::<4>().0 {
                let d = [
                    f32x4(chunk[0][0], chunk[1][0], chunk[2][0], chunk[3][0]),
                    f32x4(chunk[0][1], chunk[1][1], chunk[2][1], chunk[3][1]),
                ];
                let out = s4.shade_deriv(d);
                let got: [[f32; 4]; 4] = std::array::from_fn(|c| {
                    [
                        f32x4_extract_lane::<0>(out[c]),
                        f32x4_extract_lane::<1>(out[c]),
                        f32x4_extract_lane::<2>(out[c]),
                        f32x4_extract_lane::<3>(out[c]),
                    ]
                });
                for (lane, &deriv) in chunk.iter().enumerate() {
                    let expected = params.shade(deriv);
                    if method == "basic" {
                        assert_eq!(got.map(|c| c[lane]), expected);
                    }
                    for c in 0..4 {
                        assert!(
                            (got[c][lane] - expected[c]).abs() < 2e-5,
                            "method={method} deriv={deriv:?} c={c}: got={} expected={}",
                            got[c][lane],
                            expected[c]
                        );
                    }
                }
            }
        }
    }
}
