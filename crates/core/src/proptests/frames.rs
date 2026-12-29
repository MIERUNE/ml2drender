use super::cases;
use crate::{Renderer, View};
use proptest::prelude::*;
use serde_json::json;

proptest! {
    #![proptest_config(cases(16))]

    #[test]
    fn reused_renderer_matches_fresh_renders_across_random_camera_sequences(
        globe in any::<bool>(),
        steps in prop::collection::vec(
            (
                -60.0f64..60.0,
                -45.0f64..45.0,
                0.5f64..6.5,
                -180.0f64..180.0,
                prop::sample::select(vec![0u32, 8, 16]),
            ),
            2..6,
        ),
    ) {
        let style = json!({
            "version": 8,
            "projection": {"type": if globe { "globe" } else { "mercator" }},
            "sources": {
                "g": {
                    "type": "geojson",
                    "data": {
                        "type": "FeatureCollection",
                        "features": [
                            {
                                "type": "Feature",
                                "geometry": {"type": "Polygon", "coordinates": [[[-30, -20], [30, -20], [30, 20], [-30, 20], [-30, -20]]]},
                                "properties": {}
                            },
                            {
                                "type": "Feature",
                                "geometry": {"type": "LineString", "coordinates": [[-50, -30], [0, 10], [50, 30]]},
                                "properties": {}
                            },
                            {
                                "type": "Feature",
                                "geometry": {"type": "Point", "coordinates": [10, 5]},
                                "properties": {}
                            }
                        ]
                    }
                }
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#eef2f6"}},
                {"id": "f", "type": "fill", "source": "g", "paint": {"fill-color": "#3366cc", "fill-opacity": 0.6}},
                {"id": "l", "type": "line", "source": "g", "paint": {"line-color": "#cc3344", "line-width": 2.5}},
                {"id": "c", "type": "circle", "source": "g", "paint": {"circle-radius": 5, "circle-color": "#22aa55"}}
            ]
        }).to_string();

        let mk_view = |(lng, lat, zoom, bearing, margin)| View {
            center: [lng, lat],
            zoom,
            bearing,
            width: 64,
            height: 64,
            pixel_ratio: 1.0,
            margin,
            tiled: false,
        };

        let mut reused = Renderer::new(&style, mk_view(steps[0])).expect("valid style");
        for &step in &steps {
            let v = mk_view(step);
            reused.set_view(v);
            let got = reused.render().expect("reused render");
            let mut fresh = Renderer::new(&style, v).expect("valid style");
            let expected = fresh.render().expect("fresh render");
            prop_assert_eq!(got, expected, "reuse mismatch on globe={} step={:?}", globe, step);
        }
    }
}
