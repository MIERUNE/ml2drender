//! Roofs and walls in meters, with X east, Y up and Z south.
use super::glb::{Glb, INDICES, VERTICES};
use earcut::Earcut;
use serde_json::{Value as J, json};

/// A point on the ground: meters east and south of the origin.
pub type Ground = [f64; 2];

#[derive(Default)]
pub struct Mesh {
    pub positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    colors: Vec<[u16; 4]>,
    pub features: Vec<u32>,
    pub indices: Vec<u32>,
}

/// Vertex colors are linear.
pub fn linear(c: u8) -> f64 {
    let c = f64::from(c) / 255.;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn color(rgb: [u8; 3], opacity: f64) -> [u16; 4] {
    let [r, g, b] = rgb.map(linear);
    [r, g, b, opacity].map(|v| (v * 65535.).round() as u16)
}

pub struct Solid<'a> {
    pub feature: u32,
    /// As in `ExportedBuilding`.
    pub polygons: &'a [Vec<Vec<Ground>>],
    pub height: f64,
    pub base: f64,
    pub wall: [u8; 3],
    pub roof: [u8; 3],
    pub opacity: f64,
}

impl Mesh {
    fn push(&mut self, points: &[[f64; 3]], normal: [f64; 3], color: [u16; 4], feature: u32) -> u32 {
        let first = u32::try_from(self.positions.len()).expect("too many vertices");
        for p in points {
            self.positions.push(p.map(|v| v as f32));
            self.normals.push(normal.map(|v| v as f32));
            self.colors.push(color);
            self.features.push(feature);
        }
        first
    }

