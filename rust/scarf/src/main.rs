#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process;

use clap::{Args, Parser, Subcommand, ValueEnum};
use scarf::codegen::bundle::{
    BundleMode, BundleOptions, CrateFeatureConfig, bundle, parse_crate_feature_spec,
};
use scarf::codegen::{DEFAULT_RUNTIME_IMPORT, GenerateOptions, generate};

#[derive(Clone, Copy, Debug, ValueEnum)]
enum CliBundleMode {
    /// Build a cdylib and embed it via //go:embed (desktop default).
    Embed,
    /// Build a staticlib (.a) linked via #cgo LDFLAGS and loaded with
    /// scarf.WithSelf() (iOS default).
    Static,
    /// Build an unembedded cdylib for platform packaging (e.g. Android jniLibs)
    /// loaded by name (Android default).
    System,
}

impl From<CliBundleMode> for BundleMode {
    fn from(m: CliBundleMode) -> Self {
        match m {
            CliBundleMode::Embed => Self::Embed,
            CliBundleMode::Static => Self::Static,
            CliBundleMode::System => Self::System,
        }
    }
}

#[derive(Parser)]
#[command(
    name = "scarf",
    version,
    about = "Strongly typed Rust-to-Go FFI bindings without cgo"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Generate Go bindings and ABI tests from a #[scarf::bridge] Rust file.
    #[command(alias = "generate")]
    Gen(GenArgs),
    /// Bundle multiple scarf-powered Go dependencies into one deduplicated
    /// cdylib.
    Bundle(BundleArgs),
}

#[derive(Args)]
struct GenArgs {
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

#[derive(Args)]
struct BundleArgs {
    /// Go project directory to inspect with `go list -deps`.
    #[arg(short, long, default_value = ".")]
    dir: PathBuf,
    /// Output Go package directory for the generated bundle file and staged
    /// library.
    #[arg(short, long, default_value = ".")]
    out: PathBuf,
    /// Go package name for the generated bundle file (inferred via `go list`
    /// when omitted).
    #[arg(short, long)]
    pkg: Option<String>,
    /// Output shared library stem name.
    #[arg(short = 'l', long, default_value = "scarf_bundle")]
    name: String,
    /// Rust target triple passed to `cargo build --target` (defaults to host).
    #[arg(short, long)]
    target: Option<String>,
    /// Target GOOS for build tag and library filename (inferred from --target
    /// or host).
    #[arg(long)]
    goos: Option<String>,
    /// Target GOARCH for build tag (inferred from --target or host).
    #[arg(long)]
    goarch: Option<String>,
    /// Packaging mode (defaults to static on iOS, system on Android, embed
    /// elsewhere).
    #[arg(long, value_enum)]
    mode: Option<CliBundleMode>,
    /// Relative directory under --out for the staged bundle library.
    #[arg(long, default_value = "scarf_bundle_libs")]
    embed_dir: String,
    /// Stage uncompressed shared library instead of gzip-9.
    #[arg(long)]
    no_gzip: bool,
    /// Build std with `-Z build-std=std,panic_unwind -Z
    /// build-std-features=optimize_for_size`.
    #[arg(long)]
    build_std: bool,
    /// Also discover scarf packages imported only by `*_test.go` files.
    #[arg(long)]
    include_tests: bool,
    /// Additional local Rust crate directories to link into the same bundle.
    #[arg(long = "extra-crate")]
    extra_crates: Vec<PathBuf>,
    /// Per-crate Cargo feature overrides
    /// (`<crate>=[no-default,][feat1,feat2,...]`).
    #[arg(short = 'F', long = "crate-features", value_name = "SPEC")]
    crate_features: Vec<String>,
    /// Reusable Cargo workspace directory for building the bundle cdylib.
    #[arg(long)]
    work_dir: Option<PathBuf>,
    /// Go import path for the scarf runtime package.
    #[arg(long, default_value = DEFAULT_RUNTIME_IMPORT)]
    runtime_import: String,
    /// Skip running gofmt on the generated Go file.
    #[arg(long)]
    no_gofmt: bool,
}

fn main() {
    let cli = Cli::parse();
    let res = match cli.command {
        Command::Gen(args) => run_gen(args),
        Command::Bundle(args) => run_bundle(args),
    };
    if let Err(err) = res {
        eprintln!("scarf error: {err}");
        process::exit(1);
    }
}

fn run_gen(args: GenArgs) -> Result<(), String> {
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

fn run_bundle(args: BundleArgs) -> Result<(), String> {
    let mut crate_features = BTreeMap::<String, CrateFeatureConfig>::new();
    for spec in &args.crate_features {
        let (name, cfg) = parse_crate_feature_spec(spec)?;
        crate_features
            .entry(name)
            .and_modify(|existing| {
                if !cfg.default_features {
                    existing.default_features = false;
                }
                for f in &cfg.features {
                    if !existing.features.contains(f) {
                        existing.features.push(f.clone());
                    }
                }
            })
            .or_insert(cfg);
    }

    let res = bundle(&BundleOptions {
        dir: args.dir,
        out_dir: args.out,
        pkg: args.pkg,
        lib_name: args.name,
        target: args.target,
        goos: args.goos,
        goarch: args.goarch,
        mode: args.mode.map(Into::into),
        embed_dir: args.embed_dir,
        embed_gzip: !args.no_gzip,
        build_std: args.build_std,
        include_tests: args.include_tests,
        extra_crates: args.extra_crates,
        crate_features,
        work_dir: args.work_dir,
        runtime_import: args.runtime_import,
        gofmt: !args.no_gofmt,
    })?;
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
    if res.mode == BundleMode::Static {
        eprintln!(
            "scarf bundle (static): staged archive at {} (native LDFLAGS: {})",
            res.staged_path.display(),
            res.native_ldflags.join(" "),
        );
    }
    Ok(())
}
