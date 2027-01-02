//! Property tests grouped by the invariant under test.

mod bands;
mod delivery;
mod drawn_once;
mod reuse;
mod updates;

mod filters;
mod frames;
mod geojson;
mod geometry;
mod mvt;
mod projection;
mod raster;
mod symmetry;

use proptest::prelude::ProptestConfig;

/// `PROPTEST_CASES` scales every suite relative to the default of 256, keeping slow suites smaller.
pub(crate) fn cases(default: u32) -> ProptestConfig {
    let scale = std::env::var("PROPTEST_CASES").ok().and_then(|n| n.parse::<u32>().ok()).unwrap_or(256);
    ProptestConfig { cases: (default * scale).div_ceil(256), ..Default::default() }
}
