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
use crate::expression::style::resolve_tokens;
use crate::expression::value::{Formatted, FormattedSection};
use crate::expression::{PropertyRef, PropertyString, Value};
use crate::render::{BucketFeature, Ctx, TileFeatures};
use crate::style::{Layer, PropertyValue};
use crate::tile::RenderTile;

#[derive(Clone)]
pub(crate) enum TextContent {
    Plain(Arc<str>),
    Formatted(Arc<Formatted>),
}

impl TextContent {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        match self {
            Self::Plain(s) => s.is_empty(),
            Self::Formatted(f) => f.is_empty(),
        }
    }

    #[inline]
    pub(crate) fn as_plain_unformatted(&self) -> Option<&str> {
        match self {
            Self::Plain(s) => Some(s),
            Self::Formatted(f) => match f.sections.as_slice() {
                [s] if s.image.is_none() && s.scale.is_none() && s.font_stack.is_none() => Some(&s.text),
                _ => None,
            },
        }
    }

    #[inline]
    pub(crate) fn allows_letter_spacing(&self) -> bool {
        match self {
            Self::Plain(s) => unicode::allows_letter_spacing(s),
            Self::Formatted(f) => f.sections.iter().all(|s| unicode::allows_letter_spacing(&s.text)),
        }
    }

    #[inline]
    pub(crate) fn allows_vertical_writing_mode(&self) -> bool {
        match self {
            Self::Plain(s) => unicode::allows_vertical_writing_mode(s),
            Self::Formatted(f) => f.sections.iter().any(|s| unicode::allows_vertical_writing_mode(&s.text)),
        }
    }

    #[inline]
    pub(crate) fn has_inline_image(&self) -> bool {
        match self {
            Self::Plain(_) => false,
            Self::Formatted(f) => f.sections.iter().any(|s| s.image.is_some()),
        }
    }

    pub(crate) fn merged_text(&self) -> Cow<'_, str> {
        match self {
            Self::Plain(s) => Cow::Borrowed(s),
            Self::Formatted(f) => match f.sections.as_slice() {
                [only] => Cow::Borrowed(only.text.as_str()),
                many => Cow::Owned(many.iter().map(|s| s.text.as_str()).collect::<String>()),
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn first_text(&self) -> &str {
        match self {
            Self::Plain(s) => s,
            Self::Formatted(f) => f.sections.first().map_or("", |s| s.text.as_str()),
        }
    }
}

#[derive(Clone)]
pub struct FeatureText {
    pub(crate) content: TextContent,
    pub(super) font_stack: Rc<str>,
}

impl FeatureText {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.content.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn first_text(&self) -> &str {
        self.content.first_text()
    }
}

fn font_stack(font: &Value) -> Rc<str> {
    match font {
        Value::Array(a) if a.len() == 1 => Rc::from(a[0].as_str().unwrap_or("")),
        Value::Array(a) => a.iter().map(|v| v.as_str().unwrap_or("")).collect::<Vec<_>>().join(",").into(),
        _ => Rc::from(""),
    }
}

fn is_plain_section(s: &FormattedSection) -> bool {
    s.image.is_none()
        && s.scale.is_none()
        && s.font_stack.is_none()
        && s.text_color.is_none()
        && s.vertical_align.is_none()
}

/// Detect a `{key}` template matching `ml_style_vm::style::resolve_tokens`'s single-token fast path.
fn single_token_key(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'{' && bytes[bytes.len() - 1] == b'}' {
        let inner = &bytes[1..bytes.len() - 1];
        if !inner.contains(&b'{') && !inner.contains(&b'}') {
            return Some(&s[1..s.len() - 1]);
        }
    }
    None
}

pub(super) enum TextTemplate {
    Plain(Arc<str>),
    SingleToken(Arc<str>),
    DirectGet(Arc<str>),
    PlainTokens(Arc<str>),
    Formatted(Arc<Formatted>),
}

/// Text inputs shared by all features at one layout zoom. Feature-dependent values are resolved later.
pub(super) struct LabelStyle {
    pub(super) has_text: bool,
    /// `text-field`, if the same expression result for every feature (before token resolution).
    pub(super) text_field: Option<TextTemplate>,
    /// The font stack, if the same for every feature.
    pub(super) font: Option<Rc<str>>,
    /// `text-transform`, if the same for every feature.
    pub(super) transform: Option<Value>,
    /// Whether `text-field` is resolved for `{token}`s.
    text_tokens: bool,
    /// Shared empty string for zero-allocation missing-token labels.
    empty_str: Arc<str>,
    /// Shared `"null"` string for explicit null token properties.
    null_str: Arc<str>,
}

impl Default for LabelStyle {
    fn default() -> Self {
        Self {
            has_text: false,
            text_field: None,
            font: None,
            transform: None,
            text_tokens: false,
            empty_str: Arc::from(""),
            null_str: Arc::from("null"),
        }
    }
}

fn value_to_content(v: &Value, empty_str: &Arc<str>) -> TextContent {
    match v {
        Value::Formatted(t) => TextContent::Formatted(Arc::clone(t)),
        Value::String(s) => TextContent::Plain(Arc::clone(s)),
        Value::Null => TextContent::Plain(Arc::clone(empty_str)),
        v => TextContent::Plain(Arc::from(v.to_js_string())),
    }
}

fn value_to_template(v: &Value, text_tokens: bool, empty_str: &Arc<str>) -> TextTemplate {
    let classify_plain = |s: Arc<str>| {
        if !text_tokens {
            TextTemplate::Plain(s)
        } else if let Some(key) = single_token_key(&s) {
            TextTemplate::SingleToken(Arc::from(key))
        } else {
            TextTemplate::PlainTokens(s)
        }
    };
    match v {
        Value::String(s) => classify_plain(Arc::clone(s)),
        Value::Null => TextTemplate::Plain(Arc::clone(empty_str)),
        Value::Formatted(t) => match t.sections.as_slice() {
            [] => TextTemplate::Plain(Arc::clone(empty_str)),
            [only] if is_plain_section(only) => classify_plain(Arc::from(only.text.as_str())),
            _ => TextTemplate::Formatted(Arc::clone(t)),
        },
        v => classify_plain(Arc::from(v.to_js_string())),
    }
}

impl LabelStyle {
    pub(super) fn new(layer: &Layer, ctx: &Ctx, tile: &RenderTile) -> Self {
        use crate::expression::style::Layout;
        let text_prop = layer.layout(Layout::TextField);
        let text_tokens = layer.layout_properties().resolves_tokens(Layout::TextField);
        let empty_str: Arc<str> = Arc::from("");
        let names = ctx.images.names();
        let lookup = |name: &str| names.contains(name);
        let eval_ctx = ctx.eval_context(tile.overscaled_z as f64).with_image_lookup(&lookup);
        let text_field = if text_prop.is_constant() {
            let v = text_prop.evaluate(&eval_ctx);
            let empty = match &v {
                Value::String(s) => s.is_empty(),
                Value::Formatted(t) => t.is_empty(),
                Value::Null => true,
                _ => false,
            };
            if empty {
                return Self::default();
            }
            Some(value_to_template(&v, text_tokens, &empty_str))
        } else if text_prop.is_feature_constant() {
            let v = text_prop.evaluate(&eval_ctx);
            Some(value_to_template(&v, text_tokens, &empty_str))
        } else if let Some(key) = &layer.text_field_get
            && !text_tokens
            && text_prop.dependencies() == crate::expression::analysis::Dependencies::FEATURE_PROPERTIES
        {
            Some(TextTemplate::DirectGet(Arc::clone(key)))
        } else {
            None
        };
        let font_prop = layer.layout(Layout::TextFont);
        let font = font_prop.is_feature_constant().then(|| font_prop.evaluate(&eval_ctx));
        if font_prop.is_constant() && matches!(&font, Some(Value::Array(a)) if a.is_empty()) {
            return Self::default();
        }
        let transform_prop = layer.layout(Layout::TextTransform);
        let transform = transform_prop.is_feature_constant().then(|| transform_prop.evaluate(&eval_ctx));
        LabelStyle {
            has_text: true,
            text_field,
            font: font.as_ref().map(font_stack),
            transform,
            text_tokens,
            empty_str,
            null_str: Arc::from("null"),
        }
    }
}

fn transform_plain(s: Arc<str>, transform: Option<&str>) -> Arc<str> {
    if s.is_empty() {
        return s;
    }
    if s.is_ascii() {
        return match transform {
            Some("uppercase") if s.bytes().any(|b| b.is_ascii_lowercase()) => Arc::from(s.to_ascii_uppercase()),
            Some("lowercase") if s.bytes().any(|b| b.is_ascii_uppercase()) => Arc::from(s.to_ascii_lowercase()),
            _ => s,
        };
    }
    let case_transform = matches!(transform, Some("uppercase" | "lowercase"));
    let needs_arabic = unicode::has_arabic(&s);
    if !case_transform && !needs_arabic {
        return s;
    }
    let mut text = match transform {
        Some("uppercase") => s.to_uppercase(),
        Some("lowercase") => s.to_lowercase(),
        _ => s.to_string(),
    };
    if needs_arabic && let Cow::Owned(shaped) = arabic::shape(&text) {
        text = shaped;
    }
    Arc::from(text)
}

fn transform_plain_owned(mut text: String, transform: Option<&str>, empty_str: &Arc<str>) -> Arc<str> {
    if text.is_empty() {
        return Arc::clone(empty_str);
    }
    if text.is_ascii() {
        match transform {
            Some("uppercase") => text.make_ascii_uppercase(),
            Some("lowercase") => text.make_ascii_lowercase(),
            _ => {}
        }
        return Arc::from(text);
    }
    match transform {
        Some("uppercase") => text = text.to_uppercase(),
        Some("lowercase") => text = text.to_lowercase(),
        _ => {}
    }
    if unicode::has_arabic(&text)
        && let Cow::Owned(shaped) = arabic::shape(&text)
    {
        text = shaped;
    }
    Arc::from(text)
}

fn transform_formatted(
    mut text: Arc<Formatted>,
    f: &BucketFeature,
    text_tokens: bool,
    transform: Option<&str>,
) -> Arc<Formatted> {
    let case_transform = matches!(transform, Some("uppercase" | "lowercase"));
    let needs_arabic = || text.sections.iter().any(|s| unicode::has_arabic(&s.text));
    if text_tokens || case_transform || needs_arabic() {
        let formatted = Arc::make_mut(&mut text);
        if text_tokens {
            for s in &mut formatted.sections {
                s.text = resolve_tokens(&f.feature.properties, &s.text);
            }
        }
        for s in &mut formatted.sections {
            match transform {
                Some("uppercase") => s.text = s.text.to_uppercase(),
                Some("lowercase") => s.text = s.text.to_lowercase(),
                _ => {}
            }
            if unicode::has_arabic(&s.text)
                && let Cow::Owned(shaped) = arabic::shape(&s.text)
            {
                s.text = shaped;
            }
        }
    }
    text
}

/// The text of a feature (`text-field` with tokens and `text-transform`), if the layer has text.
pub(super) fn feature_text(style: &LabelStyle, f: &BucketFeature, row: &[Value]) -> Option<FeatureText> {
    if !style.has_text {
        return None;
    }
    // Only dynamic properties occupy a slot, in the order requested by prepare_labels.
    let mut values = row.iter();
    let template = style.text_field.as_ref();
    let dynamic_text = if template.is_none() { Some(values.next().expect("text-field")) } else { None };
    let font_stack = match &style.font {
        Some(stack) => Rc::clone(stack),
        None => font_stack(values.next().expect("text-font")),
    };
    let transform = style.transform.as_ref().unwrap_or_else(|| values.next().expect("text-transform"));
    let transform_str = transform.as_str();
    let content = match template {
        Some(TextTemplate::SingleToken(key)) => {
            let raw = match f.feature.properties.get(key) {
                None => Arc::clone(&style.empty_str),
                Some(PropertyRef::Null) => Arc::clone(&style.null_str),
                Some(PropertyRef::String(PropertyString::Shared(s))) => Arc::clone(s),
                Some(other) => {
                    return Some(FeatureText {
                        content: TextContent::Plain(transform_plain_owned(
                            other.to_js_string(),
                            transform_str,
                            &style.empty_str,
                        )),
                        font_stack,
                    });
                }
            };
            TextContent::Plain(transform_plain(raw, transform_str))
        }
        Some(TextTemplate::DirectGet(key)) => {
            let raw = match f.feature.properties.get(key) {
                None | Some(PropertyRef::Null) => Arc::clone(&style.empty_str),
                Some(PropertyRef::String(PropertyString::Shared(s))) => Arc::clone(s),
                Some(PropertyRef::String(PropertyString::Borrowed(s))) => Arc::from(s),
                Some(PropertyRef::Other(Value::Formatted(t))) => {
                    return Some(FeatureText {
                        content: TextContent::Formatted(transform_formatted(Arc::clone(t), f, false, transform_str)),
                        font_stack,
                    });
                }
                Some(other) => {
                    return Some(FeatureText {
                        content: TextContent::Plain(transform_plain_owned(
                            other.to_js_string(),
                            transform_str,
                            &style.empty_str,
                        )),
                        font_stack,
                    });
                }
            };
            TextContent::Plain(transform_plain(raw, transform_str))
        }
        Some(TextTemplate::PlainTokens(tpl)) => TextContent::Plain(transform_plain_owned(
            resolve_tokens(&f.feature.properties, tpl),
            transform_str,
            &style.empty_str,
        )),
        Some(TextTemplate::Plain(s)) => TextContent::Plain(transform_plain(Arc::clone(s), transform_str)),
        Some(TextTemplate::Formatted(tpl)) => {
            TextContent::Formatted(transform_formatted(Arc::clone(tpl), f, style.text_tokens, transform_str))
        }
        None => match value_to_content(dynamic_text.unwrap(), &style.empty_str) {
            TextContent::Plain(s) if style.text_tokens => TextContent::Plain(transform_plain_owned(
                resolve_tokens(&f.feature.properties, &s),
                transform_str,
                &style.empty_str,
            )),
            TextContent::Plain(s) => TextContent::Plain(transform_plain(s, transform_str)),
            TextContent::Formatted(text) => {
                TextContent::Formatted(transform_formatted(text, f, style.text_tokens, transform_str))
            }
        },
    };
    Some(FeatureText { content, font_stack })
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
    #[cfg(test)]
    pub(super) fn new(layer: &'a Layer, ctx: &Ctx, tile: &RenderTile) -> Self {
        let names = ctx.images.names();
        let lookup = |name: &str| names.contains(name);
        let eval_ctx = ctx.eval_context(tile.overscaled_z as f64).with_image_lookup(&lookup);
        Self::new_in(layer, ctx, &eval_ctx)
    }

    pub(super) fn new_in(layer: &'a Layer, ctx: &Ctx, eval_ctx: &crate::expression::EvalContext) -> Self {
        let key = crate::expression::style::Layout::IconImage;
        let prop = layer.layout(key);
        if !prop.is_feature_constant() {
            return Self::Dynamic(prop);
        }
        let value = prop.evaluate(eval_ctx);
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
    prepare_at(layer, ctx, &tf.tile, style, features)
}

fn prepare_at(
    layer: &Layer,
    ctx: &Ctx,
    tile: &RenderTile,
    style: &LabelStyle,
    features: Vec<BucketFeature>,
) -> Vec<SymbolFeature> {
    if features.is_empty() {
        return Vec::new();
    }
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
    let names = ctx.images.names();
    let lookup = |name: &str| names.contains(name);
    let env;
    let mut text_scan = if style.has_text && dynamic().next().is_some() {
        env = ctx.eval_environment(tile.overscaled_z as f64).with_image_lookup(&lookup);
        let plan = layer.text_field_plan.get_or_init(|| std::sync::Arc::new(layer.property_plan(dynamic())));
        Some(plan.scan(&env))
    } else {
        None
    };
    features
        .into_iter()
        .map(|f| {
            let row = text_scan.as_mut().map_or(&[][..], |scan| f.properties(scan, None));
            #[cfg(test)]
            for (key, value) in dynamic().zip(row) {
                assert_eq!(value.to_json(), ctx.layout(layer, key, Some(&f), tile).to_json());
            }
            let text = feature_text(style, &f, row);
            SymbolFeature::new(f, text)
        })
        .collect()
}

pub(super) fn batch_labels(
    layer: &Layer,
    ctx: &Ctx,
    batch: &crate::batch::Batch,
    tile: &RenderTile,
) -> Vec<SymbolFeature> {
    let style = LabelStyle::new(layer, ctx, tile);
    let env = ctx.eval_environment(tile.overscaled_z as f64);
    let features = batch
        .rows
        .iter()
        .enumerate()
        .filter_map(|(slot, row)| {
            if row.points().is_empty() {
                return None;
            }
            let f = row.feature();
            if layer
                .filter()
                .is_some_and(|filter| !filter.evaluate(&env.context().with_feature(&f.feature)).is_truthy())
            {
                return None;
            }
            Some(BucketFeature { index: slot, ..f.clone() })
        })
        .collect();
    prepare_at(layer, ctx, tile, &style, features)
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

    pub(crate) fn batch(
        &self,
        batch: &crate::batch::Batch,
        tile: &RenderTile,
        out: &mut Dependencies,
    ) -> Vec<SymbolFeature> {
        let labels = batch_labels(self.layer, self.ctx, batch, tile);
        collect_codepoints(&labels, self.needs_vertical_forms(tile), out);
        labels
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
        let names = self.ctx.images.names();
        let lookup = |name: &str| names.contains(name);
        let eval_ctx = self.ctx.eval_context(tile.overscaled_z as f64).with_image_lookup(&lookup);
        let layout = |key: Layout| self.layer.layout(key).evaluate(&eval_ctx);
        if layout(Layout::SymbolPlacement).as_str() == Some("point") {
            // Point labels only need writing modes, independent of rotation and pitch.
            matches!(layout(Layout::TextWritingMode), Value::Array(a) if a.iter().any(|m| m.as_str() == Some("vertical")))
        } else {
            layout(Layout::TextKeepUpright).is_truthy()
                && Resolved::eval_in(self.layer, self.ctx, &eval_ctx).text_along_line()
        }
    }
}

fn record_codepoints<'a>(
    found: &mut Vec<(&'a str, [u64; 4], Vec<u32>)>,
    last_stack: &mut Option<(*const u8, usize, usize)>,
    stack: &'a str,
    text: &str,
    ascii_only: bool,
    vertical_forms: bool,
) {
    if text.is_empty() {
        return;
    }
    let i = if let Some((ptr, len, idx)) = *last_stack
        && std::ptr::eq(ptr, stack.as_ptr())
        && len == stack.len()
    {
        idx
    } else {
        let idx = match found.iter().position(|(f, _, _)| *f == stack) {
            Some(i) => i,
            None => {
                found.push((stack, [0; 4], Vec::new()));
                found.len() - 1
            }
        };
        *last_stack = Some((stack.as_ptr(), stack.len(), idx));
        idx
    };
    let (_, ascii, extra) = &mut found[i];
    if ascii_only && !vertical_forms {
        for &b in text.as_bytes() {
            ascii[(b >> 6) as usize] |= 1u64 << (b & 63);
        }
    } else {
        for c in text.chars() {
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

fn collect_codepoints(labels: &[SymbolFeature], check_vertical: bool, out: &mut Dependencies) {
    // Code points by font stack: Latin-1 (0..256) in a 256-bit mask and higher code points
    // deduplicated by sort before updating the BTreeSets.
    let mut found: Vec<(&str, [u64; 4], Vec<u32>)> = Vec::new();
    let mut last_stack: Option<(*const u8, usize, usize)> = None;
    for ft in labels {
        let Some(FeatureText { content, font_stack }) = &ft.text else { continue };
        match content {
            TextContent::Plain(text) => {
                if text.is_empty() {
                    continue;
                }
                let ascii_only = text.is_ascii();
                let vertical_forms = !ascii_only && check_vertical && unicode::allows_vertical_writing_mode(text);
                record_codepoints(&mut found, &mut last_stack, font_stack, text, ascii_only, vertical_forms);
            }
            TextContent::Formatted(text) => {
                // Vertical labels may swap punctuation for its vertical form.
                let vertical_forms =
                    check_vertical && text.sections.iter().any(|s| unicode::allows_vertical_writing_mode(&s.text));
                for s in text.sections.iter().filter(|s| s.image.is_none()) {
                    let stack = s.font_stack.as_deref().unwrap_or(font_stack);
                    let ascii_only = !vertical_forms && s.text.is_ascii();
                    record_codepoints(&mut found, &mut last_stack, stack, &s.text, ascii_only, vertical_forms);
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
