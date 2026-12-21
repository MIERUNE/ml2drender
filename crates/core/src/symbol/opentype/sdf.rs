//! Reference SDF at 2x. The texture has six pixels of border and a 16 px distance range.
const PAD: usize = 6;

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

pub fn encode(coverage: &[u8], w: usize, h: usize) -> Vec<u8> {
    assert_eq!(coverage.len(), w * h);
    let (width, height) = (w + PAD * 2, h + PAD * 2);
    let mut outer = vec![144.; width * height];
    let mut inner = vec![0.; width * height];
    for (i, &a) in coverage.iter().enumerate() {
        if a == 0 {
            continue;
        }
        let j = (PAD + i / w) * width + PAD + i % w;
        let d = 0.5 - (f64::from(a) / 255.).powf(1. / 2.2);
        outer[j] = d.max(0.).powi(2);
        inner[j] = if a == 255 { 16. } else { d.min(0.).powi(2) };
    }
    edt(&mut outer, width, height, 12);
    edt(&mut inner, width, height, 4);
    outer
        .into_iter()
        .zip(inner)
        .map(|(a, b)| (255. * (0.75 - (a.sqrt() - b.sqrt()) / 16.)).round_ties_even() as u8)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn point_has_a_padded_euclidean_distance_field() {
        let sdf = encode(&[255], 1, 1);
        assert_eq!(sdf.len(), 13 * 13);
        let center = 6 * 13 + 6;
        assert_eq!(sdf[center], 207);
        assert_eq!(sdf[center + 1], 175);
        assert_eq!(sdf[center - 13], 175);
        assert_eq!(sdf[center + 14], 169);
        assert!(encode(&[0], 1, 1).iter().all(|&a| a == 0));
    }
}
