#[cfg(not(target_os = "wasi"))]
mod explain;
#[cfg(not(target_os = "wasi"))]
mod gltf;
mod pixelmatch;
mod quality;
mod render_tests;
#[cfg(not(target_os = "wasi"))]
use ml2d_term as term;

use std::path::{Path, PathBuf};

#[cfg(all(target_os = "wasi", not(any(target_feature = "simd128", feature = "scalar"))))]
compile_error!("The WASM render tests must exercise SIMD. Build from the workspace root.");
#[cfg(all(feature = "scalar", not(all(target_os = "wasi", not(target_feature = "simd128")))))]
compile_error!("The `scalar` feature tests the code without SIMD. Build for WASI with an empty RUSTFLAGS.");

fn workspace() -> &'static Path {
    cfg_select! {
        target_os = "wasi" => Path::new("/"),
        _ => Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap(),
    }
}

fn test_data() -> PathBuf {
    workspace().join("crates/cli/tests")
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = workspace();
    if args.first().is_some_and(|a| a == "render-tests") && !root.join("fixtures/render/tests").is_dir() {
        eprintln!("Render fixtures missing: run scripts/fetch-fixtures.sh");
        std::process::exit(2);
    }
    let filter = args.get(1).map(String::as_str);
    match args.first().map(String::as_str) {
        Some("render-tests") => render_tests::run(root, filter),
        Some("term") => {
            cfg_select! {
                target_os = "wasi" => {
                    eprintln!("term subcommand is not supported on WASI");
                    std::process::exit(2);
                }
                _ => term::run(root, &args[1..]),
            }
        }
        #[cfg(not(target_os = "wasi"))]
        Some("explain") => explain::run(root, &args[1..]),
        #[cfg(not(target_os = "wasi"))]
        Some("gltf") => gltf::run(root, &args[1..]),
        Some("compare") if (3..=4).contains(&args.len()) => {
            match render_tests::compare(Path::new(&args[1]), Path::new(&args[2]), args.get(3).map(String::as_str)) {
                Ok(diff) => println!("{diff}"),
                Err(e) => {
                    eprintln!("compare: {e}");
                    std::process::exit(2);
                }
            }
        }
        _ => {
            eprintln!(
                "usage: ml2drender render-tests [id-substring-filter]\n       ml2drender compare <a.png> <b.png> [threshold]  # mismatched pixel count\n       ml2drender term <style.json|url> [options]      # interactive Braille terminal map\n       ml2drender explain <style.json|url> <label> [options]  # why a label does or does not show\n       ml2drender gltf <style.json|url> <out.glb> [options]  # experimental: buildings on a map, with their properties"
            );
            std::process::exit(2);
        }
    }
}

/// All files named `name` under `dir`, sorted.
fn find_files(dir: &Path, name: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if e.file_name() == name {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

fn read_json(path: &Path) -> serde_json::Value {
    let s = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&s).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[derive(Default)]
struct Tally {
    pass: usize,
    fail: usize,
    skip: usize,
}

impl Tally {
    fn add(&mut self, status: &str) {
        match status {
            "pass" => self.pass += 1,
            "fail" => self.fail += 1,
            _ => self.skip += 1,
        }
    }

    fn rate(&self) -> f64 {
        let run = self.pass + self.fail;
        if run == 0 { 0.0 } else { 100.0 * self.pass as f64 / run as f64 }
    }

    fn line(&self) -> String {
        format!(
            "total {} — pass {} / fail {} / skip {} — pass rate {:.1}% of {} in scope",
            self.pass + self.fail + self.skip,
            self.pass,
            self.fail,
            self.skip,
            self.rate(),
            self.pass + self.fail
        )
    }

    fn row(&self, label: &str) -> String {
        format!("| {label} | {} | {} | {} | {:.1}% |\n", self.pass, self.fail, self.skip, self.rate())
    }
}
