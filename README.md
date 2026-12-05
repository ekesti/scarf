### scarf

[![CI](https://github.com/ekesti/scarf/actions/workflows/ci.yml/badge.svg)](https://github.com/ekesti/scarf/actions/workflows/ci.yml)
[![Crates.io](https://img.shields.io/crates/v/scarf.svg)](https://crates.io/crates/scarf)
[![Go Reference](https://pkg.go.dev/badge/github.com/ekesti/scarf.svg)](https://pkg.go.dev/github.com/ekesti/scarf)

Strongly typed Rust-to-Go FFI bindings without `cgo`.

`scarf` parses Rust modules annotated with `#[scarf::bridge]` and generates idiomatic Go packages that call compiled Rust `cdylib` libraries at runtime via [`c0`](https://github.com/ekesti/c0) and [`purego`](https://github.com/ebitengine/purego) across 64-bit `linux`, `darwin`, and `windows` (`amd64` and `arm64`). Go binaries stay `CGO_ENABLED=0`, verify protocol versions and schema hashes on load, and catch Rust panics across the boundary.

#### Usage

Add `scarf` to a `cdylib` Rust crate and annotate a module with `#[scarf::bridge]`:

```sh
cargo add scarf
```

```rust
#[scarf::bridge]
pub mod math {
    use std::sync::atomic::{AtomicI64, Ordering};
    use scarf::OwnedBytes;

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

    #[scarf(export)]
    pub async fn generate(len: usize) -> Result<OwnedBytes, String> {
        Ok(OwnedBytes::new(vec![0x2a; len]))
    }
}
```

Build the shared library and generate Go bindings with the CLI (or via `scarf::codegen::generate` in `build.rs` with `features = ["codegen"]`):

```sh
cargo install scarf --features cli
cargo build --release -p mylib
scarf gen --input src/lib.rs --out ../go/math --pkg math --lib mylib
```

Call the generated package from pure Go (`go get github.com/ekesti/scarf`):

```go
sum := math.DotSum([]math.Vec2{{X: 3, Y: 4}, {X: 1, Y: 2}})

counter := math.NewCounter(10)
defer counter.Close()
total := counter.Add(5)

_, err := math.Divide(10, 0)
var divZero math.MathErrorDivisionByZero
if errors.As(err, &divZero) {
	// Typed Rust error matched in Go
}

ctx, cancel := context.WithTimeout(context.Background(), time.Second)
defer cancel()
buf, err := math.Generate(ctx, 4096)
if err == nil {
	defer buf.Close()
	_ = buf.Bytes() // Zero-copy view into Rust memory
}
```

See [`rust/examples/demo`](rust/examples/demo/src/lib.rs) and [`examples/demo`](examples/demo/demo_test.go) for a complete runnable example.

#### Attributes & Types

| Rust | Go | Notes |
| --- | --- | --- |
| `bool`, `i8..i64`, `u8..u64`, `isize`, `usize`, `f32`, `f64` | Matching primitives | Passed directly by value |
| `&str`, `&[u8]`, `&mut [u8]` | `string`, `[]byte` | Zero-copy borrow for the duration of the call |
| `#[scarf(pod)] struct`, `&[Pod]`, `&mut [Pod]` | `struct` (`structs.HostLayout`), `[]Pod` | Verified size, alignment, and field offsets |
| `scarf::OwnedBytes` | `*scarf.OwnedBytes` | Zero-copy Rust-owned buffer; release with `Close()` |
| `String`, `Vec<T>`, `Option<T>` | `string`, `[]T`, `*T` | Value-copied across the boundary |
| `#[scarf(record)] struct` | `struct` | Arbitrary nested value types |
| `#[scarf(export)] enum` | Sealed interface + variant structs | Unit, tuple, and struct variants; implements `error` in `Result` |
| `#[scarf(object)] struct` | `*Object` with `Close()` | Backed by `Arc<T>`; safe for concurrent calls |
| `#[scarf(callback)] trait` | `interface` | Borrowed (`&dyn`) or owned (`Box<dyn>`); supports `Result<T, E>` returns |
| `Result<T, E>` | `(T, error)` | Rust panics return `*scarf.PanicError` |
| `#[scarf(export)] async fn` | `(ctx context.Context, ...) (T, error)` | Bridges any Rust `Future` via `Waker`; canceling `ctx` drops the `Future` (optional `tokio` feature enters a Tokio reactor) |

#### Library Loading

Package-level functions load the default `*Library` lazily on first call. Call `Init(opts...)` at startup to handle load errors explicitly, or `Open(opts...)` to manage separate instances.

Resolution order: `scarf.WithPath` -> environment variable (`DefaultEnvVar`, e.g. `SCARF_MYLIB_LIB`, or `scarf.WithEnvVar`) -> `scarf.WithSearchDirs` -> executable directory (and macOS `../Frameworks`) -> `scarf.WithEmbedded` extracted to a SHA-256-keyed cache. Pass `scarf.WithSHA256` to verify the file digest before loading.

#### Embedding & Packaging

Pass `--embed-dir <rel_dir>` (or `GenerateOptions.embed_dir`) to emit 6 build-tagged `<pkg>_embed_<os>_<arch>.go` files that embed `<rel_dir>/<os>_<arch>/<lib>` and register it via `SetDefaultOptions`. Add `--embed-gzip` (`GenerateOptions.embed_gzip`) to embed gzip-compressed `<lib>.gz` files instead; `scarf.WithEmbedded` auto-detects gzip bytes and decompresses them on demand to the SHA-256-keyed cache:

```sh
scarf gen --input src/lib.rs --out ../go/math --pkg math --lib mylib --embed-dir libs --embed-gzip
```

To keep `main` free of compiled binaries while giving Go consumers zero-setup `go get`, build (and optionally `gzip -9`) the 6 `cdylib` targets into `libs/<os>_<arch>/` during CI release, run `scarf gen ... --embed-dir libs --embed-gzip`, and tag that detached release commit (`vX.Y.Z`) without merging binaries back into `main`.

Generated embed files carry the `!scarf_noembed` build constraint. Applications importing multiple `scarf`-powered Go packages can deduplicate Rust `std` and shared crates into one library without publishing Rust crates to crates.io:

```sh
scarf bundle --dir . --out .
CGO_ENABLED=0 go build -tags scarf_noembed .
```

`scarf bundle` inspects `go list -deps` to discover every imported `scarf` Go package (reading Rust sources directly from `$GOMODCACHE` or local `replace` paths via `//scarf:crate`), links all discovered `rlib`s into a single LTO-deduplicated gzip-compressed `cdylib`, and emits `scarf_bundle_<os>_<arch>.go` (`//go:build <os> && <arch> && scarf_noembed`) so all packages share one extracted file and one `dlopen` handle.

#### Performance

`scarf` dispatches calls directly through [`c0`](https://github.com/ekesti/c0) assembly trampolines with pooled call frames and zero-copy slice/POD borrows, avoiding `cgo` scheduling overhead and heap allocations on hot paths.

Measured on Linux `amd64` (Ryzen 7 PRO 8840HS, Go 1.27.3 `CGO_ENABLED=0`, reproducible via `just bench`):

- **Scalar call (`BenchmarkDemoAddF64ZeroAlloc`)**: ~`44 ns/op`, `0 B/op`, `0 allocs/op`
- **Borrowed POD slice sum (`BenchmarkDemoSumPodZeroAlloc`)**: ~`369 ns/op`, `0 B/op`, `0 allocs/op`
- **Go callback invoked from Rust (`BenchmarkDemoBorrowedCallback`)**: ~`304 ns/op`
- **Real-world `zerocgo` bindings** (all `lto = "fat"` release `cdylib`s): `zerocgo/regex` reaches `1.53 GB/s` on 64 KB `FindAllInto` (**43.3x** faster than Go `regexp`, `0 B/op`), `zerocgo/rodio` decodes 5s stereo WAV at `17.7 GB/s` (**12.0x** vs stdlib, `0 B/op`), `zerocgo/image` encodes 1024x1024 PNG **6.2x** faster than stdlib `image/png`, and `zerocgo/resvg` / `zerocgo/lyon` render and tessellate into caller buffers with `0 allocs/op`.

### License

[MIT](LICENSE). Made by [Ray](https://github.com/so1ve) & [Ekesti Labs](https://github.com/ekesti) with ♥️