    pub fn add(&mut self, solid: &Solid, earcut: &mut Earcut<f64>) {
        let &Solid { feature, height, base, .. } = solid;
        let (wall, roof) = (color(solid.wall, solid.opacity), color(solid.roof, solid.opacity));
        for rings in solid.polygons {
            let mut points: Vec<Ground> = Vec::new();
            let mut holes: Vec<u32> = Vec::new();
            for (i, ring) in rings.iter().enumerate() {
                if i > 0 {
                    holes.push(points.len() as u32);
                }
                points.extend(&ring[..ring.len() - 1]);
                for &[p, q] in ring.array_windows() {
                    let (dx, dz) = (q[0] - p[0], q[1] - p[1]);
                    let len = dx.hypot(dz);
                    if len == 0. {
                        continue;
                    }
                    // The inside is on the right of an edge, as seen from above.
                    let corners = [[p[0], base, p[1]], [p[0], height, p[1]], [q[0], height, q[1]], [q[0], base, q[1]]];
                    let n = self.push(&corners, [dz / len, 0., -dx / len], wall, feature);
                    self.indices.extend([n, n + 1, n + 2, n, n + 2, n + 3]);
                }
            }
            let mut triangles: Vec<u32> = Vec::new();
            earcut.earcut(points.iter().copied(), &holes, &mut triangles);
            let mut cap = |y: f64, up: bool, color: [u16; 4]| {
                let corners: Vec<[f64; 3]> = points.iter().map(|p| [p[0], y, p[1]]).collect();
                let first = self.push(&corners, [0., if up { 1. } else { -1. }, 0.], color, feature);
                for &[a, b, c] in triangles.as_chunks::<3>().0 {
                    let [p, q, r] = [a, b, c].map(|i| points[i as usize]);
                    let cross = (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0]);
                    let [b, c] = if (cross < 0.) == up { [b, c] } else { [c, b] };
                    self.indices.extend([a, b, c].map(|i| first + i));
                }
            };
            cap(height, true, roof);
            // It shows from below.
            if base > 0. {
                cap(base, false, wall);
            }
        }
    }

    /// The glTF primitive. Its feature IDs are rows of `table`.
    pub fn write(&self, glb: &mut Glb, material: usize, count: usize, table: Option<usize>) -> J {
        fn floats(rows: &[[f32; 3]]) -> Vec<u8> {
            rows.as_flattened().iter().flat_map(|v| v.to_le_bytes()).collect()
        }
        let n = self.positions.len();
        let (mut min, mut max) = ([f32::MAX; 3], [f32::MIN; 3]);
        for p in &self.positions {
            for k in 0..3 {
                (min[k], max[k]) = (min[k].min(p[k]), max[k].max(p[k]));
            }
        }
        let view = glb.view(&floats(&self.positions), Some(VERTICES));
        let position = glb.accessor(
            json!({"bufferView": view, "componentType": 5126, "count": n, "type": "VEC3", "min": min, "max": max}),
        );
        let view = glb.view(&floats(&self.normals), Some(VERTICES));
        let normal = glb.accessor(json!({"bufferView": view, "componentType": 5126, "count": n, "type": "VEC3"}));
        let bytes: Vec<u8> = self.colors.as_flattened().iter().flat_map(|v| v.to_le_bytes()).collect();
        let view = glb.view(&bytes, Some(VERTICES));
        let color = glb.accessor(
            json!({"bufferView": view, "componentType": 5123, "normalized": true, "count": n, "type": "VEC4"}),
        );
        // 32-bit integers are not allowed for vertex attributes. Floats are exact up to 2^24.
        let (kind, bytes): (u32, Vec<u8>) = if count <= 1 << 16 {
            (5123, self.features.iter().flat_map(|&f| f.to_le_bytes()).collect())
        } else {
            (5126, self.features.iter().flat_map(|&f| (f as f32).to_le_bytes()).collect())
        };
        let view = glb.view(&bytes, Some(VERTICES));
        // Each ID takes 4 bytes.
        glb.stride(view, 4);
        let feature = glb.accessor(json!({"bufferView": view, "componentType": kind, "count": n, "type": "SCALAR"}));
        let bytes: Vec<u8> = self.indices.iter().flat_map(|i| i.to_le_bytes()).collect();
        let view = glb.view(&bytes, Some(INDICES));
        let indices = glb.accessor(
            json!({"bufferView": view, "componentType": 5125, "count": self.indices.len(), "type": "SCALAR"}),
        );
        let used: std::collections::HashSet<u32> = self.features.iter().copied().collect();
        let mut ids = json!({"featureCount": used.len(), "attribute": 0});
        if let Some(table) = table {
            ids["propertyTable"] = table.into();
        }
        json!({
            "attributes": {"POSITION": position, "NORMAL": normal, "COLOR_0": color, "_FEATURE_ID_0": feature},
            "indices": indices,
            "material": material,
            "extensions": {"EXT_mesh_features": {"featureIds": [ids]}},
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Six times the volume that the triangles enclose. Positive if they all face outward.
    fn volume6(mesh: &Mesh) -> f64 {
        let mut sum = 0.;
        for t in mesh.indices.as_chunks::<3>().0 {
            let [a, b, c] = t.map(|i| mesh.positions[i as usize].map(f64::from));
            sum += a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0])
                + a[2] * (b[0] * c[1] - b[1] * c[0]);
            let (u, v) = ([0, 1, 2].map(|k| b[k] - a[k]), [0, 1, 2].map(|k| c[k] - a[k]));
            let n = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
            let stored = mesh.normals[t[0] as usize].map(f64::from);
            let len = n.iter().map(|v| v * v).sum::<f64>().sqrt();
            assert!((0..3).all(|k| (n[k] / len - stored[k]).abs() < 1e-6), "{n:?} is not along {stored:?}");
        }
        sum
    }

    #[test]
    fn faces_point_out_of_a_building_with_a_courtyard() {
        let outer = vec![[0., 0.], [10., 0.], [10., 10.], [0., 10.], [0., 0.]];
        let hole = vec![[4., 4.], [4., 6.], [6., 6.], [6., 4.], [4., 4.]];
        let mut mesh = Mesh::default();
        let polygons = [vec![outer, hole]];
        let solid = Solid {
            feature: 3,
            polygons: &polygons,
            height: 25.,
            base: 5.,
            wall: [255, 0, 0],
            roof: [0, 0, 255],
            opacity: 1.,
        };
        mesh.add(&solid, &mut Earcut::new());
        assert!((volume6(&mesh) / 6. - 96. * 20.).abs() < 1e-3);
        assert!(mesh.features.iter().all(|&f| f == 3));
    }
}
