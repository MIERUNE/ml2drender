//! Resources that arrived but could not be read.

/// Hosts that never take the failures must not grow this without bound.
const MAX_PENDING: usize = 100;

/// A provided resource that the renderer could not read. It draws as if it were empty or missing.
#[derive(Debug, Clone, PartialEq)]
pub struct ResourceFailure {
    pub url: String,
    /// `vector`, `raster`, `raster-dem`, `tilejson`, `geojson`, `image`, `sprite` or `glyphs`.
    pub kind: &'static str,
    pub message: String,
}

impl ResourceFailure {
    fn new(url: &str, kind: &'static str, reason: &str, bytes: &[u8]) -> Self {
        let what = match kind {
            "vector" | "raster" | "raster-dem" => format!("{kind} tile"),
            "tilejson" => "TileJSON".into(),
            "geojson" => "GeoJSON".into(),
            _ => kind.into(),
        };
        // Usually a login or error page served with status 200.
        let markup = bytes.trim_ascii_start().starts_with(b"<");
        let reason = if markup { "the response is an HTML or XML document" } else { reason };
        Self { url: url.to_owned(), kind, message: format!("Could not read {what} {url}: {reason}") }
    }
}

#[derive(Default)]
pub(crate) struct Failures(Vec<ResourceFailure>);

impl Failures {
    pub(crate) fn add(&mut self, url: &str, kind: &'static str, reason: &str, bytes: &[u8]) {
        // Several sources can share a URL.
        if self.0.len() < MAX_PENDING && !self.0.iter().any(|f| f.kind == kind && f.url == url) {
            self.0.push(ResourceFailure::new(url, kind, reason, bytes));
        }
    }

    pub(crate) fn take(&mut self) -> Vec<ResourceFailure> {
        std::mem::take(&mut self.0)
    }
}
