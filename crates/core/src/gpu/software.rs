//! Software consumer of the perspective camera, terrain and building meshes.
//! The only input image is the flat map. Depth and lighting come from geometry.
use super::{
    camera::{Camera, Tilt},
    extrusion_triangles,
};
use crate::{
    Error, FeatureIndex, LayerType, Renderer,
    render::{self, raster::for_each_pixel},
    tile_resolution::FrameTiles,
};

type Point = [f32; 3];
type Pixel = [u8; 4];

impl Renderer {
    /// Install the meter grid shared by software perspective views and WebGPU.
    /// Bounds are [west, south, east, north] in degrees. Rows start at the north.
    /// Pass [0, 0] and no samples to remove the grid.
    pub fn set_terrain(&mut self, bounds: [f64; 4], size: [usize; 2], samples: Vec<f32>) -> Result<(), Error> {
        self.set_gpu_terrain(bounds, size, samples)
    }

    /// Mix the terrain's northwest illumination into the software surface.
    /// Zero keeps the original map colors. One applies the full lighting.
    pub fn set_ground_lighting(&mut self, mix: f64) {
        self.gpu.ground_lighting = if mix.is_finite() { mix.clamp(0., 1.) } else { 0. };
    }

    /// Enable the style's terrain source before polling `needs`. The software
    /// pass starts with a flat map, including after a tilted GPU frame.
    pub fn prepare_perspective(&mut self) {
        self.set_gpu_pitch(0.);
    }

    /// Render a perspective Web Mercator viewport to straight RGBA on the CPU.
    /// For style terrain call `prepare_perspective` before asking for resources.
    /// Pitch is in degrees from vertical. Uses the same grid as `gpu_frame_at_pitch`.
    pub fn render_at_pitch(&mut self, pitch: f64) -> Result<Vec<u8>, Error> {
        self.software_frame(pitch, None).map(|p| p.0)
    }

    /// Like `render_frame_ms`, with a perspective camera and optional terrain.
    pub fn render_at_pitch_ms(
        &mut self,
        pitch: f64,
        oldest: u64,
        now: f64,
        fade: f64,
    ) -> Result<(Vec<u8>, bool), Error> {
        self.software_frame(pitch, Some((oldest, now, fade)))
    }

    fn software_frame(&mut self, pitch: f64, clock: Option<(u64, f64, f64)>) -> Result<(Vec<u8>, bool), Error> {
        if !(0.0..=60.).contains(&pitch)
            || self.tiled()
            || self.transform.identity
            || matches!(self.projection.active(), Some(crate::ActiveProjection::Projected(..)))
            || self.view.margin != 0
        {
            return Err(Error::Unsupported(
                "perspective requires a Mercator viewport without margins and pitch in 0..=60".into(),
            ));
        }
        // Ordinary Mercator views use the same projected geometry, patterned
        // buildings, shadow field and hit tests as set_pitch + render.
        // Only terrain and elevated lines need the software mesh pass.
        if self.active_warp().is_some_and(|w| w.globeness() > 0.) {
            return Err(Error::Unsupported("software perspective requires Mercator".into()));
        }
        if !self.lifts_ground() && !self.style.layers.iter().any(|l| self.line_height(l).is_some()) {
            let previous = self.pitch;
            self.set_pitch(pitch);
            let result = self.software_pixels(clock);
            self.set_pitch(previous);
            return result;
        }
        self.prepare_perspective();
        if self.active_warp().is_some() {
            return Err(Error::Unsupported("software perspective requires Mercator".into()));
        }
        let held = self.gpu.surface.take();
        self.gpu.surface = self.terrain_surface(held);
        // Neither the retained flat frame nor the drape is a valid base for
        // the other. Keep tile and symbol buckets across both kinds of frame.
        self.invalidate_frame();
        self.gpu.ground_pitch = Some(pitch);
        let flat = self.software_pixels(clock);
        self.gpu.ground_pitch = None;
        self.invalidate_frame();
        let (mut bytes, pending) = flat?;
        let mut index = self.take_feature_index();
        let out = self.perspective(pitch, bytes.as_chunks_mut::<4>().0, index.as_deref_mut())?;
        self.feature_index = index;
        Ok((out.into_flattened(), pending))
    }

