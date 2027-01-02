//! GL JS collision debug overlays (`drawCollisionDebug`): text boxes, line label circles, and icon boxes.

use super::super::placement::CollisionDebug;
use crate::render::Ctx;
use crate::render::raster::{Rgba, Target};

/// GL JS's collision debug overlay (`drawCollisionDebug`) for one symbol layer: text boxes, then
/// line label circles, then icon boxes. Boxes are 1 px `gl.LINES`; circles are smoothstep rings.
pub fn draw_collision_debug(target: &mut Target, ctx: &Ctx, debug: &[Vec<Option<CollisionDebug>>]) {
    let t = ctx.transform;
    let scale = [target.w as f64 / t.width, target.h as f64 / t.height];
    let all = || debug.iter().flatten().flatten();
    // `collision_box.fragment.glsl`: red, or half-transparent blue when placed, at half alpha.
    let box_color = |placed: bool, unused: bool| -> Rgba {
        let c = if placed { [0.0, 0.0, 0.5, 0.25] } else { [0.5, 0.0, 0.0, 0.5] };
        if unused { c.map(|v| v * 0.1) } else { c }
    };
    for d in all() {
        if let Some((b, unused)) = d.text {
            debug_box(target, b, scale, box_color(d.text_placed, unused));
        }
    }
    for d in all() {
        for c in &d.circles {
            debug_circle(target, *c, scale, d.collided);
        }
    }
    for d in all() {
        if let Some((b, unused)) = d.icon {
            debug_box(target, b, scale, box_color(d.icon_placed, unused));
        }
    }
}

/// The outline of `b` as four `gl.LINES` with the diamond-exit rule: vertices sit at `b + 0.5`
/// CSS px, and every pixel of the closed loop is drawn once.
fn debug_box(target: &mut Target, b: [f64; 4], scale: [f64; 2], c: Rgba) {
    if !b.iter().all(|v| v.is_finite()) {
        return;
    }
    // A vertex on a pixel border belongs to the pixel before it (the diamond's left/bottom corner).
    // `a_box_real` is an Int16 attribute: the box is truncated to whole CSS px.
    let px = |v: f64, s: f64| (((v.trunc() + 0.5) * s).ceil() as i64).saturating_sub(1);
    let (x0, y0, x1, y1) = (px(b[0], scale[0]), px(b[1], scale[1]), px(b[2], scale[0]), px(b[3], scale[1]));
    let (w, h) = (target.w as i64, target.h as i64);
    if x0 > x1 || y0 > y1 || x1 < 0 || y1 < 0 || x0 >= w || y0 >= h || (x0 == x1 && y0 == y1) {
        return;
    }
    let rows = target.clip[1] as i64..target.clip[3] as i64;
    let mut plot = |x: i64, y: i64| {
        if rows.contains(&y) {
            target.blend((y * w + x) as usize, c);
        }
    };
    if x0 == x1 {
        for y in y0.max(0)..=y1.min(h - 1) {
            plot(x0, y);
        }
        return;
    }
    if y0 == y1 {
        for x in x0.max(0)..=x1.min(w - 1) {
            plot(x, y0);
        }
        return;
    }
    if (0..h).contains(&y0) {
        for x in x0.max(0)..x1.min(w) {
            plot(x, y0);
        }
    }
    if (0..w).contains(&x1) {
        for y in y0.max(0)..y1.min(h) {
            plot(x1, y);
        }
    }
    if (0..h).contains(&y1) {
        for x in x0.saturating_add(1).max(0)..=x1.min(w - 1) {
            plot(x, y1);
        }
    }
    if (0..w).contains(&x0) {
        for y in y0.saturating_add(1).max(0)..=y1.min(h - 1) {
            plot(x0, y);
        }
    }
}

