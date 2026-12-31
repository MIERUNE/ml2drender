//! Circle layer drawing, screen-space culling, globe tangent grids, and feature queries.

#[cfg(feature = "gpu-prototype")]
pub(super) mod gpu;
#[cfg(simd)]
use super::x4;
use super::{
    BucketFeature, Ctx, EXTENT, Layer, PaintPadHint, PaintScan, Rc, Rgba, Subset, Target, TileFeatures, Value,
    circle_paint_pad_px, color, dummy_tile, ex, num, raster, subset_in_tile,
};

/// Stroke widths below this render no circle stroke, matching GL JS.
pub(super) const MIN_STROKE_WIDTH: f32 = 0.01;

/// Screen-space disk extent, soft-edge width, and inner stroke boundary shared by CPU and GPU circles.
#[derive(Clone, Copy, Debug)]
pub(super) struct CircleDisk {
    pub(super) size: f64,
    pub(super) blur: f32,
    pub(super) edge: f32,
    pub(super) has_stroke: bool,
}

impl CircleDisk {
    #[inline]
    pub(super) fn new(radius: f32, stroke_width: f32, blur: f32, pixel_ratio: f64) -> Self {
        let total = radius + stroke_width;
        let size = f64::from(total) * pixel_ratio;
        let has_stroke = stroke_width >= MIN_STROKE_WIDTH;
        let blur = (1.0 / pixel_ratio as f32 / total).max(blur);
        let edge = if has_stroke { radius / total } else { -1.0 };
        Self { size, blur, edge, has_stroke }
    }
}

pub(super) fn query_circle(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    subset: Subset,
    index: &mut crate::FeatureIndex,
) {
    use ex::style::Paint;
    let dpr = ctx.transform.pixel_ratio;
    let sort_tiles =
        tiles.len() > 1 && !layer.layout(crate::expression::style::Layout::CircleSortKey).is_feature_constant();
    let const_size = (layer.paint(Paint::CircleRadius).is_feature_constant()
        && layer.paint(Paint::CircleStrokeWidth).is_feature_constant())
    .then(|| {
        let dummy = dummy_tile();
        let r = num(&ctx.eval(layer.paint(Paint::CircleRadius), None, &dummy, ctx.transform.zoom)) as f32;
        let sw = num(&ctx.eval(layer.paint(Paint::CircleStrokeWidth), None, &dummy, ctx.transform.zoom)) as f32;
        (r, sw)
    });
    let const_pad = const_size.and_then(|(r, sw)| circle_paint_pad_px(r as f64, sw as f64, dpr));
    let mut index_feature =
        |tf: &TileFeatures, to_world: &dyn Fn([f64; 2]) -> [f64; 2], tr: [f64; 2], f: &BucketFeature, size: f64| {
            for pt in tf.points_in_tile(f.index) {
                let w = to_world(pt);
                let Some(c) = ctx.transform.on_map(w) else {
                    continue;
                };
                let c = if tr == [0.0; 2] { c } else { ctx.transform.world_to_screen([w[0] + tr[0], w[1] + tr[1]]) };
                if !c[0].is_finite() {
                    continue;
                }
                index.circle(c, size);
            }
            index.finish_feature(tf, f);
        };
    let mut batches = Vec::new();
    for tf in tiles {
        let subset = subset_in_tile(subset, tf.tile);
        if subset.is_some_and(<[_]>::is_empty) {
            continue;
        }
        let tr = ctx.translate(layer, "circle", &tf.tile);
        let features = if let Some(subset) = subset {
            subset.iter().filter_map(|&(_, i)| ctx.prepare_bucket_feature(layer, tf, i)).collect()
        } else {
            let raw_bounds = match const_pad.map(|pad| circle_raw_clip(ctx, tf, tr, clip, pad)) {
                Some(RawTileClip::Empty) => continue,
                Some(RawTileClip::Bounds(b)) => Some(b),
                Some(RawTileClip::All) | None => None,
            };
            ctx.bucket_features_in_bounds(layer, tf, Some("circle-sort-key"), raw_bounds)
        };
        if features.is_empty() {
            continue;
        }
        let to_world = ctx.tile_to_world(&tf.tile);
        let size_of = |f: &BucketFeature| match const_size {
            Some((r, sw)) => (r + sw) as f64 * dpr,
            None => {
                let r = num(&ctx.paint(layer, Paint::CircleRadius, Some(f), &tf.tile)) as f32;
                let sw = num(&ctx.paint(layer, Paint::CircleStrokeWidth, Some(f), &tf.tile)) as f32;
                (r + sw) as f64 * dpr
            }
        };
        if sort_tiles {
            let sizes: Vec<f64> = features.iter().map(size_of).collect();
            batches.push((tf, to_world, tr, features, sizes));
        } else {
            for f in &features {
                index_feature(tf, &to_world, tr, f, size_of(f));
            }
        }
    }
    let mut runs = Vec::new();
    for (tf, to_world, tr, features, sizes) in &batches {
        let mut offset = 0;
        for run in features.chunk_by(|a, b| a.sort_key == b.sort_key) {
            let end = offset + run.len();
            runs.push((*tf, to_world, *tr, run, &sizes[offset..end]));
            offset = end;
        }
    }
    crate::sort_cold_by(&mut runs, |(_, _, _, a, _), (_, _, _, b, _)| {
        a[0].sort_key.partial_cmp(&b[0].sort_key).unwrap_or(std::cmp::Ordering::Equal)
    });
    for (tf, to_world, tr, run, sizes) in runs {
        for (f, &size) in run.iter().zip(sizes) {
            index_feature(tf, to_world, tr, f, size);
        }
    }
}

