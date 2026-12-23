//! Port of pixelmatch 8.0.0 (ISC, Mapbox), the comparator used by maplibre-gl-js render tests.
//! Defaults as used there: checkerboard blending, AA pixels excluded, no window/ignore mask.

use std::sync::LazyLock;

pub const LEVELS: [f64; 8] = [0., 0.005, 0.01, 0.02, 0.05, 0.08, 0.1, 0.1285];

#[derive(Default)]
pub struct Metrics {
    pub mismatches: usize,
    pub sum: f64,
    squares: f64,
    above: [u64; LEVELS.len()],
}

impl Metrics {
    pub fn rmse(&self, pixels: usize) -> f64 {
        (self.squares / pixels as f64).sqrt()
    }

    pub fn sample(&self, pixels: usize) -> serde_json::Value {
        serde_json::json!({
            "sum":self.sum, "squares":self.squares, "above":self.above,
            "diff":self.mismatches as f64 / pixels as f64
        })
    }
}

enum Mark {
    Similar,
    Antialiased,
    Mismatch,
}

/// Visit changed RGBA pixels in image order. HyAB includes AA and subthreshold
/// changes. Pixelmatch excludes both, using the squared test from version 8.
fn scan(
    a: &[u8],
    b: &[u8],
    width: usize,
    height: usize,
    threshold: f64,
    mut visit: impl FnMut(usize, f64, Mark),
) -> usize {
    assert_eq!(a.len(), b.len());
    assert_eq!(width.checked_mul(height).and_then(|n| n.checked_mul(4)), Some(a.len()));
    if a == b {
        return 0;
    }
    let (a, b) = (a.as_chunks::<4>().0, b.as_chunks::<4>().0);
    let mut mismatches = 0;
    for (i, (p, q)) in a.iter().zip(b).enumerate() {
        if p == q {
            continue;
        }
        let (l, u, v) = components(*p, *q, i);
        let chroma2 = u * u + v * v;
        let rest = threshold - l.abs();
        let mark = if rest >= 0.0 && chroma2 <= rest * rest {
            Mark::Similar
        } else {
            let (x, y) = (i % width, i / width);
            if antialiased(a, b, x, y, width, height) || antialiased(b, a, x, y, width, height) {
                Mark::Antialiased
            } else {
                mismatches += 1;
                Mark::Mismatch
            }
        };
        visit(i, l.abs() + chroma2.sqrt(), mark);
    }
    mismatches
}

pub fn count(a: &[u8], b: &[u8], width: usize, height: usize, threshold: f64) -> usize {
    scan(a, b, width, height, threshold, |_, _, _| {})
}

/// Count the capture's mismatches against the selected reference and how
/// many also occur in the renderer at the same coordinates. Run both AA
/// checks independently because a pixel's neighborhood can affect the mark.
pub fn count_overlap(
    actual: &[u8],
    capture: &[u8],
    reference: &[u8],
    width: usize,
    height: usize,
    threshold: f64,
) -> (usize, usize) {
    let mut marked = vec![false; reference.len() / 4];
    scan(actual, reference, width, height, threshold, |i, _, mark| {
        marked[i] = matches!(mark, Mark::Mismatch);
    });
    let mut shared = 0;
    let total = scan(capture, reference, width, height, threshold, |i, _, mark| {
        if marked[i] && matches!(mark, Mark::Mismatch) {
            shared += 1;
        }
    });
    (total, shared)
}

pub fn measure(a: &[u8], b: &[u8], width: usize, height: usize, threshold: f64) -> Metrics {
    let mut m = Metrics::default();
    m.mismatches = scan(a, b, width, height, threshold, |_, d, _| {
        m.sum += d;
        m.squares += d * d;
        for (count, level) in m.above.iter_mut().zip(LEVELS) {
            if d <= level {
                break;
            }
            *count += 1;
        }
    });
    m
}

