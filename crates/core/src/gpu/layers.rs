//! Collect what the layers of a style draw in a frame, and their hits.
//!
//! A layer that cannot be drawn is left out. Any other error fails the frame, so nothing here changes what the
//! executor is told to hold. Only caches that can be built again are used up.
use super::*;
use crate::{
    geojson::HeightMode, layer_draw::LayerInput, raster_fades::RasterFades, source::Source, symbol::fade::Placed,
    tile_resolution::ResolvedTiles,
};
use render::{ExtrusionLight, TileMesh, circle::gpu::on_ground, globe::GlobeCamera};
use std::ops::Deref;

/// The cameras of a frame, and what else its layers share.
pub(super) struct Views<'a, 'r> {
    pub renderer: &'r Renderer,
    /// The flat map or the picture of the ground. Has the globe, if there is one.
    pub ctx: &'a render::Ctx<'a>,
    /// The size of that.
    pub size: (usize, usize),
    pub clip: [usize; 4],
    /// Where the hits on a globe are.
    pub hits: Option<&'a render::Ctx<'a>>,
    /// Where buildings on uneven ground of a globe are.
    pub seen: Option<&'a render::Ctx<'a>>,
    /// The picture of the ground of a globe, without the globe.
    pub flat: Option<&'a render::Ctx<'a>>,
    /// Where the heatmaps of lines and areas on a tilted flat map are.
    pub above: Option<&'a render::Ctx<'a>>,
    /// The camera of what stands on the ground.
    pub lifted: Option<&'a render::Ctx<'a>>,
    pub relief: Option<&'a Rc<Warp>>,
    /// That of labels.
    pub labels: &'a render::Ctx<'a>,
    /// The clip of what stands on the ground.
    pub view_clip: [usize; 4],
    pub projected: Option<&'a Transform>,
    /// Whether a globe has terrain.
    pub bent: bool,
    pub camera: &'a camera::Camera<'a>,
    pub previous_ground: Option<&'a camera::GroundChange<'a>>,
    /// The light of the style, which only buildings evaluate.
    pub light: &'a dyn Deref<Target = ExtrusionLight>,
    /// Whether buildings can keep the styles of the last frame.
    pub reuse_styles: bool,
    pub hides_marks: bool,
    pub placed: Option<&'a Placed>,
    /// Whether some labels fade out.
    pub labels_fade: bool,
    /// The layers that this frame leaves out, by their position, and why.
    pub refused: &'a HashMap<usize, &'static str>,
}

impl Views<'_, '_> {
    fn view_size(&self) -> (usize, usize) {
        (self.view_clip[2], self.view_clip[3])
    }
}

/// What `Meshes` has of the last frame.
pub(super) struct Held<'a> {
    pub live: &'a HashMap<Key, (u32, HeldTile)>,
    pub hits: &'a HashMap<usize, LayerHits>,
    pub heatmaps: &'a HashMap<usize, SpanCache>,
    pub numbers: &'a HashMap<usize, (u32, usize, Vec<[u32; 1]>)>,
    pub batches: &'a mut batch::BatchMeshes,
    pub extrusions: &'a mut HashMap<Key, Rc<render::ExtrusionMesh>>,
}

/// What the layers draw.
pub(super) struct Layers<'a> {
    held: Held<'a>,
    shared: Shared<'a>,
    /// The fades of rasters, and the time.
    rasters: Option<(&'a mut RasterFades, f64)>,
    /// How many rows elevated lines on a globe can still have.
    line_rows: usize,
    pub index: Option<Box<FeatureIndex>>,
    pub tiles: Vec<(Key, Part)>,
    /// Shadows and contacts on the ground.
    pub effects: Vec<(Key, Part)>,
    pub extrusions: HashMap<Key, Rc<render::ExtrusionMesh>>,
    pub hits: HashMap<usize, LayerHits>,
    /// The positions of the layers whose hits are in the pixels of `Views::lifted`.
    pub lifted_hits: Vec<usize>,
    /// The tiles of each source whose tiles do not own rectangles of pixels.
    pub covers: Vec<Vec<RenderTile>>,
    pub samples: Vec<Cover>,
    /// Has the pixels of the samples.
    pub out: Writer,
    pub clear: [u8; 4],
    /// The layers that are drawn apart and then put on the others.
    pub composites: HashMap<usize, (f64, LayerBlend)>,
    /// The layers that are left out, and why.
    pub skipped: Vec<J>,
}

