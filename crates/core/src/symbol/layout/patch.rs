//! Replaces the labels of edited features in a `SymbolBucket` without laying out the others.

use super::bucket::{QuadArena, QuadSlice};
use super::glyphs::prepare_labels;
use super::{BucketBuilder, BucketSymbol, LayoutInputs, ShapingCache, SymbolBucket, SymbolFeature};
use crate::hash::HashMap;
use crate::render::TileFeatures;
use crate::symbol::shaping::Tex;

/// What a feature asks of its whole bucket.
pub(super) const CURSIVE: u8 = 1;
const ICONS_IN_TEXT: u8 = 2;
const LINEAR_ICONS: u8 = 4;
const ICON: u8 = 8;

impl SymbolBucket {
    /// Lay out one feature with `layout`, and note what it asks of the bucket.
    pub(super) fn note_demands(&mut self, feature: &SymbolFeature, layout: impl FnOnce(&mut Self)) {
        let before = (std::mem::take(&mut self.icons_in_text), std::mem::take(&mut self.icons_need_linear));
        layout(self);
        let has_icon = feature.icon_image().is_some();
        let flag = |on: bool, bit: u8| if on { bit } else { 0 };
        self.demands.push(
            flag(self.has_cursive_text && is_cursive(feature), CURSIVE)
                | flag(self.icons_in_text, ICONS_IN_TEXT)
                | flag(self.icons_need_linear, LINEAR_ICONS)
                | flag(has_icon, ICON),
        );
        self.icons_in_text |= before.0;
        self.icons_need_linear |= before.1;
    }

    /// Exchange the labels of the feature at `fi` for the only ones of `part`. `None` if the rest of
    /// the bucket could depend on the difference.
    fn replace(&mut self, fi: usize, feature: BucketSymbol, part: Self) -> Option<()> {
        let (old, new) = (self.demands[fi], part.demands[0]);
        let key = |f: &BucketSymbol| f.sort_key().map(f64::to_bits);
        // The first icon decides how all of them are drawn.
        let first_icon = (old | new) & ICON != 0 && !self.demands[..fi].iter().any(|d| d & ICON != 0);
        if old & !new & !ICON != 0
            || (first_icon && (new & ICON == 0 || part.sdf_icons != self.sdf_icons))
            || key(&self.features[fi]) != key(&feature)
            || !part.line_vertices.is_empty()
        {
            return None;
        }
        let instances = range_of(&self.instances, fi, |s| s.feature);
        let text = range_of(&self.text, fi, |s| s.feature);
        let icon = range_of(&self.icon, fi, |s| s.feature);
        if [instances.len(), text.len(), icon.len()] != [part.instances.len(), part.text.len(), part.icon.len()] {
            return None;
        }
        for (place, symbols, new) in
            [(text.clone(), &mut self.text, part.text), (icon.clone(), &mut self.icon, part.icon)]
        {
            for (old, mut new) in symbols[place].iter_mut().zip(new) {
                let (quads, unused) = self.quads.replace(old.quads, &part.quads, new.quads);
                self.edits.unused += unused;
                new.quads = quads;
                new.feature = fi;
                *old = new;
            }
        }
        let mut moved = false;
        for (old, mut new) in self.instances[instances.clone()].iter_mut().zip(part.instances) {
            let shift = |index: &mut Option<usize>, by: usize| *index = index.map(|i| i + by);
            new.text.iter_mut().for_each(|i| shift(i, text.start));
            shift(&mut new.vertical_text, text.start);
            shift(&mut new.icon, icon.start);
            shift(&mut new.vertical_icon, icon.start);
            new.feature = fi;
            moved |= old.anchor != new.anchor;
            *old = new;
        }
        if moved {
            self.viewport_order.take();
        }
        if let Some(spots) = self.spots.get_mut() {
            spots.update(instances.start, &self.instances[instances]);
        }
        self.features[fi] = feature;
        self.demands[fi] = new;
        self.has_cursive_text |= part.has_cursive_text;
        self.icons_in_text |= part.icons_in_text;
        self.icons_need_linear |= part.icons_need_linear;
        Some(())
    }
}

