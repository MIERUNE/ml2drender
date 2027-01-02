//! Symbol bucket data structures, size curves, quad arena and resolved layout modes.

use std::hash::{Hash, Hasher};
use std::ops::{Deref, Range};
use std::rc::Rc;
use std::sync::Arc;

use crate::hash::FxHasher;

use super::super::anchors::P;
use super::super::shaping::{Tex, WritingMode};
use super::glyphs::{FeatureIcon, FeatureText, TextContent};
use crate::expression::Kind;
use crate::render::{BucketFeature, Ctx, num};
use crate::style::{Layer, PropertyValue};
use crate::tile::RenderTile;

pub(super) const SIZE_PACK_FACTOR: f64 = 128.0;
pub(super) const MAX_PACKED_SIZE: f64 = 255.0 * SIZE_PACK_FACTOR;

#[inline]
pub(in crate::symbol) fn to_i16(v: f64) -> i16 {
    if !v.is_finite() {
        return 0;
    }
    v.trunc() as i64 as i16
}

/// JS typed-array store into an Int16 slot.
pub fn int16(v: f64) -> f64 {
    to_i16(v) as f64
}

/// `SizeData` for `text-size` / `icon-size`.
#[derive(Debug, Clone)]
pub enum SizeData {
    Constant(f64),
    Source,
    Camera { stops: Vec<f64>, sizes: Vec<f64>, layout_size: f64, interp: Option<crate::expression::Interpolation> },
    Composite { min_zoom: f64, max_zoom: f64, interp: Option<crate::expression::Interpolation> },
}

impl SizeData {
    pub(super) fn new_in(
        p: &PropertyValue,
        tile_zoom: f64,
        ctx: &Ctx,
        next_ctx: &crate::expression::EvalContext,
    ) -> SizeData {
        let crate::expression::analysis::ZoomCurve { kind, stops, interpolation: interp, .. } = p.curve();
        let eval = |z: f64| num(&p.evaluate(&ctx.eval_context(z)));
        match kind {
            Kind::Constant => SizeData::Constant(num(&p.evaluate(next_ctx))),
            Kind::Source => SizeData::Source,
            Kind::Composite => {
                let mut lower = 0;
                while lower < stops.len() && stops[lower] <= tile_zoom {
                    lower += 1;
                }
                let lower = lower.saturating_sub(1);
                let mut upper = lower;
                while upper < stops.len() && stops[upper] < tile_zoom + 1.0 {
                    upper += 1;
                }
                let upper = upper.min(stops.len().saturating_sub(1));
                SizeData::Composite {
                    min_zoom: stops.get(lower).copied().unwrap_or(0.0),
                    max_zoom: stops.get(upper).copied().unwrap_or(0.0),
                    interp,
                }
            }
            Kind::Camera if stops.is_empty() => SizeData::Constant(num(&p.evaluate(next_ctx))),
            Kind::Camera => {
                let sizes = stops
                    .iter()
                    .map(|&z| {
                        eval(if z == f64::NEG_INFINITY { stops.get(1).copied().unwrap_or(tile_zoom) - 1.0 } else { z })
                    })
                    .collect();
                SizeData::Camera { stops: stops.into_owned(), sizes, layout_size: num(&p.evaluate(next_ctx)), interp }
            }
        }
    }

    /// `evaluateSizeForZoom`: (`u_size_t`, `u_size`).
    pub fn for_zoom(&self, zoom: f64) -> (f64, f64) {
        match self {
            SizeData::Constant(s) => (0.0, *s),
            SizeData::Source => (0.0, 0.0),
            SizeData::Camera { stops, sizes, layout_size, interp } => {
                let mut lower = stops.len() - 1;
                while lower > 0 && stops[lower] > zoom {
                    lower -= 1;
                }
                let upper = (lower + 1).min(stops.len() - 1);
                let t = interp.map_or(0.0, |i| i.factor(zoom, stops[lower], stops[upper]).clamp(0.0, 1.0));
                (0.0, (sizes[lower] + (sizes[upper] - sizes[lower]) * t).min(*layout_size))
            }
            SizeData::Composite { min_zoom, max_zoom, interp } => {
                (interp.map_or(0.0, |i| i.factor(zoom, *min_zoom, *max_zoom).clamp(0.0, 1.0)), 0.0)
            }
        }
    }

