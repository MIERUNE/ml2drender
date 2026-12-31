//! Pick the same surface that won the layer's depth test. The index holds
//! immutable tile geometry and the camera of the displayed frame.
use super::{Bounds, BucketFeature, Error, FeatureIndex, LayerIndex, Record, TileFeatures, tile::overlaps};
use crate::gpu::{
    Surface,
    camera::{Drape, GridView, HeightField, Tilt},
};
use crate::hash::HashMap;
use std::{ops::Range, sync::Arc};

type Triangle = [[f32; 3]; 3];
type Extent = [[f32; 3]; 2];

/// Immutable records in draw order. A frame can outlive the mesh and
/// can be queried on another thread.
pub(crate) struct BuildingTile {
    base: Arc<BuildingBase>,
    changes: HashMap<usize, (Arc<Record>, Extent)>,
}

struct BuildingBase {
    records: Vec<Record>,
    extents: Vec<Extent>,
    tree: Option<Tree>,
}

pub(super) struct Placement {
    tile: Arc<BuildingTile>,
    surface: Surface,
    tilt: Option<Tilt>,
}

type Building<'a> = (&'a BucketFeature, Range<usize>, Extent);

impl BuildingTile {
    pub(crate) fn new<'a>(tf: &TileFeatures, wire_id: bool, buildings: impl Iterator<Item = Building<'a>>) -> Self {
        let (records, extents): (Vec<_>, Vec<_>) =
            buildings.map(|(feature, rows, extent)| (Record::new(tf, feature, wire_id, rows), extent)).unzip();
        let tree = (records.len() > LEAF).then(|| Tree::new(&extents));
        Self { base: Arc::new(BuildingBase { records, extents, tree }), changes: HashMap::default() }
    }

    // A partial upload preserves every range. Nonempty ranges start at
    // distinct offsets in paint order, even with clipped copies in between.
    pub(crate) fn patched<'a>(
        &self,
        tf: &TileFeatures,
        wire_id: bool,
        buildings: impl Iterator<Item = Building<'a>>,
    ) -> Option<Self> {
        let mut changes = self.changes.clone();
        for (feature, rows, extent) in buildings {
            let id = self.base.records.binary_search_by_key(&rows.start, |r| r.shapes.start).ok()?;
            debug_assert_eq!(self.base.records[id].shapes, rows);
            changes.insert(id, (Arc::new(Record::new(tf, feature, wire_id, rows)), extent));
            if changes.len() > crate::retained::MAX_QUERY_DELTA {
                return None;
            }
        }
        Some(Self { base: self.base.clone(), changes })
    }

    fn record(&self, id: usize) -> &Record {
        self.changes.get(&id).map_or(&self.base.records[id], |(record, _)| record)
    }
}

// A balanced hierarchy over the tile's 3D boxes. Split by the longer
// horizontal axis, keeping heights in metres for perspective projection.
struct Tree {
    order: Vec<usize>,
    boxes: Vec<Extent>,
}

const LEAF: usize = 8;

impl Tree {
    fn new(extents: &[Extent]) -> Self {
        let mut order: Vec<_> = (0..extents.len()).collect();
        let leaves = extents.len().div_ceil(LEAF).next_power_of_two();
        let mut boxes = vec![[[0.; 3]; 2]; 2 * leaves];
        Self::build(extents, &mut order, &mut boxes, 1);
        Self { order, boxes }
    }

    fn build(extents: &[Extent], order: &mut [usize], boxes: &mut [Extent], node: usize) {
        let [mut lo, mut hi] = extents[order[0]];
        for &i in &order[1..] {
            let [a, b] = extents[i];
            for k in 0..3 {
                lo[k] = lo[k].min(a[k]);
                hi[k] = hi[k].max(b[k]);
            }
        }
        boxes[node] = [lo, hi];
        if order.len() > LEAF {
            let axis = usize::from(hi[1] - lo[1] > hi[0] - lo[0]);
            let center = |i: &usize| extents[*i][0][axis] + extents[*i][1][axis];
            let mid = order.len() / 2;
            order.select_nth_unstable_by(mid, |a, b| center(a).total_cmp(&center(b)));
            let (left, right) = order.split_at_mut(mid);
            Self::build(extents, left, boxes, node * 2);
            Self::build(extents, right, boxes, node * 2 + 1);
        }
    }