impl<'a> Layers<'a> {
    pub fn new(
        held: Held<'a>,
        shared: Shared<'a>,
        rasters: Option<(&'a mut RasterFades, f64)>,
        index: Option<Box<FeatureIndex>>,
    ) -> Self {
        Self {
            held,
            shared,
            rasters,
            line_rows: elevated::GLOBE_ROWS,
            index,
            tiles: Vec::new(),
            effects: Vec::new(),
            extrusions: HashMap::default(),
            hits: HashMap::default(),
            lifted_hits: Vec::new(),
            covers: Vec::new(),
            samples: Vec::new(),
            out: Writer::default(),
            clear: [0; 4],
            composites: HashMap::default(),
            skipped: Vec::new(),
        }
    }

    /// Add the layer at position `i` of the style.
    pub fn add<'r>(
        &mut self,
        views: &Views<'_, 'r>,
        frame: &mut FrameTiles<'r>,
        i: usize,
        layer: &Layer,
    ) -> Result<(), Error> {
        let renderer = views.renderer;
        let (opacity, blend) = (renderer.layer_opacity(layer).unwrap_or(1.), renderer.layer_blend(layer));
        if opacity == 0. {
            return Ok(());
        }
        let before = self.tiles.len();
        match self.prepare(views, frame, i, layer) {
            Err(Error::Unsupported(reason)) => {
                self.tiles.truncate(before);
                self.hits.remove(&layer.index);
                self.skipped.push(json!({"layer":layer.id(),"reason":reason}));
            }
            result => result?,
        }
        if opacity < 1. || blend != LayerBlend::Normal {
            self.composites.insert(layer.index, (opacity, blend));
        }
        Ok(())
    }

