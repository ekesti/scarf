+++
title = "CLI and build.rs"
description = "Reference for scarf new, scarf gen, build.rs codegen, and scarf bundle CLI flags."
+++

# CLI and `build.rs` Reference

Install the `scarf` CLI from crates.io:

```sh
cargo install scarf --features cli
```

## Scaffolding a project (`scarf new`)

Run `scarf new` (alias `scarf init`) to create a Go and Rust project. Any omitted option is prompted interactively on a terminal; pass `--yes` (`-y`) or explicit flags to run non-interactively:

```sh
# Interactive prompt
scarf new

# Non-interactive library with defaults (Justfile, CI, and 6-platform release workflow)
scarf new my-calc --module github.com/you/my-calc --yes

# Go binary app with Tokio async + Stream starter and no release workflow
scarf new my-app --kind app --module github.com/you/my-app --async --no-release --yes
```

| Flag | Default | Description |
| --- | --- | --- |
| `[NAME]` | prompted | Target directory and project name (use `.` for the current directory) |
| `-k, --kind <lib\|app>` | `lib` | Project template: publishable Go library (`lib`) or Go binary with `internal/<pkg>` (`app`) |
| `-m, --module <PATH>` | `github.com/you/<name>` | Go module path written to `go.mod` |
| `-p, --pkg <NAME>` | derived from name | Go package name and `#[scarf::bridge]` module name |
| `--crate-name <NAME>` | derived from name | Rust Cargo package name (library stem replaces `-` with `_`) |
| `--async` / `--no-async` | `false` | Include Tokio `async fn` and `scarf::Stream` starter code |
| `--justfile` / `--no-justfile` | `true` | Include a `Justfile` with `gen`, `lint`, `build`, and `test` recipes |
| `--ci` / `--no-ci` | `true` | Include `.github/workflows/ci.yml` for Linux, macOS, and Windows |
| `--release` / `--no-release` | `true` (`lib`), `false` (`app`) | Include 6-platform gzip `//go:embed` `.github/workflows/release.yml` |
| `-y, --yes` | `false` | Skip interactive prompts and use defaults for omitted flags |
| `-f, --force` | `false` | Allow scaffolding into a non-empty directory |
| `--runtime-import <PATH>` | `ekesti.dev/scarf` | Go import path for the `scarf` runtime package |
| `--no-gofmt` | `false` | Skip running `gofmt` on generated Go files |

## What `scarf gen` produces

Running `scarf gen --input src/lib.rs --out ./calc --pkg calc --lib calc` writes:

1. **`<pkg>_gen.go`**: Go wrappers, constants, `Init`, `Open`, `SetDefaultOptions`, and the `//scarf:crate` directive (when the Rust crate sits inside the output tree).
2. **`<pkg>_abi_test.go`**: `TestGeneratedABIContract`, which opens the compiled `cdylib` and checks `ExpectedProtocolVersion`, `ExpectedSchemaHash`, and every `#[scarf(pod)]` struct layout.
3. **`<pkg>_embed_<os>_<arch>.go`** (only when `--embed-dir` is set): six build-tagged files (`//go:build <os> && <arch> && !scarf_noembed`) embedding `<embed_dir>/<os>_<arch>/<lib>` (or `<lib>.gz` with `--embed-gzip`) via `SetDefaultOptions(scarf.WithEmbedded(...))`.

## Generating from `build.rs`

To generate Go bindings during `cargo build` without installing the CLI, enable `features = ["codegen"]`:

```toml
[build-dependencies]
scarf = { version = "*", default-features = false, features = ["codegen"] }
```

```rust
fn main() {
    println!("cargo:rerun-if-changed=src/lib.rs");
    let mut opts = scarf::codegen::GenerateOptions::new("src/lib.rs", "../go/calc", "calc");
    opts.lib_name = "calc".into();
    scarf::codegen::generate(&opts).expect("scarf codegen failed");
}
```

## `scarf gen` flags

| Flag | Default | Description |
| --- | --- | --- |
| `-i, --input <PATH>` | required | Rust source file containing `#[scarf::bridge]` |
| `-o, --out <DIR>` | required | Output directory for generated Go files |
| `-p, --pkg <NAME>` | required | Go package name |
| `-l, --lib <STEM>` | same as `--pkg` | Shared library stem (`calc` -> `libcalc.so` / `libcalc.dylib` / `calc.dll`) |
| `-m, --module <NAME>` | auto | Select a specific `#[scarf::bridge]` module when a file defines more than one |
| `--embed-dir <REL_DIR>` | none | Relative directory under `--out` holding `<os>_<arch>/<lib>` to generate 6 embed files |
| `--embed-gzip` | `false` | Embed gzip-compressed `<lib>.gz` files |
| `--runtime-import <PATH>` | `ekesti.dev/scarf` | Go import path for the `scarf` runtime package |
| `--no-gofmt` | `false` | Skip running `gofmt` on generated Go files |

## `scarf bundle` flags

| Flag | Default | Description |
| --- | --- | --- |
| `-d, --dir <DIR>` | `.` | Go project directory inspected with `go list -deps` |
| `-o, --out <DIR>` | `.` | Output directory for generated bundle Go file and staged library |
| `-p, --pkg <NAME>` | inferred | Go package name for the generated bundle file |
| `-l, --name <STEM>` | `scarf_bundle` | Output library stem name |
| `-t, --target <TRIPLE>` | host | Rust target triple passed to `cargo build --target` |
| `--goos <OS>` / `--goarch <ARCH>` | inferred | Target `GOOS` and `GOARCH` for build tags and filenames |
| `--mode <embed\|system\|static>` | auto | Packaging mode (`static` on iOS, `system` on Android, `embed` on desktop) |
| `--embed-dir <REL_DIR>` | `scarf_bundle_libs` | Relative directory under `--out` for staged bundle libraries |
| `--no-gzip` | `false` | Stage an uncompressed shared library instead of gzip-9 |
| `--build-std` | `false` | Build Rust `std` with `-Z build-std=std,panic_unwind` for smaller binaries |
| `--include-tests` | `false` | Include `scarf` packages imported only by `*_test.go` |
| `--extra-crate <DIR>` | none | Link additional local Rust crate directories into the same bundle (repeatable) |
| `-F, --crate-features <SPEC>` | none | Per-crate Cargo features: `<crate>=[no-default,][feat1,feat2]` (repeatable) |
| `--work-dir <DIR>` | temp | Reusable Cargo workspace directory to speed up repeated bundle builds |
| `--runtime-import <PATH>` | `ekesti.dev/scarf` | Go import path for the `scarf` runtime package |
| `--no-gofmt` | `false` | Skip running `gofmt` on generated Go files |
