//! Fills between the edge of Web Mercator and a pole of a globe.

use crate::render::tilted;
use crate::reproject::Warp;

type P = [f64; 2];

/// How far in output pixels a side of a triangle may be from the meridian.
const TOLERANCE: f64 = 0.25;
/// Halvings of the way to the pole that always happen before a part without a corner in view is left out.
const LEAST_DEPTH: u32 = 3;
const MAX_DEPTH: u32 = 12;

/// It varies from the first end of the edge (0) to the second (1).
type Corner = tilted::Corner<1>;

/// Cover the area from the edge `a`-`b` in Mercator (world = 1) to the north (`side` 1) or south (-1) pole.
///
/// Each corner is on the screen, with its place along the edge. GL JS draws one triangle. Here the clip of a
/// tile follows the meridians exactly. A tilted camera shows them bent, so the triangles follow them too.
pub(super) fn triangles(warp: &Warp, edge: [P; 2], side: f64, mut emit: impl FnMut([(P, f64); 3])) {
    let ends = edge.map(|[x, y]| [x * 360.0 - 180.0, crate::tile::mercator_lat(y)]);
    let at = |k: usize, t: f64| {
        let [lng, lat] = ends[k];
        let (clip, inside) = warp.globe_clip([lng, lat + (side * 90.0 - lat) * t])?;
        Some(Corner { clip, inside, vary: [k as f64] })
    };
    let fan = Fan { warp, at, bends: warp.tilt().is_some(), arc: (90.0 - ends[0][1].abs()).to_radians() };
    if let (Some(a), Some(b), Some(pole)) = (at(0, 0.0), at(1, 0.0), at(0, 1.0)) {
        fan.part([0.0, 1.0], [[a, b], [pole, pole]], 0, &mut emit);
    }
}

struct Fan<'a, F> {
    warp: &'a Warp,
    at: F,
    /// Whether the camera is tilted, which bends the meridians on the screen.
    bends: bool,
    /// From the edge to the pole in radians.
    arc: f64,
}

impl<F: Fn(usize, f64) -> Option<Corner>> Fan<'_, F> {
    fn screen(&self, c: Corner) -> P {
        self.warp.globe_clip_to_screen(c.clip)
    }

    /// Draw the part between two parallels, whose corners are `near` and `far` from the edge.
    fn part(&self, [t0, t1]: [f64; 2], corners: [[Corner; 2]; 2], depth: u32, emit: &mut impl FnMut([(P, f64); 3])) {
        let [near, far] = corners;
        let all = [near[0], near[1], far[1], far[0]];
        let shown = all.iter().filter(|c| c.shows()).count();
        if shown == 0 && depth >= LEAST_DEPTH {
            return;
        }
        let t = (t0 + t1) / 2.0;
        let (Some(a), Some(b)) = ((self.at)(0, t), (self.at)(1, t)) else { return };
        // The same for every edge, so that neighbors share their corners and leave no gap.
        let off = if self.bends { self.warp.globe_arc_height(self.arc * (t1 - t0)) } else { 0.0 };
        if off > TOLERANCE && depth < MAX_DEPTH {
            if shown == 4 && self.misses_view(all, 10.0 * off) {
                return;
            }
            let middle = [a, b];
            self.part([t0, t], [near, middle], depth + 1, emit);
            self.part([t, t1], [middle, far], depth + 1, emit);
            return;
        }
        // At the pole both far corners are the same.
        let all = if t1 == 1.0 { &[near[0], near[1], far[0]][..] } else { &all[..] };
        tilted::clip(all, |corners| emit(corners.map(|c| (self.screen(c), c.vary[0]))));
    }

    fn misses_view(&self, corners: [Corner; 4], pad: f64) -> bool {
        let points = corners.map(|c| self.screen(c));
        let [w, h] = self.warp.output_size().map(|v| v as f64);
        [(0, w), (1, h)]
            .into_iter()
            .any(|(k, size)| points.iter().all(|p| p[k] < -pad) || points.iter().all(|p| p[k] > size + pad))
    }
}
