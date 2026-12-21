mod discover;
mod render;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::Command;

use flate2::Compression;
use flate2::write::GzEncoder;

pub(super) use self::discover::detect_crate_meta;
pub use self::discover::{discover_packages, parse_crate_directive, read_cargo_crate_names};
use self::discover::{infer_go_package_info, resolve_extra_crates};
pub use self::render::generate_bundle_go;
use self::render::{render_bundle_cargo_toml, render_bundle_lib_rs, write_if_changed};
use super::DEFAULT_RUNTIME_IMPORT;
use super::go::normalize_embed_dir;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BundleMode {
    /// Build a `cdylib`, embed it with `//go:embed`, and extract on demand
    /// (desktop default).
    Embed,
    /// Build a `staticlib` (`lib<name>.a`), emit `#cgo LDFLAGS`, and load
    /// symbols directly via `scarf.WithStaticLookup(...)` (iOS default; also
    /// works on Android and desktop cgo builds).
    Static,
    /// Build an unembedded `cdylib` staged for platform packaging (Android
    /// `jniLibs/<abi>/`), and load by bare library name via
    /// `scarf.WithSystemLib(...)` (Android default).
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
pub struct CrateFeatureConfig {
    pub default_features: bool,
    pub features: Vec<String>,
}

/// Parses a `--crate-features` spec of the form
/// `<crate>=[no-default,][feat1,feat2,...]`.
pub fn parse_crate_feature_spec(spec: &str) -> Result<(String, CrateFeatureConfig), String> {
    let Some((raw_name, raw_feats)) = spec.split_once('=') else {
        return Err(format!(
            "invalid --crate-features {spec:?}: expected <crate>=[no-default,][feat1,feat2,...]"
        ));
    };
    let crate_name = raw_name.trim();
    if crate_name.is_empty() {
        return Err(format!(
            "invalid --crate-features {spec:?}: empty crate name"
        ));
    }
    let mut default_features = true;
    let mut features = Vec::new();
    for tok in raw_feats
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if tok == "no-default" || tok == "none" {
            default_features = false;
        } else if !features.iter().any(|f| f == tok) {
            features.push(tok.to_string());
        }
    }
    Ok((
        crate_name.to_string(),
        CrateFeatureConfig {
            default_features,
            features,
        },
    ))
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
    /// Output library stem name (e.g. `scarf_bundle` -> `libscarf_bundle.so` /
    /// `.a`).
    pub lib_name: String,
    /// Optional Rust target triple passed to `cargo --target`.
    pub target: Option<String>,
    /// Target `GOOS` (inferred from `target` or host when `None`).
    pub goos: Option<String>,
    /// Target `GOARCH` (inferred from `target` or host when `None`).
    pub goarch: Option<String>,
    /// Packaging mode (`Embed`, `Static`, or `System`). When `None`, inferred
    /// from `goos`.
    pub mode: Option<BundleMode>,
    /// Relative directory under `out_dir` where the staged library is written.
    pub embed_dir: String,
    /// Compress the staged library with gzip-9 (`Embed` mode only).
    pub embed_gzip: bool,
    /// Pass `-Z build-std=std,panic_unwind -Z
    /// build-std-features=optimize_for_size`.
    pub build_std: bool,
    /// Also discover `scarf` packages imported only by `*_test.go` files.
    pub include_tests: bool,
    /// Additional local Rust crate directories (e.g. host app crates) to link
    /// into the same deduplicated bundle.
    pub extra_crates: Vec<PathBuf>,
    /// Per-crate Cargo feature overrides keyed by Cargo package name.
    pub crate_features: BTreeMap<String, CrateFeatureConfig>,
    /// Cargo workspace directory used to build the bundle.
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
            crate_features: BTreeMap::new(),
            work_dir: None,
            runtime_import: DEFAULT_RUNTIME_IMPORT.to_string(),
            gofmt: true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct BundleResult {
    pub packages: Vec<BundledPackage>,
    pub mode: BundleMode,
    pub raw_bytes: u64,
    pub staged_bytes: u64,
    pub staged_path: PathBuf,
    pub go_file: PathBuf,
    pub native_ldflags: Vec<String>,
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
    validate_target_and_mode(opts.target.as_deref(), &goos, &goarch, mode)?;

    let is_ios_sim = opts.target.as_deref() == Some("aarch64-apple-ios-sim");
    let cgo_enabled = matches!(goos.as_str(), "android" | "ios") || mode == BundleMode::Static;

    fs::create_dir_all(&opts.out_dir)
        .map_err(|e| format!("create {}: {e}", opts.out_dir.display()))?;

    let packages = discover_packages(&opts.dir, opts.include_tests, &goos, &goarch, cgo_enabled)?;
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
    validate_unique_bridge_modules(&all_crates)?;
    validate_crate_features(&all_crates, &opts.crate_features)?;

    let (inferred_pkg, out_import_path) =
        infer_go_package_info(&opts.out_dir, &goos, &goarch, cgo_enabled).unzip();
    let pkg_name = match &opts.pkg {
        Some(p) => p.clone(),
        None => match inferred_pkg {
            Some(p) => p,
            None => {
                return Err(format!(
                    "cannot infer Go package name in {} (pass --pkg explicitly)",
                    opts.out_dir.display()
                ));
            }
        },
    };

    let work_dir = match &opts.work_dir {
        Some(d) => d.clone(),
        None => opts.out_dir.join(".scarf-bundle"),
    };
    let src_dir = work_dir.join("src");
    fs::create_dir_all(&src_dir).map_err(|e| format!("create {}: {e}", src_dir.display()))?;

    let cargo_toml =
        render_bundle_cargo_toml(&opts.lib_name, &all_crates, &opts.crate_features, mode);
    let lib_rs = render_bundle_lib_rs(&all_crates, mode);
    write_if_changed(&work_dir.join("Cargo.toml"), &cargo_toml)?;
    write_if_changed(&src_dir.join("lib.rs"), &lib_rs)?;

    let mut cmd = Command::new("cargo");
    cmd.current_dir(&work_dir);
    match mode {
        BundleMode::Static => {
            cmd.args([
                "rustc",
                "--release",
                "--message-format=json-render-diagnostics",
            ]);
        }
        BundleMode::Embed | BundleMode::System => {
            cmd.args([
                "build",
                "--release",
                "--message-format=json-render-diagnostics",
            ]);
        }
    }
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
    if mode == BundleMode::Static {
        cmd.args(["--", "--print=native-static-libs"]);
    }

    let output = cmd
        .output()
        .map_err(|e| format!("failed to run cargo: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        let mut msg = format!("cargo exited with status {}", output.status);
        if !stderr.trim().is_empty() {
            let _ = write!(msg, "\n{}", stderr.trim());
        }
        if goos == "linux" && all_crates.iter().any(|p| p.crate_name.contains("rodio")) {
            msg.push_str(
                "\n(hint: bundling rodio on Linux requires ALSA development headers, e.g. libasound2-dev + pkg-config or alsa-lib)",
            );
        }
        return Err(msg);
    }

    let built_path = extract_cargo_artifact_path(&stdout, mode).ok_or_else(|| {
        format!(
            "cargo succeeded but did not report a scarf-bundle library artifact in {}",
            work_dir.display()
        )
    })?;
    let raw_filename = built_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("invalid artifact filename: {}", built_path.display()))?
        .to_string();
    let raw_data = fs::read(&built_path)
        .map_err(|e| format!("read built library {}: {e}", built_path.display()))?;
    let raw_bytes = raw_data.len() as u64;

    let native_ldflags = if mode == BundleMode::Static {
        parse_native_static_libs(&stderr, &goos)
    } else {
        Vec::new()
    };

    let stage_subdir = stage_subdir_for(&goos, &goarch, mode, is_ios_sim);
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
        out_import_path.as_deref(),
        &opts.runtime_import,
        &opts.lib_name,
        &staged_rel,
        &goos,
        &goarch,
        is_ios_sim,
        mode,
        &native_ldflags,
        &packages,
    );
    let go_filename = if is_ios_sim {
        "scarf_bundle_ios_arm64_sim.go".to_string()
    } else {
        format!("scarf_bundle_{goos}_{goarch}.go")
    };
    let go_file = opts.out_dir.join(go_filename);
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
        mode,
        raw_bytes,
        staged_bytes,
        staged_path,
        go_file,
        native_ldflags,
    })
}

