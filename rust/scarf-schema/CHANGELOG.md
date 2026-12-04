# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0](https://github.com/ekesti/scarf/compare/scarf-schema-v0.0.0...scarf-schema-v0.1.0) - 2026-12-04

### Added

- namespace bridge symbols per module and preserve AST spans in schema errors
- *(callback)* support Result<T, E> return types in callback traits
- bridge standard Rust async fn via Future/Waker and fix Go stack pointer escape

### Other

- rename to scarf, consolidate single-crate API, and add devenv tooling
