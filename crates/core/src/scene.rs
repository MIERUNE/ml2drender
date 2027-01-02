//! Pre-rasterization 2D scene capture for experimental output backends (e.g. CLI terminal map).
//!
//! Gated behind the opt-in `scene-capture` feature so default `ml2drender` and `ml2drender-wasm`
//! builds pay zero code-size or runtime overhead.

/// Ordered vector and label primitives captured in screen pixel coordinates during a frame render.
#[derive(Clone, Debug, Default)]
pub struct Scene {
    pub width: usize,
    pub height: usize,
    pub items: Vec<SceneItem>,
}

impl Scene {
    pub(crate) fn new(width: usize, height: usize) -> Self {
        Self { width, height, items: Vec::new() }
    }

    /// Mark a layer that drew something the vector primitives cannot reproduce.
    pub(crate) fn require_raster(&mut self, layer_id: usize) {
        if !matches!(self.items.last(), Some(SceneItem::RequiresRaster { layer_id: last }) if *last == layer_id) {
            self.items.push(SceneItem::RequiresRaster { layer_id });
        }
    }

    pub(crate) fn push_background(&mut self, color: [u8; 4]) {
        if color[3] > 0 {
            self.items.push(SceneItem::Background { color });
        }
    }

    pub(crate) fn push_fill(
        &mut self,
        color: [u8; 4],
        outline: Option<[u8; 4]>,
        points: &[[f64; 2]],
        ring_lens: &[usize],
        clip: [usize; 4],
    ) {
        if (color[3] == 0 && outline.is_none_or(|o| o[3] == 0)) || points.is_empty() || ring_lens.is_empty() {
            return;
        }
        self.items.push(SceneItem::Fill {
            color,
            outline,
            points: points.to_vec(),
            ring_lens: ring_lens.to_vec(),
            clip,
        });
    }

    pub(crate) fn push_fill_triangle(&mut self, color: [u8; 4], tri: [[f64; 2]; 3], clip: [usize; 4]) {
        if color[3] == 0 {
            return;
        }
        if let Some(SceneItem::FillTriangles { color: prev_color, verts, clip: prev_clip }) = self.items.last_mut()
            && *prev_color == color
            && *prev_clip == clip
        {
            verts.extend_from_slice(&tri);
            return;
        }
        self.items.push(SceneItem::FillTriangles { color, verts: tri.to_vec(), clip });
    }

