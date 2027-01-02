//! A projected layer draws directly on the output target. Only queries need a per-slot snapshot.
use super::{Batch, BatchHits, Parts, Placement, Reach, Row};
use crate::{
    Error, FeatureIndex, Renderer,
    expression::style::LayerType,
    mvt::GeomType,
    render::{self, Ctx, raster::Target},
    style::Layer,
};
use std::sync::Arc;

impl Renderer {
    // Reject unsupported visible layers before changing the retained frame or its hit index.
    pub(crate) fn validate_batches(&self) -> Result<(), Error> {
        if self.batch_state.serial == 0 {
            return Ok(());
        }
        let ctx = self.ctx();
        let eval = self.eval_context(self.transform.zoom);
        for layer in &self.style.layers {
            let Some(batch) = layer.source().and_then(|s| self.sources.get(s)).and_then(|s| s.batch()) else {
                continue;
            };
            if layer.is_hidden(&eval) {
                continue;
            }
            let warp = batch.warp(&self.projection)?;
            Placement::new(warp, warp.middle())?;
            super::style::validate_layer(layer, &ctx, self.queries_enabled)?;
        }
        Ok(())
    }
}

impl Batch {
    pub(crate) fn draw(&self, target: &mut Target, layer: &Layer, ctx: &Ctx, index: Option<&mut FeatureIndex>) {
        // The draw warp may have a smaller margin than the source coverage warp.
        let warp = ctx.transform.warp().expect("validated projected batch");
        let place = Placement::new(warp, warp.middle()).expect("validated batch placement");
        if *layer.layer_type() == LayerType::Circle {
            let hits = render::circle::draw_batch(target, self, layer, ctx, place, index.is_some());
            if let (Some(index), Some(hits)) = (index, hits) {
                index.batch_layer(layer, target.clip, hits);
            }
            return;
        }
        let env = ctx.eval_environment(ctx.transform.zoom.floor());
        let show = |row: &Row| {
            matches!(row.feature().ty, GeomType::Polygon | GeomType::LineString)
                && layer.filter().is_none_or(|filter| {
                    filter.evaluate(&env.context().with_feature(&row.feature().feature)).is_truthy()
                })
        };
        let shown = index.is_some().then(|| Parts::new(self.rows.iter().map(|r| show(r))));
        let rows = || {
            self.rows.iter().enumerate().filter_map(|(i, row)| {
                shown.as_ref().map_or_else(|| show(row), |s| *s.get(i)).then_some((i, row.as_ref()))
            })
        };
        let reach = match layer.layer_type() {
            LayerType::Fill => {
                render::fill::draw_batch(target, layer, ctx, place, rows);
                None
            }
            LayerType::Line => {
                let mut reach = index.is_some().then(|| vec![Reach::Same(0.); self.rows.len().div_ceil(super::CHUNK)]);
                render::line::draw_batch(target, layer, ctx, place, rows(), reach.as_deref_mut());
                reach
            }
            _ => unreachable!("validated batch layer"),
        };
        if let (Some(index), Some(shown)) = (index, shown) {
            index.batch_layer(
                layer,
                target.clip,
                BatchHits {
                    rows: self.rows.clone(),
                    shown,
                    grid: Arc::clone(&self.grid),
                    place,
                    reach,
                    zoom: ctx.transform.zoom,
                },
            );
        }
    }
}
