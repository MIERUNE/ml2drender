//! What the engine must know about a layer type to schedule it: what it needs, how far it paints and
//! what may be reused. How a type draws stays in `render` and `symbol`. Decisions that involve
//! several layers, such as occlusion and frame reuse, stay with their passes and read this table.
use crate::LayerType;

#[derive(Clone, Copy)]
pub(crate) struct LayerTraits {
    /// The renderer draws it. Other layers are skipped, and their sources are not needed.
    pub(crate) drawn: bool,
    /// The CPU paths build hits for it.
    pub(crate) queryable: bool,
    /// Tiles must keep all properties while feature queries are on.
    pub(crate) hit_properties: bool,
    /// Covers an area, unlike markers and labels, which stay whole at the edge of a projection.
    pub(crate) surface: bool,
    /// Can paint into a projected output without a Mercator picture. A raster also needs tiles or an image.
    pub(crate) projects: bool,
    /// Cut to the mask of each tile, so tiles outside the clip can be left out.
    pub(crate) clipped_to_tiles: bool,
    /// Keeps a mesh in the tile's buckets, which can be freed after its last use.
    pub(crate) keeps_mesh: bool,
}

const SKIPPED: LayerTraits = LayerTraits {
    drawn: false,
    queryable: false,
    hit_properties: false,
    surface: true,
    projects: false,
    clipped_to_tiles: false,
    keeps_mesh: false,
};
/// Pixels from a grid or a whole picture.
const PICTURE: LayerTraits = LayerTraits { drawn: true, projects: true, ..SKIPPED };
const MARKER: LayerTraits = LayerTraits { queryable: true, hit_properties: true, surface: false, ..PICTURE };
const MESH: LayerTraits =
    LayerTraits { queryable: true, hit_properties: true, clipped_to_tiles: true, keeps_mesh: true, ..PICTURE };
/// Its shadows leave the tile, so it is not clipped to tiles.
#[cfg(any(feature = "cpu-extrusion", feature = "gpu-prototype"))]
const EXTRUSION: LayerTraits = LayerTraits { queryable: true, hit_properties: true, keeps_mesh: true, ..PICTURE };

pub(crate) const fn traits(ty: &LayerType) -> LayerTraits {
    match ty {
        LayerType::Background
        | LayerType::Raster
        | LayerType::Hillshade
        | LayerType::ColorRelief
        | LayerType::Heatmap => PICTURE,
        LayerType::Circle | LayerType::Symbol => MARKER,
        LayerType::Fill | LayerType::Line => MESH,
        #[cfg(any(feature = "cpu-extrusion", feature = "gpu-prototype"))]
        LayerType::FillExtrusion => EXTRUSION,
        _ => SKIPPED,
    }
}
