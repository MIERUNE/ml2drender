//! Software consumer of the perspective camera, terrain and building meshes.
//! The only input image is the flat map. Depth and lighting come from geometry.
use super::terrain::Draped;
use super::{
    bent::{Bent, Eye},
    camera::{Camera, Drape, TileCamera, project},
    extrusion_triangles,
    relief::{Flat, Relief},
};
use crate::{
    ActiveProjection, Error, FeatureIndex, LayerType, Renderer, View,
    layer_draw::{FullDraw, LayerPass},
    query::Plane,
    render::{self, raster::for_each_run_in},
    reproject::Warp,
    sprite::StyleImage,
    style::Layer,
    tile::Transform,
    tile_resolution::FrameTiles,
};

use std::{ops::Range, rc::Rc, sync::Arc};

mod bands;
mod ground;
use ground::Ground;
pub(super) use ground::{Places, Row};

type Point = [f32; 3];
type Pixel = [u8; 4];

/// The rows of a picture that a buffer holds.
#[derive(Clone, Copy, Debug)]
pub(super) struct Strip {
    w: usize,
    top: usize,
    bottom: usize,
}

impl Strip {
    pub(super) fn whole([w, h]: [usize; 2]) -> Self {
        Self { w, top: 0, bottom: h }
    }
    fn len(self) -> usize {
        self.w * (self.bottom - self.top)
    }
    fn clip(self) -> [usize; 4] {
        [0, self.top, self.w, self.bottom]
    }
    /// Where the pixels of a row begin in the buffer.
    #[inline]
    fn start(self, y: usize) -> usize {
        (y - self.top) * self.w
    }
}

/// How to hand over a picture.
enum Frame<'a> {
    /// At once, with the oldest ticket, the time and the length of fades.
    Whole(Option<(u64, f64, f64)>),
    Bands {
        rows: usize,
        sink: &'a mut dyn FnMut(&[Pixel]),
    },
}

/// The ground below a supplied grid, or where the picture of the map does not reach.
const BASE: Pixel = [202, 219, 184, 255];

/// The rows that each of many shapes covers, in two bytes, so that a band can leave out the others.
#[derive(Default)]
struct Spans {
    unit: f64,
    /// Empty if nobody has looked.
    of: Vec<[u8; 2]>,
}

impl Spans {
    /// For a picture of `h` rows.
    fn new(shapes: usize, h: usize) -> Self {
        Self { unit: h.div_ceil(256).max(1) as f64, of: vec![[255, 0]; shapes] }
    }

    fn add(&mut self, shape: usize, y: f64) {
        let [lo, hi] = &mut self.of[shape];
        // Both saturate, which only widens the span.
        *lo = (*lo).min(((y - 1.) / self.unit) as u8);
        *hi = (*hi).max(((y + 1.) / self.unit) as u8);
    }

    #[inline]
    fn misses(&self, shape: usize, strip: Strip) -> bool {
        self.of.get(shape).is_some_and(|&[lo, hi]| {
            lo > hi
                || (hi < 255 && (f64::from(hi) + 1.) * self.unit <= strip.top as f64)
                || f64::from(lo) * self.unit >= strip.bottom as f64
        })
    }
}

struct Building {
    /// The rows of the faces, and those of the shapes that shade the ground.
    spans: [Spans; 2],
    tilt: TileCamera,
    /// Whether the mesh is in pixels of the screen.
    pixels: bool,
    mesh: Rc<render::ExtrusionMesh>,
    ao: [f64; 2],
    wall: [f64; 3],
    skin: Option<(render::pattern::TilePattern, f64)>,
}

struct Scene<'a> {
    size: [usize; 2],
    /// The size of the picture of the map.
    picture: [usize; 2],
    camera: Camera<'a>,
    drape: Drape,
    /// That of a picture that is already tilted.
    plane: Option<Plane>,
    light: render::ExtrusionLight,
    buildings: Vec<Building>,
    elevated: Vec<super::Surface>,
    images: Vec<Rc<StyleImage>>,
    grid: bool,
    /// Whether the picture of the map is the ground.
    direct: bool,
    clear: Pixel,
    lighting: f64,
}

impl Scene<'_> {
    /// Find the rows of each part of the buildings, for bands that draw only some.
    fn measure(&mut self) {
        let screen = self.camera.screen_space();
        for b in &mut self.buildings {
            let rows = b.mesh.rows.packed();
            let mut spans = Spans::new(if screen { 0 } else { rows.len() / 3 }, self.size[1]);
            if !screen {
                for (shape, face) in rows.as_chunks::<3>().0.iter().enumerate() {
                    for tri in extrusion_triangles(face) {
                        b.tilt.shaded(tri.map(point), |[_, y, _], _| spans.add(shape, f64::from(y)));
                    }
                }
            }
            b.spans[0] = spans;
            let effects = &b.mesh.effects;
            if !effects.is_empty() {
                let shapes = (effects.len() - 2 * b.mesh.contacts) / 3 + b.mesh.contacts;
                let mut spans = Spans::new(shapes, self.picture[1]);
                let none = Strip { w: self.picture[0], top: 0, bottom: 0 };
                ground_effects(self.picture, none, [&mut [], &mut []], b, &self.light, self.plane, Some(&mut spans));
                b.spans[1] = spans;
            }
        }
    }
}

struct GlobeScene {
    globe: render::globe::GlobeCamera,
    ground: Option<Arc<Bent>>,
}

impl GlobeScene {
    fn camera<'a>(&'a self, renderer: &'a Renderer, pitch: f64) -> Camera<'a> {
        let (near, far) = renderer.gpu.ground();
        Camera::new(&self.globe.flat, pitch, near.map(Arc::as_ref), false)
            .with_far(far.map(|(grid, cells)| (grid.as_ref(), *cells)))
    }

    /// Show the rows of a strip, and lay the picture on the ground. What the view has of the picture stays where the
    /// grid does not reach.
    fn lay(&self, strip: Strip, map: Map, renderer: &Renderer) -> (Vec<Pixel>, Vec<f32>) {
        let [left, top, ..] = renderer.gpu.larger.map(|n| n as usize);
        let rows = (strip.top..strip.bottom).map(|y| &map.row(y + top)[left..][..strip.w]);
        let mut pixels = Vec::with_capacity(strip.len());
        rows.for_each(|row| pixels.extend_from_slice(row));
        let mut depth = vec![f32::INFINITY; strip.len()];
        if let Some(ground) = &self.ground {
            globe_terrain(ground, strip, map, renderer.gpu.ground_lighting, &mut pixels, &mut depth);
        }
        (pixels, depth)
    }
}

fn each_triangle(camera: &Camera, mut f: impl FnMut([[u32; 4]; 3])) {
    let mut tri = [[0; 4]; 3];
    let mut n = 0;
    camera.ground_vertices(true, |vertex| {
        tri[n] = vertex;
        n += 1;
        if n == 3 {
            n = 0;
            f(tri);
        }
    });
}

/// Some rows of the picture of the map.
#[derive(Clone, Copy)]
struct Map<'a> {
    pixels: &'a [Pixel],
    /// The first row in `pixels`.
    top: usize,
    /// Of the whole picture.
    size: [usize; 2],
}

