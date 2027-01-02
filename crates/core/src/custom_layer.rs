//! Trial of layer types that a host supplies (feature `custom-layers`, not a public API).
//!
//! The style's root declares them as [`PROPERTY`]: for each namespaced type, its paint properties with a name, a type
//! (`number` or `color`) and a default. Core evaluates these for the points of each tile and asks for the geometry by
//! a URL in `needs()`. The host reads the input with [`Renderer::custom_layer_input`], builds the geometry in any
//! language and hands it to `provide`. No code of the host runs while drawing.
//!
//! Instead of geometry, an application that links the renderer can register a [`CustomPainter`], which writes the pixels
//! of the CPU target itself. It gets the same values and the host is then not asked for geometry.
//!
//! The URL has a digest of the input, so that geometry is never reused after an edit, a new style or a new state.
//!
//! All numbers are little-endian and 4 bytes wide.
//! Input: version, points, properties, tile zoom (u32), then x and y of each point (f32, 0..8192), then one column
//! per property in the declared order (f32, or straight RGBA8).
//! Output: version, shapes (u32), then for each shape its anchor (2 f32, tile units), four corners of a convex polygon
//! as offsets from the anchor (8 f32, CSS pixels, y down), straight RGBA8 and flags (u32). Repeat a corner for a
//! triangle. With flag 1 the offsets turn with the map, so that up is north. Otherwise up is the top of the screen.

use crate::hash::{FxHasher, HashMap};
use crate::render::raster::{Rgba, Target};
use crate::render::{Ctx, TileFeatures};
use crate::{Data, Error, FrameTiles, J, Renderer, expression as ex, style};
mod painter;

pub use painter::{Canvas, CustomPainter, CustomPoints, CustomValues};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::hash::Hasher;
use std::sync::Arc;

/// Property of the style's root with the layer types of the host. It is not part of the style specification.
pub(crate) const PROPERTY: &str = "ml2drender:custom-layers";
const SCHEME: &str = "ml2drender-layer:";
const VERSION: u32 = 1;
const SHAPE_BYTES: usize = 48;
const TURNS_WITH_MAP: u32 = 1;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Number,
    Color,
}

struct Column {
    kind: Kind,
    value: ex::Expression,
}

pub(crate) struct CustomLayer {
    ty: String,
    columns: Vec<Column>,
}

pub(crate) type CustomLayers = Arc<HashMap<String, CustomLayer>>;

impl CustomLayer {
    pub(crate) fn include_properties(&self, keys: &mut ex::analysis::PropertyKeys) {
        use ex::analysis::PropertyKeys as Keys;
        for column in &self.columns {
            match (&mut *keys, column.value.property_keys()) {
                (Keys::Known(known), Keys::Known(more)) => known.extend(more),
                _ => *keys = Keys::All,
            }
        }
    }
}