    fn any(
        &self,
        order: &[usize],
        node: usize,
        overlaps: &impl Fn(Extent) -> bool,
        test: &mut impl FnMut(usize) -> bool,
    ) -> bool {
        if !overlaps(self.boxes[node]) {
            return false;
        }
        if order.len() <= LEAF {
            return order.iter().copied().any(test);
        }
        let (left, right) = order.split_at(order.len() / 2);
        self.any(left, node * 2, overlaps, test) || self.any(right, node * 2 + 1, overlaps, test)
    }
}

// Read the projected position, ignoring the packed color or terrain lighting.
fn triangles(rows: &[[u32; 4]]) -> impl Iterator<Item = Triangle> {
    crate::gpu::extrusion_triangles(rows).map(|tri| tri.map(|v| [v[0], v[1], v[2]].map(f32::from_bits)))
}

pub(super) enum Terrain {
    /// The near one and that of the distance.
    Grids(Vec<(Arc<HeightField>, GridView)>),
    Projected(Vec<Triangle>),
}

impl FeatureIndex {
    pub(crate) fn terrain(&mut self, words: &[[u32; 4]], drape: Option<Drape>) {
        self.drape = drape;
        let triangles =
            words.as_chunks::<3>().0.iter().map(|tri| tri.map(|v| [v[0], v[1], v[2]].map(f32::from_bits))).collect();
        self.terrain = Some(Terrain::Projected(triangles));
    }

    pub(crate) fn grid_terrain(&mut self, grids: Vec<(Arc<HeightField>, GridView)>, drape: Option<Drape>) {
        self.drape = drape;
        self.terrain = Some(Terrain::Grids(grids));
    }

    pub(crate) fn terrain_depth(&self, bounds: Bounds) -> Option<f64> {
        match self.terrain.as_ref()? {
            Terrain::Grids(grids) => {
                grids.iter().filter_map(|(grid, view)| view.depth(grid, [bounds[0], bounds[1]])).min_by(f64::total_cmp)
            }
            Terrain::Projected(tris) => {
                tris.iter().filter_map(|&tri| depth(tri, bounds[0], bounds[1])).min_by(f64::total_cmp)
            }
        }
    }

    // Decide visibility before applying query filters. A hidden building never
    // becomes clickable just because the caller excludes the nearer layer.
    pub(super) fn visible_building(&self, bounds: Bounds, ground: Option<f64>) -> Option<(usize, &Record)> {
        let (layer, record, z) = self
            .layers
            .iter()
            .enumerate()
            .filter(|(_, l)| l.info.kind == "fill-extrusion")
            .filter_map(|(i, l)| l.front_building(bounds).map(|(record, z)| (i, record, z)))
            .min_by(|a, b| a.2.total_cmp(&b.2))?;
        if ground.is_some_and(|d| d < z) {
            return None;
        }
        Some((layer, record))
    }
    pub(crate) fn buildings(&mut self, surface: &Surface, tile: &Arc<BuildingTile>, tilt: Option<Tilt>) {
        // A tile can be visible with all its buildings outside the viewport.
        // Preserve empty layers without retaining the entire tile in that frame.
        let placement = Placement { surface: surface.clone(), tile: tile.clone(), tilt };
        if placement.any_candidate(self.clip, |_| true) {
            self.active().buildings.push(placement);
        }
    }
}

fn depth(tri: Triangle, x: f64, y: f64) -> Option<f64> {
    let [[ax, ay, az], [bx, by, bz], [cx, cy, cz]] = tri.map(|p| p.map(f64::from));
    let det = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
    let b = ((x - ax) * (cy - ay) - (y - ay) * (cx - ax)) / det;
    let c = ((bx - ax) * (y - ay) - (by - ay) * (x - ax)) / det;
    (b >= 0. && c >= 0. && b + c <= 1.).then_some(az + (bz - az) * b + (cz - az) * c)
}