impl Map<'_> {
    #[inline]
    fn row(&self, y: usize) -> &[Pixel] {
        &self.pixels[(y - self.top) * self.size[0]..][..self.size[0]]
    }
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
        let direct = !projected && !self.lifts_ground() && !self.needs_software_surface(false);
        if !direct && self.turns_screen() {
            return Err(Error::Unsupported("roll with terrain, elevated lines or the perspective of a globe".into()));
        }
        // Otherwise the flat map is drawn in perspective too, and laid on the ground or under what stands above it.
        self.gpu.drapes = !direct;
        self.tilt(pitch);
        // A preceding WebGPU frame may still have a much larger ground cover.
        self.forget_reach();
        Ok(direct)
    }

    /// Render straight RGBA on the CPU. Call `prepare_perspective_at_pitch`
    /// before asking for resources. Pitch is in degrees from vertical.
    pub fn render_at_pitch(&mut self, pitch: f64) -> Result<Vec<u8>, Error> {
        self.software_frame(pitch, Frame::Whole(None)).map(|p| p.0)
    }

    /// Like `render_frame_ms`, with a perspective camera and optional terrain.
    pub fn render_at_pitch_ms(
        &mut self,
        pitch: f64,
        oldest: u64,
        now: f64,
        fade: f64,
    ) -> Result<(Vec<u8>, bool), Error> {
        self.software_frame(pitch, Frame::Whole(Some((oldest, now, fade))))
    }

    fn software_frame(&mut self, pitch: f64, frame: Frame) -> Result<(Vec<u8>, bool), Error> {
        // Every view that a test draws shows the same in bands.
        #[cfg(test)]
        let banded = matches!(frame, Frame::Whole(None)).then(|| self.in_bands(pitch));
        let result = self.software_steps(pitch, frame);
        #[cfg(test)]
        if let Some(banded) = banded {
            bands::compare(&banded, &result);
        }
        result
    }

    fn software_steps(&mut self, pitch: f64, frame: Frame) -> Result<(Vec<u8>, bool), Error> {
        let before = (self.pitch, self.gpu.drapes);
        let result = self.software_camera_frame(pitch, frame, before == (pitch, true));
        if self.gpu.drapes && before != (pitch, true) {
            self.gpu.drapes = before.1;
            self.tilt(before.0);
        }
        self.gpu.software_lift = None;
        self.gpu.placed.take();
        result
    }

    /// `prepared` is whether the host had the chance to fetch what this camera needs.
    fn software_camera_frame(&mut self, pitch: f64, frame: Frame, prepared: bool) -> Result<(Vec<u8>, bool), Error> {
        let previous = self.pitch;
        // Keep ordinary Mercator on the shared patterned building and shadow path.
        if self.prepare_software_camera(pitch)? {
            let result = self.software_pixels(frame);
            self.set_pitch(previous);
            return result;
        }
        let globe = self.active_warp().is_some_and(|w| w.globeness() > 0.);
        if self.active_warp().is_some() {
            self.settle_gpu_ground();
            if !prepared && self.gpu.larger != [0.; 4] && !self.frame_needs().is_empty() {
                // Draw the map as far as its tiles have been asked for.
                self.forget_larger_picture();
            }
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
        let draped = self.gpu.draped.clone();
        if self.active_warp().is_some() && !raised && self.gpu.ground().0.is_none() {
            return self.software_pixels(frame);
        }
        let picture = self.active_warp().map_or_else(|| self.transform.pixel_size(), |warp| warp.size);
        let [left, top, right, bottom] = self.gpu.larger.map(|n| n as usize);
        let [width, height] = [picture[0] - left - right, picture[1] - top - bottom];
        // Bound additional full-frame buffers before drawing the texture.
        // Color and depth take eight bytes per pixel, plus a possible mask
        // and translucent surface for raised geometry.
        let bytes = if raised && !globe { 13 } else { 8 };
        // Marks on a projected map need its depth too.
        let projected_marks = self.gpu.ground().0.is_some()
            && matches!(self.projection.active(), Some(ActiveProjection::Projected(..)))
            && {
                let mut ctx = self.ctx();
                ctx.pitch = pitch;
                self.has_terrain_marks(&ctx)
            };
        let depth_bytes = if projected_marks { super::relief::projected_depth_bytes([width, height]) } else { 0 };
        if matches!(frame, Frame::Whole(_)) && width.saturating_mul(height) > ((32 << 20) - depth_bytes) / bytes {
            return Err(Error::Unsupported("software perspective scratch buffers exceed 32 MiB".into()));
        }
        let globe_ground = self.software_globe_ground();
        let lift = if projected_marks {
            self.projected_lift(pitch)
        } else {
            self.software_lift(pitch, draped.as_ref(), globe_ground.as_ref())
        };
        self.gpu.lifted.clone_from(&lift);
        // Neither the retained flat frame nor the drape is a valid base for
        // the other. Keep tile and symbol buckets across both kinds of frame.
        self.invalidate_frame();
        self.gpu.ground_pitch = Some(pitch);
        self.gpu.software_lift = lift;
        if let Frame::Bands { rows, sink } = frame {
            let drawn = self.perspective_bands(pitch, draped.as_ref(), globe_ground, raised, rows, sink);
            self.gpu.ground_pitch = None;
            self.invalidate_frame();
            return drawn.map(|()| Default::default());
        }
        let flat = self.software_pixels(frame);
        self.gpu.ground_pitch = None;
        self.invalidate_frame();
        let (mut bytes, pending) = flat?;
        let mut index = self.take_feature_index();
        let map = bytes.as_chunks_mut::<4>().0;
        if map.len() != picture[0] * picture[1] {
            return Err(Error::Unsupported("software map size differs from the viewport".into()));
        }
        let size = [width, height];
        let strip = Strip::whole(size);
        let out = if let Some(globe) = self.globe_scene(pitch, draped.as_ref(), globe_ground) {
            let camera = globe.camera(self, pitch);
            let (mut pixels, mut depth) = globe.lay(strip, Map { pixels: map, top: 0, size: picture }, self);
            if let (Some(ground), Some(idx)) = (&globe.ground, index.as_deref_mut()) {
                idx.bent_terrain(Arc::clone(ground), camera.drape());
            }
            let [below, above] = self.standing_layers();
            self.draw_standing(below, size, strip, &mut pixels, index.as_deref_mut());
            if raised {
                // The ground picture is no longer sampled. Reuse it for the nearest
                // translucent face, including when a roof and wall overlap.
                let map = &mut map[..width * height];
                map.fill([0; 4]);
                self.raise_globe(&globe, &camera, size, strip, &mut depth, map, index.as_deref_mut())?;
                blend_surface(&mut pixels, map);
            }
            self.draw_standing(above, size, strip, &mut pixels, index.as_deref_mut());
            if let Some(idx) = index.as_deref_mut() {
                idx.finish();
                self.sort_hits(idx);
                idx.show([width, height], &[picture]);
            }
            pixels
        } else {
            let t = self.scene_transform(draped.as_ref());
            let t = t.as_ref().unwrap_or(&self.transform);
            let scene = self.scene(pitch, t, draped.as_ref(), index.as_deref_mut())?;
            let picture = Strip::whole(scene.picture);
            self.shade_map(&scene, picture, map);
            let map = Map { pixels: map, top: 0, size: scene.picture };
            let out = self.perspective(&scene, Strip::whole(scene.size), map, index.as_deref_mut());
            if let Some(idx) = index.as_deref_mut() {
                idx.finish();
                self.sort_hits(idx);
                idx.show(scene.size, &[scene.picture, t.pixel_size()]);
            }
            out
        };
        self.feature_index = index;
        Ok((out.into_flattened(), pending))
    }

    fn software_pixels(&mut self, frame: Frame) -> Result<(Vec<u8>, bool), Error> {
        match frame {
            Frame::Whole(Some((oldest, now, fade))) => self.render_frame_ms(oldest, Some(now), fade),
            Frame::Whole(None) => self.render().map(|bytes| (bytes, false)),
            Frame::Bands { rows, sink } => {
                let mut pass = |px: &[Pixel]| {
                    sink(px);
                    true
                };
                if !self.render_bands(self.clock, rows, &mut pass)? {
                    sink(self.render()?.as_chunks().0);
                }
                Ok(Default::default())
            }
        }
    }

    /// A globe with its own perspective. `None` for a flat map.
    fn globe_scene(&self, pitch: f64, draped: Option<&Draped>, ground: Option<Arc<Bent>>) -> Option<GlobeScene> {
        let (Some(ActiveProjection::Globe { view, warp }), None) = (self.projection.active(), draped) else {
            return None;
        };
        let _ = pitch;
        let zoom = view.zoom.clamp(crate::tile::MIN_ZOOM, self.max_zoom);
        let mut globe = render::globe::GlobeCamera::new(&View { zoom, ..*view }, warp);
        if let Some(ground) = &ground {
            globe.aim(ground.focus());
        }
        Some(GlobeScene { globe, ground })
    }

    /// Draw the buildings and elevated lines of a globe on `surface`.
    #[expect(clippy::too_many_arguments)]
    fn raise_globe(
        &self,
        scene: &GlobeScene,
        camera: &Camera,
        [width, height]: [usize; 2],
        strip: Strip,
        depth: &mut [f32],
        surface: &mut [Pixel],
        mut index: Option<&mut FeatureIndex>,
    ) -> Result<(), Error> {
        let globe = &scene.globe;
        let eval = self.eval_context(self.transform.zoom);
        let mut ctx = self.ctx_for(&globe.flat);
        ctx.globe = Some(globe);
        let light = render::ExtrusionLight::new(self.style.light.as_deref(), &ctx);
        let mut raster = GlobeRaster {
            strip,
            depth,
            surface,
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
                    let index = index.as_deref_mut();
                    let rows = super::elevated::lines(layer, mode, &ctx, &tiles, camera, index, &mut line_rows)?;
                    paint_lines(raster.strip, raster.depth, raster.surface, &rows);
                    return Ok(());
                }
                let index = index.as_deref_mut();
                render::globe_extrusions(layer, &ctx, &tiles, clip, camera, &light, None, index, Some(&mut raster))
                    .map(|_| ())
            })?;
        }
        Ok(())
    }

    /// The transform of a flat map, unless it is that of the renderer.
    fn scene_transform(&self, draped: Option<&Draped>) -> Option<Transform> {
        let projected =
            || self.projected_view().or(self.active_warp()).map(|w| self.transform.reprojected(Rc::clone(w)));
        draped.map(|d| d.flat.clone()).or_else(projected)
    }

    /// The ground of a flat map and what stands on it. `t` is from `scene_transform`.
    fn scene<'a>(
        &'a self,
        pitch: f64,
        t: &'a Transform,
        draped: Option<&Draped>,
        mut index: Option<&mut FeatureIndex>,
    ) -> Result<Scene<'a>, Error> {
        let [w, h] = t.viewport_size.map(|css| (css * t.pixel_ratio).round() as usize);
        let picture = self.active_warp().map_or([w, h], |warp| warp.size);
        let (grid, far) = self.gpu.ground();
        let camera =
            Camera::new(t, pitch, grid.map(|g| g.as_ref()), false).with_far(far.map(|(g, cells)| (g.as_ref(), *cells)));
        if camera.meter() == 0. {
            return Err(Error::Unsupported("3D geometry without a valid projected center".into()));
        }
        let more = draped.map(|d| d.more).or_else(|| self.projected_view().map(|_| self.gpu.larger));
        let drape = more.map_or(camera.drape(), |more| camera.drape().of_tilted(more));
        let plane = draped.map(|d| {
            let [sin, cos, focal, _] = drape.parameters;
            let center = [w as f64 * 0.5 + d.more[0], h as f64 * 0.5 + d.more[1]];
            Plane { center, focal, pitch: [sin, cos], roll: [0., 1.] }
        });
        let ctx = self.ctx_for(t);
        let eval = self.eval_context(self.transform.zoom);
        let light = render::ExtrusionLight::new(self.style.light.as_deref(), &ctx);
        let mut frame = FrameTiles::default();
        let mut buildings = Vec::new();
        let mut elevated = Vec::new();
        let images = render::ImageList::default();
        let mut line_rows = super::elevated::GLOBE_ROWS;
        for layer in &self.style.layers {
            if layer.is_hidden(&eval) {
                continue;
            }
            let height = self.line_height(layer);
            if layer.layer_type() != &LayerType::FillExtrusion && height.is_none() {
                continue;
            }
            let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else { continue };
            let [cover_w, cover_h] = t.pixel_size();
            let clip = [0, 0, cover_w, cover_h];
            let cover = (cover_w, cover_h, clip);
            if let Some(mode) = height {
                elevated.push(self.with_tiles(frame.get(self, name, src), &ctx, src, layer, cover, |tiles| {
                    super::elevated::lines(layer, mode, &ctx, tiles, &camera, index.as_deref_mut(), &mut line_rows)
                })?);
                continue;
            }
            let (scenes, ao, wall) = self.with_tiles(frame.get(self, name, src), &ctx, src, layer, cover, |tiles| {
                render::gpu_extrusions(
                    layer,
                    &ctx,
                    tiles,
                    clip,
                    &camera,
                    None,
                    &light,
                    false,
                    &images,
                    |_| None,
                    index.as_deref_mut(),
                )
            })?;
            for render::TileMesh { tile, tilt, pixels, mesh, pattern, .. } in scenes {
                let skin = pattern.map(|view| (render::pattern::TilePattern::new(&ctx, &tile), view.rise));
                buildings.push(Building { spans: Default::default(), tilt, pixels, mesh, ao, wall, skin });
            }
        }
        let clear = self
            .style
            .layers
            .first()
            .filter(|l| !l.is_hidden(&eval) && *l.layer_type() == LayerType::Background)
            .and_then(|l| render::background::clear(l, &ctx, w, h))
            .unwrap_or_default();
        // The map already has the correct perspective without a grid.
        let direct = self.active_warp().is_some() && grid.is_none();
        if let Some(idx) = index {
            idx.finish();
            if let (Some(grid), Some(view)) = (grid, camera.grid_view()) {
                let far = far.and_then(|(grid, _)| Some((grid.clone(), camera.far_view()?)));
                idx.grid_terrain(std::iter::once((grid.clone(), view)).chain(far).collect(), Some(drape));
            } else if !direct {
                const MAX_PICK_TRIANGLES: usize = 1 << 18;
                let mut triangles = Vec::new();
                let mut overflow = false;
                each_triangle(&camera, |tri| {
                    overflow |= triangles.len() == MAX_PICK_TRIANGLES;
                    if !overflow {
                        triangles.push(tri.map(point));
                    }
                });
                if overflow {
                    return Err(Error::Unsupported("software terrain query mesh exceeds 9 MiB".into()));
                }
                idx.projected_terrain(triangles, Some(drape));
            }
        }
        let clear = if grid.is_some() && self.gpu.host_grid.is_none() { [0; 4] } else { clear };
        Ok(Scene {
            size: [w, h],
            picture,
            camera,
            drape,
            plane,
            light,
            buildings,
            elevated,
            images: images.0.into_inner(),
            grid: grid.is_some(),
            direct,
            clear,
            lighting: if grid.is_some() { self.gpu.ground_lighting } else { 0. },
        })
    }

    /// Finish rows of the picture of the map that the ground shows.
    fn shade_map(&self, scene: &Scene, strip: Strip, map: &mut [Pixel]) {
        // A supplied elevation grid has an opaque base in the WebGPU pass.
        // An explicit style background is drawn on top of an automatic DEM.
        if scene.grid {
            for px in map.iter_mut() {
                if px[3] < 255 {
                    let a = u16::from(px[3]);
                    for k in 0..3 {
                        px[k] = ((u16::from(px[k]) * a + u16::from(BASE[k]) * (255 - a) + 127) / 255) as u8;
                    }
                    px[3] = 255;
                }
            }
        }
        if scene.buildings.iter().all(|b| b.mesh.effects.is_empty()) {
            return;
        }
        // Shadows take away sunlight and contacts ambient light, so that the two add up.
        let mask = |any: bool| vec![0u8; if any { map.len() } else { 0 }];
        let mut shadows = mask(scene.buildings.iter().any(|b| b.mesh.effects.len() > 2 * b.mesh.contacts));
        let mut contacts = mask(scene.buildings.iter().any(|b| b.mesh.contacts > 0));
        for b in scene.buildings.iter().filter(|b| !b.mesh.effects.is_empty()) {
            ground_effects(scene.picture, strip, [&mut shadows, &mut contacts], b, &scene.light, scene.plane, None);
        }
        let at = |mask: &[u8], i: usize| mask.get(i).copied().unwrap_or(0);
        for (i, pixel) in map.iter_mut().enumerate() {
            let dark = at(&shadows, i).saturating_add(at(&contacts, i));
            if dark > 0 {
                over(pixel, [0, 0, 0, dark]);
            }
        }
    }

    /// Draw rows of a flat map in perspective, with what stands on it.
    fn perspective(&self, scene: &Scene, strip: Strip, map: Map, mut index: Option<&mut FeatureIndex>) -> Vec<Pixel> {
        let Scene { size, buildings, elevated, .. } = scene;
        let raised = !buildings.is_empty() || !elevated.is_empty();
        let (mut output, mut depth) = if scene.direct {
            let start = (strip.top - map.top) * strip.w;
            (map.pixels[start..][..strip.len()].to_vec(), vec![f32::INFINITY; if raised { strip.len() } else { 0 }])
        } else {
            let mut ground = Ground::new(strip, scene.lighting > 0.);
            each_triangle(&scene.camera, |tri| ground.add(tri));
            let mut output = vec![scene.clear; strip.len()];
            let center = size.map(|n| n as f64 * 0.5);
            let bare = if scene.grid { BASE } else { scene.clear };
            let depth = ground.paint(|y| scene.drape.row(center, y), map, Some(bare), scene.lighting, &mut output);
            (output, depth)
        };
        let [below, above] = self.standing_layers();
        self.draw_standing(below, *size, strip, &mut output, index.as_deref_mut());
        // Blend exactly once against the ground, even if a farther translucent
        // roof was encountered first or two walls meet along the same edge.
        if raised {
            let mut surface = vec![[0u8; 4]; strip.len()];
            for rows in elevated {
                paint_lines(strip, &mut depth, &mut surface, rows);
            }
            for Building { spans: [spans, _], tilt, pixels, mesh, wall, skin, .. } in buildings {
                if let Some((repeats, rise)) = skin {
                    let skin = Skin { repeats, rise: *rise, images: &scene.images };
                    paint_patterned(strip, &mut depth, &mut surface, mesh, spans, *tilt, &scene.light, *wall, skin);
                } else if *pixels {
                    for tri in mesh.rows.packed().as_chunks::<3>().0 {
                        let colors = tri.map(|row| row[3].to_le_bytes());
                        shade(strip, &mut depth, &mut surface, tri.map(point), colors.map(|c| c.map(f64::from)));
                    }
                } else {
                    paint_building(strip, &mut depth, &mut surface, mesh, spans, *tilt, &scene.light, *wall);
                }
            }
            blend_surface(&mut output, &surface);
        }
        self.draw_standing(above, *size, strip, &mut output, index);
        output
    }

    /// The ground of a globe as its picture is laid on it. The last one is used again for the same camera.
    pub(super) fn software_globe_ground(&self) -> Option<Arc<Bent>> {
        let Some(ActiveProjection::Globe { view, warp }) = self.projection.active() else { return None };
        let (near, far) = self.gpu.ground();
        let near = near.filter(|_| self.gpu.draped.is_none())?;
        let zoom = view.zoom.clamp(crate::tile::MIN_ZOOM, self.max_zoom);
        let eye = Eye::new(&View { zoom, ..*view }, warp);
        if let Some(Relief::Globe(old)) = self.gpu.lifted.as_ref().and_then(|warp| warp.relief())
            && old.tilted() == Some(self.gpu.larger)
            && old.is_of(&eye, near, far)
        {
            return Some(Arc::clone(old));
        }
        Some(Arc::new(Bent::with_picture(eye, near, far, Some(self.gpu.larger)).expect("tilted picture")))
    }

    /// A view in an explicit CRS, whose picture can be larger.
    fn projected_view(&self) -> Option<&Rc<Warp>> {
        let Some(ActiveProjection::Projected(_, warp)) = self.projection.active() else { return None };
        Some(self.gpu.projected_view.as_ref().unwrap_or(warp))
    }

    /// The same as `software_lift` for a map in an explicit CRS.
    fn projected_lift(&self, pitch: f64) -> Option<Rc<Warp>> {
        let warp = self.projected_view()?;
        let t = self.transform.reprojected(warp.clone());
        let near = self.gpu.ground().0?;
        let same = |r: &Relief| matches!(r, Relief::Flat(old) if old.is_of(&t, pitch, near, None));
        self.gpu.lifted.as_ref().filter(|warp| warp.relief().is_some_and(same)).cloned().or_else(|| {
            let flat = Flat::projected(&t, pitch, near, None)?;
            Some(Rc::new(warp.with_relief(Relief::Flat(flat.into()))))
        })
    }

    /// The camera of labels and circles that stand on uneven ground. `None` leaves them in the picture of the ground.
    fn software_lift(&self, pitch: f64, draped: Option<&Draped>, globe: Option<&Arc<Bent>>) -> Option<Rc<Warp>> {
        let held = self.gpu.lifted.as_ref();
        let (view, same, relief): (_, _, Box<dyn Fn() -> Option<Relief>>) =
            if let (Some(bent), Some(ActiveProjection::Globe { view, .. })) = (globe, self.projection.active()) {
                let same =
                    held.filter(|warp| matches!(warp.relief(), Some(Relief::Globe(old)) if Arc::ptr_eq(old, bent)));
                (view, same, Box::new(|| Some(Relief::Globe(Arc::clone(bent)))))
            } else {
                if draped.is_none() && self.active_warp().is_some() {
                    return None;
                }
                // A tilted map is a globe without any bend, and `self.view` then has all that it shows.
                let view = match self.projection.active() {
                    Some(ActiveProjection::Globe { view, .. }) => view,
                    _ => &self.view,
                };
                let t = draped.map_or(&self.transform, |d| &d.flat);
                let (near, far) = self.gpu.ground();
                let near = near?;
                let same = held
                    .filter(|warp| matches!(warp.relief(), Some(Relief::Flat(old)) if old.is_of(t, pitch, near, far)));
                (view, same, Box::new(move || Some(Relief::Flat(Flat::new(t, pitch, near, far)?.into()))))
            };
        same.cloned().or_else(|| {
            let zoom = view.zoom.clamp(crate::tile::MIN_ZOOM, self.max_zoom);
            Some(Rc::new(Warp::lifted(&View { zoom, ..*view }, pitch, relief()?)))
        })
    }

    /// Whether a layer is not in the picture of the ground, but is drawn by `draw_standing`.
    pub(crate) fn stands_apart(&self, layer: &Layer) -> bool {
        self.gpu.software_lift.is_some()
            && *layer.layer_type() == LayerType::Circle
            && !render::circle::gpu::on_ground(layer, &self.ctx_for(&self.transform))[0]
    }

    /// The layers that buildings and elevated lines cover, and those that cover them.
    fn standing_layers(&self) -> [Range<usize>; 2] {
        let eval = self.eval_context(self.transform.zoom);
        let layers = &self.style.layers;
        let raised = layers.iter().position(|l| {
            !l.is_hidden(&eval) && (*l.layer_type() == LayerType::FillExtrusion || self.line_height(l).is_some())
        });
        let split = raised.unwrap_or(layers.len());
        [0..split, split..layers.len()]
    }

    /// Draw the labels and circles that stand on the ground, which hides those behind a hill.
    fn draw_standing(
        &self,
        layers: Range<usize>,
        [w, h]: [usize; 2],
        strip: Strip,
        output: &mut Vec<Pixel>,
        index: Option<&mut FeatureIndex>,
    ) {
        let Some(camera) = self.gpu.lifted_camera(&self.transform) else { return };
        let eval = self.eval_context(self.transform.zoom);
        let stands = |i: &usize| {
            let layer = &self.style.layers[*i];
            !layer.is_hidden(&eval) && (*layer.layer_type() == LayerType::Symbol || self.stands_apart(layer))
        };
        let layers: Vec<usize> = layers.filter(stands).collect();
        if layers.is_empty() {
            return;
        }
        debug_assert_eq!(camera.pixel_size(), [w, h]);
        let ctx = self.ctx_for(&camera);
        let placed = self.gpu.placed.borrow();
        let none = Default::default();
        let placed = placed.as_ref().unwrap_or(&none);
        for px in output.iter_mut().filter(|px| px[3] < 255) {
            let a = u32::from(px[3]);
            for c in &mut px[..3] {
                *c = ((u32::from(*c) * a + 127) / 255) as u8;
            }
        }
        let mut pixels = std::mem::take(output);
        // See `render_bands` for the spare pixels.
        pixels.resize(strip.len() + if strip.bottom < h { 3 } else { 0 }, [0; 4]);
        let mut target = render::raster::Target::band(w, h, strip.top, pixels);
        let opaque = vec![false; self.style.layers.len()];
        let mut frame = FrameTiles::default();
        let mut full = FullDraw {
            opaque: &opaque,
            placement_margin: 0.,
            warp: None,
            warped_pending: false,
            heatmaps: Vec::new(),
            #[cfg(feature = "cpu-extrusion")]
            held_buildings: None,
            held_heatmaps: None,
            last_bucket_use: Default::default(),
            index,
            padding: &mut [],
            #[cfg(feature = "scene-capture")]
            scene: None,
        };
        for i in layers {
            let layer = &self.style.layers[i];
            // A layer without labels begins nothing in the index.
            if let Some(index) = full.index.as_deref_mut() {
                index.finish();
            }
            let pass = LayerPass::Full { draw: &mut full, raster: None };
            self.draw_layer(&mut target, &ctx, &mut frame, placed, i, layer, None, pass);
            if let Some(index) = full.index.as_deref_mut() {
                index.set_upright();
            }
        }
        *output = target.into_straight();
        output.truncate(strip.len());
    }

    /// Put the hits in the order of the style. Those of the picture come first, and those of what stands on it last.
    fn sort_hits(&self, index: &mut FeatureIndex) {
        let order = self.style.layers.iter().enumerate().map(|(i, l)| (l.id(), i)).collect();
        index.sort_layers(&order);
    }
}