    /// The size a vertex gets in the shader (`a_size` / `u_size`).
    pub fn shader_size(&self, zoom: f64, packed: [f64; 2]) -> f64 {
        let (t, u) = self.for_zoom(zoom);
        match self {
            SizeData::Source => packed[0] / SIZE_PACK_FACTOR,
            SizeData::Composite { .. } => (packed[0] + (packed[1] - packed[0]) * t as f32 as f64) / SIZE_PACK_FACTOR,
            _ => u,
        }
    }

    /// `evaluateSizeForFeature` (CPU side, unpacked like the placed symbol arrays).
    pub fn for_feature(&self, zoom: f64, packed: [f64; 2]) -> f64 {
        let (t, u) = self.for_zoom(zoom);
        match self {
            SizeData::Source => packed[0] / SIZE_PACK_FACTOR,
            SizeData::Composite { .. } => {
                packed[0] / SIZE_PACK_FACTOR + (packed[1] / SIZE_PACK_FACTOR - packed[0] / SIZE_PACK_FACTOR) * t
            }
            _ => u,
        }
    }
}

/// A glyph or icon quad (`SymbolQuad`), pre-quantized to the shader's Int16/Float32 domains.
#[derive(Clone)]
pub struct Quad {
    /// tl, tr, bl, br: `[int16(js_round(x * 32)), int16(js_round((glyph_offset_y + y) * 32))]`.
    pub corners: [[i16; 2]; 4],
    pub tex: Tex,
    /// Horizontal glyph offset along a line label (`glyph_offset[0]` as f32).
    pub glyph_offset_x: f32,
    pub section: u32,
}

/// Stretchable icons can have a different texture rectangle and fixed offsets
/// for each part. Glyphs and ordinary icons use the entire padded texture.
#[derive(Clone, Copy, PartialEq)]
pub(in crate::symbol) struct IconPatch {
    /// Texture rect within the padded image: x, y, w, h.
    pub rect: [f32; 4],
    /// `int16(v * 16)` for `pixel_offset_tl`.
    pub pixel_offset_tl: [i16; 2],
    /// `int16(v * 16)` for `pixel_offset_br`.
    pub pixel_offset_br: [i16; 2],
    /// `int16(v * 256)` for `min_font_scale`.
    pub min_font_scale: [i16; 2],
}

impl IconPatch {
    #[inline]
    pub fn full(tex: &Tex) -> Self {
        let (w, h) = tex.rect_size();
        Self {
            rect: [0., 0., w as f32, h as f32],
            pixel_offset_tl: [0; 2],
            pixel_offset_br: [0; 2],
            min_font_scale: [0; 2],
        }
    }

    pub(super) fn pack(rect: [f64; 4], pixel_offset_tl: P, pixel_offset_br: P, min_font_scale: P) -> Self {
        Self {
            rect: rect.map(|v| v as f32),
            pixel_offset_tl: [to_i16(pixel_offset_tl[0] * 16.0), to_i16(pixel_offset_tl[1] * 16.0)],
            pixel_offset_br: [to_i16(pixel_offset_br[0] * 16.0), to_i16(pixel_offset_br[1] * 16.0)],
            min_font_scale: [to_i16(min_font_scale[0] * 256.0), to_i16(min_font_scale[1] * 256.0)],
        }
    }
}

/// Quantize a quad coordinate (`to_i16(js_round(v * 32.0))`) inline without cross-crate calls.
#[inline(always)]
pub(super) fn pack_i16_x32(v: f64) -> i16 {
    let scaled = v * 32.0;
    if !scaled.is_finite() {
        return 0;
    }
    let lower = scaled.floor();
    let rounded = if scaled - lower >= 0.5 { lower + 1.0 } else { lower };
    rounded as i64 as i16
}

impl Quad {
    #[inline]
    pub(super) fn pack(corners: [P; 4], tex: Tex, glyph_offset: P, section: usize) -> Self {
        let y = glyph_offset[1];
        Self {
            corners: corners.map(|o| [pack_i16_x32(o[0]), pack_i16_x32(y + o[1])]),
            tex,
            glyph_offset_x: glyph_offset[0] as f32,
            section: section as u32,
        }
    }

