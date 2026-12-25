//! RGBA framebuffer to Braille / ASCII terminal cells and incremental ANSI diff output.

use super::color::Palette;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderMode {
    Braille,
    Smooth,
    Ascii,
}

impl RenderMode {
    pub fn toggle(self) -> Self {
        match self {
            Self::Braille => Self::Ascii,
            Self::Ascii => Self::Smooth,
            Self::Smooth => Self::Braille,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Braille => "braille",
            Self::Ascii => "ascii",
            Self::Smooth => "smooth",
        }
    }
}

/// One cell of the terminal screen.
///
/// `width == 1` for ordinary glyphs, `width == 2` for double-width glyphs (CJK / emoji),
/// and `width == 0` for the trailing continuation cell of a double-width glyph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub fg: Option<[u8; 3]>,
    pub bg: Option<[u8; 3]>,
    pub width: u8,
    /// 1-based index into `CellGrid::clusters` for multi-scalar graphemes (e.g. ZWJ emoji), 0 = use `ch`.
    pub cluster: u16,
}

impl Default for Cell {
    fn default() -> Self {
        Self::blank()
    }
}

impl Cell {
    pub const fn blank() -> Self {
        Self { ch: ' ', fg: None, bg: None, width: 1, cluster: 0 }
    }

    pub const fn continuation(bg: Option<[u8; 3]>) -> Self {
        Self { ch: ' ', fg: None, bg, width: 0, cluster: 0 }
    }
}

/// Row-major grid of terminal cells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellGrid {
    pub palette: Palette,
    pub cols: u16,
    pub rows: u16,
    pub cells: Vec<Cell>,
    /// Multi-scalar grapheme clusters referenced by `Cell::cluster` (1-based).
    pub clusters: Vec<String>,
}

impl CellGrid {
    pub fn new(cols: u16, rows: u16) -> Self {
        Self {
            palette: Palette::default(),
            cols,
            rows,
            cells: vec![Cell::blank(); usize::from(cols) * usize::from(rows)],
            clusters: Vec::new(),
        }
    }

    /// Clear and resize in place so interactive redraws can swap two grids without reallocating.
    pub fn reset(&mut self, cols: u16, rows: u16, palette: Palette) {
        self.palette = palette;
        self.cols = cols;
        self.rows = rows;
        self.cells.clear();
        self.cells.resize(usize::from(cols) * usize::from(rows), Cell::blank());
        self.clusters.clear();
    }

    #[inline]
    pub fn index(&self, col: u16, row: u16) -> usize {
        usize::from(row) * usize::from(self.cols) + usize::from(col)
    }

    #[inline]
    pub fn get(&self, col: u16, row: u16) -> Cell {
        self.cells[self.index(col, row)]
    }

    #[inline]
    pub fn set(&mut self, col: u16, row: u16, cell: Cell) {
        let idx = self.index(col, row);
        self.cells[idx] = cell;
    }

    #[inline]
    pub fn cluster_str(&self, cell: Cell) -> Option<&str> {
        if cell.cluster == 0 { None } else { self.clusters.get(usize::from(cell.cluster - 1)).map(String::as_str) }
    }

    /// Place a single- or multi-scalar grapheme at `(col, row)` with display `width` (1 or 2).
    pub fn set_grapheme(
        &mut self,
        col: u16,
        row: u16,
        text: &str,
        width: u8,
        fg: Option<[u8; 3]>,
        bg: Option<[u8; 3]>,
    ) {
        if row >= self.rows || col >= self.cols || (width == 2 && col + 1 >= self.cols) {
            return;
        }
        let mut chars = text.chars();
        let Some(first) = chars.next() else { return };
        let cluster = if chars.next().is_some() {
            if self.clusters.len() < usize::from(u16::MAX) {
                self.clusters.push(text.to_string());
                self.clusters.len() as u16
            } else {
                0
            }
        } else {
            0
        };
        let w = width.clamp(1, 2);
        self.set(col, row, Cell { ch: first, fg, bg, width: w, cluster });
        if w == 2 {
            self.set(col + 1, row, Cell::continuation(bg));
        }
    }

    /// Place a double-width glyph at `(col, row)`, reserving `(col + 1, row)` as a continuation cell.
    /// Does nothing if it does not fit on the row.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_wide(&mut self, col: u16, row: u16, ch: char, fg: Option<[u8; 3]>, bg: Option<[u8; 3]>) {
        if col + 1 >= self.cols || row >= self.rows {
            return;
        }
        self.set(col, row, Cell { ch, fg, bg, width: 2, cluster: 0 });
        self.set(col + 1, row, Cell::continuation(bg));
    }

    /// Write a status line onto `row`, padding the rest of the row with spaces.
    pub fn write_status_row(&mut self, row: u16, text: &str, fg: Option<[u8; 3]>, bg: Option<[u8; 3]>) {
        if row >= self.rows {
            return;
        }
        let mut col = 0u16;
        for g in super::scene_render::split_graphemes(text) {
            let width = u16::from(g.width);
            if width > self.cols - col {
                break;
            }
            self.set_grapheme(col, row, g.text, g.width, fg, bg);
            col += width;
        }
        while col < self.cols {
            self.set(col, row, Cell { ch: ' ', fg, bg, width: 1, cluster: 0 });
            col += 1;
        }
    }
}

