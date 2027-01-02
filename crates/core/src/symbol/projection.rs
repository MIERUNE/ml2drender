//! Placing glyphs along lines (`projection.ts`) for an unpitched camera: the label plane is the
//! screen (CSS px), which at pitch 0 gives the same result for both pitch alignments.

use super::anchors::P;
use super::layout::{PlacedSymbol, SymbolBucket};
use super::shaping::{ONE_EM, Tex, WritingMode};
use crate::hash::HashMap;
use crate::render::{Ctx, EXTENT};

/// A placed glyph: label-plane point, rotation and the path walked to reach it.
pub struct PlacedGlyph {
    pub point: P,
    pub angle: f64,
    pub path: Vec<P>,
}

pub struct LineProjector<'a> {
    bucket: &'a SymbolBucket,
    origin: P,
    scale: f64,
    to_tile: f64,
    transform: &'a crate::tile::Transform,
    translation: P,
    pitch_with_map_globe: bool,
    quad: Option<crate::render::TileScreenQuad>,
}

/// `projectionCache`, per symbol.
#[derive(Default)]
pub struct Cache {
    projections: HashMap<usize, P>,
    offsets: HashMap<usize, P>,
    anchor: Option<P>,
}

fn sub(a: P, b: P) -> P {
    [a[0] - b[0], a[1] - b[1]]
}

fn mag(a: P) -> f64 {
    (a[0] * a[0] + a[1] * a[1]).sqrt()
}

/// `transformToOffsetNormal`: `segment._unit()._perp()._mult(offset * direction)`.
fn offset_normal(v: P, offset: f64, direction: f64) -> Option<P> {
    let m = mag(v);
    if !(m > 0.0 && m.is_finite()) {
        return None;
    }
    let u = [v[0] / m, v[1] / m];
    Some([-u[1] * offset * direction, u[0] * offset * direction])
}

/// `findLineIntersection`.
fn line_intersection(a1: P, a2: P, b1: P, b2: P) -> Option<P> {
    let a_dx = a2[0] - a1[0];
    let a_dy = a2[1] - a1[1];
    let b_dx = b2[0] - b1[0];
    let b_dy = b2[1] - b1[1];
    let denom = b_dy * a_dx - b_dx * a_dy;
    if !denom.is_finite() || denom == 0.0 {
        return None;
    }
    let ua = (b_dx * (a1[1] - b1[1]) - b_dy * (a1[0] - b1[0])) / denom;
    let p = [a1[0] + ua * a_dx, a1[1] + ua * a_dy];
    (p[0].is_finite() && p[1].is_finite()).then_some(p)
}

impl<'a> LineProjector<'a> {
    /// `translation` in tile units.
    pub fn new_with_pitch(ctx: &'a Ctx<'a>, bucket: &'a SymbolBucket, translation: P, pitch_with_map: bool) -> Self {
        let tile_px = ctx.tile_px(&bucket.tile);
        let quad = ctx
            .transform
            .warp()
            .filter(|w| !w.perspective_marks() && w.world_range(&bucket.tile).is_none())
            .and_then(|_| ctx.tile_screen_quad(&bucket.tile));
        LineProjector {
            bucket,
            origin: ctx.tile_origin(&bucket.tile),
            scale: tile_px / EXTENT,
            to_tile: EXTENT / tile_px,
            transform: ctx.transform,
            translation,
            pitch_with_map_globe: pitch_with_map && ctx.transform.warp().is_some_and(|w| w.is_globe()),
            quad,
        }
    }

    /// Tile units → label plane (CSS px, or flat tile-scaled CSS px when `pitch_with_map_globe`).
    pub fn project(&self, p: P) -> P {
        if self.bucket.screen_points {
            return p;
        }
        let (x, y) = (p[0] + self.translation[0], p[1] + self.translation[1]);
        if self.pitch_with_map_globe {
            return [x / self.to_tile, y / self.to_tile];
        }
        self.tile_to_screen([x, y])
    }

    /// Tile units (already translated) → screen CSS px.
    #[inline]
    fn tile_to_screen(&self, p: P) -> P {
        let s = match self.quad {
            Some(q)
                if (-crate::render::SMOOTH_BUFFER..=EXTENT + crate::render::SMOOTH_BUFFER).contains(&p[0])
                    && (-crate::render::SMOOTH_BUFFER..=EXTENT + crate::render::SMOOTH_BUFFER).contains(&p[1]) =>
            {
                q.eval(p)
            }
            _ => {
                self.transform.world_to_screen([self.origin[0] + p[0] * self.scale, self.origin[1] + p[1] * self.scale])
            }
        };
        [s[0] / self.transform.pixel_ratio, s[1] / self.transform.pixel_ratio]
    }

