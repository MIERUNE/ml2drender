//! Software consumer of the perspective camera, terrain and building meshes.
//! The only input image is the flat map. Depth and lighting come from geometry.
use super::{
    bent::{Bent, Eye},
    camera::{Camera, Tilt},
    extrusion_triangles,
};
use crate::{
    ActiveProjection, Error, FeatureIndex, LayerType, Renderer, View,
    render::{self, raster::for_each_pixel},
    sprite::StyleImage,
    tile_resolution::FrameTiles,
};

use std::sync::Arc;

type Point = [f32; 3];
type Pixel = [u8; 4];

/// The two passes share placement, including collisions, fading and hit boxes.
pub(crate) struct Labels {
    pub(crate) camera: crate::tile::Transform,
    pub(crate) placed: crate::symbol::fade::Placed,
}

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

    /// Prepare a level software view before polling resources.
    pub fn prepare_perspective(&mut self) {
        self.set_gpu_pitch(0.);
    }

    /// Set the output tilt before polling resources. Only the Mercator mesh
    /// pass for terrain or elevated lines needs a level ground picture.
    pub fn prepare_perspective_at_pitch(&mut self, pitch: f64) -> Result<(), Error> {
        self.prepare_software_camera(pitch).map(|_| ())
    }

    /// Return whether ordinary Mercator can draw directly with the shared camera.
    fn prepare_software_camera(&mut self, pitch: f64) -> Result<bool, Error> {
        let projected = matches!(self.projection.active(), Some(ActiveProjection::Projected(..)))
            || self.active_warp().is_some_and(|w| w.globeness() > 0.);
        let margin = self.active_warp().map_or(self.view.margin != 0, |w| w.margin != 0);
        if !(0.0..=60.).contains(&pitch) || self.tiled() || self.transform.identity || margin {
            return Err(Error::Unsupported(
                "perspective requires a map viewport without margins and pitch in 0..=60".into(),
            ));
        }
        let direct =
            !projected && !self.lifts_ground() && !self.style.layers.iter().any(|l| self.line_height(l).is_some());
        if !direct && self.turns_screen() {
            return Err(Error::Unsupported("roll with terrain, elevated lines or the perspective of a globe".into()));
        }
        self.set_gpu_pitch(if projected || direct { pitch } else { 0. });
        // A preceding WebGPU frame may still have a much larger ground cover.
        self.forget_reach();
        Ok(direct)
    }

    /// Render straight RGBA on the CPU. Call `prepare_perspective_at_pitch`
    /// before asking for resources. Pitch is in degrees from vertical.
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

    fn terrain_labels(&self, pitch: f64, ground: Option<&Arc<Bent>>) -> Option<Box<Labels>> {
        use super::relief::{Flat, Relief};
        if self.style.symbols.is_empty() {
            return None;
        }
        let (view, relief) = match self.projection.active() {
            Some(ActiveProjection::Globe { view, .. }) => (*view, Relief::Globe(Arc::clone(ground?))),
            Some(ActiveProjection::Projected(..)) => return None,
            None => {
                let (near, far) = self.gpu.ground();
                (self.view, Relief::Flat(Flat::new(&self.transform, pitch, near?, far)?.into()))
            }
        };
        let zoom = view.zoom.clamp(crate::tile::MIN_ZOOM, self.max_zoom);
        let warp = crate::reproject::Warp::lifted(&View { zoom, ..view }, pitch, relief);
        let camera = self.transform.reprojected(warp.into());
        Some(Box::new(Labels { camera, placed: Default::default() }))
    }

    fn draw_upright_labels(&self, labels: &Labels, output: &mut [Pixel]) {
        let ctx = self.ctx_for(&labels.camera);
        let [w, h] = labels.camera.pixel_size();
        let mut marks = render::raster::Target::new(w, h);
        let placed = &labels.placed;
        for &(i, group) in &self.style.symbols {
            let Some(&Some(group)) = placed.leaders.get(group) else { continue };
            let layer = &self.style.layers[i];
            if layer.is_hidden(&self.eval_context(self.transform.zoom)) {
                continue;
            }
            crate::symbol::draw::draw_symbol_layer(
                &mut marks,
                layer,
                &ctx,
                0.,
                &placed.layers[group].1,
                &placed.placements[group],
                Some(true),
                #[cfg(feature = "scene-capture")]
                None,
            );
            if let Some(debug) = placed.debug.get(group) {
                crate::symbol::draw::draw_collision_debug(&mut marks, &ctx, debug);
            }
        }
        blend_surface(output, &marks.px);
    }

    fn software_frame(&mut self, pitch: f64, clock: Option<(u64, f64, f64)>) -> Result<(Vec<u8>, bool), Error> {
        let previous = self.pitch;
        // Keep ordinary Mercator on the shared patterned building and shadow path.
        if self.prepare_software_camera(pitch)? {
            let result = self.software_pixels(clock);
            self.set_pitch(previous);
            return result;
        }
        let globe = self.active_warp().is_some_and(|w| w.globeness() > 0.);
        if globe {
            self.settle_gpu_ground();
        }
        let held = self.gpu.surface.take();
        self.gpu.surface = self.terrain_surface(held, self.gpu.host_grid.as_ref());
        let eval = self.eval_context(self.transform.zoom);
        let mut raised = false;
        for layer in &self.style.layers {
            if layer.is_hidden(&eval) {
                continue;
            }
            raised |= self.line_height(layer).is_some();
            raised |= *layer.layer_type() == LayerType::FillExtrusion;
        }
        if globe && self.gpu.host_grid.is_some() && self.gpu.surface.is_none() {
            return Err(Error::Unsupported("globe grid exceeds terrain coverage".into()));
        }
        if self.active_warp().is_some() && !raised && self.gpu.ground().0.is_none() {
            return self.software_pixels(clock);
        }
        let [width, height] = self.active_warp().map_or_else(|| self.transform.pixel_size(), |warp| warp.size);
        // Bound additional full-frame buffers before drawing the texture.
        // Color and depth take eight bytes per pixel, plus a possible mask
        // and translucent surface for raised geometry.
        let bytes = if raised && !globe { 13 } else { 8 };
        if width.saturating_mul(height) > (32 << 20) / bytes {
            return Err(Error::Unsupported("software perspective scratch buffers exceed 32 MiB".into()));
        }
        // Neither the retained flat frame nor the drape is a valid base for
        // the other. Keep tile and symbol buckets across both kinds of frame.
        self.invalidate_frame();
        let ground = if let Some(ActiveProjection::Globe { view, warp }) = self.projection.active() {
            let zoom = view.zoom.clamp(crate::tile::MIN_ZOOM, self.max_zoom);
            let eye = Eye::new(&View { zoom, ..*view }, warp);
            let (near, far) = self.gpu.ground();
            near.and_then(|grid| Bent::with_picture(eye, grid, far, true)).map(Arc::new)
        } else {
            None
        };
        self.gpu.software_labels = self.terrain_labels(pitch, ground.as_ref());
        self.gpu.ground_pitch = Some(pitch);
        let flat = self.software_pixels(clock);
        self.gpu.ground_pitch = None;
        let labels = self.gpu.software_labels.take();
        self.invalidate_frame();
        let (mut bytes, pending) = flat?;
        let mut index = self.take_feature_index();
        let map = bytes.as_chunks_mut::<4>().0;
        if map.len() != width * height {
            return Err(Error::Unsupported("software map size differs from the viewport".into()));
        }
        let mut out = if let Some(ActiveProjection::Globe { view, warp }) = self.projection.active() {
            let zoom = view.zoom.clamp(crate::tile::MIN_ZOOM, self.max_zoom);
            let view = View { zoom, ..*view };
            let (near, far) = self.gpu.ground();
            let mut pixels = map.to_vec();
            let mut depth = vec![f32::INFINITY; map.len()];
            let mut globe = render::globe::GlobeCamera::new(&view, warp);
            if let Some(ground) = &ground {
                globe.aim(ground.focus());
            }
            let camera = Camera::new(&globe.flat, pitch, near.map(Arc::as_ref), false)
                .with_far(far.map(|(grid, cells)| (grid.as_ref(), *cells)));
            if let Some(ground) = ground {
                globe_terrain(&ground, [width, height], map, self.gpu.ground_lighting, &mut pixels, &mut depth);
                if let Some(idx) = index.as_deref_mut() {
                    idx.bent_terrain(ground, camera.drape());
                }
            }
            if raised {
                // The ground picture is no longer sampled. Reuse it for the nearest
                // translucent face, including when a roof and wall overlap.
                map.fill([0; 4]);
                let eval = self.eval_context(self.transform.zoom);
                let mut ctx = self.ctx_for(&globe.flat);
                ctx.globe = Some(&globe);
                let mut raster = GlobeRaster {
                    size: [width, height],
                    depth: &mut depth,
                    surface: map,
                    pick_rows: (8 << 20) / size_of::<[u32; 4]>(),
                    light: render::ExtrusionLight::new(self.style.light.as_deref(), &ctx),
                };
                let clip = [0, 0, width, height];
                let mut frame = FrameTiles::default();
                let mut line_rows = super::elevated::GLOBE_ROWS;
                for layer in &self.style.layers {
                    let mode = self.line_height(layer);
                    if (*layer.layer_type() != LayerType::FillExtrusion && mode.is_none()) || layer.is_hidden(&eval) {
                        continue;
                    }
                    let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else {
                        continue;
                    };
                    let resolved = frame.get(self, name, src);
                    self.with_tiles(resolved, &ctx, src, layer, (width, height, clip), |tiles| {
                        let tiles = globe.shown_once(&resolved.tiles, tiles);
                        if let Some(mode) = mode {
                            let rows = super::elevated::lines(
                                layer,
                                mode,
                                &ctx,
                                &tiles,
                                &camera,
                                index.as_deref_mut(),
                                &mut line_rows,
                            )?;
                            paint_lines(raster.size, raster.depth, raster.surface, &rows);
                            return Ok(());
                        }
                        render::globe_extrusions(
                            layer,
                            &ctx,
                            &tiles,
                            clip,
                            &camera,
                            None,
                            index.as_deref_mut(),
                            Some(&mut raster),
                        )
                        .map(|_| ())
                    })?;
                }
                blend_surface(&mut pixels, map);
            }
            if let Some(idx) = index.as_deref_mut() {
                idx.finish();
            }
            pixels
        } else {
            self.perspective(pitch, map, index.as_deref_mut())?
        };
        // Release the ground texture and depth before allocating the label surface.
        drop(bytes);
        if let Some(labels) = labels {
            self.draw_upright_labels(&labels, &mut out);
        }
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
        let projected = self.active_warp().map(|w| self.transform.reprojected(w.clone()));
        let t = projected.as_ref().unwrap_or(&self.transform);
        let [w, h] = t.pixel_size();
        let (grid, far) = self.gpu.ground();
        let camera =
            Camera::new(t, pitch, grid.map(|g| g.as_ref()), false).with_far(far.map(|(g, cells)| (g.as_ref(), *cells)));
        if camera.meter() == 0. {
            return Err(Error::Unsupported("3D geometry without a valid projected center".into()));
        }
        let ctx = self.ctx_for(t);
        let eval = self.eval_context(self.transform.zoom);
        let light = render::ExtrusionLight::new(self.style.light.as_deref(), &ctx);
        let mut frame = FrameTiles::default();
        let mut buildings = Vec::new();
        let mut elevated = Vec::new();
        let mut line_rows = super::elevated::GLOBE_ROWS;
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
                elevated.push(self.with_tiles(
                    frame.get(self, name, src),
                    &ctx,
                    src,
                    layer,
                    (w, h, clip),
                    |tiles| {
                        super::elevated::lines(layer, mode, &ctx, tiles, &camera, index.as_deref_mut(), &mut line_rows)
                    },
                )?);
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
        // The map already has the correct perspective without a grid.
        let direct = projected.is_some() && grid.is_none();
        let drape = camera.drape();
        let mut triangles = Vec::new();
        let mut picks = None;
        if let Some(idx) = index {
            idx.finish();
            if let (Some(grid), Some(view)) = (grid, camera.grid_view()) {
                idx.grid_terrain(vec![(grid.clone(), view)], Some(drape));
            } else if !direct {
                picks = Some(idx);
            }
        }
        let clear = if grid.is_some() && self.gpu.host_grid.is_none() { [0; 4] } else { clear };
        let mut output = if direct { map.to_vec() } else { vec![clear; w * h] };
        let mut depth = vec![f32::INFINITY; w * h];
        let mut tri = [[0; 4]; 3];
        let mut n = 0;
        const MAX_PICK_TRIANGLES: usize = 1 << 18;
        let mut overflow = false;
        camera.ground_vertices(!direct, |vertex| {
            tri[n] = vertex;
            n += 1;
            if n < 3 {
                return;
            }
            n = 0;
            if picks.is_some() {
                if triangles.len() == MAX_PICK_TRIANGLES {
                    overflow = true;
                    return;
                }
                triangles.push(tri.map(point));
            }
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
        });
        if overflow {
            return Err(Error::Unsupported("software terrain query mesh exceeds 9 MiB".into()));
        }
        if let Some(idx) = picks {
            idx.projected_terrain(triangles, Some(drape));
        }
        // Blend exactly once against the ground, even if a farther translucent
        // roof was encountered first or two walls meet along the same edge.
        if !buildings.is_empty() || !elevated.is_empty() {
            let mut surface = vec![[0u8; 4]; w * h];
            for rows in elevated {
                paint_lines([w, h], &mut depth, &mut surface, &rows);
            }
            for (tilt, mesh, wall) in buildings {
                if camera.screen_space() {
                    for tri in mesh.rows.packed().as_chunks::<3>().0 {
                        let colors = tri.map(|row| row[3].to_le_bytes());
                        rasterize([w, h], &mut depth, tri.map(point), |i, _, b| {
                            surface[i] = std::array::from_fn(|k| dot(b, colors.map(|c| f64::from(c[k]))).round() as u8);
                        });
                    }
                } else {
                    paint_building([w, h], &mut depth, &mut surface, &mesh, tilt, &light, wall);
                }
            }
            blend_surface(&mut output, &surface);
        }
        Ok(output)
    }
}

