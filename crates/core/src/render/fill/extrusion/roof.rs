//! Split footprint triangles along ridges and changes of pitch. Starting from
//! the triangulated footprint preserves cutouts and concave boundaries.
use super::Vertex;
use crate::render::roof::{Roof, mix};

type Point = [f64; 2];

impl Roof {
    pub(super) fn smooth_normal(&self, p: Point, units_per_meter: f64) -> Vertex {
        self.sample(p, units_per_meter).1
    }

    fn vertex(&self, p: Point) -> Vertex {
        [p[0], p[1], self.height(p)]
    }

    pub(super) fn triangles(&self, tri: [Point; 3], cuts: &[Vertex], mut emit: impl FnMut([Vertex; 3])) {
        self.facets(tri, cuts, &mut |part| {
            let first = self.vertex(part[0]);
            let mut prev = self.vertex(part[1]);
            for &p in &part[2..] {
                let next = self.vertex(p);
                emit([first, prev, next]);
                prev = next;
            }
        });
    }

    // Split walls at exactly the roof's creases. Gable ends use the wall paint.
    pub(super) fn edge(&self, a: Point, b: Point, cuts: &[Vertex], outer: bool, mut emit: impl FnMut(Vertex, Vertex)) {
        let mut ts = Vec::new();
        self.edge_cuts(&mut ts, cuts, a, b, outer);
        let rim = |p: Point| [p[0], p[1], self.rim(p, outer)];
        let mut start = rim(a);
        for t in ts {
            let end = rim(mix(a, b, t));
            emit(start, end);
            start = end;
        }
        emit(start, rim(b));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::fill::RoofShape;
    const RING: [Point; 4] = [[-2., -4.], [2., -4.], [2., 4.], [-2., 4.]];

    #[test]
    fn tile_mesh_matches_cpu_heights_and_normals_after_camera_rotation() {
        use super::super::roof_normal;
        use crate::render::extrusion::cpu_roof_sample;

        let bearing = 37_f64;
        let (s, c) = bearing.to_radians().sin_cos();
        let rotate = |[x, y]: Point| [c * x + s * y, c * y - s * x];
        // Tile units are 2 m, screen pixels 0.5 m.
        let screen = |p| {
            let [x, y] = rotate(p);
            [4. * x + 128., 4. * y + 93.]
        };
        let irregular = [[-3., -2.], [3., -3.], [4., 1.], [1., 4.], [-2., 3.]];
        let circle = [[0., -4.], [2., 0.], [0., 4.], [-2., 0.]];
        for ring in [&RING[..], &irregular, &circle] {
            let pixels: Vec<_> = ring.iter().copied().map(screen).collect();
            for name in [
                "flat",
                "skillion",
                "gabled",
                "gambrel",
                "saltbox",
                "hipped",
                "half_hipped",
                "mansard",
                "pyramidal",
                "round",
                "dome",
            ] {
                let shape = RoofShape::parse(Some(name));
                for (direction, rise) in [(None, None), (Some(0.), Some(5.)), (Some(23.), Some(25.)), (None, Some(0.))]
                {
                    let sample = cpu_roof_sample(shape, &pixels, direction, rise, bearing, 0.5);
                    let tile = Roof::new(shape, ring, direction, rise, 15., 3., 2.);
                    let cuts = tile.creases();
                    let mut checked = 0;
                    for i in 2..ring.len() {
                        tile.triangles([ring[0], ring[i - 1], ring[i]], &cuts, |tri| {
                            let [a, b, d] = tri;
                            let area = (b[0] - a[0]) * (d[1] - a[1]) - (b[1] - a[1]) * (d[0] - a[0]);
                            if area.abs() < 1e-8 {
                                return;
                            }
                            let p = [0, 1].map(|k| (a[k] + b[k] + d[k]) / 3.);
                            let (height, normal) = sample(screen(p));
                            let expected =
                                if tile.curved() { tile.smooth_normal(p, 0.5) } else { roof_normal(tri, 0.5) };
                            let [x, y] = rotate([expected[0], expected[1]]);
                            let diff = (f64::from(height) - tile.vertex(p)[2]).abs();
                            assert!(diff < 1e-5, "{name} at {p:?}: height error {diff}");
                            for (actual, want) in normal.into_iter().zip([x, y, expected[2]]) {
                                assert!((f64::from(actual) - want).abs() < 1e-5, "{name} at {p:?}: {actual} vs {want}");
                            }
                            checked += 1;
                        });
                    }
                    assert!(checked > 0);
                }
            }
        }
    }

    #[test]
    fn curved_normals_follow_the_surface_in_metric_space() {
        for shape in ["round", "dome"] {
            let roof = Roof::new(RoofShape::parse(Some(shape)), &RING, Some(37.), Some(2.), 15., 0., 0.25);
            for p in [[0., 0.], [-1., 2.], [0.9, -1.3]] {
                let n = roof.smooth_normal(p, 4.);
                assert!((n.iter().map(|x| x * x).sum::<f64>() - 1.).abs() < 1e-12);
                assert!(n[2] > 0.);
                for axis in 0..2 {
                    let height = |delta| {
                        let mut q = p;
                        q[axis] += delta;
                        roof.vertex(q)[2] * 4.
                    };
                    let slope = (height(1e-5) - height(-1e-5)) / 2e-5;
                    assert!((n[axis] + slope * n[2]).abs() < 1e-8);
                }
            }
        }
    }

    #[test]
    fn curved_normals_are_finite_at_eaves_and_corners() {
        let circle = [[1., 0.], [0., 1.], [-1., 0.], [0., -1.]];
        for (shape, ring) in [("round", RING), ("dome", RING), ("dome", circle)] {
            let roof = Roof::new(RoofShape::parse(Some(shape)), &ring, Some(0.), Some(2.), 15., 0., 1.);
            assert_eq!(roof.smooth_normal([0., 0.], 1.), [0., 0., 1.]);
            for p in ring {
                let n = roof.smooth_normal(p, 1.);
                assert!(n[2] >= 0.);
                assert!(n[0] * p[0] + n[1] * p[1] > 0.);
                assert!((n.iter().map(|x| x * x).sum::<f64>() - 1.).abs() < 1e-12);
            }
        }
        let barrel = Roof::new(RoofShape::Round, &RING, Some(0.), Some(2.), 15., 0., 1.);
        assert_eq!(barrel.smooth_normal([0., 4.], 1.), [0., 1., 0.]);
        assert_eq!(barrel.smooth_normal([1., 2.], 1.), barrel.smooth_normal([-1., 2.], 1.));
    }

    #[test]
    fn dome_meets_the_eaves_without_a_flat_strip_inside_rectangular_corners() {
        let roof = Roof::new(RoofShape::Dome, &RING, None, Some(10.), 15., 0., 1.);
        assert_eq!(roof.vertex([2., 3.])[2], 5.);
        assert!(roof.vertex([1.8, 3.])[2] > 5.);
        let circle = [[1., 0.], [0., 1.], [-1., 0.], [0., -1.]];
        let roof = Roof::new(RoofShape::Dome, &circle, Some(0.), Some(10.), 15., 0., 1.);
        assert!((roof.vertex([0.6, 0.8])[2] - 5.).abs() < 1e-6);
    }

    #[test]
    fn roof_facets_cover_the_footprint_and_keep_the_peak() {
        for shape in [
            "flat",
            "skillion",
            "gabled",
            "hipped",
            "half_hipped",
            "pyramidal",
            "mansard",
            "gambrel",
            "saltbox",
            "round",
            "dome",
        ] {
            let roof = Roof::new(RoofShape::parse(Some(shape)), &RING, None, Some(20.), 15., 3., 1.);
            let (mut area, mut peak) = (0., 0_f64);
            for tri in [[0, 1, 2], [2, 3, 0]] {
                roof.triangles(tri.map(|i| RING[i]), &roof.creases(), |[a, b, c]| {
                    area += ((b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1])).abs() * 0.5;
                    for p in [a, b, c] {
                        assert!((3. - 1e-8..=15. + 1e-8).contains(&p[2]));
                        peak = peak.max(p[2]);
                    }
                });
            }
            assert!((area - 32.).abs() < 1e-8, "{shape}: {area}");
            assert!((peak - 15.).abs() < 1e-8, "{shape}: {peak}");
        }
    }

    #[test]
    fn east_slope_and_zero_height() {
        let roof = |h| Roof::new(RoofShape::Skillion, &RING, Some(90.), h, 10., 0., 2.);
        assert!((roof(Some(6.)).vertex([2., 0.])[2] - 4.).abs() < 1e-10);
        assert_eq!(roof(Some(0.)).vertex([2., 0.])[2], 10.);
        assert_eq!(roof(None).vertex([-2., 0.])[2], 10.);
        assert_eq!(roof(None).vertex([2., 0.])[2], 8.);
    }
}
