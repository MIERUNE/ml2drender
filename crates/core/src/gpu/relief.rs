//! Where a camera puts what stands on uneven ground, such as labels and circles that face it.
use super::{
    bent::Bent,
    camera::{Camera, GridView, HeightField},
};
use crate::tile::Transform;
use std::sync::Arc;

/// Something shows if the point so many CSS pixels above its place on the ground does. The ground next to it then
/// does not hide it, nor does the crest of a hill on which it stands.
pub(super) const RAISE: f64 = 3.;

/// The numbers that `lifted` in executor.ts reads: the camera, the heights and the grids.
pub(crate) const LIFT: usize = 28;

#[derive(Debug)]
pub(crate) enum Relief {
    Flat(Box<Flat>),
    Globe(Arc<Bent>),
}

impl Relief {
    /// NaN behind the camera.
    pub(crate) fn screen(&self, m: [f64; 2]) -> [f64; 2] {
        match self {
            Self::Flat(flat) => flat.screen(m),
            Self::Globe(bent) => bent.screen(m),
        }
    }

    /// How large something looks, compared with the center of the view.
    pub(crate) fn size(&self, m: [f64; 2]) -> f64 {
        match self {
            Self::Flat(flat) => flat.size(m),
            Self::Globe(bent) => bent.size(m),
        }
    }

    /// Whether the ground hides what stands at a point.
    pub(crate) fn hides(&self, m: [f64; 2]) -> bool {
        match self {
            Self::Flat(flat) => flat.hides(m),
            Self::Globe(bent) => bent.hides(m),
        }
    }

    /// `Warp::globe_pitched_correction`.
    pub(crate) fn correction(&self, m: [f64; 2]) -> f64 {
        match self {
            Self::Flat(_) => 1.,
            Self::Globe(bent) => bent.correction(m),
        }
    }

    /// `(screen_px, dist_ratio, occluded, pitched_correction)` at `m` raised by `height_m` meters
    /// above either the sampled terrain (`!absolute`) or sea level (`absolute`).
    pub(crate) fn project_elevated(&self, m: [f64; 2], height_m: f64, absolute: bool) -> ([f64; 2], f64, bool, f64) {
        match self {
            Self::Flat(flat) => flat.project_elevated(m, height_m, absolute),
            Self::Globe(bent) => bent.project_elevated(m, height_m, absolute),
        }
    }
}

/// A regular grid supports ray queries. A projected mesh can fold over
/// itself, so keep the nearest depth at a bounded resolution for marker tests.
enum Visibility {
    Grid(GridView),
    Projected(Depth),
}

#[cfg(any(feature = "cpu", test))]
pub(super) fn projected_depth_bytes(size: [usize; 2]) -> usize {
    let ([w, h], _) = Depth::layout(size);
    w * h * size_of::<f32>()
}

#[test]
fn projected_depth_stays_within_one_mib() {
    assert_eq!(projected_depth_bytes([256, 128]), 256 * 128 * 4);
    assert_eq!(projected_depth_bytes([8192, 8192]), 1 << 20);
    assert_eq!(projected_depth_bytes([4096, 8192]), 512 << 10);
    assert!(projected_depth_bytes([usize::MAX, 1]) <= 512 * 4);
}

struct Depth {
    size: [usize; 2],
    step: f64,
    pixels: Vec<f32>,
}

impl Depth {
    // At most 512 x 512 f32 samples (1 MiB), independent of device pixel ratio.
    fn layout(size: [usize; 2]) -> ([usize; 2], f64) {
        let step = size[0].max(size[1]).max(512) as f64 / 512.;
        (size.map(|n| ((n as f64 / step).ceil() as usize).min(512)), step)
    }

