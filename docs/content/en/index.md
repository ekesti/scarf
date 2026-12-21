+++
title = "Scarf: Typed Rust-to-Go FFI Without cgo"
nav_title = "Home"
description = "Typed, async-native Rust-to-Go FFI without cgo, powered by c0 and purego."
layout = "landing"
+++

::::hero
+++
title = "Rust-to-Go FFI\nwithout cgo"
lead = "Mark a Rust module with #[scarf::bridge] and generate a regular Go package. Zero-copy borrows, async futures, iter.Seq streams, callbacks, and LTO bundling."
install = "go get ekesti.dev/scarf"
actions = [
  { label = "Read the docs", to = "/overview" },
  { label = "Quick start", to = "/guides/quickstart" },
]
+++

::blueprint
+++
label = "Scarf's stack from Go down to compiled Rust. Generated wrappers call through c0 and purego without reflection and verify the protocol version and ABI schema hash on load."
grid = [34, 22]
projection = "iso"
origin = [10, 14]
parts = [
  { id = "rust", at = [0, 0], size = [8, 8], z = 0, label = "Rust cdylib / .a", fill = "solid" },
  { id = "bridge", at = [0, 0], size = [8, 8], z = 3, label = "#[scarf::bridge]", fill = "hatch" },
  { id = "abi", at = [0, 0], size = [8, 8], z = 6, label = "c0 + purego", accent = true },
  { id = "gen", at = [0, 0], size = [8, 8], z = 9, label = "Generated Go pkg", fill = "grid" },
  { id = "app", at = [0, 0], size = [8, 8], z = 12, label = "Your Go app" },
]
wires = [
  { from = "app", to = "gen", at = [4, 4], style = "signal" },
  { from = "gen", to = "abi", at = [4, 4], style = "signal" },
  { from = "abi", to = "bridge", at = [4, 4], style = "signal" },
  { from = "bridge", to = "rust", at = [4, 4], style = "signal" },
]
notes = [
  { to = "app", at = [20, 4], text = "CGO_ENABLED=0 on desktop" },
  { to = "gen", at = [20, 7], text = "Typed Go API, errors, Context, iter.Seq" },
  { to = "abi", at = [20, 10], text = "Compiled stubs, no reflect" },
  { to = "bridge", at = [20, 13], text = "catch_unwind and schema hash" },
  { to = "rust", at = [20, 16], text = "Embedded cache/memfd, jniLibs, or .a" },
]
dims = [
  { from = [0.8, 4], to = [0.8, 17], label = "no extern C glue", offset = 0 },
]
+++
::

::::

::::chapter
+++
title = "Write Rust,\ncall regular Go"
lead = "Borrow POD slices without allocation, return Rust-owned buffers with OwnedBytes, map Result enums to errors.Is, and verify the ABI schema hash when the library opens."
columns = 2
+++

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
if err := calc.Init(scarf.WithPath("./libcalc.so")); err != nil {
	log.Fatal(err) // verifies protocol version and ABI schema hash
}

// Borrow Go slice memory directly (0 allocs/op)
sum := calc.DotSum([]calc.Vec2{{X: 3, Y: 4}, {X: 1, Y: 2}})

// Match typed Rust errors with standard errors.Is
if _, err := calc.Divide(10, 0); errors.Is(err, calc.CalcErrorDivisionByZero) {
	fmt.Println("cannot divide by zero")
}

