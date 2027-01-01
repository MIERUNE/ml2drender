//! GPU uniforms and tile coordinates for slopes.
use super::*;
use crate::render::dem::gpu::picture;
use crate::render::gpu::picture::{Picture, Pixels};

impl HillshadeParams {
    /// In the order that the shader reads.
    pub(in crate::render::dem) fn numbers(&self, zoom: Option<u8>) -> Vec<f32> {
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

    pub(in crate::render::dem) fn picture(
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
