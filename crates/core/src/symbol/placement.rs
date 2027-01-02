//! Collision detection and placement (`grid_index.ts`, `collision_index.ts`, `placement.ts`) for
//! a static, unpitched camera: one placement pass, no fading (render tests use `fadeDuration: 0`,
//! where the settled state is "visible iff placed").

use super::anchors::{self, P};
use super::layout::{CollisionBox, PlacedSymbol, Resolved, SizeData, SymbolBucket, SymbolInstance, overlap_mode_in};
use super::shaping::{self, WritingMode};
use crate::render::{Ctx, EXTENT, num};
use crate::style::Layer;
use crate::tile::Transform;
use std::rc::Rc;

pub const VIEWPORT_PADDING: f64 = 100.0;
/// Native's padding for `MapMode::Tile` ("much larger for static tiles to avoid clipped labels").
pub const TILE_VIEWPORT_PADDING: f64 = 1024.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Overlap {
    Never,
    Always,
    Cooperative,
}

impl Overlap {
    pub fn from(s: &str) -> Overlap {
        match s {
            "always" => Overlap::Always,
            "cooperative" => Overlap::Cooperative,
            _ => Overlap::Never,
        }
    }
}

fn overlap_allowed(a: Overlap, b: Overlap) -> bool {
    a == Overlap::Always || (a != Overlap::Never && b != Overlap::Never)
}

/// `GridIndex` (boxes and circles in 25px cells).
const EMPTY_HEAD: u32 = u32::MAX;

/// Flat spatial hash grid for collision boxes and circles.
/// Each cell stores the head index of an intrusive linked list inside `*_links`, avoiding one
/// heap-allocated `Vec` per cell.
pub struct GridIndex {
    box_heads: Vec<u32>,
    box_links: Vec<(u32, u32)>,
    circle_heads: Vec<u32>,
    circle_links: Vec<(u32, u32)>,
    dirty_box_cells: Vec<usize>,
    dirty_circle_cells: Vec<usize>,
    boxes: Vec<([f64; 4], Overlap, u32)>,
    circles: Vec<([f64; 3], Overlap, u32)>,
    x_cells: usize,
    y_cells: usize,
    width: f64,
    height: f64,
    x_scale: f64,
    y_scale: f64,
    #[cfg(feature = "label-reports")]
    pub trace: super::trace::Trace,
}

impl GridIndex {
    /// Empty the index for a new placement, keeping the cell allocations when the size matches.
    fn reset(&mut self, width: f64, height: f64, cell: f64) {
        // Every caller uses the same cell size, so equal sizes mean equal cell counts.
        if self.width != width || self.height != height {
            *self = GridIndex::new(width, height, cell);
            return;
        }
        for c in self.dirty_box_cells.drain(..) {
            self.box_heads[c] = EMPTY_HEAD;
        }
        self.box_links.clear();
        for c in self.dirty_circle_cells.drain(..) {
            self.circle_heads[c] = EMPTY_HEAD;
        }
        self.circle_links.clear();
        self.boxes.clear();
        self.circles.clear();
        #[cfg(feature = "label-reports")]
        self.trace.reset();
    }

    pub fn new(width: f64, height: f64, cell: f64) -> GridIndex {
        let (x_cells, y_cells) = ((width / cell).ceil() as usize, (height / cell).ceil() as usize);
        GridIndex {
            box_heads: vec![EMPTY_HEAD; x_cells * y_cells],
            box_links: Vec::new(),
            circle_heads: vec![EMPTY_HEAD; x_cells * y_cells],
            circle_links: Vec::new(),
            dirty_box_cells: Vec::new(),
            dirty_circle_cells: Vec::new(),
            boxes: Vec::new(),
            circles: Vec::new(),
            x_cells,
            y_cells,
            width,
            height,
            x_scale: x_cells as f64 / width,
            y_scale: y_cells as f64 / height,
            #[cfg(feature = "label-reports")]
            trace: Default::default(),
        }
    }

    #[inline(always)]
    fn cell_range(&self, x1: f64, y1: f64, x2: f64, y2: f64) -> (usize, usize, usize, usize) {
        let clamp = |x: f64, s: f64, n: usize| ((x * s).floor().max(0.0) as usize).min(n - 1);
        (
            clamp(x1, self.x_scale, self.x_cells),
            clamp(y1, self.y_scale, self.y_cells),
            clamp(x2, self.x_scale, self.x_cells),
            clamp(y2, self.y_scale, self.y_cells),
        )
    }

    pub fn insert(&mut self, mode: Overlap, group: u32, b: [f64; 4]) {
        let uid = self.boxes.len() as u32;
        let (cx1, cy1, cx2, cy2) = self.cell_range(b[0], b[1], b[2], b[3]);
        let n = self.x_cells;
        for cx in cx1..=cx2 {
            for cy in cy1..=cy2 {
                let c = cy * n + cx;
                let head = &mut self.box_heads[c];
                let prev = *head;
                if prev == EMPTY_HEAD {
                    self.dirty_box_cells.push(c);
                }
                *head = self.box_links.len() as u32;
                self.box_links.push((uid, prev));
            }
        }
        self.boxes.push((b, mode, group));
        #[cfg(feature = "label-reports")]
        self.trace.add_box();
    }

    pub fn insert_circle(&mut self, mode: Overlap, group: u32, x: f64, y: f64, r: f64) {
        let uid = self.circles.len() as u32;
        let (cx1, cy1, cx2, cy2) = self.cell_range(x - r, y - r, x + r, y + r);
        let n = self.x_cells;
        for cx in cx1..=cx2 {
            for cy in cy1..=cy2 {
                let c = cy * n + cx;
                let head = &mut self.circle_heads[c];
                let prev = *head;
                if prev == EMPTY_HEAD {
                    self.dirty_circle_cells.push(c);
                }
                *head = self.circle_links.len() as u32;
                self.circle_links.push((uid, prev));
            }
        }
        self.circles.push(([x, y, r], mode, group));
        #[cfg(feature = "label-reports")]
        self.trace.add_circle();
    }

