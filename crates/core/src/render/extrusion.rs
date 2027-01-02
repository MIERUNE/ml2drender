//! Orthographic buildings on tiles, with perspective roofs and walls in Mercator views.
//!
//! Draws extruded building roofs into a per-layer height buffer (`height`, sloped `z(x, y)` for
//! `fill-extrusion-roof-*` shapes, and `base`), evaluates ground ambient occlusion from scanline
//! segments or a distance transform, sweeps directional shadows (`light.shadow-intensity`)
//! along the sun vector (including detached shadows for elevated `fill-extrusion-base > 0` spans),
//! and composites once with `fill-extrusion-opacity`.

use super::fill::{Building, Buildings, RoofShape};
use super::light::{Occlusion, SceneLight, SunDirection};
use super::{Ctx, Layer, Target, TileFeatures, raster};
use crate::expression::style::{Light, Paint, RootProperties};
use crate::tile::mercator_lat;

mod composite;
mod coverage;
mod field;
mod occlusion;
mod pattern;
mod perspective;
mod shadow;
mod shape;
#[cfg(test)]
mod tests;

use composite::{RoofPaint, blend_roofs, composite_rows_scalar};
#[cfg(simd)]
use composite::{blend_surfaces4, composite_rows};
#[cfg(not(simd))]
use coverage::mark_pixel_row_scalar;
#[cfg(simd)]
use coverage::mark_pixel_row_simd;
use coverage::{FeatureShape, RoofWindow, rasterize_roof};
use occlusion::{AoEmitter, AoStrengths, compute_ground_ao_emitter};
use pattern::Pattern;
use shadow::{Casters, Column, ShadowColumns, ShadowSweep, smooth_shadows_depth_aware};
use shape::{Raised, RoofFace, RoofFrame, Slopes, append_faces, eval_pitched_roof};

use super::roof::RadialFootprint;
pub(crate) use field::Kept;

const EARTH_CIRCUMFERENCE_M: f64 = 40_075_016.685_578_49;
const MAX_PAD_PX: usize = 256;

#[derive(Clone, Copy, Debug)]
struct LightParams {
    /// Position of the light in screen space (`x` right, `y` down, `z` up). Its length is the
    /// radial coordinate of `light.position`, which scales direct light as in GL JS.
    dir: [f32; 3],
    /// Unit shadow travel direction in screen XY (away from light).
    shadow_xy: [f64; 2],
    /// Clockwise from north to the light.
    azimuth_deg: f64,
    /// `tan(polar)`: shadow length in pixels per pixel of vertical height.
    tan_polar: f64,
    /// Directional sunlight RGB in `[0, 1]`.
    color: [f32; 3],
    /// Directional sunlight intensity in `[0, 1]`.
    intensity: f32,
    /// Shadow intensity in `[0, 1]`.
    shadow_intensity: f32,
    /// Ambient light RGB (`ambient_color * ambient_intensity`) when explicitly specified.
    explicit_ambient: Option<[f32; 3]>,
    /// Ambient share of total horizontal ground illumination (`amb / (amb + dir)`), attenuated by Ground AO.
    ground_amb_share: [f32; 3],
    /// Direct share of total horizontal ground illumination (`dir / (amb + dir)`), attenuated by shadow.
    ground_dir_share: [f32; 3],
    /// True when all three RGB channels share the same ground illumination weights (gray/white light).
    #[cfg(simd)]
    ground_gray: bool,
    /// True when using implicit ambient with pure white directional light (`color == [1, 1, 1]`).
    #[cfg(simd)]
    white_light: bool,
}

impl LightParams {
    fn eval(light: Option<&RootProperties<Light>>, ctx: &Ctx) -> Self {
        let parsed = SceneLight::eval(light, ctx);
        let radius = parsed.radius;
        let color = parsed.color;
        let intensity = parsed.intensity;
        let shadow_intensity = parsed.shadow_intensity;

        // Bound the horizontal extent of CPU shadow sweeps near the horizon.
        let polar = parsed.polar_deg.clamp(0.0, 88.0).to_radians();
        let sun = SunDirection::new(parsed.screen_azimuth_rad(ctx), polar);
        let dir = sun.vector(radius);

        let explicit_ambient = parsed.ambient();

        // Separate horizontal ground irradiance into ambient (occluded by Ground AO) and direct
        // sunlight (occluded by directional shadow):
        //   factor[c] = (amb[c] * ao + dir[c] * (1 - shadow * shadow_intensity)) / (amb[c] + dir[c])
        // Avoids darkening sunlit direct light with AO or double-multiplying AO over shadows.
        let direct_scalar = intensity * dir[2].clamp(0.0, 1.0) as f32;
        let implicit_amb_i = 1.0 - intensity;
        let mut ground_amb_share = [0.0f32; 3];
        let mut ground_dir_share = [0.0f32; 3];
        for c in 0..3 {
            let amb = explicit_ambient.map_or(color[c] * implicit_amb_i, |a| a[c]);
            let dir = color[c] * direct_scalar;
            let total = (amb + dir).max(1e-5);
            ground_amb_share[c] = amb / total;
            ground_dir_share[c] = dir / total;
        }

        #[cfg(simd)]
        let ground_gray = ground_amb_share[0] == ground_amb_share[1]
            && ground_amb_share[1] == ground_amb_share[2]
            && ground_dir_share[0] == ground_dir_share[1]
            && ground_dir_share[1] == ground_dir_share[2];
        #[cfg(simd)]
        let white_light = explicit_ambient.is_none() && color == [1.0, 1.0, 1.0];

        Self {
            dir: dir.map(|v| v as f32),
            shadow_xy: sun.towards.map(|v| -v),
            azimuth_deg: parsed.azimuth_deg + if parsed.anchor_map { 0. } else { ctx.transform.heading_deg() },
            tan_polar: polar.tan(),
            color,
            intensity,
            shadow_intensity,
            explicit_ambient,
            ground_amb_share,
            ground_dir_share,
            #[cfg(simd)]
            ground_gray,
            #[cfg(simd)]
            white_light,
        }
    }