fn validate_target_and_mode(
    target: Option<&str>,
    goos: &str,
    goarch: &str,
    mode: BundleMode,
) -> Result<(), String> {
    if target.is_none() {
        let (host_os, host_arch) = host_go_target();
        if goos != host_os || goarch != host_arch {
            return Err(format!(
                "cross-bundling for {goos}/{goarch} on host {host_os}/{host_arch} requires --target <rust-triple>"
            ));
        }
    }
    if mode == BundleMode::Static && goos == "windows" {
        let is_gnu = target.is_some_and(|t| t.ends_with("-windows-gnu"));
        if !is_gnu {
            return Err(
                "static bundle mode on Windows requires a GNU target (e.g. x86_64-pc-windows-gnu); Go #cgo LDFLAGS does not accept MSVC .lib archives"
                    .to_string(),
            );
        }
    }
    Ok(())
}

fn validate_unique_bridge_modules(crates: &[BundledPackage]) -> Result<(), String> {
    let mut seen: BTreeMap<&str, &BundledPackage> = BTreeMap::new();
    for pkg in crates {
        let Some(mod_name) = pkg.module_name.as_deref() else {
            continue;
        };
        if let Some(prev) = seen.insert(mod_name, pkg) {
            return Err(format!(
                "duplicate scarf bridge module `{mod_name}` in crates `{}` and `{}` (rename one #[scarf::bridge] module and regenerate its Go bindings)",
                prev.crate_name, pkg.crate_name
            ));
        }
    }
    Ok(())
}

