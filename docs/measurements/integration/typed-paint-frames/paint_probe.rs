// Private benchmark for a single-threaded replay, with no feature state or transitions.
use crate::expression::{
    CanonicalTileId, Feature,
    internal_testing::{PaintColumn, PaintMode, PaintScan},
};
use std::cell::{Cell, RefCell};

thread_local! {
    static MODE: Cell<(usize,bool)> = const {Cell::new((0,false))};
    static DATA: RefCell<Vec<u64>> = const {RefCell::new(Vec::new())};
    static VISITS: Cell<(u64,u64)> = const {Cell::new((0,0))};
}
pub fn start(mode: usize, capture: bool) {
    assert!(mode <= 2);
    MODE.set((mode, capture));
    VISITS.set((0, 0));
    DATA.with_borrow_mut(Vec::clear);
}
pub fn finish() -> ((u64, u64), Vec<u64>) {
    (VISITS.get(), DATA.take())
}
pub(crate) fn settings() -> (usize, bool) {
    MODE.get()
}
pub(crate) fn record(feature: usize, raw: bool, nums: [f64; 5], rgba: [f64; 4]) {
    let (r, t) = VISITS.get();
    VISITS.set((r + u64::from(raw), t + u64::from(!raw)));
    DATA.with_borrow_mut(|values| {
        values.push(feature as u64);
        values.push(raw as u64);
        values.extend(nums.map(f64::to_bits));
        values.extend(rgba.map(f64::to_bits));
    });
}
#[derive(Default)]
pub(crate) struct Columns {
    numbers: [Vec<[f64; 1]>; 5],
    color: Vec<[[f64; 4]; 1]>,
}
impl Columns {
    pub(crate) fn draw<'a>(
        &mut self,
        scan: &mut PaintScan<'_, 1>,
        mode: usize,
        _tile: CanonicalTileId,
        rows: impl ExactSizeIterator<Item = &'a Feature>,
    ) {
        let n = rows.len();
        for v in &mut self.numbers {
            v.resize(n, [0.]);
        }
        self.color.resize(n, [[0.; 4]]);
        let [a, b, c, d, e] = &mut self.numbers;
        let mut dest = [
            PaintColumn::Number(a),
            PaintColumn::Number(b),
            PaintColumn::Number(c),
            PaintColumn::Number(d),
            PaintColumn::Number(e),
            PaintColumn::Color(&mut self.color),
        ];
        scan.write(
            rows.map(|f| (f, None)),
            if mode == 1 {
                PaintMode::Values
            } else {
                PaintMode::Direct
            },
            &mut dest,
        );
    }
    pub(crate) fn at(&self, i: usize) -> ([f64; 5], [f64; 4]) {
        (
            std::array::from_fn(|k| self.numbers[k][i][0]),
            self.color[i][0],
        )
    }
}
