//! Viewport tile coverage, ancestor/preview fallback resolution, and overzoom layer slicing.

use super::{
    ActiveProjection, Data, Renderer, Source, SourceKind, TileData, TileJson, View, mvt, render, stamp, style, tile,
};
use crate::hash::HashMap;
use crate::reproject::Warp;
use crate::tile::{RenderTile, TileId, Transform};
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;

/// The finest zoom of the tiles behind a projected view that shows nothing but a polar cap.
const POLAR_CAP_ZOOM: i32 = 4;
const ZOOM_LEVELS_TO_OVERSCALE: u8 = 4;

pub(crate) type TileLayers = (RenderTile, Option<VectorLayers>, Rc<render::TileBuckets>);

/// The buffer of an overzoomed tile's points.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum PointBuffer {
    /// That of lines and polygons.
    Geometry,
    /// Half a tile (256 px), in a tile view without wide labels.
    Half,
    Whole,
}

impl PointBuffer {
    fn tiles(self) -> Option<f64> {
        match self {
            Self::Geometry => None,
            Self::Half => Some(0.5),
            Self::Whole => Some(1.0),
        }
    }
}

#[derive(Clone)]
pub(crate) enum VectorLayers {
    Ready(Arc<mvt::CachedLayers>),
    Overzoom(Rc<Overzoom>),
}

// Keep the parent's order, including duplicate names. Only slice a layer after
// the caller has applied its tile mask. Export iterates every retained layer.
pub(crate) struct Overzoom {
    parent: Arc<mvt::CachedLayers>,
    data: TileId,
    tile: TileId,
    points: PointBuffer,
    pub(crate) layers: Vec<(usize, std::cell::OnceCell<(mvt::Layer, usize)>)>,
}

impl Overzoom {
    fn layer<'a>(&self, (index, cell): &'a (usize, std::cell::OnceCell<(mvt::Layer, usize)>)) -> &'a mvt::Layer {
        &cell
            .get_or_init(|| {
                let layer = mvt::slice_layer(&self.parent[*index], self.data, self.tile, self.points.tiles());
                let bytes = layer.owned_bytes();
                (layer, bytes)
            })
            .0
    }
}

impl VectorLayers {
    pub(crate) fn bytes(&self) -> usize {
        match self {
            Self::Ready(layers) => layers.bytes(),
            Self::Overzoom(s) => {
                crate::vec_bytes(&s.layers)
                    + s.layers.iter().filter_map(|(_, cell)| cell.get().map(|(_, bytes)| *bytes)).sum::<usize>()
            }
        }
    }
    /// Whether the points were cut to half a tile around the tile.
    pub(crate) fn has_half_buffer(&self) -> bool {
        matches!(self, Self::Overzoom(s) if s.points == PointBuffer::Half)
    }

