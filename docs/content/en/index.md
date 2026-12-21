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

```lineform
title "Scarf FFI Stack"
projection iso

stack dz=2.2 {
  plate rust "Rust cdylib / .a" {
    bin: store "Compiled Rust" fill=solid detail="Embedded cache/memfd, Android jniLibs, or iOS static .a"
  }
  plate bridge "#[scarf::bridge]" {
    macro: box "Export Shims" fill=hatch detail="catch_unwind, wire codecs, and 64-bit ABI schema hash"
  }
  plate abi "c0 + purego" {
    tramp: box "Compiled Stubs" accent detail="Zero reflection, direct register and slice ABI"
  }
  plate go "Generated Go Package" {
    pkg: box "Your Go App" fill=grid detail="CGO_ENABLED=0 typed API, errors, Context, and iter.Seq"
  }
}

go.pkg -> abi.tramp "CGO_ENABLED=0" style=signal
abi.tramp -> bridge.macro "no reflect" style=signal
bridge.macro -> rust.bin "schema hash" style=signal
```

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

```lineform
title "Async Waker & Cancellation Bridge"

row gap=2 align=center {
  group flow "Normal Completion (no parked OS thread)" badge="WAKER" {
    col gap=1.2 align=center {
      call: box "Go: Compute(ctx)" color=blue detail="Creates Rust Future and binds a buffered Waker channel"
      pend: box "Rust: Poll::Pending" fill=hatch detail="Registers Go-backed Waker and returns without blocking an OS thread"
      wake: bus "waker.wake()" accent detail="Signals the buffered Go channel from any Rust thread or runtime"
      ready: box "Rust: Poll::Ready" fill=solid color=green detail="Goroutine polls again across FFI and decodes the result"
    }
  }
  group cancel "On ctx.Done()" badge="CANCEL" {
    col gap=1.2 align=center {
      ctx: box "ctx canceled" color=yellow detail="Go select wakes immediately on ctx.Done()"
      drop: box "future_drop" accent detail="Drops the boxed Rust Future so Drop guards run immediately"
    }
  }
}

flow.call -> flow.pend "start" style=signal
flow.pend -> flow.wake "notify" style=signal
flow.wake -> flow.ready "poll again" style=signal
cancel.ctx -> cancel.drop "immediate drop" style=signal
```

::::

::::chapter
+++
title = "Merge crates into\none LTO binary"
lead = "When a Go app imports several Scarf packages, scarf bundle finds them with go list -deps and links all of their Rust crates into one shared library for desktop, Android, or iOS."
+++

```lineform
title "scarf bundle LTO Deduplication"

row gap=2 align=center {
  group deps "Imported Go Packages" badge="go list -deps" {
    col gap=1 align=stretch {
      p1: box "zerocgo/resvg" detail="Declares //scarf:crate directive"
      p2: box "zerocgo/image" detail="Declares //scarf:crate directive"
      p3: box "zerocgo/regex" detail="Declares //scarf:crate directive"
    }
  }
  bundle: box "scarf bundle" fill=solid color=blue detail="Merges discovered Rust crates into one Cargo workspace with LTO"
  one: store "1 LTO Binary" accent detail="Single copy of Rust std and shared crates (-tags scarf_noembed)"
  group targets "Platform Packaging" badge="TARGETS" {
    col gap=1 align=stretch {
      desk: box "Desktop: embed" color=green detail="Gzipped cdylib extracted to SHA-256 cache (Linux memfd fallback)"
      andr: box "Android: system" color=cyan detail="Unembedded .so staged for APK jniLibs via WithSystemLib"
      ios: box "iOS: static .a" fill=hatch color=yellow detail="Static library with generated lookup table (WithStaticLookup)"
    }
  }
}

deps.p1 -> bundle
deps.p2 -> bundle
deps.p3 -> bundle
bundle -> one "LTO" style=signal
one -> targets.desk style=signal
one -> targets.andr style=signal
one -> targets.ios style=signal
```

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
