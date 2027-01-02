//! Why a label does or does not show: the filter, the glyphs or the symbols in its way.
//!
//! Gated behind the opt-in `label-reports` feature: placement then records the owner of each
//! collision box, which the default builds do not carry.
use crate::{
    Error, FrameTiles, RenderTile, Renderer, mvt,
    render::{self, num},
    symbol::{
        self,
        layout::{Builder, SymbolBucket},
        placement::{CollisionIndex, InstancePlacement, TileProjection},
        trace::{Owner, Reason},
    },
};
use std::rc::Rc;

/// What a style layer made of one feature whose label or name was asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct LabelReport {
    pub layer: String,
    pub source: String,
    pub source_layer: Option<String>,
    /// The tile the feature comes from: zoom, x and y.
    pub tile: [u32; 3],
    pub feature_id: Option<String>,
    /// The label as the layer writes it, which may differ from the feature's name.
    pub text: String,
    /// The anchor in CSS px from the top left of the image, once the label is laid out.
    pub anchor: Option<[f64; 2]>,
    pub outcome: LabelOutcome,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LabelOutcome {
    /// The text is in the image.
    Shown,
    /// Placed, but `text-opacity` is 0.
    Transparent,
    /// Every position tried collides with a symbol placed earlier.
    Blocked(Vec<Blocker>),
    /// The label is outside the image.
    Outside,
    /// The label would cross the edge of its tile.
    TileEdge,
    /// Behind the globe, or too close to its limb.
    BehindGlobe,
    /// No glyph of the text is available.
    MissingGlyphs,
    /// The feature has nowhere to carry the label, such as a line that is too short or too bent.
    NoRoom,
    /// `text-field` is empty for the feature.
    EmptyText,
    /// The layer's or the source's filter does not select the feature.
    Filtered,
    /// The layer is not visible, or not at this zoom.
    LayerHidden,
}

/// A symbol placed earlier that is in a label's way.
#[derive(Debug, Clone, PartialEq)]
pub struct Blocker {
    pub layer: String,
    /// Empty for a symbol with only an icon.
    pub text: String,
    /// The space it takes in CSS px from the top left of the image.
    pub bounds: Option<[f64; 4]>,
    /// The label's icon does not fit, which also hides its text.
    pub icon: bool,
}

pub(crate) struct LabelQuery {
    name: String,
    reports: Vec<LabelReport>,
}