    fn prepare<'r>(
        &mut self,
        views: &Views<'_, 'r>,
        frame: &mut FrameTiles<'r>,
        i: usize,
        layer: &Layer,
    ) -> Result<(), Error> {
        if let Some(what) = views.refused.get(&i) {
            return unsupported(what);
        }
        let renderer = views.renderer;
        if *layer.layer_type() == LayerType::Symbol
            && let Some(batch) = layer.source().and_then(|s| renderer.sources.get(s)).and_then(|s| s.batch())
        {
            batch.label_placement(&renderer.projection, layer, views.ctx, self.index.is_some())?;
        }
        match renderer.layer_input(layer, views.placed) {
            None => Ok(()),
            Some(LayerInput::Background) => {
                self.background(views, i, layer);
                Ok(())
            }
            Some(LayerInput::Batch(batch)) if *layer.layer_type() == LayerType::Circle => {
                self.batch_circles(views, layer, batch)
            }
            Some(LayerInput::Batch(batch)) => self.batch(views, layer, batch),
            Some(LayerInput::Features { name, src }) => {
                self.features(views, frame.get(renderer, name, src), src, i, layer)
            }
            Some(LayerInput::Symbols { placed, group }) => self.symbols(views, frame, layer, placed, group),
            Some(LayerInput::Raster | LayerInput::Dem) => {
                let Some(src) = layer.source().and_then(|s| renderer.sources.get(s)) else { return Ok(()) };
                match views.projected.and_then(Transform::warp) {
                    Some(warp) => self.projected_pictures(views, warp, src, i, layer),
                    None => self.pictures(views, src, i, layer),
                }
                Ok(())
            }
            Some(LayerInput::Unsupported) => unsupported("this layer type"),
        }
    }

    /// Add something that has no tile.
    fn push(&mut self, layer: &Layer, part: Part) {
        self.tiles.push(((layer.index, render::dummy_tile()), part));
    }

    fn background(&mut self, views: &Views, i: usize, layer: &Layer) {
        use render::background::{clear, gpu, paint, solid_color};
        let (ctx, (w, h)) = (views.ctx, views.size);
        if ctx.globe.is_some_and(|globe| !globe.covers_view)
            && let Some(color) = paint(layer, ctx)
        {
            self.push(layer, Part::Globe(color));
        } else if i == 0
            && let Some(color) = clear(layer, ctx, w, h)
        {
            self.clear = color;
        } else {
            let part = match solid_color(layer, ctx, w, h) {
                Some(color) => Part::Background(color),
                None => Part::Sheets(gpu::prepare(layer, ctx, &views.renderer.transform, &self.shared)),
            };
            self.push(layer, part);
        }
    }

    /// Features that are drawn without tiles.
    fn batch(&mut self, views: &Views, layer: &Layer, batch: &crate::batch::Batch) -> Result<(), Error> {
        let Held { live, batches, .. } = &mut self.held;
        let held = |chunk| live.get(&(layer.index, chunk)).map(|(_, held)| held);
        let (view, query) = (&views.renderer.projection, self.index.is_some());
        let (shapes, hits) = batches.prepare(batch, layer, views.ctx, view, views.clip, &self.shared, held, query)?;
        if let (Some(index), Some(hits)) = (&mut self.index, hits) {
            index.batch_layer(layer, views.clip, hits);
        }
        self.tiles.extend(shapes.into_iter().map(|s| ((layer.index, s.tile), Part::Shapes(None, s.into()))));
        Ok(())
    }

    /// Circles that are drawn without tiles.
    fn batch_circles(&mut self, views: &Views, layer: &Layer, batch: &crate::batch::Batch) -> Result<(), Error> {
        let (ctx, clip, query) = (views.ctx, views.clip, self.index.is_some());
        let warp = batch.warp(&views.renderer.projection)?;
        crate::batch::style::validate_layer(layer, ctx, query)?;
        let place = crate::batch::Placement::new(warp, warp.middle())?;
        let (rows, hits) = render::circle::gpu::batch(batch, layer, ctx, place, clip, query);
        if let (Some(index), Some(hits)) = (&mut self.index, hits) {
            index.batch_layer(layer, clip, hits);
        }
        if !rows.is_empty() {
            self.push(layer, Part::Circles(rows, false));
        }
        Ok(())
    }

    fn features(
        &mut self,
        views: &Views,
        resolved: &ResolvedTiles,
        src: &Source,
        i: usize,
        layer: &Layer,
    ) -> Result<(), Error> {
        let height = views.renderer.line_height(layer);
        let ty = layer.layer_type();
        if views.projected.is_some() && (height.is_some() || *ty == LayerType::FillExtrusion) {
            if views.camera.tiled {
                return unsupported("3D geometry in a projected tile");
            }
            if views.camera.meter() == 0. {
                return unsupported("3D geometry without a valid projected center");
            }
        }
        if let Some(mode) = height {
            return self.elevated_lines(views, resolved, src, layer, mode);
        }
        if *ty == LayerType::FillExtrusion {
            // A tilted flat map has the same camera as one with terrain, and can keep the same meshes.
            return match views.ctx.globe.filter(|globe| globe.globeness > 0.) {
                Some(globe) => self.globe_buildings(views, resolved, src, layer, globe),
                None => self.buildings(views, resolved, src, i, layer),
            };
        }
        self.shared.editable.set(matches!(src.data, Data::GeoJson { .. }));
        match ty {
            LayerType::Heatmap => self.heatmap(views, resolved, src, layer),
            _ => self.shapes(views, resolved, src, i, layer),
        }
    }

    fn elevated_lines(
        &mut self,
        views: &Views,
        resolved: &ResolvedTiles,
        src: &Source,
        layer: &Layer,
        mode: HeightMode,
    ) -> Result<(), Error> {
        if views.camera.tiled || views.ctx.transform.identity {
            return unsupported("elevated lines require a map viewport");
        }
        let ctx = views.seen.unwrap_or(views.ctx);
        let [width, height] = ctx.transform.pixel_size();
        let bounds = (width, height, [0, 0, width, height]);
        let (index, rows) = (self.index.as_deref_mut(), &mut self.line_rows);
        let rows = views.renderer.with_tiles(resolved, ctx, src, layer, bounds, |tiles| {
            let once = ctx.globe.filter(|g| g.globeness > 0.).map(|g| g.shown_once(&resolved.tiles, tiles));
            elevated::lines(layer, mode, ctx, once.as_deref().unwrap_or(tiles), views.camera, index, rows)
        })?;
        if !rows.is_empty() {
            self.push(layer, Part::Buildings(Buildings::flat(rows)));
        }
        Ok(())
    }

    fn globe_buildings(
        &mut self,
        views: &Views,
        resolved: &ResolvedTiles,
        src: &Source,
        layer: &Layer,
        globe: &GlobeCamera,
    ) -> Result<(), Error> {
        let (ctx, (w, h), clip) = (views.seen.unwrap_or(views.ctx), views.size, views.clip);
        let found = views.renderer.with_tiles(resolved, ctx, src, layer, (w, h, clip), |tiles| {
            let tiles = globe.shown_once(&resolved.tiles, tiles);
            render::globe_extrusions(
                layer,
                ctx,
                &tiles,
                clip,
                views.camera,
                views.light,
                Some(&self.shared),
                self.index.as_deref_mut(),
                None,
            )
        })?;
        self.tiles.extend(found.into_iter().map(|b| ((layer.index, b.tile), Part::GlobeBuildings(b.into()))));
        Ok(())
    }

    fn buildings(
        &mut self,
        views: &Views,
        resolved: &ResolvedTiles,
        src: &Source,
        i: usize,
        layer: &Layer,
    ) -> Result<(), Error> {
        let (ctx, (w, h), clip, renderer) = (views.ctx, views.size, views.clip, views.renderer);
        let (scenes, ao, wall) = renderer.with_tiles(resolved, ctx, src, layer, (w, h, clip), |tiles| {
            render::gpu_extrusions(
                layer,
                ctx,
                tiles,
                clip,
                views.camera,
                views.previous_ground,
                views.light,
                views.reuse_styles,
                &self.shared,
                |tile| {
                    let key = (layer.index, *tile);
                    // Keep the last successful frame intact while later layers can fail.
                    // gpu_extrusions validates before calling us, so the final layer
                    // can still reuse exclusive style and picking buffers in place.
                    if i + 1 == renderer.style.layers.len() {
                        self.held.extrusions.remove(&key)
                    } else {
                        self.held.extrusions.get(&key).cloned()
                    }
                },
                self.index.as_deref_mut(),
            )
        })?;
        for TileMesh { tile, tilt, pixels, mesh: scene, patches, pattern } in scenes {
            let [faces, mask, patch] = patches;
            if !scene.rows.is_empty() {
                let rows = scene.patterns.clone();
                let part = Part::Buildings(Buildings {
                    rows: scene.rows.clone(),
                    view: (!pixels).then_some(tilt),
                    ground: None,
                    wall,
                    patch: faces,
                    pattern: pattern.map(|view| Patterned { rows, patch, view }.into()),
                });
                self.tiles.push(((layer.index, tile), part));
            }
            if !scene.effects.is_empty() {
                let part = Part::Buildings(Buildings {
                    rows: scene.effects.clone(),
                    view: Some(tilt),
                    ground: Some(Ground { layer: layer.index, contacts: scene.contacts, ao }),
                    wall: [0.; 3],
                    patch: mask,
                    pattern: None,
                });
                self.effects.push(((GROUND_EFFECTS, tile), part));
            }
            if !pixels {
                self.extrusions.insert((layer.index, tile), scene);
            }
        }
        Ok(())
    }

    fn heatmap(&mut self, views: &Views, resolved: &ResolvedTiles, src: &Source, layer: &Layer) -> Result<(), Error> {
        let (ctx, (w, h), clip) = (views.ctx, views.size, views.clip);
        let Held { live, heatmaps, numbers, .. } = &self.held;
        let heat = views.renderer.with_tiles(resolved, ctx, src, layer, (w, h, clip), |tiles| {
            // Of a tile behind the globe, each copy has the lines and areas of its own side.
            let in_view = views.above.or(views.hits).map(|ctx| (ctx, tiles));
            let once = ctx.globe.map(|globe| {
                let mut left = resolved.tiles.clone();
                globe.once(&mut left);
                tiles.iter().filter(|tf| left.contains(&tf.tile)).copied().collect::<Vec<_>>()
            });
            let tiles = once.as_deref().unwrap_or(tiles);
            let held = |tile| live.get(&(layer.index, tile)).map(|(_, held)| held);
            let previous =
                heatmaps.get(&layer.index).zip(numbers.get(&layer.index).map(|(_, _, words)| words.as_slice()));
            gpu_heatmap(layer, (ctx, tiles), in_view, clip, &self.shared, held, previous)
        })?;
        let Some((mut shapes, heat)) = heat else { return Ok(()) };
        shapes.iter_mut().for_each(|s| s.intensity = Some(heat.intensity));
        self.tiles.extend(shapes.into_iter().map(|s| ((layer.index, s.tile), Part::Shapes(None, s.into()))));
        self.push(layer, Part::Heatmap(heat));
        Ok(())
    }

    /// Areas, lines and circles.
    fn shapes(
        &mut self,
        views: &Views,
        resolved: &ResolvedTiles,
        src: &Source,
        i: usize,
        layer: &Layer,
    ) -> Result<(), Error> {
        let (ctx, (w, h), clip, renderer) = (views.ctx, views.size, views.clip, views.renderer);
        let live = self.held.live;
        let held = |tile| live.get(&(layer.index, tile)).map(|(_, held)| held);
        let mut in_pixels = Vec::new();
        // Whether circles that stand on the ground shrink with the distance.
        let lifted = views.lifted.filter(|_| *layer.layer_type() == LayerType::Circle);
        let shrinks = lifted.and_then(|_| match on_ground(layer, ctx) {
            [true, _] => None,
            [false, shrinks] => Some(shrinks),
        });
        // Where the hits are, if not on the flat map.
        let hit_ctx = lifted.filter(|_| shrinks.is_some()).or(views.hits);
        let (clip_of_hits, camera) = match shrinks {
            Some(_) => (views.view_clip, views.relief),
            None => (clip, None),
        };
        let shapes = renderer.with_tiles(resolved, ctx, src, layer, (w, h, clip), |tiles| {
            let once = ctx.globe.map(|globe| globe.shown_once(&resolved.tiles, tiles));
            let all = tiles;
            let tiles = once.as_deref().unwrap_or(tiles);
            let shapes = match layer.layer_type() {
                LayerType::Fill => render::fill::gpu::prepare(layer, ctx, tiles, clip, &self.shared, held)?,
                LayerType::Circle => {
                    use render::circle::gpu::{Prepared, prepare};
                    let flat = views.flat.filter(|_| shrinks.is_some()).unwrap_or(ctx);
                    // What is on the ground of the picture has the size that it has from above.
                    let on_ground = ctx.globe.map(|_| on_ground(layer, flat));
                    // Of a tile behind the globe, each copy has the points of its own side.
                    let in_view = (hit_ctx.unwrap_or(ctx), all, clip_of_hits);
                    let hits = self.index.as_deref_mut();
                    match prepare(layer, (flat, tiles, clip), in_view, &self.shared, held, hits)? {
                        Prepared::Tiles(mut shapes) => {
                            let on_ground = on_ground.map(|on| on.map(|on| on || views.bent));
                            shapes.iter_mut().for_each(|s| s.on_ground = on_ground);
                            shapes
                        }
                        Prepared::Pixels(_) if on_ground.is_some_and(|[flat, _]| flat) => {
                            return unsupported("circles on the ground of a globe, sorted across tiles");
                        }
                        Prepared::Pixels(rows) => {
                            in_pixels = rows;
                            if let Some(index) = self.index.as_mut().filter(|_| shrinks.is_some()) {
                                index.set_upright();
                            }
                            return Ok(Vec::new());
                        }
                    }
                }
                LayerType::Line => {
                    let max_zooms = (src.line_maxzoom().unwrap_or(22), renderer.max_zoom);
                    render::line::gpu::prepare(layer, ctx, tiles, clip, &self.shared, held, max_zooms)?
                }
                _ => return unsupported("this feature layer type"),
            };
            if let Some(index) = &mut self.index {
                let clip = clip_of_hits;
                // Which pixels each tile has takes time, so it waits until something needs them.
                let of_tiles = |f: &mut dyn FnMut(&[render::TileFeatures])| match hit_ctx {
                    Some(ctx) => renderer.with_tiles(resolved, ctx, src, layer, (clip[2], clip[3], clip), f),
                    None => f(all),
                };
                let hit = layer_hits(
                    index,
                    (i, layer),
                    hit_ctx.unwrap_or(ctx),
                    &of_tiles,
                    (clip, camera),
                    (&shapes, &resolved.tiles),
                    self.held.hits.get(&layer.index),
                );
                if shrinks.is_some() {
                    self.lifted_hits.push(i);
                }
                self.hits.insert(layer.index, hit);
            }
            Ok::<_, Error>(shapes)
        })?;
        if !in_pixels.is_empty() {
            self.push(layer, Part::Circles(in_pixels, shrinks.is_some()));
        }
        if let Some(shrinks) = shrinks {
            let part = |s: TileShapes| ((layer.index, s.tile), Part::Lifted(s.into(), shrinks));
            self.tiles.extend(shapes.into_iter().map(part));
            return Ok(());
        }
        let cover = self.cover(&resolved.tiles, shapes.iter().any(|shapes| shapes.owned));
        let owner = |shapes: &TileShapes| {
            let tile = resolved.tiles.iter().position(|t| *t == shapes.tile)?;
            shapes.owned.then_some([cover?, tile + 1])
        };
        self.tiles.extend(shapes.into_iter().map(|s| ((layer.index, s.tile), Part::Shapes(owner(&s), s.into()))));
        Ok(())
    }

    /// The number of a cover, which is added if it is needed.
    fn cover(&mut self, tiles: &Vec<RenderTile>, needed: bool) -> Option<usize> {
        if needed && !self.covers.contains(tiles) {
            self.covers.push(tiles.clone());
        }
        self.covers.iter().position(|cover| cover == tiles)
    }

    fn symbols<'r>(
        &mut self,
        views: &Views<'_, 'r>,
        frame: &mut FrameTiles<'r>,
        layer: &Layer,
        placed: &Placed,
        group: usize,
    ) -> Result<(), Error> {
        let (ctx, size) = (views.ctx, views.size);
        // Those that fade out are not among the shown ones.
        let shown = if views.labels_fade { None } else { placed.shown.get(group) };
        let labels = gpu_labels(
            layer,
            views.labels,
            match ctx.globe {
                Some(globe) => LabelGround::Globe(globe, ctx, views.bent),
                None if views.lifted.is_some() => LabelGround::Picture(ctx, size),
                None => LabelGround::None,
            },
            (views.view_size(), views.hides_marks),
            &placed.layers[group].1,
            (&placed.placements[group][..], shown),
            &mut self.shared.sheet.borrow_mut(),
        )?;
        self.tiles.extend(labels.into_iter().map(|l| ((layer.index, l.tile), Part::Labels(l.into()))));
        if let Some(debug) = placed.debug.get(group)
            && let Some(picture) = crate::symbol::draw::gpu::collision_debug(views.labels, debug, size)
        {
            // Opaque, with the colors as they are.
            let numbers = vec![1., 0., 1., 0., 1., 1., 0., 0.];
            self.push(layer, Part::Pictures("raster", vec![(None, picture)], numbers));
        }
        if let Some(index) = &mut self.index {
            let size = (views.view_size(), views.view_clip);
            views.renderer.index_symbols(index, layer, views.labels, frame, (placed, group), size);
            if views.lifted.is_some() {
                index.set_upright();
            }
        }
        Ok(())
    }

    /// Rasters and terrain colors.
    fn pictures(&mut self, views: &Views, src: &Source, i: usize, layer: &Layer) {
        let animation = self.rasters.as_mut().map(|(fades, now)| (&mut **fades, *now));
        let found = views.renderer.gpu_pictures(layer, views.ctx, src, views.size, i, animation);
        let Some((pictures, numbers, cover)) = found.filter(|(pictures, ..)| !pictures.is_empty()) else { return };
        let set = self.cover(&cover, pictures.iter().any(|p| p.owner.is_some()));
        let owner = |p: &Picture| Some([set?, cover.iter().position(|t| Some(*t) == p.owner)? + 1]);
        let pictures = pictures.into_iter().map(|p| (owner(&p), p)).collect();
        self.push(layer, Part::Pictures(pictures_kind(layer), pictures, numbers));
    }

    /// Those of a projected view, with a sample of the source for each pixel.
    fn projected_pictures(&mut self, views: &Views, warp: &Warp, src: &Source, i: usize, layer: &Layer) {
        let (ctx, renderer) = (views.ctx, views.renderer);
        let animation = self.rasters.as_mut().map(|(fades, now)| (&mut **fades, *now));
        let start = self.out.len();
        let payload = &mut self.out.payload;
        let (pictures, numbers, bounds, cover) = if *layer.layer_type() == LayerType::Raster {
            let Some(params) = render::raster_layer::RasterParams::new(layer, ctx) else { return };
            let (pictures, bounds) = match &src.data {
                Data::Image { coordinates, texture: Some(Some(tex)), .. } => {
                    params.projected_image(warp, coordinates, tex, payload)
                }
                Data::Tiled(_) => {
                    let input = renderer.resolve_raster(src, i, params.fade_duration, animation);
                    let tiles: Vec<_> = input.textures().collect();
                    if tiles.is_empty() {
                        return;
                    }
                    params.projected_tiles(warp, &tiles, &input.fades, payload)
                }
                _ => return,
            };
            (pictures, params.numbers(), bounds, Vec::new())
        } else {
            let found = renderer.gpu_pictures(layer, ctx, src, views.size, i, animation);
            let Some((pictures, numbers, cover)) = found.filter(|(pictures, ..)| !pictures.is_empty()) else { return };
            let bounds = render::gpu_samples(warp, &cover, payload);
            (pictures, numbers, bounds, cover)
        };
        let set = self.samples.len();
        let pictures: Vec<_> = pictures
            .into_iter()
            .enumerate()
            .filter_map(|(i, mut p)| {
                let tile = match p.owner {
                    Some(owner) => cover.iter().position(|t| *t == owner)?,
                    None => i,
                };
                let [l, t, r, b] = *bounds.get(tile)?;
                if r <= l || b <= t {
                    return None;
                }
                p.vertices = [[l, t], [r, t], [l, b], [l, b], [r, t], [r, b]]
                    .map(|[x, y]| [x as f32, y as f32, 0., 0., 1.])
                    .into();
                p.flat = None;
                Some((Some([set, tile + 1]), p))
            })
            .collect();
        if pictures.is_empty() {
            self.out.payload.truncate(start);
        } else {
            self.samples.push(Cover::Samples { pixels: start, uv: true });
            self.push(layer, Part::Pictures(pictures_kind(layer), pictures, numbers));
        }
    }
}

