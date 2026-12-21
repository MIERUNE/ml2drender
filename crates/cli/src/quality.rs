//! An independent regression check on the upstream runner's existing measurements.
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    defaults: Limits,
    overrides: BTreeMap<String, Exception>,
    known_failures: BTreeMap<String, Exception>,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(deny_unknown_fields)]
struct Limits {
    max_diff_pixels: u64,
    max_hyab_rmse: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Exception {
    max_diff_pixels: Option<u64>,
    max_hyab_rmse: Option<f64>,
    reason: Option<String>,
    #[serde(default)]
    allow_metal: bool,
}

impl Policy {
    pub fn load() -> Self {
        let path = crate::test_data().join("known-failures.json");
        let policy = Self::parse(&std::fs::read_to_string(path).unwrap());
        #[cfg(feature = "font-faces")]
        let policy = {
            let mut policy = policy;
            let limits: BTreeMap<String, Exception> =
                serde_json::from_str(include_str!("../tests/font-faces.json")).unwrap();
            for (id, limit) in limits {
                assert!(!limit.allow_metal && !policy.known_failures.contains_key(&id));
                assert!(limit.max_diff_pixels.is_some() && limit.max_hyab_rmse.is_some_and(|n| n >= 0.));
                assert!(limit.reason.as_ref().is_some_and(|s| !s.trim().is_empty()));
                assert!(policy.overrides.insert(id, limit).is_none());
            }
            policy
        };
        policy
    }

    pub fn accepts(&self, id: &str, case: &Value) -> bool {
        accepts(case, self.limits(id))
    }

    // A matching GPU result may explain extra color distance at an edge.
    // Keep the upstream pixel ceiling, including for a one-pixel regression.
    pub fn accepts_metal(&self, id: &str, upstream_px: usize, metal_px: usize, metal_rmse: f64) -> bool {
        self.known_failures.get(id).is_some_and(|entry| entry.allow_metal)
            && upstream_px as u64 <= self.limits(id).max_diff_pixels
            && metal_px == 0
            && metal_rmse <= self.defaults.max_hyab_rmse
    }

    fn parse(json: &str) -> Self {
        let policy: Self = serde_json::from_str(json).expect("invalid tests/known-failures.json");
        assert!(policy.defaults.max_hyab_rmse >= 0.);
        for (id, entry) in policy.overrides.iter().chain(&policy.known_failures) {
            assert!(!id.trim().is_empty(), "missing ID");
            assert!(!entry.allow_metal || policy.known_failures.contains_key(id), "Metal on override: {id}");
            if let Some(reason) = &entry.reason {
                assert!(!reason.trim().is_empty(), "blank reason: {id}");
            } else {
                assert!(!policy.known_failures.contains_key(id), "missing reason: {id}");
            }
            assert!(
                !(policy.overrides.contains_key(id) && policy.known_failures.contains_key(id)),
                "duplicate category: {id}"
            );
            assert!(entry.max_diff_pixels.is_some() || entry.max_hyab_rmse.is_some(), "missing limits: {id}");
            assert!(entry.max_hyab_rmse.is_none_or(|v| v >= 0.), "negative RMSE: {id}");
        }
        policy
    }

