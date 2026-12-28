use super::*;
use crate::projection::test_crs;

#[test]
fn overzoom_slices_are_shared_but_sources_and_children_are_distinct() {
    let style = r#"{"version":8,"sources":{"a":{"type":"vector","tiles":["/a/{z}/{x}/{y}"],"maxzoom":1},"b":{"type":"vector","tiles":["/b/{z}/{x}/{y}"],"maxzoom":1}},"layers":[]}"#;
    let view = View { width: 1024, tiled: false, ..View::tile(2, 1, 1, 512) };
    let mut renderer = Renderer::new(style, view).unwrap();
    let parent = TileId { z: 1, x: 0, y: 0 };
    let child = TileId { z: 2, x: 1, y: 1 };
    for (id, x) in [("a", 3072), ("b", 2560)] {
        let layer = mvt::Layer {
            name: "points".into(),
            extent: 4096,
            features: vec![mvt::Feature {
                id: None,
                ty: mvt::GeomType::Point,
                properties: Default::default(),
                geometry: mvt::Geometry::from_paths(vec![vec![[x, 3072]]]),
            }],
        };
        renderer.sources.get_mut(id).unwrap().tiles.insert(parent, Some(TileData::Vector(Rc::new(vec![layer]))));
    }
    let layers = |id: &str, tile: TileId| {
        renderer
            .tile_layers(&renderer.sources[id])
            .into_iter()
            .find(|(t, _, _)| t.canonical == tile)
            .unwrap()
            .1
            .unwrap()
    };
    let a = layers("a", child);
    assert!(a.shares_storage(&layers("a", child)));
    assert_eq!(a.iter().next().unwrap().features[0].geometry.to_vec(), vec![vec![[4096, 4096]]]);
    let b = layers("b", child);
    assert!(!a.shares_storage(&b));
    assert_eq!(b.iter().next().unwrap().features[0].geometry.to_vec(), vec![vec![[2048, 4096]]]);

    // A sibling uses the same parent but needs its own clipping and coordinates.
    let sibling = layers("a", TileId { z: 2, x: 0, y: 1 });
    assert!(!a.shares_storage(&sibling));
    assert!(sibling.iter().next().unwrap().features.is_empty());

    // Once zoom is clamped to the source zoom, use the original decoded tile.
    renderer.set_max_zoom(1.0);
    let unsliced = renderer
        .tile_layers(&renderer.sources["a"])
        .into_iter()
        .find(|(t, _, _)| t.canonical == parent)
        .unwrap()
        .1
        .unwrap();
    assert_eq!(unsliced.iter().next().unwrap().features[0].geometry.to_vec(), vec![vec![[3072, 3072]]]);
}

#[test]
fn cached_tiles_reserve_one_output_across_requests() {
    let style = r#"{"version":8,"sources":{"s":{"type":"vector","tiles":["/s/{z}/{x}/{y}"],"maxzoom":2}},"layers":[
            {"type":"background","id":"base","paint":{"background-color":"red"}},
            {"type":"background","id":"top","minzoom":1,"paint":{"background-color":"blue"}},
            {"type":"line","id":"l","source":"s","source-layer":"lines"}
        ]}"#;
    let tile = |x| View { pixel_ratio: 2.0, ..View::tile(4, x, 5, 128) };
    let mut r = Renderer::new(style, tile(0)).unwrap();
    let supply = |r: &mut Renderer| {
        let needs = r.needs();
        assert!(!needs.is_empty());
        for need in needs {
            r.provide(&need.url, Some(&[]));
        }
        assert!(r.needs().is_empty());
    };
    supply(&mut r);
    assert!(r.output_space.is_none());
    drop(r.render().unwrap());
    assert!(r.output_space.is_none());

    r.set_view(tile(1));
    assert!(r.output_space.as_ref().unwrap().get().is_none());
    assert!(r.needs().is_empty());
    let space = r.output_space.as_ref().unwrap().get().unwrap();
    assert_eq!(space.pixels.capacity(), 256 * 256);
    assert_eq!(space.depth.capacity(), 256 * 256);
    let ptr = space.pixels.as_ptr().cast::<u8>();
    // Another request moves the camera before the first tile draws.
    r.set_view(tile(2));
    assert!(r.needs().is_empty());
    let pixels = r.render().unwrap();
    assert_eq!(pixels.as_ptr(), ptr);
    assert_eq!(pixels.len(), 256 * 256 * 4);
    assert!(pixels.as_chunks::<4>().0.iter().all(|p| *p == [0, 0, 255, 255]));
    assert!(r.output_space.is_none());

    r.set_view(tile(3));
    assert!(r.needs().is_empty());
    r.set_view(View { tiled: false, ..tile(3) });
    assert!(r.output_space.is_none());
    r.set_view(tile(4));
    assert!(r.output_space.is_none());
    r.set_view(tile(5));
    let needs = r.needs();
    assert!(!needs.is_empty());
    assert!(r.output_space.as_ref().unwrap().get().is_none());
    supply(&mut r);
    r.set_view(View { pixel_ratio: 1.0, ..tile(5) });
    assert!(r.output_space.is_none());
    assert_eq!(r.render().unwrap().len(), 128 * 128 * 4);
}

