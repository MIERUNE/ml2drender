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

    /// What the shader of the sky reads (`Sky` in map-shaders.ts), or `None` if it does not show.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn gpu_sky(&self, size: [usize; 2], view: &View, warp: &Warp) -> Option<Vec<f64>> {
        let camera = Camera::new(view, warp, size);
        let _ = self.above(&camera, size)?;
        let center = camera.globe().map(|v| v / camera.radius);
        let to_center = center[1].hypot(center[2]);
        let altitude = above_air(to_center - 1.);
        let mut numbers = size.map(|n| n as f64).to_vec();
        numbers.extend(camera.roll);
        numbers.extend(self.sky.iter().chain(&self.horizon).map(|&v| f64::from(v)));
        numbers.extend([center[1], center[2], (1. / to_center).min(1.).asin(), camera.globeness]);
        let blend = self.sky_horizon_blend * camera.size[1] / 2. * camera.ratio;
        numbers.extend([camera.horizon(), camera.distance, camera.ratio, blend]);
        numbers.extend([(1. - altitude) * (1. - self.atmosphere_blend * altitude), AIR]);
        Some(numbers)
    }

    /// What the shader of the fog reads (`fog` in pictures.ts).
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn gpu_fog(&self, size: [usize; 2], view: &View, warp: &Warp, opacity: f64) -> Vec<f32> {
        let camera = Camera::new(view, warp, size);
        let far = camera.far();
        let away = camera.distance / camera.radius;
        let limb = (away * (away + 2. * camera.pitch[1])).max(0.).sqrt();
        let (near, end) = if away < limb { (away, limb) } else { (limb, 2. * limb) };
        let blend = self.sky_horizon_blend * camera.size[1] / 2. * camera.ratio;
        let linear = |c: Rgba| c.map(|v| v.powf(2.2));
        let mut numbers = [linear(self.fog), linear(self.horizon), self.sky].concat();
        numbers.extend(
            [
                self.fog_ground_blend,
                self.horizon_fog_blend,
                opacity,
                far / (far - camera.distance),
                near,
                1. - near / end,
                blend,
                camera.horizon() * camera.ratio,
            ]
            .map(|v| v as f32),
        );
        numbers
    }

    /// Paint the sky under what is there.
    pub(crate) fn draw(&self, target: &mut Target, view: &View, warp: &Warp) {
        let (w, size) = (target.w, [target.w, target.h]);
        let camera = Camera::new(view, warp, size);
        let Some(at) = self.above(&camera, size) else { return };
        let blend = self.sky_horizon_blend * camera.size[1] / 2. * camera.ratio;
        let [x0, y0, x1, y1] = target.clip;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        // Flat map without roll: `above` and sky color are constant across each row,
        // and decrease monotonically with `y`.
        if camera.globeness == 0. && camera.roll == [0., 1.] {
            let cy = camera.middle[1];
            let horizon_px = camera.horizon() * camera.ratio;
            for y in y0..y1 {
                let above = cy - (y as f64 + 0.5) - horizon_px;
                if above <= 0. {
                    break;
                }
                let color = if above < blend {
                    mix_color(self.sky, self.horizon, (1. - above / blend).powi(2))
                } else {
                    self.sky
                };
                blend_under_row(&mut target.px[y * w + x0..y * w + x1], color);
            }
            return;
        }
        // Flat map with roll: `above` is linear along each row, so clip directly to `above > 0`.
        if camera.globeness == 0. {
            let ([sin, cos], [cx, cy]) = (camera.roll, camera.middle);
            let horizon_px = camera.horizon() * camera.ratio;
            for y in y0..y1 {
                let base = -(y as f64 + 0.5 - cy) * cos - horizon_px;
                let (mut rx0, mut rx1) = (x0, x1);
                if sin == 0. {
                    if base <= 0. {
                        continue;
                    }
                } else {
                    // above(x) = base - (x + 0.5 - cx) * sin > 0
                    let cut = cx + base / sin - 0.5;
                    if sin > 0. {
                        rx1 = rx1.min((cut.ceil() as i64).clamp(x0 as i64, x1 as i64) as usize);
                    } else {
                        rx0 = rx0.max((cut.floor() as i64 + 1).clamp(x0 as i64, x1 as i64) as usize);
                    }
                }
                if rx0 >= rx1 {
                    continue;
                }
                let row = &mut target.px[y * w + rx0..y * w + rx1];
                for (dx, px) in row.iter_mut().enumerate() {
                    if px[3] == 255 {
                        continue;
                    }
                    let above = base - ((rx0 + dx) as f64 + 0.5 - cx) * sin;
                    if above <= 0. {
                        continue;
                    }
                    let color = if above < blend {
                        mix_color(self.sky, self.horizon, (1. - above / blend).powi(2))
                    } else {
                        self.sky
                    };
                    let room = 1. - f32::from(px[3]) / 255.;
                    *px = std::array::from_fn(|i| (f32::from(px[i]) + color[i] * room * 255.).round() as u8);
                }
            }
            return;
        }
        // Globe or transition: skip 4-pixel opaque blocks before calling the trig `at()`.
        for y in y0..y1 {
            let row = &mut target.px[y * w + x0..y * w + x1];
            let (chunks, tail) = row.as_chunks_mut::<4>();
            let mut x = x0;
            for chunk in chunks {
                if (chunk[0][3] & chunk[1][3] & chunk[2][3] & chunk[3][3]) == 255 {
                    x += 4;
                    continue;
                }
                for px in chunk.iter_mut() {
                    if px[3] != 255 {
                        let (above, opacity) = at(x as f64 + 0.5, y as f64 + 0.5);
                        if above > 0. && opacity > 0. {
                            let color = if above < blend {
                                mix_color(self.sky, self.horizon, (1. - above / blend).powi(2))
                            } else {
                                self.sky
                            };
                            let room = (1. - f32::from(px[3]) / 255.) * opacity as f32;
                            *px = std::array::from_fn(|i| (f32::from(px[i]) + color[i] * room * 255.).round() as u8);
                        }
                    }
                    x += 1;
                }
            }
            for px in tail {
                if px[3] != 255 {
                    let (above, opacity) = at(x as f64 + 0.5, y as f64 + 0.5);
                    if above > 0. && opacity > 0. {
                        let color = if above < blend {
                            mix_color(self.sky, self.horizon, (1. - above / blend).powi(2))
                        } else {
                            self.sky
                        };
                        let room = (1. - f32::from(px[3]) / 255.) * opacity as f32;
                        *px = std::array::from_fn(|i| (f32::from(px[i]) + color[i] * room * 255.).round() as u8);
                    }
                }
                x += 1;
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

    /// Paint the fog over the terrain of a flat map. `near` is the distance of the middle of the view divided by that of
    /// the ground in each pixel, and not above zero where there is none.
    #[cfg(all(feature = "gpu-prototype", feature = "cpu"))]
    pub(crate) fn draw_terrain_fog(
        &self,
        pixels: &mut [[u8; 4]],
        near: impl Iterator<Item = f64>,
        size: [usize; 2],
        (view, warp): (&View, &Warp),
        opacity: f64,
    ) {
        let camera = Camera::new(view, warp, size);
        let far = camera.far();
        let most = far / (far - camera.distance);
        let linear = |c: Rgba| c.map(|v| v.powf(2.2));
        let ramp = FogRamp::new(linear(self.fog), linear(self.horizon));
        let ground = self.fog_ground_blend;
        for (px, near) in pixels.iter_mut().zip(near) {
            let depth = most * (1. - near);
            if near <= 0. || depth <= ground {
                continue;
            }
            let share = if self.horizon_fog_blend < 1. {
                smoothstep(self.horizon_fog_blend as f32, 1., depth as f32)
            } else {
                0.
            };
            let color = match share {
                0. => self.fog,
                1. => self.horizon,
                _ => ramp.sample(share),
            };
            let share = (((depth - ground) / (1. - ground)).clamp(0., 1.).powi(2) * opacity) as f32;
            let rest = 1. - color[3] * share;
            *px = std::array::from_fn(|k| (color[k] * share * 255. + f32::from(px[k]) * rest).round() as u8);
        }
    }

    /// Paint the fog over the ground, but not over buildings in front of it.
    pub(crate) fn draw_fog(&self, target: &mut Target, view: &View, warp: &Warp, opacity: f64) {
        let (w, [x0, y0, x1, y1]) = (target.w, target.clip);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let camera = Camera::new(view, warp, [target.w, target.h]);
        let t = camera.globeness;
        let [sin, cos] = camera.pitch;
        // The depth of the flat ground is 0 at the middle of the view and 1 at the farthest.
        let far = camera.far();
        let flat_depth = |distance: f64| far / (far - camera.distance) * (1. - camera.distance / distance);
        let linear = |c: Rgba| c.map(|v| v.powf(2.2));
        let (fog, far_fog) = (linear(self.fog), linear(self.horizon));
        let ground = self.fog_ground_blend;
        let inv_ground = 1. / (1. - ground);
        let has_depth = !target.depth.is_empty();

        // Flat map without roll: fog depth, color, and opacity are constant along each row.
        if t == 0. && camera.roll == [0., 1.] {
            let cy = camera.middle[1];
            let inv_ratio = 1. / camera.ratio;
            let sin_over_d = sin / camera.distance;
            for y in y0..y1 {
                let up = -(y as f64 + 0.5 - cy) * inv_ratio;
                let den = cos - up * sin_over_d;
                if den <= 0. {
                    continue;
                }
                let depth = flat_depth(camera.distance * cos / den);
                if depth <= ground {
                    continue;
                }
                let h_share = if self.horizon_fog_blend < 1. {
                    smoothstep(self.horizon_fog_blend as f32, 1., depth as f32)
                } else {
                    0.
                };
                let color = match h_share {
                    0. => self.fog,
                    1. => self.horizon,
                    _ => mix_color(fog, far_fog, h_share.into()).map(|v| v.powf(1. / 2.2)),
                };
                let share = (((depth - ground) * inv_ground).clamp(0., 1.).powi(2) * opacity) as f32;
                let src255 = color.map(|c| c * share * 255.);
                let rest = 1. - color[3] * share;
                let row_off = y * w + x0;
                let pixels = &mut target.px[row_off..row_off + (x1 - x0)];
                let depths = if has_depth { &target.depth[row_off..row_off + (x1 - x0)] } else { &[] };
                let mut world_iter = warp.pixel_world_row(y, x0, x1);
                blend_fog_row(pixels, depths, &mut world_iter, src255, rest);
            }
            return;
        }

        // Precompute gamma-blended fog color ramp to avoid 4 `powf` calls per pixel.
        let ramp = (self.horizon_fog_blend < 1. && self.fog != self.horizon).then(|| FogRamp::new(fog, far_fog));
        let fog_color = |depth: f64| -> Rgba {
            let share = if self.horizon_fog_blend < 1. {
                smoothstep(self.horizon_fog_blend as f32, 1., depth as f32)
            } else {
                0.
            };
            match share {
                0. => self.fog,
                1. => self.horizon,
                _ => ramp.as_ref().map_or(self.fog, |r| r.sample(share)),
            }
        };

        // On a flat map with roll, the depth follows from `den`, which is linear along each row. Only the part of the row
        // where `0 < den < den_max`, or `flat_depth > ground`, has fog.
        if t == 0. {
            let ([rsin, rcos], [cx, cy], inv_ratio) = (camera.roll, camera.middle, 1. / camera.ratio);
            let sin_over_d = sin / camera.distance;
            let k_depth = far / (far - camera.distance);
            let inv_cos = 1. / cos;
            // `flat_depth(distance * cos / den) = k_depth * (1 - den / cos) > ground` iff `den < den_max`.
            let den_max = cos * (1. - ground / k_depth);
            let step = rsin * inv_ratio * sin_over_d;
            for y in y0..y1 {
                let dy = (y as f64 + 0.5 - cy) * inv_ratio;
                // den(x) = base + (x + 0.5 - cx) * step
                let base = cos + dy * rcos * sin_over_d;
                let (mut rx0, mut rx1) = (x0, x1);
                if step == 0. {
                    if !(base > 0. && base < den_max) {
                        continue;
                    }
                } else {
                    let t_zero = cx - base / step - 0.5;
                    let t_max = cx + (den_max - base) / step - 0.5;
                    let (lo, hi) = if step > 0. { (t_zero, t_max) } else { (t_max, t_zero) };
                    rx0 = rx0.max((lo.floor() as i64 + 1).clamp(x0 as i64, x1 as i64) as usize);
                    rx1 = rx1.min((hi.ceil() as i64).clamp(x0 as i64, x1 as i64) as usize);
                }
                if rx0 >= rx1 {
                    continue;
                }
                let row_off = y * w + rx0;
                let pixels = &mut target.px[row_off..row_off + (rx1 - rx0)];
                let depths = if has_depth { &target.depth[row_off..row_off + (rx1 - rx0)] } else { &[] };
                let world = warp.pixel_world_row(y, rx0, rx1);
                for (dx, (px, p)) in pixels.iter_mut().zip(world).enumerate() {
                    if !p[0].is_finite() || (has_depth && depths[dx] > 0.) {
                        continue;
                    }
                    let den = base + ((rx0 + dx) as f64 + 0.5 - cx) * step;
                    if den <= 0. {
                        continue;
                    }
                    let depth = k_depth * (1. - den * inv_cos);
                    if depth <= ground {
                        continue;
                    }
                    let color = fog_color(depth);
                    let share = (((depth - ground) * inv_ground).clamp(0., 1.).powi(2) * opacity) as f32;
                    let rest = 1. - color[3] * share;
                    *px = std::array::from_fn(|k| (color[k] * share * 255. + f32::from(px[k]) * rest).round() as u8);
                }
            }
            return;
        }

        // Pure globe: compute distance `to` directly via camera ray / unit-sphere intersection,
        // avoiding `pixel_world()` mesh interpolation, `mercator_lat` (`exp` + `atan`), and `sin_cos`.
        if t > 0.999 {
            let away = camera.distance / camera.radius;
            let outside = away * (away + 2. * cos);
            let limb = outside.max(0.).sqrt();
            let (near, end) = if away < limb { (away, limb) } else { (limb, 2. * limb) };
            let inv_near = 1. / near;
            let span_scale = 1. - near / end;
            // Globe center in unit-radius camera space: [0, -sin, -(away + cos)].
            let (cy_g, cz_g) = (-sin, -(away + cos));
            let ([rsin, rcos], [cx, cy], inv_ratio, dist) =
                (camera.roll, camera.middle, 1. / camera.ratio, camera.distance);
            let dist2 = dist * dist;
            let dist_cz = -dist * cz_g;
            for y in y0..y1 {
                let row_off = y * w + x0;
                let pixels = &mut target.px[row_off..row_off + (x1 - x0)];
                let depths = if has_depth { &target.depth[row_off..row_off + (x1 - x0)] } else { &[] };
                let dy = (y as f64 + 0.5 - cy) * inv_ratio;
                let (ux_step, uy_step) = (rcos * inv_ratio, -rsin * inv_ratio);
                let dx0 = (x0 as f64 + 0.5 - cx) * inv_ratio;
                let mut ux = dx0 * rcos - dy * rsin;
                let mut uy = -dx0 * rsin - dy * rcos;
                for (dx, px) in pixels.iter_mut().enumerate() {
                    if !has_depth || depths[dx] <= 0. {
                        let len2 = ux * ux + uy * uy + dist2;
                        let b_unnorm = uy * cy_g + dist_cz;
                        let disc_unnorm = b_unnorm * b_unnorm - len2 * outside;
                        if disc_unnorm >= 0. && b_unnorm > 0. {
                            let len = len2.sqrt();
                            // Rationalized `(b - sqrt(disc))` avoids cancellation at high zoom.
                            let to = len * outside / (b_unnorm + disc_unnorm.sqrt());
                            let ratio = to * inv_near;
                            let depth = (ratio - 1.) / (ratio * span_scale).max(1e-12);
                            if depth > ground {
                                let color = fog_color(depth);
                                let share = (((depth - ground) * inv_ground).clamp(0., 1.).powi(2) * opacity) as f32;
                                let rest = 1. - color[3] * share;
                                *px = std::array::from_fn(|k| {
                                    (color[k] * share * 255. + f32::from(px[k]) * rest).round() as u8
                                });
                            }
                        }
                    }
                    ux += ux_step;
                    uy += uy_step;
                }
            }
            return;
        }

        // General path: rolled flat map or globe-to-Mercator transition.
        let center = view.center;
        let (up_sin, up_cos) = view.bearing.to_radians().sin_cos();
        let world = 512. * view.zoom.exp2();
        let middle = [tile::mercator_x(center[0]), tile::mercator_y(center[1])];
        let (sin_lat, cos_lat) = center[1].to_radians().sin_cos();
        let away = camera.distance / camera.radius;
        let eye = [-sin * up_sin * away, -sin * up_cos * away, 1. + cos * away];
        let limb = (away * (away + 2. * cos)).max(0.).sqrt();
        let (near, end) = if away < limb { (away, limb) } else { (limb, 2. * limb) };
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
        for y in y0..y1 {
            let row_off = y * w + x0;
            let pixels = &mut target.px[row_off..row_off + (x1 - x0)];
            let depths = if has_depth { &target.depth[row_off..row_off + (x1 - x0)] } else { &[] };
            for (dx, (px, p)) in pixels.iter_mut().zip(warp.pixel_world_row(y, x0, x1)).enumerate() {
                if !p[0].is_finite() || (has_depth && depths[dx] > 0.) {
                    continue;
                }
                let [east, north] = [(p[0] - middle[0]) * world, (middle[1] - p[1]) * world];
                let flat = flat_depth(camera.distance + (east * up_sin + north * up_cos) * sin);
                let depth = if t == 0. { flat } else { mix(flat, globe_depth(p), t) };
                if depth <= ground {
                    continue;
                }
                let mut color = fog_color(depth);
                if t > 0. && flat >= 1. {
                    let [_, up] = upright((x0 + dx) as f64 + 0.5, y as f64 + 0.5);
                    let above = ((up - horizon) * camera.ratio).max(0.) * (1. - t);
                    if above > 0. {
                        let near = if blend > 0. { (1. - above / blend).max(0.).powi(2) } else { 0. };
                        color = mix_color(self.sky, color, near);
                    }
                }
                let share = (((depth - ground) * inv_ground).clamp(0., 1.).powi(2) * opacity) as f32;
                let rest = 1. - color[3] * share;
                *px = std::array::from_fn(|k| (color[k] * share * 255. + f32::from(px[k]) * rest).round() as u8);
            }
        }
    }
}

const FOG_LUT: usize = 256;

struct FogRamp {
    table: [[f32; 4]; FOG_LUT + 1],
}

impl FogRamp {
    fn new(fog: Rgba, far_fog: Rgba) -> Self {
        let table = std::array::from_fn(|i| {
            let t = i as f64 / FOG_LUT as f64;
            mix_color(fog, far_fog, t).map(|v| v.powf(1. / 2.2))
        });
        Self { table }
    }

    #[inline(always)]
    fn sample(&self, share: f32) -> Rgba {
        let scaled = share * FOG_LUT as f32;
        let idx = (scaled as usize).min(FOG_LUT - 1);
        let frac = scaled - idx as f32;
        let (a, b) = (self.table[idx], self.table[idx + 1]);
        std::array::from_fn(|k| a[k] + (b[k] - a[k]) * frac)
    }
}

/// Composite a constant premultiplied sky color under a row of pixels (GL `ONE_MINUS_DST_ALPHA, ONE`).
fn blend_under_row(row: &mut [[u8; 4]], color: Rgba) {
    let tail = cfg_select! {
        simd => {{
            let (chunks, _) = row.as_chunks_mut::<4>();
            if !chunks.is_empty() {
                fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                    use fearless_simd::{f32x4, prelude::*, u32x4};
                    let alpha_ff = u32x4::splat(simd, 0xff00_0000);
                    let mask255 = u32x4::splat(simd, 255);
                    let one = f32x4::splat(simd, 1.);
                    let inv255 = f32x4::splat(simd, 1. / 255.);
                    let c255 = color.map(|c| f32x4::splat(simd, c * 255.));
                    for chunk in chunks.iter_mut() {
                        let dst = u32x4::from_slice(simd, &chunk.map(u32::from_le_bytes));
                        let opaque = (dst & alpha_ff).simd_eq(alpha_ff);
                        if opaque.all_true() {
                            continue;
                        }
                        let da = (dst >> 24).to_float::<f32x4<_>>() * inv255;
                        let room = one - da;
                        let mut out = u32x4::splat(simd, 0);
                        for k in 0..4 {
                            let shift = (k * 8) as u32;
                            let d = ((dst >> shift) & mask255).to_float::<f32x4<_>>();
                            let v = d + c255[k] * room;
                            out |= super::simd::round_bytes(simd, v) << shift;
                        }
                        *chunk = opaque.select(dst, out).to_array().map(u32::to_le_bytes);
                    }
                });
            }
            chunks.len() * 4
        }}
        _ => 0,
    };
    for px in &mut row[tail..] {
        if px[3] != 255 {
            let room = 1. - f32::from(px[3]) / 255.;
            *px = std::array::from_fn(|i| (f32::from(px[i]) + color[i] * room * 255.).round() as u8);
        }
    }
}

