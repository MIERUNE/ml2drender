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
        let most = |reach: &Reach| match reach {
            Reach::Same(reach) => *reach,
            Reach::Each { most, .. } => *most,
        };
        let widest = self.reach.iter().flatten().map(most).fold(0., f32::max);
        let area = self.place.crs_bounds(bounds, f64::from(widest));
        let grid = self.grid.get_or_init(|| Grid::new(self.rows.iter().map(|row| row.bounds())));
        let near = grid.candidates(area);
        let count = near.as_ref().map_or(self.rows.len(), Vec::len);
        for i in 0..count {
            let slot = near.as_ref().map_or(count - 1 - i, |near| near[i] as usize);
            let row = &**self.rows.get(slot);
            if !row.overlaps(area, 0.) || !*self.shown.get(slot) {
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
        let screen = |p: &Point| self.place.screen(*p);
        match &self.reach {
            Some(reach) => {
                let (chunk, slot) = place_in_chunk(slot);
                let reach = match &reach[chunk] {
                    Reach::Same(reach) => *reach,
                    Reach::Each { of, .. } => of[slot],
                };
                if row.feature().ty == GeomType::Point {
                    return reach > 0.
                        && row
                            .points()
                            .iter()
                            .any(|p| crate::render::circle::Hit::flat(screen(p), reach.into()).intersects(bounds));
                }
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

pub(super) fn geometry(row: &Row) -> Geometry {
    let all = || row.paths().map(<[_]>::to_vec).collect();
    match (row.feature().ty, row.multi()) {
        (GeomType::Point, false) => Geometry::Point(row.points()[0]),
        (GeomType::Point, true) => Geometry::MultiPoint(row.points().to_vec()),
        (GeomType::Polygon, false) => Geometry::Polygon(all()),
        (GeomType::Polygon, true) => {
            Geometry::MultiPolygon(row.areas().map(|rings| rings.map(<[_]>::to_vec).collect()).collect())
        }
        (_, false) => Geometry::LineString(row.paths().next().unwrap().to_vec()),
        (_, true) => Geometry::MultiLineString(all()),
    }
}
