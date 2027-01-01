// The tests need private cache state. See tile-cache-budget.md for the temporary build.
#[cfg(test)]
mod tile_budget_probe {
    use super::*;
    use crate::{Renderer, View};
    use serde_json::json;

    #[test]
    fn evict_an_old_geojson_tile_without_render_buckets() {
        let mut features = Vec::new();
        for center in [-112.5, 112.5] {
            for i in 0..1024 {
                let x = center + (i % 32) as f64 * 0.2 - 3.2;
                let y = 19.0 + (i / 32) as f64 * 0.2;
                features.push(json!({
                    "type":"Feature", "id":features.len(), "properties":{},
                    "geometry":{"type":"Point","coordinates":[x,y]}
                }));
            }
        }
        let style = json!({
            "version":8,
            "sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":features}}},
            "layers":[{"id":"dots","type":"circle","source":"s","paint":{"circle-radius":1}}]
        });
        let view = |x| View::tile(3, x, 3, 512);
        let mut r = Renderer::new(&style.to_string(), view(1)).unwrap();
        let feature_bytes = |s: &Source| -> usize {
            let layers = s.vector_layers().unwrap().borrow();
            layers.values().flat_map(|ls| ls.iter()).map(|layer| crate::vec_bytes(&layer.features)).sum()
        };
        r.set_ticket(1);
        assert!(r.needs().is_empty());
        let first = r.render().unwrap();
        let budget = feature_bytes(&r.sources["s"]);
        assert!(budget > 0);

        r.set_view(view(6));
        r.set_ticket(2);
        assert!(r.needs().is_empty());
        r.render().unwrap();
        let s = &r.sources["s"];
        let mut candidates = Vec::new();
        s.evictable_entries(2, 0, &mut candidates);
        assert_eq!(candidates.len(), 1);
        println!("GeoJSON before: features={}, counted={}, budget={budget}", feature_bytes(s), s.cached_bytes());
        r.evict_over_budget(2, budget);
        let s = &r.sources["s"];
        println!("GeoJSON after: features={}, counted={}", feature_bytes(s), s.cached_bytes());
        {
            let layers = s.vector_layers().unwrap().borrow();
            assert!(layers.keys().any(|(id, _, _)| id.x == 6));
            assert!(!layers.keys().any(|(id, _, _)| id.x == 1), "the previous tile is still cached");
        }
        assert!(s.cached_bytes() >= budget);
        r.set_view(view(1));
        r.set_ticket(3);
        assert!(r.needs().is_empty());
        assert!(r.render().unwrap() == first, "revisiting the evicted tile changed its pixels");
    }

    #[test]
    fn count_an_overzoom_layer_when_materialized() {
        let style = json!({
            "version":8, "sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"],"maxzoom":1}},
            "layers":[{"id":"d","type":"circle","source":"s","source-layer":"dots"}]
        });
        let mut r = Renderer::new(&style.to_string(), View::tile(2, 1, 1, 512)).unwrap();
        let parent = TileId { z: 1, x: 0, y: 0 };
        let child = TileId { z: 2, x: 1, y: 1 };
        let features = (0..1024)
            .map(|i| mvt::Feature {
                id: None,
                ty: mvt::GeomType::Point,
                properties: Default::default(),
                geometry: mvt::Geometry::from_paths(vec![vec![[3000 + i % 32, 3000 + i / 32]]]),
            })
            .collect();
        let layer = mvt::Layer { name: "dots".into(), extent: 4096, features };
        let tile = TileData::Vector(Arc::new(vec![layer].into()));
        r.sources.get_mut("s").unwrap().tiled_mut().unwrap().tiles.insert(parent, Some(tile));
        let s = &r.sources["s"];
        let parent_bytes = s.cached_bytes();
        let slice = r.tile_layers(s).into_iter().find(|(t, _, _)| t.canonical == child).unwrap().1.unwrap();
        let lazy = s.cached_bytes();
        let dots = slice.named("dots").unwrap();
        assert_eq!(dots.features.len(), 1024);
        let extra = crate::vec_bytes(&dots.features);
        drop(slice);
        let after = s.cached_bytes();
        println!("MVT parent={parent_bytes}, lazy={lazy}, child={extra}, counted={after}");
        assert!(lazy < parent_bytes + extra, "an unread slice already counts a full layer");
        assert!(after >= lazy + extra, "the child layer is missing from the total");
        let s = r.sources.get_mut("s").unwrap();
        let freed = s.evict_entry(EvictEntry::Slice(parent, child));
        assert!(freed >= extra);
        assert_eq!(after - freed, s.cached_bytes());
        assert!(s.cached_bytes() >= parent_bytes);
    }

    #[test]
    fn overlapping_views_release_tiles_without_changing_an_older_query() {
        let view = |x| View::tile(4, x, 7, 512);
        let point = |id, coords: [f64; 2]| json!({"type":"Feature","id":id,"properties":{},"geometry":{"type":"Point","coordinates":coords}});
        let mut features = Vec::new();
        for x in 2..14 {
            let [lng, lat] = view(x).center;
            for i in 0..1024 {
                features.push(point(features.len(), [lng + (i % 32) as f64 * 0.2, lat + (i / 32) as f64 * 0.2]));
            }
        }
        let mut style = json!({
            "version":8,
            "sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":features}}},
            "layers":[{"id":"dots","type":"circle","source":"s","paint":{"circle-radius":1}}]
        });
        let mut r = Renderer::new(&style.to_string(), view(2)).unwrap();
        r.enable_feature_queries();
        let draw = |r: &mut Renderer, x, ticket, oldest| {
            r.set_view(view(x));
            r.set_ticket(ticket);
            assert!(r.needs().is_empty());
            r.render_retaining(oldest).unwrap()
        };
        let count = |r: &Renderer| r.sources["s"].vector_layers().unwrap().borrow().len();
        let bytes = |r: &Renderer| r.sources["s"].cached_bytes();
        // A delayed request keeps the oldest ticket open throughout the pan.
        for x in 2..14 {
            draw(&mut r, x, u64::from(x), 1);
        }
        assert_eq!(count(&r), 12);
        let protected = bytes(&r);
        r.evict_over_budget(1, 0);
        assert_eq!(bytes(&r), protected);

        draw(&mut r, 13, 14, 14);
        assert_eq!(count(&r), MAX_CACHED_TILES);
        let capped = bytes(&r);
        let index = r.take_feature_index().unwrap();
        let center = r#"{"bounds":[256,256,256,256]}"#;
        let original = index.query_json(center).unwrap();
        assert_ne!(original, "[]");
        r.evict_over_budget(14, 0);
        assert_eq!(count(&r), 1);
        println!("GeoJSON overlapping={protected}, per-source limit={capped}, active tile={}", bytes(&r));
        assert!(0 < bytes(&r) && bytes(&r) < capped && capped < protected);

        // Edit the last tile, evict it and return while holding its original query index.
        let [lng, lat] = view(13).center;
        let moved = point(11 * 1024, [lng - 2., lat]);
        r.update_geojson("s", std::slice::from_ref(&moved), &[]).unwrap();
        draw(&mut r, 2, 15, 15);
        r.evict_over_budget(15, 0);
        assert_eq!(count(&r), 1);
        assert!(r.sources["s"].vector_layers().unwrap().borrow().keys().all(|(id, _, _)| id.x == 2));
        let pixels = draw(&mut r, 13, 16, 16);
        let after = r.take_feature_index().unwrap();
        style["sources"]["s"]["data"]["features"][11 * 1024] = moved;
        let mut fresh = Renderer::new(&style.to_string(), view(13)).unwrap();
        fresh.enable_feature_queries();
        assert!(pixels == fresh.render().unwrap());
        let whole = r#"{"bounds":[0,0,512,512]}"#;
        assert_eq!(after.query_json(whole).unwrap(), fresh.take_feature_index().unwrap().query_json(whole).unwrap());
        assert_eq!(after.query_json(center).unwrap(), "[]");
        assert_eq!(index.query_json(center).unwrap(), original);
    }

    #[test]
    fn evict_both_point_buffers_but_keep_the_sibling_and_parent() {
        let style = json!({
            "version":8, "sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"],"maxzoom":1}},
            "layers":[{"id":"d","type":"circle","source":"s","source-layer":"dots"}]
        });
        let view = |x| View::tile(2, x, 1, 512);
        let mut r = Renderer::new(&style.to_string(), view(1)).unwrap();
        let parent = TileId { z: 1, x: 0, y: 0 };
        let child = TileId { z: 2, x: 1, y: 1 };
        let sibling = TileId { x: 0, ..child };
        let make = |name: &str| mvt::Layer {
            name: name.into(),
            extent: 4096,
            features: [1800, 2400, 3400]
                .into_iter()
                .map(|x| mvt::Feature {
                    id: None,
                    ty: mvt::GeomType::Point,
                    properties: Default::default(),
                    geometry: mvt::Geometry::from_paths(vec![vec![[x, 3000]]]),
                })
                .collect(),
        };
        let tile = TileData::Vector(Arc::new(vec![make("dots"), make("unread")].into()));
        let src = r.sources.get_mut("s").unwrap();
        src.tiled_mut().unwrap().tiles.insert(parent, Some(tile));
        let parent_bytes = src.cached_bytes();
        let mut sizes = Vec::new();
        for (id, tiled) in [(child, true), (child, false), (sibling, true)] {
            r.set_view(View { tiled, ..view(id.x) });
            let src = &r.sources["s"];
            let before = src.cached_bytes();
            let slice = r.tile_layers(src).into_iter().find(|(t, _, _)| t.canonical == id).unwrap().1.unwrap();
            let lazy = src.cached_bytes();
            let dots = slice.named("dots").unwrap();
            assert!(!dots.features.is_empty());
            assert!(src.cached_bytes() >= lazy + crate::vec_bytes(&dots.features));
            let VectorLayers::Overzoom(ref over) = slice else { panic!("expected a child") };
            assert!(over.layers[1].1.get().is_none());
            sizes.push(src.cached_bytes() - before);
        }
        let src = r.sources.get_mut("s").unwrap();
        assert_eq!(src.cached_bytes(), parent_bytes + sizes.iter().sum::<usize>());
        let freed = src.evict_entry(EvictEntry::Slice(parent, child));
        assert_eq!(freed, sizes[0] + sizes[1]);
        assert_eq!(src.cached_bytes(), parent_bytes + sizes[2]);
        assert_eq!(src.evict_entry(EvictEntry::Slice(parent, child)), 0);
        assert_eq!(src.evict_entry(EvictEntry::Slice(parent, sibling)), sizes[2]);
        assert_eq!(src.cached_bytes(), parent_bytes);
        assert_eq!(src.evict_entry(EvictEntry::Data(parent)), parent_bytes);
        assert_eq!(src.cached_bytes(), 0);
    }
}