#[test]
fn trimmed_frames_use_the_space_reserved_before_tile_decode() {
    let style = r##"{"version":8,"sources":{"s":{"type":"vector","tiles":["/s/{z}/{x}/{y}"],"maxzoom":0}},
            "layers":[{"type":"background","id":"b","paint":{"background-color":"#395cab"}},
            {"type":"line","id":"l","source":"s","source-layer":"lines"}]}"##;
    let view = View { pixel_ratio: 1.5, margin: 8, ..View::tile(0, 0, 0, 128) };
    let mut r = Renderer::new(style, view).unwrap();
    let supply = |r: &mut Renderer| {
        let needs = r.needs();
        assert!(!needs.is_empty());
        for need in needs {
            r.provide(&need.url, Some(&[]));
        }
    };
    supply(&mut r);
    assert!(r.output_space.is_none());
    let reference = r.render().unwrap();
    assert_eq!(&reference[..4], &[57, 92, 171, 255]);

    r.set_keep_buckets(false);
    for _ in 0..8 {
        r.trim_tiles(false);
        assert!(r.output_space.as_ref().unwrap().get().is_none());
        supply(&mut r);
        let space = &r.output_space.as_ref().unwrap().get().unwrap().pixels;
        assert!(space.is_empty());
        assert_eq!(space.capacity(), reference.len() / 4);
        let ptr = space.as_ptr().cast::<u8>();
        let pixels = r.render().unwrap();
        assert_eq!(pixels.as_ptr(), ptr);
        assert!(pixels == reference);
        assert!(r.output_space.is_none());
    }

    // The view can change after a response and before drawing.
    r.trim_tiles(false);
    supply(&mut r);
    r.set_view(View { pixel_ratio: 1.0, ..view });
    assert!(r.output_space.is_none());
    let resized = r.render().unwrap();
    assert_eq!(resized.len(), 128 * 128 * 4);
    assert!(resized.as_chunks::<4>().0.iter().all(|p| p == &reference[..4]));
    assert!(r.output_space.is_none());

    r.trim_tiles(false);
    r.set_export_source(Some("s")).unwrap();
    assert!(!r.needs().is_empty());
    assert!(r.output_space.is_none());
}

