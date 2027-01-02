use super::test_crs::*;
use super::*;

#[test]
fn repeated_world_rows_preserve_projection_bits() {
    for spec in [
        "+proj=longlat +a=6378137 +rf=298.257223563",
        "+proj=webmerc +a=6378137",
        "+proj=merc +lat_ts=30 +lon_0=100 +x_0=1000 +y_0=-500 +a=6378137 +rf=298.257223563",
        "+proj=laea +lat_0=52 +lon_0=10 +a=6378137 +rf=298.257222101",
        "+proj=laea +lat_0=0 +R=6371000",
        "+proj=laea +lat_0=90 +a=6378137 +rf=298.257223563",
        "+proj=aea +lat_1=29.5 +lat_2=45.5 +lon_0=-96 +x_0=400 +y_0=300 +a=6378137 +rf=298.257223563",
        "+proj=lcc +lat_1=-30 +lat_2=-60 +lon_0=15 +R=6371000",
        "+proj=eqdc +lat_0=40 +lat_1=20 +lat_2=60 +lon_0=-96 +a=6378137 +rf=298.257223563",
        "+proj=stere +lat_0=90 +lat_ts=70 +lon_0=-45 +a=6378137 +rf=298.257223563",
        "+proj=stere +lat_0=-90 +lat_ts=-71 +R=6371000",
        "+proj=sterea +lat_0=52.15616055555555 +lon_0=5.38763888888889 +k_0=0.9999079 +x_0=155000 +y_0=463000 +a=6377397.155 +rf=299.1528128",
        "+proj=tmerc +lon_0=10 +k_0=0.9996 +a=6378137 +rf=298.257223563",
        "+proj=eqearth +lon_0=12 +a=6378137 +rf=298.257223563",
        "+proj=moll +lon_0=0 +R=6371000",
        "+proj=robin +lon_0=0 +R=6371000",
        "+proj=sinu +lon_0=0 +a=6378137 +rf=298.257223563",
        "+proj=natearth +lon_0=0 +R=6371000",
        "+proj=eck4 +lon_0=0 +R=6371000",
        "+proj=eck6 +lon_0=0 +R=6371000",
        "+proj=eqc +lat_ts=30 +lat_0=10 +lon_0=15 +a=6378137 +rf=298.257223563",
        "+proj=cea +lat_ts=30 +lon_0=0 +a=6378137 +rf=298.257223563",
        "+proj=mill +lon_0=0 +R=6371000",
    ] {
        let projection = Projection::from_proj_string(spec).unwrap();
        let cache = super::LatitudeCache::default();
        for i in -8..=1032 {
            let y = i as f64 / 1024.0;
            let inputs = [[-181.0, y], [0.0, y], [225.0, 1.0 - y], [10.0, y], [183.0, y]];
            let mut batch = inputs;
            projection.project_world_rows(&mut batch, &cache);
            for ([lng, row], actual) in inputs.into_iter().zip(batch) {
                let direct = projection.forward_continuous(lng, mercator_lat(row));
                let cached = projection.project_world_row(lng, row, &cache);
                assert_eq!(direct.map(f64::to_bits), cached.map(f64::to_bits), "{spec} {lng} {row}");
                assert_eq!(actual.map(f64::to_bits), cached.map(f64::to_bits), "{spec} {lng} {row}");
            }
        }
    }
}

fn close(a: [f64; 2], b: [f64; 2], tol: f64) -> bool {
    (a[0] - b[0]).abs() <= tol && (a[1] - b[1]).abs() <= tol
}

#[test]
fn mercator_variant_c_uses_the_false_origin_for_northing() {
    let params = [
        ("Latitude of 1st standard parallel", -35.),
        ("Latitude of false origin", -30.),
        ("Longitude of false origin", 110.),
        ("Easting at false origin", 300000.),
        ("Northing at false origin", 500000.),
    ];
    let crs = projected("Mercator (variant C)", WGS84, &params);
    let p = Projection::parse(&crs).unwrap();
    // PROJ 9.9 merc with lat_ts=-35, lon_0=110, x_0=300000 and
    // y_0=500000 minus the unshifted northing at -30° (-2855588.5919311503 m).
    for (ll, xy) in [
        ([110., -30.], [300000., 500000.]),
        ([115., -15.], [756440.8482308972, 1979414.3561705933]),
        ([90., 0.], [-1525763.3929235917, 3355588.5919311503]),
    ] {
        assert!(close(p.forward(ll[0], ll[1]), xy, 1e-6));
        assert!(close(p.inverse(xy).unwrap(), ll, 1e-10));
    }

    // Identify the method and parameters by EPSG code. The offset is in metres
    // even when coordinates on the axes are expressed in kilometres.
    let mut coded: J = crs.parse().unwrap();
    coded["conversion"]["method"] = serde_json::json!({"id":{"authority":"EPSG","code":1044}});
    for (i, code) in [8823, 8821, 8822, 8826, 8827].into_iter().enumerate() {
        let param = &mut coded["conversion"]["parameters"][i];
        param["name"] = J::Null;
        param["id"] = serde_json::json!({"authority":"EPSG","code":code});
    }
    let axis = serde_json::json!({"unit":{"type":"LinearUnit","name":"kilometre","conversion_factor":1000}});
    coded["coordinate_system"] = serde_json::json!({"axis":[axis,axis]});
    let p = Projection::parse(&coded.to_string()).unwrap();
    assert!(close(p.forward(110., -30.), [300., 500.], 1e-9));
    assert!(close(p.inverse([300., 500.]).unwrap(), [110., -30.], 1e-10));

    for i in [0, 1] {
        let mut invalid = params;
        invalid[i].1 = 90.;
        assert!(Projection::parse(&projected("Mercator (variant C)", WGS84, &invalid)).is_err());
    }
    assert!(Projection::parse(&projected("Mercator (variant C)", WGS84, &params[1..])).is_err());
}

#[test]
fn transverse_mercator_drawing_inverse_tracks_the_exact_inverse() {
    // UTM, Japan plane rectangular IX, a sphere and a more eccentric ellipsoid.
    for spec in [
        "+a=6378137 +rf=298.257223563 +lon_0=141 +k_0=0.9996 +x_0=500000 +y_0=10000000",
        "+a=6378137 +rf=298.257222101 +lon_0=139.833333333333 +lat_0=36 +k_0=0.9999",
        "+R=6371000 +lon_0=180 +to_meter=0.3048",
        "+a=6378137 +rf=200 +lon_0=-123",
    ] {
        let p = Projection::from_proj_string(&format!("+proj=tmerc {spec}")).unwrap();
        let check = |xy| {
            let (exact, drawing) = (p.inverse(xy), p.inverse_approx(xy));
            assert_eq!(p.has_inverse(xy), exact.is_some(), "{spec} {xy:?}");
            assert_eq!(drawing.is_some(), exact.is_some(), "{spec} {xy:?}");
            if let (Some(a), Some(b)) = (exact, drawing) {
                assert_eq!(a[0], b[0]);
                // Less than 0.1 mm on Earth, including near the edge of the domain.
                assert!((a[1] - b[1]).abs() < 8e-10, "{spec} {xy:?} {a:?} {b:?}");
                if spec.contains("+rf=200") {
                    assert_eq!(a, b);
                }
            }
        };
        for i in -34..=34 {
            for j in -22..=22 {
                check(p.p.out([i as f64 * 500000., j as f64 * 500000.]));
            }
        }
        for lat in [-90., -89.999999, 0., 89.999999, 90.] {
            let pole = p.forward(p.p.lon_0, lat);
            check(pole);
            check([pole[0], pole[1] + lat.signum() * 0.001]);
        }
        check([f64::NAN, 0.]);
        check([0., f64::INFINITY]);
    }
}

#[test]
fn transverse_mercator_poles_and_central_meridian() {
    // PROJ 9.9, UTM 54N parameters extended to the poles.
    let p = Projection::from_proj_string("+proj=tmerc +lon_0=141 +k_0=0.9996 +x_0=500000 +a=6378137 +rf=298.257223563")
        .unwrap();
    let cache = LatitudeCache::default();
    for sign in [-1.0, 1.0] {
        let pole = [500_000.0, sign * 9_997_964.943_020_998];
        for lon in [51., 138., 141., 144., 231.] {
            let xy = p.forward(lon, sign * 90.);
            assert!(close(xy, pole, 1e-8));
            assert_eq!(xy, p.forward(141., sign * 90.));
            assert_eq!(p.inverse(xy), Some([141., sign * 90.]));
            // Outlying Mercator rows can round to an exact pole.
            assert_eq!(p.project_world_row(lon, -sign * 10., &cache), xy);
        }
        assert!(p.inverse([pole[0], pole[1] + sign * 0.001]).is_none());
        let near = p.forward(141., sign * 89.9999999999);
        assert!((pole[1].abs() - near[1].abs() - 0.00001117).abs() < 1e-8);
    }
    let polar_origin =
        Projection::from_proj_string("+proj=tmerc +lat_0=90 +y_0=123 +a=6378137 +rf=298.257223563").unwrap();
    assert_eq!(polar_origin.forward(30., 90.), [0., 123.]);
    assert_eq!(polar_origin.inverse(polar_origin.forward(30., -90.)), Some([0., -90.]));
    for (ll, expected) in [
        ([144., 89.999999], [500_000.005_843_272_96, 9_997_964.831_524_706]),
        ([138., 84.], [465_005.344_938_863_53, 9_329_005.182_447_437]),
        ([141., 0.], [500_000., 0.]),
        ([141.00000001, 35.], [500_000.000_912_516_1, 3_873_043.064_534_261_4]),
        ([140.99999999, -35.], [499_999.999_087_481_64, -3_873_043.064_534_261_4]),
    ] {
        let xy = p.forward(ll[0], ll[1]);
        assert!(close(xy, expected, 1e-8), "{ll:?} -> {xy:?}");
        // Longitude becomes ill-conditioned near the poles. Check the distance on the map.
        let [lon, lat] = p.inverse(expected).unwrap();
        assert!(close(p.forward(lon, lat), expected, 1e-8));
    }
}

