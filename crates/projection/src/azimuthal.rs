use super::{Ellipsoid, LatitudeCache, cached_row, hypot, hypot_fast, row_latitude};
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
    pub(super) fn world_row(&self, sc: (f64, f64), y: f64, cache: &LatitudeCache) -> [f64; 2] {
        let (rho, _) = cached_row(y, cache, || (self.rho(row_latitude(y)), 0.0));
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
            let rho = self.el.a * (self.qp - self.pole * q).max(0.0).sqrt();
            let (sl, cl) = lam.fast_sin_cos();
            return [rho * sl, -self.pole * rho * cl];
        }
        let (sb, cb) = self.authalic_sin_cos(q);
        self.forward_row(lam.fast_sin_cos(), sb, cb)
    }
    #[inline]
    fn authalic_sin_cos(&self, q: f64) -> (f64, f64) {
        let sb = (q * self.inv_qp).clamp(-1.0, 1.0);
        (sb, (1.0 - sb * sb).max(0.0).sqrt())
    }
    #[inline]
    pub(super) fn world_row(&self, sc: (f64, f64), y: f64, cache: &LatitudeCache) -> [f64; 2] {
        let (sb, cb) = cached_row(y, cache, || self.authalic_sin_cos(self.el.q(row_latitude(y))));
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
    c: f64,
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
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        let u = self.k * (0.5 * phi + FRAC_PI_4).tan().powf(self.c) * srat(self.e * phi.sin(), self.ratexp);
        // `chi = 2·atan(u) - π/2` => `sin(chi) = (u² - 1)/(u² + 1)`, `cos(chi) = 2u/(u² + 1)`.
        let u2 = u * u;
        let inv = 1.0 / (u2 + 1.0);
        let (sinc, cosc) = ((u2 - 1.0) * inv, 2.0 * u * inv);
        let (sl, cl) = (self.c * lam).fast_sin_cos();
        let k = self.r2 / (1.0 + self.sinc0 * sinc + self.cosc0 * cosc * cl);
        [k * cosc * sl, k * (self.cosc0 * sinc - self.sinc0 * cosc * cl)]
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
#[derive(Debug)]
pub(super) struct Aeqd {
    geod: Geodesic,
    lat_0: f64,
    /// Distances from here (π·b) on are off the map, like d3's `clipAngle(180 − ε)`: the antipode's
    /// cut locus starts there (for an equatorial origin, the equator within f·180° of the antipode,
    /// which spreads over the outline), and segments into it would cut across the map.
    max: f64,
}

impl Aeqd {
    pub(super) fn new(el: Ellipsoid, lat_0: f64) -> Aeqd {
        let b = el.a * (1.0 - el.e * el.e).sqrt();
        Aeqd { geod: Geodesic::new(el.a, 1.0 - b / el.a), lat_0, max: PI * b }
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        let (s, azi, _, _): (f64, f64, f64, f64) =
            self.geod.inverse(self.lat_0, 0.0, phi.to_degrees(), lam.to_degrees());
        if s >= self.max {
            return [f64::NAN; 2];
        }
        let (sin, cos) = azi.to_radians().fast_sin_cos();
        [s * sin, s * cos]
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let s = hypot(x, y);
        if s < 1e-10 {
            return [0.0, self.lat_0.to_radians()];
        }
        if s >= self.max {
            return [f64::NAN; 2];
        }
        let (lat, lon): (f64, f64) = self.geod.direct(self.lat_0, 0.0, x.atan2(y).to_degrees(), s);
        // Past the antipode (the map's edge) the geodesic is no longer the shortest.
        let back: f64 = self.geod.inverse(self.lat_0, 0.0, lat, lon);
        if (back - s).abs() > 1e-3 {
            return [f64::NAN; 2];
        }
        [lon.to_radians(), lat.to_radians()]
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
    pub(super) fn new(el: Ellipsoid, lat_0: f64) -> Ortho {
        let (sinph0, cosph0) = lat_0.to_radians().fast_sin_cos();
        let es = el.e * el.e;
        Ortho { a: el.a, es, lat_0, sinph0, cosph0, nu0: 1.0 / (1.0 - es * sinph0 * sinph0).sqrt() }
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        let (sinphi, cosphi) = phi.fast_sin_cos();
        let (sinlam, coslam) = lam.fast_sin_cos();
        // The surface's normal away from the viewer.
        if sinphi * self.sinph0 + cosphi * self.cosph0 * coslam < -1e-10 {
            return [f64::NAN; 2];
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
