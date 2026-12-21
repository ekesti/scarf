+++
title = "Runtime Options"
description = "Go runtime options in ekesti.dev/scarf with configuration examples."
+++

# Runtime Options (`ekesti.dev/scarf`)

Pass any combination of `scarf.Option` values to `<pkg>.Init(...)`, `<pkg>.Open(...)`, or `<pkg>.SetDefaultOptions(...)`.

| Option | Purpose |
| --- | --- |
| `scarf.WithPath(path)` | Load an explicit shared library file path |
| `scarf.WithName(stem)` | Override the platform library stem name |
| `scarf.WithEnvVar(name)` | Override the environment variable checked for a library path |
| `scarf.WithSearchDirs(dirs...)` | Append extra directories searched for the library |
| `scarf.WithSHA256(hexDigest)` | Require the resolved library file to match a SHA-256 hex digest before `dlopen` |
| `scarf.WithEmbedded(data)` | Provide raw or gzip-compressed library bytes (typically from `//go:embed`) |
| `scarf.WithCacheDir(dir)` | Override the extraction cache directory for embedded binaries |
| `scarf.WithSystemLib(stem)` | Load by stem name via the OS dynamic linker (clears embedded and static defaults) |
| `scarf.WithSelf()` | Resolve symbols from the current executable image (`dlopen(NULL)`) |
| `scarf.WithStaticLookup(fnAddr)` | Resolve symbols via a statically linked lookup table (dead-strip-safe on iOS) |

## Common patterns

### Pin a file path and verify its SHA-256

```go
err := calc.Init(
	scarf.WithPath("/opt/myapp/lib/libcalc.so"),
	scarf.WithSHA256("9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"),
)
```

### Search custom directories with an environment variable override

```go
// Checks $MYAPP_CALC_LIB first, then ./libs and /usr/local/lib.
lib, err := calc.Open(
	scarf.WithEnvVar("MYAPP_CALC_LIB"),
	scarf.WithSearchDirs("./libs", "/usr/local/lib"),
)
```

### Override an embedded package with a system library (or Android `jniLibs`)

```go
// Clears any embedded default and calls dlopen("libcalc.so") / LoadLibrary("calc.dll").
err := calc.Init(scarf.WithSystemLib("calc"))
```

### Set the extraction cache directory for embedded binaries

```go
// Extracted libraries are stored under a SHA-256 subdirectory here.
// On Linux, if the cache directory is read-only, scarf falls back to memfd_create.
err := calc.Init(scarf.WithCacheDir(filepath.Join(os.TempDir(), "myapp-native")))
```

### Resolve symbols from a statically linked binary (iOS)

`scarf bundle --target aarch64-apple-ios` generates this call automatically so `ld64 -dead_strip` cannot remove exported Rust symbols:

```go
calc.SetDefaultOptions(scarf.WithStaticLookup(lookupFnAddr))
```

For the full 7-step lookup order, see [Loading](/guides/loading-and-verification).