#[test]
fn geostationary_sweeps_and_horizon() {
    // PROJ 9.9, GOES and Himawari. The second pair straddles the visible limb.
    for (spec, ll, expected, inside, outside) in [
        (
            "+proj=geos +lon_0=-75 +h=35786023 +a=6378137 +b=6356752.31414 +sweep=x",
            [-55., 50.],
            [1_301_587.318_011_279_2, 4_518_948.222_208_706],
            6.,
            7.,
        ),
        (
            "+proj=geos +lon_0=140.7 +h=35785863 +a=6378137 +b=6356752.3",
            [150., 60.],
            [473_947.956_716_738_2, 5_012_524.975_365_482],
            -139.,
            -138.,
        ),
    ] {
        let p = Projection::from_proj_string(spec).unwrap();
        assert!(close(p.forward(ll[0], ll[1]), expected, 1e-7));
        assert!(close(p.inverse(expected).unwrap(), ll, 1e-9));
        let xy = p.forward(inside, 0.);
        assert!(close(p.inverse(xy).unwrap(), [inside, 0.], 1e-9));
        assert!(p.forward(outside, 0.)[0].is_nan());
    }
}

#[test]
fn projections_match_proj4js_and_roundtrip() {
    // Reference values from proj4js 2.22.0 (`proj4('EPSG:4326', def).forward`).
    let cases: &[(&str, [f64; 2], [f64; 2])] = &[
        (
            "+proj=tmerc +lon_0=-81 +k_0=0.9996 +x_0=500000 +a=6378137 +rf=298.257223563",
            [-79.387139, 43.642567],
            [630084.3008341494, 4833438.585674324],
        ),
        (
            "+proj=tmerc +lat_0=36 +lon_0=139.833333333333 +k_0=0.9999 +x_0=0 +y_0=0 +a=6378137 +rf=298.257222101",
            [139.76, 35.68],
            [-6637.949198869096, -35499.90401395519],
        ),
        (
            "+proj=merc +lon_0=0 +k_0=1 +x_0=0 +y_0=0 +a=6378137 +rf=298.257223563",
            [139.76, 35.68],
            [15558012.033267912, 4231756.054513181],
        ),
        (
            "+proj=merc +lat_ts=30 +lon_0=100 +x_0=1000 +y_0=-500 +a=6378137 +rf=298.257223563",
            [120.5, -20.25],
            [1978968.7451433796, -1983529.347369561],
        ),
        (
            "+proj=merc +a=6378137 +b=6378137 +lat_ts=0 +lon_0=0 +x_0=0 +y_0=0 +k_0=1 +units=m +nadgrids=@null +wktext +no_defs",
            [139.76, 35.68],
            [15558012.033267912, 4256678.731903622],
        ),
        (
            "+proj=lcc +lat_0=46.5 +lon_0=3 +lat_1=49 +lat_2=44 +x_0=700000 +y_0=6600000 +a=6378137 +rf=298.257222101 +units=m +no_defs",
            [2.35, 48.85],
            [652301.5648305281, 6861302.725899575],
        ),
        (
            "+proj=lcc +lat_1=35 +lat_0=35 +lon_0=135 +k_0=0.9999 +x_0=500000 +y_0=0 +a=6378137 +rf=298.257222101",
            [139.76, 35.68],
            [930730.4556511124, 85702.45477958511],
        ),
        (
            "+proj=lcc +lat_0=-32 +lon_0=-60 +lat_1=-20 +lat_2=-40 +x_0=0 +y_0=0 +a=6378137 +rf=298.257223563",
            [-58.4, -34.6],
            [144979.31136620985, -285470.0217958316],
        ),
        (
            "+proj=stere +lat_0=90 +lat_ts=70 +lon_0=-45 +k_0=1 +x_0=0 +y_0=0 +a=6378137 +rf=298.257223563 +units=m +no_defs",
            [-51.7, 64.2],
            [-331477.812219844, -2821736.128997682],
        ),
        (
            "+proj=stere +lat_0=-90 +lat_ts=-71 +lon_0=0 +k_0=1 +x_0=0 +y_0=0 +a=6378137 +rf=298.257223563 +units=m +no_defs",
            [166.67, -77.85],
            [305467.1627322748, -1289201.5377136339],
        ),
        (
            "+proj=stere +lat_0=90 +lon_0=0 +k_0=0.994 +x_0=2000000 +y_0=2000000 +a=6378137 +rf=298.257223563 +units=m +no_defs",
            [25.0, 78.2],
            [2555550.35298834, 808618.423324977],
        ),
        (
            "+proj=laea +lat_0=52 +lon_0=10 +x_0=4321000 +y_0=3210000 +a=6378137 +rf=298.257222101 +units=m +no_defs",
            [2.35, 48.85],
            [3760536.8229023204, 2888771.0209501884],
        ),
        (
            "+proj=laea +lat_0=90 +lon_0=-40 +x_0=0 +y_0=0 +a=6378137 +rf=298.257223563 +units=m +no_defs",
            [-51.7, 64.2],
            [-579072.5036568096, -2796235.3538357066],
        ),
        (
            "+proj=eqearth +lon_0=0 +x_0=0 +y_0=0 +a=6378137 +rf=298.257223563 +units=m +no_defs",
            [139.76, 35.68],
            [12179903.70918021, 4430861.430775947],
        ),
        ("+proj=eqearth +lon_0=150 +R=6371008.8", [-170.0, -70.0], [2600439.895258415, -7692885.397207941]),
        (
            "+proj=laea +lat_0=-90 +lon_0=0 +x_0=0 +y_0=0 +a=6378137 +rf=298.257223563 +units=m +no_defs",
            [-60.0, -75.0],
            [-1446478.9424851353, 835125.0068209183],
        ),
        (
            "+proj=laea +lat_0=-90 +lon_0=0 +x_0=0 +y_0=0 +a=6378137 +rf=298.257222101 +units=m",
            [166.67, -77.85],
            [312255.0815240369, -1317849.4462676693],
        ),
        (
            "+proj=laea +lat_0=0 +lon_0=0 +x_0=0 +y_0=0 +R=6371000 +units=m",
            [40.0, -30.0],
            [3888844.3587193084, -3492950.553975445],
        ),
        (
            "+proj=laea +lat_0=0 +lon_0=0 +x_0=0 +y_0=0 +a=6378137 +rf=298.257223563",
            [40.0, -30.0],
            [3896680.5516183116, -3476561.355509021],
        ),
        (
            "+proj=geos +h=35785863 +lon_0=140.7 +a=6378137 +b=6356752.3 +units=m +no_defs",
            [139.76, 35.68],
            [-82347.91997331403, 3568269.3634791635],
        ),
        (
            "+proj=geos +h=35785863 +lon_0=140.7 +a=6378137 +b=6356752.3 +units=m +no_defs",
            [100.0, -40.0],
            [-2962314.9709050534, -3767986.255491857],
        ),
        (
            "+proj=geos +h=35785863 +lon_0=140.7 +a=6378137 +b=6356752.3 +sweep=x +units=m +no_defs",
            [139.76, 35.68],
            [-81938.88936006774, 3568278.7483523316],
        ),
        (
            "+proj=geos +h=35785863 +lon_0=140.7 +a=6378137 +b=6356752.3 +sweep=x +units=m +no_defs",
            [100.0, -40.0],
            [-2945871.976800097, -3780837.030351118],
        ),
    ];
    for &(def, lnglat, xy) in cases {
        let p = Projection::from_proj_string(def).unwrap();
        let f = p.forward(lnglat[0], lnglat[1]);
        assert!(close(f, xy, 1e-3), "{def}: {lnglat:?} → {f:?}, expected {xy:?}");
        let i = p.inverse(xy).unwrap();
        assert!(close(i, lnglat, 1e-9), "{def}: {xy:?} → {i:?}, expected {lnglat:?}");
    }
    // Himawari's far side of the Earth.
    let geos = Projection::from_proj_string("+proj=geos +h=35785863 +lon_0=140.7 +a=6378137 +b=6356752.3").unwrap();
    assert!(geos.forward(-40.0, 0.0)[0].is_nan() && geos.inverse([6.0e6, 0.0]).is_none());
    // Krovak with southing and westing axes.
    assert!(Projection::parse(&projected("Krovak", WGS84, &[])).is_err());
    // Past the Equal Earth outline.
    assert!(
        Projection::from_proj_string("+proj=eqearth +a=6378137 +rf=298.257223563")
            .unwrap()
            .inverse([2.0e7, 0.0])
            .is_none()
    );
    // ±180° stay on their own edges, like PROJ; beyond them longitudes fold.
    let eqearth = Projection::from_proj_string("+proj=eqearth +a=6378137 +rf=298.257223563").unwrap();
    let [east, west] = [eqearth.forward(180.0, 60.0), eqearth.forward(-180.0, 60.0)];
    assert!(east[0] > 0.0 && east[0] == -west[0]);
    assert!(close(eqearth.forward(190.0, 60.0), eqearth.forward(-170.0, 60.0), 1e-6));
}