// Drive a Rust async fn with context.Context
val, err := calc.Compute(ctx, 21)
```

::::

::::chapter
+++
title = "Rust async fn meets\ncontext.Context"
lead = "Export any async fn, async object method, or scarf::Stream. Scarf wakes the waiting goroutine through a buffered channel without parking an OS thread, and canceling ctx drops the Rust Future immediately."
+++

::blueprint
+++
label = "Async execution timeline. Calling a Go wrapper creates a Rust Future and binds a Waker channel. When Rust calls waker.wake(), the goroutine polls across FFI until Poll::Ready. If ctx.Done() fires first, Go calls future_drop so Rust Drop guards run immediately."
grid = [58, 16]
parts = [
  { kind = "label", at = [0.5, 3.0], size = [8.5, 2], label = "Go goroutine" },
  { kind = "label", at = [0.5, 7.2], size = [8.5, 2], label = "Waker channel" },
  { kind = "label", at = [0.5, 11.4], size = [8.5, 2], label = "Rust Future" },
  { id = "call", kind = "bar", at = [10, 3.0], size = [7.5, 2.2], label = "Compute(ctx)", note = "starts future" },
  { id = "fut1", kind = "bar", at = [12, 11.4], size = [7.5, 2.2], label = "Poll::Pending", note = "registers Waker", fill = "hatch" },
  { id = "wake", kind = "bar", at = [20.5, 7.2], size = [8.5, 2.2], label = "waker.wake()", note = "buffered chan", accent = true },
  { id = "poll2", kind = "bar", at = [29.5, 3.0], size = [7, 2.2], label = "poll again" },
  { id = "ready", kind = "bar", at = [31, 11.4], size = [8.5, 2.2], label = "Poll::Ready", note = "returns value", fill = "solid" },
  { id = "cancel", kind = "region", at = [41.5, 2.2], size = [15.5, 12.2], label = "on ctx.Done()" },
  { id = "ctx", kind = "bar", at = [42.5, 3.0], size = [13.5, 2.2], label = "ctx canceled", note = "returns ctx.Err()" },
  { id = "drop", kind = "bar", at = [42.5, 11.4], size = [13.5, 2.2], label = "future_drop", note = "runs Drop guards", accent = true },
]
wires = [
  { from = "call.s", to = "fut1.n", style = "signal" },
  { from = "fut1.e", to = "wake.s:0.25", style = "signal" },
  { from = "wake.n:0.75", to = "poll2.s:0.3", style = "signal" },
  { from = "poll2.s:0.7", to = "ready.n", style = "signal" },
  { from = "ctx.s", to = "drop.n", label = "immediate drop", style = "signal" },
]
marks = [
  { kind = "axis", at = [9.5, 1.8], to = [9.5, 14.8] },
  { kind = "axis", at = [40.5, 1.8], to = [40.5, 14.8] },
]
dims = [
  { from = [9.5, 1.0], to = [40.5, 1.0], label = "no parked OS thread", offset = 0, accent = true },
  { from = [40.5, 1.0], to = [57.0, 1.0], label = "cancellation path", offset = 0 },
]
+++
::

::::

::::chapter
+++
title = "Merge crates into\none LTO binary"
lead = "When a Go app imports several Scarf packages, scarf bundle finds them with go list -deps and links all of their Rust crates into one shared library for desktop, Android, or iOS."
+++

::blueprint
+++
label = "scarf bundle discovers imported Scarf packages via go list -deps and //scarf:crate directives, merges them into one LTO-deduplicated Rust library, and stages embed, jniLibs, or static .a outputs per platform."
grid = [56, 17]
parts = [
  { id = "p1", at = [0.5, 1.5], size = [10, 3], label = "zerocgo/resvg", note = "//scarf:crate" },
  { id = "p2", at = [0.5, 6.5], size = [10, 3], label = "zerocgo/image", note = "//scarf:crate" },
  { id = "p3", at = [0.5, 11.5], size = [10, 3], label = "zerocgo/regex", note = "//scarf:crate" },
  { id = "bundle", at = [15, 5.5], size = [11, 5], label = "scarf bundle", note = "go list -deps + LTO", fill = "solid" },
  { id = "one", at = [29.5, 5.5], size = [9, 5], label = "1 binary", note = "1 copy of std", accent = true },
  { id = "desk", at = [42.5, 1.5], size = [13, 3.2], label = "Desktop: embed", note = "gzip + cache/memfd" },
  { id = "andr", at = [42.5, 6.4], size = [13, 3.2], label = "Android: system", note = "APK jniLibs" },
  { id = "ios", at = [42.5, 11.3], size = [13, 3.2], label = "iOS: static .a", note = "WithStaticLookup", fill = "hatch" },
]
wires = [
  { from = "p1.e", to = "bundle.w" },
  { from = "p2.e", to = "bundle.w" },
  { from = "p3.e", to = "bundle.w" },
  { from = "bundle.e", to = "one.w", style = "signal" },
  { from = "one.e", to = "desk.w", style = "signal" },
  { from = "one.e", to = "andr.w", style = "signal" },
  { from = "one.e", to = "ios.w", style = "signal" },
]
dims = [
  { from = [29.5, 10.5], to = [38.5, 10.5], label = "-tags scarf_noembed", offset = 2.4, accent = true },
]
+++
::

::::

::::chapter
+++
title = "Start reading"
+++

::directory
+++
items = [
  { icon = "rocket", title = "Quick Start", text = "Scaffold a project with scarf new or wire up a Rust cdylib by hand.", to = "/guides/quickstart" },
  { icon = "layers", title = "Types and Lifetimes", text = "POD structs, records, OwnedBytes, Arc objects, enums, and panic handling.", to = "/guides/types-and-lifetimes" },
  { icon = "reload", title = "Callbacks", text = "Implement Rust Send + Sync traits with Go interfaces via &dyn or Box<dyn>.", to = "/guides/callbacks" },
  { icon = "timer", title = "Async and Streaming", text = "Bridge async fn, Rust iterators, and scarf::Stream to context.Context and iter.Seq.", to = "/guides/async" },
  { icon = "shield", title = "Loading", text = "Library lookup order, SHA-256 verification, cache extraction, and ABI checks.", to = "/guides/loading-and-verification" },
  { icon = "package", title = "Packaging", text = "Zero-setup go get releases, scarf bundle LTO merging, Android, and iOS.", to = "/guides/packaging-and-bundling" },
]
+++
::

::::
