//! Elevation tiles shared by hillshade, color relief and export.
//! Border pixels are backfilled lazily from the neighbors of each drawn tile.

mod color_relief;
#[cfg(feature = "gpu-prototype")]
mod gpu;
mod hillshade;

use super::direct::{DirectTiles, TileCursor, inner_dims, world_unit};
use super::raster::{self, Mask, Rgba, Target};
use super::{Ctx, EXTENT, num};
use crate::expression::style::LayerType;
use crate::image::{Decoded, Filter, Image, Texture};
use crate::reproject::Warp;
use crate::style::Layer;
use crate::tile::{RenderTile, TileId};
use color_relief::ColorRamp;
use hillshade::HillshadeParams;
use std::cell::{OnceCell, RefCell};
use std::rc::Rc;
// GPU frames can share the immutable, backfilled elevations across threads.
#[cfg(not(feature = "gpu-prototype"))]
use std::rc::Rc as DemRef;
#[cfg(feature = "gpu-prototype")]
use std::sync::Arc as DemRef;

/// Skip disabled hillshading before resolving tiles. Color stops require the
/// source encoding, which becomes available with the first tile.
pub(crate) enum DemStyle<'a> {
    Hillshade(HillshadeParams),
    ColorRelief(&'a Layer),
}

impl<'a> DemStyle<'a> {
    pub(crate) fn new(layer: &'a Layer, ctx: &Ctx, warp: Option<&Warp>) -> Option<Self> {
        match layer.layer_type() {
            LayerType::Hillshade => {
                let local_viewport = warp.is_some_and(|w| !w.is_globe());
                HillshadeParams::new(layer, ctx, local_viewport).map(Self::Hillshade)
            }
            LayerType::ColorRelief => Some(Self::ColorRelief(layer)),
            _ => None,
        }
    }

    pub(crate) fn draw_direct(
        &self,
        target: &mut Target,
        ctx: &Ctx,
        warp: &Warp,
        tiles: &[(TileId, &DemTile)],
    ) -> bool {
        let Some((_, first)) = tiles.first() else { return false };
        match self {
            Self::Hillshade(params) => hillshade::draw_direct(target, warp, tiles, params),
            Self::ColorRelief(layer) => {
                let ramp = ColorRamp::new(layer, ctx, first.elevations());
                color_relief::draw_direct(target, warp, tiles, &ramp)
            }
        }
    }

    pub(crate) fn draw(
        &self,
        target: &mut Target,
        ctx: &Ctx,
        resolved: &[(RenderTile, TileId)],
        dems: &[Option<Rc<DemTile>>],
        (w, h): (usize, usize),
    ) -> bool {
        let masks = ctx.raster_masks(resolved, w, h);
        let mut drawn = false;
        let mut ramp = None;
        for (i, (tile, _)) in resolved.iter().enumerate() {
            let Some(dem) = &dems[i] else { continue };
            let mask = masks.as_ref().map(|m| &m[i]);
            match self {
                Self::Hillshade(params) => hillshade::draw(target, ctx, tile, dem, params, mask),
                Self::ColorRelief(layer) => {
                    let heights = dem.elevations();
                    let ramp = ramp.get_or_insert_with(|| ColorRamp::new(layer, ctx, heights));
                    color_relief::draw(target, ctx, tile, heights, ramp, mask);
                }
            }
            drawn = true;
        }
        drawn
    }
}

