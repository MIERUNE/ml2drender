//! Raster tile crossfade history and parent/child fade resolution.

use crate::hash::{self, HashMap};
use crate::image;
use crate::render::raster_layer::ParentFade;
use crate::source::{Data, Source, TileData, stamp};
use crate::style;
use crate::tile::{RenderTile, TileId};
use std::rc::Rc;

pub(crate) struct ActiveRasterFade {
    parent_id: TileId,
    parent_tex: Rc<image::Texture>,
    started_ms: f64,
    end_ms: f64,
}

pub(crate) struct DepartingRaster {
    tile: RenderTile,
    parent: TileId,
    started_ms: f64,
}

#[derive(Default)]
pub(crate) struct RasterHistory {
    /// Only the previous draw can supply outgoing tiles. A cached tile may
    /// belong to an unrelated view, or to a different copy of the world.
    pub(crate) visible: hash::HashSet<(TileId, i32)>,
    pub(crate) departing: Vec<DepartingRaster>,
    pub(crate) drawn: bool,
}

#[derive(Default)]
pub(crate) struct RasterFades {
    pub(crate) rendered: HashMap<usize, RasterHistory>,
    /// Active child-over-parent crossfades (`(layer_index, child_tile) -> fade`).
    pub(crate) active: HashMap<(usize, TileId), ActiveRasterFade>,
    /// Whether any raster tile drawn in the current frame is still fading (`t < 1.0`).
    pub(crate) pending: bool,
}

impl RasterFades {
    // Raster fades use draw indices to look up their source in prune().
    pub(crate) fn reorder(&mut self, destination: &[usize], len: usize) {
        self.rendered = std::mem::take(&mut self.rendered)
            .into_iter()
            .filter_map(|(layer, ids)| (destination[layer] < len).then_some((destination[layer], ids)))
            .collect();
        self.active = std::mem::take(&mut self.active)
            .into_iter()
            .filter_map(|((layer, tile), fade)| {
                (destination[layer] < len).then_some(((destination[layer], tile), fade))
            })
            .collect();
    }

    /// Follow layers kept by a replacement style. Drop history for tiles their sources no longer hold.
    pub(crate) fn remap(
        &mut self,
        layers: &HashMap<usize, usize>,
        style: &style::Style,
        sources: &HashMap<String, Source>,
    ) {
        let held = |layer: usize, id: &TileId| {
            let source = style.layers.get(layer).and_then(|l| sources.get(l.source()?));
            source.is_some_and(|s| matches!(s.tiles.get(id), Some(Some(TileData::Raster(_)))))
        };
        self.rendered = std::mem::take(&mut self.rendered)
            .into_iter()
            .filter_map(|(layer, mut history)| {
                let layer = *layers.get(&layer)?;
                history.visible.retain(|(id, _)| held(layer, id));
                history.departing.retain(|d| held(layer, &d.tile.canonical) && held(layer, &d.parent));
                Some((layer, history))
            })
            .collect();
        self.active = std::mem::take(&mut self.active)
            .into_iter()
            .filter_map(|((layer, id), fade)| {
                let layer = *layers.get(&layer)?;
                held(layer, &id).then_some(((layer, id), fade))
            })
            .collect();
    }