fn paint_lines(size: [usize; 2], depth: &mut [f32], surface: &mut [Pixel], rows: &super::Surface) {
    for tri in rows.packed().as_chunks::<3>().0 {
        let rgba = tri[0][3].to_le_bytes();
        rasterize(size, depth, tri.map(point), |i, _, _| surface[i] = rgba);
    }
}

fn blend_surface(output: &mut [Pixel], surface: &[Pixel]) {
    for (dst, &src) in output.iter_mut().zip(surface) {
        if src[3] > 0 {
            over(dst, src);
        }
    }
}

/// The software globe consumes faces immediately, without a WebGPU vertex buffer.
pub(crate) struct GlobeRaster<'a> {
    size: [usize; 2],
    depth: &'a mut [f32],
    surface: &'a mut [Pixel],
    pub(crate) light: render::ExtrusionLight,
    pick_rows: usize,
}

impl GlobeRaster<'_> {
    /// Charge allocated capacity across all tiles and layers. Only picking
    /// keeps any vertices past the end of a triangle.
    pub(crate) fn reserve_triangle(&mut self, picks: &mut Vec<[u32; 4]>) -> bool {
        if picks.len() + 3 <= picks.capacity() {
            return true;
        }
        let extra = picks.capacity().max(12).min(self.pick_rows);
        if extra < 3 {
            return false;
        }
        picks.reserve_exact(extra);
        self.pick_rows -= extra;
        true
    }

    /// `skin` is the image of a pattern, and where the corners are in its repeats.
    pub(crate) fn paint(
        &mut self,
        points: [Point; 3],
        weights: [[f64; 3]; 3],
        vertices: [[u32; 6]; 3],
        sun: [[f64; 3]; 3],
        skin: Option<(&StyleImage, [[f64; 2]; 3])>,
    ) {
        let [r, g, b, a] = vertices[0][3].to_le_bytes();
        let rgb = [r, g, b].map(|v| f32::from(v) / f32::from(a.max(1)));
        let normals = vertices.map(|v| v[4].to_le_bytes().map(|n| f64::from(n as i8) / 127.));
        let shade = vertices.map(|v| v[5].to_le_bytes().map(|s| f64::from(s) / 255.));
        rasterize(self.size, self.depth, points, |i, _, b| {
            let w: [f64; 3] = std::array::from_fn(|k| dot(b, weights.map(|v| v[k])));
            let sum = w.iter().sum::<f64>();
            let w = w.map(|v| v / sum);
            // Normalize after interpolation, especially on curved roofs.
            let n = std::array::from_fn(|k| dot(w, normals.map(|v| v[k])));
            let length = dot(n, n).sqrt().max(1e-12);
            let light = self.light.with_direction(std::array::from_fn(|k| dot(w, sun.map(|v| v[k]))));
            let [grad, ao] = [0, 1].map(|k| dot(w, shade.map(|v| v[k])));
            let n = n.map(|v| v / length);
            if let Some((image, places)) = skin {
                let at = [0, 1].map(|k| dot(w, places.map(|v| v[k])) as f32);
                let [r, g, b, alpha] = render::pattern::sample_fill(image, at).map(|v| v * f32::from(a));
                let [red, green, blue] = light.pattern(n, ao, grad);
                self.surface[i] = [r * red, g * green, b * blue, alpha].map(|v| v.round() as u8);
                return;
            }
            let [r, g, b] = light.surface(rgb, n, ao, grad).map(|v| (v * f32::from(a)).round() as u8);
            self.surface[i] = [r, g, b, a];
        });
    }
}

