use super::{Ellipsoid, RowCells, cached_row_in, hypot, hypot_fast, mercator_sin_cos_val, row_latitude};
use crate::trig::FastSinCos;
use geographiclib_rs::{DirectGeodesic, Geodesic, InverseGeodesic};
use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};

/// Polar stereographic (variant A with `k_0`, B with `lat_ts`), Snyder ch. 21.
#[derive(Debug)]
pub(super) struct Stere {
    el: Ellipsoid,
    /// +1 for the north pole, −1 for the south.
    s: f64,
    /// ρ / t.
    k: f64,
    inv_k: f64,
}

impl Stere {
    pub(super) fn new(el: Ellipsoid, lat_0: f64, lat_ts: Option<f64>, k_0: f64) -> Stere {
        let s = lat_0.signum();
        let e = el.e;
        let k = match lat_ts.map(|t| (t * s).to_radians()).filter(|t| (t - FRAC_PI_2).abs() > 1e-10) {
            Some(ts) => el.a * el.m(ts) / el.t(ts),
            None => 2.0 * el.a * k_0 / ((1.0 + e).powf(1.0 + e) * (1.0 - e).powf(1.0 - e)).sqrt(),
        };
        Stere { el, s, k, inv_k: 1.0 / k }
    }
    #[inline]
    fn rho(&self, phi: f64) -> f64 {
        self.k * self.el.t(self.s * phi)
    }
    #[inline]
    pub(super) fn world_row_in(&self, sc: (f64, f64), y: f64, cells: &RowCells) -> [f64; 2] {
        let (rho, _) = cached_row_in(y, cells, || (self.rho(row_latitude(y)), 0.0));
        self.forward_row(sc, rho)
    }
    #[inline]
    fn forward_row(&self, (sl, cl): (f64, f64), rho: f64) -> [f64; 2] {
        [rho * sl, -self.s * rho * cl]
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        self.forward_row(lam.fast_sin_cos(), self.rho(phi))
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let rho = hypot_fast(x, y);
        [x.atan2(-self.s * y), self.s * self.el.phi_from_t(rho * self.inv_k)]
    }
}

/// Lambert azimuthal equal-area, Snyder ch. 24.
#[derive(Debug)]
pub(super) struct Laea {
    el: Ellipsoid,
    qp: f64,
    inv_qp: f64,
    /// Authalic radius.
    rq: f64,
    inv_2rq: f64,
    /// +1 / −1 at the north / south pole; 0 otherwise (oblique and equatorial).
    pub(super) pole: f64,
    /// sin and cos of the origin's authalic latitude, and Snyder's D.
    sb1: f64,
    cb1: f64,
    d: f64,
    inv_d: f64,
}

