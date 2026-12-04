use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};

use super::abi::{STATUS_ERR, STATUS_OK, STATUS_PENDING, ScarfBuf, catch_ffi, write_out_buf};
use super::callback::wake_go;

#[cfg(feature = "tokio")]
fn enter_tokio() -> Option<tokio::runtime::EnterGuard<'static>> {
    use std::sync::OnceLock;

    if tokio::runtime::Handle::try_current().is_ok() {
        return None;
    }

    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    let rt = RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("scarf: failed to initialize tokio runtime")
    });
    Some(rt.enter())
}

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

    #[cfg(feature = "tokio")]
    let _tokio_guard = enter_tokio();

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
        #[cfg(feature = "tokio")]
        let _tokio_guard = enter_tokio();

        let _ = catch_unwind(AssertUnwindSafe(|| {
            let boxed = unsafe { Box::from_raw(handle as *mut ScarfFuture) };
            boxed.waker.wake_cb_id.store(0, Ordering::Release);
            drop(boxed);
        }));
    }
}

#[cfg(all(test, feature = "tokio"))]
mod tests {
    use std::sync::{Condvar, Mutex};
    use std::time::Duration;

    use super::{
        FutureResult, STATUS_OK, STATUS_PENDING, ScarfBuf, drop_future_handle, into_future_handle,
        poll_future_handle,
    };
    use crate::__private::abi::free_buf;
    use crate::__private::callback::set_trampoline;

    static WAKE_SIGNAL: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

    extern "C" fn test_wake_trampoline(
        _cb_id: usize,
        _method_id: usize,
        _req_ptr: usize,
        _req_len: usize,
        _out_ptr: usize,
        _out_cap: usize,
        _out_meta: usize,
    ) -> usize {
        let (lock, cvar) = &WAKE_SIGNAL;
        *lock.lock().unwrap() = true;
        cvar.notify_one();
        0
    }

    #[test]
    fn tokio_sleep_future_polls_and_wakes_outside_runtime() {
        set_trampoline(test_wake_trampoline as *const () as usize);
        *WAKE_SIGNAL.0.lock().unwrap() = false;

        let handle = into_future_handle(async {
            tokio::time::sleep(Duration::from_millis(5)).await;
            FutureResult::ok(b"woke".to_vec())
        });

        let mut out = ScarfBuf::empty();
        let st1 = unsafe { poll_future_handle(handle, 1, &mut out) };
        assert_eq!(st1, STATUS_PENDING);

        let (lock, cvar) = &WAKE_SIGNAL;
        let mut woke = lock.lock().unwrap();
        while !*woke {
            woke = cvar.wait(woke).unwrap();
        }
        drop(woke);

        let st2 = unsafe { poll_future_handle(handle, 1, &mut out) };
        assert_eq!(st2, STATUS_OK);
        let bytes = unsafe { std::slice::from_raw_parts(out.ptr, out.len).to_vec() };
        assert_eq!(bytes, b"woke");
        unsafe {
            free_buf(out.ptr, out.len, out.cap);
            drop_future_handle(handle);
        }
    }
}
