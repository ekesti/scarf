+++
title = "Scarf Overview"
nav_title = "Overview"
description = "Strongly typed, async-native Rust-to-Go FFI without cgo, powered by c0 and purego."
+++

# Scarf Overview

`scarf` (`ekesti.dev/scarf`) turns a `#[scarf::bridge]` Rust module into an idiomatic Go package powered by [`c0`](https://c0.ekesti.dev) and [`purego`](https://github.com/ebitengine/purego) :badge[CGO_ENABLED=0]{variant="accent"} :badge[Async-native]{variant="info"} :badge[ABI-verified]{variant="success"}.

No `extern "C"` boilerplate, no runtime `reflect`, and `CGO_ENABLED=0` on 64-bit `linux`, `darwin`, and `windows` (`amd64`, `arm64`), plus `android` (`jniLibs`) and `ios` (static `.a`).

## 30-second taste

::code-group

```rust [src/lib.rs]
#[scarf::bridge]
pub mod calc {
    #[scarf(pod)]
    #[derive(Clone, Copy)]
    pub struct Vec2 { pub x: f32, pub y: f32 }

    #[scarf(export)]
    pub enum CalcError { DivisionByZero }

    #[scarf(export)]
    pub fn dot_sum(points: &[Vec2]) -> f64 {
        points.iter().map(|p| f64::from(p.x * p.x + p.y * p.y)).sum()
    }

    #[scarf(export)]
    pub fn divide(a: f64, b: f64) -> Result<f64, CalcError> {
        if b == 0.0 { return Err(CalcError::DivisionByZero); }
        Ok(a / b)
    }

    #[scarf(export)]
    pub async fn compute(x: i64) -> i64 { x * 2 }
}
```

```go [main.go]
if err := calc.Init(scarf.WithPath("./target/release/libcalc.so")); err != nil {
	log.Fatal(err)
}

// Zero-copy POD slice borrow (0 allocs/op)
sum := calc.DotSum([]calc.Vec2{{X: 3, Y: 4}, {X: 1, Y: 2}})

// Typed Rust Result<T, E> matched with errors.Is
if _, err := calc.Divide(10, 0); errors.Is(err, calc.CalcErrorDivisionByZero) {
	fmt.Println("cannot divide by zero")
}

// Rust async fn bridged to context.Context (canceling ctx drops the Future)
ctx, cancel := context.WithTimeout(context.Background(), time.Second)
defer cancel()
val, err := calc.Compute(ctx, 21)
```

```sh [build and run]
cargo build --release
scarf gen --input src/lib.rs --out ./calc --pkg calc --lib calc
CGO_ENABLED=0 go run .
```

::

::callout
+++
type = "tip"
title = "Prebuilt bindings"
+++
Need ready-to-use `CGO_ENABLED=0` packages? Check [`zerocgo`](https://github.com/zerocgo) (`resvg`, `image`, `tantivy`, `regex`, `quickjs`, `pdf`, `rapier`, `rodio`, and more).
::

## Guides

:::cards{cols=2}
::card{title="Quick Start" href="/guides/quickstart" badge="Start" description="Full runnable Rust + Go walkthrough from Cargo.toml to CGO_ENABLED=0 go run."}
::
::card{title="Types and Lifetimes" href="/guides/types-and-lifetimes" badge="Core" description="pod vs record structs, zero-copy &mut [u8] and OwnedBytes, payload enums, Arc objects, and panics."}
::
::card{title="Callbacks" href="/guides/callbacks" badge="Traits" description="Implement Rust traits in Go with borrowed &dyn or thread-safe Box<dyn> handles."}
::
::card{title="Async and Streaming" href="/guides/async" badge="Async" description="Bridge async fn, Rust iterators, and scarf::Stream to context.Context and iter.Seq with drop cancellation."}
::
::card{title="Loading" href="/guides/loading-and-verification" badge="Runtime" description="Init vs Open, SHA-256 verification, embedded memfd loading, and ABI layout checks."}
::
::card{title="Packaging" href="/guides/packaging-and-bundling" badge="Release" description="Zero-setup go get releases, scarf bundle LTO deduplication, Android jniLibs, and iOS .a."}
::
:::

## Boundary overhead

Measured on Linux `amd64` (Ryzen 7 PRO 8840HS, Go 1.27 `CGO_ENABLED=0`, `just bench`):

| Benchmark | Time | Allocations |
| --- | ---: | ---: |
| Scalar call (`BenchmarkDemoAddF64ZeroAlloc`) | ~44 ns/op | 0 B/op, 0 allocs |
| Borrowed POD slice (`BenchmarkDemoSumPodZeroAlloc`) | ~369 ns/op | 0 B/op, 0 allocs |
| Rust -> Go callback (`BenchmarkDemoBorrowedCallback`) | ~304 ns/op | - |
