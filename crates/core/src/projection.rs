//! Adapt a geographic CRS or the MapLibre globe camera to the renderer's projected view.

use crate::Error;
pub(crate) use ml2d_projection::LatitudeCache;
#[cfg(test)]
pub(crate) use ml2d_projection::test_crs;
use ml2d_projection::trig::FastSinCos;
use std::f64::consts::{FRAC_PI_2, PI};

/// A CRS's projection from and to longitude/latitude, as [`crate::reproject::ProjectedView`] uses it.
#[derive(Debug)]
pub struct Projection(Method);

#[derive(Debug)]
enum Method {
    Crs(ml2d_projection::Projection),
    Globe(Globe),
}

/// The inverse of a globe's projection, apart from the projection itself.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GlobeInverse(Globe);

impl GlobeInverse {
    /// See [`Projection::inverse`].
    pub(crate) fn lnglat(&self, xy: [f64; 2]) -> Option<[f64; 2]> {
        self.0.lnglat(xy)
    }
}

pub(crate) struct PatternGrid<'a> {
    g: &'a Globe,
    lon: Vec<(f64, f64)>,
}

#[derive(Clone, Copy)]
pub(crate) struct PatternVertex {
    pub clip: [f64; 3],
    pub d: f64,
    pub uv: [f64; 2],
}

impl PatternGrid<'_> {
    pub fn cells(&self) -> usize {
        self.lon.len() - 1
    }

    pub fn row(&self, j: usize, buf: &mut Vec<PatternVertex>) {
        let g = self.g;
        let n = self.cells();
        let v = j as f64 / n as f64;
        let (s, c) = crate::tile::mercator_lat(v).to_radians().fast_sin_cos();
        buf.clear();
        for (i, &(sl, cl)) in self.lon.iter().enumerate() {
            let x = c * sl;
            let y = s * g.cosph0 - c * cl * g.sinph0;
            let z = s * g.sinph0 + c * cl * g.cosph0;
            let w = g.dist + g.radius * (1. - z);
            // GL JS multiplies globeComputeClippingZ by clip.w before clipping.
            buf.push(PatternVertex {
                clip: [g.dist * g.radius * x, g.dist * g.radius * y, w],
                d: (z - g.horizon_z) * w,
                uv: [i as f64 / n as f64, v],
            });
        }
    }
}

impl Projection {
    /// PROJJSON of a geographic or projected CRS (or of a bound or compound CRS of one, its datum
    /// shift and vertical part ignored).
    pub fn parse(projjson: &str) -> Result<Projection, Error> {
        Ok(Self(Method::Crs(ml2d_projection::Projection::parse(projjson)?)))
    }

    /// MapLibre GL JS's vertical-perspective globe (and its transition to Web Mercator), returning
    /// CSS pixels centered on `center` at `bearing = 0` (+x east, +y north).
    pub(crate) fn globe(center: [f64; 2], radius_px: f64, dist_px: f64, world_size: f64, globeness: f64) -> Projection {
        Self(Method::Globe(Globe::new(center, radius_px, dist_px, world_size, globeness)))
    }

    /// Tilt the camera of a globe by a pitch in degrees, for an output that is then turned by `bearing`.
    pub(crate) fn tilted(self, pitch: f64, bearing: f64) -> Projection {
        match self.0 {
            Method::Globe(g) => Self(Method::Globe(g.tilted(pitch.to_radians(), bearing.to_radians()))),
            _ => self,
        }
    }

    /// The Mercator position (world = 1) on a flat map, tilted or not, at `xy`, times the third value, which is positive below
    /// the horizon. All three are linear in `xy`.
    pub(crate) fn flat_inverse(&self, xy: [f64; 2]) -> Option<[f64; 3]> {
        let Method::Globe(g) = &self.0 else { return None };
        if g.globeness != 0.0 {
            return None;
        }
        let tilt =
            g.tilt.unwrap_or(GlobeCamera { pitch: Tilt { sin: 0., cos: 1. }, up: [0.0, 1.0], near: 0.0, far: 1.0 });
        // Where the ray meets the flat map.
        let [dx, dy, dz] = tilt.ray(xy, g.dist);
        let (t, back, w) = (g.dist * tilt.pitch.cos, g.dist * tilt.pitch.sin, -dz);
        let east = (t * dx - tilt.up[0] * back * w) / g.world_size;
        let north = (t * dy - tilt.up[1] * back * w) / g.world_size;
        Some([crate::tile::mercator_x(g.lon_0) * w + east, g.center_my * w - north, w])
    }

    /// The least third value of `flat_inverse` where the map shows.
    pub(crate) fn flat_end(&self) -> f64 {
        match &self.0 {
            Method::Globe(g) => g.tilt.map_or(0., |tilt| g.dist * g.map_end(&tilt)),
            _ => 0.0,
        }
    }

    /// For a tilted camera of a globe: the sine and cosine of the pitch, those of the angle between its
    /// axis and the center of the globe, and its distance from there in radii.
    pub(crate) fn tilt(&self) -> Option<([f64; 2], [f64; 2], f64)> {
        let Method::Globe(Globe { tilt: Some(t), .. }) = &self.0 else { return None };
        Some(([t.pitch.sin, t.pitch.cos], [t.pitch.sin / t.far, (t.near + t.pitch.cos) / t.far], t.far))
    }

    /// Degrees → CRS units.
    pub fn forward(&self, lng: f64, lat: f64) -> [f64; 2] {
        match &self.0 {
            Method::Crs(p) => p.forward(lng, lat),
            Method::Globe(g) => {
                let lng = if (lng - g.lon_0).abs() <= 180.0 {
                    lng
                } else {
                    g.lon_0 + (lng - g.lon_0 + 540.0).rem_euclid(360.0) - 180.0
                };
                self.forward_continuous(lng, lat)
            }
        }
    }

    /// Project without folding longitudes outside the central meridian ±180°.
    pub fn forward_continuous(&self, lng: f64, lat: f64) -> [f64; 2] {
        match &self.0 {
            Method::Crs(p) => p.forward_continuous(lng, lat),
            Method::Globe(g) => g.forward(g.lam(lng), lat.clamp(-90., 90.).to_radians()),
        }
    }

    /// CRS units → degrees, `None` outside the projection's domain.
    pub fn inverse(&self, xy: [f64; 2]) -> Option<[f64; 2]> {
        match &self.0 {
            Method::Crs(p) => p.inverse(xy),
            Method::Globe(g) => g.lnglat(xy),
        }
    }

    pub(crate) fn globe_inverse(&self) -> Option<GlobeInverse> {
        let Method::Globe(g) = &self.0 else { return None };
        Some(GlobeInverse(*g))
    }

    /// `inverse` for drawing, which may be off by a few millimetres on the ground.
    pub(crate) fn inverse_approx(&self, xy: [f64; 2]) -> Option<[f64; 2]> {
        match &self.0 {
            Method::Crs(p) => p.inverse_approx(xy),
            Method::Globe(_) => self.inverse(xy),
        }
    }

    /// Whether `inverse` has a point here.
    pub(crate) fn has_inverse(&self, xy: [f64; 2]) -> bool {
        match &self.0 {
            Method::Crs(p) => p.has_inverse(xy),
            Method::Globe(_) => self.inverse(xy).is_some(),
        }
    }

    pub(crate) fn project_world_row(&self, lng: f64, y: f64, cache: &LatitudeCache) -> [f64; 2] {
        match &self.0 {
            Method::Crs(p) => p.project_world_row(lng, y, cache),
            Method::Globe(g) if g.globeness >= 0.9999 => {
                if g.y_hidden(y) {
                    return [f64::NAN; 2];
                }
                let lam = g.globe_lam(lng);
                if g.definitely_hidden(lam, y) {
                    return [f64::NAN; 2];
                }
                let (sinphi, cosphi) = cache.mercator_sin_cos(y);
                g.forward_pure_row(lam, sinphi, cosphi).0
            }
            Method::Globe(_) => self.forward_continuous(lng, crate::tile::mercator_lat(y)),
        }
    }

    /// Convert `[longitude in degrees, Mercator y]` to CRS coordinates in place.
    /// Keep each view's latitude cache even when evaluating two longitudes at once.
    pub(crate) fn project_world_rows(&self, points: &mut [[f64; 2]], cache: &LatitudeCache) {
        if let Method::Crs(p) = &self.0 {
            return p.project_world_rows(points, cache);
        }
        let scalar = |points: &mut [[f64; 2]]| {
            for p in points {
                *p = self.project_world_row(p[0], p[1], cache);
            }
        };
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        let points = {
            let (pairs, rest) = points.as_chunks_mut::<2>();
            match &self.0 {
                Method::Globe(g) if g.globeness >= 0.9999 => {
                    for [a, b] in pairs {
                        if g.y_hidden(a[1]) && g.y_hidden(b[1]) {
                            *a = [f64::NAN; 2];
                            *b = [f64::NAN; 2];
                            continue;
                        }
                        let (la, lb) = (g.globe_lam(a[0]), g.globe_lam(b[0]));
                        if g.definitely_hidden(la, a[1]) && g.definitely_hidden(lb, b[1]) {
                            *a = [f64::NAN; 2];
                            *b = [f64::NAN; 2];
                            continue;
                        }
                        match g.forward_pure_rows2(la, lb, a[1], b[1]) {
                            Some([pa, pb]) => (*a, *b) = (pa, pb),
                            None => {
                                *a = self.project_world_row(a[0], a[1], cache);
                                *b = self.project_world_row(b[0], b[1], cache);
                            }
                        }
                    }
                }
                _ => return scalar(points),
            }
            rest
        };
        scalar(points);
    }

    /// Mercator `y` range `[min_y, max_y]` (world = 1) outside which every point is behind a pure
    /// globe's horizon at all longitudes. `None` except on a pure globe.
    pub(crate) fn globe_visible_y_range(&self) -> Option<[f64; 2]> {
        match &self.0 {
            Method::Globe(g) if g.globeness >= 0.9999 && g.tilt.is_none() => Some([g.min_visible_y, g.max_visible_y]),
            _ => None,
        }
    }

