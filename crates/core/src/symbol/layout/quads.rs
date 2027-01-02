//! Collision boxes, variable anchor offsets, glyph quads and nine-patch icon quads.

use super::super::anchors::{self, Anchor, P};
use super::super::glyphs::{BORDER, Glyph};
use super::super::shaping::{self, IMAGE_PADDING, ONE_EM, PositionedIcon, SHAPING_DEFAULT_OFFSET, Shaping, Tex};
use super::bucket::{CollisionBox, IconPatch, Quad, QuadArena, QuadSlice, to_i16};
use crate::render::EXTENT;
use std::mem::MaybeUninit;
use std::rc::Rc;

pub(super) const BASELINE_OFFSET: f64 = 7.0;

pub(super) fn polygon_label_points(geometry: &[Vec<P>]) -> impl Iterator<Item = P> {
    crate::render::classify_rings(geometry, 0)
        .into_iter()
        .map(|polygon| anchors::pole_of_inaccessibility(&polygon, 16.0))
}

pub(crate) fn is_outside(p: P) -> bool {
    p[0] < 0.0 || p[0] >= EXTENT || p[1] < 0.0 || p[1] >= EXTENT
}

pub(super) fn shaped_label_length(text: Option<&Shaping>, icon: Option<&PositionedIcon>) -> f64 {
    text.map_or(0.0, |t| t.right - t.left).max(icon.map_or(0.0, |i| i.right - i.left))
}

/// `evaluateVariableOffset`: radial offsets come as `[r, INFINITY]`.
pub fn evaluate_variable_offset(anchor: &str, offset: P) -> P {
    let (mut x, mut y) = (0.0, 0.0);
    if offset[1] != f64::INFINITY {
        let (ox, oy) = (offset[0].abs(), offset[1].abs());
        match anchor {
            "top-right" | "top-left" | "top" => y = oy - BASELINE_OFFSET,
            "bottom-right" | "bottom-left" | "bottom" => y = -oy + BASELINE_OFFSET,
            _ => {}
        }
        match anchor {
            "top-right" | "bottom-right" | "right" => x = -ox,
            "top-left" | "bottom-left" | "left" => x = ox,
            _ => {}
        }
    } else {
        let r = offset[0].max(0.0);
        let hyp = r / std::f64::consts::SQRT_2;
        match anchor {
            "top-right" | "top-left" => y = hyp - BASELINE_OFFSET,
            "bottom-right" | "bottom-left" => y = -hyp + BASELINE_OFFSET,
            "bottom" => y = -r + BASELINE_OFFSET,
            "top" => y = r - BASELINE_OFFSET,
            _ => {}
        }
        match anchor {
            "top-right" | "bottom-right" => x = -hyp,
            "top-left" | "bottom-left" => x = hyp,
            "left" => x = r,
            "right" => x = -r,
            _ => {}
        }
    }
    [x, y]
}

