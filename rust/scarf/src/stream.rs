use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

type PollFn<T> = Box<dyn FnMut(&mut Context<'_>) -> Poll<Option<T>> + Send + 'static>;

/// An asynchronous stream of values bridged to Go as `iter.Seq2[T, error]`.
///
/// Construct a `Stream` from an `async` producer with [`stream`] /
/// [`Stream::new`], from any custom polling closure (such as a
/// `futures_core::Stream` or `tokio::sync::mpsc::Receiver`) with
/// [`Stream::from_poll_fn`], or from a synchronous iterator with
/// [`Stream::iter`].
pub struct Stream<T> {
    poll_fn: PollFn<T>,
}

impl<T: Send + 'static> Stream<T> {
    /// Creates an async stream driven by `producer`.
    ///
    /// No OS thread or background task is spawned; the producer future is
    /// polled lazily as Go pulls items from `for v, err := range ...`, and is
    /// dropped immediately if Go breaks out of the loop or cancels `ctx`.
    pub fn new<F, Fut>(producer: F) -> Self
    where
        F: FnOnce(StreamSender<T>) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let slot = Arc::new(Mutex::new(None));
        let sender = StreamSender {
            slot: Arc::clone(&slot),
        };
        let mut fut = Some(Box::pin(producer(sender)));

        Self::from_poll_fn(move |cx| {
            if let Some(item) = slot.lock().unwrap().take() {
                return Poll::Ready(Some(item));
            }
            let Some(active) = fut.as_mut() else {
                return Poll::Ready(None);
            };
            match active.as_mut().poll(cx) {
                Poll::Pending => match slot.lock().unwrap().take() {
                    Some(item) => Poll::Ready(Some(item)),
                    None => Poll::Pending,
                },
                Poll::Ready(()) => {
                    fut = None;
                    Poll::Ready(slot.lock().unwrap().take())
                }
            }
        })
    }

    /// Creates an async stream from a polling closure.
    ///
    /// Useful for adapting `futures_core::Stream`, `tokio_stream`, or
    /// `tokio::sync::mpsc::Receiver::poll_recv` without extra dependencies.
    pub fn from_poll_fn<F>(poll_fn: F) -> Self
    where
        F: FnMut(&mut Context<'_>) -> Poll<Option<T>> + Send + 'static,
    {
        Self {
            poll_fn: Box::new(poll_fn),
        }
    }

    /// Creates a stream from any `'static + Send` iterator.
    pub fn iter<I>(iter: I) -> Self
    where
        I: IntoIterator<Item = T>,
        I::IntoIter: Send + 'static,
    {
        let mut iter = iter.into_iter();
        Self::from_poll_fn(move |_cx| Poll::Ready(iter.next()))
    }

    /// Polls the stream for the next item.
    pub fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<T>> {
        (self.poll_fn)(cx)
    }
}

/// Convenience helper equivalent to [`Stream::new`].
pub fn stream<T, F, Fut>(producer: F) -> Stream<T>
where
    T: Send + 'static,
    F: FnOnce(StreamSender<T>) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    Stream::new(producer)
}

/// Yield handle passed into a [`stream`] producer closure.
pub struct StreamSender<T> {
    slot: Arc<Mutex<Option<T>>>,
}

impl<T> StreamSender<T> {
    /// Yields `value` to the Go consumer and suspends until Go requests the
    /// next item. If Go breaks out of the loop or cancels `ctx`, the awaiting
    /// producer future is dropped directly.
    pub fn send(&self, value: T) -> SendFuture<'_, T> {
        SendFuture {
            slot: &self.slot,
            value: Some(value),
        }
    }
}

/// Future returned by [`StreamSender::send`].
pub struct SendFuture<'a, T> {
    slot: &'a Arc<Mutex<Option<T>>>,
    value: Option<T>,
}

impl<T> Unpin for SendFuture<'_, T> {}

impl<T> Future for SendFuture<'_, T> {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
        let Some(value) = self.value.take() else {
            return Poll::Ready(());
        };
        let mut guard = self.slot.lock().unwrap();
        if guard.is_some() {
            self.value = Some(value);
            return Poll::Pending;
        }
        *guard = Some(value);
        Poll::Pending
    }
}
