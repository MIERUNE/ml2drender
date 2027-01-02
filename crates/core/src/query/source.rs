//! Loaded-source feature queries (`querySourceFeatures`) and cluster inspection
//! (`getClusterExpansionZoom`, `getClusterChildren`, `getClusterLeaves`) on a detached `FeatureIndex`.

use super::{FeatureIndex, Geometry, Point, PropertiesJson, geometry_from_paths};
use crate::{
    Error, J,
    expression::{self as ex, analysis::Dependencies as D, source::PromoteId},
    mvt::{self, FeatureId},
    render::{EXTENT, HostShape},
    source::SourceKind,
    supercluster::{ClusterFeature, ClusterIndex},
    tile::TileId,
};
use serde_core::{
    Deserialize, Serialize, Serializer,
    ser::{SerializeSeq, SerializeStruct},
};
use std::sync::Arc;

pub(crate) struct SourceSnapshot {
    pub(crate) kind: SourceKind,
    pub(crate) promote_id: Option<PromoteId>,
    /// Loaded canonical tiles covering the frame, deduplicated by data tile:
    /// `(data_id, overscaled_z, layers)`.
    pub(crate) tiles: Vec<(TileId, u8, Arc<mvt::CachedLayers>)>,
    pub(crate) cluster: Option<Arc<ClusterIndex>>,
}

struct SourceHit<'a> {
    source: &'a str,
    properties: &'a ex::Properties,
    occurrence: (u8, u8, u32, u32, usize),
    source_layer: Option<&'a str>,
    geometry: Option<Geometry>,
    id: Option<J>,
}

impl Serialize for SourceHit<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let len = 3
            + usize::from(self.source_layer.is_some())
            + usize::from(self.geometry.is_some())
            + usize::from(self.id.is_some());
        let mut s = serializer.serialize_struct("SourceHit", len)?;
        s.serialize_field("source", self.source)?;
        s.serialize_field("properties", &PropertiesJson(self.properties))?;
        s.serialize_field("occurrence", &self.occurrence)?;
        if let Some(source_layer) = self.source_layer {
            s.serialize_field("sourceLayer", source_layer)?;
        }
        if let Some(geometry) = &self.geometry {
            s.serialize_field("geometry", geometry)?;
        }
        if let Some(id) = &self.id {
            s.serialize_field("id", id)?;
        }
        s.end()
    }
}

struct ClusterHit<'a> {
    source: &'a str,
    id: Option<J>,
    coordinates: [f64; 2],
    properties: &'a ex::Object,
}

struct ObjectJson<'a>(&'a ex::Object);

impl Serialize for ObjectJson<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().map(|(k, v)| (k.as_ref(), v.to_json())))
    }
}

impl Serialize for ClusterHit<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let len = 3 + usize::from(self.id.is_some());
        let mut s = serializer.serialize_struct("ClusterHit", len)?;
        s.serialize_field("source", self.source)?;
        if let Some(id) = &self.id {
            s.serialize_field("id", id)?;
        }
        s.serialize_field("geometry", &Geometry::Point(self.coordinates))?;
        s.serialize_field("properties", &ObjectJson(self.properties))?;
        s.end()
    }
}

fn feature_geometry_type(ty: mvt::GeomType) -> ex::GeometryType {
    match ty {
        mvt::GeomType::Unknown => ex::GeometryType::Unknown,
        mvt::GeomType::Point => ex::GeometryType::Point,
        mvt::GeomType::LineString => ex::GeometryType::LineString,
        mvt::GeomType::Polygon => ex::GeometryType::Polygon,
    }
}

fn json_feature_id(id: &FeatureId) -> J {
    match id {
        FeatureId::Mvt(n) if *n > (1 << 53) - 1 => J::String(n.to_string()),
        _ => id.to_value().to_json(),
    }
}

