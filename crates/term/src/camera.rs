//! Terminal viewport geometry and camera math (pan, zoom, bearing, cursor anchoring).

use ml2d_render::{ScreenCamera, ScreenProjection, View};
use std::f64::consts::PI;

const MIN_ZOOM: f64 = 0.0;
const MAX_ZOOM: f64 = 20.0;
const MAX_LAT: f64 = 85.051_128_779_806_59;

/// Map pane geometry in terminal cells and physical cell aspect ratio (`cell_width / cell_height`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    /// 0-based top-left terminal column and row of the map pane.
    pub origin_col: u16,
    pub origin_row: u16,
    /// Size of the map pane in terminal cells.
    pub cols: u16,
    pub rows: u16,
    /// Physical cell width divided by cell height (typically ~0.5: cells are twice as tall as wide).
    pub cell_aspect: f64,
}

impl Viewport {
    pub fn new(origin_col: u16, origin_row: u16, cols: u16, rows: u16, cell_aspect: f64) -> Self {
        let aspect = if cell_aspect.is_finite() && cell_aspect > 0.1 && cell_aspect < 4.0 { cell_aspect } else { 0.5 };
        Self { origin_col, origin_row, cols: cols.max(1), rows: rows.max(1), cell_aspect: aspect }
    }

    /// Rendered RGBA dimensions matching the physical aspect ratio of the terminal pane.
    /// At `cell_aspect == 0.5`, this is exactly `(cols * 2, rows * 4)` — 1:1 with Braille dots.
    pub fn render_size(&self) -> (u32, u32) {
        let w = u32::from(self.cols) * 2;
        let h = ((f64::from(self.rows) * 2.0 / self.cell_aspect).round() as u32).max(4);
        (w, h)
    }

    /// Build a `ml2d_render::View` for the current pane size and camera state.
    pub fn view(&self, center: [f64; 2], zoom: f64, bearing: f64) -> View {
        let (width, height) = self.render_size();
        View { center, zoom, bearing, width, height, pixel_ratio: 1.0, margin: 0, tiled: false }
    }

    /// Convert a 0-based terminal `(col, row)` inside the map pane to the CSS pixel coordinate
    /// of that cell's center. Returns `None` if outside the map pane.
    pub fn cell_center_px(&self, term_col: u16, term_row: u16) -> Option<[f64; 2]> {
        if term_col < self.origin_col || term_row < self.origin_row {
            return None;
        }
        let rel_col = term_col - self.origin_col;
        let rel_row = term_row - self.origin_row;
        if rel_col >= self.cols || rel_row >= self.rows {
            return None;
        }
        Some(self.cell_center_px_unclamped(f64::from(rel_col), f64::from(rel_row)))
    }

    /// Convert pane-relative `(col, row)` (may be outside bounds during drag) to CSS pixels.
    pub fn cell_center_px_unclamped(&self, rel_col: f64, rel_row: f64) -> [f64; 2] {
        let (w, h) = self.render_size();
        let x = (rel_col + 0.5) * f64::from(w) / f64::from(self.cols);
        let y = (rel_row + 0.5) * f64::from(h) / f64::from(self.rows);
        [x, y]
    }

    /// Convert a 0-based terminal `(col, row)` (even if dragged outside the pane) to CSS pixels.
    pub fn term_cell_center_px(&self, term_col: u16, term_row: u16) -> [f64; 2] {
        let rel_col = f64::from(term_col) - f64::from(self.origin_col);
        let rel_row = f64::from(term_row) - f64::from(self.origin_row);
        self.cell_center_px_unclamped(rel_col, rel_row)
    }

