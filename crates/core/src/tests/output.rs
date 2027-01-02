//! Output buffers and image encoding.

use super::*;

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
    assert!(r.output_space.cell().is_none());
    drop(r.render().unwrap());
    assert!(r.output_space.cell().is_none());

    r.set_view(tile(1));
    assert!(r.output_space.cell().unwrap().get().is_none());
    assert!(r.needs().is_empty());
    let space = r.output_space.cell().unwrap().get().unwrap();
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
    assert!(r.output_space.cell().is_none());

    r.set_view(tile(3));
    assert!(r.needs().is_empty());
    // The last picture left room for one of its size, whatever the camera is.
    let reserved = |r: &Renderer| r.output_space.cell().and_then(|v| v.get()).map(|v| v.pixels.capacity());
    r.set_view(View { tiled: false, ..tile(3) });
    assert_eq!(reserved(&r), Some(256 * 256));
    r.set_view(View { tiled: false, width: 64, ..tile(3) });
    assert_eq!(reserved(&r), None);
    r.set_view(tile(4));
    assert_eq!(reserved(&r), Some(256 * 256));
    r.set_view(tile(5));
    // A cache miss needs a new source tile. Protect the color block even
    // before the host allocates the input bytes for that response.
    let needs = r.needs();
    assert!(!needs.is_empty());
    let space = r.output_space.cell().unwrap().get().unwrap();
    assert_eq!(space.pixels.capacity(), 256 * 256);
    let ptr = space.pixels.as_ptr().cast::<u8>();
    supply(&mut r);
    let pixels = r.render().unwrap();
    assert_eq!(pixels.as_ptr(), ptr);
    drop(pixels);

    r.set_view(tile(6));
    assert!(r.needs().is_empty());
    assert!(r.output_space.cell().unwrap().get().is_some());
    r.set_view(View { pixel_ratio: 1.0, ..tile(6) });
    assert!(r.output_space.cell().is_none());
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
    assert!(r.output_space.cell().is_none());
    let reference = r.render().unwrap();
    assert_eq!(&reference[..4], &[57, 92, 171, 255]);

    r.set_keep_buckets(false);
    for _ in 0..8 {
        r.trim_tiles(false);
        assert!(r.output_space.cell().unwrap().get().is_none());
        supply(&mut r);
        let space = &r.output_space.cell().unwrap().get().unwrap().pixels;
        assert!(space.is_empty());
        assert_eq!(space.capacity(), reference.len() / 4);
        let ptr = space.as_ptr().cast::<u8>();
        let pixels = r.render().unwrap();
        assert_eq!(pixels.as_ptr(), ptr);
        assert!(pixels == reference);
        assert!(r.output_space.cell().is_none());
    }

    // The view can change after a response and before drawing.
    r.trim_tiles(false);
    supply(&mut r);
    r.set_view(View { pixel_ratio: 1.0, ..view });
    assert!(r.output_space.cell().is_none());
    let resized = r.render().unwrap();
    assert_eq!(resized.len(), 128 * 128 * 4);
    assert!(resized.as_chunks::<4>().0.iter().all(|p| p == &reference[..4]));
    assert!(r.output_space.cell().is_none());

    r.trim_tiles(false);
    r.set_export_source(Some("s")).unwrap();
    assert!(!r.needs().is_empty());
    assert!(r.output_space.cell().is_none());
}

