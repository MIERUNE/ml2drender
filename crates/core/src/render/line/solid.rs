//! Solid triangle strips: a SIMD kernel shades each triangle, or two at once if they make up a quad.

use super::strip::Stroke;
use super::tessellate::P;
use crate::render::raster::{self, Mask, Rgba, Target};
use std::ops::Range;

/// The corners of a triangle and what its pixels interpolate: (round, up).
type Corners = ([P; 3], [[f32; 2]; 3]);

/// Draws the solid triangles of one feature.
pub(super) struct SolidStrip<'a> {
    kernel: Kernel,
    straight: Option<Straight>,
    mask: Option<&'a Mask>,
    /// A triangle and its vertices, waiting for the next one to make up a quad with.
    pending: Option<([usize; 3], Corners)>,
}

impl<'a> SolidStrip<'a> {
    /// `None` if no kernel can draw the stroke.
    pub(super) fn new(mask: Option<&'a Mask>, c: Rgba, stroke: &Stroke) -> Option<Self> {
        let [outset, inset, blur] = [stroke.outset, stroke.inset, stroke.blur].map(|v| v as f32);
        let kernel = Kernel::new(c, outset, inset, blur)?;
        Some(Self { kernel, straight: Straight::new(c, outset, inset, blur), mask, pending: None })
    }

    /// Draw the triangle of the vertices `t`, now or with the next one.
    #[inline]
    pub(super) fn push(&mut self, target: &mut Target, t: [usize; 3], corners: Corners, screen: &[P]) {
        if let Some((before, first)) = self.pending
            && let Some(quad) = raster::convex_quad(before, t, screen)
        {
            self.pending = None;
            match &self.straight {
                // Neither end of the quad is round.
                Some(straight) if [first, corners].iter().all(|(_, sides)| sides.iter().all(|v| v[0] == 0.0)) => {
                    straight.quad(target, self.mask, quad, first, corners);
                }
                _ => self.kernel.quad(target, self.mask, quad, first, corners),
            }
            return;
        }
        self.flush(target);
        self.pending = Some((t, corners));
    }

    /// Draw the waiting triangle.
    #[inline]
    pub(super) fn flush(&mut self, target: &mut Target) {
        if let Some((_, corners)) = self.pending.take() {
            match &self.straight {
                Some(straight) if corners.1.iter().all(|v| v[0] == 0.0) => {
                    straight.triangle(target, self.mask, corners);
                }
                _ => self.kernel.triangle(target, self.mask, corners),
            }
        }
    }
}

/// The straight parts of a wide stroke without a gap. Splits each row into its soft edges and the
/// part between them, which is filled at once.
struct Straight {
    c: Rgba,
    opaque: Option<[u8; 4]>,
    blender: Option<crate::render::line_segment::Blender>,
    outset: f32,
    inv_blur: f32,
    /// How far the filled part goes to each side, relative to `outset`.
    core: f64,
}

impl Straight {
    fn new(c: Rgba, outset: f32, inset: f32, blur: f32) -> Option<Self> {
        if inset != 0.0 || !blur.is_normal() || blur <= 0.0 || outset <= blur {
            return None;
        }
        let core = ((outset - blur) / outset) as f64 - 1e-5;
        let blender = c.iter().all(|v| (0.0..=1.0).contains(v)).then(|| crate::render::line_segment::Blender::new(c));
        (core >= 0.25).then(|| Self { c, opaque: raster::opaque_pixel(c), blender, outset, inv_blur: 1.0 / blur, core })
    }

    fn triangle(&self, target: &mut Target, mask: Option<&Mask>, (p, v): Corners) {
        let Some((setup, gx, gy)) = raster::triangle_setup(target.clip, p, v.map(|c| [c[1]])) else { return };
        let (p0x, p0y, v0) = (p[0][0], p[0][1], v[0][1] as f64);
        let (gx, gy) = (gx[0], gy[0]);
        setup.runs(|y, x0, x1| {
            let dy = y as f64 + 0.5 - p0y;
            self.span(target, mask, y, x0..x1, v0 + gy * dy, gx, p0x);
        });
    }