fn promoted_source_id(promote: &PromoteId, layer_name: &str, props: &ex::Properties) -> Option<J> {
    let key = crate::promoted_key(promote, layer_name);
    let value = match props.get(&key) {
        Some(v) => Some(crate::geojson::promoted_id(v.to_value())),
        None if props.get("cluster").is_some_and(|v| v.to_value().is_truthy()) => {
            props.get("cluster_id").map(|v| ex::Value::Number(v.to_value().to_js_number()))
        }
        None => None,
    };
    value.map(|v| v.to_json())
}

fn parse_cluster_id(q: &J) -> Result<i64, Error> {
    let v = q.get("clusterId").ok_or_else(|| Error::Style("expected integer clusterId".into()))?;
    if let Some(i) = v.as_i64() {
        return Ok(i);
    }
    if let Some(f) = v.as_f64()
        && f.is_finite()
        && f.fract() == 0.0
        && (-9_007_199_254_740_991.0..=9_007_199_254_740_991.0).contains(&f)
    {
        return Ok(f as i64);
    }
    Err(Error::Style("expected integer clusterId".into()))
}

fn parse_optional_usize(q: &J, field: &str, default: Option<usize>) -> Result<Option<usize>, Error> {
    match q.get(field) {
        None => Ok(default),
        Some(J::Null) => Ok(None),
        Some(v) => {
            if let Some(n) = v.as_u64().and_then(|n| usize::try_from(n).ok()) {
                return Ok(Some(n));
            }
            if let Some(f) = v.as_f64()
                && f.is_finite()
                && f >= 0.0
                && f.fract() == 0.0
                && f <= usize::MAX as f64
            {
                return Ok(Some(f as usize));
            }
            Err(Error::Style(format!("expected non-negative integer {field}")))
        }
    }
}

fn serialize_cluster_features(source: &str, features: &[ClusterFeature]) -> Result<String, Error> {
    let json_error = |e: serde_json::Error| Error::Style(e.to_string());
    let mut output = Vec::new();
    let mut serializer = serde_json::Serializer::new(&mut output);
    let mut seq = serializer.serialize_seq(Some(features.len())).map_err(json_error)?;
    for f in features {
        seq.serialize_element(&ClusterHit {
            source,
            id: f.id.as_ref().map(ex::Value::to_json),
            coordinates: f.coordinates,
            properties: &f.properties,
        })
        .map_err(json_error)?;
    }
    SerializeSeq::end(seq).map_err(json_error)?;
    Ok(String::from_utf8(output).expect("JSON is UTF-8"))
}

