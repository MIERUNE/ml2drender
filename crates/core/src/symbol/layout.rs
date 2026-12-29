//! Symbol bucket construction (`SymbolBucket.populate` + `performSymbolLayout`): text and icon
//! evaluation, shaping, anchors, quads and collision boxes for one tile of one layer.

use std::borrow::Cow;
use std::cell::Cell;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use crate::hash::FxHasher;

use super::anchors::{self, Anchor, P};
use super::arabic;
use super::glyphs::{BORDER, Glyphs};
use super::shaping::{self, IMAGE_PADDING, ONE_EM, PositionedIcon, SHAPING_DEFAULT_OFFSET, Shaping, Tex, WritingMode};
use super::unicode;
use crate::expression::style::resolve_tokens;
use crate::expression::{Kind, Value};
use crate::expression::{js::round as js_round, value::Formatted};
use crate::hash::HashMap;
use crate::mvt::GeomType;
use crate::render::{BucketFeature, Ctx, EXTENT, TileFeatures, num, num2};
use crate::style::{Layer, PropertyValue};
use crate::tile::RenderTile;

const SIZE_PACK_FACTOR: f64 = 128.0;
const MAX_PACKED_SIZE: f64 = 255.0 * SIZE_PACK_FACTOR;
const BASELINE_OFFSET: f64 = 7.0;