    /// CSS pixel rectangle covering one terminal cell, for feature picking.
    pub fn cell_bounds_px(&self, term_col: u16, term_row: u16) -> Option<[f64; 4]> {
        if term_col < self.origin_col || term_row < self.origin_row {
            return None;
        }
        let rel_col = term_col - self.origin_col;
        let rel_row = term_row - self.origin_row;
        if rel_col >= self.cols || rel_row >= self.rows {
            return None;
        }
        let (w, h) = self.render_size();
        let cw = f64::from(w) / f64::from(self.cols);
        let ch = f64::from(h) / f64::from(self.rows);
        let x0 = f64::from(rel_col) * cw;
        let y0 = f64::from(rel_row) * ch;
        Some([x0, y0, x0 + cw, y0 + ch])
    }
}

/// Interactive camera state owned by the CLI host.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub center: [f64; 2],
    pub zoom: f64,
    pub bearing: f64,
}

impl Camera {
    pub fn new(center: [f64; 2], zoom: f64, bearing: f64) -> Self {
        Self {
            center: [wrap_lng(center[0]), center[1].clamp(-MAX_LAT, MAX_LAT)],
            zoom: zoom.clamp(MIN_ZOOM, MAX_ZOOM),
            bearing: normalize_bearing(bearing),
        }
    }

    pub fn view(&self, vp: &Viewport) -> View {
        vp.view(self.center, self.zoom, self.bearing)
    }

    /// Zoom around a CSS pixel `anchor_px`, keeping the geographic point under `anchor_px`
    /// fixed on screen (accounting for bearing and cell aspect ratio).
    pub fn zoom_at_px(&mut self, vp: &Viewport, old_cam: ScreenCamera, anchor_px: [f64; 2], delta_zoom: f64) {
        let new_zoom = (self.zoom + delta_zoom).clamp(MIN_ZOOM, MAX_ZOOM);
        if (new_zoom - self.zoom).abs() < 1e-12 {
            return;
        }
        let Some(anchor_ll) = old_cam.unproject(anchor_px) else {
            self.zoom = new_zoom;
            return;
        };
        self.zoom = new_zoom;
        self.anchor_point_at_px(vp, old_cam.projection, anchor_ll, anchor_px);
    }

    /// Pan so that geographic point `anchor_ll` projects to `target_px`.
    pub fn anchor_point_at_px(
        &mut self,
        vp: &Viewport,
        projection: ScreenProjection,
        anchor_ll: [f64; 2],
        target_px: [f64; 2],
    ) {
        let (w, h) = vp.render_size();
        let dx = target_px[0] - f64::from(w) * 0.5;
        let dy = target_px[1] - f64::from(h) * 0.5;
        match projection {
            ScreenProjection::Mercator => {
                let world_size = 512.0 * 2.0_f64.powf(self.zoom);
                let (sin, cos) = self.bearing.to_radians().sin_cos();
                // Transform maps world -> screen by R(-bearing); inverse is R(+bearing).
                let wx = (dx * cos - dy * sin) / world_size;
                let wy = (dx * sin + dy * cos) / world_size;
                let anchor_wx = mercator_x(anchor_ll[0]);
                let anchor_wy = mercator_y(anchor_ll[1]);
                let center_wx = anchor_wx - wx;
                let center_wy = (anchor_wy - wy).clamp(0.0, 1.0);
                self.center = [wrap_lng(center_wx * 360.0 - 180.0), mercator_lat(center_wy).clamp(-MAX_LAT, MAX_LAT)];
            }
            ScreenProjection::Identity => {
                let world_size = 512.0 * 2.0_f64.powf(self.zoom);
                let (sin, cos) = self.bearing.to_radians().sin_cos();
                let wx = (dx * cos - dy * sin) / world_size;
                let wy = (dx * sin + dy * cos) / world_size;
                let anchor_wx = (anchor_ll[0] + 90.0) / 180.0;
                let anchor_wy = (90.0 - anchor_ll[1]) / 180.0;
                self.center = [
                    ((anchor_wx - wx) * 180.0 - 90.0).clamp(-90.0, 90.0),
                    (90.0 - (anchor_wy - wy) * 180.0).clamp(-90.0, 90.0),
                ];
            }
            ScreenProjection::Globe(_) => {
                // Start from the Mercator closed-form estimate, then refine with ScreenCamera::project.
                let mut guess = *self;
                guess.anchor_point_at_px(vp, ScreenProjection::Mercator, anchor_ll, target_px);
                for _ in 0..4 {
                    let cam = ScreenCamera { view: guess.view(vp), projection, pitch: 0., roll: 0. };
                    let Some(projected) = cam.project(anchor_ll) else { break };
                    let err_x = projected[0] - target_px[0];
                    let err_y = projected[1] - target_px[1];
                    if err_x * err_x + err_y * err_y < 1e-6 {
                        break;
                    }
                    let Some(shifted) = cam.unproject([f64::from(w) * 0.5 + err_x, f64::from(h) * 0.5 + err_y]) else {
                        break;
                    };
                    guess.center = [wrap_lng(shifted[0]), shifted[1].clamp(-MAX_LAT, MAX_LAT)];
                }
                self.center = guess.center;
            }
        }
    }