// A map-aligned circle on a globe uses the same subdivided tangent plane
// for rasterization and picking. Omit any quad crossing the horizon.
const CIRCLE_STEPS: usize = 4;
pub(crate) type CircleGrid = [[Option<[f64; 2]>; CIRCLE_STEPS + 1]; CIRCLE_STEPS + 1];

pub(crate) fn circle_triangles(grid: &CircleGrid) -> impl Iterator<Item = ([[f64; 2]; 3], [[f32; 2]; 3])> {
    let coord = |i| -1. + 2. * i as f32 / CIRCLE_STEPS as f32;
    (0..CIRCLE_STEPS).flat_map(move |y| {
        (0..CIRCLE_STEPS)
            .filter_map(move |x| {
                let (a, b, c, d) = (grid[y][x]?, grid[y][x + 1]?, grid[y + 1][x + 1]?, grid[y + 1][x]?);
                let (u, v, s, t) = (coord(x), coord(y), coord(x + 1), coord(y + 1));
                Some([([a, b, c], [[u, v], [s, v], [s, t]]), ([a, c, d], [[u, v], [s, t], [u, t]])])
            })
            .flatten()
    })
}

/// Result of mapping a padded screen clip rectangle into raw MVT tile coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RawTileClip {
    /// Entire tile is inside the padded clip (or bounds cannot be narrowed safely): skip per-feature checks.
    All,
    /// Padded clip misses the tile's owned `[0, EXTENT)^2` interior completely.
    Empty,
    /// Conservative inclusive bounds `[min_x, min_y, max_x, max_y]` in raw MVT coordinates.
    Bounds([i32; 4]),
}

