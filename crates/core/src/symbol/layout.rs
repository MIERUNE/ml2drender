//! Symbol bucket construction (`SymbolBucket.populate` + `performSymbolLayout`): text and icon
//! evaluation, shaping, anchors, quads and collision boxes for one tile of one layer.

mod bucket;
mod glyphs;
mod patch;
mod quads;

use std::borrow::Cow;
use std::cell::Cell;
use std::mem::MaybeUninit;
use std::ops::Range;
use std::rc::Rc;
#[cfg(feature = "scene-capture")]
use std::sync::Arc;

use super::anchors::{self, Anchor, P};
use super::glyphs::{FontStack, Glyph, Glyphs};
use super::shaping::{self, DIRECT_LINE_LIMIT, ONE_EM, PositionedIcon, Shaping, WritingMode};
use super::unicode;
use crate::expression::Value;
use crate::expression::js::round as js_round;
use crate::hash::HashMap;
use crate::mvt::GeomType;
use crate::render::{BucketFeature, Ctx, EXTENT, Edits, TileFeatures, num, num2};
use crate::style::{Layer, PropertyValue};
use crate::tile::RenderTile;

pub(in crate::symbol) use bucket::overlap_mode_in;
#[cfg(test)]
pub(super) use bucket::to_i16;
pub use bucket::{
    BucketSymbol, CollisionBox, PlacedSymbol, QuadArena, QuadSlice, Resolved, SizeData, SymbolBucket, SymbolFeature,
    SymbolInstance, int16, overlap_mode,
};
pub(super) use bucket::{IconPatch, Quad};
use bucket::{MAX_PACKED_SIZE, SIZE_PACK_FACTOR};
pub(crate) use glyphs::GlyphScan;
pub(super) use glyphs::TextContent;
#[cfg(feature = "label-reports")]
use glyphs::feature_text;
use glyphs::{FeatureIcon, IconInput, LabelStyle, prepare_labels};
pub use glyphs::{FeatureText, GlyphPlan};
pub use quads::evaluate_variable_offset;
pub(crate) use quads::is_outside;
use quads::{
    BASELINE_OFFSET, CollisionShape, collision_box, direct_point_glyph_quads, glyph_quads, icon_quads,
    polygon_label_points, shaped_label_length,
};

/// Adaptive per-tile shaping cache: reuses shaped labels & quads when labels repeat,
/// and switches to zero-allocation direct point-label layout on large unique-label tiles.
struct ShapingCache<'a> {
    map: Option<HashMap<&'a str, Option<Rc<HorizontalLabel>>>>,
    hits: usize,
    misses: usize,
    allow_direct: bool,
    direct_unique: bool,
    repeat_points: bool,
}

impl<'a> ShapingCache<'a> {
    fn new(enabled: bool, allow_direct: bool) -> Self {
        Self {
            map: enabled.then(HashMap::default),
            hits: 0,
            misses: 0,
            allow_direct,
            direct_unique: false,
            repeat_points: false,
        }
    }

    /// For plain point labels the first instance already has the right offsets,
    /// glyphs and collision bounds. Only the anchor and feature index change.
    fn repeat_point(&mut self, bucket: &mut SymbolBucket, raw: &str, pt: P, fi: usize) -> Option<()> {
        let index = self.map.as_ref()?.get(raw)?.as_ref()?.point_instance?;
        let first = &bucket.instances[index];
        // A fixed justification occupies exactly one of the three slots.
        let mut text = first.text;
        let slot = text.iter_mut().flatten().next()?;
        bucket.text.push(PlacedSymbol { anchor: pt, feature: fi, ..bucket.text[*slot] });
        *slot = bucket.text.len() - 1;
        let anchor = pt.map(bucket::to_i16);
        bucket.instances.push(SymbolInstance {
            anchor: anchor.map(f64::from),
            text,
            text_box: first.text_box.map(|b| CollisionBox { anchor, ..b }),
            feature: fi,
            anchor_offsets: Box::default(),
            #[cfg(feature = "scene-capture")]
            cells: None,
            ..*first
        });
        // Count these hits too, so repeated labels keep the adaptive cache alive.
        self.hits += 1;
        Some(())
    }

    fn probing_unique(&self) -> bool {
        self.allow_direct && (self.direct_unique || self.hits == 0)
    }

    fn lookup<'c>(
        &'c mut self,
        text: &'a str,
        build: impl FnOnce() -> Option<Rc<HorizontalLabel>>,
        keep_cached: bool,
    ) -> (Option<Rc<HorizontalLabel>>, Option<&'c mut Rc<HorizontalLabel>>) {
        if self.direct_unique {
            self.map = None;
            return (build(), None);
        }
        let Some(map) = self.map.as_mut() else {
            return (build(), None);
        };
        if !self.allow_direct {
            let entry = map.entry(text).or_insert_with(build);
            let shaped = entry.clone();
            return (shaped, if keep_cached { entry.as_mut() } else { None });
        }
        match map.entry(text) {
            std::collections::hash_map::Entry::Occupied(entry) => {
                self.hits += 1;
                let slot = entry.into_mut();
                let shaped = slot.clone();
                (shaped, if keep_cached { slot.as_mut() } else { None })
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                self.misses += 1;
                let built = build();
                if self.misses >= 128 && self.hits * 8 < self.misses {
                    self.direct_unique = true;
                    return (built, None);
                }
                let slot = entry.insert(built);
                let shaped = slot.clone();
                (shaped, if keep_cached { slot.as_mut() } else { None })
            }
        }
    }
}

// A layer's layout environment is fixed for a given overscaled zoom within one pass.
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
        use crate::expression::style::Layout as K;
        let zoom = tile.overscaled_z as f64;
        let names = ctx.images.names();
        let lookup = |name: &str| names.contains(name);
        let zoom_ctx = ctx.eval_context(zoom).with_image_lookup(&lookup);
        let bind = |name: K, eval_ctx: &crate::expression::EvalContext, z| {
            let prop = layer.layout(name);
            if prop.is_feature_constant() {
                LayoutInput::Shared(prop.evaluate(eval_ctx))
            } else {
                LayoutInput::Dynamic(prop, z)
            }
        };
        let text = layer.layout(K::TextSize);
        let icon = layer.layout(K::IconSize);
        let text_size = bind(K::TextSize, &zoom_ctx, zoom);
        let bind_at = |prop: &'a PropertyValue, z: f64, at_zoom: Option<&LayoutInput<'a>>| {
            if !prop.is_feature_constant() {
                LayoutInput::Dynamic(prop, z)
            } else if prop.is_constant() {
                match at_zoom {
                    Some(LayoutInput::Shared(v)) => LayoutInput::Shared(v.clone()),
                    _ => LayoutInput::Shared(prop.evaluate(&zoom_ctx)),
                }
            } else {
                let eval_ctx = ctx.eval_context(z).with_image_lookup(&lookup);
                LayoutInput::Shared(prop.evaluate(&eval_ctx))
            }
        };
        let next_text = bind_at(text, zoom + 1.0, Some(&text_size));
        let next_icon = bind_at(icon, zoom + 1.0, None);
        let max_text = bind_at(text, 18.0, Some(&text_size));
        Self {
            text,
            icon,
            text_size,
            text_line_height: bind(K::TextLineHeight, &zoom_ctx, zoom),
            text_letter_spacing: bind(K::TextLetterSpacing, &zoom_ctx, zoom),
            text_anchor: bind(K::TextAnchor, &zoom_ctx, zoom),
            text_radial_offset: bind(K::TextRadialOffset, &zoom_ctx, zoom),
            text_offset: bind(K::TextOffset, &zoom_ctx, zoom),
            text_justify: bind(K::TextJustify, &zoom_ctx, zoom),
            text_max_width: bind(K::TextMaxWidth, &zoom_ctx, zoom),
            icon_offset: bind(K::IconOffset, &zoom_ctx, zoom),
            icon_anchor: bind(K::IconAnchor, &zoom_ctx, zoom),
            symbol_spacing: bind(K::SymbolSpacing, &zoom_ctx, zoom),
            text_padding: bind(K::TextPadding, &zoom_ctx, zoom),
            icon_padding: bind(K::IconPadding, &zoom_ctx, zoom),
            text_max_angle: bind(K::TextMaxAngle, &zoom_ctx, zoom),
            icon_text_fit: bind(K::IconTextFit, &zoom_ctx, zoom),
            text_rotate: bind(K::TextRotate, &zoom_ctx, zoom),
            icon_rotate: bind(K::IconRotate, &zoom_ctx, zoom),
            keep_upright: layer.layout(K::TextKeepUpright).evaluate(&zoom_ctx).is_truthy(),
            next_text,
            next_icon,
            max_text,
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
        if let Some(label) = &label {
            match &label.content {
                TextContent::Plain(s) => {
                    text += s;
                    let stack = self.glyphs.stack(&label.font_stack);
                    missing_glyphs &= s.chars().all(|c| c.is_whitespace() || stack.is_none_or(|s| s.get(c).is_none()));
                }
                TextContent::Formatted(fmt) => {
                    for section in &fmt.sections {
                        text += &section.text;
                        let stack = self.glyphs.stack(section.font_stack.as_deref().unwrap_or(&label.font_stack));
                        missing_glyphs &= section.image.is_none()
                            && section
                                .text
                                .chars()
                                .all(|c| c.is_whitespace() || stack.is_none_or(|s| s.get(c).is_none()));
                    }
                }
            }
        }
        Some(LabelText { feature, selected, text, missing_glyphs })
    }

    /// Whether buckets keep the text of their labels.
    fn keeps_text(&self) -> bool {
        let keep = cfg_select! {
            feature = "scene-capture" => self.tiled || self.retain_text,
            _ => self.tiled,
        };
        #[cfg(feature = "label-reports")]
        let keep = keep || self.ctx.keep_label_text;
        keep
    }

    pub(crate) fn buckets(&self) -> BucketBuilder<'_> {
        BucketBuilder { builder: self, layout: None }
    }
}