#[test]
fn only_a_lone_renderer_reserves_its_output() {
    let tile = || {
        let mut r = Renderer::new(r#"{"version":8,"sources":{},"layers":[]}"#, View::tile(0, 0, 0, 64)).unwrap();
        r.set_keep_buckets(false);
        r
    };
    let reserved = |r: &Renderer| r.output_space.cell().is_some_and(|v| v.get().is_some());
    let mut first = tile();
    assert!(first.needs().is_empty());
    assert!(reserved(&first));
    // A renderer that starts later neither reserves nor takes the first one's.
    let mut second = tile();
    let third = tile();
    assert!(second.needs().is_empty());
    assert!(reserved(&first) && !reserved(&second));
    let ptr = first.output_space.cell().unwrap().get().unwrap().pixels.as_ptr();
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
    let pixels = &r.output_space.cell().unwrap().get().unwrap().pixels;
    assert_eq!(pixels.capacity(), 192 * 128);
    let ptr = pixels.as_ptr();
    let result = r.render().unwrap();
    assert_eq!(result.as_ptr(), ptr.cast::<u8>());
    assert_eq!(result, reference);
}

#[test]
fn a_projected_view_claims_the_last_output_before_its_warp() {
    // Over the limit for an output that no picture has made room for.
    let (width, height) = (2100, 2000);
    let view = |x: f64| reproject::ProjectedView {
        projjson: test_crs::projected("Popular Visualisation Pseudo Mercator", test_crs::WGS84, &[]),
        bbox: [x - 1e7, -1e7, x + 1e7, 1e7],
        bearing: 0.0,
        width,
        height,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let style = r#"{"version":8,"sources":{},"layers":[]}"#;
    let mut r = Renderer::new(style, View { width, height, ..View::tile(0, 0, 0, 64) }).unwrap();
    let claimed = |r: &Renderer| {
        let space = r.output_space.cell().and_then(|v| v.get())?;
        (space.pixels.capacity() > 0).then(|| space.pixels.as_ptr().cast::<u8>())
    };
    r.set_projected_view(&view(0.)).unwrap();
    assert!(claimed(&r).is_none());
    drop(r.render().unwrap());
    for x in [1e5, 2e5] {
        r.set_projected_view(&view(x)).unwrap();
        let ptr = claimed(&r).unwrap();
        assert!(r.needs().is_empty());
        let pixels = r.render().unwrap();
        assert_eq!(pixels.as_ptr(), ptr);
        assert!(claimed(&r).is_none());
    }
    // A picture of another size gives it back.
    r.set_projected_view(&view(3e5)).unwrap();
    r.set_projected_view(&reproject::ProjectedView { width: 64, ..view(3e5) }).unwrap();
    assert!(claimed(&r).is_none());
    assert_eq!(r.render().unwrap().len(), 64 * height as usize * 4);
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
        let buffers = r.output_space.cell().unwrap().get().unwrap();
        assert!(buffers.depth.is_empty());
        assert_eq!(buffers.depth.capacity(), 64 * 64);
        let pixels = r.render().unwrap();
        if zoom == 1.0 {
            assert!(pixels == blue);
        } else {
            assert!(pixels.as_chunks::<4>().0.iter().all(|p| *p == [255, 0, 0, 255]));
        }
    }
    assert!(!r.output_space.last_frame_used_depth());
}

#[test]
fn output_reservation_is_bounded_and_released_on_cancellation() {
    let view = View::tile(0, 0, 0, 256);
    let mut r = Renderer::new(r#"{"version":8,"sources":{},"layers":[]}"#, view).unwrap();
    r.trim_tiles(false);
    assert!(r.needs().is_empty());
    assert!(r.output_space.cell().is_none());
    r.set_keep_buckets(false);
    r.trim_tiles(true);
    assert!(r.needs().is_empty());
    let reserved = r.output_space.cell().unwrap().get().unwrap();
    assert_eq!(reserved.pixels.capacity(), 256 * 256);
    assert_eq!(reserved.depth.capacity(), 0);
    let ptr = reserved.pixels.as_ptr();
    assert!(r.needs().is_empty());
    let pixels = r.render().unwrap();
    assert_eq!(pixels.as_ptr(), ptr.cast::<u8>());
    r.trim_tiles(true);
    assert!(r.needs().is_empty());
    r.trim_tiles(false);
    assert!(r.output_space.cell().unwrap().get().is_none());
    r.set_view(View { width: 2049, height: 2048, ..view });
    assert!(r.output_space.cell().is_none());
    r.trim_tiles(false);
    assert!(r.needs().is_empty());
    assert_eq!(r.output_space.cell().unwrap().get().unwrap().pixels.capacity(), 0);
    r.set_keep_buckets(true);
    assert!(r.output_space.cell().is_none());
}

#[test]
fn heatmap_margin_preserves_fractional_pixel_dimensions() {
    let style = r#"{"version":8,"sources":{"s":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
        "layers":[{"id":"heat","type":"heatmap","source":"s"}]}"#;
    // 62 * 1.75 rounds up to 109. Adding the margin in CSS pixels first
    // makes the padded width 118.49999999999999 instead of 118.5.
    for (width, height, ratio, margin, w, h) in
        [(62, 64, 1.75, 3, 109, 112), (64, 62, 1.75, 3, 112, 109), (35, 64, 0.7, 1, 25, 45)]
    {
        let view =
            View { center: [0., 0.], zoom: 3., width, height, pixel_ratio: ratio, margin, bearing: 0., tiled: false };
        let mut renderer = Renderer::new(style, view).unwrap();
        let rgba = renderer.render().unwrap();
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        encode_png(&rgba, w, h).unwrap();
    }
}

#[test]
fn png_roundtrip_preserves_rgba_dimensions_and_margin_crop() {
    let style = r##"{"version":8,"sources":{"p":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},"layers":[{"id":"bg","type":"background","paint":{"background-color":"rgba(32,64,128,0.5)"}},{"id":"point","type":"circle","source":"p","paint":{"circle-radius":10,"circle-color":"rgba(255,0,0,0.5)"}}]}"##;
    for pixel_ratio in [1.0, 1.5, 2.0] {
        for margin in [0, 8] {
            let view = View {
                center: [0.0, 0.0],
                zoom: 1.0,
                bearing: 0.0,
                width: 63,
                height: 47,
                pixel_ratio,
                margin,
                tiled: false,
            };
            let mut renderer = Renderer::new(style, view).unwrap();
            let rgba = renderer.render().unwrap();
            let (width, height) =
                ((view.width as f64 * pixel_ratio).round() as u32, (view.height as f64 * pixel_ratio).round() as u32);
            let png = encode_png(&rgba, width, height).unwrap();
            let mut reader = png::Decoder::new(std::io::Cursor::new(png)).read_info().unwrap();
            let mut decoded = vec![0; reader.output_buffer_size().unwrap()];
            let info = reader.next_frame(&mut decoded).unwrap();
            assert_eq!((info.width, info.height), (width, height));
            assert_eq!(info.color_type, png::ColorType::Rgba);
            assert_eq!(&decoded[..info.buffer_size()], &rgba);
        }
    }
}

#[test]
fn png_rejects_mismatched_dimensions() {
    std::assert_matches!(encode_png(&[0; 16], 3, 1), Err(Error::ImageEncoding(_)));
}

#[test]
fn webp_roundtrip_is_lossless() {
    let rgba: Vec<u8> = (0..5 * 3 * 4).map(|i| (i * 37 % 256) as u8).collect();
    let webp = encode_webp(&rgba, 5, 3).unwrap();
    let mut decoder = image_webp::WebPDecoder::new(std::io::Cursor::new(webp)).unwrap();
    assert_eq!(decoder.dimensions(), (5, 3));
    let mut decoded = vec![0; decoder.output_buffer_size().unwrap()];
    decoder.read_image(&mut decoded).unwrap();
    assert_eq!(decoded, rgba);
    std::assert_matches!(encode_webp(&rgba, 4, 3), Err(Error::ImageEncoding(_)));
}

#[test]
fn map_codecs_preserve_elevation_bytes_and_alpha() {
    for alpha in [0, 83, 255] {
        let rgba = [[128, 7, 255, alpha], [127, 255, 1, 255]].repeat(33).into_flattened();
        let png = encode_png(&rgba, 33, 2).unwrap();
        let webp = encode_webp(&rgba, 33, 2).unwrap();
        assert_eq!(png[25], if alpha == 255 { 2 } else { 6 });
        assert_eq!(&webp[12..16], b"VP8L");
        for bytes in [png, webp] {
            let decoded = image::Image::decode(&bytes).unwrap();
            assert_eq!((decoded.w, decoded.h), (33, 2));
            assert_eq!(decoded.data, rgba);
            assert!(image::Texture::decode_tile(&bytes).is_some());
        }
    }
}

#[test]
fn lossy_webp_quality_and_exact_alpha() {
    let rgba: Vec<_> = (0..33 * 17).flat_map(|i| [i as u8, (i / 2) as u8, 17, (i * 7) as u8]).collect();
    let coarse = encode_webp_lossy(&rgba, 33, 17, 0).unwrap();
    let fine = encode_webp_lossy(&rgba, 33, 17, 100).unwrap();
    assert_ne!(coarse, fine);
    for bytes in [coarse, fine] {
        assert_eq!(&bytes[12..16], b"VP8X");
        let decoded = image::Image::decode(&bytes).unwrap();
        assert_eq!((decoded.w, decoded.h), (33, 17));
        assert!(decoded.data.iter().skip(3).step_by(4).eq(rgba.iter().skip(3).step_by(4)));
        assert!(image::Texture::decode_tile(&bytes).is_some());
    }
    std::assert_matches!(encode_webp_lossy(&rgba, 33, 17, 101), Err(Error::ImageEncoding(_)));
    std::assert_matches!(encode_webp_lossy(&[], u32::MAX, u32::MAX, 50), Err(Error::ImageEncoding(_)));
    std::assert_matches!(encode_webp(&[], u32::MAX, u32::MAX), Err(Error::ImageEncoding(_)));
}

#[test]
fn jpeg_flattens_over_black() {
    // Opaque white beside transparent white: the second decodes as black.
    let rgba = [[255u8, 255, 255, 255]; 8].into_iter().chain([[255, 255, 255, 0]; 8]).flatten().collect::<Vec<_>>();
    let jpeg = encode_jpeg(&rgba, 16, 1, 100).unwrap();
    let mut decoder = zune_jpeg::JpegDecoder::new(&jpeg);
    let rgb = decoder.decode().unwrap();
    assert_eq!(decoder.dimensions(), Some((16, 1)));
    assert!(rgb[..3].iter().all(|&v| v > 240) && rgb[rgb.len() - 3..].iter().all(|&v| v < 15));
    std::assert_matches!(encode_jpeg(&rgba, 4, 3, 90), Err(Error::ImageEncoding(_)));
}

#[test]
fn opaque_jpeg_matches_encoding_from_rgb() {
    for (w, h) in [(1, 1), (17, 5), (33, 18), (64, 48)] {
        let rgb: Vec<u8> = (0..w as u32 * h as u32 * 3).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
        let rgba: Vec<u8> = rgb.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect();
        let mut expected = Vec::new();
        let mut encoder = jpeg_encoder::Encoder::new(&mut expected, 85);
        encoder.set_sampling_factor(jpeg_encoder::SamplingFactor::F_2_2);
        encoder.encode(&rgb, w, h, jpeg_encoder::ColorType::Rgb).unwrap();
        assert_eq!(encode_jpeg(&rgba, w.into(), h.into(), 85).unwrap(), expected, "{w}x{h}");
    }
}

#[test]
fn output_reservation_follows_the_static_base_until_resume_or_cancellation() {
    let view = View::tile(0, 0, 0, 128);
    let style = serde_json::json!({
        "version":8, "glyphs":"/{fontstack}/{range}",
        "sources":{"g":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
        "layers":[
            {"id":"bg","type":"background","paint":{"background-color":"red"}},
            {"id":"label","type":"symbol","source":"g",
             "layout":{"text-field":"A","text-font":["Test Font"]}}
        ]
    })
    .to_string();
    let make = || {
        let mut r = Renderer::new(&style, view).unwrap();
        r.set_keep_buckets(false);
        r.set_external_glyphs(true);
        r
    };
    let mut first = make();
    assert!(first.needs().is_empty());
    let ptr = first.output_space.cell().unwrap().get().unwrap().pixels.as_ptr();
    let mut second = make();
    assert!(!second.prepare_base(), "the first renderer has already reserved output");
    assert!(first.prepare_base());
    assert_eq!(first.kept.prepared().unwrap().pixels.as_ptr(), ptr);
    assert!(!second.prepare_base(), "the same reservation now belongs to the pixels");
    first.provide_glyphs("Test Font", &[65], None);
    assert!(!second.prepare_base(), "delivery alone does not release the pixels");
    let reference = first.render().unwrap();
    assert!(second.prepare_base(), "resuming the first draw releases its reservation");
    assert!(!make().prepare_base());
    second.set_view(View { center: [20., 0.], ..view });
    let mut third = make();
    third.set_ticket(7);
    assert!(third.prepare_base(), "changing the view releases the old base");
    third.discard_base(6);
    assert!(!make().prepare_base(), "late cancellation must not release another draw's pixels");
    third.discard_base(7);
    let mut cancelled = make();
    assert!(cancelled.prepare_base(), "the owning ticket can release the reservation");
    drop(cancelled);
    let mut last = make();
    assert!(last.prepare_base(), "dropping a pending draw releases the reservation");
    last.provide_glyphs("Test Font", &[65], None);
    assert!(last.render().unwrap() == reference);
}