#[inline]
pub(super) fn to_i16(v: f64) -> i16 {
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
    fn new(p: &PropertyValue, tile_zoom: f64, ctx: &Ctx) -> SizeData {
        let crate::expression::analysis::ZoomCurve { kind, stops, interpolation: interp, .. } = p.curve();
        let eval = |z: f64| num(&p.evaluate(&ctx.eval_context(z)));
        match kind {
            Kind::Constant => SizeData::Constant(eval(tile_zoom + 1.0)),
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
            Kind::Camera if stops.is_empty() => SizeData::Constant(eval(tile_zoom + 1.0)),
            Kind::Camera => {
                let sizes = stops
                    .iter()
                    .map(|&z| {
                        eval(if z == f64::NEG_INFINITY { stops.get(1).copied().unwrap_or(tile_zoom) - 1.0 } else { z })
                    })
                    .collect();
                SizeData::Camera { stops: stops.into_owned(), sizes, layout_size: eval(tile_zoom + 1.0), interp }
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
pub(super) struct IconPatch {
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

    fn pack(rect: [f64; 4], pixel_offset_tl: P, pixel_offset_br: P, min_font_scale: P) -> Self {
        Self {
            rect: rect.map(|v| v as f32),
            pixel_offset_tl: [to_i16(pixel_offset_tl[0] * 16.0), to_i16(pixel_offset_tl[1] * 16.0)],
            pixel_offset_br: [to_i16(pixel_offset_br[0] * 16.0), to_i16(pixel_offset_br[1] * 16.0)],
            min_font_scale: [to_i16(min_font_scale[0] * 256.0), to_i16(min_font_scale[1] * 256.0)],
        }
    }
}

impl Quad {
    fn pack(corners: [P; 4], tex: Tex, glyph_offset: P, section: usize) -> Self {
        let y = glyph_offset[1];
        Self {
            corners: corners.map(|o| [to_i16(js_round(o[0] * 32.0)), to_i16(js_round((y + o[1]) * 32.0))]),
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
    chunks: Vec<Vec<Quad>>,
    patches: Vec<IconPatch>,
}

impl QuadArena {
    const INITIAL_CHUNK_CAP: usize = 32;
    const MAX_CHUNK_CAP: usize = 1024;

    #[cfg(test)]
    pub(crate) fn cache_bytes(&self) -> usize {
        use crate::cache_profile::bytes;
        // Symbols share chunks. Include the arena's directory and each allocation once.
        bytes(&self.chunks) + self.chunks.iter().map(bytes).sum::<usize>() + bytes(&self.patches)
    }

    /// Reserve a contiguous slot for `count` quads and populate it via `fill`.
    pub(super) fn push_from(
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

    #[inline]
    pub(super) fn patches(&self, s: QuadSlice) -> Option<&[IconPatch]> {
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

#[derive(Debug, Clone, Copy)]
pub struct CollisionBox {
    pub anchor: P,
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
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
    pub text_box_scale: f64,
    /// `text-variable-anchor(-offset)`: anchors with their offsets (em units).
    pub anchor_offsets: Vec<(String, P)>,
    /// The label in character cells.
    #[cfg(feature = "scene-capture")]
    pub cells: Option<Arc<crate::scene::CellText>>,
}

#[derive(Clone)]
pub struct SymbolFeature {
    pub f: BucketFeature,
    /// Temporary layout paths. Adjacent line labels may merge them.
    pub geometry: Vec<Vec<P>>,
    pub text: Option<FeatureText>,
    icon: Option<FeatureIcon>,
    pub sort_key: Option<f64>,
}

/// Per-feature metadata retained by a built [`SymbolBucket`] for placement, fade matching, and
/// paint evaluation. Drops layout-only geometry, font stacks, icon names, and formatted sections.
pub struct BucketSymbol {
    pub f: BucketFeature,
    /// Concatenated text for cross-tile border tie-breaking (`tiled` views only).
    pub text: Box<str>,
    /// Per-section `text-color` overrides; empty unless formatted text overrides color.
    pub text_colors: Box<[Option<crate::expression::color::Color>]>,
    /// Content hashes for stationary fade matching.
    pub text_hash: Option<u64>,
    pub icon_hash: Option<u64>,
    pub sort_key: Option<f64>,
}

impl BucketSymbol {
    fn from_feature(feature: SymbolFeature, tiled: bool) -> Self {
        let (text, text_colors, text_hash) = match feature.text {
            Some(FeatureText { formatted: t, .. }) => {
                let mut hash = FxHasher::default();
                for section in &t.sections {
                    section.text.hash(&mut hash);
                }
                let text = if tiled {
                    t.sections.iter().map(|s| s.text.as_str()).collect::<String>().into_boxed_str()
                } else {
                    Box::default()
                };
                let text_colors = if t.sections.iter().any(|s| s.text_color.is_some()) {
                    t.sections.iter().map(|s| s.text_color).collect()
                } else {
                    Box::default()
                };
                (text, text_colors, Some(hash.finish()))
            }
            None => (Box::default(), Box::default(), None),
        };
        let icon_hash = feature.icon.map(|icon| icon.hash);
        Self { f: feature.f, text, text_colors, text_hash, icon_hash, sort_key: feature.sort_key }
    }
}

pub struct SymbolBucket {
    /// Layer whose glyphs were resolved before this bucket was built.
    pub(crate) glyph_layer: Option<usize>,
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
    /// `(sort key, first instance, end instance)`.
    pub sort_key_ranges: Vec<(f64, usize, usize)>,
    pub tile_pixel_ratio: f64,
    pub can_overlap: bool,
    pub sort_features_by_y: bool,
    // Anchors and feature indices are immutable after layout. Retain just the
    // last bearing, shared by placement, both draw passes and hit testing.
    pub(super) viewport_order: std::cell::RefCell<Option<(u64, Rc<[usize]>)>>,
    /// `text-writing-mode` (point placement) includes vertical.
    pub allow_vertical_placement: bool,
    /// `text-writing-mode` in order (point placement).
    pub writing_modes: Vec<WritingMode>,
    /// Tile-space anchor points of labels that had no PBF/local glyphs (e.g. emoji in terminal styles).
    #[cfg(feature = "scene-capture")]
    pub fallback_labels: Vec<(P, usize)>,
}

impl SymbolBucket {
    fn push_line(&mut self, line: &[P]) -> Range<usize> {
        let start = self.line_vertices.len();
        self.line_vertices.extend(line.iter().map(|p| p.map(to_i16)));
        start..self.line_vertices.len()
    }

    #[inline]
    pub(super) fn line_vertex(&self, index: usize) -> P {
        self.line_vertices[index].map(f64::from)
    }

    #[inline]
    pub fn quads(&self, sym: &PlacedSymbol) -> &[Quad] {
        self.quads.slice(sym.quads)
    }
}

/// Layout properties with `auto` resolved (`SymbolStyleLayer.recalculate`).
pub struct Resolved {
    pub placement: String,
    pub text_rotation_alignment: String,
    pub text_pitch_alignment: String,
    pub icon_rotation_alignment: String,
    pub icon_pitch_alignment: String,
    pub z_order: String,
    pub sort_by_key: bool,
}

impl Resolved {
    pub fn new(layer: &Layer, ctx: &Ctx, tile: &RenderTile) -> Resolved {
        Self::at_zoom(layer, ctx, tile, tile.overscaled_z as f64)
    }

    /// Placement and drawing use the current camera even when reusing a tile bucket.
    pub fn for_view(layer: &Layer, ctx: &Ctx, tile: &RenderTile) -> Resolved {
        Self::at_zoom(layer, ctx, tile, ctx.transform.zoom)
    }

    fn at_zoom(layer: &Layer, ctx: &Ctx, tile: &RenderTile, zoom: f64) -> Resolved {
        let s = |n: crate::expression::style::Layout| {
            ctx.eval(layer.layout(n), None, tile, zoom).as_str().unwrap_or("").to_string()
        };
        let placement = s(crate::expression::style::Layout::SymbolPlacement);
        let auto = |v: String| {
            if v == "auto" { if placement != "point" { "map".into() } else { "viewport".into() } } else { v }
        };
        let text_rotation_alignment = auto(s(crate::expression::style::Layout::TextRotationAlignment));
        let icon_rotation_alignment =
            if layer.layout(crate::expression::style::Layout::IconRotationAlignment).is_feature_constant() {
                auto(s(crate::expression::style::Layout::IconRotationAlignment))
            } else {
                auto("auto".into())
            };
        let pitch = |v: String, rot: &str| {
            if v == "auto" { if rot == "map" { "map".into() } else { "viewport".into() } } else { v }
        };
        let text_pitch_alignment =
            pitch(s(crate::expression::style::Layout::TextPitchAlignment), &text_rotation_alignment);
        let icon_pitch_alignment =
            pitch(s(crate::expression::style::Layout::IconPitchAlignment), &icon_rotation_alignment);
        // Character cells can neither turn nor follow a line.
        #[cfg(feature = "scene-capture")]
        let (text_rotation_alignment, text_pitch_alignment) = if ctx.cells.is_some() {
            ("viewport".to_owned(), "viewport".to_owned())
        } else {
            (text_rotation_alignment, text_pitch_alignment)
        };
        let z_order = s(crate::expression::style::Layout::SymbolZOrder);
        let sort_by_key =
            z_order != "viewport-y" && !layer.layout(crate::expression::style::Layout::SymbolSortKey).is_constant();
        Resolved {
            placement,
            text_rotation_alignment,
            text_pitch_alignment,
            icon_rotation_alignment,
            icon_pitch_alignment,
            z_order,
            sort_by_key,
        }
    }

    pub fn text_along_line(&self) -> bool {
        self.text_rotation_alignment != "viewport" && self.placement != "point"
    }
}

/// `getOverlapMode`.
pub fn overlap_mode(layer: &Layer, ctx: &Ctx, tile: &RenderTile, kind: &str) -> &'static str {
    use crate::expression::style::Layout as K;
    let key = if kind == "text" { K::TextOverlap } else { K::IconOverlap };
    let names = ctx.images.names();
    let lookup = |name: &str| names.contains(name);
    let eval_ctx = ctx.eval_context(tile.overscaled_z as f64).with_image_lookup(&lookup);
    layer.layout_properties().overlap_mode(key, &eval_ctx).unwrap_or("never")
}

#[derive(Clone)]
pub struct FeatureText {
    pub formatted: Arc<Formatted>,
    font_stack: Rc<str>,
}

fn font_stack(font: &Value) -> Rc<str> {
    match font {
        Value::Array(a) if a.len() == 1 => Rc::from(a[0].as_str().unwrap_or("")),
        Value::Array(a) => a.iter().map(|v| v.as_str().unwrap_or("")).collect::<Vec<_>>().join(",").into(),
        _ => Rc::from(""),
    }
}

/// Text inputs shared by all features in a tile. Feature-dependent values are resolved later.
#[derive(Default)]
struct LabelStyle {
    has_text: bool,
    /// `text-field`, if the same expression result for every feature (before token resolution).
    text_field: Option<Arc<Formatted>>,
    /// The font stack, if the same for every feature.
    font: Option<Rc<str>>,
    /// `text-transform`, if the same for every feature.
    transform: Option<Value>,
    /// Whether `text-field` is resolved for `{token}`s.
    text_tokens: bool,
}

fn value_to_formatted(v: &Value) -> Arc<Formatted> {
    match v {
        Value::Formatted(t) => Arc::clone(t),
        Value::Null => Arc::new(Formatted::new(vec![])),
        v => Arc::new(Formatted::from(v.to_js_string())),
    }
}

impl LabelStyle {
    fn new(layer: &Layer, ctx: &Ctx, tile: &RenderTile) -> Self {
        let text_prop = layer.layout(crate::expression::style::Layout::TextField);
        let text_field = if text_prop.is_constant() {
            let v = ctx.layout(layer, crate::expression::style::Layout::TextField, None, tile);
            let empty = match &v {
                Value::String(s) => s.is_empty(),
                Value::Formatted(t) => t.is_empty(),
                Value::Null => true,
                _ => false,
            };
            if empty {
                return Self::default();
            }
            Some(value_to_formatted(&v))
        } else if text_prop.is_feature_constant() {
            Some(value_to_formatted(&ctx.layout(layer, crate::expression::style::Layout::TextField, None, tile)))
        } else {
            None
        };
        let font_prop = layer.layout(crate::expression::style::Layout::TextFont);
        let font = font_prop
            .is_feature_constant()
            .then(|| ctx.layout(layer, crate::expression::style::Layout::TextFont, None, tile));
        if font_prop.is_constant() && matches!(&font, Some(Value::Array(a)) if a.is_empty()) {
            return Self::default();
        }
        let transform = layer
            .layout(crate::expression::style::Layout::TextTransform)
            .is_feature_constant()
            .then(|| ctx.layout(layer, crate::expression::style::Layout::TextTransform, None, tile));
        LabelStyle {
            has_text: true,
            text_field,
            font: font.as_ref().map(font_stack),
            transform,
            text_tokens: layer.layout_properties().resolves_tokens(crate::expression::style::Layout::TextField),
        }
    }
}

/// The text of a feature (`text-field` with tokens and `text-transform`), if the layer has text.
fn feature_text(style: &LabelStyle, f: &BucketFeature, row: &[Value]) -> Option<FeatureText> {
    if !style.has_text {
        return None;
    }
    // Only dynamic properties occupy a slot, in the order requested by prepare_labels.
    let mut values = row.iter();
    let mut text = match &style.text_field {
        Some(template) => Arc::clone(template),
        None => value_to_formatted(values.next().expect("text-field")),
    };
    let font_stack = match &style.font {
        Some(stack) => Rc::clone(stack),
        None => font_stack(values.next().expect("text-font")),
    };
    let transform = style.transform.as_ref().unwrap_or_else(|| values.next().expect("text-transform"));
    let case_transform = matches!(transform.as_str(), Some("uppercase" | "lowercase"));
    let needs_arabic = || text.sections.iter().any(|s| !s.text.is_ascii() && s.text.chars().any(unicode::is_arabic));
    if style.text_tokens || case_transform || needs_arabic() {
        let formatted = Arc::make_mut(&mut text);
        if style.text_tokens {
            for s in &mut formatted.sections {
                s.text = resolve_tokens(&f.feature.properties, &s.text);
            }
        }
        for s in &mut formatted.sections {
            match transform.as_str() {
                Some("uppercase") => s.text = s.text.to_uppercase(),
                Some("lowercase") => s.text = s.text.to_lowercase(),
                _ => {}
            }
            if let Cow::Owned(shaped) = arabic::shape(&s.text) {
                s.text = shaped;
            }
        }
    }
    Some(FeatureText { formatted: text, font_stack })
}

// Keep the name hash even for missing images. Fade matching and line clipping
// distinguish a named icon from an empty icon-image.
#[derive(Clone)]
struct FeatureIcon {
    hash: u64,
    image: Option<Rc<crate::sprite::StyleImage>>,
}

impl FeatureIcon {
    fn resolve(ctx: &Ctx, name: &str) -> Option<Self> {
        if name.is_empty() {
            return None;
        }
        let mut hash = FxHasher::default();
        name.hash(&mut hash);
        Some(Self { hash: hash.finish(), image: ctx.images.get(name).cloned() })
    }

    fn from_value(ctx: &Ctx, value: &Value) -> Option<Self> {
        match value {
            Value::ResolvedImage(i) => Self::resolve(ctx, &i.name),
            Value::String(s) => Self::resolve(ctx, s),
            _ => None,
        }
    }
}

// The VM sees a literal token template as feature-independent. Only the
// renderer expands its fields, so share the template but not the result.
enum IconInput<'a> {
    Shared(Option<FeatureIcon>),
    Template(Arc<str>),
    Dynamic(&'a PropertyValue),
}

impl<'a> IconInput<'a> {
    fn new(layer: &'a Layer, ctx: &Ctx, tile: &RenderTile) -> Self {
        let key = crate::expression::style::Layout::IconImage;
        let prop = layer.layout(key);
        if !prop.is_feature_constant() {
            return Self::Dynamic(prop);
        }
        let value = ctx.eval(prop, None, tile, tile.overscaled_z as f64);
        if let Value::String(s) = &value
            && s.contains('{')
            && layer.layout_properties().resolves_tokens(key)
        {
            return Self::Template(Arc::clone(s));
        }
        Self::Shared(FeatureIcon::from_value(ctx, &value))
    }

    fn get(&self, ctx: &Ctx, tile: &RenderTile, f: &BucketFeature) -> Option<FeatureIcon> {
        match self {
            Self::Shared(icon) => icon.clone(),
            Self::Template(s) => FeatureIcon::resolve(ctx, &resolve_tokens(&f.feature.properties, s)),
            Self::Dynamic(prop) => {
                FeatureIcon::from_value(ctx, &ctx.eval(prop, Some(f), tile, tile.overscaled_z as f64))
            }
        }
    }
}

/// Glyph-only previews may still need the same filtered labels on the next
/// delivery. The completed layout consumes them, leaving just the code points.
#[derive(Default)]
pub struct GlyphPlan {
    pub previewed: bool,
    pub dependencies: super::glyphs::Dependencies,
    pub labels: HashMap<(usize, RenderTile), Vec<SymbolFeature>>,
}

/// Delay geometry, icon lookup and sorting until the bucket is built.
fn prepare_labels(layer: &Layer, ctx: &Ctx, tf: &TileFeatures, style: &LabelStyle) -> Vec<SymbolFeature> {
    let features = ctx.bucket_features(layer, tf, None);
    if features.is_empty() {
        return Vec::new();
    }
    let names = ctx.images.names();
    let lookup = |name: &str| names.contains(name);
    let env = ctx.eval_environment(tf.tile.overscaled_z as f64).with_image_lookup(&lookup);
    use crate::expression::style::Layout;
    let dynamic = || {
        [
            style.text_field.is_none().then_some(Layout::TextField),
            style.font.is_none().then_some(Layout::TextFont),
            style.transform.is_none().then_some(Layout::TextTransform),
        ]
        .into_iter()
        .flatten()
    };
    let mut text_scan = if style.has_text && dynamic().next().is_some() {
        let plan = layer.text_field_plan.get_or_init(|| Rc::new(layer.property_plan(dynamic())));
        let scan = plan.scan(&env);
        Some(scan)
    } else {
        None
    };
    features
        .into_iter()
        .map(|f| {
            let row = text_scan.as_mut().map_or(&[][..], |scan| f.properties(scan, None));
            #[cfg(test)]
            for (key, value) in dynamic().zip(row) {
                assert_eq!(value.to_json(), ctx.layout(layer, key, Some(&f), &tf.tile).to_json());
            }
            let text = feature_text(style, &f, row);
            SymbolFeature { f, geometry: Vec::new(), text, icon: None, sort_key: None }
        })
        .collect()
}

/// Glyph ranges a tile's features need: `(font stack, range)`.
pub fn glyph_dependencies(
    layer: &Layer,
    ctx: &Ctx,
    tf: &TileFeatures,
    out: &mut crate::symbol::glyphs::Dependencies,
) -> Option<Vec<SymbolFeature>> {
    let style = LabelStyle::new(layer, ctx, &tf.tile);
    if !style.has_text || tf.layer.features.is_empty() {
        return None;
    }
    let res = Resolved::new(layer, ctx, &tf.tile);
    let keep_upright = ctx.layout(layer, crate::expression::style::Layout::TextKeepUpright, None, &tf.tile).is_truthy();
    let allow_vertical = res.placement == "point"
        && matches!(ctx.layout(layer, crate::expression::style::Layout::TextWritingMode, None, &tf.tile), Value::Array(a) if a.iter().any(|m| m.as_str() == Some("vertical")));
    let labels = prepare_labels(layer, ctx, tf, &style);
    // Code points by font stack: Latin-1 (0..256) in a 256-bit mask and higher code points
    // deduplicated by sort before updating the BTreeSets.
    let mut found: Vec<(&str, [u64; 4], Vec<u32>)> = Vec::new();
    let check_vertical = (res.text_along_line() && keep_upright) || allow_vertical;
    for ft in &labels {
        let Some(FeatureText { formatted: text, font_stack }) = &ft.text else { continue };
        // Vertical labels may swap punctuation for its vertical form.
        let vertical_forms =
            check_vertical && text.sections.iter().any(|s| unicode::allows_vertical_writing_mode(&s.text));
        for s in text.sections.iter().filter(|s| s.image.is_none()) {
            let stack = s.font_stack.as_deref().unwrap_or(font_stack);
            let i = match found.iter().position(|(f, _, _)| *f == stack) {
                Some(i) => i,
                None => {
                    found.push((stack, [0; 4], Vec::new()));
                    found.len() - 1
                }
            };
            let (_, ascii, extra) = &mut found[i];
            if !vertical_forms && s.text.is_ascii() {
                for &b in s.text.as_bytes() {
                    ascii[(b >> 6) as usize] |= 1u64 << (b & 63);
                }
            } else {
                for c in s.text.chars() {
                    let cp = c as u32;
                    if cp < 256 {
                        ascii[(cp >> 6) as usize] |= 1u64 << (cp & 63);
                    } else {
                        extra.push(cp);
                    }
                    if vertical_forms && let Some(v) = unicode::verticalized(c) {
                        let vcp = v as u32;
                        if vcp < 256 {
                            ascii[(vcp >> 6) as usize] |= 1u64 << (vcp & 63);
                        } else {
                            extra.push(vcp);
                        }
                    }
                }
            }
        }
    }
    for (stack, ascii, mut extra) in found {
        let set = match out.get_mut(stack) {
            Some(set) => set,
            None => out.entry(stack.to_owned()).or_default(),
        };
        for (word_idx, mut bits) in ascii.into_iter().enumerate() {
            let base = (word_idx as u32) << 6;
            while bits != 0 {
                let tz = bits.trailing_zeros();
                set.insert(base + tz);
                bits &= bits - 1;
            }
        }
        if !extra.is_empty() {
            crate::sort_cold_by(&mut extra, u32::cmp);
            extra.dedup();
            set.extend(extra);
        }
    }
    Some(labels)
}

// A tile's layout environment is fixed while its symbol bucket is built.
// Resolve feature-independent inputs once, at the zoom used by each consumer.
enum LayoutInput<'a> {
    Shared(Value),
    Dynamic(&'a PropertyValue, f64),
}

impl LayoutInput<'_> {
    fn get(&self, ctx: &Ctx, tile: &RenderTile, f: &BucketFeature) -> Cow<'_, Value> {
        match self {
            Self::Shared(value) => Cow::Borrowed(value),
            Self::Dynamic(prop, zoom) => Cow::Owned(ctx.eval(prop, Some(f), tile, *zoom)),
        }
    }
}

struct LayoutInputs<'a> {
    text: &'a PropertyValue,
    icon: &'a PropertyValue,
    text_size: LayoutInput<'a>,
    text_line_height: LayoutInput<'a>,
    text_letter_spacing: LayoutInput<'a>,
    text_anchor: LayoutInput<'a>,
    text_radial_offset: LayoutInput<'a>,
    text_offset: LayoutInput<'a>,
    text_justify: LayoutInput<'a>,
    text_max_width: LayoutInput<'a>,
    icon_offset: LayoutInput<'a>,
    icon_anchor: LayoutInput<'a>,
    symbol_spacing: LayoutInput<'a>,
    text_padding: LayoutInput<'a>,
    icon_padding: LayoutInput<'a>,
    text_max_angle: LayoutInput<'a>,
    icon_text_fit: LayoutInput<'a>,
    text_rotate: LayoutInput<'a>,
    icon_rotate: LayoutInput<'a>,
    keep_upright: bool,
    next_text: LayoutInput<'a>,
    next_icon: LayoutInput<'a>,
    max_text: LayoutInput<'a>,
}

impl<'a> LayoutInputs<'a> {
    fn new(layer: &'a Layer, ctx: &Ctx, tile: &RenderTile) -> Self {
        let zoom = tile.overscaled_z as f64;
        let bind = |name: crate::expression::style::Layout, z| {
            let prop = layer.layout(name);
            if prop.is_feature_constant() {
                LayoutInput::Shared(ctx.eval(prop, None, tile, z))
            } else {
                LayoutInput::Dynamic(prop, z)
            }
        };
        Self {
            text: layer.layout(crate::expression::style::Layout::TextSize),
            icon: layer.layout(crate::expression::style::Layout::IconSize),
            text_size: bind(crate::expression::style::Layout::TextSize, zoom),
            text_line_height: bind(crate::expression::style::Layout::TextLineHeight, zoom),
            text_letter_spacing: bind(crate::expression::style::Layout::TextLetterSpacing, zoom),
            text_anchor: bind(crate::expression::style::Layout::TextAnchor, zoom),
            text_radial_offset: bind(crate::expression::style::Layout::TextRadialOffset, zoom),
            text_offset: bind(crate::expression::style::Layout::TextOffset, zoom),
            text_justify: bind(crate::expression::style::Layout::TextJustify, zoom),
            text_max_width: bind(crate::expression::style::Layout::TextMaxWidth, zoom),
            icon_offset: bind(crate::expression::style::Layout::IconOffset, zoom),
            icon_anchor: bind(crate::expression::style::Layout::IconAnchor, zoom),
            symbol_spacing: bind(crate::expression::style::Layout::SymbolSpacing, zoom),
            text_padding: bind(crate::expression::style::Layout::TextPadding, zoom),
            icon_padding: bind(crate::expression::style::Layout::IconPadding, zoom),
            text_max_angle: bind(crate::expression::style::Layout::TextMaxAngle, zoom),
            icon_text_fit: bind(crate::expression::style::Layout::IconTextFit, zoom),
            text_rotate: bind(crate::expression::style::Layout::TextRotate, zoom),
            icon_rotate: bind(crate::expression::style::Layout::IconRotate, zoom),
            keep_upright: ctx.layout(layer, crate::expression::style::Layout::TextKeepUpright, None, tile).is_truthy(),
            next_text: bind(crate::expression::style::Layout::TextSize, zoom + 1.0),
            next_icon: bind(crate::expression::style::Layout::IconSize, zoom + 1.0),
            max_text: bind(crate::expression::style::Layout::TextSize, 18.0),
        }
    }
}

impl LayoutInputs<'_> {
    fn can_cache_shaping(&self, layer: &Layer) -> bool {
        let lp = layer.layout_properties();
        layer.layout(crate::expression::style::Layout::TextFont).is_feature_constant()
            && !lp.is_set(crate::expression::style::Layout::TextVariableAnchor)
            && !lp.is_set(crate::expression::style::Layout::TextVariableAnchorOffset)
            && matches!(
                (
                    &self.text_size,
                    &self.next_text,
                    &self.text_line_height,
                    &self.text_letter_spacing,
                    &self.text_anchor,
                    &self.text_radial_offset,
                    &self.text_offset,
                    &self.text_justify,
                    &self.text_max_width,
                ),
                (
                    LayoutInput::Shared(_),
                    LayoutInput::Shared(_),
                    LayoutInput::Shared(_),
                    LayoutInput::Shared(_),
                    LayoutInput::Shared(_),
                    LayoutInput::Shared(_),
                    LayoutInput::Shared(_),
                    LayoutInput::Shared(_),
                    LayoutInput::Shared(_),
                )
            )
    }
}

#[cfg(feature = "label-reports")]
pub struct LabelText {
    pub feature: BucketFeature,
    /// The layer's filter selects the feature.
    pub selected: bool,
    pub text: String,
    /// None of the text's glyphs is available.
    pub missing_glyphs: bool,
}

pub struct Builder<'a> {
    pub layer: &'a Layer,
    pub ctx: &'a Ctx<'a>,
    pub glyphs: &'a Glyphs,
    /// A tile view (`View::tiled`): keep anchors in the tile's buffer (the view is one tile of a grid, and
    /// labels crossing its border are placed from the buffer the same way in both tiles).
    pub tiled: bool,
    /// Every glyph of the labels was looked up, so their shaping can serve later tiles.
    pub reuse_shaping: bool,
    /// Retain raw label strings and unshaped fallback anchors for pre-rasterization scene capture.
    #[cfg(feature = "scene-capture")]
    pub retain_text: bool,
}

impl Builder<'_> {
    fn lay<'n>(
        &self,
        name: impl crate::expression::style::PropertyName<'n, crate::expression::style::Layout>,
        f: Option<&BucketFeature>,
        tile: &RenderTile,
    ) -> Value {
        self.ctx.layout(self.layer, name, f, tile)
    }

    /// The label of any feature of a tile, whether or not the filters select it.
    #[cfg(feature = "label-reports")]
    pub fn label(&self, tf: &TileFeatures, index: usize) -> Option<LabelText> {
        use crate::expression::style::Layout;
        let style = LabelStyle::new(self.layer, self.ctx, &tf.tile);
        let feature = self.ctx.prepare_feature(self.layer, tf, index, false)?;
        let row: Vec<Value> = [
            (Layout::TextField, style.has_text && style.text_field.is_none()),
            (Layout::TextFont, style.has_text && style.font.is_none()),
            (Layout::TextTransform, style.has_text && style.transform.is_none()),
        ]
        .into_iter()
        .filter(|(_, dynamic)| *dynamic)
        .map(|(key, _)| self.lay(key, Some(&feature), &tf.tile))
        .collect();
        let label = feature_text(&style, &feature, &row);
        let selected = self.ctx.prepare_bucket_feature(self.layer, tf, index).is_some();
        let mut text = String::new();
        let mut missing_glyphs = !self.glyphs.has_faces();
        for s in label.iter().flat_map(|l| l.formatted.sections.iter().map(move |s| (s, l))) {
            let (section, label) = s;
            text += &section.text;
            let stack = self.glyphs.stack(section.font_stack.as_deref().unwrap_or(&label.font_stack));
            missing_glyphs &= section.image.is_none()
                && section.text.chars().all(|c| c.is_whitespace() || stack.is_none_or(|s| s.get(c).is_none()));
        }
        Some(LabelText { feature, selected, text, missing_glyphs })
    }

    pub fn prepare_labels(&self, tf: &TileFeatures) -> Vec<SymbolFeature> {
        let style = LabelStyle::new(self.layer, self.ctx, &tf.tile);
        prepare_labels(self.layer, self.ctx, tf, &style)
    }

    pub fn build(&self, tf: &TileFeatures, prepared: Option<Vec<SymbolFeature>>) -> SymbolBucket {
        let layer = self.layer;
        let tile = tf.tile;
        let zoom = tile.overscaled_z as f64;
        let tile_pixel_ratio = EXTENT / (512.0 * overscaling(&tile));
        let res = Resolved::new(layer, self.ctx, &tile);
        let can_overlap = overlap_mode(layer, self.ctx, &tile, "text") != "never"
            || overlap_mode(layer, self.ctx, &tile, "icon") != "never"
            || self.lay(crate::expression::style::Layout::TextIgnorePlacement, None, &tile).is_truthy()
            || self.lay(crate::expression::style::Layout::IconIgnorePlacement, None, &tile).is_truthy();
        let by_y = res.z_order == "viewport-y" || (res.z_order == "auto" && !res.sort_by_key);
        let mut bucket = SymbolBucket {
            glyph_layer: None,
            tile,
            features: Vec::new(),
            instances: Vec::new(),
            text: Vec::new(),
            icon: Vec::new(),
            quads: QuadArena::default(),
            line_vertices: Vec::new(),
            text_size: SizeData::new(layer.layout(crate::expression::style::Layout::TextSize), zoom, self.ctx),
            icon_size: SizeData::new(layer.layout(crate::expression::style::Layout::IconSize), zoom, self.ctx),
            sdf_icons: false,
            icons_need_linear: false,
            has_cursive_text: false,
            icons_in_text: false,
            sort_key_ranges: Vec::new(),
            tile_pixel_ratio,
            can_overlap,
            viewport_order: Default::default(),
            sort_features_by_y: by_y && can_overlap,
            allow_vertical_placement: false,
            writing_modes: Vec::new(),
            #[cfg(feature = "scene-capture")]
            fallback_labels: Vec::new(),
        };
        if res.placement == "point" {
            let mut modes = Vec::new();
            if let Value::Array(a) = self.lay(crate::expression::style::Layout::TextWritingMode, None, &tile) {
                for m in a.iter().filter_map(|v| v.as_str()) {
                    let m = if m == "vertical" { WritingMode::Vertical } else { WritingMode::Horizontal };
                    if !modes.contains(&m) {
                        modes.push(m);
                    }
                }
            }
            if modes.is_empty() {
                modes.push(WritingMode::Horizontal);
            }
            bucket.allow_vertical_placement = modes.contains(&WritingMode::Vertical);
            #[cfg(feature = "scene-capture")]
            {
                bucket.allow_vertical_placement &= self.ctx.cells.is_none();
            }
            bucket.writing_modes = modes;
        }
        let features = self.populate(&mut bucket, tf, &res, prepared);
        if features.is_empty() {
            return bucket;
        }
        let inputs = LayoutInputs::new(layer, self.ctx, &tile);
        let can_cache_shaping = inputs.can_cache_shaping(layer);
        let mut shaping_cache = HashMap::default();
        let mut compare_text: HashMap<String, Vec<P>> = HashMap::default();
        let mut sdf_icons: Option<bool> = None;
        // Most features place one instance with one text symbol. Reserve that much up front; the
        // vectors are shrunk after layout.
        bucket.instances.reserve(features.len());
        if features.iter().any(|f| f.text.is_some()) {
            bucket.text.reserve(features.len());
        }
        for (fi, feature) in features.iter().enumerate() {
            self.layout_feature(
                &mut bucket,
                feature,
                fi,
                &res,
                &inputs,
                can_cache_shaping.then_some(&mut shaping_cache),
                &mut compare_text,
                &mut sdf_icons,
            );
        }
        #[cfg(feature = "scene-capture")]
        let keep_text = self.tiled || self.retain_text;
        #[cfg(not(feature = "scene-capture"))]
        let keep_text = self.tiled;
        #[cfg(feature = "label-reports")]
        let keep_text = keep_text || self.ctx.keep_label_text;
        bucket.features = features.into_iter().map(|s| BucketSymbol::from_feature(s, keep_text)).collect();
        bucket.instances.shrink_to_fit();
        bucket.text.shrink_to_fit();
        bucket.icon.shrink_to_fit();
        bucket.line_vertices.shrink_to_fit();
        bucket.sdf_icons = sdf_icons.unwrap_or(false);
        bucket
    }

    fn populate(
        &self,
        bucket: &mut SymbolBucket,
        tf: &TileFeatures,
        res: &Resolved,
        prepared: Option<Vec<SymbolFeature>>,
    ) -> Vec<SymbolFeature> {
        let tile = tf.tile;
        let icons = IconInput::new(self.layer, self.ctx, &tile);
        let point = res.placement == "point";
        let sort_prop = res.sort_by_key.then(|| self.layer.layout(crate::expression::style::Layout::SymbolSortKey));
        let mut features = prepared.unwrap_or_else(|| self.prepare_labels(tf));
        use crate::expression::style::Layout;
        let names = self.ctx.images.names();
        let lookup = |name: &str| names.contains(name);
        let mut icon_scan = if !features.is_empty() && matches!(icons, IconInput::Dynamic(_)) && res.sort_by_key {
            let plan = self
                .layer
                .icon_sort_plan
                .get_or_init(|| Rc::new(self.layer.property_plan([Layout::IconImage, Layout::SymbolSortKey])));
            let env = self.ctx.eval_environment(tile.overscaled_z as f64).with_image_lookup(&lookup);
            let scan = plan.scan(&env);
            Some(scan)
        } else {
            None
        };
        features.retain_mut(|label| {
            let f = &mut label.f;
            label.geometry = tf.scaled_geometry(f.index);
            if point
                && !self.tiled
                && f.ty == GeomType::Point
                && label.geometry.iter().flatten().all(|p| is_outside(*p))
            {
                return false;
            }
            let text = &label.text;
            if let Some(FeatureText { formatted: t, .. }) = text {
                bucket.has_cursive_text |= t.sections.iter().any(|s| !super::unicode::allows_letter_spacing(&s.text));
            }
            let (icon, sort_key) = if let Some(scan) = &mut icon_scan {
                let row = f.properties(scan, None);
                #[cfg(test)]
                for (key, value) in [Layout::IconImage, Layout::SymbolSortKey].into_iter().zip(row) {
                    assert_eq!(value.to_json(), self.ctx.layout(self.layer, key, Some(f), &tile).to_json());
                }
                (FeatureIcon::from_value(self.ctx, &row[0]), Some(num(&row[1])))
            } else {
                let icon = icons.get(self.ctx, &tile, f);
                let sort_key = sort_prop.map(|p| num(&self.ctx.eval(p, Some(f), &tile, tile.overscaled_z as f64)));
                (icon, sort_key)
            };
            if text.is_none() && icon.is_none() {
                return false;
            }
            self.layer.promote_bucket_id(&mut f.feature);
            if self.layer.promote_id.is_some() {
                f.id = f.feature.id.clone().map(crate::mvt::FeatureId::from);
            }
            label.icon = icon;
            label.sort_key = sort_key;
            true
        });
        if res.placement == "line" {
            anchors::merge_lines(features.iter_mut().map(|s| {
                let text = s.text.as_ref().map(|t| match t.formatted.sections.as_slice() {
                    [only] => Cow::Borrowed(only.text.as_str()),
                    many => Cow::Owned(many.iter().map(|s| s.text.as_str()).collect::<String>()),
                });
                (text, &mut s.geometry)
            }));
            features.retain(|s| !s.geometry.is_empty());
        }
        if res.sort_by_key {
            features.sort_by(|a, b| a.sort_key.partial_cmp(&b.sort_key).unwrap_or(std::cmp::Ordering::Equal));
        }
        features
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_feature<'a>(
        &self,
        bucket: &mut SymbolBucket,
        feature: &'a SymbolFeature,
        fi: usize,
        res: &Resolved,
        inputs: &'a LayoutInputs,
        shaping_cache: Option<&mut HashMap<&'a str, Option<Rc<HorizontalLabel>>>>,
        compare_text: &mut HashMap<String, Vec<P>>,
        sdf_icons: &mut Option<bool>,
    ) {
        let tile = bucket.tile;
        let f = &feature.f;
        // For line placement without icons or inline images, clipping outside the tile leaves no
        // anchors and has no bucket-wide side effects, so skip shaping entirely.
        let mut preclipped: Option<Vec<Vec<P>>> = None;
        if res.placement == "line"
            && feature.icon.is_none()
            && feature.text.as_ref().is_none_or(|t| t.formatted.sections.iter().all(|s| s.image.is_none()))
        {
            let clipped = anchors::clip_line(&feature.geometry, 0.0, 0.0, EXTENT, EXTENT);
            if clipped.is_empty() {
                return;
            }
            preclipped = Some(clipped);
        }
        let get = |input: &'a LayoutInput| input.get(self.ctx, &tile, f);
        let layout_text_size_this_zoom = num(&get(&inputs.text_size));
        let layout_text_size = num(&get(&inputs.next_text));
        let layout_icon_size = num(&get(&inputs.next_icon));
        #[cfg(feature = "scene-capture")]
        let cells = self.ctx.cells;
        #[cfg(feature = "scene-capture")]
        let cell_scale = cells.filter(|_| layout_text_size > 0.0).map_or(1.0, |c| c.size[1] / layout_text_size);
        #[cfg(feature = "scene-capture")]
        let (layout_text_size, layout_text_size_this_zoom) =
            cells.map_or((layout_text_size, layout_text_size_this_zoom), |c| (c.size[1], c.size[1]));
        let variable = self.variable_anchor_offset(f, &tile);
        let ShapedLabel {
            horizontal,
            vertical,
            offset: text_offset,
            cached,
            #[cfg(feature = "scene-capture")]
                cells: cell_text,
        } = self.shape_label(
            feature,
            &tile,
            res,
            inputs,
            shaping_cache,
            variable.as_deref(),
            bucket.allow_vertical_placement,
            [layout_text_size, layout_text_size_this_zoom],
        );

        let mut shaped_icon = None;
        if let Some(img) = feature.icon.as_ref().and_then(|icon| icon.image.as_ref()) {
            let offset = num2(&get(&inputs.icon_offset));
            shaped_icon =
                Some(shaping::shape_icon(img.clone(), offset, get(&inputs.icon_anchor).as_str().unwrap_or("center")));
            if sdf_icons.is_none() {
                *sdf_icons = Some(img.sdf);
            }
            // `icon-rotate`.constantOr(1) at the tile zoom.
            let rotate = match &inputs.icon_rotate {
                LayoutInput::Shared(value) => num(value),
                LayoutInput::Dynamic(..) => 1.0,
            };
            if img.pixel_ratio != self.ctx.transform.pixel_ratio || rotate != 0.0 {
                bucket.icons_need_linear = true;
            }
        }
        if let Some(s) = horizontal.first().map(|h| &*h.1.shaping).or(vertical.as_deref()) {
            bucket.icons_in_text |= s.icons_in_text;
        }
        if horizontal.is_empty() && vertical.is_none() && shaped_icon.is_none() {
            #[cfg(feature = "scene-capture")]
            if self.retain_text && feature.text.is_some() {
                capture_unshaped(bucket, feature, fi, res);
            }
            return;
        }

        // addFeature
        let text_max_size = num(&get(&inputs.max_text));
        #[cfg(feature = "scene-capture")]
        let text_max_size = cells.map_or(text_max_size, |c| c.size[1]);
        let icon_offset = num2(&get(&inputs.icon_offset));
        let font_scale = layout_text_size / 24.0;
        let tpr = bucket.tile_pixel_ratio;
        let text_box_scale = tpr * font_scale;
        let text_max_box_scale = tpr * text_max_size / 24.0;
        let icon_box_scale = tpr * layout_icon_size;
        let symbol_min_distance = tpr * num(&get(&inputs.symbol_spacing));
        // Cells replace `text-size`, so keep the spacing in proportion to the text.
        #[cfg(feature = "scene-capture")]
        let symbol_min_distance = symbol_min_distance * cell_scale;
        let text_padding = num(&get(&inputs.text_padding)) * tpr;
        // Placement keeps a column free on each side instead.
        #[cfg(feature = "scene-capture")]
        let text_padding = if cells.is_some() { 0.0 } else { text_padding };
        let icon_padding = match get(&inputs.icon_padding).as_ref() {
            Value::Padding(p) => p.map(|v| v * tpr),
            v => [num(v) * tpr; 4],
        };
        let text_max_angle = num(&get(&inputs.text_max_angle)) / 180.0 * std::f64::consts::PI;
        let fit = get(&inputs.icon_text_fit);
        let fit = fit.as_str().unwrap_or("none");
        let mut vertical_icon = None;
        if let (Some(icon), true) = (&shaped_icon, fit != "none") {
            let padding = match self.lay(crate::expression::style::Layout::IconTextFitPadding, Some(f), &tile) {
                Value::Array(a) if a.len() == 4 => std::array::from_fn(|i| num(&a[i])),
                _ => [0.0; 4],
            };
            if let (true, Some(v)) = (bucket.allow_vertical_placement, &vertical) {
                vertical_icon =
                    Some(shaping::fit_icon_to_text(icon, v, fit, padding, icon_offset, font_scale, layout_icon_size));
            }
            if let Some((_, text)) = horizontal.first() {
                shaped_icon = Some(shaping::fit_icon_to_text(
                    icon,
                    &text.shaping,
                    fit,
                    padding,
                    icon_offset,
                    font_scale,
                    layout_icon_size,
                ));
            }
        }
        let default_shaping = horizontal.first().map(|h| &*h.1.shaping);
        // Anchors along lines measure the vertical shaping when there is one.
        let anchor_shaping = vertical.as_deref().or(default_shaping);
        let label_length = shaped_label_length(anchor_shaping, shaped_icon.as_ref());
        let window = if anchor_shaping.is_some() { 3.0 / 5.0 * 24.0 * text_max_box_scale } else { 0.0 };

        let ctx = AddSymbol {
            fi,
            horizontal: &horizontal,
            vertical: vertical.as_deref(),
            shaped_icon: shaped_icon.as_ref(),
            vertical_icon: vertical_icon.as_ref(),
            text_box_scale,
            text_padding,
            text_along_line: res.text_along_line(),
            text_offset,
            icon_box_scale,
            icon_padding,
            icon_offset,
            layout_text_size,
            layout_icon_size,
            inputs,
            has_icon_text_fit: fit != "none",
            variable: variable.as_deref(),
            #[cfg(feature = "scene-capture")]
            cells: cell_text.as_ref(),
        };
        let spacing = AnchorSpacing {
            min_distance: symbol_min_distance,
            max_angle: text_max_angle,
            window,
            label_length,
            box_scale: text_max_box_scale,
        };
        match res.placement.as_str() {
            "line" => {
                let lines =
                    preclipped.unwrap_or_else(|| anchors::clip_line(&feature.geometry, 0.0, 0.0, EXTENT, EXTENT));
                self.add_along_lines(bucket, feature, &lines, &spacing, compare_text, &ctx);
            }
            "line-center" => self.add_at_line_centers(bucket, feature, &spacing, &ctx),
            _ => self.add_at_points(bucket, feature, &ctx),
        }

        // Only the cache still owns the label. Once a fixed rotation has produced
        // quads, later placements need the bounds and line count but no glyph runs.
        drop(horizontal);
        if let Some(label) = cached.and_then(Rc::get_mut)
            && label.quads.get().is_some_and(|(angle, _)| angle.is_finite())
            && let Some(shaping) = Rc::get_mut(&mut label.shaping)
        {
            for line in &mut shaping.lines {
                line.glyphs = Vec::new();
            }
        }
    }

    /// Shapes the text of a feature for each justification and writing mode it can be placed with.
    #[allow(clippy::too_many_arguments)]
    fn shape_label<'a, 'c>(
        &self,
        feature: &'a SymbolFeature,
        tile: &RenderTile,
        res: &Resolved,
        inputs: &LayoutInputs,
        shaping_cache: Option<&'c mut HashMap<&'a str, Option<Rc<HorizontalLabel>>>>,
        variable: Option<&[(String, P)]>,
        allow_vertical: bool,
        [size, size_this_zoom]: [f64; 2],
    ) -> ShapedLabel<'c> {
        let mut label = ShapedLabel::default();
        let Some(FeatureText { formatted: text, font_stack }) = &feature.text else { return label };
        let get = |input| LayoutInput::get(input, self.ctx, tile, &feature.f);
        let line_height = num(&get(&inputs.text_line_height)) * ONE_EM;
        let along_line = res.text_along_line();
        #[cfg(feature = "scene-capture")]
        let cells = self.ctx.cells;
        let base_spacing = num(&get(&inputs.text_letter_spacing)) * ONE_EM;
        let spacing = if base_spacing == 0.0 || text.sections.iter().all(|s| unicode::allows_letter_spacing(&s.text)) {
            base_spacing
        } else {
            0.0
        };
        let anchor = get(&inputs.text_anchor);
        let text_anchor = anchor.as_str().unwrap_or("center");
        if variable.is_none() {
            let radial = num(&get(&inputs.text_radial_offset));
            label.offset = if radial != 0.0 {
                evaluate_variable_offset(text_anchor, [radial * ONE_EM, f64::INFINITY])
            } else {
                let o = num2(&get(&inputs.text_offset));
                [o[0] * ONE_EM, o[1] * ONE_EM]
            };
        }
        let justification = get(&inputs.text_justify);
        let mut justify = if along_line { "center" } else { justification.as_str().unwrap_or("center") };
        let max_width =
            if res.placement == "point" { num(&get(&inputs.text_max_width)) * ONE_EM } else { f64::INFINITY };
        let offset = label.offset;
        let shape_new = |anchor: &str, justify: &str, mode: WritingMode, allow_vertical: bool| {
            shaping::shape_text(
                text,
                self.glyphs,
                self.ctx.images,
                font_stack,
                max_width,
                line_height,
                anchor,
                justify,
                spacing,
                offset,
                mode,
                allow_vertical,
                size,
                size_this_zoom,
            )
        };
        let plain = match text.sections.as_slice() {
            [s] if self.reuse_shaping && s.image.is_none() && s.scale.is_none() => Some(s),
            _ => None,
        };
        #[cfg(feature = "scene-capture")]
        if let Some(c) = cells
            && let Some((_, mut t)) = shaping::shape_cells(text, c, max_width, "center", "center", [0.0; 2])
        {
            t.justify = match justify {
                "auto" if variable.is_some() => None,
                "auto" => Some(shaping::justification(shaping::anchor_justification(text_anchor))),
                j => Some(shaping::justification(j)),
            };
            label.cells = Some(Arc::new(t));
        }
        let shape_mode = |anchor: &str, justify: &str, mode: WritingMode, allow_vertical: bool| {
            #[cfg(feature = "scene-capture")]
            if let Some(c) = cells {
                return shaping::shape_cells(text, c, max_width, anchor, justify, offset).map(|(s, _)| Rc::new(s));
            }
            let shape = || shape_new(anchor, justify, mode, allow_vertical);
            let Some(section) = plain else { return shape().map(Rc::new) };
            let font = section.font_stack.as_deref().unwrap_or(font_stack);
            let key = shaping::ShapeKey {
                font,
                anchor,
                justify,
                numbers: [max_width, line_height, spacing, offset[0], offset[1]].map(f64::to_bits),
                vertical: mode == WritingMode::Vertical,
                allow_vertical,
            };
            self.glyphs.shaped.get(key, &section.text, shape)
        };
        let shape = |anchor: &str, justify: &str| shape_mode(anchor, justify, WritingMode::Horizontal, false);
        let can_vertical = (allow_vertical || (along_line && inputs.keep_upright))
            && text.sections.iter().any(|s| unicode::allows_vertical_writing_mode(&s.text));
        // Vertical point labels (`text-writing-mode`) use left justification.
        let point_vertical = || {
            (allow_vertical && can_vertical)
                .then(|| shape_mode(text_anchor, "left", WritingMode::Vertical, true))
                .flatten()
        };
        let static_j = |j: &str| -> &'static str {
            match j {
                "left" => "left",
                "right" => "right",
                _ => "center",
            }
        };
        if let (false, Some(offsets)) = (along_line, variable) {
            let mut justifications: Vec<&'static str> = Vec::new();
            if justify == "auto" {
                for (a, _) in offsets {
                    let j = shaping::anchor_justification(a);
                    if !justifications.contains(&j) {
                        justifications.push(j);
                    }
                }
            } else {
                justifications.push(static_j(justify));
            }
            let mut single_line = false;
            for j in justifications {
                if single_line {
                    let first = Rc::clone(&label.horizontal[0].1);
                    label.horizontal.push((j, first));
                } else if let Some(s) = shape("center", j) {
                    single_line = s.lines.len() == 1;
                    label.horizontal.push((j, HorizontalLabel::new(s)));
                }
            }
            label.vertical = point_vertical();
        } else {
            if justify == "auto" {
                justify = shaping::anchor_justification(text_anchor);
            }
            let build = || shape(text_anchor, justify).map(HorizontalLabel::new);
            let shaped = if let Some(cache) = shaping_cache
                && !can_vertical
                && spacing == base_spacing
                && let [s] = text.sections.as_slice()
                && s.image.is_none()
                && s.scale.is_none()
                && s.font_stack.is_none()
            {
                let entry = cache.entry(&s.text).or_insert_with(build);
                let shaped = entry.clone();
                if matches!(inputs.text_rotate, LayoutInput::Shared(_)) {
                    label.cached = entry.as_mut();
                }
                shaped
            } else {
                build()
            };
            if let Some(s) = shaped {
                label.horizontal.push((static_j(justify), s));
            }
            label.vertical = point_vertical();
            // Verticalized line label.
            if can_vertical && along_line && inputs.keep_upright {
                label.vertical = shape_mode(text_anchor, justify, WritingMode::Vertical, false);
            }
        }
        label
    }

    /// Whether the anchor is inside the tile. A tile view also keeps those in the buffer.
    fn keeps_anchor(&self, anchor: &Anchor) -> bool {
        self.tiled || !is_outside([anchor.x, anchor.y])
    }

    /// Repeats a symbol along lines, away from others with the same text.
    fn add_along_lines(
        &self,
        bucket: &mut SymbolBucket,
        feature: &SymbolFeature,
        lines: &[Vec<P>],
        spacing: &AnchorSpacing,
        compare_text: &mut HashMap<String, Vec<P>>,
        c: &AddSymbol,
    ) {
        let overscaling = overscaling(&bucket.tile);
        let text = c.horizontal.first().map(|(_, label)| &label.shaping.text);
        for line in lines {
            let found = anchors::line_anchors(
                line,
                spacing.min_distance,
                spacing.max_angle,
                spacing.window,
                spacing.label_length,
                spacing.box_scale,
                overscaling,
                EXTENT,
            );
            // Don't retain lines for which every candidate is rejected.
            let mut span = None;
            for anchor in found {
                let at = [anchor.x, anchor.y];
                let too_close = text.is_some_and(|text| match compare_text.get_mut(text) {
                    Some(others) => {
                        let close = others.iter().rev().any(|o| anchors::dist(*o, at) < spacing.min_distance / 2.0);
                        if !close {
                            others.push(at);
                        }
                        close
                    }
                    None => {
                        compare_text.insert(text.clone(), vec![at]);
                        false
                    }
                });
                if !too_close && self.keeps_anchor(&anchor) {
                    let range = span.get_or_insert_with(|| bucket.push_line(line));
                    self.add_symbol(bucket, feature, anchor, range.clone(), c);
                }
            }
        }
    }

    fn add_at_line_centers(
        &self,
        bucket: &mut SymbolBucket,
        feature: &SymbolFeature,
        spacing: &AnchorSpacing,
        c: &AddSymbol,
    ) {
        for line in feature.geometry.iter().filter(|l| l.len() > 1) {
            let length = spacing.label_length * spacing.box_scale;
            if let Some(anchor) = anchors::center_anchor(line, spacing.max_angle, spacing.window, length)
                && self.keeps_anchor(&anchor)
            {
                let range = bucket.push_line(line);
                self.add_symbol(bucket, feature, anchor, range, c);
            }
        }
    }

    /// Places a symbol inside each polygon, at the start of each line or at each point.
    fn add_at_points(&self, bucket: &mut SymbolBucket, feature: &SymbolFeature, c: &AddSymbol) {
        let mut add = |[x, y]: P| {
            let anchor = Anchor { x, y, segment: None };
            if self.keeps_anchor(&anchor) {
                self.add_symbol(bucket, feature, anchor, 0..0, c);
            }
        };
        let geometry = &feature.geometry;
        match feature.f.ty {
            GeomType::Polygon => polygon_label_points(geometry).for_each(add),
            GeomType::LineString => geometry.iter().filter(|l| l.len() >= 2).for_each(|line| add(line[0])),
            GeomType::Point => geometry.iter().flatten().for_each(|p| add(*p)),
            GeomType::Unknown => {}
        }
    }

    /// `getTextVariableAnchorOffset`: anchors with offsets in em*ONE_EM units.
    fn variable_anchor_offset(&self, f: &BucketFeature, tile: &RenderTile) -> Option<Vec<(String, P)>> {
        let layout = self.layer.layout_properties();
        if layout.is_set(crate::expression::style::Layout::TextVariableAnchorOffset)
            && let Value::VariableAnchorOffsetCollection(v) =
                self.lay(crate::expression::style::Layout::TextVariableAnchorOffset, Some(f), tile)
        {
            let mut out = Vec::new();
            for pair in v.chunks(2) {
                let anchor = pair[0].as_str().unwrap_or("center").to_string();
                let o = num2(&pair[1]);
                let mut offset = [o[0] * ONE_EM, o[1] * ONE_EM];
                if anchor.starts_with("top") {
                    offset[1] -= BASELINE_OFFSET;
                } else if anchor.starts_with("bottom") {
                    offset[1] += BASELINE_OFFSET;
                }
                out.push((anchor, offset));
            }
            return Some(out);
        }
        if !layout.is_set(crate::expression::style::Layout::TextVariableAnchor) {
            return None;
        }
        let anchors = match self.lay(crate::expression::style::Layout::TextVariableAnchor, Some(f), tile) {
            Value::Array(a) => a.iter().filter_map(|v| v.as_str().map(String::from)).collect::<Vec<_>>(),
            _ => return None,
        };
        let offset = if layout.is_set(crate::expression::style::Layout::TextRadialOffset) {
            [num(&self.lay(crate::expression::style::Layout::TextRadialOffset, Some(f), tile)) * ONE_EM, f64::INFINITY]
        } else {
            let o = num2(&self.lay(crate::expression::style::Layout::TextOffset, Some(f), tile));
            [o[0] * ONE_EM, o[1] * ONE_EM]
        };
        Some(
            anchors
                .into_iter()
                .map(|a| {
                    let o = evaluate_variable_offset(&a, offset);
                    (a, o)
                })
                .collect(),
        )
    }

    fn add_symbol(
        &self,
        bucket: &mut SymbolBucket,
        feature: &SymbolFeature,
        anchor: Anchor,
        line: Range<usize>,
        c: &AddSymbol,
    ) {
        let tile = bucket.tile;
        let zoom = tile.overscaled_z as f64;
        let f = &feature.f;
        let text_rotate = num(&c.inputs.text_rotate.get(self.ctx, &tile, f));
        #[cfg(feature = "scene-capture")]
        let text_rotate = if self.ctx.cells.is_some() { 0.0 } else { text_rotate };
        let icon_rotate = num(&c.inputs.icon_rotate.get(self.ctx, &tile, f));
        let text_size = self.packed_size(&bucket.text_size, c.inputs.text, f, &tile, zoom);
        let icon_size = self.packed_size(&bucket.icon_size, c.inputs.icon, f, &tile, zoom);
        let allow_vertical = bucket.allow_vertical_placement;
        let mut circle_diameter: Option<f64> = None;
        let mut vertical_text_box = None;
        let mut vertical_icon_box = None;
        if let (true, Some(v)) = (allow_vertical, c.vertical) {
            let rot = text_rotate + 90.0;
            vertical_text_box = collision_box(
                &anchor,
                CollisionShape::Text(v),
                c.text_box_scale,
                [c.text_padding; 4],
                c.text_along_line,
                rot,
                &mut circle_diameter,
            );
            if let Some(vi) = c.vertical_icon {
                vertical_icon_box = collision_box(
                    &anchor,
                    CollisionShape::Icon(vi),
                    c.icon_box_scale,
                    c.icon_padding,
                    c.text_along_line,
                    rot,
                    &mut circle_diameter,
                );
            }
        }
        let symbol = |quads: QuadSlice, size: [f64; 2], line_offset: P, writing_mode: WritingMode| PlacedSymbol {
            anchor: [anchor.x, anchor.y],
            quads,
            size,
            line_offset,
            line_start: line.start,
            line_length: line.len(),
            segment: anchor.segment,
            writing_mode,
            feature: c.fi,
        };
        let mut icon_index = None;
        let mut vertical_icon_index = None;
        let mut icon_box = None;
        let mut num_icon_vertices = 0;
        if let Some(icon) = c.shaped_icon {
            let quads = icon_quads(&mut bucket.quads, icon, icon_rotate, c.has_icon_text_fit, c.layout_icon_size);
            icon_box = collision_box(
                &anchor,
                CollisionShape::Icon(icon),
                c.icon_box_scale,
                c.icon_padding,
                false,
                icon_rotate,
                &mut circle_diameter,
            );
            num_icon_vertices = quads.len() * 4;
            // An upright icon may flip along the line but has no vertical text shaping to switch to.
            bucket.icon.push(symbol(quads, icon_size, c.icon_offset, WritingMode::HorizontalOnly));
            icon_index = Some(bucket.icon.len() - 1);
            if let Some(vi) = c.vertical_icon {
                let quads = icon_quads(&mut bucket.quads, vi, icon_rotate, c.has_icon_text_fit, c.layout_icon_size);
                bucket.icon.push(symbol(quads, icon_size, c.icon_offset, WritingMode::Vertical));
                vertical_icon_index = Some(bucket.icon.len() - 1);
            }
        }
        let mut text_idx: [Option<usize>; 3] = [None; 3];
        let mut text_box = None;
        let (mut num_glyph_vertices, mut num_vertical_glyph_vertices) = (0, 0);

        let horizontal_mode = if c.vertical.is_some() { WritingMode::Horizontal } else { WritingMode::HorizontalOnly };
        let mut text_circle = None;
        for (j, label) in c.horizontal {
            let shaping = &label.shaping;
            if text_box.is_none() && text_circle.is_none() {
                let mut d = None;
                text_box = collision_box(
                    &anchor,
                    CollisionShape::Text(shaping),
                    c.text_box_scale,
                    [c.text_padding; 4],
                    c.text_along_line,
                    text_rotate,
                    &mut d,
                );
                text_circle = Some(d);
            }
            let single = shaping.lines.len() == 1;
            let quads = match label.quads.get() {
                Some((angle, slice)) if angle == text_rotate => slice,
                _ => {
                    let slice = glyph_quads(
                        &mut bucket.quads,
                        shaping,
                        c.text_offset,
                        c.text_along_line,
                        text_rotate,
                        allow_vertical,
                    );
                    label.quads.set(Some((text_rotate, slice)));
                    slice
                }
            };
            num_glyph_vertices += quads.len() * 4;
            bucket.text.push(symbol(quads, text_size, c.text_offset, horizontal_mode));
            let idx = bucket.text.len() - 1;
            let mut set_justify = |t: &str| {
                let slot = match t {
                    "right" => 0,
                    "center" => 1,
                    _ => 2,
                };
                text_idx[slot] = Some(idx);
            };
            if single {
                for (t, _) in c.horizontal {
                    set_justify(t);
                }
                break;
            }
            set_justify(j);
        }
        let mut vertical_text = None;
        if let Some(v) = c.vertical {
            let quads =
                glyph_quads(&mut bucket.quads, v, c.text_offset, c.text_along_line, text_rotate, allow_vertical);
            num_vertical_glyph_vertices = quads.len() * 4;
            bucket.text.push(symbol(quads, text_size, c.text_offset, WritingMode::Vertical));
            vertical_text = Some(bucket.text.len() - 1);
        }
        // The tallest circle diameter of all collision features.
        if let Some(Some(d)) = text_circle {
            circle_diameter = Some(circle_diameter.map_or(d, |c| c.max(d)));
        }
        let circle_diameter = circle_diameter.map(|d| d * c.layout_text_size / ONE_EM);
        if let Some(key) = feature.sort_key {
            let i = bucket.instances.len();
            match bucket.sort_key_ranges.last_mut() {
                Some(r) if r.0 == key => r.2 = i + 1,
                _ => bucket.sort_key_ranges.push((key, i, i + 1)),
            }
        }
        bucket.instances.push(SymbolInstance {
            anchor: [int16(anchor.x), int16(anchor.y)],
            text: text_idx,
            vertical_text,
            icon: icon_index,
            vertical_icon: vertical_icon_index,
            text_box,
            vertical_text_box,
            icon_box,
            vertical_icon_box,
            feature: c.fi,
            num_glyph_vertices,
            num_vertical_glyph_vertices,
            num_icon_vertices,
            collision_circle_diameter: circle_diameter,
            // `SymbolInstanceArray.textBoxScale` and `TextAnchorOffsetArray.textOffset` are Float32.
            text_box_scale: c.text_box_scale as f32 as f64,
            anchor_offsets: c
                .variable
                .into_iter()
                .flatten()
                .map(|(a, o)| (a.clone(), o.map(|v| v as f32 as f64)))
                .collect(),
            #[cfg(feature = "scene-capture")]
            cells: c.cells.cloned(),
        });
    }

    /// Packed `a_size` for source/composite sizes.
    fn packed_size(
        &self,
        data: &SizeData,
        prop: &PropertyValue,
        f: &BucketFeature,
        tile: &RenderTile,
        zoom: f64,
    ) -> [f64; 2] {
        let pack = |v: f64| js_round(v * SIZE_PACK_FACTOR).min(MAX_PACKED_SIZE);
        let at = |z: f64| num(&self.ctx.eval(prop, Some(f), tile, z));
        match data {
            SizeData::Source => [pack(at(zoom)), 0.0],
            SizeData::Composite { min_zoom, max_zoom, .. } => [pack(at(*min_zoom)), pack(at(*max_zoom))],
            _ => [0.0, 0.0],
        }
    }
}