#[test]
fn only_a_lone_renderer_reserves_its_output() {
    let tile = || {
        let mut r = Renderer::new(r#"{"version":8,"sources":{},"layers":[]}"#, View::tile(0, 0, 0, 64)).unwrap();
        r.set_keep_buckets(false);
        r
    };
    let reserved = |r: &Renderer| r.output_space.as_ref().is_some_and(|v| v.get().is_some());
    let mut first = tile();
    assert!(first.needs().is_empty());
    assert!(reserved(&first));
    // A renderer that starts later neither reserves nor takes the first one's.
    let mut second = tile();
    let third = tile();
    assert!(second.needs().is_empty());
    assert!(reserved(&first) && !reserved(&second));
    let ptr = first.output_space.as_ref().unwrap().get().unwrap().pixels.as_ptr();
    let reference = first.render().unwrap();
    assert_eq!(reference.as_ptr(), ptr.cast::<u8>());
    drop(first);
    // Two are still loading, so the finished one hands nothing over.
    assert!(second.needs().is_empty());
    assert!(!reserved(&second));
    drop(third);
    assert!(second.needs().is_empty());
    assert!(reserved(&second));
    assert_eq!(second.render().unwrap(), reference);
}

#[test]
fn trimmed_projected_view_reserves_the_output_without_its_margin() {
    let mut r = Renderer::new(r#"{"version":8,"sources":{},"layers":[]}"#, View::tile(0, 0, 0, 64)).unwrap();
    r.set_keep_buckets(false);
    r.set_projected_view(&reproject::ProjectedView {
        projjson: test_crs::projected("Popular Visualisation Pseudo Mercator", test_crs::WGS84, &[]),
        bbox: [-1e7, -1e7, 1e7, 1e7],
        bearing: 0.0,
        width: 96,
        height: 64,
        pixel_ratio: 2.0,
        margin: 16,
        tiled: false,
    })
    .unwrap();
    let reference = r.render().unwrap();
    r.trim_tiles(false);
    assert!(r.needs().is_empty());
    let pixels = &r.output_space.as_ref().unwrap().get().unwrap().pixels;
    assert_eq!(pixels.capacity(), 192 * 128);
    let ptr = pixels.as_ptr();
    let result = r.render().unwrap();
    assert_eq!(result.as_ptr(), ptr.cast::<u8>());
    assert_eq!(result, reference);
}

#[test]
fn reserved_depth_is_only_used_when_the_current_frame_needs_it() {
    let style = r#"{"version":8,"sources":{},"layers":[
            {"type":"background","id":"b","paint":{"background-color":"red"}},
            {"type":"background","id":"top","minzoom":1,"paint":{"background-color":"blue"}}
        ]}"#;
    let view = View { zoom: 1.0, ..View::tile(0, 0, 0, 64) };
    let mut r = Renderer::new(style, view).unwrap();
    r.set_keep_buckets(false);
    let blue = r.render().unwrap();
    assert_eq!(&blue[..4], &[0, 0, 255, 255]);
    for zoom in [1.0, 0.0] {
        r.trim_tiles(false);
        r.set_view(View { zoom, ..view });
        assert!(r.needs().is_empty());
        let buffers = r.output_space.as_ref().unwrap().get().unwrap();
        assert!(buffers.depth.is_empty());
        assert_eq!(buffers.depth.capacity(), 64 * 64);
        let pixels = r.render().unwrap();
        if zoom == 1.0 {
            assert!(pixels == blue);
        } else {
            assert!(pixels.as_chunks::<4>().0.iter().all(|p| *p == [255, 0, 0, 255]));
        }
    }
    assert!(!r.last_frame_used_depth);
}

