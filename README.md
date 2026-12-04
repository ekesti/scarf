# scarf

Strongly typed Rust-to-Go FFI bindings without `cgo`.

`scarf` generates idiomatic Go packages from annotated Rust modules and calls compiled Rust shared libraries (`cdylib`) at runtime via [`purego`](https://github.com/ebitengine/purego). Go binaries stay `CGO_ENABLED=0`, cross-compile without a C toolchain, and catch Rust panics and ABI mismatches safely across the boundary.

- **No `cgo`, no C headers.** Annotate a Rust module with `#[scarf::bridge]`, generate the Go package, and import it directly.
- **Rich Rust types in Go.** Supports `#[repr(C)]` POD structs and slices, records, tagged enums, `Option`, `Vec`, `Result<T, E>` (compatible with `errors.As`), thread-safe opaque objects, Go callbacks, and `context.Context`-aware async functions.
- **Zero-copy where it matters.** Borrow Go slices (`&[u8]`, `&mut [u8]`, `&[Pod]`, `&mut [Pod]`) directly in Rust, return Rust-allocated buffers without copying via `OwnedBytes`, and run scalar/slice hot paths with zero heap allocations.

## Quick Start

### 1. Define a bridge module in Rust

Compile your crate as `crate-type = ["cdylib"]` and add `scarf`:

```sh
cargo add scarf
```

```rust
#[scarf::bridge]
pub mod math {
    use std::sync::atomic::{AtomicI64, Ordering};
    use scarf::{CancelToken, OwnedBytes};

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

    #[scarf(export(async))]
    pub fn generate(len: usize, cancel: CancelToken) -> Result<OwnedBytes, String> {
        if cancel.is_canceled() {
            return Err("canceled".to_string());
        }
        Ok(OwnedBytes::new(vec![0x2a; len]))
    }
}
```

### 2. Build the shared library and generate Go bindings

Generate bindings using the `scarf` CLI:

```sh
cargo install scarf --features cli
cargo build --release -p mylib
scarf --input src/lib.rs --out ../go/math --pkg math --lib mylib
```

Or generate directly from `build.rs` with `scarf = { version = "...", features = ["codegen"] }` under `[build-dependencies]`:

```rust
let mut opts = scarf::codegen::GenerateOptions::new("src/lib.rs", "../go/math", "math");
opts.lib_name = "mylib".into();
scarf::codegen::generate(&opts)?;
```

Code generation outputs `<pkg>_gen.go` along with `<pkg>_abi_test.go`, which verifies the loaded library's schema hash and every `#[scarf(pod)]` struct's size, alignment, and field offsets against Rust at test time.

### 3. Call it from pure Go (`CGO_ENABLED=0`)

```sh
go get github.com/ekesti/scarf
```

```go
lib, err := math.Open("./target/release/libmylib.so")
if err != nil {
	log.Fatal(err)
}
defer lib.Close()

sum := lib.DotSum([]math.Vec2{{X: 3, Y: 4}, {X: 1, Y: 2}})

counter := lib.NewCounter(10)
defer counter.Close()
total := counter.Add(5)

_, err = lib.Divide(10, 0)
var divZero math.MathErrorDivisionByZero
if errors.As(err, &divZero) {
	// Typed Rust error matched in Go
}

ctx, cancel := context.WithTimeout(context.Background(), time.Second)
defer cancel()
buf, err := lib.Generate(ctx, 4096)
if err == nil {
	defer buf.Close()
	_ = buf.Bytes() // Zero-copy view into Rust memory
}
```

See [`rust/examples/demo`](rust/examples/demo/src/lib.rs) and [`examples/demo`](examples/demo/demo_test.go) for a complete runnable example covering records, callbacks, in-place buffers, cancellation, and panic handling.

## Supported Types

| Rust | Go | Notes |
| --- | --- | --- |
| `bool`, `i8..i64`, `u8..u64`, `isize`, `usize`, `f32`, `f64` | Matching Go primitives | Passed directly in registers; zero heap allocations |
| `&str`, `&[u8]`, `&mut [u8]` | `string`, `[]byte` | Zero-copy borrow for the duration of the call |
| `#[scarf(pod)] struct`, `&[Pod]`, `&mut [Pod]` | `struct` (`structs.HostLayout`), `[]Pod` | Verified size, alignment, and field offsets |
| `scarf::OwnedBytes` | `*runtime.OwnedBytes` | Zero-copy Rust-owned buffer; release with `Close()` |
| `String`, `Vec<T>`, `Option<T>` | `string`, `[]T`, `*T` | Value-copied across the boundary |
| `#[scarf(record)] struct` | `struct` | Arbitrary nested value types |
| `#[scarf(export)] enum` | Sealed interface + variant structs | Supports unit, tuple, and struct variants; implements `error` when used in `Result` |
| `#[scarf(object)] struct` | `*Object` with `Close()` | Backed by `Arc<T>`; safe for concurrent Go calls |
| `#[scarf(callback)] trait` | Go `interface` | Borrowed (`&dyn Trait`) or owned (`Box<dyn Trait>`) across Rust threads |
| `Result<T, E>` | `(T, error)` | Rust panics also return `*runtime.PanicError` instead of aborting the process |
| `#[scarf(export(async))]` (+ optional `CancelToken`) | `(ctx context.Context, ...) (T, error)` | Runs on a Rust worker thread without pinning a Go OS thread |

## Loading Shared Libraries

`OpenWithOptions` resolves the shared library in the following order:

1. `LoadOptions.Path` (explicit file path)
2. Environment variable named by `LoadOptions.EnvVar`
3. Directories listed in `LoadOptions.SearchDirs`
4. Next to the Go executable (and `../Frameworks` inside macOS `.app` bundles)
5. `LoadOptions.Embedded` bytes extracted to a SHA-256-keyed cache directory

When `LoadOptions.ExpectedSHA256` is set, the file digest is verified before loading. On every open, `scarf` checks the library's protocol version and schema hash and fails fast if the Go bindings and compiled `cdylib` do not match.

## Benchmarks

Measured on Linux `amd64` (AMD Ryzen 7 PRO 8840HS) with `CGO_ENABLED=0` via `just bench`:

| Benchmark | Time | Memory | Allocations |
| --- | ---: | ---: | ---: |
| `AddF64` (scalar float64 call) | 66.9 ns/op | 0 B/op | 0 allocs/op |
| `SumPod` (zero-copy slice of 256 `Vec2`) | 377.7 ns/op | 0 B/op | 0 allocs/op |
| `RunWithBorrowedCallback` (Go -> Rust -> Go round-trip) | 917.1 ns/op | 328 B/op | 9 allocs/op |

## Platforms & Requirements

- **Targets:** 64-bit Linux, macOS, and Windows (`amd64` and `arm64`).
- **Go:** 1.24+ (uses `structs.HostLayout` and `runtime.AddCleanup`).
- **Rust:** Edition 2024.

## Development

The repository includes a [`devenv`](https://devenv.sh) + `direnv` setup and a [`Justfile`](Justfile):

```sh
direnv allow
just check   # format check, clippy, go vet, macOS/Windows cross-build, Rust & Go tests
just gen     # regenerate examples/demo bindings from rust/examples/demo/src/lib.rs
just bench   # run Go benchmarks against release cdylib
```

## License

[MIT](LICENSE). Made by [Ray](https://github.com/so1ve) & [Ekesti Labs](https://github.com/ekesti) with ♥️
