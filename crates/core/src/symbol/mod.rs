//! Symbol layers: glyphs, shaping, layout, collision placement and drawing.

pub(crate) mod anchors;
mod arabic;
mod bidi;
pub mod draw;
pub mod fade;
pub mod glyphs;
mod icon_fade;
pub mod layout;
pub mod placement;
mod projection;
mod rtl_data;
mod shaping;
mod unicode;
pub(crate) use unicode::is_supported_script;
