/// WGS 84 ellipsoid parameters for PROJJSON.
pub const WGS84: &str = r#""semi_major_axis":6378137,"inverse_flattening":298.257223563"#;
/// GRS 80 ellipsoid parameters for PROJJSON.
pub const GRS80: &str = r#""semi_major_axis":6378137,"inverse_flattening":298.257222101"#;
/// Himawari ellipsoid parameters for PROJJSON.
pub const HIMAWARI: &str = r#""semi_major_axis":6378137,"semi_minor_axis":6356752.3"#;

/// WGS 84 longitude/latitude.
pub fn geographic() -> String {
    format!(r#"{{"type":"GeographicCRS","datum":{{"ellipsoid":{{{WGS84}}}}}}}"#)
}

/// A projected CRS by `method` name, its parameters by EPSG name, in degrees and metres.
pub fn projected(method: &str, ellipsoid: &str, params: &[(&str, f64)]) -> String {
    let params: Vec<String> =
        params.iter().map(|(name, value)| format!(r#"{{"name":"{name}","value":{value}}}"#)).collect();
    format!(
        r#"{{"type":"ProjectedCRS","base_crs":{{"datum":{{"ellipsoid":{{{ellipsoid}}}}}}},"conversion":{{"method":{{"name":"{method}"}},"parameters":[{}]}}}}"#,
        params.join(",")
    )
}

/// Guam 1963 / Guam SPCS (EPSG:3993), without a datum shift.
pub fn guam() -> String {
    projected(
        "Guam Projection",
        r#""semi_major_axis":6378206.4,"semi_minor_axis":6356583.8"#,
        &[
            ("Latitude of natural origin", 13.4724663527778),
            ("Longitude of natural origin", 144.748750705556),
            ("False easting", 50000.),
            ("False northing", 50000.),
        ],
    )
}

/// Himawari's full disk.
pub fn himawari() -> String {
    projected(
        "Geostationary Satellite (Sweep Y)",
        HIMAWARI,
        &[("Longitude of natural origin", 140.7), ("Satellite Height", 35785863.0)],
    )
}