/// Composite a constant row fog color over visible ground pixels.
fn blend_fog_row(
    pixels: &mut [[u8; 4]],
    depths: &[f32],
    world_iter: &mut impl Iterator<Item = [f64; 2]>,
    src255: [f32; 4],
    rest: f32,
) {
    let has_depth = !depths.is_empty();
    let tail = cfg_select! {
        simd => {{
            let (chunks, _) = pixels.as_chunks_mut::<4>();
            if !chunks.is_empty() {
                fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                    use fearless_simd::{f32x4, prelude::*, u32x4};
                    let mask255 = u32x4::splat(simd, 255);
                    let rest_v = f32x4::splat(simd, rest);
                    let src_v = src255.map(|c| f32x4::splat(simd, c));
                    for (ci, chunk) in chunks.iter_mut().enumerate() {
                        let p0 = world_iter.next().unwrap();
                        let p1 = world_iter.next().unwrap();
                        let p2 = world_iter.next().unwrap();
                        let p3 = world_iter.next().unwrap();
                        let base = ci * 4;
                        let k0 = p0[0].is_finite() && (!has_depth || depths[base] <= 0.);
                        let k1 = p1[0].is_finite() && (!has_depth || depths[base + 1] <= 0.);
                        let k2 = p2[0].is_finite() && (!has_depth || depths[base + 2] <= 0.);
                        let k3 = p3[0].is_finite() && (!has_depth || depths[base + 3] <= 0.);
                        if !(k0 || k1 || k2 || k3) {
                            continue;
                        }
                        let dst = u32x4::from_slice(simd, &chunk.map(u32::from_le_bytes));
                        let mut out = u32x4::splat(simd, 0);
                        for k in 0..4 {
                            let shift = (k * 8) as u32;
                            let d = ((dst >> shift) & mask255).to_float::<f32x4<_>>();
                            let v = src_v[k] + d * rest_v;
                            out |= super::simd::round_bytes(simd, v) << shift;
                        }
                        if k0 && k1 && k2 && k3 {
                            *chunk = out.to_array().map(u32::to_le_bytes);
                        } else {
                            let blended = out.to_array().map(u32::to_le_bytes);
                            let keep = [k0, k1, k2, k3];
                            for i in 0..4 {
                                if keep[i] {
                                    chunk[i] = blended[i];
                                }
                            }
                        }
                    }
                });
            }
            chunks.len() * 4
        }}
        _ => 0,
    };
    for (k, (px, p)) in pixels[tail..].iter_mut().zip(world_iter).enumerate() {
        if p[0].is_finite() && (!has_depth || depths[tail + k] <= 0.) {
            *px = std::array::from_fn(|c| (src255[c] + f32::from(px[c]) * rest).round() as u8);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn draw_sky_reference(sky: &Sky, target: &mut Target, view: &View, warp: &Warp) {
        let (w, size) = (target.w, [target.w, target.h]);
        let camera = Camera::new(view, warp, size);
        let Some(at) = sky.above(&camera, size) else { return };
        let blend = sky.sky_horizon_blend * camera.size[1] / 2. * camera.ratio;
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
                let color =
                    if above < blend { mix_color(sky.sky, sky.horizon, (1. - above / blend).powi(2)) } else { sky.sky };
                let room = (1. - f32::from(px[3]) / 255.) * opacity as f32;
                *px = std::array::from_fn(|i| (f32::from(px[i]) + color[i] * room * 255.).round() as u8);
            }
        }
    }

    fn draw_fog_reference(sky: &Sky, target: &mut Target, view: &View, warp: &Warp, opacity: f64) {
        let camera = Camera::new(view, warp, [target.w, target.h]);
        let t = camera.globeness;
        let [sin, cos] = camera.pitch;
        let far = camera.far();
        let flat_depth = |distance: f64| far / (far - camera.distance) * (1. - camera.distance / distance);
        let center = view.center;
        let (up_sin, up_cos) = view.bearing.to_radians().sin_cos();
        let world = 512. * view.zoom.exp2();
        let middle = [tile::mercator_x(center[0]), tile::mercator_y(center[1])];
        let (sin_lat, cos_lat) = center[1].to_radians().sin_cos();
        let away = camera.distance / camera.radius;
        let eye = [-sin * up_sin * away, -sin * up_cos * away, 1. + cos * away];
        let limb = (away * (away + 2. * cos)).max(0.).sqrt();
        let (near, end) = if away < limb { (away, limb) } else { (limb, 2. * limb) };
        let globe_depth = |[x, y]: [f64; 2]| {
            let (lng, lat) = ((x - middle[0]) * std::f64::consts::TAU, tile::mercator_lat(y).to_radians());
            let ((sin_lng, cos_lng), (s, c)) = (lng.sin_cos(), lat.sin_cos());
            let at = [c * sin_lng, s * cos_lat - c * cos_lng * sin_lat, s * sin_lat + c * cos_lng * cos_lat];
            let to = (0..3).map(|i| (at[i] - eye[i]).powi(2)).sum::<f64>().sqrt();
            let ratio = to / near;
            (ratio - 1.) / (ratio * (1. - near / end)).max(1e-12)
        };
        let blend = sky.sky_horizon_blend * camera.size[1] / 2. * camera.ratio;
        let horizon = camera.horizon();
        let upright = camera.upright();
        let linear = |c: Rgba| c.map(|v| v.powf(2.2));
        let (fog, far_fog) = (linear(sky.fog), linear(sky.horizon));
        let ground = sky.fog_ground_blend;
        let (w, [x0, y0, x1, y1]) = (target.w, target.clip);
        let exact_globe = (t > 0.999).then(|| {
            let (proj, _, _, _) = Warp::globe_projection(view, t, camera.pitch[0].atan2(camera.pitch[1]).to_degrees());
            let (bsin, bcos) = view.bearing.to_radians().sin_cos();
            (proj, bsin, bcos)
        });
        for (i, p) in warp.pixel_world().enumerate() {
            let (x, y) = (i % w, i / w);
            let hidden = target.depth.get(i).is_some_and(|&d| d > 0.);
            if hidden || !(x0..x1).contains(&x) || !(y0..y1).contains(&y) {
                continue;
            }
            let p = if let Some((proj, bsin, bcos)) = &exact_globe {
                let [ux, uy] = upright(x as f64 + 0.5, y as f64 + 0.5);
                // Rotate camera upright coordinates back into the globe projection's north-up CRS.
                let crs = [ux * bcos + uy * bsin, -ux * bsin + uy * bcos];
                let Some([lng, lat]) = proj.inverse(crs) else { continue };
                [tile::mercator_x(lng), tile::mercator_y(lat)]
            } else {
                if !p[0].is_finite() {
                    continue;
                }
                p
            };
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
            let share = if sky.horizon_fog_blend < 1. {
                smoothstep(sky.horizon_fog_blend as f32, 1., depth as f32)
            } else {
                0.
            };
            let mut color = match share {
                0. => sky.fog,
                1. => sky.horizon,
                _ => mix_color(fog, far_fog, share.into()).map(|v| v.powf(1. / 2.2)),
            };
            if t > 0. && t <= 0.999 && flat >= 1. {
                let [_, up] = upright(x as f64 + 0.5, y as f64 + 0.5);
                let above = ((up - horizon) * camera.ratio).max(0.) * (1. - t);
                if above > 0. {
                    let near = if blend > 0. { (1. - above / blend).max(0.).powi(2) } else { 0. };
                    color = mix_color(sky.sky, color, near);
                }
            }
            let share = (((depth - ground) / (1. - ground)).clamp(0., 1.).powi(2) * opacity) as f32;
            let px = &mut target.px[i];
            let rest = 1. - color[3] * share;
            *px = std::array::from_fn(|k| (color[k] * share * 255. + f32::from(px[k]) * rest).round() as u8);
        }
    }

    #[test]
    fn fast_sky_and_fog_match_reference_across_flat_rolled_globe_and_transition() {
        let sky = Sky {
            sky: [0.1, 0.4, 0.9, 1.0],
            horizon: [0.9, 0.7, 0.5, 1.0],
            fog: [0.6, 0.7, 0.85, 0.9],
            fog_ground_blend: 0.25,
            horizon_fog_blend: 0.4,
            sky_horizon_blend: 0.5,
            atmosphere_blend: 0.5,
        };
        let cases = [
            // (zoom, globeness, pitch, roll)
            (14., 0., 80., 0.),
            (14., 0., 80., 23.),
            (8., 1., 75., 0.),
            (8., 1., 75., -19.),
            (11.5, 0.5, 78., 12.),
        ];
        for (zoom, globeness, pitch, roll) in cases {
            let view = View {
                center: [20., 35.],
                zoom,
                bearing: 25.,
                width: 93,
                height: 77,
                pixel_ratio: 1.,
                margin: 0,
                tiled: false,
            };
            let (warp, _) = Warp::new_rolled_globe(&view, globeness, pitch, roll, [0.; 4]);
            let make_target = |with_depth: bool| {
                let mut t = Target::new(93, 77);
                t.clip = [5, 3, 89, 74];
                for y in 0..77 {
                    for x in 0..93 {
                        t.px[y * 93 + x] = if y < 25 {
                            [(x * 3) as u8, (y * 5) as u8, 80, (x % 3) as u8 * 80]
                        } else {
                            [(x * 2) as u8, (y * 3) as u8, 120, 255]
                        };
                    }
                }
                if with_depth {
                    t.depth = (0..93 * 77).map(|i| if i % 11 == 0 { 0.5 } else { 0. }).collect();
                }
                t
            };
            let mut fast = make_target(false);
            let mut ref_t = make_target(false);
            sky.draw(&mut fast, &view, &warp);
            draw_sky_reference(&sky, &mut ref_t, &view, &warp);
            let sky_diff = fast
                .px
                .iter()
                .zip(&ref_t.px)
                .flat_map(|(a, b)| (0..4).map(move |c| a[c].abs_diff(b[c])))
                .max()
                .unwrap_or(0);
            assert!(sky_diff <= 1, "sky mismatch zoom={zoom} g={globeness} p={pitch} r={roll}: {sky_diff}");

            let mut fast = make_target(true);
            let mut ref_t = make_target(true);
            sky.draw_fog(&mut fast, &view, &warp, 0.85);
            draw_fog_reference(&sky, &mut ref_t, &view, &warp, 0.85);
            let mut worst = (0u8, 0usize, 0usize, [0u8; 4], [0u8; 4]);
            for (i, (&a, &b)) in fast.px.iter().zip(&ref_t.px).enumerate() {
                let (x, y) = (i % 93, i / 93);
                let d = (0..4).map(|c| a[c].abs_diff(b[c])).max().unwrap_or(0);
                if d > worst.0 {
                    worst = (d, x, y, a, b);
                }
            }
            assert!(
                worst.0 <= 1,
                "fog mismatch zoom={zoom} g={globeness} p={pitch} r={roll}: diff={} at ({},{}) fast={:?} ref={:?}",
                worst.0,
                worst.1,
                worst.2,
                worst.3,
                worst.4
            );
        }
    }

    proptest! {
        #[test]
        fn fog_of_rolled_flat_maps_matches_the_reference(
            (zoom, pitch, bearing) in (2.0..18f64, 1.0..85f64, -180.0..180f64),
            roll in prop_oneof![4 => -180.0..180f64, 1 => Just(90.), 1 => Just(180.), 1 => Just(1e-9)],
            (ground, blend) in (prop_oneof![4 => 0.0..0.95f64, 1 => Just(0.)], 0.0..1f64),
            (ratio, with_depth) in (prop::sample::select(vec![1., 2.]), any::<bool>()),
        ) {
            let sky = Sky {
                sky: [0.1, 0.4, 0.9, 1.],
                horizon: [0.9, 0.7, 0.5, 1.],
                fog: [0.6, 0.7, 0.85, 0.9],
                fog_ground_blend: ground,
                horizon_fog_blend: blend,
                sky_horizon_blend: 0.5,
                atmosphere_blend: 0.5,
            };
            let size = View::tile(0, 0, 0, 64);
            let view = View { center: [20., 35.], zoom, bearing, width: 64, height: 48, pixel_ratio: ratio, tiled: false, ..size };
            let [w, h] = [64., 48.].map(|n| (n * ratio) as usize);
            let (warp, _) = Warp::new_rolled_globe(&view, 0., pitch, roll, [0.; 4]);
            let draw = |draw: &dyn Fn(&mut Target)| {
                let mut target = Target::new(w, h);
                target.px = (0..w * h).map(|i| [(i % 251) as u8, (i % 83) as u8, 120, 255]).collect();
                if with_depth {
                    target.depth = (0..w * h).map(|i| if i % 11 == 0 { 0.5 } else { 0. }).collect();
                }
                draw(&mut target);
                target.px
            };
            let fast = draw(&|t| sky.draw_fog(t, &view, &warp, 0.85));
            let plain = draw(&|t| draw_fog_reference(&sky, t, &view, &warp, 0.85));
            let worst = fast.as_flattened().iter().zip(plain.as_flattened()).map(|(a, b)| a.abs_diff(*b)).max();
            prop_assert!(worst <= Some(1), "{worst:?}");
        }
    }
}
