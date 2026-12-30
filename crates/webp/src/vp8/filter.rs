//! In-loop deblocking of keyframes (RFC 6386 §15).
use super::Plane;

#[derive(Clone, Copy)]
pub(super) struct Filter {
    pub level: i32,
    pub inner: bool,
}

impl Filter {
    pub fn apply(self, planes: &mut [Plane; 3], x: usize, y: usize, simple: bool, sharp: i32) {
        if self.level == 0 {
            return;
        }
        let mut limit = self.level;
        if sharp > 0 {
            limit = (limit >> (1 + i32::from(sharp > 4))).clamp(1, 9 - sharp);
        }
        let hev = i32::from(self.level >= 15) + i32::from(self.level >= 40);
        for (i, plane) in planes.iter_mut().enumerate() {
            if simple && i != 0 {
                break;
            }
            let n = if i == 0 { 16 } else { 8 };
            let start = (y * plane.stride + x) * n;
            for (step, along, outer) in [(1, plane.stride, x > 0), (plane.stride, 1, y > 0)] {
                for offset in (0..n).step_by(4) {
                    let boundary = offset == 0;
                    if !(if boundary { outer } else { self.inner }) {
                        continue;
                    }
                    let threshold = self.level * 2 + limit + if boundary { 4 } else { 0 };
                    // Each edge touches four pixels on either side. Read
                    // eight independent lines at a time, in raster order.
                    for k in (0..n).step_by(8) {
                        let origin = start + offset * step + k * along - 4 * step;
                        let mut tile: Tile =
                            std::array::from_fn(|i| *plane.data[origin + i * plane.stride..].first_chunk().unwrap());
                        if step == 1 {
                            tile = transpose(tile);
                        }
                        if tile[3] == tile[4] && tile[2] == tile[5] {
                            continue;
                        }
                        smooth(&mut tile, threshold as i16, limit as i16, hev as i16, simple, boundary);
                        if step == 1 {
                            tile = transpose(tile);
                        }
                        for (i, row) in tile.iter().enumerate() {
                            plane.data[origin + i * plane.stride..][..8].copy_from_slice(row);
                        }
                    }
                }
            }
        }
    }
}

type Tile = [[u8; 8]; 8];

fn transpose(tile: Tile) -> Tile {
    // Exchange the three bits of the row index with the matching bits
    // of the column index, swapping bytes, then pairs, then half rows.
    fn swap(rows: &mut [u64; 8], d: usize, mask: u64) {
        for i in 0..8 {
            if i & d == 0 {
                let delta = ((rows[i] >> (8 * d)) ^ rows[i + d]) & mask;
                rows[i] ^= delta << (8 * d);
                rows[i + d] ^= delta;
            }
        }
    }
    let mut rows = tile.map(u64::from_le_bytes);
    swap(&mut rows, 1, 0x00ff_00ff_00ff_00ff);
    swap(&mut rows, 2, 0x0000_ffff_0000_ffff);
    swap(&mut rows, 4, 0x0000_0000_ffff_ffff);
    rows.map(u64::to_le_bytes)
}

// Keep the eight lanes separate from the tile transpose to allow SIMD
// on both axes. A zero correction leaves either filter's samples untouched.
#[inline(never)]
fn smooth(tile: &mut Tile, threshold: i16, limit: i16, hev: i16, simple: bool, boundary: bool) {
    let [p3, p2, p1, p0, q0, q1, q2, q3] = *tile;
    for i in 0..8 {
        let [p3, p2, p1, p0] = [p3[i], p2[i], p1[i], p0[i]].map(i16::from);
        let [q3, q2, q1, q0] = [q3[i], q2[i], q1[i], q0[i]].map(i16::from);
        let center = (p1 - p0).abs().max((q1 - q0).abs());
        let edge = center.max((p3 - p2).abs()).max((p2 - p1).abs()).max((q3 - q2).abs()).max((q2 - q1).abs());
        let enabled = (2 * (p0 - q0).abs() + ((p1 - q1).abs() >> 1) <= threshold) & (simple | (edge <= limit));
        let strong = simple | (center > hev);
        let outer = if strong | boundary { (p1 - q1).clamp(-128, 127) } else { 0 };
        let a = if enabled { (3 * (q0 - p0) + outer).clamp(-128, 127) } else { 0 };
        let wide = boundary & !strong;
        let b = (a + 4).min(127) >> 3;
        let p = if wide { (27 * a + 63) >> 7 } else { (a + 3).min(127) >> 3 };
        let q = if wide { p } else { b };
        let mid = if boundary { (18 * a + 63) >> 7 } else { (b + 1) >> 1 };
        let mid = if strong { 0 } else { mid };
        let far = if wide { (9 * a + 63) >> 7 } else { 0 };
        let clip = |v: i16| v.clamp(0, 255) as u8;
        tile[1][i] = clip(p2 + far);
        tile[2][i] = clip(p1 + mid);
        tile[3][i] = clip(p0 + p);
        tile[4][i] = clip(q0 - q);
        tile[5][i] = clip(q1 - mid);
        tile[6][i] = clip(q2 - far);
    }
}

#[test]
fn filter_lanes_are_independent() {
    let flat = [60, 60, 60, 60, 76, 76, 76, 76];
    let detail = [60, 60, 59, 60, 76, 77, 76, 76];
    let sharp = [0, 0, 0, 0, 255, 255, 255, 255];
    let mut lines = [flat, detail, sharp, [0; 8], [255; 8], sharp, detail, flat];
    lines[7].reverse();
    let tile = transpose(lines);
    for y in 0..8 {
        for x in 0..8 {
            assert_eq!(tile[y][x], lines[x][y]);
        }
    }
    for (simple, boundary, expected) in [
        (false, true, [60, 62, 64, 67, 69, 72, 74, 76]),
        (false, false, [60, 60, 63, 66, 70, 73, 76, 76]),
        (true, true, [60, 60, 60, 64, 72, 76, 76, 76]),
    ] {
        let mut filtered = tile;
        smooth(&mut filtered, 43, 13, 0, simple, boundary);
        let result = transpose(filtered);
        assert_eq!(result[0], expected);
        assert_eq!(result[1], [60, 60, 59, 64, 72, 77, 76, 76]);
        assert_eq!(result[2..6], lines[2..6]);
        assert_eq!(result[6], result[1]);
        // The wide filter rounds +4.5 to 4 and -4.5 to -5.
        if boundary && !simple {
            assert_eq!(result[7], [76, 74, 71, 69, 67, 65, 62, 60]);
        } else {
            let mut reversed = expected;
            reversed.reverse();
            assert_eq!(result[7], reversed);
        }
    }
}
