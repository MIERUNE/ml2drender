//! The formats without a fast path: interlaced images and samples of other
//! than eight bits.

use super::adler::Adler;
use super::inflate::{Inflate, SLACK};
use super::{FILTER, Header, body, filter, verify};
use crate::Error;

// The first column and row of each Adam7 pass, and the steps between pixels.
const ADAM7: [[usize; 4]; 7] =
    [[0, 0, 8, 8], [4, 0, 8, 8], [0, 4, 4, 8], [2, 0, 4, 4], [0, 2, 2, 4], [1, 0, 2, 2], [0, 1, 1, 2]];

/// Decode all rows into `rgba`. Samples of up to eight bits in one channel are
/// looked up in `table`. `key` is the tRNS chunk.
pub(super) fn read(
    header: &Header,
    stream: &[u8],
    table: Option<&[[u8; 4]; 256]>,
    key: Option<&[u8]>,
    rgba: &mut [u8],
    budget: &mut super::Budget,
) -> Result<(), Error> {
    let (w, h) = (header.width as usize, header.height as usize);
    let channels = [1, 0, 3, 1, 2, 0, 4][header.color as usize];
    let bits = channels * header.depth as usize;
    let passes = if header.interlaced { &ADAM7[..] } else { &[[0, 0, 1, 1]] };
    let size = |&[x, y, dx, dy]: &[usize; 4]| (w.saturating_sub(x).div_ceil(dx), h.saturating_sub(y).div_ceil(dy));
    // Bytes in a row of `n` pixels after its filter byte.
    let row = |n: usize| n.checked_mul(bits).map(|n| n.div_ceil(8));

    let mut total = 0usize;
    for pass in passes {
        let (columns, rows) = size(pass);
        if columns > 0 {
            let bytes = row(columns).and_then(|n| (n + 1).checked_mul(rows));
            total = bytes.and_then(|n| total.checked_add(n)).ok_or(Error::TooLarge)?;
        }
    }
    if total > budget.scanlines || total > isize::MAX as usize - SLACK - 1 {
        return Err(Error::TooLarge);
    }
    let mut buf = budget.buffer(total + 1 + SLACK)?;
    let mut inflate = Inflate::new(body(stream)?, budget.blocks);
    let end = inflate.run(&mut buf, 0, total)?;
    if end < total {
        return Err(Error::Decode("not enough image data"));
    }
    if end == total {
        let mut adler = Adler::new();
        adler.update(&buf[..total]);
        verify(inflate, &mut buf, total, &adler)?;
    }

    let mut data = &buf[..total];
    let mut pixels = budget.buffer(if header.interlaced { w } else { 0 })?;
    let mut scratch = budget.buffer(row(w).ok_or(Error::TooLarge)?)?;
    for pass in passes {
        let (columns, rows) = size(pass);
        if columns == 0 {
            continue;
        }
        let &[x, y, dx, dy] = pass;
        let line = &mut scratch[..row(columns).ok_or(Error::TooLarge)?];
        line.fill(0);
        for i in 0..rows {
            let (src, rest) = data.split_at(line.len() + 1);
            data = rest;
            match bits.div_ceil(8) {
                1 => filter::in_place::<1>(src[0], &src[1..], line),
                2 => filter::in_place::<2>(src[0], &src[1..], line),
                3 => filter::in_place::<3>(src[0], &src[1..], line),
                4 => filter::in_place::<4>(src[0], &src[1..], line),
                6 => filter::in_place::<6>(src[0], &src[1..], line),
                _ => filter::in_place::<8>(src[0], &src[1..], line),
            }
            .ok_or(FILTER)?;
            let out = &mut rgba.as_chunks_mut::<4>().0[(y + i * dy) * w..][..w];
            if header.interlaced {
                expand(header, line, table, key, &mut pixels[..columns]);
                for (o, p) in out[x..].iter_mut().step_by(dx).zip(&pixels) {
                    *o = *p;
                }
            } else {
                expand(header, line, table, key, out);
            }
        }
    }
    Ok(())
}

fn expand(header: &Header, line: &[u8], table: Option<&[[u8; 4]; 256]>, key: Option<&[u8]>, out: &mut [[u8; 4]]) {
    if let Some(table) = table {
        let depth = header.depth as u32;
        let mask = (0xff >> (8 - depth)) as u8;
        // The leftmost pixel is in the high bits.
        for (out, &byte) in out.chunks_mut(8 / depth as usize).zip(line) {
            let mut byte = byte;
            for o in out {
                byte = byte.rotate_left(depth);
                *o = table[(byte & mask) as usize];
            }
        }
        return;
    }
    if header.depth == 8 {
        match header.color {
            0 => fill(line, out, |&[v]| [v, v, v, 255]),
            2 => fill(line, out, |&[r, g, b]| [r, g, b, 255]),
            4 => fill(line, out, |&[v, a]| [v, v, v, a]),
            _ => fill(line, out, |&p| p),
        }
        return;
    }
    // All 16 bits count when comparing with the transparent color.
    let alpha = |p: &[u8]| if key.is_some_and(|k| k[..p.len()] == *p) { 0 } else { 255 };
    match header.color {
        0 => fill(line, out, |p: &[u8; 2]| [p[0], p[0], p[0], alpha(p)]),
        2 => fill(line, out, |p: &[u8; 6]| [p[0], p[2], p[4], alpha(p)]),
        4 => fill(line, out, |p: &[u8; 4]| [p[0], p[0], p[0], p[2]]),
        _ => fill(line, out, |p: &[u8; 8]| [p[0], p[2], p[4], p[6]]),
    }
}

fn fill<const N: usize>(line: &[u8], out: &mut [[u8; 4]], pixel: impl Fn(&[u8; N]) -> [u8; 4]) {
    for (o, p) in out.iter_mut().zip(line.as_chunks::<N>().0) {
        *o = pixel(p);
    }
}
