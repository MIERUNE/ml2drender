use super::{Ellipsoid, Error, Meridian, RowCells, cached_row_in, hypot, hypot_fast, row_latitude, unsupported};
use crate::trig::FastSinCos;
use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};

/// Lambert conformal conic (1SP: `lat_1` = `lat_2` = `lat_0` with `k_0`; 2SP), Snyder ch. 15.
#[derive(Debug)]
pub(super) struct Lcc {
    el: Ellipsoid,
    pub(super) n: f64,
    inv_n: f64,
    /// a·k₀·F.
    af: f64,
    inv_af: f64,
    rho0: f64,
}

impl Lcc {
    pub(super) fn new(el: Ellipsoid, lat_0: f64, lat_1: f64, lat_2: f64, k_0: f64) -> Lcc {
        let [phi0, phi1, phi2] = [lat_0, lat_1, lat_2].map(f64::to_radians);
        let (m1, t1) = (el.m(phi1), el.t(phi1));
        let n = if (phi1 - phi2).abs() > 1e-10 {
            (m1.ln() - el.m(phi2).ln()) / (t1.ln() - el.t(phi2).ln())
        } else {
            phi1.sin()
        };
        let af = el.a * k_0 * m1 / (n * t1.powf(n));
        Lcc { el, n, inv_n: 1.0 / n, af, inv_af: 1.0 / af, rho0: af * el.t(phi0).powf(n) }
    }
    #[inline]
    fn rho(&self, phi: f64) -> f64 {
        self.af * self.el.t(phi).powf(self.n)
    }
    #[inline]
    pub(super) fn world_row_in(&self, sc: (f64, f64), y: f64, cells: &RowCells) -> [f64; 2] {
        let (rho, _) = cached_row_in(y, cells, || (self.rho(row_latitude(y)), 0.0));
        self.forward_row(sc, rho)
    }
    #[inline]
    fn forward_row(&self, (st, ct): (f64, f64), rho: f64) -> [f64; 2] {
        [rho * st, self.rho0 - rho * ct]
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        self.forward_row((self.n * lam).fast_sin_cos(), self.rho(phi))
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let s = self.n.signum();
        let dy = self.rho0 - y;
        let theta = (s * x).atan2(s * dy);
        let lam = theta * self.inv_n;
        // Points in the cone's gap (beyond lon_0 ± 180°) are off the map.
        if lam.abs() > std::f64::consts::PI {
            return [f64::NAN; 2];
        }
        let rho = s * hypot_fast(x, dy);
        [lam, self.el.phi_from_t((rho * self.inv_af).powf(self.inv_n))]
    }
}

/// Albers equal-area conic (1SP: `lat_1` = `lat_2`; 2SP), Snyder ch. 14, as PROJ's aea.
#[derive(Debug)]
pub(super) struct Aea {
    el: Ellipsoid,
    pub(super) n: f64,
    inv_n: f64,
    a_over_n: f64,
    n_over_a: f64,
    c: f64,
    /// q at the pole.
    qp: f64,
    rho0: f64,
}

impl Aea {
    pub(super) fn new(el: Ellipsoid, lat_0: f64, lat_1: f64, lat_2: f64) -> Result<Aea, Error> {
        let [phi0, phi1, phi2] = [lat_0, lat_1, lat_2].map(f64::to_radians);
        if (phi1 + phi2).abs() < 1e-10 || phi1.abs().max(phi2.abs()) > FRAC_PI_2 {
            return Err(unsupported("aea standard parallels opposite about the equator or past a pole"));
        }
        let (m1, q1) = (el.m(phi1), el.q(phi1));
        let n = if (phi1 - phi2).abs() >= 1e-10 {
            let m2 = el.m(phi2);
            (m1 * m1 - m2 * m2) / (el.q(phi2) - q1)
        } else {
            phi1.sin()
        };
        let c = m1 * m1 + n * q1;
        let mut aea = Aea { el, n, inv_n: 1.0 / n, a_over_n: el.a / n, n_over_a: n / el.a, c, qp: el.qp, rho0: 0.0 };
        aea.rho0 = aea.rho(phi0);
        Ok(aea)
    }
    /// NaN where the cone does not reach (a pole beyond a cone near it).
    #[inline]
    fn rho(&self, phi: f64) -> f64 {
        self.a_over_n * (self.c - self.n * self.el.q(phi)).sqrt()
    }
    #[inline]
    pub(super) fn world_row_in(&self, sc: (f64, f64), y: f64, cells: &RowCells) -> [f64; 2] {
        let (rho, _) = cached_row_in(y, cells, || (self.rho(row_latitude(y)), 0.0));
        self.forward_row(sc, rho)
    }
    #[inline]
    fn forward_row(&self, (st, ct): (f64, f64), rho: f64) -> [f64; 2] {
        [rho * st, self.rho0 - rho * ct]
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        self.forward_row((self.n * lam).fast_sin_cos(), self.rho(phi))
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let s = self.n.signum();
        let dy = self.rho0 - y;
        let theta = (s * x).atan2(s * dy);
        let lam = theta * self.inv_n;
        // Points in the cone's gap (beyond lon_0 ± 180°) are off the map.
        if lam.abs() > PI {
            return [f64::NAN; 2];
        }
        let r = hypot_fast(x, dy) * self.n_over_a;
        let q = (self.c - r * r) * self.inv_n;
        let phi = if (self.qp - q.abs()).abs() > 1e-7 { self.el.phi_from_q(q) } else { FRAC_PI_2.copysign(q) };
        [lam, phi]
    }
}