    fn quad(&self, target: &mut Target, mask: Option<&Mask>, q: [P; 4], (ap, av): Corners, (bp, bv): Corners) {
        let Some(quad) = raster::QuadSetup::new(target.clip, q, (ap, av.map(|c| [c[1]])), (bp, bv.map(|c| [c[1]])))
        else {
            return;
        };
        quad.setup.runs(|y, x0, x1| {
            let (cut, l, r) = quad.row(y, x0, x1);
            if x0 < cut {
                self.span(target, mask, y, x0..cut, l.row[0], l.gx[0], l.p0x);
            }
            if cut < x1 {
                self.span(target, mask, y, cut..x1, r.row[0], r.gx[0], r.p0x);
            }
        });
    }

    #[expect(clippy::too_many_arguments)]
    #[inline]
    fn span(&self, target: &mut Target, mask: Option<&Mask>, y: usize, xs: Range<usize>, row: f64, gx: f64, p0x: f64) {
        let Self { c, opaque, ref blender, outset, inv_blur, core } = *self;
        let (xs, mask) = match mask.and_then(|m| m.clip_run(y, xs.start, xs.end)) {
            Some(r) => (r, None),
            None => (xs, mask),
        };
        if xs.is_empty() {
            return;
        }
        let row_base = y * target.w;
        let shade_fringe = |target: &mut Target, range: Range<usize>| {
            for x in range {
                let i = row_base + x;
                if !target.visible(i) || mask.is_some_and(|m| !m.get(x, y)) {
                    continue;
                }
                let up = (row + gx * (x as f64 + 0.5 - p0x)) as f32;
                let d = up.abs() * outset;
                let alpha = ((outset - d) * inv_blur).clamp(0.0, 1.0);
                if alpha > 0.0 {
                    if let Some(blender) = blender {
                        target.px[i] = blender.blend(target.px[i], alpha);
                    } else {
                        target.blend(i, c.map(|k| k * alpha));
                    }
                }
            }
        };
        let fill_core = |target: &mut Target, range: Range<usize>| {
            if range.is_empty() {
                return;
            }
            if let Some(m) = mask {
                if let Some(px) = opaque {
                    for x in range {
                        let i = row_base + x;
                        if target.visible(i) && m.get(x, y) {
                            target.px[i] = px;
                        }
                    }
                } else {
                    target.blend_run(Some(m), y, range, c, 1);
                }
            } else if let Some(px) = opaque {
                if !target.cull {
                    raster::fill_solid(&mut target.px[row_base + range.start..row_base + range.end], px);
                } else {
                    target.replace_run(row_base + range.start..row_base + range.end, px);
                }
            } else {
                target.blend_run(None, y, range, c, 1);
            }
        };
        if gx.abs() <= 1e-12 {
            if row.abs() <= core {
                fill_core(target, xs);
            } else {
                let d = (row as f32).abs() * outset;
                let alpha = ((outset - d) * inv_blur).clamp(0.0, 1.0);
                if alpha > 0.0 {
                    target.blend_run(mask, y, xs, c.map(|k| k * alpha), 1);
                }
            }
            return;
        }
        let t_a = (-core - row) / gx + p0x - 0.5;
        let t_b = (core - row) / gx + p0x - 0.5;
        let (lo_f, hi_f) = if t_a <= t_b { (t_a, t_b) } else { (t_b, t_a) };
        let core_x0 = (lo_f.ceil() as i64).clamp(xs.start as i64, xs.end as i64) as usize;
        let core_x1 = (hi_f.floor() as i64 + 1).clamp(core_x0 as i64, xs.end as i64) as usize;
        shade_fringe(target, xs.start..core_x0);
        fill_core(target, core_x0..core_x1);
        shade_fringe(target, core_x1..xs.end);
    }
}

