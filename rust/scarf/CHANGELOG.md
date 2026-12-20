# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.0](https://github.com/ekesti/scarf/compare/v0.1.0...v0.2.0) - 2026-12-20

### Added

- *(bundle)* support per-crate Cargo feature overrides via --crate-features
- *(runtime,bundle)* add Android and iOS support with static and system loading
- unit-enum Go constants, verified gzip cache, Linux memfd fallback, and bundle --extra-crate
- add scarf bundle command and crate metadata directive
- support gzip embedded libraries and scarf_noembed bundling
- *(codegen)* add --embed-dir to emit per-platform go:embed registration files
- add package-level Go API, integrate c0 runtime/callbacks, and align README style

### Fixed

- *(macros,bundle)* add static symbol tables, native-static-libs, iOS sim split, and cargo artifact parsing
- *(codegen)* omit unused wire reader on zero-arg callbacks and reject reserved Go names
- parenthesize dereferenced Option<T> wireEncode calls in Go codegen

### Other

- add Prophecy documentation site
- [**breaking**] migrate Go module path to ekesti.dev/scarf and ekesti.dev/c0
- improve README readability and link to zerocgo
- refresh benchmark results in README
- move Go runtime package to root package scarf
- switch scarf CLI to clap with gen and bundle subcommands
