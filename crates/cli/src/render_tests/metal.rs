//! Metal never enters the upstream candidate set. Only bundled captures
//! for reviewed cases can qualify for the separate local quality check.
use super::{decode_png, pixelmatch, quality, write_report};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    commit: String,
    version: String,
    style_spec: String,
    chrome: String,
    renderer: String,
    missing_glyphs: Vec<String>,
    cases: BTreeSet<String>,
}

pub(super) struct Metal {
    dir: PathBuf,
    bundled: bool,
    reports: PathBuf,
    manifest: Manifest,
    rows: Mutex<BTreeMap<String, Row>>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Row {
    Measured { upstream_px: usize, metal_px: usize, metal_rmse: f64, rgba_px: usize, metal_vs_upstream_px: usize },
    Unavailable { error: &'static str },
}

impl Row {
    fn measure([w, h]: [usize; 2], actual: &[u8], metal: &[u8], upstream: (usize, &[u8]), threshold: f64) -> Self {
        let metrics = pixelmatch::measure(actual, metal, w, h, threshold);
        let rgba_px = actual.as_chunks::<4>().0.iter().zip(metal.as_chunks::<4>().0).filter(|(a, b)| a != b).count();
        Self::Measured {
            upstream_px: upstream.0,
            metal_px: metrics.mismatches,
            metal_rmse: metrics.rmse(w * h),
            rgba_px,
            metal_vs_upstream_px: pixelmatch::count(metal, upstream.1, w, h, threshold),
        }
    }
}

impl Metal {
    pub(super) fn load(root: &Path, reports: &Path, filter: Option<&str>) -> Result<Self, String> {
        let custom = std::env::var_os("ML2D_METAL_DIR").filter(|dir| !dir.is_empty()).map(PathBuf::from);
        let bundled = custom.is_none();
        let dir = custom.unwrap_or_else(|| crate::test_data().join("gl-js-metal"));
        let bytes = fs::read(dir.join("manifest.json")).map_err(|e| format!("Cannot read Metal manifest ({e})"))?;
        let mut manifest: Manifest =
            serde_json::from_slice(&bytes).map_err(|e| format!("Invalid Metal manifest ({e})"))?;
        let versions =
            fs::read_to_string(root.join("fixtures/VERSION")).map_err(|e| format!("Missing fixture version ({e})"))?;
        manifest.validate(&versions)?;
        manifest.cases.retain(|id| filter.is_none_or(|f| id.contains(f)));
        Ok(Self { dir, bundled, reports: reports.join("metal"), manifest, rows: Mutex::default() })
    }

    pub(super) fn matches(&self, policy: &quality::Policy) -> BTreeSet<String> {
        let mut matches = BTreeSet::new();
        if self.bundled {
            for (id, row) in self.rows.lock().unwrap().iter() {
                if let Row::Measured { upstream_px, metal_px, metal_rmse, .. } = row
                    && policy.accepts_metal(id, *upstream_px, *metal_px, *metal_rmse)
                {
                    matches.insert(id.clone());
                }
            }
        }
        matches
    }

    pub(super) fn compare(
        &self,
        id: &str,
        [w, h]: [usize; 2],
        actual: &[u8],
        upstream: (usize, &[u8]),
        threshold: f64,
    ) {
        if !self.manifest.cases.contains(id) {
            return;
        }
        let row = match decode_png(&self.dir.join(id).join("metal.png")) {
            None => Row::Unavailable { error: "Missing or invalid PNG" },
            Some((mw, mh, _)) if (mw, mh) != (w, h) => Row::Unavailable { error: "Image dimensions differ" },
            Some((_, _, metal)) => {
                write_report(&self.reports.join(id), w, h, actual, &metal, threshold);
                Row::measure([w, h], actual, &metal, upstream, threshold)
            }
        };
        self.rows.lock().unwrap().insert(id.to_owned(), row);
    }

    fn report(self, md: &mut String) -> serde_json::Value {
        let mut rows = self.rows.into_inner().unwrap();
        if !self.manifest.cases.is_empty() {
            write!(
                md,
                "\n### GL JS / Metal · {}\n\nGL JS {} · {} · {}\n\n",
                if self.bundled { "bundled references" } else { "diagnostic only" },
                self.manifest.version,
                self.manifest.chrome,
                self.manifest.renderer
            )
            .unwrap();
            md.push_str("Pixelmatch uses the fixture threshold. Both upstream columns use the same official image selected by the runner. RGBA counts every changed pixel, including antialiasing.\n\n");
            md.push_str("| Fixture | vs upstream (px) | vs Metal (px) | Metal HyAB RMSE | Metal RGBA (px) | Metal vs upstream (px) |\n|---|---:|---:|---:|---:|---:|\n");
            for id in &self.manifest.cases {
                let row = rows.entry(id.clone()).or_insert(Row::Unavailable { error: "No rendered comparison" });
                match row {
                    Row::Measured { upstream_px, metal_px, metal_rmse, rgba_px, metal_vs_upstream_px } => writeln!(
                        md,
                        "| `{id}` | {upstream_px} | {metal_px} | {metal_rmse:.6} | {rgba_px} | {metal_vs_upstream_px} |"
                    )
                    .unwrap(),
                    Row::Unavailable { error } => writeln!(md, "| `{id}` | — | {error} | — | — | — |").unwrap(),
                }
            }
        }
        json!({"capture": self.manifest, "cases": rows})
    }
}

impl Manifest {
    fn validate(&self, versions: &str) -> Result<(), String> {
        if !self.renderer.contains("ANGLE Metal Renderer") || self.renderer.contains("SwiftShader") {
            return Err("Capture was not made with ANGLE Metal".to_owned());
        }
        if !versions.lines().any(|v| v.strip_prefix("maplibre-gl-js ") == Some(&self.commit)) {
            return Err("GL JS commit differs from the installed fixtures".to_owned());
        }
        Ok(())
    }
}

pub(super) fn report(metal: Result<Metal, String>, out: &Path, md: &mut String) {
    let data = match metal {
        Ok(metal) => metal.report(md),
        Err(error) => {
            writeln!(md, "\n### GL JS / Metal · diagnostic only\n\nUnavailable. {error}").unwrap();
            json!({"error": error})
        }
    };
    fs::write(out.join("metal.json"), serde_json::to_string_pretty(&data).unwrap()).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference() -> Manifest {
        serde_json::from_str(include_str!("../../tests/gl-js-metal/manifest.json")).unwrap()
    }

    #[test]
    fn captures_are_readable_and_only_metal_is_accepted() {
        let mut manifest = reference();
        let version = format!("maplibre-gl-js {}\n", manifest.commit);
        assert!(manifest.validate(&version).is_ok());
        assert!(manifest.validate("maplibre-gl-js another-revision").is_err());
        manifest.renderer = "ANGLE (SwiftShader)".to_owned();
        assert!(manifest.validate(&version).is_err());
        let dir = crate::test_data().join("gl-js-metal");
        assert!(!manifest.cases.is_empty());
        for id in manifest.cases {
            assert!(decode_png(&dir.join(&id).join("metal.png")).is_some(), "{id}");
        }
    }

    #[test]
    fn matching_metal_does_not_erase_a_one_pixel_upstream_mismatch() {
        let black = [0, 0, 0, 255];
        let white = [255; 4];
        let row = json!(Row::measure([1, 1], &black, &black, (1, &white), 0.1285));
        assert_eq!(row["upstream_px"], 1);
        assert_eq!(row["metal_px"], 0);
        assert_eq!(row["metal_vs_upstream_px"], 1);
        assert_eq!(row["rgba_px"], 0);
        assert_eq!(row["metal_rmse"], 0.0);
    }

    #[test]
    fn only_bundled_measured_and_reviewed_cases_qualify() {
        let mut metal = Metal {
            dir: PathBuf::new(),
            bundled: true,
            reports: PathBuf::new(),
            manifest: reference(),
            rows: Mutex::default(),
        };
        let policy = quality::Policy::load();
        let reviewed = "text-field/formatted-images".to_owned();
        for id in [&reviewed[..], "icon-text-fit/image-in-text"] {
            metal
                .rows
                .get_mut()
                .unwrap()
                .insert(id.into(), Row::measure([1, 1], &[0; 4], &[0; 4], (1, &[255; 4]), 0.1285));
        }
        assert_eq!(metal.matches(&policy), BTreeSet::from([reviewed.clone()]));
        metal.bundled = false;
        assert!(metal.matches(&policy).is_empty());
        metal.bundled = true;
        metal.rows.get_mut().unwrap().insert(reviewed, Row::Unavailable { error: "missing" });
        assert!(metal.matches(&policy).is_empty());
    }

    #[test]
    fn subthreshold_changes_are_visible_in_hyab_and_rgba() {
        let white = [255; 4];
        let row = json!(Row::measure([1, 1], &white, &[254, 255, 255, 255], (0, &white), 0.1285));
        assert_eq!(row["metal_px"], 0);
        assert_eq!(row["rgba_px"], 1);
        assert!(row["metal_rmse"].as_f64().unwrap() > 0.);
    }
}
