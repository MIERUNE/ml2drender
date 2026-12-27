//! Direct vector + readable terminal label rendering from `ml2drender::Scene`.
//!
//! Renders fills into cell background colors (and sub-cell Braille edges), streets/rivers/circles
//! directly onto the 2×4 Braille dot grid in style draw order, and places readable Unicode/CJK/emoji
//! labels as whole terminal cells with display-width measurement and collision detection.

use super::braille::{ASCII_RAMP, BRAILLE_BIT, Cell, CellGrid, RenderMode, dist2, luma};
use ml2drender::{Scene, SceneItem};

/// A single displayable grapheme cluster and its terminal cell width (`1` or `2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grapheme<'a> {
    pub text: &'a str,
    pub width: u8,
}

/// Units and column counts for core text layout. Keeps controls and zero-width spaces, which it
/// needs for line breaks, as units of no width.
pub fn measure_text(s: &str) -> Vec<(usize, u8)> {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;

    s.graphemes(true)
        .map(|g| (g.len(), if g.chars().any(char::is_control) { 0 } else { g.width().min(2) as u8 }))
        .collect()
}

/// Skip isolated zero-width marks and controls before emitting terminal text.
pub fn split_graphemes(s: &str) -> Vec<Grapheme<'_>> {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;

    s.graphemes(true)
        .filter(|text| !text.chars().any(char::is_control))
        .filter_map(|text| {
            let width = text.width();
            (width > 0).then_some(Grapheme { text, width: width.min(2) as u8 })
        })
        .collect()
}

#[cfg(test)]
fn display_width(s: &str) -> usize {
    split_graphemes(s).iter().map(|g| usize::from(g.width)).sum()
}

/// Compact 8-byte per-dot stroke/circle overlay entry (`order == 0` means empty).
#[derive(Clone, Copy, Default)]
struct StrokeDot {
    rgb: [u8; 3],
    order: u32,
}

impl StrokeDot {
    const EMPTY: Self = Self { rgb: [0; 3], order: 0 };

    #[inline]
    fn is_empty(self) -> bool {
        self.order == 0
    }
}

/// Reusable working buffers for vector rasterization and label placement across interactive frames.
#[derive(Default)]
pub struct SceneScratch {
    surface: Vec<[u8; 3]>,
    overlay: Vec<StrokeDot>,
    xs: Vec<f64>,
    occupied: Vec<bool>,
    last_cover: Vec<usize>,
    labels: Vec<(usize, f64, usize)>,
    placed: Vec<usize>,
}

/// A translucent fill tints both the surface and any stroke beneath it.
#[inline]
fn cover(surface: &mut [u8; 3], stroke: &mut StrokeDot, color: [u8; 4]) {
    *surface = blend_rgb(*surface, color);
    if color[3] == 255 {
        *stroke = StrokeDot::EMPTY;
    } else if stroke.order != 0 {
        stroke.rgb = blend_rgb(stroke.rgb, color);
    }
}

#[inline]
fn blend_rgb(dst: [u8; 3], src: [u8; 4]) -> [u8; 3] {
    let a = u32::from(src[3]);
    if a == 255 {
        [src[0], src[1], src[2]]
    } else if a == 0 {
        dst
    } else {
        let inv = 255 - a;
        [
            ((u32::from(src[0]) * a + u32::from(dst[0]) * inv + 127) / 255) as u8,
            ((u32::from(src[1]) * a + u32::from(dst[1]) * inv + 127) / 255) as u8,
            ((u32::from(src[2]) * a + u32::from(dst[2]) * inv + 127) / 255) as u8,
        ]
    }
}

/// Render vector primitives (`Background`, `Fill`, `FillTriangles`, `Line`, `Circle`) directly
/// from `scene` onto `grid`. On a globe only the alpha channel of the frame is used for clipping.
#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub fn render_scene_vectors(
    scene: &Scene,
    globe_frame: Option<&[u8]>,
    grid: &mut CellGrid,
    pane_col0: u16,
    pane_row0: u16,
    pane_cols: u16,
    pane_rows: u16,
    mode: RenderMode,
    mono: bool,
) {
    render_scene_vectors_with_scratch(
        scene,
        globe_frame,
        grid,
        pane_col0,
        pane_row0,
        pane_cols,
        pane_rows,
        mode,
        mono,
        &mut SceneScratch::default(),
    );
}