    fn software_pixels(&mut self, clock: Option<(u64, f64, f64)>) -> Result<(Vec<u8>, bool), Error> {
        match clock {
            Some((oldest, now, fade)) => self.render_frame_ms(oldest, Some(now), fade),
            None => self.render().map(|bytes| (bytes, false)),
        }
    }

    fn perspective(
        &self,
        pitch: f64,
        map: &mut [Pixel],
        mut index: Option<&mut FeatureIndex>,
    ) -> Result<Vec<Pixel>, Error> {
        let [w, h] = self.transform.pixel_size();
        let (grid, far) = self.gpu.ground();
        let camera = Camera::new(&self.transform, pitch, grid.map(|g| g.as_ref()), false)
            .with_far(far.map(|(g, cells)| (g.as_ref(), *cells)));
        let ctx = self.ctx();
        let eval = self.eval_context(self.transform.zoom);
        let light = render::ExtrusionLight::new(self.style.light.as_deref(), &ctx);
        let mut frame = FrameTiles::default();
        let mut buildings = Vec::new();
        let mut elevated = Vec::new();
        let mut mask = Vec::new();
        for layer in &self.style.layers {
            if layer.is_hidden(&eval) {
                continue;
            }
            let height = self.line_height(layer);
            if layer.layer_type() != &LayerType::FillExtrusion && height.is_none() {
                continue;
            }
            let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else { continue };
            let clip = [0, 0, w, h];
            if let Some(mode) = height {
                elevated.push(self.with_tiles(frame.get(self, name, src), &ctx, src, layer, (w, h, clip), |tiles| {
                    super::elevated::lines(layer, mode, &ctx, tiles, &camera, index.as_deref_mut())
                }));
                continue;
            }
            let (scenes, ao, wall) =
                self.with_tiles(frame.get(self, name, src), &ctx, src, layer, (w, h, clip), |tiles| {
                    render::gpu_extrusions(
                        layer,
                        &ctx,
                        tiles,
                        clip,
                        &camera,
                        None,
                        &light,
                        false,
                        None,
                        |_| None,
                        index.as_deref_mut(),
                    )
                })?;
            for render::TileMesh { tilt, mesh, .. } in scenes {
                if !mesh.effects.is_empty() {
                    mask.resize(w * h, 0u8);
                    ground_effects([w, h], &mut mask, &mesh, tilt, &light, ao);
                }
                buildings.push((tilt, mesh, wall));
            }
        }
        let center = [w as f64 * 0.5, h as f64 * 0.5];
        let clear = self
            .style
            .layers
            .first()
            .filter(|l| !l.is_hidden(&eval) && *l.layer_type() == LayerType::Background)
            .and_then(|l| render::background::clear(l, &ctx, w, h))
            .unwrap_or_default();
        // A supplied elevation grid has an opaque base in the WebGPU pass.
        // An explicit style background is drawn on top of an automatic DEM.
        let base = [202, 219, 184, 255];
        if grid.is_some() {
            for px in map.iter_mut() {
                if px[3] < 255 {
                    let a = u16::from(px[3]);
                    for k in 0..3 {
                        px[k] = ((u16::from(px[k]) * a + u16::from(base[k]) * (255 - a) + 127) / 255) as u8;
                    }
                    px[3] = 255;
                }
            }
        }
        for (pixel, shade) in map.iter_mut().zip(mask) {
            if shade > 0 {
                over(pixel, [0, 0, 0, shade]);
            }
        }
        let ground = camera.ground_mesh(true);
        let drape = camera.drape();
        if let Some(idx) = index {
            idx.finish();
            if let (Some(grid), Some(view)) = (grid, camera.grid_view()) {
                idx.grid_terrain(vec![(grid.clone(), view)], Some(drape));
            } else {
                idx.terrain(&ground, Some(drape));
            }
        }
        let clear = if grid.is_some() && self.gpu.host_grid.is_none() { [0; 4] } else { clear };
        let mut output = vec![clear; w * h];
        let mut depth = vec![f32::INFINITY; w * h];
        for tri in ground.as_chunks::<3>().0 {
            let lighting = self.gpu.ground_lighting;
            let weights = tri.map(|v| f64::from(f32::from_bits(v[3])) * (1. - f64::from(f32::from_bits(v[2]))));
            rasterize([w, h], &mut depth, tri.map(point), |i, z, b| {
                let xy = [(i % w) as f64 + 0.5, (i / w) as f64 + 0.5];
                output[i] = drape
                    .map_point(center, xy, z)
                    .map_or(if grid.is_some() { base } else { clear }, |p| sample(map, [w, h], p));
                if lighting > 0. && grid.is_some() {
                    let light = dot(b, weights) / (1. - z).max(1e-9);
                    let scale = 1. + (light - 1.) * lighting;
                    for c in &mut output[i][..3] {
                        *c = (f64::from(*c) * scale).round() as u8;
                    }
                }
            });
        }
        // Blend exactly once against the ground, even if a farther translucent
        // roof was encountered first or two walls meet along the same edge.
        if !buildings.is_empty() || !elevated.is_empty() {
            let mut surface = vec![[0u8; 4]; w * h];
            for rows in elevated {
                for tri in rows.packed().as_chunks::<3>().0 {
                    let rgba = tri[0][3].to_le_bytes();
                    rasterize([w, h], &mut depth, tri.map(point), |i, _, _| surface[i] = rgba);
                }
            }
            for (tilt, mesh, wall) in buildings {
                paint_building([w, h], &mut depth, &mut surface, &mesh, tilt, &light, wall);
            }
            for (dst, src) in output.iter_mut().zip(surface) {
                if src[3] > 0 {
                    over(dst, src);
                }
            }
        }
        Ok(output)
    }
}

