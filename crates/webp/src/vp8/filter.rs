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
        #[cfg(all(
            feature = "simd",
            any(
                all(target_arch = "wasm32", target_feature = "simd128"),
                all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
                target_arch = "x86_64"
            )
        ))]
        {
            simd_impl::apply(self, planes, x, y, simple, limit, hev);
        }
        #[cfg(not(all(
            feature = "simd",
            any(
                all(target_arch = "wasm32", target_feature = "simd128"),
                all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
                target_arch = "x86_64"
            )
        )))]
        {
            self.apply_scalar(planes, x, y, simple, limit, hev);
        }
    }

    #[cfg(any(
        test,
        not(all(
            feature = "simd",
            any(
                all(target_arch = "wasm32", target_feature = "simd128"),
                all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
                target_arch = "x86_64"
            )
        ))
    ))]
    fn apply_scalar(self, planes: &mut [Plane; 3], x: usize, y: usize, simple: bool, limit: i32, hev: i32) {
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

#[cfg(all(
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    )
))]
mod simd_impl {
    use super::{Filter, Plane};
    use fearless_simd::{i16x8, prelude::*, u8x16, u16x8, u32x4, u64x2};

    #[inline(always)]
    fn load_pair<S: Simd>(simd: S, a: &[u8], b: &[u8]) -> u8x16<S> {
        let wa = u64::from_le_bytes(*a.first_chunk::<8>().unwrap());
        let wb = u64::from_le_bytes(*b.first_chunk::<8>().unwrap());
        u8x16::from_bytes(u64x2::from_slice(simd, &[wa, wb]).to_bytes())
    }

    // Transpose 8x8 bytes packed as 4 vectors:
    //   in:  [row0, row4], [row1, row5], [row2, row6], [row3, row7]
    //   out: [col0, col1], [col2, col3], [col4, col5], [col6, col7]
    #[inline(always)]
    fn transpose8x8<S: Simd>(
        a: u8x16<S>,
        b: u8x16<S>,
        c: u8x16<S>,
        d: u8x16<S>,
    ) -> (u8x16<S>, u8x16<S>, u8x16<S>, u8x16<S>) {
        let t0 = u16x8::from_bytes(a.zip_low(b).to_bytes());
        let t1 = u16x8::from_bytes(c.zip_low(d).to_bytes());
        let t2 = u16x8::from_bytes(a.zip_high(b).to_bytes());
        let t3 = u16x8::from_bytes(c.zip_high(d).to_bytes());
        let u0 = u32x4::from_bytes(t0.zip_low(t1).to_bytes());
        let u1 = u32x4::from_bytes(t0.zip_high(t1).to_bytes());
        let u2 = u32x4::from_bytes(t2.zip_low(t3).to_bytes());
        let u3 = u32x4::from_bytes(t2.zip_high(t3).to_bytes());
        (
            u8x16::from_bytes(u0.zip_low(u2).to_bytes()),
            u8x16::from_bytes(u0.zip_high(u2).to_bytes()),
            u8x16::from_bytes(u1.zip_low(u3).to_bytes()),
            u8x16::from_bytes(u1.zip_high(u3).to_bytes()),
        )
    }

    #[inline(always)]
    fn abs_diff<S: Simd>(a: i16x8<S>, b: i16x8<S>) -> i16x8<S> {
        (a - b).max(b - a)
    }

    #[inline(always)]
    fn widen_i16<S: Simd>(v: u8x16<S>) -> (i16x8<S>, i16x8<S>) {
        let (lo, hi) = v.widen();
        (i16x8::from_bytes(lo.to_bytes()), i16x8::from_bytes(hi.to_bytes()))
    }

    #[inline(always)]
    fn narrow_u8<S: Simd>(a: i16x8<S>, b: i16x8<S>) -> u8x16<S> {
        u16x8::from_bytes(a.to_bytes()).narrow(u16x8::from_bytes(b.to_bytes()))
    }

