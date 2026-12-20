//! Symbol layers: glyphs, shaping, layout, collision placement and drawing.

pub(crate) mod anchors;
mod arabic;
mod bidi;
mod crossfade;
pub mod draw;
pub mod fade;
pub mod glyphs;
pub mod layout;
pub mod placement;
mod projection;
mod rtl_data;
mod shaping;
mod unicode;
pub(crate) use unicode::is_supported_script;
