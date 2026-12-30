use super::entropy::{B, Reader, UV, UV_PROBS, Y, Y_PROBS};
use super::filter::Filter;
use super::{Context, Plane, Quant, color, inverse, planes, quantizer, tables};
use crate::{DecodedImage, filled, reserved};

fn le24(bytes: &[u8]) -> usize {
    usize::from(bytes[0]) | (usize::from(bytes[1]) << 8) | (usize::from(bytes[2]) << 16)
}

struct Header {
    map: Option<[u8; 3]>,
    simple: bool,
    sharp: i32,
    levels: [[i32; 2]; 4],
    quant: [Quant; 4],
    probs: tables::Probs,
    skip: Option<u8>,
    partitions: usize,
}

impl Header {
    fn read(r: &mut Reader<'_>) -> Option<Self> {
        if r.flag()? {
            return None;
        }
        r.flag()?; // clamping hint
        let mut absolute = false;
        let mut q = [0; 4];
        let mut f = [0; 4];
        let mut map = None;
        if r.flag()? {
            let update_map = r.flag()?;
            if r.flag()? {
                absolute = r.flag()?;
                for v in &mut q {
                    *v = r.signed(7)?;
                }
                for v in &mut f {
                    *v = r.signed(6)?;
                }
            }
            if update_map {
                let mut p = [255; 3];
                for v in &mut p {
                    if r.flag()? {
                        *v = r.number(8)? as u8;
                    }
                }
                map = Some(p);
            }
        }
        let simple = r.flag()?;
        let level = r.number(6)?;
        let sharp = r.number(3)?;
        let mut adjustments = [0; 8];
        if r.flag()? && r.flag()? {
            for v in &mut adjustments {
                *v = r.signed(6)?;
            }
        }
        let levels = f.map(|d| {
            let base = if absolute { d } else { level + d };
            let normal = base.clamp(0, 63) + adjustments[0];
            if level == 0 { [0; 2] } else { [normal.clamp(0, 63), (normal + adjustments[4]).clamp(0, 63)] }
        });
        let partitions = 1 << r.number(2)?;
        let base = r.number(7)?;
        let mut delta = [0; 5];
        for v in &mut delta {
            *v = r.signed(4)?;
        }
        let quant = q.map(|d| quantizer(if absolute { d } else { base + d }, delta));
        r.flag()?; // probability refresh applies only to subsequent frames
        let mut probs = tables::DEFAULT;
        for (p, &update) in probs
            .as_flattened_mut()
            .as_flattened_mut()
            .as_flattened_mut()
            .iter_mut()
            .zip(tables::UPDATES.as_flattened().as_flattened().as_flattened())
        {
            if r.bit(update)? {
                *p = r.number(8)? as u8;
            }
        }
        let skip = if r.flag()? { Some(r.number(8)? as u8) } else { None };
        Some(Self { map, simple, sharp, levels, quant, probs, skip, partitions })
    }
}

struct Macroblock<'a> {
    segment: usize,
    skip: bool,
    y: usize,
    modes: [usize; 16],
    uv: usize,
    left: &'a mut Context,
    top: &'a mut Context,
}

impl<'a> Macroblock<'a> {
    fn read(header: &Header, r: &mut Reader<'_>, left: &'a mut Context, top: &'a mut Context) -> Option<Self> {
        let segment = if let Some(p) = header.map {
            let high = r.bit(p[0])? as usize;
            high * 2 + r.bit(p[1 + high])? as usize
        } else {
            0
        };
        let skip = if let Some(p) = header.skip { r.bit(p)? } else { false };
        let y = r.symbol(&Y, &Y_PROBS, 0)?;
        let mut modes = [0; 16];
        if y == 4 {
            for (i, mode) in modes.iter_mut().enumerate() {
                let above = &mut top.modes[i % 4];
                let side = &mut left.modes[i / 4];
                *mode = r.symbol(&B, &tables::MODES[*above][*side], 0)?;
                *above = *mode;
                *side = *mode;
            }
        } else {
            let m = [0, 2, 3, 1][y];
            top.modes.fill(m);
            left.modes.fill(m);
        }
        let uv = r.symbol(&UV, &UV_PROBS, 0)?;
        Some(Self { segment, skip, y, modes, uv, left, top })
    }

