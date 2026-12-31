//! Mercator scale and bucket coordinates. Consumers see tile or CRS points in f64 regardless of storage.

use std::cell::OnceCell;
use std::ops::Range;

type P = [f64; 2];

/// Tile coordinates for raw lines. Only projected draws already copying points into a screen
/// buffer can afford to unpack them. Mercator paths borrow slices directly.
pub(super) struct TilePoints(Storage);

enum Storage {
    Plain { points: Vec<P>, crs: OnceCell<CrsOffsets> },
    Packed { path: PackedPath, crs: CrsOffsets },
}

impl Default for TilePoints {
    fn default() -> Self {
        Self::new(Vec::new(), None)
    }
}

impl TilePoints {
    /// Only pack paths that already have projected offsets. Preserve those offsets
    /// even if the number of exceptional coordinates rules out packing.
    pub(super) fn new(mut points: Vec<P>, crs: Option<CrsOffsets>) -> Self {
        let crs = if let Some(mut crs) = crs {
            debug_assert_eq!(points.len(), crs.len());
            crs.shrink_to_fit();
            if let Some(path) = PackedPath::encode(&points) {
                return Self(Storage::Packed { path, crs });
            }
            OnceCell::from(crs)
        } else {
            OnceCell::new()
        };
        points.shrink_to_fit();
        Self(Storage::Plain { points, crs })
    }

    pub(super) fn len(&self) -> usize {
        match &self.0 {
            Storage::Plain { points, .. } => points.len(),
            Storage::Packed { crs, .. } => crs.len(),
        }
    }

    /// The points, to change them. `None` if they are packed.
    pub(super) fn plain_mut(&mut self) -> Option<&mut Vec<P>> {
        let Storage::Plain { points, crs } = &mut self.0 else { return None };
        crs.take();
        Some(points)
    }

    pub(super) fn crs(&self, project: impl Fn(P) -> P) -> &CrsOffsets {
        match &self.0 {
            Storage::Plain { points, crs } => crs.get_or_init(|| points.iter().copied().map(project).collect()),
            Storage::Packed { crs, .. } => crs,
        }
    }

    pub(super) fn slice<'a>(&'a self, range: Range<usize>, scratch: &'a mut Vec<P>) -> &'a [P] {
        match &self.0 {
            Storage::Plain { points, .. } => &points[range],
            Storage::Packed { path, .. } => {
                scratch.clear();
                scratch.extend(range.map(|k| path.get(k)));
                scratch
            }
        }
    }

    /// Map a path directly into the destination, selecting the representation once per path.
    /// The index is absolute so that it also addresses the bucket's projected points.
    pub(super) fn extend_mapped<T>(&self, range: Range<usize>, out: &mut Vec<T>, map: impl Fn(usize, P) -> T) {
        match &self.0 {
            Storage::Plain { points, .. } => out.extend(range.map(|k| map(k, points[k]))),
            Storage::Packed { path, .. } => out.extend(range.map(|k| map(k, path.get(k)))),
        }
    }

    #[cfg(test)]
    pub(super) fn is_packed(&self) -> bool {
        matches!(self.0, Storage::Packed { .. })
    }

    pub(super) fn cache_bytes(&self) -> usize {
        match &self.0 {
            Storage::Plain { points, crs } => {
                size_of_val(points.as_slice()) + crs.get().map_or(0, CrsOffsets::cache_bytes)
            }
            Storage::Packed { path, crs } => {
                size_of_val(&*path.words) + size_of_val(&*path.exceptions) + crs.cache_bytes()
            }
        }
    }
}

/// Integral tile coordinates with an escape for exact, nonintegral values.
struct PackedPath {
    words: Box<[[i16; 2]]>,
    exceptions: Box<[P]>,
}

impl PackedPath {
    fn encode(points: &[P]) -> Option<Self> {
        // Keep small paths and buckets with more than 25% escapes uncompressed.
        if points.len() < 32 {
            return None;
        }
        let mut words = Vec::with_capacity(points.len());
        let mut exceptions = Vec::new();
        for &p in points {
            let q = p.map(|x| x as i16);
            if q[0] != i16::MIN && q.map(|x| f64::from(x).to_bits()) == p.map(f64::to_bits) {
                words.push(q);
            } else {
                let i = u16::try_from(exceptions.len()).ok()?;
                if exceptions.len() >= points.len() / 4 {
                    return None;
                }
                words.push([i16::MIN, i as i16]);
                exceptions.push(p);
            }
        }
        Some(Self { words: words.into_boxed_slice(), exceptions: exceptions.into_boxed_slice() })
    }

    #[inline]
    fn get(&self, k: usize) -> P {
        let [x, y] = self.words[k];
        if x == i16::MIN { self.exceptions[y as u16 as usize] } else { [x as f64, y as f64] }
    }
}

/// A bucket's points in the CRS, as offsets from the first one on the map. A tile at the zoom it is
/// drawn at spans so few pixels that `f32` places them within a small fraction of one.
#[derive(Default)]
pub(super) struct CrsOffsets {
    origin: Option<[f64; 2]>,
    points: Vec<[f32; 2]>,
}

impl CrsOffsets {
    pub(super) fn len(&self) -> usize {
        self.points.len()
    }

    pub(super) fn push(&mut self, p: [f64; 2]) {
        if self.origin.is_none() && p[0].is_finite() && p[1].is_finite() {
            self.origin = Some(p);
        }
        // Off the map stays NaN.
        let o = self.origin.unwrap_or_default();
        self.points.push([(p[0] - o[0]) as f32, (p[1] - o[1]) as f32]);
    }