impl Laea {
    pub(super) fn new(el: Ellipsoid, lat_0: f64) -> Laea {
        let qp = el.qp;
        let rq = el.a * (qp / 2.0).sqrt();
        let phi0 = lat_0.to_radians();
        let pole = if (lat_0.abs() - 90.0).abs() < 1e-10 { lat_0.signum() } else { 0.0 };
        let sb1 = (el.q(phi0) / qp).clamp(-1.0, 1.0);
        let cb1 = (1.0 - sb1 * sb1).max(0.0).sqrt();
        let d = if pole == 0.0 { el.a * el.m(phi0) / (rq * cb1) } else { 1.0 };
        Laea { el, qp, inv_qp: 1.0 / qp, rq, inv_2rq: 0.5 / rq, pole, sb1, cb1, d, inv_d: 1.0 / d }
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        let q = self.el.q(phi);
        if self.pole != 0.0 {
            let rho = self.polar_rho_from_q(q);
            return self.forward_polar_row(lam.fast_sin_cos(), rho);
        }
        let (sb, cb) = self.authalic_sin_cos(q);
        self.forward_row(lam.fast_sin_cos(), sb, cb)
    }
    #[inline]
    fn polar_rho_from_q(&self, q: f64) -> f64 {
        self.el.a * (self.qp - self.pole * q).max(0.0).sqrt()
    }
    #[inline]
    fn forward_polar_row(&self, (sl, cl): (f64, f64), rho: f64) -> [f64; 2] {
        [rho * sl, -self.pole * rho * cl]
    }
    #[inline]
    fn authalic_sin_cos(&self, q: f64) -> (f64, f64) {
        let sb = (q * self.inv_qp).clamp(-1.0, 1.0);
        (sb, (1.0 - sb * sb).max(0.0).sqrt())
    }
    #[inline]
    pub(super) fn world_row_in(&self, sc: (f64, f64), y: f64, cells: &RowCells) -> [f64; 2] {
        if self.pole != 0.0 {
            let (rho, _) = cached_row_in(y, cells, || (self.polar_rho_from_q(self.el.q(row_latitude(y))), 0.0));
            return self.forward_polar_row(sc, rho);
        }
        let (sb, cb) = cached_row_in(y, cells, || self.authalic_sin_cos(self.el.q(row_latitude(y))));
        self.forward_row(sc, sb, cb)
    }
    #[inline]
    fn forward_row(&self, (sl, cl): (f64, f64), sb: f64, cb: f64) -> [f64; 2] {
        let b = self.rq * (2.0 / (1.0 + self.sb1 * sb + self.cb1 * cb * cl)).sqrt();
        [b * self.d * cb * sl, b * self.inv_d * (self.cb1 * sb - self.sb1 * cb * cl)]
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        if self.pole != 0.0 {
            let r = hypot_fast(x, y) / self.el.a;
            return [x.atan2(-self.pole * y), self.el.phi_from_q(self.pole * (self.qp - r * r))];
        }
        let (x, y) = (x * self.inv_d, y * self.d);
        let rho = hypot_fast(x, y);
        if rho == 0.0 {
            return [0.0, self.el.phi_from_q(self.qp * self.sb1)];
        }
        let t = rho * self.inv_2rq;
        if t > 1.0 {
            return [f64::NAN; 2];
        }
        let t2 = t * t;
        let sc = 2.0 * t * (1.0 - t2).sqrt();
        let cc = 1.0 - 2.0 * t2;
        let sb = cc * self.sb1 + y * sc * self.cb1 / rho;
        [(x * sc).atan2(rho * self.cb1 * cc - y * self.sb1 * sc), self.el.phi_from_q(self.qp * sb)]
    }
}

/// `((1 − x) / (1 + x))^p`.
fn srat(x: f64, p: f64) -> f64 {
    ((1.0 - x) / (1.0 + x)).powf(p)
}

/// Oblique stereographic (EPSG's, PROJ's sterea): stereographic on the ellipsoid's conformal
/// (Gauss) sphere.
#[derive(Debug)]
pub(super) struct Sterea {
    e: f64,
    /// The Gauss sphere's longitude scale, the exponent of its latitude, and its constant.
    pub(super) c: f64,
    ratexp: f64,
    k: f64,
    /// The origin's latitude on the sphere, its sine and cosine.
    phic0: f64,
    sinc0: f64,
    cosc0: f64,
    /// 2 · k₀ · the sphere's radius.
    r2: f64,
}