/// Only failed comparisons need images. Preserve pixelmatch's red/yellow
/// diagnostic and show even the differences it ignores in a separate map.
pub fn diff_images(a: &[u8], b: &[u8], width: usize, height: usize, threshold: f64) -> (Vec<u8>, Vec<u8>) {
    let mut diff = vec![0; a.len()];
    let pixels = diff.as_chunks_mut::<4>().0;
    for (pixel, &[r, g, b, alpha]) in pixels.iter_mut().zip(a.as_chunks::<4>().0) {
        let luma = r as f64 * 0.29889531 + g as f64 * 0.58662247 + b as f64 * 0.11448223;
        let v = (255.0 + (luma - 255.0) * 0.1 * alpha as f64 / 255.0) as u8;
        *pixel = [v, v, v, 255];
    }
    let mut hyab = vec![0; pixels.len()];
    scan(a, b, width, height, threshold, |i, d, mark| {
        hyab[i] = (255.0 * d.sqrt()).round() as u8;
        match mark {
            Mark::Mismatch => pixels[i] = [255, 0, 0, 255],
            Mark::Antialiased => pixels[i] = [255, 255, 0, 255],
            Mark::Similar => {}
        }
    });
    (diff, hyab)
}

fn antialiased(a: &[[u8; 4]], b: &[[u8; 4]], x1: usize, y1: usize, width: usize, height: usize) -> bool {
    let (x0, y0) = (x1.saturating_sub(1), y1.saturating_sub(1));
    let (x2, y2) = ((x1 + 1).min(width - 1), (y1 + 1).min(height - 1));
    let c = a[y1 * width + x1];
    let mut zeroes = (x1 == x0 || x1 == x2 || y1 == y0 || y1 == y2) as u32;
    let (mut min, mut max) = (0.0, 0.0);
    let (mut min_xy, mut max_xy) = ((0, 0), (0, 0));
    for x in x0..=x2 {
        for y in y0..=y2 {
            if x == x1 && y == y1 {
                continue;
            }
            let delta = brightness_delta(a[y * width + x], c);
            if delta == 0.0 {
                zeroes += 1;
                if zeroes > 2 {
                    return false;
                }
            } else if delta < min {
                min = delta;
                min_xy = (x, y);
            } else if delta > max {
                max = delta;
                max_xy = (x, y);
            }
        }
    }
    if min == 0.0 || max == 0.0 {
        return false;
    }
    let many = |(x, y)| has_many_siblings(a, x, y, width, height) && has_many_siblings(b, x, y, width, height);
    many(min_xy) || many(max_xy)
}

fn has_many_siblings(img: &[[u8; 4]], x1: usize, y1: usize, width: usize, height: usize) -> bool {
    let (x0, y0) = (x1.saturating_sub(1), y1.saturating_sub(1));
    let (x2, y2) = ((x1 + 1).min(width - 1), (y1 + 1).min(height - 1));
    let val = img[y1 * width + x1];
    let mut zeroes = (x1 == x0 || x1 == x2 || y1 == y0 || y1 == y2) as u32;
    for x in x0..=x2 {
        for y in y0..=y2 {
            if x == x1 && y == y1 {
                continue;
            }
            zeroes += (val == img[y * width + x]) as u32;
            if zeroes > 2 {
                return true;
            }
        }
    }
    false
}

/// Gamma-space Rec.601 luma delta (center `c` minus neighbor `n`), alpha composited over white.
fn brightness_delta(n: [u8; 4], c: [u8; 4]) -> f64 {
    let [r1, g1, b1, a1] = c.map(f64::from);
    let [r2, g2, b2, a2] = n.map(f64::from);
    let (mut dr, mut dg, mut db, da) = (r1 - r2, g1 - g2, b1 - b2, a1 - a2);
    if dr == 0.0 && dg == 0.0 && db == 0.0 && da == 0.0 {
        return 0.0;
    }
    if a1 < 255.0 || a2 < 255.0 {
        dr = (r1 * a1 - r2 * a2 - 255.0 * da) / 255.0;
        dg = (g1 * a1 - g2 * a2 - 255.0 * da) / 255.0;
        db = (b1 * a1 - b2 * a2 - 255.0 * da) / 255.0;
        let d = dr * 0.29889531 + dg * 0.58662247 + db * 0.11448223;
        return if d == 0.0 && da != 0.0 { da / 2.0 } else { d };
    }
    dr * 0.29889531 + dg * 0.58662247 + db * 0.11448223
}

