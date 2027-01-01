//! Textured triangles shared by raster, hillshade and color relief.
use crate::image::Texture;
use crate::render::dem::DemTile;
use crate::tile::RenderTile;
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
    /// The place in output pixels, and `[u, v, 1] / w`.
    pub(crate) vertices: Vec<[f32; 5]>,
    /// What else the shader needs of the tile.
    pub(crate) place: [f32; 2],
    pub(crate) under: Option<Under>,
    /// The tile, if others own a part of its pixels.
    pub(crate) owner: Option<RenderTile>,
    /// What the shader needs to put vertices on a globe, or to make those of a tile there if there are none.
    pub(crate) globe: Option<[f32; crate::render::globe::NUMBERS]>,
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
