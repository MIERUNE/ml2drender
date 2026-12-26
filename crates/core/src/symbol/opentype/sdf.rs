//! Reference SDF at 2x. The texture has six pixels of border and a 16 px distance range.
const PAD: usize = 6;

/// Squared distances up to `radius`: columns first, then rows. Whole rows shift
/// at a time so that the inner loops vectorize.
fn edt(grid: &mut [f32], w: usize, radius: usize) {
    fn lower(out: &mut [f32], from: &[f32], d2: f32) {
        for (o, &v) in out.iter_mut().zip(from) {
            let v = v + d2;
            *o = if v < *o { v } else { *o };
        }
    }
    let mut source = grid.to_vec();
    for d in 1..=radius {
        let (d2, offset) = ((d * d) as f32, d * w);
        lower(grid, &source[offset..], d2);
        lower(&mut grid[offset..], &source, d2);
    }
    source.copy_from_slice(grid);
    for (out, from) in grid.chunks_exact_mut(w).zip(source.chunks_exact(w)) {
        for d in 1..=radius {
            let d2 = (d * d) as f32;
            lower(out, &from[d..], d2);
            lower(&mut out[d..], from, d2);
        }
    }
}

/// Squared distance to the edge by coverage, outside and inside.
fn edge_distances(linear: bool) -> &'static [(f32, f32); 256] {
    static TABLES: std::sync::LazyLock<[[(f32, f32); 256]; 2]> = std::sync::LazyLock::new(|| {
        [false, true].map(|linear| {
            std::array::from_fn(|a| {
                let c = a as f64 / 255.;
                let d = 0.5 - if linear { c } else { c.powf(1. / 2.2) };
                let inner = if a == 255 { 16. } else { d.min(0.).powi(2) };
                (d.max(0.).powi(2) as f32, inner as f32)
            })
        })
    });
    &TABLES[usize::from(linear)]
}

/// `linear` keeps coverage as the edge distance. Otherwise coverage is first raised to
/// 1/2.2, as TinySDF reads canvas alpha, which thickens strokes by 5-8%.
pub fn encode(coverage: &[u8], w: usize, h: usize, linear: bool) -> Vec<u8> {
    assert_eq!(coverage.len(), w * h);
    let (width, height) = (w + PAD * 2, h + PAD * 2);
    let mut outer = vec![144.; width * height];
    let mut inner = vec![0.; width * height];
    let distances = edge_distances(linear);
    for (i, &a) in coverage.iter().enumerate() {
        if a != 0 {
            let j = (PAD + i / w) * width + PAD + i % w;
            (outer[j], inner[j]) = distances[a as usize];
        }
    }
    edt(&mut outer, width, 12);
    edt(&mut inner, width, 4);
    outer
        .iter()
        .zip(&inner)
        .map(|(a, b)| (255. * (0.75 - (a.sqrt() - b.sqrt()) / 16.)).round_ties_even() as u8)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn point_has_a_padded_euclidean_distance_field() {
        let sdf = encode(&[255], 1, 1, false);
        assert_eq!(sdf.len(), 13 * 13);
        let center = 6 * 13 + 6;
        assert_eq!(sdf[center], 207);
        assert_eq!(sdf[center + 1], 175);
        assert_eq!(sdf[center - 13], 175);
        assert_eq!(sdf[center + 14], 169);
        assert!(encode(&[0], 1, 1, false).iter().all(|&a| a == 0));
    }

    #[test]
    fn linear_coverage_moves_partial_edges_outward() {
        // Full and empty pixels do not depend on the encoding.
        assert_eq!(encode(&[255], 1, 1, true), encode(&[255], 1, 1, false));
        // A half-covered pixel is at the edge with linear coverage, but
        // reads as 73% covered (inside the edge) with the 1/2.2 exponent.
        let center = 6 * 13 + 6;
        let linear = encode(&[128], 1, 1, true)[center];
        let gamma = encode(&[128], 1, 1, false)[center];
        assert_eq!(linear, 191);
        assert!(gamma > linear);
    }
}