fn point(v: [u32; 4]) -> Point {
    [v[0], v[1], v[2]].map(f32::from_bits)
}
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn rasterize([w, h]: [usize; 2], depth: &mut [f32], p: [Point; 3], mut paint: impl FnMut(usize, f64, [f64; 3])) {
    for_each_pixel(w, h, p.map(|[x, y, _]| [x as f64, y as f64]), |x, y, b| {
        let i = y * w + x;
        let z = dot(b, p.map(|v| v[2] as f64));
        if (z as f32) < depth[i] {
            depth[i] = z as f32;
            paint(i, z, b);
        }
    });
}

// The texture is straight RGBA. Interpolate in premultiplied space.
fn sample(map: &[Pixel], [w, h]: [usize; 2], [x, y]: [f64; 2]) -> Pixel {
    let x = (x - 0.5).clamp(0., (w - 1) as f64);
    let y = (y - 0.5).clamp(0., (h - 1) as f64);
    let (u, v) = (x.fract(), y.fract());
    let (x, y) = (x as usize, y as usize);
    let (r, b) = ((x + 1).min(w - 1), (y + 1).min(h - 1));
    let mut out = [0.; 4];
    for (i, f) in
        [(y * w + x, (1. - u) * (1. - v)), (y * w + r, u * (1. - v)), (b * w + x, (1. - u) * v), (b * w + r, u * v)]
    {
        let a = map[i][3] as f64 * f;
        for (c, src) in out[..3].iter_mut().zip(map[i]) {
            *c += a * src as f64;
        }
        out[3] += a;
    }
    let a = out[3];
    if a > 0. {
        for c in &mut out[..3] {
            *c /= a;
        }
    }
    out.map(|v| v.round() as u8)
}

// Premultiplied source over straight destination.
fn over(dst: &mut Pixel, src: Pixel) {
    let b = (1. - src[3] as f64 / 255.) * dst[3] as f64;
    let a = src[3] as f64 + b;
    for i in 0..3 {
        dst[i] = ((src[i] as f64 * 255. + dst[i] as f64 * b) / a).round() as u8;
    }
    dst[3] = a.round() as u8;
}

