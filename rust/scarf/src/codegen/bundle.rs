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
use super::go::{build_tag_os, normalize_embed_dir, platform_lib_filename, static_lib_filename};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BundleMode {
    /// Build a `cdylib`, embed it with `//go:embed`, and extract on demand
    /// (desktop default).
    Embed,
    /// Build a `staticlib` (`lib<name>.a`), emit `#cgo LDFLAGS`, and load via
    /// `scarf.WithSelf()` (iOS default; also works on Android and desktop cgo
    /// builds).
    Static,
    /// Build an unembedded `cdylib` staged for platform packaging (Android
    /// `jniLibs/<abi>/`), and load by bare library name via
    /// `scarf.WithName(...)` (Android default).
    System,
}

impl BundleMode {
    pub fn default_for_os(goos: &str) -> Self {
        match goos {
            "ios" => Self::Static,
            "android" => Self::System,
            _ => Self::Embed,
        }
    }
}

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
    /// Packaging mode (`Embed`, `Static`, or `System`). When `None`, inferred
    /// from `goos` (`Static` for `ios`, `System` for `android`, `Embed`
    /// elsewhere).
    pub mode: Option<BundleMode>,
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
            mode: None,
            embed_dir: "scarf_bundle_libs".to_string(),
            embed_gzip: true,
            build_std: false,
            include_tests: false,
            extra_crates: Vec::new(),
            work_dir: None,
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
/// Rust crates (`rlib`) into a single LTO-deduplicated `cdylib` or `staticlib`,
/// stages it under `opts.out_dir/<embed_dir>/`, and generates the target Go
/// registration file.
pub fn bundle(opts: &BundleOptions) -> Result<BundleResult, String> {
    let embed_dir = normalize_embed_dir(&opts.embed_dir)?;
    let (goos, goarch) = resolve_go_target(
        opts.target.as_deref(),
        opts.goos.as_deref(),
        opts.goarch.as_deref(),
    )?;
    let mode = opts
        .mode
        .unwrap_or_else(|| BundleMode::default_for_os(&goos));

    fs::create_dir_all(&opts.out_dir)
        .map_err(|e| format!("create {}: {e}", opts.out_dir.display()))?;

    let packages = discover_packages(&opts.dir, opts.include_tests, &goos, &goarch)?;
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

    let cargo_toml = render_bundle_cargo_toml(&opts.lib_name, &all_crates, mode);
    let lib_rs = render_bundle_lib_rs(&all_crates, mode);
    write_if_changed(&work_dir.join("Cargo.toml"), &cargo_toml)?;
    write_if_changed(&src_dir.join("lib.rs"), &lib_rs)?;

    let mut cmd = Command::new("cargo");
    cmd.current_dir(&work_dir).args(["build", "--release"]);
    if opts.build_std {
        cmd.args([
            "-Z",
            "build-std=std,panic_unwind",
            "-Z",
            "build-std-features=optimize_for_size",
        ]);
    }
    if let Some(triple) = &opts.target {
        cmd.args(["--target", triple]);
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

    let raw_filename = match mode {
        BundleMode::Static => static_lib_filename(&goos, &opts.lib_name),
        BundleMode::Embed | BundleMode::System => platform_lib_filename(&goos, &opts.lib_name),
    };
    let built_path = match &opts.target {
        Some(triple) => work_dir
            .join("target")
            .join(triple)
            .join("release")
            .join(&raw_filename),
        None => work_dir.join("target").join("release").join(&raw_filename),
    };
    let raw_data = fs::read(&built_path)
        .map_err(|e| format!("read built library {}: {e}", built_path.display()))?;
    let raw_bytes = raw_data.len() as u64;

    let stage_subdir = stage_subdir_for(&goos, &goarch, mode);
    let stage_dir = opts.out_dir.join(&embed_dir).join(&stage_subdir);
    fs::create_dir_all(&stage_dir).map_err(|e| format!("create {}: {e}", stage_dir.display()))?;

    let use_gzip = mode == BundleMode::Embed && opts.embed_gzip;
    let staged_filename = if use_gzip {
        format!("{raw_filename}.gz")
    } else {
        raw_filename
    };
    let staged_path = stage_dir.join(&staged_filename);
    let staged_data = if use_gzip {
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

    let staged_rel = format!("{embed_dir}/{stage_subdir}/{staged_filename}");
    let go_code = generate_bundle_go(
        &pkg_name,
        &opts.runtime_import,
        &opts.lib_name,
        &staged_rel,
        &goos,
        &goarch,
        mode,
        &packages,
    );
    let go_file = opts
        .out_dir
        .join(format!("scarf_bundle_{goos}_{goarch}.go"));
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

pub fn discover_packages(
    dir: &Path,
    include_tests: bool,
    goos: &str,
    goarch: &str,
) -> Result<Vec<BundledPackage>, String> {
    let mut cmd = Command::new("go");
    cmd.current_dir(dir)
        .env("GOOS", goos)
        .env("GOARCH", goarch)
        .env("CGO_ENABLED", "0")
        .arg("list")
        .arg("-deps");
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
        out.push(BundledPackage {
            import_path: String::new(),
            crate_name,
            lib_ident,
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
        Some("x86_64-linux-android") => ("android", "amd64"),
        Some("aarch64-linux-android") => ("android", "arm64"),
        Some("x86_64-apple-darwin") => ("darwin", "amd64"),
        Some("aarch64-apple-darwin") => ("darwin", "arm64"),
        Some("x86_64-apple-ios") => ("ios", "amd64"),
        Some("aarch64-apple-ios" | "aarch64-apple-ios-sim") => ("ios", "arm64"),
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

fn stage_subdir_for(goos: &str, goarch: &str, mode: BundleMode) -> String {
    if mode == BundleMode::System && goos == "android" {
        match goarch {
            "arm64" => return "arm64-v8a".to_string(),
            "amd64" => return "x86_64".to_string(),
            _ => {}
        }
    }
    format!("{goos}_{goarch}")
}

fn render_bundle_cargo_toml(
    lib_name: &str,
    packages: &[BundledPackage],
    mode: BundleMode,
) -> String {
    let crate_type = match mode {
        BundleMode::Static => "staticlib",
        BundleMode::Embed | BundleMode::System => "cdylib",
    };
    let mut out = String::new();
    let _ = writeln!(out, "[package]");
    let _ = writeln!(out, "name = \"scarf-bundle\"");
    let _ = writeln!(out, "version = \"0.1.0\"");
    let _ = writeln!(out, "edition = \"2024\"");
    let _ = writeln!(out, "publish = false\n");
    let _ = writeln!(out, "[workspace]\n");
    let _ = writeln!(out, "[lib]");
    let _ = writeln!(out, "name = {lib_name:?}");
    let _ = writeln!(out, "crate-type = [{crate_type:?}]\n");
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

fn render_bundle_lib_rs(packages: &[BundledPackage], mode: BundleMode) -> String {
    let mut out = String::from("// Code generated by scarf bundle. DO NOT EDIT.\n\n");
    for pkg in packages {
        let _ = writeln!(out, "pub use {};", pkg.lib_ident);
    }
    if mode == BundleMode::Static {
        let _ = writeln!(
            out,
            "\n#[unsafe(no_mangle)]\npub extern \"C\" fn __scarf_bundle_anchor() {{}}"
        );
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub fn generate_bundle_go(
    pkg_name: &str,
    runtime_import: &str,
    lib_name: &str,
    staged_rel: &str,
    goos: &str,
    goarch: &str,
    mode: BundleMode,
    packages: &[BundledPackage],
) -> String {
    let os_tag = build_tag_os(goos);
    let is_mobile = matches!(goos, "android" | "ios");
    let mut out = String::new();
    let _ = writeln!(out, "// Code generated by scarf bundle. DO NOT EDIT.\n");

    match mode {
        BundleMode::Embed => {
            let _ = writeln!(out, "//go:build {os_tag} && {goarch} && scarf_noembed\n");
            let _ = writeln!(out, "package {pkg_name}\n");
            let _ = writeln!(out, "import (");
            let _ = writeln!(out, "\t_ \"embed\"\n");
            if !packages.is_empty() {
                let _ = writeln!(out, "\t{}", super::format_runtime_import(runtime_import));
                for (idx, pkg) in packages.iter().enumerate() {
                    let _ = writeln!(out, "\tscarfpkg{idx} {:?}", pkg.import_path);
                }
            }
            let _ = writeln!(out, ")\n");
            let _ = writeln!(out, "//go:embed {staged_rel}");
            let _ = writeln!(out, "var scarfEmbeddedBundle []byte\n");
            if !packages.is_empty() {
                let _ = writeln!(out, "func init() {{");
                let _ = writeln!(out, "\topt := scarf.WithEmbedded(scarfEmbeddedBundle)");
                for idx in 0..packages.len() {
                    let _ = writeln!(out, "\tscarfpkg{idx}.SetDefaultOptions(opt)");
                }
                let _ = writeln!(out, "}}");
            }
        }
        BundleMode::Static => {
            if is_mobile {
                let _ = writeln!(out, "//go:build cgo && {os_tag} && {goarch}\n");
            } else {
                let _ = writeln!(
                    out,
                    "//go:build cgo && {os_tag} && {goarch} && scarf_noembed\n"
                );
            }
            let _ = writeln!(out, "package {pkg_name}\n");
            let ldflags = match goos {
                "darwin" | "ios" => format!("${{SRCDIR}}/{staged_rel} -lm"),
                "windows" => format!("${{SRCDIR}}/{staged_rel}"),
                _ => format!("${{SRCDIR}}/{staged_rel} -rdynamic -lm -ldl"),
            };
            let _ = writeln!(out, "/*");
            let _ = writeln!(out, "#cgo LDFLAGS: {ldflags}");
            let _ = writeln!(out, "extern void __scarf_bundle_anchor(void);");
            let _ = writeln!(out, "*/");
            let _ = writeln!(out, "import \"C\"\n");
            if !packages.is_empty() {
                let _ = writeln!(out, "import (");
                let _ = writeln!(out, "\t{}", super::format_runtime_import(runtime_import));
                for (idx, pkg) in packages.iter().enumerate() {
                    let _ = writeln!(out, "\tscarfpkg{idx} {:?}", pkg.import_path);
                }
                let _ = writeln!(out, ")\n");
            }
            let _ = writeln!(out, "func init() {{");
            let _ = writeln!(out, "\tC.__scarf_bundle_anchor()");
            if !packages.is_empty() {
                let _ = writeln!(out, "\topt := scarf.WithSelf()");
                for idx in 0..packages.len() {
                    let _ = writeln!(out, "\tscarfpkg{idx}.SetDefaultOptions(opt)");
                }
            }
            let _ = writeln!(out, "}}");
        }
        BundleMode::System => {
            if is_mobile {
                let _ = writeln!(out, "//go:build {os_tag} && {goarch}\n");
            } else {
                let _ = writeln!(out, "//go:build {os_tag} && {goarch} && scarf_noembed\n");
            }
            let _ = writeln!(out, "package {pkg_name}\n");
            if !packages.is_empty() {
                let _ = writeln!(out, "import (");
                let _ = writeln!(out, "\t{}", super::format_runtime_import(runtime_import));
                for (idx, pkg) in packages.iter().enumerate() {
                    let _ = writeln!(out, "\tscarfpkg{idx} {:?}", pkg.import_path);
                }
                let _ = writeln!(out, ")\n");
                let _ = writeln!(out, "func init() {{");
                let _ = writeln!(out, "\topt := scarf.WithName({lib_name:?})");
                for idx in 0..packages.len() {
                    let _ = writeln!(out, "\tscarfpkg{idx}.SetDefaultOptions(opt)");
                }
                let _ = writeln!(out, "}}");
            }
        }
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
        assert_eq!(
            resolve_go_target(Some("aarch64-linux-android"), None, None).unwrap(),
            ("android".to_string(), "arm64".to_string())
        );
        assert_eq!(
            resolve_go_target(Some("x86_64-linux-android"), None, None).unwrap(),
            ("android".to_string(), "amd64".to_string())
        );
        assert_eq!(
            resolve_go_target(Some("aarch64-apple-ios"), None, None).unwrap(),
            ("ios".to_string(), "arm64".to_string())
        );
        assert_eq!(
            resolve_go_target(Some("aarch64-apple-ios-sim"), None, None).unwrap(),
            ("ios".to_string(), "arm64".to_string())
        );
        assert_eq!(
            resolve_go_target(Some("x86_64-apple-ios"), None, None).unwrap(),
            ("ios".to_string(), "amd64".to_string())
        );
        assert_eq!(BundleMode::default_for_os("ios"), BundleMode::Static);
        assert_eq!(BundleMode::default_for_os("android"), BundleMode::System);
        assert_eq!(BundleMode::default_for_os("linux"), BundleMode::Embed);
        assert_eq!(
            stage_subdir_for("android", "arm64", BundleMode::System),
            "arm64-v8a"
        );
        assert_eq!(
            stage_subdir_for("android", "amd64", BundleMode::System),
            "x86_64"
        );

        let pkgs = vec![
            BundledPackage {
                import_path: "github.com/zerocgo/lyon".to_string(),
                crate_name: "zerocgo-lyon".to_string(),
                lib_ident: "zerocgo_lyon".to_string(),
                crate_dir: PathBuf::from("/tmp/lyon/rust/native"),
            },
            BundledPackage {
                import_path: "github.com/zerocgo/resvg".to_string(),
                crate_name: "zerocgo-resvg".to_string(),
                lib_ident: "zerocgo_resvg".to_string(),
                crate_dir: PathBuf::from("/tmp/resvg/rust/native"),
            },
        ];

        // Desktop embed mode excludes android/ios.
        let go = generate_bundle_go(
            "main",
            DEFAULT_RUNTIME_IMPORT,
            "scarf_bundle",
            "scarf_bundle_libs/linux_amd64/libscarf_bundle.so.gz",
            "linux",
            "amd64",
            BundleMode::Embed,
            &pkgs,
        );
        assert!(go.contains("//go:build linux && !android && amd64 && scarf_noembed"));
        assert!(go.contains("//go:embed scarf_bundle_libs/linux_amd64/libscarf_bundle.so.gz"));
        assert!(go.contains("scarfpkg0.SetDefaultOptions(opt)"));
        assert!(go.contains("scarfpkg1.SetDefaultOptions(opt)"));

        // iOS static mode links .a via anchor symbol + default-allowed LDFLAGS
        // and uses scarf.WithSelf().
        let ios_go = generate_bundle_go(
            "main",
            DEFAULT_RUNTIME_IMPORT,
            "scarf_bundle",
            "scarf_bundle_libs/ios_arm64/libscarf_bundle.a",
            "ios",
            "arm64",
            BundleMode::Static,
            &pkgs,
        );
        assert!(ios_go.contains("//go:build cgo && ios && arm64\n"));
        assert!(
            ios_go.contains(
                "#cgo LDFLAGS: ${SRCDIR}/scarf_bundle_libs/ios_arm64/libscarf_bundle.a -lm"
            )
        );
        assert!(ios_go.contains("extern void __scarf_bundle_anchor(void);"));
        assert!(ios_go.contains("import \"C\""));
        assert!(ios_go.contains("C.__scarf_bundle_anchor()"));
        assert!(ios_go.contains("opt := scarf.WithSelf()"));

        // Android system mode registers bare library name for jniLibs loading.
        let android_go = generate_bundle_go(
            "main",
            DEFAULT_RUNTIME_IMPORT,
            "scarf_bundle",
            "scarf_bundle_libs/arm64-v8a/libscarf_bundle.so",
            "android",
            "arm64",
            BundleMode::System,
            &pkgs,
        );
        assert!(android_go.contains("//go:build android && arm64\n"));
        assert!(!android_go.contains("//go:embed"));
        assert!(android_go.contains("opt := scarf.WithName(\"scarf_bundle\")"));

        // Cargo.toml switches between cdylib and staticlib cleanly.
        assert!(
            render_bundle_cargo_toml("scarf_bundle", &pkgs, BundleMode::Static)
                .contains("crate-type = [\"staticlib\"]")
        );
        assert!(
            render_bundle_cargo_toml("scarf_bundle", &pkgs, BundleMode::Embed)
                .contains("crate-type = [\"cdylib\"]")
        );
    }
}
