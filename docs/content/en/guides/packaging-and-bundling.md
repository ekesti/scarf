+++
title = "Packaging"
description = "Ship zero-setup go get packages, deduplicate multiple Scarf dependencies with scarf bundle, and package for Android and iOS."
+++

# Packaging, Bundling, and Mobile

`scarf` supports both standalone zero-setup `go get` libraries and single-binary LTO bundling across desktop, Android, and iOS.

## Publishing a standalone Go package

To let Go users `go get` your package without installing Rust while keeping `main` free of compiled binaries (the release pattern used across [`zerocgo`](https://github.com/zerocgo)):

1. In release CI, compile the `cdylib` for all 6 desktop targets (`linux`, `darwin`, `windows` x `amd64`, `arm64`), gzip-compress them, and stage them under `libs/<os>_<arch>/<platform_lib>.gz`:

```text
libs/
  linux_amd64/libcalc.so.gz
  linux_arm64/libcalc.so.gz
  darwin_amd64/libcalc.dylib.gz
  darwin_arm64/libcalc.dylib.gz
  windows_amd64/calc.dll.gz
  windows_arm64/calc.dll.gz
```

2. Generate the 6 build-tagged embed files:

```sh
scarf gen --input src/lib.rs --out . --pkg calc --lib calc --embed-dir libs --embed-gzip
```

3. Commit `libs/` and `calc_embed_*.go` onto a detached release commit and push tag `vX.Y.Z`. Go users on all 6 desktop platforms can immediately `go get` and build with `CGO_ENABLED=0`.

## Deduplicating multiple dependencies (`scarf bundle`)

When a Go application imports multiple `scarf`-powered packages (for example `zerocgo/resvg`, `zerocgo/image`, and `zerocgo/regex`), each package's individual embedded binary carries its own copy of Rust `std` and shared crates.

`scarf bundle` removes that duplication automatically:

1. Runs `go list -deps` on your Go project to discover every imported `scarf` package.
2. Reads each package's `//scarf:crate` directive to locate its Rust crate source (no crates.io publishing required).
3. Links all discovered Rust crates into **one single LTO-deduplicated library** and generates `scarf_bundle_<os>_<arch>.go` (`//go:build scarf_noembed`) registering the shared library for every package.

```sh
# Desktop: builds one gzip-compressed cdylib and embeds it under -tags scarf_noembed
scarf bundle --dir . --out .
CGO_ENABLED=0 go build -tags scarf_noembed .

# Customize Cargo features per crate (ABI stays identical)
scarf bundle --dir . --out . \
  -F zerocgo-resvg=no-default,svgz \
  -F zerocgo-image=no-default,png,webp,resize
CGO_ENABLED=0 go build -tags scarf_noembed .
```

## Mobile targets (Android and iOS)

`scarf bundle` automatically selects the right packaging mode from `--target` / `--goos` (or override with `--mode`):

| Mode | Default platform | Output and loading |
| --- | --- | --- |
| `embed` | Linux, macOS, Windows | Gzip-compressed `cdylib` embedded via `//go:embed` (`CGO_ENABLED=0`, `-tags scarf_noembed`) |
| `system` | Android | Unembedded `.so` staged for APK `jniLibs`, registered with `scarf.WithSystemLib` |
| `static` | iOS | Static library `.a` linked via `#cgo LDFLAGS`, with a generated static symbol lookup table (`scarf.WithStaticLookup`) so Apple `ld64 -dead_strip` cannot strip FFI exports |

```sh
# Android (produces libscarf_bundle.so for jniLibs + Go registration file)
scarf bundle --dir . --out . --target aarch64-linux-android

# iOS device and simulator (produces libscarf_bundle.a + static symbol lookup table)
scarf bundle --dir . --out . --target aarch64-apple-ios
scarf bundle --dir . --out . --target aarch64-apple-ios-sim
```

See [CLI Reference](/reference/cli#scarf-bundle-flags) for all `scarf bundle` flags, including `--build-std`, `--extra-crate`, and `--work-dir`.