/// Krovak, north orientated (EPSG's 1041, PROJ's krovak): a Lambert conic on the Gauss conformal
/// sphere in an oblique aspect. The false origin applies after the axes are turned to east and
/// north, as in PROJ (both are 0 in S-JTSK).
#[derive(Debug)]
pub(super) struct Krovak {
    e: f64,
    b: f64,
    t0: f64,
    /// sin and cos of the co-latitude of the cone axis.
    sin_a: f64,
    cos_a: f64,
    /// sin of the pseudo standard parallel, `tan^n(π/4 + φP/2)`, and r₀.
    n: f64,
    tan_p: f64,
    r0: f64,
}

impl Krovak {
    pub(super) fn new(el: Ellipsoid, lat_0: f64, alpha: f64, lat_ts: f64, k_0: f64) -> Krovak {
        let (phi_c, phi_p) = (lat_0.to_radians(), lat_ts.to_radians());
        let (e, es) = (el.e, el.e * el.e);
        let sc = phi_c.sin();
        let a = el.a * (1.0 - es).sqrt() / (1.0 - es * sc * sc);
        let b = (1.0 + es * phi_c.cos().powi(4) / (1.0 - es)).sqrt();
        let g0 = (sc / b).asin();
        let t0 = (FRAC_PI_4 + g0 / 2.0).tan() * ((1.0 + e * sc) / (1.0 - e * sc)).powf(e * b / 2.0)
            / (FRAC_PI_4 + phi_c / 2.0).tan().powf(b);
        let n = phi_p.sin();
        let (sin_a, cos_a) = alpha.to_radians().fast_sin_cos();
        let tan_p = (FRAC_PI_4 + phi_p / 2.0).tan().powf(n);
        Krovak { e, b, t0, sin_a, cos_a, n, tan_p, r0: k_0 * a / phi_p.tan() }
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        let es = self.e * phi.sin();
        let u = 2.0
            * ((self.t0 * (phi / 2.0 + FRAC_PI_4).tan().powf(self.b)
                / ((1.0 + es) / (1.0 - es)).powf(self.e * self.b / 2.0))
            .atan()
                - FRAC_PI_4);
        let (su, cu) = u.fast_sin_cos();
        let (sv, cv) = (-self.b * lam).fast_sin_cos();
        let st = (self.cos_a * su + self.sin_a * cu * cv).clamp(-1.0, 1.0);
        let t = st.asin();
        let ct = (1.0 - st * st).sqrt();
        let d = (cu * sv / ct).asin();
        let (sth, cth) = (self.n * d).fast_sin_cos();
        let r = self.r0 * self.tan_p / (t / 2.0 + FRAC_PI_4).tan().powf(self.n);
        // Southing and westing, turned to easting and northing.
        [-r * sth, -r * cth]
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let (xp, yp) = (-y, -x);
        let r = hypot(xp, yp);
        let d = yp.atan2(xp) / self.n;
        let t = 2.0 * (((self.r0 / r).powf(1.0 / self.n) * self.tan_p.powf(1.0 / self.n)).atan() - FRAC_PI_4);
        let (st, ct) = t.fast_sin_cos();
        let (sd, cd) = d.fast_sin_cos();
        let su = (self.cos_a * st - self.sin_a * ct * cd).clamp(-1.0, 1.0);
        let u = su.asin();
        let cu = (1.0 - su * su).sqrt();
        let v = (ct * sd / cu).asin();
        let k = self.t0.powf(-1.0 / self.b) * (u / 2.0 + FRAC_PI_4).tan().powf(1.0 / self.b);
        let mut phi = u;
        for _ in 0..30 {
            let es = self.e * phi.sin();
            let next = 2.0 * ((k * ((1.0 + es) / (1.0 - es)).powf(self.e / 2.0)).atan() - FRAC_PI_4);
            let done = (next - phi).abs() < 1e-14;
            phi = next;
            if done {
                break;
            }
        }
        [-v / self.b, phi]
    }
}