    /// Label plane point → screen CSS px (identity unless `pitch_with_map_globe`).
    pub fn screen_of(&self, lp: P) -> P {
        if !self.pitch_with_map_globe {
            return lp;
        }
        self.tile_to_screen([lp[0] * self.to_tile, lp[1] * self.to_tile])
    }

    fn vertex(&self, i: usize, cache: &mut Cache) -> P {
        if let Some(p) = cache.projections.get(&i) {
            return *p;
        }
        let p = self.project(self.bucket.line_vertex(i));
        cache.projections.insert(i, p);
        p
    }

    /// Next vertex index in `[start, end)` moving in `direction` whose projected position differs from `from`,
    /// which is at `from_tile` in the tile.
    fn next_distinct_vertex(
        &self,
        index: isize,
        direction: isize,
        start: isize,
        end: isize,
        (from_tile, from): (P, P),
        cache: &mut Cache,
    ) -> Option<(usize, P)> {
        let mut i = index + direction;
        while i >= start && i < end {
            let p = self.vertex(i as usize, cache);
            if !(p[0].is_finite() && p[1].is_finite()) {
                return Some((i as usize, self.towards_camera(from_tile, from, self.bucket.line_vertex(i as usize))?));
            }
            if mag(sub(p, from)) > 0.0 {
                return Some((i as usize, p));
            }
            i += direction;
        }
        None
    }

    /// Where a segment from `from_tile`, which is drawn at `from`, goes on the screen if it ends at `to` behind a
    /// tilted camera: another point of the same line, out of view (`projectTruncatedLineSegment`). `None` if `to`
    /// is hidden otherwise.
    #[cold]
    fn towards_camera(&self, from_tile: P, from: P, to: P) -> Option<P> {
        let warp = self.transform.warp()?;
        let [x, y] = [to[0] + self.translation[0], to[1] + self.translation[1]];
        let world = [self.origin[0] + x * self.scale, self.origin[1] + y * self.scale];
        if !warp.behind_camera(world.map(|v| v / self.transform.world_size)) {
            return None;
        }
        let along = sub(to, from_tile);
        // One tile unit away from the camera. The line is straight on the screen, too.
        let before = self.project([0, 1].map(|i| from_tile[i] - along[i] / mag(along)));
        let back = sub(from, before);
        let length = mag(back);
        let far = 4.0 * (self.transform.width + self.transform.height);
        (length > 0.0 && length.is_finite()).then(|| [0, 1].map(|i| from[i] + back[i] / length * far))
    }

    #[expect(clippy::too_many_arguments)]
    fn offset_intersection(
        &self,
        index: usize,
        normal: P,
        current: P,
        start: usize,
        end: usize,
        offset_prev: P,
        line_offset_y: f64,
        direction: isize,
        cache: &mut Cache,
    ) -> P {
        if let Some(p) = cache.offsets.get(&index) {
            return *p;
        }
        let offset_current = [current[0] + normal[0], current[1] + normal[1]];
        let at = (self.bucket.line_vertex(index), current);
        let Some((next_index, next)) =
            self.next_distinct_vertex(index as isize, direction, start as isize, end as isize, at, cache)
        else {
            cache.offsets.insert(index, offset_current);
            return offset_current;
        };
        let Some(n) = offset_normal(sub(next, current), line_offset_y, direction as f64) else {
            cache.offsets.insert(index, offset_current);
            return offset_current;
        };
        // Where the line doubles back, the offset segments are parallel but for rounding error and
        // their intersection lands arbitrarily far (maybe behind the segment's start, laying the
        // glyphs out backwards): they are joined at the offset vertex instead (`isLineDoublingBack`).
        let r = if self.doubles_back(index, next_index, direction, start, end, current, cache) {
            offset_current
        } else {
            line_intersection(
                offset_prev,
                offset_current,
                [current[0] + n[0], current[1] + n[1]],
                [next[0] + n[0], next[1] + n[1]],
            )
            .unwrap_or(offset_current)
        };
        cache.offsets.insert(index, r);
        r
    }

