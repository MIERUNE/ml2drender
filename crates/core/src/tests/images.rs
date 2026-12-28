use super::*;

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
    assert!(matches!(encode_png(&[0; 16], 3, 1), Err(Error::ImageEncoding(_))));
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
    assert!(matches!(encode_webp(&rgba, 4, 3), Err(Error::ImageEncoding(_))));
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
    assert!(matches!(encode_jpeg(&rgba, 4, 3, 90), Err(Error::ImageEncoding(_))));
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
fn host_pixels_replace_only_color_decoding() {
    let rgba = [200, 30, 40, 128, 0, 40, 110, 255].repeat(8);
    let png = encode_png(&rgba, 4, 4).unwrap();
    let render = |style: &str, deliver: &dyn Fn(&mut Renderer, &str)| {
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 64)).unwrap();
        for url in r.needs() {
            deliver(&mut r, &url.url);
        }
        assert!(r.needs().is_empty());
        r.render().unwrap()
    };
    let raster = r#"{"version":8,"sources":{"s":{"type":"raster","tiles":["/t"],"tileSize":512}},"layers":[{"id":"r","type":"raster","source":"s"}]}"#;
    let image = r#"{"version":8,"sources":{"s":{"type":"image","url":"/t","coordinates":[[-90,60],[90,60],[90,-60],[-90,-60]]}},"layers":[{"id":"r","type":"raster","source":"s"}]}"#;
    for style in [raster, image] {
        let expected = render(style, &|r, url| r.provide(url, Some(&png)));
        assert!(expected.iter().any(|&x| x != 0));
        // The bytes are not an image, so a match proves that the pixels were used.
        let pixels = render(style, &|r, url| {
            assert!(r.wants_pixels(url));
            assert!(!r.wants_pixels("/other"));
            r.provide_decoded(url, b"?", 4, 4, &rgba);
            assert!(!r.wants_pixels(url));
        });
        assert_eq!(pixels, expected);
        for (w, h) in [(0, 4), (4, 5), (usize::MAX, 4)] {
            assert_eq!(render(style, &|r, url| r.provide_decoded(url, &png, w, h, &rgba)), expected);
        }
    }
    let dem = r#"{"version":8,"sources":{"s":{"type":"raster-dem","tiles":["/t"]}},"layers":[{"id":"h","type":"hillshade","source":"s"}]}"#;
    let height_rgba: Vec<u8> = (0..64u8).flat_map(|i| [1, i * 3, i, 255]).collect();
    let heights_png = encode_png(&height_rgba, 8, 8).unwrap();
    let heights_webp = encode_webp(&height_rgba, 8, 8).unwrap();
    assert!(is_simple_lossless_webp(&heights_webp));
    let expected = render(dem, &|r, url| r.provide(url, Some(&heights_png)));
    // PNG DEM ignores host pixels and decodes from bytes.
    let from_png = render(dem, &|r, url| {
        assert!(!r.wants_pixels(url));
        assert!(r.wants_dem_pixels(url));
        r.provide_decoded(url, &heights_png, 4, 4, &rgba);
        assert!(!r.wants_dem_pixels(url));
    });
    assert_eq!(from_png, expected);
    // Simple lossless WebP (VP8L) DEM uses host-decoded RGBA pixels directly.
    let fake_vp8l_header = b"RIFF\x10\x00\x00\x00WEBPVP8L\x00\x00\x00\x00";
    let from_vp8l_pixels = render(dem, &|r, url| {
        assert!(r.wants_dem_pixels(url));
        r.provide_decoded(url, fake_vp8l_header, 8, 8, &height_rgba);
    });
    assert_eq!(from_vp8l_pixels, expected);
    // Wrong dimensions (non-square) on VP8L DEM fall back to decoding the WebP bytes.
    let from_vp8l_fallback = render(dem, &|r, url| {
        r.provide_decoded(url, &heights_webp, 4, 8, &[0u8; 4 * 8 * 4]);
    });
    assert_eq!(from_vp8l_fallback, expected);
}
