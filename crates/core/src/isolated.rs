//! Ownership boundary for native bindings that hand a standalone core to another thread.
use crate::{
    Attribution, Error, FeatureIndex, Renderer, Resource, ResourceFailure, ScreenCamera, View, reproject::ProjectedView,
};

/// A standalone renderer whose renderer-owned state is private to this owner.
/// It may be constructed from JSON or from a shared `Send + Sync` [`CompiledStyle`](crate::CompiledStyle).
/// Access is exclusive, including for operations using interior mutability.
pub struct IsolatedRenderer(Renderer);

// SAFETY: Every renderer-owned Rc and RefCell (tile buckets, sprites, glyphs,
// placement, atmosphere rays, etc.) is created privately inside Renderer::build
// and never shared with any other renderer. The compiled style and its sources
// are Send + Sync (Arc + OnceLock). No operation below imports a non-Sync
// cache or exports any private Rc/RefCell reference. Detached query layers use
// Arc. Never expose the inner Renderer, even via a callback or Deref. Native
// builds have no thread-affine output reservation (the unit-test core simulates
// Wasm).
#[cfg(not(test))]
unsafe impl Send for IsolatedRenderer {}

// Explicitly limit the interface to binding operations with transferable
// inputs and results. New Renderer methods do not enter it automatically.
macro_rules! forward {
    ($($name:ident($($arg:ident: $ty:ty),*) $(-> $result:ty)?;)*) => {
        $(
            pub fn $name(&mut self, $($arg: $ty),*) $(-> $result)? {
                transferable(self.0.$name($(transferable($arg)),*))
            }
        )*
    };
}

macro_rules! forward_ref {
    ($($name:ident($($arg:ident: $ty:ty),*) $(-> $result:ty)?;)*) => {
        $(
            pub fn $name(&self, $($arg: $ty),*) $(-> $result)? {
                transferable(self.0.$name($(transferable($arg)),*))
            }
        )*
    };
}

fn transferable<T: Send>(value: T) -> T {
    value
}

impl IsolatedRenderer {
    pub fn new(style: &str) -> Result<Self, Error> {
        Renderer::new(style, View::tile(0, 0, 0, 256)).map(Self)
    }

    /// See [`Renderer::new_fixed`].
    pub fn new_fixed(style: &str) -> Result<Self, Error> {
        Renderer::new_fixed(style, View::tile(0, 0, 0, 256)).map(Self)
    }

    /// Start a standalone renderer from a compiled style that may be shared across threads.
    pub fn from_style(compiled: &crate::CompiledStyle) -> Self {
        Self(Renderer::from_style(compiled, View::tile(0, 0, 0, 256)))
    }

    forward! {
        set_view(view: View);
        set_pitch(pitch: f64) -> bool;
        set_projected_view(view: &ProjectedView) -> Result<(), Error>;
        set_export_source(source: Option<&str>) -> Result<(), Error>;
        set_global_state_json(json: Option<&str>) -> Result<(), Error>;
        set_feature_states_json(json: Option<&str>) -> Result<(), Error>;
        apply_batch_json(json: &[u8]) -> Result<u32, Error>;
        sync_feature_states_json(base: u32, json: &str) -> Result<u32, Error>;
        sync_images_json(base: u32, json: &str, data: &[u8]) -> Result<u32, Error>;
        set_style(style: &str) -> Result<(), Error>;
        apply_layer_edits_json(json: &str) -> Result<(), Error>;
        set_ticket(ticket: u64);
        end_ticket(ticket: u64);
        set_keep_buckets(keep: bool);
        set_line_breaking(mode: crate::LineBreaking);
        set_word_breaker(breaker: Option<crate::WordBreaker>);
        trim_tiles(keep_parent: bool);
        needs() -> Vec<Resource>;
        provide(url: &str, data: Option<&[u8]>);
        take_failures() -> Vec<ResourceFailure>;
        take_failures_json() -> Option<String>;
        render_retaining(oldest: u64) -> Result<Vec<u8>, Error>;
        export_tile(oldest: u64) -> Result<Vec<u8>, Error>;
        enable_feature_queries();
        take_feature_index() -> Option<Box<FeatureIndex>>;
    }

    forward_ref! {
        attributions() -> Vec<Attribution<'_>>;
        attributions_json() -> String;
        screen_camera() -> Option<ScreenCamera>;
    }
}
