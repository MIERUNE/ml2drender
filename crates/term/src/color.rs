//! Quantize before comparing frames so equivalent terminal colors can share runs.
use super::braille::{CellGrid, dist2};

type Rgb = [u8; 3];

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Palette {
    #[default]
    TrueColor,
    Xterm,
    Ansi,
    Mono,
}

// Conventional ANSI colors. Actual colors depend on the terminal theme.
const ANSI: [Rgb; 16] = [
    [0, 0, 0],
    [128, 0, 0],
    [0, 128, 0],
    [128, 128, 0],
    [0, 0, 128],
    [128, 0, 128],
    [0, 128, 128],
    [192, 192, 192],
    [128, 128, 128],
    [255, 0, 0],
    [0, 255, 0],
    [255, 255, 0],
    [0, 0, 255],
    [255, 0, 255],
    [0, 255, 255],
    [255, 255, 255],
];
const BAYER: [i16; 16] = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];

fn xterm(rgb: Rgb) -> (u8, Rgb) {
    // Compare the nearest cube entry with the nearest gray. Avoid theme-dependent entries 0..15.
    let levels = rgb.map(|v| match v {
        0..=47 => 0,
        48..=114 => 1,
        _ => 2 + (v - 115) / 40,
    });
    let cube = levels.map(|i| [0, 95, 135, 175, 215, 255][usize::from(i)]);
    let gray = ((rgb.map(u16::from).iter().sum::<u16>() / 3).saturating_sub(3) / 10).min(23) as u8;
    let ramp = [8 + 10 * gray; 3];
    if dist2(rgb, ramp) < dist2(rgb, cube) {
        (232 + gray, ramp)
    } else {
        (16 + 36 * levels[0] + 6 * levels[1] + levels[2], cube)
    }
}

#[cfg(test)]
pub(super) fn decode_ansi(index: u8) -> Rgb {
    ANSI[usize::from(index.min(15))]
}

#[cfg(test)]
pub(super) fn decode_xterm(index: u8) -> Rgb {
    if index < 16 {
        ANSI[usize::from(index)]
    } else if index >= 232 {
        [8 + (index - 232) * 10; 3]
    } else {
        let k = index - 16;
        [k / 36, k / 6 % 6, k % 6].map(|j| [0, 95, 135, 175, 215, 255][usize::from(j)])
    }
}

impl Palette {
    pub fn parse(value: &str) -> Result<Self, String> {
        Ok(match value {
            "auto" => {
                let term = std::env::var("TERM").unwrap_or_default();
                let color = std::env::var("COLORTERM").unwrap_or_default();
                if term == "dumb" || std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) {
                    Self::Mono
                } else if matches!(color.as_str(), "truecolor" | "24bit") || term.ends_with("-direct") {
                    Self::TrueColor
                } else if term.contains("256color") {
                    Self::Xterm
                } else if term.is_empty() {
                    Self::TrueColor
                } else {
                    Self::Ansi
                }
            }
            "truecolor" => Self::TrueColor,
            "256" => Self::Xterm,
            "16" => Self::Ansi,
            "mono" => Self::Mono,
            _ => return Err(format!("invalid --color: {value} (expected auto, truecolor, 256, 16 or mono)")),
        })
    }

    fn nearest(self, rgb: Rgb) -> (u8, Rgb) {
        match self {
            Self::Ansi => {
                let (i, &color) = ANSI.iter().enumerate().min_by_key(|(_, c)| dist2(rgb, **c)).unwrap();
                (i as u8, color)
            }
            Self::Xterm => xterm(rgb),
            _ => (0, rgb),
        }
    }

    pub fn label_ink(self, ink: Rgb, bg: Option<Rgb>) -> Rgb {
        if matches!(self, Self::Ansi | Self::Xterm)
            && let Some(bg) = bg
            && self.nearest(ink).0 == self.nearest(bg).0
        {
            return if super::braille::luma(self.nearest(bg).1) > 135_000 { [0; 3] } else { [255; 3] };
        }
        ink
    }

    fn apply(self, grid: &mut CellGrid, ordered: bool) {
        if !matches!(self, Self::Ansi | Self::Xterm) {
            return;
        }
        let cols = usize::from(grid.cols);
        for (i, cell) in grid.cells.iter_mut().enumerate() {
            cell.fg = cell.fg.map(|c| self.nearest(c).1);
            if let Some(rgb) = cell.bg {
                let mut mapped = self.nearest(rgb).1;
                // Text and status padding carry an ink color even on spaces.
                if ordered && cell.fg.is_none() && mapped != rgb && cell.ch == ' ' && cell.width == 1 {
                    let rank = BAYER[(i / cols % 4) * 4 + i % cols % 4];
                    let bias = (2 * rank - 15) * if self == Self::Ansi { 4 } else { 1 };
                    mapped = self.nearest(rgb.map(|v| (i16::from(v) + bias).clamp(0, 255) as u8)).1;
                }
                cell.bg = Some(mapped);
                // Both halves can collapse to the same palette entry.
                if cell.ch == '▀' && cell.fg == cell.bg && cell.cluster == 0 {
                    cell.ch = ' ';
                    cell.fg = None;
                }
            }
        }
    }

    /// Append bare SGR parameters (without `\x1b[` or `m`) so fg and bg can share one CSI sequence.
    /// Returns `true` if any parameter was written.
    #[inline]
    pub(super) fn emit_params(self, out: &mut String, rgb: Rgb, foreground: bool) -> bool {
        let base = if foreground { 30u8 } else { 40u8 };
        match self {
            Self::TrueColor => {
                out.push_str(if foreground { "38;2;" } else { "48;2;" });
                push_u8(out, rgb[0]);
                out.push(';');
                push_u8(out, rgb[1]);
                out.push(';');
                push_u8(out, rgb[2]);
                true
            }
            Self::Xterm => {
                out.push_str(if foreground { "38;5;" } else { "48;5;" });
                push_u8(out, xterm(rgb).0);
                true
            }
            Self::Ansi => {
                let index = self.nearest(rgb).0;
                push_u8(out, base + index % 8 + 60 * (index / 8));
                true
            }
            Self::Mono => false,
        }
    }
}

