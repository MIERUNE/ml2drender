//! An independent regression check on the upstream runner's existing measurements.
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    defaults: Limits,
    /// Errors of GL JS or Native that we do not copy, by the name that entries refer to.
    #[serde(default)]
    upstream_bugs: BTreeMap<String, UpstreamBug>,
    overrides: BTreeMap<String, Exception>,
    known_failures: BTreeMap<String, Exception>,
    #[cfg(feature = "font-faces")]
    #[serde(skip)]
    font_ids: Vec<String>,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(deny_unknown_fields)]
struct Limits {
    max_diff_pixels: u64,
    max_hyab_rmse: f64,
}

/// scripts/check-upstream-bugs.ts looks up the links every week.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpstreamBug {
    summary: String,
    /// GitHub issues and pull requests. Empty if we know of no report.
    links: Vec<String>,
}

/// Why a known failure fails. Only `Ours` and `Unexplained` are left to fix.
#[derive(Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// Something we lack or get wrong.
    Ours,
    /// We draw something else on purpose, although upstream is not wrong.
    Intended,
    /// Upstream is wrong and we do not copy it. `upstream` names the bug.
    UpstreamBug,
    /// The image depends on the machine that drew it, or is out of date.
    Reference,
    Unexplained,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Exception {
    kind: Option<Kind>,
    upstream: Option<String>,
    max_diff_pixels: Option<u64>,
    max_hyab_rmse: Option<f64>,
    reason: Option<String>,
}

#[cfg(any(feature = "font-faces", test))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostLimits {
    strict: Vec<String>,
    overrides: BTreeMap<String, Exception>,
}

#[cfg(any(feature = "font-faces", test))]
fn host_limits() -> HostLimits {
    serde_json::from_str(include_str!("../tests/local-glyph-limits.json")).unwrap()
}