    /// An entry that spans several cells may be tested once in each. That costs less than
    /// remembering which entries were seen.
    ///
    /// `group` 0 collides with everything; otherwise only within the same group (collision
    /// groups per source when `crossSourceCollisions` is off).
    pub fn hit_test(&self, b: [f64; 4], mode: Overlap, group: u32) -> bool {
        let [x1, y1, x2, y2] = b;
        if x2 < 0.0 || x1 > self.width || y2 < 0.0 || y1 > self.height {
            return false;
        }
        if x1 <= 0.0 && y1 <= 0.0 && self.width <= x2 && self.height <= y2 {
            return true;
        }
        let has_boxes = !self.boxes.is_empty();
        let has_circles = !self.circles.is_empty();
        if !has_boxes && !has_circles {
            return false;
        }
        let (cx1, cy1, cx2, cy2) = self.cell_range(x1, y1, x2, y2);
        let n = self.x_cells;
        let eps = 1e-6;
        if has_boxes {
            let boxes = &self.boxes;
            let links = &self.box_links;
            for cy in cy1..=cy2 {
                let row = cy * n;
                for cx in cx1..=cx2 {
                    let mut link = self.box_heads[row + cx];
                    while link != EMPTY_HEAD {
                        let (uid, next) = links[link as usize];
                        link = next;
                        let (o, key, g) = boxes[uid as usize];
                        if x1 <= o[2] + eps
                            && y1 <= o[3] + eps
                            && x2 >= o[0] - eps
                            && y2 >= o[1] - eps
                            && (group == 0 || g == group)
                            && !overlap_allowed(mode, key)
                        {
                            #[cfg(feature = "label-reports")]
                            self.trace.hit_box(uid as usize);
                            return true;
                        }
                    }
                }
            }
        }
        if has_circles {
            let circles = &self.circles;
            let links = &self.circle_links;
            for cy in cy1..=cy2 {
                let row = cy * n;
                for cx in cx1..=cx2 {
                    let mut link = self.circle_heads[row + cx];
                    while link != EMPTY_HEAD {
                        let (uid, next) = links[link as usize];
                        link = next;
                        let (c, key, g) = circles[uid as usize];
                        if circle_and_rect(c[0], c[1], c[2], x1, y1, x2, y2)
                            && (group == 0 || g == group)
                            && !overlap_allowed(mode, key)
                        {
                            #[cfg(feature = "label-reports")]
                            self.trace.hit_circle(uid as usize);
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    pub fn hit_test_circle(&self, x: f64, y: f64, r: f64, mode: Overlap, group: u32) -> bool {
        let (x1, y1, x2, y2) = (x - r, y - r, x + r, y + r);
        if x2 < 0.0 || x1 > self.width || y2 < 0.0 || y1 > self.height {
            return false;
        }
        let has_boxes = !self.boxes.is_empty();
        let has_circles = !self.circles.is_empty();
        if !has_boxes && !has_circles {
            return false;
        }
        let (cx1, cy1, cx2, cy2) = self.cell_range(x1, y1, x2, y2);
        let n = self.x_cells;
        if has_boxes {
            let boxes = &self.boxes;
            let links = &self.box_links;
            for cy in cy1..=cy2 {
                let row = cy * n;
                for cx in cx1..=cx2 {
                    let mut link = self.box_heads[row + cx];
                    while link != EMPTY_HEAD {
                        let (uid, next) = links[link as usize];
                        link = next;
                        let (o, key, g) = boxes[uid as usize];
                        if circle_and_rect(x, y, r, o[0], o[1], o[2], o[3])
                            && (group == 0 || g == group)
                            && !overlap_allowed(mode, key)
                        {
                            #[cfg(feature = "label-reports")]
                            self.trace.hit_box(uid as usize);
                            return true;
                        }
                    }
                }
            }
        }
        if has_circles {
            let circles = &self.circles;
            let links = &self.circle_links;
            for cy in cy1..=cy2 {
                let row = cy * n;
                for cx in cx1..=cx2 {
                    let mut link = self.circle_heads[row + cx];
                    while link != EMPTY_HEAD {
                        let (uid, next) = links[link as usize];
                        link = next;
                        let (c, key, g) = circles[uid as usize];
                        let (dx, dy, rr) = (x - c[0], y - c[1], r + c[2]);
                        if rr * rr > dx * dx + dy * dy && (group == 0 || g == group) && !overlap_allowed(mode, key) {
                            #[cfg(feature = "label-reports")]
                            self.trace.hit_circle(uid as usize);
                            return true;
                        }
                    }
                }
            }
        }
        false
    }
}

fn circle_and_rect(cx: f64, cy: f64, r: f64, x1: f64, y1: f64, x2: f64, y2: f64) -> bool {
    let hw = (x2 - x1) / 2.0;
    let dx = (cx - (x1 + hw)).abs();
    if dx > hw + r {
        return false;
    }
    let hh = (y2 - y1) / 2.0;
    let dy = (cy - (y1 + hh)).abs();
    if dy > hh + r {
        return false;
    }
    if dx <= hw || dy <= hh {
        return true;
    }
    let (ex, ey) = (dx - hw, dy - hh);
    ex * ex + ey * ey <= r * r
}

pub struct CollisionIndex {
    padding: f64,
    pub grid: GridIndex,
    pub ignored: GridIndex,
    screen_right: f64,
    screen_bottom: f64,
    grid_right: f64,
    grid_bottom: f64,
}

impl CollisionIndex {
    pub fn new(width: f64, height: f64, padding: f64) -> CollisionIndex {
        let (w, h) = (width + 2.0 * padding, height + 2.0 * padding);
        CollisionIndex {
            padding,
            grid: GridIndex::new(w, h, 25.0),
            ignored: GridIndex::new(w, h, 25.0),
            screen_right: width + padding,
            screen_bottom: height + padding,
            grid_right: w,
            grid_bottom: h,
        }
    }

    /// Reuse `index` for a placement on a `width` x `height` screen, or create one.
    pub fn reuse(index: Option<CollisionIndex>, width: f64, height: f64, padding: f64) -> CollisionIndex {
        let Some(mut index) = index else { return CollisionIndex::new(width, height, padding) };
        let (w, h) = (width + 2.0 * padding, height + 2.0 * padding);
        index.grid.reset(w, h, 25.0);
        index.ignored.reset(w, h, 25.0);
        index.padding = padding;
        (index.screen_right, index.screen_bottom, index.grid_right, index.grid_bottom) =
            (width + padding, height + padding, w, h);
        index
    }

    #[cfg(feature = "label-reports")]
    fn begin(&mut self, owner: super::trace::Owner) {
        self.grid.trace.begin(owner);
        self.ignored.trace.begin(owner);
    }

    /// The area a symbol instance takes, in CSS px of the image and its margin.
    #[cfg(feature = "label-reports")]
    pub fn bounds(&self, owner: super::trace::Owner) -> Option<[f64; 4]> {
        let mut out: Option<[f64; 4]> = None;
        for grid in [&self.grid, &self.ignored] {
            let boxes = grid.trace.boxes_of(owner).map(|i| grid.boxes[i].0);
            let circles = grid.trace.circles_of(owner).map(|i| {
                let [x, y, r] = grid.circles[i].0;
                [x - r, y - r, x + r, y + r]
            });
            for b in boxes.chain(circles) {
                let b = b.map(|v| v - self.padding);
                out = Some(out.map_or(b, |o| [o[0].min(b[0]), o[1].min(b[1]), o[2].max(b[2]), o[3].max(b[3])]));
            }
        }
        out
    }

    fn inside_grid(&self, b: [f64; 4]) -> bool {
        b[2] >= 0.0 && b[0] < self.grid_right && b[3] >= 0.0 && b[1] < self.grid_bottom
    }

    #[expect(dead_code)]
    fn offscreen(&self, b: [f64; 4]) -> bool {
        b[2] < self.padding || b[0] >= self.screen_right || b[3] < self.padding || b[1] > self.screen_bottom
    }

    fn insert(&mut self, b: [f64; 4], mode: Overlap, group: u32, ignore: bool) {
        if ignore { &mut self.ignored } else { &mut self.grid }.insert(mode, group, b);
    }
}

/// Where a variable-anchor label was placed (`VariableOffset`).
#[derive(Debug, Clone, PartialEq)]
pub struct VariableOffset {
    pub text_offset: P,
    pub width: f64,
    pub height: f64,
    pub anchor: &'static str,
    pub text_box_scale: f64,
}

/// Placement result of one symbol instance.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InstancePlacement {
    /// Animated opacity for text and icon, or None for static rendering.
    pub fade: Option<[f32; 2]>,
    /// Distinguish fading out from fading in at the same opacity.
    pub outgoing: [bool; 2],
    pub text: bool,
    pub icon: bool,
    pub variable: Option<Box<VariableOffset>>,
    /// Writing mode the text was placed in.
    pub orientation: Option<WritingMode>,
    /// Column and row of the label's top left character cell.
    #[cfg(feature = "scene-capture")]
    pub cell: Option<[usize; 2]>,
}

/// What GL JS's collision debug overlay draws for one symbol instance (`storeCollisionData`).
#[derive(Debug, Clone, Default)]
pub struct CollisionDebug {
    /// Text box (`[x1, y1, x2, y2]`) and whether it isn't the one in use.
    pub text: Option<([f64; 4], bool)>,
    pub icon: Option<([f64; 4], bool)>,
    pub text_placed: bool,
    pub icon_placed: bool,
    /// Circles (x, y, r) along a line label's path, and whether one collided.
    pub circles: Vec<[f64; 3]>,
    pub collided: bool,
}

/// Per-tile projection for collision boxes (CSS px, shifted by the viewport padding).
pub struct TileProjection {
    screen_points: bool,
    padding: f64,
    origin: P,
    scale: f64,
    transform: crate::tile::Transform,
    /// Certified screen-space quad over `[-SMOOTH_BUFFER, EXTENT + SMOOTH_BUFFER]` for smooth
    /// non-globe projected tiles that do not cross the antimeridian.
    quad: Option<crate::render::TileScreenQuad>,
}

impl TileProjection {
    pub fn new(ctx: &Ctx, tile: &crate::tile::RenderTile, padding: f64) -> TileProjection {
        let quad = ctx
            .transform
            .warp()
            .filter(|w| !w.perspective_marks() && w.world_range(tile).is_none())
            .and_then(|_| ctx.tile_screen_quad(tile));
        TileProjection {
            screen_points: false,
            padding,
            origin: ctx.tile_origin(tile),
            scale: ctx.tile_px(tile) / EXTENT,
            transform: ctx.transform.clone(),
            quad,
        }
    }

    pub(crate) fn for_bucket(ctx: &Ctx, bucket: &SymbolBucket, padding: f64) -> Self {
        if bucket.screen_points {
            return Self {
                screen_points: true,
                padding,
                origin: [0.; 2],
                scale: 1.,
                transform: ctx.transform.clone(),
                quad: None,
            };
        }
        Self::new(ctx, &bucket.tile, padding)
    }

    /// Tile units → world CSS px.
    #[inline(always)]
    fn world(&self, p: P) -> P {
        [self.origin[0] + p[0] * self.scale, self.origin[1] + p[1] * self.scale]
    }

    /// Whether a tile point is on the map (see `Transform::in_domain`).
    #[inline(always)]
    pub fn in_domain(&self, p: P) -> bool {
        if self.screen_points {
            return true;
        }
        if self.quad.is_some()
            && (-crate::render::SMOOTH_BUFFER..=EXTENT + crate::render::SMOOTH_BUFFER).contains(&p[0])
            && (-crate::render::SMOOTH_BUFFER..=EXTENT + crate::render::SMOOTH_BUFFER).contains(&p[1])
        {
            return self.transform.warp().is_none_or(|w| w.within_branch(self.world(p)[0] / self.transform.world_size));
        }
        self.transform.in_domain(self.world(p))
    }

    /// Tile units → CSS px of the collision grid.
    #[inline(always)]
    pub fn project(&self, p: P) -> P {
        if self.screen_points {
            return p.map(|v| v + self.padding);
        }
        let s = match self.quad {
            Some(q)
                if (-crate::render::SMOOTH_BUFFER..=EXTENT + crate::render::SMOOTH_BUFFER).contains(&p[0])
                    && (-crate::render::SMOOTH_BUFFER..=EXTENT + crate::render::SMOOTH_BUFFER).contains(&p[1]) =>
            {
                q.eval(p)
            }
            _ => self.transform.world_to_screen(self.world(p)),
        };
        let r = self.transform.pixel_ratio;
        [s[0] / r + self.padding, s[1] / r + self.padding]
    }

    /// On a globe: `(dist_ratio, perspective_ratio, occluded, pitched_correction)` at tile point `p`.
    #[inline(always)]
    fn globe_perspective(&self, p: P) -> Option<(f64, f64, bool, f64)> {
        let warp = self.transform.warp().filter(|w| w.perspective_marks())?;
        let w = self.world(p);
        let m = [w[0] / self.transform.world_size, w[1] / self.transform.world_size];
        let (dist_ratio, occluded, corr) = warp.globe_perspective_info(m);
        let persp_ratio = (0.5 + 0.5 * dist_ratio).clamp(0.0, 4.0);
        Some((dist_ratio, persp_ratio, occluded, corr))
    }

    /// Tile units raised by `height_m` meters → `(grid_px, dist_ratio, persp_ratio, occluded, pitched_corr)`.
    #[inline]
    fn project_elevated(&self, p: P, height_m: f64, absolute: bool) -> (P, f64, f64, bool, f64) {
        if self.screen_points {
            return (p.map(|v| v + self.padding), 1.0, 1.0, false, 1.0);
        }
        let (s, dist_ratio, occluded, corr) =
            self.transform.world_to_screen_elevated(self.world(p), height_m, absolute);
        let persp_ratio = (0.5 + 0.5 * dist_ratio).clamp(0.0, 4.0);
        let r = self.transform.pixel_ratio;
        ([s[0] / r + self.padding, s[1] / r + self.padding], dist_ratio, persp_ratio, occluded, corr)
    }
}

/// The axes of a box turned by an angle given by its sine and cosine.
fn turned_axes((sin, cos): (f64, f64)) -> [P; 2] {
    [[cos, sin], [-sin, cos]]
}

/// The corners and edge midpoints of a collision box scaled by `m` around `origin`. `axes` are those of the box, and
/// `turn` is the sine and cosine of the angle of its shift.
fn box_outline(b: &CollisionBox, m: f64, origin: P, axes: [P; 2], turn: (f64, f64), shift: Option<P>) -> [P; 8] {
    let [mut x, mut y] = origin;
    if let Some(s) = shift {
        let (sin, cos) = turn;
        x += cos * s[0] * m - sin * s[1] * m;
        y += sin * s[0] * m + cos * s[1] * m;
    }
    let (x1, x2, y1, y2) = (f64::from(b.x1) * m, f64::from(b.x2) * m, f64::from(b.y1) * m, f64::from(b.y2) * m);
    let (xh, yh) = ((x1 + x2) / 2.0, (y1 + y2) / 2.0);
    [[x1, y1], [xh, y1], [x2, y1], [x2, yh], [x2, y2], [xh, y2], [x1, y2], [x1, yh]]
        .map(|o| [x + axes[0][0] * o[0] + axes[1][0] * o[1], y + axes[0][1] * o[0] + axes[1][1] * o[1]])
}

fn bounds(points: impl IntoIterator<Item = P>) -> [f64; 4] {
    let none = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    points.into_iter().fold(none, |b, p| [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])])
}

/// `calculateVariableLayoutShift`.
pub fn variable_layout_shift(anchor: &str, width: f64, height: f64, text_offset: P, text_box_scale: f64) -> P {
    let (h, v) = shaping::anchor_alignment(anchor);
    [-(h - 0.5) * width + text_offset[0] * text_box_scale, -(v - 0.5) * height + text_offset[1] * text_box_scale]
}

#[derive(PartialEq)]
struct BoxParams {
    text_pixel_ratio: f64,
    rotate_with_map: bool,
    pitch_with_map: bool,
    translation: P,
}

/// One symbol layer's buckets, as handed to placement.
pub struct LayerBuckets<'a> {
    pub layer: &'a Layer,
    pub buckets: &'a [Rc<SymbolBucket>],
    /// Collision group (0 = collides across sources).
    pub group: u32,
    /// Keep the collision geometry for the debug overlay (`showCollisionBoxes`).
    pub debug: bool,
}

/// `IntersectStatus`: which tile borders a box crosses (`flags`: 1 horizontal, 2 vertical), and
/// the shorter of the two parts a border cuts it into.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Intersect {
    flags: u8,
    min_section: i32,
}

/// `intersectsTileEdges` (with its quirk: a box crossing only a horizontal border keeps a
/// section length of 0).
fn intersects_edges(b: [f64; 4], e: [f64; 4]) -> Intersect {
    let mut r = Intersect::default();
    let mut m = (e[0] - b[0]).min(b[2] - e[0]) as i32;
    if m <= 0 {
        m = (e[2] - b[0]).min(b[2] - e[2]) as i32;
    }
    if m > 0 {
        r.flags |= 2;
        r.min_section = m;
    }
    let mut m = (e[1] - b[1]).min(b[3] - e[1]) as i32;
    if m <= 0 {
        m = (e[3] - b[1]).min(b[3] - e[3]) as i32;
    }
    if m > 0 {
        r.flags |= 1;
        r.min_section = r.min_section.min(m);
    }
    r
}

/// `isInsideTile`.
fn inside_tile(b: [f64; 4], e: [f64; 4]) -> bool {
    b[0] >= e[0] && b[1] >= e[1] && b[2] < e[2] && b[3] < e[3]
}

/// A tile view (`View::tiled`; Native's `TilePlacement`): the view is one tile of a grid of equal views
/// placed independently. Point labels crossing a tile border are placed first, in an order both
/// tiles agree on, so that each tile keeps the same of them.
struct TileState {
    /// The view's border in grid px.
    borders: [f64; 4],
    /// The borders of the views above, below, left and right.
    neighbors: [[f64; 4]; 4],
    /// The first pass (`populateIntersections`).
    populate: bool,
    /// `currentIntersectionPriority`: the bucket part being placed in the first pass.
    priority: usize,
}

impl TileState {
    fn new(t: &crate::tile::Transform, padding: f64) -> TileState {
        let m = t.margin();
        let (w, h) = (t.width - 2.0 * m, t.height - 2.0 * m);
        let (x, y) = (padding + m, padding + m);
        let b = [x, y, x + w, y + h];
        let at = |dx: f64, dy: f64| [b[0] + dx, b[1] + dy, b[2] + dx, b[3] + dy];
        TileState {
            borders: b,
            neighbors: [at(0.0, -h), at(0.0, h), at(-w, 0.0), at(w, 0.0)],
            populate: true,
            priority: 0,
        }
    }

    /// Crossing of the view's border, or else of a neighbor's (a label crossing a neighbor's
    /// border is placed first there, and may hide one crossing this view's).
    fn intersects(&self, b: [f64; 4]) -> Intersect {
        let mut r = intersects_edges(b, self.borders);
        for n in &self.neighbors {
            if r.flags != 0 {
                break;
            }
            r = intersects_edges(b, *n);
        }
        r
    }

