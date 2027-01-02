//! Host inputs are zero-initialized and stay owned by this instance. Host
//! addresses are lookup keys only, never the source of a Rust reference.
use super::{OUT, RENDERERS, encoded, set_out};
use std::cell::{OnceCell, RefCell};

const DEFAULT_BYTES: usize = 128 << 20;
const PAGE_SIZE: usize = 65536;
const MAX_INPUTS: usize = 256;

thread_local! {
    static LIMIT: OnceCell<usize> = const { OnceCell::new() };
}

/// Set the renderer's budgets to match the maximum of the imported memory.
/// Called once by the host before any allocation or view. Older hosts that
/// supply the default memory can omit this call.
#[unsafe(no_mangle)]
pub extern "C" fn init_memory_limit(bytes: usize) -> u32 {
    if !(8 << 20..=1usize << 31).contains(&bytes) || !bytes.is_multiple_of(PAGE_SIZE) {
        return 0;
    }
    LIMIT.with(|limit| u32::from(limit.set(bytes).is_ok()))
}

// This budget is shared by nested calls and all renderers in the instance.
pub(super) fn input_limit() -> usize {
    LIMIT.with(|limit| *limit.get_or_init(|| DEFAULT_BYTES) / 2)
}

#[derive(Default)]
struct Inputs {
    buffers: Vec<Vec<u8>>,
    used: usize,
}

thread_local! {
    static INPUTS: RefCell<Inputs> = RefCell::default();
}

/// Reserve writable input memory. Zero means empty input or allocation failure.
#[unsafe(no_mangle)]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    INPUTS.with(|cell| {
        let Ok(mut inputs) = cell.try_borrow_mut() else { return std::ptr::null_mut() };
        if len == 0 || len > input_limit() - inputs.used || inputs.buffers.len() >= MAX_INPUTS {
            return std::ptr::null_mut();
        }
        let mut buf = Vec::new();
        if inputs.buffers.try_reserve(1).is_err() || buf.try_reserve_exact(len).is_err() {
            return std::ptr::null_mut();
        }
        buf.resize(len, 0);
        let ptr = buf.as_mut_ptr();
        inputs.buffers.push(buf);
        inputs.used += len;
        ptr
    })
}

/// Only an exact pair returned by alloc can release an input.
#[unsafe(no_mangle)]
pub extern "C" fn dealloc(ptr: *mut u8, len: usize) {
    INPUTS.with(|cell| {
        let Ok(mut inputs) = cell.try_borrow_mut() else { return };
        if let Some(i) = inputs.buffers.iter().position(|buf| std::ptr::eq(buf.as_ptr(), ptr) && buf.len() == len) {
            inputs.buffers.swap_remove(i);
            inputs.used -= len;
        }
    });
}

// The two revision exports reserve zero for stale revisions.
pub(super) trait Failure {
    const FAILED: Self;
}
impl Failure for i32 {
    const FAILED: Self = -1;
}
impl Failure for u32 {
    const FAILED: Self = 0;
}
impl Failure for usize {
    const FAILED: Self = 0;
}
impl Failure for () {
    const FAILED: Self = ();
}
impl Failure for *const u8 {
    const FAILED: Self = std::ptr::null();
}

pub(super) fn fail<T: Failure>(message: &'static [u8]) -> T {
    let mut data = Vec::new();
    if data.try_reserve_exact(message.len()).is_ok() {
        data.extend_from_slice(message);
    }
    set_out(data);
    T::FAILED
}

fn region(bytes: &[u8], ptr: *const u8, len: usize) -> Option<&[u8]> {
    let offset = (ptr as usize).checked_sub(bytes.as_ptr() as usize)?;
    bytes.get(offset..)?.get(..len)
}

pub(super) fn with_inputs<const N: usize, T: Failure>(
    ranges: [(*const u8, usize); N],
    call: impl FnOnce([&[u8]; N]) -> T,
) -> T {
    INPUTS.with_borrow(|inputs| {
        let mut slices = [&[][..]; N];
        for ((ptr, len), slot) in ranges.into_iter().zip(&mut slices) {
            if len != 0 {
                let Some(bytes) = inputs.buffers.iter().find_map(|b| region(b, ptr, len)) else {
                    return fail(b"Invalid Wasm input buffer");
                };
                *slot = bytes;
            }
        }
        call(slices)
    })
}

// Only encoders may also borrow the current output or settled RGBA. Finish
// reading before replacing OUT, even when it owns the input allocation.
pub(super) fn encode_input(
    ptr: *const u8,
    len: usize,
    encode: impl Fn(&[u8]) -> Result<Vec<u8>, ml2d_render::Error>,
) -> u32 {
    let previous = OUT.with_borrow(|out| region(out.as_bytes(), ptr, len).map(&encode));
    if let Some(result) = previous {
        return encoded(result);
    }
    super::clear_out();
    let retained = RENDERERS.with(|cell| {
        let renderers = cell.try_borrow().ok()?;
        let data = renderers.entries.iter().find_map(|(_, r)| {
            let (pixels, _, _) = r.retained_rgba()?;
            region(pixels, ptr, len)
        })?;
        Some(encode(data))
    });
    if let Some(result) = retained {
        return encoded(result);
    }
    with_inputs([(ptr, len)], |[data]| encoded(encode(data)))
}

#[cfg(test)]
pub(super) fn input(data: &[u8]) -> *mut u8 {
    let ptr = alloc(data.len());
    INPUTS.with_borrow_mut(|inputs| inputs.buffers.last_mut().unwrap().copy_from_slice(data));
    ptr
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_limit_is_page_aligned_and_fixed_before_use() {
        assert_eq!(init_memory_limit(0), 0);
        assert_eq!(init_memory_limit((8 << 20) - PAGE_SIZE), 0);
        assert_eq!(init_memory_limit((8 << 20) + 1), 0);
        assert_eq!(init_memory_limit(16 << 20), 1);
        assert_eq!(input_limit(), 8 << 20);
        assert_eq!(init_memory_limit(32 << 20), 0);
        assert!(alloc((8 << 20) + 1).is_null());
        assert!(!super::super::fits_frame(2048, 2048, 1.0, 0));
        assert!(super::super::fits_frame(1024, 1024, 1.0, 0));
    }

    #[test]
    fn default_budget_cannot_be_lowered_after_allocation() {
        let ptr = alloc(1);
        assert_eq!(input_limit(), DEFAULT_BYTES / 2);
        assert_eq!(init_memory_limit(8 << 20), 0);
        dealloc(ptr, 1);
    }

    #[test]
    fn allocation_failure_and_recovery() {
        assert!(alloc(usize::MAX).is_null());
        assert!(alloc(input_limit() + 1).is_null());
        let ptr = alloc(16);
        assert!(!ptr.is_null());
        assert!(alloc(input_limit() - 15).is_null());
        with_inputs([(ptr.cast_const(), 16)], |[buf]| assert_eq!(buf, &[0; 16]));
        dealloc(ptr, 16);
        INPUTS.with_borrow(|inputs| assert_eq!(inputs.used, 0));
    }

    #[test]
    fn live_allocation_count_is_bounded_and_slots_are_reusable() {
        let pointers: Vec<_> = (0..MAX_INPUTS).map(|_| alloc(1)).collect();
        assert!(pointers.iter().all(|p| !p.is_null()));
        assert!(alloc(1).is_null());
        for p in pointers {
            dealloc(p, 1);
        }
        let p = alloc(1);
        assert!(!p.is_null());
        dealloc(p, 1);
    }
}
