use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use flate2::Compression;
use flate2::write::GzEncoder;
use scarf_schema::PROTOCOL_VERSION;

use super::DEFAULT_RUNTIME_IMPORT;
use super::go::{normalize_embed_dir, platform_lib_filename};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrateMeta {
    pub name: String,
    pub rel_path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundledPackage {
    pub import_path: String,
    pub crate_name: String,
    pub lib_ident: String,
    pub module_name: Option<String>,
    pub crate_dir: PathBuf,
}

#[derive(Clone, Debug)]
pub struct BundleOptions {
    /// Go project directory to inspect with `go list`.
    pub dir: PathBuf,
    /// Output Go package directory for the generated bundle Go file and libs.
    pub out_dir: PathBuf,
    /// Go package name for the generated file. When `None`, inferred via `go
    /// list`.
    pub pkg: Option<String>,
    /// Output shared library stem name (e.g. `scarf_bundle` ->
    /// `libscarf_bundle.so`).
    pub lib_name: String,
    /// Optional Rust target triple passed to `cargo build --target`.
    pub target: Option<String>,
    /// Target `GOOS` (inferred from `target` or host when `None`).
    pub goos: Option<String>,
    /// Target `GOARCH` (inferred from `target` or host when `None`).
    pub goarch: Option<String>,
    /// Relative directory under `out_dir` where the staged library is written.
    pub embed_dir: String,
    /// Compress the staged library with gzip-9 (`scarf` decompresses on
    /// demand).
    pub embed_gzip: bool,
    /// Pass `-Z build-std=std,panic_unwind -Z
    /// build-std-features=optimize_for_size`.
    pub build_std: bool,
    /// Also discover `scarf` packages imported only by `*_test.go` files.
    pub include_tests: bool,
    /// Additional local Rust crate directories (e.g. host app crates) to link
    /// into the same deduplicated bundle `cdylib`.
    pub extra_crates: Vec<PathBuf>,
    /// Cargo workspace directory used to build the bundle `cdylib`.
    pub work_dir: Option<PathBuf>,
    /// Build a zero-glibc Linux Static-PIE binary (`*-unknown-linux-musl`)
    /// loaded in-process under `-tags scarf_static` instead of a dynamic
    /// `cdylib`.
    pub static_pie: bool,
    pub runtime_import: String,
    pub gofmt: bool,
}

impl Default for BundleOptions {
    fn default() -> Self {
        Self {
            dir: PathBuf::from("."),
            out_dir: PathBuf::from("."),
            pkg: None,
            lib_name: "scarf_bundle".to_string(),
            target: None,
            goos: None,
            goarch: None,
            embed_dir: "scarf_bundle_libs".to_string(),
            embed_gzip: true,
            build_std: false,
            include_tests: false,
            extra_crates: Vec::new(),
            work_dir: None,
            static_pie: false,
            runtime_import: DEFAULT_RUNTIME_IMPORT.to_string(),
            gofmt: true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct BundleResult {
    pub packages: Vec<BundledPackage>,
    pub raw_bytes: u64,
    pub staged_bytes: u64,
    pub staged_path: PathBuf,
    pub go_file: PathBuf,
}

/// Discovers `scarf`-powered Go packages imported by `opts.dir`, compiles their
/// Rust crates (`rlib`) into a single LTO-deduplicated `cdylib`, stages it
/// under `opts.out_dir/<embed_dir>/<goos>_<goarch>/`, and generates a
/// `//go:build <goos> && <goarch> && scarf_noembed` registration file.
pub fn bundle(opts: &BundleOptions) -> Result<BundleResult, String> {
    let embed_dir = normalize_embed_dir(&opts.embed_dir)?;
    let (goos, goarch) = resolve_go_target(
        opts.target.as_deref(),
        opts.goos.as_deref(),
        opts.goarch.as_deref(),
    )?;

    if opts.static_pie && (goos != "linux" || (goarch != "amd64" && goarch != "arm64")) {
        return Err(format!(
            "--static-pie is only supported for linux/amd64 and linux/arm64 (got {goos}/{goarch})"
        ));
    }

    let effective_target = match (&opts.target, opts.static_pie) {
        (Some(t), _) => Some(t.clone()),
        (None, true) if goarch == "arm64" => Some("aarch64-unknown-linux-musl".to_string()),
        (None, true) => Some("x86_64-unknown-linux-musl".to_string()),
        (None, false) => None,
    };

    fs::create_dir_all(&opts.out_dir)
        .map_err(|e| format!("create {}: {e}", opts.out_dir.display()))?;

    let packages = discover_packages_for_target(
        &opts.dir,
        opts.include_tests,
        &goos,
        &goarch,
        opts.static_pie,
    )?;
    let extra = resolve_extra_crates(&opts.extra_crates)?;
    if packages.is_empty() && extra.is_empty() {
        return Err(format!(
            "no scarf packages with Rust crate sources found in {}",
            opts.dir.display()
        ));
    }

    let mut all_crates = packages.clone();
    for ex in extra {
        if !all_crates.iter().any(|p| p.crate_name == ex.crate_name) {
            all_crates.push(ex);
        }
    }

    let pkg_name = match &opts.pkg {
        Some(p) => p.clone(),
        None => infer_go_package_name(&opts.out_dir)?,
    };

    let work_dir = match &opts.work_dir {
        Some(d) => d.clone(),
        None => opts.out_dir.join(".scarf-bundle"),
    };
    let src_dir = work_dir.join("src");
    fs::create_dir_all(&src_dir).map_err(|e| format!("create {}: {e}", src_dir.display()))?;

    let cargo_toml = if opts.static_pie {
        render_static_bundle_cargo_toml(&opts.lib_name, &all_crates)
    } else {
        render_bundle_cargo_toml(&opts.lib_name, &all_crates)
    };
    write_if_changed(&work_dir.join("Cargo.toml"), &cargo_toml)?;
    if opts.static_pie {
        let _ = fs::remove_file(src_dir.join("lib.rs"));
        let main_rs = render_static_bundle_main_rs(&all_crates);
        write_if_changed(&src_dir.join("main.rs"), &main_rs)?;
    } else {
        let _ = fs::remove_file(src_dir.join("main.rs"));
        let lib_rs = render_bundle_lib_rs(&all_crates);
        write_if_changed(&src_dir.join("lib.rs"), &lib_rs)?;
    }

    let mut cmd = Command::new("cargo");
    cmd.current_dir(&work_dir).args(["build", "--release"]);
    if opts.static_pie {
        cmd.args(["--bin", &format!("{}-static", opts.lib_name)]);
    } else {
        cmd.arg("--lib");
    }
    if opts.build_std {
        cmd.args([
            "-Z",
            "build-std=std,panic_unwind",
            "-Z",
            "build-std-features=optimize_for_size",
        ]);
    }
    if let Some(triple) = &effective_target {
        cmd.args(["--target", triple]);
    }
    if opts.static_pie {
        let encoded = merge_encoded_rustflags(&[
            "-C",
            "target-feature=+crt-static",
            "-C",
            "relocation-model=pie",
            "-C",
            "strip=symbols",
            "-C",
            "link-arg=-Wl,--export-dynamic-symbol=__scarf_*",
        ]);
        cmd.env_remove("RUSTFLAGS")
            .env("CARGO_ENCODED_RUSTFLAGS", encoded);
    }
    let status = cmd
        .status()
        .map_err(|e| format!("failed to run cargo build: {e}"))?;
    if !status.success() {
        let mut msg = format!("cargo build exited with status {status}");
        if goos == "linux" && all_crates.iter().any(|p| p.crate_name.contains("rodio")) {
            msg.push_str(
                " (hint: bundling rodio on Linux requires ALSA development headers, e.g. libasound2-dev + pkg-config or alsa-lib)",
            );
        }
        return Err(msg);
    }

    let raw_filename = if opts.static_pie {
        format!("{}-static", opts.lib_name)
    } else {
        platform_lib_filename(&goos, &opts.lib_name)
    };
    let built_path = match &effective_target {
        Some(triple) => work_dir
            .join("target")
            .join(triple)
            .join("release")
            .join(&raw_filename),
        None => work_dir.join("target").join("release").join(&raw_filename),
    };
    let raw_data = fs::read(&built_path)
        .map_err(|e| format!("read built library {}: {e}", built_path.display()))?;
    if opts.static_pie
        && !raw_data
            .windows(b"__scarf_static_trampoline\0".len())
            .any(|w| w == b"__scarf_static_trampoline\0")
    {
        return Err(format!(
            "built static-PIE {} does not export __scarf_static_trampoline (check linker flags)",
            built_path.display()
        ));
    }
    let raw_bytes = raw_data.len() as u64;

    let stage_dir = opts
        .out_dir
        .join(&embed_dir)
        .join(format!("{goos}_{goarch}"));
    fs::create_dir_all(&stage_dir).map_err(|e| format!("create {}: {e}", stage_dir.display()))?;

    let staged_filename = if opts.embed_gzip {
        format!("{raw_filename}.gz")
    } else {
        raw_filename
    };
    let staged_path = stage_dir.join(&staged_filename);
    let staged_data = if opts.embed_gzip {
        let mut enc = GzEncoder::new(Vec::new(), Compression::best());
        enc.write_all(&raw_data)
            .map_err(|e| format!("gzip compress {}: {e}", built_path.display()))?;
        enc.finish()
            .map_err(|e| format!("gzip finish {}: {e}", built_path.display()))?
    } else {
        raw_data
    };
    let staged_bytes = staged_data.len() as u64;
    fs::write(&staged_path, &staged_data)
        .map_err(|e| format!("write {}: {e}", staged_path.display()))?;

    let embed_rel = format!("{embed_dir}/{goos}_{goarch}/{staged_filename}");
    let go_code = if opts.static_pie {
        generate_static_bundle_go(
            &pkg_name,
            &opts.runtime_import,
            &embed_rel,
            &goos,
            &goarch,
            &packages,
        )
    } else {
        generate_bundle_go(
            &pkg_name,
            &opts.runtime_import,
            &embed_rel,
            &goos,
            &goarch,
            &packages,
        )
    };
    let go_file = if opts.static_pie {
        opts.out_dir
            .join(format!("scarf_bundle_{goos}_{goarch}_static.go"))
    } else {
        opts.out_dir
            .join(format!("scarf_bundle_{goos}_{goarch}.go"))
    };
    fs::write(&go_file, go_code).map_err(|e| format!("write {}: {e}", go_file.display()))?;

    if opts.gofmt {
        let status = Command::new("gofmt").arg("-w").arg(&go_file).status();
        match status {
            Ok(s) if s.success() => {}
            Ok(s) => return Err(format!("gofmt exited with status {s}")),
            Err(e) => return Err(format!("failed to invoke gofmt: {e}")),
        }
    }

    Ok(BundleResult {
        packages,
        raw_bytes,
        staged_bytes,
        staged_path,
        go_file,
    })
}

pub(super) fn detect_crate_meta(input: &Path, out_dir: &Path) -> Option<CrateMeta> {
    let input_abs = fs::canonicalize(input).ok()?;
    let out_abs = fs::canonicalize(out_dir).ok()?;

    let mut cur = input_abs.parent()?;
    loop {
        let manifest = cur.join("Cargo.toml");
        if manifest.is_file() {
            let rel = cur.strip_prefix(&out_abs).ok()?;
            let rel_str = path_to_slash(rel)?;
            let (pkg_name, _) = read_cargo_crate_names(&manifest).ok()?;
            return Some(CrateMeta {
                name: pkg_name,
                rel_path: rel_str,
            });
        }
        cur = cur.parent()?;
    }
}

fn path_to_slash(path: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for comp in path.components() {
        let std::path::Component::Normal(seg) = comp else {
            return None;
        };
        parts.push(seg.to_str()?);
    }
    if parts.is_empty() {
        Some(".".to_string())
    } else {
        Some(parts.join("/"))
    }
}

pub fn discover_packages(dir: &Path, include_tests: bool) -> Result<Vec<BundledPackage>, String> {
    let (goos, goarch) = resolve_go_target(None, None, None)?;
    discover_packages_for_target(dir, include_tests, &goos, &goarch, false)
}

fn discover_packages_for_target(
    dir: &Path,
    include_tests: bool,
    goos: &str,
    goarch: &str,
    static_pie: bool,
) -> Result<Vec<BundledPackage>, String> {
    let mut cmd = Command::new("go");
    cmd.current_dir(dir)
        .env("CGO_ENABLED", "0")
        .env("GOOS", goos)
        .env("GOARCH", goarch)
        .arg("list")
        .arg("-deps");
    if static_pie {
        cmd.args(["-tags", "scarf_static"]);
    }
    if include_tests {
        cmd.arg("-test");
    }
    cmd.args(["-f", "{{.ImportPath}}\t{{.Dir}}", "./..."]);

    let output = cmd
        .output()
        .map_err(|e| format!("failed to run `go list`: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("`go list` failed: {}", stderr.trim()));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut found = BTreeMap::<String, BundledPackage>::new();
    for line in stdout.lines() {
        let Some((import_path, pkg_dir)) = line.split_once('\t') else {
            continue;
        };
        if import_path.is_empty()
            || pkg_dir.is_empty()
            || import_path.ends_with(".test")
            || import_path.contains(' ')
            || found.contains_key(import_path)
        {
            continue;
        }
        let dir_path = Path::new(pkg_dir);
        if let Some(pkg) = inspect_go_package(import_path, dir_path)? {
            found.insert(import_path.to_string(), pkg);
        }
    }

    Ok(found.into_values().collect())
}

fn inspect_go_package(import_path: &str, pkg_dir: &Path) -> Result<Option<BundledPackage>, String> {
    let Ok(entries) = fs::read_dir(pkg_dir) else {
        return Ok(None);
    };

    let mut directive: Option<CrateMeta> = None;
    let mut module_name: Option<String> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.ends_with("_gen.go") {
            continue;
        }
        let Ok(src) = fs::read_to_string(&path) else {
            continue;
        };
        if let Some(meta) = src.lines().take(8).find_map(parse_crate_directive) {
            if let Some(proto) = parse_protocol_version(&src)
                && proto != PROTOCOL_VERSION
            {
                return Err(format!(
                    "package {import_path} expects scarf protocol v{proto}, but this scarf CLI uses v{PROTOCOL_VERSION}"
                ));
            }
            module_name = parse_default_module_name(&src);
            directive = Some(meta);
            break;
        }
    }

    let Some(meta) = directive else {
        return Ok(None);
    };
    let crate_dir = pkg_dir.join(meta.rel_path);
    let manifest = crate_dir.join("Cargo.toml");
    if !manifest.is_file() {
        return Ok(None);
    }
    let crate_dir = fs::canonicalize(&crate_dir)
        .map_err(|e| format!("canonicalize {}: {e}", crate_dir.display()))?;
    let (crate_name, lib_ident) = read_cargo_crate_names(&crate_dir.join("Cargo.toml"))?;

    Ok(Some(BundledPackage {
        import_path: import_path.to_string(),
        crate_name,
        lib_ident,
        module_name,
        crate_dir,
    }))
}

pub fn parse_crate_directive(line: &str) -> Option<CrateMeta> {
    let rest = line.trim().strip_prefix("//scarf:crate ")?;
    let mut name = None;
    let mut rel_path = None;
    for tok in rest.split_whitespace() {
        if let Some(v) = tok.strip_prefix("name=") {
            name = Some(v.to_string());
        } else if let Some(v) = tok.strip_prefix("path=") {
            rel_path = Some(v.to_string());
        }
    }
    let name = name?;
    let rel_path = rel_path?;
    if name.is_empty()
        || rel_path.is_empty()
        || rel_path.contains("..")
        || rel_path.starts_with('/')
    {
        return None;
    }
    Some(CrateMeta { name, rel_path })
}

fn parse_protocol_version(src: &str) -> Option<u32> {
    for line in src.lines().take(40) {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("ExpectedProtocolVersion")
            && let Some((_, rhs)) = rest.split_once('=')
            && let Some(inner) = rhs.trim().strip_prefix("uint32(")
            && let Some(num) = inner.strip_suffix(')')
        {
            return num.trim().parse::<u32>().ok();
        }
    }
    None
}

fn parse_default_module_name(src: &str) -> Option<String> {
    for line in src.lines().take(40) {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("DefaultModuleName")
            && let Some((_, rhs)) = rest.split_once('=')
        {
            return parse_toml_string(rhs);
        }
    }
    None
}

fn resolve_extra_crates(paths: &[PathBuf]) -> Result<Vec<BundledPackage>, String> {
    let mut out = Vec::with_capacity(paths.len());
    for raw in paths {
        let dir = if raw.file_name().is_some_and(|n| n == "Cargo.toml") {
            raw.parent().unwrap_or(raw).to_path_buf()
        } else {
            raw.clone()
        };
        let crate_dir = fs::canonicalize(&dir)
            .map_err(|e| format!("canonicalize extra crate {}: {e}", dir.display()))?;
        let manifest = crate_dir.join("Cargo.toml");
        if !manifest.is_file() {
            return Err(format!(
                "extra crate {} is missing Cargo.toml",
                crate_dir.display()
            ));
        }
        let (crate_name, lib_ident) = read_cargo_crate_names(&manifest)?;
        let module_name = detect_bridge_module_name(&crate_dir.join("src/lib.rs"));
        out.push(BundledPackage {
            import_path: String::new(),
            crate_name,
            lib_ident,
            module_name,
            crate_dir,
        });
    }
    Ok(out)
}

pub fn read_cargo_crate_names(manifest: &Path) -> Result<(String, String), String> {
    let src =
        fs::read_to_string(manifest).map_err(|e| format!("read {}: {e}", manifest.display()))?;
    let mut section = "";
    let mut pkg_name = None;
    let mut lib_name = None;

    for raw_line in src.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line.trim_start_matches('[').trim_end_matches(']').trim();
            continue;
        }
        if let Some((key, val)) = line.split_once('=') {
            if key.trim() != "name" {
                continue;
            }
            if let Some(parsed) = parse_toml_string(val) {
                if section == "package" && pkg_name.is_none() {
                    pkg_name = Some(parsed);
                } else if section == "lib" && lib_name.is_none() {
                    lib_name = Some(parsed);
                }
            }
        }
    }

    let pkg_name =
        pkg_name.ok_or_else(|| format!("missing [package] name in {}", manifest.display()))?;
    let lib_ident = lib_name.unwrap_or_else(|| pkg_name.replace('-', "_"));
    Ok((pkg_name, lib_ident))
}

fn parse_toml_string(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let quote = trimmed.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let rest = &trimmed[1..];
    let end = rest.find(quote)?;
    Some(rest[..end].to_string())
}

fn infer_go_package_name(out_dir: &Path) -> Result<String, String> {
    let output = Command::new("go")
        .current_dir(out_dir)
        .args(["list", "-f", "{{.Name}}", "."])
        .output()
        .map_err(|e| format!("failed to run `go list`: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "cannot infer Go package name in {} (pass --pkg explicitly): {}",
            out_dir.display(),
            stderr.trim()
        ));
    }
    let name = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if name.is_empty() {
        return Err("empty Go package name; pass --pkg explicitly".to_string());
    }
    Ok(name)
}

pub fn resolve_go_target(
    target: Option<&str>,
    goos: Option<&str>,
    goarch: Option<&str>,
) -> Result<(String, String), String> {
    let (default_os, default_arch) = match target {
        Some("x86_64-unknown-linux-gnu" | "x86_64-unknown-linux-musl") => ("linux", "amd64"),
        Some("aarch64-unknown-linux-gnu" | "aarch64-unknown-linux-musl") => ("linux", "arm64"),
        Some("x86_64-apple-darwin") => ("darwin", "amd64"),
        Some("aarch64-apple-darwin") => ("darwin", "arm64"),
        Some("x86_64-pc-windows-msvc" | "x86_64-pc-windows-gnu") => ("windows", "amd64"),
        Some("aarch64-pc-windows-msvc") => ("windows", "arm64"),
        Some(other) => {
            if let (Some(o), Some(a)) = (goos, goarch) {
                return Ok((o.to_string(), a.to_string()));
            }
            return Err(format!(
                "unknown target triple {other:?}; specify --goos and --goarch"
            ));
        }
        None => {
            let os = match std::env::consts::OS {
                "macos" => "darwin",
                other => other,
            };
            let arch = match std::env::consts::ARCH {
                "x86_64" => "amd64",
                "aarch64" => "arm64",
                other => other,
            };
            (os, arch)
        }
    };
    Ok((
        goos.unwrap_or(default_os).to_string(),
        goarch.unwrap_or(default_arch).to_string(),
    ))
}

fn detect_bridge_module_name(lib_rs: &Path) -> Option<String> {
    let src = fs::read_to_string(lib_rs).ok()?;
    let mut saw_bridge = false;
    for raw in src.lines() {
        let line = raw.trim();
        if line.contains("scarf::bridge") {
            saw_bridge = true;
            continue;
        }
        if saw_bridge {
            if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
                continue;
            }
            if let Some(rest) = line
                .strip_prefix("pub mod ")
                .or_else(|| line.strip_prefix("mod "))
            {
                let ident: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                if !ident.is_empty() {
                    return Some(ident);
                }
            }
            saw_bridge = false;
        }
    }
    None
}

fn merge_encoded_rustflags(extra: &[&str]) -> String {
    let mut flags: Vec<String> = if let Ok(encoded) = std::env::var("CARGO_ENCODED_RUSTFLAGS") {
        if encoded.is_empty() {
            Vec::new()
        } else {
            encoded.split('\x1f').map(str::to_string).collect()
        }
    } else if let Ok(raw) = std::env::var("RUSTFLAGS") {
        raw.split_whitespace().map(str::to_string).collect()
    } else {
        Vec::new()
    };
    for f in extra {
        flags.push((*f).to_string());
    }
    flags.join("\x1f")
}

fn render_bundle_cargo_toml(lib_name: &str, packages: &[BundledPackage]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "[package]");
    let _ = writeln!(out, "name = \"scarf-bundle\"");
    let _ = writeln!(out, "version = \"0.1.0\"");
    let _ = writeln!(out, "edition = \"2024\"");
    let _ = writeln!(out, "publish = false");
    let _ = writeln!(out, "autolib = false");
    let _ = writeln!(out, "autobins = false\n");
    let _ = writeln!(out, "[workspace]\n");
    let _ = writeln!(out, "[lib]");
    let _ = writeln!(out, "name = {lib_name:?}");
    let _ = writeln!(out, "path = \"src/lib.rs\"");
    let _ = writeln!(out, "crate-type = [\"cdylib\"]\n");
    let _ = writeln!(out, "[dependencies]");
    for pkg in packages {
        let path_str = pkg.crate_dir.to_string_lossy().replace('\\', "/");
        let _ = writeln!(out, "{} = {{ path = {path_str:?} }}", pkg.crate_name);
    }
    let _ = writeln!(out, "\n[profile.release]");
    let _ = writeln!(out, "strip = \"symbols\"");
    let _ = writeln!(out, "lto = \"fat\"");
    let _ = writeln!(out, "codegen-units = 1");
    out
}

