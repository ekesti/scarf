### scarf

[![CI](https://github.com/ekesti/scarf/actions/workflows/ci.yml/badge.svg)](https://github.com/ekesti/scarf/actions/workflows/ci.yml)
[![Crates.io](https://img.shields.io/crates/v/scarf.svg)](https://crates.io/crates/scarf)
[![Go Reference](https://pkg.go.dev/badge/github.com/ekesti/scarf.svg)](https://pkg.go.dev/github.com/ekesti/scarf)

Strongly typed Rust-to-Go FFI bindings without `cgo`.

`scarf` parses Rust modules annotated with `#[scarf::bridge]` and generates Go packages that call compiled Rust `cdylib` libraries at runtime via [`c0`](https://github.com/ekesti/c0) and [`purego`](https://github.com/ebitengine/purego). Go binaries build with `CGO_ENABLED=0` across 64-bit `linux`, `darwin`, and `windows` (`amd64` and `arm64`), verify protocol versions and ABI schema hashes on load, and catch Rust panics across the boundary.

Looking for ready-to-use bindings? Visit [`zerocgo`](https://github.com/zerocgo) for a collection of prebuilt no-`cgo` Go libraries powered by `scarf` (such as `resvg`, `image`, `tantivy`, `regex`, `quickjs`, `pdf`, and `rapier`).

#### Quick Start

##### 1. Annotate a Rust `cdylib` crate

```sh
cargo add scarf
```

```rust
#[scarf::bridge]
pub mod math {
    use std::sync::atomic::{AtomicI64, Ordering};

    #[scarf(pod)]
    #[derive(Clone, Copy)]
    pub struct Vec2 {
        pub x: f32,
        pub y: f32,
    }

    #[scarf(export)]
    pub enum MathError {
        DivisionByZero,
    }

    #[scarf(object)]
    pub struct Counter {
        val: AtomicI64,
    }

    impl Counter {
        #[scarf(export)]
        pub fn new(initial: i64) -> Self {
            Self { val: AtomicI64::new(initial) }
        }

        #[scarf(export)]
        pub fn add(&self, delta: i64) -> i64 {
            self.val.fetch_add(delta, Ordering::SeqCst) + delta
        }
    }

    #[scarf(export)]
    pub fn dot_sum(points: &[Vec2]) -> f64 {
        points.iter().map(|p| f64::from(p.x * p.x + p.y * p.y)).sum()
    }

    #[scarf(export)]
    pub fn divide(a: f64, b: f64) -> Result<f64, MathError> {
        if b == 0.0 {
            return Err(MathError::DivisionByZero);
        }
        Ok(a / b)
    }
}
```

##### 2. Build the shared library and generate Go bindings

```sh
cargo install scarf --features cli
cargo build --release -p mylib
scarf gen --input src/lib.rs --out ../go/math --pkg math --lib mylib
```

You can also invoke code generation from `build.rs` via `scarf::codegen::generate` with `features = ["codegen"]`.

##### 3. Call from Go

```sh
go get github.com/ekesti/scarf
```

```go
sum := math.DotSum([]math.Vec2{{X: 3, Y: 4}, {X: 1, Y: 2}})

counter := math.NewCounter(10)
defer counter.Close()
total := counter.Add(5)

if _, err := math.Divide(10, 0); errors.Is(err, math.MathErrorDivisionByZero) {
	// Typed Rust error matched in Go
}
```

For `async fn`, `OwnedBytes`, and Go callbacks, see [`rust/examples/demo`](rust/examples/demo/src/lib.rs) and [`examples/demo`](examples/demo/demo_test.go).

#### Supported Types and Attributes

| Rust | Go | Notes |
| --- | --- | --- |
| `bool`, `i8..i64`, `u8..u64`, `isize`, `usize`, `f32`, `f64` | Matching primitives | Passed by value |
| `&str`, `&[u8]`, `&mut [u8]` | `string`, `[]byte` | Zero-copy borrow for the duration of the call |
| `#[scarf(pod)] struct`, `&[Pod]`, `&mut [Pod]` | `struct` (`structs.HostLayout`), `[]Pod` | Size, alignment, and field offsets checked on load |
| `scarf::OwnedBytes` | `*scarf.OwnedBytes` | Zero-copy Rust-owned buffer; release with `Close()` |
| `String`, `Vec<T>`, `Option<T>` | `string`, `[]T`, `*T` | Value-copied across the boundary |
| `#[scarf(record)] struct` | `struct` | Arbitrary nested value types |
| `#[scarf(export)] enum` | `uint32` constants or sealed interface + variant structs | Pure unit enums generate `uint32` constants; enums with payloads generate sealed interfaces; both implement `error` in `Result` |
| `#[scarf(object)] struct` | `*Object` with `Close()` | Backed by `Arc<T>`; safe for concurrent calls |
| `#[scarf(callback)] trait` | `interface` | Borrowed (`&dyn`) or owned (`Box<dyn>`); supports `Result<T, E>` |
| `Result<T, E>` | `(T, error)` | Rust panics return `*scarf.PanicError` |
| `#[scarf(export)] async fn` | `(ctx context.Context, ...) (T, error)` | Bridges any Rust `Future` via `Waker`; canceling `ctx` drops the `Future` (enable the `tokio` feature for Tokio reactors) |

#### Library Loading

Package-level functions load the default `*Library` lazily on first call. Call `Init(opts...)` at startup to handle load errors explicitly, or `Open(opts...)` to manage separate instances.

Libraries resolve in this order:

1. Explicit path (`scarf.WithPath`)
2. Environment variable (`DefaultEnvVar`, such as `SCARF_MYLIB_LIB`, or `scarf.WithEnvVar`)
3. Custom search directories (`scarf.WithSearchDirs`)
4. Executable directory (and `../Frameworks` on macOS)
5. Embedded binary (`scarf.WithEmbedded`), extracted to a SHA-256-keyed cache

Pass `scarf.WithSHA256` to verify the file digest before loading.

#### Packaging and Bundling

##### Embedding Binaries

Pass `--embed-dir <rel_dir>` (or `GenerateOptions.embed_dir`) to emit 6 build-tagged `<pkg>_embed_<os>_<arch>.go` files that embed `<rel_dir>/<os>_<arch>/<lib>`. Add `--embed-gzip` (`GenerateOptions.embed_gzip`) to embed gzip-compressed `<lib>.gz` files, which `scarf.WithEmbedded` detects and decompresses on demand:

```sh
scarf gen --input src/lib.rs --out ../go/math --pkg math --lib mylib --embed-dir libs --embed-gzip
```

To keep `main` free of compiled binaries while giving Go users zero-setup `go get`, build (and gzip) the 6 `cdylib` targets during CI release, run `scarf gen ... --embed-dir libs --embed-gzip`, and tag that detached release commit (`vX.Y.Z`).

##### Deduplicating Multiple Packages

Generated embed files carry the `!scarf_noembed` build constraint. Apps importing multiple `scarf` Go packages can merge their Rust crates into one shared library without publishing crates to crates.io:

```sh
scarf bundle --dir . --out .
# Or customize Cargo features per crate (ABI stays identical):
scarf bundle --dir . --out . -F zerocgo-resvg=no-default,svgz -F zerocgo-image=no-default,png,webp,resize
CGO_ENABLED=0 go build -tags scarf_noembed .
```

`scarf bundle` inspects `go list -deps` to discover imported `scarf` packages, reads their Rust sources via `//scarf:crate`, links all discovered `rlib`s into one LTO-deduplicated gzip-compressed `cdylib`, and emits `scarf_bundle_<os>_<arch>.go` (`scarf_noembed`) so every package shares one library handle.

#### Performance

`scarf` dispatches calls through [`c0`](https://github.com/ekesti/c0) assembly trampolines with pooled call frames and zero-copy slice and POD borrows.

Measured on Linux `amd64` (Ryzen 7 PRO 8840HS, Go 1.27.3 `CGO_ENABLED=0`, reproducible via `just bench`):

| Benchmark | Time | Allocations |
| --- | --- | --- |
| Scalar call (`BenchmarkDemoAddF64ZeroAlloc`) | ~`44 ns/op` | `0 B/op`, `0 allocs/op` |
| Borrowed POD slice sum (`BenchmarkDemoSumPodZeroAlloc`) | ~`369 ns/op` | `0 B/op`, `0 allocs/op` |
| Go callback invoked from Rust (`BenchmarkDemoBorrowedCallback`) | ~`304 ns/op` | - |

Real-world [`zerocgo`](https://github.com/zerocgo) bindings (release `cdylib`s with `lto = "fat"`):

- `zerocgo/regex`: `1.53 GB/s` on 64 KB `FindAllInto` (43.3x faster than Go `regexp`, `0 B/op`)
- `zerocgo/rodio`: `17.7 GB/s` decoding 5s stereo WAV (12.0x vs stdlib, `0 B/op`)
- `zerocgo/image`: 1024x1024 PNG encoding 6.2x faster than stdlib `image/png`
- `zerocgo/resvg` and `zerocgo/lyon`: render and tessellate into caller buffers with `0 allocs/op`

### License

[MIT](LICENSE). Made by [Ray](https://github.com/so1ve) & [Ekesti Labs](https://github.com/ekesti) with ♥️
