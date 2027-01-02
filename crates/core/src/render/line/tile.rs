//! One tile of a line layer: which ways of drawing it suits, thin strokes, and what lies off the clip.

use super::atlas::DashEntry;
use super::strip::VertexScratch;
use super::style::{LinePaint, LineStyle, MIN_OPACITY};
use super::tessellate::{MAX_OFFSET_MITER_LENGTH, P, walk_distances};
use super::warped::{WarpedTile, edge_anchored_into};
use super::{FeatureLines, LineBucket, LineGeom, TessellatedLines, bounds_i16_overlap};
use crate::expression::{Value, style::Layout};
use crate::render::line_segment::{self, DashPaint, Ground, PathPainter, ThinLayout, TileAffine};
use crate::render::raster::{Mask, Target};
use crate::render::{
    BEND_PX, BucketFeature, EXTENT, GlobeTile, PaintPadHint, PaintScan, SMOOTH_BUFFER, TileClipInv, TileFeatures,
    TileScreenQuad, color, num,
};
use crate::tile::RenderTile;

#[inline]
fn bounds_i16_in_smooth(b: [i16; 4]) -> bool {
    const LO: i16 = -(SMOOTH_BUFFER as i16);
    const HI: i16 = (EXTENT + SMOOTH_BUFFER) as i16;
    b[0] >= LO && b[1] >= LO && b[2] <= HI && b[3] <= HI
}

#[inline]
fn bounds_i16_culled(b: [i16; 4], area: [f32; 4], smooth_only: bool) -> bool {
    !bounds_i16_overlap(b, area) && (!smooth_only || bounds_i16_in_smooth(b))
}

/// Buffers reused across the features of one layer.
#[derive(Default)]
pub(super) struct LineScratch {
    pub(super) segments: line_segment::Scratch,
    pub(super) vertices: VertexScratch,
    warped: Vec<(P, P)>,
    unpacked: Vec<P>,
}

pub(super) struct LineTile<'a> {
    pub(super) tf: &'a TileFeatures<'a>,
    pub(super) clip: [usize; 4],
    /// `None` if `clip` already leaves out what other tiles cover.
    mask: Option<&'a Mask>,
    /// `line-translate`.
    pub(super) tr: P,
    pub(super) smooth: bool,
    pub(super) quad: Option<TileScreenQuad>,
    /// A tile of a globe whose thin strokes are drawn from their centre lines.
    pub(super) globe: Option<GlobeTile>,
    /// The same for a tile of a flat map under a tilted camera.
    pub(super) ground: Option<Ground>,
    pub(super) warped: Option<WarpedTile<'a>>,
    /// Flat Mercator only.
    clip_inv: Option<TileClipInv>,
    /// Thin strokes are drawn with `affine` in flat Mercator and with `warped` if `thin_warp`.
    pub(super) affine: Option<TileAffine>,
    pub(super) thin_warp: bool,
    /// The paint, dash and layout of every feature, if they all have the same.
    pub(super) shared: Option<LinePaint>,
    pub(super) dash: Option<Option<usize>>,
    pub(super) thin_layout: Option<ThinLayout>,
    /// Draws every feature of the tile.
    pub(super) painter: Option<PathPainter>,
}