    #[inline(always)]
    pub(super) fn pack_axis_aligned(
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        tex: Tex,
        glyph_offset: P,
        section: usize,
    ) -> Self {
        let y = glyph_offset[1];
        let ix1 = pack_i16_x32(x1);
        let ix2 = pack_i16_x32(x2);
        let iy1 = pack_i16_x32(y + y1);
        let iy2 = pack_i16_x32(y + y2);
        Self {
            corners: [[ix1, iy1], [ix2, iy1], [ix1, iy2], [ix2, iy2]],
            tex,
            glyph_offset_x: glyph_offset[0] as f32,
            section: section as u32,
        }
    }
}

/// Contiguous range of quads inside [`QuadArena`].
#[derive(Debug, Clone, Copy, Default)]
pub struct QuadSlice {
    chunk: u32,
    start: u32,
    len: u32,
    /// A nonempty run ends after index zero, so this costs just one word.
    patch_end: Option<std::num::NonZeroUsize>,
}

impl QuadSlice {
    #[inline]
    pub fn len(self) -> usize {
        self.len as usize
    }
}

/// Chunked arena for symbol [`Quad`]s: avoids per-symbol `Vec<Quad>` heap allocations
/// and avoids single-buffer `Vec` doubling reallocations in WASM linear memory.
#[derive(Default)]
pub struct QuadArena {
    pub(super) chunks: Vec<Vec<Quad>>,
    pub(super) patches: Vec<IconPatch>,
}

impl QuadArena {
    const INITIAL_CHUNK_CAP: usize = 32;
    pub(super) const MAX_CHUNK_CAP: usize = 1024;

    pub(crate) fn cache_bytes(&self) -> usize {
        use crate::vec_bytes as bytes;
        // Symbols share chunks. Include the arena's directory and each allocation once.
        bytes(&self.chunks) + self.chunks.iter().map(bytes).sum::<usize>() + bytes(&self.patches)
    }

    /// Reserve a contiguous slot for `count` quads and populate it via `fill`.
    pub(in crate::symbol) fn push_from(
        &mut self,
        count: usize,
        fill: impl FnOnce(&mut Vec<Quad>, &mut Vec<IconPatch>),
    ) -> QuadSlice {
        if count == 0 {
            return QuadSlice::default();
        }
        let needs_new = self.chunks.last().is_none_or(|c| c.capacity() - c.len() < count);
        if needs_new {
            let next_cap = self
                .chunks
                .last()
                .map_or(Self::INITIAL_CHUNK_CAP, |c| c.capacity().saturating_mul(2).min(Self::MAX_CHUNK_CAP));
            self.chunks.push(Vec::with_capacity(next_cap.max(count)));
        }
        let chunk_idx = self.chunks.len() - 1;
        let chunk = &mut self.chunks[chunk_idx];
        let start = chunk.len();
        let first_patch = self.patches.len();
        fill(chunk, &mut self.patches);
        let len = chunk.len() - start;
        debug_assert_eq!(len, count);
        let patch_end = std::num::NonZeroUsize::new(self.patches.len()).filter(|end| end.get() > first_patch);
        debug_assert!(patch_end.is_none() || self.patches.len() - first_patch == len);
        QuadSlice { chunk: chunk_idx as u32, start: start as u32, len: len as u32, patch_end }
    }

    /// Give back the rest of the last chunk.
    pub(super) fn shrink_to_fit(&mut self) {
        if let Some(chunk) = self.chunks.last_mut() {
            chunk.shrink_to_fit();
        }
        self.patches.shrink_to_fit();
    }

    #[inline]
    pub(in crate::symbol) fn patches(&self, s: QuadSlice) -> Option<&[IconPatch]> {
        s.patch_end.map(|end| &self.patches[end.get() - s.len()..end.get()])
    }

    #[inline]
    pub fn slice(&self, s: QuadSlice) -> &[Quad] {
        if s.len == 0 {
            return &[];
        }
        let start = s.start as usize;
        &self.chunks[s.chunk as usize][start..start + s.len as usize]
    }
}

/// `PlacedSymbol`: one text justification or one icon of a symbol instance.
pub struct PlacedSymbol {
    pub anchor: P,
    pub quads: QuadSlice,
    /// Packed sizes (`SIZE_PACK_FACTOR`), for source/composite sizes.
    pub size: [f64; 2],
    pub line_offset: P,
    pub line_start: usize,
    pub line_length: usize,
    pub segment: Option<usize>,
    pub writing_mode: WritingMode,
    /// Index into `SymbolBucket::features`.
    pub feature: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollisionBox {
    pub anchor: [i16; 2],
    pub x1: i16,
    pub y1: i16,
    pub x2: i16,
    pub y2: i16,
}

impl CollisionBox {
    #[inline]
    pub fn anchor_f64(&self) -> P {
        [f64::from(self.anchor[0]), f64::from(self.anchor[1])]
    }

