use super::{Ellipsoid, Meridian, RowCells, cached_row_in, hypot, row_latitude, within_outline};
use crate::trig::FastSinCos;
use std::f64::consts::{FRAC_PI_2, PI};

/// Equal Earth (Šavrič et al. 2018), on the authalic sphere of the ellipsoid like PROJ.
#[derive(Debug)]
pub(super) struct EqEarth {
    el: Ellipsoid,
    qp: f64,
    rq: f64,
    inv_rq: f64,
}

const EQ_A: [f64; 4] = [1.340264, -0.081106, 0.000893, 0.003796];
const EQ_M: f64 = 0.866_025_403_784_438_6; // √3 / 2
/// Maximum unit `|y|` at the poles (`θ = asin(√3/2) = π/3`).
const EQ_MAX_Y: f64 = 1.317_362_759_157_4;

impl EqEarth {
    pub(super) fn new(el: Ellipsoid) -> EqEarth {
        let qp = el.q(FRAC_PI_2);
        let rq = el.a * (qp / 2.0).sqrt();
        EqEarth { el, qp, rq, inv_rq: 1.0 / rq }
    }
    /// y(θ)/θ and dy/dθ of the unit projection.
    #[inline]
    fn poly(t: f64) -> (f64, f64) {
        let [a1, a2, a3, a4] = EQ_A;
        let t2 = t * t;
        let t6 = t2 * t2 * t2;
        (a1 + a2 * t2 + t6 * (a3 + a4 * t2), a1 + 3.0 * a2 * t2 + t6 * (7.0 * a3 + 9.0 * a4 * t2))
    }
    #[inline]
    fn row_coeffs(&self, phi: f64) -> (f64, f64) {
        let sb = (self.el.q(phi) * self.el.inv_qp).clamp(-1.0, 1.0);
        let t = (EQ_M * sb).asin();
        let (p, dp) = Self::poly(t);
        (self.rq * t.cos() / (EQ_M * dp), self.rq * t * p)
    }
    #[inline]
    pub(super) fn world_row_in(&self, lam: f64, y: f64, cells: &RowCells) -> [f64; 2] {
        let (kx, cy) = cached_row_in(y, cells, || self.row_coeffs(row_latitude(y)));
        [kx * lam, cy]
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        let (kx, cy) = self.row_coeffs(phi);
        [kx * lam, cy]
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let (x, y) = (x * self.inv_rq, y * self.inv_rq);
        if !(y.abs() <= EQ_MAX_Y + 1e-9) {
            return [f64::NAN; 2];
        }
        let mut t = y;
        let mut dp = 1.0;
        for _ in 0..12 {
            let (p, d_poly) = Self::poly(t);
            dp = d_poly;
            let d = (t * p - y) / dp;
            t -= d;
            if d.abs() < 1e-14 {
                dp = Self::poly(t).1;
                break;
            }
        }
        let (st, ct) = t.fast_sin_cos();
        let lam = EQ_M * x * dp / ct;
        let sb = st / EQ_M;
        // Past the outline: no answer.
        if lam.abs() > std::f64::consts::PI + 1e-9 || sb.abs() > 1.0 {
            return [f64::NAN; 2];
        }
        [lam, self.el.phi_from_q(self.qp * sb)]
    }
}

/// Mollweide, on the sphere of the semi-major axis like PROJ's moll.
#[derive(Debug)]
pub(super) struct Moll {
    pub(super) a: f64,
}

/// 2√2 / π and √2.
const MOLL_CX: f64 = 0.900_316_316_157_106_1;
const MOLL_CY: f64 = std::f64::consts::SQRT_2;

