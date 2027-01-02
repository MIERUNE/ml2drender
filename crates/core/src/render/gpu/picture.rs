//! Textured triangles shared by raster, hillshade and color relief.
use crate::image::{Level, Texture};
use crate::render::dem::{Dem, DemTile};
use crate::tile::RenderTile;
use std::rc::Rc;
use std::sync::Arc;

/// Where the pixels of a texture come from. Clones keep them alive, so that a new one never takes the
/// address of one that the consumer holds.
#[derive(Clone)]
pub(crate) enum Pixels {
    /// A level of an image.
    Image(Arc<Texture>, usize),
    /// An image whose smaller levels the GPU makes, for shaders that choose one for each pixel.
    Mipped(Arc<Texture>),
    /// The slopes of an elevation tile.
    Slopes(Rc<DemTile>, f64, bool),
    /// The encoded elevations with their border.
    Heights(Rc<DemTile>),
}

impl Pixels {
    /// All levels of an image. The image of a source of its own has only one.
    pub(crate) fn all_levels(texture: &Arc<Texture>) -> Self {
        if texture.max_mip > 0 { Self::Mipped(Arc::clone(texture)) } else { Self::Image(Arc::clone(texture), 0) }
    }

    pub(crate) fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Image(a, i), Self::Image(b, j)) => Arc::ptr_eq(a, b) && i == j,
            (Self::Mipped(a), Self::Mipped(b)) => Arc::ptr_eq(a, b),
            (Self::Slopes(a, ..), Self::Slopes(b, ..)) | (Self::Heights(a), Self::Heights(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }

    pub(crate) fn upload(&self) -> Upload {
        match self {
            Self::Image(texture, level) => Upload::Level(Arc::clone(texture.stored_level(*level))),
            Self::Mipped(texture) => Upload::Level(Arc::clone(texture.stored_level(0))),
            Self::Slopes(dem, zoom, identity) => {
                Upload::Level(Arc::clone(dem.slopes(*zoom, *identity).stored_level(0)))
            }
            Self::Heights(dem) => Upload::Heights(Arc::clone(dem.shared_elevations())),
        }
    }
}

/// Keep the uploaded rows alive without retaining a tile's neighbors or other mip levels.
pub(crate) enum Upload {
    Level(Arc<Level>),
    Heights(Arc<Dem>),
}

impl Upload {
    pub(crate) fn read(&self) -> (usize, usize, &[[u8; 4]]) {
        match self {
            Self::Level(level) => (level.w, level.h, &level.px),
            Self::Heights(dem) => dem.rows(),
        }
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
