+++
title = "Quick Start"
description = "Scaffold a Rust and Go project with scarf new, or wire up #[scarf::bridge] and scarf gen by hand."
+++

# Quick Start

Start with `scarf new` for a ready-to-run project, or follow the manual steps below to add `scarf` to an existing crate. Complete examples live in [`rust/examples/demo`](https://github.com/ekesti/scarf/blob/main/rust/examples/demo/src/lib.rs) and [`examples/demo`](https://github.com/ekesti/scarf/blob/main/examples/demo/demo_test.go).

## Fastest path: `scarf new`

Install the CLI and scaffold a project:

```sh
cargo install scarf --features cli
scarf new
```

When attached to a terminal, `scarf new` prompts for the project name, template (`lib` or `app`), Go module path, package name, optional Tokio async/stream starter, `Justfile`, CI, and 6-platform release workflow.

For non-interactive setup:

```sh
scarf new my-calc --module github.com/you/my-calc --yes
cd my-calc
go mod tidy
just test
```

See [CLI and `build.rs` Reference](/reference/cli#scaffolding-a-project-scarf-new) for every `scarf new` flag.

## Manual setup

### 1. Create a Rust `cdylib` crate

Set `crate-type = ["cdylib"]` in `Cargo.toml` and add `scarf`:

```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
scarf = "*"
```

Write your bridge module in `src/lib.rs`:

```rust
#[scarf::bridge]
pub mod calc {
    use std::sync::atomic::{AtomicI64, Ordering};

    #[scarf(pod)]
    #[derive(Clone, Copy)]
    pub struct Vec2 {
        pub x: f32,
        pub y: f32,
    }

    #[scarf(export)]
    pub enum CalcError {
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
    pub fn divide(a: f64, b: f64) -> Result<f64, CalcError> {
        if b == 0.0 {
            return Err(CalcError::DivisionByZero);
        }
        Ok(a / b)
    }

    #[scarf(export)]
    pub async fn compute(x: i64) -> i64 {
        x * 2
    }
}
```

### 2. Build the shared library and generate Go bindings

```sh
cargo build --release                                           # target/release/libcalc.{so,dylib,dll}
cargo install scarf --features cli
scarf gen --input src/lib.rs --out ./calc --pkg calc --lib calc
```

`scarf gen` writes two files:

- `./calc/calc_gen.go`: the Go package wrapping your Rust module.
- `./calc/calc_abi_test.go`: a `go test` that checks protocol version, schema hash, and `#[scarf(pod)]` struct layouts against the compiled `cdylib`.

::callout
+++
type = "note"
title = "Generating from build.rs"
+++
You can run code generation from `build.rs` instead of the CLI by enabling `features = ["codegen"]`. See [CLI Reference](/reference/cli#generating-from-buildrs).
::

### 3. Call the generated package from Go

Add the `scarf` Go runtime:

```sh
go get ekesti.dev/scarf
```

Import the generated `calc` package and point it at the compiled shared library:

```go
package main

import (
	"context"
	"errors"
	"fmt"
	"log"

	"ekesti.dev/scarf"
	"example.com/myapp/calc"
)

func main() {
	// Load explicitly, or omit Init and set SCARF_CALC_LIB,
	// or embed the binary with `scarf gen --embed-dir`.
	if err := calc.Init(scarf.WithPath("./target/release/libcalc.so")); err != nil {
		log.Fatal(err)
	}

	sum := calc.DotSum([]calc.Vec2{{X: 3, Y: 4}, {X: 1, Y: 2}})

	counter := calc.NewCounter(10)
	defer counter.Close()
	total := counter.Add(5)

	if _, err := calc.Divide(10, 0); errors.Is(err, calc.CalcErrorDivisionByZero) {
		fmt.Println("typed Rust error:", err)
	}

	val, err := calc.Compute(context.Background(), 21)
	fmt.Println(sum, total, val, err)
}
```

Run with `cgo` disabled:

```sh
CGO_ENABLED=0 go run .
```

Next: read [Types and Lifetimes](/guides/types-and-lifetimes) for `pod` vs `record` structs, `OwnedBytes`, enums, and panic behavior, or [Packaging](/guides/packaging-and-bundling) to publish zero-setup `go get` releases.