/// Lives only during layout of a single bucket. The shaping cache already accounts for
/// text offsets and the bucket fixes line alignment and vertical placement. Rotation
/// can still vary by feature, so reuse the last slice only while its angle matches.
struct HorizontalLabel {
    shaping: Rc<Shaping>,
    quads: Cell<Option<(f64, QuadSlice)>>,
}

impl HorizontalLabel {
    fn new(shaping: Rc<Shaping>) -> Rc<Self> {
        Rc::new(Self { shaping, quads: Cell::new(None) })
    }
}

/// The shaped text of one feature.
#[derive(Default)]
struct ShapedLabel<'c> {
    /// (justification, shaping) in insertion order.
    horizontal: Vec<(&'static str, Rc<HorizontalLabel>)>,
    vertical: Option<Rc<Shaping>>,
    /// `text-offset`, unless variable anchors have their own.
    offset: P,
    /// The bucket's cached copy, if every feature has the same rotation.
    cached: Option<&'c mut Rc<HorizontalLabel>>,
    #[cfg(feature = "scene-capture")]
    cells: Option<Arc<crate::scene::CellText>>,
}

/// Where symbols fit along lines, in tile units.
struct AnchorSpacing {
    min_distance: f64,
    max_angle: f64,
    window: f64,
    label_length: f64,
    box_scale: f64,
}

