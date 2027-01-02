//! Sprites (style `sprite`): JSON index + sheet image, `@2x` for pixel ratios above 1.
//! Images of sprite `id` are registered as `id:name`, except for the `default` sprite.

use crate::hash::{HashMap, HashSet};
use crate::image::{Image, Texture, premultiply_pixel};
use crate::sprite_cache::{Sheet, SpriteCache};
use serde_json::Value as J;
use std::cell::{Cell, OnceCell};
use std::rc::Rc;

pub struct StyleImage {
    /// Size in sheet pixels.
    pub w: usize,
    pub h: usize,
    runtime: bool,
    // The sprite sheet and the image's origin in it.
    sheet: Rc<Image>,
    origin: [usize; 2],
    pub pixel_ratio: f64,
    pub sdf: bool,
    // Cut from the sheet on first use: a render draws few of a sprite's images, and only as one
    // of the two.
    pattern: OnceCell<Texture>,
    icon: OnceCell<Texture>,
    pub stretch_x: Option<Vec<[f64; 2]>>,
    pub stretch_y: Option<Vec<[f64; 2]>>,
    /// `[x1, y1, x2, y2]` in image pixels.
    pub content: Option<[f64; 4]>,
    pub text_fit_width: Option<String>,
    pub text_fit_height: Option<String>,
}

impl StyleImage {
    /// The image with 1px wrapped padding, as packed for patterns.
    pub fn pattern(&self) -> &Texture {
        self.pattern.get_or_init(|| self.cut_padded(true))
    }

    /// The image with 1px transparent padding, as packed for icons.
    pub fn icon(&self) -> &Texture {
        self.icon.get_or_init(|| self.cut_padded(false))
    }

    /// Cut, pad, and premultiply directly from `self.sheet` in a single allocation.
    fn cut_padded(&self, wrap: bool) -> Texture {
        let (pw, ph) = (self.w + 2, self.h + 2);
        let mut px = vec![[0u8; 4]; pw * ph];
        let [ox, oy] = self.origin;
        let rows = self.h.min(self.sheet.h.saturating_sub(oy));
        let cols = self.w.min(self.sheet.w.saturating_sub(ox));
        let src_pixels = self.sheet.data.as_chunks::<4>().0;
        for y in 0..rows {
            let src = &src_pixels[(oy + y) * self.sheet.w + ox..][..cols];
            let dst = &mut px[(y + 1) * pw + 1..][..cols];
            for (d, &s) in dst.iter_mut().zip(src) {
                *d = premultiply_pixel(s);
            }
        }
        if wrap && self.w > 0 && self.h > 0 {
            let (top_dst, rest) = px.split_at_mut(pw);
            let (mid, bot_dst) = rest.split_at_mut(self.h * pw);
            // Copy wrapped top/bottom edges from the already premultiplied interior rows.
            let first_interior = &mid[1..1 + self.w];
            let last_interior = &mid[mid.len() - pw + 1..mid.len() - pw + 1 + self.w];
            top_dst[1..1 + self.w].copy_from_slice(last_interior);
            bot_dst[1..1 + self.w].copy_from_slice(first_interior);
            for row in mid.chunks_exact_mut(pw) {
                row[0] = row[self.w];
                row[pw - 1] = row[1];
            }
        }
        Texture::from_premultiplied(pw, ph, px, false)
    }

    /// Bytes of the textures cut so far.
    pub(crate) fn texture_bytes(&self) -> usize {
        [&self.pattern, &self.icon].into_iter().filter_map(OnceCell::get).map(Texture::bytes).sum()
    }

    #[cfg(test)]
    fn image(&self) -> Image {
        self.sheet.sub_image(self.origin[0], self.origin[1], self.w, self.h)
    }

    #[cfg(test)]
    pub(crate) fn solid_for_test(w: usize, h: usize, pixel_ratio: f64) -> Rc<StyleImage> {
        Self::rgba_for_test(w, h, vec![255u8; w * h * 4], pixel_ratio)
    }

    #[cfg(test)]
    pub(crate) fn rgba_for_test(w: usize, h: usize, data: Vec<u8>, pixel_ratio: f64) -> Rc<StyleImage> {
        Self::standalone(Image { w, h, data }, pixel_ratio, false)
    }

    fn standalone(image: Image, pixel_ratio: f64, sdf: bool) -> Rc<StyleImage> {
        let size = [image.w, image.h];
        Self::new(Rc::new(image), [0, 0], size, pixel_ratio, &serde_json::json!({ "sdf": sdf }), true)
    }

    /// The `size` at `origin` of `sheet`, with the options of a sprite index entry.
    fn new(
        sheet: Rc<Image>,
        origin: [usize; 2],
        [w, h]: [usize; 2],
        pixel_ratio: f64,
        options: &J,
        runtime: bool,
    ) -> Rc<StyleImage> {
        let ranges = |k: &str, limit: f64| -> Option<Vec<[f64; 2]>> {
            let arr = options.get(k)?.as_array()?;
            if arr.is_empty() {
                return None;
            }
            let mut out = Vec::with_capacity(arr.len());
            let mut prev_end = 0.0f64;
            for item in arr {
                let pair = item.as_array().filter(|p| p.len() == 2)?;
                let a = pair[0].as_f64().filter(|v| v.is_finite())?;
                let b = pair[1].as_f64().filter(|v| v.is_finite())?;
                if a < prev_end || a >= b || b > limit {
                    return None;
                }
                prev_end = b;
                out.push([a, b]);
            }
            Some(out)
        };
        let content = options.get("content").and_then(|v| {
            let c = v.as_array().filter(|c| c.len() == 4)?;
            let rect = [c[0].as_f64()?, c[1].as_f64()?, c[2].as_f64()?, c[3].as_f64()?];
            (rect.iter().all(|v| v.is_finite())
                && rect[0] >= 0.0
                && rect[0] < rect[2]
                && rect[2] <= w as f64
                && rect[1] >= 0.0
                && rect[1] < rect[3]
                && rect[3] <= h as f64)
                .then_some(rect)
        });
        let overlap = |r: &[[f64; 2]], min: f64, max: f64| -> f64 {
            r.iter().map(|r| min.max(max.min(r[1])) - min.max(max.min(r[0]))).sum()
        };
        let stretch_x = ranges("stretchX", w as f64).filter(|sx| content.is_none_or(|c| overlap(sx, c[0], c[2]) > 0.0));
        let stretch_y = ranges("stretchY", h as f64).filter(|sy| content.is_none_or(|c| overlap(sy, c[1], c[3]) > 0.0));
        Rc::new(StyleImage {
            w,
            h,
            runtime,
            sheet,
            origin,
            pixel_ratio,
            sdf: options["sdf"].as_bool().unwrap_or(false),
            pattern: OnceCell::new(),
            icon: OnceCell::new(),
            stretch_x,
            stretch_y,
            content,
            text_fit_width: options["textFitWidth"].as_str().map(String::from),
            text_fit_height: options["textFitHeight"].as_str().map(String::from),
        })
    }
}

