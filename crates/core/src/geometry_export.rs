//! Styled features of an area before the camera, with the pieces of each feature joined across tiles.
use crate::export::{CutKey, union};
use crate::render::{self, StyledBuilding};
use crate::source::SourceKind;
use crate::tile::RenderTile;
use crate::{Error, LayerType, Renderer, hash, mvt};
use serde_json::Value as J;
use std::borrow::Cow;
use std::rc::Rc;

type Polygon = Vec<Vec<[f64; 2]>>;

/// A building of a `fill-extrusion` layer: a feature of GeoJSON, or one polygon of a feature of a vector tile. Heights are in meters above the ground.
pub struct ExportedBuilding {
    /// Index into [`ExportedBuildings::layers`].
    pub layer: usize,
    /// As in the source. Missing for a building joined from pieces that no ID connects.
    pub id: Option<J>,
    pub properties: serde_json::Map<String, J>,
    /// Closed rings in Web Mercator coordinates from 0 to 1, with y down. The outer ring of each polygon comes first
    /// and has a positive area, and its holes a negative one.
    pub polygons: Vec<Polygon>,
    pub height: f64,
    pub base: f64,
    pub opacity: f64,
    pub wall: [u8; 3],
    pub roof: [u8; 3],
}

/// The style layer, the source and the source layer of some buildings.
pub struct ExportedLayer {
    pub id: String,
    pub source: String,
    pub source_layer: Option<String>,
}

#[derive(Default)]
pub struct ExportedBuildings {
    pub layers: Vec<ExportedLayer>,
    pub buildings: Vec<ExportedBuilding>,
    /// Buildings that tiles had cut.
    pub joined: usize,
    /// Those of `joined` that no ID connects. Touching buildings with equal properties became one, without an ID.
    pub unidentified: usize,
    /// Buildings that lost a roof shape, a pattern or rounded corners.
    pub simplified: usize,
}

/// A polygon of a feature in one tile.
struct Piece {
    tile: RenderTile,
    rings: Polygon,
    bounds: [[f64; 2]; 2],
    /// It reaches over an edge of its tile, so other tiles may have more of it.
    cut: bool,
    styled: Rc<StyledBuilding>,
}

impl Piece {
    fn id(&self) -> Option<Cow<'_, str>> {
        self.styled.feature.id.as_ref().map(mvt::FeatureId::state_key)
    }

    fn overlaps(&self, other: &Self) -> bool {
        (0..2).all(|k| self.bounds[0][k] <= other.bounds[1][k] && other.bounds[0][k] <= self.bounds[1][k])
    }
}

/// Which pieces another tile continues under the same ID. Some tilesets number the features of each tile, and some
/// merge buildings in each tile, under the ID of one of them.
fn continued(pieces: &[Piece]) -> Vec<bool> {
    let cut: Vec<&Piece> = pieces.iter().filter(|p| p.cut).collect();
    let same = |p: &Piece, o: &Piece| o.tile != p.tile && p.id().is_some() && o.id() == p.id() && o.overlaps(p);
    pieces.iter().map(|p| p.cut && cut.iter().any(|o| same(p, o))).collect()
}

/// The polygons of a feature. A ring that turns like the first one starts another polygon.
fn split(rings: Polygon) -> Vec<Polygon> {
    let area = |ring: &[[f64; 2]]| {
        let Some(&o) = ring.first() else { return 0. };
        ring.array_windows().map(|[p, q]| (p[0] - o[0]) * (q[1] - o[1]) - (q[0] - o[0]) * (p[1] - o[1])).sum::<f64>()
    };
    let mut out: Vec<Polygon> = Vec::new();
    let mut outer = 0.;
    for ring in rings {
        let area = area(&ring);
        if area == 0. {
            continue;
        }
        if outer == 0. {
            outer = area;
        }
        match out.last_mut() {
            Some(polygon) if area * outer < 0. => polygon.push(ring),
            _ => out.push(vec![ring]),
        }
    }
    out
}

fn id_json(id: &mvt::FeatureId) -> J {
    match id {
        mvt::FeatureId::Mvt(id) => J::from(*id),
        other => other.to_value().to_json(),
    }
}

impl ExportedBuildings {
    fn add(&mut self, layer: usize, id: Option<&mvt::FeatureId>, s: &StyledBuilding, polygons: Vec<Polygon>) {
        if polygons.is_empty() {
            return;
        }
        self.simplified += usize::from(s.simplified);
        let properties = s.feature.feature.properties.to_object();
        self.buildings.push(ExportedBuilding {
            layer,
            id: id.map(id_json),
            properties: properties.iter().map(|(k, v)| (k.to_string(), v.to_json())).collect(),
            polygons,
            height: s.height,
            base: s.base,
            opacity: s.opacity,
            wall: s.wall,
            roof: s.roof,
        });
    }
}

