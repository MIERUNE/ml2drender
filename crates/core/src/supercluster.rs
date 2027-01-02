//! Point clustering for GeoJSON sources with `cluster: true`, ported from `@maplibre/geojson-vt`'s
//! `ClusterTileIndex` (supercluster) and `kdbush`, keeping their traversal orders, which decide
//! the order of features in a tile and the order `clusterProperties` are reduced in.

use crate::expression::js::{number_to_string as js_number_to_string, round as js_round};
use crate::expression::{EvalContext, Feature as VmFeature, Object, Value};
use crate::mvt::{Feature, GeomType, Layer};
use std::sync::Arc;

const SCALE: f64 = 1073741824.0; // 0x40000000
const MAX_INTEGER: f64 = 2147483647.0;

fn encode(c: f64) -> f64 {
    (c - 0.5) * SCALE
}

fn decode(v: f64) -> f64 {
    v / SCALE + 0.5
}

/// `KDBush` over Int32 coordinates.
struct KdBush {
    ids: Vec<u32>,
    coords: Vec<[i32; 2]>,
    node_size: usize,
}

impl KdBush {
    fn new(coords: Vec<[i32; 2]>, node_size: usize) -> KdBush {
        let n = coords.len();
        let mut t = KdBush { ids: (0..n as u32).collect(), coords, node_size };
        if n > 0 {
            t.sort(0, n - 1, 0);
        }
        t
    }

    fn sort(&mut self, left: usize, right: usize, axis: usize) {
        if right - left <= self.node_size {
            return;
        }
        let m = (left + right) >> 1;
        self.select(m, left, right, axis);
        if m > 0 {
            self.sort(left, m - 1, 1 - axis);
        }
        self.sort(m + 1, right, 1 - axis);
    }

    fn select(&mut self, k: usize, mut left: usize, mut right: usize, axis: usize) {
        let c = |t: &KdBush, i: usize| t.coords[i][axis];
        while right > left {
            if right - left > 600 {
                let n = (right - left + 1) as f64;
                let m = (k - left + 1) as f64;
                let z = n.ln();
                let s = 0.5 * (2.0 * z / 3.0).exp();
                let sd = 0.5 * (z * s * (n - s) / n).sqrt() * if m - n / 2.0 < 0.0 { -1.0 } else { 1.0 };
                let new_left = (left as f64).max((k as f64 - m * s / n + sd).floor()) as usize;
                let new_right = (right as f64).min((k as f64 + (n - m) * s / n + sd).floor()) as usize;
                self.select(k, new_left, new_right, axis);
            }
            let t = c(self, k);
            let (mut i, mut j) = (left as isize, right as isize);
            self.swap(left, k);
            if c(self, right) > t {
                self.swap(left, right);
            }
            while i < j {
                self.swap(i as usize, j as usize);
                i += 1;
                j -= 1;
                while c(self, i as usize) < t {
                    i += 1;
                }
                while c(self, j as usize) > t {
                    j -= 1;
                }
            }
            if c(self, left) == t {
                self.swap(left, j as usize);
            } else {
                j += 1;
                self.swap(j as usize, right);
            }
            if j as usize <= k {
                left = j as usize + 1;
            }
            if k <= j as usize {
                if j == 0 {
                    break;
                }
                right = j as usize - 1;
            }
        }
    }

    #[inline(always)]
    fn swap(&mut self, i: usize, j: usize) {
        self.ids.swap(i, j);
        self.coords.swap(i, j);
    }
}

/// Reuse the traversal stack and results for every point at a zoom level.
#[derive(Default)]
struct KdSearch {
    stack: Vec<(u32, u32, u8)>,
    ids: Vec<usize>,
}

