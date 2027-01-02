//! Experimental column pages. Only the import boundary knows this encoding.
//! See docs/measurements/columnar-batches.md for the little-endian layout.
use super::{Error, FeatureId, Renderer, Row, ex};
use crate::{
    batch::{Coordinates, Geometry},
    mvt::GeomType,
};
use std::sync::Arc;

fn invalid(reason: &str) -> Error {
    Error::Style(format!("batch columns: {reason}"))
}

impl Renderer {
    /// Append one column page to an open JSON batch import. Any error aborts
    /// the entire staged import. Commit and edits use the usual batch protocol.
    #[doc(hidden)]
    pub fn append_batch_columns(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let mut import = self.batch_state.importing.take().ok_or_else(|| invalid("expected begin"))?;
        let mut page = Page(bytes);
        if page.take(4)? != b"MLC1" || page.text()? != import.source {
            return Err(invalid("wrong format or source"));
        }
        page.append(&mut import.rows)?;
        self.batch_state.importing = Some(import);
        Ok(())
    }
}

struct Page<'a>(&'a [u8]);

impl<'a> Page<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let (head, tail) = self.0.split_at_checked(n).ok_or_else(|| invalid("truncated page"))?;
        self.0 = tail;
        Ok(head)
    }

    fn array<const N: usize>(&mut self, len: usize) -> Result<&'a [[u8; N]], Error> {
        let bytes = len.checked_mul(N).ok_or_else(|| invalid("array too large"))?;
        Ok(self.take(bytes)?.as_chunks().0)
    }

    fn count(&mut self) -> Result<usize, Error> {
        Ok(u32::from_le_bytes(self.array(1)?[0]) as usize)
    }

    fn text(&mut self) -> Result<&'a str, Error> {
        let len = self.count()?;
        std::str::from_utf8(self.take(len)?).map_err(|_| invalid("invalid UTF-8"))
    }

    // Check both ends and every interior offset before slicing the child array.
    fn offsets(&mut self, n: usize, end: usize) -> Result<Vec<usize>, Error> {
        let len = n.checked_add(1).ok_or_else(|| invalid("too many offsets"))?;
        let offsets: Vec<_> = self.array(len)?.iter().map(|v| u32::from_le_bytes(*v) as usize).collect();
        if offsets[0] != 0 || offsets[n] != end || !offsets.is_sorted() {
            return Err(invalid("bad offsets"));
        }
        Ok(offsets)
    }

    fn append(&mut self, rows: &mut Vec<Arc<Row>>) -> Result<(), Error> {
        let ty = match self.take(1)?[0] {
            1 => GeomType::LineString,
            2 => GeomType::Polygon,
            _ => return Err(invalid("unknown geometry")),
        };
        let (n, parts, vertices, columns) = (self.count()?, self.count()?, self.count()?, self.count()?);
        if !(1..=4096).contains(&n) || parts < n || parts > vertices / 2 {
            return Err(invalid("bad page counts"));
        }
        let ids = self.values(n)?;
        let features = self.offsets(n, parts)?;
        let paths = self.offsets(parts, vertices)?;
        let ordinates = vertices.checked_mul(2).ok_or_else(|| invalid("too many vertices"))?;
        let xy = self.array::<8>(ordinates)?.as_chunks::<2>().0;
        let (table, offsets) = self.properties(n, columns)?;
        if !self.0.is_empty() {
            return Err(invalid("trailing bytes"));
        }
        let mut points = Vec::with_capacity(vertices);
        for &[x, y] in xy {
            points.push([number(x)?, number(y)?]);
        }
        let coords = Arc::new(Coordinates { offsets: paths, xy: points });
        for i in 0..n {
            let id = match ids.get(i)? {
                ex::Value::Number(x) if x.fract() == 0. && x.abs() <= 9_007_199_254_740_991. => FeatureId::Number(x),
                s @ ex::Value::String(_) => FeatureId::from(s),
                _ => return Err(invalid("expected string or safe integer ID")),
            };
            let parts = features[i]..features[i + 1];
            let multi = ty == GeomType::LineString && parts.len() > 1;
            let geometry = Geometry::Page { coords: Arc::clone(&coords), parts };
            let props = ex::Properties::tags(Arc::clone(&table), offsets[i]..offsets[i + 1]);
            rows.push(Arc::new(Row::from_parts(id, props, ty, geometry, multi)?));
        }
        Ok(())
    }

    // The VM reads a contiguous range of (key, value) indices per feature.
    // Count those pairs first so we can fill one flat buffer in column order,
    // skipping absent entries and keeping explicit nulls.
    fn properties(&mut self, n: usize, columns: usize) -> Result<(Arc<ex::TagTable>, Vec<u32>), Error> {
        let mut names = crate::hash::HashSet::default();
        let mut keys = Vec::new();
        let mut inputs = Vec::new();
        let mut offsets = vec![0u32; n + 1];
        for _ in 0..columns {
            let name = self.text()?;
            if !names.insert(name) {
                return Err(invalid("duplicate property name"));
            }
            keys.push(Arc::from(name));
            let state = self.take(n)?;
            for (&flag, count) in state.iter().zip(&mut offsets[1..]) {
                match flag {
                    0 => (),
                    1 | 2 => *count = count.checked_add(2).ok_or_else(|| invalid("too many tags"))?,
                    _ => return Err(invalid("bad presence flag")),
                }
            }
            inputs.push((state, self.values(n)?));
        }
        for i in 0..n {
            offsets[i + 1] = offsets[i + 1].checked_add(offsets[i]).ok_or_else(|| invalid("too many tags"))?;
        }
        let mut tags = vec![0; offsets[n] as usize];
        let mut next = offsets[..n].to_vec();
        use ex::TagValue;
        let mut values = vec![TagValue::Null, TagValue::Bool(false), TagValue::Bool(true)];
        for (key, (state, column)) in inputs.into_iter().enumerate() {
            for (i, &flag) in state.iter().enumerate() {
                if flag == 0 {
                    continue;
                }
                let value = if flag == 1 {
                    0
                } else {
                    match column.get(i)? {
                        ex::Value::Bool(b) => 1 + u32::from(b),
                        v => {
                            values.push(TagValue::from(v));
                            (values.len() - 1) as u32
                        }
                    }
                };
                let at = next[i] as usize;
                tags[at] = key as u32;
                tags[at + 1] = value;
                next[i] += 2;
            }
        }
        let table = ex::TagTable::from_tags(keys, values, tags).with_key_index();
        Ok((Arc::new(table), offsets))
    }

    fn values(&mut self, n: usize) -> Result<Values<'a>, Error> {
        Ok(match self.take(1)?[0] {
            1 => Values::Bool(self.take(n)?),
            2 => Values::Number(self.array(n)?),
            3 => {
                let bytes = self.count()?;
                let offsets = self.offsets(n, bytes)?;
                Values::Text(offsets, self.take(bytes)?)
            }
            _ => return Err(invalid("unknown column type")),
        })
    }
}

fn number(v: [u8; 8]) -> Result<f64, Error> {
    let x = f64::from_le_bytes(v);
    x.is_finite().then_some(x).ok_or_else(|| invalid("non-finite value"))
}

enum Values<'a> {
    Bool(&'a [u8]),
    Number(&'a [[u8; 8]]),
    Text(Vec<usize>, &'a [u8]),
}

impl Values<'_> {
    fn get(&self, i: usize) -> Result<ex::Value, Error> {
        Ok(match self {
            Self::Bool(values) => ex::Value::Bool(match values[i] {
                0 => false,
                1 => true,
                _ => return Err(invalid("bad boolean")),
            }),
            Self::Number(values) => ex::Value::Number(number(values[i])?),
            Self::Text(offsets, bytes) => {
                let s =
                    std::str::from_utf8(&bytes[offsets[i]..offsets[i + 1]]).map_err(|_| invalid("invalid UTF-8"))?;
                ex::Value::String(s.into())
            }
        })
    }
}
