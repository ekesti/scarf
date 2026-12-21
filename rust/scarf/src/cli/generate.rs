use std::path::PathBuf;

use clap::Args;
use scarf::codegen::{DEFAULT_RUNTIME_IMPORT, GenerateOptions, generate};

#[derive(Args)]
pub struct GenArgs {
    /// Path to the Rust source file containing #[scarf::bridge].
    #[arg(short, long)]
    input: PathBuf,
    /// Output directory for generated Go files.
    #[arg(short, long)]
    out: PathBuf,
    /// Go package name.
    #[arg(short, long)]
    pkg: String,
    /// Shared library stem name (defaults to --pkg).
    #[arg(short, long)]
    lib: Option<String>,
    /// Bridge module name when --input defines multiple #[scarf::bridge]
    /// modules.
    #[arg(short, long)]
    module: Option<String>,
    /// Relative directory under --out containing per-platform libraries
    /// (<os>_<arch>/<lib>).
    #[arg(long)]
    embed_dir: Option<String>,
    /// Embed gzip-compressed <lib>.gz files (decompressed on demand by scarf).
    #[arg(long)]
    embed_gzip: bool,
    /// Go import path for the scarf runtime package.
    #[arg(long, default_value = DEFAULT_RUNTIME_IMPORT)]
    runtime_import: String,
    /// Skip running gofmt on generated Go files.
    #[arg(long)]
    no_gofmt: bool,
}

pub fn run(args: GenArgs) -> Result<(), String> {
    let lib_name = args.lib.unwrap_or_else(|| args.pkg.clone());
    generate(&GenerateOptions {
        input: args.input,
        out_dir: args.out,
        pkg: args.pkg,
        lib_name,
        module: args.module,
        embed_dir: args.embed_dir,
        embed_gzip: args.embed_gzip,
        runtime_import: args.runtime_import,
        gofmt: !args.no_gofmt,
    })
}