/// Same as `render_scene_vectors`, reusing `scratch` buffers across frames.
#[allow(clippy::too_many_arguments)]
pub fn render_scene_vectors_with_scratch(
    scene: &Scene,
    globe_frame: Option<&[u8]>,
    grid: &mut CellGrid,
    pane_col0: u16,
    pane_row0: u16,
    pane_cols: u16,
    pane_rows: u16,
    mode: RenderMode,
    mono: bool,
    scratch: &mut SceneScratch,
) {
    if scene.width == 0 || scene.height == 0 || pane_cols == 0 || pane_rows == 0 {
        return;
    }
    let scale = if mode == RenderMode::Smooth { 2 } else { 1 };
    let dot_w = usize::from(pane_cols) * 2 * scale;
    let dot_h = usize::from(pane_rows) * 4 * scale;
    let sx = dot_w as f64 / scene.width as f64;
    let sy = dot_h as f64 / scene.height as f64;

    let dot_n = dot_w * dot_h;
    // Per-dot stroke/circle overlay: `(rgb, draw_order)`. Later draw order wins cell foreground.
    scratch.overlay.clear();
    scratch.overlay.resize(dot_n, StrokeDot::EMPTY);
    let overlay = &mut scratch.overlay;
    let xs = &mut scratch.xs;
    let mut order = 1u32;

    // The terrain snapshot already includes all earlier fills.
    let mut items = scene.items.as_slice();
    let terrain = items.iter().enumerate().find_map(|(i, item)| match item {
        SceneItem::Terrain { pixels } if scene.width.checked_mul(scene.height) == Some(pixels.len()) => {
            Some((i, pixels))
        }
        _ => None,
    });
    if let Some((i, pixels)) = terrain {
        items = &items[i + 1..];
        scratch.surface.resize(dot_n, [0u8; 3]);
        for y in 0..dot_h {
            let row = (2 * y + 1) * scene.height / (2 * dot_h) * scene.width;
            for x in 0..dot_w {
                let col = (2 * x + 1) * scene.width / (2 * dot_w);
                scratch.surface[y * dot_w + x] = pixels[row + col];
            }
        }
    } else if let Some(SceneItem::Background { color }) = items.first()
        && color[3] == 255
    {
        // Fast path: initialize surface directly with the opaque background (overlay is already empty).
        items = &items[1..];
        scratch.surface.clear();
        scratch.surface.resize(dot_n, [color[0], color[1], color[2]]);
    } else {
        scratch.surface.clear();
        scratch.surface.resize(dot_n, [0u8; 3]);
    }
    let surface = &mut scratch.surface;
    for item in items {
        match item {
            SceneItem::Background { color } => {
                for (px, dot) in surface.iter_mut().zip(overlay.iter_mut()) {
                    cover(px, dot, *color);
                }
            }
            SceneItem::Fill { color, outline, points, ring_lens, clip } => {
                let clip_x0 = ((clip[0] as f64 * sx).floor() as usize).min(dot_w);
                let clip_y0 = ((clip[1] as f64 * sy).floor() as usize).min(dot_h);
                let clip_x1 = ((clip[2] as f64 * sx).ceil() as usize).min(dot_w);
                let clip_y1 = ((clip[3] as f64 * sy).ceil() as usize).min(dot_h);
                if color[3] > 0 && clip_x0 < clip_x1 && clip_y0 < clip_y1 {
                    fill_spans(points, ring_lens, sx, sy, [clip_x0, clip_y0, clip_x1, clip_y1], xs, |y, x0, x1| {
                        let span = y * dot_w + x0..y * dot_w + x1;
                        for (px, dot) in surface[span.clone()].iter_mut().zip(&mut overlay[span]) {
                            cover(px, dot, *color);
                        }
                    });
                }
                if let Some(oc) = outline
                    && oc[3] > 0
                {
                    let mut offset = 0usize;
                    for &len in ring_lens {
                        if len >= 2 && offset + len <= points.len() {
                            let ring = &points[offset..offset + len];
                            let edges = if len == 2 { 1 } else { len };
                            for i in 0..edges {
                                let a = ring[i];
                                let b = ring[(i + 1) % len];
                                draw_dot_segment(
                                    overlay,
                                    surface,
                                    dot_w,
                                    dot_h,
                                    [a[0] * sx, a[1] * sy],
                                    [b[0] * sx, b[1] * sy],
                                    0.5 * scale as f64,
                                    *oc,
                                    order,
                                    [clip_x0, clip_y0, clip_x1, clip_y1],
                                );
                            }
                        }
                        offset += len;
                    }
                    order = order.saturating_add(1);
                }
            }
            SceneItem::FillTriangles { color, verts, clip } => {
                let clip_x0 = ((clip[0] as f64 * sx).floor() as usize).min(dot_w);
                let clip_y0 = ((clip[1] as f64 * sy).floor() as usize).min(dot_h);
                let clip_x1 = ((clip[2] as f64 * sx).ceil() as usize).min(dot_w);
                let clip_y1 = ((clip[3] as f64 * sy).ceil() as usize).min(dot_h);
                if color[3] > 0 && clip_x0 < clip_x1 && clip_y0 < clip_y1 {
                    let clip_rect = [clip_x0, clip_y0, clip_x1, clip_y1];
                    for tri in verts.as_chunks::<3>().0 {
                        scanline_triangle(surface, overlay, dot_w, *tri, sx, sy, clip_rect, *color);
                    }
                }
            }
            SceneItem::Line { color, width, paths, clip } => {
                let clip_x0 = ((clip[0] as f64 * sx).floor() as usize).min(dot_w);
                let clip_y0 = ((clip[1] as f64 * sy).floor() as usize).min(dot_h);
                let clip_x1 = ((clip[2] as f64 * sx).ceil() as usize).min(dot_w);
                let clip_y1 = ((clip[3] as f64 * sy).ceil() as usize).min(dot_h);
                if clip_x0 >= clip_x1 || clip_y0 >= clip_y1 {
                    continue;
                }
                let radius = (*width * 0.5 * sx.min(sy)).clamp(0.5 * scale as f64, 4.0 * scale as f64);
                for path in paths {
                    for seg in path.windows(2) {
                        draw_dot_segment(
                            overlay,
                            surface,
                            dot_w,
                            dot_h,
                            [seg[0][0] * sx, seg[0][1] * sy],
                            [seg[1][0] * sx, seg[1][1] * sy],
                            radius,
                            *color,
                            order,
                            [clip_x0, clip_y0, clip_x1, clip_y1],
                        );
                    }
                }
                order = order.saturating_add(1);
            }
            SceneItem::Circle { center, radius, fill, stroke, stroke_width } => {
                let cx = center[0] * sx;
                let cy = center[1] * sy;
                let r = (*radius * sx.min(sy)).max(0.6 * scale as f64);
                let sw = (*stroke_width * sx.min(sy)).max(0.0);
                let outer = r + sw;
                let x0 = ((cx - outer).floor().max(0.0) as usize).min(dot_w);
                let y0 = ((cy - outer).floor().max(0.0) as usize).min(dot_h);
                let x1 = ((cx + outer).ceil().max(0.0) as usize).min(dot_w);
                let y1 = ((cy + outer).ceil().max(0.0) as usize).min(dot_h);
                for y in y0..y1 {
                    for x in x0..x1 {
                        let dx = (x as f64 + 0.5) - cx;
                        let dy = (y as f64 + 0.5) - cy;
                        let d2 = dx * dx + dy * dy;
                        let idx = y * dot_w + x;
                        if d2 <= r * r && fill[3] > 0 {
                            let rgb = blend_rgb(surface[idx], *fill);
                            overlay[idx] = StrokeDot { rgb, order };
                        } else if sw > 0.0 && d2 <= outer * outer && stroke[3] > 0 {
                            let rgb = blend_rgb(surface[idx], *stroke);
                            overlay[idx] = StrokeDot { rgb, order };
                        }
                    }
                }
                order = order.saturating_add(1);
            }
            SceneItem::Terrain { .. }
            | SceneItem::Label { .. }
            | SceneItem::CellLabel { .. }
            | SceneItem::RequiresRaster { .. } => {}
        }
    }

    // Scene backgrounds cover the whole rectangle. Clip before reducing dots
    // so cells at the horizon can contain both the globe and empty space.
    if let Some(frame) = globe_frame {
        let w = scene.width;
        let h = scene.height;
        for y in 0..dot_h {
            let row = (2 * y + 1) * h / (2 * dot_h) * w;
            for x in 0..dot_w {
                let col = (2 * x + 1) * w / (2 * dot_w);
                if frame[4 * (row + col) + 3] == 0 {
                    surface[y * dot_w + x] = [0; 3];
                    overlay[y * dot_w + x] = StrokeDot::EMPTY;
                }
            }
        }
    }

    // Reduce the background in place. Keep stroke samples until glyph selection.
    let stride = dot_w / scale;
    if scale == 2 {
        for y in 0..dot_h / 2 {
            for x in 0..stride {
                let i = 2 * (y * dot_w + x);
                surface[y * stride + x] = std::array::from_fn(|k| {
                    let sum = [i, i + 1, i + dot_w, i + dot_w + 1].map(|j| u16::from(surface[j][k]));
                    ((sum.iter().sum::<u16>() + 2) / 4) as u8
                });
            }
        }
        surface.truncate(stride * (dot_h / 2));
    }
    // Keep the dot mask when there are too few colors to represent a gradient.
    let smooth = !mono
        && mode != RenderMode::Ascii
        && matches!(grid.palette, super::color::Palette::TrueColor | super::color::Palette::Xterm);
    // Resolve each 2×4 dot cell into one terminal cell.
    for r in 0..pane_rows {
        let out_row = pane_row0 + r;
        if out_row >= grid.rows {
            break;
        }
        for c in 0..pane_cols {
            let out_col = pane_col0 + c;
            if out_col >= grid.cols {
                break;
            }
            let x0 = usize::from(c) * 2;
            let y0 = usize::from(r) * 4;
            if scale == 2 {
                if let Some(cell) = smooth_stroke(overlay, dot_w, 2 * x0, 2 * y0, surface, mono) {
                    grid.set(out_col, out_row, cell);
                    continue;
                }
                if smooth {
                    grid.set(out_col, out_row, surface_cell(surface, stride, x0, y0));
                    continue;
                }
            } else if smooth {
                let mut has_stroke = false;
                for dy in 0..4 {
                    let row_i = (y0 + dy) * stride + x0;
                    if !overlay[row_i].is_empty() || !overlay[row_i + 1].is_empty() {
                        has_stroke = true;
                        break;
                    }
                }
                if !has_stroke {
                    grid.set(out_col, out_row, surface_cell(surface, stride, x0, y0));
                    continue;
                }
            }
            let mut surf = [[0u8; 3]; 8];
            let mut ov = [StrokeDot::EMPTY; 8];
            for dy in 0..4 {
                let row_i = (y0 + dy) * stride + x0;
                surf[dy * 2] = surface[row_i];
                surf[dy * 2 + 1] = surface[row_i + 1];
                if scale == 1 {
                    ov[dy * 2] = overlay[row_i];
                    ov[dy * 2 + 1] = overlay[row_i + 1];
                }
            }
            let cell = compose_vector_cell(&surf, &ov, mode, mono);
            grid.set(out_col, out_row, cell);
        }
    }
}

