//! The exact inverse of a tilted camera above a flat map. Positions on the ground are not linear across the
//! screen, so interpolating between the nodes of the mesh would move them by a fraction of a pixel.
use super::Warp;
use crate::tile::Transform;

#[derive(Clone, Copy, Debug)]
pub(super) struct Flat {
    /// Each row is a linear function of a pixel position: the Mercator x and y (world = 1), and what both are
    /// divided by.
    rows: [[f64; 3]; 3],
    /// The divisor at the end of the map, somewhat below the horizon.
    end: f64,
    /// How far rasters and DEMs are drawn from their place (world = 1), to keep the alignment to pixels that they
    /// have without a tilt (`Transform::aligned_offset`).
    raster_shift: [f64; 2],
}

impl Flat {
    pub(super) fn new(warp: &Warp, zoom: f64, bearing: f64) -> Option<Self> {
        let at = |x, y| warp.proj.flat_inverse(warp.pixel_crs(x, y));
        let (origin, right, below) = (at(0.0, 0.0)?, at(1.0, 0.0)?, at(0.0, 1.0)?);
        let rows = std::array::from_fn(|i| [right[i] - origin[i], below[i] - origin[i], origin[i]]);
        let [x0, y0, x1, y1] = warp.bbox;
        let t = Transform::new(warp.proj.center(), zoom, bearing, x1 - x0, y1 - y0, warp.pixel_ratio);
        Some(Self { rows, end: warp.proj.flat_end(), raster_shift: t.aligned_offset().map(|d| d / t.world_size) })
    }

    /// The Mercator position (world = 1) at a pixel position, NaN from just below the horizon and off the map.
    #[inline]
    pub(super) fn at(&self, x: f64, y: f64) -> [f64; 2] {
        let [mx, my, w] = self.rows.map(|[a, b, c]| a * x + b * y + c);
        let [mx, my] = [mx / w, my / w];
        if w > self.end && (0.0..=1.0).contains(&my) { [mx, my.min(1.0 - 1e-9)] } else { [f64::NAN; 2] }
    }

    /// Where rasters are read for the centers of the pixels `xs` of a row.
    pub(super) fn raster_row(&self, xs: std::ops::Range<usize>, y: usize, out: &mut Vec<[f64; 2]>) {
        let ([dx, dy], y) = (self.raster_shift, y as f64 + 0.5);
        out.extend(xs.map(|x| {
            let [mx, my] = self.at(x as f64 + 0.5, y);
            [mx - dx, my - dy]
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{View, tile};

    fn view() -> View {
        View {
            center: [139.77, 35.68],
            zoom: 14.3,
            bearing: 37.0,
            width: 301,
            height: 200,
            pixel_ratio: 2.0,
            margin: 0,
            tiled: false,
        }
    }

    #[test]
    fn every_pixel_is_read_where_the_ground_is_drawn() {
        for pitch in [15.0, 45.0, 60.0] {
            let (warp, _) = Warp::new_tilted_globe(&view(), 0.0, pitch);
            let world = warp.pixel_world().collect::<Vec<_>>();
            for (i, p) in world.iter().enumerate().step_by(97) {
                let pixel = [i % warp.size[0], i / warp.size[0]].map(|n| n as f64 + 0.5);
                let back = warp.world_to_screen(*p);
                assert!((back[0] - pixel[0]).hypot(back[1] - pixel[1]) < 1e-4, "{pitch}: {pixel:?} {back:?}");
            }
        }
    }

    #[test]
    fn rasters_keep_their_pixel_alignment_when_the_camera_tilts() {
        let v = view();
        let t = Transform::new(v.center, v.zoom, v.bearing, v.width.into(), v.height.into(), v.pixel_ratio);
        let off = t.aligned_offset();
        assert!(off[0].hypot(off[1]) > 0.1, "the view has something to align");
        let (warp, _) = Warp::new_tilted_globe(&v, 0.0, 50.0);
        let (mut row, y) = (Vec::new(), 150);
        warp.fill_inner_world_row(y, &mut row);
        for (read, ground) in row.iter().zip(warp.pixel_world().skip(y * warp.size[0])) {
            for k in 0..2 {
                assert!((ground[k] - read[k] - off[k] / t.world_size).abs() * t.world_size < 1e-4);
            }
        }
    }

    #[test]
    fn nothing_is_read_past_the_edge_of_the_map() {
        let north = View { center: [0.0, 80.0], zoom: 1.0, bearing: 0.0, ..view() };
        let (warp, _) = Warp::new_tilted_globe(&north, 0.0, 60.0);
        let world = warp.pixel_world().collect::<Vec<_>>();
        assert!(world[0][0].is_nan());
        assert!(world.iter().filter(|p| p[0].is_finite()).all(|p| (0.0..1.0).contains(&p[1])));
        assert!(tile::mercator_lat(world.last().unwrap()[1]).is_finite());
    }
}