/// `collision_circle.*.glsl`: a ring of 0.9 CSS px smoothstep falloff on a quad 1.2 radii wide.
fn debug_circle(target: &mut Target, c: [f64; 3], scale: [f64; 2], collided: bool) {
    let [cx, cy, r] = c;
    if !(r > 0.0) || !cx.is_finite() || !cy.is_finite() {
        return;
    }
    let ext = r * 1.2;
    let w = target.w as i64;
    let xs = (((cx - ext) * scale[0]).floor() as i64).max(0)..(((cx + ext) * scale[0]).ceil() as i64).min(w);
    let ys = (((cy - ext) * scale[1]).floor() as i64).max(target.clip[1] as i64)
        ..(((cy + ext) * scale[1]).ceil() as i64).min(target.clip[3] as i64);
    let base: [f32; 4] = if collided { [1.0, 0.0, 0.0, 1.0] } else { [0.0, 0.0, 1.0, 0.5] };
    for y in ys {
        let dy = (y as f64 + 0.5) / scale[1] - cy;
        if dy.abs() >= ext {
            continue;
        }
        for x in xs.clone() {
            let dx = (x as f64 + 0.5) / scale[0] - cx;
            if dx.abs() >= ext {
                continue;
            }
            let edge = ((dx * dx + dy * dy).sqrt() - r).abs() as f32;
            let s = ((0.9 - edge) / 0.9).clamp(0.0, 1.0);
            let opacity = s * s * (3.0 - 2.0 * s);
            if opacity <= 0.0 {
                continue;
            }
            target.blend((y * w + x) as usize, base.map(|v| v * 0.5 * opacity));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::raster;

    #[test]
    fn collision_debug_box_truncates_and_draws_each_outline_pixel_once() {
        let mut t = Target::new(8, 8);
        // Int16 truncation: 1.9 -> 1 and 5.99 -> 5, so the loop spans pixels 1..=5 and 2..=4.
        debug_box(&mut t, [1.9, 2.2, 5.99, 4.7], [1.0, 1.0], [0.0, 0.0, 0.5, 0.25]);
        let once = raster::blend_pixel([0; 4], [0.0, 0.0, 0.5, 0.25]);
        for y in 0..8 {
            for x in 0..8 {
                let edge = (1..=5).contains(&x) && (2..=4).contains(&y) && (x == 1 || x == 5 || y == 2 || y == 4);
                assert_eq!(t.px[y * 8 + x], if edge { once } else { [0; 4] }, "({x}, {y})");
            }
        }
    }

    #[test]
    fn collision_debug_box_clamps_huge_boxes_and_avoids_degenerate_double_blend() {
        let c = [0.0, 0.0, 0.5, 0.25];
        let once = raster::blend_pixel([0; 4], c);

        // Huge finite coordinates must clamp to viewport bounds without overflowing or spinning.
        let mut t = Target::new(8, 8);
        debug_box(&mut t, [-1e30, -1e30, 1e30, 1e30], [1.0, 1.0], c);
        assert!(t.px.iter().all(|&p| p == [0; 4]));

        debug_box(&mut t, [-1e30, 2.0, 1e30, 5.0], [1.0, 1.0], c);
        for y in 0..8 {
            for x in 0..8 {
                assert_eq!(t.px[y * 8 + x], if y == 2 || y == 5 { once } else { [0; 4] }, "({x}, {y})");
            }
        }

        // Degenerate 1-px vertical and horizontal boxes must draw each pixel once.
        let mut v = Target::new(8, 8);
        debug_box(&mut v, [3.0, 1.0, 3.0, 6.0], [1.0, 1.0], c);
        for y in 0..8 {
            for x in 0..8 {
                assert_eq!(v.px[y * 8 + x], if x == 3 && (1..=6).contains(&y) { once } else { [0; 4] }, "v({x}, {y})");
            }
        }

        let mut h = Target::new(8, 8);
        debug_box(&mut h, [1.0, 4.0, 6.0, 4.0], [1.0, 1.0], c);
        for y in 0..8 {
            for x in 0..8 {
                assert_eq!(h.px[y * 8 + x], if y == 4 && (1..=6).contains(&x) { once } else { [0; 4] }, "h({x}, {y})");
            }
        }
    }

    #[test]
    fn collision_debug_circle_is_a_ring() {
        let mut t = Target::new(32, 32);
        debug_circle(&mut t, [16.0, 16.0, 10.0], [1.0, 1.0], true);
        let at = |x: usize, y: usize| t.px[y * 32 + x];
        assert_eq!(at(16, 16), [0; 4]);
        assert!(at(26, 16)[0] > 0 && at(26, 16)[2] == 0);
        assert_eq!(at(31, 16), [0; 4]);
    }
}