fn ground_effects(
    [w, h]: [usize; 2],
    mask: &mut [u8],
    mesh: &render::ExtrusionMesh,
    tilt: Tilt,
    light: &render::ExtrusionLight,
    [strength, radius]: [f64; 2],
) {
    let [c, s, dx, dy] = tilt.rotation;
    let xy = |x: f64, y: f64| [x * c - y * s + dx + w as f64 * 0.5, x * s + y * c + dy + h as f64 * 0.5];
    let effects = mesh.effects.packed();
    let (shadows, contacts) = effects.split_at(mesh.effects.len() - 2 * mesh.contacts);
    let [sx, sy] = light.sun();
    for tri in shadows.as_chunks::<3>().0 {
        let alpha = (f32::from_bits(tri[0][3]) as f64 * light.shadow * 255.).round() as u8;
        let p = tri.map(|v| {
            let [x, y, z] = point(v).map(f64::from);
            xy(x + z * sx * tilt.meter, y + z * sy * tilt.meter)
        });
        for_each_pixel(w, h, p, |x, y, _| mask[y * w + x] = mask[y * w + x].max(alpha));
    }
    let r = radius * f64::from(tilt.scale);
    for &[edge, params] in contacts.as_chunks::<2>().0 {
        let [a, b, c, d] = edge.map(|v| f32::from_bits(v) as f64);
        let [x, y] = xy(a, b);
        let [u, v] = xy(c, d);
        let alpha = f32::from_bits(params[3]) as f64 * strength * 255.;
        let (dx, dy) = (u - x, v - y);
        let len = dx * dx + dy * dy;
        if len == 0. || r <= 0. {
            continue;
        }
        for j in (y.min(v) - r) as usize..((y.max(v) + r).ceil() as usize).min(h) {
            for i in (x.min(u) - r) as usize..((x.max(u) + r).ceil() as usize).min(w) {
                let (px, py) = (i as f64 + 0.5 - x, j as f64 + 0.5 - y);
                let t = ((px * dx + py * dy) / len).clamp(0., 1.);
                let a = alpha * (1. - (px - t * dx).hypot(py - t * dy) / r);
                mask[j * w + i] = mask[j * w + i].max(a.round() as u8);
            }
        }
    }
}

fn paint_building(
    [w, h]: [usize; 2],
    depth: &mut [f32],
    surface: &mut [Pixel],
    mesh: &render::ExtrusionMesh,
    tilt: Tilt,
    light: &render::ExtrusionLight,
    [ao, radius, gradient]: [f64; 3],
) {
    let rows = mesh.rows.packed();
    for face in rows.as_chunks::<3>().0 {
        let [a, b, c] = *face;
        let base = a[3].to_le_bytes();
        for tri in extrusion_triangles(face) {
            let rgb: [Pixel; 3] = std::array::from_fn(|i| {
                let (normal, shade, grad) = if c[0] == super::WALL_TAG {
                    let [x, y, z] = point(a).map(f64::from);
                    let [u, v, _] = point(b).map(f64::from);
                    let len = (u - x).hypot(v - y).max(1e-9);
                    let above = (f64::from(point(tri[i])[2]) - z).max(0.);
                    let h = f64::from(f32::from_bits(b[3]));
                    let grad = if gradient > 0. && h > 0. { 0.72 + 0.28 * (above / h).min(1.) } else { 1. };
                    let shade = if radius > 0. { ao * (1. - above / radius).max(0.) } else { 0. };
                    ([(v - y) / len, (x - u) / len, 0.], shade, grad)
                } else {
                    let [lo, hi] = [b[3], c[3]];
                    let xy = match (hi >> 30 != 0, i) {
                        (true, 1) => [lo >> 20, (lo >> 30) | (hi << 2)],
                        (true, 2) => [hi >> 8, hi >> 18],
                        _ => [lo, lo >> 10],
                    };
                    let [x, y] = xy.map(|v| f64::from(v & 1023) / 511. - 1.);
                    ([x, y, (1. - x * x - y * y).max(0.).sqrt()], 0., 1.)
                };
                let rgb = light.surface([0, 1, 2].map(|k| f32::from(base[k]) / 255.), normal, shade, grad);
                let mut rgba = base;
                for k in 0..3 {
                    rgba[k] = (rgb[k] * f32::from(base[3])).round() as u8;
                }
                rgba
            });
            let mut points = [[0.; 3]; 3];
            let mut colors = [[0f64; 4]; 3];
            let mut n = 0;
            tilt.shaded(tri.map(point), |p, weights| {
                points[n] = p;
                colors[n] = std::array::from_fn(|k| dot(weights, rgb.map(|c| c[k] as f64)));
                n += 1;
                if n == 3 {
                    rasterize([w, h], depth, points, |i, _, b| {
                        // The WebGPU surface uses linear screen-space interpolation.
                        surface[i] = std::array::from_fn(|k| dot(b, colors.map(|c| c[k])).round() as u8);
                    });
                    n = 0;
                }
            });
        }
    }
}