    /// Shade a surface with unit normal `n` and shadow occlusion `shadow` in `[0, 1]`.
    #[inline]
    fn shade_roof(&self, base_rgb: [u8; 3], n: [f32; 3], shadow: f32) -> [u8; 3] {
        let base = base_rgb.map(|v| f32::from(v) / 255.0);
        let luminance = 0.2126 * base[0] + 0.7152 * base[1] + 0.0722 * base[2];
        let peak = (1.0 - luminance + self.intensity).max(1.0);
        let low = 1.0 - self.intensity;
        let facing = self.facing(n) * (1.0 - shadow * self.shadow_intensity);
        let direct = (peak - low) * facing;
        let mut out = [0u8; 3];
        if let Some(amb) = self.explicit_ambient {
            for c in 0..3 {
                let lighting = amb[c] + direct * self.color[c];
                let v = ((base[c] + 0.03) * lighting).clamp(0.0, 1.0);
                out[c] = (v * 255.0).round() as u8;
            }
        } else {
            let implicit_light = low + direct;
            for c in 0..3 {
                let minimum = 0.3 * (1.0 - self.color[c]);
                let v = ((base[c] + 0.03) * implicit_light * self.color[c]).clamp(minimum, 1.0);
                out[c] = (v * 255.0).round() as u8;
            }
        }
        out
    }

    /// How much a surface with unit normal `n` faces the sun, as GL JS counts it.
    fn facing(&self, n: [f32; 3]) -> f32 {
        (n[0] * self.dir[0] + n[1] * self.dir[1] + n[2] * self.dir[2]).clamp(0.0, 1.0)
    }

    fn casts_shadows(&self) -> bool {
        self.shadow_intensity > 0.0 && self.tan_polar > 1e-4
    }

    fn up(&self) -> f32 {
        self.facing([0.0, 0.0, 1.0])
    }

    /// The color of a surface as in the vertex shader of GL JS. `shade` darkens a wall towards the ground.
    fn surface(&self, base: [u8; 3], facing: f32, shade: f32, shadow: f32) -> [f32; 3] {
        let base = base.map(|v| f32::from(v) / 255.0);
        let [ambient, direct] = self.shares(base, facing);
        let sun = 1.0 - shadow * self.shadow_intensity;
        std::array::from_fn(|c| ((base[c] + 0.03) * (ambient[c] + direct[c] * sun) * shade).clamp(self.darkest(c), 1.0))
    }

    /// Ambient light and sunlight on a surface with a color in `[0, 1]`.
    fn shares(&self, base: [f32; 3], facing: f32) -> [[f32; 3]; 2] {
        let luminance = 0.2126 * base[0] + 0.7152 * base[1] + 0.0722 * base[2];
        let low = 1.0 - self.intensity;
        let direct = ((1.0 - luminance + self.intensity).max(1.0) - low) * facing;
        [self.explicit_ambient.unwrap_or(self.color.map(|c| c * low)), self.color.map(|c| c * direct)]
    }

    fn darkest(&self, c: usize) -> f32 {
        if self.explicit_ambient.is_some() { 0.0 } else { 0.3 * (1.0 - self.color[c]) }
    }

    /// Light multiplier for ground pixels: Ground AO attenuates only ambient light while
    /// directional shadow attenuates only direct sunlight.
    #[inline]
    fn ground_factor(&self, shadow: f32, ao: f32) -> [f32; 3] {
        let sun_vis = 1.0 - shadow.clamp(0.0, 1.0) * self.shadow_intensity;
        [
            (self.ground_amb_share[0] * ao + self.ground_dir_share[0] * sun_vis).clamp(0.0, 1.0),
            (self.ground_amb_share[1] * ao + self.ground_dir_share[1] * sun_vis).clamp(0.0, 1.0),
            (self.ground_amb_share[2] * ao + self.ground_dir_share[2] * sun_vis).clamp(0.0, 1.0),
        ]
    }
}

/// Meters per physical pixel at the viewport center.
fn meters_per_pixel(ctx: &Ctx) -> f64 {
    let t = ctx.transform;
    if let Some(warp) = t.warp() {
        return warp.meters_per_pixel().unwrap_or(f64::NAN);
    }
    let lat_deg = mercator_lat(t.center[1] / t.world_size);
    let cos_lat = lat_deg.to_radians().cos().max(1e-3);
    (EARTH_CIRCUMFERENCE_M * cos_lat) / (t.world_size * t.pixel_ratio)
}

/// Tile units to coordinates of the CRS of a projected output, moved by `fill-extrusion-translate`.
fn tile_to_crs<'a>(ctx: &'a Ctx, tile: &super::RenderTile, tr: [f64; 2]) -> Option<impl Fn([f64; 2]) -> [f64; 2] + 'a> {
    let warp = ctx.transform.warp()?;
    // Where a fill draws the same point.
    let (project, ..) = ctx.tile_to_crs(tile, super::Granularity::Fill)?;
    let (to_world, size) = (ctx.tile_to_world(tile), ctx.transform.world_size);
    Some(move |p| {
        if tr == [0.; 2] {
            return project(p);
        }
        let w = to_world(p);
        warp.world_to_crs([(w[0] + tr[0]) / size, (w[1] + tr[1]) / size])
    })
}