impl Sterea {
    pub(super) fn new(el: Ellipsoid, lat_0: f64, k_0: f64) -> Sterea {
        let phi0 = lat_0.to_radians();
        let (e, es) = (el.e, el.e * el.e);
        let sphi = phi0.sin();
        let rc = (1.0 - es).sqrt() / (1.0 - es * sphi * sphi);
        let cphi2 = phi0.cos().powi(2);
        let c = (1.0 + es * cphi2 * cphi2 / (1.0 - es)).sqrt();
        let phic0 = (sphi / c).asin();
        let ratexp = 0.5 * c * e;
        let k = (0.5 * phic0 + FRAC_PI_4).tan() / ((0.5 * phi0 + FRAC_PI_4).tan().powf(c) * srat(e * sphi, ratexp));
        let (sinc0, cosc0) = phic0.fast_sin_cos();
        Sterea { e, c, ratexp, k, phic0, sinc0, cosc0, r2: 2.0 * rc * k_0 * el.a }
    }
    #[inline]
    fn conformal_sin_cos(&self, phi: f64) -> (f64, f64) {
        let u = self.k * (0.5 * phi + FRAC_PI_4).tan().powf(self.c) * srat(self.e * phi.sin(), self.ratexp);
        // `chi = 2·atan(u) - π/2` => `sin(chi) = (u² - 1)/(u² + 1)`, `cos(chi) = 2u/(u² + 1)`.
        let u2 = u * u;
        let inv = 1.0 / (u2 + 1.0);
        ((u2 - 1.0) * inv, 2.0 * u * inv)
    }
    #[inline]
    fn forward_row(&self, (sl, cl): (f64, f64), (sinc, cosc): (f64, f64)) -> [f64; 2] {
        let k = self.r2 / (1.0 + self.sinc0 * sinc + self.cosc0 * cosc * cl);
        [k * cosc * sl, k * (self.cosc0 * sinc - self.sinc0 * cosc * cl)]
    }
    #[inline]
    pub(super) fn world_row_in(&self, sc: (f64, f64), y: f64, cells: &RowCells) -> [f64; 2] {
        let chi = cached_row_in(y, cells, || self.conformal_sin_cos(row_latitude(y)));
        self.forward_row(sc, chi)
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        self.forward_row((self.c * lam).fast_sin_cos(), self.conformal_sin_cos(phi))
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let rho = hypot_fast(x, y);
        let (chi, lam) = if rho != 0.0 {
            let t = rho / self.r2;
            let t2 = t * t;
            let inv = 1.0 / (1.0 + t2);
            let (sinc, cosc) = (2.0 * t * inv, (1.0 - t2) * inv);
            (
                (cosc * self.sinc0 + y * sinc * self.cosc0 / rho).asin(),
                (x * sinc).atan2(rho * self.cosc0 * cosc - y * self.sinc0 * sinc),
            )
        } else {
            (self.phic0, 0.0)
        };
        let num = ((0.5 * chi + FRAC_PI_4).tan() / self.k).powf(1.0 / self.c);
        let mut phi = chi;
        for _ in 0..20 {
            let next = 2.0 * (num * srat(self.e * phi.sin(), -0.5 * self.e)).atan() - FRAC_PI_2;
            let done = (next - phi).abs() < 1e-14;
            phi = next;
            if done {
                break;
            }
        }
        [lam / self.c, phi]
    }
}

/// Azimuthal equidistant: geodesic distance and azimuth from the origin, like PROJ's aeqd.
///
/// `world_row` and `inverse_approx`, for drawing, use Vincenty's series on the auxiliary sphere with the
/// origin's part computed once. They stay within a few millimetres of `Geodesic`, which takes about ten
/// times as long per point on wasm32.
#[derive(Debug)]
pub(super) struct Aeqd {
    f: f64,
    b: f64,
    /// The second eccentricity squared.
    ep2: f64,
    /// Sine and cosine of the origin's reduced latitude.
    origin: (f64, f64),
    lat_0: f64,
    /// Exact, also for points near the antipode, where the iteration of `forward_row` does not converge.
    geod: Geodesic,
    /// Distances from here (π·b) on are off the map, like d3's `clipAngle(180 − ε)`: the antipode's
    /// cut locus starts there (for an equatorial origin, the equator within f·180° of the antipode,
    /// which spreads over the outline), and segments into it would cut across the map.
    pub(super) max: f64,
}

/// Sine and cosine of the reduced latitude.
fn reduced_latitude(f: f64, (sin, cos): (f64, f64)) -> (f64, f64) {
    let sin = sin * (1.0 - f);
    let n = hypot(sin, cos);
    (sin / n, cos / n)
}

/// Sine and cosine of a turn of at most 0.02.
fn small_sin_cos(d: f64) -> (f64, f64) {
    let d2 = d * d;
    (d * (1.0 - d2 / 6.0 * (1.0 - d2 / 20.0)), 1.0 - d2 / 2.0 * (1.0 - d2 / 12.0 * (1.0 - d2 / 30.0)))
}

