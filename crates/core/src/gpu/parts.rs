//! Turn the parts of a frame into what the executor has to create, write, draw and drop.
//!
//! Nothing here can fail. Each part takes over what the last frame held for it, and the rest is dropped.
use super::*;
use header::{LabelBuffers, Under};
use render::{ExtrusionLight, GlobeBuildings, PatternView, background::gpu::Sheeted, globe::GlobeCamera};

/// What the parts of a frame share. All of it is known before the first of them is written.
pub(super) struct Scene<'a> {
    /// Has the globe, if there is one.
    pub ctx: &'a render::Ctx<'a>,
    /// What the shaders need to tilt the ground.
    pub tilt: [f64; 4],
    /// The light of the style, which only buildings evaluate.
    pub light: &'a dyn Fn() -> &'a ExtrusionLight,
    /// The camera of what stands on the ground.
    pub relief: Option<&'a Warp>,
    /// The ground of a globe.
    pub bent: Option<&'a bent::Bent>,
    /// What the shader needs to tilt the spans of heatmaps that lie on the ground.
    pub span_tilt: Option<[f64; 6]>,
    pub projected: bool,
    /// The cover of the world and the number there, if the map ends within the view.
    pub world_owner: Option<[usize; 2]>,
    /// How many covers come before those of samples.
    pub covers: usize,
    pub clip: [usize; 4],
    /// That of what stands on the ground.
    pub view_clip: [usize; 4],
    pub clear: [u8; 4],
}

impl Scene<'_> {
    fn globe(&self) -> &GlobeCamera {
        self.ctx.globe.expect("a globe")
    }
}

/// What the executor held after the last frame, as far as no part has taken it over.
#[derive(Default)]
struct Old {
    live: HashMap<Key, (u32, HeldTile)>,
    grids: [Option<(u32, GridShape)>; 2],
    buildings: HashMap<(Key, Rows), HeldRows>,
    globe_buildings: HashMap<Key, (u32, usize, Vec<[u32; 6]>)>,
    circles: HashMap<usize, (u32, usize, Vec<CircleRow>)>,
    #[cfg(feature = "custom-layers")]
    quads: HashMap<usize, (u32, usize, Vec<QuadRow>)>,
    pictures: HashMap<usize, (u32, usize, Vec<[u32; 5]>)>,
    numbers: HashMap<usize, (u32, usize, Vec<[u32; 1]>)>,
    labels: HashMap<(Key, bool, usize), (u32, HeldLabels)>,
}

/// The changes of a frame, in the order in which its parts come.
pub(super) struct Changes<'a> {
    meshes: &'a mut Meshes,
    old: Old,
    pub out: Writer,
    pub creates: Vec<Create>,
    pub grows: Vec<Create>,
    pub resizes: Vec<Resize>,
    pub draws: Vec<Draw>,
    pub drops: Vec<u32>,
    pub images: Vec<header::Image>,
    /// The executor's name of the sheet.
    sheet: Option<u32>,
    /// The outlines of a layer follow the interiors of all its tiles.
    outlines: Vec<Draw>,
    /// The first draw of each layer.
    firsts: Vec<(usize, usize)>,
    mark: u32,
}

impl<'a> Changes<'a> {
    pub fn new(meshes: &'a mut Meshes, out: Writer, old_sheet: Option<u32>) -> Self {
        let old = Old {
            live: std::mem::take(&mut meshes.live),
            grids: std::mem::take(&mut meshes.grid_mesh),
            buildings: std::mem::take(&mut meshes.buildings),
            globe_buildings: std::mem::take(&mut meshes.globe_buildings),
            circles: std::mem::take(&mut meshes.circles),
            #[cfg(feature = "custom-layers")]
            quads: std::mem::take(&mut meshes.quads),
            pictures: std::mem::take(&mut meshes.pictures),
            numbers: std::mem::take(&mut meshes.numbers),
            labels: std::mem::take(&mut meshes.labels),
        };
        meshes.heatmaps.clear();
        meshes.images.iter_mut().for_each(|image| image.used = false);
        let mut changes = Self {
            meshes,
            old,
            out,
            creates: Vec::new(),
            grows: Vec::new(),
            resizes: Vec::new(),
            draws: Vec::new(),
            drops: old_sheet.into_iter().collect(),
            images: Vec::new(),
            sheet: None,
            outlines: Vec::new(),
            firsts: Vec::new(),
            mark: 0,
        };
        changes.write_sheet();
        changes
    }

