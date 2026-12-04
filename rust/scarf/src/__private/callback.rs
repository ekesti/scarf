use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::wire::{WireError, WireReader, WireWriter};

/// Single-slot Go trampoline function pointer signature.
///
/// All arguments are `usize` so `purego.NewCallback` works identically across
/// Linux, macOS, and Windows (amd64 & arm64) while using only one global slot.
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

fn try_load_trampoline() -> Option<GoTrampolineFn> {
    let raw = TRAMPOLINE.load(Ordering::Acquire);
    if raw == 0 {
        return None;
    }

    // SAFETY: `raw` is registered by Go's runtime via `purego.NewCallback` with
    // the exact `GoTrampolineFn` C ABI.
    Some(unsafe { std::mem::transmute::<usize, GoTrampolineFn>(raw) })
}

fn slice_ptr(s: &[u8]) -> usize {
    if s.is_empty() { 0 } else { s.as_ptr() as usize }
}

/// Invokes a Go callback through the single-slot trampoline and passes the
/// decoded response reader to `decode`. Responses up to 256 bytes stay on the
/// stack with zero heap allocations; larger responses drain into a `Vec<u8>`
/// without re-executing the callback.
pub fn invoke_and_decode<T, F>(cb_id: u64, method_id: usize, req: &[u8], decode: F) -> T
where
    F: FnOnce(&mut WireReader<'_>) -> Result<T, WireError>,
{
    let tramp = try_load_trampoline().expect("scarf: callback trampoline not initialized");
    let mut stack_buf = [0u8; STACK_OUT_CAP];
    let mut meta = OutMeta::default();

    let status = tramp(
        cb_id as usize,
        method_id,
        slice_ptr(req),
        req.len(),
        stack_buf.as_mut_ptr() as usize,
        stack_buf.len(),
        (&mut meta as *mut OutMeta) as usize,
    );

    let mut heap_buf = Vec::new();
    let (final_status, bytes): (usize, &[u8]) = if status == CB_STATUS_NEED_BUF {
        heap_buf.resize(meta.len, 0);
        let mut drain_meta = OutMeta {
            len: 0,
            drain_token: meta.drain_token,
        };
        let st = tramp(
            meta.drain_token,
            CB_METHOD_DRAIN,
            0,
            0,
            slice_ptr(&heap_buf),
            heap_buf.len(),
            (&mut drain_meta as *mut OutMeta) as usize,
        );
        heap_buf.truncate(drain_meta.len);
        (st, &heap_buf)
    } else {
        (status, &stack_buf[..meta.len.min(STACK_OUT_CAP)])
    };

    match final_status {
        CB_STATUS_OK => {
            let mut r = WireReader::new(bytes);
            decode(&mut r).unwrap_or_else(|e| super::abi::wire_decode_panic(e))
        }
        CB_STATUS_ERR | CB_STATUS_PANIC => {
            let msg = std::str::from_utf8(bytes).unwrap_or("go callback error");
            panic!("go callback error: {msg}");
        }
        other => panic!("unexpected go callback status {other}"),
    }
}

/// Notifies Go to unregister an owned callback handle when its Rust proxy
/// drops.
pub fn drop_callback(cb_id: u64) {
    if cb_id == 0 {
        return;
    }
    let Some(tramp) = try_load_trampoline() else {
        return;
    };
    let _ = tramp(cb_id as usize, CB_METHOD_DROP, 0, 0, 0, 0, 0);
}

/// Completes a pending Go async call from a Rust worker thread.
pub fn complete_async(cb_id: u64, status: usize, payload: &[u8]) {
    if cb_id == 0 {
        return;
    }
    let Some(tramp) = try_load_trampoline() else {
        return;
    };
    let method = match status {
        super::abi::STATUS_OK => CB_METHOD_ASYNC_OK,
        super::abi::STATUS_ERR => CB_METHOD_ASYNC_ERR,
        _ => CB_METHOD_ASYNC_PANIC,
    };
    let _ = tramp(
        cb_id as usize,
        method,
        slice_ptr(payload),
        payload.len(),
        0,
        0,
        0,
    );
}

/// Cooperative cancellation token passed to `#[scarf(export(async))]`
/// functions. Triggered automatically when Go's `context.Context` is canceled
/// or times out.
#[derive(Clone, Debug, Default)]
pub struct CancelToken {
    canceled: Arc<AtomicBool>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.canceled.store(true, Ordering::Release);
    }

    pub fn is_canceled(&self) -> bool {
        self.canceled.load(Ordering::Acquire)
    }

    pub fn into_raw_handle(self) -> u64 {
        super::handle::arc_into_handle(self.canceled)
    }

    /// Cancels a token given its raw handle without consuming ownership.
    ///
    /// # Safety
    /// `handle` must be 0 or a live handle created by
    /// [`Self::into_raw_handle`].
    pub unsafe fn cancel_raw_handle(handle: u64) {
        if handle != 0 {
            let flag = unsafe { super::handle::borrow_handle::<AtomicBool>(handle) };
            flag.store(true, Ordering::Release);
        }
    }

    /// Drops a raw cancel handle created by [`Self::into_raw_handle`].
    ///
    /// # Safety
    /// `handle` must be 0 or a live handle created by
    /// [`Self::into_raw_handle`], and must not be dropped more than once.
    pub unsafe fn drop_raw_handle(handle: u64) {
        unsafe { super::handle::drop_handle::<AtomicBool>(handle) };
    }
}

pub fn encode_req<F: FnOnce(&mut WireWriter)>(f: F) -> Vec<u8> {
    let mut w = WireWriter::new();
    f(&mut w);

    w.into_vec()
}