fn render_bundle_lib_rs(packages: &[BundledPackage]) -> String {
    let mut out = String::from("// Code generated by scarf bundle. DO NOT EDIT.\n\n");
    for pkg in packages {
        let _ = writeln!(out, "pub use {};", pkg.lib_ident);
    }
    out
}

fn render_static_bundle_cargo_toml(lib_name: &str, packages: &[BundledPackage]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "[package]");
    let _ = writeln!(out, "name = \"scarf-bundle\"");
    let _ = writeln!(out, "version = \"0.1.0\"");
    let _ = writeln!(out, "edition = \"2024\"");
    let _ = writeln!(out, "publish = false");
    let _ = writeln!(out, "autolib = false");
    let _ = writeln!(out, "autobins = false\n");
    let _ = writeln!(out, "[workspace]\n");
    let _ = writeln!(out, "[[bin]]");
    let _ = writeln!(out, "name = \"{lib_name}-static\"");
    let _ = writeln!(out, "path = \"src/main.rs\"\n");
    let _ = writeln!(out, "[dependencies]");
    let _ = writeln!(
        out,
        "scarf = {{ version = {:?}, default-features = false }}",
        env!("CARGO_PKG_VERSION")
    );
    for pkg in packages {
        let path_str = pkg.crate_dir.to_string_lossy().replace('\\', "/");
        let _ = writeln!(out, "{} = {{ path = {path_str:?} }}", pkg.crate_name);
    }
    let _ = writeln!(out, "\n[profile.release]");
    let _ = writeln!(out, "strip = \"symbols\"");
    let _ = writeln!(out, "lto = \"fat\"");
    let _ = writeln!(out, "codegen-units = 1");
    out
}