impl Renderer {
    /// The buildings in the tiles of the view. Call [`Renderer::enable_feature_queries`] before `needs`, so that
    /// they have all their properties.
    pub fn export_buildings(&self) -> Result<ExportedBuildings, Error> {
        if !self.frame_needs().is_empty() {
            return Err(Error::NotReady);
        }
        let (ctx, eval) = (self.ctx(), self.eval_context(self.transform.zoom));
        let no_mask = render::raster::Mask::empty();
        let mut out = ExportedBuildings::default();
        for layer in &self.style.layers {
            if layer.layer_type() != &LayerType::FillExtrusion || layer.is_hidden(&eval) {
                continue;
            }
            let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else { continue };
            let index = out.layers.len();
            out.layers.push(ExportedLayer {
                id: layer.id().to_owned(),
                source: name.clone(),
                source_layer: layer.source_layer().map(String::from),
            });
            let mut groups = hash::IndexMap::<CutKey, Vec<Piece>>::default();
            for (rt, layers, _) in self.tile_layers(src) {
                let Some(tile_layer) = self.source_layer(src, layer, layers.as_ref()) else { continue };
                let tf = render::TileFeatures { tile: rt, mask: &no_mask, layer: tile_layer, buckets: None };
                let (n, e) = ((1u64 << rt.canonical.z) as f64, f64::from(tile_layer.extent));
                let origin = [rt.wrap as f64 * n + f64::from(rt.canonical.x), f64::from(rt.canonical.y)];
                for styled in render::styled_buildings(layer, &ctx, &tf) {
                    let source = &tile_layer.features[styled.feature.index];
                    let rings = source.geometry.iter().map(|ring| ring.iter().map(|p| p.map(f64::from)).collect());
                    let polygons = split(rings.collect());
                    let styled = Rc::new(styled);
                    let key = CutKey(index, styled.feature.feature.properties.to_object());
                    let group = groups.entry(key).or_default();
                    for mut rings in polygons {
                        let (mut lo, mut hi) = ([f64::MAX; 2], [f64::MIN; 2]);
                        for p in rings.iter().flatten() {
                            for k in 0..2 {
                                (lo[k], hi[k]) = (lo[k].min(p[k]), hi[k].max(p[k]));
                            }
                        }
                        // Only in the buffer: the neighbor that it is in has it.
                        if (0..2).any(|k| hi[k] <= 0. || lo[k] >= e) {
                            continue;
                        }
                        let world = |p: [f64; 2]| -> [f64; 2] { std::array::from_fn(|k| (origin[k] + p[k] / e) / n) };
                        rings.iter_mut().flatten().for_each(|p| *p = world(*p));
                        group.push(Piece {
                            tile: rt,
                            rings,
                            bounds: [lo, hi].map(world),
                            cut: (0..2).any(|k| lo[k] < 0. || hi[k] > e),
                            styled: Rc::clone(&styled),
                        });
                    }
                }
            }
            // Tiles can merge many buildings into a feature, so each polygon is a building there.
            // The features of GeoJSON are as the user made them.
            let whole = src.kind == SourceKind::GeoJson;
            for pieces in groups.into_values() {
                let continued = if whole { Vec::new() } else { continued(&pieces) };
                // By ID, without one for those joined by their properties.
                let mut joins = hash::IndexMap::<Option<String>, Vec<Piece>>::default();
                for (i, mut piece) in pieces.into_iter().enumerate() {
                    let id = piece.id().filter(|_| whole || continued[i]).map(Cow::into_owned);
                    if id.is_some() || piece.cut {
                        joins.entry(id).or_default().push(piece);
                        continue;
                    }
                    for polygon in union(std::mem::take(&mut piece.rings)) {
                        out.add(index, piece.styled.feature.id.as_ref(), &piece.styled, vec![polygon]);
                    }
                }
                for (key, mut pieces) in joins {
                    let cut = pieces.iter().any(|p| p.cut);
                    let polygons = union(pieces.iter_mut().flat_map(|p| std::mem::take(&mut p.rings)).collect());
                    let styled = &pieces[0].styled;
                    if key.is_some() && whole {
                        out.joined += usize::from(cut);
                        out.add(index, styled.feature.id.as_ref(), styled, polygons);
                        continue;
                    }
                    out.joined += polygons.len();
                    out.unidentified += if key.is_some() { 0 } else { polygons.len() };
                    for polygon in polygons {
                        out.add(index, styled.feature.id.as_ref().filter(|_| key.is_some()), styled, vec![polygon]);
                    }
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{View, mvt};
    use serde_json::json;

    const E: i32 = 4096;

    fn building(id: u64, height: f64, rings: Vec<[i32; 4]>) -> mvt::Feature {
        let ring = |[x0, y0, x1, y1]: [i32; 4]| vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0]];
        mvt::Feature {
            id: Some(mvt::FeatureId::Mvt(id)),
            ty: mvt::GeomType::Polygon,
            properties: crate::expression::Properties::Object(std::sync::Arc::new(
                [("h".into(), height.into())].into_iter().collect(),
            )),
            geometry: mvt::Geometry::Ready(rings.into_iter().map(ring).collect()),
        }
    }

    /// Export two tiles side by side at z1. Returns the result with its buildings sorted by ID.
    fn export(west: Vec<mvt::Feature>, east: Vec<mvt::Feature>) -> ExportedBuildings {
        let style = json!({
            "version": 8,
            "sources": {"s": {"type": "vector", "tiles": ["t/{z}/{x}/{y}"], "maxzoom": 1}},
            "layers": [{"id": "b", "type": "fill-extrusion", "source": "s", "source-layer": "b",
                "paint": {"fill-extrusion-height": ["get", "h"]}}]
        });
        let view = View { center: [0., 60.], zoom: 1., width: 400, height: 100, ..View::tile(1, 0, 0, 512) };
        let mut r = Renderer::new(&style.to_string(), View { tiled: false, ..view }).unwrap();
        r.enable_feature_queries();
        let layer = |features| mvt::encode(&[mvt::Layer { name: "b".into(), extent: E as u32, features }]);
        let (west, east) = (layer(west), layer(east));
        for need in r.needs() {
            let data = match need.url.as_str() {
                "t/1/0/0" => Some(&west[..]),
                "t/1/1/0" => Some(&east[..]),
                _ => None,
            };
            r.provide(&need.url, data);
        }
        let mut out = r.export_buildings().unwrap();
        out.buildings.sort_by_key(|b| b.id.as_ref().and_then(J::as_u64));
        out
    }

    fn area(b: &ExportedBuilding) -> f64 {
        let ring = |r: &Vec<[f64; 2]>| r.array_windows().map(|[p, q]| p[0] * q[1] - q[0] * p[1]).sum::<f64>() / 2.;
        b.polygons.iter().flatten().map(ring).sum::<f64>() * f64::from(2 * E).powi(2)
    }

    #[test]
    fn pieces_join_by_id_and_keep_equal_neighbors_apart() {
        let pieces = |x: i32| {
            vec![
                building(1, 9., vec![[E - 100 - x, 2000, E + 60 - x, 2100]]),
                building(2, 9., vec![[E - 100 - x, 2100, E + 60 - x, 2200]]),
            ]
        };
        let out = export(pieces(0), pieces(E));
        assert_eq!((out.buildings.len(), out.joined, out.unidentified), (2, 2, 0));
        for (b, id) in out.buildings.iter().zip([1, 2]) {
            assert_eq!((&b.id, b.height, b.properties["h"].as_f64()), (&Some(json!(id)), 9., Some(9.)));
            assert!((area(b) - 16000.).abs() < 1., "{}", area(b));
        }
    }

    #[test]
    fn pieces_without_a_common_id_join_by_properties() {
        let out = export(
            vec![building(7, 9., vec![[E - 100, 2000, E + 60, 2100], [100, 100, 200, 200]])],
            vec![building(8, 9., vec![[-60, 2000, 60, 2100]])],
        );
        // A merged feature gives a building for each polygon.
        assert_eq!((out.buildings.len(), out.joined, out.unidentified), (2, 1, 1));
        assert_eq!(out.buildings[0].id, None);
        assert!((area(&out.buildings[0]) - 16000.).abs() < 1.);
        assert_eq!(out.buildings[1].id, Some(json!(7)));
        assert!((area(&out.buildings[1]) - 10000.).abs() < 1.);
    }

    #[test]
    fn buildings_of_different_heights_stay_apart() {
        let out = export(
            vec![building(1, 9., vec![[E - 100, 2000, E, 2100]])],
            vec![building(1, 12., vec![[0, 2000, 60, 2100]])],
        );
        assert_eq!(out.buildings.len(), 2);
        assert_eq!(out.joined, 0);
    }
}