    fn next_id(&mut self) -> u32 {
        self.meshes.next += 1;
        self.meshes.next
    }

    /// Send the glyphs and icons that are new.
    fn write_sheet(&mut self) {
        let sizes = self.meshes.sheet.sizes();
        let added = self.meshes.sheet.take_new();
        if sizes != [0, 0] {
            let room = sizes.map(|n| (n + n / 2).max(1024));
            let bytes = |[quads, texels]: [usize; 2]| header::Sheet { quads: quads * 4, texels: texels * 4 };
            let sheet = match &mut self.meshes.sheet_room {
                Some((id, held)) => {
                    if sizes.iter().zip(&*held).any(|(n, held)| n > held) {
                        // Leave the one that still fits as it is.
                        *held = [0, 1].map(|k| if sizes[k] > held[k] { room[k] } else { held[k] });
                        self.grows.push(Create::Sheet { mesh: *id, sheet: bytes(*held) });
                    }
                    *id
                }
                None => {
                    let id = self.next_id();
                    self.creates.push(Create::Sheet { mesh: id, sheet: bytes(room) });
                    self.meshes.sheet_room = Some((id, room));
                    id
                }
            };
            let quads = added.quads.as_flattened();
            for (buffer, end, new) in [("quads", sizes[0], quads), ("texels", sizes[1], &added.texels)] {
                if !new.is_empty() {
                    self.out.words(sheet, buffer, end - new.len(), new);
                }
            }
        }
        self.sheet = self.meshes.sheet_room.map(|(id, _)| id);
    }

    /// Put the draws of the next parts in a layer of their own. `marks` is whether its interiors leave a mark.
    pub fn begin_layer(&mut self, layer: usize, marks: bool) {
        self.draws.append(&mut self.outlines);
        self.firsts.push((self.draws.len(), layer));
        if marks {
            // After so many layers, it matters little if an old mark hides a pixel of an outline.
            self.mark = self.mark % (NO_MARK - 1) + 1;
        }
    }

    pub fn add(&mut self, scene: &Scene, key: Key, part: Part) {
        let layer = key.0;
        match part {
            Part::Shapes(owner, shapes) => self.shapes(scene, key, owner, *shapes, None),
            Part::Lifted(shapes, shrinks) => self.lifted(scene, key, *shapes, shrinks),
            Part::Globe(color) => self.globe(scene, color),
            Part::Background(color) => self.draws.push(Draw::Other(
                json!({"kind":"background","mesh":0,"clip":scene.clip,"toScreen":color,"mark":0,"pieces":[]}),
            )),
            Part::Sheets(parts) => self.sheets(scene, parts),
            Part::Heatmap(heat) => self.heatmap(scene, layer, heat),
            Part::Pictures(kind, pictures, numbers) => self.pictures(scene, layer, kind, pictures, numbers),
            Part::Circles(rows, upright) => self.circles(scene, layer, rows, upright),
            #[cfg(feature = "custom-layers")]
            Part::Quads(rows) => self.quads(scene, layer, rows),
            Part::Grid(level, view) => self.grid(scene, level, view),
            Part::Buildings(buildings) => self.buildings(scene, key, buildings),
            Part::GlobeBuildings(buildings) => self.globe_buildings(scene, key, *buildings),
            Part::Labels(labels) => self.labels(scene, key, &labels),
        }
    }

    /// Complete the draws of all layers, including those on the other side of a globe. Returns the layers that are
    /// drawn apart.
    pub fn finish_layers(
        &mut self,
        globe: Option<&GlobeCamera>,
        composites: &HashMap<usize, (f64, LayerBlend)>,
    ) -> Vec<header::Group> {
        let Self { draws, firsts, outlines, .. } = self;
        draws.append(outlines);
        if let Some(globe) = globe.filter(|globe| globe.has_ends()) {
            let mut starts = Vec::with_capacity(draws.len());
            for mut draw in std::mem::take(draws) {
                starts.push(draws.len());
                let other = draw.other_side(globe);
                draws.push(draw);
                draws.extend(other);
            }
            firsts.iter_mut().for_each(|first| first.0 = starts[first.0]);
        }
        let ends = firsts.iter().skip(1).map(|f| f.0).chain([draws.len()]);
        firsts
            .iter()
            .zip(ends)
            .filter(|((first, _), end)| first < end)
            .filter_map(|((first, layer), end)| {
                let (opacity, blend) = composites.get(layer)?;
                Some(header::Group { first: *first, end, opacity: *opacity, blend: blend.name() })
            })
            .collect()
    }

