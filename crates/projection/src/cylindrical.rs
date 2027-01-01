use super::{Ellipsoid, Error, Meridian, RowCells, cached_row_in, row_latitude, unsupported};
use crate::trig::FastSinCos;
use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};

/// Mercator (variant A with `k_0`, B and C with `lat_ts`).
#[derive(Debug)]
pub(super) struct Merc {
    el: Ellipsoid,
    ak: f64,
    inv_ak: f64,
}

impl Merc {
    pub(super) fn new(el: Ellipsoid, lat_ts: Option<f64>, k_0: f64) -> Merc {
        let k = lat_ts.map_or(k_0, |t| el.m(t.to_radians()));
        let ak = el.a * k;
        Merc { el, ak, inv_ak: 1.0 / ak }
    }
    #[inline]
    fn y_at(&self, phi: f64) -> f64 {
        self.ak * self.el.taup(phi.tan()).asinh()
    }
    #[inline]
    pub(super) fn world_row_in(&self, lam: f64, y: f64, cells: &RowCells) -> [f64; 2] {
        let (cy, _) = cached_row_in(y, cells, || (self.y_at(row_latitude(y)), 0.0));
        [self.ak * lam, cy]
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        [self.ak * lam, self.y_at(phi)]
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        [x * self.inv_ak, self.el.tau((y * self.inv_ak).sinh()).atan()]
    }
}

/// Hotine oblique Mercator (variant A: `u` from the natural origin, B: from the center), as
/// PROJ's omerc.
#[derive(Debug)]
pub(super) struct Omerc {
    el: Ellipsoid,
    b: f64,
    /// A / B and B / A (units of `a`).
    arb: f64,
    bra: f64,
    e: f64,
    singam: f64,
    cosgam: f64,
    sinrot: f64,
    cosrot: f64,
    u_0: f64,
    v_pole_n: f64,
    v_pole_s: f64,
    /// The longitude of the origin (radians), which longitudes are measured from.
    pub(super) lam0: f64,
}

impl Omerc {
    pub(super) fn new(
        el: Ellipsoid,
        lat_0: f64,
        lonc: f64,
        alpha: f64,
        gamma: f64,
        k_0: f64,
        no_uoff: bool,
    ) -> Result<Omerc, Error> {
        let phi0 = lat_0.to_radians();
        if (phi0.abs() - FRAC_PI_2).abs() <= 1e-10 {
            return Err(unsupported("omerc centered on a pole"));
        }
        let es = el.e * el.e;
        let com = (1.0 - es).sqrt();
        let (b, a, e, d, f) = if phi0.abs() > 1e-10 {
            let (sinph0, cosph0) = phi0.fast_sin_cos();
            let con = 1.0 - es * sinph0 * sinph0;
            let b = (1.0 + es * cosph0.powi(4) / (1.0 - es)).sqrt();
            let d = b * com / (cosph0 * con.sqrt());
            let f = d + (d * d - 1.0).max(0.0).sqrt().copysign(phi0);
            (b, b * k_0 * com / con, f * el.t(phi0).powf(b), d, f)
        } else {
            (1.0 / com, k_0, 1.0, 1.0, 1.0)
        };
        let (alpha_c, gamma) = (alpha.to_radians(), gamma.to_radians());
        let gamma0 = (alpha_c.sin() / d).clamp(-1.0, 1.0).asin();
        let lam0 = lonc.to_radians() - (0.5 * (f - 1.0 / f) * gamma0.tan()).clamp(-1.0, 1.0).asin() / b;
        let arb = a / b;
        let u_0 = if no_uoff { 0.0 } else { (arb * ((d * d - 1.0).max(0.0).sqrt() / alpha_c.cos()).atan()).abs() };
        Ok(Omerc {
            el,
            b,
            arb,
            bra: 1.0 / arb,
            e,
            singam: gamma0.sin(),
            cosgam: gamma0.cos(),
            sinrot: gamma.sin(),
            cosrot: gamma.cos(),
            u_0: if phi0 < 0.0 { -u_0 } else { u_0 },
            v_pole_n: arb * (FRAC_PI_4 - 0.5 * gamma0).tan().ln(),
            v_pole_s: arb * (FRAC_PI_4 + 0.5 * gamma0).tan().ln(),
            lam0,
        })
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        let (u, v) = if (phi.abs() - FRAC_PI_2).abs() > 1e-10 {
            let q = self.e / self.el.t(phi).powf(self.b);
            let (s, t) = (0.5 * (q - 1.0 / q), 0.5 * (q + 1.0 / q));
            let (vv, cos) = (self.b * lam).fast_sin_cos();
            let uu = (s * self.singam - vv * self.cosgam) / t;
            // The oblique system's poles.
            if (uu.abs() - 1.0).abs() < 1e-10 {
                return [f64::NAN; 2];
            }
            let u = if cos.abs() < 1e-7 {
                self.arb * self.b * lam
            } else {
                self.arb * (s * self.cosgam + vv * self.singam).atan2(cos)
            };
            (u, 0.5 * self.arb * ((1.0 - uu) / (1.0 + uu)).ln())
        } else {
            (self.arb * phi, if phi > 0.0 { self.v_pole_n } else { self.v_pole_s })
        };
        let u = u - self.u_0;
        [self.el.a * (v * self.cosrot + u * self.sinrot), self.el.a * (u * self.cosrot - v * self.sinrot)]
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let (x, y) = (x / self.el.a, y / self.el.a);
        let v = x * self.cosrot - y * self.sinrot;
        let u = y * self.cosrot + x * self.sinrot + self.u_0;
        let qp = (-self.bra * v).exp();
        if qp == 0.0 {
            return [f64::NAN; 2];
        }
        let (sp, tp) = (0.5 * (qp - 1.0 / qp), 0.5 * (qp + 1.0 / qp));
        let (vp, cp) = (self.bra * u).fast_sin_cos();
        let up = (vp * self.cosgam + sp * self.singam) / tp;
        if (up.abs() - 1.0).abs() < 1e-10 {
            return [0.0, FRAC_PI_2.copysign(up)];
        }
        let t = self.e / ((1.0 + up) / (1.0 - up)).sqrt();
        [-(sp * self.cosgam - vp * self.singam).atan2(cp) / self.b, self.el.phi_from_t(t.powf(1.0 / self.b))]
    }
}