/// Conservatively map `clip` (expanded by `pad_px` physical pixels on all sides) into raw MVT
/// integer coordinates for a flat Mercator tile translated by `tr` world pixels.
fn circle_raw_clip(ctx: &Ctx, tf: &TileFeatures, tr: [f64; 2], clip: [usize; 4], pad_px: f64) -> RawTileClip {
    if ctx.transform.is_projected() || tf.layer.extent == 0 || !pad_px.is_finite() || pad_px < 0.0 {
        return RawTileClip::All;
    }
    let scale = EXTENT / tf.layer.extent as f64;
    let s = ctx.tile_px(&tf.tile) / EXTENT;
    if !(scale.is_finite() && scale > 0.0 && s.is_finite() && s > 0.0) {
        return RawTileClip::All;
    }
    let o = ctx.tile_origin(&tf.tile);
    let [x0, y0, x1, y1] = clip.map(|v| v as f64);
    let pad = pad_px;
    let corners = [[x0 - pad, y0 - pad], [x1 + pad, y0 - pad], [x1 + pad, y1 + pad], [x0 - pad, y1 + pad]];
    let (mut min_x, mut min_y, mut max_x, mut max_y) =
        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for sc in corners {
        let w = ctx.transform.screen_to_world(sc);
        let tx = (w[0] - tr[0] - o[0]) / s;
        let ty = (w[1] - tr[1] - o[1]) / s;
        if !(tx.is_finite() && ty.is_finite()) {
            return RawTileClip::All;
        }
        min_x = min_x.min(tx);
        min_y = min_y.min(ty);
        max_x = max_x.max(tx);
        max_y = max_y.max(ty);
    }
    if max_x < 0.0 || min_x >= EXTENT || max_y < 0.0 || min_y >= EXTENT {
        return RawTileClip::Empty;
    }
    if min_x <= 0.0 && max_x >= EXTENT && min_y <= 0.0 && max_y >= EXTENT {
        return RawTileClip::All;
    }
    let tx0 = min_x.max(0.0);
    let ty0 = min_y.max(0.0);
    let tx1 = max_x.min(EXTENT);
    let ty1 = max_y.min(EXTENT);
    let rx0 = ((tx0 - 1.0) / scale).floor();
    let ry0 = ((ty0 - 1.0) / scale).floor();
    let rx1 = ((tx1 + 1.0) / scale).ceil();
    let ry1 = ((ty1 + 1.0) / scale).ceil();
    if [rx0, ry0, rx1, ry1].iter().all(|&v| v.is_finite() && v >= i32::MIN as f64 && v <= i32::MAX as f64) {
        RawTileClip::Bounds([rx0 as i32, ry0 as i32, rx1 as i32, ry1 as i32])
    } else {
        RawTileClip::All
    }
}

#[derive(Clone, Copy)]
struct CirclePaint {
    radius: f32,
    blur: f32,
    stroke_width: f32,
    fill: Rgba,
    stroke: Rgba,
}