fn validate_crate_features(
    crates: &[BundledPackage],
    crate_features: &BTreeMap<String, CrateFeatureConfig>,
) -> Result<(), String> {
    for name in crate_features.keys() {
        if !crates.iter().any(|p| p.crate_name == *name) {
            let known: Vec<&str> = crates.iter().map(|p| p.crate_name.as_str()).collect();
            return Err(format!(
                "--crate-features references unknown crate {name:?} (discovered crates: {})",
                known.join(", ")
            ));
        }
    }
    Ok(())
}

fn host_go_target() -> (&'static str, &'static str) {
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
        None => host_go_target(),
    };
    Ok((
        goos.unwrap_or(default_os).to_string(),
        goarch.unwrap_or(default_arch).to_string(),
    ))
}

fn stage_subdir_for(goos: &str, goarch: &str, mode: BundleMode, is_ios_sim: bool) -> String {
    if is_ios_sim {
        return "ios_arm64_sim".to_string();
    }
    if mode == BundleMode::System && goos == "android" {
        match goarch {
            "arm64" => return "arm64-v8a".to_string(),
            "amd64" => return "x86_64".to_string(),
            _ => {}
        }
    }
    format!("{goos}_{goarch}")
}

fn extract_cargo_artifact_path(stdout: &str, mode: BundleMode) -> Option<PathBuf> {
    let want_exts: &[&str] = match mode {
        BundleMode::Static => &[".a", ".lib"],
        BundleMode::Embed | BundleMode::System => &[".so", ".dylib", ".dll"],
    };
    let mut matched = None;
    for line in stdout.lines() {
        if !line.contains("\"reason\":\"compiler-artifact\"") || !line.contains("scarf-bundle") {
            continue;
        }
        let Some(files) = extract_json_string_array(line, "filenames") else {
            continue;
        };
        for f in files {
            if want_exts.iter().any(|ext| f.ends_with(ext)) {
                matched = Some(PathBuf::from(f));
            }
        }
    }
    matched
}

fn extract_json_string_array(json: &str, key: &str) -> Option<Vec<String>> {
    let needle = format!("\"{key}\":[");
    let start = json.find(&needle)? + needle.len();
    let bytes = json.as_bytes();
    let mut i = start;
    let mut out = Vec::new();
    while i < bytes.len() {
        match bytes[i] {
            b']' => return Some(out),
            b'"' => {
                i += 1;
                let mut s = String::new();
                while i < bytes.len() {
                    match bytes[i] {
                        b'\\' if i + 1 < bytes.len() => {
                            i += 1;
                            match bytes[i] {
                                b'"' => s.push('"'),
                                b'\\' => s.push('\\'),
                                b'/' => s.push('/'),
                                b'n' => s.push('\n'),
                                b'r' => s.push('\r'),
                                b't' => s.push('\t'),
                                other => s.push(other as char),
                            }
                            i += 1;
                        }
                        b'"' => {
                            i += 1;
                            break;
                        }
                        b => {
                            s.push(b as char);
                            i += 1;
                        }
                    }
                }
                out.push(s);
            }
            _ => i += 1,
        }
    }
    None
}

