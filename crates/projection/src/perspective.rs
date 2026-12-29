use super::{Ellipsoid, hypot};
use crate::trig::FastSinCos;
use geographiclib_rs::{DirectGeodesic, Geodesic, InverseGeodesic};

/// Geostationary satellite view (PROJ's geos): the scanning angles of a satellite at height `h`
/// above the equator, times `h`. NaN on the side of the Earth the satellite does not see.
#[derive(Debug)]
pub(super) struct Geos {
    a: f64,
    /// Satellite distance from the center, in units of `a`, and `h / a`.
    radius_g: f64,
    radius_g_1: f64,
    /// b / a.
    radius_p: f64,
    /// The scanning mirror turns about x first (GOES) instead of y (Himawari, Meteosat).
    sweep_x: bool,
}

impl Geos {
    pub(super) fn new(el: Ellipsoid, h: f64, sweep_x: bool) -> Geos {
        let radius_g_1 = h / el.a;
        Geos { a: el.a, radius_g: 1.0 + radius_g_1, radius_g_1, radius_p: (1.0 - el.e * el.e).sqrt(), sweep_x }
    }
    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        let rp2 = self.radius_p * self.radius_p;
        // Earth-centered coordinates on the ellipsoid at zero height, in units of a.
        let (sp, cp) = phi.fast_sin_cos();
        let (sl, cl) = lam.fast_sin_cos();
        let n = 1.0 / (1.0 - (1.0 - rp2) * sp * sp).sqrt();
        let r = n * cp;
        let (vx, vy, vz) = (r * cl, r * sl, rp2 * n * sp);
        if (self.radius_g - vx) * vx - vy * vy - vz * vz / rp2 < 0.0 {
            return [f64::NAN; 2];
        }
        let tmp = self.radius_g - vx;
        let g = self.radius_g_1 * self.a;
        if self.sweep_x {
            [g * (vy / hypot(vz, tmp)).atan(), g * (vz / tmp).atan()]
        } else {
            [g * (vy / tmp).atan(), g * (vz / hypot(vy, tmp)).atan()]
        }
    }
    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let (x, y) = (x / self.a / self.radius_g_1, y / self.a / self.radius_g_1);
        let (vy, vz) = if self.sweep_x {
            let vz = y.tan();
            (x.tan() * hypot(vz, 1.0), vz)
        } else {
            let vy = x.tan();
            (vy, y.tan() * hypot(vy, 1.0))
        };
        // The nearer intersection of the line of sight with the ellipsoid.
        let a = vy * vy + (vz / self.radius_p).powi(2) + 1.0;
        let b = -2.0 * self.radius_g;
        let det = b * b - 4.0 * a * (self.radius_g * self.radius_g - 1.0);
        if det < 0.0 {
            return [f64::NAN; 2];
        }
        let k = (-b - det.sqrt()) / (2.0 * a);
        let (vx, vy, vz) = (self.radius_g - k, vy * k, vz * k);
        let lam = vy.atan2(vx);
        let phi = (vz * lam.cos() / vx).atan();
        [lam, (phi.tan() / (self.radius_p * self.radius_p)).atan()]
    }
}

/// Perspective in a plane tangent at the origin. PROJ's nsper uses a
/// sphere of radius a. Gnomonic on an ellipsoid uses geodesic scale.
#[derive(Debug)]
pub(super) struct Perspective {
    a: f64,
    pub(super) lat_0: f64,
    sin0: f64,
    cos0: f64,
    kind: PerspectiveKind,
}

#[derive(Debug)]
enum PerspectiveKind {
    Vertical { height_ratio: f64 },
    Central,
    Geodesic(Box<Geodesic>),
}

impl Perspective {
    pub(super) fn new(el: Ellipsoid, lat_0: f64, height: Option<f64>) -> Self {
        let (sin0, cos0) = lat_0.to_radians().sin_cos();
        let kind = match height {
            Some(h) => PerspectiveKind::Vertical { height_ratio: h / el.a },
            None if el.e == 0. => PerspectiveKind::Central,
            None => PerspectiveKind::Geodesic(Box::new(Geodesic::new(el.a, 1. - (1. - el.e * el.e).sqrt()))),
        };
        Self { a: el.a, lat_0, sin0, cos0, kind }
    }

    pub(super) fn edge_at_infinity(&self) -> bool {
        !matches!(self.kind, PerspectiveKind::Vertical { .. })
    }

    pub(super) fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        if let PerspectiveKind::Geodesic(geod) = &self.kind {
            let (_, az, _, m, scale, _, _): (f64, f64, f64, f64, f64, f64, f64) =
                geod.inverse(self.lat_0, 0., phi.to_degrees(), lam.to_degrees());
            if scale <= 0. {
                return [f64::NAN; 2];
            }
            let (s, c) = az.to_radians().sin_cos();
            return [m / scale * s, m / scale * c];
        }
        let (s, c) = phi.fast_sin_cos();
        let (sl, cl) = lam.fast_sin_cos();
        let z = self.sin0 * s + self.cos0 * c * cl;
        let k = match self.kind {
            PerspectiveKind::Vertical { height_ratio: h } if z >= 1. / (1. + h) => self.a * h / (h + (1. - z)),
            PerspectiveKind::Central if z > 1e-14 => self.a / z,
            _ => return [f64::NAN; 2],
        };
        [k * c * sl, k * (self.cos0 * s - self.sin0 * c * cl)]
    }

    pub(super) fn inverse(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let rho = hypot(x, y);
        if rho == 0. {
            return [0., self.lat_0.to_radians()];
        }
        let r = rho / self.a;
        let angle = match &self.kind {
            PerspectiveKind::Central => r.atan(),
            PerspectiveKind::Vertical { height_ratio: h } => {
                // Solve the quadratic in tan(angle / 2), choosing the near intersection.
                let disc = 1. - (1. + 2. / h) * r * r;
                if disc < -1e-14 {
                    return [f64::NAN; 2];
                }
                2. * (r / (1. + disc.max(0.).sqrt())).atan()
            }
            PerspectiveKind::Geodesic(geod) => {
                let az = x.atan2(y).to_degrees();
                let mut distance = self.a * r.atan();
                // d(m12/M12)/ds = 1/M12². Near the horizon solve for the
                // reciprocal instead, avoiding division by a vanishing scale.
                for _ in 0..10 {
                    let (lat, lon, _, m, scale, _): (f64, f64, f64, f64, f64, f64) =
                        geod.direct(self.lat_0, 0., az, distance);
                    let ds = if r <= 1. { (m - rho * scale) * scale } else { (m / rho - scale) * m };
                    if ds.abs() < 1e-8 && scale > 0. {
                        return [lon.to_radians(), lat.to_radians()];
                    }
                    distance -= ds;
                }
                return [f64::NAN; 2];
            }
        };
        let (s, c) = angle.fast_sin_cos();
        let east = s * (x / rho);
        let north = s * (y / rho);
        let along = self.cos0 * c - self.sin0 * north;
        let up = self.sin0 * c + self.cos0 * north;
        [east.atan2(along), up.atan2(hypot(east, along))]
    }
}
