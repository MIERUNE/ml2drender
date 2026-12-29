//! Platform TTY management (raw mode, mouse tracking, size/aspect probe) and async resource loader.

use super::input::{InputEvent, InputParser};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, OnceLock};

pub enum HostEvent {
    Input(InputEvent),
    Resource { url: String, bytes: Option<Vec<u8>>, error: Option<String> },
}

static SAVED_STTY: OnceLock<Mutex<Option<String>>> = OnceLock::new();

fn saved_stty_slot() -> &'static Mutex<Option<String>> {
    SAVED_STTY.get_or_init(|| Mutex::new(None))
}

fn restore_terminal_state() {
    let mut out = io::stdout().lock();
    // Disable SGR mouse, reset colors, show cursor, leave alternate screen.
    let _ = out.write_all(b"\x1b[?1006l\x1b[?1002l\x1b[?1000l\x1b[0m\x1b[?25h\x1b[?1049l");
    let _ = out.flush();
    #[cfg(unix)]
    if let Ok(mut guard) = saved_stty_slot().lock()
        && let Some(saved) = guard.take()
    {
        let _ = run_stty(&[saved.as_str()]);
    }
}

/// RAII guard that enters raw mode + alternate screen + SGR mouse tracking and always restores
/// terminal settings on normal exit, error, or panic.
pub struct TtyGuard {
    _private: (),
}

impl TtyGuard {
    #[cfg(unix)]
    pub fn enter() -> io::Result<Self> {
        let saved = run_stty_output(&["-g"])?;
        *saved_stty_slot().lock().unwrap() = Some(saved.trim().to_string());

        let prev_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal_state();
            prev_hook(info);
        }));

        run_stty(&["-icanon", "-echo", "-isig", "min", "1", "time", "0"])?;
        let mut out = io::stdout().lock();
        out.write_all(b"\x1b[?1049h\x1b[?25l\x1b[?1000h\x1b[?1002h\x1b[?1006h")?;
        out.flush()?;
        Ok(Self { _private: () })
    }

    #[cfg(not(unix))]
    pub fn enter() -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "interactive terminal mode currently requires a Unix TTY; use --once for non-interactive output",
        ))
    }
}

impl Drop for TtyGuard {
    fn drop(&mut self) {
        restore_terminal_state();
    }
}

#[cfg(unix)]
fn run_stty(args: &[&str]) -> io::Result<()> {
    let tty = std::fs::File::open("/dev/tty")?;
    let status =
        Command::new("stty").args(args).stdin(Stdio::from(tty)).stdout(Stdio::null()).stderr(Stdio::null()).status()?;
    if status.success() { Ok(()) } else { Err(io::Error::other(format!("stty {:?} exited with {status}", args))) }
}

#[cfg(unix)]
fn run_stty_output(args: &[&str]) -> io::Result<String> {
    let tty = std::fs::File::open("/dev/tty")?;
    let output = Command::new("stty").args(args).stdin(Stdio::from(tty)).stderr(Stdio::null()).output()?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(io::Error::other(format!("stty {:?} exited with {}", args, output.status)))
    }
}

/// Query `(cols, rows)` from the active TTY, falling back to `COLUMNS`/`LINES` or `80×24`.
pub fn query_terminal_size() -> (u16, u16) {
    #[cfg(unix)]
    if let Ok(out) = run_stty_output(&["size"]) {
        let mut parts = out.split_whitespace();
        if let (Some(r), Some(c)) = (parts.next(), parts.next())
            && let (Ok(rows), Ok(cols)) = (r.parse::<u16>(), c.parse::<u16>())
            && cols > 0
            && rows > 0
        {
            return (cols, rows);
        }
    }
    let cols = std::env::var("COLUMNS").ok().and_then(|s| s.parse().ok()).filter(|&n| n > 0).unwrap_or(80);
    let rows = std::env::var("LINES").ok().and_then(|s| s.parse().ok()).filter(|&n| n > 0).unwrap_or(24);
    (cols, rows)
}