/// Parses `note: native-static-libs: ...` emitted by `rustc
/// --print=native-static-libs` and returns safe, deduplicated linker flags
/// accepted by Go `#cgo LDFLAGS`.
pub fn parse_native_static_libs(stderr: &str, goos: &str) -> Vec<String> {
    let mut raw_tokens: Vec<&str> = Vec::new();
    for line in stderr.lines() {
        if let Some((_, rest)) = line.split_once("native-static-libs:") {
            raw_tokens.extend(rest.split_whitespace());
        }
    }

    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut i = 0;
    while i < raw_tokens.len() {
        let tok = raw_tokens[i];
        if tok == "-framework" && i + 1 < raw_tokens.len() {
            let fw = raw_tokens[i + 1];
            if is_safe_flag_arg(fw) {
                let pair = format!("-framework {fw}");
                if seen.insert(pair.clone()) {
                    out.push(pair);
                }
            }
            i += 2;
            continue;
        }
        if tok == "-pthread" {
            if goos != "android" && seen.insert(tok.to_string()) {
                out.push(tok.to_string());
            }
            i += 1;
            continue;
        }
        if let Some(lib) = tok.strip_prefix("-l") {
            let skip = lib.is_empty()
                || !is_safe_flag_arg(lib)
                || matches!(lib, "c" | "System" | "gcc_s" | "unwind")
                || (goos == "android" && lib == "pthread");
            if !skip && seen.insert(tok.to_string()) {
                out.push(tok.to_string());
            }
        }
        i += 1;
    }

    match goos {
        "darwin" | "ios" => {
            if seen.insert("-lm".to_string()) {
                out.push("-lm".to_string());
            }
        }
        "linux" | "android" => {
            for f in ["-lm", "-ldl"] {
                if seen.insert(f.to_string()) {
                    out.push(f.to_string());
                }
            }
        }
        _ => {}
    }
    out
}