#[cfg(feature = "scene-capture")]
pub(crate) fn capture(scene: &mut crate::Scene, i: usize, target: &Target, layer: &Layer, ctx: &Ctx, drawn: bool) {
    match layer.layer_type() {
        LayerType::Hillshade => hillshade::capture(scene, i, target, drawn),
        LayerType::ColorRelief if drawn && color_relief::opacity(layer, ctx) > 0.0 => scene.require_raster(i),
        _ => {}
    }
}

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

    /// Fill the border next to a tile of another zoom, whose corner lies `corner` texels from that of this one and
    /// whose texels are `scale` times as wide.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn backfill_scaled(&mut self, border: &Dem, [dx, dy]: [isize; 2], corner: [f64; 2], scale: f64) {
        let d = self.dim as isize;
        let range = |side: isize| [-2..0, 0..d, d..d + 2][(side + 1) as usize].clone();
        let inside = 0.0..border.dim as f64;
        for (y, x) in range(dy).flat_map(|y| range(dx).map(move |x| (y, x))) {
            let [u, v] = [(x as f64 + 0.5 - corner[0]) / scale, (y as f64 + 0.5 - corner[1]) / scale];
            if inside.contains(&u) && inside.contains(&v) {
                let [r, g, b] = pack(border.elevation_at(u, v), self.pack_factors);
                let i = self.idx(x, y);
                self.data[i] = [r, g, b, 255];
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
}

/// A loaded DEM tile. Its border is whatever the last drawn tile filled in, so that `backfillDEM`
/// needs no copy of the whole tile.
pub struct SharedDem(RefCell<DemRef<Dem>>);

impl SharedDem {
    pub fn new(dem: Dem) -> SharedDem {
        SharedDem(RefCell::new(DemRef::new(dem)))
    }

    pub(crate) fn bytes(&self) -> usize {
        crate::vec_bytes(&self.0.borrow().data)
    }
}

#[cfg(feature = "gpu-prototype")]
type Border = (Rc<SharedDem>, [isize; 2], [f64; 2], f64);

/// A drawn tile's DEM, shared by its source's layers in one render.
pub struct DemTile {
    raw: Rc<SharedDem>,
    neighbors: Vec<(Rc<SharedDem>, isize, isize)>,
    /// Tiles of other zooms, on which side they are, where their corner is from that of this one, and how much wider
    /// they are, both in widths of this one.
    #[cfg(feature = "gpu-prototype")]
    borders: Vec<Border>,
    /// Kept for layers that read elevations. While it is, its border does not change.
    filled: OnceCell<DemRef<Dem>>,
    slopes: OnceCell<Texture>,
}

impl DemTile {
    /// `neighbors` with their `dx` and `dy` in -1..=1.
    pub fn new(raw: Rc<SharedDem>, neighbors: Vec<(Rc<SharedDem>, isize, isize)>) -> DemTile {
        DemTile {
            raw,
            neighbors,
            #[cfg(feature = "gpu-prototype")]
            borders: Vec::new(),
            filled: OnceCell::new(),
            slopes: OnceCell::new(),
        }
    }

    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn with_borders(self, borders: Vec<Border>) -> Self {
        Self { borders, ..self }
    }

    fn fill(&self) -> DemRef<Dem> {
        // A world copy of this tile can be its own neighbor: read them all before writing.
        let neighbors: Vec<_> =
            self.neighbors.iter().map(|(n, dx, dy)| (DemRef::clone(&n.0.borrow()), *dx, *dy)).collect();
        #[cfg(feature = "gpu-prototype")]
        let borders: Vec<_> = self.borders.iter().map(|(n, ..)| DemRef::clone(&n.0.borrow())).collect();
        let mut shared = self.raw.0.borrow_mut();
        // This copies the tile if another drawn tile keeps it with its own border.
        let dem = DemRef::make_mut(&mut shared);
        dem.replicate_border();
        for (neighbor, dx, dy) in &neighbors {
            dem.backfill(neighbor, *dx, *dy);
        }
        #[cfg(feature = "gpu-prototype")]
        for (border, (_, side, corner, scale)) in borders.iter().zip(&self.borders) {
            let texels = dem.dim as f64;
            dem.backfill_scaled(border, *side, corner.map(|v| v * texels), scale * texels / border.dim as f64);
        }
        DemRef::clone(&shared)
    }

    fn dim(&self) -> usize {
        self.raw.0.borrow().dim
    }

    /// The elevations, with the border from the neighbors.
    pub fn elevations(&self) -> &Dem {
        self.shared_elevations()
    }

    pub(crate) fn shared_elevations(&self) -> &DemRef<Dem> {
        self.filled.get_or_init(|| self.fill())
    }

    /// Bytes retained by derived slope textures on this DEM tile.
    pub(crate) fn bytes(&self) -> usize {
        self.slopes.get().map_or(0, Texture::bytes)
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