/// Tile units to output pixels, moved by `fill-extrusion-translate`.
fn tile_to_screen<'a>(layer: &Layer, ctx: &'a Ctx, tile: &super::RenderTile) -> impl Fn([f64; 2]) -> [f64; 2] + 'a {
    let tr = ctx.translate(layer, "fill-extrusion", tile);
    let (to_world, to_crs) = (ctx.tile_to_world(tile), tile_to_crs(ctx, tile, tr));
    move |p| {
        if let (Some(warp), Some(to_crs)) = (ctx.transform.warp(), &to_crs) {
            return warp.crs_to_screen(to_crs(p));
        }
        let w = to_world(p);
        ctx.transform.world_to_screen([w[0] + tr[0], w[1] + tr[1]])
    }
}

/// The part of a tile, in tile units, with the footprints that show in `view` of output pixels.
/// `None` where the output is not affine.
fn tile_part(layer: &Layer, ctx: &Ctx, tile: &super::RenderTile, [x0, y0, x1, y1]: [f64; 4]) -> Option<[f64; 4]> {
    if ctx.transform.is_projected() {
        return None;
    }
    let to_screen = tile_to_screen(layer, ctx, tile);
    let [o, u, v] = [[0., 0.], [super::EXTENT, 0.], [0., super::EXTENT]].map(to_screen);
    let [u, v] = [u, v].map(|p| [0, 1].map(|k| (p[k] - o[k]) / super::EXTENT));
    let area = u[0] * v[1] - u[1] * v[0];
    let mut part = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    for [x, y] in [[x0, y0], [x1, y0], [x1, y1], [x0, y1]] {
        let (x, y) = (x - o[0], y - o[1]);
        let p = [(x * v[1] - y * v[0]) / area, (y * u[0] - x * u[1]) / area];
        part = [part[0].min(p[0]), part[1].min(p[1]), part[2].max(p[0]), part[3].max(p[1])];
    }
    part.iter().all(|v| v.is_finite()).then_some(part)
}

/// The whole output with `pad` pixels around it.
fn padded_view(ctx: &Ctx, pad: f64) -> [f64; 4] {
    let [w, h] = ctx.transform.pixel_size().map(|v| v as f64);
    [-pad, -pad, w + pad, h + pad]
}

/// Whether a projected output has no place for some of the points.
fn off_map(ctx: &Ctx, points: &[[f64; 2]]) -> bool {
    ctx.transform.is_projected() && points.iter().flatten().any(|v| !v.is_finite())
}

fn clockwise(ring: &[[f64; 2]]) -> bool {
    ring.iter().zip(ring.iter().cycle().skip(1)).map(|(a, b)| a[0] * b[1] - b[0] * a[1]).sum::<f64>() > 0.
}

/// Whether a footprint lies in the buffer of its tile while the tile that has all of it is drawn too.
/// The buffer cuts footprints, and a raised roof would follow the cut one.
fn repeated(tiles: &[TileFeatures], i: usize, outer: &[[f64; 2]]) -> bool {
    let beyond =
        |k: usize| i64::from(outer.iter().all(|p| p[k] > super::EXTENT)) - i64::from(outer.iter().all(|p| p[k] < 0.0));
    let (dx, dy) = (beyond(0), beyond(1));
    if dx == 0 && dy == 0 {
        return false;
    }
    has_neighbor(tiles, i, [dx, dy])
}

fn has_neighbor(tiles: &[TileFeatures], i: usize, [dx, dy]: [i64; 2]) -> bool {
    let place = |tile: &super::RenderTile| {
        let id = tile.canonical;
        (id.z, i64::from(id.x) + (i64::from(tile.wrap) << id.z), i64::from(id.y))
    };
    let (z, x, y) = place(&tiles[i].tile);
    tiles.iter().any(|tf| place(&tf.tile) == (z, x + dx, y + dy))
}

// Tile views sample the roof at the query point, including curved and
// radial profiles. A single profile is shared by the footprint's triangles.
pub(crate) struct TileRoof(perspective::Roof);
impl TileRoof {
    pub(crate) fn height(&self, p: [f64; 2]) -> f64 {
        f64::from(self.0.at(p).0)
    }
}

// Both drawing and deferred queries use the same level footprint, then
// project each clipped roof and wall with the tilt of the ground.
fn ground_and_tilt<'a>(
    ctx: &'a Ctx<'_>,
    level: Option<&'a (crate::tile::Transform, [f64; 2])>,
) -> (Option<Ctx<'a>>, Option<perspective::BuildingCamera>) {
    match level {
        Some((t, pitch)) => (Some(ctx.seen_by(t)), Some(perspective::BuildingCamera::new(t, *pitch, t.roll_deg))),
        None => (None, None),
    }
}

pub(crate) fn query(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    perspective: bool,
    index: &mut crate::FeatureIndex,
) {
    let level = ctx.transform.before_tilt();
    let (above, tilt) = ground_and_tilt(ctx, level.as_ref());
    let ctx = above.as_ref().unwrap_or(ctx);
    let tilt = tilt.as_ref();
    if ctx.transform.warp().is_some_and(|w| w.is_globe()) || tiles.is_empty() {
        return;
    }
    let m_per_px = meters_per_pixel(ctx);
    if !m_per_px.is_finite() {
        return;
    }
    let view = padded_view(ctx, 1.);
    let buildings =
        Buildings::new(layer, ctx, tiles, |tile| tile_part(layer, ctx, tile, view).filter(|_| tilt.is_none()), false);
    if perspective {
        let light = LightParams::eval(ctx.light, ctx);
        return perspective::draw(
            perspective::Output::Hits(clip, index),
            layer,
            ctx,
            tiles,
            &buildings,
            &light,
            buildings.uniform_opacity(),
            None,
            tilt,
            None,
        );
    }
    visit_roofs(layer, ctx, tiles, &buildings, clip.map(|v| v as f64), m_per_px, Some(index), |_, _, _, _| {});
}

