use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use clap::{Args, ValueEnum};
use scarf::codegen::DEFAULT_RUNTIME_IMPORT;
use scarf::codegen::scaffold::{
    ProjectKind, ScaffoldOptions, default_crate_name, default_pkg_name, scaffold,
    validate_crate_name, validate_pkg_name,
};

#[derive(Clone, Copy, Debug, ValueEnum)]
enum CliProjectKind {
    /// Publishable Go package with //go:embed release support.
    Lib,
    /// Go binary application with an internal Rust crate.
    App,
}

impl From<CliProjectKind> for ProjectKind {
    fn from(k: CliProjectKind) -> Self {
        match k {
            CliProjectKind::Lib => Self::Lib,
            CliProjectKind::App => Self::App,
        }
    }
}

macro_rules! negatable_flags {
    (
        struct $name:ident {
            $(
                $field:ident / $neg:ident ($pos_long:literal, $neg_long:literal): $pos_doc:literal, $neg_doc:literal
            ),* $(,)?
        }
    ) => {
        #[derive(Args)]
        struct $name {
            $(
                #[doc = $pos_doc]
                #[arg(long = $pos_long, overrides_with = stringify!($neg))]
                $field: bool,
                #[doc = $neg_doc]
                #[arg(long = $neg_long, overrides_with = stringify!($field))]
                $neg: bool,
            )*
        }

        impl $name {
            $(
                fn $field(&self) -> Option<bool> {
                    match (self.$field, self.$neg) {
                        (true, false) => Some(true),
                        (false, true) => Some(false),
                        _ => None,
                    }
                }
            )*

            fn any_unset(&self) -> bool {
                $(self.$field().is_none() ||)* false
            }
        }
    };
}

negatable_flags! {
    struct FeatureFlags {
        with_async / no_async ("async", "no-async"):
            "Include Tokio async fn and scarf::Stream example.",
            "Skip Tokio async fn and scarf::Stream example.",
        justfile / no_justfile ("justfile", "no-justfile"):
            "Include a Justfile with gen, lint, build, and test recipes.",
            "Skip generating a Justfile.",
        ci / no_ci ("ci", "no-ci"):
            "Include GitHub Actions CI workflow.",
            "Skip generating GitHub Actions CI workflow.",
        release / no_release ("release", "no-release"):
            "Include 6-platform GitHub Actions release workflow.",
            "Skip generating 6-platform release workflow.",
    }
}

