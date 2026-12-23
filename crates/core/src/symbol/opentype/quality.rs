//! Measurement: how close SDF text gets to exact vector coverage at each size.
//! See the [text edge measurements][edges].
//!
//! [edges]: https://github.com/MIERUNE/ml-style-vm/blob/e0bc28d6b3b167bd502457133d285201385f6e69/docs/render/measurements/text-quality.md
//!
//! Run with `cargo test --release -p ml2drender --features font-faces glyph_quality -- --ignored --nocapture`.
use swash::scale::ScaleContext;
use swash::zeno::Vector;

fn edt(grid: &mut [f64], w: usize, h: usize, radius: usize) {
    let pass = |data: &mut [f64], count: usize, len: usize, start: usize, stride: usize| {
        let mut line = vec![0.; len];
        for i in 0..count {
            let base = i * start;
            for (j, d) in line.iter_mut().enumerate() {
                *d = data[base + j * stride];
            }
            for x in 0..len {
                let mut best = line[x];
                for dx in 1..=radius {
                    let d2 = (dx * dx) as f64;
                    if d2 >= best {
                        break;
                    }
                    if x >= dx {
                        best = best.min(d2 + line[x - dx]);
                    }
                    if x + dx < len {
                        best = best.min(d2 + line[x + dx]);
                    }
                }
                data[base + x * stride] = best;
            }
        }
    };
    pass(grid, w, h, 1, w);
    pass(grid, h, w, w, 1);
}

/// sdf::encode generalized to k = 1 (PBF-like 24 px) or 2 (local 48 px).
fn encode(coverage: &[f32], w: usize, h: usize, k: usize, exponent: f64) -> (Vec<f32>, usize, usize) {
    let pad = 3 * k;
    let (width, height) = (w + pad * 2, h + pad * 2);
    let outer_r = 6 * k;
    let inner_r = 2 * k;
    let mut outer = vec![(outer_r * outer_r) as f64; width * height];
    let mut inner = vec![0.; width * height];
    for (i, &a) in coverage.iter().enumerate() {
        if a <= 0. {
            continue;
        }
        let j = (pad + i / w) * width + pad + i % w;
        let d = 0.5 - f64::from(a).powf(exponent);
        outer[j] = d.max(0.).powi(2);
        inner[j] = if a >= 1. { (inner_r * inner_r) as f64 } else { d.min(0.).powi(2) };
    }
    edt(&mut outer, width, height, outer_r);
    edt(&mut inner, width, height, inner_r);
    let range = 8. * k as f64;
    let v = outer
        .into_iter()
        .zip(inner)
        .map(|(a, b)| ((255. * (0.75 - (a.sqrt() - b.sqrt()) / range)).round().clamp(0., 255.) / 255.) as f32)
        .collect();
    (v, width, height)
}

