//! Local crossfades for non-overlapping bitmap icon layers.
//! The survey marks 8x8 blocks in the current camera. Only blocks touched by
//! both incoming and outgoing quads need per-pixel history. This lives for
//! one icon pass, so camera moves never reuse screen-space pixels.
use crate::render::raster::{Rgba, Target};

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

pub(super) struct IconFades {
    columns: usize,
    // Direction bits during the survey, then one-based block indices.
    index: Vec<u16>,
    blocks: Vec<[Fragment; 64]>,
    pub(super) survey: bool,
}

impl IconFades {
    pub(super) fn new(w: usize, h: usize) -> Self {
        let columns = w.div_ceil(8);
        Self { columns, index: vec![0; columns * h.div_ceil(8)], blocks: Vec::new(), survey: true }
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
        let mut count = 0;
        for block in &mut self.index {
            *block = if *block == 3 {
                count += 1;
                count
            } else {
                0
            };
            // Bound scratch space to 1.5 MiB plus the block index. Fall
            // back for the entire pass rather than split an icon.
            if count > 2048 {
                self.index.fill(0);
                return;
            }
        }
        self.blocks.resize(usize::from(count), [Fragment::default(); 64]);
    }

    pub(super) fn blend(&mut self, t: &mut Target, i: usize, c: Rgba, opacity: f32, outgoing: bool) {
        if c[3] == 0. {
            return;
        }
        let (x, y) = (i % t.w, i / t.w);
        let block = self.index[(y / 8) * self.columns + x / 8];
        if block == 0 {
            t.blend(i, c);
            return;
        }
        let prior = &mut self.blocks[usize::from(block) - 1][(y % 8) * 8 + x % 8];
        // The sign records direction. Unrelated fade phases, or a pixel
        // painted over since the previous fragment, keep ordinary over.
        let weight = if outgoing { -opacity } else { opacity };
        let before = t.px[i];
        if weight * prior.weight < 0. && ((weight - prior.weight).abs() - 1.).abs() < 1e-5 && before == prior.after {
            // The first weighted color is already in before. Subtract
            // only the second fragment's share of the original backdrop.
            let add = |k: usize| (before[k] as f32 + c[k] * 255. - c[3] * prior.before[k] as f32).round() as u8;
            let alpha = add(3);
            t.px[i] = [add(0).min(alpha), add(1).min(alpha), add(2).min(alpha), alpha];
            prior.weight = 0.;
        } else {
            t.blend(i, c);
            *prior = Fragment { before, after: t.px[i], weight };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overlapping() -> IconFades {
        let mut f = IconFades::new(1, 1);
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
    fn only_shared_blocks_allocate_and_large_passes_fall_back() {
        let mut f = IconFades::new(513, 513);
        let pts = [[0., 0.], [513., 0.], [0., 513.], [513., 513.]];
        f.visit(pts, [0, 0, 513, 513], false);
        f.visit(pts, [512, 512, 513, 513], true);
        f.finish_survey();
        assert_eq!(f.blocks.len(), 1);
        let mut f = IconFades::new(513, 513);
        for out in [true, false] {
            f.visit(pts, [0, 0, 513, 513], out);
        }
        f.finish_survey();
        assert!(f.blocks.is_empty());
        assert!(!f.visit(pts, [0, 0, 513, 513], true));
    }
}
