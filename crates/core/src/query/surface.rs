//! Projected building faces. CPU vertices carry inverse distance or height,
//! while WebGPU vertices carry the device depth.
use super::Bounds;
#[cfg(feature = "cpu-extrusion")]
use super::{FeatureIndex, Record, Shape, tile::overlaps};

pub(super) type Triangle = [[f32; 3]; 3];

pub(super) fn depth(tri: Triangle, x: f64, y: f64) -> Option<f64> {
    let [[ax, ay, az], [bx, by, bz], [cx, cy, cz]] = tri.map(|p| p.map(f64::from));
    let det = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
    let b = ((x - ax) * (cy - ay) - (y - ay) * (cx - ax)) / det;
    let c = ((bx - ax) * (y - ay) - (by - ay) * (x - ax)) / det;
    (b >= 0. && c >= 0. && b + c <= 1.).then_some(az + (bz - az) * b + (cz - az) * c)
}

pub(super) fn intersects(tri: Triangle, [x, y, r, b]: Bounds) -> bool {
    // Separating axes of the box and of each triangle.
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
}

#[cfg(feature = "cpu-extrusion")]
pub(super) fn bounds(tri: Triangle) -> Bounds {
    let [a, b, c] = tri;
    [a[0].min(b[0]).min(c[0]), a[1].min(b[1]).min(c[1]), a[0].max(b[0]).max(c[0]), a[1].max(b[1]).max(c[1])]
        .map(f64::from)
}

#[cfg(feature = "cpu-extrusion")]
impl FeatureIndex {
    pub(crate) fn building_face(&mut self, face: [[f64; 3]; 3]) {
        self.tile_roof(face, None);
    }

    pub(crate) fn tile_roof(
        &mut self,
        face: [[f64; 3]; 3],
        roof: Option<std::sync::Arc<crate::render::extrusion::TileRoof>>,
    ) {
        let tri = face.map(|p| p.map(|v| v as f32));
        if tri.iter().flatten().all(|v| v.is_finite()) && overlaps(self.clip, bounds(tri)) {
            self.active().shapes.push(Shape::Surface(tri, roof));
        }
    }

    // Apply layer and property filters only after resolving occlusion.
    pub(super) fn cpu_building(&self, [x, y, r, b]: Bounds) -> Option<(usize, &Record)> {
        if x != r || y != b {
            return None;
        }
        let x = x + f64::from(self.vector_origin[0]);
        let y = y + f64::from(self.vector_origin[1]);
        let mut best = None;
        let mut nearest = f64::NEG_INFINITY;
        for (i, layer) in self.layers.iter().enumerate() {
            if layer.info.kind != "fill-extrusion" || layer.records.is_empty() {
                continue;
            }
            for id in layer.candidates([x, y, x, y]) {
                let record = &layer.records[id];
                for shape in &layer.shapes[record.shapes.clone()] {
                    if let Shape::Surface(tri, roof) = shape
                        && let Some(z) = depth(*tri, x, y)
                    {
                        let z = roof.as_ref().map_or(z, |roof| roof.height([x, y]));
                        if z < nearest {
                            continue;
                        }
                        nearest = z;
                        best = Some((i, record));
                    }
                }
            }
        }
        best
    }
}