// sRGB byte -> linear, padded with a 257th entry for interpolation.
static LIN: LazyLock<[f64; 257]> = LazyLock::new(|| {
    let mut t = [0.0; 257];
    for (i, v) in t.iter_mut().enumerate().take(256) {
        let c = i as f64 / 255.0;
        *v = if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
    }
    t[256] = t[255];
    t
});

const CBRT_N: usize = 4096;
static CBRT: LazyLock<Vec<f64>> =
    LazyLock::new(|| (0..=CBRT_N + 1).map(|i| (i as f64 / CBRT_N as f64).cbrt()).collect());

fn lin_lut(x: f64) -> f64 {
    let i = x as usize;
    LIN[i] + (LIN[i + 1] - LIN[i]) * (x - i as f64)
}

fn cbrt_lut(x: f64) -> f64 {
    let t = x * CBRT_N as f64;
    let i = t as i64;
    if i < 8 {
        return x.cbrt();
    }
    let i = i as usize;
    CBRT[i] + (CBRT[i + 1] - CBRT[i]) * (t - i as f64)
}

fn lms(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    (
        cbrt_lut(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b),
        cbrt_lut(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b),
        cbrt_lut(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b),
    )
}

fn components(p: [u8; 4], q: [u8; 4], index: usize) -> (f64, f64, f64) {
    let [r1, g1, b1, a1] = p.map(f64::from);
    let [r2, g2, b2, a2] = q.map(f64::from);
    let (p1, p2) = if a1 == 255.0 && a2 == 255.0 {
        // Exact table lookups, same as upstream's opaque fast path.
        let lin = |v: f64| LIN[v as usize];
        (lms(lin(r1), lin(g1), lin(b1)), lms(lin(r2), lin(g2), lin(b2)))
    } else {
        // Blend over a per-pixel pseudo-random checkerboard (Fibonacci hash of the pixel index).
        let h = (index as u32).wrapping_mul(0x9e3779b1);
        let rb = 48.0 + 159.0 * (h >> 31) as f64;
        let gb = 48.0 + 159.0 * ((h >> 30) & 1) as f64;
        let bb = 48.0 + 159.0 * ((h >> 29) & 1) as f64;
        let bl = |c: f64, a: f64, bg: f64| lin_lut((c * a + bg * (255.0 - a)) / 255.0);
        (lms(bl(r1, a1, rb), bl(g1, a1, gb), bl(b1, a1, bb)), lms(bl(r2, a2, rb), bl(g2, a2, gb), bl(b2, a2, bb)))
    };
    let (l1, m1, s1) = p1;
    let (l2, m2, s2) = p2;
    let d_lr = lightness(l1, m1, s1) - lightness(l2, m2, s2);
    let (dl, dm, ds) = (l1 - l2, m1 - m2, s1 - s2);
    let da = 1.9779984951 * dl - 2.4285922050 * dm + 0.4505937099 * ds;
    let db = 0.0259040371 * dl + 0.7827717662 * dm - 0.8086757660 * ds;
    (d_lr, da, db)
}

/// Toe-corrected OKLab lightness from cube-rooted LMS.
fn lightness(l: f64, m: f64, s: f64) -> f64 {
    const K1: f64 = 0.206;
    const K2: f64 = 0.03;
    const K3: f64 = (1.0 + K1) / (1.0 + K2);
    let ll = 0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s;
    let x = K3 * ll - K1;
    0.5 * (x + (x * x + 4.0 * K2 * K3 * ll).sqrt())
}

#[cfg(test)]
mod tests {
    use super::*;