pub fn draw_circle(
    target: &mut Target,
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    mut index: Option<&mut crate::FeatureIndex>,
    pad_hint: Option<PaintPadHint<'_>>,
    #[cfg(feature = "scene-capture")] mut scene: Option<&mut crate::Scene>,
) {
    if let Some(index) = &mut index {
        index.begin_layer(layer, target.clip);
    }
    let dpr = ctx.transform.pixel_ratio;
    let clip = target.clip;
    #[cfg(feature = "scene-capture")]
    let capturing = scene.is_some();
    let globe_warp = ctx.transform.warp().filter(|w| w.is_globe());
    let pitch_with_map = globe_warp.is_some()
        && ctx.paint(layer, crate::expression::style::Paint::CirclePitchAlignment, None, &dummy_tile()).as_str()
            == Some("map");
    let scale_with_map = globe_warp.is_some()
        && ctx.paint(layer, crate::expression::style::Paint::CirclePitchScale, None, &dummy_tile()).as_str()
            != Some("viewport");
    let draw_feature = |tf: &TileFeatures,
                        to_world: &dyn Fn([f64; 2]) -> [f64; 2],
                        tr: [f64; 2],
                        f: &BucketFeature,
                        p: CirclePaint| {
        let CirclePaint { radius, blur, stroke_width, fill, stroke } = p;
        let disk = CircleDisk::new(radius, stroke_width, blur, dpr);
        let base_size = disk.size;
        let aa_blur = -disk.blur;
        // The color where `opacity_t` is 1 and `color_t` 0 (see `shade`), with its visibility.
        let interior: Rgba = std::array::from_fn(|k| 1.0 * (fill[k] + (stroke[k] - fill[k]) * 0.0));
        let interior = interior.iter().any(|&x| x >= 0.5 / 255.0).then_some(interior);
        let opaque_interior = interior.and_then(raster::opaque_pixel);
        let has_stroke = disk.has_stroke;
        let edge = disk.edge;
        let core_norm = if has_stroke { edge + aa_blur } else { 1.0 + aa_blur };
        let core_r = if aa_blur.is_finite() && aa_blur < 0.0 && core_norm > 0.0 && (!has_stroke || edge.is_finite()) {
            (core_norm as f64 - 1e-5).max(0.0)
        } else {
            0.0
        };
        let core_r2 = core_r * core_r;
        #[cfg(simd)]
        let circle4 = x4::Circle::new(fill, stroke, radius, stroke_width, aa_blur, interior);
        for pt in tf.points_in_tile(f.index) {
            let w = to_world(pt);
            let Some(c) = ctx.transform.on_map(w) else {
                continue;
            };
            let shifted = [w[0] + tr[0], w[1] + tr[1]];
            let c = if tr == [0.0; 2] { c } else { ctx.transform.world_to_screen(shifted) };
            if !c[0].is_finite() {
                continue;
            }
            let mut shade = |e: &[f32; 2]| {
                let len2 = e[0] * e[0] + e[1] * e[1];
                // Outside the unit circle `opacity_t` is 0 (`aa_blur` < 0), so nothing is drawn.
                if len2 >= 1.0 {
                    return None;
                }
                let len = len2.sqrt();
                // `smoothstep(0, aa_blur, x)` is 1 for x <= aa_blur < 0: x / aa_blur >= 1.
                if !has_stroke && aa_blur.is_finite() && len - 1.0 <= aa_blur {
                    return interior;
                }
                let opacity_t = raster::smoothstep(0.0, aa_blur, len - 1.0);
                let color_t = if !has_stroke { 0.0 } else { raster::smoothstep(aa_blur, 0.0, len - edge) };
                let c: Rgba = std::array::from_fn(|k| opacity_t * (fill[k] + (stroke[k] - fill[k]) * color_t));
                (c.iter().any(|&x| x >= 0.5 / 255.0)).then_some(c)
            };
            if let Some(warp) = globe_warp
                && pitch_with_map
            {
                // `circle-pitch-alignment: map` on a globe: subdivide `[-1, 1]^2` onto the
                // sphere's surface tangent frame (`granularitySettingsGlobe.circle = 3`).
                let m = [shifted[0] / ctx.transform.world_size, shifted[1] / ctx.transform.world_size];
                let persp = warp.globe_perspective_scale(m);
                let mut angle_scale = (radius + stroke_width) as f64 / warp.globe_radius_px().max(1e-6);
                if !scale_with_map {
                    angle_scale /= persp;
                }
                const N: usize = CIRCLE_STEPS;
                let mut grid = [[None; N + 1]; N + 1];
                for gy in 0..=N {
                    let ey = -1.0 + 2.0 * gy as f64 / N as f64;
                    for gx in 0..=N {
                        let ex = -1.0 + 2.0 * gx as f64 / N as f64;
                        grid[gy][gx] = warp.globe_rotate_to_screen(m, ex * angle_scale, ey * angle_scale);
                    }
                }
                for (p, uv) in circle_triangles(&grid) {
                    raster::triangle(target, None, p, uv, &mut shade);
                }
                if let Some(index) = &mut index {
                    index.globe_circle(c, grid);
                }
                continue;
            }
            let size = match globe_warp {
                Some(warp) if scale_with_map => {
                    let m = [shifted[0] / ctx.transform.world_size, shifted[1] / ctx.transform.world_size];
                    base_size * warp.globe_perspective_scale(m)
                }
                _ => base_size,
            };
            if let Some(index) = &mut index {
                index.circle(c, size);
            }
            #[cfg(feature = "scene-capture")]
            if let Some(scene) = scene.as_deref_mut() {
                scene.push_circle(
                    c,
                    f64::from(radius) * dpr,
                    crate::scene::rgba8(fill),
                    crate::scene::rgba8(stroke),
                    f64::from(stroke_width) * dpr,
                );
            }
            if !(size > 0.0 && size.is_finite()) {
                continue;
            }
            // Analytic chord + solid core strip rasterizer: skips the 21.5% outside-circle square
            // corners, fills the alpha==1 core with a single run (`replace_run`/`blend_run`), and
            // shades only the narrow AA fringes. Keep 4-wide SIMD for large heavily-blurred circles
            // where most of the disk is fringe.
            #[cfg(simd)]
            let use_strips = core_r >= 0.45 || size <= 6.0;
            #[cfg(not(simd))]
            let use_strips = true;
            if use_strips {
                let clip = target.clip;
                let y0 = ((c[1] - size - 0.5).ceil() as i64).max(clip[1] as i64);
                let y1 = ((c[1] + size - 0.5).floor() as i64 + 1).min(clip[3] as i64);
                if y0 >= y1 {
                    continue;
                }
                let inv_size = 1.0 / size;
                let w = target.w;
                let shade_range = |target: &mut Target, row_base: usize, xs: std::ops::Range<usize>, ey2: f32| {
                    for x in xs {
                        let i = row_base + x;
                        if !target.visible(i) {
                            continue;
                        }
                        let ex = ((x as f64 + 0.5 - c[0]) * inv_size) as f32;
                        let len2 = ex * ex + ey2;
                        if len2 >= 1.0 {
                            continue;
                        }
                        let len = len2.sqrt();
                        let col = if !has_stroke && aa_blur.is_finite() && len - 1.0 <= aa_blur {
                            interior
                        } else {
                            let opacity_t = raster::smoothstep(0.0, aa_blur, len - 1.0);
                            let color_t = if !has_stroke { 0.0 } else { raster::smoothstep(aa_blur, 0.0, len - edge) };
                            let col: Rgba =
                                std::array::from_fn(|k| opacity_t * (fill[k] + (stroke[k] - fill[k]) * color_t));
                            col.iter().any(|&v| v >= 0.5 / 255.0).then_some(col)
                        };
                        if let Some(col) = col {
                            target.blend(i, col);
                        }
                    }
                };
                for y in y0..y1 {
                    let ey = ((y as f64 + 0.5 - c[1]) * inv_size) as f32;
                    let ey2 = ey * ey;
                    if ey2 >= 1.0 {
                        continue;
                    }
                    let half_outer = (1.0 - ey2 as f64).sqrt() * size + 1e-4;
                    let ox0 = ((c[0] - half_outer - 0.5).ceil() as i64).clamp(clip[0] as i64, clip[2] as i64) as usize;
                    let ox1 = ((c[0] + half_outer - 0.5).floor() as i64 + 1).clamp(ox0 as i64, clip[2] as i64) as usize;
                    if ox0 >= ox1 {
                        continue;
                    }
                    let yu = y as usize;
                    let row_base = yu * w;
                    let ey_f64 = ey as f64;
                    if core_r > 0.0 && ey_f64.abs() < core_r {
                        let half_core = (core_r2 - ey_f64 * ey_f64).sqrt() * size;
                        let ix0 = ((c[0] - half_core - 0.5).ceil() as i64).clamp(ox0 as i64, ox1 as i64) as usize;
                        let ix1 = ((c[0] + half_core - 0.5).floor() as i64 + 1).clamp(ix0 as i64, ox1 as i64) as usize;
                        shade_range(target, row_base, ox0..ix0, ey2);
                        if ix0 < ix1 {
                            if let Some(px) = opaque_interior {
                                target.replace_run(row_base + ix0..row_base + ix1, px);
                            } else if let Some(ic) = interior {
                                target.blend_run(None, yu, ix0..ix1, ic, 1);
                            }
                        }
                        shade_range(target, row_base, ix1..ox1, ey2);
                    } else {
                        shade_range(target, row_base, ox0..ox1, ey2);
                    }
                }
                continue;
            }
            let q = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
            let pos = q.map(|e| [c[0] + e[0] * size, c[1] + e[1] * size]);
            let v = q.map(|e| [e[0] as f32, e[1] as f32]);
            #[cfg(simd)]
            {
                let mut shade4 = |e: &[crate::render::v128::v128; 2], k: &x4::K| circle4.shade(e, k);
                x4::triangle(target, None, [pos[0], pos[1], pos[2]], [v[0], v[1], v[2]], &mut shade, &mut shade4);
                x4::triangle(target, None, [pos[0], pos[2], pos[3]], [v[0], v[2], v[3]], &mut shade, &mut shade4);
            }
            #[cfg(not(simd))]
            {
                raster::triangle(target, None, [pos[0], pos[1], pos[2]], [v[0], v[1], v[2]], &mut shade);
                raster::triangle(target, None, [pos[0], pos[2], pos[3]], [v[0], v[2], v[3]], &mut shade);
            }
        }
        if let Some(index) = &mut index {
            index.finish_feature(tf, f);
        }
    };
    visit_circles(
        layer,
        ctx,
        tiles,
        clip,
        pad_hint,
        #[cfg(feature = "scene-capture")]
        capturing,
        draw_feature,
    );
}