/// One layer in one placement pass. Only missed buckets need layout. A fallback
/// tile can change the overscaled zoom even while the camera stays put.
pub(crate) struct BucketBuilder<'a> {
    builder: &'a Builder<'a>,
    layout: Option<ZoomLayout<'a>>,
}

struct ZoomLayout<'a> {
    zoom: u8,
    resolved: Resolved,
    can_overlap: bool,
    writing_modes: &'static [WritingMode],
    /// Whether point labels can be placed vertically.
    vertical: bool,
    text_size: SizeData,
    icon_size: SizeData,
    icons: IconInput<'a>,
    labels: Option<LabelStyle>,
    inputs: Option<LayoutInputs<'a>>,
}

// A point label has at most two distinct modes. Keep their first-occurrence
// order without allocating and cloning a vector for each bucket.
fn writing_modes(value: Value) -> &'static [WritingMode] {
    use WritingMode::{Horizontal, Vertical};
    let Value::Array(modes) = value else { return &[Horizontal] };
    let mut modes = modes.iter().filter_map(Value::as_str).map(|m| if m == "vertical" { Vertical } else { Horizontal });
    let first = modes.next().unwrap_or(Horizontal);
    match (first, modes.any(|m| m != first)) {
        (Vertical, true) => &[Vertical, Horizontal],
        (Vertical, false) => &[Vertical],
        (_, true) => &[Horizontal, Vertical],
        (_, false) => &[Horizontal],
    }
}

impl<'a> ZoomLayout<'a> {
    fn new(builder: &Builder<'a>, tile: &RenderTile) -> Self {
        use crate::expression::style::Layout;
        let (layer, ctx) = (builder.layer, builder.ctx);
        let zoom = tile.overscaled_z as f64;
        let names = ctx.images.names();
        let lookup = |name: &str| names.contains(name);
        let eval_ctx = ctx.eval_context(zoom).with_image_lookup(&lookup);
        let resolved = Resolved::eval_in(layer, ctx, &eval_ctx);
        let can_overlap = overlap_mode_in(layer, &eval_ctx, Layout::TextOverlap) != "never"
            || overlap_mode_in(layer, &eval_ctx, Layout::IconOverlap) != "never"
            || layer.layout(Layout::TextIgnorePlacement).evaluate(&eval_ctx).is_truthy()
            || layer.layout(Layout::IconIgnorePlacement).evaluate(&eval_ctx).is_truthy();
        let modes = if resolved.placement == "point" {
            writing_modes(layer.layout(Layout::TextWritingMode).evaluate(&eval_ctx))
        } else {
            &[]
        };
        let vertical = modes.contains(&WritingMode::Vertical);
        #[cfg(feature = "scene-capture")]
        let vertical = vertical && ctx.cells.is_none();
        let next_ctx = ctx.eval_context(zoom + 1.0);
        Self {
            zoom: tile.overscaled_z,
            resolved,
            can_overlap,
            writing_modes: modes,
            vertical,
            text_size: SizeData::new_in(layer.layout(Layout::TextSize), zoom, ctx, &next_ctx),
            icon_size: SizeData::new_in(layer.layout(Layout::IconSize), zoom, ctx, &next_ctx),
            icons: IconInput::new_in(layer, ctx, &eval_ctx),
            labels: None,
            inputs: None,
        }
    }
}

impl ZoomLayout<'_> {
    /// A bucket without features.
    fn bucket(&self, tile: RenderTile) -> SymbolBucket {
        let res = &self.resolved;
        let by_y = res.z_order == "viewport-y" || (res.z_order == "auto" && !res.sort_by_key);
        SymbolBucket {
            id: SymbolBucket::next_id(),
            glyph_layer: None,
            screen_points: false,
            tile,
            features: Vec::new(),
            instances: Vec::new(),
            text: Vec::new(),
            icon: Vec::new(),
            quads: QuadArena::default(),
            line_vertices: Vec::new(),
            text_size: self.text_size.clone(),
            icon_size: self.icon_size.clone(),
            sdf_icons: false,
            icons_need_linear: false,
            has_cursive_text: false,
            icons_in_text: false,
            demands: Vec::new(),
            edits: Edits::default(),
            sort_key_ranges: Vec::new(),
            tile_pixel_ratio: EXTENT / (512.0 * overscaling(&tile)),
            can_overlap: self.can_overlap,
            viewport_order: Default::default(),
            spots: Default::default(),
            sort_features_by_y: by_y && self.can_overlap,
            allow_vertical_placement: self.vertical,
            writing_modes: self.writing_modes,
            #[cfg(feature = "scene-capture")]
            fallback_labels: Vec::new(),
        }
    }
}

