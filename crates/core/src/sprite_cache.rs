//! Sprite sheets shared by renderers on one thread, so that short-lived renderers neither fetch nor
//! decode them again.

use crate::image::Image;
use crate::sprite::StyleImage;
use std::cell::RefCell;
use std::rc::Rc;

/// Estimated bytes of an image besides its name and textures.
const IMAGE_BYTES: usize = 256;

/// A decoded sheet with its index. Images are cut on first use and stay with the sheet.
pub(crate) struct Sheet {
    pub image: Rc<Image>,
    pub images: Vec<(String, Rc<StyleImage>)>,
}

impl Sheet {
    fn size(&self) -> usize {
        let images: usize = self.images.iter().map(|(name, im)| IMAGE_BYTES + name.len() + im.texture_bytes()).sum();
        self.image.data.capacity() + images
    }
}

struct Entry {
    json_url: String,
    png_url: String,
    sheet: Rc<Sheet>,
}

/// Decoded sprite sheets, up to a size, for the renderers it is given to
/// ([`Renderer::set_sprite_cache`](crate::Renderer::set_sprite_cache)). Clones share the contents.
///
/// Entries are keyed by the URLs of the index and the image, so each pixel density has its own. Share
/// a cache only between hosts that would answer a URL with the same bytes. The cache has no clock:
/// drop it when its contents are too old. Renderers keep the sheets they have used.
#[derive(Clone)]
pub struct SpriteCache(Rc<RefCell<Store>>);

struct Store {
    // Least recently used first. A handful of entries, so a list is enough.
    entries: Vec<Entry>,
    limit: usize,
}

impl SpriteCache {
    /// A cache of about `limit` bytes.
    pub fn new(limit: usize) -> Self {
        Self(Rc::new(RefCell::new(Store { entries: Vec::new(), limit })))
    }

    /// Estimated size in bytes, without sheets that only renderers still hold.
    pub fn size(&self) -> usize {
        self.0.borrow().size()
    }

    pub(crate) fn get(&self, json_url: &str, png_url: &str) -> Option<Rc<Sheet>> {
        let mut store = self.0.borrow_mut();
        let i = store.entries.iter().position(|e| e.json_url == json_url && e.png_url == png_url)?;
        let entry = store.entries.remove(i);
        let sheet = Rc::clone(&entry.sheet);
        store.entries.push(entry);
        // Textures cut since the last call may have taken it over the limit.
        store.evict();
        Some(sheet)
    }

    pub(crate) fn insert(&self, json_url: &str, png_url: &str, sheet: &Rc<Sheet>) {
        let mut store = self.0.borrow_mut();
        // A sheet too large to keep must not push out the others.
        if sheet.size() > store.limit {
            return;
        }
        store.entries.retain(|e| e.json_url != json_url || e.png_url != png_url);
        store.entries.push(Entry { json_url: json_url.into(), png_url: png_url.into(), sheet: Rc::clone(sheet) });
        store.evict();
    }
}

impl Store {
    fn size(&self) -> usize {
        self.entries.iter().map(|e| e.json_url.len() + e.png_url.len() + e.sheet.size()).sum()
    }

    fn evict(&mut self) {
        while !self.entries.is_empty() && self.size() > self.limit {
            self.entries.remove(0);
        }
    }
}