/// Triangle setup already restricts every span to the target clip. Only a rectangle covering that
/// whole clip can skip the mask test of each row.
pub(super) fn solid_line_mask(mask: &Mask, clip: [usize; 4]) -> Option<&Mask> {
    (mask.rectangle_clip(clip) != Some(clip)).then_some(mask)
}

#[cfg(all(simd, not(target_arch = "wasm32")))]
mod platform {
    use super::*;
    use crate::render::kernel::{LineParams, quad_line, triangle_line};

    pub(in crate::render::line) struct Kernel(LineParams);

    impl Kernel {
        pub(super) fn new(c: Rgba, outset: f32, inset: f32, blur: f32) -> Option<Self> {
            LineParams::new(c, outset, inset, blur).map(Self)
        }

        #[inline]
        pub(super) fn triangle(&self, target: &mut Target, mask: Option<&Mask>, (tri, vary): Corners) {
            triangle_line(target, mask, tri, vary, &self.0);
        }

        #[inline]
        pub(super) fn quad(&self, target: &mut Target, mask: Option<&Mask>, q: [P; 4], a: Corners, b: Corners) {
            quad_line(target, mask, q, a, b, &self.0);
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
mod platform {
    use super::*;
    use crate::render::x4;

    pub(in crate::render::line) struct Kernel {
        line: x4::Line,
        c: Rgba,
        outset: f32,
        inset: f32,
        blur: f32,
    }

    impl Kernel {
        pub(super) fn new(c: Rgba, outset: f32, inset: f32, blur: f32) -> Option<Self> {
            Some(Self { line: x4::Line::new(c, outset, inset, blur), c, outset, inset, blur })
        }

        #[inline]
        fn shade(&self, v: &[f32; 2]) -> Option<Rgba> {
            x4::Line::shade_scalar(self.c, self.outset, self.inset, self.blur, v)
        }

        #[inline]
        pub(super) fn triangle(&self, target: &mut Target, mask: Option<&Mask>, (tri, vary): Corners) {
            x4::triangle(target, mask, tri, vary, &mut |v| self.shade(v), &mut |v, k| self.line.shade(v, k));
        }

        #[inline]
        pub(super) fn quad(&self, target: &mut Target, mask: Option<&Mask>, q: [P; 4], a: Corners, b: Corners) {
            x4::quad(target, mask, q, a, b, &mut |v| self.shade(v), &mut |v, k| self.line.shade(v, k));
        }
    }
}

#[cfg(not(simd))]
mod platform {
    use super::*;

    /// There is no kernel: the general shader draws every triangle.
    pub(in crate::render::line) enum Kernel {}

    impl Kernel {
        pub(super) fn new(_: Rgba, _: f32, _: f32, _: f32) -> Option<Self> {
            None
        }

        pub(super) fn triangle(&self, _: &mut Target, _: Option<&Mask>, _: Corners) {
            match *self {}
        }

        pub(super) fn quad(&self, _: &mut Target, _: Option<&Mask>, _: [P; 4], _: Corners, _: Corners) {
            match *self {}
        }
    }
}

use platform::Kernel;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solid_line_mask_requires_full_rectangular_coverage() {
        let mut mask = raster::Mask::from_quad(8, 8, [[1., 1.], [7., 1.], [7., 7.], [1., 7.]]);
        assert!(solid_line_mask(&mask, [1, 1, 7, 7]).is_none());
        assert!(solid_line_mask(&mask, [2, 2, 6, 6]).is_none());
        for clip in [[0, 1, 7, 7], [1, 0, 7, 7], [1, 1, 8, 7], [1, 1, 7, 8]] {
            assert!(solid_line_mask(&mask, clip).is_some());
        }
        mask.subtract(&raster::Mask::from_quad(8, 8, [[3., 3.], [5., 3.], [5., 5.], [3., 5.]]));
        assert!(!mask.get(4, 4));
        assert!(solid_line_mask(&mask, [1, 1, 7, 7]).is_some());
    }

    #[test]
    fn straight_solid_quad_matches_triangle_rasterizer() {
        let outset = 12.5f32;
        let blur2 = 1.5f32;
        let quads: &[([[f64; 2]; 4], [[f32; 2]; 4])] = &[
            // Horizontal thick line
            ([[4.0, 8.0], [58.0, 8.0], [58.0, 33.0], [4.0, 33.0]], [[0.0, -1.0], [0.0, -1.0], [0.0, 1.0], [0.0, 1.0]]),
            // Diagonal thick line
            (
                [[10.0, 4.0], [52.0, 26.0], [40.0, 48.0], [-2.0, 26.0]],
                [[0.0, -1.0], [0.0, -1.0], [0.0, 1.0], [0.0, 1.0]],
            ),
        ];
        for c in [[0.8, 0.2, 0.1, 1.0], [0.4, 0.1, 0.3, 0.5]] {
            let straight = Straight::new(c, outset, 0.0, blur2).unwrap();
            for &(q, v) in quads {
                let a = ([q[0], q[1], q[2]], [v[0], v[1], v[2]]);
                let b = ([q[0], q[2], q[3]], [v[0], v[2], v[3]]);
                let mut actual = raster::Target::cleared(64, 64, [20, 30, 40, 255]);
                let mut expected = raster::Target::cleared(64, 64, [20, 30, 40, 255]);
                straight.quad(&mut actual, None, q, a, b);
                let mut shade = |vv: &[f32; 2]| {
                    let d = (vv[0] * vv[0] + vv[1] * vv[1]).sqrt() * outset;
                    let alpha = ((d + blur2).min(outset - d) / blur2).clamp(0.0, 1.0);
                    Some(c.map(|k| k * alpha))
                };
                raster::triangle(&mut expected, None, a.0, a.1, &mut shade);
                raster::triangle(&mut expected, None, b.0, b.1, &mut shade);
                assert_eq!(actual.px, expected.px);
            }
        }
    }

    #[test]
    fn straight_solid_triangle_matches_triangle_rasterizer() {
        let outset = 12.5f32;
        let blur2 = 1.5f32;
        let tris: &[([P; 3], [[f32; 2]; 3])] = &[
            // Horizontal bevel triangle
            ([[6.0, 10.0], [54.0, 10.0], [42.0, 35.0]], [[0.0, -1.0], [0.0, -1.0], [0.0, 1.0]]),
            // Diagonal join triangle
            ([[12.0, 4.0], [50.0, 22.0], [18.0, 46.0]], [[0.0, -1.0], [0.0, 0.25], [0.0, 1.0]]),
        ];
        let mask = raster::Mask::from_quad(64, 64, [[8.0, 6.0], [56.0, 12.0], [48.0, 54.0], [4.0, 44.0]]);
        for c in [[0.8, 0.2, 0.1, 1.0], [0.4, 0.1, 0.3, 0.5]] {
            let straight = Straight::new(c, outset, 0.0, blur2).unwrap();
            for &(p, v) in tris {
                for (use_mask, cull) in [(false, false), (false, true), (true, false), (true, true)] {
                    let make = || {
                        let mut t = raster::Target::cleared(64, 64, [20, 30, 40, 255]);
                        if cull {
                            t.occ = (0..64 * 64).map(|i| (i % 3) as u8).collect();
                            t.layer = 1;
                            t.cull = true;
                        }
                        t
                    };
                    let mut actual = make();
                    let mut expected = make();
                    let m = use_mask.then_some(&mask);
                    straight.triangle(&mut actual, m, (p, v));
                    let mut shade = |vv: &[f32; 2]| {
                        let d = (vv[0] * vv[0] + vv[1] * vv[1]).sqrt() * outset;
                        let alpha = ((d + blur2).min(outset - d) / blur2).clamp(0.0, 1.0);
                        Some(c.map(|k| k * alpha))
                    };
                    raster::triangle(&mut expected, m, p, v, &mut shade);
                    assert_eq!(actual.px, expected.px, "c={c:?} mask={use_mask} cull={cull}");
                }
            }
        }
    }
}
