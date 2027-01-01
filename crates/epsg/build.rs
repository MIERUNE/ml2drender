//! Pack the readable PROJJSON files into an indexed pool of UTF-8 fragments.
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use std::{env, fs, path::PathBuf};

fn definitions() -> BTreeMap<u32, String> {
    let mut definitions = BTreeMap::new();
    for entry in fs::read_dir("data").unwrap() {
        let path = entry.unwrap().path();
        if !path.extension().is_some_and(|ext| ext == "json") {
            continue;
        }
        let source = fs::read(&path).unwrap();
        let crs: serde_json::Value =
            serde_json::from_slice(&source).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let code = crs["id"]["code"].as_u64().and_then(|n| u32::try_from(n).ok()).expect("numeric CRS code");
        assert!(code > 0 && crs["id"]["authority"] == "EPSG", "invalid EPSG id in {}", path.display());
        assert_eq!(path.file_name().unwrap().to_str().unwrap(), format!("{code}.json"));
        definitions.insert(code, crs.to_string());
    }
    assert!(!definitions.is_empty());
    definitions
}

// Start at word and number boundaries so a changing zone or parameter value
// doesn't break up the surrounding shared text. UTF-8 continuations stay together.
fn words(text: &str) -> Vec<&str> {
    let kind = |b: u8| (b.is_ascii_alphabetic(), b.is_ascii_digit());
    let mut start = 0;
    let mut parts = Vec::new();
    for (i, pair) in text.as_bytes().windows(2).enumerate() {
        if kind(pair[0]) != kind(pair[1]) {
            parts.push(&text[start..=i]);
            start = i + 1;
        }
    }
    parts.push(&text[start..]);
    parts
}

// Merge frequent neighboring pairs into longer slices of the original text.
// The threshold balances dictionary size against the number of 16-bit indices.
fn compress<'a>(texts: &[&'a str]) -> Vec<Vec<&'a str>> {
    let mut rows: Vec<_> = texts.iter().map(|s| words(s)).collect();
    loop {
        let mut counts = HashMap::new();
        for row in &rows {
            for pair in row.windows(2) {
                *counts.entry((pair[0], pair[1])).or_insert(0usize) += 1;
            }
        }
        let mut changed = false;
        for (row, &text) in rows.iter_mut().zip(texts) {
            let mut start = 0;
            let mut i = 0;
            let mut out = 0;
            while i < row.len() {
                let mut end = start + row[i].len();
                if i + 1 < row.len() {
                    let count = counts[&(row[i], row[i + 1])];
                    if count >= 14 && (i + 2 == row.len() || count >= counts[&(row[i + 1], row[i + 2])]) {
                        i += 1;
                        end += row[i].len();
                        changed = true;
                    }
                }
                row[out] = &text[start..end];
                start = end;
                out += 1;
                i += 1;
            }
            row.truncate(out);
        }
        if !changed {
            return rows;
        }
    }
}

fn main() {
    println!("cargo::rerun-if-changed=data");
    let definitions = definitions();
    let codes: Vec<_> = definitions.keys().copied().collect();
    let texts: Vec<_> = definitions.values().map(String::as_str).collect();
    let rows = compress(&texts);
    let mut pool = String::new();
    let mut ids = HashMap::new();
    let mut offsets = vec![0];
    // A single flat index avoids storing a pointer and a slice length per code.
    let mut starts = vec![0];
    let mut indices = Vec::new();
    for row in rows {
        for part in row {
            let id = ids.entry(part).or_insert_with(|| {
                pool.push_str(part);
                offsets.push(pool.len());
                u16::try_from(offsets.len() - 2).expect("too many EPSG fragments")
            });
            indices.push(*id);
        }
        starts.push(indices.len());
    }
    let lengths = texts.iter().map(|text| text.len()).collect::<Vec<_>>();
    let mut output = format!("pub(super) const CODES: &[u32] = &{codes:?};\n");
    for (name, values) in [("STARTS", starts), ("LENGTHS", lengths), ("OFFSETS", offsets)] {
        let width = if values.iter().all(|&v| u16::try_from(v).is_ok()) { "u16" } else { "u32" };
        writeln!(output, "pub(super) const {name}: &[{width}] = &{values:?};").unwrap();
    }
    writeln!(output, "pub(super) const INDICES: &[u16] = &{indices:?};").unwrap();
    writeln!(output, "pub(super) const TEXT: &str = {pool:?};").unwrap();
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("catalog.rs"), output).unwrap();
}