fn paint_lines(strip: Strip, depth: &mut [f32], surface: &mut [Pixel], rows: &super::Surface) {
    for tri in rows.packed().as_chunks::<3>().0 {
        let rgba = tri[0][3].to_le_bytes();
        shade(strip, depth, surface, tri.map(point), [rgba.map(f64::from); 3]);
    }
}

fn blend_surface(output: &mut [Pixel], surface: &[Pixel]) {
    #[cfg(simd)]
    let start = {
        let (d_chunks, _) = output.as_chunks_mut::<4>();
        let (s_chunks, _) = surface.as_chunks::<4>();
        if !d_chunks.is_empty() {
            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                use fearless_simd::{f32x4, i32x4, prelude::*, u32x4};
                let zero = u32x4::splat(simd, 0);
                let mask255 = u32x4::splat(simd, 255);
                let alpha_ff = u32x4::splat(simd, 0xff00_0000);
                let f255 = f32x4::splat(simd, 255.);
                let half = f32x4::splat(simd, 0.5);
                let max255 = i32x4::splat(simd, 255);
                for (dc, sc) in d_chunks.iter_mut().zip(s_chunks) {
                    let src = u32x4::from_slice(simd, &sc.map(u32::from_le_bytes));
                    let sa = src >> 24;
                    let any = !sa.simd_eq(zero);
                    if !any.any_true() {
                        continue;
                    }
                    if sa.simd_eq(mask255).all_true() {
                        *dc = *sc;
                        continue;
                    }
                    let dst = u32x4::from_slice(simd, &dc.map(u32::from_le_bytes));
                    if (dst & alpha_ff).simd_eq(alpha_ff).all_true() {
                        let rest = (mask255 - sa).to_float::<f32x4<_>>() / f255;
                        let mut out = alpha_ff;
                        for shift in [0u32, 8, 16] {
                            let s = ((src >> shift) & mask255).to_float::<f32x4<_>>();
                            let d = ((dst >> shift) & mask255).to_float::<f32x4<_>>();
                            let v = (s + d * rest + half).to_int_precise::<i32x4<_>>().min(max255).bitcast::<u32x4<_>>();
                            out |= v << shift;
                        }
                        *dc = any.select(out, dst).to_array().map(u32::to_le_bytes);
                        continue;
                    }
                    for (d, &s) in dc.iter_mut().zip(sc) {
                        if s[3] > 0 {
                            over(d, s);
                        }
                    }
                }
            });
        }
        d_chunks.len() * 4
    };
    #[cfg(not(simd))]
    let start = 0;
    for (dst, &src) in output[start..].iter_mut().zip(&surface[start..]) {
        if src[3] > 0 {
            over(dst, src);
        }
    }
}

