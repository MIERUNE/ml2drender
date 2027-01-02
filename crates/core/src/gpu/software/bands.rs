//! Draw perspective views in bands of rows.
//!
//! A hill shows a part of the map that level ground would have in other rows. The corners of its triangles tell which
//! rows of the map each band looks up, and only those are kept.
use super::{
    Bent, Camera, Draped, Error, Frame, GlobeScene, Map, Pixel, Renderer, Scene, Strip, blend_surface, each_triangle,
};
use std::sync::Arc;

/// The rows of the map that the bands of a view look up.
pub(super) struct Reach {
    /// The rows of a band.
    step: usize,
    /// The rows of the view and those of the map.
    heights: [usize; 2],
    /// The first and last place in the map for each band.
    places: Vec<[f64; 2]>,
}

impl Reach {
    fn new(step: usize, heights: [usize; 2]) -> Self {
        Self { step, heights, places: vec![[f64::INFINITY, f64::NEG_INFINITY]; heights[0].div_ceil(step)] }
    }

    fn band(&self, i: usize) -> [usize; 2] {
        [i * self.step, ((i + 1) * self.step).min(self.heights[0])]
    }

    /// A triangle that shows the row `above / below` of the map. `corners` are their rows in the view, `above` and
    /// `below`, which are linear on the screen. Only what has a positive divisor shows.
    fn add(&mut self, corners: [[f64; 3]; 3]) {
        let rows = corners.map(|c| c[0]);
        let first = rows.iter().fold(f64::INFINITY, |a, &b| a.min(b)).max(0.);
        let last = rows.iter().fold(f64::NEG_INFINITY, |a, &b| a.max(b)).min(self.heights[0] as f64);
        if first > last {
            return;
        }
        for i in first as usize / self.step..=(last as usize / self.step).min(self.places.len() - 1) {
            let [top, bottom] = self.band(i).map(|y| y as f64);
            let [lo, hi] = &mut self.places[i];
            // Whether the corners have divisors without a place, and the signs of what they divide.
            let (mut far, mut signs) = (false, [false; 2]);
            let mut corner = |[_, above, below]: [f64; 3]| {
                signs[usize::from(above > 0.)] = true;
                if below > 0. {
                    *lo = lo.min(above / below);
                    *hi = hi.max(above / below);
                } else {
                    far = true;
                }
            };
            for k in 0..3 {
                let (a, b) = (corners[k], corners[(k + 1) % 3]);
                if (top..=bottom).contains(&a[0]) {
                    corner(a);
                }
                for edge in [top, bottom] {
                    if (a[0] < edge) != (b[0] < edge) {
                        let t = (edge - a[0]) / (b[0] - a[0]);
                        corner([0, 1, 2].map(|k| a[k] + t * (b[k] - a[k])));
                    }
                }
            }
            if far {
                if signs[0] {
                    *lo = f64::NEG_INFINITY;
                }
                if signs[1] {
                    *hi = f64::INFINITY;
                }
            }
        }
    }

    /// A triangle on a globe, with the places and the inverse distances of its corners. `row` is where a point of it
    /// shows the map, which is bent between the corners. The parts that this adds are bent by less than a row.
    fn add_bent(&mut self, w: f64, tri: [[f64; 3]; 3], row: &impl Fn([f64; 3]) -> f64, splits: usize) {
        let span = |k: usize| {
            let of = tri.map(|p| p[k]);
            [of[0].min(of[1]).min(of[2]), of[0].max(of[1]).max(of[2])]
        };
        let ([left, right], [top, bottom]) = (span(0), span(1));
        if right < 0. || left > w || bottom < 0. || top > self.heights[0] as f64 {
            return;
        }
        let rows = tri.map(row);
        let (lo, hi) = rows.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &r| (lo.min(r), hi.max(r)));
        let small = right - left < 8. && bottom - top < 8. && hi - lo < 3.;
        if small && rows.iter().all(|r| r.is_finite()) {
            return self.add([0, 1, 2].map(|i| [tri[i][1], rows[i], 1.]));
        }
        let middles: [[f64; 3]; 3] =
            std::array::from_fn(|i| std::array::from_fn(|k| (tri[i][k] + tri[(i + 1) % 3][k]) * 0.5));
        let between = middles.map(row);
        if rows.iter().chain(&between).all(|r| r.is_nan()) {
            return;
        }
        if (0..3).all(|i| (between[i] - (rows[i] + rows[(i + 1) % 3]) * 0.5).abs() < 1.) {
            return self.add([0, 1, 2].map(|i| [tri[i][1], rows[i], 1.]));
        }
        if splits == 0 {
            // The place runs away in front of the camera, so this may show any row.
            for way in [-1., 1.] {
                self.add(tri.map(|p| [p[1], way, 0.]));
            }
            return;
        }
        let ([a, b, c], [ab, bc, ca]) = (tri, middles);
        for part in [[a, ab, ca], [ab, b, bc], [ca, bc, c], [ab, bc, ca]] {
            self.add_bent(w, part, row, splits - 1);
        }
    }

    /// The rows from the middle of the map to rows to keep, with those that are mixed and room for rounding. `own` is
    /// the row of the map at the top of the view if that shows the map as it is, too.
    pub(super) fn rows(self, middle: f64, own: Option<usize>) -> Vec<[usize; 2]> {
        let most = self.heights[1] as f64;
        let rows = |(i, &[lo, hi]): (usize, &[f64; 2])| {
            let mut rows = [usize::MAX, 0];
            if lo <= hi && middle + hi > -3. && middle + lo < most + 3. {
                rows = [(middle + lo - 3.).clamp(0., most) as usize, (middle + hi + 4.).clamp(0., most) as usize];
            }
            if let Some(first) = own {
                let [top, bottom] = self.band(i).map(|y| y + first);
                rows = [rows[0].min(top), rows[1].max(bottom)];
            }
            rows
        };
        self.places.iter().enumerate().map(rows).collect()
    }
}