    #[inline]
    pub fn width(&self) -> f64 {
        f64::from(self.x2) - f64::from(self.x1)
    }

    #[inline]
    pub fn height(&self) -> f64 {
        f64::from(self.y2) - f64::from(self.y1)
    }
}

pub struct SymbolInstance {
    /// Int16 anchor.
    pub anchor: P,
    /// right, center, left justified text symbols.
    pub text: [Option<usize>; 3],
    pub vertical_text: Option<usize>,
    pub icon: Option<usize>,
    pub vertical_icon: Option<usize>,
    pub text_box: Option<CollisionBox>,
    pub vertical_text_box: Option<CollisionBox>,
    pub icon_box: Option<CollisionBox>,
    pub vertical_icon_box: Option<CollisionBox>,
    /// Index in `SymbolBucket::features`, shared with the placed glyphs and icons.
    pub feature: usize,
    pub num_glyph_vertices: usize,
    pub num_vertical_glyph_vertices: usize,
    pub num_icon_vertices: usize,
    pub collision_circle_diameter: Option<f64>,
    pub text_box_scale: f32,
    /// The text takes part in placement but waits for glyphs.
    pub reserved: bool,
    /// `text-variable-anchor(-offset)`: anchors with their offsets (em units, Float32).
    pub anchor_offsets: Box<[(&'static str, [f32; 2])]>,
    /// The label in character cells.
    #[cfg(feature = "scene-capture")]
    pub cells: Option<Arc<crate::scene::CellText>>,
}

const FLAG_TEXT_HASH: u8 = 1 << 0;
const FLAG_ICON_HASH: u8 = 1 << 1;
const FLAG_SORT_KEY: u8 = 1 << 2;

#[derive(Clone)]
pub struct SymbolFeature {
    pub f: BucketFeature,
    /// Temporary layout paths. Adjacent line labels may merge them.
    pub geometry: Vec<Vec<P>>,
    pub text: Option<FeatureText>,
    icon_hash: u64,
    sort_key: f64,
    icon_image: Option<Rc<crate::sprite::StyleImage>>,
    height_offset: f32,
    flags: u8,
}

impl SymbolFeature {
    pub(super) fn new(f: BucketFeature, text: Option<FeatureText>) -> Self {
        Self {
            f,
            geometry: Vec::new(),
            text,
            icon_hash: 0,
            sort_key: 0.0,
            icon_image: None,
            height_offset: 0.0,
            flags: 0,
        }
    }

    #[inline]
    pub(super) fn set_height_offset(&mut self, meters: f64) {
        self.height_offset = if meters.is_finite() { meters as f32 } else { 0.0 };
    }

    #[inline]
    pub(super) fn set_icon(&mut self, icon: Option<FeatureIcon>) {
        match icon {
            Some(icon) => {
                self.icon_hash = icon.hash;
                self.icon_image = icon.image;
                self.flags |= FLAG_ICON_HASH;
            }
            None => {
                self.icon_hash = 0;
                self.icon_image = None;
                self.flags &= !FLAG_ICON_HASH;
            }
        }
    }

    #[inline]
    pub(super) fn set_sort_key(&mut self, key: Option<f64>) {
        match key {
            Some(key) => {
                self.sort_key = key;
                self.flags |= FLAG_SORT_KEY;
            }
            None => {
                self.sort_key = 0.0;
                self.flags &= !FLAG_SORT_KEY;
            }
        }
    }

    #[inline]
    pub(super) fn has_icon(&self) -> bool {
        self.flags & FLAG_ICON_HASH != 0
    }

    #[inline]
    pub(super) fn icon_image(&self) -> Option<&Rc<crate::sprite::StyleImage>> {
        self.icon_image.as_ref()
    }

    #[inline]
    pub(super) fn icon_hash(&self) -> Option<u64> {
        (self.flags & FLAG_ICON_HASH != 0).then_some(self.icon_hash)
    }

    #[inline]
    pub(super) fn sort_key(&self) -> Option<f64> {
        (self.flags & FLAG_SORT_KEY != 0).then_some(self.sort_key)
    }
}

/// Retained label string on [`BucketSymbol`]: 16 bytes (same as `Box<str>`), zero-alloc when
/// empty, and shares the feature's `Arc<str>` without copying when plain text is retained.
#[derive(Default, Clone)]
pub struct BucketText(Option<Arc<str>>);

impl Deref for BucketText {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        self.0.as_deref().unwrap_or("")
    }
}

impl AsRef<str> for BucketText {
    #[inline]
    fn as_ref(&self) -> &str {
        self
    }
}

impl std::fmt::Display for BucketText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self)
    }
}

