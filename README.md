### scarf

[![Docs](https://img.shields.io/badge/docs-scarf.ekesti.dev-e07a5f)](https://scarf.ekesti.dev)
[![CI](https://github.com/ekesti/scarf/actions/workflows/ci.yml/badge.svg)](https://github.com/ekesti/scarf/actions/workflows/ci.yml)
[![Crates.io](https://img.shields.io/crates/v/scarf.svg)](https://crates.io/crates/scarf)
[![Go Reference](https://pkg.go.dev/badge/ekesti.dev/scarf.svg)](https://pkg.go.dev/ekesti.dev/scarf)

Strongly typed, async-native Rust-to-Go FFI without `cgo`. Annotate a Rust module with `#[scarf::bridge]` and generate idiomatic Go packages backed by [`c0`](https://c0.ekesti.dev) and [`purego`](https://github.com/ebitengine/purego) (`CGO_ENABLED=0` on desktop, native packaging on Android and iOS).

Looking for ready-to-use bindings? See [`zerocgo`](https://github.com/zerocgo) for prebuilt no-`cgo` Go libraries powered by `scarf`.

- **Rich types, zero boilerplate:** zero-copy borrows (`&str`, `&[u8]`, `#[scarf(pod)]` slices), `Arc<T>` objects, typed `Result<T, E>` errors, enums, and Go `interface` callbacks.
- **Async natively:** `async fn` maps to `(ctx context.Context, ...) (T, error)` via `Waker` (Tokio-ready); canceling `ctx` drops the Rust `Future`.
- **Safe and shippable:** verifies ABI schema hash and POD layouts on load, catches Rust panics as `*scarf.PanicError`, and supports embedded releases or LTO bundling via `scarf bundle`.

#### Quick Start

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
cargo install scarf --features cli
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

#### Documentation

Full guides and API reference live at [scarf.ekesti.dev](https://scarf.ekesti.dev):

- [Quick Start](https://scarf.ekesti.dev/guides/quickstart) · [Types and Lifetimes](https://scarf.ekesti.dev/guides/types-and-lifetimes) · [Callbacks](https://scarf.ekesti.dev/guides/callbacks) · [Async](https://scarf.ekesti.dev/guides/async)
- [Loading and Verification](https://scarf.ekesti.dev/guides/loading-and-verification) · [Packaging and Bundling](https://scarf.ekesti.dev/guides/packaging-and-bundling) · [Reference](https://scarf.ekesti.dev/reference)
- End-to-end demo: [`rust/examples/demo`](rust/examples/demo/src/lib.rs) and [`examples/demo`](examples/demo/demo_test.go)

### License

[MIT](LICENSE). Made by [Ray](https://github.com/so1ve) & [Ekesti Labs](https://github.com/ekesti) with ♥️
