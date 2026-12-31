//! Prototype: the icons and labels of one tile as quads for a GPU.
//!
//! Placement stays on the CPU. A quad holds only what its glyph and its place within the label give,
//! so equal labels share their quads and a label that moves sends its position alone.
use super::*;
use crate::{
    Error, HashMap,
    render::{
        dummy_tile,
        globe::{GlobeCamera, NUMBERS},
        gpu::{RampKey, placement},
    },
    sprite::StyleImage,
};
use std::hash::Hash;

/// Corners, fixed offsets, least scale, texture rectangle, and where its pixels are.
pub(crate) type QuadWords = [u32; 14];
/// Output pixels from the tile's corner or tile units on the ground of a globe, the font scale, paint index and rotation (cosine and sine).
pub(crate) type Record = [u32; 6];
/// Packed RGBA8 colors of the fill and the halo, opacity, halo width, halo blur and how much of the label has faded in.
pub(crate) type PaintWords = [u32; 6];

const GLYPH: u32 = 0;
const SDF_ICON: u32 = 1;
const ICON: u32 = 2;

/// The images and quads that all layers share. The executor holds a copy, which only grows.
#[derive(Default)]
pub(crate) struct Sheet {
    /// By address. Holding an image keeps its address from being used again.
    images: HashMap<usize, (u32, Tex)>,
    quads: HashMap<QuadWords, (u32, u64)>,
    /// Where the rows of 256 distances of a pattern of dashes are, and how many. Negative if they have no gap.
    dashes: HashMap<(Vec<u64>, bool), (u32, i32)>,
    ramps: Vec<(RampKey, u32)>,
    /// Four glyph pixels or distances in a word, or one pixel of an icon, a pattern or a gradient.
    texels: u32,
    /// Those of its first frame.
    base: u32,
    /// Differs in a sheet that replaces another.
    pub(crate) generation: u64,
    /// Quads used by the current frame.
    used: usize,
    frame: u64,
    new: SheetWrites,
}

/// What a frame adds, and where.
#[derive(Default)]
pub(crate) struct SheetWrites {
    pub(crate) quads: Vec<QuadWords>,
    pub(crate) texels: Vec<u32>,
}

impl Sheet {
    /// Sizes in words.
    pub(crate) fn sizes(&self) -> [usize; 2] {
        [self.quads.len() * QuadWords::default().len(), self.texels as usize]
    }

    /// Whether most of it is left over from other views.
    pub(crate) fn wasteful(&self) -> bool {
        self.quads.len() > 4 * self.used + 16_384 || self.texels > self.base.saturating_mul(4) + (1 << 20)
    }

    pub(crate) fn successor(&self) -> Self {
        Self { generation: self.generation + 1, ..Self::default() }
    }

    pub(crate) fn begin(&mut self) {
        self.frame += 1;
        self.used = 0;
    }

    /// Take what the executor must add at the end of what it has.
    pub(crate) fn take_new(&mut self) -> SheetWrites {
        if self.base == 0 {
            self.base = self.texels;
        }
        std::mem::take(&mut self.new)
    }

    /// Forget what a failed frame added.
    pub(crate) fn roll_back(&mut self) {
        let new = self.take_new();
        let quads = (self.quads.len() - new.quads.len()) as u32;
        self.texels -= new.texels.len() as u32;
        self.quads.retain(|_, (at, _)| *at < quads);
        let texels = self.texels;
        self.images.retain(|_, (at, _)| *at < texels);
        self.dashes.retain(|_, (at, _)| *at < texels);
        self.ramps.retain(|(_, at)| *at < texels);
        self.base = self.base.min(texels);
    }

    /// The pixels of an image with a transparent border of one pixel, which a shader replaces by the
    /// opposite edge.
    pub(crate) fn pattern(&mut self, image: &Rc<StyleImage>) -> u32 {
        self.image(&Tex::Image(Rc::clone(image)))
    }

    fn add(&mut self, words: impl IntoIterator<Item = u32>) -> u32 {
        let before = self.new.texels.len();
        self.new.texels.extend(words);
        let at = self.texels;
        self.texels += (self.new.texels.len() - before) as u32;
        at
    }

