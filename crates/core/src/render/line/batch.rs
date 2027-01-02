//! Batch strokes use the same joins, quantized normals and coverage as tiled lines.
use super::*;
use super::{
    solid::SolidStrip,
    strip::{Stroke, edge_alpha},
};
use crate::batch::{Placement, Reach, Row, place_in_chunk};
use crate::render::{dummy_tile, raster};

impl Joints {
    pub(super) fn batch(&self, row: &Row, builder: &mut Builder, points: &mut Vec<P>, origin: P) {
        builder.vertices.clear();
        builder.line_starts.clear();
        builder.line_scales.clear();
        builder.linesofar_f64.clear();
        for path in row.paths() {
            points.clear();
            points.extend(path.iter().map(|p| [p[0] - origin[0], origin[1] - p[1]]));
            self.add_line(builder, points, row.feature().ty == GeomType::Polygon, f64::INFINITY);
        }
    }
}

pub(crate) fn draw_batch<'a>(
    target: &mut Target,
    layer: &Layer,
    ctx: &Ctx,
    place: Placement,
    rows: impl Iterator<Item = (usize, &'a Row)>,
    mut widths: Option<&mut [Reach]>,
) {
    let tile = crate::tile::RenderTile { overscaled_z: ctx.transform.zoom.floor().max(0.) as u8, ..dummy_tile() };
    let shared = Joints::shared(layer, ctx, &tile);
    let (mut builder, mut points, mut screen) = (Builder::default(), Vec::new(), Vec::new());
    let dpr = ctx.transform.pixel_ratio;
    let common = (!ctx.has_paint_transition(layer.index)
        && PAINT_KEYS.iter().all(|&key| layer.paint(key).is_feature_constant()))
    .then(|| LinePaint::new(layer, ctx, None, &tile));
    let [cos, sin] = place.turn;
    let area = place.crs_bounds(target.clip.map(|v| v as f64), 1.);
    // Each of the two extrude components is a signed byte. Allow for
    // rotation and a different pixel scale along each output axis.
    let pad_units =
        std::f64::consts::SQRT_2 * (128. / EXTRUDE_SCALE) * dpr / place.to_screen[0].min(place.to_screen[1]);
    for (slot, row) in rows {
        let feature = Some(row.feature());
        let paint = common.unwrap_or_else(|| LinePaint::new(layer, ctx, feature, &tile));
        let stroke = paint.filter(|p| p.width > 0.).map(|p| Stroke::new(p.stroke(), dpr)).filter(Stroke::fits_f32);
        if let Some(widths) = widths.as_deref_mut() {
            let (chunk, index) = place_in_chunk(slot);
            let width = stroke.as_ref().map_or(0., |s| s.outset as f32 * dpr as f32 - 0.5);
            widths[chunk].record(index, width);
        }
        let (Some(paint), Some(stroke)) = (paint, stroke) else { continue };
        if !row.overlaps(area, pad_units * (stroke.outset + stroke.offset.abs())) {
            continue;
        }
        let own = shared.is_none().then(|| Joints::new(layer, ctx, feature, &tile));
        let joints = shared.as_ref().or(own.as_ref()).unwrap();
        joints.batch(row, &mut builder, &mut points, place.origin);
        let line = builder.as_slice();
        screen.clear();
        screen.extend(line.vertices.iter().map(|v| {
            let [x, y] = place.place(v.pos);
            let [u, v] = stroke.extrude(v);
            [x + (cos * u - sin * v) * dpr, y + (sin * u + cos * v) * dpr]
        }));
        let mut solid = SolidStrip::new(None, paint.c, &stroke);
        for t in line.triangles() {
            let tri = t.map(|i| screen[i]);
            let sides = t.map(|i| {
                let v = &line.vertices[i];
                [if v.round() { 1. } else { 0. }, if v.up() { 1. } else { -1. }]
            });
            if let Some(solid) = &mut solid {
                solid.push(target, t, (tri, sides), &screen);
            } else {
                raster::triangle(target, None, tri, sides, &mut |&[round, up]| {
                    let a = edge_alpha(round, up, stroke.outset as f32, stroke.inset as f32, stroke.blur as f32);
                    (a > 0.).then(|| paint.c.map(|v| v * a))
                });
            }
        }
        if let Some(solid) = &mut solid {
            solid.flush(target);
        }
    }
}