impl<'a> LineTile<'a> {
    pub(super) fn new(
        style: &LineStyle<'a>,
        tf: &'a TileFeatures<'a>,
        (clip, mask): ([usize; 4], Option<&'a Mask>),
        shared: Option<LinePaint>,
        dashes: &mut Vec<DashEntry>,
    ) -> Self {
        let LineStyle { layer, ctx, .. } = *style;
        let tile = &tf.tile;
        let projected = ctx.transform.warp().filter(|w| !w.is_globe());
        let smooth = projected.is_some_and(|w| w.bounded_aspect()) && ctx.smooth_tile(tile);
        let tr = ctx.translate(layer, "line", tile);
        // Resolve the index once for a feature-independent dash (including solid lines).
        let dash = style.shared_dash(dashes, tile);
        // A tilted join can turn sharply even when the source angle is mild.
        // Keep the tessellated join shared with the GPU in that case.
        let globe = if projected.is_none() && style.can_thin && tr == [0.0, 0.0] { ctx.globe_tile(tile) } else { None };
        let to_world = ctx.tile_to_world(tile);
        let ground = if style.can_thin { Self::ground(style, tile, clip, tr, &to_world) } else { None };
        let thin_warp = globe.is_some()
            || ground.is_some()
            || style.can_thin && projected.is_some_and(|w| w.has_crs_pitch(0.)) && tr == [0.0, 0.0];
        let thin_layout =
            ((style.can_thin_flat || thin_warp) && style.shared_layout).then(|| style.thin_layout(None, tile));
        // A feature of a globe may reach past the tile's buffer. `draw_raw` then goes on with triangles.
        let painter = shared
            .zip(thin_layout)
            .filter(|_| globe.is_none() && ground.is_none())
            .filter(|_| dash == Some(None))
            .and_then(|(values, layout)| style.thin_painter(values, layout, true, tile, clip));
        let to_screen = |p| {
            let w = to_world(p);
            ctx.transform.world_to_screen([w[0] + tr[0], w[1] + tr[1]])
        };
        let quad = if smooth { ctx.tile_screen_quad(tile) } else { None };
        let clip_inv = if ctx.transform.warp().is_none() {
            TileClipInv::new(&to_screen, clip)
        } else if let Some(q) = quad {
            let overzoom = 2f64.powf((ctx.transform.zoom - tile.overscaled_z as f64).max(0.0));
            let extra = (overzoom * BEND_PX + tr[0].hypot(tr[1])) * style.dpr;
            TileClipInv::from_quad(q, clip, extra)
        } else if let Some((quad, off)) = globe.as_ref().map(|g| g.quad) {
            TileClipInv::from_quad(quad, clip, off)
        } else {
            None
        };
        Self {
            tf,
            clip,
            mask,
            tr,
            smooth,
            quad,
            globe,
            ground,
            warped: projected.map(|warp| WarpedTile::new(warp, tile)),
            clip_inv,
            affine: style.can_thin_flat.then(|| {
                let [s0, s1] = [[0.0, 0.0], [EXTENT, 0.0]].map(to_screen);
                TileAffine::new(s0, [(s1[0] - s0[0]) / EXTENT, (s1[1] - s0[1]) / EXTENT])
            }),
            thin_warp,
            shared,
            dash,
            thin_layout,
            painter,
        }
    }

    fn ground(
        style: &LineStyle,
        tile: &RenderTile,
        clip: [usize; 4],
        tr: P,
        to_world: impl Fn(P) -> P,
    ) -> Option<Ground> {
        #[cfg(test)]
        if super::strip::TRIANGLES_ONLY.get() {
            return None;
        }
        let transform = &style.ctx.transform;
        let warp = transform.warp().filter(|w| w.is_flat_ground() && w.world_range(tile).is_none())?;
        // The map goes on past the ends of Mercator in another way.
        if tile.canonical.y == 0 || tile.canonical.y + 1 >= 1 << tile.canonical.z {
            return None;
        }
        let at = |p: P| {
            let w = to_world(p);
            let p = [(w[0] + tr[0]) / transform.world_size, (w[1] + tr[1]) / transform.world_size];
            warp.globe_clip_at(p).map_or(([f64::NAN; 3], f64::NAN), |(clip, [_, ahead])| (clip, ahead))
        };
        let scale = style.ctx.tile_px(tile) * style.dpr / EXTENT;
        Ground::new(scale, style.dpr, clip, at, |p| warp.globe_clip_to_screen(p))
    }

    /// Whether a new bucket is likely to be drawn without tessellating it.
    pub(super) fn prefers_raw(&self, style: &LineStyle) -> bool {
        if self.dash == Some(None) {
            return self.thin_layout.is_some_and(|l| l.is_eligible())
                && self.shared.is_none_or(|v| {
                    self.painter.is_some()
                        || (self.globe.is_some() || self.ground.is_some())
                            && style
                                .thin_painter(v, self.thin_layout.unwrap(), true, &self.tf.tile, self.clip)
                                .is_some()
                })
                && self.shared.is_none_or(|v| self.keeps_width(v, style.dpr));
        }
        (self.affine.is_some() || (self.thin_warp && self.quad.is_some()))
            && self.thin_layout.is_some_and(|l| l.is_eligible() && l.cap != line_segment::Cap::Square)
            && self.shared.is_none_or(|v| {
                v.width * style.dpr <= 3.0
                    && style.thin_painter(v, self.thin_layout.unwrap(), false, &self.tf.tile, self.clip).is_some()
            })
    }

    /// Whether a globe lets thin strokes of this width be drawn from their centre lines.
    pub(super) fn keeps_width(&self, v: LinePaint, dpr: f64) -> bool {
        self.globe.as_ref().is_none_or(|g| g.keeps_width(v.width * 0.5 * dpr + 0.5))
    }

    /// The layout of a feature whose stroke can be drawn from its centre line if it is thin.
    pub(super) fn feature_layout(&self, style: &LineStyle, f: &BucketFeature) -> Option<ThinLayout> {
        if self.affine.is_none() && !self.thin_warp {
            return None;
        }
        Some(self.thin_layout.unwrap_or_else(|| style.thin_layout(Some(f), &self.tf.tile)))
    }

    /// Draw all features with the painter they share.
    pub(super) fn draw_shared(
        &self,
        painter: &PathPainter,
        target: &mut Target,
        dpr: f64,
        bucket: &LineBucket,
        scratch: &mut LineScratch,
    ) {
        let smooth_only = self.clip_inv.as_ref().is_some_and(TileClipInv::smooth_only);
        let area = self.shared.and_then(|v| {
            let pad = v.width * 0.5 + v.blur + v.offset.abs() * MAX_OFFSET_MITER_LENGTH;
            self.clip_inv.as_ref()?.padded(pad * dpr + 2.5)
        });
        if !smooth_only && area.is_some_and(|area| bucket.outside(area)) {
            return;
        }
        let geom = &*bucket.geom.borrow();
        let mut from = 0;
        // Raw means untessellated. BucketPaths::load has already refined curved edges.
        if self.thin_warp
            && let (Some(quad), LineGeom::Raw(raw)) = (self.quad, geom)
        {
            let fits = |&&fl: &&FeatureLines| {
                if area.is_some_and(|area| bounds_i16_culled(fl.bounds, area, smooth_only)) {
                    return true;
                }
                let paths = raw.paths(fl, &mut scratch.unpacked).map(|path| path.iter().copied());
                self.draw_quad_paths(
                    painter,
                    target,
                    |p| quad.eval(p),
                    paths,
                    fl.is_polygon(),
                    None,
                    &mut scratch.segments,
                    &mut scratch.vertices,
                )
            };
            from = raw.lines.iter().take_while(fits).count();
        }
        if smooth_only {
            for (i, fl) in geom.lines().iter().enumerate().skip(from) {
                if !area.is_some_and(|area| bounds_i16_culled(fl.bounds, area, true)) {
                    self.draw_thin(painter, target, geom, i, scratch);
                }
            }
        } else {
            for (i, fl) in geom.lines().iter().enumerate().skip(from) {
                if area.is_none_or(|area| bounds_i16_overlap(fl.bounds, area)) {
                    self.draw_thin(painter, target, geom, i, scratch);
                }
            }
        }
    }

    /// Draw features from a bucket that is not tessellated while they are all thin. Returns the first
    /// that is not.
    pub(super) fn draw_raw(
        &self,
        target: &mut Target,
        bucket: &LineBucket,
        paints: &mut FeaturePaints,
        dashes: &mut Vec<DashEntry>,
        scratch: &mut LineScratch,
    ) -> Option<usize> {
        let geom = &*bucket.geom.borrow();
        let (Some(layout), LineGeom::Raw(raw)) = (self.thin_layout, geom) else { return Some(0) };
        let style = paints.style;
        // Cache constant painter for shared paint + constant dasharray.
        let can_dash = (self.affine.is_some() || (self.thin_warp && self.quad.is_some()))
            && layout.cap != line_segment::Cap::Square;
        let shared_dash_painter = can_dash
            .then_some(())
            .and_then(|_| self.shared.zip(self.dash.flatten()))
            .filter(|&(v, _)| v.width * style.dpr <= 3.0)
            .and_then(|(v, di)| Some((style.thin_painter(v, layout, false, &self.tf.tile, self.clip)?, di)));
        for (i, &fl) in raw.lines.iter().enumerate() {
            let f = &bucket.features[fl.feature_index()];
            let Some(values) = paints.visible(fl, f) else { continue };
            let dash = self.dash.unwrap_or_else(|| style.dash(dashes, Some(f), &self.tf.tile));
            match dash {
                None => {
                    let painter = style.thin_painter(values, layout, true, &self.tf.tile, self.clip);
                    let Some(painter) = painter.filter(|_| self.keeps_width(values, style.dpr)) else {
                        return Some(i);
                    };
                    if let Some(ground) = &self.ground {
                        if ground.hides(fl.bounds, painter.reach()) {
                            continue;
                        }
                        let paths = raw.paths(fl, &mut scratch.unpacked).map(|path| path.iter().copied());
                        if !self.draw_ground_paths(&painter, target, ground, paths, fl, &mut scratch.segments) {
                            return Some(i);
                        }
                        continue;
                    }
                    if let Some(globe) = &self.globe {
                        let paths = raw.paths(fl, &mut scratch.unpacked).map(|path| path.iter().copied());
                        let LineScratch { segments, vertices, .. } = scratch;
                        if !self.draw_quad_paths(
                            &painter,
                            target,
                            |p| globe.to_screen(p),
                            paths,
                            fl.is_polygon(),
                            None,
                            segments,
                            vertices,
                        ) {
                            return Some(i);
                        }
                        continue;
                    }
                    self.draw_thin(&painter, target, geom, i, scratch);
                }
                Some(di) => {
                    if !can_dash || values.width * style.dpr > 3.0 {
                        return Some(i);
                    }
                    let texture = dashes[di].texture();
                    if texture.length <= 0.0 {
                        if self.affine.is_some() {
                            return Some(i);
                        }
                        continue;
                    }
                    let width = style.dash_width(f, &self.tf.tile, values.width);
                    let local_painter;
                    let painter = match &shared_dash_painter {
                        Some((p, _)) => p,
                        None => {
                            let Some(p) = style.thin_painter(values, layout, false, &self.tf.tile, self.clip) else {
                                return Some(i);
                            };
                            local_painter = p;
                            &local_painter
                        }
                    };
                    if let Some(affine) = self.affine {
                        match style.flat_dash(texture, width, &self.tf.tile) {
                            Some(dash) => {
                                let LineScratch { segments, unpacked, .. } = &mut *scratch;
                                for path in raw.paths(fl, unpacked) {
                                    segments.clear_pts();
                                    let mut previous = None;
                                    walk_distances(path, fl.is_polygon(), bucket.overscaling, |p, distance| {
                                        if previous.replace((p, distance)) == Some((p, distance)) {
                                            return;
                                        }
                                        let sp = affine.apply(p);
                                        if sp[0].is_finite() && sp[1].is_finite() {
                                            segments.push_dash(sp, distance);
                                        }
                                    });
                                    painter.draw_path(target, self.mask, fl.is_polygon(), segments, Some(dash));
                                }
                            }
                            None => self.draw_thin(painter, target, geom, i, scratch),
                        }
                        continue;
                    }
                    let Some(quad) = self.quad else { return Some(i) };
                    let dash = style.projected_dash(texture, width);
                    let paths = raw.paths(fl, &mut scratch.unpacked).map(|path| path.iter().copied());
                    if !self.draw_quad_paths(
                        painter,
                        target,
                        |p| quad.eval(p),
                        paths,
                        fl.is_polygon(),
                        dash,
                        &mut scratch.segments,
                        &mut scratch.vertices,
                    ) {
                        return Some(i);
                    }
                }
            }
        }
        None
    }

    /// Draw source points from either a raw bucket or a strip tessellated by a peer layer.
    /// Check the entire feature before blending so a fallback never draws a path twice.
    #[expect(clippy::too_many_arguments)]
    pub(super) fn draw_quad_paths(
        &self,
        painter: &PathPainter,
        target: &mut Target,
        to_screen: impl Fn(P) -> P,
        paths: impl Iterator<Item = impl Iterator<Item = P>> + Clone,
        is_polygon: bool,
        dash: Option<DashPaint>,
        segments: &mut line_segment::Scratch,
        vertices: &mut VertexScratch,
    ) -> bool {
        let project = |p: P| {
            let range = -SMOOTH_BUFFER..=EXTENT + SMOOTH_BUFFER;
            if !range.contains(&p[0]) || !range.contains(&p[1]) {
                return None;
            }
            let sp = to_screen(p);
            (sp[0].is_finite() && sp[1].is_finite()).then_some(sp)
        };
        // Fallback restarts the entire feature. Validate later paths before emitting the first,
        // whose points we can check as we fill scratch. A single path needs just one pass.
        if paths.clone().skip(1).flatten().any(|p| project(p).is_none()) {
            return false;
        }
        let inside = |p: P| (0.0..=EXTENT).contains(&p[0]) && (0.0..=EXTENT).contains(&p[1]);
        for path in paths {
            segments.clear_pts();
            let Some(mut dash) = dash else {
                for p in path {
                    let Some(sp) = project(p) else { return false };
                    segments.push_pt(sp);
                }
                painter.draw_path(target, self.mask, is_polygon, segments, None);
                continue;
            };
            let points = &mut vertices.points;
            points.clear();
            let mut any_crossing = false;
            for p in path {
                let Some(sp) = project(p) else { return false };
                let Some(&(prev_p, prev_s, prev_d)) = points.last() else {
                    points.push((p, sp, 0.0));
                    continue;
                };
                if prev_p == p {
                    continue;
                }
                any_crossing |= inside(prev_p) != inside(p);
                let step = ((sp[0] - prev_s[0]).powi(2) + (sp[1] - prev_s[1]).powi(2)).sqrt();
                points.push((p, sp, prev_d + step));
            }
            if points.len() < 2 {
                continue;
            }
            if any_crossing {
                edge_anchored_into(points, &[0], dash.scale, &mut vertices.along, &mut vertices.along_anchors);
                for (&(_, sp, _), &a) in points.iter().zip(&vertices.along) {
                    segments.push_dash(sp, a);
                }
                // Edge anchoring has already converted the distances to dash periods.
                dash.scale = 1.0;
            } else {
                for &(_, sp, d) in points.iter() {
                    segments.push_dash(sp, d);
                }
            }
            painter.draw_path(target, self.mask, is_polygon, segments, Some(dash));
        }
        true
    }

    /// Draw a thin solid feature under a tilted camera. `false` without drawing anything if it reaches behind the
    /// camera.
    pub(super) fn draw_ground_paths(
        &self,
        painter: &PathPainter,
        target: &mut Target,
        ground: &Ground,
        paths: impl Iterator<Item = impl Iterator<Item = P>> + Clone,
        fl: FeatureLines,
        segments: &mut line_segment::Scratch,
    ) -> bool {
        let reach = painter.reach();
        // The blur of a square cap twists between its corners.
        if painter.has_square_caps() && !fl.is_polygon()
            || !paths.clone().flatten().all(|p| ground.is_ahead(ground.at(p), reach))
        {
            return false;
        }
        for path in paths {
            segments.clear_pts();
            for p in path {
                segments.push_pt(ground.at(p));
            }
            painter.draw_ground_path(target, self.mask, ground, fl.is_polygon(), segments);
        }
        true
    }

    /// Draw a thin solid feature.
    pub(super) fn draw_thin(
        &self,
        painter: &PathPainter,
        target: &mut Target,
        geom: &LineGeom,
        i: usize,
        scratch: &mut LineScratch,
    ) {
        let LineScratch { segments, warped, unpacked, .. } = scratch;
        match (self.affine, geom) {
            (Some(affine), LineGeom::Raw(raw)) => {
                let fl = raw.lines[i];
                for path in raw.paths(fl, unpacked) {
                    painter.draw_raw_path(target, self.mask, affine, path, fl.is_polygon(), segments);
                }
            }
            (Some(affine), LineGeom::Tessellated(tess)) => {
                self.draw_thin_strip(painter, target, affine, tess, tess.lines[i], None, segments);
            }
            (None, _) => {
                if let Some(tile) = &self.warped {
                    tile.draw_feature(painter, target, self.mask, geom, i, warped, segments);
                }
            }
        }
    }

    /// Draw a thin feature in flat Mercator from its tessellation.
    #[expect(clippy::too_many_arguments)]
    pub(super) fn draw_thin_strip(
        &self,
        painter: &PathPainter,
        target: &mut Target,
        affine: TileAffine,
        tess: &TessellatedLines,
        fl: FeatureLines,
        dash: Option<DashPaint>,
        segments: &mut line_segment::Scratch,
    ) {
        let slice = tess.slice(fl);
        for range in slice.path_ranges() {
            segments.clear_pts();
            let mut previous = None;
            for i in range {
                let v = &slice.vertices[i];
                // Dashes need the strip distances, including coincident restarts.
                if dash.is_none() && !v.source_point() {
                    continue;
                }
                let key = (v.pos, dash.map(|_| slice.linesofar(i)));
                if previous == Some(key) {
                    continue;
                }
                previous = Some(key);
                let sp = affine.apply(v.pos);
                if sp[0].is_finite() && sp[1].is_finite() {
                    if let Some(distance) = key.1 {
                        segments.push_dash(sp, distance);
                    } else {
                        segments.push_pt(sp);
                    }
                }
            }
            painter.draw_path(target, self.mask, fl.is_polygon(), segments, dash);
        }
    }
}

/// Where strokes in flat Mercator can reach the clip.
pub(super) struct StrokeClip<'a> {
    dpr: f64,
    inv: Option<&'a TileClipInv>,
    /// `line-join` and its miter and round limits, if every feature has the same.
    layout: Option<(Value, f64, f64)>,
    /// The longest miter of `layout`.
    miter: Option<f64>,
    /// Lines outside this area cannot reach the clip, in tile units.
    area: Option<[f32; 4]>,
    /// Whether `area` is for the paint that every feature has, and not a hint.
    constant: bool,
}