    pub(crate) fn dash(&mut self, lengths: Vec<f64>, round: bool) -> (u32, i32) {
        let key = (lengths.iter().map(|v| v.to_bits()).collect(), round);
        if let Some(found) = self.dashes.get(&key) {
            return *found;
        }
        let (bytes, full) = crate::render::dash_rows(&lengths, round);
        let rows = (bytes.len() / 256) as i32;
        let at = self.add(bytes.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b)));
        let place = (at, if full { -rows } else { rows });
        self.dashes.insert(key, place);
        place
    }

    pub(crate) fn ramp(&mut self, key: RampKey, rows: impl FnOnce() -> Vec<[u8; 4]>) -> u32 {
        if let Some((_, at)) = self.ramps.iter().find(|(old, _)| old.same(&key)) {
            return *at;
        }
        let at = self.add(rows().into_iter().map(u32::from_le_bytes));
        self.ramps.push((key, at));
        at
    }

    fn image(&mut self, tex: &Tex) -> u32 {
        let key = match tex {
            Tex::Glyph(g) => Rc::as_ptr(g) as usize,
            Tex::Image(i) => Rc::as_ptr(i) as usize,
        };
        if let Some((at, _)) = self.images.get(&key) {
            return *at;
        }
        let new = &mut self.new.texels;
        let before = new.len();
        match tex {
            Tex::Glyph(g) => {
                // A glyph without pixels still has a rectangle, which a wide halo can fill.
                let size = (g.bw + 4) * (g.bh + 4);
                let bytes = if g.bitmap.len() < size { &[][..] } else { &g.bitmap[..size] };
                new.extend(bytes.chunks(4).map(|c| {
                    let mut word = [0; 4];
                    word[..c.len()].copy_from_slice(c);
                    u32::from_le_bytes(word)
                }));
                new.resize(before + size.div_ceil(4), 0);
            }
            Tex::Image(i) => new
                .extend(i.icon().level(Filter::Linear, Filter::Linear, 0.).0.px.iter().map(|p| u32::from_le_bytes(*p))),
        }
        let at = self.texels;
        self.texels += (new.len() - before) as u32;
        self.images.insert(key, (at, tex.clone()));
        at
    }

    fn quad(&mut self, corners: [[i16; 2]; 4], tex: &Tex, patch: &IconPatch) -> u32 {
        let pack = |[a, b]: [i16; 2]| a as u16 as u32 | (b as u16 as u32) << 16;
        let (w, h, kind) = match tex {
            Tex::Glyph(g) => (g.bw + 4, g.bh + 4, GLYPH),
            Tex::Image(i) => (i.w + 2, i.h + 2, if i.sdf { SDF_ICON } else { ICON }),
        };
        let [x, y, rw, rh] = patch.rect.map(f32::to_bits);
        let words = [
            pack(corners[0]),
            pack(corners[3]),
            pack(patch.pixel_offset_tl),
            pack(patch.pixel_offset_br),
            pack(patch.min_font_scale),
            x,
            y,
            rw,
            rh,
            self.image(tex),
            w as u32 | (h as u32) << 16,
            kind,
            // The corners of a rotated glyph are rounded independently.
            pack(corners[1]),
            pack(corners[2]),
        ];
        let next = self.quads.len() as u32;
        let (at, frame) = self.quads.entry(words).or_insert_with(|| {
            self.new.quads.push(words);
            (next, 0)
        });
        self.used += usize::from(std::mem::replace(frame, self.frame) != self.frame);
        *at
    }
}

/// The icons or the text of one tile, bottom to top.
pub(crate) struct TileLabels {
    pub(crate) tile: RenderTile,
    pub(crate) is_text: bool,
    /// `[quad, index into records]`. The highest bits of the second differ if labels are sorted by a key.
    pub(crate) instances: Vec<[u32; 2]>,
    pub(crate) records: Vec<Record>,
    pub(crate) paints: Vec<PaintWords>,
    /// From CSS pixels to output pixels: `p * xy + zw`.
    pub(crate) to_screen: [f64; 4],
    /// Of labels that lie on the ground of a globe, `GlobeCamera::numbers` and the turn of the flat tile.
    pub(crate) globe: Option<([f32; NUMBERS], [f64; 2])>,
    pub(crate) gamma: f32,
    pub(crate) linear: bool,
    /// Whether each pass draws the halo and the fill.
    pub(crate) passes: Vec<[bool; 2]>,
}

