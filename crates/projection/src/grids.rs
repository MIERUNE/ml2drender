//! Methods made for the grid of one country or city, by EPSG Guidance Note 7-2.

use super::{Ellipsoid, within_outline, world::newton};

/// Colombia Urban: a plane at the height of a city, true to scale there.
#[derive(Debug)]
pub(super) struct ColUrban {
    el: Ellipsoid,
    phi0: f64,
    h: f64,
    /// Radius of curvature in the meridian at the origin.
    rho0: f64,
    nu0: f64,
}

/// Radii of curvature in the meridian and in the prime vertical.
fn radii(el: &Ellipsoid, phi: f64) -> (f64, f64) {
    let w = 1.0 - (el.e * phi.sin()).powi(2);
    (el.a * el.e2m / (w * w.sqrt()), el.a / w.sqrt())
}

impl ColUrban {
    pub(super) fn new(el: Ellipsoid, lat_0: f64, h: f64) -> ColUrban {
        let phi0 = lat_0.to_radians();
        let (rho0, nu0) = radii(&el, phi0);
        ColUrban { el, phi0, h, rho0, nu0 }
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        let east = lam * radii(&self.el, phi).1 * phi.cos();
        let g = 1.0 + self.h / radii(&self.el, 0.5 * (phi + self.phi0)).0;
        let bend = self.phi0.tan() / (2.0 * self.rho0 * self.nu0);
        [(1.0 + self.h / self.nu0) * east, g * self.rho0 * (phi - self.phi0 + bend * east * east)]
    }
    /// Of `forward` itself: EPSG's formula back is an approximation.
    pub(super) fn inverse(&self, xy: [f64; 2]) -> [f64; 2] {
        let phi = self.phi0 + xy[1] / (self.rho0 + self.h);
        let guess = [xy[0] / ((self.nu0 + self.h) * phi.cos()), phi];
        within_outline(newton(|l, p| self.forward(l, p), xy, 1e-6, guess))
    }
}