/// Take the declared types out of the style. Their layers become circles for the style VM, which gives them the source,
/// filter, zoom range and visibility of any other layer of points.
pub(crate) fn take(style: &mut J) -> Result<HashMap<String, CustomLayer>, Error> {
    let mut found = HashMap::default();
    let Some(types) = style.as_object_mut().and_then(|root| root.shift_remove(PROPERTY)) else { return Ok(found) };
    let J::Object(types) = types else { return Err(Error::Style(format!("{PROPERTY} must be an object"))) };
    for layer in style["layers"].as_array_mut().into_iter().flatten() {
        let Some((ty, declared)) = layer["type"].as_str().and_then(|ty| types.get_key_value(ty)) else { continue };
        let Some(id) = layer["id"].as_str().map(str::to_owned) else { continue };
        let invalid = |what: &str| Error::Style(format!("layer {id:?} ({ty}): {what}"));
        if !ty.contains(':') {
            return Err(invalid("the name of a custom type needs a namespace, such as com.example:barbs"));
        }
        let paint = match layer.as_object_mut().and_then(|l| l.shift_remove("paint")) {
            None | Some(J::Null) => Default::default(),
            Some(J::Object(paint)) => paint,
            Some(_) => return Err(invalid("paint must be an object")),
        };
        let declared =
            declared["paint"].as_array().ok_or_else(|| invalid("the type has no list of paint properties"))?;
        let mut columns = Vec::with_capacity(declared.len());
        for property in declared {
            let name = property["name"].as_str().ok_or_else(|| invalid("a declared property has no name"))?;
            let kind = match property["type"].as_str() {
                Some("number") => Kind::Number,
                Some("color") => Kind::Color,
                _ => return Err(invalid(&format!("{name}: the type must be number or color"))),
            };
            let default = &property["default"];
            if default.is_null() {
                return Err(invalid(&format!("{name}: a default is required")));
            }
            let spec = serde_json::json!({
                "type": property["type"], "default": default, "property-type": "data-driven",
                "expression": {"interpolated": true, "parameters": ["zoom", "feature", "feature-state"]},
            });
            let value = match paint.get(name).filter(|v| !v.is_null()).unwrap_or(default) {
                // A bare color is a string to the expression compiler.
                J::String(color) if kind == Kind::Color => serde_json::json!(["to-color", color]),
                value => value.clone(),
            };
            let value =
                ex::compile_property_expression(&value, &spec, None).map_err(|e| invalid(&format!("{name}: {e}")))?;
            columns.push(Column { kind, value });
        }
        if let Some(unknown) = paint.keys().find(|key| !declared.iter().any(|p| p["name"] == ***key)) {
            return Err(invalid(&format!("unknown paint property {unknown:?}")));
        }
        let ty = ty.clone();
        layer["type"] = "circle".into();
        found.insert(id, CustomLayer { ty, columns });
    }
    Ok(found)
}

/// What the host was asked for and what it answered, by URL.
#[derive(Default)]
pub(crate) struct CustomGeometry {
    inputs: RefCell<HashMap<String, Vec<u8>>>,
    /// `None`: the host has no implementation.
    shapes: HashMap<String, Option<Vec<Shape>>>,
    /// By layer type.
    pub(super) painters: HashMap<String, Arc<dyn CustomPainter>>,
}

/// Four corners in output pixels and a premultiplied RGBA8 color.
#[cfg(feature = "gpu-prototype")]
pub(crate) type QuadRow = [u32; 9];

struct Shape {
    anchor: [f64; 2],
    corners: [[f64; 2]; 4],
    /// Premultiplied.
    color: Rgba,
    turns: bool,
}

fn read_shapes(bytes: &[u8]) -> Result<Vec<Shape>, &'static str> {
    let word = |at: usize| bytes.get(at..at + 4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
    if word(0) != Some(VERSION) {
        return Err("it has an unknown version");
    }
    let (rows, rest) = bytes.get(8..).unwrap_or_default().as_chunks::<SHAPE_BYTES>();
    if word(4) != u32::try_from(rows.len()).ok() || !rest.is_empty() {
        return Err("its length does not match the number of shapes");
    }
    rows.iter()
        .map(|row| {
            let word = |i: usize| -> [u8; 4] { row[4 * i..4 * i + 4].try_into().unwrap() };
            let number = |i: usize| f64::from(f32::from_le_bytes(word(i)));
            if (0..10).any(|i| !number(i).is_finite()) {
                return Err("a coordinate is not finite");
            }
            let [r, g, b, a] = word(10).map(|v| f32::from(v) / 255.);
            Ok(Shape {
                anchor: [number(0), number(1)],
                corners: std::array::from_fn(|i| [number(2 + 2 * i), number(3 + 2 * i)]),
                color: [r * a, g * a, b * a, a],
                turns: u32::from_le_bytes(word(11)) & TURNS_WITH_MAP != 0,
            })
        })
        .collect()
}

/// The points that a tile owns and the values of the layer's properties for each, in tile units.
struct Values {
    points: Vec<[f32; 2]>,
    columns: Vec<CustomValues>,
}

