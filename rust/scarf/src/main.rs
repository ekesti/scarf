#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::{env, process};

use scarf::codegen::{DEFAULT_RUNTIME_IMPORT, GenerateOptions, generate};

fn main() {
    if let Err(err) = parse_args().and_then(|opts| generate(&opts)) {
        eprintln!("scarf error: {err}");
        process::exit(1);
    }
}

fn parse_args() -> Result<GenerateOptions, String> {
    let mut input = None;
    let mut out_dir = None;
    let mut pkg = None;
    let mut lib_name = None;
    let mut module = None;
    let mut embed_dir = None;
    let mut embed_gzip = false;
    let mut runtime_import = DEFAULT_RUNTIME_IMPORT.to_string();
    let mut gofmt = true;

    let mut it = env::args().skip(1);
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
                    "Usage: scarf --input <lib.rs> --out <dir> --pkg <go_pkg> [--lib <name>] [--module <mod>] [--embed-dir <rel_dir>] [--embed-gzip] [--runtime-import <import>] [--no-gofmt]"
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
