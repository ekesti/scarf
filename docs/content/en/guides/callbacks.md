+++
title = "Callbacks"
description = "Implement Rust Send + Sync traits with Go interfaces via borrowed &dyn or thread-safe Box<dyn> handles."
+++

# Go Callbacks

Annotate a `Send + Sync` Rust trait with `#[scarf(callback)]`. `scarf` generates a matching Go interface and routes Rust-to-Go calls through a single compiled `c0` trampoline.

## Borrowed (`&dyn Trait`) vs owned (`Box<dyn Trait>`)

- **`&dyn Trait`** is borrowed for the duration of the FFI call. It has the lowest overhead and is automatically released when the call returns.
- **`Box<dyn Trait>`** transfers ownership to Rust. You can move it onto Rust OS worker threads (`std::thread::spawn`), pass it into async tasks, or store it inside a `#[scarf(object)]`. When Rust drops the `Box`, the Go callback handle is released automatically.
- Large return payloads (for example, returning a multi-KB `[]byte` or `string` from Go to Rust) are drained automatically in a single callback invocation.

## Example

Define the traits and exported functions in Rust:

```rust
#[scarf(callback)]
pub trait ProgressListener: Send + Sync {
    fn on_step(&self, step: u32, label: &str) -> bool;
    fn transform_blob(&self, data: &[u8]) -> Vec<u8>;
}

#[scarf(callback)]
pub trait KeyResolver: Send + Sync {
    fn resolve(&self, key: &str) -> Result<String, MathError>;
    fn validate(&self, key: &str) -> Result<(), String>;
}

#[scarf(export)]
pub fn run_sync(steps: u32, listener: &dyn ProgressListener) -> u32 {
    let mut done = 0;
    for s in 1..=steps {
        if !listener.on_step(s, &format!("step-{s}")) {
            break;
        }
        done += 1;
    }
    done
}

#[scarf(export)]
pub fn run_on_worker(steps: u32, listener: Box<dyn ProgressListener>) -> u32 {
    std::thread::spawn(move || {
        (1..=steps)
            .take_while(|&s| listener.on_step(s, "worker"))
            .count() as u32
    })
    .join()
    .unwrap_or(0)
}
```

Implement the generated Go interfaces using ordinary Go types and errors:

```go
type myListener struct{}

func (myListener) OnStep(step uint32, label string) bool {
	fmt.Printf("%s (%d)\n", label, step)
	return true
}

func (myListener) TransformBlob(data []byte) []byte {
	out := make([]byte, len(data))
	for i, b := range data {
		out[i] = b ^ 0xff
	}
	return out
}

// Implement Result-returning callbacks with standard Go errors.
type mapResolver map[string]string

func (r mapResolver) Resolve(key string) (string, error) {
	v, ok := r[key]
	if !ok {
		return "", demo.MathErrorDivisionByZero{} // typed Rust error propagated back to Rust
	}
	return v, nil
}

func (r mapResolver) Validate(key string) error {
	if key == "" {
		return errors.New("empty key")
	}
	return nil
}
```