#[inline]
pub(super) fn push_u8(out: &mut String, v: u8) {
    if v >= 100 {
        out.push((b'0' + v / 100) as char);
        out.push((b'0' + (v / 10) % 10) as char);
        out.push((b'0' + v % 10) as char);
    } else if v >= 10 {
        out.push((b'0' + v / 10) as char);
        out.push((b'0' + v % 10) as char);
    } else {
        out.push((b'0' + v) as char);
    }
}

impl CellGrid {
    pub fn quantize(&mut self, ordered: bool) {
        self.palette.apply(self, ordered);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn status_padding_stays_uniform_while_map_background_dithers() {
        let mut grid = CellGrid::new(8, 2);
        for cell in &mut grid.cells {
            cell.bg = Some([60; 3]);
        }
        grid.write_status_row(1, "z 12", Some([235; 3]), Some([30, 34, 42]));
        grid.palette = Palette::Ansi;
        grid.quantize(true);
        assert!(grid.cells[..8].iter().any(|cell| cell.bg != grid.cells[0].bg));
        assert!(grid.cells[8..].iter().all(|cell| cell.bg == grid.cells[8].bg));
    }

    #[test]
    fn identical_halves_become_a_single_background() {
        let mut grid = CellGrid::new(1, 1);
        grid.palette = Palette::Xterm;
        grid.cells[0].ch = '▀';
        grid.cells[0].fg = Some([254, 0, 0]);
        grid.cells[0].bg = Some([255, 0, 0]);
        grid.quantize(false);
        assert_eq!(grid.cells[0].ch, ' ');
        assert_eq!(grid.cells[0].fg, None);
        assert_eq!(grid.cells[0].bg, Some([255, 0, 0]));
    }

    #[test]
    fn indexed_output_uses_palette_codes() {
        for (palette, code) in [(Palette::Ansi, "\x1b[91m"), (Palette::Xterm, "\x1b[38;5;196m")] {
            let mut grid = CellGrid::new(2, 1);
            grid.cells[0].fg = Some([255, 0, 0]);
            grid.cells[1].fg = Some([254, 1, 1]);
            grid.palette = palette;
            grid.quantize(false);
            assert_eq!(grid.cells[0], grid.cells[1]);
            let mut out = String::new();
            super::super::braille::write_snapshot(&grid, &mut out);
            assert_eq!(out.matches(code).count(), 1);
        }
    }
    #[test]
    fn palette_roundtrips() {
        for i in 16..=255u8 {
            let rgb = if i >= 232 {
                [8 + (i - 232) * 10; 3]
            } else {
                let k = i - 16;
                [k / 36, k / 6 % 6, k % 6].map(|j| [0, 95, 135, 175, 215, 255][j as usize])
            };
            assert_eq!(xterm(rgb), (i, rgb));
        }
    }
}