fn render_static_bundle_main_rs(packages: &[BundledPackage]) -> String {
    let mut out = String::from("// Code generated by scarf bundle --static-pie. DO NOT EDIT.\n\n");
    for pkg in packages {
        let _ = writeln!(out, "extern crate {};", pkg.lib_ident);
    }
    let _ = writeln!(out);
    let mods: Vec<&str> = packages
        .iter()
        .filter_map(|p| p.module_name.as_deref())
        .collect();
    if !mods.is_empty() {
        let _ = writeln!(out, "unsafe extern \"C\" {{");
        for m in &mods {
            let _ = writeln!(
                out,
                "    fn __scarf_{m}_abi_info(out: *mut core::ffi::c_void);"
            );
        }
        let _ = writeln!(out, "}}\n");
    }
    let _ = writeln!(out, "fn main() {{");
    for m in &mods {
        let _ = writeln!(
            out,
            "    core::hint::black_box(__scarf_{m}_abi_info as *const ());"
        );
    }
    let _ = writeln!(
        out,
        "    scarf::__private::static_runtime::run_static_main();"
    );
    let _ = writeln!(out, "}}");
    out
}

pub fn generate_static_bundle_go(
    pkg_name: &str,
    runtime_import: &str,
    embed_rel: &str,
    goos: &str,
    goarch: &str,
    packages: &[BundledPackage],
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "// Code generated by scarf bundle --static-pie. DO NOT EDIT.\n"
    );
    let _ = writeln!(
        out,
        "//go:build {goos} && {goarch} && scarf_static && scarf_noembed\n"
    );
    let _ = writeln!(out, "package {pkg_name}\n");
    let _ = writeln!(out, "import (");
    let _ = writeln!(out, "\t_ \"embed\"");
    if !packages.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "\t{}", super::format_runtime_import(runtime_import));
        for (idx, pkg) in packages.iter().enumerate() {
            let _ = writeln!(out, "\tscarfpkg{idx} {:?}", pkg.import_path);
        }
    }
    let _ = writeln!(out, ")\n");
    let _ = writeln!(out, "//go:embed {embed_rel}");
    let _ = writeln!(out, "var scarfEmbeddedStaticBundle []byte");
    if !packages.is_empty() {
        let _ = writeln!(out, "\nfunc init() {{");
        let _ = writeln!(
            out,
            "\topt := scarf.WithEmbedded(scarfEmbeddedStaticBundle)"
        );
        for idx in 0..packages.len() {
            let _ = writeln!(out, "\tscarfpkg{idx}.SetDefaultOptions(opt)");
        }
        let _ = writeln!(out, "}}");
    }
    out
}