fn fold(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

impl LabelQuery {
    /// The whole label or one of its lines, or a `name` property of the feature (`name:en`, `NAME`).
    fn matches(&self, label: &symbol::layout::LabelText) -> bool {
        fold(&label.text) == self.name
            || label.text.lines().any(|l| fold(l) == self.name)
            || label
                .feature
                .feature
                .properties
                .to_object()
                .iter()
                .any(|(k, v)| k.to_lowercase().starts_with("name") && v.as_str().is_some_and(|v| fold(v) == self.name))
    }
}

impl Renderer {
    /// Keep what [`Self::explain_label`] reads: the features' names in the decoded tiles and the
    /// text of the labels. Call before `needs`.
    pub fn enable_label_reports(&mut self) {
        if self.label_reports {
            return;
        }
        self.label_reports = true;
        self.enable_feature_queries();
        for src in self.sources.values_mut() {
            src.clear_symbol_buckets();
        }
    }

    /// Render the current view and report what each symbol layer did with the features labeled or
    /// named `name`, ignoring case. The result is empty if the view's tiles have no such feature.
    pub fn explain_label(&mut self, name: &str) -> Result<Vec<LabelReport>, Error> {
        self.invalidate_frame();
        *self.label_query.get_mut() = Some(LabelQuery { name: fold(name), reports: Vec::new() });
        let rendered = self.render();
        let query = self.label_query.get_mut().take();
        self.invalidate_frame();
        rendered?;
        Ok(query.map(|q| q.reports).unwrap_or_default())
    }

    pub(crate) fn report_labels<'a>(
        &'a self,
        ctx: &render::Ctx,
        frame: &mut FrameTiles<'a>,
        placed: &[(usize, Vec<Rc<SymbolBucket>>)],
        leaders: &[Option<usize>],
        placements: &[Vec<Vec<InstancePlacement>>],
    ) {
        let mut query = self.label_query.borrow_mut();
        let Some(query) = query.as_mut() else { return };
        let collision = self.collision.borrow();
        let Some(index) = collision.as_ref() else { return };
        let no_mask = render::raster::Mask::empty();
        let globe = ctx.transform.warp().is_some_and(|w| w.is_globe());
        let view = Placed { renderer: self, ctx, index, placed, placements };
        for &(li, group) in &self.style.symbols {
            let layer = &self.style.layers[li];
            let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else { continue };
            let hidden = layer.is_hidden(&self.eval_context(ctx.transform.zoom));
            let slot = leaders[group].filter(|_| !hidden);
            let builder = Builder {
                layer,
                ctx,
                glyphs: &self.glyphs.store,
                tiled: self.tiled(),
                reuse_shaping: false,
                #[cfg(feature = "scene-capture")]
                retain_text: false,
            };
            let tiles = &frame.get(self, name, src).layers;
            for (bi, (tile, layers, _)) in tiles.iter().enumerate() {
                // A globe has no world copies.
                if globe && tile.wrap != 0 {
                    continue;
                }
                let Some(source_layer) = self.source_layer(src, layer, layers.as_ref()) else { continue };
                let tf = render::TileFeatures { tile: *tile, mask: &no_mask, layer: source_layer, buckets: None };
                for index in 0..source_layer.features.len() {
                    let Some(label) = builder.label(&tf, index).filter(|l| query.matches(l)) else { continue };
                    // The next tile has the points in this tile's buffer.
                    if label.feature.ty == mvt::GeomType::Point {
                        let points = tf.scaled_geometry(index).concat();
                        if points.iter().all(|p| {
                            symbol::layout::is_outside(*p) && tiles.iter().any(|(other, ..)| holds(other, tile, *p))
                        }) {
                            continue;
                        }
                    }
                    let mut report = |anchor, outcome| {
                        query.reports.push(LabelReport {
                            layer: layer.id().to_owned(),
                            source: name.clone(),
                            source_layer: layer.source_layer().map(str::to_owned),
                            tile: [tile.canonical.z.into(), tile.canonical.x, tile.canonical.y],
                            feature_id: source_layer.features[index].id.as_ref().map(|id| id.state_key().into_owned()),
                            text: label.text.clone(),
                            anchor,
                            outcome,
                        });
                    };
                    if !label.selected {
                        report(None, LabelOutcome::Filtered);
                    } else if label.text.trim().is_empty() {
                        report(None, LabelOutcome::EmptyText);
                    } else if hidden {
                        report(None, LabelOutcome::LayerHidden);
                    } else if let Some(slot) = slot {
                        let transparent = num(&ctx.paint(layer, "text-opacity", Some(&label.feature), tile)) <= 0.0;
                        let found = view.outcomes((slot, bi, index), &label, &tf);
                        for (anchor, outcome) in found {
                            let faded = transparent && outcome == LabelOutcome::Shown;
                            report(anchor, if faded { LabelOutcome::Transparent } else { outcome });
                        }
                    }
                }
            }
        }
    }
}

/// Whether `tile` holds the point `p` of the same source's tile `from`.
fn holds(tile: &RenderTile, from: &RenderTile, p: [f64; 2]) -> bool {
    let n = 1i64 << from.canonical.z;
    let x = i64::from(from.wrap) * n + i64::from(from.canonical.x) + (p[0] / render::EXTENT).floor() as i64;
    let y = i64::from(from.canonical.y) + (p[1] / render::EXTENT).floor() as i64;
    tile.canonical.z == from.canonical.z
        && i64::from(tile.wrap) * n + i64::from(tile.canonical.x) == x
        && i64::from(tile.canonical.y) == y
}

/// The placement of the current view.
struct Placed<'a> {
    renderer: &'a Renderer,
    ctx: &'a render::Ctx<'a>,
    index: &'a CollisionIndex,
    placed: &'a [(usize, Vec<Rc<SymbolBucket>>)],
    placements: &'a [Vec<Vec<InstancePlacement>>],
}

