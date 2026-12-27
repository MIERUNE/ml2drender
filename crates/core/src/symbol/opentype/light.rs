//! Light autohinting for TrueType, with a bounded mask for both outline formats.
use skrifa::{
    FontRef, GlyphId, MetadataProvider,
    instance::{Location, Size},
    outline::{DrawSettings, Engine, HintingInstance, HintingOptions, OutlinePen, SmoothMode},
};
use swash::{
    scale::{image::Image, outline::Outline},
    zeno::{Command, Format, Mask, Origin, Vector},
};

const MAX_COMMANDS: usize = 32768;
const MAX_COORD: f32 = 1024.;

fn valid_point(p: Vector) -> bool {
    p.x.abs() <= MAX_COORD && p.y.abs() <= MAX_COORD
}

fn valid_outline(commands: usize, points: &[Vector]) -> bool {
    commands <= MAX_COMMANDS && points.len() <= 3 * commands && points.iter().copied().all(valid_point)
}

pub(super) fn swash_mask(outline: &Outline, offset: Vector) -> Option<Image> {
    if !valid_outline(outline.verbs().len(), outline.points()) {
        return None;
    }
    raster(&mut Mask::new(outline.path()), offset)
}

#[derive(Default)]
struct Path {
    commands: Vec<Command>,
    last: Vector,
    invalid: bool,
    fine: bool,
}
impl Path {
    fn add(&mut self, cmd: Command, end: Vector) {
        if self.invalid || self.commands.len() >= MAX_COMMANDS || !valid_point(end) {
            self.invalid = true;
            return;
        }
        self.last = end;
        self.commands.push(cmd);
    }
}
impl OutlinePen for Path {
    fn move_to(&mut self, x: f32, y: f32) {
        self.add(Command::MoveTo((x, y).into()), (x, y).into());
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.add(Command::LineTo((x, y).into()), (x, y).into());
    }
    fn quad_to(&mut self, a: f32, b: f32, x: f32, y: f32) {
        let start = self.last;
        let control = Vector::new(a, b);
        let end = Vector::new(x, y);
        if !valid_point(control) || !valid_point(end) {
            self.invalid = true;
            return;
        }
        // For n equal steps the per-axis error is bounded by |P0 - 2P1 + P2| / (4n²).
        // For quarter-grid masks flatten within 1/16 texel before rounding
        // to the quarter-texel grid. Otherwise retain the 1/6 texel bound.
        let factor = if self.fine { 4. } else { 1.5 };
        let chord = start + end - control * 2.;
        let n = ((chord.x.abs().max(chord.y.abs()) * factor).sqrt().ceil() as usize).max(1);
        if self.invalid || n > MAX_COMMANDS - self.commands.len() {
            self.invalid = true;
            return;
        }
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let u = 1. - t;
            let p = start * (u * u) + control * (2. * t * u) + end * (t * t);
            self.add(Command::LineTo(p), p);
        }
    }
    fn curve_to(&mut self, a: f32, b: f32, c: f32, d: f32, x: f32, y: f32) {
        if !valid_point((a, b).into()) || !valid_point((c, d).into()) {
            self.invalid = true;
            return;
        }
        self.add(Command::CurveTo((a, b).into(), (c, d).into(), (x, y).into()), (x, y).into());
    }
    fn close(&mut self) {
        self.add(Command::Close, self.last);
    }
}

/// Use light autohinting for declared fonts unless the local host requests
/// unhinted outlines on a four-scanline-per-texel grid.
#[derive(Default)]
pub(super) struct Rasterizer {
    pub hints: Option<HintingInstance>,
    pub synthetic_bold: bool,
}
impl Rasterizer {
    pub fn new(data: &[u8], location: &Location) -> Option<Self> {
        let outlines = FontRef::from_index(data, 0).ok()?.outline_glyphs();
        let options = HintingOptions { engine: Engine::Auto(None), target: SmoothMode::Light.into() };
        HintingInstance::new(&outlines, Size::new(super::EM), location, options)
            .ok()
            .map(|hints| Self { hints: Some(hints), synthetic_bold: false })
    }