/// Probe cell aspect ratio (`cell_px_w / cell_px_h`) via CSI 16t (`\x1b[16t` -> `\x1b[6;h;wt`).
/// Must be called after `TtyGuard::enter()` and before starting the input reader thread.
pub fn probe_cell_aspect() -> Option<f64> {
    #[cfg(unix)]
    {
        // Temporarily switch to 100ms timed read so unsupported terminals don't hang.
        if run_stty(&["min", "0", "time", "1"]).is_err() {
            return None;
        }
        let mut out = io::stdout().lock();
        let _ = out.write_all(b"\x1b[16t");
        let _ = out.flush();
        drop(out);

        let mut resp = Vec::new();
        if let Ok(mut tty) = std::fs::File::open("/dev/tty") {
            let mut buf = [0u8; 64];
            if let Ok(n) = tty.read(&mut buf) {
                resp.extend_from_slice(&buf[..n]);
            }
        }
        let _ = run_stty(&["min", "1", "time", "0"]);
        parse_csi_16t(&resp)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn parse_csi_16t(resp: &[u8]) -> Option<f64> {
    let s = std::str::from_utf8(resp).ok()?;
    let start = s.find("\x1b[6;")?;
    let rest = &s[start + 4..];
    let end = rest.find('t')?;
    let mut parts = rest[..end].split(';');
    let cell_h: f64 = parts.next()?.parse().ok()?;
    let cell_w: f64 = parts.next()?.parse().ok()?;
    if cell_h > 0.0 && cell_w > 0.0 {
        let ratio = cell_w / cell_h;
        if (0.2..=2.0).contains(&ratio) {
            return Some(ratio);
        }
    }
    None
}

/// Spawn a background thread reading raw TTY input and pushing parsed `HostEvent::Input` events.
pub fn spawn_input_reader(tx: Sender<HostEvent>) {
    std::thread::spawn(move || {
        #[cfg(unix)]
        let mut reader: Box<dyn Read> = match std::fs::File::open("/dev/tty") {
            Ok(f) => Box::new(f),
            Err(_) => Box::new(io::stdin()),
        };
        #[cfg(not(unix))]
        let mut reader: Box<dyn Read> = Box::new(io::stdin());

        let mut parser = InputParser::default();
        let mut buf = [0u8; 256];
        let mut events = Vec::new();
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    events.clear();
                    parser.push(&buf[..n], &mut events);
                    if n == 1 && buf[0] == 0x1b && events.is_empty() {
                        parser.flush_escape(&mut events);
                    }
                    for ev in events.drain(..) {
                        if tx.send(HostEvent::Input(ev)).is_err() {
                            return;
                        }
                    }
                }
            }
        }
    });
}

/// Resource resolver supporting local fixtures (`local://`, `http://localhost:2900/`, file paths)
/// and remote `http(s)://` URLs via a small background `curl` worker pool.
pub struct ResourceLoader {
    assets_dir: Option<PathBuf>,
    style_dir: Option<PathBuf>,
    cache: HashMap<String, Option<Vec<u8>>>,
    in_flight: HashSet<String>,
    failed: HashSet<String>,
    queue: Arc<(Mutex<VecDeque<String>>, Condvar)>,
}

impl ResourceLoader {
    pub fn new(assets_dir: Option<PathBuf>, style_dir: Option<PathBuf>, tx: Option<Sender<HostEvent>>) -> Self {
        let queue: Arc<(Mutex<VecDeque<String>>, Condvar)> = Arc::new((Mutex::new(VecDeque::new()), Condvar::new()));
        if let Some(tx) = tx {
            let workers = 6usize;
            for _ in 0..workers {
                let q = Arc::clone(&queue);
                let tx = tx.clone();
                let assets = assets_dir.clone();
                let style = style_dir.clone();
                std::thread::spawn(move || {
                    loop {
                        let url = {
                            let (lock, cv) = &*q;
                            let mut guard = lock.lock().unwrap();
                            while guard.is_empty() {
                                guard = cv.wait(guard).unwrap();
                            }
                            guard.pop_front().unwrap()
                        };
                        let (bytes, error) = fetch_url(&url, assets.as_deref(), style.as_deref());
                        if tx.send(HostEvent::Resource { url, bytes, error }).is_err() {
                            break;
                        }
                    }
                });
            }
        }
        Self { assets_dir, style_dir, cache: HashMap::new(), in_flight: HashSet::new(), failed: HashSet::new(), queue }
    }

    pub fn in_flight_count(&self) -> usize {
        self.in_flight.len()
    }

    /// Synchronously load a single style or resource URL (used for initial style and `--once`).
    pub fn fetch_blocking(&mut self, url: &str) -> (Option<Vec<u8>>, Option<String>) {
        if let Some(cached) = self.cache.get(url) {
            return (cached.clone(), None);
        }
        let (bytes, err) = fetch_url(url, self.assets_dir.as_deref(), self.style_dir.as_deref());
        if err.is_none() {
            self.cache.insert(url.to_string(), bytes.clone());
        }
        (bytes, err)
    }

    /// Check cache for `url`; if already cached returns `Some(cached)`, otherwise queues an async
    /// fetch if not already in flight and returns `None`.
    pub fn request_async(&mut self, url: &str) -> Option<Option<Vec<u8>>> {
        if let Some(cached) = self.cache.get(url) {
            return Some(cached.clone());
        }
        if !self.failed.contains(url) && self.in_flight.insert(url.to_string()) {
            let (lock, cv) = &*self.queue;
            lock.lock().unwrap().push_back(url.to_string());
            cv.notify_one();
        }
        None
    }

    pub fn complete_async(&mut self, url: String, bytes: Option<Vec<u8>>) {
        self.in_flight.remove(&url);
        self.cache.insert(url, bytes);
    }