impl GlobeScene {
    /// The rows that each band of a view needs of a picture, of which the view begins at row `top`.
    fn reach(&self, step: usize, [w, h]: [usize; 2], picture: usize, top: usize) -> Vec<[usize; 2]> {
        let middle = top as f64 + h as f64 * 0.5;
        let Some(ground) = &self.ground else {
            return Reach::new(step, [h, picture]).rows(middle, Some(top));
        };
        ground_reach(ground, step, [w, h], picture).rows(middle, Some(top))
    }
}

pub(super) fn ground_reach(ground: &Bent, step: usize, [w, h]: [usize; 2], picture: usize) -> Reach {
    let mut reach = Reach::new(step, [h, picture]);
    let middle = h as f64 * 0.5 + ground.tilted().unwrap_or_default()[1];
    let whole = ground.places(0.).is_some();
    let row = |[x, y, near]: [f64; 3]| ground.places(y).map_or(f64::NAN, |row| row.row(x, near) - middle);
    let (mut corners, mut linear) = ([[0.; 3]; 3], [[0.; 3]; 3]);
    let mut n = 0;
    ground.triangles(|[x, y, z], v| {
        corners[n] = [x, y, (1. - z) / Camera::NEAR as f32].map(f64::from);
        linear[n] = [f64::from(y), v[1], v[2]];
        n += 1;
        if n == 3 {
            n = 0;
            if whole {
                reach.add_bent(w as f64, corners, &row, 8);
            } else {
                reach.add(linear);
            }
        }
    });
    reach
}

impl Renderer {
    /// `render_at_pitch` in bands of `rows` rows, top band first.
    #[doc(hidden)]
    pub fn render_bands_at_pitch(
        &mut self,
        pitch: f64,
        rows: usize,
        sink: &mut dyn FnMut(&[Pixel]),
    ) -> Result<(), Error> {
        self.software_frame(pitch, Frame::Bands { rows: rows.max(1), sink }).map(|_| ())
    }

    pub(super) fn perspective_bands(
        &mut self,
        pitch: f64,
        draped: Option<&Draped>,
        ground: Option<Arc<Bent>>,
        raised: bool,
        rows: usize,
        sink: &mut dyn FnMut(&[Pixel]),
    ) -> Result<(), Error> {
        self.begin_bands(self.clock)?;
        let this = &*self;
        if let Some(globe) = this.globe_scene(pitch, draped, ground) {
            let camera = globe.camera(this, pitch);
            return this.globe_bands(&globe, &camera, raised, rows, sink);
        }
        let t = this.scene_transform(draped);
        let mut scene = this.scene(pitch, t.as_ref().unwrap_or(&this.transform), draped, None)?;
        if rows < scene.size[1] {
            scene.measure();
        }
        this.flat_bands(&scene, rows, sink);
        Ok(())
    }