impl Moll {
    #[inline]
    fn row_coeffs(&self, phi: f64) -> (f64, f64) {
        // 2θ + sin 2θ = π sin φ, by Newton's method from 2θ = φ.
        let k = PI * phi.sin();
        let mut t = phi;
        let mut converged = false;
        for _ in 0..10 {
            let (st, ct) = t.fast_sin_cos();
            let v = (t + st - k) / (1.0 + ct);
            t -= v;
            if v.abs() < 1e-7 {
                converged = true;
                break;
            }
        }
        let theta = if converged { 0.5 * t } else { FRAC_PI_2.copysign(t) };
        let (sth, cth) = theta.fast_sin_cos();
        (self.a * MOLL_CX * cth, self.a * MOLL_CY * sth)
    }
    #[inline]
    pub(super) fn world_row_in(&self, lam: f64, y: f64, cells: &RowCells) -> [f64; 2] {
        let (kx, cy) = cached_row_in(y, cells, || self.row_coeffs(row_latitude(y)));
        [kx * lam, cy]
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        let (kx, cy) = self.row_coeffs(phi);
        [kx * lam, cy]
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let s = y / (self.a * MOLL_CY);
        if !(s.abs() <= 1.0) {
            return [f64::NAN; 2];
        }
        let ct = (1.0 - s * s).sqrt();
        let lam = x / (self.a * MOLL_CX * ct);
        // Past the outline.
        if lam.abs() > PI + 1e-9 {
            return [f64::NAN; 2];
        }
        let theta = s.asin();
        // `sin(2θ) = 2·sin(θ)·cos(θ) = 2·s·ct`.
        [lam, ((2.0 * theta + 2.0 * s * ct) / PI).clamp(-1.0, 1.0).asin()]
    }
}

/// Robinson, on the sphere of the semi-major axis: PROJ's robin, cubics through Robinson's table
/// of lengths of parallels (`X`) and distances from the equator (`Y`) every 5°, their coefficients
/// in single precision as PROJ keeps them.
#[derive(Debug)]
pub(super) struct Robin {
    pub(super) a: f64,
}

#[rustfmt::skip]
const ROBIN_X: [[f32; 4]; 19] = [
    [1.0, 2.2199e-17, -7.15515e-05, 3.1103e-06],
    [0.9986, -0.000482243, -2.4897e-05, -1.3309e-06],
    [0.9954, -0.00083103, -4.48605e-05, -9.86701e-07],
    [0.99, -0.00135364, -5.9661e-05, 3.6777e-06],
    [0.9822, -0.00167442, -4.49547e-06, -5.72411e-06],
    [0.973, -0.00214868, -9.03571e-05, 1.8736e-08],
    [0.96, -0.00305085, -9.00761e-05, 1.64917e-06],
    [0.9427, -0.00382792, -6.53386e-05, -2.6154e-06],
    [0.9216, -0.00467746, -0.00010457, 4.81243e-06],
    [0.8962, -0.00536223, -3.23831e-05, -5.43432e-06],
    [0.8679, -0.00609363, -0.000113898, 3.32484e-06],
    [0.835, -0.00698325, -6.40253e-05, 9.34959e-07],
    [0.7986, -0.00755338, -5.00009e-05, 9.35324e-07],
    [0.7597, -0.00798324, -3.5971e-05, -2.27626e-06],
    [0.7186, -0.00851367, -7.01149e-05, -8.6303e-06],
    [0.6732, -0.00986209, -0.000199569, 1.91974e-05],
    [0.6213, -0.010418, 8.83923e-05, 6.24051e-06],
    [0.5722, -0.00906601, 0.000182, 6.24051e-06],
    [0.5322, -0.00677797, 0.000275608, 6.24051e-06],
];
#[rustfmt::skip]
const ROBIN_Y: [[f32; 4]; 19] = [
    [-5.20417e-18, 0.0124, 1.21431e-18, -8.45284e-11],
    [0.062, 0.0124, -1.26793e-09, 4.22642e-10],
    [0.124, 0.0124, 5.07171e-09, -1.60604e-09],
    [0.186, 0.0123999, -1.90189e-08, 6.00152e-09],
    [0.248, 0.0124002, 7.10039e-08, -2.24e-08],
    [0.31, 0.0123992, -2.64997e-07, 8.35986e-08],
    [0.372, 0.0124029, 9.88983e-07, -3.11994e-07],
    [0.434, 0.0123893, -3.69093e-06, -4.35621e-07],
    [0.4958, 0.0123198, -1.02252e-05, -3.45523e-07],
    [0.5571, 0.0121916, -1.54081e-05, -5.82288e-07],
    [0.6176, 0.0119938, -2.41424e-05, -5.25327e-07],
    [0.6769, 0.011713, -3.20223e-05, -5.16405e-07],
    [0.7346, 0.0113541, -3.97684e-05, -6.09052e-07],
    [0.7903, 0.0109107, -4.89042e-05, -1.04739e-06],
    [0.8435, 0.0103431, -6.4615e-05, -1.40374e-09],
    [0.8936, 0.00969686, -6.4636e-05, -8.547e-06],
    [0.9394, 0.00840947, -0.000192841, -4.2106e-06],
    [0.9761, 0.00616527, -0.000256, -4.2106e-06],
    [1.0, 0.00328947, -0.000319159, -4.2106e-06],
];
const ROBIN_FXC: f64 = 0.8487;
const ROBIN_FYC: f64 = 1.3523;