/// Overlay placed `SceneItem::Label` strings onto `grid` as whole terminal cells,
/// using grapheme display width and a cell-occupancy collision grid.
/// Returns the number of placed labels.
#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub fn overlay_scene_labels(
    scene: &Scene,
    grid: &mut CellGrid,
    pane_col0: u16,
    pane_row0: u16,
    pane_cols: u16,
    pane_rows: u16,
    mono: bool,
) -> usize {
    overlay_scene_labels_with_scratch(
        scene,
        grid,
        pane_col0,
        pane_row0,
        pane_cols,
        pane_rows,
        mono,
        &mut SceneScratch::default(),
    )
}

/// Same as `overlay_scene_labels`, reusing `scratch` buffers across frames.
#[allow(clippy::too_many_arguments)]
pub fn overlay_scene_labels_with_scratch(
    scene: &Scene,
    grid: &mut CellGrid,
    pane_col0: u16,
    pane_row0: u16,
    pane_cols: u16,
    pane_rows: u16,
    mono: bool,
    scratch: &mut SceneScratch,
) -> usize {
    if scene.width == 0 || scene.height == 0 || pane_cols == 0 || pane_rows == 0 {
        return 0;
    }
    scratch.labels.clear();
    scratch.placed.clear();
    let mut first_label = scene.items.len();
    for (idx, item) in scene.items.iter().enumerate().rev() {
        if let SceneItem::Label { layer_id, sort_key, .. } = item {
            first_label = idx;
            scratch.labels.push((*layer_id, *sort_key, idx));
        } else if let SceneItem::CellLabel { .. } = item {
            first_label = idx;
            scratch.placed.push(idx);
        }
    }
    if scratch.labels.is_empty() && scratch.placed.is_empty() {
        return 0;
    }
    // Each layer emits one contiguous run of labels. Visit top layers first,
    // then prefer lower sort keys and break ties by reverse draw order.
    for layer in scratch.labels.chunk_by_mut(|a, b| a.0 == b.0) {
        layer.sort_unstable_by(|a, b| a.1.total_cmp(&b.1).then_with(|| b.2.cmp(&a.2)));
    }

    let cols = usize::from(pane_cols);
    let rows = usize::from(pane_rows);
    // Only interleaved styles need this grid. Record the last opaque cover at each
    // cell center so a lower label can be rejected before it reserves any cells.
    let last_cover = &mut scratch.last_cover;
    last_cover.clear();
    let sx = cols as f64 / scene.width as f64;
    let sy = rows as f64 / scene.height as f64;
    for (idx, item) in scene.items.iter().enumerate().skip(first_label + 1) {
        let mut mark = |points: &[[f64; 2]], lengths: &[usize], clip: [usize; 4]| {
            let col = |v: usize| ((v as f64 * sx - 0.5).ceil() as usize).min(cols);
            let row = |v: usize| ((v as f64 * sy - 0.5).ceil() as usize).min(rows);
            fill_spans(
                points,
                lengths,
                sx,
                sy,
                [col(clip[0]), row(clip[1]), col(clip[2]), row(clip[3])],
                &mut scratch.xs,
                |y, x0, x1| {
                    last_cover.resize(cols * rows, 0);
                    last_cover[y * cols + x0..y * cols + x1].fill(idx);
                },
            );
        };
        match item {
            SceneItem::Fill { color, points, ring_lens, clip, .. } if color[3] == 255 => mark(points, ring_lens, *clip),
            SceneItem::FillTriangles { color, verts, clip } if color[3] == 255 => {
                for tri in verts.as_chunks::<3>().0 {
                    mark(tri, &[3], *clip);
                }
            }
            SceneItem::Background { color } if color[3] == 255 => {
                last_cover.resize(cols * rows, 0);
                last_cover.fill(idx);
            }
            _ => {}
        }
    }
    scratch.occupied.clear();
    scratch.occupied.resize(cols * rows, false);
    let occupied = &mut scratch.occupied;
    let mut placed = 0usize;

    for &(_, _, idx) in &scratch.labels {
        let SceneItem::Label { text, anchor, layout, color, halo, .. } = &scene.items[idx] else { continue };
        // One terminal em is one row high. Use the viewport aspect for horizontal offsets.
        let em = scene.height as f64 / rows as f64;
        let x = anchor[0] * cols as f64 / scene.width as f64
            + (layout.offset_em[0] * em * cols as f64 / scene.width as f64).round();
        let y = anchor[1] * rows as f64 / scene.height as f64 + layout.offset_em[1].round();
        // Fast offscreen reject before splitting graphemes.
        if y < -8.0 || y > rows as f64 + 8.0 || x < -(cols as f64) || x > (cols * 2) as f64 {
            continue;
        }
        let lines: Vec<Vec<Grapheme<'_>>> = text.lines().map(split_graphemes).filter(|line| !line.is_empty()).collect();
        if lines.is_empty() {
            continue;
        }
        let line_widths: Vec<usize> =
            lines.iter().map(|line| line.iter().map(|g| usize::from(g.width)).sum()).collect();
        let max_w = line_widths.iter().copied().max().unwrap_or(0);
        if max_w == 0 || max_w > cols || lines.len() > rows {
            continue;
        }

        let top_row = (y.floor() - (lines.len() as f64 * layout.align[1]).floor()) as isize;
        if top_row < 0 || (top_row as usize) + lines.len() > rows {
            continue;
        }

        // Compute aligned column range for each line and verify no cell collides.
        let mut placements = Vec::with_capacity(lines.len());
        let mut fits = true;
        for (li, &w) in line_widths.iter().enumerate() {
            let start_col = (x.floor() - (w as f64 * layout.align[0]).floor()) as isize;
            if start_col < 0 || (start_col as usize) + w > cols {
                fits = false;
                break;
            }
            let r = (top_row as usize) + li;
            let c0 = start_col as usize;
            let pad_l = c0.saturating_sub(1);
            let pad_r = (c0 + w + 1).min(cols);
            if (pad_l..pad_r).any(|c| occupied[r * cols + c])
                || (!last_cover.is_empty()
                    && last_cover[r * cols + c0..r * cols + c0 + w].iter().any(|&cover| cover > idx))
            {
                fits = false;
                break;
            }
            placements.push((r, c0, w));
        }
        if !fits {
            continue;
        }

        // Reserve cells and stamp graphemes over the underlying cell background.
        for ((r, c0, w), line) in placements.into_iter().zip(lines) {
            for c in c0..(c0 + w) {
                occupied[r * cols + c] = true;
            }
            stamp_line(grid, pane_col0 + c0 as u16, pane_row0 + r as u16, &line, *color, *halo, mono);
        }
        placed += 1;
    }

    // Core already placed these in whole cells. Scene order puts upper layers on top where the
    // style allows overlap.
    for &idx in scratch.placed.iter().rev() {
        let SceneItem::CellLabel { cell: [col, row], text, justify, color, halo, .. } = &scene.items[idx] else {
            continue;
        };
        let line_at = |i: usize, w: usize| (row + i, col + ((text.width - w) as f64 * justify).round() as usize);
        let hidden = text.lines.iter().enumerate().any(|(i, &(_, w))| {
            let (r, c) = line_at(i, w);
            r >= rows
                || c + w > cols
                || (!last_cover.is_empty() && last_cover[r * cols + c..r * cols + c + w].iter().any(|&v| v > idx))
        });
        if hidden {
            continue;
        }
        for (i, (line, w)) in text.lines.iter().enumerate() {
            let (r, c) = line_at(i, *w);
            let line = split_graphemes(line);
            stamp_line(grid, pane_col0 + c as u16, pane_row0 + r as u16, &line, *color, *halo, mono);
        }
        placed += 1;
    }

    placed
}