/// The software globe consumes faces immediately, without a WebGPU vertex buffer.
pub(crate) struct GlobeRaster<'a> {
    strip: Strip,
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
        let pv = points.map(|p| p.map(f64::from));
        let [ax, ay] = [pv[1][0] - pv[0][0], pv[1][1] - pv[0][1]];
        let [bx, by] = [pv[2][0] - pv[0][0], pv[2][1] - pv[0][1]];
        let area = ax * by - ay * bx;
        if area == 0. || !area.is_finite() {
            return;
        }
        let along = |values: [f64; 3]| {
            let (a, b) = (values[1] - values[0], values[2] - values[0]);
            [values[0], (a * by - b * ay) / area, (b * ax - a * bx) / area]
        };
        let [z0, zx, zy] = along(pv.map(|p| p[2]));
        let w_planes: [[f64; 3]; 3] = std::array::from_fn(|k| along(weights.map(|v| v[k])));
        let [r, g, b, a] = vertices[0][3].to_le_bytes();
        let rgb = [r, g, b].map(|v| f32::from(v) / f32::from(a.max(1)));
        let normals = vertices.map(|v| v[4].to_le_bytes().map(|n| f64::from(n as i8) / 127.));
        let shade = vertices.map(|v| v[5].to_le_bytes().map(|s| f64::from(s) / 255.));
        let flat_normal = normals[0] == normals[1] && normals[0] == normals[2];
        let fixed_normal = flat_normal.then(|| {
            let n = [normals[0][0], normals[0][1], normals[0][2]];
            let len = dot(n, n).sqrt().max(1e-12);
            n.map(|v| v / len)
        });
        let flat_sun = sun[0] == sun[1] && sun[0] == sun[2];
        let fixed_light = flat_sun.then(|| self.light.with_direction(sun[0]));
        let flat_shade = shade[0][0] == shade[1][0]
            && shade[0][0] == shade[2][0]
            && shade[0][1] == shade[1][1]
            && shade[0][1] == shade[2][1];
        if skin.is_none()
            && let (Some(n), Some(light)) = (fixed_normal, fixed_light.as_ref())
            && flat_shade
        {
            let [r, g, b] = light.surface(rgb, n, shade[0][1], shade[0][0]).map(|v| (v * f32::from(a)).round() as u8);
            let color = [r, g, b, a].map(f64::from);
            self::shade(self.strip, self.depth, self.surface, points, [color; 3]);
            return;
        }
        for_each_run_in(self.strip.clip(), pv.map(|[x, y, _]| [x, y]), |y, x0, x1| {
            let (dx, dy) = (x0 as f64 + 0.5 - pv[0][0], y as f64 + 0.5 - pv[0][1]);
            let mut z = z0 + zx * dx + zy * dy;
            let mut cur_w: [f64; 3] =
                std::array::from_fn(|k| w_planes[k][0] + w_planes[k][1] * dx + w_planes[k][2] * dy);
            let row = self.strip.start(y) + x0..self.strip.start(y) + x1;
            for (d, px) in self.depth[row.clone()].iter_mut().zip(&mut self.surface[row]) {
                let zf = z as f32;
                if zf < *d {
                    *d = zf;
                    let inv_sum = 1. / (cur_w[0] + cur_w[1] + cur_w[2]);
                    let w = cur_w.map(|v| v * inv_sum);
                    let n = fixed_normal.unwrap_or_else(|| {
                        let n = std::array::from_fn(|k| dot(w, normals.map(|v| v[k])));
                        let length = dot(n, n).sqrt().max(1e-12);
                        n.map(|v| v / length)
                    });
                    let light = fixed_light.unwrap_or_else(|| {
                        self.light.with_direction(std::array::from_fn(|k| dot(w, sun.map(|v| v[k]))))
                    });
                    let [grad, ao] = if flat_shade {
                        [shade[0][0], shade[0][1]]
                    } else {
                        [0, 1].map(|k| dot(w, shade.map(|v| v[k])))
                    };
                    if let Some((image, places)) = skin {
                        let at = [0, 1].map(|k| dot(w, places.map(|v| v[k])) as f32);
                        *px = textured(image, at, light.pattern(n, ao, grad), a);
                    } else {
                        let [r, g, b] = light.surface(rgb, n, ao, grad).map(|v| (v * f32::from(a)).round() as u8);
                        *px = [r, g, b, a];
                    }
                }
                z += zx;
                for k in 0..3 {
                    cur_w[k] += w_planes[k][1];
                }
            }
        });
    }
}

