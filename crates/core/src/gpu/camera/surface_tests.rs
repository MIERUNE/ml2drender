use super::*;
use crate::{
    View,
    reproject::{ProjectedView, Warp},
};

fn projected(warp: Warp) -> Transform {
    // Deliberately use a source cover whose center, bearing and pixel ratio
    // differ from the requested output.
    Transform::new([0., 0.], 8., 0., 512., 512., 1.).reprojected(warp.into())
}

fn geographic() -> ProjectedView {
    let mut v = ProjectedView::fit(&ml2d_projection::test_crs::geographic(), [8., 59., 12., 61.], 320, 2., 0);
    v.bearing = 31.;
    v
}

#[test]
fn both_backends_accept_projected_and_globe_grids() {
    let view = View { zoom: 5., tiled: false, ..View::tile(0, 0, 0, 128) };
    let mut r =
        crate::Renderer::new(r#"{"version":8,"projection":{"type":"globe"},"sources":{},"layers":[]}"#, view).unwrap();
    for crs in [false, true] {
        if crs {
            r.set_projected_view(&geographic()).unwrap();
        }
        let level = r.render_at_pitch(30.).unwrap();
        #[cfg(feature = "gpu-prototype")]
        r.gpu_frame_at_pitch(30.).unwrap();
        r.set_terrain([-20., -70., 20., 70.], [2, 2], vec![20.; 4]).unwrap();
        assert_eq!(r.render_at_pitch(30.).unwrap().len(), level.len());
        #[cfg(feature = "gpu-prototype")]
        r.gpu_frame_at_pitch(30.).unwrap();
        r.set_terrain([0.; 4], [0, 0], vec![]).unwrap();
        #[cfg(feature = "gpu-prototype")]
        r.gpu_frame().unwrap();
        r.render().unwrap();
    }
}

fn globe(blend: f64) -> Transform {
    let v = View {
        center: [10., 60.],
        zoom: 3.,
        bearing: 31.,
        width: 320,
        height: 160,
        pixel_ratio: 2.,
        tiled: false,
        ..View::tile(0, 0, 0, 512)
    };
    projected(Warp::new_globe(&v, blend).0)
}

fn point(t: &Transform, lng: f64, lat: f64, meters: f64) -> Point {
    [mercator_x(lng) * t.world_size, mercator_y(lat) * t.world_size, meters]
}

fn close(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-6, "{a} != {b}");
}

#[test]
fn zero_pitch_divides_by_depth_once() {
    for t in [projected(Warp::new(&geographic()).unwrap().0), globe(1.), globe(0.5)] {
        let camera = Camera::new(&t, 0., None, false);
        for (lng, lat) in [(10., 60.), (10.9, 60.6), (8.2, 59.2)] {
            let p = point(&t, lng, lat, 0.);
            let expected = t.world_to_screen([p[0], p[1]]);
            let screen = camera.line_segment([p, p], false).unwrap()[0];
            close(screen[0], expected[0]);
            close(screen[1], expected[1]);
            let depth = camera.eye(p).unwrap()[2] / camera.focal;
            close(screen[2], 1. - 0.01 / depth - 2e-7);
        }
    }
}

#[test]
fn height_follows_the_local_radius_and_hidden_vertices_are_rejected() {
    let t = globe(1.);
    let camera = Camera::new(&t, 0., None, false);
    let at = |h| camera.eye(point(&t, 30., 60., h)).unwrap();
    let base = at(0.);
    let roof = at(1000.);
    let radius = t.warp().unwrap().globe_radius_px() * t.pixel_ratio;
    let ratio = 1. + 1000. * std::f64::consts::TAU / CIRCUMFERENCE;
    for k in 0..2 {
        close(roof[k], base[k] * ratio);
    }
    close(radius + camera.focal - roof[2], (radius + camera.focal - base[2]) * ratio);
    let hidden = point(&t, -170., -60., 0.);
    assert!(camera.line_segment([hidden, hidden], false).is_none());
    camera.triangle([hidden; 3], |_, _| panic!("hidden triangle"));
}

