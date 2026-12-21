+++
title = "Scarf Overview"
nav_title = "Overview"
description = "Typed, async-native Rust-to-Go FFI without cgo, powered by c0 and purego."
+++

# Scarf Overview

`scarf` (`ekesti.dev/scarf`) generates a typed Go package from a `#[scarf::bridge]` Rust module and calls it through [`c0`](https://c0.ekesti.dev) and [`purego`](https://github.com/ebitengine/purego) :badge[CGO_ENABLED=0]{variant="accent"} :badge[Async-native]{variant="info"} :badge[ABI-verified]{variant="success"}.

You write Rust functions, structs, enums, `Arc` objects, callbacks, iterators, and `async fn`. `scarf` generates both the `extern "C"` exports in Rust and the Go wrappers that call them without `cgo` on 64-bit `linux`, `darwin`, and `windows` (`amd64`, `arm64`), and supports native packaging on `android` (`jniLibs`) and `ios` (static `.a`).

## Minimal example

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

// Borrow Go slice memory directly (0 allocs/op)
sum := calc.DotSum([]calc.Vec2{{X: 3, Y: 4}, {X: 1, Y: 2}})

// Match typed Rust Result<T, E> errors with errors.Is
if _, err := calc.Divide(10, 0); errors.Is(err, calc.CalcErrorDivisionByZero) {
	fmt.Println("cannot divide by zero")
}

// Drive Rust async fn with context.Context (canceling ctx drops the Future)
ctx, cancel := context.WithTimeout(context.Background(), time.Second)
defer cancel()
val, err := calc.Compute(ctx, 21)
```

```sh [scaffold or generate]
# Option A: scaffold a full Rust + Go project interactively
cargo install scarf --features cli
scarf new

# Option B: generate bindings for an existing crate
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
Need ready-to-use `CGO_ENABLED=0` packages? See [`zerocgo`](https://github.com/zerocgo) (`resvg`, `image`, `tantivy`, `regex`, `quickjs`, `pdf`, `rapier`, `rodio`, and more).
::

## Guides

:::cards{cols=2}
::card{title="Quick Start" href="/guides/quickstart" badge="Start" description="Create a project with scarf new or wire up a Rust cdylib and Go caller by hand."}
::
::card{title="Types and Lifetimes" href="/guides/types-and-lifetimes" badge="Core" description="POD vs record structs, zero-copy &mut [u8] and OwnedBytes, enums, Arc objects, and panic handling."}
::
::card{title="Callbacks" href="/guides/callbacks" badge="Traits" description="Implement Rust Send + Sync traits in Go with borrowed &dyn or owned Box<dyn> handles."}
::
::card{title="Async and Streaming" href="/guides/async" badge="Async" description="Bridge async fn, Rust iterators, and scarf::Stream to context.Context and iter.Seq."}
::
::card{title="Loading" href="/guides/loading-and-verification" badge="Runtime" description="Init vs Open, library search order, SHA-256 checks, cache extraction, and ABI validation."}
::
::card{title="Packaging" href="/guides/packaging-and-bundling" badge="Release" description="Zero-setup go get releases, scarf bundle LTO merging, Android jniLibs, and iOS static .a."}
::
:::

## Boundary overhead

Measured on Linux `amd64` (Ryzen 7 PRO 8840HS, Go 1.27, `CGO_ENABLED=0`, `just bench`):

| Benchmark | Time | Allocations |
| --- | ---: | ---: |
| Scalar call (`BenchmarkDemoAddF64ZeroAlloc`) | ~44 ns/op | 0 B/op, 0 allocs |
| Borrowed POD slice (`BenchmarkDemoSumPodZeroAlloc`) | ~369 ns/op | 0 B/op, 0 allocs |
| Rust -> Go callback (`BenchmarkDemoBorrowedCallback`) | ~304 ns/op | - |