#[test]
fn software_globe_pick_budget_is_shared_across_tiles() {
    let renderer = Renderer::new(r#"{"version":8,"sources":{},"layers":[]}"#, View::tile(0, 0, 0, 256)).unwrap();
    let mut raster = GlobeRaster {
        strip: Strip::whole([0, 0]),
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

/// Lay the picture on the ground of a globe, and leave the original sky and horizon wherever that does not reach.
fn globe_terrain(ground: &Bent, strip: Strip, map: Map, lighting: f64, output: &mut [Pixel], depth: &mut Vec<f32>) {
    if ground.places(0.).is_none() {
        return transition_terrain(ground, strip, map, lighting, output, depth);
    }
    let mut surface = Ground::new(strip, lighting > 0.);
    let mut tri = [[0.; 4]; 3];
    let mut n = 0;
    ground.triangles(|[x, y, z], v| {
        tri[n] = [x, y, z, (v[3] / v[4]) as f32];
        n += 1;
        if n == 3 {
            surface.add_lit(tri);
            n = 0;
        }
    });
    *depth = surface.paint(|y| ground.places(y).expect("a whole globe"), map, None, lighting, output);
}

/// The same between a flat map and a globe, where the place in the picture does not follow from the depth.
fn transition_terrain(ground: &Bent, strip: Strip, map: Map, lighting: f64, output: &mut [Pixel], depth: &mut [f32]) {
    let mut points = [[0.; 3]; 3];
    let mut varying = [[0.; 5]; 3];
    let mut n = 0;
    let more = ground.tilted().unwrap_or_default();
    let [wf, hf] = map.size.map(|n| n as f64);
    // That of the view, which can have more of the picture on one side.
    let middle = [(wf - more[2] + more[0]) * 0.5, (hf - more[3] + more[1]) * 0.5];
    let lit = lighting > 0.;
    ground.triangles(|p, v| {
        points[n] = p;
        varying[n] = v;
        n += 1;
        if n < 3 {
            return;
        }
        n = 0;
        let v = points.map(|p| p.map(f64::from));
        let [ax, ay] = [v[1][0] - v[0][0], v[1][1] - v[0][1]];
        let [bx, by] = [v[2][0] - v[0][0], v[2][1] - v[0][1]];
        let area = ax * by - ay * bx;
        if area == 0. || !area.is_finite() {
            return;
        }
        let along = |values: [f64; 3]| {
            let (a, b) = (values[1] - values[0], values[2] - values[0]);
            [values[0], (a * by - b * ay) / area, (b * ax - a * bx) / area]
        };
        let [z0, zx, zy] = along(v.map(|p| p[2]));
        let planes: [[f64; 3]; 5] = std::array::from_fn(|k| along(varying.map(|c| c[k])));
        for_each_run_in(strip.clip(), v.map(|[x, y, _]| [x, y]), |y, x0, x1| {
            let (dx, dy) = (x0 as f64 + 0.5 - v[0][0], y as f64 + 0.5 - v[0][1]);
            let mut z = z0 + zx * dx + zy * dy;
            let mut cur: [f64; 5] = std::array::from_fn(|k| planes[k][0] + planes[k][1] * dx + planes[k][2] * dy);
            let row = strip.start(y) + x0..strip.start(y) + x1;
            for (d, out) in depth[row.clone()].iter_mut().zip(&mut output[row]) {
                let zf = z as f32;
                if zf < *d && cur[2] > 0. {
                    let inv_q = 1. / cur[2];
                    let xy = [middle[0] + cur[0] * inv_q, middle[1] + cur[1] * inv_q];
                    if xy[0] >= 0. && xy[0] < wf && xy[1] >= 0. && xy[1] < hf {
                        *d = zf;
                        *out = sample(map, xy);
                        if lit {
                            let scale = 1. + (cur[3] / cur[4] - 1.) * lighting;
                            for c in &mut out[..3] {
                                *c = (f64::from(*c) * scale).round() as u8;
                            }
                        }
                    }
                }
                z += zx;
                for k in 0..5 {
                    cur[k] += planes[k][1];
                }
            }
        });
    });
}

#[test]
fn globe_terrain_leaves_depth_untouched_without_a_picture_sample() {
    use super::camera::HeightField;
    let view = View { zoom: 11., tiled: false, ..View::tile(0, 0, 0, 128) };
    let (warp, _) = crate::reproject::Warp::new_tilted_globe(&view, 1., 45.);
    let hill = HeightField::new([-0.1, -0.1, 0.1, 0.1], [2, 3], vec![0., 0., 1500., 1500., 0., 0.]).unwrap();
    let bent = Bent::with_picture(Eye::new(&view, &warp), &Arc::new(hill), None, Some([0.; 4])).unwrap();
    let map = vec![[255; 4]; 128 * 128];
    let mut output = vec![[0; 4]; map.len()];
    let mut depth = vec![f32::INFINITY; map.len()];
    let picture = Map { pixels: &map, top: 0, size: [128; 2] };
    globe_terrain(&bent, Strip::whole([128; 2]), picture, 0., &mut output, &mut depth);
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

/// Put a triangle in front of what is farther away. Its premultiplied colors are linear on the screen.
fn shade(strip: Strip, depth: &mut [f32], surface: &mut [Pixel], p: [Point; 3], colors: [[f64; 4]; 3]) {
    let v = p.map(|p| p.map(f64::from));
    let [ax, ay] = [v[1][0] - v[0][0], v[1][1] - v[0][1]];
    let [bx, by] = [v[2][0] - v[0][0], v[2][1] - v[0][1]];
    let area = ax * by - ay * bx;
    let along = |values: [f64; 3]| {
        let (a, b) = (values[1] - values[0], values[2] - values[0]);
        [values[0], (a * by - b * ay) / area, (b * ax - a * bx) / area]
    };
    let [z0, zx, zy] = along(v.map(|v| v[2]));
    let color: [[f64; 3]; 4] = std::array::from_fn(|k| along(colors.map(|c| c[k])));
    let even = colors[0] == colors[1] && colors[0] == colors[2];
    let first = colors[0].map(|c| (c + 0.5) as u8);
    #[cfg(simd)]
    let first_u32 = u32::from_le_bytes(first);
    for_each_run_in(strip.clip(), v.map(|[x, y, _]| [x, y]), |y, x0, x1| {
        let (dx, dy) = (x0 as f64 + 0.5 - v[0][0], y as f64 + 0.5 - v[0][1]);
        let z = z0 + zx * dx + zy * dy;
        let start = color.map(|[c, x, y]| (c + x * dx + y * dy) as f32 + 0.5);
        let step = color.map(|c| c[1] as f32);
        let row = strip.start(y) + x0..strip.start(y) + x1;
        let depth_row = &mut depth[row.clone()];
        let surf_row = &mut surface[row];
        #[cfg(simd)]
        let done = {
            let (d_chunks, _) = depth_row.as_chunks_mut::<4>();
            let (s_chunks, _) = surf_row.as_chunks_mut::<4>();
            if !d_chunks.is_empty() {
                fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                    use fearless_simd::{f32x4, i32x4, prelude::*, u32x4};
                    // Like the pixels after the last whole lane: faces at nearly the same depth swap in `f32`.
                    let depths = |i: usize| {
                        f32x4::from_slice(simd, &[0, 1, 2, 3].map(|k| (z + zx * (i * 4 + k) as f64) as f32))
                    };
                    if even {
                        let cv = u32x4::splat(simd, first_u32);
                        for (i, (dc, sc)) in d_chunks.iter_mut().zip(s_chunks.iter_mut()).enumerate() {
                            let zv = depths(i);
                            let cur_d = f32x4::from_slice(simd, dc);
                            let nearer = zv.simd_lt(cur_d);
                            if nearer.any_true() {
                                let old = u32x4::from_slice(simd, &sc.map(u32::from_le_bytes));
                                *dc = nearer.select(zv, cur_d).to_array();
                                *sc = nearer.select(cv, old).to_array().map(u32::to_le_bytes);
                            }
                        }
                    } else {
                        let step4 = f32x4::splat(simd, 4.);
                        let mut idx = f32x4::from_slice(simd, &[0., 1., 2., 3.]);
                        let c_base = start.map(|c| f32x4::splat(simd, c));
                        let c_step = step.map(|c| f32x4::splat(simd, c));
                        let zero = f32x4::splat(simd, 0.);
                        let max255 = i32x4::splat(simd, 255);
                        for (i, (dc, sc)) in d_chunks.iter_mut().zip(s_chunks.iter_mut()).enumerate() {
                            let zv = depths(i);
                            let cur_d = f32x4::from_slice(simd, dc);
                            let nearer = zv.simd_lt(cur_d);
                            if nearer.any_true() {
                                let mut cv = u32x4::splat(simd, 0);
                                for k in 0..4 {
                                    let v = (c_base[k] + c_step[k] * idx).max_precise(zero);
                                    let b = v.to_int_precise::<i32x4<_>>().min(max255).bitcast::<u32x4<_>>();
                                    cv |= b << (k as u32 * 8);
                                }
                                let old = u32x4::from_slice(simd, &sc.map(u32::from_le_bytes));
                                *dc = nearer.select(zv, cur_d).to_array();
                                *sc = nearer.select(cv, old).to_array().map(u32::to_le_bytes);
                            }
                            idx += step4;
                        }
                    }
                });
            }
            d_chunks.len() * 4
        };
        #[cfg(not(simd))]
        let done = 0;
        for (i, (depth, pixel)) in depth_row[done..].iter_mut().zip(&mut surf_row[done..]).enumerate() {
            let k = done + i;
            let z = (z + zx * k as f64) as f32;
            if z < *depth {
                *depth = z;
                *pixel = if even { first } else { std::array::from_fn(|c| (start[c] + step[c] * k as f32) as u8) };
            }
        }
    });
}

#[cfg(test)]
fn rasterize(strip: Strip, depth: &mut [f32], p: [Point; 3], mut paint: impl FnMut(usize, f64, [f64; 3])) {
    rasterize_with_discard(strip, depth, p, |i, z, b| {
        paint(i, z, b);
        true
    });
}

// A discarded sample must leave both the color and the previous depth intact.
#[cfg(test)]
fn rasterize_with_discard(
    strip: Strip,
    depth: &mut [f32],
    p: [Point; 3],
    mut paint: impl FnMut(usize, f64, [f64; 3]) -> bool,
) {
    crate::render::raster::for_each_pixel_in(strip.clip(), p.map(|[x, y, _]| [x as f64, y as f64]), |x, y, b| {
        let i = strip.start(y) + x;
        let z = dot(b, p.map(|v| v[2] as f64));
        if (z as f32) < depth[i] && paint(i, z, b) {
            depth[i] = z as f32;
        }
    });
}

// The texture is straight RGBA. Interpolate in premultiplied space.
fn sample(map: Map, [x, y]: [f64; 2]) -> Pixel {
    let [w, h] = map.size;
    let x = (x - 0.5).clamp(0., (w - 1) as f64);
    let y = (y - 0.5).clamp(0., (h - 1) as f64);
    let (u, v) = (x.fract(), y.fract());
    let (x, y) = (x as usize, y as usize);
    let (r, b) = ((x + 1).min(w - 1), (y + 1).min(h - 1));
    let mut out = [0.; 4];
    for (i, f) in [((x, y), (1. - u) * (1. - v)), ((r, y), u * (1. - v)), ((x, b), (1. - u) * v), ((r, b), u * v)] {
        let pixel = map.row(i.1)[i.0];
        let a = pixel[3] as f64 * f;
        for (c, src) in out[..3].iter_mut().zip(pixel) {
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
#[inline]
fn over(dst: &mut Pixel, src: Pixel) {
    if src[3] == 255 {
        *dst = src;
        return;
    }
    if dst[3] == 255 {
        let rest = 255 - u32::from(src[3]);
        for (d, s) in dst[..3].iter_mut().zip(src) {
            *d = (u32::from(s) + (u32::from(*d) * rest + 127) / 255).min(255) as u8;
        }
        return;
    }
    let b = (1. - src[3] as f64 / 255.) * dst[3] as f64;
    let a = src[3] as f64 + b;
    for i in 0..3 {
        dst[i] = ((src[i] as f64 * 255. + dst[i] as f64 * b) / a).round() as u8;
    }
    dst[3] = a.round() as u8;
}

/// Shade the picture of the ground below buildings. `plane` is that of a picture that is already tilted.
fn ground_effects(
    [w, h]: [usize; 2],
    strip: Strip,
    [shadow_mask, contact_mask]: [&mut [u8]; 2],
    Building { mesh, tilt, ao: [strength, radius], spans, .. }: &Building,
    light: &render::ExtrusionLight,
    plane: Option<Plane>,
    mut measure: Option<&mut Spans>,
) {
    let (tilt, spans) = (*tilt, &spans[1]);
    let [c, s, dx, dy] = tilt.rotation;
    let size = [w, h].map(|n| n as f64);
    // Without the tilt, a picture has the center in its middle.
    let center = plane.map_or(size.map(|n| n * 0.5), |p| p.center);
    let on_ground = |x: f64, y: f64| [x * c - y * s + dx, x * s + y * c + dy];
    // Runs of the pixels of the picture that show a triangle.
    let mut cover = |shape: usize, tri: [[f64; 2]; 3], run: &mut dyn FnMut(usize, usize, usize)| {
        let mut fill = |p: [[f64; 2]; 3]| match &mut measure {
            Some(spans) => p.iter().for_each(|p| spans.add(shape, p[1])),
            None => for_each_run_in(strip.clip(), p, &mut *run),
        };
        let Some(Plane { focal, pitch: [sin, cos], .. }) = plane else {
            return fill(tri.map(|[x, y]| [x + center[0], y + center[1]]));
        };
        let camera = tri.map(|[x, y]| [x, y * cos, focal - y * sin]);
        let mut points = [[0.; 2]; 3];
        let mut n = 0;
        // This only leaves out what is beyond the picture on each side, wherever the center is.
        project(camera, size, focal, false, |[x, y, _], _| {
            points[n] = [f64::from(x) - size[0] + center[0], f64::from(y) - size[1] + center[1]];
            n += 1;
            if n == 3 {
                fill(points);
                n = 0;
            }
        });
    };
    let effects = mesh.effects.packed();
    let (shadows, contacts) = effects.split_at(mesh.effects.len() - 2 * mesh.contacts);
    let [sx, sy] = light.sun();
    for (shape, tri) in shadows.as_chunks::<3>().0.iter().enumerate() {
        if spans.misses(shape, strip) {
            continue;
        }
        let alpha = (f32::from_bits(tri[0][3]) as f64 * light.ground_shadow() * 255.).round() as u8;
        let p = tri.map(|v| {
            let [x, y, z] = point(v).map(f64::from);
            on_ground(x + z * sx * tilt.meter, y + z * sy * tilt.meter)
        });
        cover(shape, p, &mut |y, x0, x1| {
            let slice = &mut shadow_mask[strip.start(y) + x0..strip.start(y) + x1];
            #[cfg(simd)]
            let start = {
                let (chunks, _) = slice.as_chunks_mut::<16>();
                if !chunks.is_empty() {
                    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                        use fearless_simd::{prelude::*, u8x16};
                        let av = u8x16::splat(simd, alpha);
                        for chunk in chunks.iter_mut() {
                            let cur = u8x16::from_slice(simd, chunk);
                            *chunk = cur.max(av).to_array();
                        }
                    });
                }
                chunks.len() * 16
            };
            #[cfg(not(simd))]
            let start = 0;
            for pixel in &mut slice[start..] {
                *pixel = (*pixel).max(alpha);
            }
        });
    }
    let r = radius * f64::from(tilt.scale);
    let first = shadows.len() / 3;
    for (shape, &[edge, params]) in (first..).zip(contacts.as_chunks::<2>().0) {
        if spans.misses(shape, strip) {
            continue;
        }
        let [a, b, c, d] = edge.map(|v| f32::from_bits(v) as f64);
        let ([x, y], [u, v]) = (on_ground(a, b), on_ground(c, d));
        let alpha = f32::from_bits(params[3]) as f64 * light.ground_occlusion(*strength) * 255.;
        let (dx, dy) = (u - x, v - y);
        let len = dx * dx + dy * dy;
        if len == 0. || r <= 0. {
            continue;
        }
        let mut shade = |row: usize, x0: usize, x1: usize| {
            // The ground along a row is as far as its start, so that only x changes.
            let at = |x: usize| {
                let p = [x as f64 + 0.5, row as f64 + 0.5];
                plane.map_or([p[0] - center[0], p[1] - center[1]], |plane| plane.untilted(p))
            };
            let ([start, py], [next, _]) = (at(x0), at(x0 + 1));
            let [dx, dy, start, py, step] = [dx, dy, start - x, py - y, next - start].map(|v| v as f32);
            let [per_len, per_r, alpha] = [1. / len, 1. / r, alpha].map(|v| v as f32);
            let slice = &mut contact_mask[strip.start(row) + x0..strip.start(row) + x1];
            #[cfg(simd)]
            let done = {
                let (chunks, _) = slice.as_chunks_mut::<4>();
                if !chunks.is_empty() {
                    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                        use fearless_simd::{f32x4, i32x4, prelude::*};
                        let zero = f32x4::splat(simd, 0.);
                        let one = f32x4::splat(simd, 1.);
                        let half = f32x4::splat(simd, 0.5);
                        let dxv = f32x4::splat(simd, dx);
                        let pyv = f32x4::splat(simd, py);
                        let pydy = f32x4::splat(simd, py * dy);
                        let dyv = f32x4::splat(simd, dy);
                        let per_len_v = f32x4::splat(simd, per_len);
                        let per_r_v = f32x4::splat(simd, per_r);
                        let alpha_v = f32x4::splat(simd, alpha);
                        let step4 = f32x4::splat(simd, step * 4.);
                        let mut px = f32x4::splat(simd, start)
                            + f32x4::splat(simd, step) * f32x4::from_slice(simd, &[0., 1., 2., 3.]);
                        for chunk in chunks.iter_mut() {
                            let t = ((px * dxv + pydy) * per_len_v).max_precise(zero).min_precise(one);
                            let a = px - t * dxv;
                            let b = pyv - t * dyv;
                            let near = (one - (a * a + b * b).sqrt() * per_r_v).max_precise(zero);
                            let shade = alpha_v * near * near.sqrt() + half;
                            let vals = shade.to_int_precise::<i32x4<_>>().to_array();
                            for (pixel, v) in chunk.iter_mut().zip(vals) {
                                *pixel = (*pixel).max(v.min(255) as u8);
                            }
                            px += step4;
                        }
                    });
                }
                chunks.len() * 4
            };
            #[cfg(not(simd))]
            let done = 0;
            for (i, pixel) in slice[done..].iter_mut().enumerate() {
                let px = start + step * (done + i) as f32;
                let t = ((px * dx + py * dy) * per_len).clamp(0., 1.);
                let (a, b) = (px - t * dx, py - t * dy);
                // As in AoKernel, which does the same for a flat map.
                let near = (1. - (a * a + b * b).sqrt() * per_r).max(0.);
                *pixel = (*pixel).max((alpha * near * near.sqrt() + 0.5) as u8);
            }
        };
        let [ex, ey] = [dx, dy].map(|v| v * r / len.sqrt());
        let corners = [
            [x - ex - ey, y - ey + ex],
            [u + ex - ey, v + ey + ex],
            [u + ex + ey, v + ey - ex],
            [x - ex + ey, y - ey - ex],
        ];
        cover(shape, [corners[0], corners[1], corners[2]], &mut shade);
        cover(shape, [corners[0], corners[2], corners[3]], &mut shade);
    }
}

/// The normal of a corner of a roof.
fn roof_normal(face: &[[u32; 4]; 3], corner: usize) -> [f64; 3] {
    let [lo, hi] = [face[1][3], face[2][3]];
    let xy = match (hi >> 30 != 0, corner) {
        (true, 1) => [lo >> 20, (lo >> 30) | (hi << 2)],
        (true, 2) => [hi >> 8, hi >> 18],
        _ => [lo, lo >> 10],
    };
    let [x, y] = xy.map(|v| f64::from(v & 1023) / 511. - 1.);
    [x, y, (1. - x * x - y * y).max(0.).sqrt()]
}

fn wall_normal([a, b, _]: &[[u32; 4]; 3]) -> [f64; 3] {
    let [x, y, _] = point(*a).map(f64::from);
    let [u, v, _] = point(*b).map(f64::from);
    let (dx, dy) = (u - x, v - y);
    let len = (dx * dx + dy * dy).sqrt().max(1e-9);
    [dy / len, -dx / len, 0.]
}

/// The vertical gradient and the occlusion of a wall at a height above its foot.
fn wall_shade(
    light: &render::ExtrusionLight,
    above: f64,
    face: &[[u32; 4]; 3],
    [ao, radius, gradient]: [f64; 3],
) -> [f64; 2] {
    let above = above.max(0.);
    let [height, foot] = [face[1][3], face[2][3]].map(|v| f64::from(f32::from_bits(v)));
    let grad = if gradient > 0. && height > 0. { light.gradient(above, foot, foot + height) } else { 1. };
    [grad, if radius > 0. { ao * (1. - above / radius).max(0.) } else { 0. }]
}

/// How a tile places its patterns, as in `PatternView`.
struct Skin<'a> {
    repeats: &'a render::pattern::TilePattern,
    rise: f64,
    images: &'a [std::rc::Rc<StyleImage>],
}