impl Placed<'_> {
    /// Collision px to px of the image, which leaves out the margin.
    fn image(&self, p: [f64; 2]) -> [f64; 2] {
        p.map(|v| v - self.ctx.transform.margin())
    }

    fn in_image(&self, [x1, y1, x2, y2]: [f64; 4]) -> bool {
        let t = self.ctx.transform;
        let m = t.margin();
        x2 > 0.0 && y2 > 0.0 && x1 < t.width - 2.0 * m && y1 < t.height - 2.0 * m
    }

    fn bounds(&self, owner: Owner) -> Option<[f64; 4]> {
        let m = self.ctx.transform.margin();
        self.index.bounds(owner).map(|b| b.map(|v| v - m))
    }

    /// What became of the labels of the feature `index` in a bucket. A line can carry several.
    fn outcomes(
        &self,
        (slot, bi, index): Owner,
        label: &symbol::layout::LabelText,
        tf: &render::TileFeatures,
    ) -> Vec<(Option<[f64; 2]>, LabelOutcome)> {
        let bucket = &self.placed[slot].1[bi];
        let proj = TileProjection::for_bucket(self.ctx, bucket, 0.0);
        let mut out = Vec::new();
        let mut found = false;
        for (i, inst) in bucket.instances.iter().enumerate() {
            if bucket.features[inst.feature].f.index != index {
                continue;
            }
            let owner = (slot, bi, i);
            // A tile view lays out a tile's buffer too, and leaves those labels to the next tile.
            found = true;
            if symbol::layout::is_outside(inst.anchor)
                && !self.placements[slot][bi][i].text
                && self.index.grid.trace.rejections_of(owner).is_empty()
            {
                continue;
            }
            let anchor = self.image(proj.project(inst.anchor));
            out.push((Some(anchor), self.outcome(owner, anchor, label)));
        }
        if found {
            return out;
        }
        // Lines with the same label are joined, and one of them carries it.
        let joined = bucket.instances.iter().any(|i| *bucket.features[i.feature].text == *label.text);
        if label.feature.ty == mvt::GeomType::Point {
            // Only a point whose own tile is not in the view gets here from a tile's buffer.
            let points = tf.scaled_geometry(index).concat();
            if !points.is_empty() && points.iter().all(|p| symbol::layout::is_outside(*p)) {
                let anchors = points.into_iter().map(|p| self.image(proj.project(p)));
                return anchors.map(|p| (Some(p), LabelOutcome::Outside)).collect();
            }
        } else if joined {
            return out;
        }
        out.push((None, if label.missing_glyphs { LabelOutcome::MissingGlyphs } else { LabelOutcome::NoRoom }));
        out
    }

    fn outcome(&self, owner: Owner, anchor: [f64; 2], label: &symbol::layout::LabelText) -> LabelOutcome {
        let (slot, bi, i) = owner;
        let inst = &self.placed[slot].1[bi].instances[i];
        let has_text = inst.text.iter().any(Option::is_some) || inst.vertical_text.is_some();
        if !has_text {
            return if label.missing_glyphs { LabelOutcome::MissingGlyphs } else { LabelOutcome::NoRoom };
        }
        let point = [anchor[0], anchor[1], anchor[0], anchor[1]];
        if self.placements[slot][bi][i].text {
            let visible = self.in_image(self.bounds(owner).unwrap_or(point));
            return if visible { LabelOutcome::Shown } else { LabelOutcome::Outside };
        }
        let rejections = self.index.grid.trace.rejections_of(owner);
        let mut blockers: Vec<Blocker> = Vec::new();
        for r in &rejections {
            let Reason::Collision(by) = r.reason else { continue };
            let (layer, buckets) = &self.placed[by.0];
            let bucket = &buckets[by.1];
            let blocker = Blocker {
                layer: self.renderer.style.layers[*layer].id().to_owned(),
                text: bucket.features[bucket.instances[by.2].feature].text.to_string(),
                bounds: self.bounds(by),
                icon: r.icon,
            };
            if !blockers.contains(&blocker) {
                blockers.push(blocker);
            }
        }
        if !blockers.is_empty() {
            return LabelOutcome::Blocked(blockers);
        }
        match rejections.first().map(|r| r.reason) {
            Some(Reason::TileEdge) => LabelOutcome::TileEdge,
            Some(Reason::Hidden) => LabelOutcome::BehindGlobe,
            Some(Reason::Outside) => LabelOutcome::Outside,
            _ if !self.in_image(point) => LabelOutcome::Outside,
            _ => LabelOutcome::NoRoom,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{View, camera::synthetic_glyph_range};
    use serde_json::{Value as J, json};

    fn point(name: &str, lon: f64, kind: &str) -> J {
        json!({"type":"Feature","properties":{"name":name,"kind":kind},
            "geometry":{"type":"Point","coordinates":[lon,10.]}})
    }

    fn layer(id: &str, layout: J) -> J {
        let mut layer = json!({"id":id,"type":"symbol","source":"s",
            "layout":{"text-field":["get","name"],"text-font":["Test"],"text-size":16}});
        layer["layout"].as_object_mut().unwrap().extend(layout.as_object().unwrap().clone());
        layer
    }

    /// 2.8 px per degree of longitude, the image from -45 to 45 degrees.
    fn renderer(features: &[J], layers: &[J], projection: &str) -> Renderer {
        filtered_renderer(features, layers, projection, J::Null)
    }

    fn filtered_renderer(features: &[J], layers: &[J], projection: &str, source_filters: J) -> Renderer {
        let style = json!({"version":8,crate::source_filters::PROPERTY:source_filters,"glyphs":"/{fontstack}/{range}","projection":{"type":projection},
            "sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":features}}},
            "layers":layers});
        let view = View { zoom: 1., width: 256, height: 256, tiled: false, ..View::tile(0, 0, 0, 256) };
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        r.enable_label_reports();
        let glyphs = synthetic_glyph_range(&['A', 'B', 'C'], 16, 16, 16, 18);
        for need in r.needs() {
            r.provide(&need.url, need.url.ends_with("/0-255").then_some(&glyphs[..]));
        }
        assert!(r.needs().is_empty());
        r
    }

    fn outcomes(r: &mut Renderer, name: &str) -> Vec<(String, LabelOutcome)> {
        r.explain_label(name).unwrap().into_iter().map(|r| (r.layer, r.outcome)).collect()
    }

    fn blocker(outcome: &LabelOutcome) -> (&str, &str, bool) {
        let LabelOutcome::Blocked(by) = outcome else { panic!("{outcome:?}") };
        assert!(by[0].bounds.is_some());
        (&by[0].layer, &by[0].text, by[0].icon)
    }

    #[test]
    fn names_the_label_in_the_way() {
        let features = [point("AAA", 0., "big"), point("BBB", 5., "small"), point("CCC", 40., "small")];
        let mut small = layer("small", json!({}));
        small["filter"] = json!(["==", ["get", "kind"], "small"]);
        let mut big = layer("big", json!({}));
        big["filter"] = json!(["==", ["get", "kind"], "big"]);
        let mut r = renderer(&features, &[small, big], "mercator");
        let before = r.render().unwrap();
        let of = |r: &mut Renderer, name: &str, layer: &str| {
            let found = outcomes(r, name);
            found.into_iter().find(|(l, _)| l == layer).map(|(_, o)| o).unwrap()
        };
        assert_eq!(of(&mut r, "aaa", "big"), LabelOutcome::Shown);
        assert_eq!(of(&mut r, "AAA", "small"), LabelOutcome::Filtered);
        assert_eq!(blocker(&of(&mut r, "BBB", "small")), ("big", "AAA", false));
        assert_eq!(of(&mut r, "CCC", "small"), LabelOutcome::Shown);
        assert!(outcomes(&mut r, "ZZZ").is_empty());
        // Asking does not change what is drawn.
        assert_eq!(r.render().unwrap(), before);
    }

    #[test]
    fn names_labels_hidden_by_a_source_filter() {
        let features = [point("AAA", 0., "big"), point("BBB", 40., "small")];
        let filters = json!({"s": ["==", ["get", "kind"], "big"]});
        let mut r = filtered_renderer(&features, &[layer("l", json!({}))], "mercator", filters);
        assert_eq!(outcomes(&mut r, "AAA")[0].1, LabelOutcome::Shown);
        assert_eq!(outcomes(&mut r, "BBB")[0].1, LabelOutcome::Filtered);
    }

    #[test]
    fn follows_variable_anchors_and_lines() {
        let anchors = json!({"text-variable-anchor":["center","left"]});
        // The label moves to its second anchor, unless something is there too.
        let near = [point("AAA", 0., ""), point("BBB", 12., "")];
        let mut r = renderer(&near, &[layer("l", anchors.clone())], "mercator");
        assert_eq!(outcomes(&mut r, "AAA")[0].1, LabelOutcome::Shown);
        assert_eq!(outcomes(&mut r, "BBB")[0].1, LabelOutcome::Shown);
        let crowd = [point("AAA", 0., ""), point("AAA", 30., ""), point("BBB", 12., "")];
        let mut r = renderer(&crowd, &[layer("l", anchors)], "mercator");
        let blocked = outcomes(&mut r, "BBB")[0].1.clone();
        std::assert_matches!(&blocked, LabelOutcome::Blocked(by) if by.len() == 2, "{blocked:?}");

        let line = |name: &str, lat: f64, from: f64, to: f64| {
            json!({"type":"Feature","properties":{"name":name},
                "geometry":{"type":"LineString","coordinates":[[from,lat],[to,lat]]}})
        };
        let along = layer("line", json!({"symbol-placement":"line"}));
        let mut over = layer("point", json!({}));
        over["filter"] = json!(["==", ["geometry-type"], "Point"]);
        let features = [line("BBB", 10., 2., 42.), line("CCC", -20., 20., 22.), point("AAA", 22., "")];
        let mut r = renderer(&features, &[along, over], "mercator");
        let on_line = |r: &mut Renderer, name| {
            let found = outcomes(r, name);
            found.into_iter().filter(|(l, _)| l == "line").map(|(_, o)| o).collect::<Vec<_>>()
        };
        assert!(on_line(&mut r, "BBB").iter().any(|o| matches!(o, LabelOutcome::Blocked(b) if b[0].text == "AAA")));
        assert!(on_line(&mut r, "CCC").iter().all(|o| *o == LabelOutcome::NoRoom));
        assert!(!on_line(&mut r, "CCC").is_empty());
    }

    #[test]
    fn tells_labels_that_were_never_placed_apart() {
        let features = [point("AAA", 0., ""), point("BBB", 70., ""), point("ZZZ", 20., ""), point("CCC", -160., "")];
        let only = |r: &mut Renderer, name: &str| {
            let found = outcomes(r, name);
            assert_eq!(found.len(), 1, "{name}: {found:?}");
            found[0].1.clone()
        };
        let mut r = renderer(&features, &[layer("l", json!({}))], "mercator");
        assert_eq!(only(&mut r, "BBB"), LabelOutcome::Outside);
        assert_eq!(only(&mut r, "ZZZ"), LabelOutcome::MissingGlyphs);
        let mut hidden = layer("l", json!({}));
        hidden["minzoom"] = json!(5);
        // A visible layer keeps the source loaded.
        let mut dots = json!({"id":"dots","type":"circle","source":"s"});
        dots["paint"] = json!({"circle-radius":2});
        let mut r = renderer(&features, &[dots, hidden], "mercator");
        assert_eq!(only(&mut r, "AAA"), LabelOutcome::LayerHidden);
        let mut clear = layer("l", json!({}));
        clear["paint"] = json!({"text-opacity":0});
        let mut r = renderer(&features, &[clear], "mercator");
        assert_eq!(only(&mut r, "AAA"), LabelOutcome::Transparent);
        let mut r = renderer(&features, &[layer("l", json!({"text-field":["get","ref"]}))], "mercator");
        assert_eq!(only(&mut r, "AAA"), LabelOutcome::EmptyText);
        let mut r = renderer(&features, &[layer("l", json!({}))], "globe");
        assert_eq!(only(&mut r, "AAA"), LabelOutcome::Shown);
        assert_eq!(only(&mut r, "CCC"), LabelOutcome::BehindGlobe);
    }
}
