//! CPU nanoseconds on macOS and Linux, elapsed nanoseconds elsewhere.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn now() -> u128 {
    let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: clock_gettime writes a timespec to the valid output pointer on success.
    let result = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, time.as_mut_ptr()) };
    assert_eq!(result, 0, "{}", std::io::Error::last_os_error());
    // SAFETY: the call succeeded.
    let time = unsafe { time.assume_init() };
    time.tv_sec as u128 * 1_000_000_000 + time.tv_nsec as u128
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn now() -> u128 {
    use std::{sync::OnceLock, time::Instant};
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos()
}
