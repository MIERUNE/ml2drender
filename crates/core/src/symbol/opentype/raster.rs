use super::super::glyphs::{Glyph, Metrics};
use super::{EM, MAX_SIDE, light, sdf};
use harfrust::{Buffer, Feature, Font, ShapeOptions, ShaperFont, shape};
use skrifa::{MetadataProvider, Tag, instance::Location};
use std::sync::Arc;
use swash::{
    scale::{ScaleContext, image::Image},
    zeno::Vector,
};

// A synthetic weight needs more ink at partially covered edges. Apply
// the same curve once to the complete cluster so overlaps between marks
// and their base glyph do not receive a second increase in coverage.
fn bold_coverage(alpha: &mut [u8]) {
    static TABLE: std::sync::LazyLock<[u8; 256]> = std::sync::LazyLock::new(|| {
        std::array::from_fn(|a| {
            let uncovered = 1. - a as f64 / 255.;
            (255. * (1. - uncovered.powf(5. / 3.))).round() as u8
        })
    });
    let table = &*TABLE;
    for a in alpha {
        *a = table[*a as usize];
    }
}

// Each source mask must be tightly packed alpha. Validate before accumulating
// its bounds or using its row stride to index the combined mask.
fn valid_mask(image: &Image) -> bool {
    let p = image.placement;
    p.width <= MAX_SIDE as u32
        && p.height <= MAX_SIDE as u32
        && p.left.unsigned_abs() <= 1025
        && p.top.unsigned_abs() <= 1025
        && image.data.len() == p.width as usize * p.height as usize
}

/// Both libraries borrow the same sfnt. The hinting state belongs to this face.
pub(super) struct Face {
    bytes: Arc<Vec<u8>>,
    font: Font,
    key: swash::CacheKey,
    light: Option<light::Rasterizer>,
    /// Selected position on the axes of a variable font.
    location: Location,
    #[cfg(feature = "render-tests")]
    pub fixture: Option<FixtureRaster>,
}

#[cfg(feature = "render-tests")]
pub(super) struct FixtureRaster {
    pub scale: f32,
    pub bold: bool,
    pub last_resort: bool,
}

impl Face {
    pub fn new(bytes: Arc<Vec<u8>>, variations: &[([u8; 4], u32)]) -> Option<Self> {
        let shared: Arc<dyn AsRef<[u8]> + Send + Sync> = bytes.clone();
        let font = Font::new(shared, 0)?;
        if !(16..=16384).contains(&font.units_per_em()) {
            return None;
        }
        // GL JS loads a face without a weight, which the browser draws at 400. The
        // default of a variable font can differ (Noto Sans JP starts at 100).
        let axes = skrifa::FontRef::from_index(&bytes, 0).ok()?.axes();
        let location = axes.location(
            std::iter::once((Tag::new(b"wght"), 400.))
                .chain(variations.iter().map(|(tag, v)| (Tag::new(tag), f32::from_bits(*v)))),
        );
        let font = if axes.is_empty() {
            font
        } else {
            font.instance_builder().normalized_coords(location.coords().iter().copied()).build()
        };
        let key = swash::FontRef::from_index(&bytes, 0)?.key;
        // CFF, or TrueType the autohinter rejects, uses the swash outline path.
        let light = if bytes.starts_with(b"OTTO") { None } else { light::Rasterizer::new(&bytes, &location) };
        Some(Self {
            bytes,
            font,
            key,
            light,
            location,
            #[cfg(feature = "render-tests")]
            fixture: None,
        })
    }

    pub fn host_rasterizer(&mut self) -> &mut light::Rasterizer {
        self.light.get_or_insert_with(Default::default)
    }

    pub fn covers(&self, cp: u32) -> bool {
        ShaperFont::new(&self.font).nominal_glyph(cp).is_some_and(|id| id.to_u32() != 0)
    }

