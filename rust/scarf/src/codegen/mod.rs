mod go;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

pub const DEFAULT_RUNTIME_IMPORT: &str = "github.com/ekesti/scarf/runtime";

/// Configuration for generating Go bindings from a `#[scarf::bridge]` Rust
/// file.
#[derive(Clone, Debug)]
pub struct GenerateOptions {
    pub input: PathBuf,
    pub out_dir: PathBuf,
    pub pkg: String,
    pub lib_name: String,
    /// Optional bridge module name when `input` contains multiple
    /// `#[scarf::bridge]` modules.
    pub module: Option<String>,
    pub runtime_import: String,
    pub gofmt: bool,
}

impl GenerateOptions {
    pub fn new(
        input: impl Into<PathBuf>,
        out_dir: impl Into<PathBuf>,
        pkg: impl Into<String>,
    ) -> Self {
        let pkg = pkg.into();
        let lib_name = pkg.clone();
        Self {
            input: input.into(),
            out_dir: out_dir.into(),
            pkg,
            lib_name,
            module: None,
            runtime_import: DEFAULT_RUNTIME_IMPORT.to_string(),
            gofmt: true,
        }
    }
}

/// Parses a Rust source file containing `#[scarf::bridge]` and writes
/// `<pkg>_gen.go` and `<pkg>_abi_test.go` into `opts.out_dir`.
pub fn generate(opts: &GenerateOptions) -> Result<(), String> {
    let src = fs::read_to_string(&opts.input)
        .map_err(|e| format!("read {}: {e}", opts.input.display()))?;
    let schema = scarf_schema::parse::parse_source_file_module(&src, opts.module.as_deref())
        .map_err(|e| format!("parse schema {}: {e}", opts.input.display()))?;

    fs::create_dir_all(&opts.out_dir)
        .map_err(|e| format!("create {}: {e}", opts.out_dir.display()))?;

    let bindings_code =
        go::generate_bindings(&schema, &opts.pkg, &opts.lib_name, &opts.runtime_import);
    let abi_test_code =
        go::generate_abi_test(&schema, &opts.pkg, &opts.lib_name, &opts.runtime_import);

    let gen_path = opts.out_dir.join(format!("{}_gen.go", opts.pkg));
    let test_path = opts.out_dir.join(format!("{}_abi_test.go", opts.pkg));

    fs::write(&gen_path, bindings_code)
        .map_err(|e| format!("write {}: {e}", gen_path.display()))?;
    fs::write(&test_path, abi_test_code)
        .map_err(|e| format!("write {}: {e}", test_path.display()))?;

    if opts.gofmt {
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