impl Aeqd {
    pub(super) fn new(el: Ellipsoid, lat_0: f64) -> Aeqd {
        let b = el.a * (1.0 - el.e * el.e).sqrt();
        let f = 1.0 - b / el.a;
        Aeqd {
            f,
            b,
            ep2: (el.a * el.a - b * b) / (b * b),
            origin: reduced_latitude(f, lat_0.to_radians().fast_sin_cos()),
            lat_0,
            geod: Geodesic::new(el.a, f),
            max: PI * b,
        }
    }

    /// Vincenty's A and B from the squared cosine of the geodesic's azimuth at the equator.
    fn series(&self, cos2_alpha: f64) -> (f64, f64) {
        let q = (1.0 + cos2_alpha * self.ep2).sqrt();
        let k = (q - 1.0) / (q + 1.0);
        let k2 = k * k;
        ((1.0 + k2 / 4.0 + k2 * k2 / 64.0) / (1.0 - k), k * (1.0 - 3.0 / 8.0 * k2))
    }

    /// Longitude on the auxiliary sphere less the longitude on the ellipsoid.
    fn longitude_excess(&self, sin_alpha: f64, cos2_alpha: f64, sigma: f64, (ss, cs): (f64, f64), c2m: f64) -> f64 {
        let c = self.f / 16.0 * cos2_alpha * (4.0 + self.f * (4.0 - 3.0 * cos2_alpha));
        (1.0 - c) * self.f * sin_alpha * (sigma + c * ss * (c2m + c * cs * (2.0 * c2m * c2m - 1.0)))
    }

