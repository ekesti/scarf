use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::wire::{WireReader, WireWriter};

/// Single-slot Go trampoline function pointer signature.
///
/// Arguments are strictly `usize` so `purego.NewCallback` works uniformly on
/// Linux, macOS, and Windows (amd64 & arm64) while consuming only 1 global slot.
pub type GoTrampolineFn = extern "C" fn(
    cb_id: usize,
    method_id: usize,
    req_ptr: usize,
    req_len: usize,
    out_ptr: usize,
    out_cap: usize,
    out_meta: usize,
) -> usize;

pub const CB_STATUS_OK: usize = 0;
pub const CB_STATUS_ERR: usize = 1;
pub const CB_STATUS_PANIC: usize = 2;
pub const CB_STATUS_NEED_BUF: usize = 3;

pub const CB_METHOD_DROP: usize = usize::MAX;
pub const CB_METHOD_DRAIN: usize = usize::MAX - 1;
pub const CB_METHOD_ASYNC_OK: usize = usize::MAX - 2;
pub const CB_METHOD_ASYNC_ERR: usize = usize::MAX - 3;
pub const CB_METHOD_ASYNC_PANIC: usize = usize::MAX - 4;

const STACK_OUT_CAP: usize = 256;

#[repr(C)]
#[derive(Default)]
struct OutMeta {
    len: usize,
    drain_token: usize,
}

static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);

/// Registers the process-wide Go single-slot callback trampoline.
pub fn set_trampoline(fn_ptr: usize) {
    TRAMPOLINE.store(fn_ptr, Ordering::Release);
}

fn load_trampoline() -> GoTrampolineFn {
    let raw = TRAMPOLINE.load(Ordering::Acquire);
    assert!(raw != 0, "rustbridge: callback trampoline not initialized");
    // SAFETY: `raw` is registered by Go's runtime via `purego.NewCallback` with
    // the exact `GoTrampolineFn` C ABI.
    unsafe { std::mem::transmute::<usize, GoTrampolineFn>(raw) }
}

/// Invokes a method on a Go callback through the single-slot trampoline.
/// Uses a 256-byte stack buffer on the fast path (0 heap allocations) and
/// transparently drains larger responses without re-executing the callback.
pub fn invoke_callback(cb_id: u64, method_id: usize, req: &[u8]) -> Result<Vec<u8>, String> {
    let tramp = load_trampoline();
    let mut stack_buf = [0u8; STACK_OUT_CAP];
    let mut meta = OutMeta::default();

    let status = tramp(
        cb_id as usize,
        method_id,
        if req.is_empty() {
            0
        } else {
            req.as_ptr() as usize
        },
        req.len(),
        stack_buf.as_mut_ptr() as usize,
        stack_buf.len(),
        (&mut meta as *mut OutMeta) as usize,
    );

    let (final_status, payload) = if status == CB_STATUS_NEED_BUF {
        let mut heap_buf = vec![0u8; meta.len];
        let mut drain_meta = OutMeta {
            len: 0,
            drain_token: meta.drain_token,
        };
        let st = tramp(
            meta.drain_token,
            CB_METHOD_DRAIN,
            0,
            0,
            if heap_buf.is_empty() {
                0
            } else {
                heap_buf.as_mut_ptr() as usize
            },
            heap_buf.len(),
            (&mut drain_meta as *mut OutMeta) as usize,
        );
        heap_buf.truncate(drain_meta.len);
        (st, heap_buf)
    } else {
        (status, stack_buf[..meta.len.min(STACK_OUT_CAP)].to_vec())
    };

    match final_status {
        CB_STATUS_OK => Ok(payload),
        CB_STATUS_ERR | CB_STATUS_PANIC => {
            let msg =
                String::from_utf8(payload).unwrap_or_else(|_| "go callback error".to_string());
            Err(msg)
        }
        other => Err(format!("unexpected go callback status {other}")),
    }
}

/// Notifies Go to unregister an owned callback handle when its Rust proxy drops.
pub fn drop_callback(cb_id: u64) {
    let raw = TRAMPOLINE.load(Ordering::Acquire);
    if raw == 0 || cb_id == 0 {
        return;
    }
    let tramp: GoTrampolineFn = unsafe { std::mem::transmute::<usize, GoTrampolineFn>(raw) };
    let _ = tramp(cb_id as usize, CB_METHOD_DROP, 0, 0, 0, 0, 0);
}

/// Completes a pending Go async call from a Rust worker thread.
pub fn complete_async(cb_id: u64, status: usize, payload: &[u8]) {
    let raw = TRAMPOLINE.load(Ordering::Acquire);
    if raw == 0 || cb_id == 0 {
        return;
    }
    let method = match status {
        crate::STATUS_OK => CB_METHOD_ASYNC_OK,
        crate::STATUS_ERR => CB_METHOD_ASYNC_ERR,
        _ => CB_METHOD_ASYNC_PANIC,
    };
    let tramp: GoTrampolineFn = unsafe { std::mem::transmute::<usize, GoTrampolineFn>(raw) };
    let _ = tramp(
        cb_id as usize,
        method,
        if payload.is_empty() {
            0
        } else {
            payload.as_ptr() as usize
        },
        payload.len(),
        0,
        0,
        0,
    );
}

/// Cooperative cancellation token passed to `#[rb_export(async)]` functions.
/// Triggered automatically when Go's `context.Context` is canceled or times out.
#[derive(Clone, Debug, Default)]
pub struct CancelToken {
    canceled: Arc<AtomicBool>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self {
            canceled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn cancel(&self) {
        self.canceled.store(true, Ordering::Release);
    }

    pub fn is_canceled(&self) -> bool {
        self.canceled.load(Ordering::Acquire)
    }

    pub fn into_raw_handle(self) -> u64 {
        crate::handle::arc_into_handle(self.canceled)
    }

    /// Cancels a token given its raw handle without consuming ownership.
    ///
    /// # Safety
    /// `handle` must be 0 or a live handle created by [`Self::into_raw_handle`].
    pub unsafe fn cancel_raw_handle(handle: u64) {
        if handle != 0 {
            let flag = unsafe { crate::handle::borrow_handle::<AtomicBool>(handle) };
            flag.store(true, Ordering::Release);
        }
    }

    /// Drops a raw cancel handle created by [`Self::into_raw_handle`].
    ///
    /// # Safety
    /// `handle` must be 0 or a live handle created by [`Self::into_raw_handle`],
    /// and must not be dropped more than once.
    pub unsafe fn drop_raw_handle(handle: u64) {
        unsafe { crate::handle::drop_handle::<AtomicBool>(handle) };
    }
}

/// Convenience helper for encoding callback requests cleanly.
pub fn encode_req<F: FnOnce(&mut WireWriter)>(f: F) -> Vec<u8> {
    let mut w = WireWriter::new();
    f(&mut w);
    w.into_vec()
}

/// Convenience helper for decoding callback responses cleanly.
pub fn decode_resp<T, F: FnOnce(&mut WireReader<'_>) -> Result<T, crate::wire::WireError>>(
    bytes: &[u8],
    f: F,
) -> T {
    let mut r = WireReader::new(bytes);
    f(&mut r).unwrap_or_else(|e| crate::wire_decode_panic(e))
}
