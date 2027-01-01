//! Map PROJJSON conversion methods and parameters to the keys used by the projection constructors.

use super::{Error, unsupported};
use serde_json::Value as J;

/// An EPSG conversion method: code, name, PROJ name, parameters as (code, PROJ key).
type MethodDef = (u64, &'static str, &'static str, &'static [(u64, &'static str)]);

const CYLINDRICAL: &[(u64, &str)] = &[(8801, "lat_0"), (8823, "lat_ts"), (8802, "lon_0"), (8806, "x_0"), (8807, "y_0")];

const WORLD: &[(u64, &str)] = &[(8802, "lon_0"), (8806, "x_0"), (8807, "y_0")];

const KROVAK: &[(u64, &str)] =
    &[(8811, "lat_0"), (8833, "lon_0"), (1036, "alpha"), (8818, "lat_ts"), (8819, "k_0"), (8806, "x_0"), (8807, "y_0")];

const METHODS: &[MethodDef] = &[
    (
        9838,
        "Vertical Perspective",
        "nsper",
        &[(8834, "lat_0"), (8835, "lon_0"), (8836, "h_0"), (8840, "h"), (8806, "x_0"), (8807, "y_0")],
    ),
    (
        9807,
        "Transverse Mercator",
        "tmerc",
        &[(8801, "lat_0"), (8802, "lon_0"), (8805, "k_0"), (8806, "x_0"), (8807, "y_0")],
    ),
    (
        9804,
        "Mercator (variant A)",
        "merc",
        &[(8801, "lat_0"), (8802, "lon_0"), (8805, "k_0"), (8806, "x_0"), (8807, "y_0")],
    ),
    (9805, "Mercator (variant B)", "merc", &[(8823, "lat_ts"), (8802, "lon_0"), (8806, "x_0"), (8807, "y_0")]),
    (
        1044,
        "Mercator (variant C)",
        "merc +variant_c",
        &[(8823, "lat_ts"), (8821, "lat_0"), (8822, "lon_0"), (8826, "x_0"), (8827, "y_0")],
    ),
    (
        1024,
        "Popular Visualisation Pseudo Mercator",
        "webmerc",
        &[(8801, "lat_0"), (8802, "lon_0"), (8806, "x_0"), (8807, "y_0")],
    ),
    (
        9801,
        "Lambert Conic Conformal (1SP)",
        "lcc",
        &[(8801, "lat_0"), (8802, "lon_0"), (8805, "k_0"), (8806, "x_0"), (8807, "y_0")],
    ),
    (
        9802,
        "Lambert Conic Conformal (2SP)",
        "lcc",
        &[(8821, "lat_0"), (8822, "lon_0"), (8823, "lat_1"), (8824, "lat_2"), (8826, "x_0"), (8827, "y_0")],
    ),
    (9820, "Lambert Azimuthal Equal Area", "laea", &[(8801, "lat_0"), (8802, "lon_0"), (8806, "x_0"), (8807, "y_0")]),
    (
        9810,
        "Polar Stereographic (variant A)",
        "stere",
        &[(8801, "lat_0"), (8802, "lon_0"), (8805, "k_0"), (8806, "x_0"), (8807, "y_0")],
    ),
    (
        9829,
        "Polar Stereographic (variant B)",
        "stere",
        &[(8832, "lat_ts"), (8833, "lon_0"), (8806, "x_0"), (8807, "y_0")],
    ),
    (1078, "Equal Earth", "eqearth", &[(8802, "lon_0"), (8806, "x_0"), (8807, "y_0")]),
    (
        9822,
        "Albers Equal Area",
        "aea",
        &[(8821, "lat_0"), (8822, "lon_0"), (8823, "lat_1"), (8824, "lat_2"), (8826, "x_0"), (8827, "y_0")],
    ),
    (
        9809,
        "Oblique Stereographic",
        "sterea",
        &[(8801, "lat_0"), (8802, "lon_0"), (8805, "k_0"), (8806, "x_0"), (8807, "y_0")],
    ),
    (
        9812,
        "Hotine Oblique Mercator (variant A)",
        "omerc +no_uoff",
        &[
            (8811, "lat_0"),
            (8812, "lonc"),
            (8813, "alpha"),
            (8814, "gamma"),
            (8815, "k_0"),
            (8806, "x_0"),
            (8807, "y_0"),
        ],
    ),
    (
        9815,
        "Hotine Oblique Mercator (variant B)",
        "omerc",
        &[
            (8811, "lat_0"),
            (8812, "lonc"),
            (8813, "alpha"),
            (8814, "gamma"),
            (8815, "k_0"),
            (8816, "x_0"),
            (8817, "y_0"),
        ],
    ),
    (1028, "Equidistant Cylindrical", "eqc", CYLINDRICAL),
    (1029, "Equidistant Cylindrical (Spherical)", "eqc +R_A", CYLINDRICAL),
    (1125, "Azimuthal Equidistant", "aeqd", &[(8801, "lat_0"), (8802, "lon_0"), (8806, "x_0"), (8807, "y_0")]),
    (9831, "Guam Projection", "aeqd +guam", &[(8801, "lat_0"), (8802, "lon_0"), (8806, "x_0"), (8807, "y_0")]),
    (9840, "Orthographic", "ortho", &[(8801, "lat_0"), (8802, "lon_0"), (8806, "x_0"), (8807, "y_0")]),
    (1041, "Krovak (North Orientated)", "krovak", KROVAK),
    (9806, "Cassini-Soldner", "cass", &[(8801, "lat_0"), (8802, "lon_0"), (8806, "x_0"), (8807, "y_0")]),
    (
        1027,
        "Lambert Azimuthal Equal Area (Spherical)",
        "laea +R_A",
        &[(8801, "lat_0"), (8802, "lon_0"), (8806, "x_0"), (8807, "y_0")],
    ),
    (
        1119,
        "Equidistant Conic",
        "eqdc",
        &[(8821, "lat_0"), (8822, "lon_0"), (8823, "lat_1"), (8824, "lat_2"), (8826, "x_0"), (8827, "y_0")],
    ),
    (9818, "American Polyconic", "poly", &[(8801, "lat_0"), (8802, "lon_0"), (8806, "x_0"), (8807, "y_0")]),
    (9835, "Lambert Cylindrical Equal Area", "cea", CYLINDRICAL),
    (9834, "Lambert Cylindrical Equal Area (Spherical)", "cea +R_A", CYLINDRICAL),
    (9823, "Equidistant Cylindrical (Spherical)", "eqc", CYLINDRICAL),
    (
        9808,
        "Transverse Mercator (South Orientated)",
        "tmerc +west +south",
        &[(8801, "lat_0"), (8802, "lon_0"), (8805, "k_0"), (8806, "x_0"), (8807, "y_0")],
    ),
    (
        1111,
        "Transverse Mercator 3D",
        "tmerc",
        &[(8801, "lat_0"), (8802, "lon_0"), (8805, "k_0"), (8806, "x_0"), (8807, "y_0")],
    ),
    (
        9826,
        "Lambert Conic Conformal (West Orientated)",
        "lcc +west",
        &[(8801, "lat_0"), (8802, "lon_0"), (8805, "k_0"), (8806, "x_0"), (8807, "y_0")],
    ),
    (
        1102,
        "Lambert Conic Conformal (1SP variant B)",
        "lcc",
        &[(8801, "lat_1"), (8805, "k_0"), (8821, "lat_0"), (8822, "lon_0"), (8826, "x_0"), (8827, "y_0")],
    ),
    (
        9803,
        "Lambert Conic Conformal (2SP Belgium)",
        "lcc +belgium",
        &[(8821, "lat_0"), (8822, "lon_0"), (8823, "lat_1"), (8824, "lat_2"), (8826, "x_0"), (8827, "y_0")],
    ),
    (
        1051,
        "Lambert Conic Conformal (2SP Michigan)",
        "lcc",
        &[
            (8821, "lat_0"),
            (8822, "lon_0"),
            (8823, "lat_1"),
            (8824, "lat_2"),
            (8826, "x_0"),
            (8827, "y_0"),
            (1038, "k_0"),
        ],
    ),
    (
        9830,
        "Polar Stereographic (variant C)",
        "stere +variant_c",
        &[(8832, "lat_ts"), (8833, "lon_0"), (8826, "x_0"), (8827, "y_0")],
    ),
    (9819, "Krovak", "krovak +west +south", KROVAK),
    (
        1052,
        "Colombia Urban",
        "col_urban",
        &[(8801, "lat_0"), (8802, "lon_0"), (8806, "x_0"), (8807, "y_0"), (1039, "h_0")],
    ),
    (0, "Orthographic (Spherical)", "ortho +sphere", &[(8801, "lat_0"), (8802, "lon_0"), (8806, "x_0"), (8807, "y_0")]),
    // Esri's name of the Hammer projection, with its own names of the parameters.
    (0, "Hammer_Aitoff", "hammer", WORLD),
    // PROJ's own methods and parameters, without EPSG codes (0: matched by name).
    (0, "Gnomonic", "gnom", &[(8801, "lat_0"), (8802, "lon_0"), (8806, "x_0"), (8807, "y_0")]),
    (0, "PROJ hammer", "hammer", &[(0, "lon_0"), (0, "x_0"), (0, "y_0"), (0, "W"), (0, "M")]),
    (0, "Hammer", "hammer", WORLD),
    (0, "Aitoff", "aitoff", WORLD),
    (0, "Eckert IV", "eck4", WORLD),
    (0, "Eckert VI", "eck6", WORLD),
    (0, "Mollweide", "moll", WORLD),
    (0, "Robinson", "robin", WORLD),
    (0, "Sinusoidal", "sinu", WORLD),
    (0, "Natural Earth", "natearth", WORLD),
    (0, "Miller Cylindrical", "mill +R_A", WORLD),
    (0, "Winkel Tripel", "wintri", &[(8802, "lon_0"), (8823, "lat_1"), (8806, "x_0"), (8807, "y_0")]),
    (
        0,
        "Geostationary Satellite (Sweep X)",
        "geos +sweep=x",
        &[(8801, "lat_0"), (8802, "lon_0"), (0, "h"), (8806, "x_0"), (8807, "y_0")],
    ),
    (
        0,
        "Geostationary Satellite (Sweep Y)",
        "geos +sweep=y",
        &[(8801, "lat_0"), (8802, "lon_0"), (0, "h"), (8806, "x_0"), (8807, "y_0")],
    ),
];