impl KdSearch {
    /// Depth-first traversal of the kd nodes in kdbush's stack order.
    fn visit<const STOP_AT_PAIR: bool>(
        &mut self,
        kd: &KdBush,
        inside_node: impl Fn(f64, f64) -> bool,
        go_left: impl Fn(u8, f64, f64) -> bool,
        go_right: impl Fn(u8, f64, f64) -> bool,
    ) -> &[usize] {
        let Self { stack, ids: out } = self;
        out.clear();
        if kd.ids.is_empty() {
            return out;
        }
        stack.push((0, (kd.ids.len() - 1) as u32, 0));
        let coords = &kd.coords;
        let ids = &kd.ids;
        'search: while let Some((left, right, axis)) = stack.pop() {
            let (left, right) = (left as usize, right as usize);
            if right - left <= kd.node_size {
                for i in left..=right {
                    let [x, y] = coords[i];
                    if inside_node(x as f64, y as f64) {
                        out.push(ids[i] as usize);
                        if STOP_AT_PAIR && out.len() == 2 {
                            break 'search;
                        }
                    }
                }
                continue;
            }
            let m = (left + right) >> 1;
            let [x, y] = coords[m];
            let (xf, yf) = (x as f64, y as f64);
            if inside_node(xf, yf) {
                out.push(ids[m] as usize);
                if STOP_AT_PAIR && out.len() == 2 {
                    break;
                }
            }
            if go_left(axis, xf, yf) && m > left {
                stack.push((left as u32, (m - 1) as u32, 1 - axis));
            }
            if go_right(axis, xf, yf) {
                stack.push(((m + 1) as u32, right as u32, 1 - axis));
            }
        }
        stack.clear();
        out
    }

    fn range(&mut self, kd: &KdBush, min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> &[usize] {
        self.visit::<false>(
            kd,
            |x, y| x >= min_x && x <= max_x && y >= min_y && y <= max_y,
            |axis, x, y| if axis == 0 { min_x <= x } else { min_y <= y },
            |axis, x, y| if axis == 0 { max_x >= x } else { max_y >= y },
        )
    }

    fn within(&mut self, kd: &KdBush, qx: f64, qy: f64, r: f64) -> &[usize] {
        self.within_impl::<false>(kd, qx, qy, r)
    }

    /// The query point belongs to this tree, so two hits guarantee a neighbor.
    fn has_neighbor(&mut self, kd: &KdBush, [x, y]: [i32; 2], r: f64) -> bool {
        self.within_impl::<true>(kd, x as f64, y as f64, r).len() == 2
    }

    fn within_impl<const STOP_AT_PAIR: bool>(&mut self, kd: &KdBush, qx: f64, qy: f64, r: f64) -> &[usize] {
        let r2 = r * r;
        let (min_x, max_x) = (qx - r, qx + r);
        let (min_y, max_y) = (qy - r, qy + r);
        self.visit::<STOP_AT_PAIR>(
            kd,
            |x, y| {
                let (dx, dy) = (x - qx, y - qy);
                dx * dx + dy * dy <= r2
            },
            |axis, x, y| if axis == 0 { min_x <= x } else { min_y <= y },
            |axis, x, y| if axis == 0 { max_x >= x } else { max_y >= y },
        )
    }
}

/// An input point: unit-square position, id and properties.
pub struct Point {
    pub id: Option<Value>,
    pub xy: [f64; 2],
    pub props: Arc<Object>,
}

/// `clusterProperties`: per property, the map and reduce expressions.
/// Compiled `clusterProperties`, as parsed by the style VM.
pub type ClusterProperties = Arc<[crate::expression::source::ClusterProperty]>;

/// A GeoJSON Point feature returned by cluster inspection (`getClusterChildren` / `getClusterLeaves`).
#[derive(Debug, Clone)]
pub struct ClusterFeature {
    pub id: Option<Value>,
    pub coordinates: [f64; 2],
    pub properties: Arc<Object>,
}

#[derive(Clone)]
pub struct Options {
    pub max_zoom: u8,
    pub min_points: u32,
    /// In tile units of `extent`.
    pub radius: f64,
    pub extent: f64,
    pub generate_id: bool,
    pub identity: bool,
    pub promote_id: Option<String>,
    pub properties: ClusterProperties,
}

impl Options {
    fn search_radius(&self, zoom: usize) -> f64 {
        self.radius / (self.extent * 2f64.powi(zoom as i32)) * SCALE
    }
}

/// A point or cluster can survive many zooms but joins a parent only once.
struct Item {
    xy: [i32; 2],
    id: i64,
    parent_id: i64,
    num: usize,
    prop: Option<usize>,
}