impl<'a> BucketBuilder<'a> {
    fn at_zoom(&mut self, tile: &RenderTile) -> &mut ZoomLayout<'a> {
        if self.layout.as_ref().is_some_and(|l| l.zoom != tile.overscaled_z) {
            self.layout = None;
        }
        self.layout.get_or_insert_with(|| ZoomLayout::new(self.builder, tile))
    }

    pub(crate) fn prepare_labels(&mut self, tf: &TileFeatures) -> Vec<SymbolFeature> {
        if tf.layer.features.is_empty() {
            return Vec::new();
        }
        let builder = self.builder;
        let layout = self.at_zoom(&tf.tile);
        let style = layout.labels.get_or_insert_with(|| LabelStyle::new(builder.layer, builder.ctx, &tf.tile));
        prepare_labels(builder.layer, builder.ctx, tf, style, builder.ctx.bucket_features(builder.layer, tf, None))
    }

    pub(crate) fn build(&mut self, tf: &TileFeatures, prepared: Option<Vec<SymbolFeature>>) -> SymbolBucket {
        let labels = prepared.unwrap_or_else(|| self.prepare_labels(tf));
        self.build_at(tf.tile, Some(tf), labels)
    }

    pub(crate) fn batch(
        &mut self,
        batch: &crate::batch::Batch,
        tile: RenderTile,
        place: crate::batch::Placement,
        prepared: Option<Vec<SymbolFeature>>,
    ) -> SymbolBucket {
        let builder = self.builder;
        let mut labels = prepared.unwrap_or_else(|| glyphs::batch_labels(builder.layer, builder.ctx, batch, &tile));
        let t = builder.ctx.transform;
        labels.retain_mut(|label| {
            let points: Vec<_> = batch
                .rows
                .get(label.f.index)
                .points()
                .iter()
                .map(|&p| place.screen(p).map(|x| x / t.pixel_ratio))
                .filter(|p| p.iter().all(|x| x.is_finite()))
                .collect();
            if points.is_empty() {
                return false;
            }
            label.geometry.push(points);
            true
        });
        self.build_at(tile, None, labels)
    }

    fn build_at(&mut self, tile: RenderTile, tf: Option<&TileFeatures>, labels: Vec<SymbolFeature>) -> SymbolBucket {
        let builder = self.builder;
        let layout = self.at_zoom(&tile);
        let mut bucket = layout.bucket(tile);
        bucket.screen_points = tf.is_none();
        let res = &layout.resolved;
        if labels.is_empty() {
            return bucket;
        }
        let features = builder.populate(&mut bucket, tf, res, &layout.icons, labels);
        if features.is_empty() {
            return bucket;
        }
        // Empty or fully filtered tiles do not need the per-feature layout inputs.
        let inputs = layout.inputs.get_or_insert_with(|| LayoutInputs::new(builder.layer, builder.ctx, &tile));
        let can_cache_shaping = inputs.can_cache_shaping(builder.layer);
        let plain_points = can_cache_shaping
            && res.placement == "point"
            && !bucket.allow_vertical_placement
            && !builder.layer.layout_properties().is_set(crate::expression::style::Layout::IconImage);
        let mut shaping_cache = ShapingCache::new(can_cache_shaping, plain_points && features.len() >= 512);
        shaping_cache.repeat_points = plain_points
            && !res.sort_by_key
            && matches!(inputs.text_padding, LayoutInput::Shared(_))
            && matches!(inputs.text_rotate, LayoutInput::Shared(_));
        let mut direct_cfg: Option<Option<DirectPointConfig<'_>>> = None;
        let mut direct_buf: [MaybeUninit<&Rc<Glyph>>; DIRECT_LINE_LIMIT] =
            [const { MaybeUninit::uninit() }; DIRECT_LINE_LIMIT];
        let mut compare_text: HashMap<String, Vec<P>> = HashMap::default();
        let mut sdf_icons: Option<bool> = None;
        // Most features place one instance with one text symbol. Reserve that much up front; the
        // vectors are shrunk after layout.
        bucket.instances.reserve(features.len());
        if features.iter().any(|f| f.text.is_some()) {
            bucket.text.reserve(features.len());
        }
        // Lines share anchors with others of the same text.
        let patchable = res.placement == "point";
        bucket.edits = Edits::new(patchable);
        if patchable {
            bucket.demands.reserve_exact(features.len());
        }
        for (fi, feature) in features.iter().enumerate() {
            if shaping_cache.direct_unique && direct_cfg.is_none() {
                shaping_cache.map = None;
                direct_cfg = Some(DirectPointConfig::new(builder.glyphs, &bucket, inputs, &features));
            }
            let mut lay_out = |bucket: &mut SymbolBucket| {
                builder.layout_feature(
                    bucket,
                    tf,
                    feature,
                    fi,
                    res,
                    inputs,
                    direct_cfg.as_ref().and_then(Option::as_ref),
                    &mut direct_buf,
                    &mut shaping_cache,
                    &mut compare_text,
                    &mut sdf_icons,
                )
            };
            if patchable { bucket.note_demands(feature, lay_out) } else { lay_out(&mut bucket) }
        }
        let keep_text = builder.keeps_text();
        bucket.features = features.into_iter().map(|s| BucketSymbol::from_feature(s, keep_text)).collect();
        // `collect` reuses the allocation of the larger input rows.
        bucket.features.shrink_to_fit();
        bucket.instances.shrink_to_fit();
        bucket.text.shrink_to_fit();
        bucket.icon.shrink_to_fit();
        bucket.line_vertices.shrink_to_fit();
        bucket.quads.shrink_to_fit();
        bucket.sdf_icons = sdf_icons.unwrap_or(false);
        bucket
    }
}