    /// Whether the line turns straight back on itself at vertex `index`, walked in `direction`
    /// (tile coordinates are integers, so the test is exact). A line end or a zero-length segment
    /// is no turn.
    #[expect(clippy::too_many_arguments)]
    fn doubles_back(
        &self,
        index: usize,
        next_index: usize,
        direction: isize,
        start: usize,
        end: usize,
        current: P,
        cache: &mut Cache,
    ) -> bool {
        let at = (self.bucket.line_vertex(index), current);
        let Some((prev_index, _)) =
            self.next_distinct_vertex(index as isize, -direction, start as isize, end as isize, at, cache)
        else {
            return false;
        };
        let v = |i: usize| self.bucket.line_vertex(i);
        let (a, b, c) = (v(prev_index), v(index), v(next_index));
        let (din, dout) = (sub(b, a), sub(c, b));
        din[0] * dout[1] - din[1] * dout[0] == 0.0 && din[0] * dout[0] + din[1] * dout[1] < 0.0
    }

    /// `placeGlyphAlongLine`.
    #[expect(clippy::too_many_arguments)]
    pub fn place_glyph(
        &self,
        sym: &PlacedSymbol,
        offset_x: f64,
        line_offset_x: f64,
        line_offset_y: f64,
        flip: bool,
        rotate_to_line: bool,
        cache: &mut Cache,
    ) -> Option<PlacedGlyph> {
        let segment = sym.segment? as isize;
        let (start, end) = (sym.line_start as isize, (sym.line_start + sym.line_length) as isize);
        let combined = if flip { offset_x - line_offset_x } else { offset_x + line_offset_x };
        let mut direction: isize = if combined > 0.0 { 1 } else { -1 };
        let mut angle = 0.0;
        if flip {
            direction *= -1;
            angle = std::f64::consts::PI;
        }
        if direction < 0 {
            angle += std::f64::consts::PI;
        }
        let mut index = if direction > 0 { start + segment } else { start + segment + 1 };
        let anchor = *cache.anchor.get_or_insert_with(|| self.project(sym_anchor(sym)));
        let abs_offset = combined.abs();
        if !(anchor[0].is_finite() && anchor[1].is_finite() && abs_offset.is_finite()) {
            return None;
        }
        let (mut current, mut previous) = (anchor, anchor);
        let mut offset_intersection: Option<P> = None;
        let mut offset_previous: Option<P> = None;
        let (mut distance, mut segment_distance) = (0.0, 0.0);
        let mut path = Vec::new();
        let mut segment_vec = [0.0, 0.0];
        let mut current_tile = sym_anchor(sym);
        while distance + segment_distance <= abs_offset {
            let (next_index, next) =
                self.next_distinct_vertex(index, direction, start, end, (current_tile, current), cache)?;
            index = next_index as isize;
            current_tile = self.bucket.line_vertex(next_index);
            distance += segment_distance;
            previous = current;
            offset_previous = offset_intersection;
            current = next;
            if line_offset_y == 0.0 {
                path.push(previous);
                segment_vec = sub(current, previous);
            } else {
                let prev_to_current = sub(current, previous);
                let normal = offset_normal(prev_to_current, line_offset_y, direction as f64)?;
                let op = *offset_previous.get_or_insert([previous[0] + normal[0], previous[1] + normal[1]]);
                let oi = self.offset_intersection(
                    index as usize,
                    normal,
                    current,
                    start as usize,
                    end as usize,
                    op,
                    line_offset_y,
                    direction,
                    cache,
                );
                offset_intersection = Some(oi);
                path.push(op);
                segment_vec = sub(oi, op);
            }
            segment_distance = mag(segment_vec);
            if !segment_distance.is_finite() {
                return None;
            }
        }
        if !(segment_distance > 0.0) {
            return None;
        }
        let t = (abs_offset - distance) / segment_distance;
        let base = offset_previous.unwrap_or(previous);
        let p = [segment_vec[0] * t + base[0], segment_vec[1] * t + base[1]];
        let segment_angle = angle + (current[1] - previous[1]).atan2(current[0] - previous[0]);
        path.push(p);
        Some(PlacedGlyph { point: p, angle: if rotate_to_line { segment_angle } else { 0.0 }, path })
    }