    /// Drop what no part has taken over. Returns the images that none of them shows.
    pub fn drop_unused(&mut self) -> Vec<u32> {
        let Old {
            live,
            grids,
            buildings,
            globe_buildings,
            circles,
            #[cfg(feature = "custom-layers")]
            quads,
            pictures,
            numbers,
            labels,
        } = std::mem::take(&mut self.old);
        let drops = &mut self.drops;
        drops.extend(live.into_values().map(|(id, _)| id));
        drops.extend(grids.into_iter().flatten().map(|(id, _)| id));
        drops.extend(buildings.into_values().map(|(id, _, _)| id));
        drops.extend(globe_buildings.into_values().map(|(id, _, _)| id));
        drops.extend(circles.into_values().map(|(id, _, _)| id));
        #[cfg(feature = "custom-layers")]
        drops.extend(quads.into_values().map(|(id, _, _)| id));
        drops.extend(pictures.into_values().map(|(id, _, _)| id));
        drops.extend(numbers.into_values().map(|(id, _, _)| id));
        drops.extend(labels.into_values().map(|(id, _)| id));
        drops.sort_unstable();
        self.meshes.images.extract_if(.., |image| !image.used).map(|image| image.id).collect()
    }

    /// Hold a vertex buffer in place of an old one. Returns its name and its room.
    fn vertices<const N: usize>(
        &mut self,
        old: Option<(u32, usize, Vec<[u32; N]>)>,
        rows: &[[u32; N]],
    ) -> (u32, usize) {
        vertex_buffer(&mut self.out, &mut self.meshes.next, &mut self.creates, &mut self.drops, old, rows)
    }

    /// Hold the rows of a tile of buildings.
    fn rows(&mut self, slot: (Key, Rows), rows: Surface, patch: Option<SurfacePatch>) -> u32 {
        let old = self.old.buildings.remove(&slot);
        let held =
            write_rows(&mut self.out, &mut self.meshes.next, &mut self.creates, &mut self.drops, old, rows, patch);
        let id = held.0;
        self.meshes.buildings.insert(slot, held);
        id
    }

    /// Hold the numbers of a layer's paint.
    fn numbers(&mut self, layer: usize, numbers: Vec<[u32; 1]>) -> u32 {
        let old = self.old.numbers.remove(&layer);
        let (id, cap) = self.vertices(old, &numbers);
        self.meshes.numbers.insert(layer, (id, cap, numbers));
        id
    }

    /// Use a texture, and send it if the executor does not hold it.
    fn image(&mut self, pixels: &Pixels) -> u32 {
        if let Some(image) = self.meshes.images.iter_mut().find(|image| image.pixels.same(pixels)) {
            image.used = true;
            return image.id;
        }
        let id = self.next_id();
        let upload = pixels.upload();
        let (width, height, _) = upload.read();
        let start = self.out.len();
        self.out.run(Run::Pixels(upload));
        let mips = matches!(pixels, Pixels::Mipped(_));
        self.images.push(header::Image { image: id, start, width, height, mips });
        self.meshes.images.push(Image { id, pixels: pixels.clone(), used: true });
        id
    }

    /// The color of the ground below all layers. That of a style has the color of the background, and that of a host
    /// its own.
    fn base(&self, clear: [u8; 4]) -> Option<[f32; 4]> {
        let of_style = self.meshes.host_grid.is_none() && self.meshes.grid.is_some();
        of_style.then(|| clear.map(|v| f32::from(v) / 255.))
    }

    fn globe(&mut self, scene: &Scene, color: [f32; 4]) {
        let (ctx, globe) = (scene.ctx, scene.globe());
        let mut draw = json!({"kind":"globe","mesh":0,"clip":scene.clip,"mark":self.mark,"pieces":[],"color":color});
        // What a tilted camera shows of a transition ends where the fog does, which has the same tiles.
        if globe.tilted() && (f64::MIN_POSITIVE..1.).contains(&globe.globeness) {
            for tile in globe.ground() {
                let mut draw = draw.clone();
                let (mut numbers, turn, mut to_screen) = on_tiles(&mut draw, ctx, globe, (tile, [1, 1]));
                self.draws.push(Draw::Other(draw.clone()));
                // The part of the tile that is at the other end of the flat map.
                if globe.other_side(&mut numbers, turn, &mut to_screen) {
                    draw["toScreen"] = json!(to_screen);
                    draw["globe"] = json!(numbers.as_slice());
                    self.draws.push(Draw::Other(draw));
                }
            }
        } else {
            on_whole_globe(&mut draw, ctx, globe);
            self.draws.push(Draw::Other(draw));
        }
    }