pub(super) enum CollisionShape<'a> {
    Text(&'a Shaping),
    TextBounds([f64; 4]),
    Icon(&'a PositionedIcon),
}

/// `CollisionFeature`: one Int16 box, or (along lines) just the circle diameter.
pub(super) fn collision_box(
    anchor: &Anchor,
    shape: CollisionShape,
    scale: f64,
    padding: [f64; 4],
    align_line: bool,
    rotate: f64,
    circle: &mut Option<f64>,
) -> Option<CollisionBox> {
    let (mut b, collision_padding) = match shape {
        CollisionShape::Text(s) => ([s.left, s.top, s.right, s.bottom], None),
        CollisionShape::TextBounds(bounds) => (bounds, None),
        CollisionShape::Icon(i) => {
            let b = if i.image.content.is_some()
                && (i.image.text_fit_width.is_some() || i.image.text_fit_height.is_some())
            {
                shaping::apply_text_fit(i)
            } else {
                [i.left, i.top, i.right, i.bottom]
            };
            (b, i.collision_padding)
        }
    };
    if align_line {
        let (mut top, mut bottom) = (b[1], b[3]);
        if let Some(cp) = collision_padding {
            top -= cp[1];
            bottom += cp[3];
        }
        let height = bottom - top;
        if height > 0.0 {
            let d = height.max(10.0);
            *circle = Some(circle.map_or(d, |c| c.max(d)));
        }
        return None;
    }
    b = [b[0] * scale - padding[3], b[1] * scale - padding[0], b[2] * scale + padding[1], b[3] * scale + padding[2]];
    if let Some(cp) = collision_padding {
        b[0] -= cp[0] * scale;
        b[1] -= cp[1] * scale;
        b[2] += cp[2] * scale;
        b[3] += cp[3] * scale;
    }
    if rotate != 0.0 {
        let r = rotate.to_radians();
        let (s, c) = r.sin_cos();
        let pts = [[b[0], b[1]], [b[2], b[1]], [b[0], b[3]], [b[2], b[3]]]
            .map(|p| [p[0] * c - p[1] * s, p[0] * s + p[1] * c]);
        b = [
            pts.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min),
            pts.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min),
            pts.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max),
            pts.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max),
        ];
    }
    Some(CollisionBox {
        anchor: [to_i16(anchor.x), to_i16(anchor.y)],
        x1: to_i16(b[0]),
        y1: to_i16(b[1]),
        x2: to_i16(b[2]),
        y2: to_i16(b[3]),
    })
}

#[inline(always)]
fn rotate_quad_sincos(corners: &mut [P; 4], s: f64, c: f64) {
    // `_matMult([cos, -sin, sin, cos])`
    for p in corners.iter_mut() {
        *p = [c * p[0] - s * p[1], s * p[0] + c * p[1]];
    }
}

fn rotate_quad(corners: &mut [P; 4], radians: f64) {
    if radians == 0.0 {
        return;
    }
    let (s, c) = radians.sin_cos();
    rotate_quad_sincos(corners, s, c);
}

/// Direct `glyph_quads` for a single horizontal LTR point line from a caller-owned scratch
/// buffer and [`shaping::DirectMetrics`], bit-identical to `single_line` + `glyph_quads`.
#[expect(clippy::too_many_arguments)]
pub(super) fn direct_point_glyph_quads(
    arena: &mut QuadArena,
    buf: &[MaybeUninit<&Rc<Glyph>>],
    metrics: &shaping::DirectMetrics,
    shift_y: f64,
    spacing: f64,
    text_offset: P,
    rotated: bool,
    sin: f64,
    cos: f64,
) -> QuadSlice {
    let rect_buffer = BORDER as f64 + 1.0;
    let built_in_y = (SHAPING_DEFAULT_OFFSET + shift_y) + text_offset[1];
    arena.push_from(metrics.len, |quads, _| {
        let mut x_raw = 0.0;
        if !rotated {
            quads.extend(buf[..metrics.len].iter().map(|slot| {
                // SAFETY: `buf[..metrics.len]` were initialized by `single_line_direct`.
                let g = unsafe { slot.assume_init() };
                let inv_ratio = if g.double { 0.5 } else { 1.0 };
                let gx = (x_raw - metrics.indent) + metrics.shift_x;
                let half_advance = g.metrics.advance * 0.5;
                let built_in_x = gx + half_advance + text_offset[0];
                let rw = (g.bw + 2) as f64;
                let rh = (g.bh + 2) as f64;
                let x1 = (g.metrics.left - rect_buffer) - half_advance + built_in_x;
                let y1 = (-g.metrics.top - rect_buffer) + built_in_y;
                let x2 = x1 + rw * inv_ratio;
                let y2 = y1 + rh * inv_ratio;
                x_raw += g.metrics.advance + spacing;
                Quad::pack_axis_aligned(x1, y1, x2, y2, Tex::Glyph(Rc::clone(g)), [0.0, 0.0], 0)
            }));
        } else {
            quads.extend(buf[..metrics.len].iter().map(|slot| {
                // SAFETY: `buf[..metrics.len]` were initialized by `single_line_direct`.
                let g = unsafe { slot.assume_init() };
                let inv_ratio = if g.double { 0.5 } else { 1.0 };
                let gx = (x_raw - metrics.indent) + metrics.shift_x;
                let half_advance = g.metrics.advance * 0.5;
                let built_in_x = gx + half_advance + text_offset[0];
                let rw = (g.bw + 2) as f64;
                let rh = (g.bh + 2) as f64;
                let x1 = (g.metrics.left - rect_buffer) - half_advance + built_in_x;
                let y1 = (-g.metrics.top - rect_buffer) + built_in_y;
                let x2 = x1 + rw * inv_ratio;
                let y2 = y1 + rh * inv_ratio;
                x_raw += g.metrics.advance + spacing;
                let mut corners = [[x1, y1], [x2, y1], [x1, y2], [x2, y2]];
                rotate_quad_sincos(&mut corners, sin, cos);
                Quad::pack(corners, Tex::Glyph(Rc::clone(g)), [0.0, 0.0], 0)
            }));
        }
    })
}