/// A table cubic at `z` degrees into its 5° interval, and its derivative.
fn robin_v(c: &[f32; 4], z: f64) -> f64 {
    let c = c.map(f64::from);
    c[0] + z * (c[1] + z * (c[2] + z * c[3]))
}
fn robin_dv(c: &[f32; 4], z: f64) -> f64 {
    let c = c.map(f64::from);
    c[1] + 2.0 * z * c[2] + z * z * 3.0 * c[3]
}

impl Robin {
    #[inline]
    fn row_coeffs(&self, phi: f64) -> (f64, f64) {
        // The 5° interval (5° = 0.0872… rad).
        let i = ((phi.abs() * 11.459_155_902_616_464 + 1e-15).floor() as usize).min(18);
        let z = (phi.abs() - 0.087_266_462_599_716_48 * i as f64).to_degrees();
        let y = robin_v(&ROBIN_Y[i], z) * ROBIN_FYC;
        (self.a * robin_v(&ROBIN_X[i], z) * ROBIN_FXC, self.a * y.copysign(phi))
    }
    #[inline]
    pub(super) fn world_row_in(&self, lam: f64, y: f64, cells: &RowCells) -> [f64; 2] {
        let (kx, cy) = cached_row_in(y, cells, || self.row_coeffs(row_latitude(y)));
        [kx * lam, cy]
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        let (kx, cy) = self.row_coeffs(phi);
        [kx * lam, cy]
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let lam = x / self.a / ROBIN_FXC;
        let p = (y / self.a / ROBIN_FYC).abs();
        let (phi, lam) = if p >= 1.0 {
            if p > 1.000001 {
                return [f64::NAN; 2];
            }
            (FRAC_PI_2, lam / f64::from(ROBIN_X[18][0]))
        } else {
            // The table interval, then Newton's method from a linear guess within it.
            let mut i = ((p * 18.0).floor() as usize).min(17);
            let y0 = |i: usize| f64::from(ROBIN_Y[i][0]);
            while y0(i) > p {
                i -= 1;
            }
            while y0(i + 1) <= p {
                i += 1;
            }
            let c = &ROBIN_Y[i];
            let mut t = 5.0 * (p - y0(i)) / (y0(i + 1) - y0(i));
            for _ in 0..100 {
                let d = (robin_v(c, t) - p) / robin_dv(c, t);
                t -= d;
                if d.abs() < 1e-10 {
                    break;
                }
            }
            ((5.0 * i as f64 + t).to_radians(), lam / robin_v(&ROBIN_X[i], t))
        };
        // Past the outline.
        if lam.abs() > PI + 1e-9 {
            return [f64::NAN; 2];
        }
        [lam, phi.copysign(y)]
    }
}

