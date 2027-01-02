//! Buildings on a globe. The shader bends the ground and lights the surfaces.
use super::*;
use crate::gpu::GlobeRaster;
use crate::render::globe::{self, Grid, Place};

/// The buildings of a tile on a globe. Each vertex has its place in tile units, its height in meters, its color
/// without light, its normal as [east, south, up], the vertical gradient, the occlusion, and how far around the
/// footprint it is if it is on a wall with a pattern (`Reach::at`). None of that depends on the camera or the light.
pub(crate) struct GlobeBuildings {
    pub(crate) tile: RenderTile,
    pub(crate) place: Place,
    pub(crate) rows: Vec<[u32; 6]>,
    /// For a layer with a pattern, the numbers of `PatternView` in two records, and then one for each triangle: its
    /// `Image`, and the height of the ground. Bits 24 and 25 of the size are those of `ExtrusionMesh::patterns`, and
    /// bit 26 tells that it is on a wall.
    pub(crate) patterns: Option<Vec<[u32; 4]>>,
}

/// If a face is that of a wall, where it is in the pattern, if there is one.
type Wall<'a> = Option<Option<&'a Reach>>;

/// Cut a surface where the grid does, and keep each new corner on it.
fn cut(tri: [Vertex; 3], grid: Grid, buffers: &mut [Vec<[f64; 2]>; 4], mut each: impl FnMut([Vertex; 3])) {
    let [a, b, c] = tri;
    let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    if grid.cells <= 1 || area.abs() < 1e-9 {
        return each(tri);
    }
    let lift = |p: [f64; 2]| {
        let u = ((p[0] - a[0]) * (c[1] - a[1]) - (p[1] - a[1]) * (c[0] - a[0])) / area;
        let v = ((b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])) / area;
        [p[0], p[1], a[2] + (b[2] - a[2]) * u + (c[2] - a[2]) * v]
    };
    globe::cut_triangle(tri.map(|[x, y, _]| [x, y]), grid, buffers, |part| {
        for i in 2..part.len() {
            each([part[0], part[i - 1], part[i]].map(lift));
        }
    });
}

