//! One tile of a line layer: which ways of drawing it suits, thin strokes, and what lies off the clip.

use super::atlas::DashEntry;
use super::strip::VertexScratch;
use super::style::{LinePaint, LineStyle, MIN_OPACITY};
use super::tessellate::{MAX_OFFSET_MITER_LENGTH, P};
use super::warped::{WarpedTile, edge_anchored_into};
use super::{FeatureLines, LineBucket, LineGeom, TessellatedLines, bounds_i16_overlap};
use crate::expression::{
    Value,
    style::{Layout, Paint},
};
use crate::render::line_segment::{self, DashPaint, PathPainter, ThinLayout, TileAffine};
use crate::render::raster::{Mask, Target};
use crate::render::{
    BEND_PX, BucketFeature, EXTENT, PaintPadHint, PaintScan, SMOOTH_BUFFER, TileClipInv, TileFeatures, TileScreenQuad,
    color, line_paint_pad_px, num,
};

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
        let thin_warp = style.can_thin && projected.is_some() && tr == [0.0, 0.0];
        let thin_layout =
            ((style.can_thin_flat || thin_warp) && style.shared_layout).then(|| style.thin_layout(None, tile));
        let painter = shared
            .zip(thin_layout)
            .filter(|_| dash == Some(None))
            .and_then(|(values, layout)| style.thin_painter(values, layout, true, tile, clip));
        let to_world = ctx.tile_to_world(tile);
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

    /// Whether a new bucket is likely to be drawn without tessellating it.
    pub(super) fn prefers_raw(&self, style: &LineStyle) -> bool {
        if self.dash == Some(None) {
            return self.thin_layout.is_some_and(|l| l.is_eligible())
                && (self.shared.is_none() || self.painter.is_some());
        }
        self.thin_warp
            && self.quad.is_some()
            && self.thin_layout.is_some_and(|l| l.is_eligible() && l.cap != line_segment::Cap::Square)
            && self.shared.is_none_or(|v| {
                v.width * style.dpr <= 3.0
                    && style.thin_painter(v, self.thin_layout.unwrap(), false, &self.tf.tile, self.clip).is_some()
            })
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
                let paths = raw.paths(fl, &mut scratch.unpacked);
                painter.draw_quad_raw_feature(target, self.mask, quad, paths, fl.is_polygon(), &mut scratch.segments)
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
        let zoom_scale = 2f64.powf(style.ctx.transform.zoom - style.floor_zoom.max(0.0));
        // Cache constant painter for shared paint + constant dasharray.
        let shared_dash_painter = self
            .thin_warp
            .then_some(())
            .filter(|_| self.quad.is_some() && layout.cap != line_segment::Cap::Square)
            .and_then(|_| self.shared.zip(self.dash.flatten()))
            .filter(|&(v, _)| v.width * style.dpr <= 3.0)
            .and_then(|(v, di)| Some((style.thin_painter(v, layout, false, &self.tf.tile, self.clip)?, di)));
        for (i, &fl) in raw.lines.iter().enumerate() {
            let f = &bucket.features[fl.feature_index()];
            let Some(values) = paints.visible(fl, f) else { continue };
            let dash = self.dash.unwrap_or_else(|| style.dash(dashes, Some(f), &self.tf.tile));
            match dash {
                None => {
                    let Some(painter) = style.thin_painter(values, layout, true, &self.tf.tile, self.clip) else {
                        return Some(i);
                    };
                    self.draw_thin(&painter, target, geom, i, scratch);
                }
                Some(di) => {
                    let Some(quad) = self.quad.filter(|_| self.thin_warp && layout.cap != line_segment::Cap::Square)
                    else {
                        return Some(i);
                    };
                    if values.width * style.dpr > 3.0 {
                        return Some(i);
                    }
                    let texture = dashes[di].texture();
                    if texture.length <= 0.0 {
                        continue;
                    }
                    let width = style.dash_width(f, &self.tf.tile, values.width);
                    let gamma = (1.0 / style.dpr / texture.length) as f32;
                    let scale = 1.0 / (texture.length * width * style.dpr * zoom_scale);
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
                    let paths = raw.paths(fl, &mut scratch.unpacked);
                    if !self.draw_quad_dashed_paths(
                        painter,
                        target,
                        quad,
                        paths,
                        fl.is_polygon(),
                        texture,
                        gamma,
                        width as f32,
                        scale,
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

    /// Draw a thin dashed feature on a certified smooth projected tile (`TileScreenQuad`).
    /// Returns `false` without touching `target` if any vertex leaves the smooth buffer or
    /// projects to a non-finite screen position, so the caller can fall back to tessellation.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_quad_dashed_paths<'p>(
        &self,
        painter: &PathPainter,
        target: &mut Target,
        quad: TileScreenQuad,
        paths: impl Iterator<Item = &'p [P]> + Clone,
        is_polygon: bool,
        texture: &super::Dash,
        gamma: f32,
        width_f32: f32,
        scale: f64,
        segments: &mut line_segment::Scratch,
        vertices: &mut VertexScratch,
    ) -> bool {
        let project = |&p: &P| {
            let range = -SMOOTH_BUFFER..=EXTENT + SMOOTH_BUFFER;
            if !range.contains(&p[0]) || !range.contains(&p[1]) {
                return None;
            }
            let sp = quad.eval(p);
            (sp[0].is_finite() && sp[1].is_finite()).then_some(sp)
        };
        if paths.clone().flatten().any(|p| project(p).is_none()) {
            return false;
        }
        let solid = texture.is_solid(gamma, width_f32);
        let inside = |p: P| (0.0..=EXTENT).contains(&p[0]) && (0.0..=EXTENT).contains(&p[1]);
        for path in paths {
            if path.len() < 2 {
                continue;
            }
            if solid {
                segments.clear_pts();
                for p in path {
                    segments.push_pt(quad.eval(*p));
                }
                painter.draw_path(target, self.mask, is_polygon, segments, None);
                continue;
            }
            vertices.points.clear();
            let mut any_crossing = false;
            for &p in path {
                if let Some(&(prev_p, prev_s, prev_d)) = vertices.points.last() {
                    if prev_p == p {
                        continue;
                    }
                    let sp = quad.eval(p);
                    if inside(prev_p) != inside(p) {
                        any_crossing = true;
                    }
                    let step = ((sp[0] - prev_s[0]).powi(2) + (sp[1] - prev_s[1]).powi(2)).sqrt();
                    vertices.points.push((p, sp, prev_d + step));
                } else {
                    vertices.points.push((p, quad.eval(p), 0.0));
                }
            }
            if vertices.points.len() < 2 {
                continue;
            }
            segments.clear_pts();
            if any_crossing {
                edge_anchored_into(&vertices.points, &[0], scale, &mut vertices.along, &mut vertices.along_anchors);
                for (&(_, sp, _), &a) in vertices.points.iter().zip(&vertices.along) {
                    segments.push_dash(sp, a);
                }
                let dash = DashPaint { texture, gamma: gamma / width_f32, scale: 1.0 };
                painter.draw_path(target, self.mask, is_polygon, segments, Some(dash));
            } else {
                for &(_, sp, d) in &vertices.points {
                    segments.push_dash(sp, d);
                }
                let dash = DashPaint { texture, gamma: gamma / width_f32, scale };
                painter.draw_path(target, self.mask, is_polygon, segments, Some(dash));
            }
        }
        true
    }

    /// Same as [`Self::draw_quad_dashed_paths`] for a bucket already tessellated by a peer layer.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_quad_dashed_tess(
        &self,
        painter: &PathPainter,
        target: &mut Target,
        quad: TileScreenQuad,
        tess: &TessellatedLines,
        fl: FeatureLines,
        texture: &super::Dash,
        gamma: f32,
        width_f32: f32,
        scale: f64,
        scratch: &mut LineScratch,
    ) -> bool {
        let range = -SMOOTH_BUFFER..=EXTENT + SMOOTH_BUFFER;
        let project = |p: P| {
            if !range.contains(&p[0]) || !range.contains(&p[1]) {
                return None;
            }
            let sp = quad.eval(p);
            (sp[0].is_finite() && sp[1].is_finite()).then_some(sp)
        };
        let slice = tess.slice(fl);
        if slice.vertices.iter().any(|v| v.source_point() && project(v.pos).is_none()) {
            return false;
        }
        let LineScratch { segments, vertices, .. } = scratch;
        let solid = texture.is_solid(gamma, width_f32);
        let inside = |p: P| (0.0..=EXTENT).contains(&p[0]) && (0.0..=EXTENT).contains(&p[1]);
        for path in slice.paths() {
            if solid {
                segments.clear_pts();
                let mut prev = None;
                for v in path {
                    if !v.source_point() || prev == Some(v.pos) {
                        continue;
                    }
                    prev = Some(v.pos);
                    segments.push_pt(quad.eval(v.pos));
                }
                painter.draw_path(target, self.mask, fl.is_polygon(), segments, None);
                continue;
            }
            vertices.points.clear();
            let mut any_crossing = false;
            for v in path {
                if !v.source_point() {
                    continue;
                }
                let p = v.pos;
                if let Some(&(prev_p, prev_s, prev_d)) = vertices.points.last() {
                    if prev_p == p {
                        continue;
                    }
                    let sp = quad.eval(p);
                    if inside(prev_p) != inside(p) {
                        any_crossing = true;
                    }
                    let step = ((sp[0] - prev_s[0]).powi(2) + (sp[1] - prev_s[1]).powi(2)).sqrt();
                    vertices.points.push((p, sp, prev_d + step));
                } else {
                    vertices.points.push((p, quad.eval(p), 0.0));
                }
            }
            if vertices.points.len() < 2 {
                continue;
            }
            segments.clear_pts();
            if any_crossing {
                edge_anchored_into(&vertices.points, &[0], scale, &mut vertices.along, &mut vertices.along_anchors);
                for (&(_, sp, _), &a) in vertices.points.iter().zip(&vertices.along) {
                    segments.push_dash(sp, a);
                }
                let dash = DashPaint { texture, gamma: gamma / width_f32, scale: 1.0 };
                painter.draw_path(target, self.mask, fl.is_polygon(), segments, Some(dash));
            } else {
                for &(_, sp, d) in &vertices.points {
                    segments.push_dash(sp, d);
                }
                let dash = DashPaint { texture, gamma: gamma / width_f32, scale };
                painter.draw_path(target, self.mask, fl.is_polygon(), segments, Some(dash));
            }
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
    #[allow(clippy::too_many_arguments)]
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
        let keys = [Paint::LineWidth, Paint::LineGapWidth, Paint::LineOffset, Paint::LineBlur];
        let constant = miter
            .filter(|_| !transitioning && keys.iter().all(|&k| layer.paint(k).is_feature_constant()))
            .and_then(|miter| {
                let [w, g, o, b] = match tile.shared {
                    Some(p) => [p.width, p.gap, p.offset, p.blur],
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
        match line_paint_pad_px(v.width, v.gap, v.offset, v.blur, join.as_str(), *miter, *round, self.dpr) {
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