/// Sinusoidal on the ellipsoid (true parallels and central meridian), as PROJ's sinu.
#[derive(Debug)]
pub(super) struct Sinu {
    pub(super) el: Ellipsoid,
    pub(super) m: Meridian,
}

impl Sinu {
    #[inline]
    fn row_coeffs(&self, phi: f64) -> (f64, f64) {
        let (s, c) = phi.fast_sin_cos();
        (self.el.a * c / (1.0 - self.el.e2 * s * s).sqrt(), self.m.arc(phi))
    }
    #[inline]
    pub(super) fn world_row_in(&self, lam: f64, y: f64, cells: &RowCells) -> [f64; 2] {
        let (kx, cy) = cached_row_in(y, cells, || self.row_coeffs(row_latitude(y)));
        [kx * lam, cy]
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        let (kx, cy) = self.row_coeffs(phi);
        [kx * lam, cy]
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let phi = self.m.phi(y);
        if phi.abs() > FRAC_PI_2 + 1e-10 {
            return [f64::NAN; 2];
        }
        let lam = if phi.abs() < FRAC_PI_2 {
            let (s, c) = phi.fast_sin_cos();
            x * (1.0 - self.el.e2 * s * s).sqrt() / (self.el.a * c)
        } else {
            0.0
        };
        // Past the outline.
        if lam.abs() > PI + 1e-9 {
            return [f64::NAN; 2];
        }
        [lam, phi.clamp(-FRAC_PI_2, FRAC_PI_2)]
    }
}

/// `(lam, phi)` whose `forward` is `xy`, by Newton's method from `guess` with a central-difference
/// Jacobian; NaN if it does not converge (e.g. outside the projection's outline). For methods
/// whose exact inverse is iterative anyway.
pub(super) fn newton(forward: impl Fn(f64, f64) -> [f64; 2], xy: [f64; 2], tol: f64, mut g: [f64; 2]) -> [f64; 2] {
    const H: f64 = 1e-7;
    for _ in 0..40 {
        let f = forward(g[0], g[1]);
        let r = [f[0] - xy[0], f[1] - xy[1]];
        if !(r[0].is_finite() && r[1].is_finite()) {
            break;
        }
        if r[0].abs().max(r[1].abs()) <= tol {
            return g;
        }
        let d = |a: [f64; 2], b: [f64; 2]| [(a[0] - b[0]) / (2.0 * H), (a[1] - b[1]) / (2.0 * H)];
        let jl = d(forward(g[0] + H, g[1]), forward(g[0] - H, g[1]));
        let jp = d(forward(g[0], g[1] + H), forward(g[0], g[1] - H));
        let det = jl[0] * jp[1] - jp[0] * jl[1];
        if det == 0.0 || !det.is_finite() {
            break;
        }
        g[0] -= (r[0] * jp[1] - r[1] * jp[0]) / det;
        g[1] -= (jl[0] * r[1] - jl[1] * r[0]) / det;
        g[1] = g[1].clamp(-FRAC_PI_2, FRAC_PI_2);
    }
    [f64::NAN; 2]
}

/// Natural Earth, spherical (PROJ's natearth).
#[derive(Debug)]
pub(super) struct NatEarth {
    pub(super) a: f64,
}

const NE_A: [f64; 5] = [0.8707, -0.131979, -0.013791, 0.003971, -0.001529];
const NE_B: [f64; 5] = [1.007226, 0.015085, -0.044475, 0.028874, -0.005916];

