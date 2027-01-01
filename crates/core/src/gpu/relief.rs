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
}

/// A flat map with ground of different heights in a perspective view.
pub(crate) struct Flat {
    t: Transform,
    pitch: f64,
    near: (Arc<HeightField>, GridView),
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
        let ([sin, cos, focal, _], [center, middle]) = (camera.drape().parameters, camera.middles());
        Some(Self {
            t: t.clone(),
            pitch,
            near: (Arc::clone(near), camera.grid_view()?),
            far,
            center,
            middle,
            focus: near.sample(t.center.map(|v| v / t.world_size)),
            scale: camera.meter(),
            focal,
            sin,
            cos,
        })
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
        let far = self.far.as_ref().filter(|(far, ..)| !self.near.0.covers(m) && far.covers(m));
        let height = far.map_or(&self.near.0, |(far, ..)| far).sample(m);
        let [u, v] = self.t.world_to_screen(m.map(|v| v * self.t.world_size));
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
        let Some((at, w)) = self.place(m, RAISE * self.t.pixel_ratio) else { return true };
        if (0..2).any(|i| !(0.0..2. * self.center[i]).contains(&at[i])) {
            return false;
        }
        let blocked = |grid: &HeightField, view: &GridView| view.meets(grid, at, w / self.focal).is_some();
        blocked(&self.near.0, &self.near.1) || self.far.as_ref().is_some_and(|(grid, view, _)| blocked(grid, view))
    }

    pub(super) fn numbers(&self) -> [f32; LIFT] {
        let mut out = [0.; LIFT];
        let [mx, my] = [0, 1].map(|i| self.middle[i] - self.center[i]);
        out[..8].copy_from_slice(&[self.sin, self.cos, self.focal, self.focal * 0.01, self.focus, self.scale, mx, my]);
        out[8..16].copy_from_slice(&self.near.1.inverse(&self.near.0));
        if let Some((grid, view, _)) = &self.far {
            out[16..24].copy_from_slice(&view.inverse(grid));
        }
        out[24] = RAISE * self.t.pixel_ratio;
        out.map(|v| v as f32)
    }
}