/// Equidistant conic, Snyder ch. 16.
#[derive(Debug)]
pub(super) struct Eqdc {
    m: Meridian,
    pub(super) n: f64,
    /// a·G of Snyder, and ρ₀.
    ag: f64,
    rho0: f64,
}

impl Eqdc {
    pub(super) fn new(el: Ellipsoid, lat_0: f64, lat_1: f64, lat_2: f64) -> Eqdc {
        let [phi0, phi1, phi2] = [lat_0, lat_1, lat_2].map(f64::to_radians);
        let m = Meridian::new(el);
        let m1 = el.m(phi1);
        let n = if (phi1 - phi2).abs() > 1e-10 {
            el.a * (m1 - el.m(phi2)) / (m.arc(phi2) - m.arc(phi1))
        } else {
            phi1.sin()
        };
        let ag = el.a * m1 / n + m.arc(phi1);
        Eqdc { m, n, ag, rho0: ag - m.arc(phi0) }
    }
    #[inline]
    fn rho(&self, phi: f64) -> f64 {
        self.ag - self.m.arc(phi)
    }
    #[inline]
    pub(super) fn world_row_in(&self, sc: (f64, f64), y: f64, cells: &RowCells) -> [f64; 2] {
        let (rho, _) = cached_row_in(y, cells, || (self.rho(row_latitude(y)), 0.0));
        self.forward_row(sc, rho)
    }
    #[inline]
    fn forward_row(&self, (st, ct): (f64, f64), rho: f64) -> [f64; 2] {
        [rho * st, self.rho0 - rho * ct]
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        self.forward_row((self.n * lam).fast_sin_cos(), self.rho(phi))
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let dy = self.rho0 - y;
        let s = self.n.signum();
        let rho = s * hypot(x, dy);
        let theta = (s * x).atan2(s * dy);
        let phi = self.m.phi(self.ag - rho);
        if (theta / self.n).abs() > PI || phi.abs() > FRAC_PI_2 {
            return [f64::NAN; 2];
        }
        [theta / self.n, phi]
    }
}

/// American polyconic, Snyder ch. 18 (as PROJ).
#[derive(Debug)]
pub(super) struct Poly {
    el: Ellipsoid,
    m: Meridian,
    m0: f64,
}

impl Poly {
    pub(super) fn new(el: Ellipsoid, lat_0: f64) -> Poly {
        let m = Meridian::new(el);
        Poly { el, m, m0: m.arc(lat_0.to_radians()) }
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        if phi.abs() <= 1e-10 {
            return [self.el.a * lam, -self.m0];
        }
        let (s, c) = phi.fast_sin_cos();
        // ν·cot φ: the radius of the parallel's cone, over a.
        let ms = c / ((1.0 - self.el.e2 * s * s).sqrt() * s);
        let (se, ce) = (lam * s).fast_sin_cos();
        [self.el.a * ms * se, self.m.arc(phi) - self.m0 + self.el.a * ms * (1.0 - ce)]
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        // Snyder 18-17 (in units of a), Newton's method on φ.
        let es = self.el.e * self.el.e;
        let (x, y) = (x / self.el.a, (y + self.m0) / self.el.a);
        if y.abs() <= 1e-10 {
            return [x, 0.0];
        }
        let r = x * x + y * y;
        let mut phi = y;
        for _ in 0..20 {
            let (s, c) = phi.fast_sin_cos();
            let w = (1.0 - es * s * s).sqrt();
            let cc = s * w / c;
            let ml = self.m.arc(phi) / self.el.a;
            let mlb = ml * ml + r;
            let mlp = (1.0 - es) / w.powi(3);
            let d = (2.0 * ml + cc * mlb - 2.0 * y * (cc * ml + 1.0))
                / (es * s * c * (mlb - 2.0 * y * ml) / cc + 2.0 * (y - ml) * (cc * mlp - 1.0 / (s * c)) - 2.0 * mlp);
            phi += d;
            if !d.is_finite() {
                return [f64::NAN; 2];
            }
            if d.abs() <= 1e-12 {
                let s = phi.sin();
                return [(x * phi.tan() * (1.0 - es * s * s).sqrt()).asin() / s, phi];
            }
        }
        [f64::NAN; 2]
    }
}