    /// Pan the view by `(dx_px, dy_px)` in screen pixels (positive `dx_px` moves the camera right,
    /// i.e. map content shifts left).
    pub fn pan_by_px(&mut self, vp: &Viewport, cam: ScreenCamera, dx_px: f64, dy_px: f64) {
        let (w, h) = vp.render_size();
        let target = [f64::from(w) * 0.5 + dx_px, f64::from(h) * 0.5 + dy_px];
        if let Some(ll) = cam.unproject(target) {
            self.center = [wrap_lng(ll[0]), ll[1].clamp(-MAX_LAT, MAX_LAT)];
        }
    }

    /// Rotate around the view center as the pointer moves from `prev_px` to `cur_px`.
    pub fn rotate_drag(&mut self, vp: &Viewport, prev_px: [f64; 2], cur_px: [f64; 2]) {
        let (w, h) = vp.render_size();
        let cx = f64::from(w) * 0.5;
        let cy = f64::from(h) * 0.5;
        let a = [prev_px[0] - cx, prev_px[1] - cy];
        let b = [cur_px[0] - cx, cur_px[1] - cy];
        let r2_a = a[0] * a[0] + a[1] * a[1];
        let r2_b = b[0] * b[0] + b[1] * b[1];
        let delta_deg = if r2_a > 16.0 && r2_b > 16.0 {
            let ang_a = a[1].atan2(a[0]);
            let ang_b = b[1].atan2(b[0]);
            let mut d = (ang_b - ang_a).to_degrees();
            if d > 180.0 {
                d -= 360.0;
            } else if d < -180.0 {
                d += 360.0;
            }
            // Clockwise drag on screen decreases north-up bearing (matching MapLibre GL JS).
            -d
        } else {
            // Near the center, fall back to horizontal drag delta.
            (cur_px[0] - prev_px[0]) * 0.5
        };
        self.bearing = normalize_bearing(self.bearing + delta_deg);
    }

    pub fn rotate_by(&mut self, delta_deg: f64) {
        self.bearing = normalize_bearing(self.bearing + delta_deg);
    }
}

fn mercator_x(lng: f64) -> f64 {
    (lng + 180.0) / 360.0
}

fn mercator_y(lat: f64) -> f64 {
    let rad = lat.clamp(-MAX_LAT, MAX_LAT).to_radians();
    (1.0 - (rad.tan() + 1.0 / rad.cos()).ln() / PI) * 0.5
}

fn mercator_lat(y: f64) -> f64 {
    (PI * (1.0 - 2.0 * y)).sinh().atan().to_degrees()
}

fn wrap_lng(lng: f64) -> f64 {
    let mut x = (lng + 180.0).rem_euclid(360.0) - 180.0;
    if x == -180.0 && lng > 0.0 {
        x = 180.0;
    }
    x
}

