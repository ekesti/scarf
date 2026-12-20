+++
title = "Loading"
description = "Init vs Open, explicit paths, SHA-256 verification, embedded memfd loading, and load-time ABI checks."
+++

# Library Loading and Verification

Every generated `scarf` package exports three entrypoints for managing the native library: package-level lazy calls, `Init`, and `Open`.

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
	// 1. Eagerly load and verify the default library at startup.
	//    If omitted, the first call to calc.DotSum(...) opens it lazily
	//    (and panics if the binary cannot be found or fails ABI checks).
	if err := calc.Init(
		scarf.WithPath("./target/release/libcalc.so"),
		scarf.WithSHA256("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
	); err != nil {
		log.Fatalf("load calc: %v", err)
	}

	// 2. Or open an independent *calc.Library handle (great for tests or
	//    loading two library paths side by side).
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

## Embedded binaries and custom cache directories

When you generate embed files with `scarf gen --embed-dir libs --embed-gzip`, each build-tagged file registers the compressed bytes via `SetDefaultOptions` in `init()`:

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

- On desktop Linux (`amd64`/`arm64`), `scarf` loads embedded bytes directly from memory via `memfd_create` when the kernel/sandbox permits it (zero disk writes).
- On macOS, Windows, or restricted Linux sandboxes, `scarf` extracts to a SHA-256-keyed cache directory. Override that directory when running in a read-only container:

```go
if err := calc.Init(scarf.WithCacheDir("/var/cache/myapp/scarf")); err != nil {
	log.Fatal(err)
}
```

## Resolution order

`Open` / `Init` checks sources in priority order and stops at the first match:

1. **Explicit path:** `scarf.WithPath("./libcalc.so")`
2. **Environment variable:** `DefaultEnvVar` (e.g. `SCARF_CALC_LIB`) or `scarf.WithEnvVar("MY_CALC_LIB")`
3. **Static lookup or self image:** `scarf.WithStaticLookup(fnAddr)` (iOS static `.a`) or `scarf.WithSelf()`
4. **Custom search dirs:** `scarf.WithSearchDirs("./libs", "/opt/myapp/lib")`
5. **Executable dir:** directory of the running binary (plus `../Frameworks` on macOS)
6. **Embedded bytes:** `scarf.WithEmbedded(data)` (`memfd_create` on Linux, else SHA-256 cache extraction)
7. **OS dynamic linker:** `dlopen("libcalc.so")` / `LoadLibrary` via `scarf.WithSystemLib("calc")` (used on Android `jniLibs` and system installs)

## Load-time ABI checks

Before any exported function can run, `scarf` automatically verifies:

1. File SHA-256 digest (when `scarf.WithSHA256` is configured)
2. Wire protocol version (`calc.ExpectedProtocolVersion`)
3. 64-bit ABI schema hash (`calc.ExpectedSchemaHash`) so stale `cdylib` builds fail immediately with a clear error instead of corrupting memory
4. Exact `sizeof`, `alignof`, and field offsets of every `#[scarf(pod)]` struct

Each library path is loaded at most once per process and kept resident so Rust background threads and TLS destructors never race with `dlclose` or `FreeLibrary`.