/// `getGlyphQuads`: vertical glyphs are pre-rotated -90° (the label is turned at render).
pub(super) fn glyph_quads(
    arena: &mut QuadArena,
    shaping: &Shaping,
    text_offset: P,
    along_line: bool,
    text_rotate_deg: f64,
    allow_vertical_placement: bool,
) -> QuadSlice {
    let rotate = text_rotate_deg * std::f64::consts::PI / 180.0;
    let rotated = rotate != 0.0;
    let (sin, cos) = if rotated { rotate.sin_cos() } else { (0.0, 1.0) };
    let count: usize = shaping.lines.iter().map(|l| l.glyphs.len()).sum();
    arena.push_from(count, |quads, _| {
        for line in &shaping.lines {
            for g in &line.glyphs {
                let (mut rect_buffer, mut pixel_ratio) = (BORDER as f64 + 1.0, 1.0);
                let is_image = matches!(g.tex, Tex::Image(_));
                if matches!(&g.tex, Tex::Glyph(glyph) if glyph.double) {
                    pixel_ratio = 2.;
                }
                if let Tex::Image(img) = &g.tex {
                    pixel_ratio = img.pixel_ratio;
                    rect_buffer = IMAGE_PADDING / pixel_ratio;
                }
                let rotate_vertical = (along_line || allow_vertical_placement) && g.vertical;
                let half_advance = g.metrics.advance * g.scale / 2.0;
                let mut line_offset = 0.0;
                if allow_vertical_placement && shaping.verticalizable {
                    let scaled_glyph_offset = (g.scale - 1.0) * ONE_EM;
                    let image_offset = (ONE_EM - g.metrics.width * g.scale) / 2.0;
                    line_offset = line.line_offset / 2.0 - if is_image { -image_offset } else { scaled_glyph_offset };
                }
                let glyph_offset = if along_line { [g.x + half_advance, g.y] } else { [0.0, 0.0] };
                let mut built_in = if along_line {
                    [0.0, 0.0]
                } else {
                    [g.x + half_advance + text_offset[0], g.y + text_offset[1] - line_offset]
                };
                let mut verticalized_offset = [0.0, 0.0];
                if rotate_vertical {
                    verticalized_offset = built_in;
                    built_in = [0.0, 0.0];
                }
                let (rw, rh) = g.tex.rect_size();
                let x1 = (g.metrics.left - rect_buffer) * g.scale - half_advance + built_in[0];
                let y1 = (-g.metrics.top - rect_buffer) * g.scale + built_in[1];
                let x2 = x1 + rw * g.scale / pixel_ratio;
                let y2 = y1 + rh * g.scale / pixel_ratio;
                if !rotate_vertical && !rotated {
                    quads.push(Quad::pack_axis_aligned(x1, y1, x2, y2, g.tex.clone(), glyph_offset, g.section));
                    continue;
                }
                let mut corners = [[x1, y1], [x2, y1], [x1, y2], [x2, y2]];
                if rotate_vertical {
                    let center = [-half_advance, half_advance - SHAPING_DEFAULT_OFFSET];
                    let (s, c) = (-std::f64::consts::FRAC_PI_2).sin_cos();
                    let x_half = ONE_EM / 2.0 - half_advance;
                    let y_image = if is_image { x_half } else { 0.0 };
                    let correction = [5.0 - SHAPING_DEFAULT_OFFSET - x_half, -y_image];
                    for p in corners.iter_mut() {
                        // `_rotateAround(-PI/2, center)`, then the offsets.
                        let (dx, dy) = (p[0] - center[0], p[1] - center[1]);
                        *p = [
                            center[0] + c * dx - s * dy + correction[0] + verticalized_offset[0],
                            center[1] + s * dx + c * dy + correction[1] + verticalized_offset[1],
                        ];
                    }
                }
                if rotated {
                    rotate_quad_sincos(&mut corners, sin, cos);
                }
                quads.push(Quad::pack(corners, g.tex.clone(), glyph_offset, g.section));
            }
        }
    })
}