impl Placement {
    fn any_candidate(&self, bounds: Bounds, mut test: impl FnMut(usize) -> bool) -> bool {
        let overlaps = |extent: Extent| {
            let [lo, hi] = extent;
            let screen = match self.tilt {
                Some(p) => p.bounds(extent),
                None => [lo[0], lo[1], hi[0], hi[1]].map(f64::from),
            };
            overlaps(screen, bounds)
        };
        let tile = &self.tile;
        // A moved building can lie outside its original subtree. Test
        // replacements separately, preserving IDs for depth and order.
        let base = &tile.base;
        let mut check = |id: usize| overlaps(base.extents[id]) && !tile.changes.contains_key(&id) && test(id);
        let found = match &base.tree {
            Some(tree) => tree.any(&tree.order, 1, &overlaps, &mut check),
            None => (0..base.records.len()).any(check),
        };
        found || tile.changes.iter().any(|(&id, (_, extent))| overlaps(*extent) && test(id))
    }

    fn candidates(&self, bounds: Bounds, mut visit: impl FnMut(usize)) {
        self.any_candidate(bounds, |id| {
            visit(id);
            false
        });
    }

    fn triangles(&self, id: usize) -> impl Iterator<Item = Triangle> {
        triangles(self.surface.section(&self.tile.record(id).shapes)).flat_map(|tri| {
            // At most two triangles survive clipping against the near plane.
            let mut pair = [tri, tri];
            let mut count = 0;
            if let Some(tilt) = self.tilt {
                tilt.clip(tri, |p| {
                    pair[count / 3][count % 3] = p;
                    count += 1;
                });
            } else {
                count = 3;
            }
            pair.into_iter().take(count / 3)
        })
    }

    pub(super) fn query_box(
        &self,
        bounds: Bounds,
        mut emit: impl FnMut(&Record) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut hits = Vec::new();
        self.candidates(bounds, |id| {
            if self.intersects(id, bounds) {
                hits.push(id);
            }
        });
        // Reverse paint order, including for duplicate features across wraps.
        hits.sort_unstable();
        for id in hits.into_iter().rev() {
            emit(self.tile.record(id))?;
        }
        Ok(())
    }

    fn intersects(&self, id: usize, [x, y, r, b]: Bounds) -> bool {
        // Separating axes of the box and of each triangle.
        self.triangles(id).any(|tri| {
            let p = tri.map(|[x, y, _]| [f64::from(x), f64::from(y)]);
            let edge = |i: usize| {
                let [x, y] = p[i];
                let [u, v] = p[(i + 1) % 3];
                [y - v, u - x]
            };
            [[1., 0.], [0., 1.], edge(0), edge(1), edge(2)].into_iter().all(|[u, v]| {
                let m = (x + r) * 0.5 * u + (y + b) * 0.5 * v;
                let radius = (r - x) * 0.5 * u.abs() + (b - y) * 0.5 * v.abs();
                let proj = p.map(|[x, y]| x * u + y * v - m);
                proj.iter().any(|&f| f <= radius) && proj.iter().any(|&f| f >= -radius)
            })
        })
    }
}

impl LayerIndex {
    #[cfg(test)]
    pub(crate) fn building_base(&self) -> *const () {
        Arc::as_ptr(&self.buildings[0].tile.base).cast()
    }

    #[cfg(test)]
    pub(crate) fn has_building_changes(&self) -> bool {
        self.buildings.iter().any(|p| !p.tile.changes.is_empty())
    }

    fn front_building(&self, bounds: Bounds) -> Option<(&Record, f64)> {
        self.buildings
            .iter()
            .filter_map(|placement| {
                let mut best: Option<(usize, f64)> = None;
                placement.candidates(bounds, |id| {
                    let Some(z) = placement
                        .triangles(id)
                        .filter_map(|tri| depth(tri, bounds[0], bounds[1]))
                        .min_by(f64::total_cmp)
                    else {
                        return;
                    };
                    // The first draw wins depth ties, independent of tree traversal order.
                    if best.is_none_or(|(other, d)| z.total_cmp(&d).then(id.cmp(&other)).is_lt()) {
                        best = Some((id, z));
                    }
                });
                best.map(|(id, z)| (placement.tile.record(id), z))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
    }
}