    /// `symbolIntersectsTileEdges`, for the text and icon box of a label.
    fn intersects_label(&self, [text, icon]: [Option<[f64; 4]>; 2]) -> Intersect {
        let mut r = text.map_or_else(Intersect::default, |b| self.intersects(b));
        if let Some(b) = icon {
            let ri = self.intersects(b);
            r.flags |= ri.flags;
            r.min_section = r.min_section.max(ri.min_section);
        }
        r
    }
}

/// Tiles of a layer's buckets, by (overscaled z, wrap, x, y).
type OwnedTiles = crate::hash::HashSet<(u8, i32, u32, u32)>;

/// Accepted collision geometry in CSS pixels relative to the camera center.
pub type QueryBoxes = Vec<(usize, QueryBox)>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QueryBox {
    pub bounds: [f64; 4],
    pub circle: bool,
    /// `text-pitch-alignment` or `icon-pitch-alignment` is `map`.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) lies: bool,
}

/// What placement decided, by layer and bucket.
pub(crate) struct Outcome {
    /// Of each instance.
    pub(crate) placements: Vec<Vec<Vec<InstancePlacement>>>,
    /// Of each instance, when any layer enables `debug`.
    pub(crate) debug: Vec<Vec<Vec<Option<CollisionDebug>>>>,
    #[cfg(feature = "gpu-prototype")]
    pub(crate) shown: Vec<Shown>,
}

/// By bucket, the instances that show their text or icon, in ascending order.
#[cfg(feature = "gpu-prototype")]
pub(crate) type Shown = Vec<Vec<u32>>;

/// Place all symbol layers (top-most first). `near_only` leaves out labels that are too far from the
/// view to find room or to take it from others. The outcome is the same, but a table of their
/// places stays with each bucket, and neither debug geometry nor reports mention them.
pub(crate) fn place(
    ctx: &Ctx,
    layers: &[LayerBuckets],
    inputs: &Inputs,
    scratch: &mut Option<CollisionIndex>,
    queries: &mut [Vec<QueryBoxes>],
    near_only: bool,
) -> Outcome {
    let t = ctx.transform;
    let tiled = inputs.tiled;
    let padding = viewport_padding(tiled);
    // The grid cells keep their capacity from the previous placement on this renderer.
    let mut index = CollisionIndex::reuse(scratch.take(), t.width, t.height, padding);
    let mut out: Vec<Vec<Vec<InstancePlacement>>> = layers
        .iter()
        .map(|l| l.buckets.iter().map(|b| vec![InstancePlacement::default(); b.instances.len()]).collect())
        .collect();
    #[cfg(feature = "gpu-prototype")]
    let mut shown: Vec<Shown> = layers.iter().map(|l| vec![Vec::new(); l.buckets.len()]).collect();
    let mut debug_out: Vec<Vec<Vec<Option<CollisionDebug>>>> =
        if layers.iter().any(|l| l.debug) {
            layers
                .iter()
                .map(|l| {
                    if l.debug { l.buckets.iter().map(|b| vec![None; b.instances.len()]).collect() } else { Vec::new() }
                })
                .collect()
        } else {
            Vec::new()
        };
    let plans: Vec<Plan> = layers
        .iter()
        .zip(&inputs.layers)
        .map(|(lb, inputs)| {
            let res = &inputs.as_ref()?.resolved;
            // Tiles in placement order: higher zoom first, then wrap, z, x, y.
            let mut order: Vec<usize> = (0..lb.buckets.len()).collect();
            let key = |i: usize| {
                let tl = &lb.buckets[i].tile;
                (std::cmp::Reverse(tl.overscaled_z), tl.wrap, tl.overscaled_z, tl.canonical.x, tl.canonical.y)
            };
            crate::sort_usize_by(&mut order, |a, b| key(a).cmp(&key(b)));
            // Bucket parts: whole buckets, or sort-key ranges sorted across tiles.
            let mut parts: Vec<(f64, usize, usize, usize)> = Vec::new();
            for &bi in &order {
                let b = &lb.buckets[bi];
                if res.sort_by_key {
                    parts.extend(b.sort_key_ranges.iter().map(|r| (r.0, bi, r.1, r.2)));
                } else {
                    parts.push((0.0, bi, 0, b.instances.len()));
                }
            }
            if res.sort_by_key {
                crate::sort_cold_by(&mut parts, |a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
            }
            Some((res, parts))
        })
        .collect();
    // A tile view keeps the anchors in each tile's buffer; a tile drawn with its neighbor leaves
    // the neighbor's labels to it.
    let owned: Vec<OwnedTiles> = layers
        .iter()
        .map(|lb| {
            if !tiled {
                return OwnedTiles::default();
            }
            lb.buckets
                .iter()
                .map(|b| (b.tile.overscaled_z, b.tile.wrap, b.tile.canonical.x, b.tile.canonical.y))
                .collect()
        })
        .collect();
    let mut placers: crate::hash::HashMap<(usize, usize), BucketPlacer> = Default::default();
    let placer = |li: usize, bi: usize| -> BucketPlacer {
        let LayerInputs { resolved, buckets } = inputs.layers[li].as_ref().expect("a layer with buckets");
        let mut p = BucketPlacer::new(ctx, resolved, &layers[li].buckets[bi], &buckets[bi].1, &owned[li], tiled);
        p.filter = layers[li].layer.placement_filter();
        p
    };
    let mut tile = tiled.then(|| TileState::new(t, padding));
    let mut hidden = Vec::new();
    // The instances of each bucket that the second pass leaves out (tile views only).
    let mut done: Vec<Vec<Vec<bool>>> = if tiled {
        layers.iter().map(|l| l.buckets.iter().map(|b| vec![false; b.instances.len()]).collect()).collect()
    } else {
        Vec::new()
    };
    if let Some(ts) = &mut tile {
        // Point labels crossing a tile border, by bucket part (`priority`), then crossing both
        // borders, the longer cut-off part, the anchor and the text. A bucket part is a layer's
        // labels with one sort key, in all its tiles: the order does not depend on the tile
        // holding a label, so that a tile drawn with its neighbors (a margin) places the same
        // labels as alone, where they come from its buffer.
        let mut labels: Vec<Candidate> = Vec::new();
        let mut intersections: Vec<(usize, Intersect, usize)> = Vec::new();
        let mut can_skip = can_skip_far(ctx, layers, &plans, queries);
        let mut part: Option<(usize, f64)> = None;
        for li in (0..layers.len()).rev() {
            let Some((res, parts)) = &plans[li] else { continue };
            if res.placement != "point" {
                continue;
            }
            for &(key, bi, start, end) in parts {
                let p = placers.entry((li, bi)).or_insert_with(|| placer(li, bi));
                // Per bucket, as Native (`symbol-avoid-edges` may depend on the tile's zoom).
                if p.settings.avoid_edges.is_some() {
                    continue;
                }
                if part.is_some_and(|q| q != (li, key)) {
                    ts.priority += 1;
                }
                part = Some((li, key));
                for i in p.order(start, end) {
                    if p.skipped(i) {
                        continue;
                    }
                    let boxes = p.first_boxes(i);
                    let s = ts.intersects_label(boxes);
                    if s.flags != 0 {
                        intersections.push((ts.priority, s, labels.len()));
                    }
                    let area = if can_skip { p.reach(i, boxes) } else { None };
                    can_skip &= area.is_some();
                    let area = area.unwrap_or_default();
                    labels.push(Candidate {
                        at: (li, bi, i),
                        area,
                        drawn: can_skip && (touch(area, ts.borders) || touch(p.drawn_area(i), ts.borders)),
                        second: s.flags == 0 || p.has_variable_anchors,
                    });
                }
            }
        }
        // The label text (Native compares hashes of it), only for the labels crossing a border.
        let mut keyed: Vec<_> = intersections
            .into_iter()
            .map(|x| {
                let (li, bi, i) = labels[x.2].at;
                let b = &layers[li].buckets[bi];
                let inst = &b.instances[i];
                let text: &str = &b.features[inst.feature].text;
                // In world px: the anchors of tiles drawn together compare as in one tile.
                (x, placers[&(li, bi)].proj.world(inst.anchor), text)
            })
            .collect();
        crate::sort_cold_by(&mut keyed, |(a, aa, at), (b, ba, bt)| {
            a.0.cmp(&b.0)
                .then(b.1.flags.cmp(&a.1.flags))
                .then(b.1.min_section.cmp(&a.1.min_section))
                .then(aa[1].total_cmp(&ba[1]))
                .then(aa[0].total_cmp(&ba[0]))
                .then(at.cmp(bt))
        });
        let first: Vec<(usize, usize)> = keyed.into_iter().map(|((priority, _, l), ..)| (priority, l)).collect();
        if can_skip {
            hidden = skip_far(&labels, &first, ts.borders, &mut done);
        }
        for (priority, l) in first {
            ts.priority = priority;
            let (li, bi, i) = labels[l].at;
            if done[li][bi][i] {
                continue;
            }
            let p = &placers[&(li, bi)];
            let debug_slot = debug_out.get_mut(li).and_then(|l| l.get_mut(bi)).map(|b| &mut b[i]);
            let query = queries.get_mut(li).map(|b| &mut b[bi]);
            #[cfg(feature = "label-reports")]
            index.begin((li, bi, i));
            let placed = p.place_symbol(i, &mut index, &mut out[li][bi][i], debug_slot, query, Some(ts));
            // Labels with variable anchors try their other anchors in the second pass.
            if !placed && p.has_variable_anchors {
                continue;
            }
            done[li][bi][i] = true;
            #[cfg(feature = "gpu-prototype")]
            if placed {
                shown[li][bi].push(i as u32);
            }
        }
        ts.populate = false;
    }
    for li in (0..layers.len()).rev() {
        let Some((_, parts)) = &plans[li] else { continue };
        for &(_, bi, start, end) in parts {
            let p = placers.entry((li, bi)).or_insert_with(|| placer(li, bi));
            let near = if near_only { p.near() } else { None };
            for i in p.order(start, end) {
                if near.is_some_and(|(spots, area)| spots.outside(i, area)) {
                    continue;
                }
                if !tiled || !done[li][bi][i] {
                    let debug_slot = debug_out.get_mut(li).and_then(|l| l.get_mut(bi)).map(|b| &mut b[i]);
                    let query = queries.get_mut(li).map(|b| &mut b[bi]);
                    #[cfg(feature = "label-reports")]
                    index.begin((li, bi, i));
                    let placed = p.place_symbol(i, &mut index, &mut out[li][bi][i], debug_slot, query, tile.as_ref());
                    #[cfg(feature = "gpu-prototype")]
                    if placed {
                        shown[li][bi].push(i as u32);
                    }
                    #[cfg(not(feature = "gpu-prototype"))]
                    let _ = placed;
                }
            }
        }
    }
    for (li, bi, i) in hidden {
        let placed = &mut out[li][bi][i];
        (placed.text, placed.icon) = (false, false);
        #[cfg(feature = "gpu-prototype")]
        shown[li][bi].retain(|&s| s as usize != i);
    }
    #[cfg(feature = "gpu-prototype")]
    shown.iter_mut().flatten().for_each(|s| s.sort_unstable());
    *scratch = Some(index);
    Outcome {
        placements: out,
        debug: debug_out,
        #[cfg(feature = "gpu-prototype")]
        shown,
    }
}

/// A point label in a tile view, in the order of the second pass.
struct Candidate {
    /// Layer, bucket and instance.
    at: (usize, usize, usize),
    /// All it can take up, see `BucketPlacer::reach`.
    area: [f64; 4],
    /// Whether it can be seen in the tile.
    drawn: bool,
    /// Whether the second pass may place it (it does not cross a border, or has other anchors).
    second: bool,
}

type Plan<'a> = Option<(&'a Resolved, Vec<(f64, usize, usize, usize)>)>;

/// Whether the labels far from a tile can be left out: nothing else reads them, and no label
/// follows a line across the border.
fn can_skip_far(ctx: &Ctx, layers: &[LayerBuckets], plans: &[Plan], queries: &[Vec<QueryBoxes>]) -> bool {
    #[cfg(feature = "scene-capture")]
    if ctx.cells.is_some() {
        return false;
    }
    queries.is_empty()
        && !ctx.transform.warp().is_some_and(|w| w.perspective_marks())
        && layers.iter().zip(plans).all(|(l, plan)| {
            let follows_line = plan.as_ref().is_some_and(|(res, _)| res.placement == "line-center");
            !l.debug && !(follows_line && l.buckets.iter().any(|b| !b.instances.is_empty()))
        })
}

/// Whether two areas overlap or nearly do.
fn touch(a: [f64; 4], b: [f64; 4]) -> bool {
    const BY: f64 = 2.0;
    a[0] <= b[2] + BY && a[2] >= b[0] - BY && a[1] <= b[3] + BY && a[3] >= b[1] - BY
}

/// Mark the labels that neither reach the tile nor can hide one that does as done. A tile keeps
/// the labels of its neighbors, and most of them lie far outside. `first`: the labels of the
/// first pass, as (priority, label). Returns the labels to place but not to draw.
///
/// A label only hides labels placed after it that it overlaps. Going backwards, keep each label
/// that touches the tile or a label kept before.
fn skip_far(
    labels: &[Candidate],
    first: &[(usize, usize)],
    tile: [f64; 4],
    done: &mut [Vec<Vec<bool>>],
) -> Vec<(usize, usize, usize)> {
    labels.iter().for_each(|l| done[l.at.0][l.at.1][l.at.2] = true);
    let mut kept: Vec<[f64; 4]> = Vec::new();
    let mut union = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    let mut hidden = Vec::new();
    let second = labels.iter().filter(|l| l.second);
    for &Candidate { at, area, drawn, .. } in first.iter().map(|&(_, l)| &labels[l]).chain(second).rev() {
        if !drawn && (kept.is_empty() || !touch(area, union) || !kept.iter().any(|&k| touch(area, k))) {
            continue;
        }
        // Two labels inside the tile need no check against each other.
        if !inside_tile(area, tile) {
            kept.push(area);
            union[0] = union[0].min(area[0]);
            union[1] = union[1].min(area[1]);
            union[2] = union[2].max(area[2]);
            union[3] = union[3].max(area[3]);
        }
        done[at.0][at.1][at.2] = false;
        if !drawn {
            hidden.push(at);
        }
    }
    hidden
}

/// All that placement reads apart from the contents of the buckets, which their ids stand for, and
/// global options of the renderer. Equal inputs place labels equally.
#[derive(PartialEq)]
pub(crate) struct Inputs {
    pitch: f64,
    camera: Transform,
    tiled: bool,
    layers: Vec<Option<LayerInputs>>,
}

/// Inputs of a layer that has buckets.
#[derive(PartialEq)]
struct LayerInputs {
    resolved: Resolved,
    buckets: Vec<(u64, Settings)>,
}

impl Inputs {
    pub(crate) fn new(ctx: &Ctx, layers: &[LayerBuckets], tiled: bool) -> Self {
        let borders = tiled.then(|| TileState::new(ctx.transform, viewport_padding(tiled)).borders);
        let layers = layers
            .iter()
            .map(|lb| {
                let first_tile = &lb.buckets.first()?.tile;
                let resolved = Resolved::for_view(lb.layer, ctx, first_tile);
                // Paint translations depend only on the current camera zoom, not the tile.
                let text_translate = ctx.translate(lb.layer, "text", first_tile);
                let icon_translate = ctx.translate(lb.layer, "icon", first_tile);
                let mut cached_zoom: Option<(u8, ZoomSettings)> = None;
                let buckets = lb
                    .buckets
                    .iter()
                    .map(|b| {
                        let z = b.tile.overscaled_z;
                        let zs = match &cached_zoom {
                            Some((cz, zs)) if *cz == z => *zs,
                            _ => {
                                let zs = ZoomSettings::new(ctx, lb.layer, &resolved, z, tiled);
                                cached_zoom = Some((z, zs));
                                zs
                            }
                        };
                        (b.id, Settings::new(ctx, lb, &resolved, b, &zs, text_translate, icon_translate, borders))
                    })
                    .collect();
                Some(LayerInputs { resolved, buckets })
            })
            .collect();
        Self { pitch: ctx.pitch, camera: ctx.transform.clone(), tiled, layers }
    }
}

fn viewport_padding(tiled: bool) -> f64 {
    if tiled { TILE_VIEWPORT_PADDING } else { VIEWPORT_PADDING }
}

/// Layout-zoom placement properties shared by all buckets of a layer at one `overscaled_z`.
#[derive(Clone, Copy)]
struct ZoomSettings {
    text_optional: bool,
    icon_optional: bool,
    text_mode: Overlap,
    icon_mode: Overlap,
    has_icon_text_fit: bool,
    text_ignore: bool,
    icon_ignore: bool,
    text_padding: f64,
    keep_upright: bool,
    avoid_edges: bool,
}

impl ZoomSettings {
    fn new(ctx: &Ctx, layer: &Layer, res: &Resolved, overscaled_z: u8, tiled: bool) -> Self {
        use crate::expression::style::Layout as K;
        let names = ctx.images.names();
        let lookup = |name: &str| names.contains(name);
        let eval_ctx = ctx.eval_context(overscaled_z as f64).with_image_lookup(&lookup);
        let lay = |key: K| layer.layout(key).evaluate(&eval_ctx);
        // Not `line-center` (Native's `getAvoidEdges`): those are placed in the second pass and may
        // be cut at the border.
        let avoid_edges = tiled && (res.placement == "line" || lay(K::SymbolAvoidEdges).is_truthy());
        Self {
            text_optional: lay(K::TextOptional).is_truthy(),
            icon_optional: lay(K::IconOptional).is_truthy(),
            text_mode: Overlap::from(overlap_mode_in(layer, &eval_ctx, K::TextOverlap)),
            icon_mode: Overlap::from(overlap_mode_in(layer, &eval_ctx, K::IconOverlap)),
            has_icon_text_fit: lay(K::IconTextFit).as_str().is_some_and(|s| s != "none"),
            text_ignore: lay(K::TextIgnorePlacement).is_truthy(),
            icon_ignore: lay(K::IconIgnorePlacement).is_truthy(),
            text_padding: num(&lay(K::TextPadding)),
            keep_upright: lay(K::TextKeepUpright).is_truthy(),
            avoid_edges,
        }
    }
}

/// A bucket's placement settings (`PlacementContext`).
#[derive(PartialEq)]
struct Settings {
    text_optional: bool,
    icon_optional: bool,
    text_mode: Overlap,
    icon_mode: Overlap,
    always_show_text: bool,
    always_show_icon: bool,
    has_icon_text_fit: bool,
    text_ignore: bool,
    icon_ignore: bool,
    group: u32,
    text_padding: f64,
    keep_upright: bool,
    text_params: BoxParams,
    icon_params: BoxParams,
    /// `getAvoidEdges`: in a tile view, `symbol-placement: line` labels and `symbol-avoid-edges` stay inside the tile.
    avoid_edges: Option<[f64; 4]>,
    debug: bool,
    height_anchor_absolute: bool,
    height_offset_const: Option<f64>,
    is_point: bool,
}

impl Settings {
    #[expect(clippy::too_many_arguments)]
    fn new(
        ctx: &Ctx,
        lb: &LayerBuckets,
        res: &Resolved,
        bucket: &SymbolBucket,
        zs: &ZoomSettings,
        text_translate: P,
        icon_translate: P,
        borders: Option<[f64; 4]>,
    ) -> Self {
        let tile = bucket.tile;
        let has_text_data = !bucket.text.is_empty();
        let has_icon_data = !bucket.icon.is_empty();
        let overscale = 2f64.powi(tile.overscaled_z as i32 - tile.canonical.z as i32);
        let to_tile = EXTENT / ctx.tile_px(&tile);
        let text_pixel_ratio = 512.0 * overscale / EXTENT;
        let params = |translation: P, rotate_with_map: bool, pitch_with_map: bool| BoxParams {
            text_pixel_ratio,
            rotate_with_map,
            pitch_with_map,
            translation: [translation[0] * to_tile, translation[1] * to_tile],
        };
        Self {
            text_optional: zs.text_optional,
            icon_optional: zs.icon_optional,
            text_mode: zs.text_mode,
            icon_mode: zs.icon_mode,
            always_show_text: zs.text_mode == Overlap::Always
                && (zs.icon_mode == Overlap::Always || !has_icon_data || zs.icon_optional),
            always_show_icon: zs.icon_mode == Overlap::Always
                && (zs.text_mode == Overlap::Always || !has_text_data || zs.text_optional),
            has_icon_text_fit: zs.has_icon_text_fit,
            text_ignore: zs.text_ignore,
            icon_ignore: zs.icon_ignore,
            group: lb.group,
            text_padding: zs.text_padding,
            keep_upright: zs.keep_upright,
            text_params: params(
                text_translate,
                res.text_rotation_alignment == "map",
                res.text_pitch_alignment == "map",
            ),
            icon_params: params(
                icon_translate,
                res.icon_rotation_alignment == "map",
                res.icon_pitch_alignment == "map",
            ),
            avoid_edges: zs.avoid_edges.then(|| borders.expect("tiled placement borders")),
            debug: lb.debug,
            height_anchor_absolute: res.height_anchor_absolute,
            height_offset_const: res.height_offset_const,
            is_point: res.placement == "point",
        }
    }
}

struct BucketPlacer<'a> {
    filter: Option<&'a crate::expression::Expression>,
    ctx: &'a Ctx<'a>,
    bucket: &'a SymbolBucket,
    settings: &'a Settings,
    owned: &'a OwnedTiles,
    tiled: bool,
    /// `symbol-z-order: viewport-y`: the bucket's instances in placement order, sorted once.
    viewport_y: Option<std::cell::OnceCell<Rc<[usize]>>>,
    proj: TileProjection,
    has_variable_anchors: bool,
}

