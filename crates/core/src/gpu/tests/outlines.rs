//! Tile ownership from outlines, compared with that of every pixel in the software renderer.
use super::*;
use crate::proptests::cases;
use crate::reproject::ProjectedView;
use crate::tile::{RenderTile, TileId};
use ml2d_projection::test_crs::{GRS80, WGS84, geographic, projected};
use proptest::prelude::*;

const SIZE: usize = 256;

/// The last triangle that has the center of a pixel owns it.
fn draw(quads: &[(usize, [[f64; 2]; 4])]) -> Vec<u16> {
    let mut map = vec![0; SIZE * SIZE];
    for (tile, q) in quads {
        for [a, b, c] in [[q[0], q[1], q[2]], [q[0], q[2], q[3]]] {
            let side =
                |a: [f64; 2], b: [f64; 2], p: [f64; 2]| (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
            let range = |k: usize| {
                let (lo, hi) = (a[k].min(b[k]).min(c[k]), a[k].max(b[k]).max(c[k]));
                (lo - 0.5).ceil().max(0.) as usize..((hi - 0.5).floor() + 1.).clamp(0., SIZE as f64) as usize
            };
            for y in range(1) {
                for x in range(0) {
                    let p = [x as f64 + 0.5, y as f64 + 0.5];
                    let s = [side(a, b, p), side(b, c, p), side(c, a, p)];
                    if s.iter().all(|&s| s >= 0.) || s.iter().all(|&s| s <= 0.) {
                        map[y * SIZE + x] = *tile as u16;
                    }
                }
            }
        }
    }
    map
}

/// The pixels around one, and itself.
fn around(i: usize) -> impl Iterator<Item = usize> {
    let near = |v: usize| v.saturating_sub(1)..(v + 2).min(SIZE);
    near(i / SIZE).flat_map(move |y| near(i % SIZE).map(move |x| y * SIZE + x))
}

/// A CRS, the middle of a place where it is used, and its units for each meter.
pub(super) fn crs(which: usize) -> (String, [f64; 2], f64) {
    let japan = [
        ("Latitude of natural origin", 36.),
        ("Longitude of natural origin", 139. + 50. / 60.),
        ("Scale factor at natural origin", 0.9999),
    ];
    let conic = [
        ("Latitude of false origin", 35.),
        ("Longitude of false origin", 137.),
        ("Latitude of 1st standard parallel", 33.),
        ("Latitude of 2nd standard parallel", 44.),
    ];
    let europe = [("Latitude of natural origin", 52.), ("Longitude of natural origin", 10.)];
    match which {
        0 => (projected("Transverse Mercator", GRS80, &japan), [-7234.567, -35421.321], 1.),
        1 => (projected("Lambert Conic Conformal (2SP)", WGS84, &conic), [200e3, 300e3], 1.),
        2 => (projected("Lambert Azimuthal Equal Area", WGS84, &europe), [0., 0.], 1.),
        3 => (geographic(), [139.7, 35.7], 1. / 111e3),
        4 => (projected("Equal Earth", WGS84, &[]), [0., 0.], 1.),
        // Around the north pole.
        _ => (projected("Lambert Azimuthal Equal Area", WGS84, &[("Latitude of natural origin", 90.)]), [0., 0.], 1.),
    }
}

/// The pixels that differ between the two. An edge that runs along the centers of pixels can give many of them to the
/// tile on its other side, so their number tells nothing.
#[derive(Debug)]
struct Found {
    /// Those that are not beside the tile that has them.
    far: usize,
    /// Those without an owner.
    bare: usize,
}

/// `None` if outlines do not tell the owners. `deeper` chooses the tiles with a part in more detail, `from` the view
/// in parts of its size from the middle, and `unit` the meters of a pixel.
fn compare(which: usize, from: [f64; 2], unit: f64, bearing: f64, deeper: u32) -> Option<Found> {
    let (projjson, middle, scale) = crs(which);
    let half = SIZE as f64 / 2. * unit * scale;
    let [x, y] = [0, 1].map(|i| middle[i] + from[i] * half);
    let mut r = renderer(&[], &[], view());
    r.set_projected_view(&ProjectedView {
        projjson,
        bbox: [x - half, y - half, x + half, y + half],
        width: SIZE as u32,
        height: SIZE as u32,
        pixel_ratio: 1.,
        margin: 0,
        bearing,
        tiled: false,
    })
    .ok()?;
    let transform = r.transform.reprojected(Rc::clone(r.active_warp().unwrap()));
    let ctx = r.ctx_for(&transform);
    let warp = transform.warp().unwrap();
    // Around a pole, the list of tiles has no end.
    if !warp.shows_plain_tiles() {
        return None;
    }
    let z = r.transform.covering_zoom(512., false);
    let tile = |(x, y, wrap): (i32, i32, i32)| {
        let canonical = TileId { z: z as u8, x: x as u32, y: y as u32 };
        RenderTile { overscaled_z: z as u8, wrap, canonical }
    };
    let cover = r.transform.covering_tiles(z).into_iter().filter(|t| (0..1 << z).contains(&t.1));
    // With the copies across the antimeridian, as in a frame.
    let n = f64::from(1 << z);
    let copies = |t: RenderTile| {
        let x = (f64::from(t.wrap) * n + f64::from(t.canonical.x)) / n;
        let shifts = warp.branch_shifts(x, x + 1. / n).chain([0]);
        shifts.map(move |k| RenderTile { wrap: t.wrap + k, ..t })
    };
    let tiles: std::collections::BTreeSet<RenderTile> = cover.map(tile).flat_map(copies).collect();
    let mut tiles: Vec<RenderTile> = tiles.into_iter().collect();
    for (k, t) in tiles.clone().iter().enumerate() {
        let TileId { z, x, y } = t.canonical;
        let parts = (0..4).filter(|part| deeper.rotate_right(k as u32 * 4) >> part & 1 == 1);
        tiles.extend(parts.map(|part| {
            let canonical = TileId { z: z + 1, x: 2 * x + part % 2, y: 2 * y + part / 2 };
            RenderTile { overscaled_z: z + 1, wrap: t.wrap, canonical }
        }));
    }
    let Some(header::Cover::Quads(quads)) = output::outlines(&ctx, &tiles) else { return None };
    let mut out = Writer::default();
    output::owners(&mut out, &ctx, &tiles, SIZE, SIZE);
    let exact: Vec<u16> = out.payload.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect();
    let drawn = draw(&quads);
    // A parent can show along the edge of its part, as the edge of the part has shorter pieces.
    let place = |owner: u16| {
        let t = tiles[owner as usize - 1];
        let up = t.canonical.z - z as u8;
        (t.wrap, t.canonical.x >> up, t.canonical.y >> up)
    };
    // A tile that has less than a pixel at the edge of the picture may have none in one of the two.
    let border = |i: usize| [i % SIZE, i / SIZE].iter().any(|&v| v == 0 || v == SIZE - 1);
    let differ: Vec<usize> = (0..SIZE * SIZE).filter(|&i| exact[i] != drawn[i]).collect();
    let beside = |i: usize| around(i).any(|k| exact[k] != 0 && place(exact[k]) == place(drawn[i]));
    Some(Found {
        far: differ.iter().filter(|&&i| drawn[i] != 0 && !border(i) && !beside(i)).count(),
        bare: differ.iter().filter(|&&i| drawn[i] == 0).count(),
    })
}

pub(super) fn views() -> impl Strategy<Value = (usize, [f64; 2], f64, f64, u32)> {
    let from = [-3.0..3.0f64, -3.0..3.0];
    let bearing = prop_oneof![Just(0.), -180.0..180.0];
    let deeper = prop_oneof![Just(0), any::<u32>()];
    (0..6usize, from, (-1.0..5.0f64).prop_map(|e| 10f64.powf(e)), bearing, deeper)
}

proptest! {
    #![proptest_config(cases(96))]

    #[test]
    fn outlines_give_pixels_to_the_same_tiles((which, from, unit, bearing, deeper) in views()) {
        // Without outlines, the frame has a number for every pixel.
        if let Some(found) = compare(which, from, unit, bearing, deeper) {
            prop_assert!(found.far == 0 && found.bare == 0, "{found:?}");
        }
    }
}

#[test]
fn views_reach_both_answers() {
    let found = |unit: f64| (0..5).filter(|&which| compare(which, [0.3, -0.2], unit, 20., 0x1234).is_some()).count();
    assert_eq!([found(0.3), found(30.), found(3e3)], [5; 3]);
    // Beside the latitudes around the pole.
    assert!(compare(5, [3., 2.], 3e3, 20., 0x1234).is_some());
    // The picture goes beyond the latitudes of Mercator, or beyond the map.
    assert!(found(1e5) < 3, "{}", found(1e5));
}

#[test]
fn the_surroundings_of_a_pole_have_an_owner() {
    // The pole is inside the picture, where the last latitudes of Mercator leave a gap between the outlines.
    for (which, from, unit) in [(1, [0., 2.311972854142088], 17788.40348206961), (5, [0.3, 0.1], 6e4)] {
        assert!(compare(which, from, unit, 0., 0).is_none());
    }
}

#[test]
fn copies_of_a_tile_do_not_share_an_outline() {
    // The antimeridian runs up the middle of the picture.
    assert!(compare(5, [0., 2.014255787981364], 4860.1781002094995, 0., 0).is_none());
}

#[test]
fn outlines_of_bent_tiles_stay_in_them() {
    // A quarter of the equator is an edge of a tile, and its middle does not see all of it.
    let found = compare(5, [0., -2.6455738416763133], 18347.122847031915, -40.16295422684278, 0);
    assert!(found.is_none_or(|found| found.far == 0), "a fan is outside its tile");
}
