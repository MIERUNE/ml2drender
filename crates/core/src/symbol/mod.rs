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