struct Source {
    id: String,
    json_url: String,
    png_url: String,
    json: Option<Option<J>>,
    png: Option<Option<Rc<Image>>>,
}

#[derive(Default)]
pub struct Sprites {
    current: SheetSet,
    // A response can arrive while another view owns the camera. There
    // are only two URL variants, regardless of the exact pixel ratio.
    other: Option<Box<SheetSet>>,
    // Names removed at runtime (including sprite sheet entries), suppressed across densities and
    // late sheet arrivals until re-added or the style's sprites change.
    removed: HashSet<String>,
    // After trim, the last sheet can be discarded until a draw needs it.
    idle: Cell<bool>,
    /// Sheets shared with other renderers.
    cache: Option<SpriteCache>,
}

#[derive(Default)]
struct SheetSet {
    sources: Vec<Source>,
    images: ImageMap,
    // Keep a hidden sheet entry per density so removing an override is synchronous.
    shadowed: HashMap<String, Rc<StyleImage>>,
    /// See `Sprites::take_unreadable`.
    unreadable: bool,
}

/// Images by name. The names are also kept on their own: `StyleImage` is not `Sync`,
/// and expression image lookups must be.
#[derive(Default)]
pub struct ImageMap {
    images: HashMap<String, Rc<StyleImage>>,
    names: HashSet<String>,
}

impl std::ops::Deref for ImageMap {
    type Target = HashMap<String, Rc<StyleImage>>;

    fn deref(&self) -> &Self::Target {
        &self.images
    }
}

impl ImageMap {
    /// Image names, shareable with `image` and `coalesce` lookups.
    pub fn names(&self) -> &HashSet<String> {
        &self.names
    }

    pub fn insert(&mut self, name: String, image: Rc<StyleImage>) {
        self.names.insert(name.clone());
        self.images.insert(name, image);
    }

    pub fn remove(&mut self, name: &str) {
        self.names.remove(name);
        self.images.remove(name);
    }

    fn retain(&mut self, mut keep: impl FnMut(&String, &Rc<StyleImage>) -> bool) {
        let names = &mut self.names;
        self.images.retain(|name, image| {
            let kept = keep(name, image);
            if !kept {
                names.remove(name);
            }
            kept
        });
    }
}