/// The pipeline of a layer of pictures.
fn pictures_kind(layer: &Layer) -> &'static str {
    match layer.layer_type() {
        LayerType::Raster => "raster",
        LayerType::Hillshade => "hillshade",
        _ => "relief",
    }
}

/// Index the hits of a layer, or leave them for later if all are needed. The changes that updated its
/// triangles also say which hits to replace.
fn layer_hits(
    index: &mut FeatureIndex,
    (position, layer): (usize, &Layer),
    ctx: &render::Ctx,
    of_tiles: &dyn Fn(&mut dyn FnMut(&[render::TileFeatures])),
    (clip, lifted): ([usize; 4], Option<&Rc<Warp>>),
    (shapes, cover): (&[TileShapes], &[RenderTile]),
    old: Option<&LayerHits>,
) -> LayerHits {
    index.set_clip(clip);
    let place: Vec<_> = shapes.iter().map(|f| (f.tile, f.clip, f.to_screen, f.turn, f.globe, f.on_ground)).collect();
    let cover = if shapes.iter().any(|f| f.owned) { cover } else { &[] };
    let changed: Option<Vec<(RenderTile, usize)>> = shapes
        .iter()
        .map(|f| Some(f.features.as_ref()?.iter().map(|&i| (f.tile, i))))
        .collect::<Option<Vec<_>>>()
        .map(|c| c.into_iter().flatten().collect());
    let finish = |index| LayerHits {
        layer: layer.id().to_owned(),
        tiles: place.clone(),
        cover: cover.to_vec(),
        lifted: lifted.cloned(),
        index,
    };
    let same_camera = |o: &LayerHits| o.lifted.as_ref().map(Rc::as_ptr) == lifted.map(Rc::as_ptr);
    let old =
        old.filter(|o| o.layer == layer.id() && o.tiles == place && o.cover == cover && same_camera(o)).and_then(|o| {
            match &o.index {
                Indexed::Now(index) => Some(index),
                _ => None,
            }
        });
    let upright = |index: &mut FeatureIndex| {
        if lifted.is_some() {
            index.set_upright();
        }
    };
    if let (Some(old), Some(changed)) = (old, changed) {
        if changed.is_empty() {
            index.push_layer(old.clone());
            return finish(Indexed::Now(old.clone()));
        }
        let mut found = None;
        of_tiles(&mut |tiles| {
            let order: Vec<RenderTile> = tiles.iter().map(|tf| tf.tile).collect();
            if let Some((base, replaced)) = old.delta_base(&order)
                && ctx.transform.warp().is_none_or(|warp| warp.is_globe())
            {
                let mut replaced = replaced.cloned().unwrap_or_default();
                replaced.extend(changed.iter().copied());
                // Features that move together are replaced together each time, but should not slow down
                // edits of others later.
                if replaced.len() <= MAX_QUERY_DELTA.max(changed.len() * 2) {
                    let mut subset: Vec<_> = replaced.iter().copied().collect();
                    subset.sort_unstable_by_key(|(tile, i)| (order.iter().position(|t| t == tile), *i));
                    index.begin_delta_layer(layer, clip, base, order, replaced);
                    upright(index);
                    render::query_vector_layer(layer, ctx, tiles, clip, Some(&subset), index);
                    found = index.finish_layer();
                }
            }
        });
        if let Some(found) = found {
            return finish(Indexed::Now(found));
        }
    }
    if index.skip(position) {
        return finish(Indexed::Later(Weak::new()));
    }
    index.begin_layer(layer, clip);
    upright(index);
    of_tiles(&mut |tiles| render::query_vector_layer(layer, ctx, tiles, clip, None, index));
    finish(Indexed::Now(index.finish_layer().expect("a layer was begun")))
}
