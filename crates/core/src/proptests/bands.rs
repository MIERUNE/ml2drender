//! Bands only save memory. Their rows, and the files encoded from them, must be those of the whole picture.

use super::{cases, delivery::glyphs};
use crate::{
    Renderer, RowFormat, Still, View, encode_png, encode_webp_lossy,
    projection::test_crs,
    query::proptests::{Space, geometry, spaces, views},
    reproject::{ProjectedView, TileMatrixSet},
};
use proptest::{prelude::*, sample::select};
use serde_json::{Value as J, json};

fn layers(opacity: f64) -> [J; 10] {
    let stops = json!(["interpolate", ["linear"], ["heatmap-density"], 0, "#0000", 0.3, "#f00", 1, "#ff0"]);
    [
        json!({"id": "raster", "type": "raster", "source": "r", "paint": {"raster-opacity": opacity}}),
        json!({"id": "fill", "type": "fill", "source": "s", "paint": {"fill-color": "#38c"}}),
        json!({"id": "glass", "type": "fill", "source": "s",
            "paint": {"fill-color": "#f0a", "fill-opacity": opacity, "fill-translate": [9, 7]}}),
        json!({"id": "pattern", "type": "fill", "source": "s", "paint": {"fill-pattern": "i", "fill-opacity": opacity}}),
        json!({"id": "line", "type": "line", "source": "s", "paint": {"line-color": "#222", "line-width": 5}}),
        json!({"id": "dashes", "type": "line", "source": "s",
            "paint": {"line-color": "#fff", "line-width": 2, "line-dasharray": [2, 1], "line-blur": 1}}),
        json!({"id": "heat", "type": "heatmap", "source": "s",
            "paint": {"heatmap-radius": 25, "heatmap-color": stops, "heatmap-opacity": opacity}}),
        json!({"id": "circle", "type": "circle", "source": "s",
            "paint": {"circle-radius": 11, "circle-color": "#0a0", "circle-opacity": opacity, "circle-stroke-width": 2}}),
        json!({"id": "icon", "type": "symbol", "source": "s", "layout": {"icon-image": "i", "icon-allow-overlap": true}}),
        json!({"id": "label", "type": "symbol", "source": "s", "paint": {"text-halo-color": "#fff", "text-halo-width": 1},
            "layout": {"text-field": "AB", "text-font": ["f"], "text-allow-overlap": true}}),
    ]
}

/// The header and the compressed data of a PNG, whatever its chunks.
fn png_data(file: &[u8]) -> Vec<u8> {
    let (mut data, mut rest) = (file[..33].to_vec(), &file[33..]);
    while !rest.is_empty() {
        let n = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
        let (chunk, next) = rest.split_at(n + 12);
        if &chunk[4..8] == b"IDAT" {
            data.extend_from_slice(&chunk[8..n + 8]);
        }
        rest = next;
    }
    data
}

/// Any decoder can read the file, and it holds what the other one does.
fn same_png(pieces: &[Vec<u8>], whole: &[u8]) -> bool {
    let file = pieces.concat();
    assert!(crate::image::Image::decode(&file).unwrap().data == crate::image::Image::decode(whole).unwrap().data);
    png_data(&file) == png_data(whole)
}

