//! Offline PROJJSON definitions from the EPSG Geodetic Parameter Dataset v13.108, © IOGP.
//! See the [EPSG terms of use](https://epsg.org/terms-of-use.html).
//! The renderer itself does not depend on this catalog.
//!
//! ```
//! let json = ml2d_epsg::epsg(32654).unwrap();
//! let utm = ml2d_projection::Projection::parse(&json).unwrap();
//! assert_eq!(utm.forward(141., 0.), [500000., 0.]);
//! ```

mod catalog {
    include!(concat!(env!("OUT_DIR"), "/catalog.rs"));
}

/// Available EPSG codes in ascending order.
pub const EPSG_CODES: &[u32] = catalog::CODES;

/// Assemble the PROJJSON of one CRS, or return `None` for a code outside this catalog.
/// The definition supplies neither a tile grid nor a datum transformation.
pub fn epsg(code: u32) -> Option<String> {
    let index = EPSG_CODES.binary_search(&code).ok()?;
    let start = catalog::STARTS[index] as usize;
    let end = catalog::STARTS[index + 1] as usize;
    let mut json = String::with_capacity(catalog::LENGTHS[index] as usize);
    for &id in &catalog::INDICES[start..end] {
        let i = usize::from(id);
        json.push_str(&catalog::TEXT[catalog::OFFSETS[i] as usize..catalog::OFFSETS[i + 1] as usize]);
    }
    Some(json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_definition_has_its_code_and_is_readable() {
        let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
        assert_eq!(EPSG_CODES.len(), catalog::LENGTHS.len());
        assert_eq!(EPSG_CODES.len() + 1, catalog::STARTS.len());
        assert!(EPSG_CODES.array_windows().all(|[a, b]| a < b));
        for (&code, &len) in EPSG_CODES.iter().zip(catalog::LENGTHS) {
            let json = epsg(code).unwrap();
            assert_eq!(json.len(), len as usize);
            let crs: serde_json::Value = serde_json::from_str(&json).unwrap();
            let source = std::fs::read(data.join(format!("{code}.json"))).unwrap();
            assert_eq!(crs, serde_json::from_slice::<serde_json::Value>(&source).unwrap(), "EPSG:{code}");
            assert_eq!(crs["id"], serde_json::json!({"authority":"EPSG", "code":code}));
            ml2d_projection::Projection::parse(&json).unwrap();
        }
        for code in [0, 999999, u32::MAX] {
            assert!(epsg(code).is_none());
        }
    }
}
