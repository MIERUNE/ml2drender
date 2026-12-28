//! Records why placement rejects labels, for [`crate::LabelReport`].
use std::cell::{Cell, RefCell};

/// A symbol instance: layer and bucket as handed to placement, and its index in the bucket.
pub type Owner = (usize, usize, usize);

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Reason {
    /// The box or circle of another symbol is in the way. The boxes overlap at most once per anchor tried.
    Collision(Owner),
    /// The box leaves the collision area around the image.
    Outside,
    /// `symbol-avoid-edges`, or a line label of a tile view.
    TileEdge,
    /// Behind the globe or too close to its limb.
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rejection {
    pub owner: Owner,
    /// The icon did not fit, rather than the text.
    pub icon: bool,
    pub reason: Reason,
}

#[derive(Default)]
pub struct Trace {
    owner: Owner,
    icon: Cell<bool>,
    /// The owners of the grid's boxes and circles.
    boxes: Vec<Owner>,
    circles: Vec<Owner>,
    rejections: RefCell<Vec<Rejection>>,
}

impl Trace {
    pub fn reset(&mut self) {
        self.boxes.clear();
        self.circles.clear();
        self.rejections.get_mut().clear();
    }

    pub fn begin(&mut self, owner: Owner) {
        self.owner = owner;
        self.icon.set(false);
    }

    pub fn set_icon(&self, icon: bool) {
        self.icon.set(icon);
    }

    pub fn reject(&self, reason: Reason) {
        self.rejections.borrow_mut().push(Rejection { owner: self.owner, icon: self.icon.get(), reason });
    }

    pub fn hit_box(&self, uid: usize) {
        self.reject(Reason::Collision(self.boxes[uid]));
    }

    pub fn hit_circle(&self, uid: usize) {
        self.reject(Reason::Collision(self.circles[uid]));
    }

    pub fn add_box(&mut self) {
        self.boxes.push(self.owner);
    }

    pub fn add_circle(&mut self) {
        self.circles.push(self.owner);
    }

    pub fn boxes_of(&self, owner: Owner) -> impl Iterator<Item = usize> + '_ {
        self.boxes.iter().enumerate().filter(move |(_, o)| **o == owner).map(|(i, _)| i)
    }

    pub fn circles_of(&self, owner: Owner) -> impl Iterator<Item = usize> + '_ {
        self.circles.iter().enumerate().filter(move |(_, o)| **o == owner).map(|(i, _)| i)
    }

    pub fn rejections_of(&self, owner: Owner) -> Vec<Rejection> {
        let mut out: Vec<Rejection> = Vec::new();
        for r in self.rejections.borrow().iter().filter(|r| r.owner == owner) {
            if !out.contains(r) {
                out.push(*r);
            }
        }
        out
    }
}
