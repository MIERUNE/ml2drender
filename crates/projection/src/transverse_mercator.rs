use super::{Ellipsoid, Meridian, hypot_fast};
use crate::trig::FastSinCos;
use std::f64::consts::FRAC_PI_2;

/// PROJ's bound on a transverse Mercator's η.
const TMERC_ETA_MAX: f64 = 2.623395162778;

/// Limit the drawing series to squared eccentricities typical of Earth ellipsoids.
const DRAWING_MAX_E2: f64 = 0.007;

/// Ellipsoidal transverse Mercator: Krüger's series to n⁶ (Karney 2011, as PROJ's default tmerc).
/// Its domain is PROJ's, |η| ≤ 2.623395162778 (where the series still converge), within 90° of the
/// central meridian: a rectangle between the poles' y. Past 90° the formulas go on beyond the poles,
/// but there the antimeridian is a slit and the far equator a seam, neither an edge that clipped
/// polygons can be joined along.
#[derive(Debug)]
pub(super) struct Tmerc {
    el: Ellipsoid,
    /// k₀ times the rectifying radius.
    k0a: f64,
    alpha: [f64; 6],
    beta: [f64; 6],
    /// Conformal to geodetic latitude for the drawing inverse.
    geographic: [f64; 4],
    /// ξ of the origin latitude.
    xi0: f64,
}

impl Tmerc {
    pub(super) fn new(el: Ellipsoid, lat_0: f64, k_0: f64) -> Tmerc {
        let f = 1.0 - (1.0 - el.e * el.e).sqrt();
        let n = f / (2.0 - f);
        let [n2, n3, n4, n5, n6] = [n * n, n.powi(3), n.powi(4), n.powi(5), n.powi(6)];
        let alpha = [
            n / 2.0 - 2.0 * n2 / 3.0 + 5.0 * n3 / 16.0 + 41.0 * n4 / 180.0 - 127.0 * n5 / 288.0 + 7891.0 * n6 / 37800.0,
            13.0 * n2 / 48.0 - 3.0 * n3 / 5.0 + 557.0 * n4 / 1440.0 + 281.0 * n5 / 630.0 - 1983433.0 * n6 / 1935360.0,
            61.0 * n3 / 240.0 - 103.0 * n4 / 140.0 + 15061.0 * n5 / 26880.0 + 167603.0 * n6 / 181440.0,
            49561.0 * n4 / 161280.0 - 179.0 * n5 / 168.0 + 6601661.0 * n6 / 7257600.0,
            34729.0 * n5 / 80640.0 - 3418889.0 * n6 / 1995840.0,
            212378941.0 * n6 / 319334400.0,
        ];
        let beta = [
            n / 2.0 - 2.0 * n2 / 3.0 + 37.0 * n3 / 96.0 - n4 / 360.0 - 81.0 * n5 / 512.0 + 96199.0 * n6 / 604800.0,
            n2 / 48.0 + n3 / 15.0 - 437.0 * n4 / 1440.0 + 46.0 * n5 / 105.0 - 1118711.0 * n6 / 3870720.0,
            17.0 * n3 / 480.0 - 37.0 * n4 / 840.0 - 209.0 * n5 / 4480.0 + 5569.0 * n6 / 90720.0,
            4397.0 * n4 / 161280.0 - 11.0 * n5 / 504.0 - 830251.0 * n6 / 7257600.0,
            4583.0 * n5 / 161280.0 - 108847.0 * n6 / 3991680.0,
            20648693.0 * n6 / 638668800.0,
        ];
        // Evaluate the rectifying radius as a polynomial in n² before applying the scale.
        let radius_ratio = (1.0 + n2 * (0.25 + n2 * (1.0 / 64.0 + n2 / 256.0))) / (1.0 + n);
        let k0a = el.a * radius_ratio * k_0;
        // Snyder eq. 3-5, through e⁸. Use only for Earth-like flattenings.
        let e2 = el.e2;
        let e4 = e2 * e2;
        let e6 = e4 * e2;
        let e8 = e4 * e4;
        let geographic = [
            e2 / 2. + 5. * e4 / 24. + e6 / 12. + 13. * e8 / 360.,
            7. * e4 / 48. + 29. * e6 / 240. + 811. * e8 / 11520.,
            7. * e6 / 120. + 81. * e8 / 1120.,
            4279. * e8 / 161280.,
        ];
        let mut t = Tmerc { el, k0a, alpha, beta, geographic, xi0: 0.0 };
        t.xi0 = t.xi_eta_taup(t.conformal_tan(lat_0.to_radians()), 0.0)[0];
        t
    }

    #[inline]
    pub(super) fn conformal_tan(&self, phi: f64) -> f64 {
        // Keep the exact pole distinct from finite latitudes, including in the row cache.
        if phi.abs() == FRAC_PI_2 { f64::INFINITY.copysign(phi) } else { self.el.taup(phi.tan()) }
    }

