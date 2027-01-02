//! Where the labels of a tile are, in one small table. Placement skips the labels far from the view
//! by reading it instead of all their boxes.
use super::layout::{CollisionBox, SymbolBucket, SymbolInstance};
use super::placement::variable_layout_shift;

pub(crate) struct Spots {
    /// By instance, in tile units. `NaN` for a label whose extent is not known.
    anchors: Vec<[f32; 2]>,
    /// How far any box of the others can be from its anchor, in the units of the boxes.
    reach: f64,
}

impl Spots {
    fn new(instances: &[SymbolInstance]) -> Self {
        let mut spots = Self { anchors: vec![[0.; 2]; instances.len()], reach: 0. };
        spots.replace(0..instances.len(), instances);
        spots
    }

    /// Exchange the labels in `range` for `instances`. The reach never shrinks.
    pub(super) fn replace(&mut self, range: std::ops::Range<usize>, instances: &[SymbolInstance]) {
        let start = range.start;
        if range.len() != instances.len() {
            self.anchors.splice(range, std::iter::repeat_n([0.; 2], instances.len()));
        }
        for (spot, inst) in self.anchors[start..].iter_mut().zip(instances) {
            let reach = reach(inst);
            *spot = if reach.is_some() { inst.anchor.map(|v| v as f32) } else { [f32::NAN; 2] };
            self.reach = self.reach.max(reach.unwrap_or(0.));
        }
    }

    pub(crate) fn cache_bytes(&self) -> usize {
        crate::vec_bytes(&self.anchors)
    }

    pub(super) fn reach(&self) -> f64 {
        self.reach
    }

    /// Whether the anchor of a label is known to lie outside `area`.
    #[inline]
    pub(super) fn outside(&self, i: usize, area: [f32; 4]) -> bool {
        let [x, y] = self.anchors[i];
        x < area[0] || y < area[1] || x > area[2] || y > area[3]
    }
}

/// How far the boxes that placement may try can be from the anchor, at any rotation.
fn reach(inst: &SymbolInstance) -> Option<f64> {
    if inst.collision_circle_diameter.is_some() {
        return None;
    }
    let texts = || [&inst.text_box, &inst.vertical_text_box].into_iter().flatten();
    let icons = [&inst.icon_box, &inst.vertical_icon_box].into_iter().flatten();
    if texts().chain(icons.clone()).any(|b| b.anchor_f64() != inst.anchor) {
        return None;
    }
    let far = |b: &CollisionBox| {
        f64::from(b.x1).abs().max(f64::from(b.x2).abs()).hypot(f64::from(b.y1).abs().max(f64::from(b.y2).abs()))
    };
    let boxes = texts().chain(icons).map(far).fold(0., f64::max);
    let scale = f64::from(inst.text_box_scale);
    let shifts = texts().flat_map(|b| {
        inst.anchor_offsets.iter().map(move |&(anchor, offset)| {
            let [x, y] = variable_layout_shift(anchor, b.width(), b.height(), offset.map(f64::from), scale);
            x.hypot(y)
        })
    });
    let reach = boxes + shifts.fold(0., f64::max);
    reach.is_finite().then_some(reach)
}

impl SymbolBucket {
    pub(super) fn spots(&self) -> &Spots {
        self.spots.get_or_init(|| Spots::new(&self.instances))
    }
}