struct AddSymbol<'a> {
    fi: usize,
    horizontal: &'a [(&'static str, Rc<HorizontalLabel>)],
    vertical: Option<&'a Shaping>,
    shaped_icon: Option<&'a PositionedIcon>,
    vertical_icon: Option<&'a PositionedIcon>,
    text_box_scale: f64,
    text_padding: f64,
    text_along_line: bool,
    text_offset: P,
    icon_box_scale: f64,
    icon_padding: [f64; 4],
    icon_offset: P,
    layout_text_size: f64,
    layout_icon_size: f64,
    inputs: &'a LayoutInputs<'a>,
    has_icon_text_fit: bool,
    variable: Option<&'a [(String, P)]>,
    #[cfg(feature = "scene-capture")]
    cells: Option<&'a Arc<crate::scene::CellText>>,
}

/// Tiles drawn past their source's maximum zoom cover several screen tiles.
fn overscaling(tile: &RenderTile) -> f64 {
    2f64.powi(tile.overscaled_z as i32 - tile.canonical.z as i32)
}

/// Keeps the position of text without any glyphs, so that a scene can still show it.
#[cfg(feature = "scene-capture")]
fn capture_unshaped(bucket: &mut SymbolBucket, feature: &SymbolFeature, fi: usize, res: &Resolved) {
    let mut capture = |pt: P| {
        if pt.iter().all(|v| (0.0..=EXTENT).contains(v)) {
            bucket.fallback_labels.push((pt, fi));
        }
    };
    if feature.f.ty == GeomType::Polygon && res.placement == "point" {
        polygon_label_points(&feature.geometry).for_each(capture);
    } else {
        feature.geometry.iter().filter_map(|line| line.get(line.len() / 2)).for_each(|pt| capture(*pt));
    }
}

