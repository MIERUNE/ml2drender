//! Test-only counters, deliberately absent from timed builds.
use crate::{Renderer, camera::Scene, hash::HashSet, render};
use serde_json::json;
use std::cell::Cell;

#[derive(Default, Clone, Copy)]
pub(crate) struct Work {
    pub hits: usize,
    pub builds: usize,
    pub patches: usize,
    pub uncached: usize,
    pub placement_attempts: usize,
    pub reused_placements: usize,
    pub projected_points: usize,
    pub decoded_glyphs: usize,
    pub tile_evictions: usize,
    pub bucket_evictions: usize,
}

thread_local! {
    pub(crate) static WORK: Cell<Work> = Cell::default();
}

pub(crate) fn record(f: impl FnOnce(&mut Work)) {
    WORK.with(|work| {
        let mut w = work.get();
        f(&mut w);
        work.set(w);
    });
}

// Count capacity, including unused slots, once per owned buffer.
pub(crate) fn bytes<T>(v: &Vec<T>) -> usize {
    v.capacity() * size_of::<T>()
}

fn snapshots(r: &Renderer) -> (HashSet<((crate::tile::TileId, crate::tile::TileId, u8), render::BucketKey)>, usize) {
    let mut resident = HashSet::default();
    let mut size = 0;
    // The fixture has one source. Include both data and canonical tiles.
    for (&tile, buckets) in r.sources["g"].buckets().unwrap().borrow().iter() {
        for (&key, bucket) in buckets.borrow().iter() {
            resident.insert((tile, key));
            size += render::cache_bytes(bucket.as_ref());
        }
    }
    (resident, size)
}

#[test]
fn cache_replay_matches_fresh_and_preserves_paint_only_layout() {
    let scene = Scene::new();
    let mut r = scene.renderer();
    let mut previous = HashSet::default();
    let mut seen = HashSet::default();
    let mut trace = Vec::new();
    let mut animation = Vec::new();
    let mut initial = Vec::new();
    let mut evictions = 0;
    let mut rebuilds = 0;
    let mut pending = false;
    let mut last_fade_pending = false;
    let mut globe_points = 0;
    for (i, &step) in scene.steps.iter().enumerate() {
        WORK.take();
        let (image, more) = scene.frame(&mut r, step);
        let work = WORK.take();
        if step.phase == "globe" {
            globe_points += work.projected_points;
        }
        let (now, bucket_bytes) = snapshots(&r);
        let (glyphs, bitmap_bytes) = r.glyphs.store.bitmap_stats();
        let rebuilt = now.difference(&previous).filter(|key| seen.contains(*key)).count();
        seen.extend(now.iter().copied());
        evictions += work.bucket_evictions;
        rebuilds += rebuilt;
        trace.push(json!({
            "frame":i,"phase":step.phase,"hits":work.hits,"builds":work.builds,"uncached":work.uncached,
            "placements":work.placement_attempts,"tileEvictions":work.tile_evictions,
            "projectedPoints":work.projected_points,"glyphDecodes":work.decoded_glyphs,
            "bucketEvictions":work.bucket_evictions,"returningBuckets":rebuilt,
            "residentBuckets":now.len(),"bucketBufferBytes":bucket_bytes,
            "glyphs":glyphs,"glyphBitmapBytes":bitmap_bytes,"pending":more
        }));
        previous = now;

        let mut fresh = scene.renderer();
        if step.time.is_some() {
            // A fade has history. Replay its entire prefix with the same clock.
            animation.push(step);
            for &prior in &animation[..animation.len() - 1] {
                scene.frame(&mut fresh, prior);
            }
            pending |= more;
            last_fade_pending = more;
        }
        let (expected, active) = scene.frame(&mut fresh, step);
        assert_eq!(active, more, "frame {i}");
        assert!(image == expected, "frame {i} ({}) differs from fresh replay", step.phase);
        if step.time.is_some() && !more {
            let mut still = scene.renderer();
            let (reference, _) = scene.frame(&mut still, crate::camera::Step { time: None, ..step });
            assert!(image == reference, "settled frame {i}");
        }
        match step.phase {
            "cold" => {
                assert!(work.builds > 0 && bucket_bytes > 0 && bitmap_bytes > 0);
                initial = image;
            }
            "warm" | "unrelated" | "paint" | "reset" => {
                assert_eq!((work.builds, work.uncached), (0, 0), "frame {i}");
                assert!(work.hits > 0);
                assert_eq!(image != initial, step.phase == "paint");
            }
            _ => {}
        }
    }
    assert!(pending && !last_fade_pending);
    assert!(globe_points > 0);
    assert!(evictions > 0 && rebuilds > 0);
    if std::env::var_os("ML2D_CACHE_TRACE").is_some() {
        println!("CACHE_TRACE={}", serde_json::Value::Array(trace));
    }
}
