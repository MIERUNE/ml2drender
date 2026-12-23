//! Optional comparison with GL JS captures made on Metal (`scripts/capture-metal.mjs`).
//! The captures are not checked in: set `ML2D_METAL_DIR` to a capture directory.
//! They never enter the upstream candidate set or the quality policy.
use super::{decode_png, pixelmatch, write_report};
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
    reports: PathBuf,
    manifest: Manifest,
    rows: Mutex<BTreeMap<String, Row>>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Row {
    Measured {
        upstream_px: usize,
        metal_px: usize,
        metal_rmse: f64,
        rgba_px: usize,
        metal_vs_upstream_px: usize,
        shared_upstream_px: usize,
    },
    Unavailable {
        error: &'static str,
    },
}

impl Row {
    fn measure([w, h]: [usize; 2], actual: &[u8], metal: &[u8], upstream: (usize, &[u8]), threshold: f64) -> Self {
        let metrics = pixelmatch::measure(actual, metal, w, h, threshold);
        let rgba_px = actual.as_chunks::<4>().0.iter().zip(metal.as_chunks::<4>().0).filter(|(a, b)| a != b).count();
        let (metal_vs_upstream_px, shared_upstream_px) = if upstream.0 == 0 {
            (pixelmatch::count(metal, upstream.1, w, h, threshold), 0)
        } else {
            pixelmatch::count_overlap(actual, metal, upstream.1, w, h, threshold)
        };
        Self::Measured {
            upstream_px: upstream.0,
            metal_px: metrics.mismatches,
            metal_rmse: metrics.rmse(w * h),
            rgba_px,
            metal_vs_upstream_px,
            shared_upstream_px,
        }
    }
}

impl Metal {
    /// `None` unless `ML2D_METAL_DIR` names a capture directory.
    pub(super) fn load(
        dir: Option<PathBuf>,
        root: &Path,
        reports: &Path,
        filter: Option<&str>,
    ) -> Option<Result<Self, String>> {
        dir.filter(|dir| !dir.as_os_str().is_empty()).map(|dir| Self::load_from(dir, root, reports, filter))
    }

