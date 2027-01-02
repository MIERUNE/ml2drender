//! A binary glTF file with one buffer.
use serde_json::{Value as J, json};

#[derive(Default)]
pub struct Glb {
    bin: Vec<u8>,
    views: Vec<J>,
    accessors: Vec<J>,
}

pub const VERTICES: u32 = 34962;
pub const INDICES: u32 = 34963;

fn pad(bytes: &mut Vec<u8>, to: usize, with: u8) {
    bytes.resize(bytes.len().next_multiple_of(to), with);
}

impl Glb {
    /// Add a buffer view, aligned for 64-bit columns. A view cannot be empty.
    pub fn view(&mut self, bytes: &[u8], target: Option<u32>) -> usize {
        pad(&mut self.bin, 8, 0);
        let mut view = json!({"buffer": 0, "byteOffset": self.bin.len(), "byteLength": bytes.len().max(1)});
        if let Some(target) = target {
            view["target"] = target.into();
        }
        self.bin.extend_from_slice(bytes);
        if bytes.is_empty() {
            self.bin.push(0);
        }
        self.views.push(view);
        self.views.len() - 1
    }

    pub fn stride(&mut self, view: usize, bytes: usize) {
        self.views[view]["byteStride"] = bytes.into();
    }

    pub fn accessor(&mut self, accessor: J) -> usize {
        self.accessors.push(accessor);
        self.accessors.len() - 1
    }

    pub fn finish(mut self, mut root: J) -> Vec<u8> {
        pad(&mut self.bin, 8, 0);
        root["buffers"] = json!([{"byteLength": self.bin.len()}]);
        root["bufferViews"] = self.views.into();
        root["accessors"] = self.accessors.into();
        let mut text = root.to_string().into_bytes();
        // The data starts after two headers of 20 and 8 bytes. Align it in the file too.
        while !(text.len() + 28).is_multiple_of(8) {
            text.push(b' ');
        }
        let total = 28 + text.len() + self.bin.len();
        let mut out = Vec::with_capacity(total);
        let word = |n: usize| u32::try_from(n).expect("a GLB over 4 GiB").to_le_bytes();
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&word(total));
        out.extend_from_slice(&word(text.len()));
        out.extend_from_slice(b"JSON");
        out.extend_from_slice(&text);
        out.extend_from_slice(&word(self.bin.len()));
        out.extend_from_slice(b"BIN\0");
        out.extend_from_slice(&self.bin);
        out
    }
}