    #[inline]
    fn xi_eta_taup(&self, taup: f64, lam: f64) -> [f64; 2] {
        if taup.is_infinite() {
            return [FRAC_PI_2.copysign(taup), 0.0];
        }
        let (sl, cl) = lam.fast_sin_cos();
        let (xi1, eta1) = (taup.atan2(cl), (sl / hypot_fast(taup, cl)).asinh());
        // The series move η by less than 0.1 inside the domain, but diverge farther out (toward the
        // equator 90° from the central meridian, where η goes to infinity), into points on the map.
        if eta1.abs() > TMERC_ETA_MAX + 0.5 {
            return [f64::NAN; 2];
        }
        let [dxi, deta] = sin_series(&self.alpha, xi1, eta1);
        [xi1 + dxi, eta1 + deta]
    }

    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        if lam.abs() > FRAC_PI_2 {
            return [f64::NAN; 2];
        }
        let [xi, eta] = self.xi_eta_taup(self.conformal_tan(phi), lam);
        if eta.abs() > TMERC_ETA_MAX {
            return [f64::NAN; 2];
        }
        [self.k0a * eta, self.k0a * (xi - self.xi0)]
    }

    #[inline]
    pub(super) fn forward_row(&self, lam: f64, taup: f64) -> [f64; 2] {
        if lam.abs() > FRAC_PI_2 {
            return [f64::NAN; 2];
        }
        let [xi, eta] = self.xi_eta_taup(taup, lam);
        if eta.abs() > TMERC_ETA_MAX {
            return [f64::NAN; 2];
        }
        [self.k0a * eta, self.k0a * (xi - self.xi0)]
    }

    #[inline]
    fn normalized(&self, [x, y]: [f64; 2]) -> Option<[f64; 2]> {
        let (xi, eta) = (y / self.k0a + self.xi0, x / self.k0a);
        // Allow rounding when removing a false northing and restoring the origin latitude.
        if eta == 0.0 && (xi.abs() - FRAC_PI_2).abs() <= 2.0 * f64::EPSILON {
            return Some([FRAC_PI_2.copysign(xi), 0.]);
        }
        // 90° from the central meridian is ξ = ±π/2 before and after the series.
        (xi.abs() <= FRAC_PI_2 && eta.abs() <= TMERC_ETA_MAX).then_some([xi, eta])
    }

    pub(super) fn contains(&self, xy: [f64; 2]) -> bool {
        if self.el.e2 <= DRAWING_MAX_E2 {
            self.normalized(xy).is_some()
        } else {
            self.inverse(xy, false).iter().all(|v| v.is_finite())
        }
    }

    #[inline]
    pub(super) fn inverse(&self, xy: [f64; 2], drawing: bool) -> [f64; 2] {
        let Some([xi, eta]) = self.normalized(xy) else {
            return [f64::NAN; 2];
        };
        // Longitude is undefined at a pole, so return the central meridian.
        if eta == 0. && xi.abs() == FRAC_PI_2 {
            return [0., xi];
        }
        let [dxi, deta] = sin_series(&self.beta, xi, eta);
        let (xi1, eta1) = (xi - dxi, eta - deta);
        let sh = eta1.sinh();
        let (sxi, cxi) = xi1.fast_sin_cos();
        let taup = sxi / hypot_fast(sh, cxi);
        let phi = if drawing && self.el.e2 <= DRAWING_MAX_E2 {
            Meridian::series(&self.geographic, taup.atan())
        } else {
            self.el.tau(taup).atan()
        };
        [sh.atan2(cxi), phi]
    }
}

/// Σⱼ c[j−1]·sin(2jζ) for ζ = ξ + iη, as (real, imaginary): Krüger's series summed with
/// Clenshaw's recurrence in complex arithmetic (as PROJ does), one sin/cos and one exp in all.
fn sin_series(c: &[f64; 6], xi: f64, eta: f64) -> [f64; 2] {
    let (s, co) = (2.0 * xi).fast_sin_cos();
    let e = (2.0 * eta).exp();
    let (sh, ch) = ((e - 1.0 / e) / 2.0, (e + 1.0 / e) / 2.0);
    // sin 2ζ and 2·cos 2ζ.
    let sin_z = [s * ch, co * sh];
    let k = [2.0 * co * ch, -2.0 * s * sh];
    // b_j = c_j + k·b_{j+1} − b_{j+2}; the sum is b_1·sin 2ζ.
    let (mut b1, mut b2) = ([0.0; 2], [0.0; 2]);
    for &a in c.iter().rev() {
        let b0 = [a + k[0] * b1[0] - k[1] * b1[1] - b2[0], k[0] * b1[1] + k[1] * b1[0] - b2[1]];
        (b2, b1) = (b1, b0);
    }
    [b1[0] * sin_z[0] - b1[1] * sin_z[1], b1[0] * sin_z[1] + b1[1] * sin_z[0]]
}