/// `getIconQuads`, including nine-patch stretching for `icon-text-fit`.
/// `getIconQuads`. The parts of a stretchable image that are not stretched (the pixel offsets)
/// grow with `icon_size` (the size at the zoom the tile is laid out for), border included, like
/// the rest of the icon.
pub(super) fn icon_quads(
    arena: &mut QuadArena,
    icon: &PositionedIcon,
    rotate_deg: f64,
    has_icon_text_fit: bool,
    icon_size: f64,
) -> QuadSlice {
    let image = &icon.image;
    let pixel_scale = icon_size / image.pixel_ratio;
    let (image_w, image_h) = (image.w as f64, image.h as f64);
    let mut b = [icon.left, icon.top, icon.right, icon.bottom];
    let full_x = [[0.0, image_w]];
    let full_y = [[0.0, image_h]];
    let stretch_x = image.stretch_x.as_deref().unwrap_or(&full_x);
    let stretch_y = image.stretch_y.as_deref().unwrap_or(&full_y);
    let sum = |r: &[[f64; 2]]| r.iter().map(|r| r[1] - r[0]).sum::<f64>();
    let (stretch_w, stretch_h) = (sum(stretch_x), sum(stretch_y));
    let (fixed_w, fixed_h) = (image_w - stretch_w, image_h - stretch_h);
    let (mut so_x, mut sc_w, mut so_y, mut sc_h) = (0.0, stretch_w, 0.0, stretch_h);
    let (mut fo_x, mut fc_w, mut fo_y, mut fc_h) = (0.0, fixed_w, 0.0, fixed_h);
    if let (Some(c), true) = (image.content, has_icon_text_fit) {
        let (cw, ch) = (c[2] - c[0], c[3] - c[1]);
        if image.text_fit_width.is_some() || image.text_fit_height.is_some() {
            b = shaping::apply_text_fit(icon);
        }
        let within = |r: &[[f64; 2]], min: f64, max: f64| {
            r.iter().map(|r| min.max(max.min(r[1])) - min.max(max.min(r[0]))).sum::<f64>()
        };
        so_x = within(stretch_x, 0.0, c[0]);
        so_y = within(stretch_y, 0.0, c[1]);
        sc_w = within(stretch_x, c[0], c[2]);
        sc_h = within(stretch_y, c[1], c[3]);
        fo_x = c[0] - so_x;
        fo_y = c[1] - so_y;
        fc_w = cw - sc_w;
        fc_h = ch - sc_h;
    }
    let (icon_left, icon_top, icon_w, icon_h) = (b[0], b[1], b[2] - b[0], b[3] - b[1]);
    #[derive(Clone, Copy)]
    struct Cut {
        fixed: f64,
        stretch: f64,
    }
    let em =
        |stretch_offset: f64, stretch_size: f64, size: f64, offset: f64| stretch_offset / stretch_size * size + offset;
    let px = |fixed_offset: f64, fixed_size: f64, stretch_offset: f64, stretch_size: f64| {
        fixed_offset - fixed_size * stretch_offset / stretch_size
    };
    let make = |l: Cut, t: Cut, r: Cut, bo: Cut| {
        let left_em = em(l.stretch - so_x, sc_w, icon_w, icon_left);
        let left_px = px(l.fixed - fo_x, fc_w, l.stretch, stretch_w);
        let top_em = em(t.stretch - so_y, sc_h, icon_h, icon_top);
        let top_px = px(t.fixed - fo_y, fc_h, t.stretch, stretch_h);
        let right_em = em(r.stretch - so_x, sc_w, icon_w, icon_left);
        let right_px = px(r.fixed - fo_x, fc_w, r.stretch, stretch_w);
        let bottom_em = em(bo.stretch - so_y, sc_h, icon_h, icon_top);
        let bottom_px = px(bo.fixed - fo_y, fc_h, bo.stretch, stretch_h);
        let mut corners = [[left_em, top_em], [right_em, top_em], [left_em, bottom_em], [right_em, bottom_em]];
        rotate_quad(&mut corners, rotate_deg * std::f64::consts::PI / 180.0);
        let (x1, x2) = (l.stretch + l.fixed, r.stretch + r.fixed);
        let (y1, y2) = (t.stretch + t.fixed, bo.stretch + bo.fixed);
        let patch = IconPatch::pack(
            [IMAGE_PADDING + x1, IMAGE_PADDING + y1, x2 - x1, y2 - y1],
            [left_px * pixel_scale, top_px * pixel_scale],
            [right_px * pixel_scale, bottom_px * pixel_scale],
            [fc_w * pixel_scale / icon_w, fc_h * pixel_scale / icon_h],
        );
        (Quad::pack(corners, Tex::Image(image.clone()), [0.; 2], 0), patch)
    };
    if !has_icon_text_fit || (image.stretch_x.is_none() && image.stretch_y.is_none()) {
        let c = |stretch: f64| Cut { fixed: 0.0, stretch };
        return arena.push_from(1, |quads, patches| {
            let (quad, patch) = make(c(-1.0), c(-1.0), c(image_w + 1.0), c(image_h + 1.0));
            if patch != IconPatch::full(&quad.tex) {
                patches.push(patch);
            }
            quads.push(quad);
        });
    }
    let cuts = |zones: &[[f64; 2]], fixed: f64, stretch: f64| {
        let mut out = vec![Cut { fixed: -IMAGE_PADDING, stretch: 0.0 }];
        for z in zones {
            let last = *out.last().unwrap();
            out.push(Cut { fixed: z[0] - last.stretch, stretch: last.stretch });
            out.push(Cut { fixed: z[0] - last.stretch, stretch: last.stretch + (z[1] - z[0]) });
        }
        out.push(Cut { fixed: fixed + IMAGE_PADDING, stretch });
        out
    };
    let (xc, yc) = (cuts(stretch_x, fixed_w, stretch_w), cuts(stretch_y, fixed_h, stretch_h));
    let count = (xc.len() - 1) * (yc.len() - 1);
    arena.push_from(count, |quads, patches| {
        for xi in 0..xc.len() - 1 {
            for yi in 0..yc.len() - 1 {
                let (quad, patch) = make(xc[xi], yc[yi], xc[xi + 1], yc[yi + 1]);
                quads.push(quad);
                patches.push(patch);
            }
        }
    })
}
