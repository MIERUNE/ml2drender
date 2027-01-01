use super::hypot;
use crate::trig::FastSinCos;
use std::f64::consts::{FRAC_PI_2, FRAC_PI_4};

#[derive(Debug, Clone, Copy)]
pub(super) struct Ellipsoid {
    pub(super) a: f64,
    pub(super) e: f64,
    pub(super) e2: f64,
    pub(super) e2m: f64,
    inv_e: f64,
    pub(super) qp: f64,
    pub(super) inv_qp: f64,
    /// Snyder/PROJ authalic-to-geodetic series coefficients (sin 2β, sin 4β, sin 6β).
    auth: [f64; 3],
}

#[inline(always)]
pub(super) fn hypot_fast(x: f64, y: f64) -> f64 {
    if x.abs().max(y.abs()) < 1e150 { (x * x + y * y).sqrt() } else { hypot(x, y) }
}

impl Ellipsoid {
    pub(super) fn new(a: f64, e: f64) -> Ellipsoid {
        let e2 = e * e;
        let e2m = 1.0 - e2;
        let inv_e = if e == 0.0 { 0.0 } else { 1.0 / e };
        let qp = if e == 0.0 { 2.0 } else { e2m * (1.0 / e2m + e.atanh() * inv_e) };
        let e4 = e2 * e2;
        let e6 = e4 * e2;
        let auth = [
            e2 / 3.0 + 31.0 * e4 / 180.0 + 517.0 * e6 / 5040.0,
            23.0 * e4 / 360.0 + 251.0 * e6 / 3780.0,
            761.0 * e6 / 45360.0,
        ];
        Ellipsoid { a, e, e2, e2m, inv_e, qp, inv_qp: 1.0 / qp, auth }
    }

    /// τ′, the tangent of the conformal latitude, from τ = tan φ (Karney 2011).
    #[inline]
    pub(super) fn taup(&self, tau: f64) -> f64 {
        if self.e == 0.0 {
            return tau;
        }
        let ht = hypot_fast(tau, 1.0);
        let s = (self.e * (self.e * tau / ht).atanh()).sinh();
        tau * hypot_fast(s, 1.0) - s * ht
    }

    /// τ from τ′ by Newton's method (Karney 2011, eq. 19–21).
    #[inline]
    pub(super) fn tau(&self, taup: f64) -> f64 {
        if self.e == 0.0 {
            return taup;
        }
        let e2m = self.e2m;
        let mut tau = taup / e2m;
        for _ in 0..5 {
            let tp = self.taup(tau);
            let d = (taup - tp) / hypot_fast(tp, 1.0) * (1.0 + e2m * tau * tau) / (e2m * hypot_fast(tau, 1.0));
            tau += d;
            if d.abs() < 1e-14 * tau.abs().max(1.0) {
                break;
            }
        }
        tau
    }

    /// `tan(π/4 − χ/2)` for the conformal latitude χ of `phi` (Snyder's t).
    #[inline]
    pub(super) fn t(&self, phi: f64) -> f64 {
        let s = self.e * phi.sin();
        (FRAC_PI_4 - phi / 2.0).tan() / ((1.0 - s) / (1.0 + s)).powf(self.e / 2.0)
    }

    /// The latitude whose Snyder's t is `t`.
    /// Uses `tan(π/2 - 2·atan(t)) = (1 - t²) / (2t)` to avoid two trig calls.
    #[inline]
    pub(super) fn phi_from_t(&self, t: f64) -> f64 {
        if t == 0.0 {
            return FRAC_PI_2;
        }
        self.tau((1.0 - t * t) / (2.0 * t)).atan()
    }

    /// `cos φ / √(1 − e² sin² φ)` (Snyder's m).
    #[inline]
    pub(super) fn m(&self, phi: f64) -> f64 {
        let (s, c) = phi.fast_sin_cos();
        c / (1.0 - self.e2 * s * s).sqrt()
    }