    pub(super) fn iter(&self, range: std::ops::Range<usize>) -> impl ExactSizeIterator<Item = [f64; 2]> + Clone + '_ {
        let o = self.origin.unwrap_or_default();
        self.points[range].iter().map(move |p| [o[0] + p[0] as f64, o[1] + p[1] as f64])
    }

    pub(super) fn get(&self, i: usize) -> [f64; 2] {
        let (o, p) = (self.origin.unwrap_or_default(), self.points[i]);
        [o[0] + p[0] as f64, o[1] + p[1] as f64]
    }

    pub(super) fn shrink_to_fit(&mut self) {
        self.points.shrink_to_fit();
    }

    pub(super) fn cache_bytes(&self) -> usize {
        crate::vec_bytes(&self.points)
    }
}

impl FromIterator<[f64; 2]> for CrsOffsets {
    fn from_iter<T: IntoIterator<Item = [f64; 2]>>(points: T) -> Self {
        let points = points.into_iter();
        let mut crs = Self { origin: None, points: Vec::with_capacity(points.size_hint().0) };
        points.for_each(|p| crs.push(p));
        crs
    }
}

/// Symmetric 512-interval LUT for `cos(mercator_lat(my)) = sech(π(1 - 2·my))`
/// (max error < 5e-6 across `[0, 1]`, avoiding per-pixel transcendental calls).
pub(super) fn mercator_cos_lat_lut() -> &'static [f32; 513] {
    static LUT: std::sync::OnceLock<[f32; 513]> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        std::array::from_fn(|i| {
            let y = i as f64 / 1024.0;
            (1.0 / (std::f64::consts::PI * (1.0 - 2.0 * y)).cosh()).max(1e-4) as f32
        })
    })
}

#[inline(always)]
pub(super) fn mercator_cos_lat_with(lut: &[f32; 513], my: f64) -> f32 {
    let y = if my <= 0.5 { my } else { 1.0 - my };
    let f = (y * 1024.0).clamp(0.0, 512.0);
    let i = (f as usize).min(511);
    let t = (f - i as f64) as f32;
    lut[i] + (lut[i + 1] - lut[i]) * t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_path_preserves_exact_coordinates() {
        let mut points = vec![[0., 8192.]; 80];
        points.extend([[-0., 0.], [0., -0.], [-32768., 2.], [4.125, 5.], [1e5, -32768.], [f64::NAN, f64::INFINITY]]);
        let packed = PackedPath::encode(&points).unwrap();
        for (k, p) in points.iter().enumerate() {
            assert_eq!(packed.get(k).map(f64::to_bits), p.map(f64::to_bits));
        }
        assert!(PackedPath::encode(&[[0.125, 0.]; 64]).is_none());
    }

    #[test]
    fn packed_path_checks_exception_index_before_narrowing() {
        let mut points = vec![[0., 1.]; 4 * 65537];
        for (i, p) in points[..65536].iter_mut().enumerate() {
            p[1] = i as f64 + 0.5;
        }
        let packed = PackedPath::encode(&points).unwrap();
        for i in [32767, 32768, 65535] {
            assert_eq!(packed.get(i), points[i]);
        }
        points[65536][0] = 1.5;
        assert!(PackedPath::encode(&points).is_none());
    }

    #[test]
    fn tile_points_preserve_ranges_and_absolute_indices() {
        let mut points: Vec<P> = (0..100).map(|k| [k as f64, 7.]).collect();
        points[37][0] = 1.125;
        let plain = TilePoints::new(points.clone(), None);
        let packed = TilePoints::new(points.clone(), Some(points.iter().copied().collect()));
        assert!(matches!(packed.0, Storage::Packed { .. }));
        let mut scratch = Vec::new();
        assert_eq!(plain.slice(30..70, &mut scratch), &points[30..70]);
        assert_eq!(scratch.capacity(), 0);
        for stored in [&plain, &packed] {
            assert_eq!(stored.slice(0..points.len(), &mut scratch), points);
            for range in [30..70, 35..39, 44..44] {
                assert_eq!(stored.slice(range.clone(), &mut scratch), &points[range.clone()]);
                let mut out = Vec::new();
                stored.extend_mapped(range.clone(), &mut out, |k, p| (k, p));
                assert!(out.into_iter().eq(range.map(|k| (k, points[k]))));
            }
        }
    }

    #[test]
    fn tile_points_project_once_even_when_packing_falls_back() {
        let project = |[x, y]: P| [2. * x, y + 3.];
        for (fraction, precomputed) in [(0., false), (0., true), (0.25, true)] {
            let points: Vec<P> = (0..128).map(|x| [x as f64 + fraction, 27.]).collect();
            let offsets = precomputed.then(|| points.iter().copied().map(project).collect());
            let stored = TilePoints::new(points.clone(), offsets);
            assert_eq!(matches!(stored.0, Storage::Packed { .. }), precomputed && fraction == 0.);
            let crs = stored.crs(|p| {
                assert!(!precomputed, "recomputed supplied offsets");
                project(p)
            });
            assert!(std::ptr::eq(crs, stored.crs(|_| panic!("already projected"))));
            let mut out = Vec::new();
            stored.extend_mapped(40..45, &mut out, |k, p| (p, crs.get(k)));
            assert!(out.into_iter().eq(points[40..45].iter().map(|&p| (p, project(p)))));
        }
    }

    #[test]
    fn crs_offsets_keep_off_map_points_and_use_first_finite_origin() {
        let points = [[f64::NAN; 2], [20_000_000., -10_000_000.], [20_000_000.125, -10_000_000.25]];
        let crs: CrsOffsets = points.into_iter().collect();
        assert!(crs.get(0).into_iter().all(f64::is_nan));
        assert!(crs.iter(1..3).eq(points[1..].iter().copied()));
        assert_eq!(crs.get(2), points[2]);
    }
}
