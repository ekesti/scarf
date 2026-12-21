+++
title = "Callbacks"
description = "Implement Rust Send + Sync traits with Go interfaces via borrowed &dyn or owned Box<dyn> handles."
+++

# Go Callbacks

Mark a `Send + Sync` Rust trait with `#[scarf(callback)]` to generate a matching Go interface. Rust calls into Go through a single compiled `c0` trampoline.

## Borrowed (`&dyn Trait`) vs owned (`Box<dyn Trait>`)

- **`&dyn Trait`** is borrowed for the duration of a single synchronous FFI call. It has the lowest overhead and releases its Go callback slot when the call returns.
- **`Box<dyn Trait>`** transfers ownership to Rust. You can move it onto Rust worker threads (`std::thread::spawn`), pass it into `async fn` or streams, or store it in a `#[scarf(object)]`. Dropping the `Box` in Rust releases the Go callback handle automatically.
- Large return payloads (such as multi-KB `[]byte` or `string` returns from Go to Rust) are transferred back to Rust in one callback invocation.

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

// Return generated error types or standard Go errors for Result callbacks.
type mapResolver map[string]string

func (r mapResolver) Resolve(key string) (string, error) {
	v, ok := r[key]
	if !ok {
		return "", demo.MathErrorDivisionByZero{}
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
