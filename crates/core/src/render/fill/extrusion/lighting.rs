//! Ground-space mesh for cast shadows and contact darkening.
use super::Vertex;
pub(crate) use crate::render::lighting::LightParams as ExtrusionLight;

impl ExtrusionLight {
    // Only whether to build casters matters for mesh reuse.
    pub(super) fn geometry_light(&self) -> Self {
        Self { shadow_intensity: if self.shadow_intensity > 0. { 1. } else { 0. }, ..*self }
    }

    pub(crate) fn ground_shares(&self) -> [[f32; 3]; 2] {
        [self.ground_dir_share, self.ground_amb_share]
    }

    pub(crate) fn sun(&self) -> [f64; 2] {
        if self.shadow_intensity > 0. { self.shadow_xy.map(|v| v * self.tan_polar) } else { [0.; 2] }
    }
}

// Units of a tile on the flat map, before rotation and draping. The GPU takes
// the maximum darkness so overlaps and shared edges never stack.
#[derive(Default)]
pub(crate) struct Effects {
    pub(crate) shadows: Vec<[u32; 4]>,
    pub(crate) contacts: Vec<[u32; 4]>,
}

impl Effects {
    /// Points with their heights in meters. The shader casts them to the ground.
    pub(super) fn cast(&mut self, points: [Vertex; 3], alpha: f64) {
        self.shadows.extend(points.map(|[x, y, h]| [x, y, h.max(0.), alpha].map(|v| (v as f32).to_bits())));
    }

    pub(super) fn contact(&mut self, a: [f64; 2], b: [f64; 2], base: f64, height: f64, alpha: f64) {
        let (x, y) = (b[0] - a[0], b[1] - a[1]);
        let len = x.hypot(y);
        if len < 1e-9 {
            return;
        }
        // Two 16-byte records per wall. The vertex shader expands both strips
        // and the twelve sectors at the first endpoint in the same mask pass.
        // Keep the emitter height and base so radius changes need no new vertices.
        let pack = |row: [f64; 4]| row.map(|v| (v as f32).to_bits());
        self.contacts.push(pack([a[0], a[1], b[0], b[1]]));
        self.contacts.push(pack([base, height - base, 0., alpha]));
    }
}
