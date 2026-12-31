//! Prototype: textured triangles in output pixels for a GPU.
use super::*;
use crate::render::dem::DemTile;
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
            Self::Heights(dem) => return dem.dem.rows(),
        };
        (level.w, level.h, &level.px)
    }
}

/// Triangles with one texture.
pub(crate) struct Picture {
    pub(crate) pixels: Pixels,
    pub(crate) nearest: bool,
    /// The place in output pixels, and `[u, v, 1] / w`.
    pub(crate) vertices: Vec<[f32; 5]>,
    /// What else the shader needs of the tile.
    pub(crate) place: [f32; 2],
    /// The tile, if others own a part of its pixels.
    pub(crate) owner: Option<RenderTile>,
}

impl Picture {
    /// Whether a part may lie in an output of this size.
    pub(crate) fn shows(&self, (w, h): (usize, usize)) -> bool {
        [w, h].into_iter().enumerate().all(|(k, size)| {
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

    /// The triangles of a quad, one picture for each level of the texture that they need.
    pub(crate) fn pictures(
        &self,
        ctx: &Ctx,
        quad: &Quad,
        texture: &Rc<Texture>,
        owner: Option<RenderTile>,
    ) -> Vec<Picture> {
        let (g, vertices) = quad.vertices(ctx);
        let (w, h) = texture.size();
        // Like the CPU, both triangles of a plain tile use the level of the first one.
        let plain = g == 1 && quad.warp == [0., 0., 1.];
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
                let vertices = triangle.map(vertex);
                match out.iter_mut().find(same) {
                    Some(picture) => picture.vertices.extend(vertices),
                    None => out.push(Picture {
                        pixels: Pixels::Image(Rc::clone(texture), level),
                        nearest,
                        vertices: vertices.into(),
                        place: [0.; 2],
                        owner,
                    }),
                }
            }
        }
        out
    }
}