#[test]
fn pitched_terrain_and_relative_lines_share_the_output_target() {
    let flat = projected(Warp::new(&geographic()).unwrap().0);
    // At 60 degrees, a degree of longitude spans half as many meters as a degree of latitude.
    let scale = Camera::new(&flat, 45., None, false).scale;
    close(scale, 160. * 360. * 2f64.sqrt() / CIRCUMFERENCE);
    let grid = HeightField::new([9.9, 59.9, 10.1, 60.1], [2, 2], vec![100., 500., 100., 500.]).unwrap();
    for t in [flat, globe(1.)] {
        let camera = Camera::new(&t, 45., Some(&grid), false);
        close(camera.focus_z, 300.);
        assert!(camera.grid_view().is_none());
        let mesh = camera.ground_mesh(true);
        assert_eq!(mesh.len(), 6);
        let corner = point(&t, 9.9, 60.1, 0.);
        let center = point(&t, 10., 60., 0.);
        let [a, b] = camera.line_segment([corner, center], true).unwrap();
        let [x, y, z, _] = mesh[0].map(f32::from_bits);
        close(a[0] as f32 as f64, x as f64);
        close(a[1] as f32 as f64, y as f64);
        close(a[2] + 2e-7, z as f64);
        close(b[0], camera.center[0]);
        close(b[1], camera.center[1]);
        let raised = point(&t, 10., 60., 500.);
        let top = camera.line_segment([raised, raised], false).unwrap()[0];
        assert!(top[1] < b[1] && top[2] < b[2]);
    }
}

#[test]
fn slopes_do_not_depend_on_the_tiles_that_cover_the_view() {
    let grid = HeightField::new([9.9, 59.9, 10.1, 60.1], [3, 3], (0..9).map(|i| i as f32 * 900.).collect()).unwrap();
    let light = |t: &Transform| -> Vec<_> {
        let mesh = Camera::new(t, 0., Some(&grid), false).ground_mesh(true);
        mesh.iter().map(|v| f64::from(f32::from_bits(v[3]))).collect()
    };
    let flat = light(&Transform::new([10., 60.], 8., 0., 512., 512., 1.));
    for t in [projected(Warp::new(&geographic()).unwrap().0), globe(1.)] {
        let ours = light(&t);
        assert_eq!(ours.len(), flat.len());
        ours.iter().zip(&flat).for_each(|(a, b)| assert!((a - b).abs() < 1e-4, "{a} != {b}"));
    }
}

#[test]
fn projected_line_stops_at_the_cut_from_either_direction() {
    use ml2d_projection::test_crs::{WGS84, projected as crs};
    let view = ProjectedView::fit(&crs("Equal Earth", WGS84, &[]), [-18e6, -9e6, 18e6, 9e6], 512, 1., 0);
    let t = projected(Warp::new(&view).unwrap().0);
    let camera = Camera::new(&t, 40., None, false);
    let a = point(&t, 179., 0., 1000.);
    let b = point(&t, 181., 0., 3000.);
    let [start, end] = camera.line_segment([a, b], false).unwrap();
    assert_eq!(camera.line_segment([b, a], false).unwrap(), [end, start]);
    assert!(end[0] > start[0] && end[0] - start[0] < 2.);
    assert!(end[1] < start[1]);
    assert!(camera.line_segment([b, b], false).is_none());
}

