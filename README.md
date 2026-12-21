## scarf

[![Docs](https://img.shields.io/badge/docs-scarf.ekesti.dev-e07a5f)](https://scarf.ekesti.dev)
[![CI](https://github.com/ekesti/scarf/actions/workflows/ci.yml/badge.svg)](https://github.com/ekesti/scarf/actions/workflows/ci.yml)
[![Crates.io](https://img.shields.io/crates/v/scarf.svg)](https://crates.io/crates/scarf)
[![Go Reference](https://pkg.go.dev/badge/ekesti.dev/scarf.svg)](https://pkg.go.dev/ekesti.dev/scarf)

Typed, async-native Rust-to-Go FFI without `cgo`. Mark a Rust module with `#[scarf::bridge]` and generate a regular Go package backed by [`c0`](https://c0.ekesti.dev) and [`purego`](https://github.com/ebitengine/purego) (`CGO_ENABLED=0` on desktop, native packaging on Android and iOS).

- **Rich types, no `extern "C"` glue:** zero-copy borrows (`&str`, `&[u8]`, `#[scarf(pod)]` slices), `OwnedBytes`, `Arc<T>` objects, typed `Result<T, E>` errors, enums, and Go `interface` callbacks.
- **Async and streaming:** `async fn` maps to `(ctx context.Context, ...) (T, error)` via `Waker` (Tokio-ready), and Rust iterators / `scarf::Stream` map to Go `iter.Seq` / `iter.Seq2` with immediate drop cancellation.
- **Verified and shippable:** checks protocol version and ABI schema hash on load, checks POD layouts in generated tests, catches Rust panics as `*scarf.PanicError`, and supports `scarf new` project scaffolding plus LTO bundling via `scarf bundle`.

### Quick Start

Scaffold a full Rust + Go project interactively:

```sh
cargo install scarf --features cli
scarf new
```

Or wire up an existing Rust `cdylib` crate manually:

1. Annotate a Rust `cdylib` crate (`cargo add scarf`):

```rust
#[scarf::bridge]
pub mod calc {
    #[scarf(export)]
    pub fn add(a: i64, b: i64) -> i64 { a + b }

    #[scarf(export)]
    pub async fn compute(x: i64) -> i64 { x * 2 }
}
```

2. Build the shared library and generate the Go package:

```sh
cargo build --release
scarf gen --input src/lib.rs --out ./calc --pkg calc --lib calc
```

3. Load and call from Go (`go get ekesti.dev/scarf`):

```go
if err := calc.Init(scarf.WithPath("./target/release/libcalc.so")); err != nil {
	log.Fatal(err)
}
sum := calc.Add(20, 22)
val, err := calc.Compute(ctx, sum) // canceling ctx drops the Rust Future
```

### Links

- [Documentation](https://scarf.ekesti.dev)
- [Prebuilt bindings (zerocgo)](https://github.com/zerocgo)

### License

Copyright © 2026 [Ray](https://github.com/so1ve) ([Ekesti Labs](https://github.com/ekesti))

`scarf` is licensed under the [MIT License](LICENSE).
