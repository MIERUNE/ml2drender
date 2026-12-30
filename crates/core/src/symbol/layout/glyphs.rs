//! Per-tile label preparation, icon input resolution and glyph dependency collection.

use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use crate::hash::{FxHasher, HashMap};

use super::super::arabic;
use super::super::glyphs::Dependencies;
use super::super::unicode;
use super::bucket::{Resolved, SymbolFeature};
use crate::expression::Value;
use crate::expression::style::resolve_tokens;
use crate::expression::value::Formatted;
use crate::render::{BucketFeature, Ctx, TileFeatures};
use crate::style::{Layer, PropertyValue};
use crate::tile::RenderTile;

#[derive(Clone)]
pub struct FeatureText {
    pub formatted: Arc<Formatted>,
    pub(super) font_stack: Rc<str>,
}

fn font_stack(font: &Value) -> Rc<str> {
    match font {
        Value::Array(a) if a.len() == 1 => Rc::from(a[0].as_str().unwrap_or("")),
        Value::Array(a) => a.iter().map(|v| v.as_str().unwrap_or("")).collect::<Vec<_>>().join(",").into(),
        _ => Rc::from(""),
    }
}

/// Text inputs shared by all features at one layout zoom. Feature-dependent values are resolved later.
#[derive(Default)]
pub(super) struct LabelStyle {
    pub(super) has_text: bool,
    /// `text-field`, if the same expression result for every feature (before token resolution).
    pub(super) text_field: Option<Arc<Formatted>>,
    /// The font stack, if the same for every feature.
    pub(super) font: Option<Rc<str>>,
    /// `text-transform`, if the same for every feature.
    pub(super) transform: Option<Value>,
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
    pub(super) fn new(layer: &Layer, ctx: &Ctx, tile: &RenderTile) -> Self {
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
pub(super) fn feature_text(style: &LabelStyle, f: &BucketFeature, row: &[Value]) -> Option<FeatureText> {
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
pub(super) struct FeatureIcon {
    pub(super) hash: u64,
    pub(super) image: Option<Rc<crate::sprite::StyleImage>>,
}

impl FeatureIcon {
    pub(super) fn resolve(ctx: &Ctx, name: &str) -> Option<Self> {
        if name.is_empty() {
            return None;
        }
        let mut hash = FxHasher::default();
        name.hash(&mut hash);
        Some(Self { hash: hash.finish(), image: ctx.images.get(name).cloned() })
    }

    pub(super) fn from_value(ctx: &Ctx, value: &Value) -> Option<Self> {
        match value {
            Value::ResolvedImage(i) => Self::resolve(ctx, &i.name),
            Value::String(s) => Self::resolve(ctx, s),
            _ => None,
        }
    }
}

// The VM sees a literal token template as feature-independent. Only the
// renderer expands its fields, so share the template but not the result.
pub(super) enum IconInput<'a> {
    Shared(Option<FeatureIcon>),
    Template(Arc<str>),
    Dynamic(&'a PropertyValue),
}

impl<'a> IconInput<'a> {
    pub(super) fn new(layer: &'a Layer, ctx: &Ctx, tile: &RenderTile) -> Self {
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

    pub(super) fn get(&self, ctx: &Ctx, tile: &RenderTile, f: &BucketFeature) -> Option<FeatureIcon> {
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
    pub dependencies: Dependencies,
    pub labels: HashMap<(usize, RenderTile), Vec<SymbolFeature>>,
}

/// Delay geometry, icon lookup and sorting until the bucket is built.
pub(super) fn prepare_labels(
    layer: &Layer,
    ctx: &Ctx,
    tf: &TileFeatures,
    style: &LabelStyle,
    features: Vec<BucketFeature>,
) -> Vec<SymbolFeature> {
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

/// One layer's inputs for glyph collection. Adjacent tiles often share a layout
/// zoom, but fallback tiles can change it during a single pass.
pub(crate) struct GlyphScan<'a> {
    layer: &'a Layer,
    ctx: &'a Ctx<'a>,
    zoom: Option<u8>,
    style: LabelStyle,
    check_vertical: bool,
}

impl<'a> GlyphScan<'a> {
    pub(crate) fn new(layer: &'a Layer, ctx: &'a Ctx<'a>) -> Self {
        Self { layer, ctx, zoom: None, style: LabelStyle::default(), check_vertical: false }
    }

    /// `edited` lists the only features to look at.
    pub(crate) fn collect(
        &mut self,
        tf: &TileFeatures,
        edited: Option<&[usize]>,
        out: &mut Dependencies,
    ) -> Option<Vec<SymbolFeature>> {
        if tf.layer.features.is_empty() {
            return None;
        }
        if self.zoom != Some(tf.tile.overscaled_z) {
            self.zoom = Some(tf.tile.overscaled_z);
            self.style = LabelStyle::new(self.layer, self.ctx, &tf.tile);
            self.check_vertical = self.style.has_text && self.needs_vertical_forms(&tf.tile);
        }
        if !self.style.has_text {
            return None;
        }
        let features = match edited {
            Some(edited) => edited.iter().filter_map(|&i| self.ctx.prepare_bucket_feature(self.layer, tf, i)).collect(),
            None => self.ctx.bucket_features(self.layer, tf, None),
        };
        let labels = prepare_labels(self.layer, self.ctx, tf, &self.style, features);
        collect_codepoints(&labels, self.check_vertical, out);
        Some(labels)
    }

    fn needs_vertical_forms(&self, tile: &RenderTile) -> bool {
        use crate::expression::style::Layout;
        let layout = |key: Layout| self.ctx.layout(self.layer, key, None, tile);
        if layout(Layout::SymbolPlacement).as_str() == Some("point") {
            // Point labels only need writing modes, independent of rotation and pitch.
            matches!(layout(Layout::TextWritingMode), Value::Array(a) if a.iter().any(|m| m.as_str() == Some("vertical")))
        } else {
            layout(Layout::TextKeepUpright).is_truthy() && Resolved::new(self.layer, self.ctx, tile).text_along_line()
        }
    }
}

fn collect_codepoints(labels: &[SymbolFeature], check_vertical: bool, out: &mut Dependencies) {
    // Code points by font stack: Latin-1 (0..256) in a 256-bit mask and higher code points
    // deduplicated by sort before updating the BTreeSets.
    let mut found: Vec<(&str, [u64; 4], Vec<u32>)> = Vec::new();
    for ft in labels {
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
}