fn polygon_label_points(geometry: &[Vec<P>]) -> impl Iterator<Item = P> {
    crate::render::classify_rings(geometry, 0)
        .into_iter()
        .map(|polygon| anchors::pole_of_inaccessibility(&polygon, 16.0))
}

pub(crate) fn is_outside(p: P) -> bool {
    p[0] < 0.0 || p[0] >= EXTENT || p[1] < 0.0 || p[1] >= EXTENT
}

fn shaped_label_length(text: Option<&Shaping>, icon: Option<&PositionedIcon>) -> f64 {
    text.map_or(0.0, |t| t.right - t.left).max(icon.map_or(0.0, |i| i.right - i.left))
}

/// `evaluateVariableOffset`: radial offsets come as `[r, INFINITY]`.
pub fn evaluate_variable_offset(anchor: &str, offset: P) -> P {
    let (mut x, mut y) = (0.0, 0.0);
    if offset[1] != f64::INFINITY {
        let (ox, oy) = (offset[0].abs(), offset[1].abs());
        match anchor {
            "top-right" | "top-left" | "top" => y = oy - BASELINE_OFFSET,
            "bottom-right" | "bottom-left" | "bottom" => y = -oy + BASELINE_OFFSET,
            _ => {}
        }
        match anchor {
            "top-right" | "bottom-right" | "right" => x = -ox,
            "top-left" | "bottom-left" | "left" => x = ox,
            _ => {}
        }
    } else {
        let r = offset[0].max(0.0);
        let hyp = r / std::f64::consts::SQRT_2;
        match anchor {
            "top-right" | "top-left" => y = hyp - BASELINE_OFFSET,
            "bottom-right" | "bottom-left" => y = -hyp + BASELINE_OFFSET,
            "bottom" => y = -r + BASELINE_OFFSET,
            "top" => y = r - BASELINE_OFFSET,
            _ => {}
        }
        match anchor {
            "top-right" | "bottom-right" => x = -hyp,
            "top-left" | "bottom-left" => x = hyp,
            "left" => x = r,
            "right" => x = -r,
            _ => {}
        }
    }
    [x, y]
}