/// `normalizeSpriteURL`: append `@2x` and the extension to the path, before any query.
fn sprite_url(url: &str, format: &str, ext: &str) -> String {
    let split = url.find(['?', '#']).unwrap_or(url.len());
    let (path, suffix) = url.split_at(split);
    let slash = if path.split_once("://").is_some_and(|(_, host)| !host.contains('/')) { "/" } else { "" };
    format!("{path}{slash}{format}{ext}{suffix}")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpriteSpec {
    pub id: String,
    pub url: String,
}

impl Sprites {
    pub fn new(specs: &[SpriteSpec], pixel_ratio: f64) -> Sprites {
        Self {
            current: SheetSet::new(specs, pixel_ratio),
            other: None,
            removed: HashSet::default(),
            idle: Cell::new(false),
            cache: None,
        }
    }

    /// Take sheets from `cache` and add those decoded here.
    pub fn set_cache(&mut self, cache: Option<SpriteCache>) {
        self.cache = cache;
        self.current.take_shared(self.cache.as_ref(), &self.removed);
    }

    pub fn cache(&self) -> Option<SpriteCache> {
        self.cache.clone()
    }

    pub fn switch_density(&mut self, specs: &[SpriteSpec], pixel_ratio: f64) {
        if self.idle.replace(false) {
            // A serial draw at a new density need not hold both sheets
            // while decoding the next PNG.
            self.current.sources = SheetSet::new(specs, pixel_ratio).sources;
            self.current.images.retain(|_, image| image.runtime);
            self.current.shadowed.clear();
            self.current.take_shared(self.cache.as_ref(), &self.removed);
            return;
        }
        let cache = self.cache.as_ref();
        let removed = &self.removed;
        let other = self.other.get_or_insert_with(|| {
            let mut set = SheetSet::new(specs, pixel_ratio);
            for (name, image) in self.current.images.iter() {
                if image.runtime {
                    set.images.insert(name.clone(), Rc::clone(image));
                }
            }
            set.take_shared(cache, removed);
            Box::new(set)
        });
        std::mem::swap(&mut self.current, other);
    }

    fn set_runtime(&mut self, name: &str, image: Option<Rc<StyleImage>>) {
        if image.is_some() {
            self.removed.remove(name);
        }
        for set in std::iter::once(&mut self.current).chain(self.other.as_deref_mut()) {
            if let Some(image) = &image {
                if let Some(sheet) = set.images.get(name).filter(|im| !im.runtime) {
                    set.shadowed.insert(name.into(), Rc::clone(sheet));
                }
                set.images.insert(name.into(), Rc::clone(image));
            } else if let Some(sheet) = set.shadowed.remove(name) {
                set.images.insert(name.into(), sheet);
            } else if set.images.get(name).is_some_and(|im| im.runtime) {
                set.images.remove(name);
            }
        }
    }

    fn has_image(&self, name: &str) -> bool {
        self.current.images.contains_key(name)
            || self.other.as_ref().is_some_and(|other| other.images.contains_key(name))
    }

    fn remove_any(&mut self, name: &str) {
        self.removed.insert(name.into());
        for set in std::iter::once(&mut self.current).chain(self.other.as_deref_mut()) {
            set.shadowed.remove(name);
            set.images.remove(name);
        }
    }

    pub fn trim(&mut self) {
        self.other = None;
        self.idle.set(true);
    }

    pub fn images(&self) -> &ImageMap {
        &self.current.images
    }

    pub fn needs(&self) -> Vec<String> {
        // Even a ready sheet may be needed while a draw awaits other URLs.
        self.idle.set(false);
        self.current.needs()
    }

    /// Whether an index or image provided since the last call could not be read.
    pub fn take_unreadable(&mut self) -> bool {
        let other = self.other.as_mut().is_some_and(|o| std::mem::take(&mut o.unreadable));
        std::mem::take(&mut self.current.unreadable) | other
    }

    /// Whether `url` belongs to a sprite sheet of either density.
    pub(crate) fn uses(&self, url: &str) -> bool {
        let sheets = [Some(&self.current), self.other.as_deref()];
        sheets.into_iter().flatten().flat_map(|s| &s.sources).any(|s| s.json_url == url || s.png_url == url)
    }

    /// Return whether the current view acquired any new images.
    pub fn provide(&mut self, url: &str, bytes: Option<&[u8]>) -> bool {
        let count = self.current.images.len();
        self.current.provide(url, bytes, self.cache.as_ref(), &self.removed);
        if let Some(other) = &mut self.other {
            other.provide(url, bytes, self.cache.as_ref(), &self.removed);
        }
        self.current.images.len() != count
    }
}

impl SheetSet {
    fn new(specs: &[SpriteSpec], pixel_ratio: f64) -> Self {
        let format = if pixel_ratio > 1.0 { "@2x" } else { "" };
        Self {
            sources: specs
                .iter()
                .filter(|s| !s.url.is_empty())
                .map(|s| Source {
                    id: s.id.clone(),
                    json_url: sprite_url(&s.url, format, ".json"),
                    png_url: sprite_url(&s.url, format, ".png"),
                    json: None,
                    png: None,
                })
                .collect(),
            images: ImageMap::default(),
            shadowed: HashMap::default(),
            unreadable: false,
        }
    }

    fn needs(&self) -> Vec<String> {
        let mut out = Vec::new();
        for s in &self.sources {
            if s.json.is_none() {
                out.push(s.json_url.clone());
            }
            if s.png.is_none() {
                out.push(s.png_url.clone());
            }
        }
        out
    }

    /// Use the shared sheets for sources that have not finished loading.
    fn take_shared(&mut self, cache: Option<&SpriteCache>, removed: &HashSet<String>) {
        let Some(cache) = cache else { return };
        for i in 0..self.sources.len() {
            let s = &mut self.sources[i];
            if matches!((&s.json, &s.png), (Some(None), Some(None))) {
                continue;
            }
            if let Some(sheet) = cache.get(&s.json_url, &s.png_url) {
                (s.json, s.png) = (Some(None), Some(None));
                self.install(i, &sheet, removed);
            }
        }
    }

    fn provide(&mut self, url: &str, bytes: Option<&[u8]>, cache: Option<&SpriteCache>, removed: &HashSet<String>) {
        // Another renderer may have finished the same sheet while this one waited.
        if self.sources.iter().any(|s| s.json_url == url || s.png_url == url) {
            self.take_shared(cache, removed);
        }
        let mut changed = false;
        for s in &mut self.sources {
            if s.json.is_none() && s.json_url == url {
                s.json = Some(bytes.and_then(|b| serde_json::from_slice(b).ok()));
                self.unreadable |= bytes.is_some() && s.json == Some(None);
                changed = true;
            }
            if s.png.is_none() && s.png_url == url {
                s.png = Some(bytes.and_then(Image::decode).map(Rc::new));
                self.unreadable |= bytes.is_some() && matches!(s.png, Some(None));
                changed = true;
            }
        }
        if !changed {
            return;
        }
        for i in 0..self.sources.len() {
            let s = &mut self.sources[i];
            // Once both responses have arrived, release the parts even if
            // one failed. Some(None) records completion for this density.
            let (Some(index), Some(image)) = (&mut s.json, &mut s.png) else { continue };
            let (Some(json), Some(image)) = (index.take(), image.take()) else { continue };
            let sheet = Rc::new(read_sheet(&json, image));
            if let Some(cache) = cache {
                cache.insert(&s.json_url, &s.png_url, &sheet);
            }
            self.install(i, &sheet, removed);
        }
    }

    /// Register the images of a source's sheet.
    fn install(&mut self, source: usize, sheet: &Sheet, removed: &HashSet<String>) {
        let id = &self.sources[source].id;
        for (name, image) in &sheet.images {
            let key = if id == "default" { name.clone() } else { format!("{id}:{name}") };
            if removed.contains(&key) {
                continue;
            }
            match self.images.get(&key) {
                None => self.images.insert(key, Rc::clone(image)),
                Some(old) if old.runtime && !self.shadowed.contains_key(&key) => {
                    self.shadowed.insert(key, Rc::clone(image));
                }
                Some(_) => {}
            }
        }
    }
}

fn parse_pixel_ratio(options: &J) -> Option<f64> {
    match options.get("pixelRatio") {
        None => Some(1.0),
        Some(v) => v.as_f64().filter(|&n| n.is_finite() && n > 0.0),
    }
}

fn parse_image_options(options_json: &str) -> Result<(J, f64), crate::Error> {
    let options: J = serde_json::from_str(options_json).map_err(|e| crate::Error::Style(e.to_string()))?;
    if !options.is_object() {
        return Err(crate::Error::Style("expected a JSON object of image options".into()));
    }
    let pixel_ratio = parse_pixel_ratio(&options)
        .ok_or_else(|| crate::Error::Style("expected an image name and a positive pixel ratio".into()))?;
    Ok((options, pixel_ratio))
}

fn build_image_rgba(
    name: &str,
    rgba: &[u8],
    [w, h]: [usize; 2],
    pixel_ratio: f64,
    options: &J,
) -> Result<Rc<StyleImage>, crate::Error> {
    if w == 0 || h == 0 || w.checked_mul(h).and_then(|n| n.checked_mul(4)) != Some(rgba.len()) {
        return Err(crate::Error::Style(format!("image {name:?} does not have {w} x {h} RGBA pixels")));
    }
    let image = Rc::new(Image { w, h, data: rgba.to_vec() });
    Ok(StyleImage::new(image, [0, 0], [w, h], pixel_ratio, options, true))
}

/// The images that the index `json` places inside `sheet`.
fn read_sheet(json: &J, sheet: Rc<Image>) -> Sheet {
    let mut images = Vec::new();
    for (name, e) in json.as_object().into_iter().flatten() {
        // Omitted coordinates default to zero. Invalid ones must not select a different icon.
        let pixel = |key: &str| match e.get(key) {
            None => Some(0),
            Some(v) => v.as_f64().filter(|&n| n >= 0.0 && n.fract() == 0.0).map(|n| n as usize),
        };
        let [Some(x), Some(y), Some(w), Some(h)] = ["x", "y", "width", "height"].map(pixel) else { continue };
        if w == 0 || h == 0 || w > sheet.w.saturating_sub(x) || h > sheet.h.saturating_sub(y) {
            continue;
        }
        let Some(pixel_ratio) = parse_pixel_ratio(e) else { continue };
        let image = StyleImage::new(Rc::clone(&sheet), [x, y], [w, h], pixel_ratio, e, false);
        images.push((name.clone(), image));
    }
    Sheet { image: sheet, images }
}

impl crate::Renderer {
    /// Register an encoded PNG, JPEG or WebP for icons, patterns and image expressions.
    /// The image survives density changes and style updates with the same sprite sources.
    /// A registered name must be unused. Call \`needs()\` again after changing images.
    pub fn add_image(&mut self, name: &str, bytes: &[u8], pixel_ratio: f64, sdf: bool) -> Result<(), crate::Error> {
        self.check_new_image(name, pixel_ratio)?;
        let image = Image::decode(bytes)
            .filter(|image| image.w > 0 && image.h > 0)
            .ok_or_else(|| crate::Error::Style(format!("cannot decode image {name:?}")))?;
        self.insert_image(name, StyleImage::standalone(image, pixel_ratio, sdf));
        Ok(())
    }

    /// Like [`Self::add_image`], from straight-alpha RGBA pixels and the JSON options of a sprite
    /// index entry (`pixelRatio`, `sdf`, `stretchX`, `stretchY`, `content`, `textFitWidth`, `textFitHeight`).
    pub fn add_image_rgba(
        &mut self,
        name: &str,
        rgba: &[u8],
        size: [usize; 2],
        options_json: &str,
    ) -> Result<(), crate::Error> {
        let (options, pixel_ratio) = parse_image_options(options_json)?;
        self.check_new_image(name, pixel_ratio)?;
        let image = build_image_rgba(name, rgba, size, pixel_ratio, &options)?;
        self.insert_image(name, image);
        Ok(())
    }

    /// Register or replace an image (including one from a sprite sheet) from straight-alpha RGBA
    /// pixels and the JSON options of a sprite index entry.
    pub fn set_image_rgba(
        &mut self,
        name: &str,
        rgba: &[u8],
        size: [usize; 2],
        options_json: &str,
    ) -> Result<(), crate::Error> {
        let (options, pixel_ratio) = parse_image_options(options_json)?;
        if name.is_empty() {
            return Err(crate::Error::Style("expected an image name and a positive pixel ratio".into()));
        }
        let image = build_image_rgba(name, rgba, size, pixel_ratio, &options)?;
        self.insert_image(name, image);
        Ok(())
    }

    fn check_new_image(&self, name: &str, pixel_ratio: f64) -> Result<(), crate::Error> {
        if name.is_empty() || !pixel_ratio.is_finite() || pixel_ratio <= 0.0 {
            return Err(crate::Error::Style("expected an image name and a positive pixel ratio".into()));
        }
        if self.sprites.has_image(name) {
            return Err(crate::Error::Style(format!("image {name:?} already exists")));
        }
        Ok(())
    }

    fn insert_image(&mut self, name: &str, image: Rc<StyleImage>) {
        self.settle_hits();
        self.sprites.set_runtime(name, Some(image));
        self.images_changed();
    }

    /// Remove an image previously registered with [`Self::add_image`].
    /// Images loaded from a sprite sheet belong to the style.
    pub fn remove_image(&mut self, name: &str) -> Result<(), crate::Error> {
        if !self.sprites.current.images.get(name).is_some_and(|im| im.runtime) {
            return Err(crate::Error::Style(format!("no registered image {name:?}")));
        }
        self.settle_hits();
        self.sprites.set_runtime(name, None);
        self.images_changed();
        Ok(())
    }

    /// Remove an image by `name`, whether added at runtime or loaded from a sprite sheet.
    /// Sprite sheet entries with the same name stay hidden across density changes and late sheet
    /// arrivals until re-added or the style's sprite sources change.
    pub fn delete_image(&mut self, name: &str) -> Result<(), crate::Error> {
        if name.is_empty() {
            return Err(crate::Error::Style("expected a non-empty image name".into()));
        }
        if self.sprites.has_image(name) {
            self.settle_hits();
            self.sprites.remove_any(name);
            self.images_changed();
        } else {
            self.sprites.remove_any(name);
        }
        Ok(())
    }

    /// Atomically update runtime images. The JSON array contains pairs of
    /// name and either null (remove) or `[byte length, size, pixel ratio, sdf]`.
    /// Bytes follow entry order. Size is `[width, height]` for straight RGBA8
    /// or null for an encoded PNG, JPEG or WebP. Runtime images take priority
    /// over sprite sheets until removed, including sheets that arrive later.
    /// A zero base replaces all runtime images. A stale nonzero base returns
    /// zero without mutation so the caller can resend a complete snapshot.
    pub fn sync_images_json(&mut self, base: u32, json: &str, mut data: &[u8]) -> Result<u32, crate::Error> {
        use crate::Error::Style;
        if base != 0 && base != self.image_revision {
            return Ok(0);
        }
        type Entry = (String, Option<(usize, Option<[usize; 2]>, f64, bool)>);
        let entries: Vec<Entry> =
            serde_json::from_str(json).map_err(|e| Style(format!("invalid image updates: {e}")))?;
        let mut updates = Vec::with_capacity(entries.len());
        for (name, spec) in entries {
            if name.is_empty() {
                return Err(Style("expected a non-empty image name".into()));
            }
            let Some((len, size, ratio, sdf)) = spec else {
                updates.push((name, None));
                continue;
            };
            if !ratio.is_finite() || ratio <= 0.0 {
                return Err(Style(format!("invalid pixel ratio for image {name:?}")));
            }
            let Some((bytes, rest)) = data.split_at_checked(len) else {
                return Err(Style(format!("missing bytes for image {name:?}")));
            };
            data = rest;
            let image = if let Some([w, h]) = size {
                if w == 0 || h == 0 || w.checked_mul(h).and_then(|n| n.checked_mul(4)) != Some(len) {
                    return Err(Style(format!("invalid RGBA size for image {name:?}")));
                }
                Image { w, h, data: bytes.to_vec() }
            } else {
                Image::decode(bytes)
                    .filter(|image| image.w > 0 && image.h > 0)
                    .ok_or_else(|| Style(format!("cannot decode image {name:?}")))?
            };
            updates.push((name, Some(StyleImage::standalone(image, ratio, sdf))));
        }
        if !data.is_empty() {
            return Err(Style("unexpected trailing image bytes".into()));
        }
        // No mutation until every image can be installed.
        self.settle_hits();
        if base == 0 {
            let names: Vec<_> =
                self.sprites.images().iter().filter(|(_, im)| im.runtime).map(|(n, _)| n.clone()).collect();
            for name in names {
                self.sprites.set_runtime(&name, None);
            }
        }
        for (name, image) in updates {
            self.sprites.set_runtime(&name, image);
        }
        self.images_changed();
        Ok(self.image_revision)
    }

    pub(crate) fn advance_image_revision(&mut self) {
        self.image_revision = self.image_revision % i32::MAX as u32 + 1;
    }

    fn images_changed(&mut self) {
        self.advance_image_revision();
        // Buckets can retain both resolved icons and features selected by image expressions.
        // Keep decoded source tiles. Rebuild derived data before the next frame.
        for src in self.sources.values_mut() {
            src.clear_buckets();
        }
        self.reset_symbol_layout();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_map_names_follow_inserts_removals_and_retain() {
        let mut map = ImageMap::default();
        map.insert("a".into(), StyleImage::solid_for_test(1, 1, 1.));
        map.insert("b".into(), StyleImage::solid_for_test(1, 1, 1.));
        map.insert("c".into(), StyleImage::solid_for_test(1, 1, 1.));
        map.remove("a");
        map.retain(|name, _| name != "b");
        let mut names: Vec<_> = map.names().iter().cloned().collect();
        names.sort();
        assert_eq!(names, ["c"]);
        assert_eq!(map.keys().collect::<Vec<_>>(), ["c"]);
    }

    #[test]
    fn interleaved_sprite_parts_resolve_in_the_density_that_requested_them() {
        use crate::{Renderer, View, encode_png};
        let style = r#"{"version":8,"sprite":"/s","sources":{},"layers":[{"id":"b","type":"background","paint":{"background-pattern":"p"}}]}"#;
        let lo = View::tile(0, 0, 0, 32);
        let hi = View { pixel_ratio: 2., ..lo };
        let mut r = Renderer::new(style, lo).unwrap();
        assert_eq!(r.needs().len(), 2);
        r.provide("/s.json", Some(br#"{"p":{"x":0,"y":0,"width":4,"height":4}}"#));
        r.set_view(hi);
        assert_eq!(r.needs().len(), 2);
        // Finish the first sheet and start the second while viewing the latter.
        r.provide("/s.png", Some(&encode_png(&[255, 0, 0, 255].repeat(16), 4, 4).unwrap()));
        r.provide("/s@2x.png", Some(&encode_png(&[0, 0, 255, 255].repeat(64), 8, 8).unwrap()));
        assert_eq!(r.needs().len(), 1);
        r.set_view(lo);
        r.provide("/s@2x.json", Some(br#"{"p":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":2}}"#));
        for view in [lo, hi, lo, hi] {
            r.set_view(view);
            assert!(r.needs().is_empty());
            let color = if view == lo { [255, 0, 0, 255] } else { [0, 0, 255, 255] };
            assert!(r.render().unwrap().as_chunks::<4>().0.iter().all(|p| *p == color));
        }
        r.trim_tiles(false);
        assert!(r.needs().is_empty());
        r.set_view(lo);
        assert_eq!(r.needs().len(), 2);
        // The high-density draw may still be in progress.
        r.set_view(hi);
        assert!(r.needs().is_empty());
        let sheet = Rc::downgrade(&r.sprites.images()["p"].sheet);
        r.trim_tiles(false);
        r.set_view(lo);
        // No high-density draw since trim. Free its PNG before decoding the next.
        assert!(sheet.upgrade().is_none());
        assert_eq!(r.needs().len(), 2);
    }

    #[test]
    fn a_missing_sprite_part_settles_only_its_own_density() {
        use crate::{Renderer, View, encode_png};
        let style = r#"{"version":8,"sprite":"/s","sources":{},"layers":[]}"#;
        let lo = View::tile(0, 0, 0, 32);
        let hi = View { pixel_ratio: 1.25, ..lo };
        let mut r = Renderer::new(style, hi).unwrap();
        let png = encode_png(&[255, 0, 0, 255].repeat(16), 4, 4).unwrap();
        assert_eq!(r.needs().len(), 2);
        r.set_view(lo);
        r.provide("/s@2x.png", Some(&png));
        r.provide("/s@2x.json", None);
        assert_eq!(r.needs().len(), 2);
        r.provide("/s.json", Some(br#"{"standard":{"width":4,"height":4}}"#));
        r.provide("/s.png", Some(&png));
        r.set_view(hi);
        assert!(r.needs().is_empty());
        assert!(r.sprites.images().is_empty());
        std::assert_matches!(r.sprites.current.sources[0].png, Some(None));
        r.set_style(style).unwrap();
        r.set_view(lo);
        assert!(r.needs().is_empty());
        assert!(r.sprites.images().contains_key("standard"));
        r.set_style(&style.replace("/s", "/new")).unwrap();
        r.set_view(hi);
        assert_eq!(r.needs().len(), 2);
    }

    #[test]
    fn live_images_handle_removal_replacement_and_density_changes() {
        use crate::{Renderer, View, encode_png};
        let style = r#"{"version":8,"sprite":"/s","sources":{},"layers":[{"id":"bg","type":"background","paint":{"background-pattern":"p"}}]}"#;
        let mut view = View::tile(0, 0, 0, 32);
        let mut r = Renderer::new(style, view).unwrap();
        let png = |rgba: [u8; 4]| encode_png(&rgba.repeat(16), 4, 4).unwrap();
        let red = png([255, 0, 0, 255]);
        let blue = png([0, 0, 255, 255]);
        r.provide("/s.json", Some(br#"{"sheet":{"x":0,"y":0,"width":4,"height":4}}"#));
        r.provide("/s.png", Some(&red));
        assert!(r.remove_image("sheet").is_err());
        assert!(r.add_image("sheet", &blue, 1., false).is_err());
        assert!(r.add_image("p", &[], 1., false).is_err());
        assert!(r.add_image("p", &red, f64::NAN, false).is_err());
        let empty = r.render().unwrap();
        r.add_image("p", &red, 1., false).unwrap();
        assert!(r.add_image("p", &blue, 1., false).is_err());
        assert_eq!(&r.render().unwrap()[..4], &[255, 0, 0, 255]);
        r.remove_image("p").unwrap();
        assert!(r.remove_image("p").is_err());
        assert!(r.render().unwrap() == empty);
        r.add_image("p", &blue, 1., false).unwrap();
        r.set_style(style).unwrap();
        assert_eq!(&r.render().unwrap()[..4], &[0, 0, 255, 255]);
        view.pixel_ratio = 2.;
        r.set_view(view);
        r.provide("/s@2x.json", None);
        r.provide("/s@2x.png", None);
        assert!(r.add_image("sheet", &blue, 1., false).is_err());
        assert_eq!(&r.render().unwrap()[..4], &[0, 0, 255, 255]);
        r.remove_image("p").unwrap();
        r.add_image("again", &blue, 1., false).unwrap();
        view.pixel_ratio = 1.;
        r.set_view(view);
        assert!(r.needs().is_empty());
        assert_eq!(r.render().unwrap(), empty);
        r.remove_image("again").unwrap();
        assert!(r.sprites.images().contains_key("sheet"));
    }

    #[test]
    fn runtime_overrides_restore_each_density_and_reject_partial_batches() {
        use crate::{Renderer, View, encode_png};
        let style = r#"{"version":8,"sprite":"/s","sources":{},"layers":[]}"#;
        let mut view = View::tile(0, 0, 0, 32);
        let mut r = Renderer::new(style, view).unwrap();
        let sheet = br#"{"pin":{"x":0,"y":0,"width":1,"height":1}}"#;
        let red = [255, 0, 0, 255];
        let blue = [0, 0, 255, 255];
        let green = [0, 255, 0, 255];
        let pixel = |r: &Renderer| r.sprites.images()["pin"].image().data;

        // The 1x sheet arrives before the override. The 2x sheet arrives after.
        r.provide("/s.json", Some(sheet));
        r.provide("/s.png", Some(&encode_png(&red, 1, 1).unwrap()));
        let set = r#"[["pin",[4,[1,1],2,true]]]"#;
        let base = r.sync_images_json(0, set, &blue).unwrap();
        assert_eq!(r.sync_images_json(base + 1, "[]", &[]).unwrap(), 0);
        assert!(r.sprites.images()["pin"].sdf);
        assert_eq!(r.sprites.images()["pin"].pixel_ratio, 2.);
        view.pixel_ratio = 2.;
        r.set_view(view);
        r.provide("/s@2x.png", Some(&encode_png(&green, 1, 1).unwrap()));
        r.provide("/s@2x.json", Some(sheet));
        assert_eq!(pixel(&r), blue);
        let bad = r#"[["pin",null],["other",[1,null,1,false]]]"#;
        assert!(r.sync_images_json(base, bad, &[0]).is_err());
        assert!(r.sync_images_json(0, set, &blue[..3]).is_err());
        assert!(r.sync_images_json(base, set, &[0; 5]).is_err());
        assert!(r.sync_images_json(base, r#"[["pin",[4,[2,1],1,false]]]"#, &red).is_err());
        assert_eq!(pixel(&r), blue);
        assert_ne!(r.sync_images_json(base, r#"[["pin",null]]"#, &[]).unwrap(), 0);
        assert_eq!(pixel(&r), green);
        view.pixel_ratio = 1.;
        r.set_view(view);
        assert_eq!(pixel(&r), red);
    }

    #[test]
    fn shared_sheets_need_no_request_and_follow_density_and_budget() {
        use crate::{Renderer, SpriteCache, View, encode_png};
        let style = |url: &str| {
            format!(
                r#"{{"version":8,"sprite":"{url}","sources":{{}},"layers":[{{"id":"b","type":"background","paint":{{"background-pattern":"p"}}}}]}}"#
            )
        };
        let lo = View::tile(0, 0, 0, 32);
        let hi = View { pixel_ratio: 2., ..lo };
        let index = br#"{"p":{"x":0,"y":0,"width":4,"height":4}}"#;
        let png = |rgba: [u8; 4]| encode_png(&rgba.repeat(16), 4, 4).unwrap();
        let (red, blue) = ([255, 0, 0, 255], [0, 0, 255, 255]);
        let cache = SpriteCache::new(1 << 20);
        let start = |url: &str, view: View, cache: &SpriteCache| {
            let mut r = Renderer::new(&style(url), view).unwrap();
            r.set_sprite_cache(cache);
            r
        };
        let pixel = |r: &mut Renderer| r.render().unwrap()[..4].to_vec();

        // Two renderers wait for the same sheet. The second uses the first one's.
        let (mut first, mut late) = (start("/s", lo, &cache), start("/s", lo, &cache));
        assert_eq!((first.needs().len(), late.needs().len()), (2, 2));
        first.provide("/s.json", Some(index));
        assert_eq!(cache.size(), 0, "half a sheet is not shared");
        first.provide("/s.png", Some(&png(red)));
        late.provide("/s.json", Some(index));
        assert!(late.needs().is_empty());
        late.provide("/s.png", Some(&png(blue)));
        assert_eq!((pixel(&mut first), pixel(&mut late)), (red.to_vec(), red.to_vec()));

        // Another density has its own entry, also when a renderer switches to it.
        let mut dense = start("/s", hi, &cache);
        assert_eq!(dense.needs().len(), 2);
        dense.provide("/s@2x.json", Some(index));
        dense.provide("/s@2x.png", Some(&png(blue)));
        first.set_view(hi);
        assert!(first.needs().is_empty());
        assert_eq!(pixel(&mut first), blue);
        // So does a new style of the same renderer.
        let mut other = start("/other", lo, &cache);
        assert_eq!(other.needs().len(), 2);
        other.set_style(&style("/s")).unwrap();
        assert!(other.needs().is_empty());

        // Runtime images hide a shared sheet without changing it.
        other.sync_images_json(0, r#"[["p",[64,[4,4],1,false]]]"#, &blue.repeat(16)).unwrap();
        assert_eq!(pixel(&mut other), blue);
        assert_eq!(pixel(&mut start("/s", lo, &cache)), red);

        // Failures are retried. Sheets over the budget are not kept, and use updates the order.
        let mut failed = start("/x", lo, &cache);
        failed.provide("/x.json", Some(index));
        failed.provide("/x.png", None);
        assert!(failed.needs().is_empty());
        assert_eq!(start("/x", lo, &cache).needs().len(), 2);
        let small = SpriteCache::new(2 * (16 * 4 + 600));
        let load = |url: &str, limit: &SpriteCache| {
            let mut r = start(url, lo, limit);
            let fresh = !r.needs().is_empty();
            r.provide(&format!("{url}.json"), Some(index));
            r.provide(&format!("{url}.png"), Some(&png(red)));
            assert_eq!(pixel(&mut r), red);
            assert!(limit.size() <= 2 * (16 * 4 + 600) + 1024);
            fresh
        };
        assert_eq!(
            ["/a", "/b", "/a", "/c", "/a", "/b"].map(|u| load(u, &small)),
            [true, true, false, true, false, true]
        );
        assert!(load("/a", &SpriteCache::new(0)) && load("/a", &SpriteCache::new(0)));
    }

    #[test]
    fn urls() {
        assert_eq!(sprite_url("http://a/s", "@2x", ".json"), "http://a/s@2x.json");
        assert_eq!(sprite_url("http://a/s?k=1", "", ".png"), "http://a/s.png?k=1");
        assert_eq!(sprite_url("https://example.org?q=1", "@2x", ".png"), "https://example.org/@2x.png?q=1");
    }

    #[test]
    fn invalid_sprite_origins_do_not_alias_the_first_row_or_column() {
        let index = serde_json::json!({
            "default": { "width": 1, "height": 1 },
            "last": { "x": 1.0, "y": 1, "width": 1, "height": 1 },
            "negative": { "x": -1, "width": 1, "height": 1 },
            "fractional": { "y": 0.5, "width": 1, "height": 1 },
            "string": { "x": "1", "width": 1, "height": 1 },
            "null": { "y": null, "width": 1, "height": 1 },
        });
        let sheet = read_sheet(&index, Rc::new(Image { w: 2, h: 2, data: vec![0; 16] }));
        let images: HashMap<_, _> = sheet.images.into_iter().collect();
        assert_eq!(images.len(), 2);
        assert_eq!(images["default"].origin, [0, 0]);
        assert_eq!(images["last"].origin, [1, 1]);
    }

    #[test]
    fn invalid_pixel_ratio_stretch_and_content_are_rejected() {
        let index = serde_json::json!({
            "good": {
                "width": 10,
                "height": 10,
                "pixelRatio": 2,
                "stretchX": [[1, 4], [6, 9]],
                "stretchY": [[2, 8]],
                "content": [1, 2, 9, 8]
            },
            "zero_pr": { "width": 4, "height": 4, "pixelRatio": 0 },
            "neg_pr": { "width": 4, "height": 4, "pixelRatio": -2 },
            "str_pr": { "width": 4, "height": 4, "pixelRatio": "2" },
            "null_pr": { "width": 4, "height": 4, "pixelRatio": null },
            "bad_stretch_and_content": {
                "width": 10,
                "height": 10,
                "stretchX": [[5, 5]],
                "stretchY": [[8, 2]],
                "content": [5, 5, 5, 9]
            },
            "disjoint_stretch": {
                "width": 10,
                "height": 10,
                "stretchX": [[0, 2]],
                "stretchY": [[0, 2]],
                "content": [4, 4, 9, 9]
            },
            "oob_stretch_and_content": {
                "width": 10,
                "height": 10,
                "stretchX": [[0, 12]],
                "stretchY": [[-1, 5]],
                "content": [0, 0, 12, 10]
            }
        });
        let sheet = read_sheet(&index, Rc::new(Image { w: 10, h: 10, data: vec![0; 400] }));
        let images: HashMap<_, _> = sheet.images.into_iter().collect();
        assert!(!images.contains_key("zero_pr"));
        assert!(!images.contains_key("neg_pr"));
        assert!(!images.contains_key("str_pr"));
        assert!(!images.contains_key("null_pr"));
        assert_eq!(images["good"].pixel_ratio, 2.0);
        assert_eq!(images["good"].stretch_x.as_deref(), Some(&[[1.0, 4.0], [6.0, 9.0]][..]));
        assert_eq!(images["good"].stretch_y.as_deref(), Some(&[[2.0, 8.0]][..]));
        assert_eq!(images["good"].content, Some([1.0, 2.0, 9.0, 8.0]));
        assert!(images["bad_stretch_and_content"].stretch_x.is_none());
        assert!(images["bad_stretch_and_content"].stretch_y.is_none());
        assert!(images["bad_stretch_and_content"].content.is_none());
        assert!(images["disjoint_stretch"].stretch_x.is_none());
        assert!(images["disjoint_stretch"].stretch_y.is_none());
        assert_eq!(images["disjoint_stretch"].content, Some([4.0, 4.0, 9.0, 9.0]));
        assert!(images["oob_stretch_and_content"].stretch_x.is_none());
        assert!(images["oob_stretch_and_content"].stretch_y.is_none());
        assert!(images["oob_stretch_and_content"].content.is_none());

        use crate::{Renderer, View};
        let style = r#"{"version":8,"sources":{},"layers":[]}"#;
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 32)).unwrap();
        assert!(r.add_image_rgba("a", &[0; 4], [1, 1], r#"{"pixelRatio":0}"#).is_err());
        assert!(r.add_image_rgba("b", &[0; 4], [1, 1], r#"{"pixelRatio":"2"}"#).is_err());
        assert!(r.add_image_rgba("c", &[0; 4], [1, 1], r#"{"pixelRatio":null}"#).is_err());
        assert!(r.add_image_rgba("d", &[0; 4], [1, 1], "null").is_err());
        assert!(r.add_image_rgba("ok", &[0; 4], [1, 1], "{}").is_ok());
    }

    #[test]
    fn cut_padded_matches_legacy_padding() {
        // 6x5 sheet with translucent, transparent, and opaque pixels.
        let mut data = Vec::with_capacity(6 * 5 * 4);
        for y in 0..5u8 {
            for x in 0..6u8 {
                let a = match (x + y) % 4 {
                    0 => 0,
                    1 => 85,
                    2 => 170,
                    _ => 255,
                };
                data.extend_from_slice(&[x * 40 + 10, y * 50 + 20, (x ^ y) * 30, a]);
            }
        }
        let sheet = Rc::new(Image { w: 6, h: 5, data });
        let opts = serde_json::json!({});
        // Test interior sub-rect, 1x1 sub-rect, and out-of-bounds clipped sub-rect.
        for (origin, size) in [([1, 1], [3, 3]), ([2, 2], [1, 1]), ([4, 3], [4, 4])] {
            let img = StyleImage::new(Rc::clone(&sheet), origin, size, 1.0, &opts, false);
            let sub = img.image();
            let expected_icon = Texture::new(&sub.with_padding(), false);
            let expected_pattern = Texture::new(&sub.with_wrapped_padding(), false);
            assert_eq!(
                img.icon().level(crate::image::Filter::Nearest, crate::image::Filter::Nearest, 0.0).0.px,
                expected_icon.level(crate::image::Filter::Nearest, crate::image::Filter::Nearest, 0.0).0.px
            );
            assert_eq!(
                img.pattern().level(crate::image::Filter::Nearest, crate::image::Filter::Nearest, 0.0).0.px,
                expected_pattern.level(crate::image::Filter::Nearest, crate::image::Filter::Nearest, 0.0).0.px
            );
            assert_eq!(img.icon().is_opaque(), expected_icon.is_opaque());
            assert_eq!(img.pattern().is_opaque(), expected_pattern.is_opaque());
        }
    }

    #[test]
    fn sprite_image_mutations_replace_and_hide_across_densities() {
        use crate::{Renderer, View, encode_png};
        let style = |url: &str| {
            format!(
                r#"{{"version":8,"sprite":"{url}","sources":{{}},"layers":[{{"id":"bg","type":"background","paint":{{"background-pattern":"p"}}}}]}}"#
            )
        };
        let mut view = View::tile(0, 0, 0, 16);
        let mut r = Renderer::new(&style("/s"), view).unwrap();
        let red = [255, 0, 0, 255];
        let green = [0, 255, 0, 255];
        let blue = [0, 0, 255, 255];
        let sheet = br#"{"p":{"x":0,"y":0,"width":4,"height":4}}"#;

        // Removing a sprite image before its sheet arrives hides it once the sheet loads.
        r.delete_image("p").unwrap();
        r.provide("/s.json", Some(sheet));
        r.provide("/s.png", Some(&encode_png(&red.repeat(16), 4, 4).unwrap()));
        assert!(!r.sprites.images().contains_key("p"));
        let empty = r.render().unwrap();

        // Re-adding via set_image_rgba clears the tombstone and draws the new pixels.
        r.set_image_rgba("p", &green.repeat(16), [4, 4], r#"{"pixelRatio":1,"sdf":true}"#).unwrap();
        assert!(r.sprites.images()["p"].sdf);
        assert_eq!(r.sprites.images()["p"].pixel_ratio, 1.0);
        assert_eq!(&r.render().unwrap()[..4], &green);

        // Updating in place with set_image_rgba replaces the image without removing first.
        r.set_image_rgba("p", &blue.repeat(16), [4, 4], r#"{"pixelRatio":2}"#).unwrap();
        assert_eq!(r.sprites.images()["p"].pixel_ratio, 2.0);
        view.pixel_ratio = 2.;
        r.set_view(view);
        r.provide("/s@2x.json", Some(sheet));
        r.provide("/s@2x.png", Some(&encode_png(&red.repeat(16), 4, 4).unwrap()));
        assert_eq!(&r.render().unwrap()[..4], &blue);

        // Deleting after a replacement removes the image completely rather than restoring the sheet.
        r.delete_image("p").unwrap();
        assert!(!r.sprites.images().contains_key("p"));
        view.pixel_ratio = 1.;
        r.set_view(view);
        assert_eq!(r.render().unwrap(), empty);

        // Switching back to 2x keeps the sprite image hidden.
        view.pixel_ratio = 2.;
        r.set_view(view);
        assert!(!r.sprites.images().contains_key("p"));

        // Changing the style's sprite clears removal tombstones so the new sprite loads normally.
        r.set_style(&style("/s2")).unwrap();
        r.provide("/s2@2x.json", Some(sheet));
        r.provide("/s2@2x.png", Some(&encode_png(&red.repeat(16), 4, 4).unwrap()));
        assert!(r.sprites.images().contains_key("p"));
        assert_eq!(&r.render().unwrap()[..4], &red);
    }
}