    /// Whether the map reaches the north (`side` 1) or south (-1) pole, rather than growing without
    /// end towards it, as Mercator and the far side of conic and stereographic projections do.
    pub(crate) fn reaches_pole(&self, side: f64) -> bool {
        let lng = self.center()[0];
        // There, each tenth of the distance to the pole adds as much map as the last, or more.
        let [a, b] = [1e-4, 1e-6].map(|d| self.forward_continuous(lng, side * (90.0 - d)));
        // Hidden: nothing of it shows anyway.
        !a[0].is_finite() || !b[0].is_finite() || (a[0] - b[0]).hypot(a[1] - b[1]) < 0.05 * self.units_per_turn()
    }

    /// Width in degrees of the latitude bands whose polynomial fits may disagree at their joins.
    pub(crate) fn latitude_band_width(&self) -> Option<f64> {
        match &self.0 {
            Method::Crs(p) => p.latitude_band_width(),
            Method::Globe(_) => None,
        }
    }

    /// The center of the longitudes the projection maps (its antimeridian is 180° away), or
    /// `None` for longlat, which maps any longitude.
    pub fn central_meridian(&self) -> Option<f64> {
        match &self.0 {
            Method::Crs(p) => p.central_meridian(),
            Method::Globe(g) => Some(g.lon_0),
        }
    }

    /// Longitude/latitude on the map around which the projection's domain is star-shaped (on the
    /// map, any straight line out from it leaves the map once): its central meridian on the
    /// equator, or the view center for a perspective or orthographic projection.
    pub fn center(&self) -> [f64; 2] {
        match &self.0 {
            Method::Crs(p) => p.center(),
            Method::Globe(g) => [g.lon_0, g.lat_0],
        }
    }

    pub(crate) fn one_to_one(&self) -> bool {
        matches!(&self.0, Method::Crs(p) if p.one_to_one())
    }

    pub(crate) fn orthographic_sphere_radius(&self) -> Option<f64> {
        match &self.0 {
            Method::Crs(p) => p.orthographic_sphere_radius(),
            Method::Globe(_) => None,
        }
    }

    /// Whether the edge of the domain is infinitely far out on the map.
    pub(crate) fn edge_at_infinity(&self) -> bool {
        matches!(&self.0, Method::Crs(p) if p.edge_at_infinity())
    }

    /// CRS units in a turn of Web Mercator's equator: the zoom of a scale is read as Web Mercator's
    /// (OGC scale denominators).
    pub fn units_per_turn(&self) -> f64 {
        match &self.0 {
            Method::Crs(p) => p.units_per_turn(),
            Method::Globe(g) => g.world_size,
        }
    }

