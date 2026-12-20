+++
title = "CLI and build.rs"
description = "Reference for scarf gen, build.rs codegen, and scarf bundle CLI flags."
+++

# CLI and `build.rs` Reference

Install the `scarf` CLI from crates.io:

```sh
cargo install scarf --features cli
```

## What `scarf gen` produces

Running `scarf gen --input src/lib.rs --out ./calc --pkg calc --lib calc` writes:

1. **`<pkg>_gen.go`**: Go wrappers, constants, `Init`/`Open`/`SetDefaultOptions`, and the `//scarf:crate` directive.
2. **`<pkg>_abi_test.go`**: an auto-generated `go test` verifying that the compiled `cdylib` loads cleanly and matches `ExpectedProtocolVersion`, `ExpectedSchemaHash`, and every `#[scarf(pod)]` struct layout.
3. **`<pkg>_embed_<os>_<arch>.go`** (only when `--embed-dir` is set): six build-tagged files (`//go:build <os> && <arch> && !scarf_noembed`) embedding `<embed_dir>/<os>_<arch>/<lib>` (or `<lib>.gz` with `--embed-gzip`) and registering it via `SetDefaultOptions(scarf.WithEmbedded(...))`.

## Generating from `build.rs`

Instead of installing the CLI, invoke the generator directly from `build.rs` with `features = ["codegen"]`:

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
| `--embed-gzip` | `false` | Embed gzip-compressed `<lib>.gz` files (decompressed on demand by `scarf`) |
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
| `--goos <OS>` / `--goarch <ARCH>` | inferred | Target `GOOS`/`GOARCH` for build tags and filenames |
| `--mode <embed\|system\|static>` | auto | Packaging mode (`static` on iOS, `system` on Android, `embed` on desktop) |
| `--embed-dir <REL_DIR>` | `scarf_bundle_libs` | Relative directory under `--out` for staged bundle libraries |
| `--no-gzip` | `false` | Stage uncompressed shared library instead of gzip-9 |
| `--build-std` | `false` | Build Rust `std` with `-Z build-std=std,panic_unwind` size optimization |
| `--include-tests` | `false` | Include `scarf` packages imported only by `*_test.go` |
| `--extra-crate <DIR>` | none | Link additional local Rust crate directories into the same bundle (repeatable) |
| `-F, --crate-features <SPEC>` | none | Per-crate Cargo features: `<crate>=[no-default,][feat1,feat2]` (repeatable) |
| `--work-dir <DIR>` | temp | Reusable Cargo workspace directory to speed up repeated bundle builds |
| `--runtime-import <PATH>` | `ekesti.dev/scarf` | Go import path for the `scarf` runtime package |
| `--no-gofmt` | `false` | Skip running `gofmt` on generated Go files |