impl<'a> StrokeClip<'a> {
    pub(super) fn new(style: &LineStyle, tile: &'a LineTile, hint: Option<&PaintPadHint>) -> Self {
        let LineStyle { layer, ctx, dpr, transitioning, .. } = *style;
        let inv = tile.clip_inv.as_ref();
        let keys = [Layout::LineJoin, Layout::LineMiterLimit, Layout::LineRoundLimit];
        let layout = (inv.is_some() && keys.iter().all(|&k| layer.layout(k).is_feature_constant())).then(|| {
            let [join, miter, round] = keys.map(|k| ctx.layout(layer, k, None, &tile.tf.tile));
            (join, num(&miter), num(&round))
        });
        let miter =
            layout.as_ref().map(
                |(join, limit, _)| {
                    if join.as_str() == Some("miter") { limit.max(2.0) } else { limit.clamp(2.0, 4.0) }
                },
            );
        let keys = super::style::STROKE_KEYS;
        let constant = miter
            .filter(|_| !transitioning && keys.iter().all(|&k| layer.paint(k).is_feature_constant()))
            .and_then(|miter| {
                let [w, g, o, b] = match tile.shared {
                    Some(p) => p.stroke(),
                    None => keys.map(|k| num(&ctx.paint(layer, k, None, &tile.tf.tile))),
                };
                if ![w, g, o, b, miter].iter().all(|v| v.is_finite()) || w < 0.0 || g < 0.0 || b < 0.0 {
                    return None;
                }
                inv?.padded((w + g + b + o.abs()) * miter * dpr + 2.5)
            });
        // A redraw of part of a retained frame knows how far its strokes reach.
        let area = constant.or_else(|| match hint {
            Some(PaintPadHint::Clip(pad)) if !transitioning && pad.is_finite() => inv?.padded(*pad),
            _ => None,
        });
        Self { dpr, inv, layout, miter, area, constant: constant.is_some() }
    }