    fn new(camera: &Camera, size: [usize; 2], rows: Option<&[[u32; 4]]>) -> Self {
        let (size, step) = Self::layout(size);
        let mut pixels = vec![f32::INFINITY; size[0] * size[1]];
        let mut paint = |tri: [[u32; 4]; 3]| {
            let points = tri.map(|[x, y, z, _]| {
                [(f32::from_bits(x) as f64 / step) as f32, (f32::from_bits(y) as f64 / step) as f32, f32::from_bits(z)]
            });
            crate::render::raster::for_each_pixel(
                size[0],
                size[1],
                points.map(|[x, y, _]| [x as f64, y as f64]),
                |x, y, b| {
                    let i = y * size[0] + x;
                    let z =
                        (b[0] * points[0][2] as f64 + b[1] * points[1][2] as f64 + b[2] * points[2][2] as f64) as f32;
                    if z < pixels[i] {
                        pixels[i] = z;
                    }
                },
            );
        };
        if let Some(rows) = rows {
            for &tri in rows.as_chunks::<3>().0 {
                paint(tri);
            }
        } else {
            // Software streams the vertices without retaining an upload mesh.
            let mut tri = [[0; 4]; 3];
            let mut i = 0;
            camera.ground_vertices(false, |v| {
                tri[i] = v;
                i += 1;
                if i == 3 {
                    paint(tri);
                    i = 0;
                }
            });
        }
        Self { size, step, pixels }
    }

    fn hides(&self, at: [f64; 2], depth: f64) -> bool {
        let [x, y] = at.map(|v| (v / self.step) as usize);
        x < self.size[0] && y < self.size[1] && self.pixels[y * self.size[0] + x] < depth as f32
    }
}

/// A flat map with ground of different heights in a perspective view.
pub(crate) struct Flat {
    t: Transform,
    pitch: f64,
    near: (Arc<HeightField>, Visibility),
    /// With the cells that it leaves to the near grid.
    far: Option<(Arc<HeightField>, GridView, [usize; 4])>,
    /// The middle of the view, and that of the picture of the ground.
    center: [f64; 2],
    middle: [f64; 2],
    focus: f64,
    scale: f64,
    focal: f64,
    sin: f64,
    cos: f64,
}

impl std::fmt::Debug for Flat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Flat").field("pitch", &self.pitch).finish_non_exhaustive()
    }
}

impl Flat {
    /// `None` where the grids cannot be drawn as they are.
    pub(super) fn new(
        t: &Transform,
        pitch: f64,
        near: &Arc<HeightField>,
        far: Option<&(Arc<HeightField>, [usize; 4])>,
    ) -> Option<Self> {
        let camera = Camera::new(t, pitch, Some(near), false).with_far(far.map(|(grid, skip)| (&**grid, *skip)));
        let far = match far {
            Some((grid, skip)) => Some((Arc::clone(grid), camera.far_view()?, *skip)),
            None => None,
        };
        Some(Self::plane(t, pitch, near, &camera, Visibility::Grid(camera.grid_view()?), far))
    }

    pub(super) fn projected(
        t: &Transform,
        pitch: f64,
        near: &Arc<HeightField>,
        rows: Option<&[[u32; 4]]>,
    ) -> Option<Self> {
        let camera = Camera::new(t, pitch, Some(near), false);
        if camera.meter() == 0. || t.warp()?.margin != 0 {
            return None;
        }
        let visibility = Visibility::Projected(Depth::new(&camera, t.pixel_size(), rows));
        Some(Self::plane(t, pitch, near, &camera, visibility, None))
    }

    fn plane(
        t: &Transform,
        pitch: f64,
        near: &Arc<HeightField>,
        camera: &Camera,
        visibility: Visibility,
        far: Option<(Arc<HeightField>, GridView, [usize; 4])>,
    ) -> Self {
        let ([sin, cos, focal, _], [center, middle]) = (camera.drape().parameters, camera.middles());
        Self {
            t: t.clone(),
            pitch,
            near: (Arc::clone(near), visibility),
            far,
            center,
            middle,
            focus: camera.focus_z,
            scale: camera.meter(),
            focal,
            sin,
            cos,
        }
    }

    /// Whether this is what `new` makes of the same arguments.
    pub(super) fn is_of(
        &self,
        t: &Transform,
        pitch: f64,
        near: &Arc<HeightField>,
        far: Option<&(Arc<HeightField>, [usize; 4])>,
    ) -> bool {
        let same = match (&self.far, far) {
            (Some((a, _, skip)), Some((b, other))) => Arc::ptr_eq(a, b) && skip == other,
            (a, b) => a.is_none() && b.is_none(),
        };
        same && Arc::ptr_eq(&self.near.0, near) && self.pitch == pitch && self.t == *t
    }