    pub fn raster(&self, data: &[u8], location: &Location, id: u16, offset: Vector) -> Option<Image> {
        let glyph = FontRef::from_index(data, 0).ok()?.outline_glyphs().get(GlyphId::new(id as u32))?;
        let quarter_grid = self.hints.is_none() || self.synthetic_bold;
        let mut path = Path { fine: quarter_grid, ..Path::default() };
        let settings = match &self.hints {
            Some(hints) => DrawSettings::hinted(hints, false),
            None => DrawSettings::unhinted(Size::new(super::EM), location),
        };
        glyph.draw(settings, &mut path).ok()?;
        if path.invalid {
            return None;
        }
        if path.commands.is_empty() {
            return Some(Image::default());
        }
        if quarter_grid {
            // Snap after flattening. This preserves the original quadratic
            // control points and leaves horizontal subpixel positioning intact.
            for cmd in &mut path.commands {
                let snap = |v: &mut Vector| v.y = (v.y * 4.).round() / 4.;
                match cmd {
                    Command::MoveTo(p) | Command::LineTo(p) => snap(p),
                    Command::CurveTo(a, b, c) => {
                        snap(a);
                        snap(b);
                        snap(c);
                    }
                    Command::QuadTo(..) | Command::Close => {}
                }
            }
        }
        let fill = raster(&mut Mask::new(path.commands.as_slice()), offset)?;
        if !self.synthetic_bold || fill.data.is_empty() {
            return Some(fill);
        }
        // Stroke the contours symmetrically without changing the advance.
        // The fill and stroke masks use the same bounds checks.
        let mut stroke = swash::zeno::Stroke::new(super::EM * 0.03);
        stroke.join(swash::zeno::Join::Round);
        let mut ink = raster(Mask::new(path.commands.as_slice()).style(stroke), offset)?;
        let (src, dst) = (fill.placement, ink.placement);
        let x = usize::try_from(src.left - dst.left).ok()?;
        let y = usize::try_from(dst.top - src.top).ok()?;
        let (width, stride) = (src.width as usize, dst.width as usize);
        if x + width > stride || y + src.height as usize > dst.height as usize {
            return None;
        }
        for (row, line) in fill.data.chunks_exact(width).enumerate() {
            let start = (y + row) * stride + x;
            for (&a, b) in line.iter().zip(&mut ink.data[start..start + width]) {
                *b = a + ((u16::from(*b) * (255 - u16::from(a)) + 127) / 255) as u8;
            }
        }
        Some(ink)
    }
}

fn raster<D: swash::zeno::PathData>(mask: &mut Mask<'_, '_, D>, offset: Vector) -> Option<Image> {
    let mut data = Vec::new();
    let mut valid = false;
    mask.format(Format::Alpha).origin(Origin::BottomLeft).offset(offset).render_offset(offset).inspect(|fmt, w, h| {
        if w <= super::MAX_SIDE as u32 && h <= super::MAX_SIDE as u32 {
            valid = true;
            data.resize(fmt.buffer_size(w, h), 0);
        }
    });
    if !valid {
        return None;
    }
    if data.is_empty() {
        return Some(Image::default());
    }
    let placement = mask.render_into(&mut data, None);
    Some(Image { data, placement, ..Image::default() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_outline_paths_bound_commands_and_control_points() {
        let edge = Vector::new(-MAX_COORD, MAX_COORD);
        assert!(valid_outline(MAX_COMMANDS, &[edge]));
        assert!(!valid_outline(MAX_COMMANDS + 1, &[edge]));
        for x in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, MAX_COORD + 1., -MAX_COORD - 1.] {
            assert!(!valid_outline(2, &[edge, Vector::new(x, 0.), edge]));
            let mut path = Path::default();
            path.quad_to(x, 0., 1., 1.);
            assert!(path.invalid);
            let mut path = Path::default();
            path.curve_to(0., x, 1., 1., 1., 1.);
            assert!(path.invalid);
            let mut path = Path::default();
            path.curve_to(0., 0., x, 1., 1., 1.);
            assert!(path.invalid);
        }
    }
}
