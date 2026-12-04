use std::sync::Arc;

/// Transfers ownership of `val` into an opaque 64-bit handle backed by
/// `Arc<T>`.
pub fn into_handle<T>(val: T) -> u64 {
    Arc::into_raw(Arc::new(val)) as usize as u64
}

/// Transfers an existing `Arc<T>` into an opaque 64-bit handle.
pub fn arc_into_handle<T>(val: Arc<T>) -> u64 {
    Arc::into_raw(val) as usize as u64
}

/// Borrows `&T` from an opaque handle for the duration of a synchronous FFI
/// call.
///
/// # Safety
/// `handle` must be a live handle created by [`into_handle`] for the exact type
/// `T`, and must not be dropped while the returned reference is alive.
pub unsafe fn borrow_handle<'a, T>(handle: u64) -> &'a T {
    assert!(handle != 0, "scarf: null object handle");
    unsafe { &*(handle as usize as *const T) }
}

/// Clones the underlying `Arc<T>` without consuming the handle.
///
/// # Safety
/// Same preconditions as [`borrow_handle`].
pub unsafe fn clone_handle<T>(handle: u64) -> Arc<T> {
    assert!(handle != 0, "scarf: null object handle");
    let ptr = handle as usize as *const T;
    unsafe {
        Arc::increment_strong_count(ptr);
        Arc::from_raw(ptr)
    }
}

/// Releases one handle reference previously created by [`into_handle`].
///
/// # Safety
/// `handle` must be 0 or a valid live handle for `T`, and must not be dropped
/// twice.
pub unsafe fn drop_handle<T>(handle: u64) {
    if handle != 0 {
        unsafe {
            drop(Arc::from_raw(handle as usize as *const T));
        }
    }
}
