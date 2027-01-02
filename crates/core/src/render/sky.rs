//! The sky above the horizon and the fog over the ground below it, for cameras that tilt or roll far enough to see
//! them. Follows sky.fragment.glsl, fog.fragment.glsl and the uniforms that GL JS computes for them.
use super::raster::{Rgba, Target, smoothstep};
use crate::reproject::Warp;
use crate::{View, projection, tile};

/// The properties of `sky`, evaluated for a frame. Colors are premultiplied.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sky {
    pub(crate) sky: Rgba,
    pub(crate) horizon: Rgba,
    pub(crate) fog: Rgba,
    pub(crate) fog_ground_blend: f64,
    pub(crate) horizon_fog_blend: f64,
    pub(crate) sky_horizon_blend: f64,
    pub(crate) atmosphere_blend: f64,
}

/// How far up a globe's air goes, in radii.
const AIR: f64 = 100_000. / 6_371_000.;

/// 0 below the top of the air, 1 from ten times as high (`getAtmosphereAltitudeBlend`). Lengths are in radii.
fn above_air(altitude: f64) -> f64 {
    smooth(AIR, 10. * AIR, altitude)
}

fn smooth(from: f64, to: f64, x: f64) -> f64 {
    let t = ((x - from) / (to - from)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

fn mix(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

fn mix_color(a: Rgba, b: Rgba, t: f64) -> Rgba {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t as f32)
}

/// The camera above the middle of the view. Lengths are in CSS pixels at the middle, unless stated otherwise.
struct Camera {
    /// The sine and cosine of the pitch and of the roll.
    pitch: [f64; 2],
    roll: [f64; 2],
    /// The distance to the middle of the view.
    distance: f64,
    /// The size of the view.
    size: [f64; 2],
    /// Output pixels per CSS pixel, and the middle of the output.
    ratio: f64,
    middle: [f64; 2],
    /// The radius of the globe.
    radius: f64,
    globeness: f64,
}

impl Camera {
    fn new(view: &View, warp: &Warp, size: [usize; 2]) -> Self {
        let distance = 1.5 * f64::from(view.height);
        let radius = warp.globe_radius_px();
        Self {
            pitch: warp.tilt().map_or([0., 1.], |(pitch, ..)| pitch),
            roll: warp.roll.to_radians().sin_cos().into(),
            distance,
            size: [view.width, view.height].map(f64::from),
            ratio: view.pixel_ratio,
            middle: size.map(|n| n as f64 / 2.),
            radius,
            globeness: warp.globeness(),
        }
    }

    /// To the right of the middle of the view and above it, for a camera without its roll.
    fn upright(&self) -> impl Fn(f64, f64) -> [f64; 2] + use<> {
        let ([sin, cos], [cx, cy], ratio) = (self.roll, self.middle, self.ratio);
        move |x, y| {
            let (x, y) = ((x - cx) / ratio, (y - cy) / ratio);
            [x * cos - y * sin, -x * sin - y * cos]
        }
    }

    /// The distance of the farthest ground along the axis of the camera.
    fn far(&self) -> f64 {
        let top = (1f64 / 3.).atan() * (self.roll[1].abs() + self.roll[0].abs() * self.size[0] / self.size[1]);
        self.distance * projection::far(self.pitch, self.altitude(), top)
    }

    fn altitude(&self) -> f64 {
        self.pitch[1] * self.distance * projection::EARTH_RADIUS_M / self.radius
    }

    /// How far above the middle of the view the sky begins on a flat map (`getMercatorSkyHorizon`).
    fn horizon(&self) -> f64 {
        let [sin, cos] = self.pitch;
        let above = |steepness: f64| self.distance * (cos - steepness) / sin.max(1e-12);
        let end = above(projection::horizon_steepness(self.pitch));
        if self.globeness > 0. || sin <= 1e-6 {
            return end;
        }
        end.max(above(projection::map_end(self.pitch, self.altitude())) - 1.)
    }

    /// The center of the globe: to the right, up and towards the camera.
    fn globe(&self) -> [f64; 3] {
        let [sin, cos] = self.pitch;
        [0., -self.radius * sin, -self.distance - self.radius * cos]
    }
}

impl Sky {
    /// Tells how far above the horizon an output position is, and how much of the color shows there. `None` if all of
    /// the output is below the horizon, or above the air.
    fn above(&self, camera: &Camera, [w, h]: [usize; 2]) -> Option<impl Fn(f64, f64) -> (f64, f64) + use<>> {
        let (horizon, t, center, distance) = (camera.horizon(), camera.globeness, camera.globe(), camera.distance);
        let (radius, ratio, upright) = (camera.radius, camera.ratio, camera.upright());
        let to_center = center.iter().map(|v| v * v).sum::<f64>().sqrt();
        let limb = (radius / to_center).min(1.).asin();
        let altitude = above_air(to_center / radius - 1.);
        let in_air = (1. - altitude) * (1. - self.atmosphere_blend * altitude);
        let at = move |x: f64, y: f64| {
            let [x, y] = upright(x, y);
            let above = (y - horizon) * ratio;
            if t == 0. {
                return (above, 1.);
            }
            let length = (x * x + y * y + distance * distance).sqrt();
            let along = (x * center[0] + y * center[1] - distance * center[2]) / length;
            let angle = (along / to_center).clamp(-1., 1.).acos();
            let above = mix(above, ((angle - limb) * distance + 1.) * ratio, t);
            let nearest = along.max(0.);
            let lowest = (to_center * to_center - nearest * nearest).max(0.).sqrt() / radius - 1.;
            (above, mix(1., in_air * (1. - smooth(0., AIR, lowest)), t))
        };
        // The ground is convex on the screen, so the sky shows at a corner if it does anywhere.
        let corners = [[0, 0], [w, 0], [0, h], [w, h]].map(|p| p.map(|v| v as f64));
        let shows = !(t == 1. && in_air <= 0.) && corners.iter().any(|&[x, y]| at(x, y).0 > 0.);
        shows.then_some(at)
    }

    /// Whether the sky shows in an output of this size.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn shows(&self, size: [usize; 2], view: &View, warp: &Warp) -> bool {
        self.above(&Camera::new(view, warp, size), size).is_some()
    }

    /// Paint the sky under what is there.
    pub(crate) fn draw(&self, target: &mut Target, view: &View, warp: &Warp) {
        let (w, size) = (target.w, [target.w, target.h]);
        let camera = Camera::new(view, warp, size);
        let Some(at) = self.above(&camera, size) else { return };
        let blend = self.sky_horizon_blend * camera.size[1] / 2. * camera.ratio;
        let [x0, y0, x1, y1] = target.clip;
        for y in y0..y1 {
            for (x, px) in (x0..x1).zip(&mut target.px[y * w + x0..y * w + x1]) {
                if px[3] == 255 {
                    continue;
                }
                let (above, opacity) = at(x as f64 + 0.5, y as f64 + 0.5);
                if above <= 0. || opacity <= 0. {
                    continue;
                }
                let color = if above < blend {
                    mix_color(self.sky, self.horizon, (1. - above / blend).powi(2))
                } else {
                    self.sky
                };
                let room = (1. - f32::from(px[3]) / 255.) * opacity as f32;
                *px = std::array::from_fn(|i| (f32::from(px[i]) + color[i] * room * 255.).round() as u8);
            }
        }
    }

    /// How much of the fog shows over the ground. It fades in from 60 to 70 degrees.
    pub(crate) fn fog_opacity(&self, view: &View, warp: &Warp) -> f64 {
        if self.fog_ground_blend >= 1. {
            return 0.;
        }
        let Some(([sin, cos], ..)) = warp.tilt() else { return 0. };
        let opacity = ((sin.atan2(cos).to_degrees() - 60.) / 10.).clamp(0., 1.);
        let t = warp.globeness();
        if opacity == 0. || t == 0. {
            return opacity;
        }
        let distance = 1.5 * f64::from(view.height) / warp.globe_radius_px();
        let high = above_air((1. + distance * (distance + 2. * cos)).sqrt() - 1.);
        opacity * mix(1., (1. - high) * (1. - self.atmosphere_blend * high), t)
    }

    /// Paint the fog over the ground, but not over buildings in front of it.
    pub(crate) fn draw_fog(&self, target: &mut Target, view: &View, warp: &Warp, opacity: f64) {
        let camera = Camera::new(view, warp, [target.w, target.h]);
        let t = camera.globeness;
        let [sin, cos] = camera.pitch;
        // The depth of the flat ground is 0 at the middle of the view and 1 at the farthest.
        let far = camera.far();
        let flat_depth = |distance: f64| far / (far - camera.distance) * (1. - camera.distance / distance);
        let center = view.center;
        let (up_sin, up_cos) = view.bearing.to_radians().sin_cos();
        let world = 512. * view.zoom.exp2();
        let middle = [tile::mercator_x(center[0]), tile::mercator_y(center[1])];
        let (sin_lat, cos_lat) = center[1].to_radians().sin_cos();
        // In radii, from the center of the globe: east, north and up at the middle of the view.
        let away = camera.distance / camera.radius;
        let eye = [-sin * up_sin * away, -sin * up_cos * away, 1. + cos * away];
        let limb = (away * (away + 2. * cos)).max(0.).sqrt();
        let (near, end) = if away < limb { (away, limb) } else { (limb, 2. * limb) };
        // The same for a place on the globe.
        let globe_depth = |[x, y]: [f64; 2]| {
            let (lng, lat) = ((x - middle[0]) * std::f64::consts::TAU, tile::mercator_lat(y).to_radians());
            let ((sin_lng, cos_lng), (s, c)) = (lng.sin_cos(), lat.sin_cos());
            let at = [c * sin_lng, s * cos_lat - c * cos_lng * sin_lat, s * sin_lat + c * cos_lng * cos_lat];
            let to = (0..3).map(|i| (at[i] - eye[i]).powi(2)).sum::<f64>().sqrt();
            let ratio = to / near;
            (ratio - 1.) / (ratio * (1. - near / end)).max(1e-12)
        };
        let blend = self.sky_horizon_blend * camera.size[1] / 2. * camera.ratio;
        let horizon = camera.horizon();
        let upright = camera.upright();
        let linear = |c: Rgba| c.map(|v| v.powf(2.2));
        let (fog, far_fog) = (linear(self.fog), linear(self.horizon));
        let ground = self.fog_ground_blend;
        let (w, [x0, y0, x1, y1]) = (target.w, target.clip);
        for (i, p) in warp.pixel_world().enumerate() {
            let (x, y) = (i % w, i / w);
            let hidden = target.depth.get(i).is_some_and(|&d| d > 0.);
            if !p[0].is_finite() || hidden || !(x0..x1).contains(&x) || !(y0..y1).contains(&y) {
                continue;
            }
            let flat = if t <= 0.999 {
                let [east, north] = [(p[0] - middle[0]) * world, (middle[1] - p[1]) * world];
                flat_depth(camera.distance + (east * up_sin + north * up_cos) * sin)
            } else {
                0.
            };
            let depth = match t {
                0. => flat,
                _ if t <= 0.999 => mix(flat, globe_depth(p), t),
                _ => globe_depth(p),
            };
            if depth <= ground {
                continue;
            }
            let share = if self.horizon_fog_blend < 1. {
                smoothstep(self.horizon_fog_blend as f32, 1., depth as f32)
            } else {
                0.
            };
            let mut color = match share {
                0. => self.fog,
                1. => self.horizon,
                _ => mix_color(fog, far_fog, share.into()).map(|v| v.powf(1. / 2.2)),
            };
            if t > 0. && t <= 0.999 && flat >= 1. {
                let [_, up] = upright(x as f64 + 0.5, y as f64 + 0.5);
                let above = ((up - horizon) * camera.ratio).max(0.) * (1. - t);
                if above > 0. {
                    let near = if blend > 0. { (1. - above / blend).max(0.).powi(2) } else { 0. };
                    color = mix_color(self.sky, color, near);
                }
            }
            let share = (((depth - ground) / (1. - ground)).clamp(0., 1.).powi(2) * opacity) as f32;
            let px = &mut target.px[i];
            let rest = 1. - color[3] * share;
            *px = std::array::from_fn(|k| (color[k] * share * 255. + f32::from(px[k]) * rest).round() as u8);
        }
    }
}
