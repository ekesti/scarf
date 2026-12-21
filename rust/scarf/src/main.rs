#![forbid(unsafe_code)]

mod cli;

use std::process;

fn main() {
    if let Err(err) = cli::run() {
        eprintln!("scarf error: {err}");
        process::exit(1);
    }
}
