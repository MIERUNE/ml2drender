//! Select the texture level and fade for each triangle of a raster quad.
use super::*;
use crate::render::gpu::picture::{Picture, Pixels, Under};
use std::sync::Arc;

use crate::render::{globe::GlobeCamera, gpu::placement};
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

    /// A tilted tile can span several mip levels. Select the child and fading
    /// parent independently, using the same neighboring pixels as the CPU.
    pub(crate) fn projected_tiles(
        &self,
        warp: &crate::reproject::Warp,
        tiles: &[(TileId, &Arc<Texture>)],
        fades: &crate::hash::HashMap<TileId, ParentFade>,
        bytes: &mut Vec<u8>,
    ) -> (Vec<Picture>, Vec<[usize; 4]>) {
        let [w, h] = warp.size;
        let mut samples = crate::render::direct::GpuSamples::new(bytes, warp);
        let grid = DirectTiles::build(tiles, |&tex| tex);
        let mut cursor = TileCursor::new();
        let mut clips = Vec::new();
        let mut pictures = Vec::new();
        let mut ids = crate::hash::HashMap::default();
        // Most scanline runs use one tile and one pair of mip levels.
        let mut last = None;
        let [mut prev, mut curr, mut next] = std::array::from_fn(|_| Vec::with_capacity(w));
        warp.fill_inner_world_row(0, &mut curr);
        for row in 0..h {
            if row + 1 < h {
                warp.fill_inner_world_row(row + 1, &mut next);
            }
            for (col, &p) in curr.iter().enumerate() {
                let Some((x, y)) = world_unit(p, false) else { continue };
                let Some(hit) = cursor.resolve(&grid, x, y, |id, tex| (tex, fades.get(&id))) else { continue };
                let (texture, fade) = hit.value;
                let sample = |tex: &Texture, scale| {
                    let rho2 =
                        super::sampling::globe_pixel_rho2(row, col, w, p, &prev, &curr, &next, row + 1 < h, scale, tex);
                    let (level, filter) = tex.level_index_from_rho2(self.mag, Filter::Linear, rho2);
                    (level, filter == Filter::Nearest)
                };
                let child = sample(texture, hit.scale);
                let parent = fade.map(|f| sample(&f.tex, (1u32 << f.parent_id.z) as f64));
                let key = (hit.id, child, parent);
                let id = if let Some((previous, id)) = last
                    && previous == key
                {
                    id
                } else {
                    let id = *ids.entry(key).or_insert_with(|| {
                        let under = fade.zip(parent).and_then(|(f, (level, nearest))| {
                            let [scale, x, y] = f.part(&hit.id)?;
                            Some(Under {
                                pixels: Pixels::Image(Arc::clone(&f.tex), level),
                                nearest,
                                place: [scale as f32, x as f32, y as f32, f.t],
                            })
                        });
                        clips.push([w, h, 0, 0]);
                        pictures.push(Picture {
                            pixels: Pixels::Image(Arc::clone(texture), child.0),
                            nearest: child.1,
                            under,
                            vertices: Vec::new(),
                            place: [0.; 2],
                            owner: None,
                            globe: None,
                            flat: None,
                        });
                        pictures.len() - 1
                    });
                    last = Some((key, id));
                    id
                };
                samples.set(row * w + col, id, hit.uv(), &mut clips[id]);
            }
            std::mem::swap(&mut prev, &mut curr);
            std::mem::swap(&mut curr, &mut next);
        }
        (pictures, clips)
    }

    /// Projected images may cross the antimeridian or use different mip levels in a single quad.
    pub(crate) fn projected_image(
        &self,
        warp: &crate::reproject::Warp,
        coordinates: &[P; 4],
        texture: &Arc<Texture>,
        bytes: &mut Vec<u8>,
    ) -> (Vec<Picture>, Vec<[usize; 4]>) {
        let [w, h] = warp.size;
        let corners = coordinates.map(|[x, y]| [crate::tile::mercator_x(x), crate::tile::mercator_y(y)]);
        let start = bytes.len();
        let mut samples = crate::render::direct::GpuSamples::new(bytes, warp);
        let mut clips = Vec::new();
        let mut pictures: Vec<Picture> = Vec::new();
        super::projected::image_samples(warp, corners, crate::image_warp(&corners), texture, |i, u, v, lambda| {
            let (level, filter) = texture.level_index(self.mag, Filter::Linear, lambda);
            let nearest = filter == Filter::Nearest;
            let id = pictures
                .iter()
                .position(|p| p.nearest == nearest && matches!(p.pixels, Pixels::Image(_, l) if l == level))
                .unwrap_or_else(|| {
                    clips.push([w, h, 0, 0]);
                    pictures.push(Picture {
                        pixels: Pixels::Image(Arc::clone(texture), level),
                        nearest,
                        vertices: Vec::new(),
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
    pub(crate) fn picture_on(&self, ctx: &Ctx, globe: &GlobeCamera, quad: &Quad, texture: &Arc<Texture>) -> Picture {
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
            pixels: Pixels::Image(Arc::clone(texture), level),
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
        texture: &Arc<Texture>,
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
                    Some(Under { pixels: Pixels::Image(Arc::clone(&fade.tex), level), nearest, place })
                }),
                pixels: Pixels::Image(Arc::clone(texture), level),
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
                                pixels: Pixels::Image(Arc::clone(&fade.tex), level),
                                nearest: filter == Filter::Nearest,
                                place: [scale as f32, x as f32, y as f32, fade.t],
                            }
                        }),
                        pixels: Pixels::Image(Arc::clone(texture), level),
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