pub fn generate_bundle_go(
    pkg_name: &str,
    runtime_import: &str,
    embed_rel: &str,
    goos: &str,
    goarch: &str,
    packages: &[BundledPackage],
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "// Code generated by scarf bundle. DO NOT EDIT.\n");
    let _ = writeln!(out, "//go:build {goos} && {goarch} && scarf_noembed\n");
    let _ = writeln!(out, "package {pkg_name}\n");
    let _ = writeln!(out, "import (");
    let _ = writeln!(out, "\t_ \"embed\"");
    if !packages.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "\t{}", super::format_runtime_import(runtime_import));
        for (idx, pkg) in packages.iter().enumerate() {
            let _ = writeln!(out, "\tscarfpkg{idx} {:?}", pkg.import_path);
        }
    }
    let _ = writeln!(out, ")\n");
    let _ = writeln!(out, "//go:embed {embed_rel}");
    let _ = writeln!(out, "var scarfEmbeddedBundle []byte");
    if !packages.is_empty() {
        let _ = writeln!(out, "\nfunc init() {{");
        let _ = writeln!(out, "\topt := scarf.WithEmbedded(scarfEmbeddedBundle)");
        for idx in 0..packages.len() {
            let _ = writeln!(out, "\tscarfpkg{idx}.SetDefaultOptions(opt)");
        }
        let _ = writeln!(out, "}}");
    }
    out
}