enum CollisionShape<'a> {
    Text(&'a Shaping),
    Icon(&'a PositionedIcon),
}

/// `CollisionFeature`: one Int16 box, or (along lines) just the circle diameter.
fn collision_box(
    anchor: &Anchor,
    shape: CollisionShape,
    scale: f64,
    padding: [f64; 4],
    align_line: bool,
    rotate: f64,
    circle: &mut Option<f64>,
) -> Option<CollisionBox> {
    let (mut b, collision_padding) = match shape {
        CollisionShape::Text(s) => ([s.left, s.top, s.right, s.bottom], None),
        CollisionShape::Icon(i) => {
            let b = if i.image.content.is_some()
                && (i.image.text_fit_width.is_some() || i.image.text_fit_height.is_some())
            {
                shaping::apply_text_fit(i)
            } else {
                [i.left, i.top, i.right, i.bottom]
            };
            (b, i.collision_padding)
        }
    };
    if align_line {
        let (mut top, mut bottom) = (b[1], b[3]);
        if let Some(cp) = collision_padding {
            top -= cp[1];
            bottom += cp[3];
        }
        let height = bottom - top;
        if height > 0.0 {
            let d = height.max(10.0);
            *circle = Some(circle.map_or(d, |c| c.max(d)));
        }
        return None;
    }
    b = [b[0] * scale - padding[3], b[1] * scale - padding[0], b[2] * scale + padding[1], b[3] * scale + padding[2]];
    if let Some(cp) = collision_padding {
        b[0] -= cp[0] * scale;
        b[1] -= cp[1] * scale;
        b[2] += cp[2] * scale;
        b[3] += cp[3] * scale;
    }
    if rotate != 0.0 {
        let r = rotate.to_radians();
        let (s, c) = r.sin_cos();
        let pts = [[b[0], b[1]], [b[2], b[1]], [b[0], b[3]], [b[2], b[3]]]
            .map(|p| [p[0] * c - p[1] * s, p[0] * s + p[1] * c]);
        b = [
            pts.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min),
            pts.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min),
            pts.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max),
            pts.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max),
        ];
    }
    Some(CollisionBox {
        anchor: [int16(anchor.x), int16(anchor.y)],
        x1: int16(b[0]),
        y1: int16(b[1]),
        x2: int16(b[2]),
        y2: int16(b[3]),
    })
}

fn rotate_quad(corners: &mut [P; 4], radians: f64) {
    if radians == 0.0 {
        return;
    }
    let (s, c) = radians.sin_cos();
    // `_matMult([cos, -sin, sin, cos])`
    for p in corners.iter_mut() {
        *p = [c * p[0] - s * p[1], s * p[0] + c * p[1]];
    }
}

/// `getGlyphQuads`: vertical glyphs are pre-rotated -90° (the label is turned at render).
fn glyph_quads(
    arena: &mut QuadArena,
    shaping: &Shaping,
    text_offset: P,
    along_line: bool,
    text_rotate_deg: f64,
    allow_vertical_placement: bool,
) -> QuadSlice {
    let rotate = text_rotate_deg * std::f64::consts::PI / 180.0;
    let count: usize = shaping.lines.iter().map(|l| l.glyphs.len()).sum();
    arena.push_from(count, |quads, _| {
        for line in &shaping.lines {
            for g in &line.glyphs {
                let (mut rect_buffer, mut pixel_ratio) = (BORDER as f64 + 1.0, 1.0);
                let is_image = matches!(g.tex, Tex::Image(_));
                if matches!(&g.tex, Tex::Glyph(glyph) if glyph.double) {
                    pixel_ratio = 2.;
                }
                if let Tex::Image(img) = &g.tex {
                    pixel_ratio = img.pixel_ratio;
                    rect_buffer = IMAGE_PADDING / pixel_ratio;
                }
                let rotate_vertical = (along_line || allow_vertical_placement) && g.vertical;
                let half_advance = g.metrics.advance * g.scale / 2.0;
                let mut line_offset = 0.0;
                if allow_vertical_placement && shaping.verticalizable {
                    let scaled_glyph_offset = (g.scale - 1.0) * ONE_EM;
                    let image_offset = (ONE_EM - g.metrics.width * g.scale) / 2.0;
                    line_offset = line.line_offset / 2.0 - if is_image { -image_offset } else { scaled_glyph_offset };
                }
                let glyph_offset = if along_line { [g.x + half_advance, g.y] } else { [0.0, 0.0] };
                let mut built_in = if along_line {
                    [0.0, 0.0]
                } else {
                    [g.x + half_advance + text_offset[0], g.y + text_offset[1] - line_offset]
                };
                let mut verticalized_offset = [0.0, 0.0];
                if rotate_vertical {
                    verticalized_offset = built_in;
                    built_in = [0.0, 0.0];
                }
                let (rw, rh) = g.tex.rect_size();
                let x1 = (g.metrics.left - rect_buffer) * g.scale - half_advance + built_in[0];
                let y1 = (-g.metrics.top - rect_buffer) * g.scale + built_in[1];
                let x2 = x1 + rw * g.scale / pixel_ratio;
                let y2 = y1 + rh * g.scale / pixel_ratio;
                let mut corners = [[x1, y1], [x2, y1], [x1, y2], [x2, y2]];
                if rotate_vertical {
                    let center = [-half_advance, half_advance - SHAPING_DEFAULT_OFFSET];
                    let (s, c) = (-std::f64::consts::FRAC_PI_2).sin_cos();
                    let x_half = ONE_EM / 2.0 - half_advance;
                    let y_image = if is_image { x_half } else { 0.0 };
                    let correction = [5.0 - SHAPING_DEFAULT_OFFSET - x_half, -y_image];
                    for p in corners.iter_mut() {
                        // `_rotateAround(-PI/2, center)`, then the offsets.
                        let (dx, dy) = (p[0] - center[0], p[1] - center[1]);
                        *p = [
                            center[0] + c * dx - s * dy + correction[0] + verticalized_offset[0],
                            center[1] + s * dx + c * dy + correction[1] + verticalized_offset[1],
                        ];
                    }
                }
                rotate_quad(&mut corners, rotate);
                quads.push(Quad::pack(corners, g.tex.clone(), glyph_offset, g.section));
            }
        }
    })
}

