//! Replayable input for VP8L. Predictor selection samples the entire image,
//! and the second pass needs the same pixels after the code trees are known.
use crate::{Error, Pixel, filled, predict, reserved, runs};

/// Incremental input for lossless WebP. Retains a compact copy of the rows
/// until finish. Incompressible input can still require four bytes per pixel.
#[doc(hidden)]
pub struct RowEncoder {
    width: u32,
    height: u32,
    opaque: bool,
    rows: Vec<Row>,
    indices: Vec<usize>,
    previous: Vec<Pixel>,
    scratch: Vec<Pixel>,
}

enum Row {
    Raw(Vec<Pixel>),
    Rgb(Vec<[u8; 3]>),
    // In an opaque row the fourth byte can hold the repeat count instead.
    OpaqueRuns(Vec<[u8; 4]>),
    Runs(Vec<(Pixel, u16)>),
    Deltas(Vec<(Pixel, u16)>),
}

fn pack(row: &[Pixel], count: usize, raw_bytes: usize) -> Result<Option<Vec<(Pixel, u16)>>, Error> {
    if count * size_of::<(Pixel, u16)>() >= raw_bytes {
        return Ok(None);
    }
    let mut packed = reserved(count).ok_or(Error::TooLarge)?;
    // VP8L limits the width (and thus every run) to 16384.
    runs(row, |pixel, copies| packed.push((pixel, (copies + 1) as u16)));
    Ok(Some(packed))
}

impl Row {
    fn store(row: &[Pixel], scratch: &mut [Pixel], require_opaque: bool) -> Result<Self, Error> {
        // At most one packet per pixel. Collect them while counting runs so
        // that the common case (flat colors on an opaque map) takes one scan.
        let mut count = 0;
        let mut packets = 0;
        let mut opaque = true;
        runs(row, |[r, g, b, a], copies| {
            count += 1;
            opaque &= a == 255;
            for _ in 0..(copies >> 8) {
                scratch[packets] = [r, g, b, 255];
                packets += 1;
            }
            scratch[packets] = [r, g, b, copies as u8];
            packets += 1;
        });
        if require_opaque && !opaque {
            return Err(Error::NotOpaque);
        }
        let raw_bytes = row.len() * if opaque { 3 } else { 4 };
        if opaque && packets * 4 < raw_bytes.min(count * size_of::<(Pixel, u16)>()) {
            let mut spans = reserved(packets).ok_or(Error::TooLarge)?;
            spans.extend_from_slice(&scratch[..packets]);
            return Ok(Self::OpaqueRuns(spans));
        }
        if let Some(runs) = pack(row, count, raw_bytes)? {
            return Ok(Self::Runs(runs));
        }
        // Smooth gradients often have few distinct steps but no flat spans.
        let deltas = scratch;
        deltas[0] = row[0];
        let bytes = row.as_flattened();
        for ((dst, &cur), &prev) in deltas[1..].as_flattened_mut().iter_mut().zip(&bytes[4..]).zip(bytes) {
            *dst = cur.wrapping_sub(prev);
        }
        let mut count = 0;
        runs(deltas, |_, _| count += 1);
        if let Some(runs) = pack(deltas, count, raw_bytes)? {
            return Ok(Self::Deltas(runs));
        }
        if opaque {
            let mut rgb = reserved(row.len()).ok_or(Error::TooLarge)?;
            rgb.extend(row.iter().map(|&[r, g, b, _]| [r, g, b]));
            return Ok(Self::Rgb(rgb));
        }
        let mut raw = reserved(row.len()).ok_or(Error::TooLarge)?;
        raw.extend_from_slice(row);
        Ok(Self::Raw(raw))
    }

