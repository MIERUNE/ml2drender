//! Pick the same surface that won the layer's depth test. The index holds
//! projected triangles or the height field and camera, independent of later camera changes and GPU buffers.
use super::{Bounds, FeatureIndex, LayerIndex, Shape};
use crate::gpu::camera::{Drape, GridView, HeightField};
use std::sync::Arc;

type Triangle = [[f32; 3]; 3];
pub(super) struct Building {
    pub(super) bounds: Bounds,
    triangles: Vec<Triangle>,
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
    pub(crate) fn extrusion(&mut self, words: &[[u32; 4]]) {
        let mut bounds = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        let triangles = words
            .as_chunks::<3>()
            .0
            .iter()
            .map(|tri| {
                [0, 1, 2].map(|i| {
                    let [x, y, z, _] = tri[i].map(f32::from_bits);
                    bounds[0] = bounds[0].min(x.into());
                    bounds[1] = bounds[1].min(y.into());
                    bounds[2] = bounds[2].max(x.into());
                    bounds[3] = bounds[3].max(y.into());
                    [x, y, z]
                })
            })
            .collect::<Vec<_>>();
        if !triangles.is_empty() {
            self.active().shapes.push(Shape::Building(Box::new(Building { bounds, triangles })));
        }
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
    pub(super) fn intersects(&self, [x, y, r, b]: Bounds) -> bool {
        if x == r && y == b {
            return self.triangles.iter().any(|&tri| depth(tri, x, y).is_some());
        }
        // Separating axes of the box and of each triangle.
        self.triangles.iter().any(|&tri| {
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
                let z = building
                    .triangles
                    .iter()
                    .filter_map(|&tri| depth(tri, bounds[0], bounds[1]))
                    .min_by(f64::total_cmp)?;
                Some((id, z))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
    }
}