/// EPSG parameter names, for parameters without an `id`.
const PARAMETER_NAMES: &[(u64, &str)] = &[
    (8801, "Latitude of natural origin"),
    (8802, "Longitude of natural origin"),
    (8805, "Scale factor at natural origin"),
    (8806, "False easting"),
    (8807, "False northing"),
    (8811, "Latitude of projection centre"),
    (8812, "Longitude of projection centre"),
    (8813, "Azimuth at projection centre"),
    (8813, "Azimuth of initial line"),
    (8814, "Angle from Rectified to Skew Grid"),
    (8815, "Scale factor at projection centre"),
    (8815, "Scale factor on initial line"),
    (8816, "Easting at projection centre"),
    (8817, "Northing at projection centre"),
    (8818, "Latitude of pseudo standard parallel"),
    (8819, "Scale factor on pseudo standard parallel"),
    (1036, "Co-latitude of cone axis"),
    (8821, "Latitude of false origin"),
    (8822, "Longitude of false origin"),
    (8823, "Latitude of 1st standard parallel"),
    (8824, "Latitude of 2nd standard parallel"),
    (8826, "Easting at false origin"),
    (8827, "Northing at false origin"),
    (8832, "Latitude of standard parallel"),
    (8833, "Longitude of origin"),
    (8834, "Latitude of topocentric origin"),
    (8835, "Longitude of topocentric origin"),
    (8836, "Ellipsoidal height of topocentric origin"),
    (8840, "Viewpoint height"),
    (1038, "Ellipsoid scaling factor"),
    (1039, "Projection plane origin height"),
    (8802, "Central_Meridian"),
    (8806, "False_Easting"),
    (8807, "False_Northing"),
    (0, "Satellite Height"),
];