    /// Tangent-plane coordinates in CSS pixels for a camera that still has to
    /// apply its own pitch. A tilted globe has already applied that rotation.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn globe_surface(&self, lng: f64, lat: f64, elevation: f64) -> Option<[f64; 3]> {
        let Method::Globe(g) = &self.0 else { return None };
        if g.tilt.is_some() {
            return None;
        }
        let lam = if g.globeness >= 0.9999 { g.globe_lam(lng) } else { g.lam(lng) };
        let phi = lat.to_radians();
        let ([x, y], w, z) = g.forward_vp(lam, phi);
        if g.globeness > 0.2 && z < g.horizon_z - 1e-12 {
            return None;
        }
        let radial = 1. + elevation / g.radius;
        let sphere = [x * radial, y * radial, g.dist - w + elevation * z];
        if g.globeness >= 0.9999 {
            return Some(sphere);
        }
        // Blend before division by w, as in the globe transition.
        let [u, v] = g.flat(lam, phi);
        let flat = [u, v, elevation];
        Some(std::array::from_fn(|i| flat[i] * (1. - g.globeness) + sphere[i] * g.globeness))
    }

    /// For a `Globe` projection: perspective scale factor `d / w` (`camera_to_center / clip_w`) at
    /// `(lng, lat)` in degrees. Returns `1.0` for non-globe projections.
    pub(crate) fn globe_perspective_scale(&self, lng: f64, lat: f64) -> f64 {
        let Method::Globe(g) = &self.0 else { return 1.0 };
        let phi = lat.clamp(-90.0, 90.0).to_radians();
        let lam = g.lam(lng);
        let (_, gw, _) = g.forward_vp(lam, phi);
        let flat = if g.tilt.is_some() { g.flat_camera(g.flat(lam, phi)).1 } else { g.dist };
        let w = flat * (1.0 - g.globeness) + gw * g.globeness;
        if w > 1e-12 { g.dist / w } else { 1.0 }
    }

    /// Whether a point is too close to a tilted camera to show, or behind it.
    pub(crate) fn behind_camera(&self, lng: f64, lat: f64) -> bool {
        let Method::Globe(g) = &self.0 else { return false };
        if g.tilt.is_none() {
            return false;
        }
        let (lam, phi) = (g.lam(lng), lat.to_radians());
        let w = |part: f64, w: f64| if part == 0.0 { 0.0 } else { part * w };
        let flat = w(1.0 - g.globeness, g.flat_camera(g.flat(lam, phi)).1);
        flat + w(g.globeness, g.forward_vp(lam, phi).1) <= g.least_w()
    }

    /// Project a map-aligned symbol corner and keep the camera distance divided by clip w.
    pub(crate) fn globe_symbol_vertex(&self, lng: f64, y: f64, cache: &LatitudeCache) -> ([f64; 2], f64) {
        if let Method::Globe(g) = &self.0
            && g.globeness >= 0.9999
        {
            let (sinphi, cosphi) = cache.mercator_sin_cos(y);
            return g.forward_pure_row(g.globe_lam(lng), sinphi, cosphi);
        }
        // The transition blends Mercator and globe clip coordinates.
        (self.project_world_row(lng, y, cache), self.globe_perspective_scale(lng, crate::tile::mercator_lat(y)))
    }

    /// For a `Globe` projection: `(dist_ratio, in_front_of_horizon, cos_lat)` at Mercator `(lng, y)`
    /// in a single pass using `cache`.
    pub(crate) fn globe_perspective_info(&self, lng: f64, y: f64, cache: &LatitudeCache) -> (f64, bool, f64) {
        let Method::Globe(g) = &self.0 else { return (1.0, true, 1.0) };
        if !(lng.is_finite() && y.is_finite()) {
            return (1.0, false, 1.0);
        }
        let (sinphi, cosphi) = cache.mercator_sin_cos(y);
        let lam = g.lam(lng);
        let mut flat = g.dist;
        let (gw, z) = if g.globeness >= 0.9999 && g.tilt.is_none() {
            let z = sinphi * g.sinph0 + cosphi * g.cosph0 * lam.cos();
            let one_minus_z = if z > 0.9999 {
                let s_dphi = (0.5 * (sinphi.asin() - g.phi_0)).sin();
                let s_lam = (0.5 * lam).sin();
                2.0 * (s_dphi * s_dphi + cosphi * g.cosph0 * s_lam * s_lam)
            } else {
                1.0 - z
            };
            (g.dist + g.radius * one_minus_z, z)
        } else {
            let phi = crate::tile::mercator_lat(y).clamp(-90.0, 90.0).to_radians();
            let (_, gw, z) = g.forward_vp(lam, phi);
            if g.tilt.is_some() {
                flat = g.flat_camera(g.flat(lam, phi)).1;
            }
            (gw, z)
        };
        let w = flat * (1.0 - g.globeness) + gw * g.globeness;
        let dist_ratio = if w > 1e-12 { g.dist / w } else { 1.0 };
        let in_front = if g.globeness >= 0.9999 {
            z >= g.horizon_z - 1e-12 && w > g.least_w()
        } else {
            !(g.globeness > 0.2 && z < g.horizon_z - 1e-12) && w > g.least_w()
        };
        (dist_ratio, in_front, cosphi)
    }

    /// For a `Globe` (or tilted flat Mercator) projection: project Mercator `(lng, y)` raised
    /// vertically by `height_m` meters. Returns `(crs_xy, dist_ratio, in_front_of_horizon, cos_lat)`.
    pub(crate) fn globe_project_elevated(
        &self,
        lng: f64,
        y: f64,
        height_m: f64,
        cache: &LatitudeCache,
    ) -> ([f64; 2], f64, bool, f64) {
        let Method::Globe(g) = &self.0 else {
            let c = self.project_world_row(lng, y, cache);
            return (c, 1.0, c[0].is_finite(), 1.0);
        };
        if !(lng.is_finite() && y.is_finite() && height_m.is_finite()) {
            return ([f64::NAN; 2], 1.0, false, 1.0);
        }
        let (sinphi, cosphi) = cache.mercator_sin_cos(y);
        let phi = crate::tile::mercator_lat(y).clamp(-90.0, 90.0).to_radians();
        let lam = if g.globeness >= 0.9999 { g.globe_lam(lng) } else { g.lam(lng) };

        let (f_xy, f_w) = if g.globeness < 0.9999 {
            let flat_xy = g.flat(lam, phi);
            let h_px = height_m * g.world_size / (2.0 * PI * EARTH_RADIUS_M * cosphi.max(1e-6));
            match &g.tilt {
                None => (flat_xy, g.dist - h_px),
                Some(tilt) => tilt.apply(flat_xy, -h_px, g.dist),
            }
        } else {
            ([0.0; 2], g.dist)
        };

        let (s_xy, s_w, horizon_ok) = if g.globeness > 0.0 {
            let (sinlam, coslam) = lam.fast_sin_cos();
            let nx = cosphi * sinlam;
            let ny = sinphi * g.cosph0 - cosphi * g.sinph0 * coslam;
            let nz = sinphi * g.sinph0 + cosphi * g.cosph0 * coslam;
            let one_minus_z = if nz > 0.9999 {
                let s_dphi = (0.5 * (phi - g.phi_0)).sin();
                let s_lam = (0.5 * lam).sin();
                2.0 * (s_dphi * s_dphi + cosphi * g.cosph0 * s_lam * s_lam)
            } else {
                1.0 - nz
            };
            let h_r = height_m / EARTH_RADIUS_M;
            let radial = 1.0 + h_r;
            let xy = [g.radius * radial * nx, g.radius * radial * ny];
            let below = g.radius * (one_minus_z - h_r * nz);
            let (s_xy, s_w, facing, far) = match &g.tilt {
                None => (xy, g.dist + below, radial * nz, 1.0 + g.h_over_r),
                Some(tilt) => {
                    let (s_xy, s_w) = tilt.apply(xy, below, g.dist);
                    let facing = radial * tilt.facing([nx, ny], one_minus_z);
                    (s_xy, s_w, facing, tilt.far)
                }
            };
            let horizon_ok = if g.globeness > 0.2 {
                let below_h = g.horizon_z - facing;
                below_h <= 1e-12
                    || (h_r > 0.0 && below_h * below_h * far * far <= h_r * (2.0 + h_r) * (far * far - 1.0) + 1e-12)
            } else {
                true
            };
            (s_xy, s_w, horizon_ok)
        } else {
            ([0.0; 2], g.dist, true)
        };

        let w = f_w * (1.0 - g.globeness) + s_w * g.globeness;
        let in_front = horizon_ok && w > g.least_w();
        let dist_ratio = if w > 1e-12 { g.dist / w } else { 1.0 };
        let crs = if w > 1e-12 {
            [
                (f_xy[0] * (1.0 - g.globeness) + s_xy[0] * g.globeness) * dist_ratio,
                (f_xy[1] * (1.0 - g.globeness) + s_xy[1] * g.globeness) * dist_ratio,
            ]
        } else {
            [f64::NAN; 2]
        };
        (crs, dist_ratio, in_front, cosphi)
    }

    /// For a pure `Globe` projection (`globeness >= 0.9999`): CRS coordinates (even if behind the
    /// horizon, matching `globe_rotate_clip(lng, lat, 0, 0)`) and whether the point is in front of
    /// the horizon, in a single cached pass.
    pub(crate) fn globe_pure_project_world_row(&self, lng: f64, y: f64, cache: &LatitudeCache) -> ([f64; 2], bool) {
        let Method::Globe(g) = &self.0 else { return ([f64::NAN; 2], false) };
        if !(lng.is_finite() && y.is_finite()) {
            return ([f64::NAN; 2], false);
        }
        let (sinphi, cosphi) = cache.mercator_sin_cos(y);
        let lam = g.lam(lng);
        let (sinlam, coslam) = lam.fast_sin_cos();
        let z = sinphi * g.sinph0 + cosphi * g.cosph0 * coslam;
        let one_minus_z = if z > 0.9999 {
            let s_dphi = (0.5 * (sinphi.asin() - g.phi_0)).sin();
            let s_lam = (0.5 * lam).sin();
            2.0 * (s_dphi * s_dphi + cosphi * g.cosph0 * s_lam * s_lam)
        } else {
            1.0 - z
        };
        if g.tilt.is_some() {
            let ([x, y], w, z) =
                g.camera([cosphi * sinlam, sinphi * g.cosph0 - cosphi * g.sinph0 * coslam], one_minus_z);
            let s = g.dist / w;
            return ([x * s, y * s], z >= g.horizon_z - 1e-12 && w > g.least_w());
        }
        let x = g.radius * cosphi * sinlam;
        let py = g.radius * (sinphi * g.cosph0 - cosphi * g.sinph0 * coslam);
        let s = g.dist / (g.dist + g.radius * one_minus_z);
        ([x * s, py * s], z >= g.horizon_z - 1e-12)
    }

    /// For a `Globe` projection: globe radius in CSS pixels (`0.0` for non-globe projections).
    pub(crate) fn globe_radius_px(&self) -> f64 {
        match &self.0 {
            Method::Globe(g) => g.radius,
            _ => 0.0,
        }
    }

    /// Low zoom raster mesh, excluding views that need GL JS's polar fans.
    /// Cache the longitudes once and evaluate latitude once per row.
    pub(crate) fn pattern_grid(&self) -> Option<PatternGrid<'_>> {
        let Method::Globe(g) = &self.0 else { return None };
        let n = outline_cells(g.world_size)?;
        if n != 128
            || g.tilt.is_some()
            || g.globeness != 1.
            || g.phi_0.abs() + g.horizon_z.acos() >= crate::tile::MAX_LAT.to_radians()
        {
            return None;
        }
        let lon: Vec<_> = (0..=n).map(|i| g.lam(i as f64 * 360. / n as f64 - 180.).fast_sin_cos()).collect();
        Some(PatternGrid { g, lon })
    }

    /// Camera and world-grid subdivision parameters for pure-globe direct raster mesh sampling (`z < 3`).
    pub(crate) fn globe_mesh_params(&self) -> Option<GlobeMeshParams> {
        let Method::Globe(g) = &self.0 else { return None };
        if g.globeness < 0.9999 || g.tilt.is_some() {
            return None;
        }
        const Z3: f64 = 512.0 * 8.0 * (1.0 - 1e-9);
        if g.world_size >= Z3 {
            return None;
        }
        Some(GlobeMeshParams {
            lon_0_rad: g.lon_0.to_radians(),
            sinph0: g.sinph0,
            cosph0: g.cosph0,
            radius: g.radius,
            dist: g.dist,
            horizon_z: g.horizon_z,
            grid_n: 128,
        })
    }

    /// `globe_rotate_clip_limits` of Mercator `p` (world = 1) on a flat map, without its trigonometry.
    pub(crate) fn flat_clip(&self, [x, y]: [f64; 2]) -> Option<([f64; 3], [f64; 2])> {
        let Method::Globe(g) = &self.0 else { return None };
        if g.globeness != 0.0 || g.tilt.is_none() {
            return None;
        }
        let east = (x - 0.5 - g.lon_0 / 360.0) * g.world_size;
        let ([x, y], w) = g.flat_camera([east, (g.center_my - y.clamp(0.0, 1.0)) * g.world_size]);
        Some(([x * g.dist, y * g.dist, w], [1.0, (w - g.least_w()) / g.dist]))
    }

    /// For a `Globe` projection: rotate the surface unit vector at `(lng, lat)` along its local
    /// east/south tangent frame by angles `(ax, ay)` (radians, matching GL JS `globeRotateVector`)
    /// and return `([x_clip, y_clip, w_clip], clip_dist)` where `[x_clip / w_clip, y_clip / w_clip]`
    /// is CRS CSS pixels and `clip_dist >= 0.0` is in front of the globe horizon.
    pub(crate) fn globe_rotate_clip(&self, lng: f64, lat: f64, ax: f64, ay: f64) -> Option<([f64; 3], f64)> {
        let (clip, [horizon, ahead]) = self.globe_rotate_clip_limits(lng, lat, ax, ay)?;
        // Nothing next to a tilted camera or behind it shows either.
        Some((clip, horizon.min(ahead)))
    }

    /// The same with the distance in front of the horizon and in front of a tilted camera apart. Without a
    /// tilt everything is in front of it.
    pub(crate) fn globe_rotate_clip_limits(
        &self,
        lng: f64,
        lat: f64,
        ax: f64,
        ay: f64,
    ) -> Option<([f64; 3], [f64; 2])> {
        let Method::Globe(g) = &self.0 else { return None };
        let phi = lat.clamp(-90.0, 90.0).to_radians();
        let lam = g.lam(lng);
        let (sinphi, cosphi) = phi.fast_sin_cos();
        let (sinlam, coslam) = lam.fast_sin_cos();
        // Unit vector in central-meridian-aligned globe frame (+x east, +y north, +z toward lon_0).
        let vx = sinlam * cosphi;
        let vy = sinphi;
        let vz = coslam * cosphi;
        // Local east (`cross((0,1,0), v)`) and local south (`cross(east, v)`), matching GL JS `globeRotateVector`.
        let mut rx = vz;
        let mut rz = -vx;
        let rlen = (rx * rx + rz * rz).sqrt();
        if rlen > 1e-12 {
            rx /= rlen;
            rz /= rlen;
        } else {
            rx = 1.0;
            rz = 0.0;
        }
        let ux = -rz * vy;
        let uy = rz * vx - rx * vz;
        let uz = rx * vy;
        let (tx, ty) = (ax.tan(), ay.tan());
        let nx = vx + rx * tx + ux * ty;
        let ny = vy + uy * ty;
        let nz = vz + rz * tx + uz * ty;
        let nlen = (nx * nx + ny * ny + nz * nz).sqrt();
        let (nx, ny, nz) = (nx / nlen, ny / nlen, nz / nlen);
        let xp = nx;
        let yp = ny * g.cosph0 - nz * g.sinph0;
        let zp = ny * g.sinph0 + nz * g.cosph0;
        let ([x, y], gw, facing) = g.camera([xp, yp], 1.0 - zp);
        let zp = if g.tilt.is_some() { facing } else { zp };
        let ahead = |w: f64| if g.tilt.is_some() { (w - g.least_w()) / g.dist } else { f64::MAX };
        let round = [x * g.dist, y * g.dist, gw];
        if g.globeness >= 0.9999 {
            return Some((round, [zp - g.horizon_z, ahead(gw)]));
        }
        // The transition blends in the point at the same distance on the flat map, as `forward` does.
        let [x, y] = g.flat(lam, phi);
        let ([x, y], w) = g.flat_camera([x + ax * g.radius, y - ay * g.radius]);
        let flat = [x * g.dist, y * g.dist, w];
        let clip_d = if g.globeness > 0.2 { zp - g.horizon_z } else { 1.0 };
        let at: [f64; 3] = std::array::from_fn(|i| flat[i] + (round[i] - flat[i]) * g.globeness);
        Some((at, [clip_d, ahead(at[2])]))
    }

    /// For a `Globe` projection: rotate the surface unit vector at `(lng, lat)` along its local
    /// east/south tangent frame by angles `(ax, ay)` (radians, matching GL JS `globeRotateVector`)
    /// and project to CRS CSS pixels (`[NaN, NaN]` if behind the horizon).
    pub(crate) fn globe_rotate_forward(&self, lng: f64, lat: f64, ax: f64, ay: f64) -> [f64; 2] {
        let Some(([xc, yc, gw], clip_d)) = self.globe_rotate_clip(lng, lat, ax, ay) else {
            return [f64::NAN; 2];
        };
        if clip_d < -1e-12 {
            return [f64::NAN; 2];
        }
        [xc / gw, yc / gw]
    }

    /// For a `Globe` projection: exact maximum visible disk radius in CSS pixels (`f64::INFINITY` if not a pure globe disk).
    pub(crate) fn globe_disk_radius_px(&self) -> f64 {
        match &self.0 {
            Method::Globe(g) if g.globeness >= 0.9999 && g.tilt.is_none() => {
                g.radius * (g.h_over_r / (2.0 + g.h_over_r)).sqrt()
            }
            _ => f64::INFINITY,
        }
    }

    /// Where the line `from + t * step` in the CRS enters and leaves what a tilted camera sees of a pure globe, as a
    /// range of `t` that is empty where it misses the globe. `None` for other projections and cameras.
    pub(crate) fn tilted_globe_span(&self, from: [f64; 2], step: [f64; 2]) -> Option<std::ops::Range<f64>> {
        match &self.0 {
            Method::Globe(g) if g.globeness >= 0.9999 => g.tilt.map(|tilt| tilt.span(from, step, g.dist)),
            _ => None,
        }
    }

    /// Whether a pure globe may show part of the Mercator `tile` ([x0, y0, x1, y1], world = 1) where
    /// `a * x + b * y <= c` in the CRS for each of `edges`. Each edge of the view and the horizon are
    /// planes through the globe, which the tile is tested against one by one.
    pub(crate) fn globe_shows(&self, tile: [f64; 4], edges: [[f64; 3]; 4]) -> bool {
        match &self.0 {
            Method::Globe(g) if g.globeness >= 0.9999 => g.shows(tile, edges),
            _ => true,
        }
    }

    /// Squared CRS radius within which any Mercator segment of world length at most
    /// `max_world_dist` whose endpoints both lie inside this radius is guaranteed to stay
    /// strictly inside the visible globe hemisphere. Returns `0.0` outside pure Globe.
    pub(crate) fn globe_safe_radius_sq(&self, max_world_dist: f64) -> f64 {
        let Method::Globe(g) = &self.0 else { return 0.0 };
        if g.globeness < 0.9999 || g.tilt.is_some() || !(max_world_dist >= 0.0 && max_world_dist.is_finite()) {
            return 0.0;
        }
        // Web Mercator's local spherical scale is `2π cos(φ) <= 2π`, so a segment of Mercator
        // length `d` has spherical arc length at most `2π d`. Every point on it is within
        // `π d` of an endpoint, so keeping both endpoints at least `π d` inside the horizon
        // guarantees the whole segment is visible.
        let half_arc = std::f64::consts::PI * max_world_dist;
        let theta_h = g.horizon_z.clamp(-1.0, 1.0).acos();
        if half_arc >= theta_h {
            return 0.0;
        }
        let theta = (theta_h - half_arc - 1e-9).max(0.0);
        let (s, c) = theta.fast_sin_cos();
        let r = g.radius * s * g.dist / (g.dist + g.radius * (1.0 - c));
        r * r
    }

    /// For a pure `Globe` projection: what MapLibre GL JS's tile mesh draws along the horizon.
    /// GL JS draws backgrounds and rasters as flat triangles between vertices on the sphere,
    /// `cells` quads around the world, cut at the horizon plane. Their outline is inside the
    /// sphere's by up to a chord's sagitta. Returns the cut triangles near the horizon (CRS CSS
    /// pixels) and the radius within which the mesh covers everything, or `None` if `skip`
    /// says that radius already holds all that is needed.
    pub(crate) fn globe_limb_mesh(&self, skip: impl FnOnce(f64) -> bool) -> Option<(Vec<[[f64; 2]; 3]>, f64)> {
        let Method::Globe(g) = &self.0 else { return None };
        if g.globeness < 0.9999 || g.tilt.is_some() {
            return None;
        }
        let cells = outline_cells(g.world_size)?;
        let screen = |[x, y, z]: [f64; 3]| {
            let s = g.dist / (g.dist + g.radius * (1.0 - z));
            [x * s, y * s]
        };
        let ring = |z: f64| screen([g.radius * (1.0 - z * z).sqrt(), 0.0, z])[0];
        // The longest chord is a pole's (from Web Mercator's last latitude). Triangles wholly more
        // than `band` in front of the horizon plane end inside `inner`, four of its sagittas in.
        let sagitta = ring(g.horizon_z) * (1.0 - (45f64.to_radians() - crate::tile::MAX_LAT.to_radians() / 2.0).cos());
        let mut band = 0.01;
        while band < (1.0 - g.horizon_z) / 2.0 && ring(g.horizon_z) - ring(g.horizon_z + band) < 4.0 * sagitta {
            band *= 1.25;
        }
        let band = band.min((1.0 - g.horizon_z) / 2.0);
        let inner = ring(g.horizon_z + band) * (1.0 - 1e-9);
        if skip(inner) {
            return None;
        }
        // Precompute longitude trig once (`cells + 1` values instead of `(cells + 3) * (cells + 1)`).
        let lon_trig: Vec<(f64, f64, f64)> = (0..=cells)
            .map(|i| {
                let lam = g.lam(i as f64 / cells as f64 * 360.0 - 180.0);
                let (sinlam, coslam) = lam.fast_sin_cos();
                let s_lam = (0.5 * lam).sin();
                (sinlam, coslam, s_lam * s_lam)
            })
            .collect();
        let row_phi = |j: isize| -> f64 {
            match j {
                -1 => std::f64::consts::FRAC_PI_2,
                j if j > cells as isize => -std::f64::consts::FRAC_PI_2,
                j => crate::tile::mercator_lat(j as f64 / cells as f64).to_radians(),
            }
        };
        let fill_row = |j: isize, buf: &mut Vec<[f64; 3]>| -> (f64, f64) {
            let phi = row_phi(j);
            let (sinphi, cosphi) = phi.fast_sin_cos();
            let s_dphi = (0.5 * (phi - g.phi_0)).sin();
            let s_dphi2 = s_dphi * s_dphi;
            let cosphi_cosph0 = cosphi * g.cosph0;
            let r_cosphi = g.radius * cosphi;
            let r_sinphi_cosph0 = g.radius * sinphi * g.cosph0;
            let r_cosphi_sinph0 = g.radius * cosphi * g.sinph0;
            buf.clear();
            for &(sinlam, coslam, s_lam2) in &lon_trig {
                let z = 1.0 - 2.0 * (s_dphi2 + cosphi_cosph0 * s_lam2);
                let x = r_cosphi * sinlam;
                let y = r_sinphi_cosph0 - r_cosphi_sinph0 * coslam;
                buf.push([x, y, z]);
            }
            let z_max = sinphi * g.sinph0 + cosphi_cosph0;
            let z_min = sinphi * g.sinph0 - cosphi_cosph0;
            (z_min, z_max)
        };
        let mut triangles = Vec::new();
        let mut cut = |corners: [[f64; 3]; 3]| {
            let d = corners.map(|p| p[2] - g.horizon_z);
            if d.iter().all(|&v| v < 0.0) || d.iter().all(|&v| v > band) {
                return;
            }
            let mut ring = [[0.0; 2]; 4];
            let mut n = 0;
            for i in 0..3 {
                let (p, q, dp, dq) = (corners[i], corners[(i + 1) % 3], d[i], d[(i + 1) % 3]);
                if dp >= 0.0 {
                    ring[n] = screen(p);
                    n += 1;
                }
                if (dp < 0.0) != (dq < 0.0) {
                    let t = dp / (dp - dq);
                    ring[n] = screen([0, 1, 2].map(|k| p[k] + t * (q[k] - p[k])));
                    n += 1;
                }
            }
            for i in 1..n.saturating_sub(1) {
                triangles.push([ring[0], ring[i], ring[i + 1]]);
            }
        };
        let mut upper = Vec::with_capacity(cells + 1);
        let mut lower = Vec::with_capacity(cells + 1);
        let (mut u_min, mut u_max) = fill_row(-1, &mut upper);
        let hi_z = g.horizon_z + band;
        for j in 0..=cells as isize + 1 {
            let (l_min, l_max) = fill_row(j, &mut lower);
            if !(u_max < g.horizon_z && l_max < g.horizon_z) && !(u_min > hi_z && l_min > hi_z) {
                for i in 0..cells {
                    // `createTileMesh`: each quad is split along its north-east to south-west diagonal.
                    cut([upper[i], lower[i], upper[i + 1]]);
                    cut([upper[i + 1], lower[i], lower[i + 1]]);
                }
            }
            std::mem::swap(&mut upper, &mut lower);
            (u_min, u_max) = (l_min, l_max);
        }
        Some((triangles, inner))
    }
}