    /// `placeGlyphsAlongLine` + the keep-upright retry of `updateLineLabels`: per-quad
    /// (point, angle).
    pub fn place_symbol(
        &self,
        sym: &PlacedSymbol,
        font_size: f64,
        keep_upright: bool,
        rotate_to_line: bool,
    ) -> LinePlacement {
        let mut cache = Cache::default();
        match self.place_glyphs(sym, font_size, false, keep_upright, rotate_to_line, &mut cache) {
            Ok(g) => LinePlacement::Placed(g),
            Err(Change::Flip) => {
                match self.place_glyphs(sym, font_size, true, keep_upright, rotate_to_line, &mut cache) {
                    Ok(g) => LinePlacement::Placed(g),
                    Err(_) => LinePlacement::Hidden,
                }
            }
            Err(Change::Vertical) => LinePlacement::UseVertical,
            Err(Change::NoRoom) => LinePlacement::Hidden,
        }
    }

    /// `requiresOrientationChange` (screen y grows downwards) for the unflipped positions of the
    /// first and last glyphs. A single glyph (`None`) follows its line segment.
    fn orientation_change(&self, sym: &PlacedSymbol, ends: Option<[P; 2]>) -> Option<Change> {
        let [a, b] = ends.unwrap_or_else(|| {
            let next = self.bucket.line_vertex(sym.line_start + sym.segment.unwrap_or(0) + 1);
            let (anchor, mut end) = (self.project(sym_anchor(sym)), self.project(next));
            if !end[0].is_finite() {
                end = self.towards_camera(sym_anchor(sym), anchor, next).unwrap_or(end);
            }
            [anchor, end]
        });
        let (a, b) = (self.screen_of(a), self.screen_of(b));
        if sym.writing_mode == WritingMode::Horizontal && (b[1] - a[1]).abs() > (b[0] - a[0]).abs() {
            return Some(Change::Vertical);
        }
        let flip = if sym.writing_mode == WritingMode::Vertical { a[1] > b[1] } else { a[0] > b[0] };
        flip.then_some(Change::Flip)
    }

    /// `placeFirstAndLastGlyph`, but an off-center label is where `place_symbol` draws it: flipped to
    /// the other side of its anchor, or as its `vertical` shaping. GL JS ignores both. A centered
    /// label covers the same stretch either way, up to the widths of its end glyphs.
    ///
    /// Circles of `radius` (in the glyphs' units) at the ends cover any glyph, but not a wide inline
    /// image. There the ends are that far inside the image's edges, where the line is long enough.
    fn label_ends(
        &self,
        sym: &PlacedSymbol,
        vertical: Option<&PlacedSymbol>,
        font_size: f64,
        radius: f64,
        keep_upright: bool,
    ) -> Option<[PlacedGlyph; 2]> {
        let font_scale = font_size / 24.0;
        let (lox, loy) = (sym.line_offset[0] * font_scale, sym.line_offset[1] * font_scale);
        let quads = self.bucket.quads(sym);
        let end_quads = [quads.first()?, quads.last()?];
        let offsets = end_quads.map(|q| q.glyph_offset_x as f64);
        let keep_upright = keep_upright && (offsets[0] + offsets[1]).abs() > ONE_EM;
        // How far an image reaches past the circle at its center.
        let beyond = |i: usize, side: f64| {
            let q = end_quads[i];
            let reach = q.corners.iter().map(|c| side * c[0] as f64 / 32.0).fold(0.0, f64::max);
            if matches!(q.tex, Tex::Image { .. }) { side * (reach - radius).max(0.0) } else { 0.0 }
        };
        let beyond = [beyond(0, -1.0), beyond(1, 1.0)];
        let mut cache = Cache::default();
        let mut place = |x: f64, flip| self.place_glyph(sym, font_scale * x, lox, loy, flip, false, &mut cache);
        let unflipped =
            if quads.len() > 1 { Some([place(offsets[0], false)?, place(offsets[1], false)?]) } else { None };
        let change = keep_upright
            .then(|| self.orientation_change(sym, unflipped.as_ref().map(|[a, b]| [a.point, b.point])))
            .flatten();
        if let (Some(Change::Vertical), Some(v)) = (&change, vertical) {
            return self.label_ends(v, None, font_size, radius, keep_upright);
        }
        let flip = matches!(change, Some(Change::Flip));
        if !flip && beyond == [0.0; 2] && unflipped.is_some() {
            return unflipped;
        }
        let mut end = |i: usize| {
            let wide = if beyond[i] != 0.0 { place(offsets[i] + beyond[i], flip) } else { None };
            wide.or_else(|| place(offsets[i], flip))
        };
        Some([end(0)?, end(1)?])
    }

