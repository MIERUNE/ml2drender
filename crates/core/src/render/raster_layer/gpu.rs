//! Prototype: textured triangles in output pixels for a GPU.
use super::*;
use crate::render::dem::DemTile;
use crate::render::{
    globe::{GlobeCamera, NUMBERS},
    gpu::placement,
};
use std::rc::Rc;

/// Where the pixels of a texture come from. Clones keep them alive, so that a new one never takes the
/// address of one that the consumer holds.
#[derive(Clone)]
pub(crate) enum Pixels {
    /// A level of an image.
    Image(Rc<Texture>, usize),
    /// The slopes of an elevation tile.
    Slopes(Rc<DemTile>, f64, bool),
    /// The encoded elevations with their border.
    Heights(Rc<DemTile>),
}

impl Pixels {
    pub(crate) fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Image(a, i), Self::Image(b, j)) => Rc::ptr_eq(a, b) && i == j,
            (Self::Slopes(a, ..), Self::Slopes(b, ..)) | (Self::Heights(a), Self::Heights(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// The width, the height and the rows.
    pub(crate) fn read(&self) -> (usize, usize, &[[u8; 4]]) {
        let level = match self {
            Self::Image(texture, level) => texture.mip_level(*level),
            Self::Slopes(dem, zoom, identity) => dem.slopes(*zoom, *identity).mip_level(0),
            Self::Heights(dem) => return dem.elevations().rows(),
        };
        (level.w, level.h, &level.px)
    }
}

/// The parent that shows below a new tile.
pub(crate) struct Under {
    pub(crate) pixels: Pixels,
    pub(crate) nearest: bool,
    /// The part of the parent: its scale and corner. Then how much of the child shows.
    pub(crate) place: [f32; 4],
}

/// Triangles with one texture.
pub(crate) struct Picture {
    pub(crate) pixels: Pixels,
    pub(crate) nearest: bool,
    /// The place in output pixels, or in tile units on a globe, and `[u, v, 1] / w`.
    pub(crate) vertices: Vec<[f32; 5]>,
    /// What else the shader needs of the tile.
    pub(crate) place: [f32; 2],
    pub(crate) under: Option<Under>,
    /// The tile, if others own a part of its pixels.
    pub(crate) owner: Option<RenderTile>,
    /// What the shader needs to put vertices on a globe, or to make those of a tile there if there are none.
    pub(crate) globe: Option<[f32; NUMBERS]>,
    /// Where that tile is on the flat map, like `TileShapes`.
    pub(crate) flat: Option<([f64; 2], [f64; 4])>,
}

impl Picture {
    /// Whether a part may lie in an output of this size.
    pub(crate) fn shows(&self, (w, h): (usize, usize)) -> bool {
        self.globe.is_some()
            || [w, h].into_iter().enumerate().all(|(k, size)| {
                self.vertices.iter().any(|v| v[k] > 0.) && self.vertices.iter().any(|v| v[k] < size as f32)
            })
    }
}

fn vertex(([x, y], [u, v, q]): (P, [f32; 3])) -> [f32; 5] {
    [x as f32, y as f32, u, v, q]
}

impl RasterParams {
    /// In the order that the shader reads.
    pub(crate) fn numbers(&self) -> Vec<f32> {
        let range = self.brightness_high - self.brightness_low;
        let [a, b, c] = self.spin;
        vec![self.opacity, self.brightness_low, range, self.saturation, self.contrast, a, b, c]
    }

    /// Projected images may cross the antimeridian or use different mip levels in a single quad.
    pub(crate) fn projected_image(
        &self,
        warp: &crate::reproject::Warp,
        coordinates: &[P; 4],
        texture: &Rc<Texture>,
        bytes: &mut Vec<u8>,
    ) -> (Vec<Picture>, Vec<[usize; 4]>) {
        let [w, h] = warp.size;
        let corners = coordinates.map(|[x, y]| [crate::tile::mercator_x(x), crate::tile::mercator_y(y)]);
        let start = bytes.len();
        let mut samples = crate::render::direct::GpuSamples::new(bytes, warp);
        let mut clips = Vec::new();
        let mut pictures: Vec<Picture> = Vec::new();
        image_samples(warp, corners, crate::image_warp(&corners), texture, |i, u, v, lambda| {
            let (level, filter) = texture.level_index(self.mag, Filter::Linear, lambda);
            let nearest = filter == Filter::Nearest;
            let id = pictures
                .iter()
                .position(|p| p.nearest == nearest && matches!(p.pixels, Pixels::Image(_, l) if l == level))
                .unwrap_or_else(|| {
                    clips.push([w, h, 0, 0]);
                    pictures.push(Picture {
                        pixels: Pixels::Image(Rc::clone(texture), level),
                        nearest,
                        vertices: [[0., 0.], [1., 0.], [0., 1.], [0., 1.], [1., 0.], [1., 1.]]
                            .map(|[x, y]| [0., 0., x, y, 1.])
                            .into(),
                        place: [0.; 2],
                        under: None,
                        owner: None,
                        globe: None,
                        flat: None,
                    });
                    pictures.len() - 1
                });
            samples.set(i, id, (u, v), &mut clips[id]);
        });
        if pictures.is_empty() {
            bytes.truncate(start);
        }
        (pictures, clips)
    }

    /// The triangles of a quad, one picture for each level of the texture that they need.
    /// The level of a texture in the middle of a tile on a globe, of which it shows a part of this
    /// side, and whether to read single texels.
    fn level_on(&self, ctx: &Ctx, tile: &RenderTile, texture: &Texture, part: f64) -> (usize, bool) {
        let side = ctx.tile_px(tile) * ctx.transform.pixel_ratio;
        let (w, h) = texture.size();
        let lambda = (w.max(h) as f64 * part / side).log2() as f32;
        let (level, filter) = texture.level_index(self.mag, Filter::Linear, lambda);
        (level, filter == Filter::Nearest)
    }

    /// An image on a globe, cut into a mesh that stays while the camera moves.
    pub(crate) fn picture_on(&self, ctx: &Ctx, globe: &GlobeCamera, quad: &Quad, texture: &Rc<Texture>) -> Picture {
        let (low, high) = quad.corners.iter().fold(([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]), |(low, high), p| {
            ([low[0].min(p[0]), low[1].min(p[1])], [high[0].max(p[0]), high[1].max(p[1])])
        });
        let side = (high[0] - low[0]).max(high[1] - low[1]) / EXTENT;
        let count = 2f64.powi(quad.tile.canonical.z.into());
        let middle = (f64::from(quad.tile.canonical.x) + (low[0] + high[0]) / 2. / EXTENT) / count;
        let nearest = (ctx.transform.center[0] / ctx.transform.world_size - middle).round() as i32;
        let wrap = if globe.globeness == 0. { quad.tile.wrap } else { nearest };
        let overscaled_z = quad.tile.canonical.z.max(ctx.transform.zoom.max(0.) as u8);
        let tile = RenderTile { wrap, overscaled_z, ..quad.tile };
        let n = (f64::from(globe.grid(&tile).cells) * side).ceil().clamp(if quad.subdivided { 16. } else { 1. }, 128.);
        let mut vertices = Vec::with_capacity((n * n) as usize * 6);
        for (y, x) in (0..n as usize).flat_map(|y| (0..n as usize).map(move |x| (y, x))) {
            let corner = |dx, dy| vertex(quad.at([(x + dx) as f64 / n, (y + dy) as f64 / n]));
            let [a, b, c, d] = [corner(0, 0), corner(1, 0), corner(0, 1), corner(1, 1)];
            vertices.extend([b, a, c, b, c, d]);
        }
        let (level, nearest) = self.level_on(ctx, &tile, texture, 1. / side);
        let mut numbers = globe.numbers(&tile, [0.; 2]);
        // An image of the world may go on beyond its edge.
        numbers[27] = 1.;
        globe.set_end(&mut numbers, &tile, [low[0], high[0]]);
        Picture {
            pixels: Pixels::Image(Rc::clone(texture), level),
            nearest,
            vertices,
            place: [0.; 2],
            under: None,
            owner: None,
            globe: Some(numbers),
            flat: Some(placement(ctx, &tile, [0.; 2])),
        }
    }

    /// The triangles of a quad, one picture for each level of the texture that they need.
    pub(crate) fn pictures(
        &self,
        ctx: &Ctx,
        quad: &Quad,
        texture: &Rc<Texture>,
        fade: Option<&ParentFade>,
        owner: Option<RenderTile>,
    ) -> Vec<Picture> {
        let (w, h) = texture.size();
        if ctx.globe.is_some() || ctx.transform.is_projected() {
            let (level, nearest) = self.level_on(ctx, &quad.tile, texture, 1.);
            return vec![Picture {
                under: fade.and_then(|fade| {
                    let [scale, x, y] = fade.part(&quad.tile.canonical)?;
                    let (level, nearest) = self.level_on(ctx, &quad.tile, &fade.tex, scale);
                    let place = [scale as f32, x as f32, y as f32, fade.t];
                    Some(Under { pixels: Pixels::Image(Rc::clone(&fade.tex), level), nearest, place })
                }),
                pixels: Pixels::Image(Rc::clone(texture), level),
                nearest,
                vertices: Vec::new(),
                place: [0.; 2],
                owner,
                globe: ctx.globe.map(|globe| globe.numbers(&quad.tile, [0.; 2])),
                flat: ctx.globe.map(|_| placement(ctx, &quad.tile, [0.; 2])),
            }];
        }
        let (g, vertices) = quad.vertices(ctx);
        // Like the CPU, both triangles of a plain tile use the level of the first one.
        let plain = g == 1 && quad.warp == [0., 0., 1.];
        let fade = fade.and_then(|fade| Some((fade, fade.part(&quad.tile.canonical)?)));
        let mut shared = None;
        let mut out: Vec<Picture> = Vec::new();
        for first in (0..g).flat_map(|y| (0..g).map(move |x| y * (g + 1) + x)) {
            let corners = [first, first + 1, first + g + 1, first + g + 2];
            for triangle in [[1, 0, 2], [1, 2, 3]].map(|t| t.map(|i| vertices[corners[i]])) {
                let own = || mip_lambda(triangle.map(|v| v.0), triangle.map(|v| v.1), w as f64, h as f64);
                let lambda = if plain { *shared.get_or_insert_with(own) } else { own() };
                let (level, filter) = texture.level_index(self.mag, Filter::Linear, lambda);
                let nearest = filter == Filter::Nearest;
                let same =
                    |p: &&mut Picture| p.nearest == nearest && matches!(p.pixels, Pixels::Image(_, l) if l == level);
                let rows = triangle.map(vertex);
                match out.iter_mut().find(same) {
                    Some(picture) => picture.vertices.extend(rows),
                    None => out.push(Picture {
                        // A quad of a tile has one level.
                        under: fade.map(|(fade, [scale, x, y])| {
                            let (w, h) = fade.tex.size();
                            let (points, uvs) = (triangle.map(|v| v.0), triangle.map(|v| v.1));
                            let lambda = mip_lambda(points, uvs, w as f64 * scale, h as f64 * scale);
                            let (level, filter) = fade.tex.level_index(self.mag, Filter::Linear, lambda);
                            Under {
                                pixels: Pixels::Image(Rc::clone(&fade.tex), level),
                                nearest: filter == Filter::Nearest,
                                place: [scale as f32, x as f32, y as f32, fade.t],
                            }
                        }),
                        pixels: Pixels::Image(Rc::clone(texture), level),
                        nearest,
                        vertices: rows.into(),
                        place: [0.; 2],
                        owner,
                        globe: None,
                        flat: None,
                    }),
                }
            }
        }
        out
    }
}
