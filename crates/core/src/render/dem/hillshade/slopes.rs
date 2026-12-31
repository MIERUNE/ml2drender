//! Build the slope texture on demand for CPU shading and GPU upload.
use super::*;

impl Dem {
    /// The `hillshadePrepare` pass: slopes as `(dx, dy)` unorm8, `(dim+2)²` texels.
    pub(super) fn prepare(&self, zoom: f64, identity: bool) -> Texture {
        let size = self.dim + 2;
        let stride = self.stride;
        let u = self.unpack;
        let zoom = zoom as f32;
        let factor = if zoom < 2.0 {
            0.4
        } else if zoom < 4.5 {
            0.35
        } else {
            0.3
        };
        let exaggeration = if zoom < 15.0 { (zoom - 15.0) * factor } else { 0.0 };
        // log2 of the world width in CRS units (40075016.69 m for Mercator, 180 for identity).
        let world_log2 = if identity { 180.0_f32.log2() } else { 25.2562 };
        let scale = self.dim as f32 / (exaggeration + (3.0 + world_log2 - zoom)).exp2();
        let mut r0 = vec![0.0f32; stride];
        let mut r1 = vec![0.0f32; stride];
        let mut r2 = vec![0.0f32; stride];
        let mut px = vec![[0u8; 4]; size * size];
        cfg_select! {
            simd => {
                fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                    crate::render::simd::dem_unpack_row(simd, &self.data[..stride], &mut r0, u);
                    crate::render::simd::dem_unpack_row(simd, &self.data[stride..2 * stride], &mut r1, u);
                    for py in 0..size {
                        let y = py + 2;
                        crate::render::simd::dem_unpack_row(simd, &self.data[y * stride..(y + 1) * stride], &mut r2, u);
                        let out_row = &mut px[py * size..(py + 1) * size];
                        crate::render::simd::dem_slope_row(simd, &r0, &r1, &r2, out_row, scale);
                        std::mem::swap(&mut r0, &mut r1);
                        std::mem::swap(&mut r1, &mut r2);
                    }
                });
            }
            _ => {
                let fill_row = |y: usize, dst: &mut [f32]| {
                    let src = &self.data[y * stride..(y + 1) * stride];
                    for (slot, p) in dst.iter_mut().zip(src) {
                        *slot = p[0] as f32 * u[0] + p[1] as f32 * u[1] + p[2] as f32 * u[2] - u[3];
                    }
                };
                fill_row(0, &mut r0);
                fill_row(1, &mut r1);
                let unorm = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
                for py in 0..size {
                    fill_row(py + 2, &mut r2);
                    let out_row = &mut px[py * size..(py + 1) * size];
                    for (col, slot) in out_row.iter_mut().enumerate() {
                        // Texel (col+1, py+1) of the padded DEM and its eight neighbors.
                        let (a, b, c) = (r0[col], r0[col + 1], r0[col + 2]);
                        let (d, f) = (r1[col], r1[col + 2]);
                        let (g, h, i) = (r2[col], r2[col + 1], r2[col + 2]);
                        let dx = ((c + f + f + i) - (a + d + d + g)) * scale;
                        let dy = ((g + h + h + i) - (a + b + b + c)) * scale;
                        *slot = [unorm(dx / 8.0 + 128.0 / 255.0), unorm(dy / 8.0 + 128.0 / 255.0), 255, 255];
                    }
                    std::mem::swap(&mut r0, &mut r1);
                    std::mem::swap(&mut r1, &mut r2);
                }
            }
        }
        Texture::from_premultiplied(size, size, px, false)
    }
}

impl DemTile {
    /// The hillshade slopes, prepared on first use (`needsHillshadePrepare`).
    pub(crate) fn slopes(&self, zoom: f64, identity: bool) -> &Texture {
        self.slopes.get_or_init(|| match self.filled.get() {
            Some(dem) => dem.prepare(zoom, identity),
            None => self.fill().prepare(zoom, identity),
        })
    }
}
