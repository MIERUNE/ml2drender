//! Hits of features that were drawn without tiles, tested against their original coordinates.
use super::{Bounds, D, Geometry, LayerInfo, Point, QueryHit};
use crate::{
    Error,
    batch::{BatchHits, Grid, Reach, Row, place_in_chunk},
    expression as ex,
    mvt::{FeatureId, GeomType},
};

impl BatchHits {
    /// Give `emit` what is in `bounds`, the last one drawn first. Each feature comes once, as a whole.
    pub(super) fn query(
        &self,
        info: &LayerInfo,
        bounds: Bounds,
        filter: Option<&ex::Expression>,
        mut emit: impl FnMut(&QueryHit) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if filter.is_some_and(|f| f.dependencies().contains(D::GEOMETRY)) {
            return Err(Error::Unsupported("a query filter that reads the geometry of untiled features".into()));
        }
        let [l, t, r, b] = bounds;
        let corners = [[l, t], [r, t], [r, b], [l, b]].map(|p| self.place.locate(p));
        let most = |reach: &Reach| match reach {
            Reach::Same(reach) => *reach,
            Reach::Each { most, .. } => *most,
        };
        let widest = self.reach.iter().flatten().map(most).fold(0., f32::max);
        let pad = f64::from(widest) / self.place.to_screen[0].min(self.place.to_screen[1]);
        let range = |k: usize, sign: f64, origin: f64| {
            let values = corners.map(|c| c[k] * sign);
            let [low, high] = [
                values.iter().copied().fold(f64::INFINITY, f64::min),
                values.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            ];
            [origin + low - pad, origin + high + pad]
        };
        let ([west, east], [south, north]) = (range(0, 1., self.place.origin[0]), range(1, -1., self.place.origin[1]));
        let grid = self.grid.get_or_init(|| Grid::new(self.rows.iter().map(|row| row.bounds())));
        let near = grid.candidates([west, south, east, north]);
        let count = near.as_ref().map_or(self.rows.len(), Vec::len);
        for i in 0..count {
            let slot = near.as_ref().map_or(count - 1 - i, |near| near[i] as usize);
            let row = &**self.rows.get(slot);
            let b = row.bounds();
            if b[0] > east || b[2] < west || b[1] > north || b[3] < south || !*self.shown.get(slot) {
                continue;
            }
            if !self.touches(row, slot, bounds) {
                continue;
            }
            let feature = &row.feature().feature;
            if let Some(filter) = filter {
                let ctx = ex::EvalContext::at_zoom(self.zoom.floor()).with_feature(feature);
                if !filter.evaluate(&ctx).is_truthy() {
                    continue;
                }
            }
            emit(&QueryHit {
                layer: &info.id,
                layer_type: info.kind,
                source: &info.source,
                properties: &feature.properties,
                occurrence: (0, 0, 0, 0, slot),
                source_layer: None,
                geometry: Some(geometry(row)),
                id: row.feature().id.as_ref().map(|id: &FeatureId| id.to_value().to_json()),
            })?;
        }
        Ok(())
    }

    fn touches(&self, row: &Row, slot: usize, bounds: Bounds) -> bool {
        let [x, y] = self.place.origin;
        let screen = |p: &Point| self.place.place([p[0] - x, y - p[1]]);
        match &self.reach {
            Some(reach) => {
                let (chunk, slot) = place_in_chunk(slot);
                let reach = match &reach[chunk] {
                    Reach::Same(reach) => *reach,
                    Reach::Each { of, .. } => of[slot],
                };
                reach > 0.
                    && row.paths().any(|path| {
                        let points: Vec<_> = path.iter().map(screen).collect();
                        points.windows(2).any(|s| crate::render::line::intersects(s[0], s[1], reach.into(), bounds))
                    })
            }
            None => row.areas().any(|rings| {
                let edges: Vec<[Point; 2]> = rings
                    .flat_map(|ring| ring.iter().zip(ring.iter().cycle().skip(1)))
                    .map(|(a, b)| [screen(a), screen(b)])
                    .collect();
                crate::render::fill::intersects(&edges, bounds)
            }),
        }
    }
}

fn geometry(row: &Row) -> Geometry {
    let all = || row.paths().map(<[_]>::to_vec).collect();
    match (row.feature().ty, row.multi()) {
        (GeomType::Polygon, false) => Geometry::Polygon(all()),
        (GeomType::Polygon, true) => {
            Geometry::MultiPolygon(row.areas().map(|rings| rings.map(<[_]>::to_vec).collect()).collect())
        }
        (_, false) => Geometry::LineString(row.paths().next().unwrap().to_vec()),
        (_, true) => Geometry::MultiLineString(all()),
    }
}
