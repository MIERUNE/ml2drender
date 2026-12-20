//! Local crossfades for non-overlapping symbol layers.
//! The survey marks 8x8 blocks in the current camera. Only blocks touched by
//! both incoming and outgoing quads need per-pixel history. This lives for
//! one text or icon pass, so camera moves never reuse screen-space pixels.
use crate::render::raster::{Rgba, Target};

/// Each endpoint composites its own glyphs, halos and fills over the
/// same backdrop. Blending the endpoints once avoids exposing the backdrop
/// where two opaque symbols overlap, even with separate halo and fill passes.
#[derive(Clone, Copy, Default)]
struct Endpoints {
    endpoints: [[u8; 4]; 2],
    after: [u8; 4],
    phase: f32,
}

/// Blend only complementary icon transitions within this pass. At a pixel
/// where both images are opaque, ordinary over would lose t * (1 - t)
/// coverage. Retain the background before the first fragment, so the
/// second attenuates that background instead of the first icon.
#[derive(Clone, Copy, Default)]
struct Fragment {
    before: [u8; 4],
    after: [u8; 4],
    weight: f32,
}

enum History {
    Bitmap(Vec<[Fragment; 64]>),
    Layered(Vec<[Endpoints; 64]>),
}

pub(super) struct SymbolFades {
    columns: usize,
    // Direction bits during the survey, then one-based block indices.
    index: Vec<u16>,
    history: History,
    pub(super) survey: bool,
}

impl SymbolFades {
    pub(super) fn new(w: usize, h: usize, layered: bool) -> Self {
        let columns = w.div_ceil(8);
        Self {
            columns,
            index: vec![0; columns * h.div_ceil(8)],
            history: if layered { History::Layered(Vec::new()) } else { History::Bitmap(Vec::new()) },
            survey: true,
        }
    }

    pub(super) fn layered(&self) -> bool {
        matches!(self.history, History::Layered(_))
    }

    pub(super) fn visit(&mut self, pts: [[f64; 2]; 4], clip: [usize; 4], outgoing: bool) -> bool {
        let range = |axis: usize| {
            let min = pts.iter().map(|p| p[axis]).fold(f64::INFINITY, f64::min) as usize;
            let max = pts.iter().map(|p| p[axis]).fold(f64::NEG_INFINITY, f64::max).ceil() as usize;
            min.max(clip[axis]) / 8..max.min(clip[axis + 2]).div_ceil(8)
        };
        let xs = range(0);
        for y in range(1) {
            for x in xs.clone() {
                let block = &mut self.index[y * self.columns + x];
                if self.survey {
                    *block |= if outgoing { 1 } else { 2 };
                } else if *block != 0 {
                    return true;
                }
            }
        }
        false
    }

    pub(super) fn finish_survey(&mut self) {
        self.survey = false;
        let budget = 1536 * 1024;
        let max_blocks = match &self.history {
            History::Bitmap(_) => budget / size_of::<[Fragment; 64]>(),
            History::Layered(_) => budget / size_of::<[Endpoints; 64]>(),
        };
        let mut count = 0;
        for block in &mut self.index {
            *block = if *block == 3 {
                count += 1;
                count
            } else {
                0
            };
            // Bound scratch space to 1.5 MiB plus the block index. Fall
            // back for the entire pass rather than split a symbol.
            if usize::from(count) > max_blocks {
                self.index.fill(0);
                return;
            }
        }
        match &mut self.history {
            History::Bitmap(b) => b.resize(usize::from(count), [Fragment::default(); 64]),
            History::Layered(b) => b.resize(usize::from(count), [Endpoints::default(); 64]),
        }
    }

    pub(super) fn blend(&mut self, t: &mut Target, i: usize, c: Rgba, opacity: f32, outgoing: bool) {
        if c[3] == 0. {
            return;
        }
        let (x, y) = (i % t.w, i / t.w);
        let block = self.index[(y / 8) * self.columns + x / 8];
        let offset = (y % 8) * 8 + x % 8;
        if block == 0 {
            t.blend(
                i,
                match self.history {
                    History::Bitmap(_) => c,
                    History::Layered(_) => c.map(|v| v * opacity),
                },
            );
            return;
        }
        let index = usize::from(block) - 1;
        match &mut self.history {
            History::Bitmap(b) => b[index][offset].blend(t, i, c, opacity, outgoing),
            History::Layered(b) => b[index][offset].blend(t, i, c, opacity, outgoing),
        }
    }
}

