//! Geographic and projected coordinate systems defined by PROJJSON.
//!
//! All transforms use longitude and latitude in degrees and easting and northing
//! in CRS units, independent of the declared axis order and direction: of a CRS
//! that counts to the west or south, the negated coordinates. Coordinates are taken
//! on the supplied ellipsoid without a datum transformation.
//!
//! ```
//! use ml2d_projection::Projection;
//!
//! let crs = Projection::parse(r#"{
//!     "type": "ProjectedCRS",
//!     "base_crs": {"datum": {"ellipsoid": {"radius": 6378137}}},
//!     "conversion": {"method": {"name": "Equal Earth"}, "parameters": []}
//! }"#)?;
//! let xy = crs.forward(139.76, 35.68);
//! let [lon, lat] = crs.inverse(xy).unwrap();
//! assert!((lon - 139.76).abs() < 1e-8 && (lat - 35.68).abs() < 1e-8);
//! # Ok::<(), ml2d_projection::Error>(())
//! ```

mod azimuthal;
mod conic;
mod cylindrical;
mod ellipsoid;
mod grids;
mod perspective;
mod projjson;
mod tile_matrix;
mod transverse_mercator;
mod world;

pub use tile_matrix::{TileMatrix, TileMatrixSet};

/// Numerical kernels shared with the renderer's globe camera.
#[doc(hidden)]
pub mod trig;

/// Reference coordinate systems for integration tests.
#[cfg(any(test, feature = "test-support"))]
pub mod test_crs;
#[cfg(test)]
mod tests;

use azimuthal::{Aeqd, Laea, Ortho, Stere, Sterea};
use conic::{Aea, Eqdc, Krovak, Lcc, Poly};
use cylindrical::{Cass, Cea, Eqc, Merc, Mill, Omerc};
use ellipsoid::{Ellipsoid, Meridian, hypot_fast};
use grids::{ColUrban, Guam};
use perspective::{Geos, Perspective};
use projjson::proj_string;
use serde_json::Value as J;
use std::f64::consts::{FRAC_PI_2, PI};
use transverse_mercator::Tmerc;
use trig::FastSinCos;
use world::{Eckert, EqEarth, Moll, NatEarth, Oval, Robin, Sinu, Wintri};

