//! Returns freed heap pages to the OS on Linux/glibc.
//!
//! Dropping cached frames frees their allocations back to glibc, but glibc
//! keeps them in its arenas: RSS stays at the high-water mark long after the
//! bytes are logically free. `malloc_trim(0)` asks glibc to release every
//! completely-free top-of-heap page back to the kernel. It is a no-op on
//! every other platform (and on musl, where `malloc_trim` does not exist).
//!
//! This is the crate's only `unsafe` module: the crate forbids `unsafe_code`
//! everywhere except here (see the crate root).

/// Returns trimmed memory to the OS after cache entries are dropped.
///
/// Safe to call from any thread; glibc serialises `malloc_trim` internally.
/// On non-Linux-glibc targets this is a no-op.
#[allow(unsafe_code)]
pub fn trim_allocator() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        // SAFETY: `malloc_trim` is a glibc heap-maintenance entry point taking
        // only a padding size (0 = release all free top-of-heap pages). It
        // takes no pointers, so there is nothing to alias or invalidate, and
        // it is safe to call concurrently; callers must not hold this crate's
        // cache lock across the call (the engine drops its guard first).
        let _ = unsafe { malloc_trim(0) };
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        // No trimming primitive on this platform; freed allocations are
        // already returned by the platform allocator (e.g. musl, macOS).
    }
}