#[test]
fn projections_match_proj_and_roundtrip() {
    // Reference values from PROJ 9.8.1 (pyproj's `Proj(def)`; longitudes from Greenwich). Off
    // Robinson's 5° nodes, where its table's cubics (and so PROJ's inverse) do not quite meet.
    let cases: &[(&str, [f64; 2], [f64; 2])] = &[
        (
            "+proj=lcc +lat_0=33.75 +lon_0=-79 +lat_1=36.1666666666667 +lat_2=34.3333333333333 +x_0=609601.219202438 +y_0=0 +a=6378137 +rf=298.257222101 +to_meter=0.304800609601219",
            [-78.64, 35.78],
            [2106778.0115409433, 739010.2627657467],
        ),
        (
            "+proj=lcc +lat_1=46.8 +lat_0=46.8 +lon_0=0 +k_0=0.99987742 +x_0=600000 +y_0=2200000 +a=6378249.2 +b=6356515 +pm=2.337229166666667",
            [2.35, 48.85],
            [600937.8045896705, 2427953.79931374],
        ),
        (
            "+proj=lcc +lat_1=46.8 +lat_0=46.8 +lon_0=0 +k_0=0.99987742 +x_0=600000 +y_0=2200000 +a=6378249.2 +b=6356515 +pm=2.337229166666667",
            [5.37, 43.3],
            [846456.6089637313, 1815604.8995432318],
        ),
        (
            "+proj=aea +lat_0=23 +lon_0=-96 +lat_1=29.5 +lat_2=45.5 +x_0=0 +y_0=0 +a=6378137 +rf=298.257222101",
            [-122.42, 37.77],
            [-2275632.970778876, 1955421.6880452568],
        ),
        (
            "+proj=aea +lat_0=23 +lon_0=-96 +lat_1=29.5 +lat_2=45.5 +x_0=0 +y_0=0 +a=6378137 +rf=298.257222101",
            [-74.0, 40.7],
            [1827122.1735598098, 2177832.0010803128],
        ),
        (
            "+proj=aea +lat_0=0 +lon_0=132 +lat_1=-18 +lat_2=-36 +x_0=0 +y_0=0 +a=6378137 +rf=298.257222101",
            [151.2, -33.87],
            [1760115.3577786004, -3828753.5580679267],
        ),
        (
            "+proj=aea +lat_0=40 +lon_0=10 +lat_1=30 +lat_2=50 +R=6371000",
            [20.0, 55.0],
            [652681.1086189194, 1709841.1233021053],
        ),
        (
            "+proj=sterea +lat_0=52.1561605555556 +lon_0=5.38763888888889 +k_0=0.9999079 +x_0=155000 +y_0=463000 +a=6377397.155 +rf=299.1528128",
            [4.9, 52.37],
            [121793.91939738547, 486901.27417955425],
        ),
        (
            "+proj=sterea +lat_0=52.1561605555556 +lon_0=5.38763888888889 +k_0=0.9999079 +x_0=155000 +y_0=463000 +a=6377397.155 +rf=299.1528128",
            [5.69, 50.85],
            [176291.5695262811, 317747.03330267454],
        ),
        (
            "+proj=sterea +lat_0=46.5 +lon_0=25 +k_0=0.99975 +x_0=500000 +y_0=500000 +a=6378245 +rf=298.3",
            [26.1, 44.43],
            [587593.7695604839, 270566.52796753217],
        ),
        (
            "+proj=sterea +lat_0=46.5 +lon_0=25 +k_0=0.99975 +x_0=500000 +y_0=500000 +a=6378245 +rf=298.3",
            [-60.0, -30.0],
            [-15443928.784515265, -6787754.096067183],
        ),
        (
            "+proj=omerc +lat_0=46.9524055555556 +lonc=7.43958333333333 +alpha=90 +gamma=90 +k_0=1 +x_0=2600000 +y_0=1200000 +a=6377397.155 +rf=299.1528128",
            [8.54, 47.37],
            [2683103.1620201683, 1247004.0568773025],
        ),
        (
            "+proj=omerc +lat_0=46.9524055555556 +lonc=7.43958333333333 +alpha=90 +gamma=90 +k_0=1 +x_0=2600000 +y_0=1200000 +a=6377397.155 +rf=299.1528128",
            [6.14, 46.2],
            [2499701.5046359217, 1117198.9467646847],
        ),
        (
            "+proj=omerc +no_uoff +lat_0=4 +lonc=102.25 +alpha=323.025796466667 +gamma=323.130102361111 +k_0=0.99984 +x_0=804671 +y_0=0 +a=6378137 +rf=298.257222101",
            [101.69, 3.15],
            [410420.4637243126, 348605.0913964071],
        ),
        (
            "+proj=omerc +no_uoff +lat_0=4 +lonc=102.25 +alpha=323.025796466667 +gamma=323.130102361111 +k_0=0.99984 +x_0=804671 +y_0=0 +a=6378137 +rf=298.257222101",
            [103.8, 1.35],
            [644844.7770413656, 149292.92320112034],
        ),
        (
            "+proj=omerc +lat_0=57 +lonc=-133.666666666667 +alpha=323.130102361111 +gamma=323.130102361111 +k_0=0.9999 +x_0=5000000 +y_0=-5000000 +a=6378137 +rf=298.257222101",
            [-134.4, 58.3],
            [4956995.727620596, -4854999.359243995],
        ),
        (
            "+proj=omerc +lat_0=-36 +lonc=147 +alpha=30 +gamma=20 +k_0=0.9996 +x_0=1000 +y_0=2000 +a=6378137 +rf=298.257223563",
            [150.0, -33.0],
            [219994.75132472662, 374179.3759954339],
        ),
        (
            "+proj=eqc +lat_ts=0 +lat_0=0 +lon_0=0 +x_0=0 +y_0=0 +a=6378137 +rf=298.257223563",
            [139.76, 35.68],
            [15558012.033267912, 3950036.7381267366],
        ),
        (
            "+proj=eqc +lat_ts=0 +lat_0=0 +lon_0=0 +x_0=0 +y_0=0 +a=6378137 +rf=298.257223563",
            [-170.0, -80.0],
            [-18924313.434856508, -8885139.87193687],
        ),
        (
            "+proj=eqc +lat_ts=30 +lat_0=10 +lon_0=-90 +x_0=100 +y_0=200 +a=6378137 +rf=298.257223563",
            [120.0, 45.0],
            [-14472842.037634479, 3879289.5447433707],
        ),
        (
            "+proj=aeqd +lat_0=35 +lon_0=139 +a=6378137 +rf=298.257223563",
            [139.76, 35.68],
            [68801.09853891017, 75707.04553405476],
        ),
        (
            "+proj=aeqd +lat_0=35 +lon_0=139 +a=6378137 +rf=298.257223563",
            [-74.0, 40.7],
            [4574358.716935647, 9970917.27827599],
        ),
        (
            "+proj=aeqd +lat_0=35 +lon_0=139 +a=6378137 +rf=298.257223563",
            [-40.0, -30.0],
            [-3084333.740782107, 19195960.18519194],
        ),
        (
            "+proj=aeqd +lat_0=90 +lon_0=0 +a=6378137 +rf=298.257223563",
            [10.0, 45.0],
            [871196.6149753996, -4940801.523822472],
        ),
        (
            "+proj=aeqd +lat_0=90 +lon_0=0 +a=6378137 +rf=298.257223563",
            [100.0, -60.0],
            [16402995.89733163, 2892290.741149824],
        ),
        ("+proj=aeqd +lat_0=0 +lon_0=0 +R=6371000", [100.0, 30.0], [9462975.200852258, 5547733.821993049]),
        ("+proj=ortho +lat_0=60 +lon_0=10 +a=6378137 +rf=298.257223563", [10.0, 60.0], [0.0, 0.0]),
        (
            "+proj=ortho +lat_0=60 +lon_0=10 +a=6378137 +rf=298.257223563",
            [30.0, 50.0],
            [1404972.2652369114, -893040.5300066423],
        ),
        (
            "+proj=ortho +lat_0=60 +lon_0=10 +a=6378137 +rf=298.257223563",
            [-120.0, 70.0],
            [-1676049.8176765635, 4222009.785424529],
        ),
        (
            "+proj=ortho +lat_0=90 +lon_0=0 +a=6378137 +rf=298.257223563",
            [45.0, 30.0],
            [3909067.7577835177, -3909067.757783518],
        ),
        (
            "+proj=ortho +lat_0=90 +lon_0=0 +a=6378137 +rf=298.257223563",
            [-100.0, 5.0],
            [-6257495.8605447775, 1103365.3518855781],
        ),
        ("+proj=ortho +lat_0=0 +lon_0=140 +R=6371000", [100.0, 30.0], [-3546547.113471518, 3185499.9999999995]),
        ("+proj=moll +lon_0=0 +a=6378137 +rf=298.257223563", [139.76, 35.68], [12312194.290264571, 4301043.98217482]),
        ("+proj=moll +lon_0=0 +a=6378137 +rf=298.257223563", [-170.0, -80.0], [-5553219.288515829, -8527486.04177697]),
        ("+proj=moll +lon_0=0 +a=6378137 +rf=298.257223563", [179.0, 0.0], [17939872.94227981, 0.0]),
        ("+proj=sinu +lon_0=0 +a=6378137 +rf=298.257223563", [139.76, 35.68], [12651988.357907623, 3950036.7381267366]),
        ("+proj=sinu +lon_0=0 +a=6378137 +rf=298.257223563", [-170.0, -80.0], [-3296892.539782466, -8885139.87193687]),
        ("+proj=sinu +lon_0=-60 +R=6371007.181", [10.0, 20.0], [7314241.8867256, 2223901.039533046]),
        (
            "+proj=krovak +lat_0=49.5 +lon_0=24.8333333333333 +alpha=30.2881397527778 +k_0=0.9999 +x_0=0 +y_0=0 +a=6377397.155 +rf=299.1528128",
            [14.42, 50.09],
            [-742949.430991364, -1042796.9661625588],
        ),
        (
            "+proj=krovak +lat_0=49.5 +lon_0=24.8333333333333 +alpha=30.2881397527778 +k_0=0.9999 +x_0=0 +y_0=0 +a=6377397.155 +rf=299.1528128",
            [21.26, 48.72],
            [-262783.2672881957, -1239668.5147915953],
        ),
        (
            "+proj=krovak +lat_0=49.5 +lon_0=24.8333333333333 +alpha=30.2881397527778 +k_0=0.9999 +x_0=0 +y_0=0 +a=6377397.155 +rf=299.1528128",
            [12.1, 50.2],
            [-904966.7597106425, -1005557.7978329073],
        ),
        (
            "+proj=cass +lat_0=2.04258333333333 +lon_0=103.562758333333 +x_0=-14810.562 +y_0=8758.32 +a=6378137 +rf=298.257222101",
            [103.76, 1.48],
            [7139.00410969019, -53448.5439719868],
        ),
        (
            "+proj=cass +lat_0=2.04258333333333 +lon_0=103.562758333333 +x_0=-14810.562 +y_0=8758.32 +a=6378137 +rf=298.257222101",
            [103.2, 2.5],
            [-55154.4565815896, 59343.20801807112],
        ),
        (
            "+proj=cass +lat_0=10.4416666666667 +lon_0=-61.3333333333333 +x_0=86501.46392052 +y_0=65379.0134283 +R=6371000",
            [-61.5, 10.65],
            [68288.20937297426, 88549.51877392016],
        ),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, -90.0], [1875465.5798042065, -8625154.6651]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, 90.0], [1875465.5798042065, 8625154.6651]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, -87.5], [1940906.0270909618, -8537587.027768036]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, -82.5], [2099961.017006902, -8272839.92050932]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, -77.5], [2282124.6773910387, -7911894.177903671]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, -72.5], [2455312.034629885, -7494861.804146355]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, -67.5], [2605922.9274987676, -7048948.577337145]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, -62.5], [2746660.9524342683, -6578639.967954137]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, -57.5], [2879647.8450711365, -6089137.708305939]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, -52.5], [3002457.7989474074, -5584144.435390903]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, -47.5], [3109943.2450310388, -5067050.657632864]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, -42.5], [3204459.542178442, -4541404.267002712]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, -37.5], [3286755.3095752164, -4010208.403823528]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, -32.5], [3354256.037312124, -3476011.195574633]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, -27.5], [3407920.026863379, -2941157.4997707433]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, -22.5], [3446093.9272485916, -2406423.2306508254]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, -17.5], [3475709.692518936, -1871656.2227502123]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, -12.5], [3499412.550614994, -1336899.0202493998]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, -7.5], [3514182.8325179676, -802139.3714020291]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, -2.5], [3522581.9179941793, -267379.7909057314]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, 2.5], [3522581.9179941793, 267379.7909057314]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, 7.5], [3514182.8325179676, 802139.3714020291]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, 12.5], [3499412.550614994, 1336899.0202493998]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, 17.5], [3475709.692518936, 1871656.2227502123]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, 22.5], [3446093.9272485916, 2406423.2306508254]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, 27.5], [3407920.026863379, 2941157.4997707433]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, 32.5], [3354256.037312124, 3476011.195574633]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, 37.5], [3286755.3095752164, 4010208.403823528]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, 42.5], [3204459.542178442, 4541404.267002712]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, 47.5], [3109943.2450310388, 5067050.657632864]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, 52.5], [3002457.7989474074, 5584144.435390903]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, 57.5], [2879647.8450711365, 6089137.708305939]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, 62.5], [2746660.9524342683, 6578639.967954137]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, 67.5], [2605922.9274987676, 7048948.577337145]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, 72.5], [2455312.034629885, 7494861.804146355]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, 77.5], [2282124.6773910387, 7911894.177903671]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, 82.5], [2099961.017006902, 8272839.92050932]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [37.3, 87.5], [1940906.0270909618, 8537587.027768036]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [-179.0, 2.5], [-16904615.638631586, 267379.7909057314]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [-179.0, 7.5], [-16864309.035407946, 802139.3714020291]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [-179.0, 12.5], [-16793427.52171807, 1336899.0202493998]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [-179.0, 17.5], [-16679679.22147157, 1871656.2227502123]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [-179.0, 22.5], [-16537555.30770772, 2406423.2306508254]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [-179.0, 27.5], [-16354361.52301729, 2941157.4997707433]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [-179.0, 32.5], [-16096831.92168553, 3476011.195574633]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [-179.0, 37.5], [-15772900.815387772, 4010208.403823528]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [-179.0, 42.5], [-15377969.38471692, 4541404.267002712]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [-179.0, 47.5], [-14924392.516368793, 5067050.657632864]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [-179.0, 52.5], [-14408577.64106129, 5584144.435390903]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [-179.0, 57.5], [-13819221.562137628, 6089137.708305939]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [-179.0, 62.5], [-13181027.090770353, 6578639.967954137]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [-179.0, 67.5], [-12505635.496575858, 7048948.577337145]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [-179.0, 72.5], [-11782864.723827064, 7494861.804146355]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [-179.0, 77.5], [-10951751.132788096, 7911894.177903671]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [-179.0, 82.5], [-10077560.912714086, 8272839.92050932]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [-179.0, 87.5], [-9314267.529471373, 8537587.027768036]),
        ("+proj=robin +lon_0=0 +a=6378137 +rf=298.257223563", [150.0, -88.7], [7673364.240093727, -8583698.789847562]),
    ];
    let mut failures = Vec::new();
    for &(def, lnglat, xy) in cases {
        let p = Projection::from_proj_string(def).unwrap();
        let f = p.forward(lnglat[0], lnglat[1]);
        if !close(f, xy, 1e-3) {
            failures.push(format!("{def}: {lnglat:?} → {f:?}, expected {xy:?}"));
        }
        match p.inverse(xy) {
            Some(i) if close(i, lnglat, 1e-9) => {}
            i => failures.push(format!("{def}: {xy:?} → {i:?}, expected {lnglat:?}")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn projjson_matches_proj_string() {
    let laea = r#"{"type":"ProjectedCRS","name":"ETRS89-extended / LAEA Europe","base_crs":{"type":"GeographicCRS","name":"ETRS89",
        "datum_ensemble":{"name":"ETRS89","members":[],"ellipsoid":{"name":"GRS 1980","semi_major_axis":6378137,"inverse_flattening":298.257222101}}},
        "conversion":{"name":"Europe Equal Area 2001","method":{"name":"Lambert Azimuthal Equal Area","id":{"authority":"EPSG","code":9820}},
        "parameters":[{"name":"Latitude of natural origin","value":52,"unit":"degree","id":{"authority":"EPSG","code":8801}},
        {"name":"Longitude of natural origin","value":10,"unit":"degree","id":{"authority":"EPSG","code":8802}},
        {"name":"False easting","value":4321000,"unit":"metre","id":{"authority":"EPSG","code":8806}},
        {"name":"False northing","value":3210000,"unit":"metre"}]},
        "coordinate_system":{"subtype":"Cartesian","axis":[{"name":"Northing","abbreviation":"Y","direction":"north","unit":"metre"},{"name":"Easting","abbreviation":"X","direction":"east","unit":"metre"}]}}"#;
    let a = Projection::parse(laea).unwrap().forward(2.35, 48.85);
    let b = Projection::from_proj_string(
        "+proj=laea +lat_0=52 +lon_0=10 +x_0=4321000 +y_0=3210000 +a=6378137 +rf=298.257222101",
    )
    .unwrap()
    .forward(2.35, 48.85);
    assert_eq!(a, b);
    let geographic = r#"{"type":"GeographicCRS","name":"WGS 84","datum":{"type":"GeodeticReferenceFrame","name":"WGS84","ellipsoid":{"name":"WGS 84","semi_major_axis":6378137,"inverse_flattening":298.257223563}}}"#;
    std::assert_matches!(Projection::parse(geographic).unwrap().method, Method::LongLat);
    assert!(Projection::parse(r#"{"type":"BoundCRS"}"#).is_err());
    // PROJ's own geos method and satellite height, matched by name.
    let himawari = r#"{"type":"ProjectedCRS","name":"Himawari","base_crs":{"name":"Himawari geographic","datum":{"type":"GeodeticReferenceFrame","name":"Himawari",
        "ellipsoid":{"name":"Himawari","semi_major_axis":6378137,"semi_minor_axis":6356752.3}}},
        "conversion":{"name":"Geostationary Satellite 140.7E","method":{"name":"Geostationary Satellite (Sweep Y)"},"parameters":[
        {"name":"Longitude of natural origin","value":140.7,"unit":"degree","id":{"authority":"EPSG","code":8802}},
        {"name":"Satellite Height","value":35785863,"unit":"metre"},
        {"name":"False easting","value":0,"unit":"metre","id":{"authority":"EPSG","code":8806}}]},
        "coordinate_system":{"subtype":"Cartesian","axis":[{"name":"Easting","direction":"east","unit":"metre"},{"name":"Northing","direction":"north","unit":"metre"}]}}"#;
    let a = Projection::parse(himawari).unwrap().forward(139.76, 35.68);
    let b = Projection::from_proj_string("+proj=geos +h=35785863 +lon_0=140.7 +a=6378137 +b=6356752.3")
        .unwrap()
        .forward(139.76, 35.68);
    assert_eq!(a, b);
    assert_eq!(Projection::parse(&test_crs::himawari()).unwrap().forward(139.76, 35.68), b);
    assert!(Projection::parse("+proj=longlat").is_err());
}