    fn limits(&self, id: &str) -> Limits {
        let mut limits = self.defaults;
        if let Some(entry) = self.overrides.get(id).or_else(|| self.known_failures.get(id)) {
            limits.max_diff_pixels = entry.max_diff_pixels.unwrap_or(limits.max_diff_pixels);
            limits.max_hyab_rmse = entry.max_hyab_rmse.unwrap_or(limits.max_hyab_rmse);
        }
        limits
    }
}

fn accepts(case: &Value, limits: Limits) -> bool {
    let pixels = case["size"][0].as_f64().unwrap() * case["size"][1].as_f64().unwrap();
    // The reference must satisfy BOTH limits. Reconstruct the count from the
    // unrounded fraction in hyab.json, never the formatted failure message.
    case["refs"].as_object().unwrap().values().any(|sample| {
        (sample["diff"].as_f64().unwrap() * pixels).round() <= limits.max_diff_pixels as f64
            && (sample["squares"].as_f64().unwrap() / pixels).sqrt() <= limits.max_hyab_rmse
    })
}

// Compare IDs, not totals: discovering a new fixture must not hide a lost one.
// Include snapshots, which have a hash but no upstream pixelmatch metrics.
fn coverage(expected: &str, results: &[Value], failures: &mut String, md: &mut String) {
    let mut rows = BTreeMap::new();
    for row in results {
        let id = row["id"].as_str().unwrap();
        if rows.insert(id, row).is_some() {
            writeln!(failures, "- `{id}` duplicate result").unwrap();
        }
    }
    for id in expected.lines() {
        match rows.remove(id) {
            None => writeln!(failures, "- `{id}` missing fixture").unwrap(),
            Some(row) if row["status"] == "skip" => {
                writeln!(failures, "- `{id}` now skipped ({})", row["detail"]).unwrap();
            }
            Some(row) if !row["hash"].is_string() => writeln!(failures, "- `{id}` missing rendered image").unwrap(),
            _ => {}
        }
    }
    let additions = rows.values().filter(|row| row["hash"].is_string()).count();
    if additions > 0 {
        writeln!(md, "\nReview new comparisons ({additions}) for crates/cli/tests/render-coverage.txt.").unwrap();
    }
}

pub fn report(
    policy: &Policy,
    results: &[Value],
    cases: &BTreeMap<String, Value>,
    metal_matches: &BTreeSet<String>,
    filter: Option<&str>,
    md: &mut String,
) -> bool {
    let mut failures = String::new();
    let mut improved = String::new();
    if filter.is_none() {
        coverage(include_str!("../tests/render-coverage.txt"), results, &mut failures, md);
    }
    let (mut strict, mut relaxed, mut known) = (0, 0, 0);
    let mut matched = Vec::new();
    for id in policy.overrides.keys().chain(policy.known_failures.keys()) {
        if filter.is_none_or(|f| id.contains(f)) && !cases.contains_key(id) {
            writeln!(failures, "- `{id}` missing pixel comparison").unwrap();
        }
    }
    for row in results {
        let id = row["id"].as_str().unwrap();
        let unresolved = policy.known_failures.contains_key(id);
        if row["status"] == "fail" && !unresolved {
            writeln!(failures, "- `{id}` new upstream failure").unwrap();
        }
        let Some(case) = cases.get(id) else { continue };
        if unresolved && row["status"] == "fail" && metal_matches.contains(id) {
            matched.push(format!("`{id}`"));
            continue;
        }
        let limits = policy.limits(id);
        let meets_defaults = accepts(case, policy.defaults);
        if !policy.accepts(id, case) {
            writeln!(
                failures,
                "- `{id}` no reference meets {} px and HyAB RMSE ≤ {:.6}",
                limits.max_diff_pixels, limits.max_hyab_rmse
            )
            .unwrap();
            let n = case["size"][0].as_f64().unwrap() * case["size"][1].as_f64().unwrap();
            for (hash, sample) in case["refs"].as_object().unwrap() {
                writeln!(
                    failures,
                    "  - `{hash}` {:.0} px, RMSE {:.8}",
                    sample["diff"].as_f64().unwrap() * n,
                    (sample["squares"].as_f64().unwrap() / n).sqrt()
                )
                .unwrap();
            }
        } else if unresolved && row["status"] == "fail" {
            known += 1;
        } else if meets_defaults {
            strict += 1;
        } else {
            relaxed += 1;
        }
        if row["status"] == "pass" {
            if meets_defaults && (unresolved || policy.overrides.contains_key(id)) {
                writeln!(improved, "- `{id}` meets defaults, remove the entry").unwrap();
            } else if unresolved {
                writeln!(improved, "- `{id}` now passes upstream, review for migration to overrides").unwrap();
            }
        }
    }
    writeln!(
        md,
        "\n### Render quality\n\n{strict} within defaults, {relaxed} within overrides, {known} known failures within baseline."
    ).unwrap();
    if !matched.is_empty() {
        writeln!(md, "\nAccepted locally against GL JS Metal ({})\n\n- {}", matched.len(), matched.join("\n- "))
            .unwrap();
    }
    if !failures.is_empty() {
        write!(md, "\n#### Regressions\n\n{failures}").unwrap();
    }
    if !improved.is_empty() {
        write!(md, "\n#### Review exceptions\n\n{improved}").unwrap();
    }
    failures.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const POLICY: &str = r#"{
        "defaults":{"max_diff_pixels":0,"max_hyab_rmse":0.005},
        "overrides":{
            "edge":{"max_diff_pixels":4},
            "color":{"max_hyab_rmse":0.01,"reason":"uniform tint"}
        },
        "known_failures":{"font":{"max_diff_pixels":7,"max_hyab_rmse":0.01,"reason":"glyph fallback"}}
    }"#;

    fn sample(px: u32, rmse: f64) -> Value {
        json!({"diff":px as f64 / 100.0, "squares":rmse*rmse*100.0})
    }

    fn check_one(id: &str, status: &str, refs: Value) -> (bool, String) {
        let mut summary = String::new();
        let results = [json!({"id":id,"status":status})];
        let mut cases = BTreeMap::new();
        if !refs.is_null() {
            cases.insert(id.to_owned(), json!({"size":[10,10],"refs":refs}));
        }
        let ok = report(&Policy::parse(POLICY), &results, &cases, &BTreeSet::new(), Some(id), &mut summary);
        (ok, summary)
    }

    #[test]
    fn expected_comparisons_are_sorted_unique_ids() {
        let mut last = "";
        for id in include_str!("../tests/render-coverage.txt").lines() {
            assert!(id > last && id.trim() == id, "{id}");
            last = id;
        }
        assert!(!last.is_empty());
    }