    pub fn draw(&self, ctx: &mut ScaleContext, text: &str, vertical: bool, linear: bool) -> Option<Glyph> {
        let shaper = ShaperFont::new(&self.font);
        let mut buffer = Buffer::new();
        let c = text.chars().next()?;
        if super::arabic::unshaped(c).is_some() {
            super::arabic::contextual_input(text, &mut buffer)?;
        } else {
            buffer.push_str(text);
        }
        // No language is supplied by the style. Use the font's default language system.
        buffer.guess_segment_properties();
        let vert: [Feature; 1] = ["vert=1".parse().ok()?];
        let opts = if vertical { ShapeOptions::new().features(&vert) } else { ShapeOptions::new() };
        shape(&shaper, &mut buffer, opts).ok()?;
        if buffer.glyph_infos().len() > 64 {
            return None;
        }
        #[cfg(feature = "render-tests")]
        let (em, bold, last_resort) =
            self.fixture.as_ref().map_or((EM, false, false), |f| (EM * f.scale, f.bold, f.last_resort));
        #[cfg(not(feature = "render-tests"))]
        let (em, bold, last_resort) = (EM, false, false);
        let scale = em as f64 / f64::from(self.font.units_per_em());
        let mut layers = Vec::new();
        let (mut x, mut y) = (0., 0.);
        let mut left = i64::MAX;
        let mut right = i64::MIN;
        let mut top = i64::MIN;
        let mut bottom = i64::MAX;
        for (info, pos) in buffer.glyph_infos().iter().zip(buffer.glyph_positions()) {
            let id = u16::try_from(info.glyph_id).ok()?;
            if id == 0 && !last_resort {
                return None;
            }
            // Snap only the raster origin. Retain the fractional advances of the shaped run.
            let dx = ((x + f64::from(pos.x_offset) * scale) * 4.).round() / 4.;
            let dy = (y + f64::from(pos.y_offset) * scale).round();
            x += f64::from(pos.x_advance) * scale;
            y += f64::from(pos.y_advance) * scale;
            if dx.abs() > 1024. || dy.abs() > 1024. || x.abs() > 1024. || y.abs() > 1024. {
                return None;
            }
            let offset = Vector::new(dx.fract() as f32, 0.);
            let image = if let Some(light) = &self.light
                && !bold
                && em == EM
            {
                light.raster(&self.bytes, &self.location, id, offset)?
            } else {
                let font = swash::FontRef { data: &self.bytes, offset: 0, key: self.key };
                let mut outline = ctx
                    .builder(font)
                    .size(em)
                    .hint(true)
                    .normalized_coords(self.location.coords().iter().map(|c| c.to_bits()))
                    .build()
                    .scale_outline(id)?;
                if outline.is_empty() {
                    continue;
                }
                if bold {
                    // Center a 1/32 em stroke without changing the shaped advance.
                    let s = em / 64.;
                    outline.embolden(s, s);
                    outline.transform(&swash::zeno::Transform::translation(-s, -s));
                }
                light::swash_mask(&outline, offset)?
            };
            if !valid_mask(&image) {
                return None;
            }
            let p = image.placement;
            if p.width == 0 || p.height == 0 {
                continue;
            }
            let u = dx.trunc() as i64 + i64::from(p.left);
            let v = dy as i64 + i64::from(p.top);
            left = left.min(u);
            right = right.max(u + i64::from(p.width));
            top = top.max(v);
            bottom = bottom.min(v - i64::from(p.height));
            if right - left > i64::from(MAX_SIDE) || top - bottom > i64::from(MAX_SIDE) {
                return None;
            }
            layers.push((u, v, image));
        }
        // Blank glyphs, including spaces, still advance the pen.
        if layers.is_empty() {
            left = 0;
            right = 0;
            top = 0;
            bottom = 0;
        }
        let (w, h) = ((right - left) as usize, (top - bottom) as usize);
        let mut alpha = vec![0u8; w * h];
        for (u, v, img) in layers {
            let offset = (top - v) as usize * w + (u - left) as usize;
            let stride = img.placement.width as usize;
            for (i, &a) in img.data.iter().enumerate() {
                let pixel = &mut alpha[offset + i / stride * w + i % stride];
                *pixel = a + ((u16::from(*pixel) * (255 - u16::from(a)) + 127) / 255) as u8;
            }
        }
        if self.light.as_ref().is_some_and(|r| r.synthetic_bold) {
            bold_coverage(&mut alpha);
        }
        // Local glyphs have twice the resolution of the 24 px PBF atlas.
        let metrics = Metrics {
            width: w as f64 / 2.,
            height: h as f64 / 2.,
            left: left as f64 / 2. + 0.5,
            top: top as f64 / 2. - 27.5,
            advance: x / 2.,
        };
        Glyph::local(&sdf::encode(&alpha, w, h, linear), metrics)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bold_edges_preserve_coverage_order_and_endpoints() {
        let mut coverage: [u8; 256] = std::array::from_fn(|i| i as u8);
        bold_coverage(&mut coverage);
        assert_eq!((coverage[0], coverage[255]), (0, 255));
        assert!(coverage.is_sorted());
        assert!(coverage.iter().enumerate().all(|(i, &v)| v as usize >= i));
        assert!(coverage[128] > 128);
    }

    #[test]
    fn only_bounded_tightly_packed_masks_reach_the_compositor() {
        let mut image = Image::default();
        image.placement.width = 2;
        image.placement.height = 3;
        image.data = vec![0; 6];
        assert!(valid_mask(&image));
        image.placement.left = i32::MAX;
        assert!(!valid_mask(&image));
        image.placement.left = 0;
        image.placement.top = i32::MIN;
        assert!(!valid_mask(&image));
        image.placement.top = 0;
        image.data.pop();
        assert!(!valid_mask(&image));
        image.data.extend([0, 0]);
        assert!(!valid_mask(&image));
        image.placement.width = u32::MAX;
        image.placement.height = u32::MAX;
        assert!(!valid_mask(&image));
    }
}