    pub(crate) fn resolve_fades(
        &mut self,
        layer: usize,
        resolved: &mut Vec<(RenderTile, TileId)>,
        src: &Source,
        duration_ms: f64,
        now_ms: f64,
        clock: u64,
    ) -> HashMap<TileId, ParentFade> {
        let min_z = match &src.data {
            Data::Tiled(tj) => tj.minzoom,
            _ => 0,
        };
        let duration_ok = duration_ms.is_finite() && duration_ms > 0.0;
        let mut out = HashMap::default();
        let history = self.rendered.entry(layer).or_default();
        history.drawn = true;
        let mut visible = hash::HashSet::default();
        visible.reserve(resolved.len());

        for &(tile, data_id) in resolved.iter() {
            if !matches!(src.tiles.get(&data_id), Some(Some(TileData::Raster(_)))) {
                continue;
            }
            visible.insert((data_id, tile.wrap));
            if out.contains_key(&data_id) {
                continue;
            }
            let key = (layer, data_id);
            if !duration_ok {
                self.active.remove(&key);
                continue;
            }
            if let Some(fade) = self.active.get_mut(&key) {
                let t = ((now_ms - fade.started_ms) / duration_ms).clamp(0.0, 1.0);
                if t < 1.0 {
                    fade.end_ms = fade.started_ms + duration_ms;
                    self.pending = true;
                    out.insert(
                        data_id,
                        ParentFade { parent_id: fade.parent_id, tex: Rc::clone(&fade.parent_tex), t: t as f32 },
                    );
                } else {
                    self.active.remove(&key);
                }
                continue;
            }
            if history.visible.contains(&(data_id, tile.wrap)) {
                continue;
            }
            if let Some((parent_id, parent_tex)) = (min_z..data_id.z).rev().find_map(|z| {
                let p = data_id.parent_at(z);
                if !history.visible.contains(&(p, tile.wrap)) {
                    return None;
                }
                match src.tiles.get(&p) {
                    Some(Some(TileData::Raster(tex))) => Some((p, Rc::clone(tex))),
                    _ => None,
                }
            }) {
                // A reversal starts at the current mixture, even if a child
                // comes back before it has finished fading out.
                let started_ms = history
                    .departing
                    .iter()
                    .find(|d| d.tile.canonical == data_id && d.tile.wrap == tile.wrap && d.parent == parent_id)
                    .map_or(now_ms, |d| reverse_fade(d.started_ms, now_ms, duration_ms));
                if now_ms >= started_ms + duration_ms {
                    continue;
                }
                self.active.insert(
                    key,
                    ActiveRasterFade {
                        parent_id,
                        parent_tex: Rc::clone(&parent_tex),
                        started_ms,
                        end_ms: started_ms + duration_ms,
                    },
                );
                self.pending = true;
                out.insert(
                    data_id,
                    ParentFade { parent_id, tex: parent_tex, t: ((now_ms - started_ms) / duration_ms) as f32 },
                );
            }
        }

        // Zooming out keeps the finer quad as the base of the blend. The
        // existing mixed-zoom masks let the parent fill uncovered regions.
        if duration_ok {
            for &(child, wrap) in history.visible.difference(&visible) {
                let parent = (child.z.saturating_sub(2)..child.z)
                    .rev()
                    .map(|z| child.parent_at(z))
                    .find(|&p| visible.contains(&(p, wrap)) && !out.contains_key(&p));
                let Some(parent) = parent else { continue };
                let started_ms = self
                    .active
                    .remove(&(layer, child))
                    .filter(|f| f.parent_id == parent)
                    .map_or(now_ms, |f| reverse_fade(f.started_ms, now_ms, duration_ms));
                let tile = RenderTile { canonical: child, overscaled_z: child.z, wrap };
                history.departing.push(DepartingRaster { tile, parent, started_ms });
            }
        }
        history.departing.retain(|d| {
            let child = d.tile.canonical;
            if !duration_ok
                || !visible.contains(&(d.parent, d.tile.wrap))
                || visible.contains(&(child, d.tile.wrap))
                || now_ms >= d.started_ms + duration_ms
                || !matches!(src.tiles.get(&child), Some(Some(TileData::Raster(_))))
            {
                return false;
            }
            let Some(Some(TileData::Raster(tex))) = src.tiles.get(&d.parent) else { return false };
            let weight = (1. - (now_ms - d.started_ms) / duration_ms).clamp(0., 1.);
            stamp(&mut src.last_used.borrow_mut(), child, clock);
            resolved.push((d.tile, child));
            out.insert(child, ParentFade { parent_id: d.parent, tex: Rc::clone(tex), t: weight as f32 });
            self.pending = true;
            true
        });
        history.visible = visible;
        out
    }

    pub(crate) fn prune(&mut self, now_ms: f64, style: &style::Style, sources: &HashMap<String, Source>) {
        self.active.retain(|&(layer, id), fade| {
            now_ms < fade.end_ms
                && self.rendered.get(&layer).is_some_and(|history| history.drawn)
                && style
                    .layers
                    .get(layer)
                    .and_then(|l| l.source())
                    .and_then(|s| sources.get(s))
                    .is_some_and(|src| src.tiles.contains_key(&id))
        });
        self.rendered.retain(|&layer, history| {
            let Some(src) = style.layers.get(layer).and_then(|l| l.source()).and_then(|s| sources.get(s)) else {
                return false;
            };
            history.visible.retain(|(id, _)| src.tiles.contains_key(id));
            std::mem::take(&mut history.drawn) && !history.visible.is_empty()
        });
    }
}

fn reverse_fade(started_ms: f64, now_ms: f64, duration_ms: f64) -> f64 {
    now_ms - (duration_ms - (now_ms - started_ms)).clamp(0., duration_ms)
}