    fn place_glyphs(
        &self,
        sym: &PlacedSymbol,
        font_size: f64,
        flip: bool,
        keep_upright: bool,
        rotate_to_line: bool,
        cache: &mut Cache,
    ) -> Result<Vec<(P, f64)>, Change> {
        let font_scale = font_size / 24.0;
        let (lox, loy) = (sym.line_offset[0] * font_scale, sym.line_offset[1] * font_scale);
        let quads = self.bucket.quads(sym);
        let n = quads.len();
        let no_room = Change::NoRoom;
        if n > 1 {
            let first = self
                .place_glyph(sym, font_scale * quads[0].glyph_offset_x as f64, lox, loy, flip, rotate_to_line, cache)
                .ok_or(no_room)?;
            let last = self
                .place_glyph(
                    sym,
                    font_scale * quads[n - 1].glyph_offset_x as f64,
                    lox,
                    loy,
                    flip,
                    rotate_to_line,
                    cache,
                )
                .ok_or(Change::NoRoom)?;
            if keep_upright
                && !flip
                && let Some(c) = self.orientation_change(sym, Some([first.point, last.point]))
            {
                return Err(c);
            }
            let mut out = Vec::with_capacity(n);
            out.push((first.point, first.angle));
            for q in &quads[1..n - 1] {
                let g = self
                    .place_glyph(sym, font_scale * q.glyph_offset_x as f64, lox, loy, flip, rotate_to_line, cache)
                    .ok_or(Change::NoRoom)?;
                out.push((g.point, g.angle));
            }
            out.push((last.point, last.angle));
            Ok(out)
        } else {
            if keep_upright
                && !flip
                && let Some(c) = self.orientation_change(sym, None)
            {
                return Err(c);
            }
            let g = self
                .place_glyph(
                    sym,
                    font_scale * quads.first().map_or(0.0, |q| q.glyph_offset_x as f64),
                    lox,
                    loy,
                    flip,
                    rotate_to_line,
                    cache,
                )
                .ok_or(Change::NoRoom)?;
            Ok(vec![(g.point, g.angle); n.max(1)])
        }
    }
}

pub enum LinePlacement {
    Placed(Vec<(P, f64)>),
    /// Too steep for horizontal text: the vertical shaping is drawn instead.
    UseVertical,
    Hidden,
}

enum Change {
    Flip,
    Vertical,
    NoRoom,
}

/// Int16 anchor of a placed symbol.
fn sym_anchor(sym: &PlacedSymbol) -> P {
    [super::layout::int16(sym.anchor[0]), super::layout::int16(sym.anchor[1])]
}

/// The path from the first glyph to the last for collision circles (screen CSS pixels) of `radius`
/// (in the glyphs' units, 24 per em).
#[expect(clippy::too_many_arguments)]
pub fn label_path(
    ctx: &Ctx,
    bucket: &SymbolBucket,
    sym: &PlacedSymbol,
    vertical: Option<&PlacedSymbol>,
    font_size: f64,
    radius: f64,
    translation: P,
    pitch_with_map: bool,
    keep_upright: bool,
) -> Option<Vec<P>> {
    let proj = LineProjector::new_with_pitch(ctx, bucket, translation, pitch_with_map);
    let [first, last] = proj.label_ends(sym, vertical, font_size, radius, keep_upright)?;
    // Both paths start at the anchor, which GL JS skips. Where the whole label is on one side of
    // it, also skip the stretch before the label. A line offset can move the two starts apart.
    let shared = first.path.iter().zip(&last.path).take_while(|(a, b)| a == b).count();
    let shared = shared.max(1).min(first.path.len() - 1).min(last.path.len() - 1);
    let mut path: Vec<P> = first.path[shared..].iter().rev().copied().collect();
    path.extend_from_slice(&last.path[shared..]);
    if proj.pitch_with_map_globe {
        // The label plane is flat, but its image on the globe is curved. Use the
        // line grid on just the occupied span, without changing cached geometry.
        let cell = crate::render::Granularity::Line.cell(bucket.tile.canonical.z);
        let mut screen = Vec::with_capacity(path.len());
        let mut previous = None;
        for point in path {
            let tile = point.map(|v| v * proj.to_tile);
            if let Some(start) = previous {
                crate::render::grid_crossings(start, tile, cell, 1., |q| {
                    screen.push(proj.tile_to_screen(q));
                });
            }
            screen.push(proj.tile_to_screen(tile));
            previous = Some(tile);
        }
        path = screen;
        keep_longest_visible(&mut path);
    }
    (!path.is_empty()).then_some(path)
}