/// `None` if the tile has nothing to draw.
fn values(custom: &CustomLayer, layer: &style::Layer, ctx: &Ctx, tf: &TileFeatures) -> Option<Values> {
    let mut points = Vec::new();
    let mut columns: Vec<_> = custom
        .columns
        .iter()
        .map(|c| match c.kind {
            Kind::Number => CustomValues::Numbers(Vec::new()),
            Kind::Color => CustomValues::Colors(Vec::new()),
        })
        .collect();
    for f in &ctx.bucket_features(layer, tf, None) {
        let before = points.len();
        points.extend(tf.points_in_tile(f.index).map(|p| p.map(|v| v as f32)));
        let count = points.len() - before;
        if count == 0 {
            continue;
        }
        let mut eval = ctx.eval_context(ctx.transform.zoom);
        eval.set_feature(Some(&f.feature));
        if let Some(state) = ctx.feature_state(layer, f) {
            eval.set_feature_state(state);
        }
        for (column, out) in custom.columns.iter().zip(&mut columns) {
            let value = column.value.evaluate(&eval);
            match out {
                CustomValues::Numbers(out) => {
                    let number = if let ex::Value::Number(v) = value { v as f32 } else { 0. };
                    out.extend(std::iter::repeat_n(number, count));
                }
                CustomValues::Colors(out) => {
                    let color = value.as_color().map_or([0; 4], |color| {
                        let [r, g, b, a] = color.premultiplied_rgba();
                        let byte = |v: f64| (v * 255.).round().clamp(0., 255.) as u8;
                        let straight = |v: f64| if a > 0. { byte(v / a) } else { 0 };
                        [straight(r), straight(g), straight(b), byte(a)]
                    });
                    out.extend(std::iter::repeat_n(color, count));
                }
            }
        }
    }
    (!points.is_empty()).then_some(Values { points, columns })
}

/// What a host outside this process reads.
fn input(custom: &CustomLayer, layer: &style::Layer, ctx: &Ctx, tf: &TileFeatures) -> Option<Vec<u8>> {
    let Values { points, columns } = values(custom, layer, ctx, tf)?;
    let header = [VERSION, points.len() as u32, columns.len() as u32, tf.tile.overscaled_z as u32];
    let mut out: Vec<u8> = header.into_iter().flat_map(u32::to_le_bytes).collect();
    out.reserve(4 * points.len() * (2 + columns.len()));
    out.extend(points.into_iter().flatten().flat_map(f32::to_le_bytes));
    for column in columns {
        match column {
            CustomValues::Numbers(v) => out.extend(v.into_iter().flat_map(f32::to_le_bytes)),
            CustomValues::Colors(v) => out.extend(v.into_iter().flatten()),
        }
    }
    Some(out)
}

fn url(ty: &str, input: &[u8]) -> String {
    // Two seeds: a collision would show the geometry of other data.
    let digest = [0u64, 0x9e37_79b9_7f4a_7c15].map(|seed| {
        let mut hasher = FxHasher::default();
        hasher.write_u64(seed);
        hasher.write(input);
        hasher.finish()
    });
    format!("{SCHEME}{ty}?{:016x}{:016x}", digest[0], digest[1])
}

impl Renderer {
    /// Add the geometry that the loaded tiles still miss.
    pub(crate) fn custom_layer_needs(&self, out: &mut BTreeSet<String>) {
        let mut inputs = self.custom_geometry.inputs.borrow_mut();
        inputs.clear();
        if self.style.custom_layers.is_empty() {
            return;
        }
        let ctx = self.ctx();
        let eval = self.eval_context(self.transform.zoom);
        let mut frame = FrameTiles::default();
        let mask = crate::render::raster::Mask::empty();
        for layer in &self.style.layers {
            let Some(custom) = self.style.custom_layers.get(layer.id()).filter(|_| !layer.is_hidden(&eval)) else {
                continue;
            };
            if self.has_painter(custom) {
                continue;
            }
            let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else { continue };
            if matches!(src.data, Data::Pending(..)) {
                continue;
            }
            for (tile, layers, _) in &frame.get(self, name, src).layers {
                let Some(l) = self.source_layer(src, layer, layers.as_ref()) else { continue };
                let tf = TileFeatures { tile: *tile, mask: &mask, layer: l, buckets: None };
                let Some(input) = input(custom, layer, &ctx, &tf) else { continue };
                let url = url(&custom.ty, &input);
                if !self.custom_geometry.shapes.contains_key(&url) {
                    out.insert(url.clone());
                    inputs.insert(url, input);
                }
            }
        }
    }

