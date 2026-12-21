# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.0](https://github.com/ekesti/scarf/compare/scarf-macros-v0.2.0...scarf-macros-v0.3.0) - 2026-12-21

### Added

- bridge Rust iterators and scarf::Stream to Go iter.Seq/iter.Seq2

### Other

- split monolithic Rust codegen, macro, schema, and Go loader modules

## [0.2.0](https://github.com/ekesti/scarf/compare/scarf-macros-v0.1.0...scarf-macros-v0.2.0) - 2026-12-20

### Fixed

- *(macros,bundle)* add static symbol tables, native-static-libs, iOS sim split, and cargo artifact parsing