fn renderer(style: &J, space: Space, view: View, [pitch, roll]: [f64; 2]) -> Renderer {
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    let crs = match space {
        Space::Geographic => Some((test_crs::geographic(), 180.0)),
        Space::EqualEarth => Some((test_crs::projected("Equal Earth", test_crs::WGS84, &[]), 17_243_959.06)),
        _ => None,
    };
    if let Some((crs, half)) = crs {
        let grid = TileMatrixSet::Quad { origin: [-half, half], extent_at_zoom0: 2.0 * half };
        r.set_projected_view(&ProjectedView::camera(&crs, &grid, &view).unwrap()).unwrap();
    } else if space == Space::Mercator {
        assert!(r.set_pitch(pitch) && r.set_roll(roll));
    }
    while let needs = r.needs()
        && !needs.is_empty()
    {
        for need in needs {
            let url = need.url.as_str();
            let bytes = match url {
                "/sprite.json" => Some(br#"{"i":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#.to_vec()),
                "/sprite.png" => {
                    let px: Vec<u8> =
                        (0..64u8).flat_map(|i| [i * 4, 90, 255 - i, if i % 9 == 0 { 0 } else { 255 }]).collect();
                    Some(encode_png(&px, 8, 8).unwrap())
                }
                _ if url.starts_with("/glyphs") => Some(glyphs()),
                _ if url.starts_with("/raster") => {
                    let px: Vec<u8> = (0..=255u8).flat_map(|i| [i, i.wrapping_mul(7), 80, 255]).collect();
                    Some(encode_png(&px, 16, 16).unwrap())
                }
                _ => None,
            };
            r.provide(url, bytes.as_deref());
        }
    }
    r
}

proptest! {
    #![proptest_config(cases(160))]

    #[test]
    fn rows_and_files_match_the_whole_picture(
        geometries in prop::collection::vec(geometry(), 1..8),
        space in spaces(),
        view in views(),
        tilt in select(vec![[0., 0.], [0., 0.], [0., 20.], [45., 0.], [75., 0.], [80., -30.]]),
        shown in prop::array::uniform10(prop::bool::weighted(0.45)),
        // Without a background the picture is see-through wherever the layers leave it open.
        background in select(vec![None, Some("#eef"), Some("#eef8")]),
        opacity in select(vec![1., 0.5]),
        rows in prop_oneof![1usize..8, 8usize..137],
        [width, height] in [60u32..140, 60u32..140],
        pixel_ratio in select(vec![1., 1.5, 2.]),
        margin in select(vec![0u32, 16]),
        // A renderer that keeps nothing releases its meshes in the last band.
        kept in any::<bool>(),
    ) {
        let features: Vec<J> = geometries.iter()
            .map(|g| json!({"type": "Feature", "properties": {}, "geometry": g}))
            .collect();
        let mut drawn: Vec<J> = background.iter()
            .map(|c| json!({"id": "bg", "type": "background", "paint": {"background-color": c}}))
            .collect();
        drawn.extend(layers(opacity).into_iter().zip(shown).filter_map(|(l, on)| on.then_some(l)));
        let style = json!({
            "version": 8, "sprite": "/sprite", "glyphs": "/glyphs/{fontstack}/{range}",
            "projection": {"type": match space {
                Space::Globe => "globe",
                Space::Identity => "identity",
                _ => "mercator",
            }},
            "sky": {"sky-color": "#08f", "fog-ground-blend": 0.1, "fog-color": "#fff"},
            "sources": {
                "r": {"type": "raster", "tiles": ["/raster/{z}/{x}/{y}"], "tileSize": 256},
                "s": {"type": "geojson", "data": {"type": "FeatureCollection", "features": features}}
            },
            "layers": drawn
        });
        let view = View { width, height, pixel_ratio, margin, ..view };
        let fresh = || {
            let mut r = renderer(&style, space, view, tilt);
            r.set_keep_buckets(kept);
            r
        };
        let whole = fresh().render().unwrap();
        let mut r = fresh();
        let mut all = Vec::new();
        let banded = r.render_bands(0, rows, &mut |px| {
            all.extend_from_slice(px.as_flattened());
            true
        });
        if !banded.unwrap() {
            // Only where nothing of a projection shows.
            prop_assert!(r.active_warp().is_some_and(|w| w.is_empty()));
            return Ok(());
        }
        prop_assert_eq!(all.len(), whole.len());
        let differ: Vec<_> = all.chunks(4).zip(whole.chunks(4)).enumerate().filter(|(_, (a, b))| a != b).collect();
        prop_assert!(differ.is_empty(), "{} pixels differ, such as {:?}", differ.len(), &differ[..differ.len().min(3)]);
        let size @ [w, h] = r.still_size().unwrap();
        for format in [RowFormat::Png, RowFormat::Webp(80)] {
            // The same renderer goes on drawing.
            let file = r.encode_bands(0, size, rows, format).unwrap().unwrap();
            let same = match format {
                RowFormat::Png => same_png(&file, &encode_png(&whole, w as u32, h as u32).unwrap()),
                RowFormat::Webp(quality) => {
                    file.concat() == encode_webp_lossy(&whole, w as u32, h as u32, quality).unwrap()
                }
            };
            prop_assert!(same, "{:?} differs", format);
        }
        prop_assert!(r.render().unwrap() == whole, "after the bands");
    }
}

/// An area from the top edge of the view down to `south`.
fn slab(south: f64, background: bool) -> J {
    let ring = [[-180., 85.], [180., 85.], [180., south], [-180., south], [-180., 85.]];
    let mut layers = vec![json!({"id": "f", "type": "fill", "source": "s", "paint": {"fill-color": "#38c"}})];
    if background {
        layers.insert(0, json!({"id": "bg", "type": "background", "paint": {"background-color": "#eef"}}));
    }
    json!({
        "version": 8,
        "sources": {"s": {"type": "geojson", "data": {"type": "Polygon", "coordinates": [ring]}}},
        "layers": layers
    })
}

#[test]
fn an_alpha_channel_can_turn_out_to_be_needed_late() {
    let view = View { width: 90, height: 120, center: [0., 20.], zoom: 1., tiled: false, ..View::tile(0, 0, 0, 90) };
    for (south, background) in [(0., false), (-80., false), (0., true)] {
        let style = slab(south, background);
        let whole = renderer(&style, Space::Mercator, view, [0.; 2]).render().unwrap();
        let clear = |rows: &[u8]| rows.as_chunks::<4>().0.iter().any(|p| p[3] != 255);
        assert!(!clear(&whole[..90 * 4 * 20]));
        assert_eq!(clear(&whole), south == 0. && !background);
        let mut r = renderer(&style, Space::Mercator, view, [0.; 2]);
        r.set_keep_buckets(false);
        let file = r.encode_bands(0, [90, 120], 20, RowFormat::Png).unwrap().unwrap();
        assert!(same_png(&file, &encode_png(&whole, 90, 120).unwrap()), "{south} {background}");
    }
}

#[test]
fn only_large_pictures_are_encoded_while_drawn() {
    for (width, height, encoded) in [(1024, 2048, false), (1025, 2048, true)] {
        let view = View { width, height, tiled: false, ..View::tile(0, 0, 0, 90) };
        let mut r = renderer(&slab(0., true), Space::Mercator, view, [0.; 2]);
        let whole = r.render().unwrap();
        match r.render_still(0, RowFormat::Png).unwrap() {
            Still::Encoded(file) => {
                assert!(encoded);
                assert!(same_png(&file, &encode_png(&whole, width, height).unwrap()));
            }
            Still::Pixels(pixels) => {
                assert!(!encoded);
                assert!(pixels.as_bytes() == whole);
            }
        }
    }
}