#[test]
fn output_reservation_is_bounded_and_released_on_cancellation() {
    let view = View::tile(0, 0, 0, 256);
    let mut r = Renderer::new(r#"{"version":8,"sources":{},"layers":[]}"#, view).unwrap();
    r.trim_tiles(false);
    assert!(r.needs().is_empty());
    assert!(r.output_space.is_none());
    r.set_keep_buckets(false);
    r.trim_tiles(true);
    assert!(r.needs().is_empty());
    let reserved = r.output_space.as_ref().unwrap().get().unwrap();
    assert_eq!(reserved.pixels.capacity(), 256 * 256);
    assert_eq!(reserved.depth.capacity(), 0);
    let ptr = reserved.pixels.as_ptr();
    assert!(r.needs().is_empty());
    let pixels = r.render().unwrap();
    assert_eq!(pixels.as_ptr(), ptr.cast::<u8>());
    r.trim_tiles(true);
    assert!(r.needs().is_empty());
    r.trim_tiles(false);
    assert!(r.output_space.as_ref().unwrap().get().is_none());
    r.set_view(View { width: 2049, height: 2048, ..view });
    assert!(r.output_space.is_none());
    r.trim_tiles(false);
    assert!(r.needs().is_empty());
    assert_eq!(r.output_space.as_ref().unwrap().get().unwrap().pixels.capacity(), 0);
    r.set_keep_buckets(true);
    assert!(r.output_space.is_none());
}

#[test]
fn overzoom_evicts_children_without_refetching_their_parent() {
    let style = r#"{"version":8,"sources":{"s":{"type":"vector","tiles":["/s/{z}/{x}/{y}"],"maxzoom":0}},"layers":[{"type":"line","id":"l","source":"s","source-layer":"lines","paint":{"line-width":32}}]}"#;
    let bytes = mvt::encode(&[mvt::Layer {
        name: "lines".into(),
        extent: 4096,
        features: vec![mvt::Feature {
            id: None,
            ty: mvt::GeomType::LineString,
            properties: Default::default(),
            geometry: mvt::Geometry::from_paths(vec![vec![[128, 512], [896, 512]]]),
        }],
    }]);
    let view = |i: u32| View { pixel_ratio: 0.125, ..View::tile(2, i % 4, i / 4, 512) };
    let mut renderer = Renderer::new(style, view(0)).unwrap();
    for need in renderer.needs() {
        renderer.provide(&need.url, Some(&bytes));
    }
    renderer.set_ticket(1);
    let first = renderer.render().unwrap();
    assert!(first.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
    for i in 1..16 {
        renderer.set_view(view(i));
        renderer.set_ticket(u64::from(i) + 1);
        renderer.render_retaining(1).unwrap();
    }
    // Keep slices needed by overlapping renders until the oldest ticket advances.
    let src = &renderer.sources["s"];
    assert!(src.slice_last_used.borrow().len() > MAX_CACHED_TILES);
    renderer.render().unwrap();
    let src = &renderer.sources["s"];
    assert_eq!(src.tiles.len(), 1);
    assert!(src.vector_layers.borrow().len() <= MAX_CACHED_TILES);
    assert!(src.buckets.borrow().len() <= MAX_CACHED_TILES);
    assert!(!src.slice_last_used.borrow().keys().any(|(_, tile)| *tile == TileId { z: 2, x: 0, y: 0 }));
    renderer.set_view(view(0));
    assert!(renderer.needs().is_empty());
    assert_eq!(renderer.render().unwrap(), first);

    // A single new slice must also evict the oldest unpinned child.
    let src = &renderer.sources["s"];
    assert_eq!(src.slice_last_used.borrow().len(), MAX_CACHED_TILES);
    assert!(src.vector_layers.borrow().len() <= MAX_CACHED_TILES);
    assert!(src.buckets.borrow().len() <= MAX_CACHED_TILES);

    renderer.trim_tiles(true);
    let src = &renderer.sources["s"];
    assert_eq!(src.tiles.len(), 1);
    assert!(src.vector_layers.borrow().is_empty());
    assert!(src.buckets.borrow().is_empty());
    assert!(src.slice_last_used.borrow().is_empty());
    assert_eq!(renderer.render().unwrap(), first);
    renderer.trim_tiles(false);
    assert!(renderer.sources["s"].tiles.is_empty());
    assert!(!renderer.needs().is_empty());
}

#[test]
fn opaque_depth_budget_preserves_painter_order() {
    use serde_json::json;
    // A clear at layer zero takes no depth. The hidden second layer can
    // disable the entire opaque pass for the reference renderer.
    for count in [1, 254, 255, 256, 300] {
        let mut layers = vec![
            json!({"id":"base","type":"background","paint":{"background-color":"white"}}),
            json!({"id":"stop","type":"fill","source":"g","layout":{"visibility":"none"}}),
        ];
        for i in 0..count {
            // Lower layers still show on the left when the depth budget runs out.
            let x = if i == 0 {
                -14
            } else if i == 1 {
                -7
            } else {
                6
            };
            let color = if i == 0 {
                "red"
            } else if i == 1 {
                "blue"
            } else {
                "green"
            };
            layers.push(json!({
                "id":format!("solid{i}"),"type":"fill","source":"g",
                "paint":{"fill-color":color,"fill-translate":[x,0]}
            }));
            if i % 3 == 0 {
                layers.push(json!({
                    "id":format!("wash{i}"),"type":"fill","source":"g",
                    "paint":{"fill-color":"purple","fill-opacity":0.1}
                }));
            }
        }
        let mut style = json!({
            "version":8, "layers":layers,
            "sources":{"g":{"type":"geojson","data":{"type":"Polygon",
                "coordinates":[[[-60,-55],[65,-35],[60,55],[-60,55],[-60,-55]]]}}}
        });
        let mut render = |blend| {
            style["layers"][1]["paint"] = json!({"fill-layer-blend":blend});
            let mut renderer = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 64)).unwrap();
            assert_eq!(renderer.layer_blend(&renderer.style.layers[1]).in_shader(), blend == "multiply");
            renderer.render().unwrap()
        };
        let pixels = render("normal");
        assert!(pixels.as_chunks::<4>().0.contains(&[255, 0, 0, 255]));
        let reference = render("multiply");
        assert!(pixels == reference, "opaque layers: {count}");
    }
}