impl NatEarth {
    fn x_scale(phi: f64) -> f64 {
        let [a0, a1, a2, a3, a4] = NE_A;
        let p2 = phi * phi;
        a0 + p2 * (a1 + p2 * (a2 + p2 * p2 * p2 * (a3 + p2 * a4)))
    }
    /// y and dy/dφ.
    fn y(phi: f64) -> (f64, f64) {
        let [b0, b1, b2, b3, b4] = NE_B;
        let (p2, p4) = (phi * phi, phi.powi(4));
        (
            phi * (b0 + p2 * (b1 + p4 * (b2 + b3 * p2 + b4 * p4))),
            b0 + p2 * (3.0 * b1 + p4 * (7.0 * b2 + 9.0 * b3 * p2 + 11.0 * b4 * p4)),
        )
    }
    #[inline]
    fn row_coeffs(&self, phi: f64) -> (f64, f64) {
        (self.a * Self::x_scale(phi), self.a * Self::y(phi).0)
    }
    #[inline]
    pub(super) fn world_row_in(&self, lam: f64, y: f64, cells: &RowCells) -> [f64; 2] {
        let (kx, cy) = cached_row_in(y, cells, || self.row_coeffs(row_latitude(y)));
        [kx * lam, cy]
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        let (kx, cy) = self.row_coeffs(phi);
        [kx * lam, cy]
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let y = y / self.a;
        if y.abs() > Self::y(FRAC_PI_2).0 + 1e-12 {
            return [f64::NAN; 2];
        }
        let mut phi = y;
        for _ in 0..30 {
            let (f, d) = Self::y(phi);
            let step = (f - y) / d;
            phi -= step;
            if step.abs() < 1e-14 {
                break;
            }
        }
        within_outline([x / (self.a * Self::x_scale(phi)), phi])
    }
}

/// Aitoff and Hammer double the horizontal coordinate of an azimuthal
/// projection at half longitude. Their radial laws differ (equidistant vs equal area).
#[derive(Debug, Clone, Copy)]
pub(super) enum Oval {
    Aitoff,
    Hammer,
}

impl Oval {
    fn unit(self, lam: f64, phi: f64) -> [f64; 2] {
        let (s, c) = phi.fast_sin_cos();
        let (sl, cl) = (lam * 0.5).fast_sin_cos();
        let cos_d = (c * cl).clamp(-1., 1.);
        let k = match self {
            Self::Aitoff => {
                let d = cos_d.acos();
                if d == 0. { 1. } else { d / d.sin() }
            }
            Self::Hammer => (2. / (1. + cos_d)).sqrt(),
        };
        [2. * k * c * sl, k * s]
    }

    pub(super) fn forward(self, a: f64, lam: f64, phi: f64) -> [f64; 2] {
        // Past the outline the formula folds back over the map: go on straight out instead.
        let edge = lam.clamp(-PI, PI);
        let [x, y] = self.unit(edge, phi);
        [(x + (lam - edge)) * a, y * a]
    }

    pub(super) fn inverse(self, a: f64, [x, y]: [f64; 2]) -> [f64; 2] {
        let (x, y) = (x / (2. * a), y / a);
        let r = hypot(x, y);
        if r == 0. {
            return [0., 0.];
        }
        let d = match self {
            Self::Aitoff => r,
            Self::Hammer => 2. * (0.5 * r).asin(),
        };
        if !d.is_finite() || d > FRAC_PI_2 + 1e-12 {
            return [f64::NAN; 2];
        }
        let (s, c) = d.min(FRAC_PI_2).fast_sin_cos();
        let east = x * s / r;
        let north = y * s / r;
        [2. * east.atan2(c), north.atan2(hypot(c, east))]
    }
}

/// Equal-area pseudocylindrical maps. Each uses an auxiliary latitude
/// determined by equating the area south of the two parallels.
#[derive(Debug, Clone, Copy)]
pub(super) enum Eckert {
    IV,
    VI,
}

impl Eckert {
    fn scale(self, a: f64) -> f64 {
        match self {
            Self::IV => 2. * a / (PI * (4. + PI)).sqrt(),
            Self::VI => a / (2. + PI).sqrt(),
        }
    }

