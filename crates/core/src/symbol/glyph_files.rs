//! Glyph range files kept after they arrive, so that text using other letters of the same file does
//! not download it again.

use super::ideographs::is_ideograph;

/// Alphabetic text of a map in several scripts needs less than this.
const LIMIT: usize = 1 << 20;

/// Whole range files, up to [`LIMIT`] bytes. The least recently used go first. These are a few dozen at most.
#[derive(Default)]
pub(super) struct GlyphFiles(Vec<File>);

struct File {
    stack: String,
    range: u32,
    bytes: Vec<u8>,
}

impl GlyphFiles {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Ideographs are left out: a map uses a few from each of over a hundred files, which would push out
    /// the others without being used again.
    pub fn insert(&mut self, stack: &str, range: u32, bytes: &[u8]) {
        if bytes.len() > LIMIT || is_ideograph(range * 256 + 128) {
            return;
        }
        self.0.retain(|f| f.range != range || f.stack != stack);
        let mut size = bytes.len() + self.0.iter().map(|f| f.bytes.len()).sum::<usize>();
        while size > LIMIT {
            size -= self.0.remove(0).bytes.len();
        }
        self.0.push(File { stack: stack.to_owned(), range, bytes: bytes.to_vec() });
    }

    pub fn get(&mut self, stack: &str, range: u32) -> Option<&[u8]> {
        let at = self.0.iter().position(|f| f.range == range && f.stack == stack)?;
        self.0[at..].rotate_left(1);
        self.0.last().map(|f| &f.bytes[..])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_files_used_last_within_the_limit() {
        let mut files = GlyphFiles::default();
        let size = |files: &GlyphFiles| files.0.iter().map(|f| f.bytes.len()).sum::<usize>();
        for range in 0..4 {
            files.insert("f", range, &vec![0; LIMIT / 4]);
        }
        assert!(files.get("f", 0).is_some());
        files.insert("f", 4, &[0]);
        assert!(files.get("f", 1).is_none());
        assert!(files.get("f", 0).is_some() && files.get("f", 4).is_some());
        assert_eq!(size(&files), LIMIT / 4 * 3 + 1);
        // Replacing a file counts it once.
        files.insert("f", 4, &[0, 0]);
        assert_eq!(size(&files), LIMIT / 4 * 3 + 2);
        files.insert("f", 5, &vec![0; LIMIT + 1]);
        files.insert("f", 0x4E, &[0]);
        assert!(files.get("f", 5).is_none() && files.get("f", 0x4E).is_none());
        assert!(files.get("other", 0).is_none());
    }
}