/// Circles that sort across tiles or are seen in a rotated view, all in one buffer. One instance per point. The screen-space disk, premultiplied colors and inner edge
/// match the flat-view branch of draw_circle. Queries keep the original f64 positions.
#[cfg(feature = "gpu-prototype")]
pub(crate) fn gpu_circles(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    mut index: Option<&mut crate::FeatureIndex>,
) -> Vec<[u32; 7]> {
    if let Some(index) = &mut index {
        index.begin_layer(layer, clip);
    }
    let dpr = ctx.transform.pixel_ratio;
    let pack = |c: [f32; 4]| u32::from_le_bytes(c.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8));
    let mut rows = Vec::new();
    visit_circles(
        layer,
        ctx,
        tiles,
        clip,
        None,
        #[cfg(feature = "scene-capture")]
        false,
        |tf, to_world, tr, f, p| {
            let CircleDisk { size, blur, edge, .. } = CircleDisk::new(p.radius, p.stroke_width, p.blur, dpr);
            let fill = pack(p.fill);
            let stroke = pack(p.stroke);
            for pt in tf.points_in_tile(f.index) {
                let w = to_world(pt);
                let [x, y] = ctx.transform.world_to_screen([w[0] + tr[0], w[1] + tr[1]]);
                if !x.is_finite() || !y.is_finite() {
                    continue;
                }
                if let Some(index) = &mut index {
                    index.circle([x, y], size);
                }
                if size > 0.
                    && size.is_finite()
                    && x + size > clip[0] as f64
                    && y + size > clip[1] as f64
                    && x - size < (clip[2] as f64)
                    && y - size < (clip[3] as f64)
                {
                    rows.push([
                        (x as f32).to_bits(),
                        (y as f32).to_bits(),
                        (size as f32).to_bits(),
                        blur.to_bits(),
                        fill,
                        stroke,
                        edge.to_bits(),
                    ]);
                }
            }
            if let Some(index) = &mut index {
                index.finish_feature(tf, f);
            }
        },
    );
    rows
}