/// `tiles` has each tile once.
#[expect(clippy::too_many_arguments)]
pub(crate) fn globe_extrusions(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    bounds: [usize; 4],
    camera: &Camera,
    light: &ExtrusionLight,
    shared: Option<&Shared>,
    mut index: Option<&mut FeatureIndex>,
    #[cfg_attr(not(feature = "cpu"), allow(unused_mut))] mut raster: Option<&mut GlobeRaster>,
) -> Result<Vec<GlobeBuildings>, Error> {
    let patterned = layer.paint_properties().is_set(Paint::FillExtrusionPattern);
    // The software renderer reads the images themselves instead of a sheet.
    let sheet = shared.filter(|_| patterned).map(|shared| shared as &dyn PatternImages);
    let globe = ctx.globe.expect("a globe");
    let fixed = |k| ctx.paint(layer, k, None, &dummy_tile());
    let gradient = fixed(Paint::FillExtrusionVerticalGradient).is_truthy();
    let Occlusion { intensity: wall_ao, radius: wall_radius } = Occlusion::walls(layer, ctx);
    let rounding = layer
        .layout_properties()
        .is_set(Layout::FillExtrusionRoundedCornerDistance)
        .then(|| layer.layout(Layout::FillExtrusionRoundedCornerDistance));
    let mut shaper = super::super::gpu::Shaper::default();
    let mut buffers = Default::default();
    let mut found = Vec::new();
    let buildings = BuildingPaint::new(layer, ctx);
    if let Some(index) = &mut index {
        index.begin_layer(layer, bounds);
    }
    for tf in tiles {
        let flat = fill_bucket_for_tile(layer, ctx, tf, None);
        let styles = Styles::evaluate(flat.groups.len(), None, |group| {
            style_of(buildings.as_ref()?, layer, ctx, tf, &flat, group, sheet)
        });
        if sheet.is_some_and(|sheet| sheet.is_full()) {
            return Err(Error::Unsupported(format!("GPU prototype: too many patterns in {}", layer.id())));
        }
        let rounded =
            rounding.filter(|_| styles.flat > 0).map(|radius| fill_bucket_for_tile(layer, ctx, tf, Some(radius)));
        let translate = ctx.translate(layer, "fill-extrusion", &tf.tile);
        let (place, other) = globe.places(ctx, &tf.tile, translate);
        let grid = globe.grid(&tf.tile);
        let meter = tile_meter(&tf.tile);
        let mut rows = Vec::new();
        #[cfg(feature = "cpu")]
        let (view, repeats) = (PatternView::new(ctx, &tf.tile), pattern::TilePattern::new(ctx, &tf.tile));
        #[cfg(not(feature = "cpu"))]
        let view = PatternView::new(ctx, &tf.tile);
        let mut patterns = sheet.map(|_| view.records().to_vec());
        let mut picks = Vec::new();
        #[cfg_attr(not(feature = "cpu"), allow(unused_mut))]
        let mut overflow = false;
        #[cfg(feature = "cpu")]
        let sun = raster.as_ref().map(|r| globe.in_tile(&tf.tile, r.light.direction()));
        let mut records = index.is_some().then(Vec::new);
        for Style { group, height, base, opacity, wall, roof, shape, direction, rise, image } in
            styles.rows.iter().copied()
        {
            #[cfg(feature = "cpu")]
            let skin = if patterned && raster.is_some() {
                // Like on a flat map, a building without its image is not there.
                let Some(image) = image_of(layer, ctx, tf, &flat.features[flat.groups[group].0]) else {
                    continue;
                };
                Some(image)
            } else {
                None
            };
            let bucket = if shape == RoofShape::Flat { rounded.as_ref().unwrap_or(&flat) } else { &flat };
            let polys = &bucket.groups[group].1;
            let start = picks.len();
            for polygon in &bucket.polygons[polys.clone()] {
                let [x0, y0, x1, y1] = polygon.bounds.map(f64::from);
                if x1 < 0. || y1 < 0. || x0 > EXTENT || y0 > EXTENT {
                    continue;
                }
                let points = &bucket.points[polygon.points.clone()];
                let lens = &bucket.ring_lens[polygon.ring_lens.clone()];
                let Some(&outer) = lens.first() else { continue };
                let profile = roof::Roof::new(shape, &points[..outer], direction, rise, height, base, 1. / meter);
                let (low, anchor) = camera.foundation(points, &tf.tile);
                let foot = if base == 0. && height > 0. { low - anchor } else { base };
                let mut face = |tri: [Vertex; 3], color: [f32; 3], normal: Option<Vertex>, wall: Wall| {
                    let (wall_side, reach) = (wall.is_some(), wall.flatten());
                    // The vertical gradient and the occlusion at a height above the ground.
                    let shade = |height_there: f64| {
                        let above = (height_there - foot).max(0.);
                        let grad = if wall_side && gradient && height > foot {
                            light.gradient(above, foot, height)
                        } else {
                            1.
                        };
                        let ao = if wall_side && wall_radius > 0. {
                            wall_ao * (1. - above / wall_radius).max(0.)
                        } else {
                            0.
                        };
                        (grad, ao)
                    };
                    let byte = |v: f64| (v.clamp(0., 1.) * 255.).round() as u8;
                    let [r, g, b] = color.map(|c| byte(f64::from(c) * opacity));
                    let color = u32::from_le_bytes([r, g, b, byte(opacity)]);
                    let mut emit = |tri: [Vertex; 3]| {
                        cut(tri, grid, &mut buffers, |tri| {
                            let normals = normal.map_or_else(|| profile.corner_normals(tri, meter), |n| [n; 3]);
                            let vertices: [_; 3] = std::array::from_fn(|i| {
                                let [x, y, h] = tri[i];
                                let [e, s, u] = normals[i].map(|v| (v * 127.).round() as i8 as u8);
                                let (grad, ao) = shade(h);
                                let [near, far] = reach.map_or(0, |reach| reach.at([x, y])).to_le_bytes();
                                [
                                    (x as f32).to_bits(),
                                    (y as f32).to_bits(),
                                    ((anchor + h) as f32).to_bits(),
                                    color,
                                    u32::from_le_bytes([e, s, u, 0]),
                                    u32::from_le_bytes([byte(grad), byte(ao), near, far]),
                                ]
                            });
                            #[cfg(feature = "cpu")]
                            let skin = skin.map(|image| {
                                let size = pattern::display_size(image);
                                let places = tri.map(|[x, y, h]| {
                                    let at = reach.map_or([x, y], |reach| {
                                        let before = [reach.first & 1, reach.first >> 1].map(|b| f64::from(b) * EXTENT);
                                        [f64::from(reach.at([x, y])) / 2. - before[0], h * view.rise - before[1]]
                                    });
                                    repeats.pattern_pos(size, at).map(f64::from)
                                });
                                (&**image, places)
                            });
                            if records.is_some() || raster.is_some() {
                                for place in std::iter::once(&place).chain(&other) {
                                    let corners = tri.map(|[x, y, h]| globe.raise(place, [x, y], anchor + h));
                                    let [Some(a), Some(b), Some(c)] = corners else { continue };
                                    visible(place, [a.0, b.0, c.0], |points, weights| {
                                        #[cfg(not(feature = "cpu"))]
                                        let _ = weights;
                                        #[cfg(feature = "cpu")]
                                        if let (Some(r), Some(sun)) = (raster.as_deref_mut(), sun) {
                                            let light =
                                                [a.1, b.1, c.1].map(|up| r.light.on_globe(sun, up, globe.globeness));
                                            r.paint(points, weights, vertices, light, skin);
                                            if records.is_some() && !r.reserve_triangle(&mut picks) {
                                                overflow = true;
                                                return;
                                            }
                                        }
                                        if records.is_some() {
                                            picks.extend(
                                                points.map(|[x, y, z]| [x.to_bits(), y.to_bits(), z.to_bits(), 0]),
                                            );
                                        }
                                    });
                                }
                            }
                            if let (Some(patterns), Some([at, size, ratio])) = (&mut patterns, image) {
                                let wall = reach.map_or(0, |reach| (4 | reach.first) << 24);
                                patterns.push([at, size | wall, ratio, (anchor as f32).to_bits()]);
                            }
                            if raster.is_none() {
                                rows.extend(vertices);
                            }
                        });
                    };
                    if tri.iter().all(|&[x, y, _]| (0.0..=EXTENT).contains(&x) && (0.0..=EXTENT).contains(&y)) {
                        emit(tri);
                    } else {
                        clip_roof(&tri, [true; 4], emit);
                    }
                };
                let mut storage = bucket.triangles.borrow_mut();
                let tris = polygon.ensure_triangles(
                    points,
                    lens,
                    &mut storage,
                    &mut shaper.earcut,
                    &mut shaper.holes,
                    &mut shaper.scratch,
                );
                for tri in tris.as_chunks::<3>().0 {
                    profile.triangles([0, 1, 2].map(|i| points[tri[i] as usize]), |[a, b, c]| {
                        // Turned like the walls, so that the outside of a building tells its far side.
                        let up = (b[0] - a[0]) * (c[1] - a[1]) >= (b[1] - a[1]) * (c[0] - a[0]);
                        let facet = if up { [a, b, c] } else { [a, c, b] };
                        let normal = (!profile.curved()).then(|| roof_normal(facet, meter));
                        face(facet, roof, normal, None);
                    });
                }
                if foot == height {
                    continue;
                }
                let mut offset = 0;
                let mut corners = Vec::new();
                for &len in lens {
                    let mut around = Around::default();
                    let ring = &points[offset..offset + len];
                    offset += len;
                    for (&p, &q) in ring.iter().zip(ring.iter().cycle().skip(1)) {
                        let [dx, dy] = [q[0] - p[0], q[1] - p[1]];
                        let len = dx.hypot(dy);
                        if len == 0. {
                            continue;
                        }
                        let normal = [dy / len, -dx / len, 0.];
                        let reach = patterned.then(|| around.wall(p, q, len));
                        let mut wall_of = |c: Vertex, d: Vertex| {
                            let a = [c[0], c[1], foot];
                            let b = [d[0], d[1], foot];
                            let mut quad = |a, b, c, d| {
                                face([a, b, d], wall, Some(normal), Some(reach.as_ref()));
                                face([a, d, c], wall, Some(normal), Some(reach.as_ref()));
                            };
                            // Add a horizontal break so AO fades over meters, not the entire facade.
                            if wall_ao > 0. && wall_radius > 0. && foot + wall_radius < c[2].max(d[2]) {
                                let at = |[x, y, h]: Vertex| [x, y, h.min(foot + wall_radius)];
                                quad(a, b, at(c), at(d));
                                quad(at(c), at(d), c, d);
                            } else {
                                quad(a, b, c, d);
                            }
                        };
                        profile.edge(p, q, |c, d| {
                            // On a globe, a wall bends with the ground.
                            corners.clear();
                            if grid.cells > 1 {
                                let end = |p: Vertex| [p[0], p[1]];
                                globe::cut_segment(end(c), end(d), grid.cell(), &mut corners);
                            }
                            let whole = (d[0] - c[0]).hypot(d[1] - c[1]);
                            let mut last = c;
                            for &[x, y] in &corners {
                                let t = (x - c[0]).hypot(y - c[1]) / whole;
                                let next = [x, y, c[2] + (d[2] - c[2]) * t];
                                wall_of(last, next);
                                last = next;
                            }
                            wall_of(last, d);
                        });
                    }
                }
            }
            if overflow {
                return Err(Error::Unsupported("software globe building query mesh exceeds 8 MiB".into()));
            }
            if let Some(records) = &mut records
                && start != picks.len()
            {
                let [mut low, mut high] = [[f32::INFINITY; 3], [f32::NEG_INFINITY; 3]];
                for corner in &picks[start..] {
                    for (i, v) in corner[..3].iter().map(|v| f32::from_bits(*v)).enumerate() {
                        low[i] = low[i].min(v);
                        high[i] = high[i].max(v);
                    }
                }
                records.push((&flat.features[flat.groups[group].0], start..picks.len(), [low, high]));
            }
        }
        if let (Some(index), Some(records)) = (&mut index, records) {
            let tile = BuildingTile::new(tf, layer.source_layer().is_some(), records.into_iter());
            index.buildings(&Surface::new(picks.into()), &Arc::new(tile), None);
        }
        if !rows.is_empty() {
            found.push(GlobeBuildings { tile: tf.tile, place, rows, patterns });
        }
    }
    Ok(found)
}