/// Bits of an instance's record that say what it leaves out, and how it samples an icon.
const NO_HALO: u32 = 1 << 31;
const NO_FILL: u32 = 1 << 30;
const LINEAR: u32 = 1 << 29;
pub(crate) const RECORD: u32 = LINEAR - 1;

/// Sorted labels carry their pass flags in each instance. Tag the first pass in place
/// and only duplicate the group if overlapping text needs a separate fill pass.
fn apply_modes(instances: &mut Vec<[u32; 2]>, start: usize, modes: impl Iterator<Item = Mode>) {
    let end = instances.len();
    for (pass, mode) in modes.enumerate() {
        let from = if pass == 0 {
            start
        } else {
            let next = instances.len();
            instances.extend_from_within(start..end);
            next
        };
        let bit = |set: bool, bit: u32| if set { bit } else { 0 };
        let flags = bit(!mode.halo, NO_HALO) | bit(!mode.plain, NO_FILL) | bit(mode.filter == Filter::Linear, LINEAR);
        for [_, record] in &mut instances[from..] {
            *record = (*record & RECORD) | flags;
        }
    }
}

/// List what [`draw_symbol_layer`] draws. Where an old label fades below a new one, both only get their opacity, so
/// slightly more of what is below shows than on the CPU.
///
/// On a globe, `ctx` puts labels there, and `ground` is the camera with the flat map.
pub(crate) fn gpu_labels(
    layer: &Layer,
    ctx: &Ctx,
    ground: Option<(&GlobeCamera, &Ctx)>,
    (w, h): (usize, usize),
    buckets: &[Rc<SymbolBucket>],
    (placements, shown): (&[Vec<InstancePlacement>], Option<&crate::symbol::placement::Shown>),
    sheet: &mut Sheet,
) -> Result<Vec<TileLabels>, Error> {
    let Some(first) = buckets.first() else { return Ok(Vec::new()) };
    let res = Resolved::for_view(layer, ctx, &first.tile);
    let mut order: Vec<usize> = (0..buckets.len()).collect();
    sort_bucket_indices(&mut order, buckets, ctx.transform);
    let t = ctx.transform;
    let scale = screen_scale(t, w, h);
    let names = ctx.images.names();
    let lookup = |name: &str| names.contains(name);
    let env = ctx.eval_environment(t.zoom).with_image_lookup(&lookup);
    let mut out: Vec<TileLabels> = Vec::new();
    for is_text in [false, true] {
        if !pass_shows(layer, ctx, &first.tile, is_text) {
            continue;
        }
        let pitch = if is_text { &res.text_pitch_alignment } else { &res.icon_pitch_alignment };
        let which = shown.map_or(Which::All, |shown| Which::Listed(shown));
        let (items, sorted) = collect_pass_items(layer, ctx, 0., &res, buckets, placements, &order, is_text, which);
        #[cfg(test)]
        {
            let (all, _) = collect_pass_items(layer, ctx, 0., &res, buckets, placements, &order, is_text, Which::All);
            let which = |items: &[Item]| items.iter().map(|i| (i.bucket, i.symbol)).collect::<Vec<_>>();
            assert_eq!(which(&items), which(&all), "the list of labels that show");
        }
        if items.is_empty() {
            continue;
        }
        let pitched = pitch == "map";
        let ground = ground.filter(|_| pitched);
        let is_offset = layer.layout_properties().is_set(crate::expression::style::Layout::IconOffset);
        let rotation = if is_text { &res.text_rotation_alignment } else { &res.icon_rotation_alignment };
        // Labels of one tile can lie between those of another. On the ground each tile has its own units, so that
        // these are draws of their own.
        let across = ground.is_none() && sorted && items.iter().any(|item| item.bucket != items[0].bucket);
        let mut pass = PassPaint::new(layer, is_text, ctx, &buckets[0], &env);
        let style = PassStyle::new(layer, ctx, is_text, pitched, pass.halo_const);
        for items in items.chunk_by(|a, b| across || a.bucket == b.bucket) {
            let bucket = &buckets[items[0].bucket];
            let mut modes = style.modes(bucket).peekable();
            let first = modes.next().expect("every symbol pass draws at least the fill");
            // The CPU draws each group of equal keys on its own, halos first. Then the instances say what they show.
            let mixed = across
                || sorted && modes.peek().is_some() && items.iter().any(|item| item.sort_key != items[0].sort_key);
            let tile = if across { dummy_tile() } else { bucket.tile };
            // On a globe, the corner may be out of sight.
            let corner = if across || t.is_projected() {
                [0.; 2]
            } else {
                t.world_to_screen(ctx.tile_to_world(&bucket.tile)([0., 0.]))
            };
            let on_globe = ground.map(|(globe, flat)| {
                let (turn, to_screen) = placement(flat, &tile, [0.; 2]);
                ((globe.numbers(&tile, [0.; 2]), turn), to_screen)
            });
            let mut paints = HashMap::default();
            let mut labels = TileLabels {
                tile,
                is_text,
                instances: Vec::new(),
                records: Vec::new(),
                paints: Vec::new(),
                to_screen: on_globe.map_or([scale[0], scale[1], corner[0], corner[1]], |(_, to_screen)| to_screen),
                globe: on_globe.map(|(globe, _)| globe),
                gamma: sdf_gamma_base(ctx, is_text),
                linear: !mixed && first.filter == Filter::Linear,
                passes: if mixed {
                    vec![[true; 2]]
                } else {
                    std::iter::once(first).chain(modes).map(|m| [m.halo, m.plain]).collect()
                },
            };
            for items in Item::groups(items, mixed) {
                let bucket = &buckets[items[0].bucket];
                let start = labels.instances.len();
                for item in items {
                    if item.opacity == 0. {
                        continue;
                    }
                    let (sym, mut size) = item.symbol_and_size(bucket, is_text, t.zoom);
                    if !is_offset {
                        size *= globe_size(ctx, bucket, sym, item, pitched);
                    }
                    let font_scale = symbol_font_scale(size, is_text) as f32;
                    let per_quad = matches!(item.positions, Positions::PerQuad(_));
                    let mut section = None;
                    let mut paint = 0;
                    for placed in item.quads(bucket, sym) {
                        let q = placed.quad;
                        let position = (placed.pos, placed.angle);
                        let (at, angle) = match ground {
                            Some(_) => on_ground(ctx, bucket, item, position, rotation == "map"),
                            None => (position.0, position.1 + item.symbol_rotation),
                        };
                        if !(at[0].is_finite() && at[1].is_finite()) {
                            continue;
                        }
                        let changed = section.replace(q.section) != Some(q.section);
                        if changed {
                            let p = paint_for(&mut pass, ctx, bucket, sym, q.section as usize, is_text);
                            let pack =
                                |c: [f32; 4]| u32::from_le_bytes(c.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8));
                            let words = [
                                pack(p.fill),
                                pack(p.halo),
                                p.opacity.to_bits(),
                                p.halo_width.to_bits(),
                                p.halo_blur.to_bits(),
                                item.opacity.to_bits(),
                            ];
                            let next = paints.len() as u32;
                            paint = *paints.entry(words).or_insert(next);
                            if paint == next {
                                labels.paints.push(words);
                            }
                        }
                        if changed || per_quad {
                            let [x, y] = [0, 1].map(|k| ((at[k] - corner[k] / scale[k]) as f32).to_bits());
                            let (sin, cos) = angle.sin_cos();
                            labels.records.push([
                                x,
                                y,
                                font_scale.to_bits(),
                                paint,
                                (cos as f32).to_bits(),
                                (sin as f32).to_bits(),
                            ]);
                        }
                        let quad = sheet.quad(q.corners, &q.tex, &placed.texture_patch());
                        labels.instances.push([quad, labels.records.len() as u32 - 1]);
                    }
                }
                if mixed {
                    apply_modes(&mut labels.instances, start, style.modes(bucket));
                }
            }
            if !labels.instances.is_empty() {
                out.push(labels);
            }
        }
    }
    Ok(out)
}