    pub(crate) fn has_painter(&self, custom: &CustomLayer) -> bool {
        self.custom_geometry.painters.contains_key(&custom.ty)
    }

    /// The input of a custom layer that the last `needs()` asked for by `url`.
    #[doc(hidden)]
    pub fn custom_layer_input(&self, url: &str) -> Option<Vec<u8>> {
        self.custom_geometry.inputs.borrow().get(url).cloned()
    }

    /// Whether `url` belongs to a custom layer.
    pub(crate) fn provide_custom_layer(&mut self, url: &str, bytes: Option<&[u8]>) -> bool {
        if !url.starts_with(SCHEME) {
            return false;
        }
        self.custom_geometry.inputs.get_mut().remove(url);
        let shapes = bytes.and_then(|bytes| {
            read_shapes(bytes).map_err(|why| self.failures.add(url, "custom-layer", why, bytes)).ok()
        });
        if bytes.is_none() {
            self.failures.add(url, "custom-layer", "the host has no implementation", &[]);
        }
        self.custom_geometry.shapes.insert(url.to_owned(), shapes);
        self.invalidate_frame();
        true
    }

    pub(crate) fn draw_custom_layer(
        &self,
        target: &mut Target,
        custom: &CustomLayer,
        layer: &style::Layer,
        ctx: &Ctx,
        tiles: &[TileFeatures],
    ) {
        if let Some(painter) = self.custom_geometry.painters.get(&custom.ty) {
            return painter::draw(&**painter, target, custom, layer, ctx, tiles);
        }
        self.place_shapes(custom, layer, ctx, tiles, |corners, color| draw_convex(target, corners, color));
    }

    /// The shapes that can show in `clip`, for the GPU.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn custom_layer_quads(
        &self,
        custom: &CustomLayer,
        layer: &style::Layer,
        ctx: &Ctx,
        tiles: &[TileFeatures],
        clip: [usize; 4],
    ) -> Vec<QuadRow> {
        let mut rows = Vec::new();
        self.place_shapes(custom, layer, ctx, tiles, |q, color| {
            let shows = (0..2).all(|k| {
                // One pixel more, for the soft edge.
                q.iter().any(|p| p[k] > clip[k] as f64 - 1.) && q.iter().any(|p| p[k] < clip[k + 2] as f64 + 1.)
            });
            if shows && color[3] > 0. {
                let [a, b, c, d] = q.map(|p| p.map(|v| (v as f32).to_bits()));
                let color = u32::from_le_bytes(color.map(|v| (v * 255. + 0.5) as u8));
                rows.push([a[0], a[1], b[0], b[1], c[0], c[1], d[0], d[1], color]);
            }
        });
        rows
    }

    /// Calls `draw` with the corners in output pixels and the premultiplied color of each shape.
    fn place_shapes(
        &self,
        custom: &CustomLayer,
        layer: &style::Layer,
        ctx: &Ctx,
        tiles: &[TileFeatures],
        mut draw: impl FnMut([[f64; 2]; 4], Rgba),
    ) {
        let t = ctx.transform;
        for tf in tiles {
            let Some(input) = input(custom, layer, ctx, tf) else { continue };
            let Some(Some(shapes)) = self.custom_geometry.shapes.get(&url(&custom.ty, &input)) else { continue };
            let to_world = ctx.tile_to_world(&tf.tile);
            // Shapes of one mark follow each other and share its place.
            let mut last: Option<([f64; 2], Option<([f64; 2], (f64, f64))>)> = None;
            for shape in shapes {
                let place = match last {
                    Some((anchor, place)) if anchor == shape.anchor => place,
                    _ => {
                        let w = to_world(shape.anchor);
                        on_screen(ctx, w).map(|_| t.local_frame(w))
                    }
                };
                last = Some((shape.anchor, place));
                let Some((at, (sin, cos))) = place else { continue };
                let (sin, cos) = if shape.turns { (sin, cos) } else { (0., 1.) };
                let corners = shape.corners.map(|[x, y]| {
                    let [x, y] = [x * t.pixel_ratio, y * t.pixel_ratio];
                    [at[0] + x * cos - y * sin, at[1] + x * sin + y * cos]
                });
                draw(corners, shape.color);
            }
        }
    }
}