/// An unsupported or malformed coordinate reference system.
#[derive(Debug)]
pub struct Error(String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

fn unsupported(message: impl Into<String>) -> Error {
    Error(message.into())
}

/// `√(a² + b²)`: libm's `hypot` rounds correctly through a software `fma` on wasm32, which costs
/// more than the rest of a projection. The arguments here are far from overflowing.
fn hypot(a: f64, b: f64) -> f64 {
    (a * a + b * b).sqrt()
}

/// Latitude in degrees at a normalized Web Mercator y (one world high).
#[inline]
pub fn mercator_lat(y: f64) -> f64 {
    (PI * (1.0 - 2.0 * y)).sinh().atan().to_degrees()
}

const LATITUDE_ROWS: usize = 512;

pub(crate) type RowCells = [std::cell::Cell<(u64, f64, f64)>];

/// Scratch space for one projection. Each view must use a separate cache since
/// the saved values depend on the projection parameters as well as on latitude.
#[derive(Debug, Default)]
pub struct LatitudeCache(std::cell::OnceCell<Vec<std::cell::Cell<(u64, f64, f64)>>>);

#[inline]
pub(crate) fn mercator_sin_cos_val(y: f64) -> (f64, f64) {
    // Gudermannian: sin(phi) = tanh(u), cos(phi) = sech(u) for u = pi*(1 - 2y).
    let u = PI * (1.0 - 2.0 * y);
    let e = (-2.0 * u.abs()).exp();
    let inv = 1.0 / (1.0 + e);
    (((1.0 - e) * inv).copysign(u), 2.0 * e.sqrt() * inv)
}

impl LatitudeCache {
    #[inline]
    pub(crate) fn cells(&self) -> &RowCells {
        self.0.get_or_init(|| vec![std::cell::Cell::new((u64::MAX, 0.0, 0.0)); LATITUDE_ROWS])
    }

    /// Sine and cosine of the latitude at a normalized Web Mercator y.
    /// Use a dedicated cache for this operation.
    #[inline]
    pub fn mercator_sin_cos(&self, y: f64) -> (f64, f64) {
        cached_row_in(y, self.cells(), || mercator_sin_cos_val(y))
    }
}

/// One direct-mapped cache per view. A hash collision only evicts a row.
#[inline]
pub(crate) fn cached_row_in(y: f64, cells: &RowCells, compute: impl FnOnce() -> (f64, f64)) -> (f64, f64) {
    let key = y.to_bits();
    let slot = &cells[(key.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (u64::BITS - LATITUDE_ROWS.ilog2())) as usize];
    let (old, a, b) = slot.get();
    if old == key && y.is_finite() {
        return (a, b);
    }
    let (a, b) = compute();
    slot.set((key, a, b));
    (a, b)
}

#[inline]
fn row_latitude(y: f64) -> f64 {
    mercator_lat(y).clamp(-90.0, 90.0).to_radians()
}

/// A projection from longitude and latitude in degrees to CRS coordinates and back.
#[derive(Debug)]
pub struct Projection {
    method: Method,
    p: Origin,
}

#[derive(Debug)]
enum Method {
    LongLat,
    Tmerc(Tmerc),
    Merc(Merc),
    Lcc(Lcc),
    Stere(Stere),
    Laea(Laea),
    EqEarth(EqEarth),
    Geos(Geos),
    Aea(Aea),
    Sterea(Sterea),
    Omerc(Omerc),
    Eqc(Eqc),
    Aeqd(Box<Aeqd>),
    Guam(Guam),
    Ortho(Ortho),
    Oval(Oval, f64),
    Eckert(Eckert, f64),
    Perspective(Perspective),
    Moll(Moll),
    Robin(Robin),
    Sinu(Sinu),
    Krovak(Krovak),
    Cass(Cass),
    Eqdc(Eqdc),
    Poly(Poly),
    Cea(Cea),
    NatEarth(NatEarth),
    Wintri(Wintri),
    Mill(Mill),
    ColUrban(ColUrban),
}

impl Projection {
    /// PROJJSON of a geographic or projected CRS (or of a bound or compound CRS of one, its datum
    /// shift and vertical part ignored).
    pub fn parse(projjson: &str) -> Result<Projection, Error> {
        let json: J = projjson.parse().map_err(|e: serde_json::Error| unsupported(format!("PROJJSON: {e}")))?;
        Projection::from_proj_string(&proj_string(&json)?)
    }

    /// The PROJ string `proj_string` makes of a PROJJSON CRS.
    fn from_proj_string(def: &str) -> Result<Projection, Error> {
        let params: Vec<(&str, &str)> = def
            .split_whitespace()
            .map(|t| t.trim_start_matches('+'))
            .map(|t| t.split_once('=').unwrap_or((t, "")))
            .collect();
        let get = |k: &str| params.iter().find(|p| p.0 == k).map(|p| p.1);
        let num = |k: &str| get(k).map(|v| v.parse::<f64>().map_err(|_| unsupported(format!("+{k}={v}")))).transpose();
        let (a, f) = match (num("R")?, num("a")?) {
            (Some(r), _) => (r, 0.0),
            (_, Some(a)) => (
                a,
                match (num("rf")?, num("f")?, num("b")?) {
                    // WKT's inverse flattening 0 is a sphere.
                    (Some(rf), ..) => {
                        if rf == 0.0 {
                            0.0
                        } else {
                            1.0 / rf
                        }
                    }
                    (_, Some(f), _) => f,
                    (.., Some(b)) => 1.0 - b / a,
                    _ => 0.0,
                },
            ),
            _ => return Err(unsupported("no ellipsoid")),
        };
        let el = Ellipsoid::new(a, (f * (2.0 - f)).sqrt());
        // PROJ's spherical forms of EPSG methods: the sphere of the ellipsoid's area.
        // PROJ's series for its radius (exact to ~1e-11).
        let el = if get("sphere").is_some() {
            Ellipsoid::new(a, 0.0)
        } else if get("R_A").is_some() {
            let es = el.e * el.e;
            Ellipsoid::new(a * (1.0 - es * (1.0 / 6.0 + es * (17.0 / 360.0 + es * 67.0 / 3024.0))), 0.0)
        } else {
            el
        };
        // A pole given in another angular unit may land an ulp or two past 90°.
        let lat_0 = num("lat_0")?.unwrap_or(0.0).clamp(-90.0, 90.0);
        // Longitudes of the CRS are from its prime meridian, those given to `forward` from Greenwich.
        let pm = num("pm")?.unwrap_or(0.0);
        let lon_0 = num("lon_0")?.unwrap_or(0.0) + pm;
        let k_0 = num("k_0")?.unwrap_or(1.0);
        let mut origin = [num("x_0")?.unwrap_or(0.0), num("y_0")?.unwrap_or(0.0)];
        // Coordinates are east and north here: the false origin of an axis that points the other way turns with it.
        if get("west").is_some() {
            origin[0] = -origin[0];
        }
        if get("south").is_some() {
            origin[1] = -origin[1];
        }
        let to_meter = num("to_meter")?.unwrap_or(1.0);
        let mut p = Origin { lon_0, origin, to_meter, inv_to_meter: 1.0 / to_meter };
        let method = match get("proj").unwrap_or("") {
            "longlat" => Method::LongLat,
            "tmerc" => Method::Tmerc(Tmerc::new(el, lat_0, k_0)),
            "merc" => {
                let lat_ts = num("lat_ts")?;
                let m = Merc::new(el, lat_ts, k_0);
                if get("variant_c").is_some() {
                    // Variant C uses B's scale but specifies northing at the false origin.
                    if !lat_ts.is_some_and(|t| t.abs() < 90. && lat_0.abs() < 90.) {
                        return Err(unsupported("invalid Mercator (variant C) standard parallel or false origin"));
                    }
                    p.origin[1] -= m.forward(0., lat_0.to_radians())[1];
                }
                Method::Merc(m)
            }
            // Web Mercator: spherical formulas with the ellipsoid's semi-major axis.
            "webmerc" => Method::Merc(Merc::new(Ellipsoid::new(a, 0.0), None, 1.0)),
            "lcc" => {
                let lat_1 = num("lat_1")?.unwrap_or(lat_0);
                let l = Lcc::new(el, lat_0, lat_1, num("lat_2")?.unwrap_or(lat_1), k_0);
                // Belgium's variant turns the cone by 29.2985 seconds. PROJ leaves this out (~745 m).
                if get("belgium").is_some() {
                    p.lon_0 += 29.2985 / 3600.0 / l.n;
                }
                Method::Lcc(l)
            }
            "stere" => {
                let lat_ts = num("lat_ts")?;
                // Variant B gives the pole by the sign of its standard parallel.
                let lat_0 = num("lat_0")?.or(lat_ts.map(|t| 90f64.copysign(t))).unwrap_or(0.0);
                // Within rounding: degrees converted from radians may miss 90 by an ulp or two.
                if (lat_0.abs() - 90.0).abs() > 1e-9 {
                    return Err(unsupported("oblique stereographic as stere (it is sterea)"));
                }
                let s = Stere::new(el, lat_0, lat_ts, k_0);
                // Variant C has its false origin on the standard parallel instead of at the pole.
                if get("variant_c").is_some() {
                    let ts = lat_ts.ok_or_else(|| unsupported("Polar Stereographic without a standard parallel"))?;
                    p.origin[1] -= s.forward(0.0, ts.to_radians())[1];
                }
                Method::Stere(s)
            }
            "laea" => Method::Laea(Laea::new(el, lat_0)),
            "eqearth" => Method::EqEarth(EqEarth::new(el)),
            "geos" => {
                if lat_0 != 0.0 {
                    return Err(unsupported("geos with +lat_0 other than 0"));
                }
                let h = num("h")?.ok_or_else(|| unsupported("geos without +h"))?;
                let sweep_x = match get("sweep").unwrap_or("y") {
                    "x" => true,
                    "y" => false,
                    s => return Err(unsupported(format!("+sweep={s}"))),
                };
                Method::Geos(Geos::new(el, h, sweep_x))
            }
            "aea" => {
                let lat_1 = num("lat_1")?.unwrap_or(lat_0);
                Method::Aea(Aea::new(el, lat_0, lat_1, num("lat_2")?.unwrap_or(lat_1))?)
            }
            "sterea" => Method::Sterea(Sterea::new(el, lat_0, k_0)),
            "omerc" => {
                let alpha = num("alpha")?.ok_or_else(|| unsupported("omerc without +alpha"))?;
                let gamma = num("gamma")?.unwrap_or(alpha);
                let lonc = num("lonc")?.unwrap_or(0.0) + pm;
                let o = Omerc::new(el, lat_0, lonc, alpha, gamma, k_0, get("no_uoff").is_some())?;
                // Longitudes are measured from the meridian the method derives from the center's.
                p.lon_0 = o.lam0.to_degrees();
                Method::Omerc(o)
            }
            "eqc" => Method::Eqc(Eqc::new(el, num("lat_ts")?.unwrap_or(0.0), lat_0)?),
            "aeqd" if get("guam").is_some() => Method::Guam(Guam::new(el, lat_0)),
            "aeqd" => Method::Aeqd(Box::new(Aeqd::new(el, lat_0))),
            "ortho" => Method::Ortho(Ortho::new(el, lat_0)),
            "hammer" => {
                if num("W")?.unwrap_or(0.5) != 0.5 || num("M")?.unwrap_or(1.) != 1. {
                    return Err(unsupported("nonstandard Hammer W or M"));
                }
                Method::Oval(Oval::Hammer, a)
            }
            "aitoff" => Method::Oval(Oval::Aitoff, a),
            "eck4" => Method::Eckert(Eckert::IV, a),
            "eck6" => Method::Eckert(Eckert::VI, a),
            "gnom" => Method::Perspective(Perspective::new(el, lat_0, None)),
            "nsper" => {
                let h = num("h")?
                    .filter(|h| *h > 0. && h.is_finite())
                    .ok_or_else(|| unsupported("Vertical Perspective requires positive viewpoint height"))?;
                if num("h_0")?.unwrap_or(0.) != 0. {
                    return Err(unsupported("nonzero height of topocentric origin"));
                }
                Method::Perspective(Perspective::new(el, lat_0, Some(h)))
            }
            "moll" => Method::Moll(Moll { a }),
            "robin" => Method::Robin(Robin { a }),
            "sinu" => Method::Sinu(Sinu { el, m: Meridian::new(el) }),
            "krovak" => Method::Krovak(Krovak::new(
                el,
                lat_0,
                num("alpha")?.ok_or_else(|| unsupported("krovak without +alpha"))?,
                num("lat_ts")?.unwrap_or(78.5),
                k_0,
            )),
            "cass" => Method::Cass(Cass::new(el, lat_0)),
            "eqdc" => {
                let lat_1 = num("lat_1")?.unwrap_or(lat_0);
                Method::Eqdc(Eqdc::new(el, lat_0, lat_1, num("lat_2")?.unwrap_or(lat_1)))
            }
            "poly" => Method::Poly(Poly::new(el, lat_0)),
            "cea" => Method::Cea(Cea::new(el, num("lat_ts")?.unwrap_or(0.0))),
            "natearth" => Method::NatEarth(NatEarth { a: el.a }),
            "wintri" => {
                let lat_1 = num("lat_1")?.map_or((2.0 / PI).acos(), f64::to_radians);
                Method::Wintri(Wintri { a: el.a, cos_phi1: lat_1.cos() })
            }
            "mill" => Method::Mill(Mill { a: el.a }),
            "col_urban" => Method::ColUrban(ColUrban::new(el, lat_0, num("h_0")?.unwrap_or(0.0))),
            p => return Err(unsupported(format!("projection {p:?}"))),
        };
        Ok(Projection { method, p })
    }

    /// Degrees → CRS units.
    pub fn forward(&self, lng: f64, lat: f64) -> [f64; 2] {
        let lon_0 = self.p.lon_0;
        // Like PROJ's `adjlon`, only longitudes beyond lon_0 ± 180° fold: the antimeridian itself stays on
        // its own side (+180° on the east edge), so rings that end at ±180° do not jump across the map.
        let lng = if matches!(self.method, Method::LongLat) || (lng - lon_0).abs() <= 180.0 {
            lng
        } else {
            lon_0 + (lng - lon_0 + 540.0).rem_euclid(360.0) - 180.0
        };
        self.forward_continuous(lng, lat)
    }

    /// Transform a longitude in degrees and a normalized Web Mercator y to CRS coordinates.
    /// Use the same cache only for rows of this projection.
    pub fn project_world_row(&self, lng: f64, y: f64, cache: &LatitudeCache) -> [f64; 2] {
        let cells = cache.cells();
        if matches!(self.method, Method::LongLat) {
            let (lat, _) = cached_row_in(y, cells, || (row_latitude(y).to_degrees(), 0.0));
            return [lng, lat];
        }
        let lam = self.p.lam(lng);
        self.p.out(match &self.method {
            Method::LongLat => unreachable!(),
            Method::Laea(l) => l.world_row_in(lam.fast_sin_cos(), y, cells),
            Method::Aea(a) => a.world_row_in((a.n * lam).fast_sin_cos(), y, cells),
            Method::Lcc(l) => l.world_row_in((l.n * lam).fast_sin_cos(), y, cells),
            Method::Eqdc(e) => e.world_row_in((e.n * lam).fast_sin_cos(), y, cells),
            Method::Stere(s) => s.world_row_in(lam.fast_sin_cos(), y, cells),
            Method::Sterea(s) => s.world_row_in((s.c * lam).fast_sin_cos(), y, cells),
            Method::Aeqd(m) => m.world_row_in(lam.fast_sin_cos(), y, cells),
            Method::Ortho(m) => m.world_row_in(lam.fast_sin_cos(), y, cells),
            Method::Tmerc(t) => {
                let (taup, _) = cached_row_in(y, cells, || (t.conformal_tan(row_latitude(y)), 0.0));
                t.forward_row(lam, taup)
            }
            Method::Merc(m) => m.world_row_in(lam, y, cells),
            Method::EqEarth(e) => e.world_row_in(lam, y, cells),
            Method::Moll(m) => m.world_row_in(lam, y, cells),
            Method::Robin(r) => r.world_row_in(lam, y, cells),
            Method::Sinu(s) => s.world_row_in(lam, y, cells),
            Method::NatEarth(n) => n.world_row_in(lam, y, cells),
            Method::Eckert(e, a) => e.world_row_in(*a, lam, y, cells),
            Method::Eqc(e) => e.world_row_in(lam, y, cells),
            Method::Cea(c) => c.world_row_in(lam, y, cells),
            Method::Mill(m) => m.world_row_in(lam, y, cells),
            _ => return self.forward_continuous(lng, mercator_lat(y)),
        })
    }

    /// Convert `[longitude in degrees, Mercator y]` to CRS coordinates in place.
    /// Keep each view's latitude cache even when evaluating two longitudes at once.
    pub fn project_world_rows(&self, points: &mut [[f64; 2]], cache: &LatitudeCache) {
        if points.is_empty() {
            return;
        }
        let cells = cache.cells();
        match &self.method {
            Method::LongLat => {
                for p in points {
                    let (lat, _) = cached_row_in(p[1], cells, || (row_latitude(p[1]).to_degrees(), 0.0));
                    p[1] = lat;
                }
            }
            Method::Laea(l) => self.p.batch_trig(points, 1.0, |sc, y| l.world_row_in(sc, y, cells)),
            Method::Aea(a) => self.p.batch_trig(points, a.n, |sc, y| a.world_row_in(sc, y, cells)),
            Method::Lcc(l) => self.p.batch_trig(points, l.n, |sc, y| l.world_row_in(sc, y, cells)),
            Method::Eqdc(e) => self.p.batch_trig(points, e.n, |sc, y| e.world_row_in(sc, y, cells)),
            Method::Stere(s) => self.p.batch_trig(points, 1.0, |sc, y| s.world_row_in(sc, y, cells)),
            Method::Sterea(s) => self.p.batch_trig(points, s.c, |sc, y| s.world_row_in(sc, y, cells)),
            Method::Aeqd(m) => self.p.batch_trig(points, 1.0, |sc, y| m.world_row_in(sc, y, cells)),
            Method::Ortho(m) => self.p.batch_trig(points, 1.0, |sc, y| m.world_row_in(sc, y, cells)),
            Method::Tmerc(t) => self.p.batch_lam(points, |lam, y| {
                let (taup, _) = cached_row_in(y, cells, || (t.conformal_tan(row_latitude(y)), 0.0));
                t.forward_row(lam, taup)
            }),
            Method::Merc(m) => self.p.batch_lam(points, |lam, y| m.world_row_in(lam, y, cells)),
            Method::EqEarth(e) => self.p.batch_lam(points, |lam, y| e.world_row_in(lam, y, cells)),
            Method::Moll(m) => self.p.batch_lam(points, |lam, y| m.world_row_in(lam, y, cells)),
            Method::Robin(r) => self.p.batch_lam(points, |lam, y| r.world_row_in(lam, y, cells)),
            Method::Sinu(s) => self.p.batch_lam(points, |lam, y| s.world_row_in(lam, y, cells)),
            Method::NatEarth(n) => self.p.batch_lam(points, |lam, y| n.world_row_in(lam, y, cells)),
            Method::Eckert(e, a) => self.p.batch_lam(points, |lam, y| e.world_row_in(*a, lam, y, cells)),
            Method::Eqc(e) => self.p.batch_lam(points, |lam, y| e.world_row_in(lam, y, cells)),
            Method::Cea(c) => self.p.batch_lam(points, |lam, y| c.world_row_in(lam, y, cells)),
            Method::Mill(m) => self.p.batch_lam(points, |lam, y| m.world_row_in(lam, y, cells)),
            _ => {
                for p in points {
                    *p = self.forward_continuous(p[0], mercator_lat(p[1]));
                }
            }
        }
    }

    /// `forward` without folding the longitude into `lon_0` ± 180°: past the projection's
    /// antimeridian its formulas continue beyond the edge of the map, so geometry crossing it
    /// stays continuous.
    pub fn forward_continuous(&self, lng: f64, lat: f64) -> [f64; 2] {
        let phi = lat.clamp(-90.0, 90.0).to_radians();
        let lam = self.p.lam(lng);
        self.p.out(match &self.method {
            Method::LongLat => return [lng, phi.to_degrees()],
            Method::Tmerc(t) => t.forward(lam, phi),
            Method::Merc(m) => m.forward(lam, phi),
            Method::Lcc(l) => l.forward(lam, phi),
            Method::Stere(s) => s.forward(lam, phi),
            Method::Laea(l) => l.forward(lam, phi),
            Method::EqEarth(e) => e.forward(lam, phi),
            Method::Geos(g) => g.forward(lam, phi),
            Method::Aea(m) => m.forward(lam, phi),
            Method::Sterea(m) => m.forward(lam, phi),
            Method::Omerc(m) => m.forward(lam, phi),
            Method::Eqc(m) => m.forward(lam, phi),
            Method::Aeqd(m) => m.forward(lam, phi),
            Method::Guam(m) => m.forward(lam, phi),
            Method::Ortho(m) => m.forward(lam, phi),
            Method::Oval(m, a) => m.forward(*a, lam, phi),
            Method::Eckert(m, a) => m.forward(*a, lam, phi),
            Method::Perspective(m) => m.forward(lam, phi),
            Method::Moll(m) => m.forward(lam, phi),
            Method::Robin(m) => m.forward(lam, phi),
            Method::Sinu(m) => m.forward(lam, phi),
            Method::Krovak(m) => m.forward(lam, phi),
            Method::Cass(m) => m.forward(lam, phi),
            Method::Eqdc(m) => m.forward(lam, phi),
            Method::Poly(m) => m.forward(lam, phi),
            Method::Cea(m) => m.forward(lam, phi),
            Method::NatEarth(m) => m.forward(lam, phi),
            Method::Wintri(m) => m.forward(lam, phi),
            Method::Mill(m) => m.forward(lam, phi),
            Method::ColUrban(m) => m.forward(lam, phi),
        })
    }

    /// Width in degrees of the latitude bands whose polynomial fits may disagree at their joins.
    pub fn latitude_band_width(&self) -> Option<f64> {
        matches!(self.method, Method::Robin(_)).then_some(5.0)
    }

    /// The center of the longitudes the projection maps (its antimeridian is 180° away), or
    /// `None` for longlat, which maps any longitude.
    pub fn central_meridian(&self) -> Option<f64> {
        (!matches!(self.method, Method::LongLat)).then_some(self.p.lon_0)
    }

    /// Longitude/latitude on the map around which the projection's domain is star-shaped (on the
    /// map, any straight line out from it leaves the map once): its central meridian on the
    /// equator, or the view center for a perspective or orthographic projection.
    pub fn center(&self) -> [f64; 2] {
        let lat = match &self.method {
            Method::Ortho(o) => o.lat_0,
            Method::Perspective(p) => p.lat_0,
            _ => 0.0,
        };
        [self.p.lon_0, lat]
    }

    /// Whether no two places of the domain share a point of the map. Far from their center, some
    /// methods made for one region fold over what they have drawn (e.g. the series of Cassini).
    pub fn one_to_one(&self) -> bool {
        !matches!(
            self.method,
            Method::Tmerc(_)
                | Method::Omerc(_)
                | Method::Krovak(_)
                | Method::Cass(_)
                | Method::Poly(_)
                | Method::ColUrban(_)
        )
    }

    /// Radius in CRS units for a spherical orthographic projection with a
    /// conventional origin, for bounding chord errors near the horizon.
    pub fn orthographic_sphere_radius(&self) -> Option<f64> {
        let Method::Ortho(o) = &self.method else { return None };
        let r = o.sphere_radius()?;
        (self.p.lon_0.abs() <= 360.0 && self.p.origin.iter().all(|v| v.abs() <= r)).then_some(r / self.p.to_meter)
    }

    /// Whether the edge of the domain is infinitely far out on the map, as a gnomonic projection's
    /// horizon is.
    pub fn edge_at_infinity(&self) -> bool {
        matches!(&self.method, Method::Perspective(p) if p.edge_at_infinity())
    }

    /// CRS units in a turn of Web Mercator's equator: the zoom of a scale is read as Web Mercator's
    /// (OGC scale denominators).
    pub fn units_per_turn(&self) -> f64 {
        match &self.method {
            Method::LongLat => 360.0,
            _ => 2.0 * PI * 6378137.0 / self.p.to_meter,
        }
    }

    /// CRS units → degrees, `None` outside the projection's domain.
    pub fn inverse(&self, xy: [f64; 2]) -> Option<[f64; 2]> {
        if matches!(self.method, Method::LongLat) {
            return (xy[1].abs() <= 90.0 && xy[0].is_finite()).then_some(xy);
        }
        let xy = self.p.local(xy);
        let [lam, phi] = match &self.method {
            Method::LongLat => unreachable!(),
            Method::Tmerc(t) => t.inverse(xy, false),
            Method::Merc(m) => m.inverse(xy),
            Method::Lcc(l) => l.inverse(xy),
            Method::Stere(s) => s.inverse(xy),
            Method::Laea(l) => l.inverse(xy),
            Method::EqEarth(e) => e.inverse(xy),
            Method::Geos(g) => g.inverse(xy),
            Method::Aea(m) => m.inverse(xy),
            Method::Sterea(m) => m.inverse(xy),
            Method::Omerc(m) => m.inverse(xy),
            Method::Eqc(m) => m.inverse(xy),
            Method::Aeqd(m) => m.inverse(xy),
            Method::Guam(m) => m.inverse(xy),
            Method::Ortho(m) => m.inverse(xy),
            Method::Oval(m, a) => m.inverse(*a, xy),
            Method::Eckert(m, a) => m.inverse(*a, xy),
            Method::Perspective(m) => m.inverse(xy),
            Method::Moll(m) => m.inverse(xy),
            Method::Robin(m) => m.inverse(xy),
            Method::Sinu(m) => m.inverse(xy),
            Method::Krovak(m) => m.inverse(xy),
            Method::Cass(m) => m.inverse(xy),
            Method::Eqdc(m) => m.inverse(xy),
            Method::Poly(m) => m.inverse(xy),
            Method::Cea(m) => m.inverse(xy),
            Method::NatEarth(m) => m.inverse(xy),
            Method::Wintri(m) => m.inverse(xy),
            Method::Mill(m) => m.inverse(xy),
            Method::ColUrban(m) => m.inverse(xy),
        };
        self.degrees([lam, phi])
    }

    /// `inverse` for drawing, which may be off by a few millimetres on the ground.
    #[doc(hidden)]
    pub fn inverse_approx(&self, xy: [f64; 2]) -> Option<[f64; 2]> {
        match &self.method {
            Method::Tmerc(t) => self.degrees(t.inverse(self.p.local(xy), true)),
            Method::Aeqd(m) => self.degrees(m.inverse_approx(self.p.local(xy))),
            _ => self.inverse(xy),
        }
    }

    /// Whether `inverse` has a point here.
    #[doc(hidden)]
    pub fn has_inverse(&self, xy: [f64; 2]) -> bool {
        match &self.method {
            Method::Tmerc(t) => self.p.lon_0.is_finite() && t.contains(self.p.local(xy)),
            Method::Aeqd(m) => m.contains(self.p.local(xy)),
            _ => self.inverse(xy).is_some(),
        }
    }

    fn degrees(&self, [lam, phi]: [f64; 2]) -> Option<[f64; 2]> {
        let lon_0 = self.p.lon_0;
        let r = [(lon_0 + lam.to_degrees() + 540.0).rem_euclid(360.0) - 180.0, phi.to_degrees()];
        (r[0].is_finite() && r[1].is_finite()).then_some(r)
    }
}

/// Central meridian, false origin and unit, shared by the projected methods: they work in radians
/// relative to `lon_0` and in metres relative to `origin`.
#[derive(Debug, Clone, Copy)]
struct Origin {
    lon_0: f64,
    origin: [f64; 2],
    /// Metres per CRS unit.
    to_meter: f64,
    inv_to_meter: f64,
}

impl Origin {
    #[inline]
    fn batch_trig(&self, points: &mut [[f64; 2]], scale: f64, project: impl Fn((f64, f64), f64) -> [f64; 2]) {
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        let points = {
            let (pairs, rest) = points.as_chunks_mut::<2>();
            for [a, b] in pairs {
                let [sa, sb] = crate::trig::x2::pair(scale * self.lam(a[0]), scale * self.lam(b[0]));
                *a = self.out(project(sa, a[1]));
                *b = self.out(project(sb, b[1]));
            }
            rest
        };
        for p in points {
            *p = self.out(project((scale * self.lam(p[0])).fast_sin_cos(), p[1]));
        }
    }

    #[inline]
    fn batch_lam(&self, points: &mut [[f64; 2]], project: impl Fn(f64, f64) -> [f64; 2]) {
        for p in points {
            *p = self.out(project(self.lam(p[0]), p[1]));
        }
    }

    /// Longitude difference from the central meridian, in radians.
    #[inline]
    fn lam(&self, lng: f64) -> f64 {
        (lng - self.lon_0).to_radians()
    }

    #[inline]
    fn out(&self, p: [f64; 2]) -> [f64; 2] {
        if self.to_meter == 1.0 {
            [self.origin[0] + p[0], self.origin[1] + p[1]]
        } else {
            [(self.origin[0] + p[0]) * self.inv_to_meter, (self.origin[1] + p[1]) * self.inv_to_meter]
        }
    }
    #[inline]
    fn local(&self, p: [f64; 2]) -> [f64; 2] {
        [p[0] * self.to_meter - self.origin[0], p[1] * self.to_meter - self.origin[1]]
    }
}

/// NaN outside `[-π, π]` longitudes: the outline of a world map.
fn within_outline([lam, phi]: [f64; 2]) -> [f64; 2] {
    if lam.abs() <= PI + 1e-9 && phi.abs() <= FRAC_PI_2 + 1e-9 { [lam, phi] } else { [f64::NAN; 2] }
}