#[expect(clippy::too_many_arguments)]
fn visit_roofs<'a>(
    layer: &Layer,
    ctx: &Ctx<'a>,
    tiles: &[TileFeatures],
    buildings: &Buildings,
    [cull_min_x, cull_min_y, cull_max_x, cull_max_y]: [f64; 4],
    m_per_px: f64,
    mut index: Option<&mut crate::FeatureIndex>,
    mut visit: impl FnMut(FeatureShape, &[[f64; 2]], &[[u32; 3]], Option<Pattern<'a>>),
) {
    let mut screen = Vec::new();
    let mut clipped = Vec::new();
    let mut placed = None;
    buildings.visit(|i, building| {
        if !building.is_area() {
            return;
        }
        let tile = &tiles[i].tile;
        if placed.as_ref().is_none_or(|&(of, _, _)| of != i) {
            // Keep the outer buffer when no neighboring tile supplies the
            // shadow casters just beyond the view.
            let sides = [[-1, 0], [1, 0], [0, -1], [0, 1]].map(|d| has_neighbor(tiles, i, d));
            placed = Some((i, tile_to_screen(layer, ctx, tile), sides));
        }
        let Some((_, to_screen, sides)) = &placed else { return };
        let (height, base) = (building.height as f32, building.base as f32);
        for footprint in building.footprints() {
            if footprint.triangles.is_empty() || repeated(tiles, i, &footprint.points[..footprint.ring_lens[0]]) {
                continue;
            }
            screen.clear();
            screen.extend(footprint.points.iter().map(|&p| to_screen(p)));
            if off_map(ctx, &screen) {
                continue;
            }
            let outer = &screen[..footprint.ring_lens[0]];
            let (mut min_x, mut min_y, mut max_x, mut max_y) =
                (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
            for &[x, y] in outer {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
            if max_x <= cull_min_x || min_x >= cull_max_x || max_y <= cull_min_y || min_y >= cull_max_y {
                continue;
            }
            let (frame, eaves, radial) =
                Raised::new(building, ctx, tile, footprint.points[0]).over(outer, ctx.transform.bearing_deg, m_per_px);
            // Flat tile roofs can extend out of view to supply shadow and AO
            // samples. A pitched copy has its own slopes, so cut it at the seam.
            let triangles = if height > eaves || index.is_some() {
                footprint.roof_triangles(&mut screen, to_screen, *sides, &mut clipped)
            } else {
                footprint.triangles.as_chunks::<3>().0
            };
            if (height > eaves && triangles.is_empty()) || off_map(ctx, &screen) {
                continue;
            }
            if let Some(hits) = &mut index {
                let roof = (height > eaves).then(|| {
                    std::sync::Arc::new(TileRoof(perspective::Roof {
                        shape: building.shape,
                        frame,
                        radial: radial.clone(),
                        eaves,
                        rise: height - eaves,
                        m_per_px,
                    }))
                });
                for tri in triangles {
                    hits.tile_roof(
                        tri.map(|i| {
                            let [x, y] = screen[i as usize];
                            [x, y, f64::from(height)]
                        }),
                        roof.clone(),
                    );
                }
            }
            let triangles = if height > eaves { triangles } else { footprint.triangles.as_chunks::<3>().0 };
            visit(
                FeatureShape {
                    faces: 0..0,
                    bbox: [min_x, min_y, max_x, max_y],
                    height,
                    base,
                    eaves,
                    opacity: building.opacity,
                    color: building.roof,
                    roof_shape: building.shape,
                    frame,
                    radial,
                },
                &screen,
                triangles,
                building.pattern.map(|image| Pattern::new(ctx, layer, tile, image)),
            );
        }
        if let Some(hits) = &mut index {
            hits.finish_feature(&tiles[i], building.feature);
        }
    });
}

/// Rows of a picture of width `w` that are drawn at a time.
fn band_rows(w: usize) -> usize {
    #[cfg(test)]
    if let Some(rows) = tests::BAND_ROWS.get() {
        return rows;
    }
    const PIXELS: usize = 1 << 20;
    (PIXELS / w).max(64)
}

/// What the bands of a picture share of a layer, which does not depend on the rows they show.
pub(crate) struct Held {
    buildings: Buildings,
    spans: perspective::Spans,
}

/// Draw a `fill-extrusion` layer with ground AO and directional shadows. Map tiles look at
/// every roof from straight above, so that separate tiles meet. Other views have a `perspective`.
/// With `shared_depth`, other layers of buildings read the depths that this one leaves.
#[expect(clippy::too_many_arguments)]
pub fn draw_fill_extrusion(
    target: &mut Target,
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    perspective: bool,
    partial: bool,
    shared_depth: bool,
    mut index: Option<&mut crate::FeatureIndex>,
    held: Option<&mut Option<Held>>,
) {
    if let Some(hits) = &mut index {
        hits.begin_layer(layer, target.clip);
    }
    let level = ctx.transform.before_tilt();
    let (above, tilt) = ground_and_tilt(ctx, level.as_ref());
    let ctx = above.as_ref().unwrap_or(ctx);
    if ctx.transform.warp().is_some_and(|w| w.is_globe()) || tiles.is_empty() {
        return;
    }
    let ground = Occlusion::ground(layer, ctx);
    let (ao_intensity, ao_radius_m) = (ground.intensity as f32, ground.radius);
    let mut light = LightParams::eval(ctx.light, ctx);
    let has_ao = ao_intensity > 0.0 && ao_radius_m > 0.0;
    // Seen from above its center, a building leans outwards, so one whose footprint is out of view never
    // shows. It can still darken the ground.
    let pad = match (perspective, light.casts_shadows() || has_ao) {
        (true, false) => Some(1.),
        (false, _) => Some(MAX_PAD_PX as f64),
        (true, true) => None,
    };
    // A level roof in plain light needs nothing but its edges.
    let outlines = pad == Some(1.) && tilt.is_none() && !ctx.transform.is_projected() && index.is_none();
    let view = pad.filter(|_| tilt.is_none()).map(|pad| padded_view(ctx, pad));
    let new = || Held {
        buildings: Buildings::new(layer, ctx, tiles, |tile| tile_part(layer, ctx, tile, view?), outlines),
        spans: perspective::Spans::default(),
    };
    let in_bands = held.is_some();
    let mut own = None;
    let Held { buildings, spans } = held.unwrap_or(&mut own).get_or_insert_with(new);
    let buildings = &*buildings;
    let opacity = buildings.uniform_opacity();
    if opacity == Some(0.) {
        if perspective
            && !partial
            && let Some(store) = ctx.shadow_strips
        {
            store.borrow_mut().remove(layer.id());
        }
        return;
    }
    // A uniform opacity scales the light once. Otherwise each ray tracks its casters' weights.
    light.shadow_intensity *= opacity.unwrap_or(1.);
    let m_per_px = meters_per_pixel(ctx);
    if !m_per_px.is_finite() {
        return;
    }
    let ao_radius_px = if has_ao { (ao_radius_m / m_per_px) as f32 } else { 0.0 };
    let ao = field::Ao { intensity: if ao_radius_px > 0.0 { ao_intensity } else { 0.0 }, radius_m: ao_radius_m };

    let [x0, y0, x1, y1] = target.clip;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let extrusions = Extrusions { layer, ctx, tiles, buildings, light: &light, opacity, m_per_px, ao, ao_radius_px };
    if perspective {
        extrusions.draw_perspective(target, tilt.as_ref(), partial, shared_depth, index, (spans, in_bands));
    } else {
        extrusions.draw_tile(target, index);
    }
}

/// A layer with its light, for both ways to draw it.
struct Extrusions<'a> {
    layer: &'a Layer,
    ctx: &'a Ctx<'a>,
    tiles: &'a [TileFeatures<'a>],
    buildings: &'a Buildings,
    light: &'a LightParams,
    /// None if it differs between the buildings.
    opacity: Option<f32>,
    m_per_px: f64,
    /// Of the ground.
    ao: field::Ao,
    /// Zero without it.
    ao_radius_px: f32,
}

