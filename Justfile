set shell := ["bash", "-euo", "pipefail", "-c"]

# Regenerate Go demo bindings from rust/examples/demo/src/lib.rs
gen:
    cargo run --release -p scarf --features cli -- gen --input rust/examples/demo/src/lib.rs --out examples/demo --pkg demo --lib demo

# Verify generated Go bindings are up to date
gen-check:
    cargo run --release -p scarf --features cli -- gen --input rust/examples/demo/src/lib.rs --out examples/demo --pkg demo --lib demo
    git diff --exit-code -- examples/demo/demo_gen.go examples/demo/demo_abi_test.go

# Format Rust, Go, TOML, and Nix sources
fmt:
    cargo fmt --all
    gofumpt -w *.go internal examples
    tombi format --offline Cargo.toml rust/*/Cargo.toml rust/examples/*/Cargo.toml release-plz.toml rust-toolchain.toml rustfmt.toml clippy.toml
    treefmt --no-cache devenv.nix

# Run Rust and Go linters and cross-compilation checks
lint:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets --all-features -- -D warnings
    cargo check -p scarf --no-default-features
    CGO_ENABLED=0 go vet ./...
    CGO_ENABLED=0 golangci-lint run ./...
    CGO_ENABLED=0 GOOS=darwin GOARCH=arm64 go build ./...
    CGO_ENABLED=0 GOOS=windows GOARCH=amd64 go build ./...
    CGO_ENABLED=0 GOOS=android GOARCH=arm64 go build ./...
    CGO_ENABLED=0 GOOS=android GOARCH=amd64 go build ./...
    CGO_ENABLED=0 GOOS=ios GOARCH=arm64 go build ./...
    CGO_ENABLED=0 GOOS=ios GOARCH=amd64 go build ./...

# Run Rust unit tests and build release demo cdylib
test-rust:
    cargo test --workspace
    cargo test --workspace --all-features
    cargo build --release -p demo

# Run Go unit, ABI contract, callback, async, and stress tests
test-go: test-rust
    SCARF_TEST_LIB="$(realpath target/release/libdemo.so)" CGO_ENABLED=0 go test -count=1 ./...

# Run all tests
test: test-go

# Run purego zero-alloc and callback benchmarks
bench: test-rust
    SCARF_TEST_LIB="$(realpath target/release/libdemo.so)" CGO_ENABLED=0 go test -run='^$' -bench=. -benchmem ./examples/demo

# Run full repository verification
check: lint test