/// GL JS halves subdivisions per tile down to 32. Across the world this gives
/// 128 cells through z2 and 256 at z3. Bound the cost at higher zooms, where
/// the horizon may span several tile LODs and a uniform mesh is less useful.
pub(crate) fn outline_cells(world_size: f64) -> Option<usize> {
    const Z3: f64 = 512.0 * 8.0 * (1.0 - 1e-9);
    if world_size >= 2.0 * Z3 {
        None
    } else if world_size >= Z3 {
        Some(256)
    } else {
        Some(128)
    }
}

/// Camera and subdivision parameters for projecting a pure-globe tile mesh.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GlobeMeshParams {
    pub(crate) lon_0_rad: f64,
    pub(crate) sinph0: f64,
    pub(crate) cosph0: f64,
    pub(crate) radius: f64,
    pub(crate) dist: f64,
    pub(crate) horizon_z: f64,
    pub(crate) grid_n: usize,
}

/// MapLibre GL JS's vertical-perspective globe (`pitch = 0`) and its linear clip-space transition
/// to Web Mercator (`globeness` in `(0, 1]`). Coordinates are CSS pixels centered on the camera's
/// center (+x east, +y north).
#[derive(Clone, Copy, Debug)]
struct Globe {
    lon_0: f64,
    lat_0: f64,
    phi_0: f64,
    sinph0: f64,
    cosph0: f64,
    /// Globe radius in CSS pixels (`worldSize / (2*PI) / cos(min(|lat_0|, MAX_LAT))`).
    radius: f64,
    /// Camera-to-center distance in CSS pixels (`1.5 * height`, matching GL JS's default FOV `atan(3/4)`).
    dist: f64,
    /// `dist / radius` (`P - 1`, where `P = 1 + dist / radius`).
    h_over_r: f64,
    /// Horizon clipping threshold `1 / P = radius / (radius + dist)`.
    horizon_z: f64,
    /// Upper bound on the absolute wrapped longitude of a visible point.
    max_visible_lam: f64,
    /// Mercator `y` bounds (world = 1) outside which every latitude is behind the horizon at all longitudes.
    min_visible_y: f64,
    max_visible_y: f64,
    world_size: f64,
    center_my: f64,
    globeness: f64,
    /// `horizon_z` is then compared with `GlobeCamera::facing`.
    tilt: Option<GlobeCamera>,
}

