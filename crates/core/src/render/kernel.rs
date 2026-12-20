//! Native SIMD for solid lines. Dashed, patterned and gradient strokes use the general shader.
use super::raster::{self, Mask, Rgba, Target};

pub(super) struct LineParams {
    c: Rgba,
    pixel: Option<[u8; 4]>,
    outset: f32,
    inset: f32,
    blur2: f32,
}

impl LineParams {
    pub(super) fn new(c: Rgba, outset: f32, inset: f32, blur2: f32) -> Option<Self> {
        if !blur2.is_normal() || blur2 <= 0.0 || !c.iter().all(|v| (0.0..=1.0).contains(v)) {
            return None;
        }
        Some(Self { c, pixel: raster::opaque_pixel(c), outset, inset, blur2 })
    }
    /// The scalar shader of `draw_line` for this case.
    fn shade(&self, v: [f32; 2]) -> Rgba {
        let d = (v[0] * v[0] + v[1] * v[1]).sqrt() * self.outset;
        let alpha = ((d - (self.inset - self.blur2)).min(self.outset - d) / self.blur2).clamp(0.0, 1.0);
        self.c.map(|k| k * alpha)
    }
}

/// `raster::triangle` for the solid line shader with a SIMD kernel. Rows are clipped to
/// the mask on each scanline. Masks with holes, and groups of four that would run past the
/// image, take the scalar path.
pub(super) fn triangle_line(t: &mut Target, mask: Option<&Mask>, p: [[f64; 2]; 3], v: [[f32; 2]; 3], lp: &LineParams) {
    let w = t.w;
    let Some((setup, gx, gy)) = raster::triangle_setup(t.clip, p, v) else { return };
    let (p0x, p0y) = (p[0][0], p[0][1]);
    setup.runs(|y, x0, x1| {
        let dy = y as f64 + 0.5 - p0y;
        let row: [f64; 2] = std::array::from_fn(|k| v[0][k] as f64 + gy[k] * dy);
        let (x0, x1) = match mask.map(|m| m.clip_run(y, x0, x1)) {
            None => (x0, x1),
            Some(Some(r)) => (r.start, r.end),
            Some(None) => return scalar_run(t, mask, y, x0..x1, row, gx, p0x, lp),
        };
        if x0 >= x1 {
            return;
        }
        let n = x1 - x0;
        // A single pixel can use the RGBA lanes of blend_pixel directly.
        if n == 1 {
            return scalar_run(t, None, y, x0..x1, row, gx, p0x, lp);
        }
        // Even masked lanes load and store four pixels. Use the scalar tail
        // at the end of the buffer and avoid reading absent occlusion data.
        let i = y * w + x0;
        let available = if t.cull { t.px.len().min(t.occ.len()) } else { t.px.len() };
        let n4 = n.min(available.saturating_sub(i) & !3);
        if n4 > 0 {
            portable::run(t, i, n4, x0, row, gx, p0x, lp);
        }
        scalar_run(t, None, y, x0 + n4..x1, row, gx, p0x, lp);
    });
}

/// `triangle_line` for two triangles `a` (with corner `q[0]`) and `b` (with `q[2]`) that share
/// their edge `q[1]`–`q[3]` and make up the strictly convex quad `q`: the quad's rows are walked once, and each pixel takes the
/// varyings of the triangle that `triangle_line` would draw it with.
pub(super) fn quad_line(
    t: &mut Target,
    mask: Option<&Mask>,
    q: [[f64; 2]; 4],
    a: ([[f64; 2]; 3], [[f32; 2]; 3]),
    b: ([[f64; 2]; 3], [[f32; 2]; 3]),
    lp: &LineParams,
) {
    let w = t.w;
    let Some(quad) = raster::QuadSetup::new(t.clip, q, a, b) else { return };
    quad.setup.runs(|y, x0, x1| {
        let (x0, x1, masked) = match mask.map(|m| m.clip_run(y, x0, x1)) {
            None => (x0, x1, false),
            Some(Some(r)) => (r.start, r.end, false),
            Some(None) => (x0, x1, true),
        };
        if x0 >= x1 {
            return;
        }
        let (cut, l, r) = quad.row(y, x0, x1);
        if masked {
            scalar_run(t, mask, y, x0..cut, l.row, l.gx, l.p0x, lp);
            return scalar_run(t, mask, y, cut..x1, r.row, r.gx, r.p0x, lp);
        }
        let n = x1 - x0;
        if n == 1 {
            let s = if x0 < cut { l } else { r };
            return scalar_run(t, None, y, x0..x1, s.row, s.gx, s.p0x, lp);
        }
        let i = y * w + x0;
        let available = if t.cull { t.px.len().min(t.occ.len()) } else { t.px.len() };
        let n4 = n.min(available.saturating_sub(i) & !3);
        if n4 > 0 {
            portable::run2(t, i, n4, x0, cut, l, r, lp);
        }
        let tail = x0 + n4;
        scalar_run(t, None, y, tail..cut.max(tail), l.row, l.gx, l.p0x, lp);
        scalar_run(t, None, y, cut.max(tail)..x1, r.row, r.gx, r.p0x, lp);
    });
}