fn normalize_bearing(deg: f64) -> f64 {
    let mut b = (deg + 180.0).rem_euclid(360.0) - 180.0;
    if b <= -180.0 {
        b += 360.0;
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use ml2d_render::Renderer;

    fn screen_cam(cam: &Camera, vp: &Viewport) -> ScreenCamera {
        let r = Renderer::new(r#"{"version":8,"sources":{},"layers":[]}"#, cam.view(vp)).unwrap();
        r.screen_camera().unwrap()
    }

    #[test]
    fn wheel_zoom_anchors_cursor_at_nonzero_bearing_and_aspect() {
        for bearing in [0.0, 37.5, -123.0, 180.0] {
            for aspect in [0.5, 0.42, 0.62] {
                let vp = Viewport::new(4, 2, 120, 40, aspect);
                let mut cam = Camera::new([139.767, 35.681], 11.0, bearing);
                let old_sc = screen_cam(&cam, &vp);
                let anchor_px = vp.cell_center_px(4 + 85, 2 + 12).unwrap();
                let anchor_ll = old_sc.unproject(anchor_px).unwrap();

                cam.zoom_at_px(&vp, old_sc, anchor_px, 0.75);
                let new_sc = screen_cam(&cam, &vp);
                let reprojected = new_sc.project(anchor_ll).unwrap();

                assert!(
                    (reprojected[0] - anchor_px[0]).abs() < 1e-6 && (reprojected[1] - anchor_px[1]).abs() < 1e-6,
                    "bearing={bearing} aspect={aspect}: expected {anchor_px:?}, got {reprojected:?}"
                );
            }
        }
    }

    #[test]
    fn cursor_anchoring_holds_after_resizing_pane() {
        let vp_small = Viewport::new(0, 0, 80, 24, 0.48);
        let mut cam = Camera::new([2.3522, 48.8566], 10.5, -42.0);
        let old_sc = screen_cam(&cam, &vp_small);
        let px1 = vp_small.cell_center_px(60, 5).unwrap();
        let ll1 = old_sc.unproject(px1).unwrap();
        cam.zoom_at_px(&vp_small, old_sc, px1, 1.2);
        let sc1 = screen_cam(&cam, &vp_small);
        let p1 = sc1.project(ll1).unwrap();
        assert!((p1[0] - px1[0]).abs() < 1e-6 && (p1[1] - px1[1]).abs() < 1e-6);

        // Resize the terminal pane and anchor at a different cell.
        let vp_large = Viewport::new(2, 1, 160, 48, 0.48);
        let sc_before = screen_cam(&cam, &vp_large);
        let px2 = vp_large.cell_center_px(2 + 30, 1 + 38).unwrap();
        let ll2 = sc_before.unproject(px2).unwrap();
        cam.zoom_at_px(&vp_large, sc_before, px2, -0.6);
        let sc_after = screen_cam(&cam, &vp_large);
        let p2 = sc_after.project(ll2).unwrap();
        assert!((p2[0] - px2[0]).abs() < 1e-6 && (p2[1] - px2[1]).abs() < 1e-6);
    }

    #[test]
    fn left_drag_keeps_grabbed_point_under_cursor_at_nonzero_bearing() {
        let vp = Viewport::new(0, 0, 100, 35, 0.5);
        let mut cam = Camera::new([-122.4194, 37.7749], 12.0, 64.0);
        let start_sc = screen_cam(&cam, &vp);
        let start_px = vp.cell_center_px(20, 10).unwrap();
        let grabbed = start_sc.unproject(start_px).unwrap();

        let dest_px = vp.cell_center_px(75, 28).unwrap();
        cam.anchor_point_at_px(&vp, start_sc.projection, grabbed, dest_px);
        let end_sc = screen_cam(&cam, &vp);
        let landed = end_sc.project(grabbed).unwrap();
        assert!((landed[0] - dest_px[0]).abs() < 1e-6 && (landed[1] - dest_px[1]).abs() < 1e-6);
    }
}