    pub fn fail_async(&mut self, url: String) {
        self.in_flight.remove(&url);
        self.failed.insert(url);
    }

    /// Only URLs still requested by the next frame will be queued again.
    pub fn retry_failed(&mut self) {
        self.failed.clear();
    }
}

pub fn load_style_source(arg: &str, assets_dir: Option<&Path>) -> Result<(String, Option<PathBuf>), String> {
    if arg.starts_with("http://") || arg.starts_with("https://") {
        let (bytes, err) = fetch_url(arg, assets_dir, None);
        let bytes = bytes.ok_or_else(|| err.unwrap_or_else(|| format!("failed to fetch {arg}")))?;
        let text = String::from_utf8(bytes).map_err(|e| format!("{arg}: invalid UTF-8: {e}"))?;
        return Ok((text, None));
    }
    let path = PathBuf::from(arg);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let parent = path.parent().map(Path::to_path_buf);
    Ok((text, parent))
}

fn fetch_url(url: &str, assets_dir: Option<&Path>, style_dir: Option<&Path>) -> (Option<Vec<u8>>, Option<String>) {
    if let Some(local_path) = resolve_local_path(url, assets_dir, style_dir) {
        return match std::fs::read(&local_path) {
            Ok(bytes) => (Some(bytes), None),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (None, None),
            Err(e) => (None, Some(format!("{}: {e}", local_path.display()))),
        };
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        return fetch_http_curl(url);
    }
    (None, Some(format!("unsupported URL scheme: {url}")))
}

fn resolve_local_path(url: &str, assets_dir: Option<&Path>, style_dir: Option<&Path>) -> Option<PathBuf> {
    let clean = url.split(['?', '#']).next().unwrap_or(url);
    if let Some(rel) = clean.strip_prefix("local://").or_else(|| clean.strip_prefix("http://localhost:2900/")) {
        let decoded = percent_decode(rel);
        if let Some(dir) = assets_dir {
            let p = dir.join(&decoded);
            if p.exists() {
                return Some(p);
            }
        }
        if let Some(dir) = style_dir {
            return Some(dir.join(&decoded));
        }
        return assets_dir.map(|d| d.join(decoded));
    }
    if let Some(path) = clean.strip_prefix("file://") {
        return Some(PathBuf::from(percent_decode(path)));
    }
    if !clean.contains("://") {
        let p = PathBuf::from(percent_decode(clean));
        if p.is_absolute() {
            return Some(p);
        }
        return Some(style_dir.map_or(p.clone(), |d| d.join(p)));
    }
    None
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn fetch_http_curl(url: &str) -> (Option<Vec<u8>>, Option<String>) {
    // Font names have spaces, which a browser encodes.
    let encoded = url.replace(' ', "%20");
    let output = match Command::new("curl")
        .args(["-gsSL", "--compressed", "--max-time", "15", "-w", "\n%{http_code}", &encoded])
        .stderr(Stdio::piped())
        .output()
    {
        Ok(o) => o,
        Err(e) => return (None, Some(format!("curl failed: {e}"))),
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return (None, Some(format!("curl error for {url}: {}", stderr.trim())));
    }
    let stdout = output.stdout;
    let Some(nl) = stdout.iter().rposition(|&b| b == b'\n') else {
        return (None, Some(format!("unexpected curl output for {url}")));
    };
    let status_str = std::str::from_utf8(&stdout[nl + 1..]).unwrap_or("").trim();
    let status: u16 = status_str.parse().unwrap_or(0);
    if (200..300).contains(&status) && status != 204 {
        (Some(stdout[..nl].to_vec()), None)
    } else if status == 404 || status == 204 {
        (None, None)
    } else {
        (None, Some(format!("HTTP {status} for {url}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_csi_16t_cell_aspect() {
        assert_eq!(parse_csi_16t(b"\x1b[6;16;8t"), Some(0.5));
        assert!((parse_csi_16t(b"\x1b[6;20;9t").unwrap() - 0.45).abs() < 1e-9);
        assert_eq!(parse_csi_16t(b"garbage"), None);
    }

    #[test]
    fn percent_decodes_glyph_paths() {
        assert_eq!(percent_decode("Open%20Sans%20Regular/0-255.pbf"), "Open Sans Regular/0-255.pbf");
    }
}

#[test]
fn transient_errors_wait_for_retry_but_missing_tiles_stay_cached() {
    let mut loader = ResourceLoader::new(None, None, None);
    loader.request_async("busy");
    loader.fail_async("busy".into());
    loader.complete_async("missing".into(), None);
    assert_eq!(loader.request_async("busy"), None);
    assert_eq!(loader.in_flight_count(), 0);
    loader.retry_failed();
    assert_eq!(loader.request_async("missing"), Some(None));
    assert_eq!(loader.request_async("busy"), None);
    assert_eq!(loader.in_flight_count(), 1);
}