/// `getIconQuads`, including nine-patch stretching for `icon-text-fit`.
/// `getIconQuads`. The parts of a stretchable image that are not stretched (the pixel offsets)
/// grow with `icon_size` (the size at the zoom the tile is laid out for), border included, like
/// the rest of the icon.
fn icon_quads(
    arena: &mut QuadArena,
    icon: &PositionedIcon,
    rotate_deg: f64,
    has_icon_text_fit: bool,
    icon_size: f64,
) -> QuadSlice {
    let image = &icon.image;
    let pixel_scale = icon_size / image.pixel_ratio;
    let (image_w, image_h) = (image.w as f64, image.h as f64);
    let mut b = [icon.left, icon.top, icon.right, icon.bottom];
    let full_x = [[0.0, image_w]];
    let full_y = [[0.0, image_h]];
    let stretch_x = image.stretch_x.as_deref().unwrap_or(&full_x);
    let stretch_y = image.stretch_y.as_deref().unwrap_or(&full_y);
    let sum = |r: &[[f64; 2]]| r.iter().map(|r| r[1] - r[0]).sum::<f64>();
    let (stretch_w, stretch_h) = (sum(stretch_x), sum(stretch_y));
    let (fixed_w, fixed_h) = (image_w - stretch_w, image_h - stretch_h);
    let (mut so_x, mut sc_w, mut so_y, mut sc_h) = (0.0, stretch_w, 0.0, stretch_h);
    let (mut fo_x, mut fc_w, mut fo_y, mut fc_h) = (0.0, fixed_w, 0.0, fixed_h);
    if let (Some(c), true) = (image.content, has_icon_text_fit) {
        let (cw, ch) = (c[2] - c[0], c[3] - c[1]);
        if image.text_fit_width.is_some() || image.text_fit_height.is_some() {
            b = shaping::apply_text_fit(icon);
        }
        let within = |r: &[[f64; 2]], min: f64, max: f64| {
            r.iter().map(|r| min.max(max.min(r[1])) - min.max(max.min(r[0]))).sum::<f64>()
        };
        so_x = within(stretch_x, 0.0, c[0]);
        so_y = within(stretch_y, 0.0, c[1]);
        sc_w = within(stretch_x, c[0], c[2]);
        sc_h = within(stretch_y, c[1], c[3]);
        fo_x = c[0] - so_x;
        fo_y = c[1] - so_y;
        fc_w = cw - sc_w;
        fc_h = ch - sc_h;
    }
    let (icon_left, icon_top, icon_w, icon_h) = (b[0], b[1], b[2] - b[0], b[3] - b[1]);
    #[derive(Clone, Copy)]
    struct Cut {
        fixed: f64,
        stretch: f64,
    }
    let em =
        |stretch_offset: f64, stretch_size: f64, size: f64, offset: f64| stretch_offset / stretch_size * size + offset;
    let px = |fixed_offset: f64, fixed_size: f64, stretch_offset: f64, stretch_size: f64| {
        fixed_offset - fixed_size * stretch_offset / stretch_size
    };
    let make = |l: Cut, t: Cut, r: Cut, bo: Cut| {
        let left_em = em(l.stretch - so_x, sc_w, icon_w, icon_left);
        let left_px = px(l.fixed - fo_x, fc_w, l.stretch, stretch_w);
        let top_em = em(t.stretch - so_y, sc_h, icon_h, icon_top);
        let top_px = px(t.fixed - fo_y, fc_h, t.stretch, stretch_h);
        let right_em = em(r.stretch - so_x, sc_w, icon_w, icon_left);
        let right_px = px(r.fixed - fo_x, fc_w, r.stretch, stretch_w);
        let bottom_em = em(bo.stretch - so_y, sc_h, icon_h, icon_top);
        let bottom_px = px(bo.fixed - fo_y, fc_h, bo.stretch, stretch_h);
        let mut corners = [[left_em, top_em], [right_em, top_em], [left_em, bottom_em], [right_em, bottom_em]];
        rotate_quad(&mut corners, rotate_deg * std::f64::consts::PI / 180.0);
        let (x1, x2) = (l.stretch + l.fixed, r.stretch + r.fixed);
        let (y1, y2) = (t.stretch + t.fixed, bo.stretch + bo.fixed);
        let patch = IconPatch::pack(
            [IMAGE_PADDING + x1, IMAGE_PADDING + y1, x2 - x1, y2 - y1],
            [left_px * pixel_scale, top_px * pixel_scale],
            [right_px * pixel_scale, bottom_px * pixel_scale],
            [fc_w * pixel_scale / icon_w, fc_h * pixel_scale / icon_h],
        );
        (Quad::pack(corners, Tex::Image(image.clone()), [0.; 2], 0), patch)
    };
    if !has_icon_text_fit || (image.stretch_x.is_none() && image.stretch_y.is_none()) {
        let c = |stretch: f64| Cut { fixed: 0.0, stretch };
        return arena.push_from(1, |quads, patches| {
            let (quad, patch) = make(c(-1.0), c(-1.0), c(image_w + 1.0), c(image_h + 1.0));
            if patch != IconPatch::full(&quad.tex) {
                patches.push(patch);
            }
            quads.push(quad);
        });
    }
    let cuts = |zones: &[[f64; 2]], fixed: f64, stretch: f64| {
        let mut out = vec![Cut { fixed: -IMAGE_PADDING, stretch: 0.0 }];
        for z in zones {
            let last = *out.last().unwrap();
            out.push(Cut { fixed: z[0] - last.stretch, stretch: last.stretch });
            out.push(Cut { fixed: z[0] - last.stretch, stretch: last.stretch + (z[1] - z[0]) });
        }
        out.push(Cut { fixed: fixed + IMAGE_PADDING, stretch });
        out
    };
    let (xc, yc) = (cuts(stretch_x, fixed_w, stretch_w), cuts(stretch_y, fixed_h, stretch_h));
    let count = (xc.len() - 1) * (yc.len() - 1);
    arena.push_from(count, |quads, patches| {
        for xi in 0..xc.len() - 1 {
            for yi in 0..yc.len() - 1 {
                let (quad, patch) = make(xc[xi], yc[yi], xc[xi + 1], yc[yi + 1]);
                quads.push(quad);
                patches.push(patch);
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expression::{Feature, Properties};
    use crate::tile::{TileId, Transform};

    #[test]
    fn icon_only_layers_skip_text_without_suppressing_dynamic_labels() {
        use serde_json::json;
        let tile = RenderTile { overscaled_z: 0, wrap: 0, canonical: TileId { z: 0, x: 0, y: 0 } };
        let transform = Transform::new([0., 0.], 0., 0., 512., 512., 1.);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let points = crate::mvt::Layer {
            name: "poi".into(),
            extent: 4096,
            features: vec![crate::mvt::Feature {
                id: None,
                ty: GeomType::Point,
                properties: Properties::Object(Default::default()),
                geometry: crate::mvt::Geometry::Point([2048, 2048]),
            }],
        };
        let tf = TileFeatures { tile, layer: &points, mask: &crate::render::raster::Mask::empty(), buckets: None };
        for (field, expected) in [
            (None, false),
            (Some(json!("")), false),
            (Some(json!(["format", "", {}])), false),
            (Some(json!("Station")), true),
            (Some(json!("{name}")), true),
            (Some(json!(["get", "name"])), true),
            (Some(json!(["step", ["zoom"], "", 10, "Station"])), true),
        ] {
            let mut layout = json!({"icon-image": "station"});
            if let Some(field) = &field {
                layout["text-field"] = field.clone();
            }
            let doc = crate::style::Style::parse(json!({
                "version":8, "sources":{"s":{"type":"vector"}},
                "layers":[{"id":"l","type":"symbol","source":"s","source-layer":"poi","layout":layout}]
            }));
            let layer = &doc.layers[0];
            let style = LabelStyle::new(layer, &ctx, &tile);
            assert_eq!(style.has_text, expected, "{field:?}");
            if !expected {
                assert!(glyph_dependencies(layer, &ctx, &tf, &mut Default::default()).is_none());
                let labels = prepare_labels(layer, &ctx, &tf, &style);
                let label = &labels[0];
                assert!(label.text.is_none());
                let icon = IconInput::new(layer, &ctx, &tile).get(&ctx, &tile, &label.f).unwrap();
                assert_eq!(icon.hash, FeatureIcon::resolve(&ctx, "station").unwrap().hash);
                assert!(icon.image.is_none());
            }
        }
    }

    #[test]
    fn layout_binds_camera_sizes_at_each_zoom_but_keeps_feature_rotation() {
        let style = crate::style::Style::parse(serde_json::json!({
            "version":8, "sources":{"s":{"type":"vector"}},
            "layers":[{"id":"l","type":"symbol","source":"s","source-layer":"poi","layout":{
                "text-size":["step",["zoom"],10,15,16,18,24],
                "text-rotate":["number",["id"]]
            }}]
        }));
        let tile = RenderTile { overscaled_z: 14, wrap: 0, canonical: TileId { z: 12, x: 0, y: 0 } };
        let transform = Transform::new([0., 0.], 14.5, 0., 512., 512., 1.);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let inputs = LayoutInputs::new(&style.layers[0], &ctx, &tile);
        let mut f = BucketFeature {
            spatial: None,
            feature: Feature::new(Properties::Object(Default::default())),
            id: None,
            ty: GeomType::Point,
            sort_key: 0.,
            index: 0,
        };
        for (input, expected) in [(&inputs.text_size, 10.), (&inputs.next_text, 16.), (&inputs.max_text, 24.)] {
            assert!(matches!(input, LayoutInput::Shared(_)));
            assert_eq!(num(&input.get(&ctx, &tile, &f)), expected);
        }
        for angle in [10., 25.] {
            f.feature.id = Some(Value::Number(angle));
            assert_eq!(num(&inputs.text_rotate.get(&ctx, &tile, &f)), angle);
        }
    }

    #[test]
    fn repeated_line_labels_share_vertices_but_keep_their_anchors() {
        use crate::mvt::{Feature, Geometry};
        let line = |y| Feature {
            id: None,
            ty: GeomType::LineString,
            properties: Properties::Object(Default::default()),
            geometry: Geometry::from_paths(vec![vec![[0, y], [2048, y], [4096, y]]]),
        };
        let bucket = label_bucket("line", vec![line(1024), line(3072)], serde_json::json!(0));
        let quads = bucket.quads(&bucket.text[0]);
        assert_eq!(quads.len(), 1);
        assert!(bucket.text.iter().all(|s| std::ptr::eq(bucket.quads(s), quads)));
        assert_eq!(
            bucket.line_vertices,
            [[0, 2048], [4096, 2048], [8192, 2048], [0, 6144], [4096, 6144], [8192, 6144]]
        );
        for (feature, start) in [(0, 0), (1, 3)] {
            let labels: Vec<_> = bucket.text.iter().filter(|s| s.feature == feature).collect();
            assert!(labels.len() > 1);
            assert_ne!(labels[0].anchor, labels[1].anchor);
            assert!(labels.iter().all(|s| (s.line_start, s.line_length) == (start, 3)));
            assert!(labels.iter().any(|s| s.segment == Some(0)));
            assert!(labels.iter().any(|s| s.segment == Some(1)));
        }
    }

    #[test]
    fn repeated_text_shares_only_quads_with_matching_rotation() {
        let points = [0., 0., 45., 0.]
            .into_iter()
            .enumerate()
            .map(|(i, angle)| crate::mvt::Feature {
                id: None,
                ty: GeomType::Point,
                properties: Properties::Object(std::sync::Arc::new(
                    [("angle".into(), Value::Number(angle))].into_iter().collect(),
                )),
                geometry: crate::mvt::Geometry::Point([512 + 1024 * i as i32, 2048]),
            })
            .collect();
        let bucket = label_bucket("point", points, serde_json::json!(["get", "angle"]));
        assert!(bucket.line_vertices.is_empty());
        assert_eq!(bucket.text.len(), 4);
        let [a, b, rotated, again] = [0, 1, 2, 3].map(|i| bucket.quads(&bucket.text[i]));
        assert_eq!(a.len(), 1);
        assert!(std::ptr::eq(a, b));
        assert_ne!(a[0].corners, rotated[0].corners);
        assert_eq!(a[0].corners, again[0].corners);
        assert_ne!(bucket.text[0].feature, bucket.text[1].feature);
        assert_ne!(bucket.text[0].anchor, bucket.text[1].anchor);
    }

    #[test]
    fn dynamic_symbol_scans_keep_label_fields_and_sort_keys_together() {
        use serde_json::json;
        let doc = crate::style::Style::parse(json!({
            "version":8, "sources":{"s":{"type":"vector"}},
            "layers":[{"id":"pins","type":"symbol","source":"s","source-layer":"poi","layout":{
                "text-field":["get","name"],
                "text-font":["case",["==",["get","rank"],1],["literal",["One"]],["literal",["Two"]]],
                "text-transform":["case",["==",["get","rank"],1],"uppercase","lowercase"],
                "icon-image":["image",["concat","pin-",["get","name"]]],
                "symbol-sort-key":["get","rank"]
            }}]
        }));
        let tile = RenderTile { overscaled_z: 0, wrap: 0, canonical: TileId { z: 0, x: 0, y: 0 } };
        let transform = Transform::new([0., 0.], 0., 0., 512., 512., 1.);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let points = crate::mvt::Layer {
            name: "poi".into(),
            extent: 4096,
            features: [(2, "East"), (1, "West")]
                .map(|(rank, name)| crate::mvt::Feature {
                    id: None,
                    ty: GeomType::Point,
                    properties: Properties::Object(Arc::new(
                        [("rank".into(), Value::Number(rank as f64)), ("name".into(), Value::from(name))]
                            .into_iter()
                            .collect(),
                    )),
                    geometry: crate::mvt::Geometry::Point([rank * 1024, 2048]),
                })
                .into(),
        };
        let tf = TileFeatures { tile, layer: &points, mask: &crate::render::raster::Mask::empty(), buckets: None };
        let glyphs = Glyphs::default();
        let builder = Builder {
            layer: &doc.layers[0],
            ctx: &ctx,
            glyphs: &glyphs,
            tiled: true,
            reuse_shaping: true,
            #[cfg(feature = "scene-capture")]
            retain_text: false,
        };
        let labels = builder.prepare_labels(&tf);
        for (label, (stack, text)) in labels.iter().zip([("Two", "east"), ("One", "WEST")]) {
            let label = label.text.as_ref().unwrap();
            assert_eq!(label.font_stack.as_ref(), stack);
            assert_eq!(label.formatted.sections[0].text, text);
        }
        let bucket = builder.build(&tf, Some(labels));
        assert_eq!(bucket.features.len(), 2);
        for (feature, (rank, name)) in bucket.features.iter().zip([(1., "pin-West"), (2., "pin-East")]) {
            assert_eq!(feature.sort_key, Some(rank));
            assert_eq!(feature.icon_hash, Some(FeatureIcon::resolve(&ctx, name).unwrap().hash));
        }
    }

    #[test]
    fn viewport_order_reuses_one_bearing_and_preserves_source_ties() {
        use crate::symbol::placement::sorted_symbol_indexes;
        let points = [[512, 2048], [1536, 2048], [2560, 1024]].map(|xy| crate::mvt::Feature {
            id: None,
            ty: GeomType::Point,
            properties: Properties::Object(Default::default()),
            geometry: crate::mvt::Geometry::Point(xy),
        });
        let bucket = label_bucket("point", points.into(), serde_json::json!(0));
        let first = sorted_symbol_indexes(&bucket, 0.);
        assert_eq!(&*first, &[2, 1, 0]);
        assert!(Rc::ptr_eq(&first, &sorted_symbol_indexes(&bucket, 0.)));
        let rotated = sorted_symbol_indexes(&bucket, std::f64::consts::FRAC_PI_2);
        assert_eq!(&*rotated, &[0, 1, 2]);
        assert!(Rc::ptr_eq(&rotated, &sorted_symbol_indexes(&bucket, std::f64::consts::FRAC_PI_2)));
        let returned = sorted_symbol_indexes(&bucket, 0.);
        assert_eq!(first, returned);
        assert!(!Rc::ptr_eq(&first, &returned));
    }

    fn label_bucket(placement: &str, features: Vec<crate::mvt::Feature>, angle: serde_json::Value) -> SymbolBucket {
        let doc = crate::style::Style::parse(serde_json::json!({
            "version":8, "sources":{"s":{"type":"vector"}},
            "layers":[{"id":"l", "type":"symbol", "source":"s", "source-layer":"names", "layout":{
                "text-field":"A", "text-font":["Test"], "text-rotate":angle,
                "symbol-placement":placement, "symbol-spacing":64
            }}]
        }));
        let tile = RenderTile { overscaled_z: 0, wrap: 0, canonical: TileId { z: 0, x: 0, y: 0 } };
        let transform = Transform::new([0., 0.], 0., 0., 512., 512., 1.);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let mut glyphs = Glyphs::default();
        glyphs.insert(
            "Test",
            'A',
            super::super::glyphs::Metrics { width: 10., height: 14., left: 0., top: 12., advance: 11. },
        );
        let layer = crate::mvt::Layer { name: "names".into(), extent: 4096, features };
        let tf = TileFeatures { tile, layer: &layer, mask: &crate::render::raster::Mask::empty(), buckets: None };
        Builder {
            layer: &doc.layers[0],
            ctx: &ctx,
            glyphs: &glyphs,
            tiled: false,
            reuse_shaping: true,
            #[cfg(feature = "scene-capture")]
            retain_text: false,
        }
        .build(&tf, None)
    }

    #[test]
    fn labels_reuse_shaping_only_for_the_same_font_inputs_and_loaded_glyphs() {
        use serde_json::json;
        let metrics = |advance| super::super::glyphs::Metrics { width: 10., height: 14., left: 0., top: 12., advance };
        let style = |url: &str, font: &str, spacing: f64, size: serde_json::Value| {
            crate::style::Style::parse(json!({
                "version":8, "glyphs":url, "sources":{"s":{"type":"vector"}},
                "layers":[{"id":"l", "type":"symbol", "source":"s", "source-layer":"names", "layout":{
                    "text-field":["get","name"], "text-font":[font], "text-letter-spacing":spacing, "text-size":size
                }}]
            }))
        };
        let transform = Transform::new([0., 0.], 0., 0., 512., 512., 1.);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let point = |name: &str, at: i32| crate::mvt::Feature {
            id: None,
            ty: GeomType::Point,
            properties: Properties::Object(std::sync::Arc::new(
                [("name".into(), Value::String(name.into())), ("size".into(), Value::Number(at as f64 / 100.))]
                    .into_iter()
                    .collect(),
            )),
            geometry: crate::mvt::Geometry::Point([at, at]),
        };
        let build = |glyphs: &Glyphs, style: &crate::style::Style, reuse_shaping, names: &[&str]| {
            let features = names.iter().zip(1..).map(|(n, i)| point(n, i * 1000)).collect();
            let layer = crate::mvt::Layer { name: "names".into(), extent: 4096, features };
            let tile = RenderTile { overscaled_z: 0, wrap: 0, canonical: TileId { z: 0, x: 0, y: 0 } };
            let tf = TileFeatures { tile, layer: &layer, mask: &crate::render::raster::Mask::empty(), buckets: None };
            let bucket = Builder {
                layer: &style.layers[0],
                ctx: &ctx,
                glyphs,
                tiled: false,
                reuse_shaping,
                #[cfg(feature = "scene-capture")]
                retain_text: false,
            }
            .build(&tf, None);
            let boxes: Vec<_> = bucket.instances.iter().map(|s| format!("{:?}", s.text_box)).collect();
            (boxes, bucket.text.len())
        };
        let size = json!(16);
        let plain = style("a/{fontstack}/{range}", "Test", 0., size.clone());
        let mut glyphs = Glyphs::from_style(&plain);
        glyphs.insert("Test", 'A', metrics(11.));
        glyphs.insert("Wide", 'A', metrics(23.));

        // Glyphs may still arrive, so nothing is kept.
        let first = build(&glyphs, &plain, false, &["AA", "AA"]);
        assert_eq!((first.0.len(), glyphs.shaped.stats().1), (2, 0));

        // Two buckets of the same text keep one shaping and lay out alike.
        assert_eq!(build(&glyphs, &plain, true, &["AA", "AA"]), first);
        assert_eq!(build(&glyphs, &plain, true, &["AA", "AA"]), first);
        assert_eq!((glyphs.shaped.stats().0, glyphs.shaped.stats().1), (1, 1));

        // Another font or spacing gets its own, equal to a layout without the cache.
        for (font, spacing) in [("Wide", 0.), ("Test", 0.5)] {
            let other = style("a/{fontstack}/{range}", font, spacing, size.clone());
            let expected = build(&glyphs, &other, false, &["AA", "AA"]);
            assert_ne!(expected, first);
            assert_eq!(build(&glyphs, &other, true, &["AA", "AA"]), expected);
        }
        assert_eq!(build(&glyphs, &plain, true, &["AA", "AA"]), first);
        assert_eq!(glyphs.shaped.stats().0, 3);

        // Text size scales a finished label.
        let sized = style("a/{fontstack}/{range}", "Test", 0., json!(["get", "size"]));
        let expected = build(&glyphs, &sized, false, &["AA", "AA", "AA"]);
        assert_eq!(build(&glyphs, &sized, true, &["AA", "AA", "AA"]), expected);
        assert_eq!(glyphs.shaped.stats().0, 3);

        // A style with the same glyphs keeps the labels. Other glyphs replace them.
        glyphs.update_style(&sized);
        assert_eq!(glyphs.shaped.stats().1, 3);
        let moved = style("b/{fontstack}/{range}", "Test", 0., size);
        glyphs.update_style(&moved);
        assert_eq!(glyphs.shaped.stats(), (0, 0, 0));
        glyphs.insert("Test", 'A', metrics(17.));
        assert_eq!(build(&glyphs, &moved, true, &["AA", "AA"]), build(&glyphs, &moved, false, &["AA", "AA"]));
        assert_ne!(build(&glyphs, &moved, true, &["AA", "AA"]), first);
    }

    #[test]
    fn built_symbol_bucket_drops_layout_only_geometry_and_unused_text() {
        use serde_json::json;
        let tile = RenderTile { overscaled_z: 0, wrap: 0, canonical: TileId { z: 0, x: 0, y: 0 } };
        let transform = Transform::new([0., 0.], 0., 0., 512., 512., 1.);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let points = crate::mvt::Layer {
            name: "poi".into(),
            extent: 4096,
            features: vec![crate::mvt::Feature {
                id: None,
                ty: GeomType::Point,
                properties: Properties::Object(std::sync::Arc::new(
                    [("rank".into(), Value::Number(7.0))].into_iter().collect(),
                )),
                geometry: crate::mvt::Geometry::Point([2048, 2048]),
            }],
        };
        let tf = TileFeatures { tile, layer: &points, mask: &crate::render::raster::Mask::empty(), buckets: None };
        let doc = crate::style::Style::parse(json!({
            "version": 8,
            "sources": { "s": { "type": "vector" } },
            "layers": [{
                "id": "l",
                "type": "symbol",
                "source": "s",
                "source-layer": "poi",
                "layout": {
                    "icon-image": "pin",
                    "text-field": ["format", "Tokyo", { "text-color": "#ff0000" }],
                    "symbol-sort-key": ["get", "rank"]
                }
            }]
        }));
        let glyphs = Glyphs::default();
        for tiled in [false, true] {
            let bucket = Builder {
                layer: &doc.layers[0],
                ctx: &ctx,
                glyphs: &glyphs,
                tiled,
                reuse_shaping: true,
                #[cfg(feature = "scene-capture")]
                retain_text: false,
            }
            .build(&tf, None);
            assert_eq!(bucket.features.len(), 1);
            let stored = &bucket.features[0];
            assert!(stored.f.spatial.is_none());
            assert_eq!(stored.sort_key, Some(7.0));
            assert!(stored.text_hash.is_some());
            assert!(stored.icon_hash.is_some());
            assert_eq!(stored.text_colors.len(), 1);
            assert!(stored.text_colors[0].is_some());
            assert_eq!(stored.text.as_ref(), if tiled { "Tokyo" } else { "" });
        }
    }

    #[test]
    fn glyph_dependencies_collects_ascii_latin1_and_verticalized_cjk() {
        let style = crate::style::Style::parse(serde_json::json!({
            "version": 8,
            "sources": {"s": {"type": "vector"}},
            "layers": [{
                "id": "l",
                "type": "symbol",
                "source": "s",
                "source-layer": "p",
                "layout": {
                    "symbol-placement": "line",
                    "text-field": "{name}",
                    "text-font": ["Noto Sans Regular"]
                }
            }]
        }));
        let mut props_latin = crate::expression::value::Object::default();
        props_latin.insert("name".into(), Value::String("Straße-1".into()));
        let mut props_cjk = crate::expression::value::Object::default();
        props_cjk.insert("name".into(), Value::String("東京(駅)".into()));
        let layer_mvt = crate::mvt::Layer {
            name: "p".into(),
            extent: 4096,
            features: vec![
                crate::mvt::Feature {
                    id: None,
                    ty: GeomType::LineString,
                    properties: Properties::Object(props_latin.into()),
                    geometry: crate::mvt::Geometry::from_paths(vec![vec![[0, 0], [100, 0]]]),
                },
                crate::mvt::Feature {
                    id: None,
                    ty: GeomType::LineString,
                    properties: Properties::Object(props_cjk.into()),
                    geometry: crate::mvt::Geometry::from_paths(vec![vec![[0, 10], [100, 10]]]),
                },
            ],
        };
        let tile = RenderTile { overscaled_z: 14, wrap: 0, canonical: TileId { z: 14, x: 0, y: 0 } };
        let transform = Transform::new([0., 0.], 14.0, 0., 512., 512., 1.);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let mask = crate::render::raster::Mask::empty();
        let tf = TileFeatures { tile, mask: &mask, layer: &layer_mvt, buckets: None };
        let mut deps = Default::default();
        let labels = glyph_dependencies(&style.layers[0], &ctx, &tf, &mut deps).unwrap();
        assert_eq!(labels.len(), 2);
        let first = labels[0].text.as_ref().unwrap();
        let second = labels[1].text.as_ref().unwrap();
        assert!(Rc::ptr_eq(&first.font_stack, &second.font_stack));
        let cps = &deps["Noto Sans Regular"];
        // ASCII + Latin-1 ('ß') without verticalized '-' (no vertical chars in first label).
        assert!(cps.contains(&('S' as u32)));
        assert!(cps.contains(&('ß' as u32)));
        assert!(cps.contains(&('-' as u32)));
        assert!(!cps.contains(&('︲' as u32)));
        // CJK with verticalized parentheses ('︵', '︶').
        assert!(cps.contains(&('東' as u32)));
        assert!(cps.contains(&('(' as u32)));
        assert!(cps.contains(&('︵' as u32)));
        assert!(cps.contains(&('︶' as u32)));
    }

    #[test]
    fn only_stretched_icons_keep_patch_data_and_each_slice_reads_its_own() {
        use crate::sprite::StyleImage;
        use std::rc::Rc;

        let mut arena = QuadArena::default();
        let plain = shaping::shape_icon(StyleImage::solid_for_test(16, 12, 1.0), [0.; 2], "center");
        let full = icon_quads(&mut arena, &plain, 0., false, 1.);
        assert!(arena.patches(full).is_none());
        assert_eq!(arena.patches.capacity(), 0);
        assert_eq!(IconPatch::full(&arena.slice(full)[0].tex).rect, [0., 0., 18., 14.]);

        let mut image = StyleImage::solid_for_test(16, 12, 1.0);
        let sprite = Rc::get_mut(&mut image).unwrap();
        sprite.stretch_x = Some(vec![[4., 12.]]);
        sprite.stretch_y = Some(vec![[3., 9.]]);
        let stretch = shaping::shape_icon(image, [0.; 2], "center");
        let first = icon_quads(&mut arena, &stretch, 0., true, 1.);
        let normal = icon_quads(&mut arena, &plain, 45., false, 1.);
        let second = icon_quads(&mut arena, &stretch, 0., true, 2.);
        assert!(arena.patches(normal).is_none());
        let a = arena.patches(first).unwrap();
        let b = arena.patches(second).unwrap();
        assert_eq!((a.len(), b.len()), (9, 9));
        assert_eq!(a[0].rect, [0., 0., 5., 4.]);
        assert_eq!(a[4].rect, [5., 4., 8., 6.]);
        assert_eq!(a[8].rect, [13., 10., 5., 4.]);
        assert_eq!(a[0].pixel_offset_tl, [-16, -16]);
        assert_eq!(b[0].pixel_offset_tl, [-32, -32]);
        assert_eq!(a[4].min_font_scale, [128, 128]);
        assert_eq!(b[4].min_font_scale, [256, 256]);
    }

    #[test]
    fn quad_arena_grows_in_bounded_chunks_without_reallocating() {
        use super::super::glyphs::{Glyph, Metrics};

        assert!(size_of::<Quad>() <= 40, "Quad unexpectedly large: {} bytes", size_of::<Quad>());
        assert!(size_of::<QuadSlice>() <= if cfg!(target_pointer_width = "32") { 16 } else { 24 });
        let glyph = Rc::new(Glyph {
            bitmap: vec![],
            bw: 0,
            bh: 0,
            double: false,
            metrics: Metrics { width: 0., height: 0., left: 0., top: 0., advance: 0. },
        });
        let make = |id: u32| Quad {
            corners: [[id as i16, 0]; 4],
            tex: Tex::Glyph(glyph.clone()),
            glyph_offset_x: id as f32,
            section: id,
        };

        let mut arena = QuadArena::default();
        let empty = arena.push_from(0, |_, _| {});
        assert!(arena.slice(empty).is_empty());
        assert!(arena.chunks.is_empty());
        assert_eq!(arena.cache_bytes(), 0);

        let mut slices = Vec::new();
        let mut next = 0u32;
        for count in [1, 7, 30, 50, 200, 1200] {
            let s = arena.push_from(count, |out, _| {
                for _ in 0..count {
                    out.push(make(next));
                    next += 1;
                }
            });
            slices.push((s, next - count as u32, count));
        }
        // Chunks stay bounded by MAX_CHUNK_CAP unless a single symbol exceeds it.
        assert!(arena.chunks.len() >= 3);
        let capacity = arena.chunks.iter().map(Vec::capacity).sum::<usize>();
        assert_eq!(
            arena.cache_bytes(),
            arena.chunks.capacity() * size_of::<Vec<Quad>>() + capacity * size_of::<Quad>()
        );
        for c in &arena.chunks[..arena.chunks.len() - 1] {
            assert!(c.capacity() <= QuadArena::MAX_CHUNK_CAP);
        }
        for (s, start, count) in slices {
            let qs = arena.slice(s);
            assert!(arena.patches(s).is_none());
            assert_eq!(IconPatch::full(&qs[0].tex).rect, [0., 0., 2., 2.]);
            assert_eq!(qs.len(), count);
            for (i, q) in qs.iter().enumerate() {
                assert_eq!(q.section, start + i as u32);
            }
        }
    }
}