impl FeatureIndex {
    fn cluster_source<'a>(&'a self, q: &'a J) -> Result<(&'a str, &'a ClusterIndex), Error> {
        let source = q.get("source").and_then(J::as_str).ok_or_else(|| Error::Style("expected source id".into()))?;
        let cluster = self
            .sources
            .get(source)
            .and_then(|s| s.cluster.as_deref())
            .ok_or_else(|| Error::Style(format!("Source \"{source}\" is not a clustered GeoJSON source")))?;
        Ok((source, cluster))
    }

    pub(super) fn query_source_value(&self, q: &J) -> Result<String, Error> {
        let json_error = |e: serde_json::Error| Error::Style(e.to_string());
        let source = q.get("source").and_then(J::as_str).ok_or_else(|| Error::Style("expected source id".into()))?;
        let source_layer = match q.get("sourceLayer") {
            None | Some(J::Null) => None,
            Some(v) => Some(String::deserialize(v).map_err(json_error)?),
        };
        let filter = q
            .get("filter")
            .filter(|v| !v.is_null())
            .map(|spec| ex::compile_filter(spec, None))
            .transpose()
            .map_err(|e| Error::Style(e.to_string()))?;
        let allowed = D::FEATURE_PROPERTIES | D::FEATURE_ID | D::GEOMETRY_TYPE | D::GEOMETRY | D::ZOOM;
        if filter.as_ref().is_some_and(|f| !allowed.contains(f.dependencies())) {
            return Err(Error::Unsupported("query filter requires unavailable frame inputs".into()));
        }
        let Some(snap) = self.sources.get(source) else {
            return Ok("[]".into());
        };
        let target_layer = match snap.kind {
            SourceKind::GeoJson => None,
            SourceKind::Vector => {
                let Some(sl) = source_layer.as_deref().filter(|s| !s.is_empty()) else {
                    return Ok("[]".into());
                };
                Some(sl)
            }
            _ => return Ok("[]".into()),
        };

        let mut output = Vec::new();
        let mut serializer = serde_json::Serializer::new(&mut output);
        let mut hits = serializer.serialize_seq(None).map_err(json_error)?;

        for &(tile, overscaled_z, ref layers) in &snap.tiles {
            let layer = match target_layer {
                Some(name) => layers.iter().find(|l| l.name == name),
                None => layers.first(),
            };
            let Some(layer) = layer else { continue };
            let scale = EXTENT / layer.extent.max(1) as f64;
            let canonical = ex::CanonicalTileId { z: tile.z, x: tile.x, y: tile.y };
            for (feature_index, f) in layer.features.iter().enumerate().filter(|(_, f)| !f.is_vacant()) {
                let geom_type = feature_geometry_type(f.ty);
                let host = HostShape { geometry: &f.geometry, ty: f.ty, scale, tile: canonical };
                if let Some(filter) = &filter {
                    let mut vm_feature = ex::Feature::new(f.properties.clone());
                    vm_feature.geometry_type = Some(geom_type);
                    vm_feature.id = f.id.as_ref().map(FeatureId::to_value);
                    let row = ex::spatial::SpatialRow::new(feature_index, &host);
                    let ctx = ex::EvalContext::at_zoom(overscaled_z as f64).with_feature(&vm_feature);
                    if !filter.evaluate_spatial(&ctx, &row).is_truthy() {
                        continue;
                    }
                }
                let paths: Vec<Vec<Point>> = host.paths().map(|p| p.collect()).collect();
                let geometry = geometry_from_paths(geom_type, &paths, tile, self.identity);
                let id = if snap.kind == SourceKind::Vector
                    && let Some(promote) = &snap.promote_id
                {
                    promoted_source_id(promote, &layer.name, &f.properties)
                } else {
                    f.id.as_ref().map(json_feature_id)
                };
                hits.serialize_element(&SourceHit {
                    source,
                    properties: &f.properties,
                    occurrence: (overscaled_z, tile.z, tile.x, tile.y, feature_index),
                    source_layer: (snap.kind == SourceKind::Vector).then_some(layer.name.as_str()),
                    geometry,
                    id,
                })
                .map_err(json_error)?;
            }
        }

        SerializeSeq::end(hits).map_err(json_error)?;
        Ok(String::from_utf8(output).expect("JSON is UTF-8"))
    }

    pub(super) fn cluster_expansion_zoom_value(&self, q: &J) -> Result<String, Error> {
        let (_, cluster) = self.cluster_source(q)?;
        let id = parse_cluster_id(q)?;
        Ok(cluster.expansion_zoom(id)?.to_string())
    }

    pub(super) fn cluster_children_value(&self, q: &J) -> Result<String, Error> {
        let (source, cluster) = self.cluster_source(q)?;
        let id = parse_cluster_id(q)?;
        let features = cluster.children(id)?;
        serialize_cluster_features(source, &features)
    }

    pub(super) fn cluster_leaves_value(&self, q: &J) -> Result<String, Error> {
        let (source, cluster) = self.cluster_source(q)?;
        let id = parse_cluster_id(q)?;
        let limit = parse_optional_usize(q, "limit", Some(10))?;
        let offset = parse_optional_usize(q, "offset", Some(0))?.unwrap_or(0);
        let features = cluster.leaves(id, limit, offset)?;
        serialize_cluster_features(source, &features)
    }
}

#[cfg(test)]
mod tests {
    use crate::{FeatureIndex, Renderer, View, mvt};
    use serde_json::{Value, json};

    fn assert_send<T: Send>() {}

    #[test]
    fn feature_index_stays_send() {
        assert_send::<FeatureIndex>();
    }