    #[test]
    fn new_cases_cannot_mask_missing_skipped_or_unrendered_cases() {
        let rows = [
            json!({"id":"new","status":"pass","hash":"a"}),
            json!({"id":"old","status":"skip","detail":"debug overlay"}),
            json!({"id":"known","status":"fail","hash":"b"}),
            json!({"id":"unrendered","status":"fail","hash":null}),
            json!({"id":"projected/snapshot","status":"pass","hash":"c"}),
        ];
        let (mut failures, mut md) = (String::new(), String::new());
        coverage("gone\nknown\nold\nprojected/snapshot\nunrendered\n", &rows, &mut failures, &mut md);
        assert!(failures.contains("`gone` missing fixture"));
        assert!(failures.contains("`old` now skipped") && failures.contains("debug overlay"));
        assert!(failures.contains("`unrendered` missing rendered image"));
        assert_eq!(failures.lines().count(), 3);
        assert!(md.contains("new comparisons (1)"));
    }

    #[test]
    fn coverage_rejects_duplicate_ids() {
        let row = json!({"id":"test","status":"pass","hash":"a"});
        let mut failures = String::new();
        coverage("test\n", &[row.clone(), row], &mut failures, &mut String::new());
        assert!(failures.contains("duplicate result"));
    }

    #[test]
    fn independent_inclusive_limits() {
        let passes = |id, px, rmse| check_one(id, "pass", json!({"a":sample(px,rmse)})).0;
        assert!(passes("new", 0, 0.005));
        assert!(!passes("new", 1, 0.));
        assert!(!passes("new", 0, 0.005001));
        assert!(passes("edge", 4, 0.005));
        assert!(!passes("edge", 5, 0.));
        assert!(!passes("edge", 4, 0.006));
        assert!(passes("color", 0, 0.01));
        assert!(!passes("color", 1, 0.001));
    }

    #[test]
    fn a_single_reference_must_meet_both_limits() {
        let mut refs = json!({"a":sample(0,0.017),"b":sample(8,0.009)});
        let (ok, md) = check_one("color", "pass", refs.clone());
        assert!(!ok && md.contains("8 px") && md.contains("0.017"));
        refs["c"] = sample(0, 0.009);
        assert!(check_one("color", "pass", refs).0);
    }

    #[test]
    fn only_measured_known_failures_are_exempt_from_upstream_failure() {
        let known = |px, rmse| check_one("font", "fail", json!({"a":sample(px,rmse)})).0;
        assert!(known(7, 0.01));
        assert!(!known(8, 0.001));
        assert!(!known(2, 0.011));
        assert!(!check_one("edge", "fail", json!({"a":sample(1,0.)})).0);
        assert!(!check_one("projected/unknown", "fail", Value::Null).0);
        assert!(!check_one("font", "fail", Value::Null).0);
        assert!(!check_one("edge", "skip", Value::Null).0);
        assert!(check_one("unrelated", "skip", Value::Null).0);
        let mut md = String::new();
        assert!(!report(&Policy::parse(POLICY), &[], &BTreeMap::new(), &BTreeSet::new(), None, &mut md));
        assert!(md.contains("missing pixel comparison"));
    }

    #[test]
    fn a_metal_match_only_relaxes_the_reviewed_color_limit() {
        let mut policy = Policy::parse(POLICY);
        assert!(!policy.accepts_metal("font", 7, 0, 0.));
        policy.known_failures.get_mut("font").unwrap().allow_metal = true;
        let check = |upstream_px, metal_px, rmse| {
            let mut matched = BTreeSet::new();
            if policy.accepts_metal("font", upstream_px, metal_px, rmse) {
                matched.insert("font".to_owned());
            }
            let cases = BTreeMap::from([(
                "font".to_owned(),
                json!({"size":[10,10],"refs":{"a":sample(upstream_px as u32,0.02)}}),
            )]);
            let result = [json!({"id":"font","status":"fail"})];
            let mut md = String::new();
            let ok = report(&policy, &result, &cases, &matched, Some("font"), &mut md);
            assert_eq!(ok, md.contains("Accepted locally against GL JS Metal (1)"));
            ok
        };
        assert!(check(7, 0, 0.005));
        assert!(!check(8, 0, 0.));
        assert!(!check(7, 1, 0.));
        assert!(!check(7, 0, 0.005001));
    }

    #[test]
    #[should_panic(expected = "Metal on override: edge")]
    fn overrides_cannot_opt_in_to_metal() {
        Policy::parse(&POLICY.replace(r#""edge":{"#, r#""edge":{"allow_metal":true,"#));
    }

    #[test]
    fn flag_obsolete_entries() {
        let (_, md) = check_one("edge", "pass", json!({"a":sample(0,0.)}));
        assert!(md.contains("remove the entry"));
        let (_, md) = check_one("font", "pass", json!({"a":sample(1,0.)}));
        assert!(md.contains("migration to overrides"));
    }

    #[test]
    #[should_panic(expected = "missing reason: font")]
    fn reject_missing_known_failure_reason() {
        Policy::parse(&POLICY.replace(r#","reason":"glyph fallback""#, ""));
    }

    #[test]
    #[should_panic(expected = "blank reason: font")]
    fn reject_blank_known_failure_reason() {
        Policy::parse(&POLICY.replace("glyph fallback", " "));
    }

    #[test]
    #[should_panic(expected = "blank reason: color")]
    fn reject_blank_reason() {
        Policy::parse(&POLICY.replace("uniform tint", " "));
    }
}