impl Builder<'_> {
    fn populate(
        &self,
        bucket: &mut SymbolBucket,
        tf: Option<&TileFeatures>,
        res: &Resolved,
        icons: &IconInput,
        mut features: Vec<SymbolFeature>,
    ) -> Vec<SymbolFeature> {
        let tile = bucket.tile;
        let point = res.placement == "point";
        let sort_prop = res.sort_by_key.then(|| self.layer.layout(crate::expression::style::Layout::SymbolSortKey));
        let height_prop = (point && res.height_offset_const.is_none())
            .then(|| self.layer.layout(crate::expression::style::Layout::SymbolHeightOffset));
        use crate::expression::style::Layout;
        let names = self.ctx.images.names();
        let lookup = |name: &str| names.contains(name);
        let mut icon_scan = if matches!(icons, IconInput::Dynamic(_)) && res.sort_by_key {
            let plan = self.layer.icon_sort_plan.get_or_init(|| {
                std::sync::Arc::new(self.layer.property_plan([Layout::IconImage, Layout::SymbolSortKey]))
            });
            let env = self.ctx.eval_environment(tile.overscaled_z as f64).with_image_lookup(&lookup);
            let scan = plan.scan(&env);
            Some(scan)
        } else {
            None
        };
        let scale = tf.map_or(1., |tf| EXTENT / tf.layer.extent as f64);
        let int_scale = scale.trunc() == scale;
        let mut scratch_pts = Vec::new();
        let mut scratch_offsets = Vec::new();
        let all_outside: fn(&[[f64; 2]]) -> bool = |pts| pts.iter().all(|p| is_outside(*p));
        features.retain_mut(|label| {
            let f = &mut label.f;
            let raw_geom = tf.map(|tf| &tf.layer.features[f.index].geometry);
            let is_inline_point =
                point && f.ty == GeomType::Point && matches!(raw_geom, Some(crate::mvt::Geometry::Point(_)));
            if is_inline_point
                && !self.tiled
                && let Some(crate::mvt::Geometry::Point(p)) = raw_geom
            {
                let q = [p[0] as f64 * scale, p[1] as f64 * scale];
                let pt = if int_scale { q } else { q.map(f64::round) };
                if is_outside(pt) {
                    return false;
                }
            }
            let text = &label.text;
            let has_text = text.as_ref().is_some_and(|t| !t.is_empty());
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
            if !has_text && icon.is_none() {
                return false;
            }
            if !is_inline_point && let Some(raw_geom) = raw_geom {
                let reject = (point && !self.tiled && f.ty == GeomType::Point).then_some(all_outside);
                let Some(paths) = raw_geom.scaled_paths_unless(scale, &mut scratch_pts, &mut scratch_offsets, reject)
                else {
                    return false;
                };
                label.geometry = paths;
            }
            if !bucket.has_cursive_text
                && let Some(t) = text
            {
                bucket.has_cursive_text = !t.content.allows_letter_spacing();
            }
            self.layer.promote_bucket_id(&mut f.feature);
            if self.layer.promote_id.is_some() {
                f.id = f.feature.id.clone().map(crate::mvt::FeatureId::from);
            }
            let height_offset = height_prop.map(|hp| num(&self.ctx.eval(hp, Some(f), &tile, tile.overscaled_z as f64)));
            label.set_icon(icon);
            label.set_sort_key(sort_key);
            if let Some(h) = height_offset {
                label.set_height_offset(h);
            }
            true
        });
        if res.placement == "line" {
            anchors::merge_lines(features.iter_mut().map(|s| {
                let text = s.text.as_ref().map(|t| t.content.merged_text());
                (text, &mut s.geometry)
            }));
            features.retain(|s| !s.geometry.is_empty());
        }
        if res.sort_by_key {
            features.sort_by(|a, b| a.sort_key().partial_cmp(&b.sort_key()).unwrap_or(std::cmp::Ordering::Equal));
        }
        features
    }

    #[inline]
    fn inline_point(tf: &TileFeatures, feature: &SymbolFeature, res: &Resolved) -> Option<P> {
        if res.placement != "point" || feature.f.ty != GeomType::Point || !feature.geometry.is_empty() {
            return None;
        }
        let crate::mvt::Geometry::Point(p) = &tf.layer.features[feature.f.index].geometry else {
            return None;
        };
        let scale = EXTENT / tf.layer.extent as f64;
        let q = [p[0] as f64 * scale, p[1] as f64 * scale];
        Some(if scale.trunc() == scale { q } else { q.map(f64::round) })
    }

    #[expect(clippy::too_many_arguments)]
    fn layout_feature<'a, 'g>(
        &'g self,
        bucket: &mut SymbolBucket,
        tf: Option<&TileFeatures>,
        feature: &'a SymbolFeature,
        fi: usize,
        res: &Resolved,
        inputs: &'a LayoutInputs,
        direct_cfg: Option<&DirectPointConfig<'g>>,
        direct_buf: &mut [MaybeUninit<&'g Rc<Glyph>>; DIRECT_LINE_LIMIT],
        shaping_cache: &mut ShapingCache<'a>,
        compare_text: &mut HashMap<String, Vec<P>>,
        sdf_icons: &mut Option<bool>,
    ) {
        let tile = bucket.tile;
        let f = &feature.f;
        let inline_pt = tf.and_then(|tf| Self::inline_point(tf, feature, res));
        let cells_off = cfg_select! {
            feature = "scene-capture" => self.ctx.cells.is_none(),
            _ => true,
        };
        // Avoid a second hash lookup for every miss while probing a large tile
        // for unique labels. The first repeat goes through ordinary shaping.
        let repeat = cells_off && shaping_cache.repeat_points && inline_pt.is_some();
        if repeat
            && !shaping_cache.probing_unique()
            && let Some(pt) = inline_pt
            && let Some(raw) = feature.text.as_ref().and_then(|t| t.content.as_plain_unformatted())
            && shaping_cache.repeat_point(bucket, raw, pt, fi).is_some()
        {
            return;
        }
        // After enough misses, emit unique single-line labels without allocating glyph runs.
        if cells_off
            && shaping_cache.direct_unique
            && let Some(cfg) = direct_cfg
            && !feature.has_icon()
            && let Some(pt) = inline_pt
            && let Some(FeatureText { content, font_stack }) = &feature.text
            && let Some(raw) = content.as_plain_unformatted()
            && self.try_layout_direct_point(bucket, feature, fi, pt, raw, font_stack, inputs, cfg, direct_buf)
        {
            return;
        }
        // For line placement without icons or inline images, clipping outside the tile leaves no
        // anchors and has no bucket-wide side effects, so skip shaping entirely.
        let mut preclipped: Option<Vec<Vec<P>>> = None;
        if res.placement == "line"
            && !feature.has_icon()
            && feature.text.as_ref().is_none_or(|t| !t.content.has_inline_image())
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
        if let Some(img) = feature.icon_image() {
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
                capture_unshaped(bucket, feature, fi, res, inline_pt);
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
            horizontal: horizontal.as_slice(),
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
        let first_instance = bucket.instances.len();
        match res.placement {
            "line" => {
                let lines =
                    preclipped.unwrap_or_else(|| anchors::clip_line(&feature.geometry, 0.0, 0.0, EXTENT, EXTENT));
                self.add_along_lines(bucket, feature, &lines, &spacing, compare_text, &ctx);
            }
            "line-center" => self.add_at_line_centers(bucket, feature, &spacing, &ctx),
            _ => self.add_at_points(bucket, feature, inline_pt, &ctx),
        }

        // Only the cache still owns the label. Once a fixed rotation has produced
        // quads, later placements need the bounds and line count but no glyph runs.
        drop(horizontal);
        if let Some(label) = cached.and_then(Rc::get_mut)
            && label.quads.get().is_some_and(|(angle, _)| angle.is_finite())
        {
            if repeat && bucket.instances.get(first_instance).is_some_and(|inst| !inst.reserved) {
                label.point_instance = Some(first_instance);
            }
            if let Some(shaping) = Rc::get_mut(&mut label.shaping) {
                for line in &mut shaping.lines {
                    line.glyphs = Vec::new();
                }
            }
        }
    }

    /// Emit a single-line horizontal point label directly from a stack glyph run into
    /// `bucket.quads`, returning `false` when general shaping is needed.
    #[expect(clippy::too_many_arguments)]
    fn try_layout_direct_point<'g>(
        &'g self,
        bucket: &mut SymbolBucket,
        feature: &SymbolFeature,
        fi: usize,
        pt: P,
        raw: &str,
        font_stack: &str,
        inputs: &LayoutInputs,
        cfg: &DirectPointConfig<'g>,
        direct_buf: &mut [MaybeUninit<&'g Rc<Glyph>>; DIRECT_LINE_LIMIT],
    ) -> bool {
        let tile = bucket.tile;
        let f = &feature.f;
        let anchor = Anchor { x: pt[0], y: pt[1], segment: None };
        let spacing =
            if cfg.base_spacing == 0.0 || unicode::allows_letter_spacing(raw) { cfg.base_spacing } else { 0.0 };
        let Some(direct) = shaping::single_line_direct(
            raw,
            self.glyphs,
            cfg.font,
            font_stack,
            cfg.max_width,
            cfg.justify,
            cfg.h_align,
            cfg.top,
            cfg.bottom,
            spacing,
            cfg.text_offset[0],
            direct_buf,
        ) else {
            return false;
        };
        if !self.keeps_anchor(&anchor) {
            return true;
        }
        let text_padding = cfg
            .text_padding
            .unwrap_or_else(|| num(&inputs.text_padding.get(self.ctx, &tile, f)) * bucket.tile_pixel_ratio);
        let (text_rotate, rotated, sin, cos) = cfg.text_rotate.unwrap_or_else(|| {
            let deg = num(&inputs.text_rotate.get(self.ctx, &tile, f));
            let rad = deg * std::f64::consts::PI / 180.0;
            if rad != 0.0 {
                let (s, c) = rad.sin_cos();
                (deg, true, s, c)
            } else {
                (deg, false, 0.0, 1.0)
            }
        });
        let text_size = cfg
            .text_size
            .unwrap_or_else(|| self.packed_size(&bucket.text_size, inputs.text, f, &tile, tile.overscaled_z as f64));
        let mut dummy_circle = None;
        let text_box = collision_box(
            &anchor,
            CollisionShape::TextBounds(direct.bounds),
            cfg.text_box_scale,
            [text_padding; 4],
            false,
            text_rotate,
            &mut dummy_circle,
        );
        let quads = direct_point_glyph_quads(
            &mut bucket.quads,
            direct_buf,
            &direct,
            cfg.shift_y,
            spacing,
            cfg.text_offset,
            rotated,
            sin,
            cos,
        );
        let num_glyph_vertices = quads.len() * 4;
        bucket.text.push(PlacedSymbol {
            anchor: [anchor.x, anchor.y],
            quads,
            size: text_size,
            line_offset: cfg.text_offset,
            line_start: 0,
            line_length: 0,
            segment: None,
            writing_mode: WritingMode::HorizontalOnly,
            feature: fi,
        });
        let idx = bucket.text.len() - 1;
        let mut text_idx = [None; 3];
        text_idx[cfg.slot] = Some(idx);
        if let Some(key) = feature.sort_key() {
            let i = bucket.instances.len();
            match bucket.sort_key_ranges.last_mut() {
                Some(r) if r.0 == key => r.2 = i + 1,
                _ => bucket.sort_key_ranges.push((key, i, i + 1)),
            }
        }
        bucket.instances.push(SymbolInstance {
            anchor: if bucket.screen_points { [anchor.x, anchor.y] } else { [int16(anchor.x), int16(anchor.y)] },
            text: text_idx,
            vertical_text: None,
            icon: None,
            vertical_icon: None,
            text_box,
            vertical_text_box: None,
            icon_box: None,
            vertical_icon_box: None,
            feature: fi,
            num_glyph_vertices,
            num_vertical_glyph_vertices: 0,
            num_icon_vertices: 0,
            collision_circle_diameter: None,
            text_box_scale: cfg.text_box_scale_f32,
            reserved: direct.reserved,
            anchor_offsets: Box::default(),
            #[cfg(feature = "scene-capture")]
            cells: None,
        });
        true
    }

    /// Shapes the text of a feature for each justification and writing mode it can be placed with.
    #[expect(clippy::too_many_arguments)]
    fn shape_label<'a, 'c>(
        &self,
        feature: &'a SymbolFeature,
        tile: &RenderTile,
        res: &Resolved,
        inputs: &LayoutInputs,
        shaping_cache: &'c mut ShapingCache<'a>,
        variable: Option<&[(&'static str, P)]>,
        allow_vertical: bool,
        [size, size_this_zoom]: [f64; 2],
    ) -> ShapedLabel<'c> {
        let mut label = ShapedLabel::default();
        let Some(FeatureText { content: text, font_stack }) = &feature.text else { return label };
        let get = |input| LayoutInput::get(input, self.ctx, tile, &feature.f);
        let line_height = num(&get(&inputs.text_line_height)) * ONE_EM;
        let along_line = res.text_along_line();
        #[cfg(feature = "scene-capture")]
        let cells = self.ctx.cells;
        let base_spacing = num(&get(&inputs.text_letter_spacing)) * ONE_EM;
        let spacing = if base_spacing == 0.0 || text.allows_letter_spacing() { base_spacing } else { 0.0 };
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
                self.ctx.line_breaking,
            )
        };
        let plain: Option<(&str, &str)> = if self.reuse_shaping && !shaping_cache.probing_unique() {
            match text {
                TextContent::Plain(s) => Some((s.as_ref(), font_stack.as_ref())),
                TextContent::Formatted(f) => match f.sections.as_slice() {
                    [s] if s.image.is_none() && s.scale.is_none() => {
                        Some((s.text.as_str(), s.font_stack.as_deref().unwrap_or(font_stack)))
                    }
                    _ => None,
                },
            }
        } else {
            None
        };
        #[cfg(feature = "scene-capture")]
        if let Some(c) = cells
            && let Some((_, mut t)) =
                shaping::shape_cells(text, c, max_width, "center", "center", [0.0; 2], self.ctx.line_breaking)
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
                return shaping::shape_cells(text, c, max_width, anchor, justify, offset, self.ctx.line_breaking)
                    .map(|(s, _)| Rc::new(s));
            }
            let shape = || shape_new(anchor, justify, mode, allow_vertical);
            let Some((raw, font)) = plain else { return shape().map(Rc::new) };
            let key = shaping::ShapeKey {
                font,
                anchor,
                justify,
                numbers: [max_width, line_height, spacing, offset[0], offset[1]].map(f64::to_bits),
                vertical: mode == WritingMode::Vertical,
                allow_vertical,
                line_breaking: self.ctx.line_breaking,
            };
            self.glyphs.shaped.get(key, raw, shape)
        };
        let shape = |anchor: &str, justify: &str| shape_mode(anchor, justify, WritingMode::Horizontal, false);
        let can_vertical =
            (allow_vertical || (along_line && inputs.keep_upright)) && text.allows_vertical_writing_mode();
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
                    let first = Rc::clone(&label.horizontal.as_slice()[0].1);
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
            let shaped = if !can_vertical
                && spacing == base_spacing
                && let Some(raw) = text.as_plain_unformatted()
            {
                let (shaped, cached_entry) =
                    shaping_cache.lookup(raw, build, matches!(inputs.text_rotate, LayoutInput::Shared(_)));
                label.cached = cached_entry;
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
    fn add_at_points(&self, bucket: &mut SymbolBucket, feature: &SymbolFeature, inline_pt: Option<P>, c: &AddSymbol) {
        let mut add = |[x, y]: P| {
            let anchor = Anchor { x, y, segment: None };
            if bucket.screen_points || self.keeps_anchor(&anchor) {
                self.add_symbol(bucket, feature, anchor, 0..0, c);
            }
        };
        if let Some(pt) = inline_pt {
            add(pt);
            return;
        }
        let geometry = &feature.geometry;
        match feature.f.ty {
            GeomType::Polygon => polygon_label_points(geometry).for_each(add),
            GeomType::LineString => geometry.iter().filter(|l| l.len() >= 2).for_each(|line| add(line[0])),
            GeomType::Point => geometry.iter().flatten().for_each(|p| add(*p)),
            GeomType::Unknown => {}
        }
    }

    /// `getTextVariableAnchorOffset`: anchors with offsets in em*ONE_EM units.
    fn variable_anchor_offset(&self, f: &BucketFeature, tile: &RenderTile) -> Option<Vec<(&'static str, P)>> {
        let layout = self.layer.layout_properties();
        if layout.is_set(crate::expression::style::Layout::TextVariableAnchorOffset)
            && let Value::VariableAnchorOffsetCollection(v) =
                self.lay(crate::expression::style::Layout::TextVariableAnchorOffset, Some(f), tile)
        {
            let mut out = Vec::with_capacity(v.len() / 2);
            for pair in v.chunks(2) {
                let raw = pair[0].as_str().unwrap_or("center");
                let anchor = shaping::canonical_anchor(raw);
                let o = num2(&pair[1]);
                let mut offset = [o[0] * ONE_EM, o[1] * ONE_EM];
                if raw.starts_with("top") {
                    offset[1] -= BASELINE_OFFSET;
                } else if raw.starts_with("bottom") {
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
            Value::Array(a) => a.iter().filter_map(|v| v.as_str().map(shaping::canonical_anchor)).collect::<Vec<_>>(),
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
                    let o = evaluate_variable_offset(a, offset);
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
        if let Some(key) = feature.sort_key() {
            let i = bucket.instances.len();
            match bucket.sort_key_ranges.last_mut() {
                Some(r) if r.0 == key => r.2 = i + 1,
                _ => bucket.sort_key_ranges.push((key, i, i + 1)),
            }
        }
        bucket.instances.push(SymbolInstance {
            anchor: if bucket.screen_points { [anchor.x, anchor.y] } else { [int16(anchor.x), int16(anchor.y)] },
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
            text_box_scale: c.text_box_scale as f32,
            reserved: c.horizontal.iter().any(|(_, l)| l.shaping.is_reserved())
                || c.vertical.is_some_and(|v| v.is_reserved()),
            anchor_offsets: c.variable.into_iter().flatten().map(|&(a, o)| (a, o.map(|v| v as f32))).collect(),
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
    point_instance: Option<usize>,
}

impl HorizontalLabel {
    fn new(shaping: Rc<Shaping>) -> Rc<Self> {
        Rc::new(Self { shaping, quads: Cell::new(None), point_instance: None })
    }
}

/// Bucket-constant layout inputs hoisted once for the direct unique point-label path.
struct DirectPointConfig<'a> {
    font: &'a FontStack,
    base_spacing: f64,
    text_offset: P,
    justify: f64,
    h_align: f64,
    shift_y: f64,
    top: f64,
    bottom: f64,
    max_width: f64,
    text_box_scale: f64,
    text_box_scale_f32: f32,
    slot: usize,
    text_padding: Option<f64>,
    text_rotate: Option<(f64, bool, f64, f64)>,
    text_size: Option<[f64; 2]>,
}

impl<'a> DirectPointConfig<'a> {
    fn new(
        glyphs: &'a Glyphs,
        bucket: &SymbolBucket,
        inputs: &LayoutInputs,
        features: &[SymbolFeature],
    ) -> Option<Self> {
        let font_stack = features.iter().find_map(|f| f.text.as_ref().map(|t| t.font_stack.as_ref()))?;
        let font = glyphs.stack(font_stack)?;
        fn shared<'b>(input: &'b LayoutInput<'_>) -> Option<&'b Value> {
            match input {
                LayoutInput::Shared(v) => Some(v),
                LayoutInput::Dynamic(..) => None,
            }
        }
        let line_height = num(shared(&inputs.text_line_height)?) * ONE_EM;
        let base_spacing = num(shared(&inputs.text_letter_spacing)?) * ONE_EM;
        let text_anchor = shared(&inputs.text_anchor)?.as_str().unwrap_or("center");
        let radial = num(shared(&inputs.text_radial_offset)?);
        let text_offset = if radial != 0.0 {
            evaluate_variable_offset(text_anchor, [radial * ONE_EM, f64::INFINITY])
        } else {
            let o = num2(shared(&inputs.text_offset)?);
            [o[0] * ONE_EM, o[1] * ONE_EM]
        };
        let mut justify_name = shared(&inputs.text_justify)?.as_str().unwrap_or("center");
        if justify_name == "auto" {
            justify_name = shaping::anchor_justification(text_anchor);
        }
        let max_width = num(shared(&inputs.text_max_width)?) * ONE_EM;
        let layout_text_size = num(shared(&inputs.next_text)?);
        let tpr = bucket.tile_pixel_ratio;
        let text_box_scale = tpr * (layout_text_size / 24.0);
        let justify = shaping::justification(justify_name);
        let (h_align, v_align) = shaping::anchor_alignment(text_anchor);
        let shift_y = if line_height.max(0.0) != line_height {
            -line_height * v_align - shaping::SHAPING_DEFAULT_OFFSET
        } else {
            -v_align * line_height + 0.5 * line_height
        };
        let top = text_offset[1] + -v_align * line_height;
        let bottom = top + line_height;
        let slot = match justify_name {
            "right" => 0,
            "left" => 2,
            _ => 1,
        };
        let text_padding = shared(&inputs.text_padding).map(|v| num(v) * tpr);
        let text_rotate = shared(&inputs.text_rotate).map(|v| {
            let deg = num(v);
            let rad = deg * std::f64::consts::PI / 180.0;
            if rad != 0.0 {
                let (s, c) = rad.sin_cos();
                (deg, true, s, c)
            } else {
                (deg, false, 0.0, 1.0)
            }
        });
        let text_size =
            (!matches!(bucket.text_size, SizeData::Source | SizeData::Composite { .. })).then_some([0.0, 0.0]);
        Some(Self {
            font,
            base_spacing,
            text_offset,
            justify,
            h_align,
            shift_y,
            top,
            bottom,
            max_width,
            text_box_scale,
            text_box_scale_f32: text_box_scale as f32,
            slot,
            text_padding,
            text_rotate,
            text_size,
        })
    }
}

/// Inline stack storage for up to 3 horizontal justifications (`left`, `center`, `right`),
/// avoiding a per-feature `Vec` heap allocation on every symbol.
struct HorizontalList {
    items: [MaybeUninit<(&'static str, Rc<HorizontalLabel>)>; 3],
    len: usize,
}

impl Default for HorizontalList {
    fn default() -> Self {
        Self { items: [const { MaybeUninit::uninit() }; 3], len: 0 }
    }
}

impl HorizontalList {
    #[inline]
    fn push(&mut self, item: (&'static str, Rc<HorizontalLabel>)) {
        debug_assert!(self.len < 3);
        self.items[self.len].write(item);
        self.len += 1;
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    fn as_slice(&self) -> &[(&'static str, Rc<HorizontalLabel>)] {
        // SAFETY: `items[..self.len]` are initialized and `MaybeUninit<T>` has identical layout to `T`.
        unsafe { std::slice::from_raw_parts(self.items.as_ptr().cast(), self.len) }
    }

    #[inline]
    fn first(&self) -> Option<&(&'static str, Rc<HorizontalLabel>)> {
        self.as_slice().first()
    }
}

impl Drop for HorizontalList {
    fn drop(&mut self) {
        for slot in &mut self.items[..self.len] {
            // SAFETY: `items[..self.len]` were initialized by `push`.
            unsafe { slot.assume_init_drop() };
        }
    }
}

/// The shaped text of one feature.
#[derive(Default)]
struct ShapedLabel<'c> {
    /// (justification, shaping) in insertion order.
    horizontal: HorizontalList,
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
    variable: Option<&'a [(&'static str, P)]>,
    #[cfg(feature = "scene-capture")]
    cells: Option<&'a Arc<crate::scene::CellText>>,
}

/// Tiles drawn past their source's maximum zoom cover several screen tiles.
fn overscaling(tile: &RenderTile) -> f64 {
    2f64.powi(tile.overscaled_z as i32 - tile.canonical.z as i32)
}

/// Keeps the position of text without any glyphs, so that a scene can still show it.
#[cfg(feature = "scene-capture")]
fn capture_unshaped(
    bucket: &mut SymbolBucket,
    feature: &SymbolFeature,
    fi: usize,
    res: &Resolved,
    inline_pt: Option<P>,
) {
    let mut capture = |pt: P| {
        if pt.iter().all(|v| (0.0..=EXTENT).contains(v)) {
            bucket.fallback_labels.push((pt, fi));
        }
    };
    if let Some(pt) = inline_pt {
        capture(pt);
    } else if feature.f.ty == GeomType::Polygon && res.placement == "point" {
        polygon_label_points(&feature.geometry).for_each(capture);
    } else {
        feature.geometry.iter().filter_map(|line| line.get(line.len() / 2)).for_each(|pt| capture(*pt));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::shaping::Tex;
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
                assert!(GlyphScan::new(layer, &ctx).collect(&tf, None, &mut Default::default()).is_none());
                let labels = prepare_labels(layer, &ctx, &tf, &style, ctx.bucket_features(layer, &tf, None));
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
    fn repeated_point_labels_match_per_feature_layout() {
        use serde_json::json;
        let points = || {
            (0..600)
                .map(|i| crate::mvt::Feature {
                    id: None,
                    ty: GeomType::Point,
                    properties: Properties::Object(Arc::new(
                        [("angle".into(), Value::Number(23.5))].into_iter().collect(),
                    )),
                    geometry: crate::mvt::Geometry::Point([100 + i * 5, 120 + i * 3]),
                })
                .collect()
        };
        // A data-driven rotation exercises the general path at exactly the same angle.
        let repeated = label_bucket("point", points(), json!(23.5));
        let general = label_bucket("point", points(), json!(["get", "angle"]));
        assert_eq!(repeated.instances.len(), 600);
        assert_eq!(repeated.text.len(), 600);
        for i in 0..600 {
            let (a, b) = (&repeated.instances[i], &general.instances[i]);
            assert_eq!(a.feature, i);
            assert_eq!(a.anchor, b.anchor);
            assert_eq!(a.text_box, b.text_box);
            assert_eq!(a.text, b.text);
            assert_eq!(a.num_glyph_vertices, b.num_glyph_vertices);
            let (a, b) = (&repeated.text[i], &general.text[i]);
            assert_eq!(a.feature, i);
            assert_eq!(a.anchor, b.anchor);
            assert_eq!(repeated.quads(a)[0].corners, general.quads(b)[0].corners);
            assert!(std::ptr::eq(repeated.quads(a), repeated.quads(&repeated.text[0])));
        }
    }

    /// A later label in the tile's buffer must not reuse the first one: only tile views keep it.
    #[test]
    fn repeated_point_labels_outside_the_tile_are_dropped() {
        let points = [[2048, 2048], [4100, 2048], [3000, 2048], [-1, 2048], [2048, 4096]]
            .map(|point| crate::mvt::Feature {
                id: None,
                ty: GeomType::Point,
                properties: Properties::Object(Default::default()),
                geometry: crate::mvt::Geometry::Point(point),
            })
            .into();
        let bucket = label_bucket("point", points, serde_json::json!(0));
        let anchors: Vec<_> = bucket.instances.iter().map(|i| i.anchor).collect();
        assert_eq!(anchors, [[4096., 4096.], [6000., 4096.]]);
        assert_eq!(bucket.text.len(), 2);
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
        let mut layout = builder.buckets();
        let labels = layout.prepare_labels(&tf);
        for (label, (stack, text)) in labels.iter().zip([("Two", "east"), ("One", "WEST")]) {
            let label = label.text.as_ref().unwrap();
            assert_eq!(label.font_stack.as_ref(), stack);
            assert_eq!(label.first_text(), text);
        }
        let bucket = layout.build(&tf, Some(labels));
        assert_eq!(bucket.features.len(), 2);
        for (feature, (rank, name)) in bucket.features.iter().zip([(1., "pin-West"), (2., "pin-East")]) {
            assert_eq!(feature.sort_key(), Some(rank));
            assert_eq!(feature.icon_hash(), Some(FeatureIcon::resolve(&ctx, name).unwrap().hash));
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
        .buckets()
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
            .buckets()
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
            .buckets()
            .build(&tf, None);
            assert_eq!(bucket.features.len(), 1);
            let stored = &bucket.features[0];
            assert!(stored.f.spatial.is_none());
            assert_eq!(stored.sort_key(), Some(7.0));
            assert!(stored.text_hash().is_some());
            assert!(stored.icon_hash().is_some());
            assert_eq!(stored.text_colors.len(), 1);
            assert!(stored.text_colors[0].is_some());
            assert_eq!(stored.text.as_ref(), if tiled { "Tokyo" } else { "" });
        }
    }

    #[test]
    fn writing_modes_keep_the_first_occurrence_of_each_direction() {
        use WritingMode::{Horizontal, Vertical};
        let modes = |names: &[&str]| writing_modes(Value::from_json(&serde_json::json!(names)));
        assert_eq!(modes(&[]), &[Horizontal]);
        assert_eq!(modes(&["vertical", "vertical"]), &[Vertical]);
        assert_eq!(modes(&["vertical", "horizontal", "vertical"]), &[Vertical, Horizontal]);
        assert_eq!(modes(&["horizontal", "horizontal", "vertical"]), &[Horizontal, Vertical]);
    }

    #[test]
    fn glyph_scan_and_buckets_follow_the_layout_zoom() {
        let style = crate::style::Style::parse(serde_json::json!({
            "version": 8, "sources": {"s": {"type": "vector"}},
            "layers": [{"id":"l", "type":"symbol", "source":"s", "source-layer":"p", "layout":{
                "text-field":["get", "name"],
                "text-font":["step", ["zoom"], ["literal", ["Low"]], 10, ["literal", ["High"]]],
                "text-size":["step", ["zoom"], 12, 11, 20],
                "icon-image":["step", ["zoom"], "small", 10, "large"],
                "text-writing-mode":["step", ["zoom"], ["literal", ["horizontal"]], 10, ["literal", ["vertical"]]]
            }}]
        }));
        let transform = Transform::new([0., 0.], 11.0, 0., 512., 512., 1.);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let mask = crate::render::raster::Mask::empty();
        let mut scan = GlyphScan::new(&style.layers[0], &ctx);
        let glyphs = Glyphs::default();
        let builder = Builder {
            layer: &style.layers[0],
            ctx: &ctx,
            glyphs: &glyphs,
            tiled: true,
            reuse_shaping: true,
            #[cfg(feature = "scene-capture")]
            retain_text: false,
        };
        let mut layout = builder.buckets();
        let mut deps = Default::default();
        let mut fonts = Vec::new();
        let mut preview_fonts = Vec::new();
        for (x, (overscaled_z, name)) in [(9, "A"), (9, "B"), (10, "東("), (9, "京(")].into_iter().enumerate() {
            // Same layout zoom, different overscaling. Then change layout zoom and come back.
            let z = if x == 1 { 8 } else { 9 };
            let tile = RenderTile { overscaled_z, wrap: 0, canonical: TileId { z, x: x as u32, y: 0 } };
            let mut props = crate::expression::value::Object::default();
            props.insert("name".into(), Value::String(name.into()));
            let points = crate::mvt::Layer {
                name: "p".into(),
                extent: 4096,
                features: vec![crate::mvt::Feature {
                    id: None,
                    ty: GeomType::Point,
                    properties: Properties::Object(props.into()),
                    geometry: crate::mvt::Geometry::Point([2048, 2048]),
                }],
            };
            let tf = TileFeatures { tile, layer: &points, mask: &mask, buckets: None };
            let labels = scan.collect(&tf, None, &mut deps).unwrap();
            fonts.push(labels[0].text.as_ref().unwrap().font_stack.clone());
            let preview = layout.prepare_labels(&tf);
            preview_fonts.push(preview[0].text.as_ref().unwrap().font_stack.clone());
            let bucket = layout.build(&tf, Some(labels));
            let high = overscaled_z == 10;
            let icon = FeatureIcon::resolve(&ctx, if high { "large" } else { "small" }).unwrap();
            assert_eq!(bucket.features[0].text.as_ref(), name);
            assert_eq!(bucket.features[0].icon_hash(), Some(icon.hash));
            assert_eq!(bucket.allow_vertical_placement, high);
            assert_eq!(bucket.tile_pixel_ratio, if z == overscaled_z { 16. } else { 8. });
            assert_eq!(bucket.text_size.for_zoom(12.).1, if high { 20. } else { 12. });
        }
        assert_eq!(preview_fonts, fonts);
        assert!(Rc::ptr_eq(&preview_fonts[0], &preview_fonts[1]));
        assert!(Rc::ptr_eq(&fonts[0], &fonts[1]));
        let chars = |text: &str| text.chars().map(u32::from).collect::<std::collections::BTreeSet<_>>();
        assert_eq!(deps["Low"], chars("AB京("));
        assert_eq!(deps["High"], chars("東(︵"));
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
        let labels = GlyphScan::new(&style.layers[0], &ctx).collect(&tf, None, &mut deps).unwrap();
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
            reserved: false,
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

    #[test]
    fn pack_i16_x32_matches_js_round_on_edges_and_halfways() {
        for v in [
            0.0,
            -0.0,
            0.5 / 32.0,
            -0.5 / 32.0,
            1.5 / 32.0,
            -1.5 / 32.0,
            12.345,
            -12.345,
            1023.984375,
            -1024.0,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            assert_eq!(bucket::pack_i16_x32(v), to_i16(js_round(v * 32.0)), "v={v}");
        }
    }

    #[test]
    fn single_token_plain_text_matches_token_resolution_and_transforms() {
        use serde_json::json;
        let tile = RenderTile { overscaled_z: 14, wrap: 0, canonical: TileId { z: 14, x: 0, y: 0 } };
        let transform = Transform::new([0., 0.], 14., 0., 512., 512., 1.);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let feat = |props: Vec<(&str, Value)>| crate::mvt::Feature {
            id: None,
            ty: GeomType::Point,
            properties: Properties::Object(Arc::new(props.into_iter().map(|(k, v)| (k.into(), v)).collect())),
            geometry: crate::mvt::Geometry::Point([2048, 2048]),
        };
        let layer_mvt = crate::mvt::Layer {
            name: "p".into(),
            extent: 4096,
            features: vec![
                feat(vec![("name", Value::String("Berlin".into()))]),
                feat(vec![]),
                feat(vec![("name", Value::Null)]),
                feat(vec![("name", Value::Number(42.0))]),
            ],
        };
        let mask = crate::render::raster::Mask::empty();
        let tf = TileFeatures { tile, layer: &layer_mvt, mask: &mask, buckets: None };
        for (field, xform, expected) in [
            ("{name}", "none", ["Berlin", "", "null", "42"]),
            ("{name}", "uppercase", ["BERLIN", "", "NULL", "42"]),
            ("{{name}}", "none", ["{Berlin}", "{}", "{null}", "{42}"]),
            ("{name}-{name}", "lowercase", ["berlin-berlin", "-", "null-null", "42-42"]),
        ] {
            let doc = crate::style::Style::parse(json!({
                "version": 8, "sources": {"s": {"type": "vector"}},
                "layers": [{"id": "l", "type": "symbol", "source": "s", "source-layer": "p", "layout": {
                    "text-field": field, "text-font": ["Test"], "text-transform": xform
                }}]
            }));
            let style = LabelStyle::new(&doc.layers[0], &ctx, &tile);
            let labels =
                prepare_labels(&doc.layers[0], &ctx, &tf, &style, ctx.bucket_features(&doc.layers[0], &tf, None));
            let actual: Vec<&str> = labels.iter().map(|l| l.text.as_ref().unwrap().first_text()).collect();
            assert_eq!(actual, expected, "field={field} xform={xform}");
        }
    }

    #[test]
    fn direct_unique_point_layout_matches_general_shaping() {
        use serde_json::json;

        let mut glyphs = Glyphs::default();
        for (i, ch) in ('0'..='9').chain('A'..='Z').chain([' ', '-']).enumerate() {
            glyphs.insert(
                "Test",
                ch,
                super::super::glyphs::Metrics {
                    width: 8. + (i % 5) as f64,
                    height: 14.,
                    left: (i % 3) as f64 - 1.,
                    top: 12.,
                    advance: 9. + (i % 4) as f64,
                },
            );
        }
        let transform = Transform::new([0., 0.], 14., 0., 512., 512., 1.);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let tile = RenderTile { overscaled_z: 14, wrap: 0, canonical: TileId { z: 14, x: 0, y: 0 } };
        let mask = crate::render::raster::Mask::empty();

        // 540 unique labels (> 512 threshold) so `ShapingCache` flips to `direct_unique` after 128 misses.
        // Include one out-of-bounds point to exercise `tiled` vs non-`tiled`, and one multiline label to test fallback.
        let make_features = |count: usize| -> Vec<crate::mvt::Feature> {
            (0..count)
                .map(|i| {
                    let name = if i == 200 { format!("L{i}\nWRAP") } else { format!("LBL-{i:04}") };
                    let pt = if i == 150 {
                        [-64, 512]
                    } else {
                        [((i * 17) % 4000) as i32 + 16, ((i * 31) % 4000) as i32 + 16]
                    };
                    crate::mvt::Feature {
                        id: None,
                        ty: GeomType::Point,
                        properties: Properties::Object(std::sync::Arc::new(
                            [("name".into(), Value::String(name.into()))].into_iter().collect(),
                        )),
                        geometry: crate::mvt::Geometry::Point(pt),
                    }
                })
                .collect()
        };

        let cases = [
            (
                json!({"text-anchor": "center", "text-justify": "center", "text-offset": [0.5, -0.25], "text-rotate": 0.0, "text-letter-spacing": 0.0}),
                false,
            ),
            (
                json!({"text-anchor": "top-left", "text-justify": "auto", "text-radial-offset": 0.75, "text-rotate": 23.5, "text-letter-spacing": 0.15}),
                false,
            ),
            (
                json!({"text-anchor": "bottom-right", "text-justify": "right", "text-offset": [-0.4, 0.8], "text-rotate": -45.0, "text-letter-spacing": 0.0}),
                true,
            ),
        ];

        let big_layer = crate::mvt::Layer { name: "pts".into(), extent: 4096, features: make_features(540) };
        let big_tf = TileFeatures { tile, layer: &big_layer, mask: &mask, buckets: None };

        for (extra, tiled) in cases {
            let mut layout = serde_json::Map::new();
            layout.insert("text-field".into(), json!(["get", "name"]));
            layout.insert("text-font".into(), json!(["Test"]));
            layout.insert("text-size".into(), json!(12));
            for (k, v) in extra.as_object().unwrap() {
                layout.insert(k.clone(), v.clone());
            }
            let style = crate::style::Style::parse(json!({
                "version": 8,
                "sources": {"s": {"type": "vector"}},
                "layers": [{"id": "l", "type": "symbol", "source": "s", "source-layer": "pts", "layout": layout}]
            }));
            // Reset persistent shaped cache to verify unique-label probing does not pollute it.
            let mut fresh_glyphs = Glyphs::default();
            for (i, ch) in ('0'..='9').chain('A'..='Z').chain([' ', '-']).enumerate() {
                fresh_glyphs.insert(
                    "Test",
                    ch,
                    super::super::glyphs::Metrics {
                        width: 8. + (i % 5) as f64,
                        height: 14.,
                        left: (i % 3) as f64 - 1.,
                        top: 12.,
                        advance: 9. + (i % 4) as f64,
                    },
                );
            }
            let direct_bucket = Builder {
                layer: &style.layers[0],
                ctx: &ctx,
                glyphs: &fresh_glyphs,
                tiled,
                reuse_shaping: true,
                #[cfg(feature = "scene-capture")]
                retain_text: false,
            }
            .buckets()
            .build(&big_tf, None);
            assert_eq!(fresh_glyphs.shaped.stats().1, 0, "unique point layer must not pollute Glyph::shaped");

            // Compare features after the 128-miss flip (including #150 out-of-bounds and #200 multiline fallback)
            // against a small tile that stays on the general shaping path.
            let slice_features: Vec<_> = big_layer.features[145..210].to_vec();
            let small_layer = crate::mvt::Layer { name: "pts".into(), extent: 4096, features: slice_features };
            let small_tf = TileFeatures { tile, layer: &small_layer, mask: &mask, buckets: None };
            let general_bucket = Builder {
                layer: &style.layers[0],
                ctx: &ctx,
                glyphs: &glyphs,
                tiled,
                reuse_shaping: false,
                #[cfg(feature = "scene-capture")]
                retain_text: false,
            }
            .buckets()
            .build(&small_tf, None);

            // Offset in `direct_bucket.instances` corresponding to feature index 145:
            // features 0..145 are all in-bounds, so instance index starts at 145.
            let direct_slice = &direct_bucket.instances[145..145 + general_bucket.instances.len()];
            assert_eq!(direct_slice.len(), general_bucket.instances.len());
            for (d_inst, g_inst) in direct_slice.iter().zip(&general_bucket.instances) {
                assert_eq!(d_inst.anchor, g_inst.anchor);
                assert_eq!(d_inst.num_glyph_vertices, g_inst.num_glyph_vertices);
                assert_eq!(d_inst.text_box_scale, g_inst.text_box_scale);
                assert_eq!(d_inst.reserved, g_inst.reserved);
                let (Some(db), Some(gb)) = (&d_inst.text_box, &g_inst.text_box) else {
                    panic!("expected text_box");
                };
                assert_eq!(db.anchor, gb.anchor);
                assert_eq!((db.x1, db.y1, db.x2, db.y2), (gb.x1, gb.y1, gb.x2, gb.y2));
                for slot in 0..3 {
                    assert_eq!(d_inst.text[slot].is_some(), g_inst.text[slot].is_some());
                    if let (Some(di), Some(gi)) = (d_inst.text[slot], g_inst.text[slot]) {
                        let (dp, gp) = (&direct_bucket.text[di], &general_bucket.text[gi]);
                        assert_eq!(dp.anchor, gp.anchor);
                        assert_eq!(dp.line_offset, gp.line_offset);
                        assert_eq!(dp.size, gp.size);
                        let dq = direct_bucket.quads.slice(dp.quads);
                        let gq = general_bucket.quads.slice(gp.quads);
                        assert_eq!(dq.len(), gq.len());
                        for (a, b) in dq.iter().zip(gq) {
                            assert_eq!(a.corners, b.corners);
                            assert_eq!(a.glyph_offset_x, b.glyph_offset_x);
                            assert_eq!(a.section, b.section);
                        }
                    }
                }
            }
        }
    }
}