    pub(crate) fn named(&self, name: &str) -> Option<&mvt::Layer> {
        match self {
            Self::Ready(ls) => ls.iter().find(|l| l.name == name),
            Self::Overzoom(s) => s.layers.iter().find(|(i, _)| s.parent[*i].name == name).map(|entry| s.layer(entry)),
        }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &mvt::Layer> {
        let mut i = 0;
        std::iter::from_fn(move || {
            let layer = match self {
                Self::Ready(ls) => ls.get(i)?,
                Self::Overzoom(s) => s.layer(s.layers.get(i)?),
            };
            i += 1;
            Some(layer)
        })
    }
}

#[cfg(test)]
impl VectorLayers {
    pub(crate) fn shares_storage(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Ready(a), Self::Ready(b)) => Arc::ptr_eq(a, b),
            (Self::Overzoom(a), Self::Overzoom(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// About how far (px) the point labels of a layer reach from their anchors. `None` if it depends on
/// the feature.
fn label_reach(layer: &style::Layer, ctx: &crate::expression::EvalContext) -> Option<f64> {
    use crate::expression::style::{Layout, Paint};
    use render::{num, num2};
    let props = layer.layout_properties();
    let get = |name: Layout| {
        let p = layer.layout(name);
        p.is_feature_constant().then(|| p.evaluate(ctx))
    };
    let length = |[x, y]: [f64; 2]| x.hypot(y);
    if get(Layout::SymbolPlacement)?.as_str() != Some("point") {
        return Some(0.0);
    }
    let mut reach = 0.0f64;
    if props.is_set(Layout::TextField) {
        if props.is_set(Layout::TextVariableAnchorOffset) {
            return None;
        }
        // The whole width of a line, as the anchor may be at its end.
        let width = num(&get(Layout::TextMaxWidth)?) * (1.0 + 2.0 * num(&get(Layout::TextLetterSpacing)?).max(0.0));
        let [x, y] = num2(&get(Layout::TextOffset)?);
        let em = length([width + x.abs(), y]) + num(&get(Layout::TextRadialOffset)?).abs();
        reach = num(&get(Layout::TextSize)?) * em + length(num2(&layer.paint(Paint::TextTranslate).evaluate(ctx)));
    }
    if props.is_set(Layout::IconImage) {
        let offset = length(num2(&get(Layout::IconOffset)?)) * num(&get(Layout::IconSize)?);
        reach = reach.max(offset + length(num2(&layer.paint(Paint::IconTranslate).evaluate(ctx))));
    }
    Some(reach)
}

// Source coverage and fallback parents stay fixed during one render or glyph query.
// Keep the bucket handles shared so layers still see insertions and evictions in draw order.
#[derive(Default)]
pub(crate) struct FrameTiles<'a>(HashMap<&'a str, ResolvedTiles>, #[cfg(test)] Option<ResolvedTiles>);

pub(crate) struct ResolvedTiles {
    pub(crate) layers: Vec<TileLayers>,
    pub(crate) tiles: Vec<RenderTile>,
}

impl<'a> FrameTiles<'a> {
    pub(crate) fn get(&mut self, renderer: &Renderer, name: &'a str, src: &Source) -> &ResolvedTiles {
        let resolve = || {
            let layers = renderer.tile_layers(src);
            let tiles = layers.iter().map(|r| r.0).collect();
            ResolvedTiles { layers, tiles }
        };
        #[cfg(test)]
        {
            if renderer.probe.count {
                renderer.probe.request(self.0.contains_key(name));
            }
            if renderer.probe.uncached {
                return self.1.insert(resolve());
            }
        }
        self.0.entry(name).or_insert_with(resolve)
    }

    pub(crate) fn into_tiles(self) -> Vec<(String, ResolvedTiles)> {
        self.0.into_iter().map(|(name, tiles)| (name.to_owned(), tiles)).collect()
    }

    pub(crate) fn get_cached(&self, name: &str) -> Option<&ResolvedTiles> {
        self.0.get(name)
    }
}

/// The angle from the middle of a view to its top: 1 up, 3 away.
const HALF_FOV: f64 = 0.3217505543966422;

impl Renderer {
    pub(crate) fn viewport_box(t: &Transform, z: i32) -> [f64; 4] {
        // The view of one tile is computed from the longitude and latitude of its center, and its
        // rounded edges often lie just inside a neighbor. Leave out what a millionth of a tile
        // (under 1/1000 pixel) reaches: it shows nothing, but costs a tile to load and lay out.
        let e = 1e-6 * t.world_size / (1u64 << z) as f64 * t.pixel_ratio;
        let (w, h) = (t.width * t.pixel_ratio, t.height * t.pixel_ratio);
        [e, e, w - e, h - e]
    }

    /// Ideal tiles of a tiled source for the current view (MapLibre `coveringTiles`).
    pub(crate) fn covering(&self, src: &Source) -> Vec<RenderTile> {
        if src.batch().is_some() {
            return Vec::new();
        }
        #[cfg(feature = "render-tests")]
        if let Some(tiles) = &src.paused_cover {
            return tiles.clone();
        }
        let (tile_size, minzoom, maxzoom, bounds) = match &src.data {
            Data::Tiled(tj) => (tj.tile_size, tj.minzoom, tj.maxzoom, tj.bounds),
            Data::GeoJson { index: g, .. } => (512.0, 0, g.maxzoom(), None),
            _ => return vec![],
        };
        let raster = src.kind.is_raster();
        // Rasters and DEMs at the resolution of a projected view's Mercator picture, which may be
        // coarser than the output (`Warp::picture_ratio`).
        let zoom_at = |ratio: f64, w: &Warp| self.transform.covering_zoom(tile_size * w.pixel_ratio / ratio, raster);
        let z = match self.active_warp() {
            // The picture of a tilted map also holds the distance, so it can be coarser than what is near the camera.
            // `coarser_in_the_distance` picks the zoom of each tile.
            Some(_) if raster && self.tilted_view().is_some() => self.transform.covering_zoom(tile_size, true),
            // Not below the source's minzoom only because finer tiles would not show.
            Some(w) if raster => {
                let z = zoom_at(w.picture_ratio, w);
                // DEMs keep theirs: the strength of a hillshade depends on it.
                if src.kind == SourceKind::RasterDem { z } else { z.min(zoom_at(w.tile_ratio, w).max(minzoom as i32)) }
            }
            _ => self.transform.covering_zoom(tile_size, raster),
        };
        let standing = cfg!(feature = "cpu-extrusion") && self.has_buildings(src);
        let ground = self.tilted_ground(standing);
        let steep = ground.as_ref().filter(|_| self.sees_far());
        if z < minzoom as i32 {
            return vec![];
        }
        // A view wholly within a polar cap touches every tile along Mercator's edge. They only tell
        // which fills reach the pole: read them from a coarse zoom, not 2^z tiles.
        let cover_z = match self.active_warp() {
            Some(w) if w.within_polar_cap() => z.min((minzoom as i32).max(POLAR_CAP_ZOOM)),
            _ => z,
        };
        // MapLibre's default `zoomLevelsToOverscale` (4) below the map maxZoom (22): vector
        // tiles up to that zoom are sliced out of the source's maxzoom tile.
        let maxzoom = if src.kind == SourceKind::Vector {
            maxzoom
                .max((self.max_zoom as i32 - ZOOM_LEVELS_TO_OVERSCALE as i32).clamp(0, tile::MAX_TILE_ZOOM as i32) as u8)
        } else {
            maxzoom
        };
        let by_distance =
            steep.and_then(|corners| self.tiles_by_distance(corners, raster, tile_size, [minzoom, maxzoom]));
        // A raster tile is drawn with its own texture (clamped at its edges) on the pixels whose center
        // its quad covers, moved by the rasters' pixel alignment (`aligned_offset`). The margin is
        // cropped, so a raster needs only the tiles under the centers of the pixels inside it. Not
        // DEMs: they read their neighbors' edges.
        let t = &self.transform;
        let margin = (self.view.margin as f64 * t.pixel_ratio).round();
        let mut tiles = if by_distance.is_some() {
            Vec::new()
        } else if src.kind == SourceKind::Raster && !self.projection.is_active() && margin > 0.0 {
            // Within a millionth of a pixel of the centers, in case one is on a tile's edge.
            let e = margin + 0.5 - 1e-6;
            // The target's size (`render`), whole pixels.
            let [w, h] = t.pixel_size().map(|n| n as f64);
            let off = t.aligned_offset();
            t.covering_tiles_of(cover_z, [e, e, w - e, h - e], [-off[0], -off[1]])
        } else if src.kind == SourceKind::RasterDem {
            t.covering_tiles(cover_z)
        } else {
            t.covering_tiles_of(cover_z, Self::viewport_box(t, cover_z), [0.0; 2])
        };
        if let Some(corners) = ground.filter(|_| by_distance.is_none()) {
            if standing {
                let on_screen = corners.iter().map(|&p| t.world_to_screen(p));
                let b = on_screen.fold(Self::viewport_box(t, cover_z), |b, [x, y]| {
                    [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)]
                });
                tiles = t.covering_tiles_of(cover_z, b, [0.0; 2]);
            }
            t.retain_shown(cover_z, &corners, &mut tiles);
        }
        // A projected view's rasters are drawn in the Mercator picture, and `composite` reads it within
        // a pixel (bilinearly) of the Mercator position of each output pixel: the tiles there, for the
        // pixels inside the margin. The pad (CSS pixels) has room for the picture's turn by a bearing.
        if let Some(warp) = self.active_warp().filter(|w| src.kind == SourceKind::Raster && w.margin > 0) {
            let inner = warp.inner_world_box();
            let (ws, off, pad) = (t.world_size, t.aligned_offset(), 2.0 / t.pixel_ratio);
            let s = ws / (1u64 << cover_z) as f64;
            tiles.retain(|&(x, y, wrap)| {
                let (x0, y0) =
                    ((wrap as f64 * (1u64 << cover_z) as f64 + x as f64) * s + off[0], y as f64 * s + off[1]);
                inner.is_some_and(|b| {
                    x0 <= b[2] * ws + pad
                        && x0 + s >= b[0] * ws - pad
                        && y0 <= b[3] * ws + pad
                        && y0 + s >= b[1] * ws - pad
                })
            });
        }
        // The box above is that of the visible ground on the Mercator map. On a globe it also holds tiles
        // behind the horizon and beside the view, most of all around a pole.
        // The test is for level ground: hills show from beyond both.
        let level = cfg_select! {
            feature = "gpu-prototype" => self.gpu.globe_relief == [0.; 2],
            _ => true,
        };
        if let Some(warp) = self.active_warp().filter(|w| level && w.is_globe()) {
            let n = (1u64 << cover_z) as f64;
            tiles.retain(|&(x, y, wrap)| {
                let (x, y) = (wrap as f64 * n + x as f64, y as f64);
                warp.globe_shows([x / n, y / n, (x + 1.0) / n, (y + 1.0) / n], 2.0 * t.pixel_ratio)
            });
        }
        let level = |(x, y, wrap)| {
            let id = TileId { z: cover_z as u8, x: x as u32, y: y as u32 };
            let canonical = if cover_z > maxzoom as i32 { id.parent_at(maxzoom) } else { id };
            RenderTile { overscaled_z: z as u8, wrap, canonical }
        };
        let mut out = BTreeSet::new();
        for tile in by_distance.unwrap_or_else(|| tiles.into_iter().map(level).collect()) {
            let RenderTile { canonical, wrap, .. } = tile;
            if let Some(b) = bounds {
                let n = (1u64 << canonical.z) as f64;
                let (x0, x1) = (canonical.x as f64 / n, (canonical.x + 1) as f64 / n);
                let (y0, y1) = (canonical.y as f64 / n, (canonical.y + 1) as f64 / n);
                let (bx0, bx1, by0, by1) = if self.transform.identity {
                    (tile::identity_x(b[0]), tile::identity_x(b[2]), tile::identity_y(b[3]), tile::identity_y(b[1]))
                } else {
                    (
                        tile::mercator_x(b[0]),
                        tile::mercator_x(b[2]),
                        tile::mercator_y(b[3].min(tile::MAX_LAT)),
                        tile::mercator_y(b[1].max(-tile::MAX_LAT)),
                    )
                };
                if x1 <= bx0 || x0 >= bx1 || y1 <= by0 || y0 >= by1 {
                    continue;
                }
            }
            // In a projected view, also the world copies that land on the map across the
            // projection's antimeridian (drawn geometry is unwrapped around its central meridian).
            // Not for rasters and DEMs, drawn in the Mercator picture.
            if let Some(warp) = self.active_warp().filter(|_| !raster) {
                let n = (1u64 << canonical.z) as f64;
                let x0 = (wrap as f64 * n + canonical.x as f64) / n;
                for k in warp.branch_shifts(x0, x0 + 1.0 / n) {
                    out.insert(RenderTile { wrap: wrap + k, ..tile });
                }
            }
            out.insert(tile);
        }
        // In a transition from or to a globe, a copy beyond half a world would show on this side of it again.
        if let Some(warp) = self.active_warp().filter(|w| !raster && w.is_globe() && w.globeness() < 0.9999) {
            out.retain(|tile| warp.world_range(tile).is_none_or(|[lo, hi]| lo < crate::render::EXTENT && hi > 0.0));
        }
        if raster {
            out = self.coarser_in_the_distance(out, tile_size, minzoom);
        }
        out.into_iter().collect()
    }

    /// The view of the camera and its center in the world, if it is tilted and the map does not bend.
    fn tilted_view(&self) -> Option<(View, [f64; 2])> {
        let t = &self.transform;
        let (view, center) = match self.projection.active() {
            // The tiles are those of a larger view around another center.
            Some(ActiveProjection::Globe { view, warp }) if warp.globeness() == 0. => {
                let [lng, lat] = view.center;
                (*view, [tile::mercator_x(lng), tile::mercator_y(lat)].map(|v| v * t.world_size))
            }
            // On the GPU, what stands on terrain.
            #[cfg(feature = "gpu-prototype")]
            None if self.gpu_view => (self.view, t.center),
            _ => return None,
        };
        (self.pitch != 0. && !view.tiled && !t.identity).then_some((view, center))
    }

    fn has_buildings(&self, src: &Source) -> bool {
        self.style.layers.iter().any(|layer| {
            *layer.layer_type() == crate::LayerType::FillExtrusion
                && layer.source().and_then(|name| self.sources.get(name)).is_some_and(|s| std::ptr::eq(s, src))
        })
    }

    /// The corners in the world of the ground that a tilted camera shows. `None` if the tiles need not be fewer than
    /// those around it. `standing` adds the ground up to the place below the camera, from where buildings can reach into
    /// the view.
    fn tilted_ground(&self, standing: bool) -> Option<Vec<[f64; 2]>> {
        let t = &self.transform;
        if let Some(reach) = &t.reach {
            return Some(reach.corners.iter().map(|&p| t.screen_to_world(p)).collect());
        }
        #[cfg(feature = "gpu-prototype")]
        if let Some(draped) = &self.gpu.draped {
            return Some(draped.corners());
        }
        let (view, center) = self.tilted_view().filter(|(view, _)| view.margin == 0 && self.active_warp().is_some())?;
        let (sin, cos) = self.pitch.to_radians().sin_cos();
        let [w, h] = [view.width, view.height].map(f64::from);
        let origin = t.screen_to_world([0.; 2]);
        let (roll_sin, roll_cos) = t.roll_deg.to_radians().sin_cos();
        // The camera is one and a half heights away.
        let steepness = |[x, y]: [f64; 2]| cos + (x * roll_sin + y * roll_cos) * sin / (1.5 * h);
        let place = |[x, y]: [f64; 2]| {
            let (x, y) = (x * roll_cos + y * roll_sin, y * roll_cos - x * roll_sin);
            let turned = t.screen_to_world([x * t.pixel_ratio, y * t.pixel_ratio]);
            [0, 1].map(|i| turned[i] - origin[i] + center[i])
        };
        let corner = |[x, y]: [f64; 2]| {
            let near = steepness([x, y]);
            let (x, y) = (x * roll_cos - y * roll_sin, x * roll_sin + y * roll_cos);
            place([x * cos / near, y / near])
        };
        let corners = [[-1., -1.], [1., -1.], [1., 1.], [-1., 1.]].map(|[x, y]| [x * w / 2., y * h / 2.]);
        // With a roll, a wide view can reach past the end of the map.
        let altitude = crate::projection::altitude(cos, 1.5 * h, t.world_size, center[1] / t.world_size);
        let end = crate::projection::map_end([sin, cos], altitude);
        let shown = crate::projection::below_horizon(corners, end, steepness);
        let shown: Vec<_> = shown.into_iter().map(corner).collect();
        if standing {
            return Some(crate::projection::with_foot(&shown, place([0., 1.5 * h * sin])));
        }
        Some(shown)
    }

    /// Whether the camera tilts so far that the horizon is near or in view, as in GL JS (`allowVariableZoom`).
    fn sees_far(&self) -> bool {
        let Some((view, _)) = self.tilted_view() else { return false };
        let (roll_sin, roll_cos) = self.transform.roll_deg.to_radians().sin_cos();
        let upright =
            HALF_FOV.to_degrees() * (roll_cos.abs() + roll_sin.abs() * f64::from(view.width) / f64::from(view.height));
        self.pitch > (78.5 - upright).clamp(0., 60.)
    }

    /// The tiles of a source for a camera that sees far (`sees_far`): fewer in the distance. Other cameras use one zoom
    /// for vector tiles. `corners` are those of `tilted_ground`.
    ///
    /// For vector tiles, the zoom that a distance calls for and the cameras that need it are those of GL JS
    /// (`coveringTiles`). GL JS uses that zoom for all tiles at once, which takes detail from the middle of the view as
    /// soon as it tilts past that pitch. By default only what goes beyond `TOLERANCE` counts, so that the middle keeps
    /// its zoom; `set_gl_js_compat(true)` disables that tolerance to match GL JS tile zooms. Images and elevations
    /// follow `zoom_in_the_distance` at any tilt.
    fn tiles_by_distance(
        &self,
        corners: &[[f64; 2]],
        raster: bool,
        tile_size: f64,
        [minzoom, maxzoom]: [u8; 2],
    ) -> Option<Vec<RenderTile>> {
        /// A little over the difference between the middle and the top of a view at 60 degrees.
        const TOLERANCE: f64 = 2.5;
        let tolerance = if self.gl_js_compat.is_some() { 0. } else { TOLERANCE };
        let (view, center) = self.tilted_view()?;
        let t = &self.transform;
        let h = f64::from(view.height);
        let (sin, cos) = self.pitch.to_radians().sin_cos();
        let (distance, height) = (1.5 * h, 1.5 * h * cos);
        // The world turned so that the camera looks up along y, to find the place below it.
        let (heading_sin, heading_cos) = t.heading_rad().sin_cos();
        let foot = [center[0] + heading_sin * distance * sin, center[1] + heading_cos * distance * sin];
        let middle = t.zoom + (512. / tile_size).log2();
        let zoom_at = |[x, y]: [f64; 2], side: f64| {
            let away = |from: f64, at: f64| (from - at).max(at - from - side).max(0.);
            let to_tile = (away(x, foot[0]).powi(2) + away(y, foot[1]).powi(2) + height * height).sqrt();
            // `createCalculateTileZoomFunction` with its defaults, where the number of tiles does not matter.
            const LESS_PER_ANGLE: f64 = 0.99965 / 2.;
            let off = (distance / to_tile).log2() + LESS_PER_ANGLE * (height / to_tile).log2() - HALF_FOV.cos().log2();
            let zoom = middle + (off.abs() - tolerance).max(0.).copysign(off);
            zoom.floor().clamp(0., tile::MAX_TILE_ZOOM as f64) as u8
        };
        let shows = Transform::shows_tiles(corners);
        let mut found = Vec::new();
        // GL JS draws up to three copies of the world on each side.
        let mut stack: Vec<_> = (-3..=3).map(|wrap| (TileId { z: 0, x: 0, y: 0 }, wrap)).collect();
        while let Some((id, wrap)) = stack.pop() {
            let count = 2f64.powi(id.z.into());
            let side = t.world_size / count;
            let corner = [(f64::from(wrap) * count + f64::from(id.x)) * side, f64::from(id.y) * side];
            if !shows(corner, side) {
                continue;
            }
            let zoom = if raster {
                self.zoom_in_the_distance(id, wrap, tile_size).unwrap_or(0.).clamp(0., tile::MAX_TILE_ZOOM as f64) as u8
            } else {
                zoom_at(corner, side)
            };
            if id.z >= zoom.clamp(minzoom, maxzoom) {
                let overscaled_z = if id.z == maxzoom { zoom.max(id.z) } else { id.z };
                found.push(RenderTile { overscaled_z, wrap, canonical: id });
                continue;
            }
            stack.extend((0..4).map(|i| (TileId { z: id.z + 1, x: id.x * 2 + i % 2, y: id.y * 2 + i / 2 }, wrap)));
        }
        Some(found)
    }

    /// The zoom of the tiles in the middle of a tilted view of images or elevations. Those farther away can be coarser.
    pub(crate) fn middle_zoom(&self, src: &Source) -> Option<u8> {
        let Data::Tiled(tiles) = &src.data else { return None };
        self.tilted_view()?;
        Some((self.transform.covering_zoom(tiles.tile_size, true) as u8).min(tiles.maxzoom))
    }

    /// The zoom that a tile of an image or of elevations needs in a tilted view, at the corner closest to the camera.
    fn zoom_in_the_distance(&self, id: TileId, wrap: i32, tile_size: f64) -> Option<f64> {
        let (view, center) = self.tilted_view()?;
        let nearest = self.transform.lowest(id, wrap, center);
        let shrinks = self.pitch.to_radians().sin() / (1.5 * f64::from(view.height));
        // How much farther than the center it is. What is closer keeps its zoom, and so does what is only a
        // bit farther, so that the zoom does not change as soon as the view tilts.
        let distance = ((1. - nearest * shrinks) / 1.05).max(1.);
        Some((self.transform.zoom + (512. / tile_size).log2() - distance.log2()).round())
    }

    /// Replace the tiles of images and elevations that a tilted camera shows smaller than those in the middle by
    /// their ancestors, as long as these are not wider on the screen than tiles without a tilt can be.
    fn coarser_in_the_distance(
        &self,
        tiles: BTreeSet<RenderTile>,
        tile_size: f64,
        minzoom: u8,
    ) -> BTreeSet<RenderTile> {
        if self.tilted_view().is_none() {
            return tiles;
        }
        // An ancestor fits all of its descendants or none, so the results never overlap.
        let fits = |id: TileId, wrap: i32| {
            self.zoom_in_the_distance(id, wrap, tile_size).is_some_and(|zoom| zoom <= f64::from(id.z))
        };
        let coarser = |tile: RenderTile| {
            let levels = (minzoom..tile.canonical.z).map(|z| tile.canonical.parent_at(z));
            let found = levels.into_iter().find(|&id| fits(id, tile.wrap));
            found.map_or(tile, |canonical| RenderTile { overscaled_z: canonical.z, canonical, ..tile })
        };
        tiles.into_iter().map(coarser).collect()
    }

    /// The tile actually fetched for `id`: its ancestor at the source maxzoom when sliced.
    pub(crate) fn data_tile(tj: &TileJson, id: TileId) -> TileId {
        if id.z > tj.maxzoom { id.parent_at(tj.maxzoom) } else { id }
    }

    /// Reuse resident data without requesting extra tiles. Children take
    /// precedence over a coarse ancestor. Slice vector parents to cover just
    /// the missing area: symbols and circles are not clipped by the tile mask.
    fn preview_tiles(&self, src: &Source, t: RenderTile, min_z: u8, draw: &mut BTreeSet<(RenderTile, TileId)>) {
        let Some(tiles) = src.tiles() else { return };
        let id = t.canonical;
        let cached = |id: &TileId| tiles.get(id).is_some_and(Option::is_some);
        let parent = (min_z..id.z).rev().map(|z| id.parent_at(z)).find(cached);
        let mut add = |tile: RenderTile, data| {
            if tile.canonical != data {
                src.stamp_slice_used(data, tile.canonical, self.clock);
            }
            draw.insert((tile, data));
        };
        // A fast zoom out can outrun multiple requests. With no parent to
        // fill gaps, use GL JS TileManager's best resident generation (up
        // to three levels). Never draw nested copies of unclipped features.
        if parent.is_none() && src.kind == SourceKind::Vector {
            let mut generations = [Vec::new(), Vec::new(), Vec::new()];
            for (&child, data) in tiles {
                let depth = child.z.saturating_sub(id.z);
                if (1..=3).contains(&depth) && data.is_some() && child.parent_at(id.z) == id {
                    generations[usize::from(depth - 1)].push(child);
                }
            }
            // Count coverage in units of 1/64 of the ideal tile. Prefer
            // the closest zoom on ties (max_by_key returns the last tie).
            let (_, best) = generations
                .into_iter()
                .zip([16, 4, 1])
                .rev()
                .map(|(tiles, weight)| (tiles.len() * weight, tiles))
                .max_by_key(|(coverage, _)| *coverage)
                .unwrap();
            for child in best {
                add(RenderTile { canonical: child, overscaled_z: child.z, wrap: t.wrap }, child);
            }
            return;
        }
        let children = [0, 1, 2, 3].map(|i| TileId { z: id.z + 1, x: id.x * 2 + i % 2, y: id.y * 2 + i / 2 });
        if children.iter().any(cached) {
            for child in children {
                let tile = RenderTile { canonical: child, overscaled_z: child.z, wrap: t.wrap };
                if cached(&child) {
                    add(tile, child);
                } else if let Some(p) = parent {
                    if src.kind == SourceKind::Vector {
                        add(tile, p);
                    } else {
                        add(RenderTile { canonical: p, overscaled_z: p.z, wrap: t.wrap }, p);
                    }
                }
            }
        } else if let Some(p) = parent {
            if src.kind == SourceKind::Vector {
                add(t, p);
            } else {
                add(RenderTile { canonical: p, overscaled_z: p.z, wrap: t.wrap }, p);
            }
        }
    }

    /// Tiles to draw: each ideal tile, or for one that failed to load, its nearest loaded
    /// ancestor (MapLibre retains parents for missing tiles). Also returns tiles still to fetch.
    pub(crate) fn resolve(&self, src: &Source) -> (Vec<(RenderTile, TileId)>, BTreeSet<TileId>) {
        let mut draw = BTreeSet::new();
        let mut fetch = BTreeSet::new();
        let Data::Tiled(tj) = &src.data else {
            let covering = self.covering(src);
            if matches!(src.data, Data::GeoJson { .. })
                && let Some(last_used) = src.last_used()
            {
                let mut last_used = last_used.borrow_mut();
                for t in &covering {
                    stamp(&mut last_used, t.canonical, self.clock);
                }
            }
            return (covering.into_iter().map(|t| (t, t.canonical)).collect(), fetch);
        };
        let Some(tiled) = src.tiled() else {
            return (Vec::new(), fetch);
        };
        let mut last_used = tiled.last_used.borrow_mut();
        let sparse = src.kind == SourceKind::Vector && tj.sparse;
        for t in self.covering(src) {
            let requested = Self::data_tile(tj, t.canonical);
            // TileManager.maxUnderzooming. Sparse vectors search from the
            // actual request, rasters from the ideal display tile.
            let start_z = if sparse { requested.z } else { t.overscaled_z };
            let min_z = start_z.saturating_sub(10).max(tj.minzoom);
            let mut id = requested;
            loop {
                match tiled.tiles.get(&id) {
                    None => {
                        fetch.insert(id);
                        // Whichever draw's request delivers it, this one needs it too.
                        stamp(&mut last_used, id, self.clock);
                        if self.preview {
                            self.preview_tiles(src, t, min_z, &mut draw);
                        }
                        break;
                    }
                    Some(Some(_)) => {
                        stamp(&mut last_used, id, self.clock);
                        // Slice sparse ancestors to the requested child. Drawing the
                        // entire parent would duplicate features in loaded siblings.
                        let canonical = if sparse || id == requested { t.canonical } else { id };
                        if canonical != id {
                            src.stamp_slice_used(id, canonical, self.clock);
                        }
                        let overscaled_z = if canonical == t.canonical { t.overscaled_z } else { canonical.z };
                        draw.insert((RenderTile { overscaled_z, wrap: t.wrap, canonical }, id));
                        break;
                    }
                    Some(None) => {
                        stamp(&mut last_used, id, self.clock);
                        if id.z <= min_z {
                            break;
                        }
                        id = id.parent_at(id.z - 1);
                    }
                }
            }
        }
        if self.preview {
            for &(_, id) in &draw {
                stamp(&mut last_used, id, self.clock);
            }
        }
        (draw.into_iter().collect(), fetch)
    }

    /// Resolved tiles of a vector/GeoJSON source with their decoded layers (sliced when
    /// overzoomed).
    /// Each also gets its bucket cache.
    /// Calls `f` with the source's resolved tiles: their clip masks and `layer`'s features, for a
    /// `w` x `h` target that keeps the pixels `inside` (its `Target::clip`: all of them, or those
    /// inside a margin). Fill and line layers are clipped to each tile's mask (MapLibre's stencil),
    /// so they get no tile whose mask has no pixel inside (e.g. a tile read only for the labels of
    /// a margin), and build no bucket for it.
    pub(crate) fn with_tiles<R>(
        &self,
        resolved: &ResolvedTiles,
        ctx: &render::Ctx,
        src: &Source,
        layer: &style::Layer,
        (w, h, inside): (usize, usize, [usize; 4]),
        f: impl FnOnce(&[render::TileFeatures]) -> R,
    ) -> R {
        let empty = mvt::Layer { name: String::new(), extent: 4096, features: vec![] };
        let ResolvedTiles { layers: layers_by_tile, tiles: render_tiles } = resolved;
        let masks = ctx.masks(render_tiles, w, h);
        // A compact target still resolves tiles in the source margin.
        let has_margin = self.active_warp().map_or(self.view.margin != 0, |w| w.margin != 0);
        let skip_outside =
            crate::layer_traits::traits(layer.layer_type()).clipped_to_tiles && (inside != [0, 0, w, h] || has_margin);
        let tiles_inside = skip_outside.then(|| ctx.tiles_inside(render_tiles, w, h, inside));
        let tiles: Vec<render::TileFeatures> = layers_by_tile
            .iter()
            .zip(masks.iter())
            .enumerate()
            .filter(|(i, _)| tiles_inside.as_ref().is_none_or(|t| t[*i]))
            .map(|(_, ((rt, tl, buckets), mask))| render::TileFeatures {
                tile: *rt,
                mask,
                layer: self.source_layer(src, layer, tl.as_ref()).unwrap_or(&empty),
                buckets: Some(buckets),
            })
            .collect();
        f(&tiles)
    }

    /// A tile view places the labels around a tile too, so that those crossing its border come out
    /// the same in the next tile. Half a tile is enough unless labels are wide.
    fn point_buffer(&self) -> PointBuffer {
        const WIDE: f64 = 200.0;
        if !self.tiled() {
            return PointBuffer::Geometry;
        }
        let ctx = self.eval_context(self.transform.zoom);
        let wide = self.style.symbols.iter().any(|&(index, _)| {
            let layer = &self.style.layers[index];
            !layer.is_hidden(&ctx) && !label_reach(layer, &ctx).is_some_and(|px| px <= WIDE)
        });
        if wide { PointBuffer::Whole } else { PointBuffer::Half }
    }

    pub(crate) fn tile_layers(&self, src: &Source) -> Vec<TileLayers> {
        let point_buffer = std::cell::OnceCell::new();
        // Complete vector tiles can keep geometry while their neighbours load. A pending
        // sprite can still change layout expressions, even for non-symbol layers.
        let temporary = self.preview && !self.glyph_preview;
        let reuse_vector =
            temporary && self.keep_buckets && src.kind == SourceKind::Vector && self.sprites.needs().is_empty();
        self.resolve(src)
            .0
            .into_iter()
            .map(|(rt, data_id)| {
                let layers = match &src.data {
                    Data::GeoJson { index: g, .. } => Some(src.cached_geojson_layers(g, rt.canonical)),
                    Data::Tiled(tj) => match src.tile(&data_id).cloned().flatten() {
                        Some(TileData::Vector(ls)) if data_id == rt.canonical => Some(VectorLayers::Ready(ls)),
                        Some(TileData::Vector(ls)) => {
                            let points = *point_buffer.get_or_init(|| self.point_buffer());
                            let slice = || {
                                // Later views reuse this slice. Its canonical zoom is
                                // a lower bound on covering zoom, even when overscaling is clamped.
                                let offset = (512.0 / tj.tile_size).log2();
                                let all_layers = src.all_layers();
                                let requirements = src.requirements();
                                let keep = |l: &&mvt::Layer| {
                                    all_layers
                                        || !requirements
                                            .and_then(|req| req.get(&l.name))
                                            .is_some_and(|req| req.max_zoom + offset < f64::from(rt.canonical.z))
                                };
                                let layers = ls
                                    .iter()
                                    .enumerate()
                                    .filter(|(_, l)| keep(l))
                                    .map(|(i, _)| (i, Default::default()))
                                    .collect();
                                VectorLayers::Overzoom(Rc::new(Overzoom {
                                    parent: ls,
                                    data: data_id,
                                    tile: rt.canonical,
                                    points,
                                    layers,
                                }))
                            };
                            let key = (data_id, rt.canonical, points);
                            src.vector_layers().map(|vl| vl.borrow_mut().entry(key).or_insert_with(slice).clone())
                        }
                        _ => None,
                    },
                    _ => None,
                };
                let buckets = match src.buckets() {
                    Some(buckets) => {
                        Rc::clone(buckets.borrow_mut().entry((data_id, rt.canonical, rt.overscaled_z)).or_default())
                    }
                    None => Default::default(),
                };
                // Keep slices of a fallback parent temporary. A resident child drawn
                // during zoom-out has its own complete data and its own cache key.
                let buckets = if temporary && !(reuse_vector && data_id == rt.canonical) {
                    Rc::new(std::cell::RefCell::new(buckets.borrow().clone()))
                } else {
                    buckets
                };
                (rt, layers, buckets)
            })
            .collect()
    }

    /// The style layer's source layer within a tile.
    pub(crate) fn source_layer<'a>(
        &self,
        src: &Source,
        layer: &style::Layer,
        layers: Option<&'a VectorLayers>,
    ) -> Option<&'a mvt::Layer> {
        let ls = layers?;
        match &src.data {
            Data::GeoJson { .. } => ls.iter().next(),
            _ => ls.named(layer.source_layer()?),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PointBuffer;
    use crate::{View, tile::RenderTile};
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(crate::proptests::cases(96))]

        #[test]
        fn each_place_in_a_tilted_view_has_one_tile(
            (lng, lat, zoom) in (-180f64..180., -60f64..60., 4f64..21.),
            (bearing, roll) in (-180f64..180., prop_oneof![Just(0.), -180f64..180.]),
            pitch in prop_oneof![1f64..60., 60f64..crate::MAX_PITCH, Just(crate::MAX_PITCH)],
            (width, height) in (64u32..500, 64u32..300),
            (minzoom, maxzoom, buildings) in (0u8..4, 4u8..17, any::<bool>()),
        ) {
            let kind = if buildings { "fill-extrusion" } else { "fill" };
            let style = serde_json::json!({"version": 8, "sources": {"s": {"type": "vector",
                "tiles": ["{z}/{x}/{y}"], "minzoom": minzoom, "maxzoom": maxzoom}},
                "layers": [{"id": "l", "type": kind, "source": "s", "source-layer": "l"}]});
            let view = View { center: [lng, lat], zoom, bearing, width, height, pixel_ratio: 1., margin: 0, tiled: false };
            let mut r = crate::Renderer::new(&style.to_string(), view).unwrap();
            prop_assert!(r.set_pitch(pitch) && r.set_roll(roll));
            let tiles = r.covering(&r.sources["s"]);
            prop_assert!(tiles.len() < 150, "{}", tiles.len());
            for p in r.active_warp().unwrap().pixel_world().step_by(53).filter(|p| p[0].is_finite()) {
                // The places within a millionth of a tile of an edge are on either side.
                let inside = |tile: &RenderTile, margin: f64| {
                    let n = 2f64.powi(tile.canonical.z.into());
                    let x = (p[0] - f64::from(tile.wrap)) * n - f64::from(tile.canonical.x);
                    let y = p[1] * n - f64::from(tile.canonical.y);
                    [x, y].into_iter().all(|v| (-margin..=1. + margin).contains(&v))
                };
                let [within, near] = [-1e-6, 1e-6].map(|m| tiles.iter().filter(|t| inside(t, m)).count());
                prop_assert!(within <= 1 && near >= 1, "{p:?}: {within} {near}");
            }
        }
    }