/// A PROJJSON value in its `unit` as degrees (angles) or metres (lengths).
fn in_unit(value: f64, unit: &J) -> Result<f64, Error> {
    Ok(match unit {
        J::Null => value,
        J::String(u) if matches!(u.as_str(), "degree" | "metre" | "unity") => value,
        u if u["type"] == "AngularUnit" => (value * u["conversion_factor"].as_f64().unwrap_or(f64::NAN)).to_degrees(),
        u if u["conversion_factor"].is_f64() || u["conversion_factor"].is_u64() => {
            value * u["conversion_factor"].as_f64().unwrap_or(1.0)
        }
        u => return Err(unsupported(format!("unit {u}"))),
    })
}

/// Unwrap a `BoundCRS` (ignoring its datum shift) or `CompoundCRS` (keeping its horizontal part)
/// to reach the underlying geographic or projected CRS JSON object.
pub(super) fn unwrap_crs(mut crs: &J) -> &J {
    loop {
        crs = match crs["type"].as_str() {
            Some("BoundCRS") => &crs["source_crs"],
            Some("CompoundCRS") => &crs["components"][0],
            _ => return crs,
        };
    }
}

/// Whether the PROJJSON's first horizontal coordinate axis points north or south.
pub(super) fn northing_first(projjson: &str) -> bool {
    let Ok(crs) = projjson.parse::<J>() else {
        return false;
    };
    matches!(unwrap_crs(&crs)["coordinate_system"]["axis"][0]["direction"].as_str(), Some("north" | "south"))
}

