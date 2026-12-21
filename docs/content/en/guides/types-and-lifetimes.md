+++
title = "Types and Lifetimes"
description = "Rust-to-Go type mapping, pod vs record structs, zero-copy buffers, enums, Arc objects, and panic handling."
+++

# Types and Lifetimes

`scarf` passes scalars and borrowed slices directly across FFI and wire-encodes compound owned values.

## Type mapping

| Rust | Go | Transfer mechanism |
| --- | --- | --- |
| `bool`, `i8..i64`, `u8..u64`, `isize`, `usize`, `f32`, `f64` | `bool`, `int8..int64`, `uint8..uint64`, `int`, `uint`, `float32`, `float64` | Passed directly in registers |
| `&str`, `&[u8]`, `&mut [u8]` | `string`, `[]byte` | Zero-copy pointer and length borrow for the call duration |
| `#[scarf(pod)] struct` | `struct` (`structs.HostLayout`) | Flat C layout; verified by `TestGeneratedABIContract` |
| `&[Pod]`, `&mut [Pod]` | `[]Pod` | Zero-copy slice borrow (supports in-place mutation) |
| `scarf::OwnedBytes` | `*scarf.OwnedBytes` | Rust-owned byte buffer; read with `Bytes()`, free with `Close()` |
| `String`, `Vec<T>`, `Option<T>` | `string`, `[]T`, `*T` (`nil` for `None`) | Wire-encoded value copy |
| `#[scarf(record)] struct` | `struct` | Wire-encoded value copy |
| `#[scarf(export)] enum` (unit) | `type E uint32` + typed constants | Passed by value; implements `error` when used in `Result` |
| `#[scarf(export)] enum` (payload) | Sealed `interface` + per-variant structs | Wire-encoded; implements `error` when used in `Result` |
| `#[scarf(object)] struct` / `&Self` / `&Other` | `*Object` (`Close()`) | Opaque handle backed by `Arc<T>` |
| `&dyn Trait` / `Box<dyn Trait>` | Go `interface` | Borrowed (sync) or owned (thread-safe) callback handle |
| `Result<T, E>` / `Result<(), E>` | `(T, error)` / `error` | Typed error `E` or `*scarf.PanicError` |
| `#[scarf(export)] async fn` | `(ctx context.Context, ...) (T, error)` | Waker-bridged `Future` |
| `impl Iterator<Item = T>` / `Box<dyn Iterator<Item = T> + Send>` | `iter.Seq[T]` (`iter.Seq2[T, error]` for `Result<T, E>`) | Pull iterator; `break` drops the Rust iterator immediately |
| `scarf::Stream<T>` / `scarf::Stream<Result<T, E>>` | `(ctx context.Context, ...) iter.Seq2[T, error]` | Waker-bridged async stream; `break` or `ctx` cancel drops immediately |

## `#[scarf(pod)]` vs `#[scarf(record)]`

Use `#[scarf(pod)]` for flat `Clone + Copy` structs whose fields are primitives or other `pod` structs. `scarf` emits `#[repr(C)]` in Rust and `structs.HostLayout` in Go, exports layout metadata for `TestGeneratedABIContract`, and passes `&[Pod]` / `&mut [Pod]` slices with zero allocations:

```rust
#[scarf(pod)]
#[derive(Clone, Copy)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[scarf(export)]
pub fn scale_in_place(rects: &mut [Rect], factor: f32) {
    for r in rects {
        r.w *= factor;
        r.h *= factor;
    }
}
```

Use `#[scarf(record)]` for value structs containing owned fields (`String`, `Vec<T>`, `Option<T>`, enums, `pod` structs, or other records):

```rust
#[scarf(record)]
pub struct Profile {
    pub name: String,
    pub scores: Vec<f64>,
    pub note: Option<String>, // *string in Go (nil when None)
    pub bounds: Rect,
}
```

## Zero-copy buffers (`&mut [u8]` and `scarf::OwnedBytes`)

- **Caller-owned buffers:** accept `&mut [u8]` or `&mut [Pod]` to write directly into a Go slice with `0 allocs/op`. When the output size is not known upfront, return the required length so Go can resize and call again.
- **Rust-owned buffers (`scarf::OwnedBytes`):** when Rust allocates a large payload (such as an encoded image or rendered framebuffer), return `scarf::OwnedBytes::new(vec)`. Go reads the slice in place without copying and frees it with `Close()`:

```rust
use scarf::OwnedBytes;

#[scarf(export)]
pub fn render_rgba(width: u32, height: u32) -> OwnedBytes {
    let pixels = vec![255u8; (width * height * 4) as usize];
    OwnedBytes::new(pixels)
}
```

```go
buf := pkg.RenderRgba(800, 600)
defer buf.Close()
pixels := buf.Bytes() // view into Rust memory; nil after Close()
```

Do not retain slices derived from `buf.Bytes()` after calling `buf.Close()`.

## Enums and typed errors

**Unit enums** generate `uint32` constants (such as `CalcErrorDivisionByZero`) that implement `error` and match with `errors.Is`:

```go
if _, err := calc.Divide(10, 0); errors.Is(err, calc.CalcErrorDivisionByZero) {
	// handle division by zero
}
```

**Payload enums** generate a sealed Go interface plus one struct per variant. Single-field tuple variants expose a `Value` field; struct variants keep their named fields:

```rust
#[scarf(export)]
pub enum Shape {
    Empty,
    Circle(f64),
    Box { width: f64, height: f64 },
}

#[scarf(export)]
pub enum MathError {
    DivisionByZero,
    NegativeInput { value: f64 },
}
```

```go
area := demo.ShapeArea(demo.ShapeBox{Width: 3, Height: 4})

switch s := demo.MakeShape(1, 5, 0).(type) {
case demo.ShapeEmpty:
case demo.ShapeCircle:
	fmt.Println("radius:", s.Value)
case demo.ShapeBox:
	fmt.Println("box:", s.Width, s.Height)
}

if _, err := demo.SafeDiv(-3.5, 2); err != nil {
	var neg demo.MathErrorNegativeInput
	if errors.As(err, &neg) {
		fmt.Println("negative input:", neg.Value)
	}
}
```

## Objects (`#[scarf(object)]`) and lifetimes

- Object structs are stored behind `Arc<T>` in Rust. Exported methods take `&self` and can be called concurrently from multiple goroutines (use `Atomic*`, `Mutex`, or `RwLock` for interior mutability).
- Methods can borrow other objects by reference (`pub fn merge_from(&self, other: &Self) -> i64`), including passing a handle to itself (`c.MergeFrom(c)`).
- Always call `defer obj.Close()`. `Close()` is idempotent. Closing a handle while an `async` method is still running is safe because the in-flight `Future` holds its own `Arc<T>` clone.

## Panic safety

Every generated FFI entrypoint runs inside `std::panic::catch_unwind`:

- On functions returning `Result<T, E>`, `async fn`, or `scarf::Stream`, a Rust panic becomes a `*scarf.PanicError` returned as Go's `error` (matchable with `errors.As`).
- On infallible functions, Go panics with `*scarf.PanicError` (recoverable with `recover()`) instead of unwinding across FFI and aborting the process.