impl BucketBuilder<'_> {
    /// Read the stale features again. `None` if the bucket must be built again: features joined or
    /// left it, changed how many labels they have, or replaced quads take up too much of it.
    pub(crate) fn patch(&mut self, mut bucket: SymbolBucket, tf: &TileFeatures) -> Option<SymbolBucket> {
        let builder = self.builder;
        let (layer, ctx, tile) = (builder.layer, builder.ctx, tf.tile);
        #[cfg(feature = "scene-capture")]
        if !bucket.fallback_labels.is_empty() {
            return None;
        }
        let layout = self.at_zoom(&tile);
        layout.labels.get_or_insert_with(|| super::LabelStyle::new(layer, ctx, &tile));
        layout.inputs.get_or_insert_with(|| LayoutInputs::new(layer, ctx, &tile));
        let (Some(style), Some(inputs)) = (&layout.labels, &layout.inputs) else { unreachable!() };
        let res = &layout.resolved;
        for index in bucket.edits.take_stale() {
            let position = if res.sort_by_key {
                bucket.features.iter().position(|s| s.f.index == index)
            } else {
                bucket.features.binary_search_by_key(&index, |s| s.f.index).ok()
            };
            let selected = ctx.prepare_bucket_feature(layer, tf, index).into_iter().collect();
            let labels = prepare_labels(layer, ctx, tf, style, selected);
            let mut part = layout.bucket(tile);
            let mut features = builder.populate(&mut part, tf, res, &layout.icons, labels);
            let (fi, feature) = match (position, features.pop()) {
                (Some(fi), Some(feature)) => (fi, feature),
                (None, None) => continue,
                _ => return None,
            };
            let mut line_scratch = super::super::anchors::LineScratch::default();
            let mut sdf_icons = None;
            part.note_demands(&feature, |part| {
                builder.layout_feature(
                    part,
                    tf,
                    &feature,
                    0,
                    res,
                    inputs,
                    None,
                    &mut [const { std::mem::MaybeUninit::uninit() }; super::DIRECT_LINE_LIMIT],
                    &mut ShapingCache::new(false, false),
                    &mut HashMap::default(),
                    &mut line_scratch,
                    &mut sdf_icons,
                );
            });
            #[cfg(feature = "scene-capture")]
            if !part.fallback_labels.is_empty() {
                return None;
            }
            part.sdf_icons = sdf_icons.unwrap_or(false);
            bucket.replace(fi, BucketSymbol::from_feature(feature, builder.keeps_text()), part)?;
        }
        bucket.id = SymbolBucket::next_id();
        (!bucket.edits.is_sparse(bucket.quads.len())).then_some(bucket)
    }
}

/// Where the entries of the feature at `fi` are. All lists follow the order of the features.
fn range_of<T>(all: &[T], fi: usize, feature: impl Fn(&T) -> usize) -> std::ops::Range<usize> {
    all.partition_point(|v| feature(v) < fi)..all.partition_point(|v| feature(v) <= fi)
}

fn is_cursive(feature: &SymbolFeature) -> bool {
    let text = feature.text.as_ref();
    text.is_some_and(|t| !t.content.allows_letter_spacing())
}

impl QuadArena {
    fn len(&self) -> usize {
        self.chunks.iter().map(Vec::len).sum()
    }

    /// Where the quads `new` of `from` are, adding them unless they equal `old`. Features with the
    /// same text share quads, so the old ones stay. Also returns how many may be left unused.
    fn replace(&mut self, old: QuadSlice, from: &Self, new: QuadSlice) -> (QuadSlice, usize) {
        let (quads, patches) = (from.slice(new), from.patches(new));
        let same = |a: &super::bucket::Quad, b: &super::bucket::Quad| {
            a.corners == b.corners
                && a.glyph_offset_x.to_bits() == b.glyph_offset_x.to_bits()
                && a.section == b.section
                && match (&a.tex, &b.tex) {
                    (Tex::Glyph(a), Tex::Glyph(b)) => std::rc::Rc::ptr_eq(a, b),
                    (Tex::Image(a), Tex::Image(b)) => std::rc::Rc::ptr_eq(a, b),
                    _ => false,
                }
        };
        let kept = self.slice(old);
        if kept.len() == quads.len() && kept.iter().zip(quads).all(|(a, b)| same(a, b)) && self.patches(old) == patches
        {
            return (old, 0);
        }
        let place = self.push_from(quads.len(), |chunk, all| {
            chunk.extend_from_slice(quads);
            all.extend_from_slice(patches.unwrap_or_default());
        });
        (place, old.len())
    }
}