/// Equidistant cylindrical (plate carrée with a standard parallel): parallels true to scale on the
/// standard one, meridians true to scale (EPSG's ellipsoidal form, as PROJ's eqc).
#[derive(Debug)]
pub(super) struct Eqc {
    /// The radius of the standard parallel.
    rc: f64,
    m: Meridian,
    /// Meridian arc to the origin's latitude.
    m0: f64,
}

impl Eqc {
    pub(super) fn new(el: Ellipsoid, lat_ts: f64, lat_0: f64) -> Result<Eqc, Error> {
        let rc = el.a * el.m(lat_ts.to_radians());
        if rc <= 0.0 {
            return Err(unsupported("eqc with a standard parallel at a pole"));
        }
        let m = Meridian::new(el);
        Ok(Eqc { rc, m, m0: m.arc(lat_0.to_radians()) })
    }
    #[inline]
    fn y_at(&self, phi: f64) -> f64 {
        self.m.arc(phi) - self.m0
    }
    #[inline]
    pub(super) fn world_row_in(&self, lam: f64, y: f64, cells: &RowCells) -> [f64; 2] {
        let (cy, _) = cached_row_in(y, cells, || (self.y_at(row_latitude(y)), 0.0));
        [self.rc * lam, cy]
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        [self.rc * lam, self.y_at(phi)]
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let (lam, phi) = (x / self.rc, self.m.phi(y + self.m0));
        // Past the outline.
        if lam.abs() > PI + 1e-9 || phi.abs() > FRAC_PI_2 + 1e-9 {
            return [f64::NAN; 2];
        }
        [lam, phi]
    }
}

/// Cassini-Soldner (EPSG's series on the ellipsoid, exact on the sphere), as PROJ's cass. A local
/// projection: the series diverge far from the central meridian.
#[derive(Debug)]
pub(super) struct Cass {
    el: Ellipsoid,
    m: Meridian,
    phi0: f64,
    /// Meridian arc to the origin's latitude.
    m0: f64,
}

