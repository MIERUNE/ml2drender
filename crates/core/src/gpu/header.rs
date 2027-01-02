//! JSON sent before the binary payload. Keep field order, including the distinction
//! between absent and null fields, stable for the WebGPU executor.
use crate::render::globe::{GlobeCamera, NUMBERS};
use serde::{Serialize, Serializer};
use serde_json::Value;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Header {
    pub width: usize,
    pub height: usize,
    pub map: Option<Map>,
    pub drape: Option<[f64; 4]>,
    pub projected_drape: bool,
    pub pixel_ratio: f64,
    pub clear: [u8; 4],
    pub creates: Vec<Create>,
    pub grows: Vec<Create>,
    pub resizes: Vec<Resize>,
    pub writes: Vec<Write>,
    pub draws: Vec<Draw>,
    pub drops: Vec<u32>,
    pub covers: Vec<Cover>,
    pub boundary: Option<[usize; 2]>,
    pub bent: Option<Numbers<Vec<f32>>>,
    pub hides_marks: bool,
    pub groups: Vec<Group>,
    pub pending: bool,
    pub skipped: Vec<Value>,
    pub images: Vec<Image>,
    pub unused_images: Vec<u32>,
}

#[derive(Serialize)]
pub(super) struct Map {
    pub size: [usize; 2],
    pub margin: [usize; 2],
    pub shown: [f64; 4],
}

#[derive(Serialize)]
pub(super) struct Group {
    pub first: usize,
    pub end: usize,
    pub opacity: f64,
    pub blend: &'static str,
}

#[derive(Serialize)]
pub(super) struct Image {
    pub image: u32,
    pub start: usize,
    pub width: usize,
    pub height: usize,
    /// Whether the executor makes the smaller levels.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mips: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Write {
    pub mesh: u32,
    pub buffer: &'static str,
    pub offset: usize,
    pub start: usize,
    pub length: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scatter_end: Option<usize>,
}

#[derive(Serialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
pub(super) enum Resize {
    Classes { mesh: u32, channel: usize, class_mode: u32, class_size: usize },
    Shades { mesh: u32, channel: usize, size: usize, packed: bool },
}

#[derive(Serialize)]
pub(super) struct Sheet {
    pub quads: usize,
    pub texels: usize,
}

#[derive(Serialize)]
pub(super) struct LabelBuffers {
    pub instance: usize,
    pub record: usize,
    pub paint: usize,
}

#[derive(Serialize)]
#[serde(untagged)]
pub(super) enum Create {
    Vertices {
        mesh: u32,
        vertices: usize,
    },
    Sheet {
        mesh: u32,
        sheet: Sheet,
    },
    Label {
        mesh: u32,
        label: LabelBuffers,
    },
    Mesh {
        mesh: u32,
        vertex: usize,
        index: usize,
        index16: bool,
        class: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        modes: Option<Vec<u32>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        packed: Option<Vec<bool>>,
        shades: Vec<usize>,
    },
}

// Value used to widen f32 to f64 before formatting. Preserve those exact JS numbers.
#[derive(Clone)]
pub(super) struct Numbers<T = [f32; NUMBERS]>(pub T);

impl<T: AsRef<[f32]>> Serialize for Numbers<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.as_ref().iter().copied().map(f64::from))
    }
}

impl Numbers {
    pub(super) fn boxed(numbers: [f32; NUMBERS]) -> Box<Self> {
        Box::new(Self(numbers))
    }
}

#[derive(Serialize)]
#[serde(untagged)]
pub(super) enum Cover {
    Pixels { pixels: usize },
    Samples { pixels: usize, uv: bool },
    Quads(Vec<(usize, [[f64; 2]; 4])>),
    Globe(Vec<GlobeTile>),
}

#[derive(Serialize)]
pub(super) struct GlobeTile(pub usize, pub [u8; 0], pub Numbers, pub [f64; 2], pub [f64; 4]);

#[derive(Clone, Serialize)]
pub(super) struct Under {
    pub image: u32,
    pub nearest: bool,
    pub place: [f64; 4],
}

#[derive(Clone, Serialize)]
pub(super) struct Picture {
    pub image: u32,
    pub direct: bool,
    pub numbers: u32,
    pub nearest: bool,
    pub place: [f64; 2],
    pub under: Option<Under>,
}

#[derive(Clone, Serialize)]
pub(super) struct Label {
    pub sheet: Option<u32>,
    pub gamma: f64,
    pub linear: bool,
    pub halo: bool,
    pub fill: bool,
    /// Where the x and y axes of the labels go on the ground, if not only turned by their records.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub axes: Option<[[f64; 2]; 2]>,
}

#[derive(Clone, Serialize)]
pub(super) struct Lift {
    pub near: Option<u32>,
    pub far: Option<u32>,
    pub numbers: Numbers<Vec<f32>>,
}

