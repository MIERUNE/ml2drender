//! Sans-IO editing of original projected vertices. The application selects
//! linked vertices, supplies snap targets and keeps committed changes for undo.
//! The editor owns no geometry, spatial index, camera or rendering cache.

pub type Point = [f64; 2];

/// A stable feature key and indices in the original geometry. Paths count
/// across all parts. Address a ring's closing point as vertex zero.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vertex {
    pub id: String,
    pub path: usize,
    pub vertex: usize,
}

/// The two operations needed by a drag. Implementations check the revision
/// before reading or writing and replace all selected vertices atomically.
pub trait VertexStore {
    type Error;
    fn position(&self, source: &str, revision: u32, vertex: &Vertex) -> Result<Point, Self::Error>;
    fn replace(&mut self, source: &str, revision: u32, vertices: &[Vertex], xy: Point) -> Result<u32, Self::Error>;
}

#[cfg(feature = "gpu-prototype")]
impl VertexStore for ml2drender::Renderer {
    type Error = ml2drender::Error;

    fn position(&self, source: &str, revision: u32, v: &Vertex) -> Result<Point, Self::Error> {
        self.gpu_batch_vertex(source, revision, (&v.id, v.path, v.vertex))
    }

    fn replace(&mut self, source: &str, revision: u32, vertices: &[Vertex], xy: Point) -> Result<u32, Self::Error> {
        self.set_gpu_batch_vertices(source, revision, vertices.iter().map(|v| (v.id.as_str(), v.path, v.vertex)), xy)
    }
}

#[derive(Debug, PartialEq)]
pub enum BeginError<E> {
    Empty,
    DifferentPositions,
    Store(E),
}

/// A single history entry independent of the number of pointer samples.
/// Undo and redo use the application's latest accepted source revision.
#[derive(Debug)]
pub struct Move {
    source: String,
    vertices: Vec<Vertex>,
    from: Point,
    to: Point,
}

impl Move {
    pub fn undo<S: VertexStore>(&self, store: &mut S, revision: u32) -> Result<u32, S::Error> {
        store.replace(&self.source, revision, &self.vertices, self.from)
    }

    pub fn redo<S: VertexStore>(&self, store: &mut S, revision: u32) -> Result<u32, S::Error> {
        store.replace(&self.source, revision, &self.vertices, self.to)
    }
}

/// One shared vertex. Each preview uses the previous successful revision.
/// Explicitly cancel to restore the original coordinates before dropping it.
#[derive(Debug)]
pub struct Drag {
    change: Move,
    revision: u32,
}

impl Drag {
    pub fn begin<S: VertexStore>(
        store: &S,
        source: &str,
        revision: u32,
        vertices: Vec<Vertex>,
    ) -> Result<Self, BeginError<S::Error>> {
        let (first, rest) = vertices.split_first().ok_or(BeginError::Empty)?;
        let read = |v| store.position(source, revision, v).map_err(BeginError::Store);
        let from = read(first)?;
        for v in rest {
            if read(v)? != from {
                return Err(BeginError::DifferentPositions);
            }
        }
        Ok(Self { change: Move { source: source.into(), vertices, from, to: from }, revision })
    }

    /// The destination is absolute, so the host can coalesce intermediate samples.
    pub fn preview<S: VertexStore>(&mut self, store: &mut S, to: Point) -> Result<u32, S::Error> {
        self.revision = store.replace(&self.change.source, self.revision, &self.change.vertices, to)?;
        self.change.to = to;
        Ok(self.revision)
    }

    pub fn cancel<S: VertexStore>(self, store: &mut S) -> Result<u32, S::Error> {
        self.change.undo(store, self.revision)
    }

    /// The final preview is already applied. A round trip creates no history entry.
    pub fn finish<S: VertexStore>(self, store: &S) -> Result<(u32, Option<Move>), S::Error> {
        // A replacement between the last preview and pointer-up invalidates the whole drag.
        store.position(&self.change.source, self.revision, &self.change.vertices[0])?;
        Ok((self.revision, (self.change.from != self.change.to).then_some(self.change)))
    }
}