    fn sheets(&mut self, scene: &Scene, parts: Vec<Sheeted>) {
        for Sheeted { turn, to_screen, globe, fill } in parts {
            let (kind, color, repeat) = match fill {
                Ok((image, offset, along)) => {
                    ("sheets", image, Some(header::SheetRepeat { offset: offset.map(f64::from), along }))
                }
                Err(color) => ("world", color, None),
            };
            self.draws.push(Draw::Sheet {
                kind,
                mesh: 0,
                clip: scene.clip,
                to_screen,
                turn,
                mark: 0,
                pieces: [],
                sheet: self.sheet,
                color: color.map(f64::from),
                repeat,
                owner: scene.world_owner,
                globe: globe.map(Numbers::boxed),
            });
        }
    }

    fn heatmap(&mut self, scene: &Scene, layer: usize, heat: Heat) {
        let Heat { numbers, spans, shift, pieces, cache, .. } = heat;
        if let Some(cache) = cache {
            self.meshes.heatmaps.insert(layer, cache);
        }
        let id = self.numbers(layer, numbers);
        let mut draw = json!({"kind":"heatmap","owner":scene.world_owner,"mesh":id,"clip":scene.clip,"toScreen":[1,1,0,0],"mark":0,"pieces":pieces,"spans":spans,"spanShift":shift});
        if let Some(tilt) = scene.span_tilt {
            draw["spanTilt"] = json!(tilt);
        }
        if let Some(globe) = scene.ctx.globe.filter(|globe| !globe.covers_view) {
            on_whole_globe(&mut draw, scene.ctx, globe);
        }
        self.draws.push(Draw::Other(draw));
    }

    fn pictures(
        &mut self,
        scene: &Scene,
        layer: usize,
        kind: &'static str,
        pictures: Vec<(Option<[usize; 2]>, Picture)>,
        numbers: Vec<f32>,
    ) {
        let rows: Vec<[u32; 5]> = pictures.iter().flat_map(|(_, p)| &p.vertices).map(|v| v.map(f32::to_bits)).collect();
        let old = self.old.pictures.remove(&layer);
        let (mesh, cap) = self.vertices(old, &rows);
        self.meshes.pictures.insert(layer, (mesh, cap, rows));
        let numbers = self.numbers(layer, numbers.into_iter().map(|v| [v.to_bits()]).collect());
        let mut first = 0;
        for (owner, picture) in pictures {
            // Those of samples follow the others.
            let owner = owner.map(|[i, n]| [if scene.projected { i + scene.covers } else { i }, n]);
            let image = self.image(&picture.pixels);
            let under = picture.under.map(|under| Under {
                image: self.image(&under.pixels),
                nearest: under.nearest,
                place: under.place.map(f64::from),
            });
            let count = picture.vertices.len();
            let (turn, to_screen) = picture.flat.unwrap_or(([1., 0.], [1., 1., 0., 0.]));
            self.draws.push(Draw::Picture {
                kind,
                mesh,
                clip: scene.clip,
                to_screen,
                mark: 0,
                turn,
                owner,
                pieces: [[first, count]],
                globe: picture.globe.map(Numbers::boxed),
                picture: header::Picture {
                    image,
                    direct: scene.projected,
                    numbers,
                    nearest: picture.nearest,
                    place: picture.place.map(f64::from),
                    under,
                },
            });
            first += count;
        }
    }

    fn circles(&mut self, scene: &Scene, layer: usize, rows: Vec<CircleRow>, upright: bool) {
        let old = self.old.circles.remove(&layer);
        let (id, cap) = self.vertices(old, &rows);
        let clip = if upright { scene.view_clip } else { scene.clip };
        self.draws.push(Draw::Other(json!({"kind":"circle","mesh":id,"clip":clip,"toScreen":[1,1,0,0],"mark":0,"pieces":[[0,rows.len()]],"upright":upright})));
        self.meshes.circles.insert(layer, (id, cap, rows));
    }