impl Extrusions<'_> {
    fn draw_perspective(
        &self,
        target: &mut Target,
        tilt: Option<&perspective::BuildingCamera>,
        partial: bool,
        shared_depth: bool,
        mut index: Option<&mut crate::FeatureIndex>,
        (spans, in_bands): (&mut perspective::Spans, bool),
    ) {
        let &Self { layer, ctx, tiles, buildings, light, opacity, m_per_px, .. } = self;
        let [x0, y0, x1, y1] = target.clip;
        let casts_shadows = light.casts_shadows();
        let field = (self.ao_radius_px > 0.0 || casts_shadows).then(|| {
            // A roof or wall hides the ground nearer to the center of the view, which can be outside a partial clip.
            field::field(layer, ctx, tiles, buildings, light, &self.ao, m_per_px, partial, |height| {
                if let Some(tilt) = tilt {
                    return tilt.receivers([target.w, target.h].map(|v| v as f64));
                }
                let [l, t, r, b] = perspective::hidden_margin(ctx, target.clip, height / m_per_px).map(|v| v as f64);
                let (x, y) = ([x0 as f64 - l, x1 as f64 + r], [y0 as f64 - t, y1 as f64 + b]);
                vec![[x[0], y[0]], [x[1], y[0]], [x[1], y[1]], [x[0], y[1]]]
            })
        });
        let field = field.flatten();
        // Without a shadow, only the ground needs the field.
        let seen = field.as_ref().filter(|_| casts_shadows).map(|(f, g)| (f, g));
        // Opaque buildings leave less ground to darken.
        let patterned = layer.paint_properties().is_set(Paint::FillExtrusionPattern);
        let opaque = opacity == Some(1.) && !patterned;
        // Each band of rows reuses the same colors and depths, so a large picture does not need them for every
        // pixel.
        let whole = target.clip;
        let rows = band_rows(target.w);
        let banded = y1 - y0 > rows;
        // A wall across tiles takes its pattern from the first building with the same edge. A taller one can reach
        // bands without that one, so find the origins for the whole picture.
        if banded && index.is_some() || patterned && (banded || in_bands) && spans.is_empty() {
            // The margin is the same on all sides.
            let all = if in_bands { [x0, x0, x1, target.h - x0] } else { whole };
            let output = match index.take() {
                Some(hits) => perspective::Output::Hits(all, hits),
                None => perspective::Output::Plan(all),
            };
            perspective::draw(output, layer, ctx, tiles, buildings, light, opacity, seen, tilt, Some(&mut *spans));
        }
        let mut surfaces = |target: &mut Target| {
            let output = perspective::Output::Frame(target, index.take());
            let spans = (banded || in_bands).then_some(&mut *spans);
            perspective::draw(output, layer, ctx, tiles, buildings, light, opacity, seen, tilt, spans);
        };
        for top in (y0..y1).step_by(rows) {
            let end = top.saturating_add(rows).min(y1);
            target.clip = [x0, top, x1, end];
            if banded && !shared_depth {
                target.depth.clear();
                target.depth.resize((end - top) * target.w, 0.);
                target.depth_top = top;
            }
            if opaque {
                surfaces(target);
            }
            if let Some((field, grid)) = &field {
                shade_ground(target, field, grid, light, tilt, opaque);
            }
            if !opaque {
                surfaces(target);
            }
        }
        target.clip = whole;
        if banded && !shared_depth {
            target.depth = Vec::new();
        }
    }

    fn draw_tile(&self, target: &mut Target, index: Option<&mut crate::FeatureIndex>) {
        let &Self { light, opacity, m_per_px, ao_radius_px, .. } = self;
        let [_, y0, _, y1] = target.clip;
        let ao_pad = (ao_radius_px.ceil() as usize).min(MAX_PAD_PX);
        let roofs = self.tile_roofs(target.clip, ao_pad, index);
        let TileRoofs { shapes, patterns, .. } = &roofs;
        if shapes.is_empty() {
            return;
        }

        let shadows = light.casts_shadows() && roofs.max_height_m > 0.0;
        let shadow_reach =
            if shadows { ((f64::from(roofs.max_height_m) / m_per_px) * light.tan_polar).ceil() as usize } else { 0 };
        // The silhouette may sample one pixel outside the clip. Its 3x3
        // shadow filter needs one more, including on the side away from the sun.
        let min_pad = ao_pad.max(if shadows { 2 } else { 0 });
        let area = TileArea::new(target.clip, ao_pad, min_pad, light.shadow_xy, shadow_reach);
        let window = area.window;
        let flat = shapes.iter().all(|s| s.height <= s.eaves + 1e-4);
        let same_paint = shapes.iter().all(|s| s.color == shapes[0].color && s.opacity == shapes[0].opacity);
        let unlit = patterns.is_empty() && flat && !shadows && ao_radius_px <= 0.0;
        if unlit && same_paint {
            return draw_plain_roofs(target, &roofs, &area, light);
        }

        let (strengths, shape_ao, emitter) = self.ground_emitters(shapes, &area);
        let sweep =
            shadows.then(|| ShadowSweep::new(area.w, area.h, light.shadow_xy, (m_per_px / light.tan_polar) as f32));
        let visible = window.width() * (window.y1 - window.y0);
        let mut buffers = RoofBuffers {
            heights: vec![-1.0; area.w * area.h],
            columns: sweep.as_ref().and_then(|s| s.columns(shapes, roofs.any_elevated, opacity.is_none())),
            emitter,
            ids: vec![0; visible],
            coverage: vec![0; visible],
        };
        // Without shadows and patterns, the color of a sloped roof only depends on its normal.
        let colored = !flat && !shadows && patterns.is_empty() && same_paint;
        let mut normal_buf = if flat || colored { Vec::new() } else { vec![[0.0f32, 0.0, 1.0]; visible] };
        // Transparent where no roof covers the center of the pixel.
        let mut color_buf = if colored { vec![[0u8; 4]; visible] } else { Vec::new() };
        let paints: Vec<RoofPaint> = if same_paint {
            vec![RoofPaint::new(light, shapes[0].color, shapes[0].opacity)]
        } else {
            shapes.iter().map(|s| RoofPaint::new(light, s.color, s.opacity)).collect()
        };
        let mut slopes = if colored {
            Slopes::Colors { buf: &mut color_buf, light, paint: &paints[0], last: ([f32::NAN; 3], [0; 4]) }
        } else {
            Slopes::Normals(&mut normal_buf)
        };

        // 1. Rasterize roofs into the 2.5D height buffer (higher elevation wins; ties follow style order).
        #[cfg(simd)]
        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
            rasterize_roofs(simd, &roofs, &area, m_per_px, &shape_ao, &mut buffers, &mut slopes);
        });
        #[cfg(not(simd))]
        rasterize_roofs(&roofs, &area, m_per_px, &shape_ao, &mut buffers, &mut slopes);

        // 2. Release the roof geometry before computing ground ambient occlusion.
        // Solve AO directly into `window` (relative to `ao_window`) before allocating shadow buffers.
        let TileRoofs { shapes, faces, patterns, .. } = roofs;
        drop((shapes, faces, shape_ao));
        let RoofBuffers { heights, columns, emitter, ids, coverage } = buffers;
        let ao_buf = if strengths.peak > 0.0 {
            let around = area.ao_window;
            let local = RoofWindow {
                x0: window.x0 - around.x0,
                y0: window.y0 - around.y0,
                x1: window.x1 - around.x0,
                y1: window.y1 - around.y0,
            };
            compute_ground_ao_emitter(emitter, around.width(), around.y1 - around.y0, ao_radius_px, local, strengths)
        } else {
            drop(emitter);
            Vec::new()
        };

        // 3. Grounded geometry needs only a running horizon. Elevated geometry can leave gaps.
        let shadow_buf = if let Some(sweep) = sweep {
            let raw = sweep.shadows(&heights, columns.as_ref());
            drop(columns);
            // A partially covered pixel can sample a direct neighbor. The
            // smoothing kernel can still read the original shadow beyond it.
            smooth_shadows_depth_aware(raw, &heights, area.w, area.h, [window.x0, window.y0, window.x1, window.y1])
        } else {
            Vec::new()
        };
        // Stage 4 only checks whether a pixel center hit a roof (`coverage & 0x10 != 0`).
        drop(heights);

        // 4. Composite ground shadows/AO and shaded roofs once onto target.px inside `target.clip`.
        if unlit {
            for (y, (masks, ids)) in (y0..y1).zip(coverage.chunks_exact(area.w).zip(ids.chunks_exact(area.w))) {
                blend_roofs(target, y, masks, (!same_paint).then_some(ids), &paints);
            }
            return;
        }
        #[cfg(simd)]
        if patterns.is_empty() {
            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => composite_rows(
                simd,
                target,
                light,
                &paints,
                same_paint,
                &coverage,
                &ids,
                &normal_buf,
                &color_buf,
                &shadow_buf,
                &ao_buf,
                area.w,
                area.pad_l,
                area.pad_t,
                window,
                flat,
            ));
            return;
        }
        composite_rows_scalar(
            target,
            light,
            &paints,
            same_paint,
            &coverage,
            &ids,
            &normal_buf,
            &color_buf,
            &shadow_buf,
            &ao_buf,
            area.w,
            area.pad_l,
            area.pad_t,
            window,
            flat,
            &patterns,
        );
    }

    fn tile_roofs(&self, clip: [usize; 4], ao_pad: usize, index: Option<&mut crate::FeatureIndex>) -> TileRoofs<'_> {
        let pad = if self.light.casts_shadows() { MAX_PAD_PX } else { ao_pad.max(1) } as f64;
        let [x0, y0, x1, y1] = clip.map(|v| v as f64);
        let mut roofs = TileRoofs::default();
        visit_roofs(
            self.layer,
            self.ctx,
            self.tiles,
            self.buildings,
            [x0 - pad, y0 - pad, x1 + pad, y1 + pad],
            self.m_per_px,
            index,
            |mut shape, screen, triangles, texture| {
                roofs.any_elevated |= shape.base > 0.01 && shape.height > shape.base;
                roofs.max_height_m = roofs.max_height_m.max(shape.height);
                let start = roofs.faces.len();
                append_faces(&mut roofs.faces, screen, triangles);
                shape.faces = start..roofs.faces.len();
                roofs.patterns.extend(texture);
                roofs.shapes.push(shape);
            },
        );
        roofs
    }

    /// How strongly the shapes darken the ground around them, all together and each, and the buffer for that.
    /// It packs the strengths into a 1-byte sorted palette (4x smaller memory & cache footprint)
    /// whenever <= 255 distinct positive strengths occur.
    fn ground_emitters(&self, shapes: &[FeatureShape], area: &TileArea) -> (AoStrengths, Vec<f32>, AoEmitter) {
        let mut strengths = AoStrengths::default();
        if self.ao_radius_px <= 0.0 {
            return (strengths, Vec::new(), AoEmitter::Empty);
        }
        let mut shape_ao = Vec::with_capacity(shapes.len());
        let mut palette: Vec<f32> = Vec::new();
        let r = self.ao.radius_m as f32;
        for shape in shapes {
            let s = if area.meets(shape.bbox) {
                let lifted = 1.0 - (shape.base / r).clamp(0.0, 1.0);
                let wall_ratio = ((shape.height - shape.base) / r).clamp(0.0, 1.0);
                self.ao.intensity * shape.opacity * lifted * lifted.sqrt() * wall_ratio
            } else {
                0.0
            };
            shape_ao.push(s);
            if s > 0.0 {
                strengths.include(s);
                if palette.len() <= 255 && !palette.contains(&s) {
                    palette.push(s);
                }
            }
        }
        let (w, h) = (area.ao_window.width(), area.ao_window.y1 - area.ao_window.y0);
        let emitter = if strengths.peak <= 0.0 {
            AoEmitter::Empty
        } else if palette.len() <= 255 {
            palette.sort_by(f32::total_cmp);
            let weak_rows = if strengths.mixed { vec![(usize::MAX, 0); h] } else { Vec::new() };
            AoEmitter::Indexed { buf: vec![0; w * h], palette, weak_rows }
        } else {
            AoEmitter::F32(vec![0.0; w * h])
        };
        (strengths, shape_ao, emitter)
    }
}