type Plane = raster::RowPlane<2>;

#[allow(clippy::too_many_arguments)]
fn scalar_run(
    t: &mut Target,
    mask: Option<&Mask>,
    y: usize,
    xs: std::ops::Range<usize>,
    row: [f64; 2],
    gx: [f64; 2],
    p0x: f64,
    lp: &LineParams,
) {
    for x in xs {
        if mask.is_some_and(|m| !m.get(x, y)) || !t.visible(y * t.w + x) {
            continue;
        }
        let dx = x as f64 + 0.5 - p0x;
        let vary: [f32; 2] = std::array::from_fn(|k| (row[k] + gx[k] * dx) as f32);
        t.blend(y * t.w + x, lp.shade(vary));
    }
}

#[path = "line_span.rs"]
mod portable;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quads_match_their_two_triangles() {
        let mut seed = 0x9e3779b97f4a7c15u64;
        let mut rand = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        let lp = LineParams::new([0.2, 0.4, 0.1, 0.7], 2.5, 0.3, 0.8).unwrap();
        let mut quads = 0;
        for case in 0..4000 {
            let (w, h) = (23, 17);
            // A line segment from a to b with miter-like ends of different widths and slants.
            let scale = if case % 3 == 0 { 3.0 } else { 30.0 };
            let a = [rand() * w as f64, rand() * h as f64];
            let b = [a[0] + (rand() - 0.5) * scale, a[1] + (rand() - 0.5) * scale];
            let mut n = |s: f64| [(rand() - 0.5) * s, (rand() - 0.5) * s];
            let (na, nb) = (n(6.0), n(6.0));
            // Parallelograms (straight segments) take `QuadSetup`'s single plane.
            let nb = if case % 4 == 1 { na } else { nb };
            let p = [
                [a[0] + na[0], a[1] + na[1]],
                [a[0] - na[0], a[1] - na[1]],
                [b[0] + nb[0], b[1] + nb[1]],
                [b[0] - nb[0], b[1] - nb[1]],
            ];
            let v = [[0.0, 1.0], [0.0, -1.0], [(case % 5 == 0) as u8 as f32, 1.0], [0.0, -1.0]];
            // The strip's triangles [1, 2, 0] and [1, 3, 2] (down, new, up as in `draw_line`).
            let (ta, tb) = ([1, 2, 0], [1, 3, 2]);
            let Some(q) = super::super::line::convex_quad(ta, tb, &p) else { continue };
            quads += 1;
            for cull in [false, true] {
                let make = || {
                    let mut t = Target::new(w, h);
                    t.cull = cull;
                    t.layer = 2;
                    if cull {
                        t.occ = (0..t.px.len()).map(|i| (i % 5) as u16).collect();
                    }
                    t.px.fill([12, 72, 128, 235]);
                    t
                };
                let (mut expected, mut actual) = (make(), make());
                let tri = |t: [usize; 3]| (t.map(|i| p[i]), t.map(|i| v[i]));
                for t in [ta, tb] {
                    let (tp, tv) = tri(t);
                    triangle_line(&mut expected, None, tp, tv, &lp);
                }
                quad_line(&mut actual, None, q, tri(ta), tri(tb), &lp);
                assert_eq!(actual.px, expected.px, "case {case}, cull={cull}, p={p:?}");
            }
        }
        assert!(quads > 1000, "{quads}");
    }

    #[test]
    fn solid_spans_match_scalar_with_occlusion_and_tails() {
        for w in 1..=19 {
            for cull in [false, true] {
                for c in [[0.3, 0.1, 0.5, 0.6], [0.0, 0.5, 1.0, 1.0], [0.0; 4]] {
                    let lp = LineParams::new(c, 2.5, 0.0, 1.0).unwrap();
                    let make = || {
                        let mut t = Target::new(w, 3);
                        t.cull = cull;
                        t.layer = 2;
                        if cull {
                            t.occ = (0..t.px.len()).map(|i| (i % 4) as u16).collect();
                        }
                        t.px.fill([12, 72, 128, 235]);
                        t
                    };
                    let (mut expected, mut actual) = (make(), make());
                    let p = [[-1., -1.], [w as f64 * 3. + 3., -1.], [-1., 7.]];
                    let v = [[-1.5, -0.6], [3.1, 0.25], [0.0, 0.9]];
                    raster::triangle(&mut expected, None, p, v, &mut |v| Some(lp.shade(*v)));
                    triangle_line(&mut actual, None, p, v, &lp);
                    assert_eq!(actual.px, expected.px, "w={w}, cull={cull}, c={c:?}");
                }
            }
        }
    }
}
