//! Pick the same surface that won the layer's depth test. The index holds
//! frame-local vertices and the tilt that was used to present them.
use super::{Bounds, FeatureIndex, LayerIndex, Shape, tile::overlaps};
use crate::gpu::{
    Surface,
    camera::{Drape, GridView, HeightField, Tilt},
};
use std::sync::Arc;

type Triangle = [[f32; 3]; 3];
pub(super) struct Building {
    pub(super) bounds: Bounds,
    surface: Surface,
    tilt: Option<Tilt>,
    range: std::ops::Range<usize>,
}

// Read the projected position, ignoring the packed color or terrain lighting.
fn triangles(rows: &[[u32; 4]]) -> impl Iterator<Item = Triangle> {
    crate::gpu::extrusion_triangles(rows).map(|tri| tri.map(|v| [v[0], v[1], v[2]].map(f32::from_bits)))
}

pub(super) enum Terrain {
    Grid(Arc<HeightField>, Box<GridView>),
    Projected(Vec<Triangle>),
}

impl FeatureIndex {
    pub(crate) fn terrain(&mut self, words: &[[u32; 4]], drape: Option<Drape>) {
        self.drape = drape;
        let triangles =
            words.as_chunks::<3>().0.iter().map(|tri| tri.map(|v| [v[0], v[1], v[2]].map(f32::from_bits))).collect();
        self.terrain = Some(Terrain::Projected(triangles));
    }

    pub(crate) fn grid_terrain(&mut self, grid: Arc<HeightField>, view: GridView, drape: Option<Drape>) {
        self.drape = drape;
        self.terrain = Some(Terrain::Grid(grid, Box::new(view)));
    }

    pub(crate) fn terrain_depth(&self, bounds: Bounds) -> Option<f64> {
        match self.terrain.as_ref()? {
            Terrain::Grid(grid, view) => view.depth(grid, [bounds[0], bounds[1]]),
            Terrain::Projected(tris) => {
                tris.iter().filter_map(|&tri| depth(tri, bounds[0], bounds[1])).min_by(f64::total_cmp)
            }
        }
    }

    // Decide visibility before applying query filters. A hidden building never
    // becomes clickable just because the caller excludes the nearer layer.
    pub(super) fn visible_building(&self, bounds: Bounds, ground: Option<f64>) -> Option<(usize, usize)> {
        let (layer, id, z) = self
            .layers
            .iter()
            .enumerate()
            .filter(|(_, l)| l.info.kind == "fill-extrusion")
            .filter_map(|(i, l)| l.front_building(bounds).map(|(id, z)| (i, id, z)))
            .min_by(|a, b| a.2.total_cmp(&b.2))?;
        if ground.is_some_and(|d| d < z) {
            return None;
        }
        Some((layer, id))
    }
    pub(crate) fn extrusion(
        &mut self,
        surface: &Surface,
        range: std::ops::Range<usize>,
        extent: [[f32; 3]; 2],
        tilt: Option<Tilt>,
    ) {
        let bounds = match tilt {
            Some(p) => p.bounds(extent),
            None => [extent[0][0], extent[0][1], extent[1][0], extent[1][1]].map(f64::from),
        };
        if !overlaps(bounds, self.clip) {
            return;
        }
        let building = Building { bounds, surface: surface.clone(), range, tilt };
        self.active().shapes.push(Shape::Building(Box::new(building)));
    }
}

fn depth(tri: Triangle, x: f64, y: f64) -> Option<f64> {
    let [[ax, ay, az], [bx, by, bz], [cx, cy, cz]] = tri.map(|p| p.map(f64::from));
    let det = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
    let b = ((x - ax) * (cy - ay) - (y - ay) * (cx - ax)) / det;
    let c = ((bx - ax) * (y - ay) - (by - ay) * (x - ax)) / det;
    (b >= 0. && c >= 0. && b + c <= 1.).then_some(az + (bz - az) * b + (cz - az) * c)
}

impl Building {
    fn triangles(&self) -> impl Iterator<Item = Triangle> {
        triangles(&self.surface[self.range.clone()]).flat_map(|tri| {
            // At most two triangles survive clipping against the near plane.
            let mut pair = [tri, tri];
            let mut count = 0;
            if let Some(tilt) = self.tilt {
                tilt.clip(tri, |p| {
                    pair[count / 3][count % 3] = p;
                    count += 1;
                });
            } else {
                count = 3;
            }
            pair.into_iter().take(count / 3)
        })
    }

    pub(super) fn intersects(&self, [x, y, r, b]: Bounds) -> bool {
        if !overlaps(self.bounds, [x, y, r, b]) {
            return false;
        }
        if x == r && y == b {
            return self.triangles().any(|tri| depth(tri, x, y).is_some());
        }
        // Separating axes of the box and of each triangle.
        self.triangles().any(|tri| {
            let p = tri.map(|[x, y, _]| [f64::from(x), f64::from(y)]);
            let edge = |i: usize| {
                let [x, y] = p[i];
                let [u, v] = p[(i + 1) % 3];
                [y - v, u - x]
            };
            [[1., 0.], [0., 1.], edge(0), edge(1), edge(2)].into_iter().all(|[u, v]| {
                let m = (x + r) * 0.5 * u + (y + b) * 0.5 * v;
                let radius = (r - x) * 0.5 * u.abs() + (b - y) * 0.5 * v.abs();
                let proj = p.map(|[x, y]| x * u + y * v - m);
                proj.iter().any(|&f| f <= radius) && proj.iter().any(|&f| f >= -radius)
            })
        })
    }
}

impl LayerIndex {
    fn front_building(&self, bounds: Bounds) -> Option<(usize, f64)> {
        self.candidates(bounds)
            .filter_map(|id| {
                let Shape::Building(building) = &self.shapes[self.records[id].shapes.start] else { return None };
                // A grid cell can cover many small buildings. Reject their
                // individual boxes before projecting any roof or wall.
                if !overlaps(building.bounds, bounds) {
                    return None;
                }
                let z =
                    building.triangles().filter_map(|tri| depth(tri, bounds[0], bounds[1])).min_by(f64::total_cmp)?;
                Some((id, z))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
    }
}