/// Darken the ground in perspective by shadows and ambient occlusion. Opaque buildings are already there.
fn shade_ground(
    target: &mut Target,
    field: &field::Field,
    grid: &field::Grid,
    light: &LightParams,
    tilt: Option<&perspective::BuildingCamera>,
    opaque: bool,
) {
    let [x0, y0, x1, y1] = target.clip;
    let shades = field::Shades::new(light);
    let step = field::Field::row_step(grid);
    let shade = |x: usize, y: usize, px: &mut [[u8; 4]]| {
        let Some(tilt) = tilt else { return field.shade_row(grid, step, &shades, x, y, px) };
        if !tilt.keeps_rows() {
            for (i, px) in px.iter_mut().enumerate() {
                let p = [(x + i) as f64 + 0.5, y as f64 + 0.5];
                if tilt.sees_ground(p) {
                    field.shade_line(grid, tilt.ground(p).0, [0; 2], &shades, std::slice::from_mut(px));
                }
            }
            return;
        }
        // A row of the output is one of the ground, farther away.
        let (from, scale) = tilt.ground([x as f64 + 0.5, y as f64 + 0.5]);
        let step = [grid.x[0], grid.y[0]].map(|v| (v * scale * 65536.).round() as i64);
        field.shade_line(grid, from, step, &shades, px);
    };
    if !target.cull && opaque {
        for y in y0..y1 {
            let row = y * target.w;
            let deep = target.depth_row(y);
            let depths = &target.depth[deep + x0..deep + x1];
            let mut i = 0;
            while i < depths.len() {
                while i < depths.len() && depths[i] > 0.0 {
                    i += 1;
                }
                let from = i;
                while i < depths.len() && depths[i] <= 0.0 {
                    i += 1;
                }
                if from < i {
                    shade(x0 + from, y, &mut target.px[row + x0 + from..row + x0 + i]);
                }
            }
        }
        return;
    }
    for y in y0..y1 {
        let row = y * target.w;
        let deep = if opaque { target.depth_row(y) } else { 0 };
        let mut x = x0;
        while x < x1 {
            let shown = |x: usize| target.visible(row + x) && !(opaque && target.depth[deep + x] > 0.0);
            let from = x;
            let show = shown(x);
            while x < x1 && shown(x) == show {
                x += 1;
            }
            if show {
                shade(from, y, &mut target.px[row + from..row + x]);
            }
        }
    }
}

