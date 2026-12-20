use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};

use super::abi::{
    STATUS_DONE, STATUS_ERR, STATUS_OK, STATUS_PENDING, ScarfBuf, catch_ffi, write_out_buf,
};
use super::callback::wake_go;
use crate::Stream;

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

/// Runs `f` inside scarf's Tokio runtime context when the `tokio` feature is
/// enabled.
pub fn with_runtime<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(feature = "tokio")]
    let _tokio_guard = enter_tokio();
    f()
}

/// Encoded outcome produced when a bridged Rust `Future` or stream item
/// resolves.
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
type BoxIter = Box<dyn FnMut() -> Option<FutureResult> + Send + 'static>;
type BoxStream = Box<dyn FnMut(&mut Context<'_>) -> Poll<Option<FutureResult>> + Send + 'static>;

enum AsyncKind {
    Future(BoxFuture),
    Stream(BoxStream),
}

enum Pollable {
    SyncIter(Option<BoxIter>),
    Async {
        waker: Arc<GoWaker>,
        kind: Option<AsyncKind>,
    },
}

struct ScarfFuture(Mutex<Pollable>);

fn box_pollable(pollable: Pollable) -> usize {
    Box::into_raw(Box::new(ScarfFuture(Mutex::new(pollable)))) as usize
}

fn new_async_pollable(kind: AsyncKind) -> usize {
    box_pollable(Pollable::Async {
        waker: Arc::new(GoWaker {
            wake_cb_id: AtomicU64::new(0),
        }),
        kind: Some(kind),
    })
}

unsafe fn write_result(out_buf: *mut ScarfBuf, res: FutureResult) -> usize {
    if !res.payload.is_empty() {
        unsafe { write_out_buf(out_buf, res.payload) };
    }

    res.status
}

/// Boxes a `Future` into an opaque handle polled and dropped by Go's runtime.
pub fn into_future_handle<F>(fut: F) -> usize
where
    F: Future<Output = FutureResult> + Send + 'static,
{
    new_async_pollable(AsyncKind::Future(Box::pin(fut)))
}

/// Boxes a synchronous Rust `Iterator` into an opaque handle polled and dropped
/// by Go's runtime.
pub fn into_iter_handle<I, E>(mut iter: I, mut encode: E) -> usize
where
    I: Iterator + Send + 'static,
    E: FnMut(I::Item) -> FutureResult + Send + 'static,
{
    let next_fn: BoxIter = Box::new(move || iter.next().map(&mut encode));
    box_pollable(Pollable::SyncIter(Some(next_fn)))
}

/// Boxes an asynchronous [`Stream`] into an opaque handle polled and dropped
/// by Go's runtime.
pub fn into_stream_handle<T, E>(mut stream: Stream<T>, mut encode: E) -> usize
where
    T: Send + 'static,
    E: FnMut(T) -> FutureResult + Send + 'static,
{
    let poll_fn: BoxStream = Box::new(move |cx| match stream.poll_next(cx) {
        Poll::Pending => Poll::Pending,
        Poll::Ready(Some(item)) => Poll::Ready(Some(encode(item))),
        Poll::Ready(None) => Poll::Ready(None),
    });
    new_async_pollable(AsyncKind::Stream(poll_fn))
}

/// Polls a boxed Rust `Future`, iterator, or `Stream` once, returning
/// `STATUS_PENDING`, `STATUS_OK`, `STATUS_ERR`, `STATUS_DONE`, or
/// `STATUS_PANIC`.
///
/// # Safety
/// `handle` must be a live handle returned by [`into_future_handle`],
/// [`into_iter_handle`], or [`into_stream_handle`] and not yet passed to
/// [`drop_future_handle`]. `out_buf` must be null or a valid writable pointer
/// to `ScarfBuf`.
pub unsafe fn poll_future_handle(handle: usize, wake_cb_id: u64, out_buf: *mut ScarfBuf) -> usize {
    if handle == 0 {
        return unsafe { catch_ffi(out_buf, || panic!("scarf: null future handle")) };
    }
    let sf = unsafe { &*(handle as *const ScarfFuture) };

    let Ok(mut guard) = sf.0.lock() else {
        return unsafe { catch_ffi(out_buf, || panic!("scarf: future mutex poisoned")) };
    };

    match &mut *guard {
        Pollable::SyncIter(slot) => {
            let Some(mut next_fn) = slot.take() else {
                return unsafe {
                    catch_ffi(out_buf, || panic!("scarf: future polled after completion"))
                };
            };

            unsafe {
                catch_ffi(out_buf, || match next_fn() {
                    Some(res) => {
                        *slot = Some(next_fn);
                        write_result(out_buf, res)
                    }
                    None => {
                        drop(next_fn);
                        STATUS_DONE
                    }
                })
            }
        }
        Pollable::Async { waker, kind } => {
            let Some(active) = kind.take() else {
                return unsafe {
                    catch_ffi(out_buf, || panic!("scarf: future polled after completion"))
                };
            };

            waker.wake_cb_id.store(wake_cb_id, Ordering::Release);
            let task_waker = Waker::from(Arc::clone(waker));
            let mut cx = Context::from_waker(&task_waker);

            #[cfg(feature = "tokio")]
            let _tokio_guard = enter_tokio();

            let status = unsafe {
                catch_ffi(out_buf, || match active {
                    AsyncKind::Future(mut fut) => match fut.as_mut().poll(&mut cx) {
                        Poll::Pending => {
                            *kind = Some(AsyncKind::Future(fut));
                            STATUS_PENDING
                        }
                        Poll::Ready(res) => {
                            drop(fut);
                            write_result(out_buf, res)
                        }
                    },
                    AsyncKind::Stream(mut poll_fn) => match poll_fn(&mut cx) {
                        Poll::Pending => {
                            *kind = Some(AsyncKind::Stream(poll_fn));
                            STATUS_PENDING
                        }
                        Poll::Ready(Some(res)) => {
                            *kind = Some(AsyncKind::Stream(poll_fn));
                            write_result(out_buf, res)
                        }
                        Poll::Ready(None) => {
                            drop(poll_fn);
                            STATUS_DONE
                        }
                    },
                })
            };

            if kind.is_none() {
                waker.wake_cb_id.store(0, Ordering::Release);
            }

            status
        }
    }
}

/// Drops a boxed Rust `Future`, iterator, or `Stream` handle, cancelling any
/// in-flight work.
///
/// # Safety
/// `handle` must be 0 or a live handle returned by [`into_future_handle`],
/// [`into_iter_handle`], or [`into_stream_handle`], and must not be dropped
/// more than once.
pub unsafe fn drop_future_handle(handle: usize) {
    if handle != 0 {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let boxed = unsafe { Box::from_raw(handle as *mut ScarfFuture) };
            let Ok(pollable) = boxed.0.into_inner() else {
                return;
            };
            match pollable {
                Pollable::SyncIter(iter) => drop(iter),
                Pollable::Async { waker, kind } => {
                    #[cfg(feature = "tokio")]
                    let _tokio_guard = enter_tokio();
                    waker.wake_cb_id.store(0, Ordering::Release);
                    drop(kind);
                }
            }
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

    static WAKE_SIGNALS: [(Mutex<bool>, Condvar); 2] = [
        (Mutex::new(false), Condvar::new()),
        (Mutex::new(false), Condvar::new()),
    ];

    extern "C" fn test_wake_trampoline(
        cb_id: usize,
        _method_id: usize,
        _req_ptr: usize,
        _req_len: usize,
        _out_ptr: usize,
        _out_cap: usize,
        _out_meta: usize,
    ) -> usize {
        if let Some((lock, cvar)) = cb_id.checked_sub(1).and_then(|i| WAKE_SIGNALS.get(i)) {
            *lock.lock().unwrap() = true;
            cvar.notify_one();
        }
        0
    }

    fn wait_wake(cb_id: usize) {
        let (lock, cvar) = &WAKE_SIGNALS[cb_id - 1];
        let mut woke = lock.lock().unwrap();
        while !*woke {
            woke = cvar.wait(woke).unwrap();
        }
    }

    fn reset_wake(cb_id: usize) {
        *WAKE_SIGNALS[cb_id - 1].0.lock().unwrap() = false;
    }

    #[test]
    fn tokio_sleep_future_polls_and_wakes_outside_runtime() {
        const CB_ID: usize = 1;
        set_trampoline(test_wake_trampoline as *const () as usize);
        reset_wake(CB_ID);

        let handle = into_future_handle(async {
            tokio::time::sleep(Duration::from_millis(5)).await;
            FutureResult::ok(b"woke".to_vec())
        });

        let mut out = ScarfBuf::empty();
        let st1 = unsafe { poll_future_handle(handle, CB_ID as u64, &mut out) };
        assert_eq!(st1, STATUS_PENDING);

        wait_wake(CB_ID);

        let st2 = unsafe { poll_future_handle(handle, CB_ID as u64, &mut out) };
        assert_eq!(st2, STATUS_OK);
        let bytes = unsafe { std::slice::from_raw_parts(out.ptr, out.len).to_vec() };
        assert_eq!(bytes, b"woke");
        unsafe {
            free_buf(out.ptr, out.len, out.cap);
            drop_future_handle(handle);
        }
    }

    #[test]
    fn tokio_stream_polls_wakes_and_completes() {
        use super::{STATUS_DONE, into_stream_handle};

        const CB_ID: usize = 2;
        set_trampoline(test_wake_trampoline as *const () as usize);

        let stream = crate::stream(|tx| async move {
            for i in 1u8..=3 {
                tokio::time::sleep(Duration::from_millis(2)).await;
                tx.send(i).await;
            }
        });
        let handle = into_stream_handle(stream, |v| FutureResult::ok(vec![v]));

        let mut got = Vec::new();
        loop {
            reset_wake(CB_ID);
            let mut out = ScarfBuf::empty();
            let st = unsafe { poll_future_handle(handle, CB_ID as u64, &mut out) };
            match st {
                STATUS_PENDING => wait_wake(CB_ID),
                STATUS_OK => {
                    let bytes = unsafe { std::slice::from_raw_parts(out.ptr, out.len).to_vec() };
                    got.extend_from_slice(&bytes);
                    unsafe { free_buf(out.ptr, out.len, out.cap) };
                }
                STATUS_DONE => break,
                other => panic!("unexpected stream status {other}"),
            }
        }
        unsafe { drop_future_handle(handle) };
        assert_eq!(got, vec![1, 2, 3]);
    }
}

#[cfg(test)]
mod stream_unit_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{
        FutureResult, STATUS_DONE, STATUS_OK, ScarfBuf, drop_future_handle, into_iter_handle,
        into_stream_handle, poll_future_handle,
    };
    use crate::__private::abi::free_buf;

    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn sync_iter_handle_yields_and_drops_on_early_stop() {
        let dropped = Arc::new(AtomicBool::new(false));
        let guard = DropFlag(Arc::clone(&dropped));
        let iter = (10u8..20).inspect(move |_| {
            let _keep = &guard;
        });
        let handle = into_iter_handle(iter, |v| FutureResult::ok(vec![v]));

        let mut out = ScarfBuf::empty();
        assert_eq!(
            unsafe { poll_future_handle(handle, 0, &mut out) },
            STATUS_OK
        );
        assert_eq!(
            unsafe { std::slice::from_raw_parts(out.ptr, out.len) },
            &[10]
        );
        unsafe { free_buf(out.ptr, out.len, out.cap) };

        assert!(!dropped.load(Ordering::SeqCst));
        unsafe { drop_future_handle(handle) };
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[test]
    fn producer_stream_yields_in_order_and_drops_on_early_stop() {
        let dropped = Arc::new(AtomicBool::new(false));
        let dropped_clone = Arc::clone(&dropped);
        let stream = crate::stream(|tx| async move {
            let _guard = DropFlag(dropped_clone);
            tx.send(1u8).await;
            tx.send(2u8).await;
            tx.send(3u8).await;
        });
        let handle = into_stream_handle(stream, |v| FutureResult::ok(vec![v]));

        let mut got = Vec::new();
        for _ in 0..2 {
            let mut out = ScarfBuf::empty();
            assert_eq!(
                unsafe { poll_future_handle(handle, 0, &mut out) },
                STATUS_OK
            );
            got.push(unsafe { *out.ptr });
            unsafe { free_buf(out.ptr, out.len, out.cap) };
        }
        assert_eq!(got, vec![1, 2]);
        assert!(!dropped.load(Ordering::SeqCst));

        unsafe { drop_future_handle(handle) };
        assert!(dropped.load(Ordering::SeqCst));

        // Exhaustion case
        let handle2 = into_stream_handle(crate::Stream::iter([7u8, 8u8]), |v| {
            FutureResult::ok(vec![v])
        });
        let mut out = ScarfBuf::empty();
        assert_eq!(
            unsafe { poll_future_handle(handle2, 0, &mut out) },
            STATUS_OK
        );
        unsafe { free_buf(out.ptr, out.len, out.cap) };
        assert_eq!(
            unsafe { poll_future_handle(handle2, 0, &mut out) },
            STATUS_OK
        );
        unsafe { free_buf(out.ptr, out.len, out.cap) };
        assert_eq!(
            unsafe { poll_future_handle(handle2, 0, &mut out) },
            STATUS_DONE
        );
        unsafe { drop_future_handle(handle2) };
    }
}
