//! Select the texture level and fade for each triangle of a raster quad.
use super::*;
use crate::render::gpu::picture::{Picture, Pixels, Under};
use std::rc::Rc;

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

    /// The triangles of a quad, one picture for each level of the texture that they need.
    pub(crate) fn pictures(
        &self,
        ctx: &Ctx,
        quad: &Quad,
        texture: &Rc<Texture>,
        fade: Option<&ParentFade>,
        owner: Option<RenderTile>,
    ) -> Vec<Picture> {
        let (g, vertices) = quad.vertices(ctx);
        let (w, h) = texture.size();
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
                    }),
                }
            }
        }
        out
    }
}
