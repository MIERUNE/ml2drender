//! Symbol layers: glyphs, shaping, layout, collision placement and drawing.

pub(crate) mod anchors;
mod arabic;
mod bidi;
mod crossfade;
pub mod draw;
pub mod fade;
pub mod glyph_cache;
mod glyph_files;
pub mod glyphs;
mod ideographs;
pub mod layout;
mod line_breaks;
mod nearby;
#[cfg(feature = "font-faces")]
pub(crate) mod opentype;
pub mod placement;
mod projection;
mod rtl_data;
mod shaping;
#[cfg(feature = "label-reports")]
pub mod trace;
mod unicode;
pub(crate) use unicode::is_supported_script;

/// On the ground, in the axes of a tile, the directions of a label that lies on it and follows the viewport: east and
/// south on the screen (`getTileSkewVectors`). With a roll they need not be at a right angle.
pub(crate) fn ground_axes(ctx: &crate::render::Ctx) -> [[f64; 2]; 2] {
    let (sin, cos) = (-ctx.transform.heading_rad()).sin_cos();
    if ctx.transform.roll_deg == 0. {
        return [[cos, sin], [-sin, cos]];
    }
    let (roll_sin, roll_cos) = ctx.transform.roll_deg.to_radians().sin_cos();
    let squeeze = ctx.pitch.to_radians().cos();
    let unit = |[x, y]: [f64; 2]| {
        let length = x.hypot(y);
        if length < 1e-9 { [0.; 2] } else { [x / length, y / length] }
    };
    [
        unit([cos * squeeze * roll_cos - sin * roll_sin, sin * squeeze * roll_cos + cos * roll_sin]),
        unit([-cos * squeeze * roll_sin - sin * roll_cos, cos * roll_cos - sin * squeeze * roll_sin]),
    ]
}