#[test]
fn projjson_of_proj_matches_proj() {
    // PROJJSON from PROJ 9.8.1 (US survey feet, the Paris meridian in grads, a bound CRS, a
    // compound CRS, Clarke's links, the methods without PROJ strings above), and its `Proj` of each.
    let cases: Vec<(J, [f64; 2], [f64; 2])> = serde_json::from_str(include_str!("projjson_cases.json")).unwrap();
    for (crs, lnglat, xy) in cases {
        let p = Projection::parse(&crs.to_string()).unwrap();
        let f = p.forward(lnglat[0], lnglat[1]);
        assert!(close(f, xy, 1e-3), "{}: {lnglat:?} → {f:?}, expected {xy:?}", crs["name"]);
        // PROJ takes the Paris meridian for 2°20′14.025″, 0.2 mm east of EPSG's 2.5969213 grad.
        let i = p.inverse(xy).unwrap();
        assert!(close(i, lnglat, 1e-8), "{}: {xy:?} → {i:?}, expected {lnglat:?}", crs["name"]);
    }
    // Geographic longitudes from Paris: refused.
    let paris = r#"{"type":"GeographicCRS","datum":{"ellipsoid":{"semi_major_axis":6378249.2,"semi_minor_axis":6356515},
        "prime_meridian":{"name":"Paris","longitude":{"value":2.5969213,"unit":{"type":"AngularUnit","name":"grad","conversion_factor":0.0157079632679489}}}}}"#;
    assert!(Projection::parse(paris).is_err());
}