    /// Snyder's q, for the authalic latitude.
    #[inline]
    pub(super) fn q(&self, phi: f64) -> f64 {
        let s = phi.sin();
        if self.e == 0.0 {
            return 2.0 * s;
        }
        let es = self.e * s;
        self.e2m * (s / (1.0 - es * es) + es.atanh() * self.inv_e)
    }

    /// The latitude whose q is `q` (Snyder eq. 3-16); NaN past the poles.
    #[inline]
    pub(super) fn phi_from_q(&self, q: f64) -> f64 {
        if (q.abs() - self.qp).abs() < 1e-12 {
            return FRAC_PI_2.copysign(q);
        }
        let sb = q * self.inv_qp;
        if sb.abs() > 1.0 || !sb.is_finite() {
            return f64::NAN;
        }
        let beta = sb.asin();
        if self.e == 0.0 {
            return beta;
        }
        // 3-term authalic series starts within ~1e-10 rad on WGS84, so 1 Newton step reaches < 1e-15.
        let cb = (1.0 - sb * sb).sqrt();
        let s2 = 2.0 * sb * cb;
        let c2 = 1.0 - 2.0 * sb * sb;
        let s4 = 2.0 * s2 * c2;
        let s6 = s2 * (4.0 * c2 * c2 - 1.0);
        let mut phi = beta + self.auth[0] * s2 + self.auth[1] * s4 + self.auth[2] * s6;
        let q_e2m = q / self.e2m;
        for _ in 0..10 {
            let (s, c) = phi.fast_sin_cos();
            let es = self.e * s;
            let w = 1.0 - es * es;
            let d = w * w / (2.0 * c) * (q_e2m - s / w - es.atanh() * self.inv_e);
            phi += d;
            if d.abs() < 1e-14 {
                break;
            }
        }
        phi
    }
}

/// Meridian arc length from the equator: Helmert's series in the third flattening to n⁴ (well
/// under a micrometre on the Earth), and its inverse.
#[derive(Debug, Clone, Copy)]
pub(super) struct Meridian {
    /// The rectifying radius.
    pub(super) r: f64,
    fwd: [f64; 4],
    inv: [f64; 4],
}

impl Meridian {
    pub(super) fn new(el: Ellipsoid) -> Meridian {
        let f = 1.0 - (1.0 - el.e * el.e).sqrt();
        let n = f / (2.0 - f);
        let [n2, n3, n4] = [n * n, n.powi(3), n.powi(4)];
        Meridian {
            r: el.a / (1.0 + n) * (1.0 + n2 / 4.0 + n4 / 64.0),
            fwd: [
                -1.5 * n + 9.0 * n3 / 16.0,
                15.0 * n2 / 16.0 - 15.0 * n4 / 32.0,
                -35.0 * n3 / 48.0,
                315.0 * n4 / 512.0,
            ],
            inv: [
                1.5 * n - 27.0 * n3 / 32.0,
                21.0 * n2 / 16.0 - 55.0 * n4 / 32.0,
                151.0 * n3 / 96.0,
                1097.0 * n4 / 512.0,
            ],
        }
    }
    #[inline]
    pub(super) fn series(c: &[f64; 4], x: f64) -> f64 {
        // Clenshaw recurrence for Σ c[k]·sin(2(k+1)x): one sin/cos instead of four.
        let (s2, c2) = (2.0 * x).fast_sin_cos();
        let k = 2.0 * c2;
        let b3 = c[3];
        let b2 = c[2] + k * b3;
        let b1 = c[1] + k * b2 - b3;
        let b0 = c[0] + k * b1 - b2;
        x + b0 * s2
    }
    pub(super) fn arc(&self, phi: f64) -> f64 {
        self.r * Self::series(&self.fwd, phi)
    }
    pub(super) fn phi(&self, arc: f64) -> f64 {
        Self::series(&self.inv, arc / self.r)
    }
}
