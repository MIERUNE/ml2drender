//! GPU uniforms and tile coordinates for encoded elevations.
use super::*;
use crate::render::dem::gpu::picture;
use crate::render::gpu::picture::{Picture, Pixels};

impl ColorRamp {
    /// In the order that the shader reads.
    pub(in crate::render::dem) fn numbers(&self, dem: &Dem) -> Vec<f32> {
        let mut out = dem.unpack.to_vec();
        out.extend([self.opacity, self.elevations.len() as f32]);
        out.extend(&self.elevations);
        out.extend(self.colors.iter().flatten().map(|&c| f32::from(c) / 255.));
        out
    }

    pub(in crate::render::dem) fn picture(
        &self,
        ctx: &Ctx,
        tile: &RenderTile,
        dem: &Rc<DemTile>,
        owner: Option<RenderTile>,
    ) -> Picture {
        picture(ctx, tile, Pixels::Heights(Rc::clone(dem)), self.filter, [0.; 2], owner)
    }
}