impl<'a> BucketPlacer<'a> {
    fn new(
        ctx: &'a Ctx<'a>,
        res: &Resolved,
        bucket: &'a SymbolBucket,
        settings: &'a Settings,
        owned: &'a OwnedTiles,
        tiled: bool,
    ) -> Self {
        BucketPlacer {
            filter: None,
            ctx,
            bucket,
            settings,
            owned,
            tiled,
            viewport_y: (res.z_order == "viewport-y").then(std::cell::OnceCell::new),
            proj: TileProjection::for_bucket(ctx, bucket, viewport_padding(tiled)),
            // Only read in these cases.
            has_variable_anchors: (tiled || settings.debug)
                && bucket.instances.iter().any(|i| !i.anchor_offsets.is_empty()),
        }
    }

    /// Where an anchor must be, in tile units, for its label to reach the collision grid. `None` if
    /// labels outside it matter too.
    fn near(&self) -> Option<(&'a super::nearby::Spots, [f32; 4])> {
        let (t, set) = (self.ctx.transform, self.settings);
        // A label that always shows is drawn wherever it is.
        if self.tiled || set.debug || set.always_show_text || set.always_show_icon || t.warp().is_some() {
            return None;
        }
        let (proj, spots) = (&self.proj, self.bucket.spots());
        let ([x1, y1], [x2, y2]) = ([-proj.padding; 2], [t.width + proj.padding, t.height + proj.padding]);
        let corners = [[x1, y1], [x2, y1], [x2, y2], [x1, y2]].map(|p| {
            let w = t.screen_to_world(p.map(|v| v * t.pixel_ratio));
            [0, 1].map(|k| (w[k] - proj.origin[k]) / proj.scale)
        });
        let b = bounds(corners);
        // Two pixels more than needed, for rounding.
        let reach = (spots.reach() * set.text_params.text_pixel_ratio + 2.) / proj.scale;
        let [a, c] = [set.text_params.translation, set.icon_params.translation];
        let low = [0, 1].map(|k| (b[k] - reach - a[k].max(c[k])) as f32);
        let high = [0, 1].map(|k| (b[k + 2] + reach - a[k].min(c[k])) as f32);
        Some((spots, [low[0], low[1], high[0], high[1]]))
    }