    #[cfg(feature = "custom-layers")]
    fn quads(&mut self, scene: &Scene, layer: usize, rows: Vec<QuadRow>) {
        let old = self.old.quads.remove(&layer);
        let (id, cap) = self.vertices(old, &rows);
        self.draws.push(Draw::Other(
            json!({"kind":"quad","mesh":id,"clip":scene.clip,"toScreen":[1,1,0,0],"mark":0,"pieces":[[0,rows.len()]]}),
        ));
        self.meshes.quads.insert(layer, (id, cap, rows));
    }

    fn grid(&mut self, scene: &Scene, level: usize, view: Option<camera::GridView>) {
        let grid = if level == 0 { self.meshes.grid.as_ref() } else { self.meshes.far.as_ref().map(|far| &far.0) };
        let grid = Arc::clone(grid.expect("the grid of the view"));
        let (id, sent) = match self.old.grids[level].take_if(|(_, shape)| *shape == grid.shape()) {
            Some((id, _)) => (id, self.meshes.sent_grid[level].take()),
            None => (self.create_grid(&grid), None),
        };
        let out = &mut self.out;
        let update = match &sent {
            Some(sent) if Arc::ptr_eq(sent, &grid) => None,
            Some(sent) => grid.changes(sent),
            None => Some(camera::GridPatch::full(grid.size)),
        };
        if let (Some(sent), Some(true)) = (&sent, update.as_ref().map(camera::GridPatch::tall)) {
            // Around the ground of a style, only the border changes when the distance comes or goes.
            let all =
                |grid: &camera::HeightField| [grid.vertices(0..grid.size[0] * grid.size[1]), grid.poles()].concat();
            update_records(out, id, "vertex", &all(sent), &all(&grid));
        } else if let Some(update) = update {
            update.vertex_ranges(grid.size, |range| {
                out.owned_words(id, "vertex", range.start * 4, grid.vertices(range).into_flattened());
            });
            let poles = grid.poles();
            if !poles.is_empty() {
                let start = grid.size[0] * grid.size[1] * 4;
                out.owned_words(id, "vertex", start, poles.into_flattened());
            }
        }
        let pieces = match (scene.bent, view) {
            (_, Some(view)) => view.pieces(&grid),
            (Some(bent), _) => bent.pieces(level),
            _ => Vec::new(),
        };
        self.meshes.grid_mesh[level] = Some((id, grid.shape()));
        self.meshes.sent_grid[level] = Some(grid);
        self.draws.push(Draw::Other(
            json!({"kind":"terrain","mesh":id,"clip":scene.clip,"toScreen":[1,1,0,0],"base":self.base(scene.clear),
            "mark":0,"pieces":pieces,"grid":view.map(camera::GridView::uniforms),"bent":scene.bent.is_some()}),
        ));
    }

    /// Create the mesh of a ground, with its triangles but without its vertices.
    fn create_grid(&mut self, grid: &camera::HeightField) -> u32 {
        let id = self.next_id();
        let count = grid.index_count();
        // Triangle lists can use every u16 index, including 65535.
        let index16 = grid.vertex_count() <= usize::from(u16::MAX) + 1;
        self.creates.push(Create::Mesh {
            mesh: id,
            vertex: grid.vertex_count() * 16,
            index: if index16 { count.div_ceil(2) * 4 } else { count * 4 },
            index16,
            class: 0,
            modes: None,
            packed: None,
            shades: Vec::new(),
        });
        let indices = grid.indices();
        if index16 {
            self.out.words_u16(id, "index", 0, &indices);
        } else {
            self.out.owned_words(id, "index", 0, indices);
        }
        id
    }