/// Indices start with the valid points, followed by clusters in creation order.
/// Keep the arrays separate so the first merge doesn't double the point allocation.
struct Items {
    points: Vec<Item>,
    clusters: Vec<Item>,
}

impl Items {
    fn push_cluster(&mut self, cluster: Item) -> usize {
        let index = self.points.len() + self.clusters.len();
        self.clusters.push(cluster);
        index
    }

    fn set_parent(&mut self, index: usize, id: i64) {
        if index < self.points.len() {
            self.points[index].parent_id = id;
        } else {
            self.clusters[index - self.points.len()].parent_id = id;
        }
    }
}

impl std::ops::Index<usize> for Items {
    type Output = Item;

    fn index(&self, index: usize) -> &Item {
        self.points.get(index).unwrap_or_else(|| &self.clusters[index - self.points.len()])
    }
}

struct Tree {
    kd: KdBush,
    /// KDBush returns positions in this zoom's input order. These positions also
    /// determine the public cluster IDs, independent of the shared item indices.
    order: Vec<usize>,
}

impl Tree {
    fn new(order: Vec<usize>, items: &Items) -> Self {
        let coords = order.iter().map(|&i| items[i].xy).collect();
        Self { kd: KdBush::new(coords, 64), order }
    }
}

pub struct ClusterIndex {
    options: Options,
    points: Vec<Point>,
    items: Items,
    trees: Vec<Tree>,
    /// Tree index per zoom (0..=maxZoom+1).
    zoom_tree: Vec<usize>,
    cluster_props: Vec<Object>,
}

impl ClusterIndex {
    pub fn new(points: Vec<Point>, options: Options) -> ClusterIndex {
        let max_zoom = options.max_zoom as usize;
        let mut idx = ClusterIndex {
            options,
            items: Items { points: Vec::with_capacity(points.len()), clusters: Vec::new() },
            points,
            trees: Vec::new(),
            zoom_tree: vec![0; max_zoom + 2],
            cluster_props: Vec::new(),
        };
        let fits = |c: f64| encode(c).abs() < MAX_INTEGER;
        for (i, p) in idx.points.iter().enumerate() {
            if !fits(p.xy[0]) || !fits(p.xy[1]) {
                continue;
            }
            let xy = [js_round(encode(p.xy[0])) as i32, js_round(encode(p.xy[1])) as i32];
            idx.items.points.push(Item { xy, id: i as i64, parent_id: -1, num: 1, prop: None });
        }
        // Zoom levels share a tree when clustering changed nothing (`isSameAsTree`).
        let count = idx.items.points.len();
        let mut trees = vec![Tree::new((0..count).collect(), &idx.items)];
        let mut cur = 0;
        let mut search = KdSearch::default();
        let mut visited = vec![false; count];
        let mut remaining = max_zoom + 1;
        while remaining > 0 {
            let z = remaining - 1;
            let mut next = idx.cluster(&trees[cur], z, &mut search, &mut visited);
            if next == trees[cur].order {
                remaining = idx.first_isolated_zoom(&trees[cur].kd, z, &mut search);
            } else {
                if next.capacity() > next.len().saturating_mul(2) {
                    next.shrink_to_fit();
                }
                trees.push(Tree::new(next, &idx.items));
                cur = trees.len() - 1;
                remaining = z;
            }
            idx.zoom_tree[remaining..=z].fill(cur);
        }
        idx.trees = trees;
        // The source keeps the index.
        idx.points.shrink_to_fit();
        idx.items.clusters.shrink_to_fit();
        idx.cluster_props.shrink_to_fit();
        idx
    }

    /// The first zoom where every point sees only itself, or `end` if none below it.
    /// Even a pair below `min_points` can change the item order, so only skip isolated levels.
    fn first_isolated_zoom(&self, kd: &KdBush, end: usize, search: &mut KdSearch) -> usize {
        if end == 0 || kd.coords.len() < 2 {
            return 0;
        }
        let mut z = 0;
        let mut radius = self.options.search_radius(z);
        for &point in &kd.coords {
            // At smaller radii all earlier points are still isolated. Across the whole tree
            // we repeat at most one search per zoom.
            while search.has_neighbor(kd, point, radius) {
                z += 1;
                if z == end {
                    return end;
                }
                radius = self.options.search_radius(z);
            }
        }
        z
    }