/// The radius that GL JS measures altitudes with, in meters.
pub(crate) const EARTH_RADIUS_M: f64 = 6_371_008.8;

/// The altitude in meters of a camera at a distance of `focal` from the ground in the middle of the view, for a world
/// of a given size. Both lengths are in the same unit, and `y` is the Mercator position of the middle.
pub(crate) fn altitude(cos: f64, focal: f64, world_size: f64, y: f64) -> f64 {
    let meters = EARTH_RADIUS_M * 2. * PI * crate::tile::mercator_lat(y).to_radians().cos() / world_size;
    cos * focal * meters
}

/// How steeply a camera of this pitch (as its sine and cosine) looks down at the horizon that GL JS assumes, which is
/// somewhat below the real one (`getMercatorHorizon`). It is the sine of the angle, over the cosine of that from the
/// middle of the view.
pub(crate) fn horizon_steepness([sin, cos]: [f64; 2]) -> f64 {
    const LAST_ANGLE: f64 = 89.25 * PI / 180.0;
    (0.15 * cos).max(cos - sin * (LAST_ANGLE - sin.atan2(cos)).tan())
}

/// The distance of the farthest ground along the axis of a camera, in units of that of the middle of the view
/// (`calculateNearFarZ`). `top` is the angle from there to the top of the view.
pub(crate) fn far(pitch: [f64; 2], altitude: f64, top: f64) -> f64 {
    let ([sin, cos], angle) = (pitch, pitch[0].atan2(pitch[1]));
    // GL JS shows at least what would lie 100 meters below the camera.
    let ground = (100. / altitude).max(1.);
    let reach = |up: f64| up.sin() * ground / (PI / 2. - angle - up).clamp(0.01, PI - 0.01).sin();
    let horizon = ((cos - horizon_steepness(pitch)) / sin.max(1e-12)).atan().max(0.75f64.to_radians());
    (sin * reach(top).min(reach(horizon)) + ground) * 1.01
}

/// The steepness, as of `horizon_steepness`, where the flat map ends for a camera at an altitude in meters.
pub(crate) fn map_end(pitch: [f64; 2], altitude: f64) -> f64 {
    pitch[1] / far(pitch, altitude, PI / 2.)
}

/// The corners of the part of a view, whose own corners are given in order, that shows the flat map. `steepness` is that
/// of `map_end` at a point, and has to be linear.
pub(crate) fn below_horizon(corners: [[f64; 2]; 4], end: f64, steepness: impl Fn([f64; 2]) -> f64) -> Vec<[f64; 2]> {
    let mut shown = Vec::with_capacity(5);
    for (i, &p) in corners.iter().enumerate() {
        let q = corners[(i + 1) % 4];
        let [a, b] = [p, q].map(|p| steepness(p) - end);
        if a >= 0. {
            shown.push(p);
        }
        if (a < 0.) != (b < 0.) {
            let part = a / (a - b);
            shown.push([0, 1].map(|k| p[k] + (q[k] - p[k]) * part));
        }
    }
    shown
}

/// Extend a convex shape, whose corners go around it clockwise with y down, to the place below the camera. What stands
/// in between can show above the ground in view.
pub(crate) fn with_foot(corners: &[[f64; 2]], foot: [f64; 2]) -> Vec<[f64; 2]> {
    let n = corners.len();
    // The foot goes between the ends of the edges that it is beyond, in place of the corner between two.
    let edge = |i: usize| {
        let (a, b) = (corners[i], corners[(i + 1) % n]);
        (b[0] - a[0]) * (foot[1] - a[1]) - (b[1] - a[1]) * (foot[0] - a[0]) < 0.
    };
    let beyond: Vec<bool> = (0..n).map(edge).collect();
    let mut out = Vec::with_capacity(n + 1);
    for i in 0..n {
        let before = beyond[(i + n - 1) % n];
        if !(before && beyond[i]) {
            out.push(corners[i]);
        }
        if beyond[i] && !before {
            out.push(foot);
        }
    }
    out
}

/// Rotation about the camera's horizontal axis. Each projection supplies
/// its own scale and origin, and applies bearing and roll separately.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Tilt {
    pub(crate) sin: f64,
    pub(crate) cos: f64,
}

impl Tilt {
    /// Screen-down displacement and distance before perspective division.
    #[cfg(any(feature = "cpu-extrusion", feature = "gpu-prototype"))]
    pub(crate) fn turn(self, down: f64, height: f64, focal: f64) -> [f64; 2] {
        [down * self.cos - height * self.sin, focal - down * self.sin - height * self.cos]
    }
}

/// The camera turned around the center of the view, away from straight down.
#[derive(Clone, Copy, Debug)]
struct GlobeCamera {
    pitch: Tilt,
    /// The direction to the top of the output, as [east, north]: the output is turned after the projection.
    up: [f64; 2],
    /// The camera's distances from the center of the view and of the globe, in radii of the globe.
    near: f64,
    far: f64,
}

impl GlobeCamera {
    /// `(xy, w)` of a point `below` the plane that touches the globe at the center of the view.
    fn apply(&self, [x, y]: [f64; 2], below: f64, dist: f64) -> ([f64; 2], f64) {
        let along = x * self.up[0] + y * self.up[1];
        let shift = along * (self.pitch.cos - 1.0) - below * self.pitch.sin;
        ([x + self.up[0] * shift, y + self.up[1] * shift], dist + below * self.pitch.cos + along * self.pitch.sin)
    }

    /// How far a point of the unit sphere faces the camera, which takes the place of its z.
    fn facing(&self, [x, y]: [f64; 2], one_minus_z: f64) -> f64 {
        let along = x * self.up[0] + y * self.up[1];
        ((1.0 - one_minus_z) * (1.0 + self.near * self.pitch.cos) - along * self.near * self.pitch.sin) / self.far
    }

    /// `Projection::tilted_globe_span`. The rays that meet the globe are a convex cone, and `inverse_vp` has the
    /// condition for one of them: `b > 0` and `b * b >= outside * |ray|^2`.
    fn span(&self, from: [f64; 2], step: [f64; 2], dist: f64) -> std::ops::Range<f64> {
        const NOTHING: std::ops::Range<f64> = 0.0..0.0;
        let start = self.ray(from, dist);
        let end = self.ray([from[0] + step[0], from[1] + step[1]], dist);
        let along: [f64; 3] = std::array::from_fn(|k| end[k] - start[k]);
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let Tilt { sin, cos } = self.pitch;
        let camera = [-self.up[0] * sin * self.near, -self.up[1] * sin * self.near, 1.0 + self.near * cos];
        let outside = self.near * (self.near + 2.0 * cos);
        let (b0, b1) = (-dot(camera, start), -dot(camera, along));
        // `a * t * t + 2 * b * t + c >= 0`.
        let a = b1 * b1 - outside * dot(along, along);
        let b = b0 * b1 - outside * dot(start, along);
        let c = b0 * b0 - outside * dot(start, start);
        let disc = b * b - a * c;
        if !(disc > 0.0) {
            return NOTHING;
        }
        let q = -(b + disc.sqrt().copysign(b));
        let (r, s) = (q / a, c / q);
        let (low, high) = (r.min(s), r.max(s));
        if a < 0.0 {
            // The other half of the cone is behind the camera.
            if b0 + b1 * (low + high) / 2.0 > 0.0 { low..high } else { NOTHING }
        } else if b1 > 0.0 {
            high..f64::INFINITY
        } else {
            f64::NEG_INFINITY..low
        }
    }

    /// The direction from the camera through a point of the output, as [east, north, towards the camera].
    fn ray(&self, [x, y]: [f64; 2], dist: f64) -> [f64; 3] {
        let along = x * self.up[0] + y * self.up[1];
        let shift = along * (self.pitch.cos - 1.0) + dist * self.pitch.sin;
        [x + self.up[0] * shift, y + self.up[1] * shift, along * self.pitch.sin - dist * self.pitch.cos]
    }
}

impl Globe {
    fn lnglat(&self, xy: [f64; 2]) -> Option<[f64; 2]> {
        let [lam, phi] = self.inverse(xy);
        let lng = self.lon_0 + lam.to_degrees();
        // Only a flat map has copies of the world.
        let lng = if self.globeness == 0. { lng } else { (lng + 540.0).rem_euclid(360.0) - 180.0 };
        let lat = phi.to_degrees();
        (lng.is_finite() && lat.is_finite()).then_some([lng, lat])
    }

    /// Tilt the camera by a pitch in radians towards what a bearing in radians puts at the top.
    fn tilted(mut self, pitch: f64, bearing: f64) -> Self {
        if pitch != 0.0 {
            let ((sin, cos), (east, north)) = (pitch.sin_cos(), bearing.sin_cos());
            let near = self.h_over_r;
            let far = (1.0 + near * (near + 2.0 * cos)).sqrt();
            self.tilt = Some(GlobeCamera { pitch: Tilt { sin, cos }, up: [east, north], near, far });
            self.horizon_z = 1.0 / far;
        }
        self
    }

    fn map_end(&self, tilt: &GlobeCamera) -> f64 {
        map_end([tilt.pitch.sin, tilt.pitch.cos], tilt.pitch.cos * self.dist * EARTH_RADIUS_M / self.radius)
    }

    /// How far a point must be in front of the camera. No ground in view is closer, whatever the pitch and the roll,
    /// unless the view is 14 times as wide as it is high.
    fn least_w(&self) -> f64 {
        self.tilt.map_or(1e-12, |tilt| (0.2 * tilt.pitch.cos).min(0.1) * self.dist)
    }

