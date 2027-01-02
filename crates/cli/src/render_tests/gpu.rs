//! Runs the same cases on WebGPU, which needs a browser (`examples/webgpu-prototype/tests/render-tests.ts`).
//! `ML2D_GPU=frames` writes the frame of each case instead of drawing it, and `ML2D_GPU=pixels`
//! compares the pictures that the browser made of them, with the references and limits of the CPU.
use super::flat;
use crate::quality::Kind;
use ml2d_render::Renderer;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Frames,
    Pixels,
}

pub(super) struct Gpu {
    step: Step,
    dir: PathBuf,
}

impl Gpu {
    pub(super) fn load(root: &Path) -> Option<Self> {
        let step = match std::env::var("ML2D_GPU").ok()?.as_str() {
            "frames" => Step::Frames,
            "pixels" => Step::Pixels,
            other => panic!("ML2D_GPU={other}: expected frames or pixels"),
        };
        Some(Self { step, dir: root.join("target/webgpu-frames") })
    }

    /// The picture of an earlier run of the browser, or why there is none.
    pub(super) fn picture(&self, id: &str) -> Option<Result<Vec<u8>, String>> {
        (self.step == Step::Pixels).then(|| {
            let base = self.dir.join(id);
            match fs::read_to_string(base.join("error.txt")) {
                Ok(error) => Err(error),
                Err(_) => fs::read(base.join("pixels.rgba")).map_err(|_| "no picture from the browser".into()),
            }
        })
    }

    /// Prepare the frame that follows the operations of a test. Always an error, since there are no pixels yet.
    pub(super) fn write(
        &self,
        id: &str,
        r: &mut Renderer,
        (style, ratio): (&Value, f64),
        clock: Option<(f64, f64)>,
    ) -> String {
        let test = &style["metadata"]["test"];
        let pitch = super::pitch(style);
        let dir = self.dir.join(id);
        fs::create_dir_all(&dir).unwrap();
        let frame = if test["showOverdrawInspector"] == true {
            Err("the overdraw inspector".to_owned())
        } else {
            let mut frames = Vec::new();
            let mut frame = |r: &mut Renderer| {
                r.reset_gpu();
                let frame = match clock {
                    Some((now, fade)) => r.gpu_frame_ms(pitch, 0, Some(now), fade),
                    None => r.gpu_frame_at_pitch(pitch),
                };
                frames.push(frame?.to_bytes());
                Ok(())
            };
            if test["antialias"] == true && flat::can_multisample(style) {
                flat::each_sample(r, style, ratio, frame)
            } else {
                frame(r)
            }
            .map(|()| frames)
            .map_err(|e: ml2d_render::Error| e.to_string())
        };
        match frame {
            Ok(frames) => {
                // The browser averages the pictures of several frames.
                let sizes: Vec<_> = frames.iter().map(Vec::len).collect();
                fs::write(dir.join("frame.bin"), frames.concat()).unwrap();
                let samples = if test["antialias"] == true { 4 } else { 1 };
                fs::write(dir.join("frame.json"), json!({ "samples": samples, "sizes": sizes }).to_string()).unwrap();
                "frame written".into()
            }
            Err(error) => {
                fs::write(dir.join("error.txt"), format!("GPU: {error}")).unwrap();
                error
            }
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Known {
    /// What WebGPU gets wrong where the CPU passes.
    known_failures: Vec<Group>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Group {
    kind: Kind,
    reason: String,
    ids: Vec<String>,
}

/// Whether all failures are known, either here or on the CPU (`on_cpu` tells why). The smaller limits of the CPU do not
/// apply, as pixels depend on the GPU.
pub(super) fn report(
    on_cpu: impl Fn(&str) -> Option<Kind>,
    results: &[Value],
    filter: Option<&str>,
    md: &mut String,
) -> bool {
    let known: Known = serde_json::from_str(include_str!("../../tests/known-failures-webgpu.json")).unwrap();
    let mut listed = BTreeMap::new();
    for group in &known.known_failures {
        for id in &group.ids {
            assert!(on_cpu(id).is_none(), "already in known-failures.json: {id}");
            assert!(listed.insert(id.as_str(), (group.kind, group.reason.as_str())).is_none(), "listed twice: {id}");
        }
    }
    let (mut ok, mut failures, mut improved) = (true, String::new(), String::new());
    let mut counts = BTreeMap::<&str, usize>::new();
    let mut kinds = BTreeMap::<Kind, u32>::new();
    for row in results {
        let id = row["id"].as_str().unwrap();
        let reason = listed.remove(id).or_else(|| on_cpu(id).map(|kind| (kind, "The CPU fails too.")));
        match (row["status"].as_str().unwrap(), reason) {
            ("fail", Some((kind, reason))) => {
                *counts.entry(reason).or_default() += 1;
                *kinds.entry(kind).or_default() += 1;
            }
            ("fail", None) => {
                ok = false;
                writeln!(failures, "- `{id}` {}", row["detail"]).unwrap();
            }
            (status, Some(_)) => writeln!(improved, "- `{id}` {status}").unwrap(),
            _ => {}
        }
    }
    if filter.is_none() {
        for id in listed.keys() {
            ok = false;
            writeln!(failures, "- `{id}` missing fixture").unwrap();
        }
    }
    write!(md, "\n### Known failures on WebGPU\n\n{}\n\n", crate::quality::causes(&kinds)).unwrap();
    for (reason, n) in counts {
        writeln!(md, "- {n}: {reason}").unwrap();
    }
    for (title, lines) in [("Regressions", failures), ("No longer failing", improved)] {
        if !lines.is_empty() {
            write!(md, "\n#### {title}\n\n{lines}").unwrap();
        }
    }
    ok
}