/// Coverage of glyph `id` at `size` px, drawn into a square canvas of `side`
/// pixels whose pen origin is at `(ox, oy)` (y down).
fn coverage(
    font: swash::FontRef,
    ctx: &mut ScaleContext,
    id: u16,
    size: f32,
    offset: Vector,
    side: usize,
    (ox, oy): (f32, f32),
) -> Vec<f32> {
    let (cw, ch) = (side, side);
    let outline = ctx.builder(font).size(size).hint(false).build().scale_outline(id).unwrap();
    let mut canvas = vec![0f32; cw * ch];
    if outline.is_empty() {
        return canvas;
    }
    let image = super::light::swash_mask(&outline, offset).unwrap();
    let (data, p) = (image.data, image.placement);
    for y in 0..p.height as i32 {
        for x in 0..p.width as i32 {
            let cx = ox as i32 + p.left + x;
            let cy = oy as i32 - p.top + y;
            if cx >= 0 && cy >= 0 && (cx as usize) < cw && (cy as usize) < ch {
                canvas[cy as usize * cw + cx as usize] = f32::from(data[(y * p.width as i32 + x) as usize]) / 255.;
            }
        }
    }
    canvas
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[derive(Clone, Copy)]
enum Shade {
    Smooth(f32),
    Linear(f32),
}

#[test]
#[ignore]
fn glyph_quality() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/render/assets/fonts");
    let fonts = [
        ("latin", "noto-sans-hebrew/files/noto-sans-hebrew-latin-400-normal.woff2", "Hamburgefonstiv0123"),
        ("deva", "noto-sans-devanagari/files/noto-sans-devanagari-devanagari-400-normal.woff2", "कखगदेवनारीत"),
    ];
    let shades = [
        ("gljs smooth .105", Shade::Smooth(0.105)),
        ("smooth .0625", Shade::Smooth(0.0625)),
        ("smooth .08", Shade::Smooth(0.08)),
        ("smooth .07", Shade::Smooth(0.07)),
        ("linear .0625", Shade::Linear(0.0625)),
    ];
    let mut ctx = ScaleContext::new();
    for (name, file, text) in fonts {
        let bytes = super::decode::sfnt(&std::fs::read(root.join(file)).unwrap(), 1 << 26).unwrap();
        let font = swash::FontRef::from_index(&bytes, 0).unwrap();
        let ids: Vec<u16> = text.chars().map(|c| font.charmap().map(c)).filter(|&g| g != 0).collect();
        println!("\n{name}: {} glyphs; RMSE ×1000 (ink bias %) vs exact coverage", ids.len());
        print!("{:>5} {:>6}", "px", "src");
        for (label, _) in shades {
            print!(" | {label:>18}");
        }
        println!();
        for size in [8f32, 10., 12., 14., 16., 20., 24., 32., 48.] {
            for (k, exponent, tag) in [(1usize, 1., "1x lin"), (2, 1. / 2.2, "2x 2.2"), (2, 1., "2x lin")] {
                let mut err = vec![0f64; shades.len()];
                let mut ink = vec![0f64; shades.len()];
                let (mut truth_ink, mut n) = (0f64, 0usize);
                for &id in &ids {
                    // Source raster at 24k px with origin at (0, 0) in its own canvas.
                    let src = 24. * k as f32;
                    let m = 2 * src as usize;
                    let (so_x, so_y) = (src * 0.5, src * 1.5);
                    let cov = coverage(font, &mut ctx, id, src, Vector::ZERO, m, (so_x, so_y));
                    let (sdf, sw, sh) = encode(&cov, m, m, k, exponent);
                    let pad = 3. * k as f32;
                    for offset in [Vector::new(0., 0.), Vector::new(0.37, 0.)] {
                        let cw = (2. * size).ceil() as usize + 2;
                        let (ox, oy) = (size * 0.5, size * 1.5);
                        let truth = coverage(font, &mut ctx, id, size, offset, cw, (ox, oy));
                        let scale = src / size;
                        let fs = size / 24.;
                        for y in 0..cw {
                            for x in 0..cw {
                                // Pixel center in glyph units at `size`, relative to the pen origin (y up).
                                let gx = x as f32 + 0.5 - ox - offset.x;
                                let gy = oy - (y as f32 + 0.5) + offset.y;
                                // Into source texels (y down) and texel-center coordinates.
                                let tx = gx * scale + so_x + pad - 0.5;
                                let ty = so_y - gy * scale + pad - 0.5;
                                let v = if tx < 0. || ty < 0. || tx >= (sw - 1) as f32 || ty >= (sh - 1) as f32 {
                                    0.
                                } else {
                                    let (x0, y0) = (tx.floor() as usize, ty.floor() as usize);
                                    let (fx, fy) = (tx.fract(), ty.fract());
                                    let at = |xx: usize, yy: usize| sdf[yy * sw + xx];
                                    let a = at(x0, y0) * (1. - fx) + at(x0 + 1, y0) * fx;
                                    let b = at(x0, y0 + 1) * (1. - fx) + at(x0 + 1, y0 + 1) * fx;
                                    a * (1. - fy) + b * fy
                                };
                                let t = truth[y * cw + x];
                                truth_ink += f64::from(t);
                                n += 1;
                                for (i, (_, s)) in shades.iter().enumerate() {
                                    let a = match *s {
                                        Shade::Smooth(g) => smoothstep(0.75 - g / fs, 0.75 + g / fs, v),
                                        Shade::Linear(g) => ((v - 0.75) / (2. * g / fs) + 0.5).clamp(0., 1.),
                                    };
                                    err[i] += f64::from(a - t).powi(2);
                                    ink[i] += f64::from(a);
                                }
                            }
                        }
                    }
                }
                print!("{size:>5} {tag:>6}");
                for i in 0..shades.len() {
                    let rmse = (err[i] / n as f64).sqrt() * 1000.;
                    let bias = (ink[i] / truth_ink - 1.) * 100.;
                    print!(" | {:>8.1} ({:>+6.1}%)", rmse, bias);
                }
                println!();
            }
        }
    }
}