    #[inline(always)]
    fn any_nonzero<S: Simd>(v: i16x8<S>) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            core::arch::wasm32::v128_any_true(v.into())
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let w = u64x2::from_bytes(v.to_bytes()).to_array();
            (w[0] | w[1]) != 0
        }
    }

    // Returns updated (p2, p1, p0, q0, q1, q2) clamped to 0..=255, or None if all 8 lanes are unchanged.
    #[inline(always)]
    fn smooth_v<S: Simd, const SIMPLE: bool, const BOUNDARY: bool>(
        simd: S,
        [p3, p2, p1, p0, q0, q1, q2, q3]: [i16x8<S>; 8],
        threshold: i16,
        limit: i16,
        hev: i16,
    ) -> Option<[i16x8<S>; 6]> {
        let zero = i16x8::splat(simd, 0);
        let c1 = i16x8::splat(simd, 1);
        let c3 = i16x8::splat(simd, 3);
        let c4 = i16x8::splat(simd, 4);
        let c127 = i16x8::splat(simd, 127);
        let cneg128 = i16x8::splat(simd, -128);
        let c255 = i16x8::splat(simd, 255);
        let v_thresh = i16x8::splat(simd, threshold);

        let d_p10 = abs_diff(p1, p0);
        let d_q10 = abs_diff(q1, q0);
        let d_p0q0 = abs_diff(p0, q0);
        let d_p1q1 = abs_diff(p1, q1);
        let mut enabled = ((d_p0q0 << 1) + (d_p1q1 >> 1)).simd_le(v_thresh);

        let center = d_p10.max(d_q10);
        if !SIMPLE {
            let v_limit = i16x8::splat(simd, limit);
            let edge = center.max(abs_diff(p3, p2)).max(abs_diff(p2, p1)).max(abs_diff(q3, q2)).max(abs_diff(q2, q1));
            enabled &= edge.simd_le(v_limit);
        }

        let p1_q1 = (p1 - q1).max(cneg128).min(c127);
        if SIMPLE {
            let raw_a = ((q0 - p0) * c3 + p1_q1).max(cneg128).min(c127);
            let a = enabled.select(raw_a, zero);
            if !any_nonzero(a) {
                return None;
            }
            let p = (a + c3).min(c127) >> 3;
            let q = (a + c4).min(c127) >> 3;
            return Some([p2, p1, (p0 + p).max(zero).min(c255), (q0 - q).max(zero).min(c255), q1, q2]);
        }

        let strong = center.simd_gt(i16x8::splat(simd, hev));
        let outer = if BOUNDARY { p1_q1 } else { strong.select(p1_q1, zero) };
        let raw_a = ((q0 - p0) * c3 + outer).max(cneg128).min(c127);
        let a = enabled.select(raw_a, zero);
        if !any_nonzero(a) {
            return None;
        }
        let b = (a + c4).min(c127) >> 3;
        let p_norm = (a + c3).min(c127) >> 3;

        if BOUNDARY {
            let c63 = i16x8::splat(simd, 63);
            let p_wide = (a * i16x8::splat(simd, 27) + c63) >> 7;
            let mid_wide = (a * i16x8::splat(simd, 18) + c63) >> 7;
            let far_wide = (a * i16x8::splat(simd, 9) + c63) >> 7;
            let p = strong.select(p_norm, p_wide);
            let q = strong.select(b, p_wide);
            let mid = strong.select(zero, mid_wide);
            let far = strong.select(zero, far_wide);
            Some([
                (p2 + far).max(zero).min(c255),
                (p1 + mid).max(zero).min(c255),
                (p0 + p).max(zero).min(c255),
                (q0 - q).max(zero).min(c255),
                (q1 - mid).max(zero).min(c255),
                (q2 - far).max(zero).min(c255),
            ])
        } else {
            let mid = strong.select(zero, (b + c1) >> 1);
            Some([
                p2,
                (p1 + mid).max(zero).min(c255),
                (p0 + p_norm).max(zero).min(c255),
                (q0 - b).max(zero).min(c255),
                (q1 - mid).max(zero).min(c255),
                q2,
            ])
        }
    }

    #[inline(always)]
    fn filter_edge_v<S: Simd, const SIMPLE: bool, const BOUNDARY: bool>(
        simd: S,
        plane: &mut Plane,
        origin: usize,
        threshold: i16,
        limit: i16,
        hev: i16,
    ) {
        let s = plane.stride;
        let d = &mut plane.data;
        let a = load_pair(simd, &d[origin..], &d[origin + 4 * s..]);
        let b = load_pair(simd, &d[origin + s..], &d[origin + 5 * s..]);
        let c = load_pair(simd, &d[origin + 2 * s..], &d[origin + 6 * s..]);
        let e = load_pair(simd, &d[origin + 3 * s..], &d[origin + 7 * s..]);
        let (c01, c23, c45, c67) = transpose8x8(a, b, c, e);
        let u23 = u64x2::from_bytes(c23.to_bytes()).to_array();
        let u45 = u64x2::from_bytes(c45.to_bytes()).to_array();
        if u23[1] == u45[0] && u23[0] == u45[1] {
            return;
        }
        let (p3, p2) = widen_i16(c01);
        let (p1, p0) = widen_i16(c23);
        let (q0, q1) = widen_i16(c45);
        let (q2, q3) = widen_i16(c67);
        let Some([p2, p1, p0, q0, q1, q2]) =
            smooth_v::<_, SIMPLE, BOUNDARY>(simd, [p3, p2, p1, p0, q0, q1, q2, q3], threshold, limit, hev)
        else {
            return;
        };
        let o0 = narrow_u8(p3, q0);
        let o1 = narrow_u8(p2, q1);
        let o2 = narrow_u8(p1, q2);
        let o3 = narrow_u8(p0, q3);
        let (r01, r23, r45, r67) = transpose8x8(o0, o1, o2, o3);
        let w01 = u64x2::from_bytes(r01.to_bytes()).to_array();
        let w23 = u64x2::from_bytes(r23.to_bytes()).to_array();
        let w45 = u64x2::from_bytes(r45.to_bytes()).to_array();
        let w67 = u64x2::from_bytes(r67.to_bytes()).to_array();
        d[origin..origin + 8].copy_from_slice(&w01[0].to_le_bytes());
        d[origin + s..origin + s + 8].copy_from_slice(&w01[1].to_le_bytes());
        d[origin + 2 * s..origin + 2 * s + 8].copy_from_slice(&w23[0].to_le_bytes());
        d[origin + 3 * s..origin + 3 * s + 8].copy_from_slice(&w23[1].to_le_bytes());
        d[origin + 4 * s..origin + 4 * s + 8].copy_from_slice(&w45[0].to_le_bytes());
        d[origin + 5 * s..origin + 5 * s + 8].copy_from_slice(&w45[1].to_le_bytes());
        d[origin + 6 * s..origin + 6 * s + 8].copy_from_slice(&w67[0].to_le_bytes());
        d[origin + 7 * s..origin + 7 * s + 8].copy_from_slice(&w67[1].to_le_bytes());
    }

    #[inline(always)]
    fn filter_edge_h<S: Simd, const SIMPLE: bool, const BOUNDARY: bool>(
        simd: S,
        plane: &mut Plane,
        origin: usize,
        threshold: i16,
        limit: i16,
        hev: i16,
    ) {
        let s = plane.stride;
        let d = &mut plane.data;
        let w2 = u64::from_le_bytes(*d[origin + 2 * s..].first_chunk::<8>().unwrap());
        let w3 = u64::from_le_bytes(*d[origin + 3 * s..].first_chunk::<8>().unwrap());
        let w4 = u64::from_le_bytes(*d[origin + 4 * s..].first_chunk::<8>().unwrap());
        let w5 = u64::from_le_bytes(*d[origin + 5 * s..].first_chunk::<8>().unwrap());
        if w3 == w4 && w2 == w5 {
            return;
        }
        let (p3, p2, q2, q3) = if SIMPLE {
            let z = i16x8::splat(simd, 0);
            (z, z, z, z)
        } else {
            let c01 = load_pair(simd, &d[origin..], &d[origin + s..]);
            let c67 = load_pair(simd, &d[origin + 6 * s..], &d[origin + 7 * s..]);
            let (p3, p2) = widen_i16(c01);
            let (q2, q3) = widen_i16(c67);
            (p3, p2, q2, q3)
        };
        let c23 = u8x16::from_bytes(u64x2::from_slice(simd, &[w2, w3]).to_bytes());
        let c45 = u8x16::from_bytes(u64x2::from_slice(simd, &[w4, w5]).to_bytes());
        let (p1, p0) = widen_i16(c23);
        let (q0, q1) = widen_i16(c45);
        let Some([p2, p1, p0, q0, q1, q2]) =
            smooth_v::<_, SIMPLE, BOUNDARY>(simd, [p3, p2, p1, p0, q0, q1, q2, q3], threshold, limit, hev)
        else {
            return;
        };
        if SIMPLE {
            let pq = u64x2::from_bytes(narrow_u8(p0, q0).to_bytes()).to_array();
            d[origin + 3 * s..origin + 3 * s + 8].copy_from_slice(&pq[0].to_le_bytes());
            d[origin + 4 * s..origin + 4 * s + 8].copy_from_slice(&pq[1].to_le_bytes());
        } else if BOUNDARY {
            let a = u64x2::from_bytes(narrow_u8(p2, p1).to_bytes()).to_array();
            let b = u64x2::from_bytes(narrow_u8(p0, q0).to_bytes()).to_array();
            let c = u64x2::from_bytes(narrow_u8(q1, q2).to_bytes()).to_array();
            d[origin + s..origin + s + 8].copy_from_slice(&a[0].to_le_bytes());
            d[origin + 2 * s..origin + 2 * s + 8].copy_from_slice(&a[1].to_le_bytes());
            d[origin + 3 * s..origin + 3 * s + 8].copy_from_slice(&b[0].to_le_bytes());
            d[origin + 4 * s..origin + 4 * s + 8].copy_from_slice(&b[1].to_le_bytes());
            d[origin + 5 * s..origin + 5 * s + 8].copy_from_slice(&c[0].to_le_bytes());
            d[origin + 6 * s..origin + 6 * s + 8].copy_from_slice(&c[1].to_le_bytes());
        } else {
            let a = u64x2::from_bytes(narrow_u8(p1, p0).to_bytes()).to_array();
            let b = u64x2::from_bytes(narrow_u8(q0, q1).to_bytes()).to_array();
            d[origin + 2 * s..origin + 2 * s + 8].copy_from_slice(&a[0].to_le_bytes());
            d[origin + 3 * s..origin + 3 * s + 8].copy_from_slice(&a[1].to_le_bytes());
            d[origin + 4 * s..origin + 4 * s + 8].copy_from_slice(&b[0].to_le_bytes());
            d[origin + 5 * s..origin + 5 * s + 8].copy_from_slice(&b[1].to_le_bytes());
        }
    }

    pub(super) fn apply(
        filter: Filter,
        planes: &mut [Plane; 3],
        x: usize,
        y: usize,
        simple: bool,
        limit: i32,
        hev: i32,
    ) {
        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
            let (lim, hv) = (limit as i16, hev as i16);
            let t_outer = (filter.level * 2 + limit + 4) as i16;
            let t_inner = (filter.level * 2 + limit) as i16;
            for (i, plane) in planes.iter_mut().enumerate() {
                if simple && i != 0 {
                    break;
                }
                let n = if i == 0 { 16 } else { 8 };
                let s = plane.stride;
                let start = (y * s + x) * n;
                // Vertical edges (step = 1, along = stride)
                if x > 0 {
                    for k in (0..n).step_by(8) {
                        let origin = start + k * s - 4;
                        if simple {
                            filter_edge_v::<_, true, true>(simd, plane, origin, t_outer, lim, hv);
                        } else {
                            filter_edge_v::<_, false, true>(simd, plane, origin, t_outer, lim, hv);
                        }
                    }
                }
                if filter.inner {
                    for offset in (4..n).step_by(4) {
                        for k in (0..n).step_by(8) {
                            let origin = start + offset + k * s - 4;
                            if simple {
                                filter_edge_v::<_, true, false>(simd, plane, origin, t_inner, lim, hv);
                            } else {
                                filter_edge_v::<_, false, false>(simd, plane, origin, t_inner, lim, hv);
                            }
                        }
                    }
                }
                // Horizontal edges (step = stride, along = 1)
                if y > 0 {
                    for k in (0..n).step_by(8) {
                        let origin = start + k - 4 * s;
                        if simple {
                            filter_edge_h::<_, true, true>(simd, plane, origin, t_outer, lim, hv);
                        } else {
                            filter_edge_h::<_, false, true>(simd, plane, origin, t_outer, lim, hv);
                        }
                    }
                }
                if filter.inner {
                    for offset in (4..n).step_by(4) {
                        for k in (0..n).step_by(8) {
                            let origin = start + offset * s + k - 4 * s;
                            if simple {
                                filter_edge_h::<_, true, false>(simd, plane, origin, t_inner, lim, hv);
                            } else {
                                filter_edge_h::<_, false, false>(simd, plane, origin, t_inner, lim, hv);
                            }
                        }
                    }
                }
            }
        });
    }
}

