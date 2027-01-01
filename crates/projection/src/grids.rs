//! Methods made for the grid of one country or city, by EPSG Guidance Note 7-2.

use super::{Ellipsoid, Meridian, trig::FastSinCos, within_outline, world::newton};
use std::f64::consts::FRAC_PI_2;

/// Guam Projection (EPSG 9831). Easting is distance along the parallel.
#[derive(Debug)]
pub(super) struct Guam {
    el: Ellipsoid,
    m: Meridian,
    m0: f64,
}

impl Guam {
    pub(super) fn new(el: Ellipsoid, lat_0: f64) -> Self {
        let m = Meridian::new(el);
        Self { el, m, m0: m.arc(lat_0.to_radians()) }
    }

    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        if phi.abs() == FRAC_PI_2 {
            return [0., self.m.arc(phi) - self.m0];
        }
        let (s, c) = phi.fast_sin_cos();
        let x = self.el.a * lam * c / (1. - self.el.e2 * s * s).sqrt();
        // x² tan(φ) / (2ν) with the cosine cancelled at the poles.
        [x, self.m.arc(phi) - self.m0 + 0.5 * x * lam * s]
    }

    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        // At fixed x, northing increases with latitude. Solve the forward
        // equation directly so the inverse also works outside the local grid.
        let target = y + self.m0;
        if x == 0. {
            return within_outline([0., self.m.phi(target)]);
        }
        let k = x * x / (2. * self.el.a);
        let mut phi = (target / (self.m.r + k)).atan();
        for _ in 0..32 {
            let (s, c) = phi.fast_sin_cos();
            let es2 = self.el.e2 * s * s;
            let w = (1. - es2).sqrt();
            let residual = self.m.arc(phi) + k * w * s / c - target;
            if residual.abs() < 1e-7 {
                return within_outline([x * w / (self.el.a * c), phi]);
            }
            let rho = self.el.a * self.el.e2m / (w * w * w);
            let next = phi - residual / (rho + k * (w / (c * c) - es2 / w));
            // A Newton step near a pole can overshoot the latitude range.
            phi = if next.abs() < FRAC_PI_2 { next } else { (phi + FRAC_PI_2.copysign(next)) * 0.5 };
        }
        [f64::NAN; 2]
    }
}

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