/// A PROJJSON geographic or projected CRS as the PROJ string `Projection::from_proj_string` takes.
/// Of a bound CRS, its source CRS (the datum shift is ignored); of a compound CRS, its horizontal
/// part.
pub(super) fn proj_string(crs: &J) -> Result<String, Error> {
    let crs = unwrap_crs(crs);
    let (base, conversion) = match crs["type"].as_str() {
        Some("GeographicCRS") => (crs, None),
        Some("ProjectedCRS") => (&crs["base_crs"], Some(&crs["conversion"])),
        t => {
            return Err(unsupported(format!("PROJJSON type {}", t.unwrap_or("(none)"))));
        }
    };
    let datum = if base["datum"].is_object() { &base["datum"] } else { &base["datum_ensemble"] };
    let pm = match &datum["prime_meridian"]["longitude"] {
        J::Null => 0.0,
        J::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        l => in_unit(l["value"].as_f64().unwrap_or(f64::NAN), &l["unit"])?,
    };
    let el = &datum["ellipsoid"];
    // Lengths in metres, or with their unit.
    let len = |v: &J| v.as_f64().or_else(|| in_unit(v["value"].as_f64()?, &v["unit"]).ok());
    let ellipsoid = match (
        len(&el["radius"]),
        len(&el["semi_major_axis"]),
        el["inverse_flattening"].as_f64(),
        len(&el["semi_minor_axis"]),
    ) {
        (Some(r), ..) => format!("+R={r}"),
        (_, Some(a), Some(rf), _) => format!("+a={a} +rf={rf}"),
        (_, Some(a), _, Some(b)) => format!("+a={a} +b={b}"),
        _ => return Err(unsupported("PROJJSON without an ellipsoid")),
    };
    let Some(conversion) = conversion else {
        // ponytail: geographic longitudes are taken as from Greenwich, in degrees; a CRS that
        // measures them otherwise (e.g. NTF (Paris), in grads) is refused.
        if pm != 0.0 {
            return Err(unsupported("geographic CRS with a prime meridian other than Greenwich"));
        }
        return Ok(format!("+proj=longlat {ellipsoid}"));
    };
    // Metres per unit of the axes, which share it.
    let mut to_meter = None;
    for axis in crs["coordinate_system"]["axis"].as_array().into_iter().flatten() {
        let unit = &axis["unit"];
        let f = if unit.is_null() || unit == "metre" { Some(1.0) } else { unit["conversion_factor"].as_f64() };
        match (f, to_meter) {
            (Some(f), None) => to_meter = Some(f),
            (Some(f), Some(t)) if f == t => {}
            _ => return Err(unsupported(format!("axis unit {unit}"))),
        }
    }
    let method = &conversion["method"];
    let name = method["name"].as_str().unwrap_or_default();
    let &(_, _, proj, keys) = METHODS
        .iter()
        .find(|m| method["id"]["code"].as_u64().filter(|_| m.0 != 0).map_or(m.1 == name, |c| c == m.0))
        .ok_or_else(|| unsupported(format!("conversion method {name}")))?;
    let mut out = format!("+proj={proj} {ellipsoid}");
    if pm != 0.0 {
        out += &format!(" +pm={pm}");
    }
    if let Some(f) = to_meter.filter(|&f| f != 1.0) {
        out += &format!(" +to_meter={f}");
    }
    for p in conversion["parameters"].as_array().into_iter().flatten() {
        let pname = p["name"].as_str().unwrap_or_default();
        let code = p["id"]["code"].as_u64().or_else(|| PARAMETER_NAMES.iter().find(|n| n.1 == pname).map(|n| n.0));
        let key = keys
            .iter()
            // Generic PROJJSON conversions use the PROJ keys verbatim.
            .find(|k| if name == "PROJ hammer" { k.1 == pname } else { Some(k.0) == code })
            .ok_or_else(|| unsupported(format!("parameter {pname} of {name}")))?
            .1;
        let value = p["value"].as_f64().ok_or_else(|| unsupported(format!("parameter {pname}")))?;
        out += &format!(" +{key}={}", in_unit(value, &p["unit"])?);
    }
    Ok(out)
}