    pub(crate) fn push_line(
        &mut self,
        color: [u8; 4],
        width: f64,
        points: impl Iterator<Item = Option<[f64; 2]>>,
        clip: [usize; 4],
    ) {
        if color[3] == 0 || !width.is_finite() || width <= 0.0 {
            return;
        }
        let can_append = matches!(
            self.items.last(),
            Some(SceneItem::Line { color: c, width: w, clip: cl, .. })
                if *c == color && (*w - width).abs() <= 1e-6 && *cl == clip
        );
        let mut cur = Vec::new();
        if can_append {
            let Some(SceneItem::Line { paths, .. }) = self.items.last_mut() else { unreachable!() };
            for pt in points.chain([None]) {
                if let Some([x, y]) = pt
                    && x.is_finite()
                    && y.is_finite()
                {
                    cur.push([x, y]);
                } else if cur.len() >= 2 {
                    paths.push(std::mem::take(&mut cur));
                } else {
                    cur.clear();
                }
            }
            return;
        }
        let mut paths = Vec::new();
        for pt in points.chain([None]) {
            if let Some([x, y]) = pt
                && x.is_finite()
                && y.is_finite()
            {
                cur.push([x, y]);
            } else if cur.len() >= 2 {
                paths.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
        if !paths.is_empty() {
            self.items.push(SceneItem::Line { color, width, paths, clip });
        }
    }

    pub(crate) fn push_circle(
        &mut self,
        center: [f64; 2],
        radius: f64,
        fill: [u8; 4],
        stroke: [u8; 4],
        stroke_width: f64,
    ) {
        if !center[0].is_finite() || !center[1].is_finite() || !radius.is_finite() {
            return;
        }
        if fill[3] == 0 && (stroke[3] == 0 || stroke_width <= 0.0) {
            return;
        }
        self.items.push(SceneItem::Circle { center, radius, fill, stroke, stroke_width });
    }

    #[expect(clippy::too_many_arguments)]
    pub(crate) fn push_label(
        &mut self,
        layer_id: usize,
        text: String,
        anchor: [f64; 2],
        layout: LabelLayout,
        color: [u8; 4],
        halo: Option<[u8; 4]>,
        sort_key: f64,
    ) {
        if text.is_empty() || !anchor[0].is_finite() || !anchor[1].is_finite() || color[3] == 0 {
            return;
        }
        self.items.push(SceneItem::Label { layer_id, text, anchor, layout, color, halo, sort_key });
    }
}

/// Character-cell metrics of a text output. One em of text is one row high, whatever `text-size` says.
pub struct TextCells {
    /// Cell width and height in CSS pixels. The grid starts at the top left of the view.
    pub size: [f64; 2],
    /// Splits text into units that must stay together: the byte length and column count of each,
    /// covering all of the text. Controls and zero-width spaces take no columns.
    pub measure: Box<dyn Fn(&str) -> Vec<(usize, u8)>>,
}

/// A label broken into lines, measured in columns.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CellText {
    pub lines: Vec<(String, usize)>,
    /// Columns of the longest line.
    pub width: usize,
    /// Horizontal alignment of the lines (0 to 1). `None` follows the placed variable anchor.
    pub(crate) justify: Option<f64>,
}

/// Alignment within the text box (0 to 1) and displacement in em units.
#[derive(Clone, Copy, Debug)]
pub struct LabelLayout {
    pub align: [f64; 2],
    pub offset_em: [f64; 2],
}

impl Default for LabelLayout {
    fn default() -> Self {
        Self { align: [0.5; 2], offset_em: [0.; 2] }
    }
}

/// One captured vector primitive or placed text/emoji label in style draw order.
#[derive(Clone, Debug)]
pub enum SceneItem {
    /// This layer drew something the vector primitives cannot reproduce. Use the composited frame for the base.
    RequiresRaster {
        layer_id: usize,
    },
    Background {
        color: [u8; 4],
    },
    /// Composited background through the terrain layer, premultiplied over black.
    /// Row-major RGB, with the dimensions of the scene.
    Terrain {
        pixels: Vec<[u8; 3]>,
    },
    Fill {
        color: [u8; 4],
        outline: Option<[u8; 4]>,
        points: Vec<[f64; 2]>,
        ring_lens: Vec<usize>,
        clip: [usize; 4],
    },
    /// Batched projected fill triangles (`verts.len()` is a multiple of 3) sharing color and clip.
    FillTriangles {
        color: [u8; 4],
        verts: Vec<[f64; 2]>,
        clip: [usize; 4],
    },
    Line {
        color: [u8; 4],
        width: f64,
        paths: Vec<Vec<[f64; 2]>>,
        clip: [usize; 4],
    },
    Circle {
        center: [f64; 2],
        radius: f64,
        fill: [u8; 4],
        stroke: [u8; 4],
        stroke_width: f64,
    },
    Label {
        /// Groups labels for sorting within one layer. Scene order determines layer priority.
        layer_id: usize,
        text: String,
        anchor: [f64; 2],
        layout: LabelLayout,
        color: [u8; 4],
        halo: Option<[u8; 4]>,
        sort_key: f64,
    },
    /// A label that placement put at this column and row, already clear of the others.
    CellLabel {
        layer_id: usize,
        cell: [usize; 2],
        text: std::sync::Arc<CellText>,
        justify: f64,
        color: [u8; 4],
        halo: Option<[u8; 4]>,
    },
}

/// Convert premultiplied float RGBA (`0..=1`) to straight RGBA8 (`0..=255`).
pub(crate) fn rgba8(c: [f32; 4]) -> [u8; 4] {
    let a = c[3].clamp(0.0, 1.0);
    if a <= 0.0 {
        return [0; 4];
    }
    let unpre = |v: f32| ((v / a).clamp(0.0, 1.0) * 255.0).round() as u8;
    [unpre(c[0]), unpre(c[1]), unpre(c[2]), (a * 255.0).round() as u8]
}
