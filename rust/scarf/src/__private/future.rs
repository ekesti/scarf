use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};

use super::abi::{STATUS_ERR, STATUS_OK, STATUS_PENDING, ScarfBuf, catch_ffi, write_out_buf};
use super::callback::wake_go;

/// Encoded outcome produced when a bridged Rust `Future` resolves.
pub struct FutureResult {
    pub status: usize,
    pub payload: Vec<u8>,
}

impl FutureResult {
    pub const fn ok(payload: Vec<u8>) -> Self {
        Self {
            status: STATUS_OK,
            payload,
        }
    }

    pub const fn err(payload: Vec<u8>) -> Self {
        Self {
            status: STATUS_ERR,
            payload,
        }
    }
}

struct GoWaker {
    wake_cb_id: AtomicU64,
}

impl Wake for GoWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        let id = self.wake_cb_id.load(Ordering::Acquire);
        if id != 0 {
            wake_go(id);
        }
    }
}

type BoxFuture = Pin<Box<dyn Future<Output = FutureResult> + Send + 'static>>;

struct ScarfFuture {
    fut: Mutex<Option<BoxFuture>>,
    waker: Arc<GoWaker>,
}

/// Boxes a `Future` into an opaque handle polled and dropped by Go's runtime.
pub fn into_future_handle<F>(fut: F) -> usize
where
    F: Future<Output = FutureResult> + Send + 'static,
{
    let boxed = Box::new(ScarfFuture {
        fut: Mutex::new(Some(Box::pin(fut))),
        waker: Arc::new(GoWaker {
            wake_cb_id: AtomicU64::new(0),
        }),
    });
    Box::into_raw(boxed) as usize
}

/// Polls a boxed Rust `Future` once, returning `STATUS_PENDING`, `STATUS_OK`,
/// `STATUS_ERR`, or `STATUS_PANIC`.
///
/// # Safety
/// `handle` must be a live handle returned by [`into_future_handle`] and not
/// yet passed to [`drop_future_handle`]. `out_buf` must be null or a valid
/// writable pointer to `ScarfBuf`.
pub unsafe fn poll_future_handle(handle: usize, wake_cb_id: u64, out_buf: *mut ScarfBuf) -> usize {
    if handle == 0 {
        return unsafe { catch_ffi(out_buf, || panic!("scarf: null future handle")) };
    }
    let sf = unsafe { &*(handle as *const ScarfFuture) };
    sf.waker.wake_cb_id.store(wake_cb_id, Ordering::Release);

    let Ok(mut guard) = sf.fut.lock() else {
        return unsafe { catch_ffi(out_buf, || panic!("scarf: future mutex poisoned")) };
    };

    let Some(mut fut) = guard.take() else {
        return unsafe { catch_ffi(out_buf, || panic!("scarf: future polled after completion")) };
    };

    let waker = Waker::from(Arc::clone(&sf.waker));
    let mut cx = Context::from_waker(&waker);

    let status = unsafe {
        catch_ffi(out_buf, || match fut.as_mut().poll(&mut cx) {
            Poll::Pending => {
                *guard = Some(fut);
                STATUS_PENDING
            }
            Poll::Ready(res) => {
                drop(fut);
                if !res.payload.is_empty() {
                    write_out_buf(out_buf, res.payload);
                }
                res.status
            }
        })
    };

    if status != STATUS_PENDING {
        sf.waker.wake_cb_id.store(0, Ordering::Release);
    }

    status
}

/// Drops a boxed Rust `Future` handle, cancelling any in-flight work.
///
/// # Safety
/// `handle` must be 0 or a live handle returned by [`into_future_handle`], and
/// must not be dropped more than once.
pub unsafe fn drop_future_handle(handle: usize) {
    if handle != 0 {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let boxed = unsafe { Box::from_raw(handle as *mut ScarfFuture) };
            boxed.waker.wake_cb_id.store(0, Ordering::Release);
            drop(boxed);
        }));
    }
}