/// The labels of one tile as the executor holds them.
pub(crate) struct HeldLabels {
    pub(crate) instances: Vec<[u32; 2]>,
    pub(crate) records: Vec<Record>,
    pub(crate) paints: Vec<PaintWords>,
    /// Where the paints of the labels are, in the order in which these first use them.
    paint_at: Vec<u32>,
    /// How many of each fit.
    pub(crate) capacity: [usize; 3],
}

impl HeldLabels {
    /// Arrange labels so that little of `held` changes. What it has keeps its place, and the rest
    /// takes places that nothing uses any more.
    pub(crate) fn arrange(labels: &TileLabels, held: Option<&Self>) -> Self {
        // While labels fade, all their paints change at once. Each then replaces its own last value.
        let (paints, paint_at) =
            keep_places(held.map_or(&[], |h| &h.paints), &labels.paints, held.map_or(&[], |h| &h.paint_at));
        let records: Vec<Record> = labels
            .records
            .iter()
            .copied()
            .map(|mut record| {
                record[3] = paint_at[record[3] as usize];
                record
            })
            .collect();
        let (records, record_at) = keep_places(held.map_or(&[], |h| &h.records), &records, &[]);
        let instances: Vec<_> =
            labels.instances.iter().map(|&[q, r]| [q, record_at[(r & RECORD) as usize] | r & !RECORD]).collect();
        let sizes = [instances.len(), records.len(), paints.len()];
        let room = |n: usize| n + n / 2 + 4;
        let fits = held
            .map(|h| h.capacity)
            .filter(|c| sizes.iter().zip(c).all(|(n, c)| n <= c) && records.len() <= 4 * labels.records.len() + 64);
        match fits {
            Some(capacity) => Self { instances, records, paints, paint_at, capacity },
            None if held.is_some() => Self::arrange(labels, None),
            None => Self { instances, records, paints, paint_at, capacity: sizes.map(room) },
        }
    }
}