/// Per-feature metadata retained by a built [`SymbolBucket`] for placement, fade matching, and
/// paint evaluation. Drops layout-only geometry, font stacks, icon names, and formatted sections.
pub struct BucketSymbol {
    pub f: BucketFeature,
    /// Concatenated text for cross-tile border tie-breaking (`tiled` views only).
    pub text: BucketText,
    /// Per-section `text-color` overrides; empty unless formatted text overrides color.
    pub text_colors: Box<[Option<crate::expression::color::Color>]>,
    /// Content hashes for stationary fade matching (validity tracked in `flags`).
    text_hash: u64,
    icon_hash: u64,
    sort_key: f64,
    /// Per-feature `symbol-height-offset` in meters (used when data-driven on point symbols).
    height_offset: f32,
    flags: u8,
}

impl BucketSymbol {
    #[inline]
    pub fn height_offset(&self) -> f64 {
        f64::from(self.height_offset)
    }

    #[inline]
    pub fn text_hash(&self) -> Option<u64> {
        (self.flags & FLAG_TEXT_HASH != 0).then_some(self.text_hash)
    }

    #[inline]
    pub fn icon_hash(&self) -> Option<u64> {
        (self.flags & FLAG_ICON_HASH != 0).then_some(self.icon_hash)
    }

    #[inline]
    pub fn sort_key(&self) -> Option<f64> {
        (self.flags & FLAG_SORT_KEY != 0).then_some(self.sort_key)
    }

    pub(super) fn from_feature(feature: SymbolFeature, tiled: bool) -> Self {
        let mut flags = feature.flags & (FLAG_ICON_HASH | FLAG_SORT_KEY);
        let icon_hash = feature.icon_hash().unwrap_or(0);
        let sort_key = feature.sort_key().unwrap_or(0.0);
        let (text, text_colors, text_hash) = match feature.text {
            Some(FeatureText { content: TextContent::Plain(s), .. }) => {
                let mut hash = FxHasher::default();
                s.hash(&mut hash);
                flags |= FLAG_TEXT_HASH;
                let text = if tiled && !s.is_empty() { BucketText(Some(s)) } else { BucketText(None) };
                (text, Box::default(), hash.finish())
            }
            Some(FeatureText { content: TextContent::Formatted(t), .. }) => {
                let mut hash = FxHasher::default();
                for section in &t.sections {
                    section.text.hash(&mut hash);
                }
                flags |= FLAG_TEXT_HASH;
                let text = if tiled {
                    match t.sections.as_slice() {
                        [] => BucketText(None),
                        [only] if only.text.is_empty() => BucketText(None),
                        [only] => BucketText(Some(Arc::from(only.text.as_str()))),
                        many => {
                            let len: usize = many.iter().map(|s| s.text.len()).sum();
                            if len == 0 {
                                BucketText(None)
                            } else {
                                let mut buf = String::with_capacity(len);
                                for s in many {
                                    buf.push_str(&s.text);
                                }
                                BucketText(Some(Arc::from(buf)))
                            }
                        }
                    }
                } else {
                    BucketText(None)
                };
                let text_colors = if t.sections.iter().any(|s| s.text_color.is_some()) {
                    t.sections.iter().map(|s| s.text_color).collect()
                } else {
                    Box::default()
                };
                (text, text_colors, hash.finish())
            }
            None => (BucketText(None), Box::default(), 0),
        };
        let height_offset = feature.height_offset;
        Self { f: feature.f, text, text_colors, text_hash, icon_hash, sort_key, height_offset, flags }
    }
}