    fn read(&self, mut dst: &mut [Pixel]) {
        match self {
            Self::Raw(pixels) => dst.copy_from_slice(pixels),
            Self::Rgb(pixels) => {
                for (pixel, &[r, g, b]) in dst.iter_mut().zip(pixels) {
                    *pixel = [r, g, b, 255];
                }
            }
            Self::OpaqueRuns(runs) => {
                for &[r, g, b, copies] in runs {
                    let (span, rest) = dst.split_at_mut(usize::from(copies) + 1);
                    span.fill([r, g, b, 255]);
                    dst = rest;
                }
            }
            Self::Runs(runs) => {
                for &(pixel, len) in runs {
                    let (span, rest) = dst.split_at_mut(len.into());
                    span.fill(pixel);
                    dst = rest;
                }
            }
            Self::Deltas(runs) => {
                let mut left = [0u8; 4];
                for &(delta, len) in runs {
                    let (span, rest) = dst.split_at_mut(len.into());
                    for pixel in span {
                        left = std::array::from_fn(|i| left[i].wrapping_add(delta[i]));
                        *pixel = left;
                    }
                    dst = rest;
                }
            }
        }
    }
}

impl RowEncoder {
    /// Set opaque only if every alpha sample will be 255.
    pub fn start(width: u32, height: u32, opaque: bool) -> Result<Self, Error> {
        if !(1..=16384).contains(&width) || !(1..=16384).contains(&height) {
            return Err(Error::Dimensions);
        }
        Ok(Self {
            width,
            height,
            opaque,
            rows: reserved(height as usize).ok_or(Error::TooLarge)?,
            indices: reserved(height as usize).ok_or(Error::TooLarge)?,
            previous: reserved(width as usize).ok_or(Error::TooLarge)?,
            scratch: filled(width as usize, [0; 4]).ok_or(Error::TooLarge)?,
        })
    }

    /// Append complete straight-alpha RGBA8 rows in top-to-bottom order.
    pub fn push_rows(&mut self, rgba: &[u8]) -> Result<(), Error> {
        let w = self.width as usize;
        if !rgba.len().is_multiple_of(w * 4) || rgba.len() / (w * 4) > self.height as usize - self.indices.len() {
            return Err(Error::Dimensions);
        }
        let pixels = rgba.as_chunks::<4>().0;
        let start = (self.rows.len(), self.indices.len());
        for row in pixels.chunks_exact(w) {
            if row != self.previous {
                let stored = Row::store(row, &mut self.scratch, self.opaque).inspect_err(|_| {
                    self.rows.truncate(start.0);
                    self.indices.truncate(start.1);
                    self.previous.clear();
                })?;
                self.rows.push(stored);
                self.previous.clear();
                self.previous.extend_from_slice(row);
            }
            self.indices.push(self.rows.len() - 1);
        }
        Ok(())
    }

    /// Select predictor modes and write the same VP8L stream as encode_rgba8.
    pub fn finish(self) -> Result<Vec<u8>, Error> {
        if self.indices.len() != self.height as usize {
            return Err(Error::Dimensions);
        }
        drop(self.previous);
        drop(self.scratch);
        Source::Packed { rows: &self.rows, indices: &self.indices }.encode(self.width, self.height)
    }
}

pub(super) enum Image<'a> {
    Whole(&'a [Pixel]),
    Rows(Buffered<'a>),
}

pub(super) struct Buffered<'a> {
    source: Source<'a>,
    scratch: Vec<Pixel>,
}

enum Source<'a> {
    Packed { rows: &'a [Row], indices: &'a [usize] },
    Generated(&'a dyn Fn(usize, usize, &mut [Pixel])),
}

impl Source<'_> {
    fn read(&self, y: usize, dst: &mut [Pixel]) {
        match self {
            Self::Packed { rows, indices } => rows[indices[y]].read(dst),
            Self::Generated(read) => read(y, 0, dst),
        }
    }

    fn encode(self, width: u32, height: u32) -> Result<Vec<u8>, Error> {
        let (w, h) = (width as usize, height as usize);
        let scratch = filled(w * h.min(2), [0; 4]).ok_or(Error::TooLarge)?;
        let mut image = Image::Rows(Buffered { source: self, scratch });
        if predict::should_use_predictor(&mut image, w, h) {
            predict::encode_predicted(&mut image, width, height)
        } else {
            crate::encode::<false>(image, width, height, Vec::new(), 0)
        }
    }
}