    #[test]
    fn source_query_distinguishes_loaded_features_from_displayed_hits() {
        let style = json!({
            "version": 8,
            "sources": {
                "pts": {
                    "type": "geojson",
                    "data": {
                        "type": "FeatureCollection",
                        "features": [
                            {"type": "Feature", "id": 1, "properties": {"kind": "shown", "score": 10}, "geometry": {"type": "Point", "coordinates": [0, 0]}},
                            {"type": "Feature", "id": 2, "properties": {"kind": "hidden", "score": 20}, "geometry": {"type": "Point", "coordinates": [20, 0]}},
                            {"type": "Feature", "id": 3, "properties": {"kind": "shown", "score": 30}, "geometry": {"type": "Point", "coordinates": [40, 0]}}
                        ]
                    }
                }
            },
            "layers": [{
                "id": "dots",
                "type": "circle",
                "source": "pts",
                "layout": {"visibility": "none"},
                "filter": ["==", ["get", "kind"], "shown"]
            }]
        });
        let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
        r.enable_feature_queries();
        assert!(r.needs().is_empty());
        r.render().unwrap();
        let idx = r.take_feature_index().unwrap();

        // Hidden layer produces zero rendered hits, yet all 3 source features are queryable.
        let rendered: Vec<Value> =
            serde_json::from_str(&idx.query_json(r#"{"bounds":[0,0,512,512]}"#).unwrap()).unwrap();
        assert!(rendered.is_empty());

        let all_source: Vec<Value> =
            serde_json::from_str(&idx.query_json(&json!({"op": "source", "source": "pts"}).to_string()).unwrap())
                .unwrap();
        assert_eq!(all_source.len(), 3);
        assert_eq!(all_source[0]["source"], "pts");
        assert!(all_source[0].get("sourceLayer").is_none());
        assert_eq!(all_source[0]["geometry"]["type"], "Point");

        // Property + spatial filter work identically on source queries.
        let filtered: Vec<Value> = serde_json::from_str(
            &idx.query_json(
                &json!({
                    "op": "source",
                    "source": "pts",
                    "filter": ["all", [">=", ["get", "score"], 20], ["within", {"type": "Polygon", "coordinates": [[[10, -10], [30, -10], [30, 10], [10, 10], [10, -10]]]}]]
                })
                .to_string(),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0]["id"], 2.0);
        assert_eq!(filtered[0]["properties"]["kind"], "hidden");

        // Subsequent GeoJSON edits must not mutate the detached index.
        r.update_geojson(
            "pts",
            &[json!({"type": "Feature", "id": 1, "properties": {"kind": "edited", "score": 99}, "geometry": {"type": "Point", "coordinates": [0, 0]}})],
            &[],
        )
        .unwrap();
        r.render().unwrap();
        let next_idx = r.take_feature_index().unwrap();
        let old_again: Vec<Value> =
            serde_json::from_str(&idx.query_json(&json!({"op": "source", "source": "pts"}).to_string()).unwrap())
                .unwrap();
        let new_hits: Vec<Value> =
            serde_json::from_str(&next_idx.query_json(&json!({"op": "source", "source": "pts"}).to_string()).unwrap())
                .unwrap();
        assert_eq!(old_again[0]["properties"]["kind"], "shown");
        assert_eq!(new_hits[0]["properties"]["kind"], "edited");
    }

    #[test]
    fn vector_source_query_respects_source_layer_promote_id_and_deduplicates_wraps() {
        let style = json!({
            "version": 8,
            "sources": {
                "vec": {
                    "type": "vector",
                    "tiles": ["https://example.test/vec/{z}/{x}/{y}.pbf"],
                    "promoteId": {"pois": "slug"}
                },
                "raw": {
                    "type": "vector",
                    "tiles": ["https://example.test/raw/{z}/{x}/{y}.pbf"]
                }
            },
            "layers": [
                {"id": "roads", "type": "line", "source": "vec", "source-layer": "roads"},
                {"id": "pois", "type": "circle", "source": "vec", "source-layer": "pois", "layout": {"visibility": "none"}},
                {"id": "raw-roads", "type": "line", "source": "raw", "source-layer": "roads"}
            ]
        });
        // Wide view covers multiple world wraps of tile 0/0/0.
        let view = View {
            center: [0., 0.],
            zoom: 0.,
            bearing: 0.,
            width: 1200,
            height: 512,
            pixel_ratio: 1.,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        r.enable_feature_queries();
        let needs = r.needs();
        assert_eq!(needs.len(), 2);
        let tile = mvt::encode(&[
            mvt::Layer {
                name: "roads".into(),
                extent: 4096,
                features: vec![mvt::Feature {
                    id: Some(mvt::FeatureId::Mvt((1u64 << 54) + 7)),
                    ty: mvt::GeomType::LineString,
                    properties: Default::default(),
                    geometry: mvt::Geometry::from_paths(vec![vec![[1000, 2048], [3000, 2048]]]),
                }],
            },
            mvt::Layer {
                name: "pois".into(),
                extent: 4096,
                features: vec![mvt::Feature {
                    id: Some(mvt::FeatureId::Mvt(42)),
                    ty: mvt::GeomType::Point,
                    properties: crate::expression::Properties::Object(std::sync::Arc::new(
                        [
                            ("slug".into(), crate::expression::Value::String("station-a".into())),
                            ("rank".into(), crate::expression::Value::Number(5.0)),
                        ]
                        .into_iter()
                        .collect(),
                    )),
                    geometry: mvt::Geometry::Point([2048, 2048]),
                }],
            },
        ]);
        for need in &needs {
            r.provide(&need.url, Some(&tile));
        }
        assert!(r.needs().is_empty());
        r.render().unwrap();
        let idx = r.take_feature_index().unwrap();

        // Missing sourceLayer on a vector source returns empty.
        let no_layer: Vec<Value> =
            serde_json::from_str(&idx.query_json(&json!({"op": "source", "source": "vec"}).to_string()).unwrap())
                .unwrap();
        assert!(no_layer.is_empty());

        // Hidden source layer still returns features with promoted ID and all properties; wraps deduplicated.
        let pois: Vec<Value> = serde_json::from_str(
            &idx.query_json(&json!({"op": "source", "source": "vec", "sourceLayer": "pois"}).to_string()).unwrap(),
        )
        .unwrap();
        assert_eq!(pois.len(), 1);
        assert_eq!(pois[0]["id"], "station-a");
        assert_eq!(pois[0]["sourceLayer"], "pois");
        assert_eq!(pois[0]["properties"]["rank"], 5.0);

        // A layer omitted from a per-layer promoteId map has no promoted ID (matching GL JS).
        let roads: Vec<Value> = serde_json::from_str(
            &idx.query_json(&json!({"op": "source", "source": "vec", "sourceLayer": "roads"}).to_string()).unwrap(),
        )
        .unwrap();
        assert_eq!(roads.len(), 1);
        assert!(roads[0].get("id").is_none());

        // Without promoteId, large 64-bit MVT wire IDs stay exact decimal strings.
        let raw_roads: Vec<Value> = serde_json::from_str(
            &idx.query_json(&json!({"op": "source", "source": "raw", "sourceLayer": "roads"}).to_string()).unwrap(),
        )
        .unwrap();
        assert_eq!(raw_roads.len(), 1);
        assert_eq!(raw_roads[0]["id"], ((1u64 << 54) + 7).to_string());
    }

    #[test]
    fn identity_clusters_keep_boundary_points_without_wrapping() {
        let style = json!({
            "version": 8, "projection": {"type": "identity"},
            "sources": {"pts": {"type": "geojson", "cluster": true, "data": {
                "type": "GeometryCollection", "geometries": [
                    {"type": "Point", "coordinates": [90, 90]},
                    {"type": "Point", "coordinates": [0, 91]},
                    {"type": "MultiPoint", "coordinates": [[-90, -90], [-90, -90], [-90, -91], [-91, -90]]}
                ]
            }}},
            "layers": [{"id": "dots", "type": "circle", "source": "pts"}]
        });
        let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
        r.enable_feature_queries();
        r.render().unwrap();
        let idx = r.take_feature_index().unwrap();
        let hits: Vec<Value> =
            serde_json::from_str(&idx.query_json(r#"{"op":"source","source":"pts"}"#).unwrap()).unwrap();

        // Only the two occupied corners are present. Points outside the square
        // must not affect the cluster even when they fall within its radius.
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0]["geometry"]["coordinates"], json!([90.0, 90.0]));
        assert_eq!(hits[1]["geometry"]["coordinates"], json!([-90.0, -90.0]));
        assert_eq!(hits[1]["properties"]["point_count"], 2.0);
    }

    #[test]
    fn cluster_queries_work_on_detached_feature_index() {
        let style = json!({
            "version": 8,
            "sources": {
                "clusters": {
                    "type": "geojson",
                    "cluster": true,
                    "clusterMaxZoom": 14,
                    "clusterRadius": 50,
                    "clusterProperties": {"sum": ["+", ["get", "weight"]]},
                    "data": {
                        "type": "FeatureCollection",
                        "features": [
                            {"type": "Feature", "id": 101, "properties": {"weight": 2}, "geometry": {"type": "Point", "coordinates": [0.0, 0.0]}},
                            {"type": "Feature", "id": 102, "properties": {"weight": 3}, "geometry": {"type": "Point", "coordinates": [0.01, 0.0]}},
                            {"type": "Feature", "id": 103, "properties": {"weight": 5}, "geometry": {"type": "Point", "coordinates": [1.0, 0.0]}}
                        ]
                    }
                },
                "plain": {
                    "type": "geojson",
                    "data": {"type": "FeatureCollection", "features": []}
                }
            },
            "layers": [{"id": "c", "type": "circle", "source": "clusters", "paint": {"circle-radius": 8}}]
        });
        let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
        r.enable_feature_queries();
        r.render().unwrap();
        let idx = r.take_feature_index().unwrap();

        let src_hits: Vec<Value> =
            serde_json::from_str(&idx.query_json(&json!({"op": "source", "source": "clusters"}).to_string()).unwrap())
                .unwrap();
        assert_eq!(src_hits.len(), 1);
        assert_eq!(src_hits[0]["properties"]["point_count"], 3.0);
        assert_eq!(src_hits[0]["properties"]["sum"], 10.0);
        let cluster_id = src_hits[0]["properties"]["cluster_id"].as_f64().unwrap() as i64;

        let zoom: u8 = serde_json::from_str(
            &idx.query_json(
                &json!({"op": "clusterExpansionZoom", "source": "clusters", "clusterId": cluster_id}).to_string(),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(zoom > 0 && zoom <= 15);

        let children: Vec<Value> = serde_json::from_str(
            &idx.query_json(
                &json!({"op": "clusterChildren", "source": "clusters", "clusterId": cluster_id}).to_string(),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(children.len(), 2);

        let leaves: Vec<Value> = serde_json::from_str(
            &idx.query_json(
                &json!({"op": "clusterLeaves", "source": "clusters", "clusterId": cluster_id, "limit": 2, "offset": 1})
                    .to_string(),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(leaves.len(), 2);

        let all_leaves: Vec<Value> = serde_json::from_str(
            &idx.query_json(&json!({"op": "clusterLeaves", "source": "clusters", "clusterId": cluster_id, "limit": null, "offset": 0}).to_string())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(all_leaves.len(), 3);

        // Non-clustered source and missing source return clear errors.
        assert!(
            idx.query_json(
                &json!({"op": "clusterExpansionZoom", "source": "plain", "clusterId": cluster_id}).to_string()
            )
            .is_err()
        );
        assert!(
            idx.query_json(
                &json!({"op": "clusterExpansionZoom", "source": "missing", "clusterId": cluster_id}).to_string()
            )
            .is_err()
        );
    }
}