pub struct SymbolBucket {
    /// Of these contents, which never change under one id.
    pub(crate) id: u64,
    /// Layer whose glyphs were resolved before this bucket was built.
    pub(crate) glyph_layer: Option<usize>,
    /// Anchors already in viewport CSS pixels, including the drawing margin.
    pub(crate) screen_points: bool,
    pub tile: RenderTile,
    pub features: Vec<BucketSymbol>,
    pub instances: Vec<SymbolInstance>,
    pub text: Vec<PlacedSymbol>,
    pub icon: Vec<PlacedSymbol>,
    /// Shared arena holding all text and icon quads for this bucket.
    pub quads: QuadArena,
    /// Tile coordinates shared by all anchors on a line. Distances are measured after projection.
    pub line_vertices: Vec<[i16; 2]>,
    pub text_size: SizeData,
    pub icon_size: SizeData,
    pub sdf_icons: bool,
    pub icons_need_linear: bool,
    /// Whether any label is in a cursive script, whose joined letters a halo drawn in the same
    /// pass as the text would cut through (`hasCursiveText`).
    pub has_cursive_text: bool,
    pub icons_in_text: bool,
    /// What each feature contributes to the flags above, if features can be replaced.
    pub(crate) demands: Vec<u8>,
    pub(crate) edits: crate::render::Edits,
    /// `(sort key, first instance, end instance)`.
    pub sort_key_ranges: Vec<(f64, usize, usize)>,
    pub tile_pixel_ratio: f64,
    pub can_overlap: bool,
    pub sort_features_by_y: bool,
    // Anchors and feature indices are immutable after layout. Retain just the
    // last bearing, shared by placement, both draw passes and hit testing.
    pub(in crate::symbol) viewport_order: std::cell::RefCell<Option<(u64, Rc<[usize]>)>>,
    /// Made by the first placement that can skip labels.
    pub(crate) spots: std::cell::OnceCell<crate::symbol::nearby::Spots>,
    /// `text-writing-mode` (point placement) includes vertical.
    pub allow_vertical_placement: bool,
    /// `text-writing-mode` in order (point placement).
    pub writing_modes: &'static [WritingMode],
    /// Tile-space anchor points of labels that had no PBF/local glyphs (e.g. emoji in terminal styles).
    #[cfg(feature = "scene-capture")]
    pub fallback_labels: Vec<(P, usize)>,
}

impl SymbolBucket {
    pub(super) fn next_id() -> u64 {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    pub(super) fn push_line(&mut self, line: &[P]) -> Range<usize> {
        let start = self.line_vertices.len();
        self.line_vertices.extend(line.iter().map(|p| p.map(to_i16)));
        start..self.line_vertices.len()
    }

    #[inline]
    pub(in crate::symbol) fn line_vertex(&self, index: usize) -> P {
        self.line_vertices[index].map(f64::from)
    }

    #[inline]
    pub fn quads(&self, sym: &PlacedSymbol) -> &[Quad] {
        self.quads.slice(sym.quads)
    }
}

/// Layout properties with `auto` resolved (`SymbolStyleLayer.recalculate`).
#[derive(PartialEq)]
pub struct Resolved {
    pub placement: &'static str,
    pub text_rotation_alignment: &'static str,
    pub text_pitch_alignment: &'static str,
    pub icon_rotation_alignment: &'static str,
    pub icon_pitch_alignment: &'static str,
    pub z_order: &'static str,
    pub sort_by_key: bool,
    /// `symbol-height-anchor` is `"absolute"` (point placement only).
    pub height_anchor_absolute: bool,
    /// `Some(meters)` when `symbol-height-offset` is feature-constant (or 0.0 when unset);
    /// `None` when data-driven (read per-feature from `BucketSymbol::height_offset`).
    pub height_offset_const: Option<f64>,
}

impl Resolved {
    /// Point symbol elevation offset in meters for feature `fi` of `bucket`.
    #[inline]
    pub(crate) fn height_offset(&self, bucket: &SymbolBucket, fi: usize) -> f64 {
        if self.placement != "point" {
            return 0.0;
        }
        match self.height_offset_const {
            Some(v) => v,
            None => bucket.features[fi].height_offset(),
        }
    }

    /// Placement and drawing use the current camera even when reusing a tile bucket.
    pub fn for_view(layer: &Layer, ctx: &Ctx, _tile: &RenderTile) -> Resolved {
        Self::at_zoom(layer, ctx, ctx.transform.zoom)
    }