impl Fragment {
    fn blend(&mut self, t: &mut Target, i: usize, c: Rgba, opacity: f32, outgoing: bool) {
        let weight = if outgoing { -opacity } else { opacity };
        let before = t.px[i];
        if weight * self.weight < 0. && ((weight - self.weight).abs() - 1.).abs() < 1e-5 && before == self.after {
            // The first weighted color is already in before. Subtract
            // only the second fragment's share of the original backdrop.
            let add = |k: usize| (before[k] as f32 + c[k] * 255. - c[3] * self.before[k] as f32).round() as u8;
            let alpha = add(3);
            t.px[i] = [add(0).min(alpha), add(1).min(alpha), add(2).min(alpha), alpha];
            self.weight = 0.;
        } else {
            t.blend(i, c);
            *self = Fragment { before, after: t.px[i], weight };
        }
    }
}

impl Endpoints {
    fn blend(&mut self, t: &mut Target, i: usize, c: Rgba, opacity: f32, outgoing: bool) {
        let phase = if outgoing { 1. - opacity } else { opacity };
        // Different fade phases and intervening draws start a new pair.
        let dest = t.px[i];
        if self.phase == 0. || (phase - self.phase).abs() > 1e-5 || self.after != dest {
            self.endpoints = [dest; 2];
            self.phase = phase;
        }
        let endpoint = &mut self.endpoints[usize::from(!outgoing)];
        *endpoint = crate::render::raster::blend_pixel(*endpoint, c);
        let [from, to] = self.endpoints;
        self.after =
            std::array::from_fn(|k| (from[k] as f32 + (to[k] as f32 - from[k] as f32) * self.phase).round() as u8);
        t.px[i] = self.after;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separate_halo_and_fill_passes_mix_the_completed_images() {
        let mut t = Target::new(1, 1);
        let mut pixel = Endpoints::default();
        // Both halo passes precede the fills. The red halo on the old
        // label must not show through the opaque blue fill at the midpoint.
        for out in [true, false] {
            pixel.blend(&mut t, 0, [1., 0., 0., 1.], 0.5, out);
        }
        pixel.blend(&mut t, 0, [0., 0., 1., 1.], 0.5, true);
        pixel.blend(&mut t, 0, [0., 1., 0., 1.], 0.5, false);
        assert_eq!(t.px[0], [0, 128, 128, 255]);
    }

    #[test]
    fn layered_transitions_restart_on_phase_or_background_changes() {
        let mut pixel = Endpoints::default();
        let mut t = Target::new(1, 1);
        pixel.blend(&mut t, 0, [1., 0., 0., 1.], 0.5, true);
        pixel.blend(&mut t, 0, [0., 0., 1., 1.], 0.25, false);
        assert_eq!(t.px[0], [96, 0, 64, 160]);
        t.px[0] = [0, 255, 0, 255];
        pixel.blend(&mut t, 0, [1., 0., 0., 1.], 0.75, true);
        assert_eq!(t.px[0], [191, 64, 0, 255]);
    }

    fn overlapping() -> SymbolFades {
        let mut f = SymbolFades::new(1, 1, false);
        for outgoing in [true, false] {
            f.visit([[0., 0.], [1., 0.], [0., 1.], [1., 1.]], [0, 0, 1, 1], outgoing);
        }
        f.finish_survey();
        f
    }

    #[test]
    fn translucent_icons_preserve_the_backdrop_in_both_orders() {
        for outgoing_first in [true, false] {
            let mut f = overlapping();
            let mut target = Target::cleared(1, 1, [0, 128, 0, 128]);
            // Two 50% opaque icons, 25% of the way into the transition.
            for out in [outgoing_first, !outgoing_first] {
                let (color, weight) = if out { ([0.375, 0., 0., 0.375], 0.75) } else { ([0., 0., 0.125, 0.125], 0.25) };
                f.blend(&mut target, 0, color, weight, out);
            }
            assert_eq!(target.px[0], [96, 64, 32, 192]);
        }
    }

    #[test]
    fn unrelated_fades_and_intervening_writes_use_normal_over() {
        for (out, weight, intervening) in [(true, 0.5, false), (false, 0.25, false), (false, 0.5, true)] {
            let mut f = overlapping();
            let mut t = Target::new(1, 1);
            f.blend(&mut t, 0, [0.5, 0., 0., 0.5], 0.5, true);
            if intervening {
                t.px[0] = [0, 255, 0, 255];
            }
            let color = [0., 0., weight, weight];
            let expected = crate::render::raster::blend_pixel(t.px[0], color);
            f.blend(&mut t, 0, color, weight, out);
            assert_eq!(t.px[0], expected);
        }
    }

    #[test]
    fn layered_quad_spans_shared_and_unshared_blocks() {
        let mut f = SymbolFades::new(17, 17, true);
        let clip = [0, 0, 17, 17];
        let old = [[7., 7.], [17., 7.], [7., 17.], [17., 17.]];
        let new = [[8., 8.], [18., 8.], [8., 18.], [18., 18.]];
        f.visit(old, clip, true);
        f.visit(new, clip, false);
        f.finish_survey();
        assert!(f.visit(old, clip, true));
        assert!(f.visit(new, clip, false));
        assert!(matches!(&f.history, History::Layered(v) if v.len() == 4));

        let mut t = Target::new(17, 17);
        // Include the partial blocks at the right and bottom edges. The four
        // shared corners have the same offset within distinct history blocks.
        for y in [7, 8, 16] {
            for x in [7, 8, 16] {
                f.blend(&mut t, y * 17 + x, [1., 0., 0., 1.], 0.5, true);
            }
        }
        for y in [7, 8, 16] {
            for x in [7, 8, 16] {
                let i = y * 17 + x;
                if x == 7 || y == 7 {
                    assert_eq!(t.px[i], [128, 0, 0, 128]);
                } else {
                    f.blend(&mut t, i, [0., 0., 1., 1.], 0.5, false);
                    assert_eq!(t.px[i], [128, 0, 128, 255]);
                }
            }
        }
    }

    #[test]
    fn layered_history_falls_back_for_the_whole_pass_one_block_over_budget() {
        let limit = 1536 * 1024 / size_of::<[Endpoints; 64]>();
        for blocks in [limit, limit + 1] {
            let w = blocks * 8;
            let mut f = SymbolFades::new(w, 8, true);
            let pts = [[0., 0.], [w as f64, 0.], [0., 8.], [w as f64, 8.]];
            for out in [true, false] {
                f.visit(pts, [0, 0, w, 8], out);
            }
            f.finish_survey();
            let active = blocks == limit;
            let expected = if active { limit } else { 0 };
            assert!(matches!(&f.history, History::Layered(v) if v.len() == expected));
            for x in [0, w - 8] {
                assert_eq!(f.visit(pts, [x, 0, x + 8, 8], true), active);
            }
            if !active {
                assert!(f.index.iter().all(|&block| block == 0));
            }
        }
    }

    #[test]
    fn only_shared_blocks_allocate_and_large_passes_fall_back() {
        let mut f = SymbolFades::new(513, 513, false);
        let pts = [[0., 0.], [513., 0.], [0., 513.], [513., 513.]];
        f.visit(pts, [0, 0, 513, 513], false);
        f.visit(pts, [512, 512, 513, 513], true);
        f.finish_survey();
        assert!(matches!(&f.history,History::Bitmap(v) if v.len()==1));
        let mut f = SymbolFades::new(513, 513, false);
        for out in [true, false] {
            f.visit(pts, [0, 0, 513, 513], out);
        }
        f.finish_survey();
        assert!(matches!(&f.history,History::Bitmap(v) if v.is_empty()));
        assert!(!f.visit(pts, [0, 0, 513, 513], true));
    }
}
