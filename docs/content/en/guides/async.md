+++
title = "Async and Streaming"
description = "Bridge Rust async fn to Go context.Context and Rust iterators or scarf::Stream to Go iter.Seq and iter.Seq2."
+++

# Async Functions and Streaming

`scarf` bridges one-shot Rust futures and multi-item Rust streams into standard Go primitives:

- `async fn` generates a Go function taking `ctx context.Context` and returning `(T, error)` (or `error` for `()`).
- `impl Iterator<Item = T>`, `Box<dyn Iterator<Item = T> + Send>`, and `scarf::Stream<T>` generate Go `iter.Seq[T]` or `iter.Seq2[T, error]` functions.

## Async functions

```rust
#[scarf::bridge]
pub mod jobs {
    use scarf::OwnedBytes;

    #[scarf(export)]
    pub async fn fetch_blob(url: String) -> Result<OwnedBytes, String> {
        let body = do_async_fetch(&url).await.map_err(|e| e.to_string())?;
        Ok(OwnedBytes::new(body))
    }

    #[scarf(object)]
    pub struct Client {
        // ...
    }

    impl Client {
        #[scarf(export)]
        pub async fn query(&self, sql: String) -> Result<String, String> {
            // `self` is cloned as Arc<Client>, so client.Close() mid-flight stays safe.
            self.run_query(&sql).await
        }
    }
}
```

Call from Go with standard timeouts and cancellation:

```go
ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
defer cancel()

blob, err := jobs.FetchBlob(ctx, "https://example.com/data")
if err != nil {
	// When ctx expires, Go drops the Rust Future and returns context.DeadlineExceeded.
	return err
}
defer blob.Close()
```

## Streaming with `iter.Seq` and `iter.Seq2`

| Rust return type | Generated Go signature |
| --- | --- |
| `impl Iterator<Item = T>` or `Box<dyn Iterator<Item = T> + Send>` | `iter.Seq[T]` |
| `impl Iterator<Item = Result<T, E>>` | `iter.Seq2[T, error]` |
| `scarf::Stream<T>` | `(ctx context.Context, ...) iter.Seq2[T, error]` |
| `scarf::Stream<Result<T, E>>` | `(ctx context.Context, ...) iter.Seq2[T, error]` |

Like `async fn`, stream functions accept owned parameters (plus `&self` / `&Object` and `Box<dyn Trait>` callbacks) because the returned iterator or stream outlives the initial call. On `#[scarf(object)]` methods returning `impl Iterator` in Rust 2024, write `+ Send + 'static` so the return type does not capture `&self`.

::code-group

```rust [Rust]
#[scarf::bridge]
pub mod feed {
    use scarf::{OwnedBytes, Stream};

    #[scarf(export)]
    pub enum FeedError {
        RateLimited,
    }

    // Synchronous iterator -> Go iter.Seq[uint32]
    #[scarf(export)]
    pub fn count_up(n: u32) -> impl Iterator<Item = u32> + Send + 'static {
        0..n
    }

    // Zero-copy chunk stream -> Go iter.Seq[*scarf.OwnedBytes]
    #[scarf(export)]
    pub fn read_chunks(count: u32) -> impl Iterator<Item = OwnedBytes> + Send + 'static {
        (0..count).map(|i| OwnedBytes::new(vec![i as u8; 4096]))
    }

    // Async stream -> Go (ctx context.Context, ...) iter.Seq2[string, error]
    #[scarf(export)]
    pub fn subscribe(topic: String) -> Stream<Result<String, FeedError>> {
        scarf::stream(move |tx| async move {
            for seq in 0..10 {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                tx.send(Ok(format!("{topic}:{seq}"))).await;
            }
        })
    }
}
```

```go [Go]
// Lazy pull iteration; breaking early drops the Rust iterator immediately.
for n := range feed.CountUp(1000) {
	if n == 5 {
		break
	}
}

// Close each *scarf.OwnedBytes chunk after reading it.
for chunk := range feed.ReadChunks(4) {
	process(chunk.Bytes())
	chunk.Close()
}

// Async stream driven by context.Context without parking an OS thread.
ctx, cancel := context.WithTimeout(context.Background(), 200*time.Millisecond)
defer cancel()

for msg, err := range feed.Subscribe(ctx, "orders") {
	if err != nil {
		if errors.Is(err, feed.FeedErrorRateLimited) {
			continue // caller decides whether to continue or break on item errors
		}
		return err // context.DeadlineExceeded or *scarf.PanicError
	}
	fmt.Println(msg)
}
```

::

Constructing an `iter.Seq` or `iter.Seq2` does not allocate Rust state until Go starts ranging over it (or pulls via `iter.Pull` / `iter.Pull2`). Breaking out of `for range`, calling `stop()`, or canceling `ctx` immediately drops the Rust iterator or `Stream` and runs all `Drop` guards.

To adapt an existing async stream (such as `tokio::sync::mpsc::Receiver` or `futures_core::Stream`) without extra crates, use `scarf::Stream::from_poll_fn(|cx| ...)`.

## How Waker bridging works

1. Calling an async function or ranging over a `scarf::Stream` allocates a boxed pollable in Rust and attaches a `Waker` backed by a buffered Go channel. No OS thread stays parked while waiting.
2. When Rust calls `waker.wake()`, the waiting goroutine polls across FFI until the future returns `Poll::Ready` or the stream yields an item or finishes.
3. Synchronous `Iterator` streams skip waker and Tokio setup and pull directly on each iteration step.
4. When `ctx.Done()` fires or Go breaks out of `for range`, Go calls Rust's drop hook immediately so Rust `Drop` guards run deterministically.
5. For `#[scarf(object)]` async methods, `scarf` clones the underlying `Arc<T>` when creating the future, so calling `client.Close()` while a call is in flight stays safe.

## Tokio support

Runtime-agnostic futures and `scarf::stream` producers need no extra Cargo features. If your crate awaits Tokio timers, sockets, or `tokio::spawn`, enable the `tokio` feature so `scarf` polls futures and async streams inside a shared multi-threaded Tokio runtime:

```sh
cargo add scarf --features tokio
```