    fn at_zoom(layer: &Layer, ctx: &Ctx, zoom: f64) -> Resolved {
        let names = ctx.images.names();
        let lookup = |name: &str| names.contains(name);
        let eval_ctx = ctx.eval_context(zoom).with_image_lookup(&lookup);
        Self::eval_in(layer, ctx, &eval_ctx)
    }

    pub(in crate::symbol) fn eval_in(layer: &Layer, _ctx: &Ctx, eval_ctx: &crate::expression::EvalContext) -> Resolved {
        use crate::expression::style::Layout as K;
        let eval = |n: K| layer.layout(n).evaluate(eval_ctx);
        let placement = match eval(K::SymbolPlacement).as_str().unwrap_or("") {
            "point" => "point",
            "line" => "line",
            "line-center" => "line-center",
            _ => "",
        };
        let auto = |v: &str| match v {
            "auto" => {
                if placement != "point" {
                    "map"
                } else {
                    "viewport"
                }
            }
            "map" => "map",
            "viewport" => "viewport",
            "viewport-glyph" => "viewport-glyph",
            _ => "",
        };
        let text_rotation_alignment = auto(eval(K::TextRotationAlignment).as_str().unwrap_or(""));
        let icon_rotation_alignment = if layer.layout(K::IconRotationAlignment).is_feature_constant() {
            auto(eval(K::IconRotationAlignment).as_str().unwrap_or(""))
        } else {
            auto("auto")
        };
        let pitch = |v: &str, rot: &str| match v {
            "auto" => {
                if rot == "map" {
                    "map"
                } else {
                    "viewport"
                }
            }
            "map" => "map",
            "viewport" => "viewport",
            _ => "",
        };
        let text_pitch_alignment = pitch(eval(K::TextPitchAlignment).as_str().unwrap_or(""), text_rotation_alignment);
        let icon_pitch_alignment = pitch(eval(K::IconPitchAlignment).as_str().unwrap_or(""), icon_rotation_alignment);
        // Character cells can neither turn nor follow a line.
        #[cfg(feature = "scene-capture")]
        let (text_rotation_alignment, text_pitch_alignment) = if _ctx.cells.is_some() {
            ("viewport", "viewport")
        } else {
            (text_rotation_alignment, text_pitch_alignment)
        };
        let z_order = match eval(K::SymbolZOrder).as_str().unwrap_or("") {
            "auto" => "auto",
            "viewport-y" => "viewport-y",
            "source" => "source",
            _ => "",
        };
        let sort_by_key = z_order != "viewport-y" && !layer.layout(K::SymbolSortKey).is_constant();
        let height_anchor_absolute = placement == "point" && eval(K::SymbolHeightAnchor).as_str() == Some("absolute");
        let height_prop = layer.layout(K::SymbolHeightOffset);
        let height_offset_const = if placement != "point" || !layer.layout_properties().is_set(K::SymbolHeightOffset) {
            Some(0.0)
        } else if height_prop.is_feature_constant() {
            let v = num(&height_prop.evaluate(eval_ctx));
            Some(if v.is_finite() { v } else { 0.0 })
        } else {
            None
        };
        Resolved {
            placement,
            text_rotation_alignment,
            text_pitch_alignment,
            icon_rotation_alignment,
            icon_pitch_alignment,
            z_order,
            sort_by_key,
            height_anchor_absolute,
            height_offset_const,
        }
    }

    pub fn text_along_line(&self) -> bool {
        self.text_rotation_alignment != "viewport" && self.placement != "point"
    }
}

/// `getOverlapMode` reusing an existing `EvalContext`.
pub(in crate::symbol) fn overlap_mode_in(
    layer: &Layer,
    eval_ctx: &crate::expression::EvalContext,
    key: crate::expression::style::Layout,
) -> &'static str {
    layer.layout_properties().overlap_mode(key, eval_ctx).unwrap_or("never")
}

/// `getOverlapMode`.
pub fn overlap_mode(layer: &Layer, ctx: &Ctx, tile: &RenderTile, kind: &str) -> &'static str {
    use crate::expression::style::Layout as K;
    let key = if kind == "text" { K::TextOverlap } else { K::IconOverlap };
    let names = ctx.images.names();
    let lookup = |name: &str| names.contains(name);
    let eval_ctx = ctx.eval_context(tile.overscaled_z as f64).with_image_lookup(&lookup);
    overlap_mode_in(layer, &eval_ctx, key)
}