    /// Vincenty's Δσ.
    fn arc_excess(b: f64, (ss, cs): (f64, f64), c2m: f64) -> f64 {
        let e = 2.0 * c2m * c2m - 1.0;
        b * ss * (c2m + b / 4.0 * (cs * e - b / 6.0 * c2m * (4.0 * ss * ss - 3.0) * (2.0 * e - 1.0)))
    }

    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        let (s, azi, _, _): (f64, f64, f64, f64) =
            self.geod.inverse(self.lat_0, 0.0, phi.to_degrees(), lam.to_degrees());
        if !(s < self.max) {
            return [f64::NAN; 2];
        }
        let (sin, cos) = azi.to_radians().fast_sin_cos();
        [s * sin, s * cos]
    }

    #[inline]
    pub(super) fn world_row_in(&self, lam: (f64, f64), y: f64, cells: &RowCells) -> [f64; 2] {
        let u2 = cached_row_in(y, cells, || reduced_latitude(self.f, mercator_sin_cos_val(y)));
        self.forward_reduced(lam, u2)
    }

    /// From the sines and cosines of the longitude and latitude.
    #[cfg(test)]
    pub(super) fn forward_row(&self, lam: (f64, f64), sc: (f64, f64)) -> [f64; 2] {
        self.forward_reduced(lam, reduced_latitude(self.f, sc))
    }

    /// From the sines and cosines of the longitude and the reduced latitude.
    fn forward_reduced(&self, (sin_lam, cos_lam): (f64, f64), (su2, cu2): (f64, f64)) -> [f64; 2] {
        let (su1, cu1) = self.origin;
        let (ss12, cc12) = (su1 * su2, cu1 * cu2);
        let (mut excess, mut sigma, mut last, mut change) = (0.0, 0.0, None, f64::INFINITY);
        for _ in 0..8 {
            let (sd, cd) = small_sin_cos(excess);
            let (so, co) = (sin_lam * cd + cos_lam * sd, cos_lam * cd - sin_lam * sd);
            let (x, y) = (cu2 * so, cu1 * su2 - su1 * cu2 * co);
            let (ss, cs) = (hypot(x, y), ss12 + cc12 * co);
            if ss < 1e-14 && cs > 0.0 {
                return [0.0; 2];
            }
            match last.replace((ss, cs)) {
                None => sigma = ss.atan2(cs),
                // A small turn from the last step, whose arcsine is cheaper.
                Some((ps, pc)) => {
                    let t: f64 = ss * pc - cs * ps;
                    if t.abs() > 0.02 {
                        break;
                    }
                    let t2 = t * t;
                    sigma += t * (1.0 + t2 / 6.0 * (1.0 + 0.45 * t2));
                }
            }
            if !(sigma < 3.05) {
                break;
            }
            let sin_alpha = cc12 * so / ss;
            let cos2_alpha = 1.0 - sin_alpha * sin_alpha;
            let c2m = if cos2_alpha > 1e-15 { cs - 2.0 * ss12 / cos2_alpha } else { 0.0 };
            let next = self.longitude_excess(sin_alpha, cos2_alpha, sigma, (ss, cs), c2m);
            // Steps shrink by about the same factor (some `f`, more near the antipode), so two tell the rest.
            let ratio = (next - excess) / change;
            change = next - excess;
            excess = next;
            if change.abs() < 1e-7 * ss * ss {
                excess += change * ratio;
                // Turn the point by what the last step changed.
                let (sd, cd) = small_sin_cos(excess);
                let (so, co) = (sin_lam * cd + cos_lam * sd, cos_lam * cd - sin_lam * sd);
                let (x, y) = (cu2 * so, cu1 * su2 - su1 * cu2 * co);
                let (ps, pc) = (ss, cs);
                let (ss, cs) = (hypot(x, y), ss12 + cc12 * co);
                sigma += ss * pc - cs * ps;
                let (a, b) = self.series(cos2_alpha);
                let k = self.b * a * (sigma - Self::arc_excess(b, (ss, cs), c2m)) / ss;
                return [x * k, y * k];
            }
        }
        self.forward(sin_lam.atan2(cos_lam), su2.atan2((1.0 - self.f) * cu2))
    }

    pub(super) fn contains(&self, [x, y]: [f64; 2]) -> bool {
        hypot(x, y) < self.max
    }

    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let s = hypot(x, y);
        if s < 1e-10 {
            return [0.0, self.lat_0.to_radians()];
        }
        if s >= self.max {
            return [f64::NAN; 2];
        }
        // Any geodesic shorter than `max` is the shortest one: no point on an oblate ellipsoid has its cut
        // locus nearer (the curvature is at most 1/b²).
        let (lat, lon): (f64, f64) = self.geod.direct(self.lat_0, 0.0, x.atan2(y).to_degrees(), s);
        [lon.to_radians(), lat.to_radians()]
    }

    /// `inverse` for drawing: Vincenty's series, within a few millimetres of `Geodesic`.
    pub(super) fn inverse_approx(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let s = hypot(x, y);
        if s < 1e-10 {
            return [0.0, self.lat_0.to_radians()];
        }
        if !s.is_finite() || s >= self.max {
            return [f64::NAN; 2];
        }
        // Near the edge an error is magnified on the way back.
        if s >= 2.9 * self.b || self.f > 1.0 / 280.0 {
            return self.inverse([x, y]);
        }
        let (su1, cu1) = self.origin;
        let (sa1, ca1) = (x / s, y / s);
        let sin_alpha = cu1 * sa1;
        let cos2_alpha = 1.0 - sin_alpha * sin_alpha;
        let (a, b) = self.series(cos2_alpha);
        // Twice the arc from the equator to the origin.
        let h = hypot(su1, cu1 * ca1);
        let (s1, c1) = if h > 0.0 { (su1 / h, cu1 * ca1 / h) } else { (0.0, 1.0) };
        let (s21, c21) = (2.0 * s1 * c1, c1 * c1 - s1 * s1);
        let base = s / (self.b * a);
        let (sin_base, cos_base) = base.fast_sin_cos();
        let (mut ss, mut cs, mut excess) = (sin_base, cos_base, 0.0f64);
        let mut c2m = c21 * cs - s21 * ss;
        for _ in 0..4 {
            let next = Self::arc_excess(b, (ss, cs), c2m);
            let done = (next - excess).abs() < 1e-13;
            excess = next;
            let (sd, cd) = small_sin_cos(excess);
            (ss, cs) = (sin_base * cd + cos_base * sd, cos_base * cd - sin_base * sd);
            c2m = c21 * cs - s21 * ss;
            if done {
                break;
            }
        }
        let t = su1 * ss - cu1 * cs * ca1;
        let phi = (su1 * cs + cu1 * ss * ca1).atan2((1.0 - self.f) * hypot(sin_alpha, t));
        let omega = (ss * sa1).atan2(cu1 * cs - su1 * ss * ca1);
        [omega - self.longitude_excess(sin_alpha, cos2_alpha, base + excess, (ss, cs), c2m), phi]
    }
}

