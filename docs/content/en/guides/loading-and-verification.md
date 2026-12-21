+++
title = "Loading"
description = "Init vs Open, library search order, SHA-256 verification, embedded cache extraction with Linux memfd fallback, and ABI checks."
+++

# Library Loading and Verification

Every generated `scarf` package exposes three ways to load the native library: lazy package-level calls, `Init`, and `Open`.

## Eager `Init` vs lazy calls vs isolated `Open`

```go
package main

import (
	"errors"
	"log"

	"ekesti.dev/scarf"
	"example.com/myapp/calc"
)

func main() {
	// 1. Load and verify the default library explicitly at startup.
	//    If omitted, the first call to calc.DotSum(...) loads it lazily
	//    and panics if the binary is missing or fails ABI checks.
	if err := calc.Init(
		scarf.WithPath("./target/release/libcalc.so"),
		scarf.WithSHA256("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
	); err != nil {
		log.Fatalf("load calc: %v", err)
	}

	// 2. Or open an independent *calc.Library handle (useful in tests or
	//    when loading two library paths side by side).
	lib, err := calc.Open(scarf.WithSearchDirs("./libs", "/usr/local/lib"))
	if err != nil {
		log.Fatal(err)
	}
	defer lib.Close()

	// Catching Rust panics on Result / async calls:
	if _, err := lib.Divide(10, 0); err != nil {
		var panicErr *scarf.PanicError
		if errors.As(err, &panicErr) {
			log.Printf("rust panicked: %s", panicErr.Error())
		}
	}
}
```

## Embedded binaries and cache directories

When you generate embed files with `scarf gen --embed-dir libs --embed-gzip`, each build-tagged file registers its bytes through `SetDefaultOptions` in `init()`:

```go
//go:build linux && amd64 && !scarf_noembed

package calc

import (
	_ "embed"

	"ekesti.dev/scarf"
)

//go:embed libs/linux_amd64/libcalc.so.gz
var embeddedLib []byte

func init() {
	SetDefaultOptions(scarf.WithEmbedded(embeddedLib))
}
```

How embedded bytes are extracted:

- By default, `scarf` extracts the embedded binary to a SHA-256-keyed cache directory (`<UserCacheDir>/scarf/<hash>/`, falling back to `<TempDir>/scarf/<hash>/`) and verifies its digest before reusing a cached file. Because the path is content-addressed, multiple packages sharing one bundled binary extract once and reuse the same `dlopen` handle.
- On Linux, if the cache directory is not writable (for example, in a read-only container), `scarf` falls back to an in-memory `memfd_create` descriptor loaded via `/proc/self/fd`.
- To pick a specific cache directory explicitly:

```go
if err := calc.Init(scarf.WithCacheDir("/var/cache/myapp/scarf")); err != nil {
	log.Fatal(err)
}
```

## Resolution order

`Open` and `Init` check sources in this order and stop at the first match:

1. **Explicit path:** `scarf.WithPath("./libcalc.so")`
2. **Environment variable:** `DefaultEnvVar` (such as `SCARF_CALC_LIB`) or `scarf.WithEnvVar("MY_CALC_LIB")`
3. **Static lookup or current process image:** `scarf.WithStaticLookup(fnAddr)` (iOS static `.a`) or `scarf.WithSelf()` (used when neither path nor env var is set)
4. **Custom search directories:** `scarf.WithSearchDirs("./libs", "/opt/myapp/lib")`
5. **Executable directory:** directory of the running binary (plus `../Frameworks` on macOS and `Frameworks` on iOS)
6. **Embedded bytes:** `scarf.WithEmbedded(data)` (SHA-256 cache extraction, with Linux `memfd_create` fallback on unwritable filesystems)
7. **OS dynamic linker:** `dlopen("libcalc.so")` / `LoadLibrary` when no embedded payload or `WithSHA256` digest is set (used on Android `jniLibs` and system installs, or forced via `scarf.WithSystemLib`)

## ABI verification

At load time, `Open` / `Init` verifies:

1. File SHA-256 digest (when `scarf.WithSHA256` is configured)
2. Wire protocol version (`calc.ExpectedProtocolVersion`)
3. 64-bit ABI schema hash (`calc.ExpectedSchemaHash`), so mismatched `cdylib` builds fail with an error instead of corrupting memory
4. Presence of every required exported symbol in the library

In addition, `scarf gen` emits `<pkg>_abi_test.go` (`TestGeneratedABIContract`), which runs `scarf.VerifyPodLayout` to check the exact `sizeof`, `alignof`, and field offsets of every `#[scarf(pod)]` struct against the compiled library.

Each loaded library path is opened at most once per process and kept resident so Rust background threads and TLS destructors never race with `dlclose` or `FreeLibrary`.