    /// `(xy, w, z)` in front of the division by w, from a point relative to the center of the view.
    #[inline]
    fn camera(&self, [x, y]: [f64; 2], one_minus_z: f64) -> ([f64; 2], f64, f64) {
        let (xy, below) = ([self.radius * x, self.radius * y], self.radius * one_minus_z);
        match &self.tilt {
            None => (xy, self.dist + below, 1.0 - one_minus_z),
            Some(tilt) => {
                let (xy, w) = tilt.apply(xy, below, self.dist);
                (xy, w, tilt.facing([x, y], one_minus_z))
            }
        }
    }

    /// The same of a point of the flat map.
    #[inline]
    fn flat_camera(&self, xy: [f64; 2]) -> ([f64; 2], f64) {
        self.tilt.as_ref().map_or((xy, self.dist), |tilt| tilt.apply(xy, 0.0, self.dist))
    }

    /// The point of the flat map at a longitude difference and a latitude in radians.
    fn flat(&self, lam: f64, phi: f64) -> [f64; 2] {
        let my = crate::tile::mercator_y(phi.to_degrees().clamp(-crate::tile::MAX_LAT, crate::tile::MAX_LAT));
        [lam / (2.0 * PI) * self.world_size, -(my - self.center_my) * self.world_size]
    }

    /// Longitude difference from the central meridian, in radians.
    fn lam(&self, lng: f64) -> f64 {
        (lng - self.lon_0).to_radians()
    }

    /// Wrap before converting to radians on a pure globe. A full turn must project
    /// to exactly the center meridian, even for the SIMD pair of adjacent vertices.
    fn globe_lam(&self, lng: f64) -> f64 {
        let dlon = lng - self.lon_0;
        let dlon = if dlon.abs() <= 180.0 { dlon } else { (dlon + 540.0).rem_euclid(360.0) - 180.0 };
        dlon.to_radians()
    }

    // Leave the exact horizon test (tolerance 1e-12) a wide rounding margin.
    const HORIZON_PAD: f64 = 1e-9;

    fn new([lon_0, lat_0]: [f64; 2], radius: f64, dist: f64, world_size: f64, globeness: f64) -> Self {
        let phi_0 = lat_0.clamp(-90.0, 90.0).to_radians();
        let (sinph0, cosph0) = phi_0.fast_sin_cos();
        let h_over_r = dist / radius;
        let horizon_z = 1.0 / (1.0 + h_over_r);
        // For fixed longitude, z is at most the length of the vector
        // (sin(phi_0), cos(phi_0) max(cos(lam), 0)). Solve for the last
        // possible visible meridian when both poles are hidden.
        let h = horizon_z - Self::HORIZON_PAD;
        let max_visible_lam = if h > sinph0.abs() { ((h * h - sinph0 * sinph0).sqrt() / cosph0).acos() } else { PI };
        // For fixed latitude phi, z <= sin(phi) sin(phi_0) + cos(phi) cos(phi_0) = cos(phi - phi_0).
        // Leave extra margin below `horizon_z` so `acos`/`asinh` rounding never drops a visible row.
        let h_lat = (horizon_z - 2.0 * Self::HORIZON_PAD).clamp(-1.0, 1.0);
        let max_dphi = h_lat.acos();
        const POLE_GUARD: f64 = 1e-6;
        let phi_max = phi_0 + max_dphi;
        let min_visible_y = if phi_max >= FRAC_PI_2 - POLE_GUARD {
            f64::NEG_INFINITY
        } else {
            0.5 - phi_max.tan().asinh() / (2.0 * PI) - 1e-9
        };
        let phi_min = phi_0 - max_dphi;
        let max_visible_y = if phi_min <= -FRAC_PI_2 + POLE_GUARD {
            f64::INFINITY
        } else {
            0.5 - phi_min.tan().asinh() / (2.0 * PI) + 1e-9
        };
        let center_my = crate::tile::mercator_y(lat_0.clamp(-crate::tile::MAX_LAT, crate::tile::MAX_LAT));
        Self {
            lon_0,
            lat_0,
            phi_0,
            sinph0,
            cosph0,
            radius,
            dist,
            h_over_r,
            horizon_z,
            max_visible_lam,
            min_visible_y,
            max_visible_y,
            world_size,
            center_my,
            globeness,
            tilt: None,
        }
    }

    #[inline]
    fn y_hidden(&self, y: f64) -> bool {
        self.tilt.is_none() && (y < self.min_visible_y || y > self.max_visible_y)
    }

    #[inline]
    fn definitely_hidden(&self, lam: f64, y: f64) -> bool {
        // Even with a pole in view, z <= sin(phi) sin(phi_0) on the
        // far half. Since sin(phi) = tanh(u), this is at most
        // max(0, u sin(phi_0)), with u = π(1 − 2y).
        let h = self.horizon_z - Self::HORIZON_PAD;
        if self.tilt.is_some() {
            return false;
        }
        self.y_hidden(y)
            || lam.abs() > self.max_visible_lam
            || (lam.abs() >= FRAC_PI_2 && h > 0. && (1. - 2. * y) * PI * self.sinph0 < h)
    }

