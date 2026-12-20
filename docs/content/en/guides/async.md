+++
title = "Async"
description = "Bridge Rust async fn and object async methods directly to Go context.Context with Waker channels and drop cancellation."
+++

# Async Functions and Tokio

Export any free `async fn` or `#[scarf(object)]` `async fn` method with `#[scarf(export)]`. `scarf` generates a Go function whose first parameter is `ctx context.Context` and whose return type is `(T, error)` (or `error` for `()`).

## Example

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
            // `self` is an Arc<Client> clone, safe even if Go calls client.Close() mid-flight
            self.run_query(&sql).await
        }
    }
}
```

Call it from Go with standard timeouts and cancellation:

```go
ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
defer cancel()

blob, err := jobs.FetchBlob(ctx, "https://example.com/data")
if err != nil {
	// If ctx expired, the Rust Future has already been dropped and err is context.DeadlineExceeded.
	return err
}
defer blob.Close()
```

## How Waker bridging works

1. Calling the Go function creates the Rust `Future` and registers a lightweight Rust `Waker` backed by a buffered Go channel. No OS thread is parked waiting on the future.
2. Whenever Rust calls `waker.wake()`, the waiting goroutine polls the `Future` across FFI until it returns `Poll::Ready`.
3. If `ctx.Done()` fires first, Go stops waiting and calls Rust's `future_drop`, immediately dropping the `Future` and running all `Drop` cleanup guards.
4. For `#[scarf(object)]` async methods, `scarf` clones the underlying `Arc<T>` when creating the future, so calling `client.Close()` while a request is in flight stays memory-safe.

## Tokio support

Standard runtime-agnostic futures need no extra Cargo features. If your crate awaits Tokio timers, sockets, or `tokio::spawn`, enable the `tokio` feature so `scarf` polls futures inside a shared multi-threaded Tokio runtime:

```sh
cargo add scarf --features tokio
```