    /// Instances of the part `start..end` in placement order.
    fn order(&self, start: usize, end: usize) -> impl Iterator<Item = usize> + '_ {
        let sorted = self
            .viewport_y
            .as_ref()
            .map(|cell| cell.get_or_init(|| sorted_symbol_indexes(self.bucket, self.ctx.transform.heading_rad())));
        let range = if sorted.is_some() { 0..0 } else { start..end };
        sorted.into_iter().flat_map(|v| v.iter().rev().copied()).chain(range)
    }

    /// A tile view: an anchor in the buffer of this tile whose own tile is placed too.
    fn skipped(&self, i: usize) -> bool {
        if !self.tiled {
            return false;
        }
        let a = self.bucket.instances[i].anchor;
        let (dx, dy) = ((a[0] / EXTENT).floor() as i64, (a[1] / EXTENT).floor() as i64);
        if dx == 0 && dy == 0 {
            return false;
        }
        let t = &self.bucket.tile;
        let n = 1i64 << t.canonical.z;
        let y = t.canonical.y as i64 + dy;
        let x = t.wrap as i64 * n + t.canonical.x as i64 + dx;
        (0..n).contains(&y)
            && self.owned.contains(&(t.overscaled_z, x.div_euclid(n) as i32, x.rem_euclid(n) as u32, y as u32))
    }

    /// The text box (at the first variable anchor) and the icon box.
    fn first_boxes(&self, i: usize) -> [Option<[f64; 4]>; 2] {
        let inst = &self.bucket.instances[i];
        let first = inst.anchor_offsets.first();
        let scale = f64::from(inst.text_box_scale);
        let shift = |b: &CollisionBox| {
            first.map(|&(anchor, offset)| {
                variable_layout_shift(anchor, b.width(), b.height(), offset.map(f64::from), scale)
            })
        };
        let text = inst.text_box.as_ref().map(|b| self.project_box(inst, b, &self.settings.text_params, shift(b)));
        let icon = inst.icon_box.as_ref().map(|b| {
            let s = if self.settings.has_icon_text_fit && self.settings.icon_mode == Overlap::Never {
                shift(b)
            } else {
                None
            };
            self.project_box(inst, b, &self.settings.icon_params, s)
        });
        [text, icon]
    }

    /// The bounds of all boxes that placing instance `i` may try, including the `first_boxes`.
    /// `None` if they are not known.
    fn reach(&self, i: usize, first_boxes: [Option<[f64; 4]>; 2]) -> Option<[f64; 4]> {
        let inst = &self.bucket.instances[i];
        if inst.collision_circle_diameter.is_some() {
            return None;
        }
        let mut area: Option<[f64; 4]> = None;
        let mut known = true;
        let mut add = |b: [f64; 4]| {
            known &= b.iter().all(|v| v.is_finite());
            area = Some(area.map_or(b, |a| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]));
        };
        first_boxes.into_iter().flatten().for_each(&mut add);
        if !inst.anchor_offsets.is_empty() || inst.vertical_text_box.is_some() || inst.vertical_icon_box.is_some() {
            let icons = [&inst.icon_box, &inst.vertical_icon_box];
            for b in icons.into_iter().flatten() {
                add(self.project_box(inst, b, &self.settings.icon_params, None));
            }
            let scale = f64::from(inst.text_box_scale);
            for text in [&inst.text_box, &inst.vertical_text_box].into_iter().flatten() {
                add(self.project_box(inst, text, &self.settings.text_params, None));
                for &(anchor, offset) in &inst.anchor_offsets {
                    let s =
                        Some(variable_layout_shift(anchor, text.width(), text.height(), offset.map(f64::from), scale));
                    add(self.project_box(inst, text, &self.settings.text_params, s));
                    for b in icons.into_iter().flatten() {
                        add(self.project_box(inst, b, &self.settings.icon_params, s));
                    }
                }
            }
        }
        area.filter(|_| known)
    }

    /// The bounds of the glyphs and icons of instance `i`, wherever it is placed, in the same px
    /// as its boxes. They can lie outside the boxes: with a negative letter spacing, for one.
    fn drawn_area(&self, i: usize) -> [f64; 4] {
        let bucket = self.bucket;
        let inst = &bucket.instances[i];
        let zoom = self.ctx.transform.zoom;
        // How far any corner is from the anchor, as `draw_symbol` places them.
        let radius = |symbols: &[PlacedSymbol], size: &SizeData, unit: f64, which: &[Option<usize>]| {
            which.iter().flatten().fold(0.0f64, |radius, &s| {
                let sym = &symbols[s];
                let mut scale = size.shader_size(zoom, sym.size) * unit;
                let mut offset = 0;
                for p in bucket.quads.patches(sym.quads).into_iter().flatten() {
                    let [x, y] = p.min_font_scale;
                    scale = scale.max(f64::from(x.max(y)) / 256.0);
                    let [a, b] = [p.pixel_offset_tl, p.pixel_offset_br];
                    offset = [a[0], a[1], b[0], b[1]].iter().fold(offset, |m, v| m.max(v.unsigned_abs()));
                }
                let corners = bucket.quads(sym).iter().flat_map(|q| q.corners.as_flattened());
                let far = corners.fold(0, |m, v| m.max(v.unsigned_abs()));
                radius.max((f64::from(far) / 32.0 * scale + f64::from(offset) / 16.0) * std::f64::consts::SQRT_2)
            })
        };
        let [a, b, c] = inst.text;
        let texts = [a, b.filter(|_| b != a), c.filter(|_| c != a && c != b), inst.vertical_text];
        let mut r = radius(&bucket.text, &bucket.text_size, 1.0 / 24.0, &texts).max(radius(
            &bucket.icon,
            &bucket.icon_size,
            1.0,
            &[inst.icon, inst.vertical_icon],
        ));
        // Variable anchors shift the text, and an icon fitted to it.
        let size =
            texts.iter().flatten().next().map_or(0.0, |&s| bucket.text_size.shader_size(zoom, bucket.text[s].size));
        let mut shift = 0.0f64;
        let scale = f64::from(inst.text_box_scale);
        for &(anchor, offset) in &inst.anchor_offsets {
            for b in [&inst.text_box, &inst.vertical_text_box].into_iter().flatten() {
                let [x, y] = variable_layout_shift(anchor, b.width(), b.height(), offset.map(f64::from), scale);
                shift = shift.max(x.hypot(y) / scale * size / 24.0);
            }
        }
        r += shift;
        let height_m = self.height_offset(inst.feature);
        let elevated = height_m != 0.0 || self.settings.height_anchor_absolute;
        let at = |p: &BoxParams| {
            let a = [inst.anchor[0] + p.translation[0], inst.anchor[1] + p.translation[1]];
            if elevated {
                self.proj.project_elevated(a, height_m, self.settings.height_anchor_absolute).0
            } else {
                self.proj.project(a)
            }
        };
        let (t, i) = (at(&self.settings.text_params), at(&self.settings.icon_params));
        [t[0].min(i[0]) - r, t[1].min(i[1]) - r, t[0].max(i[0]) + r, t[1].max(i[1]) + r]
    }

    #[inline]
    fn height_offset(&self, feature: usize) -> f64 {
        if !self.settings.is_point {
            return 0.0;
        }
        match self.settings.height_offset_const {
            Some(v) => v,
            None => self.bucket.features[feature].height_offset(),
        }
    }

    /// `getProjectedCollisionBoundaries` at pitch 0 (with globe perspective & pitch-with-map).
    fn project_box(&self, inst: &SymbolInstance, b: &CollisionBox, p: &BoxParams, shift: Option<P>) -> [f64; 4] {
        self.box_at(self.anchor(inst, b), self.height_offset(inst.feature), b, p, shift).0
    }

    /// Returns `(aabb, occluded, perspective_ratio)`.
    #[cfg(test)]
    fn project_box_with_status(&self, b: &CollisionBox, p: &BoxParams, shift: Option<P>) -> ([f64; 4], bool, f64) {
        self.box_at(b.anchor_f64(), 0.0, b, p, shift)
    }

    fn anchor(&self, inst: &SymbolInstance, b: &CollisionBox) -> P {
        if self.bucket.screen_points { inst.anchor } else { b.anchor_f64() }
    }

    fn box_at(&self, at: P, height_m: f64, b: &CollisionBox, p: &BoxParams, shift: Option<P>) -> ([f64; 4], bool, f64) {
        let anchor = [at[0] + p.translation[0], at[1] + p.translation[1]];
        let absolute = self.settings.height_anchor_absolute;
        let elevated = height_m != 0.0 || absolute;
        let mut persp_ratio = 1.0;
        let pt = if elevated {
            let (pt, dist_ratio, ratio, occluded, pitched_corr) =
                self.proj.project_elevated(anchor, height_m, absolute);
            if occluded {
                return ([f64::NAN; 4], true, ratio);
            }
            if p.pitch_with_map && self.proj.transform.warp().is_some_and(|w| w.perspective_marks()) {
                let (aabb, visible) =
                    self.project_pitched_box(b, p, shift, anchor, height_m, absolute, dist_ratio, pitched_corr);
                return (aabb, !visible, ratio);
            }
            persp_ratio = ratio;
            pt
        } else {
            if let Some((dist_ratio, ratio, occluded, pitched_corr)) = self.proj.globe_perspective(anchor) {
                if occluded {
                    return ([f64::NAN; 4], true, ratio);
                }
                if p.pitch_with_map {
                    let (aabb, visible) =
                        self.project_pitched_box(b, p, shift, anchor, 0.0, false, dist_ratio, pitched_corr);
                    return (aabb, !visible, ratio);
                }
                persp_ratio = ratio;
            }
            self.proj.project(anchor)
        };
        let m = p.text_pixel_ratio * persp_ratio;
        if !p.rotate_with_map {
            let [sx, sy] = shift.map_or([0.0, 0.0], |s| [s[0] * m, s[1] * m]);
            let aabb = [
                pt[0] + sx + f64::from(b.x1) * m,
                pt[1] + sy + f64::from(b.y1) * m,
                pt[0] + sx + f64::from(b.x2) * m,
                pt[1] + sy + f64::from(b.y2) * m,
            ];
            return (aabb, false, persp_ratio);
        }
        // `_projectCollisionBox` with the screen direction of the tile's x axis.
        let east = if elevated {
            self.proj.project_elevated([anchor[0] + 1.0, anchor[1]], height_m, absolute).0
        } else {
            self.proj.project([anchor[0] + 1.0, anchor[1]])
        };
        let axis = if self.bucket.screen_points {
            (-self.ctx.transform.heading_rad()).sin_cos()
        } else {
            (east[1] - pt[1]).atan2(east[0] - pt[0]).sin_cos()
        };
        (bounds(box_outline(b, m, pt, turned_axes(axis), axis, shift)), false, persp_ratio)
    }

    /// A box that lies on the globe: its bounds on the screen, and whether any of it is visible.
    #[expect(clippy::too_many_arguments)]
    fn project_pitched_box(
        &self,
        b: &CollisionBox,
        p: &BoxParams,
        shift: Option<P>,
        anchor: P,
        height_m: f64,
        absolute: bool,
        dist_ratio: f64,
        pitched_corr: f64,
    ) -> ([f64; 4], bool) {
        let t = &self.proj.transform;
        let zoom_fraction = self.ctx.transform.zoom - self.bucket.tile.overscaled_z as f64;
        let mut scale = 2f64.powf(-zoom_fraction) * pitched_corr;
        if shift.is_none() {
            let pitch_ratio = 1.0 / dist_ratio.max(1e-6);
            scale *= (0.5 + 0.5 * pitch_ratio).clamp(0.0, 4.0);
        }
        let (axes, turn) = if p.rotate_with_map {
            ([[1., 0.], [0., 1.]], (0., 1.))
        } else {
            (super::ground_axes(self.ctx), (-t.heading_rad()).sin_cos())
        };
        let pure_globe = t.warp().filter(|w| w.globeness() == 1.);
        let inv_world = 1.0 / t.world_size;
        let inv_dpr = 1.0 / t.pixel_ratio;
        let elevated = height_m != 0.0 || absolute;
        let mut any_visible = false;
        let points = box_outline(b, scale, anchor, axes, turn, shift).into_iter().filter_map(|p| {
            let w = self.proj.world(p);
            // GL JS tests visibility separately from the bounds of all eight points.
            let (s, visible) = if elevated {
                let (s, _, occluded, _) = t.world_to_screen_elevated(w, height_m, absolute);
                (s, !occluded)
            } else {
                match pure_globe {
                    Some(warp) => warp.globe_pure_project_screen([w[0] * inv_world, w[1] * inv_world]),
                    None => (t.on_map(w)?, true),
                }
            };
            any_visible |= visible;
            Some(s.map(|v| v * inv_dpr + self.proj.padding)).filter(|s| s[0].is_finite() && s[1].is_finite())
        });
        let aabb = bounds(points);
        (aabb, any_visible)
    }

    /// `placeCollisionBox` at pitch 0. Returns (box, placeable, occluded).
    fn place_box(
        &self,
        inst: &SymbolInstance,
        index: &CollisionIndex,
        b: &CollisionBox,
        mode: Overlap,
        p: &BoxParams,
        shift: Option<P>,
    ) -> ([f64; 4], bool, bool) {
        const PERSPECTIVE_RATIO_CUTOFF: f64 = 0.6;
        let (bx, occluded, persp_ratio) =
            self.box_at(self.anchor(inst, b), self.height_offset(inst.feature), b, p, shift);
        #[cfg(feature = "label-reports")]
        {
            use super::trace::Reason;
            let trace = &index.grid.trace;
            trace.set_icon(std::ptr::eq(p, &self.settings.icon_params));
            if occluded || persp_ratio < PERSPECTIVE_RATIO_CUTOFF {
                trace.reject(Reason::Hidden);
            } else if self.settings.avoid_edges.is_some_and(|e| !inside_tile(bx, e)) {
                trace.reject(Reason::TileEdge);
            } else if !index.inside_grid(bx) {
                trace.reject(Reason::Outside);
            }
        }
        let placeable = !occluded
            && persp_ratio >= PERSPECTIVE_RATIO_CUTOFF
            && self.settings.avoid_edges.is_none_or(|e| inside_tile(bx, e))
            && index.inside_grid(bx)
            && (mode == Overlap::Always || !index.grid.hit_test(bx, mode, self.settings.group));
        (bx, placeable, occluded)
    }

    /// Places a text box. In character cells it snaps to them first, so that collisions, feature
    /// queries and the drawn label agree.
    fn place_text(
        &self,
        index: &CollisionIndex,
        inst: &SymbolInstance,
        b: &CollisionBox,
        mode: Overlap,
        shift: Option<P>,
    ) -> ([f64; 4], bool, bool) {
        #[cfg(feature = "label-reports")]
        index.grid.trace.set_icon(false);
        #[cfg(feature = "scene-capture")]
        if let (Some(cells), Some(text)) = (self.ctx.cells, &inst.cells) {
            return self.place_cells(index, (self.anchor(inst, b), b), mode, shift, cells, text);
        }
        self.place_box(inst, index, b, mode, &self.settings.text_params, shift)
    }

    #[cfg(feature = "scene-capture")]
    fn place_cells(
        &self,
        index: &CollisionIndex,
        (anchor, b): (P, &CollisionBox),
        mode: Overlap,
        shift: Option<P>,
        cells: &crate::scene::TextCells,
        text: &crate::scene::CellText,
    ) -> ([f64; 4], bool, bool) {
        let p = &self.settings.text_params;
        let at = [anchor[0] + p.translation[0], anchor[1] + p.translation[1]];
        // Perspective hides labels near the limb but does not scale cells.
        let occluded = self.proj.globe_perspective(at).is_some_and(|(_, ratio, hidden, _)| hidden || ratio < 0.6);
        let pt = self.proj.project(at);
        if occluded || !pt[0].is_finite() || !pt[1].is_finite() {
            return ([f64::NAN; 4], false, true);
        }
        let shift = shift.unwrap_or_default();
        let origin = self.cell_origin();
        let start: [f64; 2] = std::array::from_fn(|k| {
            let edge = f64::from([b.x1, b.y1][k]);
            ((pt[k] + (shift[k] + edge) * p.text_pixel_ratio - origin) / cells.size[k]).round()
        });
        let end = [start[0] + text.width as f64, start[1] + text.lines.len() as f64];
        let t = self.ctx.transform;
        let view = [t.width, t.height].map(|v| v - 2.0 * t.margin());
        let inside = (0..2).all(|k| start[k] >= 0.0 && end[k] * cells.size[k] <= view[k] + 1e-6);
        // Touching boxes collide in the grid, so stay just inside the cells.
        let (dx, dy) = (cells.size[0] * 0.01, cells.size[1] * 0.01);
        let [x1, y1] = [0, 1].map(|k| origin + start[k] * cells.size[k]);
        let [x2, y2] = [0, 1].map(|k| origin + end[k] * cells.size[k]);
        let bounds = [x1 + dx, y1 + dy, x2 - dx, y2 - dy];
        // Keep a free column on each side.
        let padded = [bounds[0] - cells.size[0], bounds[1], bounds[2] + cells.size[0], bounds[3]];
        let free = mode == Overlap::Always || !index.grid.hit_test(padded, mode, self.settings.group);
        (bounds, inside && free, false)
    }

    /// The top left of the cell grid in the collision grid, on both axes.
    #[cfg(feature = "scene-capture")]
    fn cell_origin(&self) -> f64 {
        self.proj.padding + self.ctx.transform.margin()
    }

    /// `canPlaceAtVariableAnchor`: in a tile view, a label crosses the tile border only at its first
    /// anchor, if it does without the anchor's shift too, in the first pass.
    fn can_place_at(
        &self,
        inst: &SymbolInstance,
        ts: Option<&TileState>,
        b: &CollisionBox,
        first: bool,
        shift: P,
    ) -> bool {
        let Some(ts) = ts else { return true };
        if ts.populate {
            if first
                && intersects_edges(self.project_box(inst, b, &self.settings.text_params, None), ts.borders).flags != 0
            {
                return true;
            }
            // Only the most important labels try their other anchors now.
            if ts.priority > 0 {
                return false;
            }
        }
        intersects_edges(self.project_box(inst, b, &self.settings.text_params, Some(shift)), ts.borders).flags == 0
    }

    /// Places instance `i` (`placeSymbol`). Returns whether its text or icon shows.
    fn place_symbol(
        &self,
        i: usize,
        index: &mut CollisionIndex,
        out: &mut InstancePlacement,
        debug_out: Option<&mut Option<CollisionDebug>>,
        mut query: Option<&mut QueryBoxes>,
        ts: Option<&TileState>,
    ) -> bool {
        #[cfg(test)]
        crate::cache_profile::record(|c| c.placement_attempts += 1);
        *out = InstancePlacement::default();
        let mut debug_out = debug_out;
        if let Some(slot) = debug_out.as_deref_mut() {
            *slot = None;
        }
        let bucket = self.bucket;
        let inst = &bucket.instances[i];
        let height_m = self.height_offset(inst.feature);
        let elevated = height_m != 0.0 || self.settings.height_anchor_absolute;
        let is_globe = self.ctx.transform.warp().is_some_and(|w| w.is_globe());
        // A world copy past a projection's antimeridian (also drawn on the map's other side).
        // Elevated symbols may remain visible above the horizon even when their ground point is not.
        if (!is_globe && !elevated && !self.proj.in_domain(inst.anchor)) || self.skipped(i) {
            return false;
        }
        if let Some(filter) = self.filter {
            let f = &bucket.features[inst.feature].f;
            let env = self.ctx.eval_environment(bucket.tile.overscaled_z as f64);
            let env = if elevated {
                let (_, ratio, ..) =
                    self.proj.project_elevated(inst.anchor, height_m, self.settings.height_anchor_absolute);
                env.with_distance_from_camera(ratio.recip())
            } else if let Some((ratio, ..)) = self.proj.globe_perspective(inst.anchor) {
                env.with_distance_from_camera(ratio.recip())
            } else {
                let t = self.ctx.transform;
                let [x, y] = t.world_to_screen(self.proj.world(inst.anchor));
                let [w, h] = t.pixel_size().map(|n| n as f64 * 0.5);
                let (sin, cos) = t.roll_deg.to_radians().sin_cos();
                let y = (x - w) * sin + (y - h) * cos;
                let focal = 1.5 * t.viewport_size[1] * t.pixel_ratio;
                env.with_distance_from_camera(1. - y * self.ctx.pitch.to_radians().sin() / focal)
            };
            let input = env.context().with_feature(&f.feature);
            let value = match &f.spatial {
                Some(shape) => filter
                    .evaluate_spatial(&input, &crate::expression::spatial::SpatialRow::new(f.index, &shape.input())),
                None => filter.evaluate(&input),
            };
            if !value.is_truthy() {
                return false;
            }
        }
        let (text_mode, icon_mode) = (self.settings.text_mode, self.settings.icon_mode);
        let mut placed_text: Option<([f64; 4], bool, bool)> = None;
        let mut placed_vertical = false;
        let mut shift: Option<P> = None;
        if let Some(text_box) = &inst.text_box {
            // Variable anchors: try each anchor, first without overlap, then with the layer's
            // overlap mode.
            let mut place_variable =
                |text_box: &CollisionBox, icon_box: Option<&CollisionBox>, out: &mut InstancePlacement| {
                    let (width, height) = (text_box.width(), text_box.height());
                    let scale = f64::from(inst.text_box_scale);
                    let icon_box =
                        if self.settings.has_icon_text_fit && icon_mode == Overlap::Never { icon_box } else { None };
                    let passes = if text_mode == Overlap::Never { 1 } else { 2 };
                    let mut mode = Overlap::Never;
                    let mut last = None;
                    for _ in 0..passes {
                        for &(anchor, offset) in &inst.anchor_offsets {
                            let offset = offset.map(f64::from);
                            let s = variable_layout_shift(anchor, width, height, offset, scale);
                            // The first anchor by its type, as Native compares it (a repeated anchor
                            // counts as the first too).
                            if !self.can_place_at(inst, ts, text_box, anchor == inst.anchor_offsets[0].0, s) {
                                continue;
                            }
                            let r = self.place_text(index, inst, text_box, mode, Some(s));
                            if let Some(ib) = icon_box
                                && !self.place_box(inst, index, ib, mode, &self.settings.icon_params, Some(s)).1
                            {
                                continue;
                            }
                            if r.1 {
                                out.variable = Some(Box::new(VariableOffset {
                                    text_offset: offset,
                                    width,
                                    height,
                                    anchor,
                                    text_box_scale: scale,
                                }));
                                shift = Some(s);
                                return Some(r);
                            }
                            last = Some((r.0, false, r.2));
                        }
                        mode = text_mode;
                    }
                    last
                };
            let vertical_box = inst
                .vertical_text_box
                .filter(|_| bucket.allow_vertical_placement && inst.num_vertical_glyph_vertices > 0);
            let modes: &[WritingMode] =
                if vertical_box.is_some() { bucket.writing_modes } else { &[WritingMode::Horizontal] };
            for &m in modes {
                let r = match (m, vertical_box) {
                    (WritingMode::Vertical, Some(vb)) => {
                        let r = if inst.anchor_offsets.is_empty() {
                            Some(self.place_text(index, inst, &vb, text_mode, None))
                        } else if !placed_text.is_some_and(|p| p.1) {
                            place_variable(&vb, inst.vertical_icon_box.as_ref(), out)
                        } else {
                            None
                        };
                        placed_vertical = r.is_some_and(|r| r.1);
                        r
                    }
                    _ if inst.anchor_offsets.is_empty() => {
                        Some(self.place_text(index, inst, text_box, text_mode, None))
                    }
                    _ => place_variable(text_box, inst.icon_box.as_ref(), out),
                };
                placed_text = r;
                if r.is_some_and(|r| r.1) {
                    out.orientation = Some(m);
                    break;
                }
            }
        }
        let mut place_text = placed_text.is_some_and(|p| p.1);
        let mut text_occluded = placed_text.is_some_and(|p| p.2);
        let mut circles: Option<(Vec<[f64; 3]>, bool)> = None;
        if let (Some(d), Some(sym)) = (inst.collision_circle_diameter, inst.text[1]) {
            let symbol = &bucket.text[sym];
            let tr = self.settings.text_params.translation;
            let anchor_persp = self.proj.globe_perspective([symbol.anchor[0] + tr[0], symbol.anchor[1] + tr[1]]);
            let anchor_occluded = anchor_persp.is_some_and(|(_, pr, occ, _)| occ || pr < 0.6);
            if anchor_occluded {
                place_text = false;
                text_occluded = true;
                #[cfg(feature = "label-reports")]
                index.grid.trace.reject(super::trace::Reason::Hidden);
            } else {
                let circle_persp = if tr == [0.0, 0.0] {
                    anchor_persp.map_or((1., 1.), |(_, pr, _, corr)| (pr, corr))
                } else {
                    self.proj.globe_perspective(symbol.anchor).map_or((1., 1.), |(_, pr, _, corr)| (pr, corr))
                };
                let c = place_circles(
                    self.ctx,
                    bucket,
                    (symbol, inst.vertical_text.map(|i| &bucket.text[i])),
                    index,
                    text_mode,
                    self.settings.group,
                    d,
                    self.settings.text_padding,
                    tr,
                    self.settings.text_params.pitch_with_map,
                    self.settings.keep_upright,
                    self.settings.avoid_edges,
                    circle_persp,
                    self.settings.debug,
                );
                place_text = text_mode == Overlap::Always || (!c.0.is_empty() && !c.1);
                circles = Some(c);
            }
        }
        let mut placed_icon: Option<([f64; 4], bool, bool)> = None;
        if let Some(icon_box) = &inst.icon_box {
            let b = if placed_vertical { inst.vertical_icon_box.as_ref().unwrap_or(icon_box) } else { icon_box };
            let s = if self.settings.has_icon_text_fit { shift } else { None };
            placed_icon = Some(self.place_box(inst, index, b, icon_mode, &self.settings.icon_params, s));
        }
        let mut place_icon = placed_icon.is_some_and(|p| p.1);
        let icon_occluded = placed_icon.is_some_and(|p| p.2);
        let icon_without_text =
            self.settings.text_optional || (inst.num_glyph_vertices == 0 && inst.num_vertical_glyph_vertices == 0);
        let text_without_icon = self.settings.icon_optional || inst.num_icon_vertices == 0;
        if !icon_without_text && !text_without_icon {
            place_text = place_text && place_icon;
            place_icon = place_text;
        } else if !text_without_icon {
            place_text = place_icon && place_text;
        } else if !icon_without_text {
            place_icon = place_icon && place_text;
        }
        let group = self.settings.group;
        // Snapshot exactly what enters either collision grid. Debug boxes include
        // rejected candidates and the draw pass can also contain fading labels.
        let padding = index.padding;
        let mut record = |bounds: [f64; 4], circle, _params: &BoxParams| {
            if let Some(boxes) = &mut query {
                // Subtract the same padded center used for projection. Removing
                // the margin separately can shift an exact edge at fractional DPR.
                let t = self.ctx.transform;
                let x = padding + t.width * 0.5;
                let y = padding + t.height * 0.5;
                let [l, top, r, bottom] = bounds;
                let bounds = [l - x, top - y, r - x, bottom - y];
                boxes.push((
                    i,
                    QueryBox {
                        bounds,
                        circle,
                        #[cfg(feature = "gpu-prototype")]
                        lies: _params.pitch_with_map,
                    },
                ));
            }
        };
        if place_text && let Some((b, true, _)) = placed_text {
            index.insert(b, text_mode, group, self.settings.text_ignore);
            if !inst.reserved {
                record(b, false, &self.settings.text_params);
            }
        }
        if place_icon && let Some((b, true, _)) = placed_icon {
            index.insert(b, icon_mode, group, self.settings.icon_ignore);
            record(b, false, &self.settings.icon_params);
        }
        if let (Some((cs, _)), true) = (&circles, place_text) {
            let grid = if self.settings.text_ignore { &mut index.ignored } else { &mut index.grid };
            for c in cs {
                grid.insert_circle(text_mode, group, c[0], c[1], c[2]);
                let [x, y, r] = *c;
                if !inst.reserved {
                    record([x - r, y - r, x + r, y + r], true, &self.settings.text_params);
                }
            }
        }
        out.text = (place_text || self.settings.always_show_text) && !text_occluded && !inst.reserved;
        out.icon = (place_icon || self.settings.always_show_icon) && !icon_occluded;
        #[cfg(feature = "scene-capture")]
        if let (Some(cells), Some(_)) = (self.ctx.cells, &inst.cells) {
            // A label that does not fit the view has no cells to show.
            out.text = place_text;
            out.cell = placed_text
                .filter(|_| place_text)
                .map(|(b, ..)| [0, 1].map(|k| ((b[k] - self.cell_origin()) / cells.size[k]).floor() as usize));
        }
        if out.text && out.orientation.is_none() && bucket.allow_vertical_placement {
            out.orientation = bucket.writing_modes.iter().copied().find(|&m| match m {
                WritingMode::Vertical => inst.vertical_text.is_some(),
                WritingMode::Horizontal | WritingMode::HorizontalOnly => inst.text.iter().any(Option::is_some),
            });
        }
        // A globe has no world copies in GL JS, so it shows none of their boxes. A tilted flat map has them.
        if let Some(slot) = debug_out
            && !(self.ctx.transform.warp().is_some_and(|w| w.globeness() != 0.) && bucket.tile.wrap != 0)
        {
            let pad = index.padding;
            let screen = |b: [f64; 4]| [b[0] - pad, b[1] - pad, b[2] - pad, b[3] - pad];
            let mut d = CollisionDebug { text_placed: out.text, icon_placed: out.icon, ..Default::default() };
            if !text_occluded && let Some(text_box) = &inst.text_box {
                // Where no variable anchor fits, GL JS shows the unshifted box (`placedFakeGlyphBox`).
                let b = placed_text
                    .filter(|p| p.1 || inst.anchor_offsets.is_empty())
                    .map_or_else(|| self.project_box(inst, text_box, &self.settings.text_params, None), |p| p.0);
                let unused = self.has_variable_anchors && !inst.anchor_offsets.is_empty() && out.variable.is_none();
                d.text = Some((screen(b), unused));
            }
            if !icon_occluded && let Some((b, _, _)) = placed_icon {
                d.icon = Some((screen(b), false));
            }
            if let Some((cs, collided)) = circles {
                d.circles = cs.iter().map(|c| [c[0] - pad, c[1] - pad, c[2]]).collect();
                d.collided = collided;
            }
            *slot = Some(d);
        }
        out.text || out.icon
    }
}

