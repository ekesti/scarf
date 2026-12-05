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
    gofumpt -w *.go examples
    tombi format --offline Cargo.toml rust/*/Cargo.toml rust/examples/*/Cargo.toml release-plz.toml rust-toolchain.toml rustfmt.toml clippy.toml
    treefmt --no-cache devenv.nix

# Run Rust and Go linters and cross-compilation checks
lint:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets --all-features -- -D warnings
    cargo check -p scarf --no-default-features
    CGO_ENABLED=0 go vet ./...
    CGO_ENABLED=0 go vet -tags scarf_static ./...
    CGO_ENABLED=0 golangci-lint run ./...
    CGO_ENABLED=0 golangci-lint run --build-tags scarf_static ./...
    CGO_ENABLED=0 GOOS=linux GOARCH=arm64 go build -tags scarf_static ./...
    CGO_ENABLED=0 GOOS=darwin GOARCH=arm64 go build ./...
    CGO_ENABLED=0 GOOS=windows GOARCH=amd64 go build ./...

# Run Rust unit tests and build release demo cdylib
test-rust:
    cargo test --workspace
    cargo test --workspace --all-features
    cargo build --release -p demo

# Run Go unit, ABI contract, callback, async, and stress tests
test-go: test-rust
    SCARF_TEST_LIB="$(realpath target/release/libdemo.so)" CGO_ENABLED=0 go test -count=1 ./...

# Build zero-glibc Linux musl Static-PIE demo binary
build-static:
    RUSTFLAGS="-C target-feature=+crt-static -C relocation-model=pie -C strip=symbols -C link-arg=-Wl,--export-dynamic-symbol=__scarf_*" cargo build --release --target x86_64-unknown-linux-musl -p demo --bin demo-static

# Run zero-glibc Static-PIE tests (pure static Go ELF, no libc/libdl)
test-static: build-static
    SCARF_TEST_LIB="$(realpath target/x86_64-unknown-linux-musl/release/demo-static)" CGO_ENABLED=0 go test -tags scarf_static -count=1 ./...

# Run zero-glibc Static-PIE benchmarks
bench-static: build-static
    SCARF_TEST_LIB="$(realpath target/x86_64-unknown-linux-musl/release/demo-static)" CGO_ENABLED=0 go test -tags scarf_static -run='^$' -bench=. -benchmem ./examples/demo

# Run all tests
test: test-go test-static

# Run purego zero-alloc and callback benchmarks
bench: test-rust
    SCARF_TEST_LIB="$(realpath target/release/libdemo.so)" CGO_ENABLED=0 go test -run='^$' -bench=. -benchmem ./examples/demo

# Run full repository verification
check: lint test
