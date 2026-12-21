mod bundle;
mod generate;
mod new;

use clap::{Parser, Subcommand};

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
    /// Scaffold a new scarf Go + Rust project (interactive or via flags).
    #[command(alias = "init")]
    New(new::NewArgs),
    /// Generate Go bindings and ABI tests from a #[scarf::bridge] Rust file.
    #[command(alias = "generate")]
    Gen(generate::GenArgs),
    /// Bundle multiple scarf-powered Go dependencies into one deduplicated
    /// cdylib.
    Bundle(bundle::BundleArgs),
}

pub fn run() -> Result<(), String> {
    let cli = Cli::parse();
    match cli.command {
        Command::New(args) => new::run(args),
        Command::Gen(args) => generate::run(args),
        Command::Bundle(args) => bundle::run(args),
    }
}
