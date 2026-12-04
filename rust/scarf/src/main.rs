#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::{env, process};

use scarf::codegen::bundle::{BundleOptions, bundle};
use scarf::codegen::{DEFAULT_RUNTIME_IMPORT, GenerateOptions, generate};

fn main() {
    let mut args = env::args().skip(1).peekable();
    let res = match args.peek().map(String::as_str) {
        Some("bundle") => {
            args.next();
            run_bundle(args)
        }
        Some("generate") => {
            args.next();
            parse_generate_args(args).and_then(|opts| generate(&opts))
        }
        _ => parse_generate_args(args).and_then(|opts| generate(&opts)),
    };

    if let Err(err) = res {
        eprintln!("scarf error: {err}");
        process::exit(1);
    }
}

fn parse_generate_args(mut it: impl Iterator<Item = String>) -> Result<GenerateOptions, String> {
    let mut input = None;
    let mut out_dir = None;
    let mut pkg = None;
    let mut lib_name = None;
    let mut module = None;
    let mut embed_dir = None;
    let mut embed_gzip = false;
    let mut runtime_import = DEFAULT_RUNTIME_IMPORT.to_string();
    let mut gofmt = true;

    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--input" | "-i" => input = it.next().map(PathBuf::from),
            "--out" | "-o" => out_dir = it.next().map(PathBuf::from),
            "--pkg" | "-p" => pkg = it.next(),
            "--lib" | "-l" => lib_name = it.next(),
            "--module" | "-m" => module = it.next(),
            "--embed-dir" => {
                embed_dir = Some(
                    it.next()
                        .ok_or_else(|| "--embed-dir requires a value".to_string())?,
                );
            }
            "--embed-gzip" => embed_gzip = true,
            "--runtime-import" => {
                runtime_import = it
                    .next()
                    .ok_or_else(|| "--runtime-import requires a value".to_string())?;
            }
            "--no-gofmt" => gofmt = false,
            "--help" | "-h" => {
                eprintln!(
                    "Usage:\n  scarf --input <lib.rs> --out <dir> --pkg <go_pkg> [--lib <name>] [--module <mod>] [--embed-dir <rel_dir>] [--embed-gzip] [--runtime-import <import>] [--no-gofmt]\n  scarf bundle [--dir <go_dir>] [--out <pkg_dir>] [--pkg <name>] [--name <lib>] [--target <triple>] [--goos <os>] [--goarch <arch>] [--embed-dir <rel_dir>] [--no-gzip] [--build-std] [--include-tests] [--work-dir <dir>] [--no-gofmt]"
                );
                process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    let input = input.ok_or("--input is required")?;
    let out_dir = out_dir.ok_or("--out is required")?;
    let pkg = pkg.ok_or("--pkg is required")?;
    let lib_name = lib_name.unwrap_or_else(|| pkg.clone());

    Ok(GenerateOptions {
        input,
        out_dir,
        pkg,
        lib_name,
        module,
        embed_dir,
        embed_gzip,
        runtime_import,
        gofmt,
    })
}

fn run_bundle(mut it: impl Iterator<Item = String>) -> Result<(), String> {
    let mut opts = BundleOptions::default();

    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--dir" | "-d" => {
                opts.dir = PathBuf::from(
                    it.next()
                        .ok_or_else(|| "--dir requires a value".to_string())?,
                );
            }
            "--out" | "-o" => {
                opts.out_dir = PathBuf::from(
                    it.next()
                        .ok_or_else(|| "--out requires a value".to_string())?,
                );
            }
            "--pkg" | "-p" => {
                opts.pkg = Some(
                    it.next()
                        .ok_or_else(|| "--pkg requires a value".to_string())?,
                );
            }
            "--name" | "-l" => {
                opts.lib_name = it
                    .next()
                    .ok_or_else(|| "--name requires a value".to_string())?;
            }
            "--target" | "-t" => {
                opts.target = Some(
                    it.next()
                        .ok_or_else(|| "--target requires a value".to_string())?,
                );
            }
            "--goos" => {
                opts.goos = Some(
                    it.next()
                        .ok_or_else(|| "--goos requires a value".to_string())?,
                );
            }
            "--goarch" => {
                opts.goarch = Some(
                    it.next()
                        .ok_or_else(|| "--goarch requires a value".to_string())?,
                );
            }
            "--embed-dir" => {
                opts.embed_dir = it
                    .next()
                    .ok_or_else(|| "--embed-dir requires a value".to_string())?;
            }
            "--no-gzip" => opts.embed_gzip = false,
            "--build-std" => opts.build_std = true,
            "--include-tests" => opts.include_tests = true,
            "--work-dir" => {
                opts.work_dir = Some(PathBuf::from(
                    it.next()
                        .ok_or_else(|| "--work-dir requires a value".to_string())?,
                ));
            }
            "--runtime-import" => {
                opts.runtime_import = it
                    .next()
                    .ok_or_else(|| "--runtime-import requires a value".to_string())?;
            }
            "--no-gofmt" => opts.gofmt = false,
            "--help" | "-h" => {
                eprintln!(
                    "Usage: scarf bundle [--dir <go_dir>] [--out <pkg_dir>] [--pkg <name>] [--name <lib>] [--target <triple>] [--goos <os>] [--goarch <arch>] [--embed-dir <rel_dir>] [--no-gzip] [--build-std] [--include-tests] [--work-dir <dir>] [--no-gofmt]"
                );
                process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    let res = bundle(&opts)?;
    eprintln!(
        "scarf bundle: linked {} crate(s) ({}) -> {} ({:.2} MB raw, {:.2} MB staged)",
        res.packages.len(),
        res.packages
            .iter()
            .map(|p| p.crate_name.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        res.go_file.display(),
        res.raw_bytes as f64 / 1_048_576.0,
        res.staged_bytes as f64 / 1_048_576.0,
    );
    Ok(())
}