fn write_if_changed(path: &Path, content: &str) -> Result<(), String> {
    if let Ok(existing) = fs::read_to_string(path)
        && existing == content
    {
        return Ok(());
    }
    fs::write(path, content).map_err(|e| format!("write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_crate_directive_and_rejects_traversal() {
        assert_eq!(
            parse_crate_directive("//scarf:crate name=zerocgo-resvg path=rust/native"),
            Some(CrateMeta {
                name: "zerocgo-resvg".to_string(),
                rel_path: "rust/native".to_string(),
            })
        );
        assert!(parse_crate_directive("//scarf:crate name=bad path=../escape").is_none());
        assert!(parse_crate_directive("//scarf:crate name=bad path=/abs").is_none());
    }

    #[test]
    fn resolves_target_triples_and_emits_bundle_go() {
        assert_eq!(
            resolve_go_target(Some("aarch64-apple-darwin"), None, None).unwrap(),
            ("darwin".to_string(), "arm64".to_string())
        );
        assert_eq!(
            resolve_go_target(Some("x86_64-pc-windows-msvc"), None, None).unwrap(),
            ("windows".to_string(), "amd64".to_string())
        );

        let pkgs = vec![
            BundledPackage {
                import_path: "github.com/zerocgo/lyon".to_string(),
                crate_name: "zerocgo-lyon".to_string(),
                lib_ident: "zerocgo_lyon".to_string(),
                module_name: Some("lyon".to_string()),
                crate_dir: PathBuf::from("/tmp/lyon/rust/native"),
            },
            BundledPackage {
                import_path: "github.com/zerocgo/resvg".to_string(),
                crate_name: "zerocgo-resvg".to_string(),
                lib_ident: "zerocgo_resvg".to_string(),
                module_name: Some("resvg".to_string()),
                crate_dir: PathBuf::from("/tmp/resvg/rust/native"),
            },
        ];
        let go = generate_bundle_go(
            "main",
            DEFAULT_RUNTIME_IMPORT,
            "scarf_bundle_libs/linux_amd64/libscarf_bundle.so.gz",
            "linux",
            "amd64",
            &pkgs,
        );
        assert!(go.contains("//go:build linux && amd64 && scarf_noembed"));
        assert!(go.contains("//go:embed scarf_bundle_libs/linux_amd64/libscarf_bundle.so.gz"));
        assert!(go.contains("scarfpkg0.SetDefaultOptions(opt)"));
        assert!(go.contains("scarfpkg1.SetDefaultOptions(opt)"));

        let static_go = generate_static_bundle_go(
            "main",
            DEFAULT_RUNTIME_IMPORT,
            "scarf_bundle_libs/linux_amd64/scarf_bundle-static.gz",
            "linux",
            "amd64",
            &pkgs,
        );
        assert!(static_go.contains("//go:build linux && amd64 && scarf_static && scarf_noembed"));
        assert!(
            static_go.contains("//go:embed scarf_bundle_libs/linux_amd64/scarf_bundle-static.gz")
        );

        let main_rs = render_static_bundle_main_rs(&pkgs);
        assert!(main_rs.contains("__scarf_lyon_abi_info"));
        assert!(main_rs.contains("__scarf_resvg_abi_info"));
        assert!(main_rs.contains("scarf::__private::static_runtime::run_static_main()"));

        // Extra-crate-only bundles (zero discovered Go packages) must not emit
        // unused `opt` variables or unused imports.
        let empty_static_go = generate_static_bundle_go(
            "main",
            DEFAULT_RUNTIME_IMPORT,
            "scarf_bundle_libs/linux_amd64/scarf_bundle-static.gz",
            "linux",
            "amd64",
            &[],
        );
        assert!(!empty_static_go.contains("opt :="));
        assert!(!empty_static_go.contains("func init()"));
        assert!(empty_static_go.contains("var scarfEmbeddedStaticBundle []byte"));
    }
}