    fn area(self, t: f64) -> (f64, f64) {
        let (s, c) = t.fast_sin_cos();
        match self {
            Self::IV => (t + s * (c + 2.), 2. * c * (1. + c)),
            Self::VI => (t + s, 1. + c),
        }
    }

    #[inline]
    fn row_coeffs(self, a: f64, phi: f64) -> (f64, f64) {
        let scale = self.scale(a);
        let target = self.area(FRAC_PI_2).0 * phi.sin();
        let mut t = phi;
        for _ in 0..12 {
            let (area, derivative) = self.area(t);
            if area == target {
                break;
            }
            let dt = (area - target) / derivative;
            t -= dt;
            if dt.abs() < 1e-14 {
                break;
            }
        }
        let (st, ct) = t.fast_sin_cos();
        let y = match self {
            Self::IV => PI * st,
            Self::VI => 2. * t,
        };
        (scale * (1. + ct), scale * y)
    }

    #[inline]
    pub(super) fn world_row_in(self, a: f64, lam: f64, y: f64, cells: &RowCells) -> [f64; 2] {
        let (kx, cy) = cached_row_in(y, cells, || self.row_coeffs(a, row_latitude(y)));
        [kx * lam, cy]
    }

    pub(super) fn forward(self, a: f64, lam: f64, phi: f64) -> [f64; 2] {
        let (kx, cy) = self.row_coeffs(a, phi);
        [kx * lam, cy]
    }

    pub(super) fn inverse(self, a: f64, [x, y]: [f64; 2]) -> [f64; 2] {
        let scale = self.scale(a);
        let t = match self {
            Self::IV => {
                let s = y / (PI * scale);
                if s.abs() > 1. + 1e-12 {
                    return [f64::NAN; 2];
                }
                s.clamp(-1., 1.).asin()
            }
            Self::VI => y / (2. * scale),
        };
        if t.abs() > FRAC_PI_2 + 1e-12 {
            return [f64::NAN; 2];
        }
        let lam = x / (scale * (1. + t.cos()));
        let phi = (self.area(t).0 / self.area(FRAC_PI_2).0).clamp(-1., 1.).asin();
        within_outline([lam, phi])
    }
}

/// Winkel tripel, spherical (PROJ's wintri).
#[derive(Debug)]
pub(super) struct Wintri {
    pub(super) a: f64,
    pub(super) cos_phi1: f64,
}

impl Wintri {
    fn unit(&self, lam: f64, phi: f64) -> [f64; 2] {
        let [x, y] = Oval::Aitoff.unit(lam, phi);
        [0.5 * (x + lam * self.cos_phi1), 0.5 * (y + phi)]
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        // Past the outline the formula folds back over the map: go on straight out instead.
        let edge = lam.clamp(-PI, PI);
        let [x, y] = self.unit(edge, phi);
        [(x + 0.5 * self.cos_phi1 * (lam - edge)) * self.a, y * self.a]
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let xy = [x / self.a, y / self.a];
        if !(xy[1].abs() <= FRAC_PI_2) {
            return [f64::NAN; 2];
        }
        // Off the map Newton's method would run out of steps for each pixel. The outline is where
        // y = (π/2·sin φ + φ) / 2, which grows with φ.
        let mut phi = xy[1] / (0.5 * (1.0 + FRAC_PI_2));
        for _ in 0..8 {
            let (sp, cp) = phi.fast_sin_cos();
            phi -= (0.5 * (FRAC_PI_2 * sp + phi) - xy[1]) / (0.5 * (FRAC_PI_2 * cp + 1.0));
        }
        if xy[0].abs() > self.unit(PI, phi)[0] + 1e-9 {
            return [f64::NAN; 2];
        }
        let guess = [xy[0] / (0.5 * (1.0 + self.cos_phi1)), xy[1].clamp(-FRAC_PI_2, FRAC_PI_2)];
        within_outline(newton(|l, p| self.unit(l, p), xy, 1e-12, guess))
    }
}