    fn flat_bands(&self, scene: &Scene, rows: usize, sink: &mut dyn FnMut(&[Pixel])) {
        let [w, h] = scene.size;
        let mut reach = Reach::new(rows, [h, scene.picture[1]]);
        let center = [w, h].map(|n| n as f64 * 0.5);
        if !scene.direct {
            each_triangle(&scene.camera, |tri| {
                reach.add(tri.map(|v| {
                    let [_, y, z] = super::point(v).map(f64::from);
                    let row = scene.drape.row(center, y);
                    let near = (1. - z) / Camera::NEAR;
                    [y, row.above[0] + row.above[1] * near, row.below[0] + row.below[1] * near]
                }));
            });
        }
        let needs = reach.rows(scene.drape.row(center, 0.).center[1], scene.direct.then_some(0));
        self.windowed(
            scene.picture,
            [rows, h],
            needs,
            |strip, map| self.shade_map(scene, strip, map),
            |[top, bottom], map| {
                sink(&self.perspective(scene, Strip { w, top, bottom }, map, None));
                Ok(())
            },
        )
        .expect("a flat map has no error while it is drawn");
    }

    fn globe_bands(
        &self,
        globe: &GlobeScene,
        camera: &Camera,
        raised: bool,
        rows: usize,
        sink: &mut dyn FnMut(&[Pixel]),
    ) -> Result<(), Error> {
        let picture = self.active_warp().expect("a globe").size;
        let [left, top, right, bottom] = self.gpu.larger.map(|n| n as usize);
        let size @ [w, h] = [picture[0] - left - right, picture[1] - top - bottom];
        let needs = globe.reach(rows, size, picture[1], top);
        let [below, above] = self.standing_layers();
        self.windowed(
            picture,
            [rows, h],
            needs,
            |_, _| {},
            |[top, bottom], map| {
                let strip = Strip { w, top, bottom };
                let (mut pixels, mut depth) = globe.lay(strip, map, self);
                self.draw_standing(below.clone(), size, strip, &mut pixels, None);
                if raised {
                    let mut surface = vec![[0; 4]; strip.len()];
                    self.raise_globe(globe, camera, size, strip, &mut depth, &mut surface, None)?;
                    blend_surface(&mut pixels, &surface);
                }
                self.draw_standing(above.clone(), size, strip, &mut pixels, None);
                sink(&pixels);
                Ok(())
            },
        )
    }

    /// Draw the map in bands, and each band of the view once the rows are there that it needs.
    fn windowed(
        &self,
        [w, h]: [usize; 2],
        [step, height]: [usize; 2],
        needs: Vec<[usize; 2]>,
        finish: impl Fn(Strip, &mut [Pixel]),
        mut draw: impl FnMut([usize; 2], Map) -> Result<(), Error>,
    ) -> Result<(), Error> {
        // The first row that this band or a later one needs.
        let mut keep: Vec<usize> = needs.iter().map(|n| n[0].min(h)).collect();
        for i in (1..keep.len()).rev() {
            keep[i - 1] = keep[i - 1].min(keep[i]);
        }
        let (mut held, mut top, mut ready) = (Vec::new(), 0, 0);
        let mut next = 0;
        let mut result = Ok(());
        self.draw_bands(self.band_layers(), step, &mut |rows| {
            let first = held.len();
            held.extend_from_slice(rows);
            let strip = Strip { w, top: ready, bottom: ready + rows.len() / w };
            finish(strip, &mut held[first..]);
            ready = strip.bottom;
            while result.is_ok() && next < needs.len() && needs[next][1] <= ready {
                let map = Map { pixels: &held, top, size: [w, h] };
                result = draw([next * step, ((next + 1) * step).min(height)], map);
                next += 1;
            }
            let drop = keep.get(next).map_or(ready, |&row| row.clamp(top, ready));
            held.drain(..(drop - top) * w);
            top = drop;
            result.is_ok()
        });
        debug_assert!(result.is_err() || next == needs.len());
        result
    }
}

#[cfg(test)]
impl Renderer {
    /// The view in bands of several heights, for the comparison with the whole picture.
    pub(super) fn in_bands(&mut self, pitch: f64) -> Vec<Result<Vec<Pixel>, Error>> {
        [37, 100]
            .map(|rows| {
                let mut all = Vec::new();
                self.render_bands_at_pitch(pitch, rows, &mut |px| all.extend_from_slice(px)).map(|()| all)
            })
            .into()
    }
}

#[cfg(test)]
pub(super) fn compare(banded: &[Result<Vec<Pixel>, Error>], whole: &Result<(Vec<u8>, bool), Error>) {
    for banded in banded {
        let (Ok(banded), Ok((whole, _))) = (banded, whole) else {
            // Bands also draw what is too large for the buffers of a whole picture.
            assert!(whole.is_err(), "{:?}", banded.as_ref().err());
            continue;
        };
        let whole = whole.as_chunks::<4>().0;
        assert_eq!(banded.len(), whole.len());
        let differ = banded.iter().zip(whole).filter(|(a, b)| a != b).count();
        let first = banded.iter().zip(whole).position(|(a, b)| a != b);
        assert_eq!(differ, 0, "first at {first:?} of {}", whole.len());
    }
}
