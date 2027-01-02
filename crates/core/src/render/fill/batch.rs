//! Solid polygons in output pixels. Keep scratch space for one polygon across features.
use super::*;
use crate::batch::{Placement, Row};

pub(crate) fn draw_batch<'a, I: Iterator<Item = (usize, &'a Row)>>(
    target: &mut Target,
    layer: &Layer,
    ctx: &Ctx,
    place: Placement,
    rows: impl Fn() -> I,
) {
    let tile = dummy_tile();
    let Some(lp) = FillLayerPaint::new(layer, ctx, Some(tile), Pass::All) else { return };
    let mut covered =
        if lp.outline_hidden { raster::BitSet::zeroed(target.w * target.h) } else { raster::BitSet::default() };
    let mut points = Vec::new();
    let (mut rings, mut holes, mut indices, mut earcut) = (Vec::new(), Vec::new(), Vec::new(), None);
    let area = place.crs_bounds(target.clip.map(|v| v as f64), 1.);
    let visible = || rows().filter(|(_, row)| row.overlaps(area, 0.));
    let screen = |p: &[f64; 2]| place.place([p[0] - place.origin[0], place.origin[1] - p[1]]);
    let paint = |row: &Row| lp.feature(layer, ctx, &tile, row.feature(), &mut None, Pass::All).filter(|f| f.visible);
    for (_, row) in visible() {
        let Some(fill) = paint(row) else { continue };
        let FillPaint::Color(color) = fill.paint else { unreachable!("validated solid fill") };
        for area in row.areas() {
            points.clear();
            rings.clear();
            for path in area {
                rings.push(path.len());
                points.extend(path.iter().map(screen));
            }
            if outside_clip(&points, target.clip) {
                continue;
            }
            let triangles = FillPolygon::triangulate(&points, &rings, &mut earcut, &mut holes, &mut indices);
            for t in triangles.as_chunks::<3>().0 {
                let tri = t.map(|i| points[i as usize]);
                if let Some(setup) = raster::Setup::new(target.clip, tri) {
                    setup.runs(|y, x0, x1| {
                        target.blend_run(None, y, x0..x1, color, 1);
                        if lp.outline_hidden {
                            covered.set_range(y * target.w + x0..y * target.w + x1);
                        }
                    });
                }
            }
        }
    }
    if !lp.antialias {
        return;
    }
    // As for tiled fills, explicit outlines draw over all interiors. Implicit
    // antialiasing of opaque fills only covers pixels outside the layer.
    for (_, row) in visible() {
        let Some(fill) = paint(row) else { continue };
        let FillPaint::Color(color) = fill.paint else { unreachable!("validated solid fill") };
        let blender = line_segment::Blender::new(fill.outline_color.unwrap_or(color));
        for path in row.paths() {
            points.clear();
            points.extend(path.iter().map(screen));
            raster::solid_ring(
                target,
                target.clip,
                &points,
                path.first() != path.last(),
                [0; 2],
                &blender,
                |_, i, _, _| !lp.outline_hidden || !covered.get(i),
            );
        }
    }
}