/// Orthographic: the ellipsoid seen from infinitely far along the normal at the origin, as PROJ's
/// ortho. NaN on the far side.
#[derive(Debug)]
pub(super) struct Ortho {
    a: f64,
    es: f64,
    pub(super) lat_0: f64,
    sinph0: f64,
    cosph0: f64,
    /// The prime vertical radius at the origin (units of `a`).
    nu0: f64,
}

impl Ortho {
    pub(super) fn sphere_radius(&self) -> Option<f64> {
        (self.es == 0.0).then_some(self.a)
    }

    pub(super) fn new(el: Ellipsoid, lat_0: f64) -> Ortho {
        let (sinph0, cosph0) = lat_0.to_radians().fast_sin_cos();
        let es = el.e * el.e;
        Ortho { a: el.a, es, lat_0, sinph0, cosph0, nu0: 1.0 / (1.0 - es * sinph0 * sinph0).sqrt() }
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        self.forward_row(lam.fast_sin_cos(), phi.fast_sin_cos())
    }

    #[inline]
    pub(super) fn world_row_in(&self, lam: (f64, f64), y: f64, cells: &RowCells) -> [f64; 2] {
        self.forward_row(lam, cached_row_in(y, cells, || mercator_sin_cos_val(y)))
    }

    /// From the sines and cosines of the longitude and latitude.
    #[inline]
    fn forward_row(&self, (sinlam, coslam): (f64, f64), (sinphi, cosphi): (f64, f64)) -> [f64; 2] {
        // The surface's normal away from the viewer.
        if sinphi * self.sinph0 + cosphi * self.cosph0 * coslam < -1e-10 {
            return [f64::NAN; 2];
        }
        if self.es == 0.0 {
            return [self.a * cosphi * sinlam, self.a * (sinphi * self.cosph0 - cosphi * self.sinph0 * coslam)];
        }
        let nu = 1.0 / (1.0 - self.es * sinphi * sinphi).sqrt();
        [
            self.a * nu * cosphi * sinlam,
            self.a
                * (nu * (sinphi * self.cosph0 - cosphi * self.sinph0 * coslam)
                    + self.es * (self.nu0 * self.sinph0 - nu * sinphi) * self.cosph0),
        ]
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        // The nearer point of the ellipsoid (x² + y² + z²/(1 − e²) = 1, geocentric, units of `a`,
        // x toward the origin's meridian) on the line through the plane's point along the normal.
        let (x, y) = (x / self.a, y / self.a);
        let (s, c, w) = (self.sinph0, self.cosph0, 1.0 / (1.0 - self.es));
        let px = self.nu0 * c - y * s;
        let pz = self.nu0 * (1.0 - self.es) * s + y * c;
        let qa = c * c + w * s * s;
        let qb = 2.0 * (px * c + w * pz * s);
        let qc = px * px + x * x + w * pz * pz - 1.0;
        let det = qb * qb - 4.0 * qa * qc;
        if det < 0.0 {
            return [f64::NAN; 2];
        }
        let t = (-qb + det.sqrt()) / (2.0 * qa);
        let (gx, gz) = (px + t * c, pz + t * s);
        [x.atan2(gx), (w * gz).atan2(hypot(gx, x))]
    }
}