/// Braille dot bit for `(dx, dy)` in `0..2` × `0..4`.
/// Unicode Braille Patterns (U+2800..U+28FF):
/// col 0: bits 0, 1, 2, 6 (0x01, 0x02, 0x04, 0x40)
/// col 1: bits 3, 4, 5, 7 (0x08, 0x10, 0x20, 0x80)
pub(super) const BRAILLE_BIT: [[u8; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];

pub(super) const ASCII_RAMP: &[u8] = b" .:-=+*#%@";

#[inline]
pub(super) fn luma(rgb: [u8; 3]) -> u32 {
    // Rec. 709 integer weights summing to 1000.
    213 * u32::from(rgb[0]) + 715 * u32::from(rgb[1]) + 72 * u32::from(rgb[2])
}

#[inline]
pub(super) fn dist2(a: [u8; 3], b: [u8; 3]) -> u32 {
    let dr = i32::from(a[0]) - i32::from(b[0]);
    let dg = i32::from(a[1]) - i32::from(b[1]);
    let db = i32::from(a[2]) - i32::from(b[2]);
    (dr * dr + dg * dg + db * db) as u32
}

#[inline]
fn sample_rgb(rgba: &[u8], img_w: usize, img_h: usize, x: usize, y: usize) -> [u8; 3] {
    let x = x.min(img_w - 1);
    let y = y.min(img_h - 1);
    let i = (y * img_w + x) * 4;
    let a = u32::from(rgba[i + 3]);
    if a == 255 {
        [rgba[i], rgba[i + 1], rgba[i + 2]]
    } else if a == 0 {
        [0, 0, 0]
    } else {
        // Composite straight RGBA over black so transparent areas stay dark.
        [
            ((u32::from(rgba[i]) * a + 127) / 255) as u8,
            ((u32::from(rgba[i + 1]) * a + 127) / 255) as u8,
            ((u32::from(rgba[i + 2]) * a + 127) / 255) as u8,
        ]
    }
}

/// Convert an RGBA8 image (`img_w × img_h`) into the map pane region `(pane_col0, pane_row0)`
/// of size `pane_cols × pane_rows` inside `grid`.
#[allow(clippy::too_many_arguments)]
pub fn render_rgba_into_grid(
    rgba: &[u8],
    img_w: usize,
    img_h: usize,
    grid: &mut CellGrid,
    pane_col0: u16,
    pane_row0: u16,
    pane_cols: u16,
    pane_rows: u16,
    mode: RenderMode,
    mono: bool,
) {
    if img_w == 0 || img_h == 0 || pane_cols == 0 || pane_rows == 0 || rgba.len() < img_w * img_h * 4 {
        return;
    }
    let dot_w = usize::from(pane_cols) * 2;
    let dot_h = usize::from(pane_rows) * 4;
    let map_x = |dx: usize| -> usize { if dot_w == img_w { dx } else { (dx * 2 + 1) * img_w / (dot_w * 2) } };
    let map_y = |dy: usize| -> usize { if dot_h == img_h { dy } else { (dy * 2 + 1) * img_h / (dot_h * 2) } };

    for r in 0..pane_rows {
        let out_row = pane_row0 + r;
        if out_row >= grid.rows {
            break;
        }
        let ys = [
            map_y(usize::from(r) * 4),
            map_y(usize::from(r) * 4 + 1),
            map_y(usize::from(r) * 4 + 2),
            map_y(usize::from(r) * 4 + 3),
        ];
        for c in 0..pane_cols {
            let out_col = pane_col0 + c;
            if out_col >= grid.cols {
                break;
            }
            let x0 = map_x(usize::from(c) * 2);
            let x1 = map_x(usize::from(c) * 2 + 1);
            let mut samples = [[0u8; 3]; 8];
            for (dy, &sy) in ys.iter().enumerate() {
                samples[dy * 2] = sample_rgb(rgba, img_w, img_h, x0, sy);
                samples[dy * 2 + 1] = sample_rgb(rgba, img_w, img_h, x1, sy);
            }
            let cell = match mode {
                RenderMode::Braille | RenderMode::Smooth => braille_cell(&samples, mono),
                RenderMode::Ascii => ascii_cell(&samples, mono),
            };
            grid.set(out_col, out_row, cell);
        }
    }
}

fn braille_cell(samples: &[[u8; 3]; 8], mono: bool) -> Cell {
    if mono {
        let mut mask = 0u8;
        let mut min_l = u32::MAX;
        let mut max_l = 0u32;
        let mut lumas = [0u32; 8];
        for (i, &rgb) in samples.iter().enumerate() {
            let l = luma(rgb);
            lumas[i] = l;
            min_l = min_l.min(l);
            max_l = max_l.max(l);
        }
        // Highlight edges when a cell has contrast; otherwise use a global mid-luminance threshold.
        let thresh = if max_l - min_l >= 25_000 { (min_l + max_l) / 2 } else { 128_000 };
        for (i, &l) in lumas.iter().enumerate() {
            if l >= thresh {
                mask |= BRAILLE_BIT[i / 2][i % 2];
            }
        }
        let ch = if mask == 0 { ' ' } else { char::from_u32(0x2800 + u32::from(mask)).unwrap() };
        return Cell { ch, fg: None, bg: None, width: 1, cluster: 0 };
    }

    // Find the farthest pair of pixels in RGB space so hue-contrasting features
    // (e.g. a red road over a green park with equal luminance) still separate cleanly.
    let mut best_d2 = 0u32;
    let mut seed_a = samples[0];
    let mut seed_b = samples[0];
    for i in 0..8 {
        for j in (i + 1)..8 {
            let d = dist2(samples[i], samples[j]);
            if d > best_d2 {
                best_d2 = d;
                seed_a = samples[i];
                seed_b = samples[j];
            }
        }
    }

    // Nearly flat cell: emit a solid background space with the average color.
    if best_d2 <= 36 {
        let bg = average_rgb(samples);
        return Cell { ch: ' ', fg: None, bg: Some(bg), width: 1, cluster: 0 };
    }

    let mut sum_a = [0u32; 3];
    let mut sum_b = [0u32; 3];
    let mut cnt_a = 0u32;
    let mut cnt_b = 0u32;
    let mut is_b = [false; 8];
    for (i, &rgb) in samples.iter().enumerate() {
        if dist2(rgb, seed_b) < dist2(rgb, seed_a) {
            is_b[i] = true;
            cnt_b += 1;
            sum_b[0] += u32::from(rgb[0]);
            sum_b[1] += u32::from(rgb[1]);
            sum_b[2] += u32::from(rgb[2]);
        } else {
            cnt_a += 1;
            sum_a[0] += u32::from(rgb[0]);
            sum_a[1] += u32::from(rgb[1]);
            sum_a[2] += u32::from(rgb[2]);
        }
    }

    if cnt_a == 0 || cnt_b == 0 {
        let bg = average_rgb(samples);
        return Cell { ch: ' ', fg: None, bg: Some(bg), width: 1, cluster: 0 };
    }

    let mean_a = [(sum_a[0] / cnt_a) as u8, (sum_a[1] / cnt_a) as u8, (sum_a[2] / cnt_a) as u8];
    let mean_b = [(sum_b[0] / cnt_b) as u8, (sum_b[1] / cnt_b) as u8, (sum_b[2] / cnt_b) as u8];

    // Put the minority cluster in the Braille dots (fg) and the majority cluster in the cell
    // background (bg) so thin streets and rivers draw as crisp dots on land/water.
    let fg_is_b = if cnt_b != cnt_a { cnt_b < cnt_a } else { luma(mean_b) > luma(mean_a) };
    let (fg, bg) = if fg_is_b { (mean_b, mean_a) } else { (mean_a, mean_b) };

    let mut mask = 0u8;
    for (i, &in_b) in is_b.iter().enumerate() {
        if in_b == fg_is_b {
            mask |= BRAILLE_BIT[i / 2][i % 2];
        }
    }

    let ch = if mask == 0 { ' ' } else { char::from_u32(0x2800 + u32::from(mask)).unwrap() };
    Cell { ch, fg: if mask == 0 { None } else { Some(fg) }, bg: Some(bg), width: 1, cluster: 0 }
}

fn ascii_cell(samples: &[[u8; 3]; 8], mono: bool) -> Cell {
    let avg = average_rgb(samples);
    let mut min_l = u32::MAX;
    let mut max_l = 0u32;
    let mut lumas = [0u32; 8];
    for (i, &rgb) in samples.iter().enumerate() {
        let l = luma(rgb);
        lumas[i] = l;
        min_l = min_l.min(l);
        max_l = max_l.max(l);
    }

    if mono {
        let l = luma(avg);
        let idx = ((l * (ASCII_RAMP.len() as u32 - 1)) / 255_000) as usize;
        return Cell {
            ch: ASCII_RAMP[idx.min(ASCII_RAMP.len() - 1)] as char,
            fg: None,
            bg: None,
            width: 1,
            cluster: 0,
        };
    }

    if max_l - min_l < 18_000 {
        return Cell { ch: ' ', fg: None, bg: Some(avg), width: 1, cluster: 0 };
    }

    // Use a simple directional ASCII stroke for high-contrast cells so roads stay recognizable.
    let top_l = (lumas[0] + lumas[1] + lumas[2] + lumas[3]) / 4;
    let bot_l = (lumas[4] + lumas[5] + lumas[6] + lumas[7]) / 4;
    let left_l = (lumas[0] + lumas[2] + lumas[4] + lumas[6]) / 4;
    let right_l = (lumas[1] + lumas[3] + lumas[5] + lumas[7]) / 4;
    let ch = if top_l.abs_diff(bot_l) > left_l.abs_diff(right_l) * 2 {
        '-'
    } else if left_l.abs_diff(right_l) > top_l.abs_diff(bot_l) * 2 {
        '|'
    } else {
        '+'
    };

    // Pick the highest-contrast pixel as fg and the average as bg.
    let fg = *samples.iter().max_by_key(|&&rgb| dist2(rgb, avg)).unwrap();
    Cell { ch, fg: Some(fg), bg: Some(avg), width: 1, cluster: 0 }
}

fn average_rgb(samples: &[[u8; 3]; 8]) -> [u8; 3] {
    let mut sum = [0u32; 3];
    for &rgb in samples {
        sum[0] += u32::from(rgb[0]);
        sum[1] += u32::from(rgb[1]);
        sum[2] += u32::from(rgb[2]);
    }
    [(sum[0] / 8) as u8, (sum[1] / 8) as u8, (sum[2] / 8) as u8]
}

/// Emit ANSI escape sequences updating the terminal from `prev` to `next`.
///
/// When `prev` is `None` or has different dimensions, performs a full redraw.
/// Otherwise writes only changed runs of cells, expanding across both halves of any
/// double-width glyph (`width == 2` / `width == 0`) that appears, moves, or disappears.
#[cfg_attr(not(test), allow(dead_code))]
pub fn write_diff(prev: Option<&CellGrid>, next: &CellGrid, out: &mut String, sync_output: bool) {
    write_diff_with_scratch(prev, next, out, &mut Vec::new(), sync_output);
}

/// Same as `write_diff`, reusing `dirty` across frames to avoid per-frame allocations.
pub fn write_diff_with_scratch(
    prev: Option<&CellGrid>,
    next: &CellGrid,
    out: &mut String,
    dirty: &mut Vec<bool>,
    sync_output: bool,
) {
    out.clear();
    if sync_output {
        out.push_str("\x1b[?2026h");
    }

    let full = match prev {
        Some(p) => p.palette != next.palette || p.cols != next.cols || p.rows != next.rows,
        None => true,
    };

    let mut cur_fg: Option<[u8; 3]> = None;
    let mut cur_bg: Option<[u8; 3]> = None;
    let mut fg_dirty = true;
    let mut bg_dirty = true;
    let mut cursor_col: Option<u16> = None;
    let mut cursor_row: Option<u16> = None;

    if full {
        out.push_str("\x1b[0m\x1b[H");
        fg_dirty = false;
        bg_dirty = false;
        cursor_col = Some(0);
        cursor_row = Some(0);
    }

    let cols = usize::from(next.cols);
    dirty.clear();
    dirty.resize(cols, false);

    for row in 0..next.rows {
        let row_start = usize::from(row) * cols;
        if full {
            dirty.fill(true);
        } else {
            let prev = prev.unwrap();
            dirty.fill(false);
            for col in 0..cols {
                let p = prev.cells[row_start + col];
                let n = next.cells[row_start + col];
                let changed = p.ch != n.ch
                    || p.fg != n.fg
                    || p.bg != n.bg
                    || p.width != n.width
                    || prev.cluster_str(p) != next.cluster_str(n);
                if changed {
                    dirty[col] = true;
                    // Clearing or overwriting either half of a wide glyph must touch both cells.
                    if (p.width == 0 || n.width == 0) && col > 0 {
                        dirty[col - 1] = true;
                    }
                    if (p.width == 2 || n.width == 2) && col + 1 < cols {
                        dirty[col + 1] = true;
                    }
                }
            }
            // Bridge tiny 1-cell gaps inside a row when moving the cursor would cost more bytes.
            for col in 1..cols.saturating_sub(1) {
                if !dirty[col] && dirty[col - 1] && dirty[col + 1] && next.cells[row_start + col].width == 1 {
                    dirty[col] = true;
                }
            }
            // If bridging or a wide cell left a trailing continuation cell dirty, pull in its lead.
            for col in 1..cols {
                if dirty[col] && next.cells[row_start + col].width == 0 {
                    dirty[col - 1] = true;
                }
            }
        }

        let mut col = 0usize;
        while col < cols {
            if !dirty[col] {
                col += 1;
                continue;
            }
            let cell = next.cells[row_start + col];
            if cell.width == 0 {
                // Emitted together with its leading wide cell; only reachable if malformed.
                col += 1;
                continue;
            }
            let col_u16 = col as u16;
            if cursor_row != Some(row) || cursor_col != Some(col_u16) {
                if cursor_row == Some(row)
                    && let Some(cur_c) = cursor_col
                    && col_u16 > cur_c
                {
                    let dx = col_u16 - cur_c;
                    out.push_str("\x1b[");
                    if dx > 1 {
                        push_u16(out, dx);
                    }
                    out.push('C');
                } else {
                    out.push_str("\x1b[");
                    push_u16(out, row + 1);
                    out.push(';');
                    push_u16(out, col_u16 + 1);
                    out.push('H');
                }
            }
            // Blank spaces render no foreground ink; preserve current fg across gaps to avoid SGR churn.
            let skip_fg = cell.ch == ' ' && cell.cluster == 0 && cell.fg.is_none();
            let want_fg = !skip_fg && (fg_dirty || cur_fg != cell.fg);
            let want_bg = bg_dirty || cur_bg != cell.bg;
            if want_fg || want_bg {
                write_sgr(out, next.palette, want_fg, cell.fg, want_bg, cell.bg, cur_fg, cur_bg);
                if want_fg {
                    cur_fg = cell.fg;
                    fg_dirty = false;
                }
                if want_bg {
                    cur_bg = cell.bg;
                    bg_dirty = false;
                }
            }
            if let Some(s) = next.cluster_str(cell) {
                out.push_str(s);
            } else {
                out.push(cell.ch);
            }
            let advance = u16::from(cell.width.max(1));
            cursor_row = Some(row);
            cursor_col = Some(col_u16.saturating_add(advance));
            col += usize::from(advance);
        }
    }

    if cur_fg.is_some() || cur_bg.is_some() {
        out.push_str("\x1b[0m");
    }
    if sync_output {
        out.push_str("\x1b[?2026l");
    }
}

/// Format a `CellGrid` as newline-separated rows for one-shot stdout output (no cursor moves).
pub fn write_snapshot(grid: &CellGrid, out: &mut String) {
    out.clear();
    let cols = usize::from(grid.cols);
    for row in 0..grid.rows {
        let mut cur_fg: Option<[u8; 3]> = None;
        let mut cur_bg: Option<[u8; 3]> = None;
        let row_start = usize::from(row) * cols;
        let mut col = 0usize;
        while col < cols {
            let cell = grid.cells[row_start + col];
            if cell.width == 0 {
                col += 1;
                continue;
            }
            let skip_fg = cell.ch == ' ' && cell.cluster == 0 && cell.fg.is_none();
            let want_fg = !skip_fg && cur_fg != cell.fg;
            let want_bg = cur_bg != cell.bg;
            if want_fg || want_bg {
                write_sgr(out, grid.palette, want_fg, cell.fg, want_bg, cell.bg, cur_fg, cur_bg);
                if want_fg {
                    cur_fg = cell.fg;
                }
                if want_bg {
                    cur_bg = cell.bg;
                }
            }
            if let Some(s) = grid.cluster_str(cell) {
                out.push_str(s);
            } else {
                out.push(cell.ch);
            }
            col += usize::from(cell.width.max(1));
        }
        if cur_fg.is_some() || cur_bg.is_some() {
            out.push_str("\x1b[0m");
        }
        out.push('\n');
    }
}

#[allow(clippy::too_many_arguments)]
fn write_sgr(
    out: &mut String,
    palette: Palette,
    want_fg: bool,
    fg: Option<[u8; 3]>,
    want_bg: bool,
    bg: Option<[u8; 3]>,
    cur_fg: Option<[u8; 3]>,
    cur_bg: Option<[u8; 3]>,
) {
    if palette == Palette::Mono {
        return;
    }
    let next_fg = if want_fg { fg } else { cur_fg };
    let next_bg = if want_bg { bg } else { cur_bg };
    if next_fg.is_none() && next_bg.is_none() && (want_fg || want_bg) {
        out.push_str("\x1b[0m");
        return;
    }
    let start = out.len();
    out.push_str("\x1b[");
    let mut sep = false;
    if want_fg {
        match fg {
            Some(rgb) => sep = palette.emit_params(out, rgb, true),
            None => {
                out.push_str("39");
                sep = true;
            }
        }
    }
    if want_bg {
        if sep {
            out.push(';');
        }
        let before = out.len();
        match bg {
            Some(rgb) => {
                let _ = palette.emit_params(out, rgb, false);
            }
            None => out.push_str("49"),
        }
        if out.len() == before && sep {
            out.pop();
        }
    }
    if out.len() == start + 2 {
        out.truncate(start);
    } else {
        out.push('m');
    }
}

#[inline]
fn push_u16(out: &mut String, mut v: u16) {
    let mut buf = [0u8; 5];
    let mut len = 0usize;
    loop {
        buf[len] = b'0' + (v % 10) as u8;
        len += 1;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    for &b in buf[..len].iter().rev() {
        out.push(b as char);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tiny virtual terminal emulator used to verify that applying incremental ANSI diffs
    /// produces the exact same screen as a full redraw, including double-width glyphs.
    struct VirtualTerminal {
        grid: CellGrid,
        col: u16,
        row: u16,
        fg: Option<[u8; 3]>,
        bg: Option<[u8; 3]>,
    }

    impl VirtualTerminal {
        fn new(cols: u16, rows: u16) -> Self {
            Self { grid: CellGrid::new(cols, rows), col: 0, row: 0, fg: None, bg: None }
        }

        fn apply(&mut self, ansi: &str) {
            use unicode_segmentation::UnicodeSegmentation;
            use unicode_width::UnicodeWidthStr;
            let bytes = ansi.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
                    i += 2;
                    let start = i;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    assert!(i < bytes.len(), "unterminated CSI");
                    let cmd = bytes[i];
                    let params = &ansi[start..i];
                    i += 1;
                    self.exec_csi(params, cmd);
                    continue;
                }
                let text_start = i;
                while i < bytes.len() && bytes[i] != 0x1b {
                    i += 1;
                }
                for g in ansi[text_start..i].graphemes(true) {
                    let w = g.width().clamp(1, 2) as u8;
                    self.put_grapheme(g, w);
                }
            }
        }

        fn exec_csi(&mut self, params: &str, cmd: u8) {
            match cmd {
                b'H' => {
                    let mut parts = params.split(';');
                    let r = parts.next().and_then(|s| s.parse::<u16>().ok()).unwrap_or(1);
                    let c = parts.next().and_then(|s| s.parse::<u16>().ok()).unwrap_or(1);
                    self.row = r.saturating_sub(1);
                    self.col = c.saturating_sub(1);
                }
                b'C' => {
                    let n = if params.is_empty() { 1 } else { params.parse::<u16>().unwrap_or(1).max(1) };
                    self.col = self.col.saturating_add(n);
                }
                b'm' => {
                    let nums: Vec<u16> = if params.is_empty() {
                        vec![0]
                    } else {
                        params.split(';').filter_map(|s| s.parse().ok()).collect()
                    };
                    let mut k = 0;
                    while k < nums.len() {
                        match nums[k] {
                            0 => {
                                self.fg = None;
                                self.bg = None;
                                k += 1;
                            }
                            39 => {
                                self.fg = None;
                                k += 1;
                            }
                            49 => {
                                self.bg = None;
                                k += 1;
                            }
                            30..=37 => {
                                self.fg = Some(super::super::color::decode_ansi((nums[k] - 30) as u8));
                                k += 1;
                            }
                            90..=97 => {
                                self.fg = Some(super::super::color::decode_ansi((nums[k] - 90 + 8) as u8));
                                k += 1;
                            }
                            40..=47 => {
                                self.bg = Some(super::super::color::decode_ansi((nums[k] - 40) as u8));
                                k += 1;
                            }
                            100..=107 => {
                                self.bg = Some(super::super::color::decode_ansi((nums[k] - 100 + 8) as u8));
                                k += 1;
                            }
                            38 if k + 4 < nums.len() && nums[k + 1] == 2 => {
                                self.fg = Some([nums[k + 2] as u8, nums[k + 3] as u8, nums[k + 4] as u8]);
                                k += 5;
                            }
                            48 if k + 4 < nums.len() && nums[k + 1] == 2 => {
                                self.bg = Some([nums[k + 2] as u8, nums[k + 3] as u8, nums[k + 4] as u8]);
                                k += 5;
                            }
                            38 if k + 2 < nums.len() && nums[k + 1] == 5 => {
                                self.fg = Some(super::super::color::decode_xterm(nums[k + 2] as u8));
                                k += 3;
                            }
                            48 if k + 2 < nums.len() && nums[k + 1] == 5 => {
                                self.bg = Some(super::super::color::decode_xterm(nums[k + 2] as u8));
                                k += 3;
                            }
                            _ => k += 1,
                        }
                    }
                }
                // Synchronized output (?2026h / ?2026l): no-op for screen state.
                b'h' | b'l' => {}
                other => panic!("unexpected CSI command: {}", other as char),
            }
        }

        fn put_grapheme(&mut self, text: &str, width: u8) {
            assert!(self.row < self.grid.rows && self.col < self.grid.cols);
            // Emulate real terminal wide-char clobbering: writing over the second half of a wide
            // cell blanks its first half, and writing over the first half blanks its second half.
            let prev = self.grid.get(self.col, self.row);
            if prev.width == 0 && self.col > 0 {
                self.grid.set(self.col - 1, self.row, Cell::blank());
            } else if prev.width == 2 && self.col + 1 < self.grid.cols {
                self.grid.set(self.col + 1, self.row, Cell::blank());
            }
            if width == 2 {
                assert!(self.col + 1 < self.grid.cols);
                let next_prev = self.grid.get(self.col + 1, self.row);
                if next_prev.width == 2 && self.col + 2 < self.grid.cols {
                    self.grid.set(self.col + 2, self.row, Cell::blank());
                }
            }
            self.grid.set_grapheme(self.col, self.row, text, width, self.fg, self.bg);
            self.col += u16::from(width);
        }
    }

    fn assert_same_screen(a: &CellGrid, b: &CellGrid) {
        assert_eq!((a.cols, a.rows), (b.cols, b.rows));
        for row in 0..a.rows {
            for col in 0..a.cols {
                let ca = a.get(col, row);
                let cb = b.get(col, row);
                let blank_space = ca.ch == ' ' && cb.ch == ' ' && ca.cluster == 0 && cb.cluster == 0;
                assert_eq!(
                    (ca.ch, if blank_space { None } else { ca.fg }, ca.bg, ca.width, a.cluster_str(ca)),
                    (cb.ch, if blank_space { None } else { cb.fg }, cb.bg, cb.width, b.cluster_str(cb)),
                    "mismatch at ({col},{row})"
                );
            }
        }
    }

    #[test]
    fn braille_separates_isoluminant_road_on_park() {
        // Red road and green park with nearly identical luminance (~125).
        let park = [60u8, 150, 60, 255];
        let road = [215u8, 105, 80, 255];
        let mut rgba = vec![0u8; 2 * 4 * 4];
        for y in 0..4 {
            for x in 0..2 {
                let px = if y == 1 { road } else { park };
                rgba[(y * 2 + x) * 4..(y * 2 + x) * 4 + 4].copy_from_slice(&px);
            }
        }
        let mut grid = CellGrid::new(1, 1);
        render_rgba_into_grid(&rgba, 2, 4, &mut grid, 0, 0, 1, 1, RenderMode::Braille, false);
        let cell = grid.get(0, 0);
        // Row 1 is dots (0,1)=0x02 and (1,1)=0x10 -> 0x12.
        assert_eq!(cell.ch, char::from_u32(0x2800 + 0x12).unwrap());
        assert_eq!(cell.fg, Some([215, 105, 80]));
        assert_eq!(cell.bg, Some([60, 150, 60]));
    }

    #[test]
    fn braille_flat_cell_is_space_with_background() {
        let water = [100u8, 160, 220, 255];
        let mut rgba = Vec::with_capacity(2 * 4 * 4);
        for _ in 0..8 {
            rgba.extend_from_slice(&water);
        }
        let mut grid = CellGrid::new(1, 1);
        render_rgba_into_grid(&rgba, 2, 4, &mut grid, 0, 0, 1, 1, RenderMode::Braille, false);
        let cell = grid.get(0, 0);
        assert_eq!(cell.ch, ' ');
        assert_eq!(cell.fg, None);
        assert_eq!(cell.bg, Some([100, 160, 220]));
    }

    #[test]
    fn incremental_diff_matches_full_redraw_across_wide_label_transitions() {
        let land = Some([220, 220, 200]);
        let ink = Some([20, 20, 20]);

        let mut frame_a = CellGrid::new(12, 3);
        for y in 0..3 {
            for x in 0..12 {
                frame_a.set(x, y, Cell { ch: ' ', fg: None, bg: land, width: 1, cluster: 0 });
            }
        }
        // Wide CJK label and emoji on row 1.
        frame_a.set_wide(2, 1, '東', ink, land);
        frame_a.set_wide(4, 1, '京', ink, land);
        frame_a.set_wide(7, 1, '🚉', ink, land);

        // Frame B: "東京" replaced by narrow "T" at col 2 (and col 3..5 restored to land),
        // and emoji shifts left by 1 cell (overlapping its old leading cell!).
        let mut frame_b = CellGrid::new(12, 3);
        for y in 0..3 {
            for x in 0..12 {
                frame_b.set(x, y, Cell { ch: ' ', fg: None, bg: land, width: 1, cluster: 0 });
            }
        }
        frame_b.set(2, 1, Cell { ch: 'T', fg: ink, bg: land, width: 1, cluster: 0 });
        frame_b.set_wide(6, 1, '🚉', ink, land);

        // Frame C: wide glyph completely disappears.
        let mut frame_c = CellGrid::new(12, 3);
        for y in 0..3 {
            for x in 0..12 {
                frame_c.set(x, y, Cell { ch: ' ', fg: None, bg: land, width: 1, cluster: 0 });
            }
        }

        let mut inc_vt = VirtualTerminal::new(12, 3);
        let mut buf = String::new();
        write_diff(None, &frame_a, &mut buf, true);
        inc_vt.apply(&buf);
        assert_same_screen(&inc_vt.grid, &frame_a);

        let mut diff_ab = String::new();
        write_diff(Some(&frame_a), &frame_b, &mut diff_ab, true);
        inc_vt.apply(&diff_ab);
        let mut full_b_vt = VirtualTerminal::new(12, 3);
        write_diff(None, &frame_b, &mut buf, true);
        full_b_vt.apply(&buf);
        assert_same_screen(&inc_vt.grid, &full_b_vt.grid);
        assert!(
            diff_ab.len() < buf.len(),
            "incremental diff ({}) should be smaller than full ({})",
            diff_ab.len(),
            buf.len()
        );

        let mut diff_bc = String::new();
        write_diff(Some(&frame_b), &frame_c, &mut diff_bc, true);
        inc_vt.apply(&diff_bc);
        let mut full_c_vt = VirtualTerminal::new(12, 3);
        write_diff(None, &frame_c, &mut buf, true);
        full_c_vt.apply(&buf);
        assert_same_screen(&inc_vt.grid, &full_c_vt.grid);
    }

    #[test]
    fn incremental_diff_matches_full_redraw_for_indexed_palettes_and_clusters() {
        let land = Some([45, 95, 65]);
        let road = Some([230, 180, 40]);
        let ink = Some([250, 250, 250]);

        for palette in [Palette::Xterm, Palette::Ansi] {
            let mut frame_a = CellGrid::new(14, 2);
            frame_a.palette = palette;
            for cell in &mut frame_a.cells {
                cell.bg = land;
            }
            frame_a.set_grapheme(2, 0, "🇯🇵", 2, ink, land);
            frame_a.set_grapheme(5, 0, "👨‍👩‍👧", 2, ink, land);
            frame_a.set(1, 1, Cell { ch: '⠒', fg: road, bg: land, width: 1, cluster: 0 });
            frame_a.quantize(false);

            let mut frame_b = CellGrid::new(14, 2);
            frame_b.palette = palette;
            for cell in &mut frame_b.cells {
                cell.bg = land;
            }
            // Shift the ZWJ cluster left by 1 cell and replace the flag with ASCII.
            frame_b.set(2, 0, Cell { ch: 'J', fg: ink, bg: land, width: 1, cluster: 0 });
            frame_b.set(3, 0, Cell { ch: 'P', fg: ink, bg: land, width: 1, cluster: 0 });
            frame_b.set_grapheme(4, 0, "👨‍👩‍👧", 2, ink, land);
            frame_b.set(2, 1, Cell { ch: '⠒', fg: road, bg: land, width: 1, cluster: 0 });
            frame_b.quantize(false);

            let mut inc_vt = VirtualTerminal::new(14, 2);
            let mut dirty = Vec::new();
            let mut ansi = String::new();
            write_diff_with_scratch(None, &frame_a, &mut ansi, &mut dirty, true);
            inc_vt.apply(&ansi);
            assert_same_screen(&inc_vt.grid, &frame_a);

            write_diff_with_scratch(Some(&frame_a), &frame_b, &mut ansi, &mut dirty, true);
            inc_vt.apply(&ansi);

            let mut full_vt = VirtualTerminal::new(14, 2);
            let mut full_ansi = String::new();
            write_diff_with_scratch(None, &frame_b, &mut full_ansi, &mut dirty, true);
            full_vt.apply(&full_ansi);
            assert_same_screen(&inc_vt.grid, &full_vt.grid);
            assert_same_screen(&inc_vt.grid, &frame_b);
        }
    }
}

#[test]
fn status_is_grapheme_safe_and_pads_a_clipped_wide_character() {
    let mut grid = CellGrid::new(10, 1);
    grid.write_status_row(0, "©東京駅🚅\n東", None, None);
    assert_eq!(grid.cells[0].ch, '©');
    assert_eq!(grid.cells[5].ch, '駅');
    assert_eq!(grid.cells[6].width, 0);
    assert_eq!(grid.cells[7].ch, '🚅');
    assert_eq!(grid.cells[9].ch, ' ');
    grid.write_status_row(0, "👩‍🚀\x1b", None, None);
    assert_eq!(grid.cluster_str(grid.cells[0]), Some("👩‍🚀"));
    assert!(grid.cells[2..].iter().all(|c| c.ch == ' ' && c.width == 1));
}