impl Cass {
    pub(super) fn new(el: Ellipsoid, lat_0: f64) -> Cass {
        let (m, phi0) = (Meridian::new(el), lat_0.to_radians());
        Cass { el, m, phi0, m0: m.arc(phi0) }
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        let a = self.el.a;
        if self.el.e == 0.0 {
            let (sp, cp) = phi.fast_sin_cos();
            let (sl, cl) = lam.fast_sin_cos();
            let x = (cp * sl).asin();
            return [a * x, a * ((sp / cp).atan2(cl) - self.phi0)];
        }
        let es = self.el.e * self.el.e;
        let (s, c) = phi.fast_sin_cos();
        let nu = a / (1.0 - es * s * s).sqrt();
        let tn = s / c;
        let t = tn * tn;
        let aa = lam * c;
        let cc = es * c * c / (1.0 - es);
        let a2 = aa * aa;
        [
            nu * aa * (1.0 - a2 * t * (1.0 / 6.0 + (8.0 - t + 8.0 * cc) * a2 / 120.0)),
            self.m.arc(phi) - self.m0 + nu * tn * a2 * (0.5 + (5.0 - t + 6.0 * cc) * a2 / 24.0),
        ]
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let a = self.el.a;
        if self.el.e == 0.0 {
            let (x, d) = (x / a, y / a + self.phi0);
            let (sx, cx) = x.fast_sin_cos();
            let (sd, cd) = d.fast_sin_cos();
            return [(sx / cx).atan2(cd), (sd * cx).asin()];
        }
        let es = self.el.e * self.el.e;
        let phi1 = self.m.phi(self.m0 + y);
        let (s, c) = phi1.fast_sin_cos();
        let tn = s / c;
        let t = tn * tn;
        let w = 1.0 - es * s * s;
        let nu = a / w.sqrt();
        let rho = a * (1.0 - es) / (w * w.sqrt());
        let d = x / nu;
        let d2 = d * d;
        [
            d * (1.0 + t * d2 * (-1.0 / 3.0 + (1.0 + 3.0 * t) * d2 / 15.0)) / c,
            phi1 - nu * tn / rho * d2 * (0.5 - (1.0 + 3.0 * t) * d2 / 24.0),
        ]
    }
}

/// Lambert cylindrical equal-area (Snyder ch. 10).
#[derive(Debug)]
pub(super) struct Cea {
    el: Ellipsoid,
    ak: f64,
    inv_ak: f64,
    y_scale: f64,
    inv_y_scale: f64,
    qp: f64,
}

impl Cea {
    pub(super) fn new(el: Ellipsoid, lat_ts: f64) -> Cea {
        let k0 = el.m(lat_ts.to_radians());
        let ak = el.a * k0;
        let y_scale = el.a / (2.0 * k0);
        Cea { el, ak, inv_ak: 1.0 / ak, y_scale, inv_y_scale: 1.0 / y_scale, qp: el.q(FRAC_PI_2) }
    }
    #[inline]
    fn y_at(&self, phi: f64) -> f64 {
        self.y_scale * self.el.q(phi)
    }
    #[inline]
    pub(super) fn world_row_in(&self, lam: f64, y: f64, cells: &RowCells) -> [f64; 2] {
        let (cy, _) = cached_row_in(y, cells, || (self.y_at(row_latitude(y)), 0.0));
        [self.ak * lam, cy]
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        [self.ak * lam, self.y_at(phi)]
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let q = y * self.inv_y_scale;
        if q.abs() > self.qp + 1e-12 {
            return [f64::NAN; 2];
        }
        [x * self.inv_ak, self.el.phi_from_q(q.clamp(-self.qp, self.qp))]
    }
}

/// Miller cylindrical, spherical.
#[derive(Debug)]
pub(super) struct Mill {
    pub(super) a: f64,
}

impl Mill {
    #[inline]
    fn y_at(&self, phi: f64) -> f64 {
        self.a * 1.25 * (FRAC_PI_4 + 0.4 * phi).tan().ln()
    }
    #[inline]
    pub(super) fn world_row_in(&self, lam: f64, y: f64, cells: &RowCells) -> [f64; 2] {
        let (cy, _) = cached_row_in(y, cells, || (self.y_at(row_latitude(y)), 0.0));
        [self.a * lam, cy]
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        [self.a * lam, self.y_at(phi)]
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let phi = 2.5 * ((0.8 * y / self.a).exp().atan() - FRAC_PI_4);
        [x / self.a, if phi.abs() <= FRAC_PI_2 { phi } else { f64::NAN }]
    }
}