/// The roofs on a tile, and those around it that can darken it.
#[derive(Default)]
struct TileRoofs<'a> {
    shapes: Vec<FeatureShape>,
    faces: Vec<RoofFace>,
    /// Each visible shape in a patterned layer has an image. Missing images
    /// were filtered out by Buildings before any roof got an owner ID.
    patterns: Vec<Pattern<'a>>,
    max_height_m: f32,
    any_elevated: bool,
}

/// The height/AO buffer of a tile. It is padded so buildings just outside the tile/clip cast AO and shadows
/// seamlessly in.
struct TileArea {
    origin: (f64, f64),
    w: usize,
    h: usize,
    pad_l: usize,
    pad_t: usize,
    /// Heights outside the view can cast shadows in, while materials, normals and subpixel masks
    /// only need the one-pixel silhouette border around the clip.
    window: RoofWindow,
    /// AO emitters only matter within the radius of `window`.
    ao_window: RoofWindow,
}

impl TileArea {
    fn new(
        [x0, y0, x1, y1]: [usize; 4],
        ao_pad: usize,
        min_pad: usize,
        shadow_xy: [f64; 2],
        shadow_reach: usize,
    ) -> Self {
        let (cw, ch) = (x1 - x0, y1 - y0);
        let [sun_x, sun_y] = shadow_xy.map(|v| -v);
        // Cap the border before adding it to window coordinates. The radius
        // itself still controls the falloff, even when it exceeds usize::MAX.
        let pad = |sun: f64| min_pad.max((sun.max(0.) * shadow_reach as f64).ceil() as usize).min(MAX_PAD_PX);
        let (pad_l, pad_r) = (pad(-sun_x), pad(sun_x));
        let (pad_t, pad_b) = (pad(-sun_y), pad(sun_y));
        let (w, h) = (cw + pad_l + pad_r, ch + pad_t + pad_b);
        let window = RoofWindow {
            x0: pad_l.saturating_sub(1),
            y0: pad_t.saturating_sub(1),
            x1: (pad_l + cw + 1).min(w),
            y1: (pad_t + ch + 1).min(h),
        };
        let ao_window = RoofWindow {
            x0: window.x0.saturating_sub(ao_pad),
            y0: window.y0.saturating_sub(ao_pad),
            x1: (window.x1 + ao_pad).min(w),
            y1: (window.y1 + ao_pad).min(h),
        };
        Self { origin: (x0 as f64 - pad_l as f64, y0 as f64 - pad_t as f64), w, h, pad_l, pad_t, window, ao_window }
    }

