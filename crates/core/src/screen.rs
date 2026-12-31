//! Point queries on the viewport, independent of the renderer's next frame.

use crate::{ActiveProjection, Renderer, Transform, View, reproject::Warp, tile};

/// The projection evaluated with the frame's zoom and global state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScreenProjection {
    Mercator,
    Identity,
    /// Globe weight in (0, 1], including the transition to Mercator.
    Globe(f64),
}

/// A copy of the output camera, with zoom limits applied. Contains no tiles,
/// render buffers or references to a live renderer.
#[derive(Clone, Copy, Debug)]
pub struct ScreenCamera {
    pub view: View,
    pub projection: ScreenProjection,
}

impl Renderer {
    /// The camera for a style-driven view. An explicit PROJJSON box has its
    /// own coordinate system and does not have a style camera.
    pub fn screen_camera(&self) -> Option<ScreenCamera> {
        let (mut view, projection) = match self.projection.active() {
            Some(ActiveProjection::Projected(..)) => return None,
            Some(ActiveProjection::Globe { view, warp }) => (*view, ScreenProjection::Globe(warp.globeness())),
            None if self.transform.identity => (self.view, ScreenProjection::Identity),
            None => (self.view, ScreenProjection::Mercator),
        };
        view.zoom = view.zoom.clamp(tile::MIN_ZOOM, self.max_zoom);
        if self.pixel_pan.is_some() && projection == ScreenProjection::Mercator {
            let t = &self.transform;
            view.center = [t.center[0] / t.world_size * 360. - 180., tile::mercator_lat(t.center[1] / t.world_size)];
        }
        Some(ScreenCamera { view, projection })
    }
}

impl ScreenCamera {
    // The host displays the cropped bitmap in a width × height CSS rectangle.
    // Fractional DPR can round its two device dimensions independently.
    fn scale(&self) -> [f64; 2] {
        let v = self.view;
        [v.width, v.height].map(|n| (n as f64 * v.pixel_ratio).round() / n as f64)
    }

    fn flat(&self) -> Transform {
        let v = self.view;
        let make = if self.projection == ScreenProjection::Identity { Transform::new_identity } else { Transform::new };
        make(v.center, v.zoom, v.bearing, v.width as f64, v.height as f64, v.pixel_ratio)
    }

    // The globe projection is centered, with y up. Warp turns the output
    // around the center in device pixels, after scaling to the rounded size.
    fn rotate(&self, [x, y]: [f64; 2], bearing: f64) -> [f64; 2] {
        let [sx, sy] = self.scale();
        let (s, c) = bearing.to_radians().sin_cos();
        [x * c - y * s * sy / sx, x * s * sx / sy + y * c]
    }

    /// Degrees to CSS pixels from the top left. Offscreen points are valid.
    /// Mercator preserves explicit world copies. Hidden globe points return None.
    pub fn project(&self, [lng, lat]: [f64; 2]) -> Option<[f64; 2]> {
        if !lng.is_finite() || !(-90.0..=90.0).contains(&lat) {
            return None;
        }
        let v = self.view;
        let point = if let ScreenProjection::Globe(weight) = self.projection {
            let [x, y] = Warp::globe_projection(&v, weight, 0.).0.forward(lng, lat);
            let [dx, dy] = self.rotate([x, -y], -v.bearing);
            [v.width as f64 / 2.0 + dx, v.height as f64 / 2.0 + dy]
        } else {
            let t = self.flat();
            let world = if t.identity {
                [tile::identity_x(lng), tile::identity_y(lat)]
            } else {
                [tile::mercator_x(lng), tile::mercator_y(lat.clamp(-tile::MAX_LAT, tile::MAX_LAT))]
            };
            let [x, y] = t.world_to_screen(world.map(|p| p * t.world_size));
            let [sx, sy] = self.scale();
            [x / sx, y / sy]
        };
        point.into_iter().all(f64::is_finite).then_some(point)
    }

    /// CSS pixels to degrees. Returns None where the projection has no inverse.
    pub fn unproject(&self, [x, y]: [f64; 2]) -> Option<[f64; 2]> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let v = self.view;
        if let ScreenProjection::Globe(weight) = self.projection {
            let [dx, dy] = self.rotate([x - v.width as f64 / 2.0, y - v.height as f64 / 2.0], v.bearing);
            return Warp::globe_projection(&v, weight, 0.).0.inverse([dx, -dy]);
        }
        let t = self.flat();
        let [sx, sy] = self.scale();
        let [u, v] = t.screen_to_world([x * sx, y * sy]).map(|p| p / t.world_size);
        let point =
            if t.identity { [u * 180.0 - 90.0, 90.0 - v * 180.0] } else { [u * 360.0 - 180.0, tile::mercator_lat(v)] };
        point.into_iter().all(f64::is_finite).then_some(point)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(actual: [f64; 2], expected: [f64; 2]) {
        for (a, e) in actual.into_iter().zip(expected) {
            assert!((a - e).abs() < 1e-6, "{actual:?} vs {expected:?}");
        }
    }

    #[test]
    fn camera_matches_cropped_output_through_globe_transition() {
        let style = r#"{"version":8,"projection":{"type":"globe"},"sources":{},"layers":[]}"#;
        let mut view = View {
            center: [139.5, 35.5],
            zoom: 0.0,
            bearing: 37.0,
            width: 129,
            height: 101,
            pixel_ratio: 1.25,
            margin: 7,
            tiled: false,
        };
        let mut renderer = Renderer::new(style, view).unwrap();
        for zoom in [0.0, 11.5, 12.0] {
            view.zoom = zoom;
            renderer.set_view(view);
            let camera = renderer.screen_camera().unwrap();
            let delta = 8.0 / 2f64.powf(zoom);
            let ll = [view.center[0] + delta, view.center[1] - delta];
            let world = [tile::mercator_x(ll[0]), tile::mercator_y(ll[1])];
            let device = match renderer.active_warp() {
                Some(w) => w.world_to_screen(world),
                None => {
                    let t = &renderer.transform;
                    t.world_to_screen(world.map(|p| p * t.world_size))
                }
            };
            let m = (view.margin as f64 * view.pixel_ratio).round();
            let [sx, sy] = camera.scale();
            let css = [(device[0] - m) / sx, (device[1] - m) / sy];
            close(camera.project(ll).unwrap(), css);
            close(camera.unproject(css).unwrap(), ll);
        }
    }

    #[test]
    fn flat_camera_preserves_world_copies_and_constrains_view() {
        let view = View { center: [180.0, 90.0], zoom: -3.0, ..View::tile(0, 0, 0, 128) };
        let mut r = Renderer::new(r#"{"version":8,"sources":{},"layers":[]}"#, view).unwrap();
        let camera = r.screen_camera().unwrap();
        r.set_view(View::tile(0, 0, 0, 256));
        close(camera.project([180.0, 0.0]).unwrap(), [64.0, 64.0]);
        close(camera.unproject([96.0, 64.0]).unwrap(), [270.0, 0.0]);
        close(camera.project([-90.0, 0.0]).unwrap(), [-32.0, 64.0]);
        assert_eq!(camera.project([0.0, 91.0]), None);
        assert_eq!(camera.unproject([f64::NAN, 0.0]), None);
    }
}