    fn buildings(&mut self, scene: &Scene, key: Key, buildings: Buildings) {
        let Buildings { rows, view, ground, wall, patch, pattern } = buildings;
        let key_of_rows = (ground.as_ref().map_or(key.0, |g| g.layer), key.1);
        let count = rows.len();
        let what = if ground.is_some() { Rows::Effects } else { Rows::Faces };
        let id = self.rows((key_of_rows, what), rows, patch);
        let kind = match key.0 {
            TERRAIN => "terrain",
            _ if ground.is_some() => "effects",
            _ => "extrusion",
        };
        let mut draw = json!({"kind":kind,"mesh":id,"clip":scene.clip,"toScreen":[1,1,0,0],"mark":building_mark(key.0),"pieces":[[0,count]]});
        if let Some(pattern) = pattern {
            let Patterned { rows, patch, view: PatternView { corner, along, rise } } = *pattern;
            let mesh = self.rows((key_of_rows, Rows::Patterns), rows, patch);
            let corner = corner.map(f64::from);
            draw["pattern"] = json!({"mesh":mesh,"corner":corner,"along":along,"rise":rise});
            draw["sheet"] = json!(self.sheet);
        }
        if key.0 == TERRAIN {
            draw["base"] = json!(self.base(scene.clear));
        }
        if let Some(view) = view {
            let light = (scene.light)();
            draw["rotation"] = json!(view.rotation);
            if let Some(bend) = view.bend {
                draw["bend"] = json!(bend.as_flattened());
            }
            if let Some(Ground { contacts, ao: [ao, radius], .. }) = ground {
                // Lengths on the ground in units of the tile.
                draw["contacts"] = json!(contacts);
                draw["ao"] = json!([ao, radius * view.meter]);
                draw["shadow"] = json!(light.shadow);
                draw["sun"] = json!(light.sun().map(|v| v * view.meter));
                if scene.ctx.globe.is_some() {
                    draw["tilt"] = json!(scene.tilt);
                }
            } else {
                let (dir, ambient, direct) = light.uniforms();
                draw["heights"] = json!([view.focus, view.scale]);
                draw["perspective"] = json!(scene.tilt);
                draw["light"] = json!({
                    "dir": dir,
                    "ambient": [ambient[0], ambient[1], ambient[2], wall[0]],
                    "direct": [direct[0], direct[1], direct[2], wall[1]],
                    "gradient": wall[2],
                    "explicitAmbient": light.explicit_ambient,
                });
            }
        }
        self.draws.push(Draw::Other(draw));
    }

    fn globe_buildings(&mut self, scene: &Scene, key: Key, buildings: GlobeBuildings) {
        let GlobeBuildings { tile, place, rows, patterns } = buildings;
        let old = self.old.globe_buildings.remove(&key);
        let (id, cap) = self.vertices(old, &rows);
        let pattern = patterns.map(|patterns| header::GlobePattern {
            mesh: self.rows((key, Rows::Patterns), Surface::new(patterns.into()), None),
        });
        let light = (scene.light)();
        let ([dx, dy, dz, intensity], [r, g, b], direct) = light.uniforms();
        let direction = [dx, dy, dz].map(f64::from);
        self.draws.push(Draw::GlobeBuilding {
            kind: "extrusion",
            mesh: id,
            clip: scene.clip,
            to_screen: place.to_screen,
            turn: place.turn,
            mark: building_mark(key.0),
            pieces: [[0, rows.len()]],
            globe: Numbers::boxed(place.numbers),
            globe_light: header::GlobeLight {
                explicit_ambient: light.explicit_ambient,
                ambient: [r, g, b, intensity].map(f64::from),
                direct: direct.map(f64::from),
                on_globe: scene.globe().in_tile(&tile, direction),
                on_map: direction,
            },
            sheet: if pattern.is_some() { self.sheet } else { None },
            pattern,
        });
        self.meshes.globe_buildings.insert(key, (id, cap, rows));
    }

    fn labels(&mut self, scene: &Scene, key: Key, labels: &TileLabels) {
        let nth = (0..).find(|&n| !self.meshes.labels.contains_key(&(key, labels.is_text, n)));
        let key = (key, labels.is_text, nth.expect("a free number"));
        let before = self.old.labels.remove(&key);
        let new = HeldLabels::arrange(labels, before.as_ref().map(|(_, held)| held));
        let (id, held) = match before {
            // Buffers of another size are new ones, which leave the old frame alone.
            Some((id, held)) if held.capacity == new.capacity => (id, Some(held)),
            before => {
                self.drops.extend(before.map(|(id, _)| id));
                let id = self.next_id();
                let [instance, record, paint] = new.capacity;
                self.creates.push(Create::Label {
                    mesh: id,
                    label: LabelBuffers { instance: instance * 8, record: record * 24, paint: paint * 24 },
                });
                (id, None)
            }
        };
        let (out, old) = (&mut self.out, held.as_ref());
        update_records(out, id, "instance", old.map_or(&[], |h| &h.instances), &new.instances);
        update_records(out, id, "record", old.map_or(&[], |h| &h.records), &new.records);
        update_records(out, id, "paint", old.map_or(&[], |h| &h.paints), &new.paints);
        let globe = labels.globe.as_ref();
        for &[halo, fill] in &labels.passes {
            self.draws.push(Draw::Label {
                mesh: id,
                kind: "label",
                pieces: [[0, new.instances.len()]],
                clip: if labels.upright { scene.view_clip } else { scene.clip },
                to_screen: labels.to_screen,
                mark: 0,
                upright: labels.upright,
                globe: globe.map(|g| Numbers::boxed(g.0)),
                turn: globe.map(|g| g.1),
                label: header::Label {
                    sheet: self.sheet,
                    gamma: labels.gamma.into(),
                    linear: labels.linear,
                    halo,
                    fill,
                    axes: labels.axes,
                },
            });
        }
        self.meshes.labels.insert(key, (id, new));
    }