    pub(super) fn skips_bucket(&self, bucket: &LineBucket) -> bool {
        let smooth_only = self.inv.is_some_and(TileClipInv::smooth_only);
        !smooth_only && self.area.is_some_and(|area| bucket.outside(area))
    }

    /// How far a stroke reaches in device pixels.
    fn pad(&self, v: LinePaint, miter: f64) -> f64 {
        (v.width.max(0.0) + v.gap.max(0.0) + v.blur.max(0.0) + v.offset.abs()) * miter * self.dpr + 2.5
    }

    fn skips(&self, fl: FeatureLines, values: LinePaint) -> bool {
        if self.constant {
            return false;
        }
        let (Some(inv), Some(miter)) = (self.inv, self.miter) else { return false };
        inv.padded(self.pad(values, miter)).is_some_and(|area| bounds_i16_culled(fl.bounds, area, inv.smooth_only()))
    }

    /// `pad` for a later `PaintPadHint::Clip`, infinite if unknown.
    fn observed_pad(&self, v: LinePaint) -> f64 {
        let (Some((join, miter, round)), Some(longest)) = (&self.layout, self.miter) else { return f64::INFINITY };
        let pad = self.pad(v, longest);
        match super::style::pad_px(v.width, v.gap, v.offset, v.blur, join.as_str(), *miter, *round, self.dpr) {
            Some(exact) if pad.is_finite() => exact.max(pad),
            _ => f64::INFINITY,
        }
    }
}

