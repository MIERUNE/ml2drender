//! Static video fixtures share the image source's quad. For VP8, the first
//! keyframe can go through the renderer's WebP decoder without transcoding.

use serde_json::{Value, json};

pub(super) fn local_webm(url: &str) -> bool {
    url.strip_prefix("local://video/")
        .and_then(|v| v.strip_suffix(".webm"))
        .is_some_and(|name| !name.is_empty() && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c)))
}

/// Called by static_fixture after ruling out operations and timed fades.
pub(super) fn use_still_frame(style: &mut Value) {
    let Some(layers) = style["layers"].as_array() else { return };
    let Some(sources) = style["sources"].as_object() else { return };
    let Some((id, src)) = sources.iter().next() else { return };
    if sources.len() != 1
        || src["type"] != "video"
        || src.get("url").is_some()
        || !layers.iter().any(|l| l["source"] == *id)
        || layers
            .iter()
            .filter(|l| l["source"] == *id)
            .any(|l| l["type"] != "raster" || l["paint"]["raster-fade-duration"] != 0)
    {
        return;
    }
    let Some([url]) = src["urls"].as_array().map(Vec::as_slice) else { return };
    if !url.as_str().is_some_and(local_webm) {
        return;
    }
    let id = id.clone();
    let image = json!({"type":"image","coordinates":src["coordinates"],"url":url});
    style["sources"][id] = image;
}

// Read just the EBML prefix through the first SimpleBlock. A segment can
// have an unknown size or extend beyond the end of the available stream.
fn vint(input: &mut &[u8], id: bool) -> Option<u64> {
    let n = input.first()?.leading_zeros() as usize + 1;
    if n > 8 || id && n > 4 {
        return None;
    }
    let (bytes, rest) = input.split_at_checked(n)?;
    *input = rest;
    let value = bytes.iter().fold(0_u64, |v, &b| (v << 8) | u64::from(b));
    Some(if id { value } else { value & ((1 << (7 * n)) - 1) })
}

fn field(mut data: &[u8], wanted: u64) -> Option<&[u8]> {
    while !data.is_empty() {
        let id = vint(&mut data, true)?;
        let size = vint(&mut data, false)?;
        let size = if id == 0x18538067 { size.min(data.len() as u64) } else { size };
        let (payload, rest) = data.split_at_checked(usize::try_from(size).ok()?)?;
        if id == wanted {
            return Some(payload);
        }
        data = rest;
    }
    None
}

pub(super) fn first_frame(data: &[u8]) -> Option<Vec<u8>> {
    let header = field(data, 0x1a45dfa3)?;
    if field(header, 0x4282)? != b"webm" {
        return None;
    }
    let segment = field(data, 0x18538067)?;
    let track = field(field(segment, 0x1654ae6b)?, 0xae)?;
    if field(track, 0xd7)? != [1] || field(track, 0x83)? != [1] || field(track, 0x86)? != b"V_VP8" {
        return None;
    }
    let cluster = field(segment, 0x1f43b675)?;
    if field(cluster, 0xe7)? != [0] {
        return None;
    }
    // Track 1, time 0, keyframe, no lacing. Check the VP8 keyframe signature.
    let vp8 = field(cluster, 0xa3)?.strip_prefix(&[0x81, 0, 0, 0x80])?;
    if vp8.len() < 10 || vp8[0] & 1 != 0 || vp8[3..6] != [0x9d, 0x01, 0x2a] {
        return None;
    }
    let len = u32::try_from(vp8.len()).ok()?;
    let riff_size = len.checked_add(12 + (len & 1))?;
    let mut out = Vec::from(*b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WEBPVP8 ");
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(vp8);
    if len & 1 != 0 {
        out.push(0);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_convert_static_local_video() {
        let s = json!({"sources":{"v":{"type":"video","urls":["local://video/clip.webm"],"coordinates":[[1,0],[2,0],[2,1],[1,1]]}},
            "layers":[{"type":"raster","source":"v","paint":{"raster-fade-duration":0}}]});
        let mut flat = s.clone();
        super::super::static_fixture(&mut flat);
        assert_eq!(flat["sources"]["v"]["type"], "image");
        assert_eq!(flat["sources"]["v"]["url"], s["sources"]["v"]["urls"][0]);
        assert_eq!(flat["sources"]["v"]["coordinates"], s["sources"]["v"]["coordinates"]);
        let mut timed = s.clone();
        timed["metadata"]["test"]["operations"] = json!([["wait", 100]]);
        let mut path = s.clone();
        path["sources"]["v"]["urls"] = json!(["local://video/../clip.webm"]);
        let mut fade = s;
        fade["layers"][0]["paint"]["raster-fade-duration"] = json!(100);
        for mut other in [timed, path, fade] {
            super::super::static_fixture(&mut other);
            assert_eq!(other["sources"]["v"]["type"], "video");
        }
    }

    #[test]
    fn preserve_the_vp8_payload_and_pad_odd_lengths() {
        fn element(id: &[u8], data: &[u8]) -> Vec<u8> {
            assert!(data.len() < 127);
            [id, &[0x80 | data.len() as u8], data].concat()
        }
        let webm = |flags| {
            let header = element(&[0x1a, 0x45, 0xdf, 0xa3], &element(&[0x42, 0x82], b"webm"));
            let track = element(&[0xae], &[0xd7, 0x81, 1, 0x83, 0x81, 1, 0x86, 0x85, b'V', b'_', b'V', b'P', b'8']);
            let tracks = element(&[0x16, 0x54, 0xae, 0x6b], &track);
            let block = element(&[0xa3], &[0x81, 0, 0, flags, 0, 0, 0, 0x9d, 1, 0x2a, 1, 0, 1, 0, 42]);
            let cluster = element(&[0x1f, 0x43, 0xb6, 0x75], &[vec![0xe7, 0x81, 0], block].concat());
            let segment = element(&[0x18, 0x53, 0x80, 0x67], &[tracks, cluster].concat());
            [header, segment].concat()
        };
        let data = webm(0x80);
        let wrapped = first_frame(&data).unwrap();
        assert_eq!(&wrapped[..20], b"RIFF\x18\0\0\0WEBPVP8 \x0b\0\0\0");
        assert_eq!(&wrapped[20..31], &data[data.len() - 11..]);
        assert_eq!(wrapped[31], 0);
        for len in 0..data.len() {
            assert!(first_frame(&data[..len]).is_none());
        }
        assert!(first_frame(&webm(0)).is_none());
        assert!(first_frame(&webm(0x82)).is_none());
    }

    #[test]
    fn reject_truncated_or_invalid_elements() {
        for bytes in [&[0u8][..], &[0xa3, 0xff, 0], &[0xa3, 0], &[0xa3, 0x40]] {
            assert!(field(bytes, 0xa3).is_none());
        }
        assert_eq!(field(&[0xa1, 0x80, 0xa3, 0x82, 1, 2], 0xa3), Some(&[1, 2][..]));
    }
}