    /// Circles that stand on the ground.
    fn lifted(&mut self, scene: &Scene, key: Key, mut shapes: TileShapes, shrinks: bool) {
        let [near, far] = self.meshes.grid_mesh.map(|mesh| mesh.map(|(id, _)| id));
        // Those of a globe are in the header.
        let numbers = match scene.relief.and_then(Warp::relief) {
            Some(Relief::Flat(flat)) => flat.numbers().to_vec(),
            _ => Vec::new(),
        };
        let lift = header::Lift { near, far, numbers: Numbers(numbers) };
        (shapes.clip, shapes.on_ground) = (scene.view_clip, Some([false, shrinks]));
        self.shapes(scene, key, None, shapes, Some(lift));
    }

    fn shapes(
        &mut self,
        scene: &Scene,
        key: Key,
        owner: Option<[usize; 2]>,
        shapes: TileShapes,
        lift: Option<header::Lift>,
    ) {
        let before = self.old.live.remove(&key);
        let (id, held) = match shapes.geometry {
            Geometry::Slots(slots, layout) => {
                let (id, mut held) = before.expect("slots change in a held tile");
                (held.layout, held.revision) = (layout, shapes.revision);
                self.edit_mesh(id, &mut held, slots, shapes.channels, shapes.stride);
                (id, held)
            }
            Geometry::All(mesh, hashes, layout) => {
                let known = |k: usize| before.as_ref().and_then(|b| b.1.channels.get(k));
                let held = HeldTile {
                    projected: shapes.projected,
                    kind: shapes.kind,
                    grid: shapes.grid,
                    revision: shapes.revision,
                    layout,
                    hashes,
                    channels: (0..)
                        .zip(shapes.channels)
                        .map(|(k, (inputs, new, packed))| complete(inputs, new, packed, known(k)))
                        .collect(),
                };
                // A new mesh leaves frames that still use the old one alone.
                self.drops.extend(before.map(|(id, _)| id));
                (self.create_mesh(mesh, &held, shapes.stride, shapes.indexed), held)
            }
        };
        // An interior leaves its mark, and an outline avoids it.
        let outside = shapes.outline == Outline::Outside;
        let (interior, avoid) = if outside { (self.mark, self.mark) } else { (0, NO_MARK) };
        let repeat = shapes.repeat.as_ref().map(|repeat| match *repeat {
            Repeat::Fill { offset, along, outlined } => {
                header::Repeat::Fill { offset: offset.map(f64::from), along, outlined }
            }
            Repeat::Line { along, offset, soft, dash, gradient, .. } => header::Repeat::Line {
                along,
                shift: offset,
                soft,
                dash: dash.map(|v| v.map(f64::from)),
                gradient: gradient.map(|v| v.map(f64::from)),
            },
        });
        let (kind, outline) = match shapes.repeat {
            Some(Repeat::Fill { .. }) if scene.projected => ("projectedFillPattern", "projectedOutlinePattern"),
            Some(Repeat::Fill { .. }) => ("fillPattern", "outlinePattern"),
            Some(Repeat::Line { pattern: true, .. }) => ("linePattern", ""),
            _ => (shapes.kind, "outline"),
        };
        let sheet = self.sheet;
        let draw = |kind, pieces, mark, inside: bool, lift: Option<header::Lift>| Draw::Shapes {
            mesh: id,
            kind,
            pieces,
            clip: shapes.clip,
            to_screen: shapes.to_screen,
            anchor: shapes.anchor,
            mark,
            turn: shapes.turn,
            owner,
            globe: shapes.globe.map(Numbers::boxed),
            repeat: repeat.clone(),
            sheet: repeat.as_ref().map(|_| sheet),
            on_ground: shapes.on_ground.filter(|_| inside).map(|v| v.map(u8::from)),
            upright: lift.as_ref().map(|_| true),
            lift,
            intensity: shapes.intensity.filter(|_| inside).map(f64::from),
        };
        self.draws.push(draw(kind, held.layout.pieces(usize::from(shapes.indexed)), interior, true, lift));
        if shapes.outline != Outline::None {
            self.outlines.push(draw(outline, held.layout.pieces(0), avoid, false, None));
        }
        self.meshes.live.insert(key, (id, held));
    }