    // These masks are from pixelmatch 8.0.0 with its default AA and checkerboard.
    // A matching count alone would miss exchanging two pixels or shifting a crop.
    fn check_mask(a: &[u8], b: &[u8], w: usize, threshold: f64, expected: &str) {
        let h = a.len() / (w * 4);
        let (diff, _) = diff_images(a, b, w, h, threshold);
        let mask: String = diff
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| match pixel {
                [255, 0, 0, 255] => 'r',
                [255, 255, 0, 255] => 'y',
                [r, g, b, 255] if r == g && g == b => '.',
                other => panic!("unexpected diff pixel {other:?}"),
            })
            .collect();
        assert_eq!(mask, expected);
        let n = expected.matches('r').count();
        assert_eq!(count(a, b, w, h, threshold), n);
        assert_eq!(measure(a, b, w, h, threshold).mismatches, n);
    }

    #[test]
    fn checkerboard_uses_pixel_position_even_in_one_column() {
        let a = [0; 16 * 4];
        let b = [0, 0, 0, 128].repeat(16);
        check_mask(&a, &b, 1, 0.1285, ".rrrr.rrrrrrr.rr");
        let c = [255, 255, 255, 0].repeat(16);
        let d = [255, 255, 255, 128].repeat(16);
        check_mask(&c, &d, 16, 0.1285, "rrrrrrrr.rrrrrrr");
        check_mask(&c, &d, 16, 0.25, "rrr..rr..rr..rr.");
        check_mask(&a, &c, 16, 0.0, "................");
        assert_eq!(diff_images(&a, &c, 16, 1, 0.).1, [0; 16]);
    }

    #[test]
    fn edge_siblings_and_subthreshold_color_remain_visible_in_hyab() {
        let ramp = |v| [0, 0, v, 255, 255].map(|y| [y, y, y, 255]).as_flattened().to_vec();
        let (a, b) = (ramp(77), ramp(210));
        check_mask(&a, &b, 5, 0.1285, "..r..");
        let (a, b) = (a.repeat(2), b.repeat(2));
        check_mask(&a, &b, 5, 0.1285, "..y....y..");
        let m = measure(&a, &b, 5, 2, 0.1285);
        assert_eq!(m.above, [2; LEVELS.len()]);
        assert!(diff_images(&a, &b, 5, 2, 0.1285).1[2] > 0);
        let (white, tint) = ([255; 4], [250, 250, 250, 255]);
        check_mask(&white, &tint, 1, 0.1285, ".");
        assert!(measure(&white, &tint, 1, 1, 0.1285).squares > 0.);
        assert!(diff_images(&white, &tint, 1, 1, 0.1285).1[0] > 0);
    }

    #[test]
    fn one_pixel_shift_includes_aa_edges() {
        let stroke = |offset: usize| {
            let mut image = vec![255u8; 7 * 5 * 4];
            for row in image.as_chunks_mut::<28>().0 {
                for (x, v) in [160, 0, 160].into_iter().enumerate() {
                    row[(offset + x) * 4..(offset + x) * 4 + 3].fill(v);
                }
            }
            image
        };
        let a = stroke(1);
        let b = stroke(2);
        check_mask(&a, &b, 7, 0.1285, ".rrry...rrry...yrry...yrry...yrry..");
        assert_eq!(measure(&a, &a, 7, 5, 0.1285).sum, 0.0);
        let shifted = measure(&a, &b, 7, 5, 0.1285);
        assert_eq!(shifted.above[7], 20);
        assert!(shifted.squares > 0.0);
    }

    #[test]
    fn identical_and_different() {
        let (w, h) = (4, 4);
        let a = vec![255u8; w * h * 4];
        assert_eq!(count(&a, &a, w, h, 0.1), 0);
        let mut b = a.clone();
        // A solid black block (not AA: neighbors have many equal siblings) differs.
        for i in [5, 6, 9, 10] {
            b[i * 4..i * 4 + 3].fill(0);
        }
        assert_eq!(count(&a, &b, w, h, 0.1), 4);
        // Tiny change stays under threshold.
        let mut c = a.clone();
        c[0] = 250;
        assert_eq!(count(&a, &c, w, h, 0.1), 0);
    }
}