#[derive(Args)]
pub struct NewArgs {
    /// Target directory / project name (use "." for the current directory).
    name: Option<String>,
    /// Project template.
    #[arg(short, long, value_enum)]
    kind: Option<CliProjectKind>,
    /// Go module path (e.g. github.com/you/mylib).
    #[arg(short, long)]
    module: Option<String>,
    /// Go package name (defaults to sanitized project name).
    #[arg(short, long)]
    pkg: Option<String>,
    /// Rust Cargo crate name (defaults to kebab-case project name).
    #[arg(long)]
    crate_name: Option<String>,
    #[command(flatten)]
    features: FeatureFlags,
    /// Skip interactive prompts and accept defaults for omitted flags.
    #[arg(short = 'y', long)]
    yes: bool,
    /// Allow scaffolding into a non-empty directory.
    #[arg(short, long)]
    force: bool,
    /// Go import path for the scarf runtime package.
    #[arg(long, default_value = DEFAULT_RUNTIME_IMPORT)]
    runtime_import: String,
    /// Skip running gofmt on generated Go files.
    #[arg(long)]
    no_gofmt: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FeatureChoice {
    Justfile,
    Ci,
    Release,
    Async,
}

pub fn run(args: NewArgs) -> Result<(), String> {
    let needs_prompt = args.name.is_none()
        || args.kind.is_none()
        || args.module.is_none()
        || args.features.any_unset();
    let interactive = !args.yes
        && needs_prompt
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal();

    if interactive {
        cliclack::intro("scarf new").map_err(|e| e.to_string())?;
    }

    let raw_name = resolve_name(args.name, interactive)?;
    let out_dir = PathBuf::from(raw_name.trim());
    let slug = dir_slug(&out_dir)?;
    let kind = resolve_kind(args.kind, interactive)?;
    let module = resolve_module(args.module, &slug, interactive)?;
    let (with_justfile, with_ci, with_release, with_async) =
        resolve_features(&args.features, kind, interactive)?;

    let pkg = args.pkg.unwrap_or_else(|| default_pkg_name(&slug));
    validate_pkg_name(&pkg)?;
    let crate_name = args.crate_name.unwrap_or_else(|| default_crate_name(&slug));
    validate_crate_name(&crate_name)?;

    let mut opts = ScaffoldOptions::new(&out_dir, module.trim(), pkg, crate_name);
    opts.kind = kind;
    opts.with_async = with_async;
    opts.with_justfile = with_justfile;
    opts.with_ci = with_ci;
    opts.with_release = with_release;
    opts.runtime_import = args.runtime_import;
    opts.force = args.force;
    opts.gofmt = !args.no_gofmt;

    let res = scaffold(&opts)?;
    print_summary(&opts, &res.files, interactive);
    Ok(())
}

fn dir_slug(out_dir: &Path) -> Result<String, String> {
    let resolved = if out_dir == Path::new(".") {
        std::env::current_dir().map_err(|e| format!("read current directory: {e}"))?
    } else {
        out_dir.to_path_buf()
    };
    let name = resolved
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("cannot derive project name from {}", out_dir.display()))?;
    Ok(name.to_string())
}

fn resolve_name(arg: Option<String>, interactive: bool) -> Result<String, String> {
    match arg {
        Some(n) => Ok(n),
        None if interactive => cliclack::input("Project directory / name")
            .placeholder("my-lib")
            .default_input("my-lib")
            .validate(|v: &String| {
                if v.trim().is_empty() {
                    Err("Please enter a directory or project name")
                } else {
                    Ok(())
                }
            })
            .interact()
            .map_err(|e| e.to_string()),
        None => Err(
            "project name is required in non-interactive mode (usage: scarf new <name>)"
                .to_string(),
        ),
    }
}

fn resolve_kind(arg: Option<CliProjectKind>, interactive: bool) -> Result<ProjectKind, String> {
    match arg {
        Some(k) => Ok(k.into()),
        None if interactive => cliclack::select("Project template")
            .item(
                ProjectKind::Lib,
                "Library",
                "Publishable Go package with //go:embed release support",
            )
            .item(
                ProjectKind::App,
                "App",
                "Go binary application with an internal Rust crate",
            )
            .interact()
            .map_err(|e| e.to_string()),
        None => Ok(ProjectKind::Lib),
    }
}

fn resolve_module(arg: Option<String>, slug: &str, interactive: bool) -> Result<String, String> {
    let default_module = format!("github.com/you/{slug}");
    match arg {
        Some(m) => Ok(m),
        None if interactive => cliclack::input("Go module path")
            .placeholder(&default_module)
            .default_input(&default_module)
            .validate(|v: &String| {
                let t = v.trim();
                if t.is_empty() || t.chars().any(char::is_whitespace) {
                    Err("Go module path must be non-empty and contain no spaces")
                } else {
                    Ok(())
                }
            })
            .interact()
            .map_err(|e| e.to_string()),
        None => Ok(default_module),
    }
}