#[derive(Clone, Serialize)]
#[serde(untagged)]
pub(super) enum Repeat {
    Fill { offset: [f64; 4], along: f64, outlined: bool },
    Line { along: f64, shift: f64, soft: f64, dash: Option<[f64; 3]>, gradient: Option<[f64; 3]> },
}

#[derive(Clone, Serialize)]
pub(super) struct SheetRepeat {
    pub offset: [f64; 4],
    pub along: f64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GlobeLight {
    pub explicit_ambient: bool,
    pub ambient: [f64; 4],
    pub direct: [f64; 3],
    pub on_globe: [f64; 3],
    pub on_map: [f64; 3],
}

/// The mesh of `GlobeBuildings::patterns`.
#[derive(Clone, Serialize)]
pub(super) struct GlobePattern {
    pub mesh: u32,
}

#[derive(Clone, Serialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
pub(super) enum Draw {
    Sheet {
        kind: &'static str,
        mesh: u32,
        clip: [usize; 4],
        to_screen: [f64; 4],
        turn: [f64; 2],
        mark: u32,
        pieces: [u8; 0],
        sheet: Option<u32>,
        color: [f64; 4],
        repeat: Option<SheetRepeat>,
        owner: Option<[usize; 2]>,
        globe: Option<Box<Numbers>>,
    },
    GlobeBuilding {
        kind: &'static str,
        mesh: u32,
        clip: [usize; 4],
        to_screen: [f64; 4],
        turn: [f64; 2],
        mark: u32,
        pieces: [[usize; 2]; 1],
        globe: Box<Numbers>,
        globe_light: GlobeLight,
        #[serde(skip_serializing_if = "Option::is_none")]
        pattern: Option<GlobePattern>,
        sheet: Option<u32>,
    },
    Shapes {
        mesh: u32,
        kind: &'static str,
        pieces: Vec<[u32; 2]>,
        clip: [usize; 4],
        to_screen: [f64; 4],
        /// If vertices are whole numbers, what to subtract from them first.
        #[serde(skip_serializing_if = "Option::is_none")]
        anchor: Option<[i32; 2]>,
        mark: u32,
        turn: [f64; 2],
        owner: Option<[usize; 2]>,
        globe: Option<Box<Numbers>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        repeat: Option<Repeat>,
        #[serde(skip_serializing_if = "Option::is_none")]
        sheet: Option<Option<u32>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        on_ground: Option<[u8; 2]>,
        #[serde(skip_serializing_if = "Option::is_none")]
        lift: Option<Lift>,
        #[serde(skip_serializing_if = "Option::is_none")]
        upright: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        intensity: Option<f64>,
    },
    Picture {
        kind: &'static str,
        mesh: u32,
        clip: [usize; 4],
        to_screen: [f64; 4],
        mark: u32,
        turn: [f64; 2],
        owner: Option<[usize; 2]>,
        pieces: [[usize; 2]; 1],
        globe: Option<Box<Numbers>>,
        picture: Picture,
    },
    Label {
        mesh: u32,
        kind: &'static str,
        pieces: [[usize; 2]; 1],
        clip: [usize; 4],
        to_screen: [f64; 4],
        mark: u32,
        upright: bool,
        globe: Option<Box<Numbers>>,
        turn: Option<[f64; 2]>,
        label: Label,
    },
    // Specialized passes with varying uniforms, e.g. terrain and building effects.
    Other(Value),
}

impl Draw {
    /// Only draws tied to a tile can straddle the end of the flat map during a globe transition.
    fn placement(&mut self) -> Option<(&mut Numbers, [f64; 2], &mut [f64; 4])> {
        match self {
            Self::Shapes { globe: Some(of), turn, to_screen, .. }
            | Self::Sheet { globe: Some(of), turn, to_screen, .. }
            | Self::Picture { globe: Some(of), turn, to_screen, .. }
            | Self::Label { globe: Some(of), turn: Some(turn), to_screen, .. }
            | Self::GlobeBuilding { globe: of, turn, to_screen, .. } => Some((of, *turn, to_screen)),
            _ => None,
        }
    }

    /// Adjust the original's clipping and duplicate it only if the other side is visible.
    pub(super) fn other_side(&mut self, camera: &GlobeCamera) -> Option<Self> {
        let kind = match self {
            Self::Shapes { kind, .. } | Self::Label { kind, .. } => *kind,
            _ => "",
        };
        let (numbers, turn, place) = self.placement()?;
        match kind {
            "point" | "kernel" | "label" => GlobeCamera::is_mark(&mut numbers.0),
            "fill" | "fillPattern" if camera.globeness < 0.98 => GlobeCamera::has_no_pole(&mut numbers.0),
            _ => {}
        }
        let mut of = numbers.0;
        let mut screen = *place;
        if !camera.other_side(&mut of, turn, &mut screen) {
            return None;
        }
        let mut other = self.clone();
        let (numbers, _, place) = other.placement().unwrap();
        numbers.0 = of;
        *place = screen;
        Some(other)
    }
}
