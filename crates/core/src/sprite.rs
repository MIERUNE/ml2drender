//! Sprites (style `sprite`): JSON index + sheet image, `@2x` for pixel ratios above 1.
//! Images of sprite `id` are registered as `id:name`, except for the `default` sprite.

use crate::hash::HashMap;
use crate::image::{Image, Texture};
use serde_json::Value as J;
use std::cell::OnceCell;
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
        self.pattern.get_or_init(|| Texture::new(&self.image().with_wrapped_padding(), false))
    }

    /// The image with 1px transparent padding, as packed for icons.
    pub fn icon(&self) -> &Texture {
        self.icon.get_or_init(|| Texture::new(&self.image().with_padding(), false))
    }

    fn image(&self) -> Image {
        self.sheet.sub_image(self.origin[0], self.origin[1], self.w, self.h)
    }

    #[cfg(test)]
    pub(crate) fn solid_for_test(w: usize, h: usize, pixel_ratio: f64) -> Rc<StyleImage> {
        Self::standalone(Image { w, h, data: vec![255u8; w * h * 4] }, pixel_ratio, false)
    }

    fn standalone(image: Image, pixel_ratio: f64, sdf: bool) -> Rc<StyleImage> {
        Rc::new(StyleImage {
            w: image.w,
            h: image.h,
            runtime: true,
            sheet: Rc::new(image),
            origin: [0, 0],
            pixel_ratio,
            sdf,
            pattern: OnceCell::new(),
            icon: OnceCell::new(),
            stretch_x: None,
            stretch_y: None,
            content: None,
            text_fit_width: None,
            text_fit_height: None,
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
    sources: Vec<Source>,
    pub images: HashMap<String, Rc<StyleImage>>,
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

impl SpriteSpec {
    pub fn parse(sprite: &J) -> Vec<Self> {
        let list = match sprite {
            J::String(url) => vec![Self { id: "default".into(), url: url.clone() }],
            J::Array(a) => a
                .iter()
                .filter_map(|s| Some(Self { id: s["id"].as_str()?.to_string(), url: s["url"].as_str()?.to_string() }))
                .collect(),
            _ => Vec::new(),
        };
        list.into_iter().filter(|s| !s.url.is_empty()).collect()
    }
}

impl Sprites {
    pub fn new(specs: &[SpriteSpec], pixel_ratio: f64) -> Sprites {
        let format = if pixel_ratio > 1.0 { "@2x" } else { "" };
        Sprites {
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
            images: HashMap::default(),
        }
    }

    pub(crate) fn reload(&mut self, specs: &[SpriteSpec], pixel_ratio: f64) {
        self.sources = Self::new(specs, pixel_ratio).sources;
        self.images.retain(|_, image| image.runtime);
    }

    pub fn needs(&self) -> Vec<String> {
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

    pub fn provide(&mut self, url: &str, bytes: Option<&[u8]>) {
        let mut changed = false;
        for s in &mut self.sources {
            if s.json.is_none() && s.json_url == url {
                s.json = Some(bytes.and_then(|b| serde_json::from_slice(b).ok()));
                changed = true;
            }
            if s.png.is_none() && s.png_url == url {
                s.png = Some(bytes.and_then(Image::decode).map(Rc::new));
                changed = true;
            }
        }
        if !changed {
            return;
        }
        for s in &mut self.sources {
            let (Some(Some(json)), Some(Some(sheet))) = (&s.json, &s.png) else { continue };
            for (name, e) in json.as_object().into_iter().flatten() {
                let key = if s.id == "default" { name.clone() } else { format!("{}:{name}", s.id) };
                if self.images.contains_key(&key) {
                    continue;
                }
                let n = |k: &str| e[k].as_f64().filter(|n| n.fract() == 0.0).unwrap_or(0.0) as usize;
                let (w, h) = (n("width"), n("height"));
                let origin = [n("x"), n("y")];
                if w == 0 || h == 0 || w > sheet.w.saturating_sub(origin[0]) || h > sheet.h.saturating_sub(origin[1]) {
                    continue;
                }
                let ranges = |k: &str| {
                    e[k].as_array().map(|a| {
                        a.iter().map(|r| [r[0].as_f64().unwrap_or(0.0), r[1].as_f64().unwrap_or(0.0)]).collect()
                    })
                };
                let content = e["content"]
                    .as_array()
                    .filter(|c| c.len() == 4)
                    .map(|c| std::array::from_fn(|i| c[i].as_f64().unwrap_or(0.0)));
                self.images.insert(
                    key,
                    Rc::new(StyleImage {
                        pixel_ratio: e["pixelRatio"].as_f64().unwrap_or(1.0),
                        sdf: e["sdf"].as_bool().unwrap_or(false),
                        w,
                        h,
                        runtime: false,
                        sheet: Rc::clone(sheet),
                        origin,
                        pattern: OnceCell::new(),
                        icon: OnceCell::new(),
                        stretch_x: ranges("stretchX"),
                        stretch_y: ranges("stretchY"),
                        content,
                        text_fit_width: e["textFitWidth"].as_str().map(String::from),
                        text_fit_height: e["textFitHeight"].as_str().map(String::from),
                    }),
                );
            }
            // Drop the parsed index JSON and extra sheet handle once unpacked; `Some(None)` keeps
            // `needs()` and `provide()` from requesting or unpacking this source again.
            s.json = Some(None);
            s.png = Some(None);
        }
    }
}

impl crate::Renderer {
    /// Register an encoded PNG, JPEG or WebP for icons, patterns and image expressions.
    /// The image survives density changes and style updates with the same sprite sources.
    /// A registered name must be unused. Call \`needs()\` again after changing images.
    pub fn add_image(&mut self, name: &str, bytes: &[u8], pixel_ratio: f64, sdf: bool) -> Result<(), crate::Error> {
        if name.is_empty() || !pixel_ratio.is_finite() || pixel_ratio <= 0.0 {
            return Err(crate::Error::Style("expected an image name and a positive pixel ratio".into()));
        }
        if self.sprites.images.contains_key(name) {
            return Err(crate::Error::Style(format!("image {name:?} already exists")));
        }
        let image = Image::decode(bytes)
            .filter(|image| image.w > 0 && image.h > 0)
            .ok_or_else(|| crate::Error::Style(format!("cannot decode image {name:?}")))?;
        self.sprites.images.insert(name.into(), StyleImage::standalone(image, pixel_ratio, sdf));
        self.images_changed();
        Ok(())
    }

    /// Remove an image previously registered with [\`Self::add_image\`].
    /// Images loaded from a sprite sheet belong to the style.
    pub fn remove_image(&mut self, name: &str) -> Result<(), crate::Error> {
        if !self.sprites.images.get(name).is_some_and(|im| im.runtime) {
            return Err(crate::Error::Style(format!("no registered image {name:?}")));
        }
        self.sprites.images.remove(name);
        self.images_changed();
        Ok(())
    }

    fn images_changed(&mut self) {
        // Buckets can retain both resolved icons and features selected by image expressions.
        // Keep decoded source tiles. Rebuild derived data before the next frame.
        for src in self.sources.values_mut() {
            src.buckets.get_mut().clear();
        }
        *self.glyph_plan.get_mut() = None;
        self.fades = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(&r.render().unwrap()[..4], &[0, 0, 255, 255]);
    }

    #[test]
    fn urls() {
        assert_eq!(sprite_url("http://a/s", "@2x", ".json"), "http://a/s@2x.json");
        assert_eq!(sprite_url("http://a/s?k=1", "", ".png"), "http://a/s.png?k=1");
        assert_eq!(sprite_url("https://example.org?q=1", "@2x", ".png"), "https://example.org/@2x.png?q=1");
    }
}