    /// The origin and the size.
    fn bounds(&self) -> (f64, f64, usize, usize) {
        (self.origin.0, self.origin.1, self.w, self.h)
    }

    fn meets(&self, bbox: [f64; 4]) -> bool {
        let (x, y) = self.origin;
        bbox[2] > x && bbox[0] < x + self.w as f64 && bbox[3] > y && bbox[1] < y + self.h as f64
    }
}

/// Flat roofs of one color, without shadows and occlusion. There is no padding either.
/// It does not matter which roof a pixel shows, only how much of it they cover.
fn draw_plain_roofs(target: &mut Target, roofs: &TileRoofs, area: &TileArea, light: &LightParams) {
    let w = area.w;
    let mut coverage = vec![0u16; w * area.h];
    #[cfg(simd)]
    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
        for face in &roofs.faces {
            face.pixel_rows(area.bounds(), |y, sub| {
                mark_pixel_row_simd(simd, sub, &mut coverage[y * w..(y + 1) * w]);
            });
        }
    });
    #[cfg(not(simd))]
    for face in &roofs.faces {
        face.pixel_rows(area.bounds(), |y, sub| {
            mark_pixel_row_scalar(sub, &mut coverage[y * w..(y + 1) * w]);
        });
    }
    let paint = [RoofPaint::new(light, roofs.shapes[0].color, roofs.shapes[0].opacity)];
    for (y, masks) in (target.clip[1]..target.clip[3]).zip(coverage.chunks_exact(w)) {
        blend_roofs(target, y, masks, None, &paint);
    }
}

/// What the roofs of a tile leave in each pixel, besides their `Slopes`.
struct RoofBuffers {
    /// In metres, and below zero on the ground.
    heights: Vec<f32>,
    columns: Option<ShadowColumns>,
    /// Over the `ao_window`.
    emitter: AoEmitter,
    /// Over the `window`, as is the coverage.
    ids: Vec<u32>,
    coverage: Vec<u16>,
}

#[cfg_attr(simd, inline(always))]
fn rasterize_roofs<#[cfg(simd)] S: fearless_simd::Simd>(
    #[cfg(simd)] simd: S,
    roofs: &TileRoofs,
    area: &TileArea,
    m_per_px: f64,
    shape_ao: &[f32],
    buffers: &mut RoofBuffers,
    slopes: &mut Slopes,
) {
    for (id, shape) in roofs.shapes.iter().enumerate().filter(|(_, shape)| area.meets(shape.bbox)) {
        let ao_strength = shape_ao.get(id).copied().unwrap_or(0.0);
        let ao_code = buffers.emitter.code_for(ao_strength, shape.bbox, area.origin, area.ao_window);
        rasterize_roof(
            #[cfg(simd)]
            simd,
            &roofs.shapes,
            &roofs.faces[shape.faces.clone()],
            area.window,
            area.ao_window,
            ao_strength,
            ao_code,
            m_per_px,
            area.bounds(),
            &mut buffers.heights,
            buffers.columns.as_mut(),
            &mut buffers.emitter,
            slopes,
            &mut buffers.ids,
            &mut buffers.coverage,
            id as u32,
        );
    }
}