/// `getSortedSymbolIndexes`: by rotated anchor y, then feature index (descending).
pub fn sorted_symbol_indexes(bucket: &SymbolBucket, angle: f64) -> Rc<[usize]> {
    let angle = if bucket.screen_points { 0. } else { angle };
    let key = angle.to_bits();
    if let Some((bearing, order)) = bucket.viewport_order.borrow().as_ref()
        && *bearing == key
    {
        return Rc::clone(order);
    }
    let (sin, cos) = angle.sin_cos();
    let ys: Vec<i64> = bucket
        .instances
        .iter()
        .map(|s| crate::expression::js::round(sin * s.anchor[0] + cos * s.anchor[1]) as i64)
        .collect();
    let mut order: Rc<[usize]> = (0..bucket.instances.len()).collect();
    let source_index = |i: usize| bucket.features[bucket.instances[i].feature].f.index;
    crate::sort_usize_by(Rc::get_mut(&mut order).unwrap(), |a, b| {
        ys[a].cmp(&ys[b]).then_with(|| source_index(b).cmp(&source_index(a)))
    });
    bucket.viewport_order.replace(Some((key, Rc::clone(&order))));
    order
}

/// `placeCollisionCircles` at pitch 0: circles along the label's path on screen. Returns the
/// circles (x, y, r in grid px) and whether one collided.
#[expect(clippy::too_many_arguments)]
fn place_circles(
    ctx: &Ctx,
    bucket: &SymbolBucket,
    (symbol, vertical): (&super::layout::PlacedSymbol, Option<&super::layout::PlacedSymbol>),
    index: &CollisionIndex,
    mode: Overlap,
    group: u32,
    diameter: f64,
    padding: f64,
    translation: P,
    pitch_with_map: bool,
    keep_upright: bool,
    avoid_edges: Option<[f64; 4]>,
    (persp, correction): (f64, f64),
    debug: bool,
) -> (Vec<[f64; 3]>, bool) {
    let scale = if pitch_with_map { correction / persp } else { persp };
    let text_size = bucket.text_size.for_feature(ctx.transform.zoom, symbol.size);
    let font_size = text_size * scale;
    let radius = diameter * 0.5 * persp + padding;
    let Some(path) = super::projection::label_path(
        ctx,
        bucket,
        symbol,
        vertical,
        font_size,
        radius * super::shaping::ONE_EM / (text_size * persp),
        translation,
        pitch_with_map,
        keep_upright,
    ) else {
        return (vec![], false);
    };
    let (min, max) = ([-index.padding; 2], [index.screen_right, index.screen_bottom]);
    let (mut lo, mut hi) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
    for p in &path {
        lo = [lo[0].min(p[0]), lo[1].min(p[1])];
        hi = [hi[0].max(p[0]), hi[1].max(p[1])];
    }
    let segments = if lo[0] >= min[0] && hi[0] <= max[0] && lo[1] >= min[1] && hi[1] <= max[1] {
        vec![path]
    } else if hi[0] < min[0] || lo[0] > max[0] || hi[1] < min[1] || lo[1] > max[1] {
        vec![]
    } else {
        anchors::clip_line(&[path], min[0], min[1], max[0], max[1])
    };
    let mut circles = Vec::new();
    let mut in_grid = false;
    let mut collided = false;
    for seg in &segments {
        let interp = anchors::PathInterpolator::new(seg, radius * 0.25);
        let n =
            if interp.length <= 0.5 * radius { 1 } else { (interp.padded_length / (radius * 2.5)).ceil() as usize + 1 };
        for i in 0..n {
            let t = i as f64 / (n.max(2) - 1) as f64;
            let p = interp.lerp(t);
            let (cx, cy) = (p[0] + index.padding, p[1] + index.padding);
            circles.push([cx, cy, radius]);
            let b = [cx - radius, cy - radius, cx + radius, cy + radius];
            in_grid |= index.inside_grid(b);
            if avoid_edges.is_some_and(|e| !inside_tile(b, e)) {
                #[cfg(feature = "label-reports")]
                index.grid.trace.reject(super::trace::Reason::TileEdge);
                return (vec![], true);
            }
            if mode != Overlap::Always && index.grid.hit_test_circle(cx, cy, radius, mode, group) {
                // The debug overlay keeps going to show every circle.
                collided = true;
                if !debug {
                    return (vec![], true);
                }
            }
        }
    }
    (if in_grid { circles } else { vec![] }, collided)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::Style;
    use crate::symbol::layout::{CollisionBox, SizeData};
    use crate::tile::{RenderTile, TileId, Transform};

    #[test]
    fn reused_collision_index_is_empty_and_resized() {
        let mut index = CollisionIndex::new(100., 100., 10.);
        index.grid.insert(Overlap::Never, 0, [20., 20., 40., 40.]);
        index.ignored.insert_circle(Overlap::Never, 0, 30., 30., 5.);
        assert!(index.grid.hit_test([25., 25., 30., 30.], Overlap::Never, 0));
        let index = CollisionIndex::reuse(Some(index), 100., 100., 10.);
        assert!(!index.grid.hit_test([25., 25., 30., 30.], Overlap::Never, 0));
        assert!(!index.ignored.hit_test_circle(30., 30., 5., Overlap::Never, 0));
        let mut index = CollisionIndex::reuse(Some(index), 300., 200., 10.);
        assert_eq!((index.grid_right, index.grid_bottom, index.screen_right), (320., 220., 310.));
        index.grid.insert(Overlap::Never, 0, [300., 200., 310., 210.]);
        assert!(index.grid.hit_test([305., 205., 306., 206.], Overlap::Never, 0));
    }

    #[test]
    fn globe_pitched_box_straddling_horizon_projects_occluded_corners() {
        let view =
            crate::View { center: [0., 0.], zoom: 1.6, width: 512, height: 512, ..crate::View::tile(0, 0, 0, 512) };
        let (warp, _) = crate::reproject::Warp::new_globe(&view, 1.);
        let transform = Transform::new(view.center, view.zoom, 0., 512., 512., 1.).reprojected(Rc::new(warp));
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let tile = RenderTile { overscaled_z: 1, wrap: 0, canonical: TileId { z: 1, x: 1, y: 0 } };
        let style = crate::style::Style::parse(serde_json::json!({
            "version": 8,
            "sources": {"s": {"type": "vector"}},
            "layers": [{
                "id": "l",
                "type": "symbol",
                "source": "s",
                "source-layer": "poi",
                "layout": {
                    "text-field": "x",
                    "text-pitch-alignment": "map",
                    "text-rotation-alignment": "map"
                }
            }]
        }));
        let mut bucket = Rc::new(SymbolBucket {
            id: 0,
            glyph_layer: None,
            screen_points: false,
            tile,
            features: vec![],
            instances: vec![],
            text: vec![],
            icon: vec![],
            quads: Default::default(),
            line_vertices: vec![],
            text_size: SizeData::Constant(16.),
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
        });
        let buckets = [bucket.clone()];
        let lb = LayerBuckets { layer: &style.layers[0], buckets: &buckets, group: 0, debug: false };
        let res = Resolved::for_view(lb.layer, &ctx, &tile);
        let owned = OwnedTiles::default();
        let zs = ZoomSettings::new(&ctx, lb.layer, &res, tile.overscaled_z, false);
        let settings = Settings::new(
            &ctx,
            &lb,
            &res,
            &bucket,
            &zs,
            ctx.translate(lb.layer, "text", &tile),
            ctx.translate(lb.layer, "icon", &tile),
            None,
        );
        let placer = BucketPlacer::new(&ctx, &res, &bucket, &settings, &owned, false);

        // Find a point near the eastern limb on the equator (tile y = EXTENT is equator for z=1, y=0)
        // where a wide pitched collision box has both visible and occluded corners.
        let y = EXTENT - 100.;
        let mut straddling = None;
        for step in 1..160 {
            let x = step as f64 * 50.;
            let cbox = CollisionBox { anchor: [x as i16, y as i16], x1: -250, y1: -80, x2: 250, y2: 80 };
            let (dist_ratio, _, _, pitched_corr) = placer.proj.globe_perspective([x, y]).unwrap();
            let zoom_fraction = ctx.transform.zoom - tile.overscaled_z as f64;
            let dist_mult = 2f64.powf(-zoom_fraction) * pitched_corr * (0.5 + 0.5 / dist_ratio.max(1e-6)).clamp(0., 4.);
            let (x1, x2, y1, y2) = (
                f64::from(cbox.x1) * dist_mult,
                f64::from(cbox.x2) * dist_mult,
                f64::from(cbox.y1) * dist_mult,
                f64::from(cbox.y2) * dist_mult,
            );
            let (xh, yh) = ((x1 + x2) / 2., (y1 + y2) / 2.);
            let offsets = [[x1, y1], [xh, y1], [x2, y1], [x2, yh], [x2, y2], [xh, y2], [x1, y2], [x1, yh]];
            let mut vis = 0usize;
            let mut vis_aabb = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
            for o in offsets {
                let tp = [x + o[0], y + o[1]];
                if placer.proj.in_domain(tp) {
                    vis += 1;
                    let sp = placer.proj.project(tp);
                    vis_aabb[0] = vis_aabb[0].min(sp[0]);
                    vis_aabb[1] = vis_aabb[1].min(sp[1]);
                    vis_aabb[2] = vis_aabb[2].max(sp[0]);
                    vis_aabb[3] = vis_aabb[3].max(sp[1]);
                }
            }
            if vis > 0 && vis < 8 {
                straddling = Some((cbox, vis_aabb));
                break;
            }
        }
        let (cbox, vis_aabb) = straddling.expect("expected a box straddling the globe horizon");
        let (aabb, occluded, _) = placer.project_box_with_status(&cbox, &placer.settings.text_params, None);
        assert!(!occluded, "partially visible box must not be marked occluded");
        assert!(aabb.iter().all(|v| v.is_finite()));
        assert!(
            aabb[0] < vis_aabb[0] || aabb[1] < vis_aabb[1] || aabb[2] > vis_aabb[2] || aabb[3] > vis_aabb[3],
            "expected occluded corners to expand AABB beyond visible-only bounds: {aabb:?} vs {vis_aabb:?}"
        );

        // A box wholly on the far side of the globe stays occluded.
        let far = CollisionBox { anchor: [(EXTENT - 200.) as i16, y as i16], x1: -50, y1: -50, x2: 50, y2: 50 };
        let (_, far_occluded, _) = placer.project_box_with_status(&far, &placer.settings.text_params, None);
        assert!(far_occluded, "box entirely behind the horizon must remain occluded");

        // An anchor behind the horizon stays occluded even if its shifted/wide box pokes onto
        // the front hemisphere, and placement emits no collision debug box for it.
        let occluded_anchor_wide =
            CollisionBox { anchor: [(EXTENT - 200.) as i16, y as i16], x1: -3000, y1: -50, x2: 50, y2: 50 };
        let (_, wide_occluded, _) =
            placer.project_box_with_status(&occluded_anchor_wide, &placer.settings.text_params, None);
        assert!(wide_occluded, "occluded anchor must stay occluded even when box corners cross the horizon");

        drop(placer);
        drop(buckets);
        Rc::get_mut(&mut bucket).unwrap().instances.push(crate::symbol::layout::SymbolInstance {
            anchor: occluded_anchor_wide.anchor_f64(),
            feature: 0,
            text: [None, None, None],
            vertical_text: None,
            icon: None,
            vertical_icon: None,
            text_box: Some(occluded_anchor_wide),
            vertical_text_box: None,
            icon_box: Some(occluded_anchor_wide),
            vertical_icon_box: None,
            collision_circle_diameter: None,
            num_glyph_vertices: 4,
            num_vertical_glyph_vertices: 0,
            num_icon_vertices: 4,
            anchor_offsets: Box::default(),
            #[cfg(feature = "scene-capture")]
            cells: None,
            text_box_scale: 1.0,
            reserved: false,
        });
        let debug_buckets = [bucket];
        let debug_lb = LayerBuckets { layer: &style.layers[0], buckets: &debug_buckets, group: 0, debug: true };
        let mut queries = [vec![vec![]]];
        let debug_lb = [debug_lb];
        let inputs = Inputs::new(&ctx, &debug_lb, false);
        let Outcome { placements, debug: debug_out, .. } =
            place(&ctx, &debug_lb, &inputs, &mut None, &mut queries, false);
        assert!(queries[0][0].is_empty());
        assert!(!placements[0][0][0].text && !placements[0][0][0].icon);
        let debug = debug_out[0][0][0].as_ref().expect("debug entry recorded");
        assert!(debug.text.is_none() && debug.icon.is_none(), "occluded globe symbol must not emit debug boxes");
    }

    #[test]
    fn rotate_with_map_box_does_not_flip_on_negative_zero_tx() {
        let style = Style::parse(serde_json::json!({
            "version": 8,
            "sources": {},
            "layers": [{"id": "s", "type": "symbol", "source": "s", "layout": {"text-rotation-alignment": "map"}}]
        }));
        let layer = &style.layers[0];
        let tile = RenderTile { overscaled_z: 0, wrap: 0, canonical: TileId { z: 0, x: 0, y: 0 } };
        let bucket = SymbolBucket {
            id: 0,
            glyph_layer: None,
            screen_points: false,
            tile,
            features: Vec::new(),
            instances: Vec::new(),
            text: Vec::new(),
            icon: Vec::new(),
            quads: Default::default(),
            line_vertices: Vec::new(),
            text_size: SizeData::Constant(16.0),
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
        };
        let owned = OwnedTiles::default();
        let images = crate::sprite::ImageMap::default();
        let cb = CollisionBox { anchor: [4096, 4096], x1: 0, y1: -100, x2: 400, y2: 100 };
        let lb = LayerBuckets { layer, group: 0, buckets: &[], debug: false };

        // At +90° bearing east points up (-y); at -90° bearing east points down (+y).
        // Even if floating-point rounding produces tx = -0.0, atan2 must not flip by 180°.
        for (bearing, expect_up) in [(90.0, true), (-90.0, false)] {
            let transform = Transform::new([0.0, 0.0], 0.0, bearing, 512.0, 512.0, 1.0);
            let ctx = Ctx::new(&transform, &images);
            let res = Resolved::for_view(layer, &ctx, &tile);
            let zs = ZoomSettings::new(&ctx, layer, &res, tile.overscaled_z, false);
            let settings = Settings::new(
                &ctx,
                &lb,
                &res,
                &bucket,
                &zs,
                ctx.translate(layer, "text", &tile),
                ctx.translate(layer, "icon", &tile),
                None,
            );
            let placer = BucketPlacer::new(&ctx, &res, &bucket, &settings, &owned, false);
            let pt = placer.proj.project(cb.anchor_f64());
            let (aabb, occluded, _) = placer.project_box_with_status(&cb, &placer.settings.text_params, None);
            assert!(!occluded);
            if expect_up {
                assert!(aabb[1] < pt[1] - 20.0 && (aabb[3] - pt[1]).abs() < 1e-6, "{aabb:?} vs {pt:?}");
            } else {
                assert!(aabb[3] > pt[1] + 20.0 && (aabb[1] - pt[1]).abs() < 1e-6, "{aabb:?} vs {pt:?}");
            }
        }
    }

    #[test]
    fn grid_index_reset_clears_dirty_cells_and_handles_empty_fastpaths() {
        let mut grid = GridIndex::new(200.0, 200.0, 25.0);
        // Empty grid fast-path still treats full-viewport boxes as colliding and normal queries as clear.
        assert!(!grid.hit_test([10.0, 10.0, 20.0, 20.0], Overlap::Never, 0));
        assert!(!grid.hit_test_circle(15.0, 15.0, 5.0, Overlap::Never, 0));
        assert!(grid.hit_test([-1.0, -1.0, 201.0, 201.0], Overlap::Never, 0));

        grid.insert(Overlap::Never, 0, [10.0, 10.0, 40.0, 40.0]);
        grid.insert_circle(Overlap::Never, 0, 120.0, 120.0, 12.0);
        assert!(grid.hit_test([20.0, 20.0, 30.0, 30.0], Overlap::Never, 0));
        assert!(grid.hit_test_circle(125.0, 125.0, 5.0, Overlap::Never, 0));
        assert!(!grid.dirty_box_cells.is_empty() && !grid.dirty_circle_cells.is_empty());

        grid.reset(200.0, 200.0, 25.0);
        assert!(grid.dirty_box_cells.is_empty() && grid.dirty_circle_cells.is_empty());
        assert!(grid.box_heads.iter().all(|&h| h == EMPTY_HEAD) && grid.box_links.is_empty());
        assert!(grid.circle_heads.iter().all(|&h| h == EMPTY_HEAD) && grid.circle_links.is_empty());
        assert!(!grid.hit_test([20.0, 20.0, 30.0, 30.0], Overlap::Never, 0));
        assert!(!grid.hit_test_circle(125.0, 125.0, 5.0, Overlap::Never, 0));

        // Reinserting after reset works cleanly and tracks dirty cells again.
        grid.insert_circle(Overlap::Never, 0, 20.0, 20.0, 6.0);
        assert!(grid.hit_test([18.0, 18.0, 22.0, 22.0], Overlap::Never, 0));
        assert!(grid.dirty_box_cells.is_empty() && !grid.dirty_circle_cells.is_empty());

        // Mixed boxes + circles spanning multiple cells across distinct groups.
        grid.insert(Overlap::Never, 1, [60.0, 60.0, 130.0, 110.0]);
        grid.insert_circle(Overlap::Never, 2, 160.0, 160.0, 20.0);
        assert!(grid.hit_test([125.0, 105.0, 140.0, 120.0], Overlap::Never, 1));
        assert!(!grid.hit_test([125.0, 105.0, 140.0, 120.0], Overlap::Never, 2));
        assert!(grid.hit_test([142.0, 142.0, 150.0, 150.0], Overlap::Never, 2));
        assert!(grid.hit_test_circle(135.0, 115.0, 10.0, Overlap::Never, 1));
        assert!(!grid.hit_test_circle(135.0, 115.0, 10.0, Overlap::Never, 2));
        assert!(grid.hit_test_circle(185.0, 160.0, 6.0, Overlap::Never, 2));
        assert!(!grid.hit_test_circle(188.0, 160.0, 6.0, Overlap::Never, 2));
    }

    #[test]
    fn symbol_collision_and_placement_structs_stay_compact() {
        assert_eq!(std::mem::size_of::<CollisionBox>(), 12);
        #[cfg(not(feature = "scene-capture"))]
        assert!(std::mem::size_of::<InstancePlacement>() <= 32);
    }

    #[test]
    fn inputs_caches_zoom_settings_per_overscaled_z_and_translates() {
        let style = Style::parse(serde_json::json!({
            "version": 8,
            "sources": {},
            "layers": [{
                "id": "s",
                "type": "symbol",
                "source": "s",
                "layout": {
                    "text-padding": ["step", ["zoom"], 2, 5, 10],
                    "symbol-avoid-edges": ["step", ["zoom"], false, 5, true],
                    "text-overlap": ["step", ["zoom"], "never", 5, "always"]
                },
                "paint": {
                    "text-translate": [4, -6],
                    "text-translate-anchor": "map"
                }
            }]
        }));
        let layer = &style.layers[0];
        let make_bucket = |id: u64, z: u8| {
            let tile = RenderTile { overscaled_z: z, wrap: 0, canonical: TileId { z: z.min(4), x: 0, y: 0 } };
            Rc::new(SymbolBucket {
                id,
                glyph_layer: None,
                screen_points: false,
                tile,
                features: Vec::new(),
                instances: Vec::new(),
                text: Vec::new(),
                icon: Vec::new(),
                quads: Default::default(),
                line_vertices: Vec::new(),
                text_size: SizeData::Constant(16.0),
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
            })
        };
        let buckets = [make_bucket(1, 4), make_bucket(2, 4), make_bucket(3, 5)];
        let lb = [LayerBuckets { layer, buckets: &buckets, group: 0, debug: false }];
        let images = crate::sprite::ImageMap::default();
        let transform = Transform::new([0.0, 0.0], 5.0, 0.0, 512.0, 512.0, 1.0);
        let ctx = Ctx::new(&transform, &images);
        let inputs = Inputs::new(&ctx, &lb, true);
        let li = inputs.layers[0].as_ref().expect("layer inputs");
        assert_eq!(li.buckets[0].1.text_padding, 2.0);
        assert_eq!(li.buckets[1].1.text_padding, 2.0);
        assert_eq!(li.buckets[2].1.text_padding, 10.0);
        assert_eq!(li.buckets[0].1.text_mode, Overlap::Never);
        assert_eq!(li.buckets[2].1.text_mode, Overlap::Always);
        assert!(li.buckets[0].1.avoid_edges.is_none());
        assert!(li.buckets[2].1.avoid_edges.is_some());
        assert_ne!(li.buckets[0].1.text_params.translation, [0.0, 0.0]);
        assert_eq!(li.buckets[0].1.icon_params.translation, [0.0, 0.0]);
    }
}
