//! Incremental input to the VP8 encoder.
use super::{Coding, Error, Plane, color, container, reserved};

/// Collect straight-alpha RGBA8 rows for a lossy WebP. Only a partial
/// macroblock row and the reconstructed YUV border survive between bands.
/// Quantized coefficients, modes and any nonopaque alpha plane live until finish.
#[doc(hidden)]
pub struct LossyRowEncoder {
    width: u32,
    height: u32,
    // None after an allocation failure partway through a band.
    remaining: Option<usize>,
    opaque: bool,
    alpha: Option<Vec<u8>>,
    pending: Vec<u8>,
    frame: [Plane; 3],
    border: usize,
    coding: Coding,
}

impl LossyRowEncoder {
    /// Set opaque only when all pixels have alpha 255. Quality ranges from 0 to 100.
    pub fn start(width: u32, height: u32, opaque: bool, quality: u8) -> Result<Self, Error> {
        if !(1..=16383).contains(&width) || !(1..=16383).contains(&height) {
            return Err(Error::Dimensions);
        }
        if quality > 100 {
            return Err(Error::Quality);
        }
        let cols = (width as usize).div_ceil(16);
        let plane = |n| Plane::new(n * cols, n + 1).ok_or(Error::TooLarge);
        Ok(Self {
            width,
            height,
            remaining: Some(height as usize),
            opaque,
            alpha: None,
            pending: reserved(width as usize * 4 * 16).ok_or(Error::TooLarge)?,
            frame: [plane(16)?, plane(8)?, plane(8)?],
            border: 0,
            coding: Coding::new(cols, (height as usize).div_ceil(16), quality, true)?,
        })
    }

    /// Append complete rows in top-to-bottom order. Calls need not align to 16 rows.
    pub fn push_rows(&mut self, mut rgba: &[u8]) -> Result<(), Error> {
        let remaining = self.remaining.ok_or(Error::TooLarge)?;
        let stride = self.width as usize * 4;
        let rows = rgba.len() / stride;
        if !rgba.len().is_multiple_of(stride) || rows > remaining {
            return Err(Error::Dimensions);
        }
        let pixels = rgba.as_chunks::<4>().0;
        if self.alpha.is_none() && pixels.iter().any(|p| p[3] != 255) {
            if self.opaque {
                return Err(Error::NotOpaque);
            }
            // ALPH is a separate VP8L stream. Backfill earlier opaque rows only
            // when transparency actually occurs.
            let mut alpha = reserved((self.width * self.height) as usize).ok_or(Error::TooLarge)?;
            alpha.resize((self.height as usize - remaining) * self.width as usize, 255);
            self.alpha = Some(alpha);
        }
        if let Some(alpha) = &mut self.alpha {
            alpha.extend(pixels.iter().map(|p| p[3]));
        }
        let last = remaining == rows;
        self.remaining = None;
        let band = stride * 16;
        while !rgba.is_empty() {
            let input = if self.pending.is_empty() && (rgba.len() >= band || last) {
                let (input, rest) = rgba.split_at(rgba.len().min(band));
                rgba = rest;
                input
            } else {
                let n = (band - self.pending.len()).min(rgba.len());
                self.pending.extend_from_slice(&rgba[..n]);
                rgba = &rgba[n..];
                if self.pending.len() < band && !last {
                    break;
                }
                &self.pending
            };
            // Extend the last source row only at the bottom of the entire image.
            color::yuv(
                input.as_chunks::<4>().0,
                self.width as usize,
                input.len() / stride,
                &mut self.frame,
                self.border,
            );
            self.coding.quantize(&mut self.frame, 1, self.border)?;
            self.pending.clear();

            // The next prediction reads the reconstructed edge, never the input edge.
            for (plane, n) in self.frame.iter_mut().zip([16, 8, 8]) {
                let start = (self.border + n - 1) * plane.stride;
                plane.data.copy_within(start..start + plane.stride, 0);
            }
            self.border = 1;
        }
        self.remaining = Some(remaining - rows);
        Ok(())
    }

    /// Write the probability tables, replay the coefficients and assemble the file.
    pub fn finish(mut self) -> Result<Vec<u8>, Error> {
        if self.remaining.ok_or(Error::TooLarge)? != 0 {
            return Err(Error::Dimensions);
        }
        drop(self.frame);
        drop(self.pending);
        let (control, residual) = self.coding.finish()?;
        drop(self.coding);
        let alpha = self.alpha.as_ref().map(|values| move |i: usize| values[i]);
        container(alpha, self.width, self.height, &control, &residual)
    }
}