/// The place of a point of the world in the picture, unless it is off the map or behind the ground.
fn on_screen(ctx: &Ctx, world: [f64; 2]) -> Option<[f64; 2]> {
    let t = ctx.transform;
    if t.warp().is_some_and(|w| w.perspective_marks() && w.hides(world.map(|v| v / t.world_size))) {
        return None;
    }
    t.on_map(world).filter(|s| s[0].is_finite() && s[1].is_finite())
}

/// Fill a convex polygon of four corners, some of which may coincide, with edges one pixel soft.
///
/// The coverage multiplies that of two strips, each between opposite edges. The distances to the edges are linear on the
/// screen, so that a fragment shader can compute the same from four varyings.
fn draw_convex(target: &mut Target, q: [[f64; 2]; 4], color: Rgba) {
    let area: f64 = (0..4).map(|i| q[i][0] * q[(i + 1) % 4][1] - q[(i + 1) % 4][0] * q[i][1]).sum();
    if !(area.is_finite() && area != 0.) || color[3] == 0. {
        return;
    }
    // Inside distance + 1/2 as a x + b y + c, or 1 for an edge without a length.
    let edges: [[f64; 3]; 4] = std::array::from_fn(|i| {
        let (p, n) = (q[i], q[(i + 1) % 4]);
        let d = [n[0] - p[0], n[1] - p[1]];
        let length = (d[0] * d[0] + d[1] * d[1]).sqrt();
        if length < 1e-9 {
            return [0., 0., 1.];
        }
        let s = area.signum() / length;
        let (a, b) = (-d[1] * s, d[0] * s);
        [a, b, 0.5 - a * p[0] - b * p[1]]
    });
    let [left, top, right, bottom] = target.clip;
    let low = |k: usize| q.iter().fold(f64::INFINITY, |m, p| m.min(p[k])) - 1.;
    let high = |k: usize| q.iter().fold(f64::NEG_INFINITY, |m, p| m.max(p[k])) + 1.;
    let clamp = |v: f64, a: usize, b: usize| v.clamp(a as f64, b as f64) as usize;
    // Pixels whose centers lie at most one pixel outside the corners, which cuts sharp angles.
    let range =
        |k: usize, a: usize, b: usize| (clamp((low(k) - 0.5).ceil(), a, b), clamp((high(k) + 0.5).floor(), a, b));
    let ((left, right), (y0, y1)) = (range(0, left, right), range(1, top, bottom));
    for y in y0..y1 {
        let cy = y as f64 + 0.5;
        // The part of the row where every edge lets something through.
        let (mut x0, mut x1) = (left as f64, right as f64);
        for [a, b, c] in edges {
            let at = -(b * cy + c) / a;
            if a > 1e-12 {
                x0 = x0.max(at - 0.5);
            } else if a < -1e-12 {
                x1 = x1.min(at - 0.5);
            }
        }
        for x in clamp(x0.floor(), left, right)..clamp(x1.ceil() + 1., left, right) {
            let i = y * target.w + x;
            if !target.visible(i) {
                continue;
            }
            let cx = x as f64 + 0.5;
            let d = edges.map(|[a, b, c]| (a * cx + b * cy + c).clamp(0., 1.));
            let coverage = (d[0] + d[2] - 1.).max(0.) * (d[1] + d[3] - 1.).max(0.);
            if coverage > 0. {
                target.blend(i, color.map(|v| v * coverage as f32));
            }
        }
    }
}

#[cfg(test)]
mod tests;