    fn reconstruct(
        self,
        header: &Header,
        r: &mut Reader<'_>,
        planes: &mut [Plane; 3],
        mx: usize,
        my: usize,
    ) -> Option<Filter> {
        let q = header.quant[self.segment];
        let mut block = |kind: usize, x: usize, y: usize, out: &mut [i32; 16]| {
            let top = &mut self.top.nonzero[x];
            let left = &mut self.left.nonzero[y];
            let state = if self.skip {
                0
            } else {
                r.block(&header.probs, kind, usize::from(*top + *left), q[if kind == 3 { 0 } else { kind }], out)?
            };
            let nz = u8::from(state != 0);
            *top = nz;
            *left = nz;
            Some(state)
        };
        let split = self.y == 4;
        let mut data = [0; 16];
        let dc = if split || block(1, 0, 0, &mut data)? == 0 { [0; 16] } else { inverse(data, true) };
        let mut inner = split;
        for (i, plane) in planes.iter_mut().enumerate() {
            let (n, base, kind) = match i {
                0 => (4, 1, if split { 3 } else { 0 }),
                1 => (2, 5, 2),
                _ => (2, 7, 2),
            };
            let x = mx * n * 4;
            let y = my * n * 4;
            if kind != 3 {
                plane.predict(x, y, n * 4, if i == 0 { self.y } else { self.uv });
            }
            for j in 0..n * n {
                let (bx, by) = (j % n, j / n);
                let state = block(kind, base + bx, base + by, &mut data)?;
                let (px, py) = (x + 4 * bx, y + 4 * by);
                if kind == 3 {
                    plane.predict(px, py, 4, self.modes[j]);
                }
                if kind == 0 {
                    let d = dc[j];
                    if state == 0 {
                        if d != 0 {
                            plane.add_dc(px, py, d);
                            inner = true;
                        }
                    } else {
                        data[0] = d;
                        plane.add_ac(px, py, data);
                        inner = true;
                    }
                } else if state == 1 {
                    plane.add_dc(px, py, data[0]);
                    inner = true;
                } else if state == 2 {
                    plane.add_ac(px, py, data);
                    inner = true;
                }
            }
        }
        Some(Filter { level: header.levels[self.segment][split as usize], inner })
    }
}

pub(crate) fn decode(data: &[u8], canvas: Option<(usize, usize)>, max_pixels: usize) -> Option<DecodedImage> {
    let (frame, body) = data.split_first_chunk::<10>()?;
    let tag = le24(frame);
    // Displayed keyframe, profiles 0..=3.
    if tag & 0x19 != 0x10 || frame[3..6] != [0x9d, 1, 0x2a] {
        return None;
    }
    let width = usize::from(u16::from_le_bytes([frame[6], frame[7]])) & 0x3fff;
    let height = usize::from(u16::from_le_bytes([frame[8], frame[9]])) & 0x3fff;
    if width == 0 || height == 0 || width * height > max_pixels || canvas.is_some_and(|d| d != (width, height)) {
        return None;
    }
    let (control, tail) = body.split_at_checked(tag >> 5)?;
    let mut modes = Reader::new(control);
    let header = Header::read(&mut modes)?;
    let (sizes, mut rest) = tail.split_at_checked(3 * (header.partitions - 1))?;
    let mut tokens = reserved(header.partitions)?;
    for chunk in sizes.as_chunks::<3>().0 {
        let (part, remaining) = rest.split_at_checked(le24(chunk))?;
        tokens.push(Reader::new(part));
        rest = remaining;
    }
    tokens.push(Reader::new(rest));

    let (cols, rows) = (width.div_ceil(16), height.div_ceil(16));
    // Secure the largest contiguous allocation before smaller planes can
    // split a free RGBA buffer in a memory-limited Wasm instance.
    let mut pixels = reserved(width * height)?;
    let mut frame = planes(cols, rows)?;
    let mut above = filled(cols, Context::default())?;
    let mut filters = reserved(cols * rows)?;
    for y in 0..rows {
        let mut left = Context::default();
        let r = &mut tokens[y % header.partitions];
        for (x, top) in above.iter_mut().enumerate() {
            let mb = Macroblock::read(&header, &mut modes, &mut left, top)?;
            filters.push(mb.reconstruct(&header, r, &mut frame, x, y)?);
        }
    }
    // Prediction always sees unfiltered neighboring pixels.
    for (i, filter) in filters.into_iter().enumerate() {
        filter.apply(&mut frame, i % cols, i / cols, header.simple, header.sharp);
    }
    color::rgba(&frame, width, height, &mut pixels);
    Some(DecodedImage { width, height, pixels })
}