/// Like the shader, this lights each pixel, as an image has no light at its corners.
#[expect(clippy::too_many_arguments)]
fn paint_patterned(
    strip: Strip,
    depth: &mut [f32],
    surface: &mut [Pixel],
    mesh: &render::ExtrusionMesh,
    spans: &Spans,
    tilt: TileCamera,
    light: &render::ExtrusionLight,
    wall: [f64; 3],
    skin: Skin,
) {
    let (rows, records) = (mesh.rows.packed(), mesh.patterns.packed());
    for (shape, (face, record)) in rows.as_chunks::<3>().0.iter().zip(records.iter()).enumerate() {
        if spans.misses(shape, strip) {
            continue;
        }
        let image = &*skin.images[record[0] as usize];
        let shown = render::pattern::display_size(image);
        let is_wall = face[2][0] == super::WALL_TAG;
        let bottom = f64::from(point(face[0])[2]);
        let alpha = face[0][3].to_le_bytes()[3];
        for tri in extrusion_triangles(face) {
            // The normal, the height above the foot of a wall, and the place in the repeats.
            let corners: [[f64; 6]; 3] = std::array::from_fn(|i| {
                let [x, y, z] = point(tri[i]).map(f64::from);
                let (normal, above, at) = if is_wall {
                    let first = [x, y] == [0, 1].map(|k| f64::from(point(face[0])[k]));
                    let along = if first { record[3] & 0xffff } else { record[3] >> 16 };
                    let before = [24, 25].map(|bit| f64::from(record[1] >> bit & 1) * render::EXTENT);
                    let up = f64::from(f32::from_bits(face[2][3])) + z - bottom;
                    let at = [f64::from(along) / 2. - before[0], up * skin.rise - before[1]];
                    (wall_normal(face), z - bottom, at)
                } else {
                    (roof_normal(face, i), 0., [x, y])
                };
                let [u, v] = skin.repeats.pattern_pos(shown, at).map(f64::from);
                let [nx, ny, nz] = normal;
                [nx, ny, nz, above, u, v]
            });
            let mut points = [[0.; 3]; 3];
            let mut varying = [[0.; 6]; 3];
            let mut n = 0;
            tilt.shaded(tri.map(point), |p, weights| {
                points[n] = p;
                varying[n] = std::array::from_fn(|k| dot(weights, corners.map(|c| c[k])));
                n += 1;
                if n < 3 {
                    return;
                }
                n = 0;
                // Recover near / w from the depth to interpolate in perspective.
                let near = points.map(|p| (1. - f64::from(p[2])).max(1e-9));
                let pv = points.map(|p| p.map(f64::from));
                let [ax, ay] = [pv[1][0] - pv[0][0], pv[1][1] - pv[0][1]];
                let [bx, by] = [pv[2][0] - pv[0][0], pv[2][1] - pv[0][1]];
                let area = ax * by - ay * bx;
                if area == 0. || !area.is_finite() {
                    return;
                }
                let along = |values: [f64; 3]| {
                    let (a, b) = (values[1] - values[0], values[2] - values[0]);
                    [values[0], (a * by - b * ay) / area, (b * ax - a * bx) / area]
                };
                let [z0, zx, zy] = along(pv.map(|p| p[2]));
                let [q0, qx, qy] = along(near);
                let [u0, ux, uy] = along([0, 1, 2].map(|i| varying[i][4] * near[i]));
                let [v0, vx, vy] = along([0, 1, 2].map(|i| varying[i][5] * near[i]));
                let flat_normal = (0..3).all(|k| varying[0][k] == varying[1][k] && varying[0][k] == varying[2][k]);
                let fixed_light = (!is_wall && flat_normal).then(|| {
                    let n = [varying[0][0], varying[0][1], varying[0][2]];
                    let len = dot(n, n).sqrt().max(1e-12);
                    light.pattern(n.map(|v| v / len), 0., 1.)
                });
                let fixed_wall_normal = (is_wall || flat_normal).then(|| {
                    let n = [varying[0][0], varying[0][1], varying[0][2]];
                    let len = dot(n, n).sqrt().max(1e-12);
                    n.map(|v| v / len)
                });
                let above_plane = is_wall.then(|| along([0, 1, 2].map(|i| varying[i][3] * near[i])));
                let normal_planes = (!is_wall && !flat_normal)
                    .then(|| [0, 1, 2].map(|k| along([0, 1, 2].map(|i| varying[i][k] * near[i]))));
                for_each_run_in(strip.clip(), pv.map(|[x, y, _]| [x, y]), |y, x0, x1| {
                    let (dx, dy) = (x0 as f64 + 0.5 - pv[0][0], y as f64 + 0.5 - pv[0][1]);
                    let mut z = z0 + zx * dx + zy * dy;
                    let mut q = q0 + qx * dx + qy * dy;
                    let mut u = u0 + ux * dx + uy * dy;
                    let mut v = v0 + vx * dx + vy * dy;
                    let mut ab = above_plane.map(|[a0, ax, ay]| a0 + ax * dx + ay * dy);
                    let mut np = normal_planes.map(|pl| pl.map(|[c0, cx, cy]| c0 + cx * dx + cy * dy));
                    let row = strip.start(y) + x0..strip.start(y) + x1;
                    for (d, px) in depth[row.clone()].iter_mut().zip(&mut surface[row]) {
                        let zf = z as f32;
                        if zf < *d {
                            *d = zf;
                            let inv_q = 1. / q;
                            let shade = if let Some(shade) = fixed_light {
                                shade
                            } else if let Some(n) = fixed_wall_normal {
                                let [grad, ao] = wall_shade(light, ab.unwrap_or(0.) * inv_q, face, wall);
                                light.pattern(n, ao, grad)
                            } else {
                                let n = np.unwrap().map(|c| c * inv_q);
                                let len = dot(n, n).sqrt().max(1e-12);
                                light.pattern(n.map(|v| v / len), 0., 1.)
                            };
                            *px = textured(image, [(u * inv_q) as f32, (v * inv_q) as f32], shade, alpha);
                        }
                        z += zx;
                        q += qx;
                        u += ux;
                        v += vx;
                        if let (Some(ab), Some([_, ax, _])) = (&mut ab, above_plane) {
                            *ab += ax;
                        }
                        if let (Some(np), Some(pl)) = (&mut np, normal_planes) {
                            for k in 0..3 {
                                np[k] += pl[k][1];
                            }
                        }
                    }
                });
            });
        }
    }
}