/// Put each of `new` where `old` has it, or else where `old` has something that `new` does not, if possible at the
/// place in `wishes`.
fn keep_places<T: Copy + Eq + Hash>(old: &[T], new: &[T], wishes: &[u32]) -> (Vec<T>, Vec<u32>) {
    let mut at: HashMap<T, u32> = HashMap::default();
    for (i, v) in old.iter().enumerate() {
        at.entry(*v).or_insert(i as u32);
    }
    let mut used = vec![false; old.len()];
    for v in new {
        if let Some(&i) = at.get(v) {
            used[i as usize] = true;
        }
    }
    let mut out = old.to_vec();
    let mut next = 0;
    let places = new
        .iter()
        .enumerate()
        .map(|(k, v)| {
            // An unused place can still be listed under its old value, which `new` does not have.
            *at.entry(*v).or_insert_with(|| {
                let wish = wishes.get(k).map(|&i| i as usize).filter(|&i| !used[i]);
                let i = wish.unwrap_or_else(|| {
                    while used.get(next) == Some(&true) {
                        next += 1;
                    }
                    next
                });
                if i == out.len() {
                    out.push(*v);
                    used.push(true);
                }
                (out[i], used[i]) = (*v, true);
                i as u32
            })
        })
        .collect();
    (out, places)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorted_labels_split_only_the_current_group_and_replace_pass_flags() {
        let mut instances = vec![[9, NO_HALO], [1, 7], [2, 8]];
        let text = Mode { halo: true, plain: true, is_text: true, filter: Filter::Linear };
        apply_modes(&mut instances, 1, text.passes(true));
        assert_eq!(
            instances,
            [
                [9, NO_HALO],
                [1, 7 | LINEAR | NO_FILL],
                [2, 8 | LINEAR | NO_FILL],
                [1, 7 | LINEAR | NO_HALO],
                [2, 8 | LINEAR | NO_HALO],
            ]
        );
        let icon = Mode { halo: false, plain: true, is_text: false, filter: Filter::Nearest };
        instances.push([3, 9]);
        apply_modes(&mut instances, 5, icon.passes(false));
        assert_eq!(&instances[5..], &[[3, 9 | NO_HALO]]);
    }
}