#[test]
fn software_globe_pick_budget_is_shared_across_tiles() {
    let renderer = Renderer::new(r#"{"version":8,"sources":{},"layers":[]}"#, View::tile(0, 0, 0, 256)).unwrap();
    let mut raster = GlobeRaster {
        size: [0, 0],
        surface: &mut [],
        depth: &mut [],
        light: render::ExtrusionLight::new(None, &renderer.ctx_for(&renderer.transform)),
        pick_rows: 27,
    };
    let mut first = Vec::new();
    for _ in 0..5 {
        assert!(raster.reserve_triangle(&mut first));
        first.extend([[0; 4]; 3]);
    }
    let mut second = Vec::new();
    assert!(raster.reserve_triangle(&mut second));
    second.extend([[0; 4]; 3]);
    assert!(!raster.reserve_triangle(&mut second));
    assert_eq!(first.capacity() + second.capacity(), 27);
    // The first tile can still use its spare capacity.
    assert!(raster.reserve_triangle(&mut first));
}

/// Keep the original sky and horizon wherever the grid does not reach.
fn globe_terrain(
    ground: &Bent,
    [w, h]: [usize; 2],
    map: &[Pixel],
    lighting: f64,
    output: &mut [Pixel],
    depth: &mut [f32],
) {
    let mut points = [[0.; 3]; 3];
    let mut varying = [[0.; 5]; 3];
    let mut n = 0;
    ground.triangles(|p, v| {
        points[n] = p;
        varying[n] = v;
        n += 1;
        if n == 3 {
            rasterize_with_discard([w, h], depth, points, |i, _, b| {
                let at = |k: usize| dot(b, varying.map(|v| v[k]));
                let q = at(2);
                if q <= 0. {
                    return false;
                }
                let xy = [w as f64 * 0.5 + at(0) / q, h as f64 * 0.5 + at(1) / q];
                if !(0. ..w as f64).contains(&xy[0]) || !(0. ..h as f64).contains(&xy[1]) {
                    return false;
                }
                output[i] = sample(map, [w, h], xy);
                if lighting > 0. {
                    let scale = 1. + (at(3) / at(4) - 1.) * lighting;
                    for c in &mut output[i][..3] {
                        *c = (f64::from(*c) * scale).round() as u8;
                    }
                }
                true
            });
            n = 0;
        }
    });
}

#[test]
fn globe_terrain_leaves_depth_untouched_without_a_picture_sample() {
    use super::camera::HeightField;
    let view = View { zoom: 11., tiled: false, ..View::tile(0, 0, 0, 128) };
    let (warp, _) = crate::reproject::Warp::new_tilted_globe(&view, 1., 45.);
    let hill = HeightField::new([-0.1, -0.1, 0.1, 0.1], [2, 3], vec![0., 0., 1500., 1500., 0., 0.]).unwrap();
    let bent = Bent::with_picture(Eye::new(&view, &warp), &Arc::new(hill), None, true).unwrap();
    let map = vec![[255; 4]; 128 * 128];
    let mut output = vec![[0; 4]; map.len()];
    let mut depth = vec![f32::INFINITY; map.len()];
    globe_terrain(&bent, [128, 128], &map, 0., &mut output, &mut depth);
    assert!(output.contains(&[255; 4]));
    assert!(output.contains(&[0; 4]));
    // The source is opaque, so exactly the pixels with a sample must have depth.
    assert!(depth.iter().zip(&output).all(|(z, rgba)| z.is_finite() == (rgba[3] != 0)));
}

fn point(v: [u32; 4]) -> Point {
    [v[0], v[1], v[2]].map(f32::from_bits)
}
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn rasterize(size: [usize; 2], depth: &mut [f32], p: [Point; 3], mut paint: impl FnMut(usize, f64, [f64; 3])) {
    rasterize_with_discard(size, depth, p, |i, z, b| {
        paint(i, z, b);
        true
    });
}

// A discarded sample must leave both the color and the previous depth intact.
fn rasterize_with_discard(
    [w, h]: [usize; 2],
    depth: &mut [f32],
    p: [Point; 3],
    mut paint: impl FnMut(usize, f64, [f64; 3]) -> bool,
) {
    for_each_pixel(w, h, p.map(|[x, y, _]| [x as f64, y as f64]), |x, y, b| {
        let i = y * w + x;
        let z = dot(b, p.map(|v| v[2] as f64));
        if (z as f32) < depth[i] && paint(i, z, b) {
            depth[i] = z as f32;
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