impl Policy {
    pub fn load() -> Self {
        let path = crate::test_data().join("known-failures.json");
        let policy = Self::parse(&std::fs::read_to_string(path).unwrap());
        #[cfg(feature = "font-faces")]
        let policy = {
            let mut policy = policy;
            // The Wasm font test also reads font-faces.json. Each of those
            // styles must request a declared font and is skipped by default.
            let mut faces: BTreeMap<String, Exception> =
                serde_json::from_str(include_str!("../tests/font-faces.json")).unwrap();
            if crate::render_tests::ideographs_enabled() {
                let extra: BTreeMap<String, Exception> =
                    serde_json::from_str(include_str!("../tests/ideographs.json")).unwrap();
                for (id, limit) in extra {
                    assert!(faces.insert(id, limit).is_none());
                }
            }
            for id in faces.keys() {
                assert!(!policy.known_failures.contains_key(id));
                policy.font_ids.push(id.clone());
            }
            // Host glyphs improve cases already covered by the PBF-only run.
            let local = host_limits();
            for id in local.strict.iter().chain(local.overrides.keys()) {
                let old = policy.limits(id);
                assert!(policy.known_failures.remove(id).is_some(), "missing PBF baseline: {id}");
                if let Some(limit) = local.overrides.get(id) {
                    assert!(limit.max_diff_pixels.is_some_and(|n| n <= old.max_diff_pixels), "{id}");
                    assert!(limit.max_hyab_rmse.is_some_and(|n| n <= old.max_hyab_rmse), "{id}");
                }
            }
            for (id, limit) in faces.into_iter().chain(local.overrides) {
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

    #[cfg(feature = "gpu")]
    pub fn kind(&self, id: &str) -> Option<Kind> {
        self.known_failures.get(id)?.kind
    }

    fn expected_ids(&self) -> impl Iterator<Item = &str> {
        let common = include_str!("../tests/render-coverage.txt").lines();
        // A default build skips the comparisons supplied by font-faces.json.
        #[cfg(feature = "font-faces")]
        let common = common.chain(self.font_ids.iter().map(String::as_str));
        common
    }

    fn parse(json: &str) -> Self {
        let policy: Self = serde_json::from_str(json).expect("invalid tests/known-failures.json");
        assert!(policy.defaults.max_hyab_rmse >= 0.);
        for (id, entry) in policy.overrides.iter().chain(&policy.known_failures) {
            assert!(!id.trim().is_empty(), "missing ID");
            if let Some(reason) = &entry.reason {
                assert!(!reason.trim().is_empty(), "blank reason: {id}");
            } else {
                assert!(!policy.known_failures.contains_key(id), "missing reason: {id}");
            }
            assert!(
                !(policy.overrides.contains_key(id) && policy.known_failures.contains_key(id)),
                "duplicate category: {id}"
            );
            let known = policy.known_failures.contains_key(id);
            assert_eq!(entry.kind.is_some(), known, "only known failures have a kind, and all do: {id}");
            if known {
                let bug = entry.kind == Some(Kind::UpstreamBug);
                assert_eq!(entry.upstream.is_some(), bug, "`upstream` goes with the kind upstream-bug: {id}");
            }
            if let Some(name) = &entry.upstream {
                assert!(policy.upstream_bugs.contains_key(name), "unknown upstream bug {name}: {id}");
            }
            assert!(entry.max_diff_pixels.is_some() || entry.max_hyab_rmse.is_some(), "missing limits: {id}");
            assert!(entry.max_hyab_rmse.is_none_or(|v| v >= 0.), "negative RMSE: {id}");
        }
        for (name, bug) in &policy.upstream_bugs {
            assert!(!bug.summary.trim().is_empty(), "blank summary: {name}");
            for link in &bug.links {
                assert!(is_github_link(link), "not a GitHub issue or pull request: {link}");
            }
            let mut entries = policy.overrides.values().chain(policy.known_failures.values());
            assert!(entries.any(|entry| entry.upstream.as_ref() == Some(name)), "unused upstream bug: {name}");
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

fn is_github_link(link: &str) -> bool {
    let Some(path) = link.strip_prefix("https://github.com/") else { return false };
    let parts: Vec<_> = path.split('/').collect();
    matches!(parts[..], [owner, repo, "issues" | "pull", number]
        if !owner.is_empty() && !repo.is_empty() && number.parse::<u32>().is_ok())
}

fn accepts(case: &Value, limits: Limits) -> bool {
    // The limits are measured with SIMD, which rounds differently.
    let slack = if cfg!(feature = "scalar") { 1e-6 } else { 0. };
    let pixels = case["size"][0].as_f64().unwrap() * case["size"][1].as_f64().unwrap();
    // The reference must satisfy BOTH limits. Reconstruct the count from the
    // unrounded fraction in hyab.json, never the formatted failure message.
    case["refs"].as_object().unwrap().values().any(|sample| {
        (sample["diff"].as_f64().unwrap() * pixels).round() <= limits.max_diff_pixels as f64
            && (sample["squares"].as_f64().unwrap() / pixels).sqrt() <= limits.max_hyab_rmse + slack
    })
}

// Compare IDs, not totals: discovering a new fixture must not hide a lost one.
// Include snapshots, which have a hash but no upstream pixelmatch metrics.
fn coverage<'a>(expected: impl Iterator<Item = &'a str>, results: &[Value], failures: &mut String, md: &mut String) {
    let mut rows = BTreeMap::new();
    for row in results {
        let id = row["id"].as_str().unwrap();
        if rows.insert(id, row).is_some() {
            writeln!(failures, "- `{id}` duplicate result").unwrap();
        }
    }
    for id in expected {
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
    filter: Option<&str>,
    md: &mut String,
) -> bool {
    let mut failures = String::new();
    let mut improved = String::new();
    if filter.is_none() {
        coverage(policy.expected_ids(), results, &mut failures, md);
    }
    let (mut strict, mut relaxed, mut known) = (0, 0, 0);
    let mut kinds = BTreeMap::<Kind, u32>::new();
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
            *kinds.entry(policy.known_failures[id].kind.unwrap()).or_default() += 1;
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
    if known > 0 {
        writeln!(md, "\n{}", causes(&kinds)).unwrap();
    }
    if !failures.is_empty() {
        write!(md, "\n#### Regressions\n\n{failures}").unwrap();
    }
    if !improved.is_empty() {
        write!(md, "\n#### Review exceptions\n\n{improved}").unwrap();
    }
    failures.is_empty()
}

/// How many failures are left to fix, and how many have another cause.
pub fn causes(kinds: &BTreeMap<Kind, u32>) -> String {
    let count = |kind| kinds.get(&kind).copied().unwrap_or(0);
    let (ours, unexplained) = (count(Kind::Ours), count(Kind::Unexplained));
    format!(
        "Known failures left to fix: {} ({ours} ours, {unexplained} unexplained). Others: {} intended, {} upstream bugs, {} reference images.",
        ours + unexplained,
        count(Kind::Intended),
        count(Kind::UpstreamBug),
        count(Kind::Reference)
    )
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
        "known_failures":{"font":{"max_diff_pixels":7,"max_hyab_rmse":0.01,"kind":"ours","reason":"glyph fallback"}}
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
        let ok = report(&Policy::parse(POLICY), &results, &cases, Some(id), &mut summary);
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
    fn feature_specific_ids_require_images_only_when_enabled() {
        let policy = Policy::load();
        let ids: BTreeMap<String, Exception> = serde_json::from_str(include_str!("../tests/font-faces.json")).unwrap();
        for id in ids.keys() {
            let count = policy.expected_ids().filter(|&expected| expected == id).count();
            assert_eq!(count, usize::from(cfg!(feature = "font-faces")), "{id}");
        }
    }

    #[test]
    fn local_glyphs_upgrade_existing_comparisons_without_changing_coverage() {
        let policy = Policy::load();
        let local = host_limits();
        for id in local.strict.iter().chain(local.overrides.keys()) {
            assert_eq!(policy.expected_ids().filter(|&expected| expected == id).count(), 1, "{id}");
            let host = cfg!(feature = "font-faces");
            assert_eq!(policy.known_failures.contains_key(id), !host, "{id}");
            assert_eq!(policy.overrides.contains_key(id), host && local.overrides.contains_key(id), "{id}");
        }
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
        coverage("gone\nknown\nold\nprojected/snapshot\nunrendered\n".lines(), &rows, &mut failures, &mut md);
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
        coverage("test\n".lines(), &[row.clone(), row], &mut failures, &mut String::new());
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
        assert!(!report(&Policy::parse(POLICY), &[], &BTreeMap::new(), None, &mut md));
        assert!(md.contains("missing pixel comparison"));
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

    /// POLICY with the known failure put down to an upstream bug.
    fn with_bug(links: &str) -> String {
        POLICY.replace(r#""kind":"ours""#, r#""kind":"upstream-bug","upstream":"dashes""#).replace(
            r#""overrides""#,
            &format!(r#""upstream_bugs":{{"dashes":{{"summary":"long","links":{links}}}}},"overrides""#),
        )
    }

    #[test]
    fn known_failures_are_counted_by_cause() {
        let (_, md) = check_one("font", "fail", json!({"a":sample(1,0.)}));
        assert!(md.contains("left to fix: 1 (1 ours, 0 unexplained). Others: 0 intended"), "{md}");
        let kinds = [(Kind::Ours, 2), (Kind::Unexplained, 1), (Kind::Intended, 4), (Kind::Reference, 5)];
        let text = causes(&BTreeMap::from(kinds));
        assert!(text.contains("left to fix: 3 ") && text.contains("4 intended, 0 upstream bugs, 5 ref"), "{text}");
    }

    #[test]
    fn upstream_bugs_may_be_unreported_or_linked() {
        Policy::parse(&with_bug("[]"));
        Policy::parse(&with_bug(r#"["https://github.com/maplibre/maplibre-gl-js/issues/1"]"#));
    }

    #[test]
    #[should_panic(expected = "only known failures have a kind, and all do: font")]
    fn reject_missing_kind() {
        Policy::parse(&POLICY.replace(r#""kind":"ours","#, ""));
    }

    #[test]
    #[should_panic(expected = "`upstream` goes with the kind upstream-bug: font")]
    fn reject_upstream_bug_without_a_name() {
        Policy::parse(&POLICY.replace(r#""kind":"ours""#, r#""kind":"upstream-bug""#));
    }

    #[test]
    #[should_panic(expected = "unknown upstream bug dots: font")]
    fn reject_unknown_upstream_bug() {
        Policy::parse(&with_bug("[]").replace(r#""upstream":"dashes""#, r#""upstream":"dots""#));
    }

    #[test]
    #[should_panic(expected = "unused upstream bug: dashes")]
    fn reject_unused_upstream_bug() {
        Policy::parse(&with_bug("[]").replace(r#""kind":"upstream-bug","upstream":"dashes""#, r#""kind":"ours""#));
    }

    #[test]
    #[should_panic(expected = "not a GitHub issue or pull request")]
    fn reject_other_links() {
        Policy::parse(&with_bug(r#"["https://github.com/maplibre/maplibre-gl-js"]"#));
    }
}
