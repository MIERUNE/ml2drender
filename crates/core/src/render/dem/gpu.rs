//! Prototype: hillshade and color relief for a GPU.
use super::*;
use crate::render::raster_layer::gpu::{Picture, Pixels};
use std::rc::Rc;

impl Dem {
    /// The side, twice, and the encoded elevations.
    pub(crate) fn rows(&self) -> (usize, usize, &[[u8; 4]]) {
        (self.stride, self.stride, &self.data)
    }
}

/// The two triangles of a tile.
fn picture(
    ctx: &Ctx,
    tile: &RenderTile,
    pixels: Pixels,
    filter: Filter,
    place: [f32; 2],
    owner: Option<RenderTile>,
) -> Picture {
    if let Some(globe) = ctx.globe {
        return Picture {
            under: None,
            pixels,
            nearest: filter == Filter::Nearest,
            vertices: Vec::new(),
            place,
            owner,
            globe: Some(globe.numbers(tile, [0.; 2])),
            flat: Some(crate::render::gpu::placement(ctx, tile, [0.; 2])),
        };
    }
    let (points, uv) = quad_geometry(ctx, tile);
    let vertex = |i: usize| [points[i][0] as f32, points[i][1] as f32, uv[i][0], uv[i][1], 1.];
    Picture {
        under: None,
        pixels,
        nearest: filter == Filter::Nearest,
        vertices: [1, 0, 2, 1, 2, 3].map(vertex).into(),
        place,
        owner,
        globe: None,
        flat: None,
    }
}

impl HillshadeParams {
    /// In the order that the shader reads. Coarser tiles than those of `zoom` look as steep as these.
    pub(crate) fn numbers(&self, zoom: Option<u8>) -> Vec<f32> {
        let mut out = vec![
            f32::from(self.method),
            self.exaggeration,
            self.azimuth,
            self.base,
            self.base_max,
            self.lights.len() as f32,
        ];
        out.extend(self.accent);
        for ((light, shadow), highlight) in self.lights.iter().zip(&self.shadows).zip(&self.highlights) {
            out.extend([light, shadow, highlight].into_iter().flatten());
        }
        out.push(zoom.map_or(-1., f32::from));
        out
    }

    pub(crate) fn picture(
        &self,
        ctx: &Ctx,
        tile: &RenderTile,
        dem: &Rc<DemTile>,
        owner: Option<RenderTile>,
    ) -> Picture {
        let zoom = f64::from(tile.canonical.z);
        let identity = ctx.transform.identity;
        // The top of the tile and its height in the Mercator square, from which the latitude follows.
        let height = 0.5f64.powi(tile.canonical.z.into());
        let place = if identity { [0.; 2] } else { [(f64::from(tile.canonical.y) * height) as f32, height as f32] };
        picture(ctx, tile, Pixels::Slopes(Rc::clone(dem), zoom, identity), self.filter, place, owner)
    }
}

impl ColorRamp {
    /// In the order that the shader reads.
    pub(crate) fn numbers(&self, dem: &Dem) -> Vec<f32> {
        let mut out = dem.unpack.to_vec();
        out.extend([self.opacity, self.elevations.len() as f32]);
        out.extend(&self.elevations);
        out.extend(self.colors.iter().flatten().map(|&c| f32::from(c) / 255.));
        out
    }

    pub(crate) fn picture(
        &self,
        ctx: &Ctx,
        tile: &RenderTile,
        dem: &Rc<DemTile>,
        owner: Option<RenderTile>,
    ) -> Picture {
        picture(ctx, tile, Pixels::Heights(Rc::clone(dem)), self.filter, [0.; 2], owner)
    }
}