// GL JS pathSlicedToLongestUnoccluded chooses by vertex count and keeps the first tie.
fn keep_longest_visible(path: &mut Vec<P>) {
    let (mut start, mut best) = (0, 0..0);
    for (i, p) in path.iter().enumerate() {
        if !p[0].is_finite() || !p[1].is_finite() {
            start = i + 1;
        } else if i + 1 - start > best.len() {
            best = start..i + 1;
        }
    }
    let len = best.len();
    path.copy_within(best, 0);
    path.truncate(len);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::symbol::glyphs::{Glyph, Metrics};
    use crate::symbol::layout::{PlacedSymbol, Quad, QuadArena, QuadSlice, SizeData, SymbolBucket, to_i16};
    use crate::symbol::shaping::Tex;
    use crate::tile::{RenderTile, TileId, Transform};
    use std::rc::Rc;

    #[test]
    fn collision_path_covers_an_off_center_label_where_it_is_drawn() {
        let transform = Transform::new([0., 0.], 0., 0., 512., 512., 1.);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let tile = RenderTile { overscaled_z: 0, wrap: 0, canonical: TileId { z: 0, x: 0, y: 0 } };
        // The label starts past a vertex next to its anchor. The line runs either way.
        for (offsets, line, anchor, flip) in [
            ([40., 100.], [[1024., 4096.], [4416., 4096.], [7168., 4096.]], [4096., 4096.], false),
            ([40., 100.], [[7168., 4096.], [3776., 4096.], [1024., 4096.]], [4096., 4096.], true),
        ] {
            let mut bucket = line_bucket(tile, &line);
            let quads = bucket.quads.push_from(2, |q, _| q.extend(offsets.map(dummy_quad)));
            let sym = PlacedSymbol {
                anchor,
                quads,
                size: [0., 0.],
                line_offset: [0., 0.],
                line_start: 0,
                line_length: 3,
                segment: Some(0),
                writing_mode: WritingMode::HorizontalOnly,
                feature: 0,
            };
            for keep_upright in [true, false] {
                let path = label_path(&ctx, &bucket, &sym, None, 24., 12., [0., 0.], false, keep_upright).unwrap();
                let proj = LineProjector::new_with_pitch(&ctx, &bucket, [0., 0.], false);
                let LinePlacement::Placed(glyphs) = proj.place_symbol(&sym, 24., keep_upright, false) else {
                    panic!("hidden");
                };
                let drawn = [glyphs[0].0[0], glyphs[1].0[0]].map(|x| x - transform.width * 0.5);
                let ends = [path[0][0], path[path.len() - 1][0]].map(|x| x - transform.width * 0.5);
                assert_eq!(ends, drawn, "{offsets:?} keep_upright={keep_upright}");
                assert_eq!(drawn[0] < drawn[1], keep_upright || !flip);
                // It never doubles back over the empty stretch at the anchor.
                assert!(path.is_sorted_by(|a, b| a[0] <= b[0]) || path.is_sorted_by(|a, b| a[0] >= b[0]), "{path:?}");
            }
        }
    }

    #[test]
    fn horizon_keeps_first_longest_visible_run() {
        let hidden = [f64::NAN; 2];
        let mut path = vec![hidden, [0., 0.], hidden, [1., 1.], [2., 2.], hidden, [3., 3.], [4., 4.]];
        keep_longest_visible(&mut path);
        assert_eq!(path, [[1., 1.], [2., 2.]]);
        let mut path = vec![hidden, hidden];
        keep_longest_visible(&mut path);
        assert!(path.is_empty());
    }

    fn dummy_quad(offset_x: f64) -> Quad {
        let glyph = Rc::new(Glyph {
            bitmap: vec![],
            bw: 0,
            bh: 0,
            double: false,
            reserved: false,
            metrics: Metrics { width: 0., height: 0., left: 0., top: 0., advance: 0. },
        });
        Quad { corners: [[0; 2]; 4], tex: Tex::Glyph(glyph), glyph_offset_x: offset_x as f32, section: 0 }
    }

    fn line_bucket(tile: RenderTile, line: &[[f64; 2]]) -> SymbolBucket {
        SymbolBucket {
            id: 0,
            glyph_layer: None,
            screen_points: false,
            tile,
            features: vec![],
            instances: vec![],
            text: vec![],
            icon: vec![],
            quads: QuadArena::default(),
            line_vertices: line.iter().map(|p| p.map(to_i16)).collect(),
            text_size: SizeData::Constant(24.),
            icon_size: SizeData::Constant(1.),
            sdf_icons: false,
            icons_need_linear: false,
            has_cursive_text: false,
            icons_in_text: false,
            demands: Vec::new(),
            edits: Default::default(),
            sort_key_ranges: vec![],
            tile_pixel_ratio: 1.,
            can_overlap: false,
            viewport_order: Default::default(),
            spots: Default::default(),
            sort_features_by_y: false,
            allow_vertical_placement: false,
            writing_modes: &[],
            #[cfg(feature = "scene-capture")]
            fallback_labels: vec![],
        }
    }

    #[test]
    fn globe_pitched_label_path_subdivides_occupied_span_along_line_grid() {
        let view =
            crate::View { center: [0., 60.], zoom: 1.6, width: 512, height: 512, ..crate::View::tile(0, 0, 0, 512) };
        let (warp, _) = crate::reproject::Warp::new_globe(&view, 1.);
        let transform = Transform::new(view.center, view.zoom, 0., 512., 512., 1.).reprojected(Rc::new(warp));
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let tile = RenderTile { overscaled_z: 1, wrap: 0, canonical: TileId { z: 1, x: 0, y: 0 } };
        let mut bucket = line_bucket(tile, &[[1000., 4096.], [7000., 4096.]]);
        let quads = bucket.quads.push_from(2, |q, _| {
            q.push(dummy_quad(-60.));
            q.push(dummy_quad(60.));
        });
        let sym = PlacedSymbol {
            anchor: [4096., 4096.],
            quads,
            size: [0., 0.],
            line_offset: [0., 0.],
            line_start: 0,
            line_length: 2,
            segment: Some(0),
            writing_mode: WritingMode::Horizontal,
            feature: 0,
        };

        let viewport_path = label_path(&ctx, &bucket, &sym, None, 24., 12., [0., 0.], false, true).unwrap();
        assert_eq!(viewport_path.len(), 2);

        let pitched_path = label_path(&ctx, &bucket, &sym, None, 24., 12., [0., 0.], true, true).unwrap();
        assert!(pitched_path.len() > 2, "expected grid crossings along high-latitude globe line");
        assert!(pitched_path.iter().all(|p| p[0].is_finite() && p[1].is_finite()));

        // The middle vertex should bow away from the straight screen chord connecting the endpoints.
        let a = pitched_path[0];
        let b = *pitched_path.last().unwrap();
        let mid = pitched_path[pitched_path.len() / 2];
        let chord_y = a[1] + (b[1] - a[1]) * ((mid[0] - a[0]) / (b[0] - a[0]));
        assert!((mid[1] - chord_y).abs() > 0.2, "expected curved globe path, got deviation {}", mid[1] - chord_y);
    }

    #[test]
    fn globe_pitched_label_path_clips_occluded_horizon_tail() {
        let view =
            crate::View { center: [0., 0.], zoom: 0.5, width: 512, height: 512, ..crate::View::tile(0, 0, 0, 512) };
        let (warp, _) = crate::reproject::Warp::new_globe(&view, 1.);
        let transform = Transform::new(view.center, view.zoom, 0., 512., 512., 1.).reprojected(Rc::new(warp));
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let tile = RenderTile { overscaled_z: 0, wrap: 0, canonical: TileId { z: 0, x: 0, y: 0 } };
        let mut bucket = line_bucket(tile, &[[4096., 4096.], [8192., 4096.]]);
        // Anchor near the eastern limb: left end stays visible while right end crosses behind the horizon.
        let quads = bucket.quads.push_from(2, |q, _| {
            q.push(dummy_quad(-60.));
            q.push(dummy_quad(60.));
        });
        let sym = PlacedSymbol {
            anchor: [5500., 4096.],
            quads,
            size: [0., 0.],
            line_offset: [0., 0.],
            line_start: 0,
            line_length: 2,
            segment: Some(0),
            writing_mode: WritingMode::Horizontal,
            feature: 0,
        };

        let path = label_path(&ctx, &bucket, &sym, None, 24., 12., [0., 0.], true, true).unwrap();
        assert!(path.len() >= 2);
        assert!(path.iter().all(|p| p[0].is_finite() && p[1].is_finite()));
        let right_end = LineProjector::new_with_pitch(&ctx, &bucket, [0., 0.], true)
            .screen_of(LineProjector::new_with_pitch(&ctx, &bucket, [0., 0.], true).project([7600., 4096.]));
        assert!(!right_end[0].is_finite(), "sanity check: right tail should lie behind horizon");
    }

    fn test_bucket(vertices: Vec<P>) -> SymbolBucket {
        SymbolBucket {
            id: 0,
            glyph_layer: None,
            screen_points: false,
            tile: RenderTile { overscaled_z: 0, wrap: 0, canonical: TileId { z: 0, x: 0, y: 0 } },
            features: Vec::new(),
            instances: Vec::new(),
            text: Vec::new(),
            icon: Vec::new(),
            quads: QuadArena::default(),
            line_vertices: vertices.into_iter().map(|p| p.map(to_i16)).collect(),
            text_size: SizeData::Constant(24.0),
            icon_size: SizeData::Constant(1.0),
            sdf_icons: false,
            icons_need_linear: false,
            has_cursive_text: false,
            icons_in_text: false,
            demands: Vec::new(),
            edits: Default::default(),
            sort_key_ranges: Vec::new(),
            tile_pixel_ratio: EXTENT / 512.0,
            can_overlap: false,
            viewport_order: Default::default(),
            spots: Default::default(),
            sort_features_by_y: false,
            allow_vertical_placement: false,
            writing_modes: &[],
            #[cfg(feature = "scene-capture")]
            fallback_labels: Vec::new(),
        }
    }

    fn test_symbol(anchor: P, segment: usize, line_start: usize, line_length: usize) -> PlacedSymbol {
        PlacedSymbol {
            anchor,
            segment: Some(segment),
            line_start,
            line_length,
            feature: 0,
            size: [0.0, 0.0],
            line_offset: [0.0, 0.0],
            writing_mode: WritingMode::HorizontalOnly,
            quads: QuadSlice::default(),
        }
    }

    #[test]
    fn offset_walk_handles_duplicate_vertices_and_endpoints() {
        // At z=0 on a 512x512 viewport centered at (0, 0), tile coordinates map to screen CSS px
        // with scale = 512 / EXTENT = 1/16, so 16 tile units = 1 CSS px.
        let s = EXTENT / 512.0;
        let to_tile = |p: P| [p[0] * s, p[1] * s];
        let transform = Transform::new([0.0, 0.0], 0.0, 0.0, 512.0, 512.0, 1.0);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);

        // Right-angle polyline with a duplicated corner vertex at (10, 5):
        // (0, 5) -> (10, 5) -> (10, 5) -> (10, -5), offset by -2 px (shifted up/left to corner [8, 3]).
        let bucket =
            test_bucket(vec![to_tile([0.0, 5.0]), to_tile([10.0, 5.0]), to_tile([10.0, 5.0]), to_tile([10.0, -5.0])]);
        let proj = LineProjector::new_with_pitch(&ctx, &bucket, [0.0, 0.0], false);
        let sym = test_symbol(to_tile([5.0, 5.0]), 0, 0, 4);

        let mut cache = Cache::default();
        let at_corner = proj.place_glyph(&sym, 3.0, 0.0, -2.0, false, true, &mut cache).unwrap();
        assert!(
            (at_corner.point[0] - 8.0).abs() < 1e-6 && (at_corner.point[1] - 3.0).abs() < 1e-6,
            "{:?}",
            at_corner.point
        );
        let past_corner = proj.place_glyph(&sym, 4.0, 0.0, -2.0, false, true, &mut cache).unwrap();
        assert!(
            (past_corner.point[0] - 8.0).abs() < 1e-6 && (past_corner.point[1] - 2.0).abs() < 1e-6,
            "{:?}",
            past_corner.point
        );

        // Walking outward from either endpoint with a non-zero line offset must return None, not panic OOB.
        let at_start = test_symbol(to_tile([0.0, 5.0]), 0, 0, 4);
        assert!(proj.place_glyph(&at_start, 0.0, 0.0, -2.0, false, true, &mut Cache::default()).is_none());
        let at_end = test_symbol(to_tile([10.0, -5.0]), 2, 0, 4);
        assert!(proj.place_glyph(&at_end, 1.0, 0.0, -2.0, false, true, &mut Cache::default()).is_none());

        // Degenerate zero-length line with duplicated vertices returns None (no NaN).
        let degen = test_bucket(vec![to_tile([4.0, 4.0]); 3]);
        let degen_proj = LineProjector::new_with_pitch(&ctx, &degen, [0.0, 0.0], false);
        let degen_sym = test_symbol(to_tile([4.0, 4.0]), 0, 0, 3);
        assert!(degen_proj.place_glyph(&degen_sym, 1.0, 0.0, -2.0, false, true, &mut Cache::default()).is_none());
    }
}