// Keep paint evaluation, culling and the cross-tile sort identical for both renderers.
fn visit_circles(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    mut pad_hint: Option<PaintPadHint<'_>>,
    #[cfg(feature = "scene-capture")] capturing: bool,
    mut draw_feature: impl FnMut(&TileFeatures, &dyn Fn([f64; 2]) -> [f64; 2], [f64; 2], &BucketFeature, CirclePaint),
) {
    use ex::style::Paint;
    const KEYS: [Paint; 7] = [
        Paint::CircleRadius,
        Paint::CircleBlur,
        Paint::CircleStrokeWidth,
        Paint::CircleColor,
        Paint::CircleOpacity,
        Paint::CircleStrokeColor,
        Paint::CircleStrokeOpacity,
    ];
    let paint_from = |row: &[Value]| CirclePaint {
        radius: num(&row[0]) as f32,
        blur: num(&row[1]) as f32,
        stroke_width: num(&row[2]) as f32,
        fill: color(&row[3], num(&row[4])),
        stroke: color(&row[5], num(&row[6])),
    };
    let dpr = ctx.transform.pixel_ratio;
    let sort_tiles =
        tiles.len() > 1 && !layer.layout(crate::expression::style::Layout::CircleSortKey).is_feature_constant();
    let transitioning = ctx.has_paint_transition(layer.index);
    let shared_paint = !transitioning && KEYS.iter().all(|&k| layer.paint(k).is_feature_constant());
    let shared = shared_paint.then(|| {
        let dummy = dummy_tile();
        let row = KEYS.map(|k| ctx.eval(layer.paint(k), None, &dummy, ctx.transform.zoom));
        paint_from(&row)
    });
    let const_circle_size = (!transitioning
        && !ctx.transform.is_projected()
        && layer.paint(Paint::CircleRadius).is_feature_constant()
        && layer.paint(Paint::CircleStrokeWidth).is_feature_constant())
    .then(|| {
        let (radius, stroke_width) = match shared {
            Some(p) => (p.radius as f64, p.stroke_width as f64),
            None => {
                let dummy = dummy_tile();
                (
                    num(&ctx.eval(layer.paint(Paint::CircleRadius), None, &dummy, ctx.transform.zoom)),
                    num(&ctx.eval(layer.paint(Paint::CircleStrokeWidth), None, &dummy, ctx.transform.zoom)),
                )
            }
        };
        circle_paint_pad_px(radius, stroke_width, dpr)
    })
    .flatten();
    #[cfg(feature = "scene-capture")]
    let const_circle_size = if capturing { None } else { const_circle_size };
    if let Some(PaintPadHint::Observe(max_pad)) = &mut pad_hint {
        if transitioning || ctx.transform.is_projected() {
            **max_pad = f64::INFINITY;
        } else if let Some(pad) = const_circle_size {
            **max_pad = max_pad.max(pad);
        }
    }
    let clip_pad_px = const_circle_size.or_else(|| match &pad_hint {
        Some(PaintPadHint::Clip(pad)) if !transitioning && !ctx.transform.is_projected() && pad.is_finite() => {
            Some(*pad)
        }
        _ => None,
    });
    #[cfg(feature = "scene-capture")]
    let clip_pad_px = if capturing { None } else { clip_pad_px };
    let names = ctx.images.names();
    let lookup = |name: &str| names.contains(name);
    let env = ctx.eval_environment(ctx.transform.zoom).with_image_lookup(&lookup);
    let mut scan = None;
    let observe_per_feature = matches!(pad_hint, Some(PaintPadHint::Observe(_))) && const_circle_size.is_none();
    let mut batches = Vec::new();
    for tf in tiles {
        let tr = ctx.translate(layer, "circle", &tf.tile);
        let raw_bounds = match clip_pad_px.map(|pad| circle_raw_clip(ctx, tf, tr, clip, pad)) {
            Some(RawTileClip::Empty) => continue,
            Some(RawTileClip::Bounds(b)) => Some(b),
            Some(RawTileClip::All) | None => None,
        };
        let features = ctx.bucket_features_in_bounds(layer, tf, Some("circle-sort-key"), raw_bounds);
        if features.is_empty() {
            continue;
        }
        let to_world = ctx.tile_to_world(&tf.tile);
        if !transitioning && shared.is_none() && scan.is_none() {
            let plan = layer.circle_plan.get_or_init(|| Rc::new(layer.property_plan(KEYS)));
            scan = Some(PaintScan::new(ctx, layer, plan, &env));
        }
        let mut eval_paint = |scan: &mut Option<PaintScan<'_>>, f: &BucketFeature| {
            let p = if let Some(p) = shared {
                p
            } else if transitioning {
                let row = KEYS.map(|k| ctx.paint(layer, k, Some(f), &tf.tile));
                paint_from(&row)
            } else {
                let scan = scan.as_mut().expect("circle scan initialized");
                paint_from(scan.evaluate(f))
            };
            if observe_per_feature && let Some(PaintPadHint::Observe(max_pad)) = &mut pad_hint {
                match circle_paint_pad_px(f64::from(p.radius), f64::from(p.stroke_width), dpr) {
                    Some(pad) => **max_pad = max_pad.max(pad),
                    None => **max_pad = f64::INFINITY,
                }
            }
            p
        };
        if sort_tiles {
            let paints: Vec<CirclePaint> = features.iter().map(|f| eval_paint(&mut scan, f)).collect();
            batches.push((tf, to_world, tr, features, paints));
        } else {
            for f in &features {
                let p = eval_paint(&mut scan, f);
                draw_feature(tf, &to_world, tr, f, p);
            }
        }
    }

    // Each tile is already sorted. Stable sorting equal-key runs preserves
    // tile order on ties and keeps the paint bindings with their source tile.
    let mut runs = Vec::new();
    for (tf, to_world, tr, features, paints) in &batches {
        let mut offset = 0;
        for run in features.chunk_by(|a, b| a.sort_key == b.sort_key) {
            let end = offset + run.len();
            runs.push((*tf, to_world, *tr, run, &paints[offset..end]));
            offset = end;
        }
    }
    crate::sort_cold_by(&mut runs, |(_, _, _, a, _), (_, _, _, b, _)| {
        a[0].sort_key.partial_cmp(&b[0].sort_key).unwrap_or(std::cmp::Ordering::Equal)
    });
    for (tf, to_world, tr, run, paints) in runs {
        for (f, &p) in run.iter().zip(paints) {
            draw_feature(tf, to_world, tr, f, p);
        }
    }
}