    #[test]
    fn a_steeper_view_keeps_the_detail_in_the_middle() {
        let style = r#"{"version":8,"sources":{"s":{"type":"vector","tiles":["{z}/{x}/{y}"]},
            "r":{"type":"raster","tiles":["{z}/{x}/{y}"],"tileSize":256}},
            "layers":[{"id":"l","type":"fill","source":"s","source-layer":"l"},{"id":"r","type":"raster","source":"r"}]}"#;
        let center = [139.767, 35.681];
        let view = View { center, zoom: 15.2, width: 1024, height: 768, tiled: false, ..View::tile(0, 0, 0, 512) };
        let mut r = crate::Renderer::new(style, view).unwrap();
        let [x, y] = [crate::tile::mercator_x(center[0]), crate::tile::mercator_y(center[1])];
        let mut coarser = false;
        for pitch in [0., 60., 60.5, 70., 80., 85.] {
            assert!(r.set_pitch(pitch));
            let tiles = r.covering(&r.sources["s"]);
            let middle = tiles.iter().find(|t| {
                let n = 2f64.powi(t.canonical.z.into());
                ((x * n) as u32, (y * n) as u32, 0) == (t.canonical.x, t.canonical.y, t.wrap)
            });
            assert_eq!(middle.unwrap().overscaled_z, 15, "{pitch}");
            assert!(tiles.iter().all(|t| t.overscaled_z <= 15), "{pitch}");
            coarser |= tiles.iter().any(|t| t.overscaled_z < 15);
            // Below the middle of the view nothing is farther away.
            let images = r.covering(&r.sources["r"]);
            let near = images.iter().filter(|t| f64::from(t.canonical.y) >= y * 2f64.powi(t.canonical.z.into()));
            assert!(near.clone().count() > 0 && near.clone().all(|t| t.overscaled_z == 16), "{pitch}");
        }
        assert!(coarser);
        // GL JS compatibility mode removes the tolerance so foreground tiles overscale like GL JS coveringTiles.
        r.set_text_quality(crate::TextQuality::Sharp);
        r.set_gl_js_compat(false);
        assert_eq!(r.line_breaking, crate::LineBreaking::Unicode);
        assert_eq!(r.text_quality, crate::TextQuality::Sharp);
        r.set_gl_js_compat(true);
        assert_eq!(r.line_breaking, crate::LineBreaking::GlJs);
        assert_eq!(r.text_quality, crate::TextQuality::GlJs);
        assert!(r.set_pitch(75.));
        let compat_tiles = r.covering(&r.sources["s"]);
        assert!(compat_tiles.iter().any(|t| t.overscaled_z > 15));
        assert!(compat_tiles.iter().any(|t| t.overscaled_z < 15));
        // Turning compatibility off restores the prior settings and tile zoom tolerance.
        r.set_gl_js_compat(false);
        assert_eq!(r.line_breaking, crate::LineBreaking::Unicode);
        assert_eq!(r.text_quality, crate::TextQuality::Sharp);
        assert!(r.covering(&r.sources["s"]).iter().all(|t| t.overscaled_z <= 15));
    }

    #[cfg(feature = "cpu-extrusion")]
    #[test]
    fn tilted_buildings_and_tile_selection_use_the_same_world() {
        let style = r#"{"version":8,"sources":{},"layers":[]}"#;
        for (lng, bearing) in [(0., 90.), (180., -90.), (-220.3, 90.), (499.7, -90.)] {
            let view = View { center: [lng, 0.], bearing, tiled: false, ..View::tile(0, 0, 0, 512) };
            let mut r = crate::Renderer::new(style, view).unwrap();
            assert!(r.set_pitch(60.));
            let (_, center) = r.tilted_view().unwrap();
            let warp = r.active_warp().unwrap();
            let output = r.transform.reprojected(warp.clone());
            let (level, _) = output.before_tilt().unwrap();
            assert_eq!(level.center, center, "lng={lng}, bearing={bearing}");
            assert_eq!(center[0], crate::tile::mercator_x(lng) * level.world_size);
        }
    }

    #[test]
    fn only_tiles_with_wide_or_unknown_labels_keep_a_whole_tile_of_points() {
        let buffer = |layout: serde_json::Value, view: View| {
            let layers = [
                serde_json::json!({"id": "hidden", "type": "symbol", "source": "s", "source-layer": "l", "maxzoom": 10, "layout": {"text-field": "a", "text-size": 99}}),
                serde_json::json!({"id": "roads", "type": "symbol", "source": "s", "source-layer": "l", "layout": {"text-field": "a", "text-size": 99, "symbol-placement": "line"}}),
                serde_json::json!({"id": "points", "type": "symbol", "source": "s", "source-layer": "l", "layout": layout}),
            ];
            let style = serde_json::json!({"version": 8, "sources": {"s": {"type": "vector", "tiles": ["{z}/{x}/{y}"], "maxzoom": 14}}, "layers": layers});
            crate::Renderer::new(&style.to_string(), view).unwrap().point_buffer()
        };
        let tile = || View::tile(16, 35209, 21497, 512);
        let label = |size: serde_json::Value| serde_json::json!({"text-field": "{name}", "text-size": size});
        assert_eq!(buffer(label(16.into()), View { tiled: false, ..tile() }), PointBuffer::Geometry);
        assert_eq!(buffer(label(16.into()), tile()), PointBuffer::Half);
        assert_eq!(buffer(label(serde_json::json!({"stops": [[10, 40], [15, 20]]})), tile()), PointBuffer::Half);
        assert_eq!(buffer(label(24.into()), tile()), PointBuffer::Whole);
        assert_eq!(buffer(label(serde_json::json!(["get", "size"])), tile()), PointBuffer::Whole);
        let offset = |em: f64| serde_json::json!({"text-field": "{name}", "text-size": 12, "text-offset": [em, 0]});
        assert_eq!(buffer(offset(1.0), tile()), PointBuffer::Half);
        assert_eq!(buffer(offset(20.0), tile()), PointBuffer::Whole);
        let icon = |px: f64| serde_json::json!({"icon-image": "a", "icon-size": 2, "icon-offset": [px, 0]});
        assert_eq!(buffer(icon(20.0), tile()), PointBuffer::Half);
        assert_eq!(buffer(icon(150.0), tile()), PointBuffer::Whole);
    }
}