#[test]
fn projected_faces_clip_at_the_cut_and_share_the_interpolated_edge() {
    use ml2d_projection::test_crs::{WGS84, projected as crs};
    let view = ProjectedView::fit(&crs("Equal Earth", WGS84, &[]), [-18e6, -9e6, 18e6, 9e6], 512, 1., 0);
    let t = projected(Warp::new(&view).unwrap().0);
    let camera = Camera::new(&t, 40., None, false);
    let a = point(&t, 179., 1., 0.);
    let b = point(&t, 181., 1., 2000.);
    let c = point(&t, 181., -1., 2000.);
    let d = point(&t, 179., -1., 0.);
    let face = |tri| {
        let mut out = Vec::new();
        camera.triangle(tri, |p, v| out.push((p, v)));
        out
    };
    let one = face([a, b, c]);
    let two = face([a, c, d]);
    assert_eq!((one.len(), two.len()), (3, 6));
    assert!(two.contains(&one[2]));
    for &(p, h) in &one[1..] {
        assert!((h - 1000.).abs() < 0.01);
        assert!(p[0] > 490. && p[0] < 530.);
    }
    let grid = HeightField::on(
        [[mercator_x(179.), mercator_y(1.)], [2. / 360., mercator_y(-1.) - mercator_y(1.)]],
        [2, 2],
        vec![0., 2000., 0., 2000.],
    );
    let mesh = Camera::new(&t, 40., Some(&grid), false).ground_mesh(true);
    assert_eq!(mesh.len(), 9);
    assert!(mesh.iter().flatten().all(|v| f32::from_bits(*v).is_finite()));
}

#[test]
fn projected_ground_queries_return_to_the_pitched_picture() {
    for pitch in [0., 35., 60.] {
        let t = projected(Warp::for_camera(&geographic(), None, pitch).unwrap().0);
        let camera = Camera::new(&t, pitch, None, false);
        for h in [-1000., 0., 4500.] {
            let p = point(&t, 10.4, 60.25, h);
            let [x, y, w] = camera.eye(p).unwrap();
            let scale = camera.focal / w;
            let pixel = [camera.center[0] + x * scale, camera.center[1] + y * scale];
            let actual = camera.drape().map_point(camera.center, pixel, 1. - 0.01 * scale).unwrap();
            let expected = t.world_to_screen([p[0], p[1]]);
            close(actual[0], expected[0]);
            close(actual[1], expected[1]);
        }
    }
}

#[test]
fn pitched_output_matches_the_surface_camera_after_rotation() {
    use ml2d_projection::test_crs::{WGS84, projected as crs};
    let mut equal_earth = geographic();
    equal_earth.projjson = crs("Equal Earth", WGS84, &[]);
    equal_earth.bbox = [-2e6, -1e6, 2e6, 1e6];
    for view in [geographic(), equal_earth] {
        let flat = projected(Warp::new(&view).unwrap().0);
        for pitch in [0., 35., 60.] {
            let camera = Camera::new(&flat, pitch, None, false);
            let (warp, _) = Warp::for_camera(&view, None, pitch).unwrap();
            let tilted = projected(warp);
            let warp = tilted.warp().unwrap();
            let surface = Camera::new(&tilted, pitch, None, false);
            close(camera.scale, surface.scale);
            let mut batch = Vec::new();
            let mut expected = Vec::new();
            for [x, y] in [[0, 0], [150, 65], [320, 160], [600, 261]] {
                let world = warp.pixel_world().nth(y * warp.size[0] + x).unwrap();
                let p = [world[0] * flat.world_size, world[1] * flat.world_size, 0.];
                let q = camera.line_segment([p, p], false).unwrap()[0];
                let actual = surface.line_segment([p, p], false).unwrap()[0];
                close(q[0], actual[0]);
                close(q[1], actual[1]);
                let screen = warp.world_to_screen(world);
                close(screen[0], q[0]);
                close(screen[1], q[1]);
                assert!((screen[0] - x as f64 - 0.5).abs() < 0.5, "{screen:?}");
                assert!((screen[1] - y as f64 - 0.5).abs() < 0.5, "{screen:?}");
                batch.push(world);
                expected.push(screen);
            }
            warp.world_to_screen_batch(&mut batch);
            for (q, p) in batch.iter().zip(expected) {
                close(q[0], p[0]);
                close(q[1], p[1]);
            }
        }
    }
}