fn is_safe_flag_arg(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && !s.starts_with('@')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+'))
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
    fn parses_cargo_artifact_and_native_static_libs() {
        let json = r#"{"reason":"compiler-artifact","package_id":"path+file:///tmp/w#scarf-bundle@0.1.0","filenames":["/custom/target/release/libscarf_bundle.a"]}"#;
        assert_eq!(
            extract_cargo_artifact_path(json, BundleMode::Static),
            Some(PathBuf::from("/custom/target/release/libscarf_bundle.a"))
        );

        let stderr = "note: Link against the following native artifacts when linking against this static library.\nnote: native-static-libs: -framework Security -lz -lSystem -lc -lm\n";
        let flags = parse_native_static_libs(stderr, "ios");
        assert_eq!(flags, vec!["-framework Security", "-lz", "-lm"]);
    }

    #[test]
    fn validates_duplicate_modules_and_cross_targets() {
        let dup = vec![
            BundledPackage {
                import_path: "example.com/a".to_string(),
                crate_name: "crate-a".to_string(),
                lib_ident: "crate_a".to_string(),
                module_name: Some("demo".to_string()),
                crate_dir: PathBuf::from("/tmp/a"),
            },
            BundledPackage {
                import_path: "example.com/b".to_string(),
                crate_name: "crate-b".to_string(),
                lib_ident: "crate_b".to_string(),
                module_name: Some("demo".to_string()),
                crate_dir: PathBuf::from("/tmp/b"),
            },
        ];
        assert!(validate_unique_bridge_modules(&dup).is_err());
        assert!(validate_target_and_mode(None, "android", "arm64", BundleMode::System).is_err());
        assert!(
            validate_target_and_mode(
                Some("x86_64-pc-windows-msvc"),
                "windows",
                "amd64",
                BundleMode::Static
            )
            .is_err()
        );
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
            stage_subdir_for("android", "arm64", BundleMode::System, false),
            "arm64-v8a"
        );
        assert_eq!(
            stage_subdir_for("android", "amd64", BundleMode::System, false),
            "x86_64"
        );
        assert_eq!(
            stage_subdir_for("ios", "arm64", BundleMode::Static, true),
            "ios_arm64_sim"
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
            "lyon",
            Some("github.com/zerocgo/lyon"),
            DEFAULT_RUNTIME_IMPORT,
            "scarf_bundle",
            "scarf_bundle_libs/linux_amd64/libscarf_bundle.so.gz",
            "linux",
            "amd64",
            false,
            BundleMode::Embed,
            &[],
            &pkgs,
        );
        assert!(go.contains("//go:build linux && !android && amd64 && scarf_noembed"));
        assert!(!go.contains("\"github.com/zerocgo/lyon\""));
        assert!(go.contains("\tSetDefaultOptions(opt)"));
        assert!(go.contains("scarfpkg0.SetDefaultOptions(opt)"));

        let ios_dev = generate_bundle_go(
            "main",
            Some("example.com/app"),
            DEFAULT_RUNTIME_IMPORT,
            "scarf_bundle",
            "scarf_bundle_libs/ios_arm64/libscarf_bundle.a",
            "ios",
            "arm64",
            false,
            BundleMode::Static,
            &["-framework Security".to_string(), "-lm".to_string()],
            &pkgs,
        );
        assert!(ios_dev.contains("//go:build cgo && ios && arm64 && !ios_sim\n"));
        assert!(ios_dev.contains(
            "#cgo LDFLAGS: ${SRCDIR}/scarf_bundle_libs/ios_arm64/libscarf_bundle.a -framework Security -lm"
        ));
        assert!(ios_dev.contains("scarf.WithStaticLookup(scarfBundleLookupAddr())"));

        let ios_sim = generate_bundle_go(
            "main",
            Some("example.com/app"),
            DEFAULT_RUNTIME_IMPORT,
            "scarf_bundle",
            "scarf_bundle_libs/ios_arm64_sim/libscarf_bundle.a",
            "ios",
            "arm64",
            true,
            BundleMode::Static,
            &["-lm".to_string()],
            &pkgs,
        );
        assert!(ios_sim.contains("//go:build cgo && ios && arm64 && ios_sim\n"));

        let android_go = generate_bundle_go(
            "main",
            Some("example.com/app"),
            DEFAULT_RUNTIME_IMPORT,
            "scarf_bundle",
            "scarf_bundle_libs/arm64-v8a/libscarf_bundle.so",
            "android",
            "arm64",
            false,
            BundleMode::System,
            &[],
            &pkgs,
        );
        assert!(android_go.contains("//go:build android && arm64\n"));
        assert!(!android_go.contains("//go:embed"));
        assert!(android_go.contains("opt := scarf.WithSystemLib(\"scarf_bundle\")"));

        let lib_rs = render_bundle_lib_rs(&pkgs, BundleMode::Static);
        assert!(lib_rs.contains("__scarf_lyon_lookup"));
        assert!(lib_rs.contains("__scarf_resvg_lookup"));
        assert!(lib_rs.contains("pub unsafe extern \"C\" fn __scarf_bundle_lookup"));

        let mut feats = BTreeMap::new();
        let (k1, v1) = parse_crate_feature_spec("zerocgo-resvg=no-default,svgz").unwrap();
        let (k2, v2) = parse_crate_feature_spec("zerocgo-lyon=svg").unwrap();
        feats.insert(k1, v1);
        feats.insert(k2, v2);
        let static_toml =
            render_bundle_cargo_toml("scarf_bundle", &pkgs, &feats, BundleMode::Static);
        assert!(static_toml.contains("crate-type = [\"staticlib\"]"));
        assert!(static_toml.contains("strip = \"debuginfo\""));
        assert!(
            static_toml.contains("zerocgo-resvg = { path = \"/tmp/resvg/rust/native\", default-features = false, features = [\"svgz\"] }"),
            "{static_toml}"
        );
        assert!(
            static_toml.contains(
                "zerocgo-lyon = { path = \"/tmp/lyon/rust/native\", features = [\"svg\"] }"
            ),
            "{static_toml}"
        );
        assert!(validate_crate_features(&pkgs, &feats).is_ok());

        let mut bad_feats = BTreeMap::new();
        let (bk, bv) = parse_crate_feature_spec("zerocgo-missing=no-default").unwrap();
        bad_feats.insert(bk, bv);
        assert!(validate_crate_features(&pkgs, &bad_feats).is_err());
        assert!(parse_crate_feature_spec("missing-equals").is_err());
    }
}