/// The paint of each feature in a tile.
pub(super) struct FeaturePaints<'t, 'a> {
    style: &'t LineStyle<'a>,
    tile: &'t LineTile<'a>,
    clip: &'t StrokeClip<'t>,
    /// `None` if the paint is shared or in transition.
    scan: Option<&'t mut PaintScan<'a>>,
    /// The largest `StrokeClip::observed_pad` of the layer so far.
    max_pad: Option<&'t mut f64>,
}

impl<'t, 'a> FeaturePaints<'t, 'a> {
    pub(super) fn new(
        style: &'t LineStyle<'a>,
        tile: &'t LineTile<'a>,
        clip: &'t StrokeClip<'t>,
        scan: Option<&'t mut PaintScan<'a>>,
        hint: Option<&'t mut PaintPadHint>,
    ) -> Self {
        let mut max_pad = match hint {
            Some(PaintPadHint::Observe(max)) if !clip.constant => Some(&mut **max),
            _ => None,
        };
        if let Some(max) = &mut max_pad
            && (style.transitioning || clip.layout.is_none())
        {
            **max = f64::INFINITY;
        }
        Self { style, tile, clip, scan, max_pad }
    }

    /// The paint of a feature, or `None` if it leaves no pixels in the clip.
    pub(super) fn visible(&mut self, fl: FeatureLines, f: &BucketFeature) -> Option<LinePaint> {
        let smooth_only = self.clip.inv.is_some_and(TileClipInv::smooth_only);
        if self.clip.area.is_some_and(|area| bounds_i16_culled(fl.bounds, area, smooth_only)) {
            return None;
        }
        let values = self.evaluate(f)?;
        if let Some(max) = &mut self.max_pad {
            **max = max.max(self.clip.observed_pad(values));
        }
        (values.width != 0.0 && !self.clip.skips(fl, values)).then_some(values)
    }

    fn evaluate(&mut self, f: &BucketFeature) -> Option<LinePaint> {
        if self.tile.shared.is_some() {
            return self.tile.shared;
        }
        let Some(scan) = &mut self.scan else { return self.style.paint(Some(f), &self.tile.tf.tile) };
        let row = scan.evaluate(f);
        let opacity = num(&row[0]);
        let values = if opacity < MIN_OPACITY {
            None
        } else {
            let [width, gap, offset, blur] = [1, 2, 3, 4].map(|i| num(&row[i]));
            Some(LinePaint { opacity, width, gap, offset, blur, c: color(&row[5], opacity) })
        };
        #[cfg(test)]
        assert_eq!(values, self.style.paint(Some(f), &self.tile.tf.tile), "{}", self.style.layer.id());
        values
    }
}