    /// The mapped properties of a point (`options.map`), or a cluster's accumulated ones.
    fn map(&self, item: &Item, map_scans: &mut [crate::expression::ExpressionScan<'_>]) -> Object {
        if let Some(prop) = item.prop {
            return self.cluster_props[prop].clone();
        }
        let feature = VmFeature::from_properties(self.points[item.id as usize].props.clone());
        let ctx = EvalContext::new(&feature).with_supported_script(&crate::symbol::is_supported_script);
        self.options
            .properties
            .iter()
            .zip(map_scans.iter_mut())
            .map(|(p, scan)| (p.name.clone(), scan.evaluate(&ctx)))
            .collect()
    }

    fn cluster(&mut self, tree: &Tree, zoom: usize, search: &mut KdSearch, visited: &mut [bool]) -> Vec<usize> {
        let o = &self.options;
        let r = o.search_radius(zoom);
        let props_spec = &o.properties;
        let mut map_scans: Vec<_> = props_spec.iter().map(|p| p.map.scan()).collect();
        let mut reduce_scans: Vec<_> = props_spec.iter().map(|p| p.reduce.scan()).collect();
        let n_points = self.points.len() as i64;
        let mut next = Vec::with_capacity(tree.order.len().min(65536));
        visited[..tree.order.len()].fill(false);
        for (index, &item) in tree.order.iter().enumerate() {
            if visited[index] {
                continue;
            }
            visited[index] = true;
            let [cx, cy] = self.items[item].xy;
            let (x, y) = (cx as f64, cy as f64);
            let neighbors = search.within(&tree.kd, x, y, r);
            let origin = self.items[item].num;
            let mut num = origin;
            for &n in neighbors {
                if !visited[n] {
                    num += self.items[tree.order[n]].num;
                }
            }
            if num > origin && num >= o.min_points as usize {
                let (mut wx, mut wy) = (x * origin as f64, y * origin as f64);
                let mut props = (!props_spec.is_empty()).then(|| self.map(&self.items[item], &mut map_scans));
                let id = ((index as i64) << 5) + (zoom as i64 + 1) + n_points;
                self.items.set_parent(item, id);
                for &n in neighbors {
                    if visited[n] {
                        continue;
                    }
                    visited[n] = true;
                    let neighbor = tree.order[n];
                    self.items.set_parent(neighbor, id);
                    let n2 = self.items[neighbor].num as f64;
                    let [nx, ny] = self.items[neighbor].xy;
                    wx += nx as f64 * n2;
                    wy += ny as f64 * n2;
                    if let Some(acc) = &mut props {
                        let other = VmFeature::from_properties(self.map(&self.items[neighbor], &mut map_scans));
                        let mut ctx =
                            EvalContext::new(&other).with_supported_script(&crate::symbol::is_supported_script);
                        for (p, scan) in props_spec.iter().zip(reduce_scans.iter_mut()) {
                            ctx.accumulated = acc.get(&p.name).cloned();
                            acc.insert(p.name.clone(), scan.evaluate(&ctx));
                        }
                    }
                }
                let xy = [js_round(wx / num as f64) as i32, js_round(wy / num as f64) as i32];
                let prop = props.map(|p| {
                    self.cluster_props.push(p);
                    self.cluster_props.len() - 1
                });
                next.push(self.items.push_cluster(Item { xy, id, parent_id: -1, num, prop }));
            } else {
                next.push(item);
                if num > 1 {
                    for &n in neighbors {
                        if visited[n] {
                            continue;
                        }
                        visited[n] = true;
                        next.push(tree.order[n]);
                    }
                }
            }
        }
        next
    }

    /// `getTile`: clusters and points of tile `z/x/y`, wrapping only in Mercator.
    pub fn tile(&self, z: u8, x: u32, y: u32) -> Layer {
        let mut layer = Layer { name: String::new(), extent: self.options.extent as u32, features: vec![] };
        let tree = &self.trees[self.zoom_tree[(z as usize).min(self.options.max_zoom as usize + 1)]];
        let z2 = 2f64.powi(z as i32);
        let p = self.options.radius / self.options.extent;
        let (x, y) = (x as f64, y as f64);
        let (top, bottom) = (encode((y - p) / z2), encode((y + 1.0 + p) / z2));
        let mut search = KdSearch::default();
        let mut add_range = |left, right, tile_x| {
            let ids = search.range(&tree.kd, encode(left), top, encode(right), bottom);
            self.add(&mut layer, tree, ids, tile_x, y, z2);
        };
        add_range((x - p) / z2, (x + 1.0 + p) / z2, x);
        if !self.options.identity {
            if x == 0.0 {
                add_range(1.0 - p / z2, 1.0, z2);
            }
            if x == z2 - 1.0 {
                add_range(0.0, p / z2, -1.0);
            }
        }
        layer
    }

    fn cluster_properties(&self, d: &Item) -> Object {
        let mut props = d.prop.map(|i| self.cluster_props[i].clone()).unwrap_or_default();
        let count = d.num as f64;
        let abbrev = if count >= 10000.0 {
            Value::String(format!("{}k", js_number_to_string(js_round(count / 1000.0))).into())
        } else if count >= 1000.0 {
            Value::String(format!("{}k", js_number_to_string(js_round(count / 100.0) / 10.0)).into())
        } else {
            Value::Number(count)
        };
        props.insert("cluster".into(), Value::Bool(true));
        props.insert("cluster_id".into(), Value::Number(d.id as f64));
        props.insert("point_count".into(), Value::Number(count));
        props.insert("point_count_abbreviated".into(), abbrev);
        props
    }

    fn unproject(&self, x: f64, y: f64) -> [f64; 2] {
        if self.options.identity {
            [180.0 * x - 90.0, 90.0 - 180.0 * y]
        } else {
            [360.0 * x - 180.0, crate::tile::mercator_lat(y)]
        }
    }

    fn feature_for_item(&self, i: usize) -> ClusterFeature {
        let d = &self.items[i];
        let (props, px, py, mut id) = if d.num > 1 {
            let [cx, cy] = d.xy;
            (
                Arc::new(self.cluster_properties(d)),
                decode(cx as f64),
                decode(cy as f64),
                Some(Value::Number(d.id as f64)),
            )
        } else {
            let p = &self.points[d.id as usize];
            let id = if self.options.generate_id { Some(Value::Number(d.id as f64)) } else { p.id.clone() };
            (p.props.clone(), p.xy[0], p.xy[1], id)
        };
        if let Some(key) = &self.options.promote_id
            && let Some(value) = props.get(key.as_str())
        {
            id = Some(crate::geojson::promoted_id(value.clone()));
        }
        ClusterFeature { id, coordinates: self.unproject(px, py), properties: props }
    }

    fn origin(&self, cluster_id: i64) -> Result<(usize, usize), crate::Error> {
        let no_cluster = || crate::Error::Style("No cluster with the specified id.".into());
        let n_points = self.points.len() as i64;
        let diff = cluster_id.checked_sub(n_points).filter(|&d| d >= 0).ok_or_else(no_cluster)?;
        let origin_zoom = (diff & 31) as usize;
        let origin_id = (diff >> 5) as usize;
        if origin_zoom == 0 || origin_zoom > self.options.max_zoom as usize + 1 {
            return Err(no_cluster());
        }
        let tree = &self.trees[self.zoom_tree[origin_zoom]];
        if origin_id >= tree.order.len() {
            return Err(no_cluster());
        }
        Ok((origin_zoom, origin_id))
    }

    fn child_indices(&self, cluster_id: i64) -> Result<Vec<usize>, crate::Error> {
        let (origin_zoom, origin_id) = self.origin(cluster_id)?;
        let tree = &self.trees[self.zoom_tree[origin_zoom]];
        let r = self.options.search_radius(origin_zoom - 1);
        let [cx, cy] = self.items[tree.order[origin_id]].xy;
        let (x, y) = (cx as f64, cy as f64);
        let mut search = KdSearch::default();
        let children: Vec<usize> = search
            .within(&tree.kd, x, y, r)
            .iter()
            .map(|&i| tree.order[i])
            .filter(|&i| self.items[i].parent_id == cluster_id)
            .collect();
        if children.is_empty() {
            return Err(crate::Error::Style("No cluster with the specified id.".into()));
        }
        Ok(children)
    }

    /// `getChildren`: immediate children (sub-clusters or leaf points) of `cluster_id`.
    pub fn children(&self, cluster_id: i64) -> Result<Vec<ClusterFeature>, crate::Error> {
        Ok(self.child_indices(cluster_id)?.into_iter().map(|i| self.feature_for_item(i)).collect())
    }

    /// `getLeaves`: original leaf points belonging to `cluster_id`, with pagination.
    pub fn leaves(
        &self,
        cluster_id: i64,
        limit: Option<usize>,
        offset: usize,
    ) -> Result<Vec<ClusterFeature>, crate::Error> {
        // Always validate `cluster_id`, even when `limit == Some(0)`.
        let indices = self.child_indices(cluster_id)?;
        let limit = limit.unwrap_or(usize::MAX);
        let mut leaves = Vec::new();
        if limit == 0 {
            return Ok(leaves);
        }
        let mut skipped = 0usize;
        self.append_leaves(&indices, &mut leaves, limit, offset, &mut skipped)?;
        Ok(leaves)
    }

    fn append_leaves(
        &self,
        indices: &[usize],
        leaves: &mut Vec<ClusterFeature>,
        limit: usize,
        offset: usize,
        skipped: &mut usize,
    ) -> Result<(), crate::Error> {
        for &i in indices {
            let d = &self.items[i];
            if d.num > 1 {
                let count = d.num;
                if *skipped + count <= offset {
                    *skipped += count;
                    continue;
                }
                let child_indices = self.child_indices(d.id)?;
                self.append_leaves(&child_indices, leaves, limit, offset, skipped)?;
            } else if *skipped < offset {
                *skipped += 1;
            } else {
                leaves.push(self.feature_for_item(i));
            }
            if leaves.len() == limit {
                return Ok(());
            }
        }
        Ok(())
    }

    /// `getClusterExpansionZoom`: lowest zoom at which `cluster_id` splits into multiple children.
    pub fn expansion_zoom(&self, cluster_id: i64) -> Result<u8, crate::Error> {
        let (origin_zoom, _) = self.origin(cluster_id)?;
        let mut expansion_zoom = origin_zoom - 1;
        let mut current = cluster_id;
        while expansion_zoom <= self.options.max_zoom as usize {
            let children = self.child_indices(current)?;
            expansion_zoom += 1;
            if children.len() != 1 {
                break;
            }
            let next = &self.items[children[0]];
            if next.num <= 1 {
                break;
            }
            current = next.id;
        }
        Ok(expansion_zoom as u8)
    }

    fn add(&self, layer: &mut Layer, tree: &Tree, ids: &[usize], x: f64, y: f64, z2: f64) {
        let extent = self.options.extent;
        for &i in ids {
            let d = &self.items[tree.order[i]];
            let cluster = d.num > 1;
            let (props, px, py, id) = if cluster {
                let [cx, cy] = d.xy;
                (
                    Arc::new(self.cluster_properties(d)),
                    decode(cx as f64),
                    decode(cy as f64),
                    Some(Value::Number(d.id as f64)),
                )
            } else {
                let p = &self.points[d.id as usize];
                let id = if self.options.generate_id { Some(Value::Number(d.id as f64)) } else { p.id.clone() };
                (p.props.clone(), p.xy[0], p.xy[1], id)
            };
            let g = [js_round(extent * (px * z2 - x)) as i32, js_round(extent * (py * z2 - y)) as i32];
            layer.features.push(Feature {
                id: id.map(Into::into),
                ty: GeomType::Point,
                properties: crate::expression::Properties::Object(props),
                geometry: crate::mvt::Geometry::Point(g),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_searches_keep_depth_first_order_and_clear_previous_results() {
        let kd = KdBush::new(vec![[-10, 0], [0, 0], [10, 0]], 1);
        let mut search = KdSearch::default();
        // Stop while the left branch is still pending, then reuse the same stack.
        assert!(search.has_neighbor(&kd, [0, 0], 10.));
        assert_eq!(search.ids, [1, 2]);
        assert_eq!(search.within(&kd, 0., 0., 10.), [1, 2, 0]);
        assert_eq!(search.within(&kd, -10., 0., 1.), [0]);
        assert_eq!(search.range(&kd, 0., 0., 10., 0.), [1, 2]);
        assert!(search.range(&kd, 20., 0., 30., 0.).is_empty());
    }

    #[test]
    fn shared_items_keep_source_ids_and_zoom_local_cluster_ids() {
        // Skip one out-of-range point. The first pair merges at z=8, so the
        // second pair starts at position 1 in the z=6 tree, but at source ID 3.
        let points = [3.0, 0.2, 0.2, 0.5, 0.5 + 1.0 / 256.0, 0.5 + 1.0 / 16.0, 0.8].map(|x| Point {
            id: None,
            xy: [x, 0.5],
            props: Arc::new(Object::default()),
        });
        let idx = ClusterIndex::new(
            points.into(),
            Options {
                max_zoom: 8,
                min_points: 2,
                radius: 1.0,
                extent: 8.0,
                generate_id: true,
                identity: false,
                promote_id: None,
                properties: Arc::from([]),
            },
        );
        // Four trees refer to six original points and just three new clusters.
        assert_eq!(idx.trees.iter().map(|tree| tree.order.len()).collect::<Vec<_>>(), [6, 5, 4, 3]);
        assert_eq!(idx.items.points.len(), 6);
        assert_eq!(idx.items.clusters.len(), 3);
        let ids = |features: Vec<ClusterFeature>| {
            features.into_iter().map(|f| f.id.unwrap().as_f64().unwrap() as usize).collect::<Vec<_>>()
        };
        // IDs are (position << 5) + origin zoom + all seven source points.
        assert_eq!(ids(idx.children(16).unwrap()), [1, 2]);
        assert_eq!(ids(idx.children(45).unwrap()), [3, 4]);
        assert_eq!(ids(idx.children(41).unwrap()), [45, 5]);
        assert_eq!(ids(idx.leaves(41, Some(2), 1).unwrap()), [4, 5]);
        assert_eq!(idx.expansion_zoom(45).unwrap(), 6);
        assert!(idx.children(44).is_err());
    }

    #[test]
    fn sparse_zooms_preserve_cluster_ids_and_leaf_order() {
        let build = |min_points| {
            // Points 0 and 2 are exactly one search radius apart at z7. Point 1 joins at z1.
            let points = [0.5, 0.5 + 1. / 16., 0.5 + 1. / 1024.].map(|x| Point {
                id: None,
                xy: [x, 0.5],
                props: Arc::default(),
            });
            ClusterIndex::new(
                points.into(),
                Options {
                    max_zoom: 10,
                    min_points,
                    radius: 64.,
                    extent: 512.,
                    generate_id: true,
                    identity: false,
                    promote_id: None,
                    properties: Arc::from([]),
                },
            )
        };
        let idx = build(2);
        let mut search = KdSearch::default();
        assert_eq!(idx.first_isolated_zoom(&idx.trees[0].kd, 10, &mut search), 8);
        assert_eq!(idx.first_isolated_zoom(&idx.trees[1].kd, 7, &mut search), 2);
        assert_eq!(idx.zoom_tree, [2, 2, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0]);
        // Both clusters originate at index 0, so their IDs are point count + expansion zoom.
        assert_eq!(idx.expansion_zoom(3 + 8).unwrap(), 8);
        assert_eq!(idx.expansion_zoom(3 + 2).unwrap(), 2);

        // Below the threshold, the pair still moves point 2 ahead of point 1 at z7.
        let idx = build(3);
        let leaves = idx.leaves(3 + 2, None, 0).unwrap();
        let ids: Vec<_> = leaves.iter().map(|p| p.id.as_ref().unwrap().as_f64().unwrap()).collect();
        assert_eq!(ids, [0., 2., 1.]);
    }

    #[test]
    fn clusters_nearby_points() {
        let pt = |x: f64, y: f64| Point { id: None, xy: [x, y], props: Arc::new(Object::default()) };
        let opts = Options {
            max_zoom: 16,
            min_points: 2,
            radius: 800.0,
            extent: 8192.0,
            generate_id: false,
            identity: false,
            promote_id: None,
            properties: Arc::from([]),
        };
        let idx = ClusterIndex::new(vec![pt(0.5, 0.5), pt(0.500001, 0.5), pt(0.9, 0.9)], opts);
        let z0 = idx.tile(0, 0, 0);
        assert_eq!(z0.features.len(), 2);
        let c = z0.features.iter().find(|f| f.properties.contains_key("cluster")).unwrap();
        assert_eq!(c.properties.get("point_count").and_then(|v| v.as_f64()), Some(2.0));
        // Unclustered past maxZoom.
        assert_eq!(idx.tile(17, 65536, 65536).features.len(), 2);
    }

    #[test]
    fn cluster_children_leaves_and_expansion_zoom() {
        let pt = |id: i64, x: f64, y: f64, label: &str| {
            let mut props = Object::default();
            props.insert("label".into(), Value::String(label.into()));
            Point { id: Some(Value::Number(id as f64)), xy: [x, y], props: Arc::new(props) }
        };
        // Two very close points (stay clustered past z=8) and a third point ~0.01 away (splits earlier).
        let idx = ClusterIndex::new(
            vec![pt(10, 0.5, 0.5, "a"), pt(20, 0.50001, 0.5, "b"), pt(30, 0.51, 0.5, "c"), pt(40, 0.9, 0.9, "far")],
            Options {
                max_zoom: 14,
                min_points: 2,
                radius: 800.0,
                extent: 8192.0,
                generate_id: false,
                identity: false,
                promote_id: None,
                properties: Arc::from([]),
            },
        );
        let z0 = idx.tile(0, 0, 0);
        let top = z0.features.iter().find(|f| f.properties.contains_key("cluster")).unwrap();
        let top_id = top.properties.get("cluster_id").and_then(|v| v.as_f64()).unwrap() as i64;
        assert_eq!(top.properties.get("point_count").and_then(|v| v.as_f64()), Some(3.0));

        // Top cluster splits into a sub-cluster ("a"+"b") and the leaf "c".
        let children = idx.children(top_id).unwrap();
        assert_eq!(children.len(), 2);
        let sub = children.iter().find(|c| matches!(c.properties.get("cluster"), Some(Value::Bool(true)))).unwrap();
        let sub_id = sub.properties.get("cluster_id").and_then(|v| v.as_f64()).unwrap() as i64;
        assert_eq!(sub.properties.get("point_count").and_then(|v| v.as_f64()), Some(2.0));

        let top_zoom = idx.expansion_zoom(top_id).unwrap();
        let sub_zoom = idx.expansion_zoom(sub_id).unwrap();
        assert!(top_zoom < sub_zoom && sub_zoom <= 15, "top_zoom={top_zoom}, sub_zoom={sub_zoom}");

        // Leaves pagination across nested sub-cluster + leaf.
        let all = idx.leaves(top_id, None, 0).unwrap();
        assert_eq!(all.len(), 3);
        let page1 = idx.leaves(top_id, Some(2), 0).unwrap();
        let page2 = idx.leaves(top_id, Some(2), 2).unwrap();
        fn labels(xs: &[ClusterFeature]) -> Vec<&str> {
            xs.iter().map(|f| f.properties.get("label").and_then(|v| v.as_str()).unwrap()).collect()
        }
        assert_eq!(labels(&page1), &labels(&all)[..2]);
        assert_eq!(labels(&page2), &labels(&all)[2..]);
        assert!(idx.leaves(top_id, Some(0), 0).unwrap().is_empty());
        assert!(idx.leaves(top_id, Some(10), 10).unwrap().is_empty());

        // Invalid IDs fail cleanly across all three entry points.
        for bad in [-1, 0, 3, 999_999] {
            assert!(idx.children(bad).is_err());
            assert!(idx.leaves(bad, Some(10), 0).is_err());
            assert!(idx.expansion_zoom(bad).is_err());
        }
    }
}
