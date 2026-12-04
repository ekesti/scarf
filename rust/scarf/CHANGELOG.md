# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0](https://github.com/ekesti/scarf/compare/v0.0.0...v0.1.0) - 2026-12-04

### Added

- namespace bridge symbols per module and preserve AST spans in schema errors
- *(callback)* support Result<T, E> return types in callback traits
- *(async)* add optional tokio feature to enter a reactor during Future poll/drop
- bridge standard Rust async fn via Future/Waker and fix Go stack pointer escape
- implement rustbridge Phase 1 & Phase 2 (PureABI-v1, macros, rb-gen, single-slot callbacks, async, zero-copy)

### Fixed

- guard FFI drop paths with catch_unwind and handle concurrent cache rename
- *(runtime)* use atomic refcount for ObjectHandle and release async borrows early
- *(runtime)* refcount Library lifetime across handles, OwnedBytes, and futures

### Other

- add CI, autofix.ci, and release-plz workflows
- rename to scarf, consolidate single-crate API, and add devenv tooling