    fn load_from(dir: PathBuf, root: &Path, reports: &Path, filter: Option<&str>) -> Result<Self, String> {
        let bytes = fs::read(dir.join("manifest.json")).map_err(|e| format!("Cannot read Metal manifest ({e})"))?;
        let mut manifest: Manifest =
            serde_json::from_slice(&bytes).map_err(|e| format!("Invalid Metal manifest ({e})"))?;
        let versions =
            fs::read_to_string(root.join("fixtures/VERSION")).map_err(|e| format!("Missing fixture version ({e})"))?;
        manifest.validate(&versions)?;
        manifest.cases.retain(|id| filter.is_none_or(|f| id.contains(f)));
        Ok(Self { dir, reports: reports.join("metal"), manifest, rows: Mutex::default() })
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

    fn report(self, upstream: &[serde_json::Value], md: &mut String) -> serde_json::Value {
        let mut rows = self.rows.into_inner().unwrap();
        if !self.manifest.cases.is_empty() {
            write!(
                md,
                "\n### GL JS / Metal · diagnostic only\n\nGL JS {} · {} · {}\n\n",
                self.manifest.version, self.manifest.chrome, self.manifest.renderer
            )
            .unwrap();
            md.push_str("Pixelmatch uses the fixture threshold. Shared counts positions where both the renderer and Metal differ from the same upstream image. RGBA counts every changed pixel, including antialiasing.\n\n");
            md.push_str("| Fixture | vs upstream (px) | vs Metal (px) | Metal HyAB RMSE | Metal RGBA (px) | Metal vs upstream (px) | Shared (px) |\n|---|---:|---:|---:|---:|---:|---:|\n");
            for id in &self.manifest.cases {
                let row = rows.entry(id.clone()).or_insert(Row::Unavailable { error: "No rendered comparison" });
                match row {
                    Row::Measured { upstream_px, metal_px, metal_rmse, rgba_px, metal_vs_upstream_px, shared_upstream_px } => writeln!(
                        md,
                        "| `{id}` | {upstream_px} | {metal_px} | {metal_rmse:.6} | {rgba_px} | {metal_vs_upstream_px} | {shared_upstream_px} |"
                    )
                    .unwrap(),
                    Row::Unavailable { error } => writeln!(md, "| `{id}` | — | {error} | — | — | — | — |").unwrap(),
                }
            }
        }
        let failures = failure_groups(upstream, &rows, md);
        json!({"capture": self.manifest, "cases": rows, "upstream_failures": failures})
    }
}

/// Use the final GL JS verdict. A nonzero difference can still be within
/// the fixture allowance. The optional capture cannot change that verdict.
fn failure_groups(upstream: &[serde_json::Value], rows: &BTreeMap<String, Row>, md: &mut String) -> serde_json::Value {
    let (mut matched, mut differed, mut unavailable) = (Vec::new(), Vec::new(), Vec::new());
    for result in upstream.iter().filter(|r| r["status"] == "fail") {
        let id = result["id"].as_str().unwrap();
        match rows.get(id) {
            Some(Row::Measured { metal_px: 0, .. }) => matched.push(id),
            Some(Row::Measured { .. }) => differed.push(id),
            Some(Row::Unavailable { .. }) | None => unavailable.push(id),
        }
    }
    if !matched.is_empty() || !differed.is_empty() {
        md.push_str("\n#### Upstream failures by Metal comparison\n\n");
        for (label, ids) in [
            ("Zero pixelmatch differences", &matched),
            ("Different from Metal", &differed),
            ("No comparison", &unavailable),
        ] {
            if !ids.is_empty() {
                writeln!(md, "- {label} ({}) — `{}`", ids.len(), ids.join("`, `")).unwrap();
            }
        }
    }
    json!({"matched_metal": matched, "differed_from_metal": differed, "not_compared": unavailable})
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

pub(super) fn report(
    metal: Option<Result<Metal, String>>,
    out: &Path,
    upstream: &[serde_json::Value],
    md: &mut String,
) {
    let Some(metal) = metal else { return };
    let data = match metal {
        Ok(metal) => metal.report(upstream, md),
        Err(error) => {
            writeln!(md, "\n### GL JS / Metal · diagnostic only\n\nUnavailable. {error}").unwrap();
            json!({"error": error})
        }
    };
    fs::write(out.join("metal.json"), serde_json::to_string_pretty(&data).unwrap()).unwrap();
}

#[cfg(test)]
mod tests {
    use super::super::encode_png;
    use super::*;
    use crate::read_json;

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir() -> TempDir {
        let name = format!("ml2drender-metal-{}-{:?}", std::process::id(), std::thread::current().id());
        let dir = std::env::temp_dir().join(name);
        fs::create_dir(&dir).unwrap();
        TempDir(dir)
    }

    fn reference() -> Manifest {
        Manifest {
            commit: "e99b5baab06c25354812490f9565ebd97b0dd8cf".to_owned(),
            version: "6.22.0".to_owned(),
            style_spec: "27.6.0".to_owned(),
            chrome: "Chrome/159.0.8154.108".to_owned(),
            renderer: "ANGLE (Apple, ANGLE Metal Renderer: Apple M4 Pro, Unspecified Version)".to_owned(),
            missing_glyphs: Vec::new(),
            cases: BTreeSet::from(["text-field/formatted-images".to_owned()]),
        }
    }

    fn load_cases(root: &Path, cases: &[&str], filter: Option<&str>) -> Metal {
        let mut manifest = reference();
        manifest.cases = cases.iter().map(|id| (*id).to_owned()).collect();
        fs::create_dir(root.join("fixtures")).unwrap();
        fs::write(root.join("fixtures/VERSION"), format!("maplibre-gl-js {}\n", manifest.commit)).unwrap();
        fs::write(root.join("manifest.json"), serde_json::to_vec(&manifest).unwrap()).unwrap();
        Metal::load(Some(root.into()), root, root, filter).unwrap().unwrap()
    }

    #[test]
    fn unset_or_empty_capture_directory_leaves_reports_untouched() {
        let root = &temp_dir().0;
        for dir in [None, Some(PathBuf::new())] {
            let mut md = String::from("Render results");
            let metal = Metal::load(dir, root, root, None);
            assert!(metal.is_none());
            report(metal, root, &[], &mut md);
            assert_eq!(md, "Render results");
            assert!(fs::read_dir(root).unwrap().next().is_none());
        }
    }

    #[test]
    fn missing_and_invalid_manifests_report_the_load_error() {
        let root = &temp_dir().0;
        for (contents, prefix) in [(None, "Cannot read Metal manifest"), (Some("{"), "Invalid Metal manifest")] {
            if let Some(contents) = contents {
                fs::write(root.join("manifest.json"), contents).unwrap();
            }
            let mut md = String::new();
            let metal = Metal::load(Some(root.clone()), root, root, None);
            report(metal, root, &[], &mut md);
            let data = read_json(&root.join("metal.json"));
            let error = data["error"].as_str().unwrap();
            assert!(error.starts_with(prefix), "{error}");
            assert!(md.contains(error));
        }
    }

    #[test]
    fn unusable_captures_produce_unavailable_rows() {
        let root = &temp_dir().0;
        let ids = ["missing", "invalid", "wrong-size", "valid"];
        let metal = load_cases(root, &ids, None);
        let pixels = [255; 8];
        for id in ids {
            fs::create_dir(root.join(id)).unwrap();
        }
        fs::write(root.join("invalid/metal.png"), b"invalid").unwrap();
        encode_png(&root.join("wrong-size/metal.png"), 1, 2, &pixels);
        encode_png(&root.join("valid/metal.png"), 2, 1, &pixels);
        for id in ids {
            metal.compare(id, [2, 1], &pixels, (0, &pixels), 0.1285);
        }
        let rows = &metal.report(&[], &mut String::new())["cases"];
        assert_eq!(rows["missing"]["error"], "Missing or invalid PNG");
        assert_eq!(rows["invalid"]["error"], "Missing or invalid PNG");
        assert_eq!(rows["wrong-size"]["error"], "Image dimensions differ");
        assert_eq!(rows["valid"]["metal_px"], 0);
    }

    #[test]
    fn group_only_failed_upstream_cases_using_current_captures() {
        let black = [0, 0, 0, 255];
        let white = [255; 4];
        let matched = || Row::measure([1, 1], &black, &black, (1, &white), 0.1285);
        let rows = BTreeMap::from([
            ("allowed".into(), matched()),
            ("same".into(), matched()),
            ("different".into(), Row::measure([1, 1], &black, &white, (1, &white), 0.1285)),
            ("broken".into(), Row::Unavailable { error: "Invalid PNG" }),
        ]);
        let results = [
            json!({"id": "allowed", "status": "pass"}),
            json!({"id": "skipped", "status": "skip"}),
            json!({"id": "same", "status": "fail"}),
            json!({"id": "different", "status": "fail"}),
            json!({"id": "broken", "status": "fail"}),
            json!({"id": "absent", "status": "fail"}),
        ];
        let mut md = String::new();
        let groups = failure_groups(&results, &rows, &mut md);
        assert_eq!(groups["matched_metal"], json!(["same"]));
        assert_eq!(groups["differed_from_metal"], json!(["different"]));
        assert_eq!(groups["not_compared"], json!(["broken", "absent"]));
        assert!(md.contains("Zero pixelmatch differences (1)"));
        assert!(!md.contains("allowed") && !md.contains("skipped"));
    }

    #[test]
    fn only_selected_unrendered_cases_are_reported() {
        let root = &temp_dir().0;
        let metal = load_cases(root, &["line/skipped", "fill/other"], Some("skip"));
        metal.compare("fill/other", [1, 1], &[255; 4], (0, &[255; 4]), 0.1285);
        let mut md = String::new();
        report(Some(Ok(metal)), root, &[], &mut md);
        let data = read_json(&root.join("metal.json"));
        assert_eq!(data["capture"]["cases"], json!(["line/skipped"]));
        assert_eq!(data["cases"], json!({"line/skipped": {"error": "No rendered comparison"}}));
        assert!(md.contains("`line/skipped`") && md.contains("No rendered comparison"));
        assert!(!md.contains("fill/other"));
    }

    #[test]
    fn only_metal_captures_of_the_installed_fixtures_are_accepted() {
        let mut manifest = reference();
        let version = format!("maplibre-gl-js {}\n", manifest.commit);
        assert!(manifest.validate(&version).is_ok());
        assert!(manifest.validate("maplibre-gl-js another-revision").is_err());
        manifest.renderer = "ANGLE (SwiftShader)".to_owned();
        assert!(manifest.validate(&version).is_err());
    }

    #[test]
    fn equal_counts_do_not_imply_equal_mismatch_positions() {
        let black = [0, 0, 0, 255];
        let white = [255; 4];
        let upstream = [white; 4];
        let actual = [black, black, white, white];
        let metal = [white, black, black, white];
        let row = json!(Row::measure(
            [4, 1],
            actual.as_flattened(),
            metal.as_flattened(),
            (2, upstream.as_flattened()),
            0.1285,
        ));
        assert_eq!(row["upstream_px"], 2);
        assert_eq!(row["metal_vs_upstream_px"], 2);
        assert_eq!(row["shared_upstream_px"], 1);
    }

    #[test]
    fn matching_metal_does_not_erase_a_one_pixel_upstream_mismatch() {
        let black = [0, 0, 0, 255];
        let white = [255; 4];
        let row = json!(Row::measure([1, 1], &black, &black, (1, &white), 0.1285));
        assert_eq!(row["upstream_px"], 1);
        assert_eq!(row["metal_px"], 0);
        assert_eq!(row["metal_vs_upstream_px"], 1);
        assert_eq!(row["shared_upstream_px"], 1);
        assert_eq!(row["rgba_px"], 0);
        assert_eq!(row["metal_rmse"], 0.0);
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
