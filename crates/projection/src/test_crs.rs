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

/// Himawari's full disk.
pub fn himawari() -> String {
    projected(
        "Geostationary Satellite (Sweep Y)",
        HIMAWARI,
        &[("Longitude of natural origin", 140.7), ("Satellite Height", 35785863.0)],
    )
}
