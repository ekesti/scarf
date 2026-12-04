mod go;

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::{self, Command};

fn main() {
    if let Err(err) = run() {
        eprintln!("rb-gen error: {err}");
        process::exit(1);
    }
}

struct Args {
    input: PathBuf,
    out_dir: PathBuf,
    pkg: String,
    lib_name: String,
    runtime_import: String,
    gofmt: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut input = None;
    let mut out_dir = None;
    let mut pkg = None;
    let mut lib_name = None;
    let mut runtime_import = "github.com/ekesti/rustbridge/go/runtime".to_string();
    let mut gofmt = true;

    let mut it = env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--input" | "-i" => input = it.next().map(PathBuf::from),
            "--out" | "-o" => out_dir = it.next().map(PathBuf::from),
            "--pkg" | "-p" => pkg = it.next(),
            "--lib" | "-l" => lib_name = it.next(),
            "--runtime-import" => {
                runtime_import = it
                    .next()
                    .ok_or_else(|| "--runtime-import requires a value".to_string())?;
            }
            "--no-gofmt" => gofmt = false,
            "--help" | "-h" => {
                eprintln!(
                    "Usage: rb-gen --input <lib.rs> --out <dir> --pkg <go_pkg> [--lib <name>] [--runtime-import <import>] [--no-gofmt]"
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
    Ok(Args {
        input,
        out_dir,
        pkg,
        lib_name,
        runtime_import,
        gofmt,
    })
}

fn run() -> Result<(), String> {
    let args = parse_args()?;
    let src = fs::read_to_string(&args.input)
        .map_err(|e| format!("read {}: {e}", args.input.display()))?;
    let schema = rb_schema::parse::parse_source_file(&src)
        .map_err(|e| format!("parse schema {}: {e}", args.input.display()))?;

    fs::create_dir_all(&args.out_dir)
        .map_err(|e| format!("create {}: {e}", args.out_dir.display()))?;

    let bindings_code =
        go::generate_bindings(&schema, &args.pkg, &args.lib_name, &args.runtime_import);
    let abi_test_code =
        go::generate_abi_test(&schema, &args.pkg, &args.lib_name, &args.runtime_import);

    let gen_path = args.out_dir.join(format!("{}_gen.go", args.pkg));
    let test_path = args.out_dir.join(format!("{}_abi_test.go", args.pkg));

    fs::write(&gen_path, bindings_code)
        .map_err(|e| format!("write {}: {e}", gen_path.display()))?;
    fs::write(&test_path, abi_test_code)
        .map_err(|e| format!("write {}: {e}", test_path.display()))?;

    if args.gofmt {
        let status = Command::new("gofmt")
            .arg("-w")
            .arg(&gen_path)
            .arg(&test_path)
            .status();
        match status {
            Ok(s) if s.success() => {}
            Ok(s) => return Err(format!("gofmt exited with status {s}")),
            Err(e) => return Err(format!("failed to invoke gofmt: {e}")),
        }
    }

    Ok(())
}