/// Clip once for both CPU pixels and hit testing. Each edge contributes at
/// most one intersection, so a clipped triangle has at most four corners.
fn visible(place: &Place, corners: [[f64; 6]; 3], mut emit: impl FnMut([[f32; 3]; 3], [Vertex; 3])) {
    let shown = corners.map(|p| place.shows(&p));
    if shown == [false; 3] {
        return;
    }
    // Carry the original barycentric weights through clipping and perspective division.
    let weights = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
    let mut points = [([0.; 3], [0.; 3]); 4];
    let mut count = 0;
    let mut push = |[x, y, z, w, ..]: [f64; 6], weight: Vertex| {
        points[count] = ([x, y, z].map(|v| (v / w) as f32), weight.map(|v| v / w));
        count += 1;
    };
    for i in 0..3 {
        let j = (i + 1) % 3;
        if shown[i] {
            push(corners[i], weights[i]);
        }
        if shown[i] != shown[j] {
            let (inside, outside) = if shown[i] { (corners[i], corners[j]) } else { (corners[j], corners[i]) };
            let at = |t: f64| std::array::from_fn(|k| inside[k] + (outside[k] - inside[k]) * t);
            // The horizon is not straight on a building.
            let (mut low, mut high) = (0., 1.);
            for _ in 0..24 {
                let middle = (low + high) / 2.;
                *(if place.shows(&at(middle)) { &mut low } else { &mut high }) = middle;
            }
            let t = if shown[i] { low } else { 1. - low };
            push(at(low), std::array::from_fn(|k| weights[i][k] + (weights[j][k] - weights[i][k]) * t));
        }
    }
    for i in 2..count {
        let tri = [points[0], points[i - 1], points[i]];
        emit(tri.map(|p| p.0), tri.map(|p| p.1));
    }
}