    /// Write the slots and the paint of a tile that differ.
    fn edit_mesh(
        &mut self,
        id: u32,
        held: &mut HeldTile,
        slots: Vec<Replaced>,
        channels: Vec<(PaintInputs, Shades, bool)>,
        stride: usize,
    ) {
        for Replaced { slot, at, mesh, hash } in slots {
            let [vertices, indices] = at.map(|v| v as usize);
            self.out.words(id, "vertex", vertices * stride, &mesh.vertices);
            self.out.words(id, "index", indices, &mesh.indices);
            set(&mut held.hashes, slot, hash);
        }
        let slots = held.layout.slots;
        for (k, (held, (inputs, new, _packed))) in held.channels.iter_mut().zip(channels).enumerate() {
            update(&mut self.out, &mut self.resizes, (id, k), held, new, slots);
            held.inputs = inputs;
        }
    }

    /// Create the mesh of a tile with all of its paint.
    fn create_mesh(&mut self, mesh: render::gpu::Mesh, held: &HeldTile, stride: usize, indexed: bool) -> u32 {
        let id = self.next_id();
        let HeldTile { layout, channels, .. } = held;
        let [vertices, indices] = layout.capacity;
        let index16 = indexed && !layout.editable() && vertices <= 65535 && indices > 0;
        self.creates.push(Create::Mesh {
            mesh: id,
            vertex: vertices as usize * stride * 4,
            index: if index16 { (indices as usize).div_ceil(2) * 4 } else { indices as usize * 4 },
            index16,
            class: layout.slots * 4,
            modes: Some(channels.iter().map(|c| class_mode(&c.classes)).collect()),
            packed: Some(channels.iter().map(|c| c.packed).collect()),
            shades: channels.iter().map(|c| c.shades.len() * if c.packed { 4 } else { 16 }).collect(),
        });
        let out = &mut self.out;
        out.owned_words(id, "vertex", 0, mesh.vertices);
        if index16 {
            out.words_u16(id, "index", 0, &mesh.indices);
        } else {
            out.owned_words(id, "index", 0, mesh.indices);
        }
        for (k, channel) in channels.iter().enumerate() {
            if class_mode(&channel.classes) == CLASS_INDEXED {
                let classes = &channel.classes.as_ref().expect("indexed classes").1;
                out.words(id, CLASS[k], 0, classes);
            }
            out.shades(id, k, 0, &channel.shades, channel.packed);
        }
        id
    }
}

/// Let a draw cover the globe, or the ground that a tilted flat map shows, and nothing beside it.
fn on_whole_globe(draw: &mut J, ctx: &render::Ctx, globe: &render::globe::GlobeCamera) {
    if globe.globeness == 0. {
        on_tiles(draw, ctx, globe, globe.sheet());
        return;
    }
    if let Some(cells) = globe.outline_cells() {
        on_tiles(draw, ctx, globe, (render::dummy_tile(), [1, 1]));
        draw["globe"][render::globe::CELLS] = json!(cells);
        return;
    }
    let (numbers, turn, to_screen) = globe.world();
    draw["toScreen"] = json!(to_screen);
    draw["turn"] = json!(turn);
    draw["globe"] = json!(numbers.as_slice());
    // Elsewhere the outline of a whole globe is that of a sphere, whatever the cells are.
    draw["disk"] = json!(i64::from(globe.globeness == 1.));
}

/// Let a draw cover `columns` by `rows` tiles from the first one on. Returns where that is.
fn on_tiles(
    draw: &mut J,
    ctx: &render::Ctx,
    globe: &render::globe::GlobeCamera,
    (first, [columns, rows]): (RenderTile, [i64; 2]),
) -> ([f32; render::globe::NUMBERS], [f64; 2], [f64; 4]) {
    let (turn, to_screen) = render::gpu::placement(ctx, &first, [0.; 2]);
    draw["toScreen"] = json!(to_screen);
    draw["turn"] = json!(turn);
    let numbers = globe.numbers(&first, [0.; 2]);
    draw["globe"] = json!(numbers.as_slice());
    // Less than zero is how many tiles the shader draws as one.
    draw["disk"] = json!(-(columns.min(4095) + 4096 * rows));
    (numbers, turn, to_screen)
}
