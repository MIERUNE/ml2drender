#![no_main]
//! A PROJJSON document, optionally preceded by two little-endian f64 coordinates.
use ml2d_projection::{LatitudeCache, Projection};

#[unsafe(no_mangle)]
pub extern "C" fn LLVMFuzzerTestOneInput(data: *const u8, size: usize) -> i32 {
    if size == 0 {
        return -1;
    }
    // SAFETY: libFuzzer supplies a readable buffer for this call.
    let bytes = unsafe { std::slice::from_raw_parts(data, size) };
    let (point, json) = if bytes.get(16) == Some(&b'{') && bytes[0] != b'{' {
        let number = |i| f64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
        ([number(0), number(8)], &bytes[16..])
    } else {
        ([139.7, 35.6], bytes)
    };
    let Ok(text) = std::str::from_utf8(json) else { return -1 };
    let Ok(crs) = Projection::parse(text) else { return -1 };
    let cache = LatitudeCache::default();
    for [lng, lat] in [point, [0., 0.], [-180., -90.], [180., 90.], crs.center()] {
        if !lng.is_finite() || !lat.is_finite() {
            continue;
        }
        let _ = crs.inverse([lng, lat]);
        let (lng, lat) = (lng % 360., lat.clamp(-90., 90.));
        for xy in [crs.forward(lng, lat), crs.forward_continuous(lng, lat)] {
            if xy.iter().all(|x| x.is_finite()) {
                let _ = (crs.inverse(xy), crs.inverse_approx(xy), crs.has_inverse(xy));
            }
        }
        let mut rows = [[lng, 0.], [lng, 0.5], [lng, 1.], [lng, 0.5]];
        crs.project_world_rows(&mut rows, &cache);
    }
    0
}