#[cfg(any(
    test,
    not(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        )
    ))
))]
type Tile = [[u8; 8]; 8];

#[cfg(any(
    test,
    not(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        )
    ))
))]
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
#[cfg(any(
    test,
    not(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        )
    ))
))]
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

#[cfg(all(
    test,
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    )
))]
#[test]
fn simd_filter_matches_scalar() {
    let mut state = 0x51a7_c0de_1234_9876u64;
    let mut next_u8 = || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (state >> 56) as u8
    };
    let make_planes = |kind: usize, next_u8: &mut dyn FnMut() -> u8| {
        let mut p = super::planes(3, 3).unwrap();
        for plane in &mut p {
            for (idx, b) in plane.data.iter_mut().enumerate() {
                *b = match kind {
                    0 => next_u8(),
                    1 => ((idx / 4) as u8).wrapping_mul(17) ^ (idx as u8 & 3),
                    2 => {
                        if (idx / 16 + idx % 16) % 2 == 0 {
                            0
                        } else {
                            255
                        }
                    }
                    _ => 120u8.wrapping_add((next_u8() & 15).wrapping_sub(8)),
                };
            }
        }
        p
    };
    for kind in 0..4 {
        for simple in [false, true] {
            for inner in [false, true] {
                for level in [0, 1, 14, 15, 25, 39, 40, 63] {
                    for sharp in [0, 1, 4, 5, 7] {
                        let mut a = make_planes(kind, &mut next_u8);
                        let mut b = [
                            Plane { data: a[0].data.clone(), stride: a[0].stride },
                            Plane { data: a[1].data.clone(), stride: a[1].stride },
                            Plane { data: a[2].data.clone(), stride: a[2].stride },
                        ];
                        let f = Filter { level, inner };
                        let mut limit = level;
                        if sharp > 0 {
                            limit = (limit >> (1 + i32::from(sharp > 4))).clamp(1, 9 - sharp);
                        }
                        let hev = i32::from(level >= 15) + i32::from(level >= 40);
                        for y in 0..3 {
                            for x in 0..3 {
                                f.apply(&mut a, x, y, simple, sharp);
                                if level != 0 {
                                    f.apply_scalar(&mut b, x, y, simple, limit, hev);
                                }
                            }
                        }
                        for i in 0..3 {
                            assert_eq!(
                                a[i].data, b[i].data,
                                "mismatch kind={kind} simple={simple} inner={inner} level={level} sharp={sharp} plane={i}"
                            );
                        }
                    }
                }
            }
        }
    }
}