#[test]
fn projjson_edge_cases() {
    use test_crs::projected;
    // WKT's inverse flattening 0: a sphere.
    let sphere = r#""semi_major_axis":6371000,"inverse_flattening":0"#;
    let p = Projection::parse(&projected("Transverse Mercator", sphere, &[])).unwrap();
    assert!(p.forward(1.0, 1.0).iter().all(|v| v.is_finite()));
    // ESRI:102016's pole, in ESRI's degree (90 × 0.0174532925199433 rad is a little past 90°).
    let degree = r#"{"type":"AngularUnit","name":"Degree","conversion_factor":0.0174532925199433}"#;
    let polar_aeqd = projected("Azimuthal Equidistant", test_crs::WGS84, &[]).replace(
        r#""parameters":[]"#,
        &format!(r#""parameters":[{{"name":"Latitude of natural origin","value":90,"unit":{degree}}}]"#),
    );
    let p = Projection::parse(&polar_aeqd).unwrap();
    assert!(p.forward(0.0, 45.0).iter().all(|v| v.is_finite()));
    // A pole a few ulps off 90° (degrees from radians) is still polar.
    let lat = (90f64.to_radians() * 1.0000000000000002).to_degrees();
    assert!(
        Projection::parse(&projected(
            "Polar Stereographic (variant A)",
            test_crs::WGS84,
            &[("Latitude of natural origin", lat)]
        ))
        .is_ok()
    );
    // Lambert conformal conic: the cone's gap behind the apex is off the map.
    let lcc = Projection::parse(&projected(
        "Lambert Conic Conformal (2SP)",
        test_crs::WGS84,
        &[
            ("Latitude of 1st standard parallel", 30.0),
            ("Latitude of 2nd standard parallel", 60.0),
            ("Latitude of false origin", 45.0),
        ],
    ))
    .unwrap();
    let apex = lcc.forward(0.0, 90.0);
    assert_eq!(lcc.inverse([1e6, apex[1] + 5e6]), None);
    let p = lcc.inverse([1e6, 0.0]).unwrap();
    assert!(close(lcc.forward(p[0], p[1]), [1e6, 0.0], 1e-3));
}

#[test]
fn more_methods_match_proj() {
    use test_crs::projected;
    // Reference values from PROJ 9.8.1 (pyproj 3.8.0): the PROJJSON of EPSG:5070, 28992, 2056, 3375,
    // 6933, 4087, 5514, 5880, 9311 and ESRI:102031, 54028, 54009, 54030, 54008, 54003, 54077, 54042
    // (from their geographic CRS, without datum shifts), and an ellipsoidal orthographic.
    #[rustfmt::skip]
    let cases: &[(&str, &str, &[(&str, f64)], [f64; 2], [f64; 2])] = &[
        ("Albers Equal Area", r#""semi_major_axis":6378137,"inverse_flattening":298.257222101"#, &[("Latitude of false origin", 23.0), ("Longitude of false origin", -96.0), ("Latitude of 1st standard parallel", 29.5), ("Latitude of 2nd standard parallel", 45.5), ("Easting at false origin", 0.0), ("Northing at false origin", 0.0)], [-96.0, 40.0], [0.0, 1886977.5648988034]),
        ("Albers Equal Area", r#""semi_major_axis":6378137,"inverse_flattening":298.257222101"#, &[("Latitude of false origin", 23.0), ("Longitude of false origin", -96.0), ("Latitude of 1st standard parallel", 29.5), ("Latitude of 2nd standard parallel", 45.5), ("Easting at false origin", 0.0), ("Northing at false origin", 0.0)], [-120.0, 35.0], [-2149393.5126428995, 1599660.032831896]),
        ("Oblique Stereographic", r#""semi_major_axis":6377397.155,"inverse_flattening":299.1528128"#, &[("Latitude of natural origin", 52.1561605555556), ("Longitude of natural origin", 5.38763888888889), ("Scale factor at natural origin", 0.9999079), ("False easting", 155000.0), ("False northing", 463000.0)], [5.0, 52.0], [128383.47452664126, 445698.8043061154]),
        ("Oblique Stereographic", r#""semi_major_axis":6377397.155,"inverse_flattening":299.1528128"#, &[("Latitude of natural origin", 52.1561605555556), ("Longitude of natural origin", 5.38763888888889), ("Scale factor at natural origin", 0.9999079), ("False easting", 155000.0), ("False northing", 463000.0)], [6.5, 53.2], [229323.39417033814, 579711.5975776529]),
        ("Hotine Oblique Mercator (variant B)", r#""semi_major_axis":6377397.155,"inverse_flattening":299.1528128"#, &[("Latitude of projection centre", 46.9524055555556), ("Longitude of projection centre", 7.43958333333333), ("Azimuth at projection centre", 90.0), ("Angle from Rectified to Skew Grid", 90.0), ("Scale factor at projection centre", 1.0), ("Easting at projection centre", 2600000.0), ("Northing at projection centre", 1200000.0)], [7.4, 46.9], [2596984.202521673, 1194175.5182895144]),
        ("Hotine Oblique Mercator (variant B)", r#""semi_major_axis":6377397.155,"inverse_flattening":299.1528128"#, &[("Latitude of projection centre", 46.9524055555556), ("Longitude of projection centre", 7.43958333333333), ("Azimuth at projection centre", 90.0), ("Angle from Rectified to Skew Grid", 90.0), ("Scale factor at projection centre", 1.0), ("Easting at projection centre", 2600000.0), ("Northing at projection centre", 1200000.0)], [9.5, 47.5], [2755209.648060532, 1262912.607027531]),
        ("Hotine Oblique Mercator (variant A)", r#""semi_major_axis":6378137,"inverse_flattening":298.257222101"#, &[("Latitude of projection centre", 4.0), ("Longitude of projection centre", 102.25), ("Azimuth at projection centre", 323.025796466667), ("Angle from Rectified to Skew Grid", 323.130102361111), ("Scale factor at projection centre", 0.99984), ("False easting", 804671.0), ("False northing", 0.0)], [102.0, 4.0], [445072.33326358895, 442508.8986183557]),
        ("Hotine Oblique Mercator (variant A)", r#""semi_major_axis":6378137,"inverse_flattening":298.257222101"#, &[("Latitude of projection centre", 4.0), ("Longitude of projection centre", 102.25), ("Azimuth at projection centre", 323.025796466667), ("Angle from Rectified to Skew Grid", 323.130102361111), ("Scale factor at projection centre", 0.99984), ("False easting", 804671.0), ("False northing", 0.0)], [103.5, 2.0], [611504.2087569564, 221172.84639757543]),
        ("Lambert Cylindrical Equal Area", r#""semi_major_axis":6378137,"inverse_flattening":298.257223563"#, &[("Latitude of 1st standard parallel", 30.0), ("Longitude of natural origin", 0.0), ("False easting", 0.0), ("False northing", 0.0)], [139.76, 35.68], [13484922.527865294, 4269756.253587328]),
        ("Lambert Cylindrical Equal Area", r#""semi_major_axis":6378137,"inverse_flattening":298.257223563"#, &[("Latitude of 1st standard parallel", 30.0), ("Longitude of natural origin", 0.0), ("False easting", 0.0), ("False northing", 0.0)], [-60.0, -75.0], [-5789176.81505379, -7089914.145211107]),
        ("Equidistant Cylindrical", r#""semi_major_axis":6378137,"inverse_flattening":298.257223563"#, &[("Latitude of 1st standard parallel", 0.0), ("Longitude of natural origin", 0.0), ("False easting", 0.0), ("False northing", 0.0)], [139.76, 35.68], [15558012.033267912, 3950036.7381267366]),
        ("Equidistant Cylindrical", r#""semi_major_axis":6378137,"inverse_flattening":298.257223563"#, &[("Latitude of 1st standard parallel", 0.0), ("Longitude of natural origin", 0.0), ("False easting", 0.0), ("False northing", 0.0)], [-60.0, -75.0], [-6679169.447596414, -8326937.587280346]),
        ("Krovak (North Orientated)", r#""semi_major_axis":6377397.155,"inverse_flattening":299.1528128"#, &[("Latitude of projection centre", 49.5), ("Longitude of origin", 24.8333333333333), ("Co-latitude of cone axis", 30.2881397527778), ("Latitude of pseudo standard parallel", 78.5), ("Scale factor on pseudo standard parallel", 0.9999), ("False easting", 0.0), ("False northing", 0.0)], [14.42, 50.09], [-742949.430991364, -1042796.9661625588]),
        ("Krovak (North Orientated)", r#""semi_major_axis":6377397.155,"inverse_flattening":299.1528128"#, &[("Latitude of projection centre", 49.5), ("Longitude of origin", 24.8333333333333), ("Co-latitude of cone axis", 30.2881397527778), ("Latitude of pseudo standard parallel", 78.5), ("Scale factor on pseudo standard parallel", 0.9999), ("False easting", 0.0), ("False northing", 0.0)], [18.0, 49.0], [-499258.06054492824, -1192389.1602215304]),
        ("American Polyconic", r#""semi_major_axis":6378137,"inverse_flattening":298.257222101"#, &[("Latitude of natural origin", 0.0), ("Longitude of natural origin", -54.0), ("False easting", 5000000.0), ("False northing", 10000000.0)], [-47.9, -15.8], [5653463.734227156, 8243016.222029742]),
        ("American Polyconic", r#""semi_major_axis":6378137,"inverse_flattening":298.257222101"#, &[("Latitude of natural origin", 0.0), ("Longitude of natural origin", -54.0), ("False easting", 5000000.0), ("False northing", 10000000.0)], [-70.0, 5.0], [3225795.874051436, 10574477.228071121]),
        ("Equidistant Conic", r#""semi_major_axis":6378388,"inverse_flattening":297"#, &[("Latitude of false origin", 30.000000000000004), ("Longitude of false origin", 10.000000000000002), ("Latitude of 1st standard parallel", 43.00000000000001), ("Latitude of 2nd standard parallel", 62.000000000000014), ("Easting at false origin", 0.0), ("Northing at false origin", 0.0)], [10.0, 50.0], [0.0, 2220797.012985132]),
        ("Equidistant Conic", r#""semi_major_axis":6378388,"inverse_flattening":297"#, &[("Latitude of false origin", 30.000000000000004), ("Longitude of false origin", 10.000000000000002), ("Latitude of 1st standard parallel", 43.00000000000001), ("Latitude of 2nd standard parallel", 62.000000000000014), ("Easting at false origin", 0.0), ("Northing at false origin", 0.0)], [30.0, 40.0], [1701013.203128221, 1345410.9010574487]),
        ("Cassini-Soldner", r#""semi_major_axis":6378137,"inverse_flattening":298.257223563"#, &[("Latitude of natural origin", 0.0), ("Longitude of natural origin", 0.0), ("False easting", 0.0), ("False northing", 0.0)], [0.5, 51.5], [34719.988409660495, 5707830.814447506]),
        ("Cassini-Soldner", r#""semi_major_axis":6378137,"inverse_flattening":298.257223563"#, &[("Latitude of natural origin", 0.0), ("Longitude of natural origin", 0.0), ("False easting", 0.0), ("False northing", 0.0)], [-0.8, 10.0], [-87711.40531096116, 1105961.1736498005]),
        ("Lambert Azimuthal Equal Area (Spherical)", r#""semi_major_axis":6378206.4,"semi_minor_axis":6356583.8"#, &[("Latitude of natural origin", 45.0), ("Longitude of natural origin", -100.0), ("False easting", 0.0), ("False northing", 0.0)], [-100.0, 45.0], [0.0, 0.0]),
        ("Lambert Azimuthal Equal Area (Spherical)", r#""semi_major_axis":6378206.4,"semi_minor_axis":6356583.8"#, &[("Latitude of natural origin", 45.0), ("Longitude of natural origin", -100.0), ("False easting", 0.0), ("False northing", 0.0)], [-80.0, 30.0], [1921494.5283289563, -1439433.3752588553]),
        ("Mollweide", r#""semi_major_axis":6378137,"inverse_flattening":298.257223563"#, &[("Longitude of natural origin", 0.0), ("False easting", 0.0), ("False northing", 0.0)], [139.76, 35.68], [12312194.290264571, 4301043.98217482]),
        ("Mollweide", r#""semi_major_axis":6378137,"inverse_flattening":298.257223563"#, &[("Longitude of natural origin", 0.0), ("False easting", 0.0), ("False northing", 0.0)], [-170.0, -80.0], [-5553219.288515829, -8527486.04177697]),
        ("Robinson", r#""semi_major_axis":6378137,"inverse_flattening":298.257223563"#, &[("Longitude of natural origin", 0.0), ("False easting", 0.0), ("False northing", 0.0)], [139.76, 35.68], [12412711.298027338, 3815965.647171651]),
        ("Robinson", r#""semi_major_axis":6378137,"inverse_flattening":298.257223563"#, &[("Longitude of natural origin", 0.0), ("False easting", 0.0), ("False northing", 0.0)], [-170.0, -80.0], [-9978739.279836627, -8102470.441278092]),
        ("Sinusoidal", r#""semi_major_axis":6378137,"inverse_flattening":298.257223563"#, &[("Longitude of natural origin", 0.0), ("False easting", 0.0), ("False northing", 0.0)], [139.76, 35.68], [12651988.357907623, 3950036.7381267366]),
        ("Sinusoidal", r#""semi_major_axis":6378137,"inverse_flattening":298.257223563"#, &[("Longitude of natural origin", 0.0), ("False easting", 0.0), ("False northing", 0.0)], [-170.0, -80.0], [-3296892.539782466, -8885139.87193687]),
        ("Miller Cylindrical", r#""semi_major_axis":6378137,"inverse_flattening":298.257223563"#, &[("Longitude of natural origin", 0.0), ("False easting", 0.0), ("False northing", 0.0)], [139.76, 35.68], [15540620.464457994, 4142532.187346332]),
        ("Miller Cylindrical", r#""semi_major_axis":6378137,"inverse_flattening":298.257223563"#, &[("Longitude of natural origin", 0.0), ("False easting", 0.0), ("False northing", 0.0)], [-170.0, -80.0], [-18903158.83627547, -11674140.641483014]),
        ("Natural Earth", r#""semi_major_axis":6378137,"inverse_flattening":298.257223563"#, &[("Longitude of natural origin", 0.0), ("False easting", 0.0), ("False northing", 0.0)], [139.76, 35.68], [12718279.489365363, 4015900.931179231]),
        ("Natural Earth", r#""semi_major_axis":6378137,"inverse_flattening":298.257223563"#, &[("Longitude of natural origin", 0.0), ("False easting", 0.0), ("False northing", 0.0)], [-170.0, -80.0], [-11143938.433007937, -8527794.77272659]),
        // PROJ 9.9, longitude of origin 10 degrees.
        ("PROJ hammer", WGS84, &[("lon_0", 10.)], [45., 50.], [2745528.2330994336, 5440522.1661157]),
        ("Aitoff", WGS84, &[("Longitude of natural origin", 10.)], [45., 50.], [2842795.638800248, 5633266.669842202]),
        ("Eckert IV", WGS84, &[("Longitude of natural origin", 10.)], [45., 50.], [2790836.6575635956, 6071482.405990218]),
        ("Eckert VI", WGS84, &[("Longitude of natural origin", 10.)], [45., 50.], [2520504.0799059244, 6104019.103998736]),
        ("Gnomonic", WGS84, &[("Longitude of natural origin", 10.), ("Latitude of natural origin", 30.)], [45., 50.], [2808713.640951447, 3037338.3365220423]),
        ("Gnomonic", r#""radius":6378137"#, &[("Longitude of natural origin", 10.), ("Latitude of natural origin", 30.)], [45., 50.], [2802724.2497366173, 3041847.24021666]),
        ("Vertical Perspective", WGS84, &[("Longitude of topocentric origin", 10.), ("Latitude of topocentric origin", 30.), ("Viewpoint height", 35785831.)], [45., 50.], [2285953.7786504226, 2480986.916035027]),
        ("Winkel Tripel", r#""semi_major_axis":6378137,"inverse_flattening":298.257223563"#, &[("Longitude of natural origin", 0.0), ("Latitude of 1st standard parallel", 50.46700000000001), ("False easting", 0.0), ("False northing", 0.0)], [139.76, 35.68], [11475202.282200357, 4480307.6191124115]),
        ("Winkel Tripel", r#""semi_major_axis":6378137,"inverse_flattening":298.257223563"#, &[("Longitude of natural origin", 0.0), ("Latitude of 1st standard parallel", 50.46700000000001), ("False easting", 0.0), ("False northing", 0.0)], [-170.0, -80.0], [-7739491.771480376, -9339079.344355782]),
        ("Orthographic", r#""semi_major_axis":6378137,"inverse_flattening":298.257223563"#, &[("Latitude of natural origin", 35.0), ("Longitude of natural origin", 135.0), ("False easting", 0.0), ("False northing", 0.0)], [139.76, 35.68], [430410.79303808004, 85702.80492914576]),
        ("Orthographic", r#""semi_major_axis":6378137,"inverse_flattening":298.257223563"#, &[("Latitude of natural origin", 35.0), ("Longitude of natural origin", 135.0), ("False easting", 0.0), ("False northing", 0.0)], [100.0, -20.0], [-3439070.466019209, -4572711.385913498]),
    ];
    for &(method, ellipsoid, params, lnglat, xy) in cases {
        let p = Projection::parse(&projected(method, ellipsoid, params)).unwrap();
        let f = p.forward(lnglat[0], lnglat[1]);
        // Cassini-Soldner is EPSG's series, PROJ's exact: they part as λ⁵ (0.2 mm 1° from the meridian).
        let tol = if method == "Cassini-Soldner" { 1e-4 } else { 1e-6 };
        assert!(close(f, xy, tol), "{method}: {lnglat:?} → {f:?}, expected {xy:?}");
        let i = p.inverse(xy).unwrap();
        assert!(close(i, lnglat, 1e-9), "{method}: {xy:?} → {i:?}, expected {lnglat:?}");
    }
    // Outside the outlines of world maps, the far side of a globe and the gap of a cone: no answer.
    let world = |m: &str| Projection::parse(&projected(m, WGS84, &[])).unwrap();
    for m in ["Mollweide", "Robinson", "Sinusoidal", "Natural Earth", "Winkel Tripel"] {
        assert_eq!(world(m).inverse([2.0e7, 1.0e6]), None, "{m}");
        assert!(world(m).inverse([1.0e6, 1.0e6]).is_some(), "{m}");
    }
    let wintri = world("Winkel Tripel");
    // Geometry of the next world copy, which tiles across the antimeridian have, stays off the map.
    for lat in [-60.0, 0.0, 75.0] {
        let [edge, past] = [180.0, 260.0].map(|lng| wintri.forward_continuous(lng, lat)[0]);
        assert!(past > edge, "{lat}");
    }
    // The outline of Winkel tripel is a formula of its own: everything up to it has an answer.
    for lat in (-87..=87).step_by(3) {
        for lng in [-180.0, -179.99, -120.0, 0.0, 120.0, 179.99, 180.0] {
            let xy = wintri.forward(lng, lat as f64);
            let back = wintri.inverse(xy).unwrap_or_else(|| panic!("{lng} {lat}"));
            let turn = (back[0] - lng + 180.0).rem_euclid(360.0) - 180.0;
            assert!(turn.abs() < 1e-6 && (back[1] - lat as f64).abs() < 1e-6, "{lng} {lat}: {back:?}");
            if lng.abs() == 180.0 {
                assert_eq!(wintri.inverse([xy[0] + lng.signum(), xy[1]]), None, "{lng} {lat}");
            }
        }
    }
    let ortho = Projection::parse(&projected("Orthographic", WGS84, &[("Latitude of natural origin", 35.0)])).unwrap();
    assert!(ortho.forward(180.0, -35.0)[0].is_nan());
    assert_eq!(ortho.inverse([7.0e6, 0.0]), None);
    let aea = Projection::parse(&projected(
        "Albers Equal Area",
        WGS84,
        &[("Latitude of 1st standard parallel", 30.0), ("Latitude of 2nd standard parallel", 60.0)],
    ))
    .unwrap();
    let apex = aea.forward(0.0, 90.0);
    assert_eq!(aea.inverse([1e6, apex[1] + 5e6]), None);
}

#[test]
fn world_map_outlines_and_perspective_horizons() {
    for method in ["Hammer", "Aitoff", "Eckert IV", "Eckert VI"] {
        let p = Projection::parse(&projected(method, WGS84, &[])).unwrap();
        for lat in [-89.99, -70., 0., 30., 89.99] {
            for lon in [-180., -120., 0., 95., 180.] {
                let xy = p.forward(lon, lat);
                let [l, b] = p.inverse(xy).unwrap();
                assert!(
                    (b - lat).abs() < 1e-8 && ((l - lon + 180.).rem_euclid(360.) - 180.).abs() < 1e-7,
                    "{method} {lon} {lat} -> {l} {b}"
                );
            }
        }
        let [x, y] = p.forward(180., 45.);
        assert!(p.inverse([x + 1., y]).is_none(), "{method}");
        let [_, pole] = p.forward(0., 90.);
        assert!(p.inverse([0., pole + 1.]).is_none());
        assert!(close(p.inverse([0., pole]).unwrap(), [0., 90.], 1e-8));
    }
    let sphere = r#""radius":6378137"#;
    for ellipsoid in [sphere, WGS84] {
        let p = Projection::parse(&projected("Gnomonic", ellipsoid, &[("Latitude of natural origin", -25.)])).unwrap();
        assert!(p.forward(180., 25.)[0].is_nan());
        assert_eq!(p.center(), [0., -25.]);
        for xy in [[0., 0.], [1e7, 0.], [-1e8, 5e8], [1e9, -1e9]] {
            let [lon, lat] = p.inverse(xy).unwrap();
            assert!(close(p.forward(lon, lat), xy, 1e-3), "{ellipsoid} {xy:?}");
        }
    }
    let perspective = |h, base| {
        Projection::parse(&projected(
            "Vertical Perspective",
            WGS84,
            &[("Viewpoint height", h), ("Ellipsoidal height of topocentric origin", base)],
        ))
    };
    assert!(perspective(0., 0.).is_err());
    assert!(perspective(-1., 0.).is_err());
    assert!(perspective(1e6, 100.).is_err());
    let p = perspective(6378137., 0.).unwrap();
    assert!(p.forward(61., 0.)[0].is_nan());
    let limb = 6378137. / 3f64.sqrt();
    assert!(p.inverse([limb + 1., 0.]).is_none());
    assert!(close(p.inverse([limb, 0.]).unwrap(), [60., 0.], 1e-5));
    assert!(Projection::parse(&projected("PROJ hammer", WGS84, &[("W", 0.8)])).is_err());
}

#[test]
#[ignore = "requires projinfo and proj from PROJ 9.9 or newer"]
fn compare_world_and_perspective_grids_with_proj() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    for def in [
        "+proj=hammer",
        "+proj=aitoff",
        "+proj=eck4",
        "+proj=eck6",
        "+proj=aeqd +guam +lat_0=13",
        "+proj=gnom +lat_0=30",
        "+proj=gnom +lat_0=-90",
        "+proj=gnom +lat_0=0 +R=6371000",
        "+proj=nsper +lat_0=-45 +h=35785831",
        "+proj=nsper +lat_0=90 +h=400000",
    ] {
        let def = format!("{def} +lon_0=10 +x_0=123 +y_0=-456 +ellps=WGS84");
        let crs =
            Command::new("projinfo").args(["-q", "-o", "PROJJSON", &format!("{def} +type=crs")]).output().unwrap();
        assert!(crs.status.success(), "{def}");
        let p = Projection::parse(std::str::from_utf8(&crs.stdout).unwrap()).unwrap();
        let mut cmd = Command::new("proj")
            .args(["-f", "%.12f"])
            .args(def.split_whitespace())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let points: Vec<_> =
            (-175..180).step_by(10).flat_map(|l| (-85..90).step_by(10).map(move |b| [l as f64, b as f64])).collect();
        let mut input = cmd.stdin.take().unwrap();
        // Drain stdout concurrently even on platforms with small pipe buffers.
        let out = std::thread::scope(|scope| {
            let grid = &points;
            scope.spawn(move || {
                for [l, b] in grid {
                    writeln!(input, "{l} {b}").unwrap();
                }
            });
            cmd.wait_with_output().unwrap()
        });
        assert!(out.status.success());
        let text = std::str::from_utf8(&out.stdout).unwrap();
        assert_eq!(text.lines().count(), points.len());
        for (ll, line) in points.into_iter().zip(text.lines()) {
            let actual = p.forward(ll[0], ll[1]);
            if line.starts_with('*') {
                assert!(actual[0].is_nan(), "{def} {ll:?}");
                continue;
            }
            let mut nums = line.split_whitespace().map(|x| x.parse::<f64>().unwrap());
            let xy = [nums.next().unwrap(), nums.next().unwrap()];
            let tol = 1e-6 + 1e-12 * xy[0].abs().max(xy[1].abs());
            assert!(close(actual, xy, tol), "{def} {ll:?} {actual:?} {xy:?}");
            let inverse = p.inverse(xy).unwrap();
            assert!(close(inverse, ll, 1e-8), "{def} {ll:?} {inverse:?}");
        }
    }
}

#[test]
fn ovals_do_not_fold_back_past_their_outline() {
    for name in ["PROJ hammer", "Aitoff", "Winkel Tripel"] {
        let p = Projection::parse(&test_crs::projected(name, test_crs::WGS84, &[])).unwrap();
        for lat in [-80.0, -30.0, 0.0, 45.0, 85.0] {
            for side in [-1.0, 1.0] {
                let x = |lng: f64| side * p.forward_continuous(side * lng, lat)[0];
                let mut last = x(179.0);
                for lng in [180.0, 181.0, 200.0, 270.0, 360.0, 540.0] {
                    assert!(x(lng) > last, "{name} at {lng}, {lat}");
                    last = x(lng);
                }
            }
        }
    }
}

#[test]
fn azimuthal_equidistant_inverts_up_to_its_edge() {
    let edge = std::f64::consts::PI * 6378137.0 * (1.0 - 1.0 / 298.257223563);
    for lat_0 in [0.0, 1e-3, 30.0, 75.0, 90.0] {
        let params = [("Latitude of natural origin", lat_0)];
        let p = Projection::parse(&test_crs::projected("Azimuthal Equidistant", test_crs::WGS84, &params)).unwrap();
        for r in [1.0, 0.5 * edge, 0.99 * edge, edge - 100.0] {
            for k in 0..72 {
                let (s, c) = (k as f64 * 5f64.to_radians()).sin_cos();
                let [lng, lat] = p.inverse([r * s, r * c]).unwrap();
                let q = p.forward(lng, lat);
                assert!((q[0] - r * s).hypot(q[1] - r * c) < 1e-3, "{lat_0} {r} {k}: {q:?}");
            }
        }
        assert!(p.inverse([edge + 1.0, 0.0]).is_none());
    }
}

#[test]
fn azimuthal_equidistant_rows_match_the_exact_geodesics() {
    use geographiclib_rs::InverseGeodesic;
    let (a, f): (f64, f64) = (6378137.0, 1.0 / 298.257223563);
    let el = Ellipsoid::new(a, (f * (2.0 - f)).sqrt());
    let exact = geographiclib_rs::Geodesic::new(a, f);
    for lat_0 in [0.0, 1e-3, 30.0, -45.0, 52.3, 89.0, 90.0, -90.0] {
        let p = super::azimuthal::Aeqd::new(el, lat_0);
        for i in 0..=60 {
            for j in 0..=60 {
                // The whole earth, the origin's surroundings, and those of the antipode.
                for (scale, mid) in [(1.0, [0.0, 0.0]), (1e-5, [0.0, lat_0]), (2e-2, [179.0, -lat_0])] {
                    let lng = mid[0] + (i as f64 * 6.0 - 180.0) * scale;
                    let lat = (mid[1] + (j as f64 * 3.0 - 90.0) * scale).clamp(-90.0, 90.0);
                    let (s, azi, _, _): (f64, f64, f64, f64) = exact.inverse(lat_0, 0.0, lat, lng);
                    let xy = p.forward_row(lng.to_radians().sin_cos(), lat.to_radians().sin_cos());
                    if s >= p.max {
                        assert!(xy[0].is_nan(), "{lat_0}: {lng} {lat}");
                        continue;
                    }
                    let (sin, cos) = azi.to_radians().sin_cos();
                    // At a pole's own point every azimuth is right.
                    assert!((xy[0] - s * sin).hypot(xy[1] - s * cos) < 5e-3, "{lat_0}: {lng} {lat} → {xy:?}");
                }
            }
        }
    }
}

#[test]
fn rows_from_sines_match_the_projection() {
    for spec in [
        "+proj=ortho +lat_0=25 +lon_0=135 +a=6378137 +rf=298.257223563",
        "+proj=ortho +lat_0=-90 +R=6371000",
        "+proj=aeqd +lat_0=44 +lon_0=-61 +a=6378137 +rf=298.257223563",
        "+proj=aeqd +lat_0=90 +R=6371000",
    ] {
        let projection = Projection::from_proj_string(spec).unwrap();
        let cache = super::LatitudeCache::default();
        for (i, j) in (0..=120).flat_map(|i| (-50..=50).map(move |j| (i, j))) {
            let (lng, y) = (j as f64 * 3.7, i as f64 / 120.0);
            let direct = projection.forward_continuous(lng, mercator_lat(y));
            let mut rows = [[lng, y]; 3];
            projection.project_world_rows(&mut rows, &cache);
            for row in rows {
                assert_eq!(direct[0].is_nan(), row[0].is_nan(), "{spec} {lng} {y}");
                assert!(!(super::hypot(direct[0] - row[0], direct[1] - row[1]) > 5e-3), "{spec} {lng} {y}");
            }
        }
    }
}

#[test]
fn azimuthal_equidistant_drawing_inverse_matches_the_exact_geodesics() {
    let b = 6378137.0 * (1.0 - 1.0 / 298.257223563);
    for lat_0 in [0.0, 1e-3, 30.0, -45.0, 52.3, 89.0, 90.0, -90.0] {
        let p =
            Projection::from_proj_string(&format!("+proj=aeqd +lat_0={lat_0} +lon_0=20 +a=6378137 +rf=298.257223563"))
                .unwrap();
        // Around the origin, across the map, on both sides of the switch to `inverse` and past the rim.
        for r in [0.0, 1e-9, 1e-5, 0.01, 0.5, 1.5, 2.5, 2.899, 2.901, 3.1, PI - 1e-4, PI + 1e-6, 4.0] {
            for i in 0..360 {
                let (sin, cos) = (i as f64).to_radians().sin_cos();
                let xy = [r * b * sin, r * b * cos];
                let (exact, fast) = (p.inverse(xy), p.inverse_approx(xy));
                assert_eq!(exact.is_some(), fast.is_some(), "{lat_0} {r} {i}");
                assert_eq!(exact.is_some(), p.has_inverse(xy), "{lat_0} {r} {i}");
                if let (Some(e), Some(f)) = (exact, fast) {
                    // Chord between the two, in units of the radius: longitudes mean nothing at a pole.
                    let v = |[lng, lat]: [f64; 2]| {
                        let ((a, b), (c, d)) = (lng.to_radians().sin_cos(), lat.to_radians().sin_cos());
                        [d * a, d * b, c]
                    };
                    let (e3, f3) = (v(e), v(f));
                    let d = (0..3).map(|k| (e3[k] - f3[k]).powi(2)).sum::<f64>().sqrt() * 6378137.0;
                    assert!(d < 5e-3, "{lat_0} {r} {i}: {d} m");
                }
            }
        }
    }
}

#[test]
fn national_grids_match_their_definitions() {
    // PROJ 9.8.1 with the parameters of the EPSG code, or the example of EPSG Guidance Note 7-2 where PROJ has
    // no such method (variant C) or leaves out a term (Belgium). Those are to 1 cm of rounded angles.
    // Westings and southings are negated.
    let bessel = r#""semi_major_axis":6377397.155,"inverse_flattening":299.1528128"#;
    let grs80 = r#""semi_major_axis":6378137,"inverse_flattening":298.257222101"#;
    let intl = r#""semi_major_axis":6378388,"inverse_flattening":297"#;
    #[rustfmt::skip]
    let cases: &[(&str, &str, &[(&str, f64)], [f64; 2], [f64; 2], f64)] = &[
        // EPSG:2048, 9549, 5513, 31300, 2985, 6247 and ESRI:102037.
        ("Transverse Mercator (South Orientated)", WGS84, &[("Longitude of natural origin", 19.)], [18.5, -33.9], [-46246.67499191615, -3752681.842487887], 1e-6),
        ("Transverse Mercator (South Orientated)", WGS84, &[("Longitude of natural origin", 19.)], [20., -30.], [96488.74806621579, -3320534.4365313267], 1e-6),
        ("Lambert Conic Conformal (1SP variant B)", grs80, &[("Latitude of natural origin", 44.3791666666667), ("Latitude of false origin", 45.1833333333333), ("Longitude of false origin", 6.81666666666667), ("Easting at false origin", 150000.), ("Northing at false origin", 50000.)], [6., 45.2], [85827.29529258815, 52172.31554202217], 1e-6),
        ("Krovak", bessel, &[("Latitude of projection centre", 49.5), ("Longitude of origin", 24.8333333333333), ("Co-latitude of cone axis", 30.2881397527778), ("Latitude of pseudo standard parallel", 78.5), ("Scale factor on pseudo standard parallel", 0.9999)], [14.42, 50.09], [-742949.4309913641, -1042796.9661625588], 1e-6),
        ("Lambert Conic Conformal (2SP Belgium)", intl, &[("Latitude of false origin", 90.), ("Longitude of false origin", 4.35693972222222), ("Latitude of 1st standard parallel", 49.8333333333333), ("Latitude of 2nd standard parallel", 51.1666666666667), ("Easting at false origin", 150000.01256), ("Northing at false origin", 5400088.4378)], [5.807370277777778, 50.6795725], [251763.20, 153034.13], 1e-2),
        ("Polar Stereographic (variant C)", intl, &[("Latitude of standard parallel", -67.), ("Longitude of origin", 140.), ("Easting at false origin", 300000.), ("Northing at false origin", 200000.)], [140.0714, -66.60522777777778], [303169.52, 244055.72], 1e-2),
        ("Colombia Urban", grs80, &[("Latitude of natural origin", 4.68048611111111), ("Longitude of natural origin", -74.1465916666667), ("False easting", 92334.879), ("False northing", 109320.965), ("Projection plane origin height", 2550.)], [-74.25, 4.8], [80859.03296027493, 122543.1742925066], 1e-6),
        ("Orthographic (Spherical)", WGS84, &[("Latitude of natural origin", -90.)], [30., -60.], [1594534.25, 2761814.335408735], 1e-6),
    ];
    for &(method, ellipsoid, params, lnglat, xy, tol) in cases {
        let p = Projection::parse(&projected(method, ellipsoid, params)).unwrap();
        let f = p.forward(lnglat[0], lnglat[1]);
        assert!(close(f, xy, tol), "{method}: {lnglat:?} → {f:?}, expected {xy:?}");
        let i = p.inverse(f).unwrap();
        assert!(close(i, lnglat, 1e-9), "{method}: {f:?} → {i:?}, expected {lnglat:?}");
    }
    // False origins of axes to the west and south turn with them.
    let [m, k] = [
        ("Transverse Mercator (South Orientated)", "Transverse Mercator"),
        ("Lambert Conic Conformal (West Orientated)", "Lambert Conic Conformal (1SP)"),
    ]
    .map(|(turned, plain)| {
        let origin = |x, y| [("Latitude of natural origin", 70.5), ("False easting", x), ("False northing", y)];
        let south = if turned.contains("South") { -1.0 } else { 1.0 };
        let [a, b] = [(turned, origin(100., 7.)), (plain, origin(-100., 7. * south))]
            .map(|(m, o)| Projection::parse(&projected(m, WGS84, &o)).unwrap().forward(2., 71.));
        (a, b)
    });
    assert_eq!(m.0, m.1);
    assert_eq!(k.0, k.1);
    // Michigan scales the ellipsoid, and with it the distances from the apex.
    let michigan = [
        ("Latitude of false origin", 43.3166666666667),
        ("Latitude of 1st standard parallel", 44.1833333333333),
        ("Latitude of 2nd standard parallel", 45.7),
    ];
    let scaled: Vec<_> = michigan.into_iter().chain([("Ellipsoid scaling factor", 1.0000382)]).collect();
    let [a, b] =
        [("Lambert Conic Conformal (2SP Michigan)", &scaled[..]), ("Lambert Conic Conformal (2SP)", &michigan)]
            .map(|(m, o)| Projection::parse(&projected(m, WGS84, o)).unwrap().forward(-2., 45.));
    assert!(close(a, b.map(|v| v * 1.0000382), 1e-6));
}

#[test]
fn guam_spcs_matches_proj() {
    // PROJ 9.9.1 +proj=aeqd +guam, Clarke 1866. Coordinates are in the Guam 1963 datum.
    let p = Projection::parse(&guam()).unwrap();
    for (ll, xy) in [
        ([144.748750705556, 13.4724663527778], [50000., 50000.]),
        ([144.66, 13.28], [40382.68587916051, 28709.67429482734]),
        ([144.79, 13.48], [54466.22116330737, 50833.80862870679]),
        ([144.88, 13.58], [64204.94148798282, 61900.12242298148]),
        ([144.92, 13.62], [68530.97973932727, 66327.99583915324]),
    ] {
        let actual = p.forward(ll[0], ll[1]);
        assert!(close(actual, xy, 1e-6), "{ll:?} → {actual:?}, expected {xy:?}");
        assert!(close(p.inverse(xy).unwrap(), ll, 1e-10));
    }
    for lat in [-90., 90.] {
        let pole = p.forward(145., lat);
        assert_eq!(pole, p.forward(144., lat));
        assert!(close(p.inverse(pole).unwrap(), [144.748750705556, lat], 1e-10));
    }
    assert!(p.inverse([30_000_000., 50_000.]).is_none());
    assert!(p.inverse([50_000., -20_000_000.]).is_none());
}

#[test]
fn colombia_urban_has_one_answer_everywhere() {
    let bogota = &[("Latitude of natural origin", 4.68), ("Projection plane origin height", 2550.)];
    let city = Projection::parse(&projected("Colombia Urban", WGS84, bogota)).unwrap();
    for lat in (-80..=80).step_by(10) {
        for lng in (-180..=180).step_by(15) {
            let [lng, lat] = [lng, lat].map(f64::from);
            let back = city.inverse(city.forward(lng, lat)).unwrap_or_else(|| panic!("{lng} {lat}"));
            let turn = (back[0] - lng + 180.).rem_euclid(360.) - 180.;
            assert!(turn.abs() < 1e-8 && (back[1] - lat).abs() < 1e-8, "{lng} {lat}: {back:?}");
        }
    }
}