/// A pixel of an image with the light and the opacity of a building.
fn textured(image: &StyleImage, at: [f32; 2], [red, green, blue]: [f32; 3], alpha: u8) -> Pixel {
    let [r, g, b, a] = render::pattern::sample_fill(image, at).map(|v| v * f32::from(alpha));
    [r * red, g * green, b * blue, a].map(|v| v.round() as u8)
}

#[expect(clippy::too_many_arguments)]
fn paint_building(
    strip: Strip,
    depth: &mut [f32],
    surface: &mut [Pixel],
    mesh: &render::ExtrusionMesh,
    spans: &Spans,
    tilt: TileCamera,
    light: &render::ExtrusionLight,
    wall: [f64; 3],
) {
    let rows = mesh.rows.packed();
    for (shape, face) in rows.as_chunks::<3>().0.iter().enumerate() {
        if spans.misses(shape, strip) {
            continue;
        }
        let [a, _, c] = *face;
        let base = a[3].to_le_bytes();
        let color = [0, 1, 2].map(|k| f32::from(base[k]) / 255.);
        // A wall has the same normal everywhere.
        let upright = (c[0] == super::WALL_TAG).then(|| (wall_normal(face), f64::from(point(a)[2])));
        for tri in extrusion_triangles(face) {
            let rgb: [Pixel; 3] = std::array::from_fn(|i| {
                let (normal, shade, grad) = if let Some((normal, z)) = upright {
                    let above = f64::from(point(tri[i])[2]) - z;
                    let [grad, shade] = wall_shade(light, above, face, wall);
                    (normal, shade, grad)
                } else {
                    (roof_normal(face, i), 0., 1.)
                };
                let rgb = light.surface(color, normal, shade, grad);
                let mut rgba = base;
                for k in 0..3 {
                    rgba[k] = (rgb[k] * f32::from(base[3]) + 0.5) as u8;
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
                    // The WebGPU surface uses linear screen-space interpolation.
                    shade(strip, depth, surface, points, colors);
                    n = 0;
                }
            });
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod proptests {
    use super::*;
    use proptest::prelude::*;

    const SIZE: [usize; 2] = [37, 11];

    fn pixel() -> impl Strategy<Value = Pixel> {
        (any::<[u8; 3]>(), prop_oneof![Just(0), Just(255), any::<u8>()])
            .prop_map(|(rgb, a)| [rgb[0].min(a), rgb[1].min(a), rgb[2].min(a), a])
    }

    fn corner() -> impl Strategy<Value = Point> {
        // Steep and nearly level faces, also beyond the picture.
        (-20f32..60., -10f32..20., prop_oneof![0f32..1., 0.5f32..0.50001]).prop_map(|(x, y, z)| [x, y, z])
    }

    proptest! {
        #[test]
        fn surfaces_blend_like_single_pixels(
            pixels in prop::collection::vec((pixel(), pixel()), 0..40), even in any::<bool>(),
        ) {
            // Runs of opaque pixels have their own path.
            let (mut output, surface): (Vec<_>, Vec<_>) =
                pixels.into_iter().map(|(d, s)| ([d[0], d[1], d[2], if even { 255 } else { d[3] }], s)).unzip();
            let mut expected = output.clone();
            for (d, &s) in expected.iter_mut().zip(&surface).filter(|(_, s)| s[3] > 0) {
                over(d, s);
            }
            blend_surface(&mut output, &surface);
            prop_assert_eq!(output, expected);
        }

        #[test]
        fn shaded_triangles_match_single_pixels(
            faces in prop::collection::vec((prop::array::uniform3(corner()),
                prop::array::uniform3(prop::array::uniform4(0f64..=255.)), any::<bool>()), 1..5),
        ) {
            let [w, h] = SIZE;
            let (mut depth, mut surface) = (vec![f32::INFINITY; w * h], vec![[0; 4]; w * h]);
            let (mut nearest, mut expected) = (depth.clone(), surface.clone());
            for (p, colors, even) in faces {
                let colors = if even { [colors[0]; 3] } else { colors };
                shade(Strip::whole(SIZE), &mut depth, &mut surface, p, colors);
                let v = p.map(|p| p.map(f64::from));
                let [[ax, ay], [bx, by]] = [1, 2].map(|k| [v[k][0] - v[0][0], v[k][1] - v[0][1]]);
                let area = ax * by - ay * bx;
                let plane = |c: [f64; 3]| {
                    let (a, b) = (c[1] - c[0], c[2] - c[0]);
                    [c[0], (a * by - b * ay) / area, (b * ax - a * bx) / area]
                };
                let z = plane(v.map(|v| v[2]));
                let color: [_; 4] = std::array::from_fn(|k| plane(colors.map(|c| c[k])));
                for_each_run_in([0, 0, w, h], v.map(|[x, y, _]| [x, y]), |y, x0, x1| {
                    let (dx, dy) = (x0 as f64 + 0.5 - v[0][0], y as f64 + 0.5 - v[0][1]);
                    for x in x0..x1 {
                        let (i, k) = (y * w + x, (x - x0) as f64);
                        let at = (z[0] + z[1] * dx + z[2] * dy + z[1] * k) as f32;
                        if at < nearest[i] {
                            nearest[i] = at;
                            expected[i] = color.map(|[c, x, y]| {
                                if even {
                                    (c + 0.5) as u8
                                } else {
                                    ((c + x * dx + y * dy) as f32 + 0.5 + x as f32 * k as f32) as u8
                                }
                            });
                        }
                    }
                });
            }
            prop_assert_eq!(depth, nearest);
            prop_assert_eq!(surface, expected);
        }

        #[test]
        fn globe_faces_match_single_pixels(
            faces in prop::collection::vec((prop::array::uniform3(corner()), prop::array::uniform3(0.2f64..3.),
                any::<[[u8; 6]; 3]>(), prop::array::uniform3(prop::array::uniform3(-1f64..1.)),
                any::<[u8; 4]>(), any::<[bool; 3]>()), 1..4),
        ) {
            let [w, h] = SIZE;
            let renderer = Renderer::new(r#"{"version":8,"sources":{},"layers":[]}"#, View::tile(0, 0, 0, 256)).unwrap();
            let light = render::ExtrusionLight::new(None, &renderer.ctx_for(&renderer.transform));
            let (mut depth, mut surface) = (vec![f32::INFINITY; w * h], vec![[0; 4]; w * h]);
            let (mut nearest, mut expected) = (depth.clone(), surface.clone());
            for (p, per_w, mut bytes, mut sun, color, [level, parallel, plain]) in faces {
                // Walls have one normal, and a small face has one sun and one shade too.
                for k in 1..3 {
                    if level {
                        bytes[k] = [&bytes[0][..3], &bytes[k][3..]].concat().try_into().unwrap();
                    }
                    if plain {
                        bytes[k] = [&bytes[k][..4], &bytes[0][4..]].concat().try_into().unwrap();
                    }
                    if parallel {
                        sun[k] = sun[0];
                    }
                }
                let color = [color[0].min(color[3]), color[1].min(color[3]), color[2].min(color[3]), color[3]];
                let vertices = bytes.map(|b| {
                    let normal = u32::from_le_bytes([b[0], b[1], b[2], 0]);
                    [0, 0, 0, u32::from_le_bytes(color), normal, u32::from_le_bytes([b[4], b[5], 0, 0])]
                });
                let weights = [0, 1, 2].map(|i| std::array::from_fn(|k| if i == k { per_w[i] } else { 0. }));
                GlobeRaster { strip: Strip::whole(SIZE), depth: &mut depth, surface: &mut surface, pick_rows: 0, light }
                    .paint(p, weights, vertices, sun, None);
                let rgb = [0, 1, 2].map(|k| f32::from(color[k]) / f32::from(color[3].max(1)));
                rasterize(Strip::whole(SIZE), &mut nearest, p, |i, _, b| {
                    let w: [f64; 3] = std::array::from_fn(|k| b[k] * per_w[k]);
                    let w = w.map(|v| v / w.iter().sum::<f64>());
                    let mix = |v: [f64; 3]| dot(w, v);
                    let n: [f64; 3] =
                        std::array::from_fn(|k| mix(bytes.map(|b| f64::from(b[k] as i8) / 127.)));
                    let length = dot(n, n).sqrt().max(1e-12);
                    let light = light.with_direction(std::array::from_fn(|k| mix(sun.map(|v| v[k]))));
                    let [grad, ao] = [4, 5].map(|k| mix(bytes.map(|b| f64::from(b[k]) / 255.)));
                    let [r, g, b] = light
                        .surface(rgb, n.map(|v| v / length), ao, grad)
                        .map(|v| (v * f32::from(color[3])).round() as u8);
                    expected[i] = [r, g, b, color[3]];
                });
            }
            // The planes and the barycentric weights round differently in the last bits.
            for (i, (a, b)) in surface.iter().zip(&expected).enumerate() {
                prop_assert!((0..4).all(|k| a[k].abs_diff(b[k]) <= 1), "{} {:?} {:?}", i, a, b);
            }
            for (a, b) in depth.iter().zip(&nearest) {
                prop_assert!(a == b || (a - b).abs() < 1e-4, "{} {}", a, b);
            }
        }
    }
}