impl Image<'_> {
    pub(super) fn prepare(&mut self, len: usize) -> Result<(), Error> {
        if let Self::Rows(Buffered { scratch, .. }) = self {
            scratch.try_reserve_exact(len.saturating_sub(scratch.len())).map_err(|_| Error::TooLarge)?;
            scratch.resize(len, [0; 4]);
        }
        Ok(())
    }

    // Sample the 2x2 neighborhood ending at (x, y). Filtering two entire
    // alpha rows per sample would dominate the cost on short, wide images.
    pub(super) fn neighborhood(&mut self, w: usize, x: usize, y: usize) -> [Pixel; 4] {
        if let Self::Rows(Buffered { source: Source::Generated(read), .. }) = self {
            let mut pixels = [[0; 4]; 4];
            read(y - 1, x - 1, &mut pixels[..2]);
            read(y, x - 1, &mut pixels[2..]);
            return pixels;
        }
        let pixels = self.rows(w, y - 1, y + 1);
        [pixels[x - 1], pixels[x], pixels[w + x - 1], pixels[w + x]]
    }

    pub(super) fn rows(&mut self, w: usize, start: usize, end: usize) -> &[Pixel] {
        match self {
            Self::Whole(pixels) => &pixels[start * w..end * w],
            Self::Rows(Buffered { source, scratch }) => {
                let dst = &mut scratch[..(end - start) * w];
                for (y, row) in (start..end).zip(dst.chunks_exact_mut(w)) {
                    source.read(y, row);
                }
                dst
            }
        }
    }

    // With no copies or color-cache hits in the histogram, the second
    // pass can write pixels directly without rebuilding runs.
    #[inline]
    pub(super) fn literals(&mut self, w: usize, h: usize, mut emit: impl FnMut(Pixel)) {
        let mut write = |pixels: &[Pixel]| {
            for &pixel in pixels {
                emit(pixel);
            }
        };
        match self {
            Self::Whole(pixels) => write(pixels),
            Self::Rows(Buffered { source, scratch }) => {
                let row = &mut scratch[..w];
                for y in 0..h {
                    if let Source::Packed { rows, indices } = source
                        && let Row::Raw(pixels) = &rows[indices[y]]
                    {
                        write(pixels);
                    } else {
                        source.read(y, row);
                        write(row);
                    }
                }
            }
        }
    }

    #[inline]
    pub(super) fn runs(&mut self, w: usize, h: usize, mut emit: impl FnMut(Pixel, usize)) {
        match self {
            Self::Whole(pixels) => runs(pixels, emit),
            Self::Rows(Buffered { source, scratch }) => {
                let mut stream = predict::RunStream::new();
                let dst = &mut scratch[..w];
                for y in 0..h {
                    // Replay flat spans directly. The last span of a row may
                    // continue on the next row, even across input bands.
                    if let Source::Packed { rows, indices } = source {
                        match &rows[indices[y]] {
                            Row::OpaqueRuns(spans) => {
                                for &[r, g, b, copies] in spans {
                                    stream.push_run([r, g, b, 255], usize::from(copies) + 1, &mut emit);
                                }
                                continue;
                            }
                            Row::Runs(spans) => {
                                for &(pixel, len) in spans {
                                    stream.push_run(pixel, len.into(), &mut emit);
                                }
                                continue;
                            }
                            Row::Raw(pixels) => {
                                stream.push_row(pixels, &mut emit);
                                continue;
                            }
                            Row::Deltas(_) | Row::Rgb(_) => {}
                        }
                    }
                    source.read(y, dst);
                    stream.push_row(dst, &mut emit);
                }
                stream.finish(emit);
            }
        }
    }
}

// VP8 alpha can regenerate the filtered samples on demand.
pub(super) fn encode_rows(
    width: u32,
    height: u32,
    read: impl Fn(usize, usize, &mut [Pixel]),
) -> Result<Vec<u8>, Error> {
    Source::Generated(&read).encode(width, height)
}
