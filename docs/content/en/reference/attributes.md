+++
title = "Attributes"
description = "Reference for #[scarf::bridge] and #[scarf(...)] attributes with side-by-side Rust and generated Go examples."
+++

# Bridge Attributes

Every FFI declaration lives inside a `#[scarf::bridge]` Rust module. Below is each attribute alongside the Go code `scarf gen` produces.

| Attribute | Target | Generated Go shape |
| --- | --- | --- |
| `#[scarf::bridge]` | `pub mod <name>` | Package constants, `Library`, `Init`, `Open`, `SetDefaultOptions` |
| `#[scarf(export)]` | `pub fn`, `pub async fn`, `pub enum`, `impl` methods | Exported Go function, `(ctx context.Context, ...)`, `iter.Seq` / `iter.Seq2`, enum constants / sealed interface |
| `#[scarf(pod)]` | `pub struct` (`Clone, Copy`) | Flat `structs.HostLayout` struct; zero-copy `[]Pod` slices |
| `#[scarf(record)]` | `pub struct` | Wire-encoded Go struct with owned fields (`string`, `[]T`, `*T`) |
| `#[scarf(object)]` | `pub struct` | Opaque `*Object` handle backed by `Arc<T>` with `Close()` |
| `#[scarf(callback)]` | `pub trait: Send + Sync` | Go `interface` passed as `&dyn Trait` or `Box<dyn Trait>` |

## `#[scarf(pod)]` and `#[scarf(record)]`

::code-group

```rust [Rust]
#[scarf(pod)]
#[derive(Clone, Copy)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

#[scarf(record)]
pub struct User {
    pub name: String,
    pub tags: Vec<String>,
    pub bio: Option<String>,
}
```

```go [Generated Go]
type Vec2 struct {
	_ structs.HostLayout
	X float32
	Y float32
}

type User struct {
	Name string
	Tags []string
	Bio  *string // nil when None
}
```

::

## `#[scarf(object)]` and `#[scarf(export)]` methods

::code-group

```rust [Rust]
#[scarf(object)]
pub struct Store {
    inner: std::sync::Mutex<Vec<String>>,
}

impl Store {
    #[scarf(export)]
    pub fn new() -> Self {
        Self { inner: Default::default() }
    }

    #[scarf(export)]
    pub fn push(&self, item: &str) -> usize {
        let mut g = self.inner.lock().unwrap();
        g.push(item.to_owned());
        g.len()
    }
}
```

```go [Go usage]
store := pkg.NewStore()
defer store.Close()

count := store.Push("alpha")
```

::

## `#[scarf(export)]` unit and payload enums

::code-group

```rust [Rust]
#[scarf(export)]
pub enum Mode { Fast, Exact }

#[scarf(export)]
pub enum ParseError {
    Empty,
    BadByte { offset: usize, byte: u8 },
}
```

```go [Go usage]
mode := pkg.ModeFast

if _, err := pkg.Parse(input, mode); err != nil {
	var bad pkg.ParseErrorBadByte
	if errors.As(err, &bad) {
		fmt.Printf("bad byte 0x%x at %d\n", bad.Byte, bad.Offset)
	}
}
```

::

## `#[scarf(callback)]` traits

::code-group

```rust [Rust]
#[scarf(callback)]
pub trait Logger: Send + Sync {
    fn log(&self, level: u8, msg: &str);
}

#[scarf(export)]
pub fn run(logger: &dyn Logger) {
    logger.log(1, "started");
}
```

```go [Go usage]
type stdLogger struct{}
func (stdLogger) Log(level uint8, msg string) {
	fmt.Printf("[%d] %s\n", level, msg)
}

pkg.Run(stdLogger{})
```

::