    fn shows(&self, [x0, y0, x1, y1]: [f64; 4], edges: [[f64; 3]; 4]) -> bool {
        // In radians. The ground beyond Mercator's edge continues the tiles there.
        let west = (x0 * 360.0 - 180.0 - self.lon_0).to_radians();
        let east = west + (x1 - x0) * 2.0 * PI;
        let lat = |y: f64| (PI * (1.0 - 2.0 * y)).sinh().atan();
        let north = if y0 <= 0.0 { PI / 2.0 } else { lat(y0) };
        let south = if y1 >= 1.0 { -PI / 2.0 } else { lat(y1) };
        // The largest dot product of (x, y, z) with a point of the unit sphere in the tile, on the axes
        // of `forward_pure_row`: a sinusoid of the longitude, then one of the latitude.
        let farthest = |[x, y, z]: [f64; 3]| {
            let (sin, cos) = (x, z * self.cosph0 - y * self.sinph0);
            let peak = sin.atan2(cos);
            let along = if (peak - west).rem_euclid(2.0 * PI) <= east - west {
                sin.hypot(cos)
            } else {
                let at = |lam: f64| sin * lam.sin() + cos * lam.cos();
                at(west).max(at(east))
            };
            let up = y * self.cosph0 + z * self.sinph0;
            let peak = up.atan2(along);
            if (south..=north).contains(&peak) {
                along.hypot(up)
            } else {
                let at = |phi: f64| along * phi.cos() + up * phi.sin();
                at(south).max(at(north))
            }
        };
        // How far a point faces the camera, and an edge times the w that its place is divided by, are linear in the
        // point: their slopes along the three axes and their value at the middle of the globe.
        let linear = |f: &dyn Fn([f64; 3]) -> f64| {
            let middle = f([0.0; 3]);
            ([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]].map(|p| f(p) - middle), middle)
        };
        let camera = |[x, y, z]: [f64; 3]| self.camera([x, y], 1.0 - z);
        let (facing, middle) = linear(&|p| camera(p).2);
        let (r, d) = (self.radius, self.dist);
        farthest(facing) + middle >= self.horizon_z - 1e-3
            && edges.iter().all(|&[a, b, c]| {
                let (slope, middle) = linear(&|p| {
                    let ([x, y], w, _) = camera(p);
                    c * w - (a * x + b * y) * d
                });
                farthest(slope) + middle >= -1e-9 * (c.abs() + d) * (d + r)
            })
    }

    #[inline]
    fn forward_pure_row(&self, lam: f64, sinphi: f64, cosphi: f64) -> ([f64; 2], f64) {
        let (sinlam, coslam) = lam.fast_sin_cos();
        let z = sinphi * self.sinph0 + cosphi * self.cosph0 * coslam;
        if self.tilt.is_none() && z < self.horizon_z - 1e-12 {
            return ([f64::NAN; 2], 0.);
        }
        let one_minus_z = if z > 0.9999 {
            let s_dphi = (0.5 * (sinphi.asin() - self.phi_0)).sin();
            let s_lam = (0.5 * lam).sin();
            2.0 * (s_dphi * s_dphi + cosphi * self.cosph0 * s_lam * s_lam)
        } else {
            1.0 - z
        };
        if self.tilt.is_some() {
            let ([x, y], w, z) =
                self.camera([cosphi * sinlam, sinphi * self.cosph0 - cosphi * self.sinph0 * coslam], one_minus_z);
            let s = self.dist / w;
            return if z < self.horizon_z - 1e-12 || w <= self.least_w() {
                ([f64::NAN; 2], 0.)
            } else {
                ([x * s, y * s], s)
            };
        }
        let x = self.radius * cosphi * sinlam;
        let y = self.radius * (sinphi * self.cosph0 - cosphi * self.sinph0 * coslam);
        let s = self.dist / (self.dist + self.radius * one_minus_z);
        ([x * s, y * s], s)
    }

    /// `forward_pure_row` of two points from their Mercator y (world = 1), or `None` where a lane
    /// needs the scalar function (near the center, or arguments out of the fast range).
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[inline]
    fn forward_pure_rows2(&self, lam_a: f64, lam_b: f64, y_a: f64, y_b: f64) -> Option<[[f64; 2]; 2]> {
        use core::arch::wasm32::*;
        use ml2d_projection::trig::x2;
        let sp = f64x2_splat;
        let lam = f64x2(lam_a, lam_b);
        // Gudermannian, as `project_world_row`: `sin(phi) = tanh(u)`, `cos(phi) = sech(u)`.
        let u = f64x2_mul(sp(PI), f64x2_sub(sp(1.0), f64x2_mul(sp(2.0), f64x2(y_a, y_b))));
        let neg2u = f64x2_mul(sp(-2.0), f64x2_abs(u));
        // Both lanes finite and in the fast ranges (NaN fails every comparison).
        let ok = v128_and(
            f64x2_lt(f64x2_abs(lam), sp(1.0e5)),
            v128_and(f64x2_ge(neg2u, sp(-700.0)), f64x2_le(neg2u, sp(0.0))),
        );
        if self.tilt.is_some() || !i64x2_all_true(ok) {
            return None;
        }
        let e = x2::exp(neg2u);
        let inv = f64x2_div(sp(1.0), f64x2_add(sp(1.0), e));
        let sign = v128_and(u, sp(-0.0));
        let sinphi = v128_or(f64x2_abs(f64x2_mul(f64x2_sub(sp(1.0), e), inv)), sign);
        let cosphi = f64x2_mul(f64x2_mul(sp(2.0), f64x2_sqrt(e)), inv);
        let (sinlam, coslam) = x2::sin_cos(lam);
        let cc = f64x2_mul(cosphi, coslam);
        let z = f64x2_add(f64x2_mul(sinphi, sp(self.sinph0)), f64x2_mul(cc, sp(self.cosph0)));
        if !i64x2_all_true(f64x2_le(z, sp(0.9999))) {
            return None;
        }
        let hidden = f64x2_lt(z, sp(self.horizon_z - 1e-12));
        let x = f64x2_mul(sp(self.radius), f64x2_mul(cosphi, sinlam));
        let y =
            f64x2_mul(sp(self.radius), f64x2_sub(f64x2_mul(sinphi, sp(self.cosph0)), f64x2_mul(cc, sp(self.sinph0))));
        let s = f64x2_div(sp(self.dist), f64x2_add(sp(self.dist), f64x2_mul(sp(self.radius), f64x2_sub(sp(1.0), z))));
        let nan = sp(f64::NAN);
        let x = v128_bitselect(nan, f64x2_mul(x, s), hidden);
        let y = v128_bitselect(nan, f64x2_mul(y, s), hidden);
        Some([
            [f64x2_extract_lane::<0>(x), f64x2_extract_lane::<0>(y)],
            [f64x2_extract_lane::<1>(x), f64x2_extract_lane::<1>(y)],
        ])
    }

    fn forward_vp(&self, lam: f64, phi: f64) -> ([f64; 2], f64, f64) {
        let (sinphi, cosphi) = phi.fast_sin_cos();
        let (sinlam, coslam) = lam.fast_sin_cos();
        let half_dphi = 0.5 * (phi - self.phi_0);
        let half_lam = 0.5 * lam;
        let s_dphi = half_dphi.sin();
        let s_lam = half_lam.sin();
        // `1 - z'` via haversine to avoid cancellation near the center at high zoom.
        let one_minus_z = 2.0 * (s_dphi * s_dphi + cosphi * self.cosph0 * s_lam * s_lam);
        self.camera([cosphi * sinlam, sinphi * self.cosph0 - cosphi * self.sinph0 * coslam], one_minus_z)
    }

    fn forward(&self, lam: f64, phi: f64) -> [f64; 2] {
        if self.globeness == 0. {
            let ([x, y], w) = self.flat_camera(self.flat(lam, phi));
            let s = self.dist / w;
            return if w <= self.least_w() { [f64::NAN; 2] } else { [x * s, y * s] };
        }
        let ([gx, gy], gw, z) = self.forward_vp(lam, phi);
        if self.globeness >= 0.9999 {
            if z < self.horizon_z - 1e-12 || gw <= self.least_w() {
                return [f64::NAN; 2];
            }
            let s = self.dist / gw;
            return [gx * s, gy * s];
        }
        // During transition (0 < globeness < 1), match `_projection_globe.vertex.glsl`:
        // clip backfacing sphere points once past the z threshold (0.2), blend xyw linearly.
        if self.globeness > 0.2 && z < self.horizon_z - 1e-12 {
            return [f64::NAN; 2];
        }
        let ([fx, fy], fw) = self.flat_camera(self.flat(lam, phi));
        let g = self.globeness;
        let w = fw * (1.0 - g) + gw * g;
        if w <= self.least_w() {
            return [f64::NAN; 2];
        }
        let s = self.dist / w;
        [(fx * (1.0 - g) + gx * g) * s, (fy * (1.0 - g) + gy * g) * s]
    }

    fn inverse_vp(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        if let Some(tilt) = &self.tilt {
            // Where the ray meets the sphere first. The camera is `far` from its center.
            let [dx, dy, dz] = tilt.ray([x, y], self.dist);
            let camera = [-tilt.up[0] * tilt.pitch.sin * tilt.near, -tilt.up[1] * tilt.pitch.sin * tilt.near];
            let z = 1.0 + tilt.near * tilt.pitch.cos;
            let b = -(camera[0] * dx + camera[1] * dy + z * dz);
            let outside = tilt.near * (tilt.near + 2.0 * tilt.pitch.cos);
            let disc = b * b - (dx * dx + dy * dy + dz * dz) * outside;
            if disc < 0.0 || b <= 0.0 {
                return [f64::NAN; 2];
            }
            let t = outside / (b + disc.sqrt());
            let (xp, yp, zp) = (camera[0] + t * dx, camera[1] + t * dy, z + t * dz);
            let sin_phi = (yp * self.cosph0 + zp * self.sinph0).clamp(-1.0, 1.0);
            return [xp.atan2(zp * self.cosph0 - yp * self.sinph0), sin_phi.asin()];
        }
        let (a, b) = (x / self.dist, y / self.dist);
        let r2 = a * a + b * b;
        let p2_m1 = self.h_over_r * (2.0 + self.h_over_r);
        let disc = 1.0 - r2 * p2_m1;
        if disc < 0.0 {
            return [f64::NAN; 2];
        }
        let p = 1.0 + self.h_over_r;
        // Rationalized `(P - sqrt(disc)) / (1 + r2)` avoids cancellation at high zoom.
        let s = p2_m1 / (p + disc.sqrt());
        let (xp, yp, zp) = (a * s, b * s, p - s);
        let sin_phi = (yp * self.cosph0 + zp * self.sinph0).clamp(-1.0, 1.0);
        let z_eq = zp * self.cosph0 - yp * self.sinph0;
        [xp.atan2(z_eq), sin_phi.asin()]
    }

    fn inverse(&self, xy: [f64; 2]) -> [f64; 2] {
        if self.globeness >= 0.9999 {
            return self.inverse_vp(xy);
        }
        // Start from vertical-perspective inverse when inside the disk, else flat Mercator.
        let mut lp = if self.globeness == 0. { [f64::NAN; 2] } else { self.inverse_vp(xy) };
        if !lp[0].is_finite() {
            let mut flat = xy;
            if let Some(tilt) = &self.tilt {
                // Where the ray meets the flat map.
                let [dx, dy, dz] = tilt.ray(xy, self.dist);
                if -dz <= self.dist * self.map_end(tilt) {
                    return [f64::NAN; 2];
                }
                let (t, back) = (self.dist * tilt.pitch.cos / -dz, self.dist * tilt.pitch.sin);
                flat = [t * dx - tilt.up[0] * back, t * dy - tilt.up[1] * back];
            }
            let lam = (flat[0] / self.world_size) * 2.0 * PI;
            let my = self.center_my - flat[1] / self.world_size;
            if !(0.0..=1.0).contains(&my) {
                return [f64::NAN; 2];
            }
            lp = [lam, crate::tile::mercator_lat(my).to_radians()];
            if self.globeness == 0. {
                return lp;
            }
        }
        // 2D Newton-Raphson on `forward(lam, phi) = xy`.
        let eps = 1e-7;
        for _ in 0..8 {
            let f = self.forward(lp[0], lp[1]);
            if !f[0].is_finite() {
                return [f64::NAN; 2];
            }
            let (rx, ry) = (f[0] - xy[0], f[1] - xy[1]);
            if rx * rx + ry * ry < 1e-18 {
                return lp;
            }
            let fl = self.forward(lp[0] + eps, lp[1]);
            let fp = self.forward(lp[0], (lp[1] + eps).min(FRAC_PI_2));
            let dphi = (lp[1] + eps).min(FRAC_PI_2) - lp[1];
            if !fl[0].is_finite() || !fp[0].is_finite() || dphi.abs() < 1e-12 {
                return [f64::NAN; 2];
            }
            let (j00, j10) = ((fl[0] - f[0]) / eps, (fl[1] - f[1]) / eps);
            let (j01, j11) = ((fp[0] - f[0]) / dphi, (fp[1] - f[1]) / dphi);
            let det = j00 * j11 - j01 * j10;
            if det.abs() < 1e-24 {
                return [f64::NAN; 2];
            }
            lp[0] -= (j11 * rx - j01 * ry) / det;
            lp[1] = (lp[1] - (-j10 * rx + j00 * ry) / det).clamp(-FRAC_PI_2, FRAC_PI_2);
        }
        let f = self.forward(lp[0], lp[1]);
        if f[0].is_finite() && (f[0] - xy[0]).hypot(f[1] - xy[1]) < 1e-3 { lp } else { [f64::NAN; 2] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn close(a: [f64; 2], b: [f64; 2], tol: f64) -> bool {
        (a[0] - b[0]).abs() <= tol && (a[1] - b[1]).abs() <= tol
    }
    #[test]
    fn crs_adapter_preserves_coordinates_and_errors() {
        let crs = test_crs::himawari();
        let renderer = Projection::parse(&crs).unwrap();
        let direct = ml2d_projection::Projection::parse(&crs).unwrap();
        let xy = renderer.forward(139.76, 35.68);
        assert_eq!(xy, direct.forward(139.76, 35.68));
        assert_eq!(renderer.inverse(xy), direct.inverse(xy));
        for input in ["{", r#"{"type":"UnknownCRS"}"#] {
            let Error::Unsupported(message) = Projection::parse(input).unwrap_err() else {
                panic!("expected unsupported CRS")
            };
            assert_eq!(message, ml2d_projection::Projection::parse(input).unwrap_err().to_string());
        }
    }

    #[test]
    fn globe_limb_resolution_at_integer_zooms() {
        let cells = |z: f64| outline_cells(512.0 * 2f64.powf(z));
        assert_eq!(cells(2.999999), Some(128));
        assert_eq!(cells(3.0), Some(256));
        assert_eq!(cells(3.999999), Some(256));
        assert_eq!(cells(4.0), None);
    }

    #[test]
    fn globe_projection_roundtrip_horizon_and_transition() {
        let make = |center: [f64; 2], zoom: f64, globeness: f64| {
            let ws = 512.0 * 2f64.powf(zoom);
            let planet_scale = center[1].abs().min(85.0511287798066).to_radians().cos();
            let radius = ws / (2.0 * PI) / planet_scale;
            Projection::globe(center, radius, 1.5 * 512.0, ws, globeness)
        };
        // Full globe at zoom 1: equator, mid-latitude, high-latitude roundtrip, far side is NaN.
        let g = make([15.0, 20.0], 1.0, 1.0);
        for [lng, lat] in [[15.0, 20.0], [45.0, -10.0], [-20.0, 60.0], [15.0, 85.0]] {
            let xy = g.forward(lng, lat);
            assert!(xy[0].is_finite() && xy[1].is_finite(), "visible point {lng},{lat} -> {xy:?}");
            let back = g.inverse(xy).unwrap();
            assert!(close(back, [lng, lat], 1e-9), "roundtrip {lng},{lat} -> {back:?}");
        }
        assert!(g.forward(-165.0, -20.0)[0].is_nan(), "antipode must be behind horizon");
        assert!(g.inverse([g.globe_disk_radius_px() + 10.0, 0.0]).is_none(), "outside disk");

        // Zoom 11.5 clip-space transition (globeness = 0.5) roundtrips cleanly.
        let mid = make([139.7, 35.7], 11.5, 0.5);
        for [lng, lat] in [[139.7, 35.7], [139.75, 35.72], [139.65, 35.68]] {
            let xy = mid.forward(lng, lat);
            assert!(xy[0].is_finite() && xy[1].is_finite());
            let back = mid.inverse(xy).unwrap();
            assert!(close(back, [lng, lat], 1e-6), "transition roundtrip {lng},{lat} -> {back:?}");
        }

        // High-zoom vertical-perspective (zoom 20) stays numerically accurate via haversine & rationalization.
        let z20 = make([139.7671, 35.6812], 20.0, 1.0);
        let p = [139.7672, 35.6813];
        let xy = z20.forward(p[0], p[1]);
        assert!(xy[0].is_finite() && xy[1].is_finite());
        let back = z20.inverse(xy).unwrap();
        assert!(close(back, p, 1e-9), "z20 roundtrip {p:?} -> {back:?}");
    }

    #[test]
    fn globe_rows_keep_wrapped_meridians_on_the_center_line() {
        let cache = LatitudeCache::default();
        for lng in [-180.0, 180.0] {
            let globe = Projection::globe([lng, 18.0], 150.0, 768.0, 900.0, 1.0);
            let mut points = [[-lng, 0.5], [lng, 0.5], [lng, 0.55], [-lng, 0.55], [-lng, 0.525]];
            globe.project_world_rows(&mut points, &cache);
            for [x, y] in points {
                assert!(y.is_finite());
                assert_eq!(x, 0.0);
            }
        }
    }

    #[test]
    fn globe_visibility_bounds_keep_every_visible_row() {
        let cache = LatitudeCache::default();
        for lat in [-90., -63., -19.3, 0., 19.3, 63., 90.] {
            for radius in [1e-8, 200., 630., 4096., 1e12] {
                let projection = Projection::globe([179., lat], radius, 630., 2048., 1.);
                let Method::Globe(g) = &projection.0 else { unreachable!() };
                let limit = g.max_visible_lam.to_degrees();
                for delta in [0., limit - 1e-7, limit, limit + 1e-7, 89.9999, 90., 90.0001, 135., 180., 360.] {
                    for lng in [179. + delta, 179. - delta, delta - 181.] {
                        let lam = g.globe_lam(lng);
                        for j in -1..=129 {
                            let y = j as f64 / 128.;
                            let (sin, cos) = cache.mercator_sin_cos(y);
                            let exact = g.forward_pure_row(lam, sin, cos).0;
                            let actual = projection.project_world_row(lng, y, &cache);
                            assert_eq!(
                                actual.map(f64::to_bits),
                                exact.map(f64::to_bits),
                                "lat={lat} lng={lng} y={y} r={radius}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn only_finite_poles_are_reached() {
        let crs = |m: &str, params: &[(&str, f64)]| {
            Projection::parse(&test_crs::projected(m, test_crs::WGS84, params)).unwrap()
        };
        let lcc = crs(
            "Lambert Conic Conformal (2SP)",
            &[("Latitude of 1st standard parallel", 33.0), ("Latitude of 2nd standard parallel", 45.0)],
        );
        let polar = crs("Polar Stereographic (variant B)", &[("Latitude of standard parallel", 70.0)]);
        let south = crs("Polar Stereographic (variant B)", &[("Latitude of standard parallel", -71.0)]);
        for (p, north, south) in [
            (crs("Mercator (variant A)", &[("Scale factor at natural origin", 1.0)]), false, false),
            (crs("Popular Visualisation Pseudo Mercator", &[]), false, false),
            (lcc, true, false),
            (polar, true, false),
            (south, false, true),
            (crs("Equal Earth", &[]), true, true),
            (crs("Transverse Mercator", &[("Scale factor at natural origin", 0.9996)]), true, true),
            (Projection::parse(&test_crs::geographic()).unwrap(), true, true),
        ] {
            assert_eq!([p.reaches_pole(1.0), p.reaches_pole(-1.0)], [north, south], "{p:?}");
        }
    }

    #[test]
    fn globe_row_cache_matches_forward_and_safe_radius_is_sound() {
        let ws = 512.0 * 2.0;
        let center: [f64; 2] = [15.0, 20.0];
        let planet_scale = center[1].abs().to_radians().cos();
        let g = Projection::globe(center, ws / (2.0 * PI) / planet_scale, 1.5 * 512.0, ws, 1.0);
        let cache = LatitudeCache::default();
        for yi in 1..20 {
            let y = yi as f64 / 20.0;
            let lat = crate::tile::mercator_lat(y);
            for li in 0..12 {
                let lng = li as f64 * 30.0 - 180.0;
                let a = g.project_world_row(lng, y, &cache);
                let b = g.forward_continuous(lng, lat);
                assert_eq!(a[0].is_finite(), b[0].is_finite(), "lng={lng} y={y}");
                if a[0].is_finite() {
                    assert!(close(a, b, 1e-10), "lng={lng} y={y}: {a:?} vs {b:?}");
                }
            }
        }
        // Any Mercator segment of length <= max_d with both ends inside safe_r2 stays visible.
        let max_d = 64.0 * std::f64::consts::SQRT_2 / 8192.0;
        let safe_r2 = g.globe_safe_radius_sq(max_d);
        assert!(safe_r2 > 0.0 && safe_r2 < g.globe_disk_radius_px().powi(2));
        for yi in 1..32 {
            let y0 = yi as f64 / 32.0;
            for xi in 0..64 {
                let x0 = xi as f64 / 64.0;
                let p0 = g.project_world_row(x0 * 360.0 - 180.0, y0, &cache);
                if !(p0[0].is_finite() && p0[0] * p0[0] + p0[1] * p0[1] < safe_r2) {
                    continue;
                }
                for (dx, dy) in [(max_d, 0.0), (0.0, max_d), (max_d * 0.7, max_d * 0.7)] {
                    let (x1, y1) = (x0 + dx, (y0 + dy).min(0.999));
                    let p1 = g.project_world_row(x1 * 360.0 - 180.0, y1, &cache);
                    if p1[0].is_finite() && p1[0] * p1[0] + p1[1] * p1[1] < safe_r2 {
                        let pm = g.project_world_row((x0 + x1) * 180.0 - 180.0, (y0 + y1) * 0.5, &cache);
                        assert!(pm[0].is_finite(), "midpoint hid inside safe_r2: ({x0},{y0})-({x1},{y1})");
                    }
                }
            }
        }
    }

    #[test]
    fn globe_visible_y_range_matches_horizon_and_poles() {
        let cache = LatitudeCache::default();
        assert_eq!(Projection::parse(&test_crs::geographic()).unwrap().globe_visible_y_range(), None);
        assert_eq!(Projection::globe([0.0, 0.0], 200.0, 768.0, 512.0, 0.5).globe_visible_y_range(), None);

        let north = Projection::globe([0.0, 90.0], 667.9, 768.0, 362.0, 1.0);
        let [n_min, n_max] = north.globe_visible_y_range().unwrap();
        let tilted = Projection::globe([0., 0.], 667.9, 768., 362., 1.).tilted(30., 0.);
        assert_eq!(tilted.globe_visible_y_range(), None);
        assert_eq!(n_min, f64::NEG_INFINITY);
        assert!(n_max.is_finite() && n_max < 0.5);

        let south = Projection::globe([0.0, -90.0], 667.9, 768.0, 362.0, 1.0);
        let [s_min, s_max] = south.globe_visible_y_range().unwrap();
        assert!(s_min.is_finite() && s_min > 0.5);
        assert_eq!(s_max, f64::INFINITY);

        let eq = Projection::globe([0.0, 0.0], 200.0, 768.0, 512.0, 1.0);
        let [e_min, e_max] = eq.globe_visible_y_range().unwrap();
        assert!(e_min.is_finite() && e_max.is_finite() && e_min < 0.5 && e_max > 0.5);

        for proj in [&north, &south, &eq] {
            let Method::Globe(g) = &proj.0 else { unreachable!() };
            let [lo, hi] = proj.globe_visible_y_range().unwrap();
            let mut batch = Vec::new();
            let mut scalar = Vec::new();
            for iy in -2..=66 {
                let y = iy as f64 / 64.0;
                for il in 0..8 {
                    let lng = il as f64 * 45.0 - 180.0;
                    let (sp, cp) = cache.mercator_sin_cos(y);
                    let exact = g.forward_pure_row(g.globe_lam(lng), sp, cp).0;
                    if y < lo || y > hi {
                        assert!(exact[0].is_nan(), "y={y} outside [{lo}, {hi}] was visible");
                    }
                    batch.push([lng, y]);
                    scalar.push(proj.project_world_row(lng, y, &cache));
                }
            }
            proj.project_world_rows(&mut batch, &cache);
            for (b, s) in batch.iter().zip(&scalar) {
                assert_eq!(b[0].is_finite(), s[0].is_finite());
                if s[0].is_finite() {
                    assert!(close(*b, *s, 1e-10));
                }
            }
        }
    }
}
