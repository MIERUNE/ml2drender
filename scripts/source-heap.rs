// Benchmark-only Wasm allocator. See bench-source-edits.md for the instrumented build.
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
static LIVE: AtomicUsize = AtomicUsize::new(0);
#[unsafe(no_mangle)]
pub extern "C" fn live_bytes() -> usize {
    LIVE.load(Relaxed)
}
#[global_allocator]
static ALLOC: Counting = Counting;
struct Counting;
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            LIVE.fetch_add(layout.size(), Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, n: usize) -> *mut u8 {
        let p = unsafe { System.realloc(ptr, layout, n) };
        if !p.is_null() {
            LIVE.fetch_add(n.wrapping_sub(layout.size()), Relaxed);
        }
        p
    }
}