fn resolve_features(
    flags: &FeatureFlags,
    kind: ProjectKind,
    interactive: bool,
) -> Result<(bool, bool, bool, bool), String> {
    let default_release = kind == ProjectKind::Lib;
    if !interactive || !flags.any_unset() {
        return Ok((
            flags.justfile().unwrap_or(true),
            flags.ci().unwrap_or(true),
            flags.release().unwrap_or(default_release),
            flags.with_async().unwrap_or(false),
        ));
    }

    let mut prompt = cliclack::multiselect("Select features (Space to toggle, Enter to confirm)")
        .required(false);
    let mut initial = Vec::new();
    if flags.justfile().is_none() {
        prompt = prompt.item(
            FeatureChoice::Justfile,
            "Justfile",
            "gen, lint, build, and test recipes",
        );
        initial.push(FeatureChoice::Justfile);
    }
    if flags.ci().is_none() {
        prompt = prompt.item(
            FeatureChoice::Ci,
            "GitHub Actions CI",
            "Rust + Go tests on Linux, macOS, Windows",
        );
        initial.push(FeatureChoice::Ci);
    }
    if flags.release().is_none() {
        prompt = prompt.item(
            FeatureChoice::Release,
            "6-platform release workflow",
            "linux/darwin/windows x amd64/arm64 gzip //go:embed",
        );
        if default_release {
            initial.push(FeatureChoice::Release);
        }
    }
    if flags.with_async().is_none() {
        prompt = prompt.item(
            FeatureChoice::Async,
            "Tokio async & Stream example",
            "async fn + scarf::Stream -> context.Context / iter.Seq2",
        );
    }

    let chosen: Vec<FeatureChoice> = prompt
        .initial_values(initial)
        .interact()
        .map_err(|e| e.to_string())?;
    Ok((
        flags
            .justfile()
            .unwrap_or_else(|| chosen.contains(&FeatureChoice::Justfile)),
        flags
            .ci()
            .unwrap_or_else(|| chosen.contains(&FeatureChoice::Ci)),
        flags
            .release()
            .unwrap_or_else(|| chosen.contains(&FeatureChoice::Release)),
        flags
            .with_async()
            .unwrap_or_else(|| chosen.contains(&FeatureChoice::Async)),
    ))
}

fn print_summary(opts: &ScaffoldOptions, files: &[PathBuf], interactive: bool) {
    let cd_line = if opts.out_dir == Path::new(".") {
        String::new()
    } else {
        format!("cd {}\n", opts.out_dir.display())
    };
    let next_cmd = if opts.with_justfile {
        if opts.kind == ProjectKind::App {
            "go mod tidy\njust run\njust check".to_string()
        } else {
            "go mod tidy\njust check".to_string()
        }
    } else {
        format!(
            "go mod tidy\ncargo build --release --manifest-path rust/Cargo.toml\nSCARF_TEST_LIB=\"$(realpath rust/target/release/lib{}.so)\" CGO_ENABLED=0 go test -v ./...",
            opts.lib_name()
        )
    };
    let next_steps = format!("{cd_line}{next_cmd}");

    if interactive {
        let file_list = files
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let _ = cliclack::note("Created files", file_list);
        let _ = cliclack::note("Next steps", next_steps);
        let _ = cliclack::outro("Ready to build!");
    } else {
        eprintln!(
            "scarf new: created {} files in {}",
            files.len(),
            opts.out_dir.display()
        );
        for f in files {
            eprintln!("  {}", f.display());
        }
        eprintln!("\nNext steps:\n{next_steps}");
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::NewArgs;

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: NewArgs,
    }

    #[test]
    fn negatable_flags_support_tri_state_and_last_flag_wins() {
        let unset = Wrapper::parse_from(["scarf"]).args.features;
        assert_eq!(unset.justfile(), None);
        assert_eq!(unset.release(), None);
        assert!(unset.any_unset());

        let overridden = Wrapper::parse_from([
            "scarf",
            "--justfile",
            "--no-justfile",
            "--no-release",
            "--release",
            "--async",
            "--no-ci",
        ])
        .args
        .features;
        assert_eq!(overridden.justfile(), Some(false));
        assert_eq!(overridden.release(), Some(true));
        assert_eq!(overridden.with_async(), Some(true));
        assert_eq!(overridden.ci(), Some(false));
        assert!(!overridden.any_unset());
    }
}