fn stamp_line(
    grid: &mut CellGrid,
    mut col: u16,
    row: u16,
    line: &[Grapheme<'_>],
    color: [u8; 4],
    halo: Option<[u8; 4]>,
    mono: bool,
) {
    for g in line {
        let bg = if mono { None } else { grid.get(col, row).bg };
        let fg = if mono { None } else { Some(grid.palette.label_ink(contrasting_label_fg(color, halo, bg), bg)) };
        grid.set_grapheme(col, row, g.text, g.width, fg, bg);
        col += u16::from(g.width);
    }
}

fn contrasting_label_fg(color: [u8; 4], halo: Option<[u8; 4]>, bg: Option<[u8; 3]>) -> [u8; 3] {
    let base = [color[0], color[1], color[2]];
    let Some(bg) = bg else { return base };
    let diff = luma(base).abs_diff(luma(bg));
    if diff >= 70_000 {
        return base;
    }
    // If label ink blends into the cell background, try the halo color or crisp black/white ink.
    if let Some(h) = halo {
        let h_rgb = [h[0], h[1], h[2]];
        if luma(h_rgb).abs_diff(luma(bg)) > diff + 25_000 {
            return h_rgb;
        }
    }
    if luma(bg) > 135_000 { [18, 18, 22] } else { [245, 245, 248] }
}

// Pack a 4×8 sample grid in row-major order, one nibble per scanline.
fn smooth_stroke(
    overlay: &[StrokeDot],
    stride: usize,
    x: usize,
    y: usize,
    surface: &[[u8; 3]],
    mono: bool,
) -> Option<Cell> {
    let mut samples = 0u32;
    let mut ink = [0; 3];
    let mut order = 0;
    for row in 0..8 {
        let i = (y + row) * stride + x;
        for (col, sample) in overlay[i..i + 4].iter().enumerate() {
            if sample.order != 0 {
                samples |= 1 << (row * 4 + col);
                if sample.order >= order {
                    order = sample.order;
                    ink = sample.rgb;
                }
            }
        }
    }
    if samples == 0 {
        return None;
    }
    let (ch, alpha) = stroke_glyph(samples);
    let bg = std::array::from_fn(|k| {
        let mut sum = 0u16;
        for row in 0..4 {
            let i = (y / 2 + row) * (stride / 2) + x / 2;
            sum += u16::from(surface[i][k]) + u16::from(surface[i + 1][k]);
        }
        ((sum + 4) / 8) as u8
    });
    let [r, g, b] = ink;
    let fg = blend_rgb(bg, [r, g, b, alpha]);
    Some(Cell { ch, fg: (!mono).then_some(fg), bg: (!mono).then_some(bg), ..Cell::blank() })
}

fn stroke_glyph(samples: u32) -> (char, u8) {
    // Diffuse the rounding residual along a serpentine path. Never light an
    // untouched dot or carry error into another cell during an incremental pan.
    let mut error = 0i32;
    let mut dots = 0u8;
    let mut mask = 0u32;
    let mut strongest = (0, 0, 0);
    for index in [0, 1, 3, 2, 4, 5, 7, 6] {
        let bit = BRAILLE_BIT[index / 2][index % 2];
        let area = 0x33u32 << (index / 2 * 8 + index % 2 * 2);
        let coverage = (samples & area).count_ones() as i32;
        if coverage == 0 {
            continue;
        }
        if coverage > strongest.0 {
            strongest = (coverage, bit, area);
        }
        error += coverage;
        if error >= 2 {
            dots |= bit;
            mask |= area;
            error -= 4;
        }
    }
    if mask == 0 {
        dots = strongest.1;
        mask = strongest.2;
    }
    // Keep stroke density consistent across cells. Solid block glyphs have
    // much more ink than the same footprint drawn with Braille dots.
    let ch = char::from_u32(0x2800 + u32::from(dots)).unwrap();
    let overlap = (samples & mask).count_ones();
    let area = mask.count_ones();
    (ch, ((255 * overlap + area / 2) / area) as u8)
}

// Braille dots leave gaps in solid fills. A half block gives two contiguous,
// roughly square samples. Filter across cell boundaries with a one-dot fringe.
fn surface_cell(surface: &[[u8; 3]], stride: usize, x: usize, y: usize) -> Cell {
    let last = surface.len() / stride - 1;
    let x0 = x.saturating_sub(1);
    let x1 = x;
    let x2 = x + 1;
    let x3 = (x + 2).min(stride - 1);
    let ys = [y.saturating_sub(1), y, (y + 1).min(last), (y + 2).min(last), (y + 3).min(last), (y + 4).min(last)];

    // Fast path: uniform 4×6 neighborhood (most of any map) needs zero filtering arithmetic.
    let c0 = surface[ys[1] * stride + x1];
    let mut uniform = true;
    for &sy in &ys {
        let row = sy * stride;
        if surface[row + x0] != c0 || surface[row + x1] != c0 || surface[row + x2] != c0 || surface[row + x3] != c0 {
            uniform = false;
            break;
        }
    }
    if uniform {
        return Cell { bg: Some(c0), ..Cell::blank() };
    }

    // Separable [1, 3, 3, 1] filter sharing the middle 2 rows between top and bottom halves.
    let mut h = [[0u16; 3]; 6];
    for (i, &sy) in ys.iter().enumerate() {
        let row = sy * stride;
        let a = surface[row + x0];
        let b = surface[row + x1];
        let c = surface[row + x2];
        let d = surface[row + x3];
        for k in 0..3 {
            h[i][k] = u16::from(a[k]) + 3 * (u16::from(b[k]) + u16::from(c[k])) + u16::from(d[k]);
        }
    }
    let combine = |o: usize| -> [u8; 3] {
        std::array::from_fn(|k| ((h[o][k] + 3 * (h[o + 1][k] + h[o + 2][k]) + h[o + 3][k] + 32) / 64) as u8)
    };
    let top = combine(0);
    let bottom = combine(2);
    if top == bottom {
        Cell { bg: Some(bottom), ..Cell::blank() }
    } else {
        Cell { ch: '▀', fg: Some(top), bg: Some(bottom), ..Cell::blank() }
    }
}

fn compose_vector_cell(surf: &[[u8; 3]; 8], ov: &[StrokeDot; 8], mode: RenderMode, mono: bool) -> Cell {
    let mut ov_mask = 0u8;
    let mut best_order = 0u32;
    let mut best_fg = [255u8; 3];
    for (i, slot) in ov.iter().enumerate() {
        if slot.order != 0 {
            ov_mask |= BRAILLE_BIT[i / 2][i % 2];
            if slot.order >= best_order {
                best_order = slot.order;
                best_fg = slot.rgb;
            }
        }
    }

    // Majority / average surface color becomes the cell background.
    let bg = majority_surface_rgb(surf);

    if mode == RenderMode::Ascii {
        if ov_mask != 0 {
            let ch = ascii_stroke_for_mask(ov_mask);
            return Cell {
                ch,
                fg: if mono { None } else { Some(best_fg) },
                bg: if mono { None } else { Some(bg) },
                width: 1,
                cluster: 0,
            };
        }
        if mono {
            let idx = ((luma(bg) * (ASCII_RAMP.len() as u32 - 1)) / 255_000) as usize;
            return Cell {
                ch: ASCII_RAMP[idx.min(ASCII_RAMP.len() - 1)] as char,
                fg: None,
                bg: None,
                width: 1,
                cluster: 0,
            };
        }
        return Cell { ch: ' ', fg: None, bg: Some(bg), width: 1, cluster: 0 };
    }

    // Braille mode: strokes/circles take priority as crisp foreground dots over surface bg.
    if ov_mask != 0 {
        let ch = char::from_u32(0x2800 + u32::from(ov_mask)).unwrap();
        return Cell {
            ch,
            fg: if mono { None } else { Some(best_fg) },
            bg: if mono { None } else { Some(bg) },
            width: 1,
            cluster: 0,
        };
    }

    // Otherwise check if a polygon edge crosses this cell.
    let mut farthest = surf[0];
    let mut max_d2 = 0u32;
    for &c in surf {
        let d = dist2(c, bg);
        if d > max_d2 {
            max_d2 = d;
            farthest = c;
        }
    }
    if max_d2 <= 36 {
        if mono {
            let ch = if luma(bg) >= 128_000 { '⣿' } else { ' ' };
            return Cell { ch, fg: None, bg: None, width: 1, cluster: 0 };
        }
        return Cell { ch: ' ', fg: None, bg: Some(bg), width: 1, cluster: 0 };
    }

    let mut mask = 0u8;
    let mut sum_fg = [0u32; 3];
    let mut cnt_fg = 0u32;
    for (i, &c) in surf.iter().enumerate() {
        if dist2(c, farthest) < dist2(c, bg) {
            mask |= BRAILLE_BIT[i / 2][i % 2];
            cnt_fg += 1;
            sum_fg[0] += u32::from(c[0]);
            sum_fg[1] += u32::from(c[1]);
            sum_fg[2] += u32::from(c[2]);
        }
    }
    if mask == 0 || cnt_fg == 0 {
        return Cell { ch: ' ', fg: None, bg: if mono { None } else { Some(bg) }, width: 1, cluster: 0 };
    }
    let fg = [(sum_fg[0] / cnt_fg) as u8, (sum_fg[1] / cnt_fg) as u8, (sum_fg[2] / cnt_fg) as u8];
    let ch = char::from_u32(0x2800 + u32::from(mask)).unwrap();
    Cell { ch, fg: if mono { None } else { Some(fg) }, bg: if mono { None } else { Some(bg) }, width: 1, cluster: 0 }
}

fn ascii_stroke_for_mask(mask: u8) -> char {
    let left = (mask & 0x47).count_ones();
    let right = (mask & 0xB8).count_ones();
    let top = (mask & 0x1B).count_ones();
    let bot = (mask & 0xE4).count_ones();
    if left == 0 || right == 0 {
        '|'
    } else if top == 0 || bot == 0 {
        '-'
    } else {
        '+'
    }
}

fn majority_surface_rgb(surf: &[[u8; 3]; 8]) -> [u8; 3] {
    // Fast mode over 8 pixels; if all distinct, return average.
    let mut best_c = surf[0];
    let mut best_n = 0u8;
    for i in 0..8 {
        let mut n = 0u8;
        for j in 0..8 {
            if dist2(surf[i], surf[j]) <= 36 {
                n += 1;
            }
        }
        if n > best_n {
            best_n = n;
            best_c = surf[i];
        }
    }
    best_c
}

#[allow(clippy::too_many_arguments)]
fn scanline_triangle(
    surface: &mut [[u8; 3]],
    overlay: &mut [StrokeDot],
    w: usize,
    tri: [[f64; 2]; 3],
    sx: f64,
    sy: f64,
    clip: [usize; 4],
    color: [u8; 4],
) {
    let [cx0, cy0, cx1, cy1] = clip;
    let pts = [[tri[0][0] * sx, tri[0][1] * sy], [tri[1][0] * sx, tri[1][1] * sy], [tri[2][0] * sx, tri[2][1] * sy]];
    let min_y = pts[0][1].min(pts[1][1]).min(pts[2][1]);
    let max_y = pts[0][1].max(pts[1][1]).max(pts[2][1]);
    let y_start = (min_y.floor().max(cy0 as f64) as usize).min(cy1);
    let y_end = (max_y.ceil().max(cy0 as f64) as usize).min(cy1);
    if y_start >= y_end {
        return;
    }
    for y in y_start..y_end {
        let scan_y = y as f64 + 0.5;
        let mut x_min = f64::INFINITY;
        let mut x_max = f64::NEG_INFINITY;
        let mut hits = 0u8;
        for i in 0..3 {
            let a = pts[i];
            let b = pts[(i + 1) % 3];
            if (a[1] > scan_y) != (b[1] > scan_y) {
                let x = a[0] + (scan_y - a[1]) / (b[1] - a[1]) * (b[0] - a[0]);
                x_min = x_min.min(x);
                x_max = x_max.max(x);
                hits += 1;
            }
        }
        if hits < 2 {
            continue;
        }
        let x0 = ((x_min - 0.5).ceil().max(cx0 as f64) as usize).min(cx1);
        let x1 = ((x_max - 0.5).ceil().max(cx0 as f64) as usize).min(cx1);
        if x0 < x1 {
            let row = &mut surface[y * w..(y + 1) * w];
            let dots = &mut overlay[y * w..(y + 1) * w];
            for (px, dot) in row[x0..x1].iter_mut().zip(&mut dots[x0..x1]) {
                cover(px, dot, color);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_spans(
    points: &[[f64; 2]],
    ring_lens: &[usize],
    sx: f64,
    sy: f64,
    clip: [usize; 4],
    xs: &mut Vec<f64>,
    mut span: impl FnMut(usize, usize, usize),
) {
    let [cx0, cy0, cx1, cy1] = clip;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &[_, py] in points {
        let y = py * sy;
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    let y_start = (min_y.floor().max(cy0 as f64) as usize).min(cy1);
    let y_end = (max_y.ceil().max(cy0 as f64) as usize).min(cy1);
    if y_start >= y_end {
        return;
    }

    for y in y_start..y_end {
        let scan_y = y as f64 + 0.5;
        xs.clear();
        let mut offset = 0usize;
        for &len in ring_lens {
            if len >= 3 && offset + len <= points.len() {
                let ring = &points[offset..offset + len];
                for i in 0..len {
                    let a = ring[i];
                    let b = ring[(i + 1) % len];
                    let ay = a[1] * sy;
                    let by = b[1] * sy;
                    if (ay > scan_y) != (by > scan_y) {
                        let t = (scan_y - ay) / (by - ay);
                        xs.push((a[0] + t * (b[0] - a[0])) * sx);
                    }
                }
            }
            offset += len;
        }
        if xs.len() < 2 {
            continue;
        }
        xs.sort_by(f64::total_cmp);
        for pair in xs.as_chunks::<2>().0 {
            let x0 = ((pair[0] - 0.5).ceil().max(cx0 as f64) as usize).min(cx1);
            let x1 = ((pair[1] - 0.5).ceil().max(cx0 as f64) as usize).min(cx1);
            if x0 < x1 {
                span(y, x0, x1);
            }
        }
    }
}

/// Clip segment `a..b` to `[xmin, xmax] × [ymin, ymax]` via Liang-Barsky.
fn clip_segment(a: [f64; 2], b: [f64; 2], xmin: f64, ymin: f64, xmax: f64, ymax: f64) -> Option<([f64; 2], [f64; 2])> {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let mut t0 = 0.0f64;
    let mut t1 = 1.0f64;
    for (p, q) in [(-dx, a[0] - xmin), (dx, xmax - a[0]), (-dy, a[1] - ymin), (dy, ymax - a[1])] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return None;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    return None;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }
    Some(([a[0] + t0 * dx, a[1] + t0 * dy], [a[0] + t1 * dx, a[1] + t1 * dy]))
}

#[allow(clippy::too_many_arguments)]
fn draw_dot_segment(
    overlay: &mut [StrokeDot],
    surface: &[[u8; 3]],
    w: usize,
    h: usize,
    a: [f64; 2],
    b: [f64; 2],
    radius: f64,
    color: [u8; 4],
    order: u32,
    clip: [usize; 4],
) {
    let [cx0, cy0, cx1, cy1] = clip;
    let cx1 = cx1.min(w);
    let cy1 = cy1.min(h);
    if cx0 >= cx1 || cy0 >= cy1 {
        return;
    }
    let Some((a, b)) =
        clip_segment(a, b, cx0 as f64 - radius, cy0 as f64 - radius, cx1 as f64 + radius, cy1 as f64 + radius)
    else {
        return;
    };

    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len = dx.hypot(dy);
    let steps = len.ceil().max(1.0) as usize;
    let inv_steps = 1.0 / steps as f64;
    let step_x = dx * inv_steps;
    let step_y = dy * inv_steps;
    let r_int = (radius - 0.5).ceil().max(0.0) as isize;
    let (cx0_i, cy0_i, cx1_i, cy1_i) = (cx0 as isize, cy0 as isize, cx1 as isize, cy1 as isize);

    if r_int == 0 {
        let mut px = a[0];
        let mut py = a[1];
        for _ in 0..=steps {
            let x = px.floor() as isize;
            let y = py.floor() as isize;
            if x >= cx0_i && x < cx1_i && y >= cy0_i && y < cy1_i {
                let idx = (y as usize) * w + (x as usize);
                let rgb = blend_rgb(surface[idx], color);
                overlay[idx] = StrokeDot { rgb, order };
            }
            px += step_x;
            py += step_y;
        }
        return;
    }

    let r2 = radius * radius;
    let mut px = a[0];
    let mut py = a[1];
    for _ in 0..=steps {
        let ix = px.floor() as isize;
        let iy = py.floor() as isize;
        let y_lo = (iy - r_int).max(cy0_i);
        let y_hi = (iy + r_int).min(cy1_i - 1);
        let x_lo = (ix - r_int).max(cx0_i);
        let x_hi = (ix + r_int).min(cx1_i - 1);
        for y in y_lo..=y_hi {
            let ddy = (y as f64 + 0.5) - py;
            let ddy2 = ddy * ddy;
            let row = (y as usize) * w;
            for x in x_lo..=x_hi {
                let ddx = (x as f64 + 0.5) - px;
                if ddx * ddx + ddy2 > r2 {
                    continue;
                }
                let idx = row + (x as usize);
                let rgb = blend_rgb(surface[idx], color);
                overlay[idx] = StrokeDot { rgb, order };
            }
        }
        px += step_x;
        py += step_y;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::braille::write_diff;
    use ml2drender::{Renderer, View};

    #[test]
    fn measures_ascii_cjk_emoji_and_zwj_widths() {
        assert_eq!(display_width("Tokyo"), 5);
        assert_eq!(display_width("か\u{3099}"), display_width("が"));
        assert_eq!(display_width("\u{3099}"), 0);
        assert_eq!(display_width("🚇東京"), 6);
        assert!(split_graphemes("A\u{200d}\u{1b}").iter().all(|g| !g.text.contains(char::is_control)));
        assert_eq!(display_width("東京"), 4);
        assert_eq!(display_width("東京 Tokyo"), 10);
        assert_eq!(display_width("🚉"), 2);
        assert_eq!(display_width("☕\u{FE0F}"), 2);
        assert_eq!(display_width("🇯🇵"), 2);
        assert_eq!(display_width("👨‍👩‍👧"), 2);
        let gs = split_graphemes("🚉東京");
        assert_eq!(gs.len(), 3);
        assert_eq!(gs[0].width, 2);
        assert_eq!(gs[1].width, 2);
        assert_eq!(gs[2].width, 2);
    }

    #[test]
    fn polygon_fallback_label_avoids_holes() {
        let style = serde_json::json!({
            "version": 8,
            "sources": {"area": {"type":"geojson","data":{
                "type":"Feature","properties":{},"geometry":{"type":"Polygon","coordinates":[
                    [[-40,-40],[40,-40],[40,40],[-40,40],[-40,-40]],
                    [[-10,-10],[-10,10],[10,10],[10,-10],[-10,-10]]
                ]}
            }}},
            "layers":[{"id":"flag","type":"symbol","source":"area","layout":{"text-field":"⛳"}}]
        });
        let mut renderer = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
        renderer.enable_scene_capture();
        assert!(renderer.needs().is_empty());
        renderer.render().unwrap();
        let scene = renderer.take_scene().unwrap();
        let labels: Vec<_> = scene
            .items
            .iter()
            .filter_map(|item| match item {
                SceneItem::Label { anchor, .. } => Some(*anchor),
                _ => None,
            })
            .collect();
        assert_eq!(labels.len(), 1);
        // At z0 the hole extends about 14 pixels from the center and the exterior at least 56.
        let [x, y] = labels[0].map(|v| (v - 256.).abs());
        assert!(x.max(y) > 15. && x.max(y) < 56.);
    }

    #[test]
    fn captures_and_renders_emoji_labels_without_pbf_glyphs() {
        // Style using the exact emoji match expression from docs/issues/rendering-backends.md
        // and NO glyphs URL at all.
        let style = serde_json::json!({
            "version": 8,
            "sources": {
                "pois": {
                    "type": "geojson",
                    "data": {
                        "type": "FeatureCollection",
                        "features": [
                            {
                                "type": "Feature",
                                "properties": { "class": "railway", "name": "東京" },
                                "geometry": { "type": "Point", "coordinates": [0.0, 0.0] }
                            },
                            {
                                "type": "Feature",
                                "properties": { "class": "park", "name": "Park" },
                                "geometry": { "type": "Point", "coordinates": [15.0, 0.0] }
                            },
                            {
                                "type": "Feature",
                                "properties": { "class": "road" },
                                "geometry": { "type": "LineString", "coordinates": [[-40.0, -20.0], [40.0, 20.0]] }
                            }
                        ]
                    }
                }
            },
            "layers": [
                { "id": "bg", "type": "background", "paint": { "background-color": "#1a2b3c" } },
                { "id": "road", "type": "line", "source": "pois", "paint": { "line-color": "#ffcc00", "line-width": 2 } },
                {
                    "id": "emoji",
                    "type": "symbol",
                    "source": "pois",
                    "layout": {
                        "text-anchor":"left", "text-offset":[0.5,0],
                        "text-field": ["match", ["get", "class"], "railway", "🚉東京", "park", "🌳", ""]
                    },
                    "paint": { "text-color": "#ffffff" }
                }
            ]
        });

        let view = View {
            center: [0.0, 0.0],
            zoom: 1.0,
            bearing: 0.0,
            width: 160,
            height: 80,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        r.enable_scene_capture();
        assert!(r.needs().is_empty());
        let _rgba = r.render().unwrap();
        let scene = r.take_scene().expect("scene captured");

        assert!(scene.items.iter().any(|i| matches!(i, SceneItem::Background { .. })));
        assert!(scene.items.iter().any(|i| matches!(i, SceneItem::Line { .. })));
        assert!(
            scene.items.iter().any(|i| matches!(i, SceneItem::Label { text, .. } if text == "🚉東京")),
            "expected emoji+CJK fallback label without PBF glyphs"
        );

        let mut grid = CellGrid::new(40, 12);
        render_scene_vectors(&scene, None, &mut grid, 0, 0, 40, 12, RenderMode::Braille, false);
        let placed = overlay_scene_labels(&scene, &mut grid, 0, 0, 40, 12, false);
        assert_eq!(placed, 2);
        assert_eq!(grid.get(21, 6).ch, '🚉');

        // Verify wide emoji+CJK reserved continuation cells and emits cleanly through write_diff.
        let mut ansi = String::new();
        write_diff(None, &grid, &mut ansi, false);
        assert!(ansi.contains("🚉"));
        assert!(ansi.contains("東"));
        assert!(ansi.contains("京"));
        assert!(ansi.contains("🌳"));
    }

    #[test]
    fn globe_captures_polygon_interiors_across_tiles() {
        let style = serde_json::json!({
            "version": 8, "projection": {"type":"globe"},
            "sources": {"sea": {"type":"geojson","data":{
                "type":"Polygon","coordinates":[[[-14.,-10.],[14.,-10.],[14.,10.],[-14.,10.],[-14.,-10.]]]
            }}},
            "layers":[{"id":"water","type":"fill","source":"sea","paint":{"fill-color":"#19598f"}}]
        });
        let view = View {
            center: [0., 0.],
            zoom: 4.2,
            bearing: 0.,
            width: 368,
            height: 208,
            pixel_ratio: 1.,
            margin: 0,
            tiled: false,
        };
        let mut renderer = Renderer::new(&style.to_string(), view).unwrap();
        renderer.enable_scene_capture();
        assert!(renderer.needs().is_empty());
        let rgba = renderer.render().unwrap();
        let scene = renderer.take_scene().unwrap();
        let mut grid = CellGrid::new(184, 52);
        render_scene_vectors(&scene, Some(&rgba), &mut grid, 0, 0, 184, 52, RenderMode::Braille, false);
        for (x, y) in [(40, 12), (140, 12), (40, 40), (140, 40)] {
            let i = 4 * (4 * y * 368 + 2 * x);
            assert_eq!(&rgba[i..i + 4], &[25, 89, 143, 255]);
            assert_eq!(grid.cells[y * 184 + x].bg, Some([25, 89, 143]), "at {x},{y}");
        }
    }

    #[test]
    fn invalid_terrain_size_keeps_the_original_surface() {
        let scene = Scene {
            width: 8,
            height: 8,
            items: vec![
                SceneItem::Background { color: [12, 32, 64, 255] },
                SceneItem::Terrain { pixels: vec![[0; 3]; 63] },
            ],
        };
        let mut grid = CellGrid::new(4, 2);
        render_scene_vectors(&scene, None, &mut grid, 0, 0, 4, 2, RenderMode::Braille, false);
        assert!(grid.cells.iter().all(|c| c.bg == Some([12, 32, 64])));
    }

    #[test]
    fn globe_outline_follows_ring_without_triangulation_diagonals() {
        let style = serde_json::json!({
            "version":8, "projection":{"type":"globe"},
            "sources":{"area":{"type":"geojson","data":{"type":"Polygon",
                "coordinates":[[[9.,9.],[11.,9.],[11.,11.],[9.,11.],[9.,9.]]]}}},
            "layers":[{"id":"area","type":"fill","source":"area",
                "paint":{"fill-color":"#102030","fill-outline-color":"#ff0000"}}]
        });
        let view = View {
            center: [10., 10.],
            zoom: 5.,
            bearing: 0.,
            width: 160,
            height: 128,
            pixel_ratio: 1.,
            margin: 0,
            tiled: false,
        };
        let mut renderer = Renderer::new(&style.to_string(), view).unwrap();
        renderer.enable_scene_capture();
        let rgba = renderer.render().unwrap();
        let scene = renderer.take_scene().unwrap();
        let mut grid = CellGrid::new(80, 32);
        render_scene_vectors(&scene, Some(&rgba), &mut grid, 0, 0, 80, 32, RenderMode::Braille, false);
        let mut red = 0;
        for (i, c) in grid.cells.iter().enumerate() {
            if c.fg == Some([255, 0, 0]) {
                red += 1;
                assert!((i % 80).abs_diff(40) > 15 || (i / 80).abs_diff(16) > 7);
            }
        }
        assert!(red > 20);
    }

    #[test]
    fn globe_clips_the_surface_and_keeps_wide_roads_in_the_foreground() {
        let scene = Scene {
            width: 32,
            height: 12,
            items: vec![
                SceneItem::Background { color: [18, 33, 57, 255] },
                SceneItem::Line {
                    color: [56, 220, 92, 255],
                    width: 5.,
                    paths: vec![vec![[0., 6.], [32., 6.]]],
                    clip: [0, 0, 32, 12],
                },
            ],
        };
        let mut frame = vec![0; 32 * 12 * 4];
        for row in frame.as_chunks_mut::<128>().0 {
            row[8 * 4..24 * 4].fill(255);
        }
        for mode in [RenderMode::Braille, RenderMode::Smooth, RenderMode::Ascii] {
            let mut grid = CellGrid::new(16, 3);
            render_scene_vectors(&scene, Some(&frame), &mut grid, 0, 0, 16, 3, mode, false);
            let outside = &grid.cells[16];
            assert_eq!(outside.bg, Some([0; 3]));
            assert_eq!(outside.fg, None);
            let road = &grid.cells[24];
            assert_eq!(road.bg, Some([18, 33, 57]));
            assert_eq!(road.fg, Some([56, 220, 92]));
        }
    }

    #[test]
    fn smooth_strokes_keep_braille_even_for_solid_shapes() {
        assert_eq!(stroke_glyph(0xffff0000), ('⣤', 255));
        assert_eq!(stroke_glyph(0x33333333), ('⡇', 255));
        assert_eq!(stroke_glyph(u32::MAX), ('⣿', 255));
        assert_eq!(stroke_glyph(1), ('⠁', 64));
        let (ch, alpha) = stroke_glyph(0x88442211);
        assert!(('⠁'..='⣿').contains(&ch));
        assert_eq!(alpha, 128);
    }

    #[test]
    fn smooth_pan_does_not_spread_error_beyond_the_stroke() {
        for mode in [RenderMode::Braille, RenderMode::Smooth] {
            let draw = |shift: f64| {
                let mut grid = CellGrid::new(120, 42);
                let scene = Scene {
                    width: 240,
                    height: 168,
                    items: vec![
                        SceneItem::Background { color: [18, 33, 57, 255] },
                        SceneItem::Line {
                            color: [255, 160, 32, 255],
                            width: 1.,
                            paths: vec![vec![[30. + shift, 10.], [140. + shift, 150.]]],
                            clip: [0, 0, 240, 168],
                        },
                    ],
                };
                render_scene_vectors(&scene, None, &mut grid, 0, 0, 120, 42, mode, false);
                grid
            };
            let before = draw(0.);
            let after = draw(1.);
            let mut ansi = String::new();
            write_diff(Some(&before), &after, &mut ansi, false);
            assert!(!ansi.is_empty());
            for (i, (a, b)) in before.cells.iter().zip(&after.cells).enumerate() {
                if !(14..=71).contains(&(i % 120)) {
                    assert_eq!(a, b);
                }
            }
            let bytes = ansi.len();
            write_diff(None, &after, &mut ansi, false);
            assert!(bytes < ansi.len());
            eprintln!("{mode:?}: {bytes} pan bytes, {} full bytes", ansi.len());
        }
    }

    #[test]
    fn smooth_fill_preserves_flat_colors_and_blends_across_cell_edges() {
        let mut surface = [[0; 3]; 32];
        surface[16..].fill([192; 3]);
        let upper = surface_cell(&surface, 4, 0, 0);
        let lower = surface_cell(&surface, 4, 0, 4);
        assert_eq!(upper.ch, '▀');
        assert_eq!(upper.fg, Some([0; 3]));
        assert_eq!(upper.bg, Some([24; 3]));
        assert_eq!(lower.fg, Some([168; 3]));
        assert_eq!(lower.bg, Some([192; 3]));
        let uniform = surface_cell(&[[42; 3]; 8], 2, 0, 0);
        assert_eq!(uniform, Cell { bg: Some([42; 3]), ..Cell::blank() });
    }

    #[test]
    fn opaque_fill_covers_earlier_marks() {
        let mut scene = Scene {
            width: 8,
            height: 8,
            items: vec![
                SceneItem::Circle { center: [4., 4.], radius: 3., fill: [255; 4], stroke: [0; 4], stroke_width: 0. },
                SceneItem::Fill {
                    color: [0, 0, 128, 255],
                    outline: None,
                    points: vec![[0., 0.], [8., 0.], [8., 8.], [0., 8.]],
                    ring_lens: vec![4],
                    clip: [0, 0, 8, 8],
                },
            ],
        };
        let draw = |s: &Scene| {
            let mut grid = CellGrid::new(4, 2);
            render_scene_vectors(s, None, &mut grid, 0, 0, 4, 2, RenderMode::Braille, false);
            grid
        };
        let actual = draw(&scene);
        scene.items.remove(0);
        assert_eq!(actual, draw(&scene));
    }

    #[test]
    fn later_opaque_fills_hide_whole_labels_but_respect_holes_and_clips() {
        let label = SceneItem::Label {
            layer_id: 0,
            text: "駅".into(),
            anchor: [4., 2.],
            layout: Default::default(),
            color: [255; 4],
            halo: None,
            sort_key: 0.,
        };
        let fill = |alpha, clip, hole| {
            let mut points = vec![[0., 0.], [8., 0.], [8., 4.], [0., 4.]];
            let mut ring_lens = vec![4];
            if hole {
                points.extend([[2., 1.], [2., 3.], [6., 3.], [6., 1.]]);
                ring_lens.push(4);
            }
            SceneItem::Fill { points, ring_lens, clip, color: [0, 0, 0, alpha], outline: None }
        };
        let mut scratch = SceneScratch::default();
        let mut count = |items| {
            let scene = Scene { width: 8, height: 4, items };
            overlay_scene_labels_with_scratch(&scene, &mut CellGrid::new(4, 1), 0, 0, 4, 1, false, &mut scratch)
        };
        let all = [0, 0, 8, 4];
        assert_eq!(count(vec![label.clone(), fill(255, all, false)]), 0);
        assert_eq!(count(vec![fill(255, all, false), label.clone()]), 1);
        assert_eq!(count(vec![label.clone(), fill(128, all, false)]), 1);
        assert_eq!(count(vec![label.clone(), fill(255, all, true)]), 1);
        assert_eq!(count(vec![label.clone(), fill(255, [0, 0, 2, 4], false)]), 1);
        assert_eq!(count(vec![label, fill(255, [0, 0, 4, 4], false)]), 0);
    }

    #[test]
    fn indexed_label_keeps_contrast_when_colors_round_together() {
        use super::super::color::Palette;
        let scene = Scene {
            width: 8,
            height: 4,
            items: vec![SceneItem::Label {
                layer_id: 0,
                text: "駅".into(),
                anchor: [4., 2.],
                layout: Default::default(),
                color: [0, 100, 250, 255],
                halo: None,
                sort_key: 0.,
            }],
        };
        let mut grid = CellGrid::new(4, 1);
        grid.palette = Palette::Ansi;
        for cell in &mut grid.cells {
            cell.bg = Some([0, 0, 200]);
        }
        assert_eq!(overlay_scene_labels(&scene, &mut grid, 0, 0, 4, 1, false), 1);
        grid.quantize(true);
        assert_ne!(grid.get(1, 0).fg, grid.get(1, 0).bg);
        assert_eq!(grid.get(1, 0).bg, grid.get(2, 0).bg);
    }

    #[test]
    fn label_collision_prevents_overlapping_wide_labels() {
        let mut scene = Scene { width: 100, height: 40, items: Vec::new() };
        scene.items.push(SceneItem::Label {
            layer_id: 7,
            text: "東京駅".into(),
            layout: Default::default(),
            anchor: [50.0, 20.0],
            color: [255, 255, 255, 255],
            halo: None,
            sort_key: 0.0,
        });
        scene.items.push(SceneItem::Label {
            layer_id: 7,
            text: "衝突".into(),
            layout: Default::default(),
            anchor: [52.0, 20.0],
            color: [255, 255, 255, 255],
            halo: None,
            sort_key: 1.0,
        });
        let mut grid = CellGrid::new(20, 5);
        let placed = overlay_scene_labels(&scene, &mut grid, 0, 0, 20, 5, false);
        assert_eq!(placed, 1);
        assert!(grid.cells.iter().any(|c| c.ch == '東'));

        // Move the second label to a later layer with a smaller stable ID.
        // Its higher sort key should no longer let the first label win.
        let SceneItem::Label { layer_id, .. } = &mut scene.items[1] else { unreachable!() };
        *layer_id = 2;
        let mut grid = CellGrid::new(20, 5);
        assert_eq!(overlay_scene_labels(&scene, &mut grid, 0, 0, 20, 5, false), 1);
        assert!(grid.cells.iter().any(|c| c.ch == '衝'));
    }

    #[test]
    fn batched_triangles_and_reused_scratch_match_fresh_renders() {
        let color = [40, 140, 210, 255];
        let poly_scene = Scene {
            width: 24,
            height: 24,
            items: vec![
                SceneItem::Background { color: [10, 20, 30, 255] },
                SceneItem::Fill {
                    color,
                    outline: None,
                    points: vec![[2., 2.], [22., 2.], [22., 22.], [2., 22.]],
                    ring_lens: vec![4],
                    clip: [0, 0, 24, 24],
                },
            ],
        };
        let tri_scene = Scene {
            width: 24,
            height: 24,
            items: vec![
                SceneItem::Background { color: [10, 20, 30, 255] },
                SceneItem::FillTriangles {
                    color,
                    verts: vec![[2., 2.], [22., 2.], [22., 22.], [2., 2.], [22., 22.], [2., 22.]],
                    clip: [0, 0, 24, 24],
                },
            ],
        };

        let mut scratch = SceneScratch::default();
        // Prime scratch with a larger smooth-mode frame first, then shrink to braille.
        let mut warmup = CellGrid::new(24, 12);
        render_scene_vectors_with_scratch(
            &poly_scene,
            None,
            &mut warmup,
            0,
            0,
            24,
            12,
            RenderMode::Smooth,
            false,
            &mut scratch,
        );

        let mut expected = CellGrid::new(12, 6);
        render_scene_vectors(&poly_scene, None, &mut expected, 0, 0, 12, 6, RenderMode::Braille, false);
        let mut actual = CellGrid::new(12, 6);
        render_scene_vectors_with_scratch(
            &tri_scene,
            None,
            &mut actual,
            0,
            0,
            12,
            6,
            RenderMode::Braille,
            false,
            &mut scratch,
        );
        assert_eq!(actual, expected);
    }
}