    /// The output pixel and the distance from the camera of a point (world = 1), `raise` output pixels above the ground.
    fn place(&self, m: [f64; 2], raise: f64) -> Option<([f64; 2], f64)> {
        self.place_at(m, 0., false, raise)
    }

    fn place_at(&self, m: [f64; 2], height_m: f64, absolute: bool, raise: f64) -> Option<([f64; 2], f64)> {
        let base = if absolute {
            0.
        } else {
            let far = self.far.as_ref().filter(|(far, ..)| !self.near.0.covers(m) && far.covers(m));
            far.map_or(&self.near.0, |(far, ..)| far).sample(m)
        };
        let height = base + height_m;
        // Start before pitch so elevation and camera tilt are applied together once.
        let [u, v] = if let Some(warp) = self.t.warp() {
            if !warp.within_branch(m[0]) {
                return None;
            }
            let [x, y, _] = warp.surface_point(m, 0.)?;
            [x, y]
        } else {
            self.t.world_to_screen(m.map(|v| v * self.t.world_size))
        };
        let dy = v - self.middle[1];
        let at = |z: f64| {
            let w = self.focal - dy * self.sin - z * self.cos;
            (w > self.focal * 0.01).then(|| {
                let s = self.focal / w;
                ([(u - self.middle[0]) * s + self.center[0], (dy * self.cos - z * self.sin) * s + self.center[1]], w)
            })
        };
        let z = (height - self.focus) * self.scale;
        let place = at(z)?;
        if raise == 0. { Some(place) } else { at(z + raise * place.1 / self.focal) }
    }

    fn project_elevated(&self, m: [f64; 2], height_m: f64, absolute: bool) -> ([f64; 2], f64, bool, f64) {
        let Some((at, w)) = self.place_at(m, height_m, absolute, 0.) else {
            return ([f64::NAN; 2], 0., true, 1.);
        };
        let occluded = self.hides_at(m, height_m, absolute);
        (at, self.focal / w, occluded, 1.)
    }

    /// NaN behind the camera.
    fn screen(&self, m: [f64; 2]) -> [f64; 2] {
        self.place(m, 0.).map_or([f64::NAN; 2], |(at, _)| at)
    }

    /// How large something looks, compared with the center of the view.
    fn size(&self, m: [f64; 2]) -> f64 {
        self.place(m, 0.).map_or(0., |(_, w)| self.focal / w)
    }

    /// Whether the ground hides what stands at a point. Outside the view, nothing is hidden.
    fn hides(&self, m: [f64; 2]) -> bool {
        self.hides_at(m, 0., false)
    }

    fn hides_at(&self, m: [f64; 2], height_m: f64, absolute: bool) -> bool {
        let Some((at, w)) = self.place_at(m, height_m, absolute, RAISE * self.t.pixel_ratio) else { return true };
        if (0..2).any(|i| !(0.0..2. * self.center[i]).contains(&at[i])) {
            return false;
        }
        let blocked = |grid: &HeightField, view: &GridView| view.meets(grid, at, w / self.focal).is_some();
        match &self.near.1 {
            Visibility::Grid(view) => {
                blocked(&self.near.0, view) || self.far.as_ref().is_some_and(|(grid, view, _)| blocked(grid, view))
            }
            Visibility::Projected(depth) => depth.hides(at, 1. - 0.01 * self.focal / w),
        }
    }

    pub(super) fn numbers(&self) -> [f32; LIFT] {
        let mut out = [0.; LIFT];
        let [mx, my] = [0, 1].map(|i| self.middle[i] - self.center[i]);
        out[..8].copy_from_slice(&[self.sin, self.cos, self.focal, self.focal * 0.01, self.focus, self.scale, mx, my]);
        let Visibility::Grid(view) = &self.near.1 else { unreachable!("projected circles are sent in pixels") };
        out[8..16].copy_from_slice(&view.inverse(&self.near.0));
        if let Some((grid, view, _)) = &self.far {
            out[16..24].copy_from_slice(&view.inverse(grid));
        }
        out[24] = RAISE * self.t.pixel_ratio;
        out.map(|v| v as f32)
    }
}
