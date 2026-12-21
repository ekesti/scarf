use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use scarf_schema::PROTOCOL_VERSION;

use super::{BundledPackage, CrateMeta};

pub fn detect_crate_meta(input: &Path, out_dir: &Path) -> Option<CrateMeta> {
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
    cgo_enabled: bool,
) -> Result<Vec<BundledPackage>, String> {
    let mut cmd = Command::new("go");
    cmd.current_dir(dir)
        .env("GOOS", goos)
        .env("GOARCH", goarch)
        .env("CGO_ENABLED", if cgo_enabled { "1" } else { "0" })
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
    if module_name.is_none() {
        module_name = detect_crate_bridge_module(&crate_dir);
    }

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

fn detect_crate_bridge_module(crate_dir: &Path) -> Option<String> {
    let lib_rs = crate_dir.join("src").join("lib.rs");
    let src = fs::read_to_string(lib_rs).ok()?;
    scarf_schema::parse::parse_source_file(&src)
        .ok()
        .map(|s| s.module_name)
}

pub fn resolve_extra_crates(paths: &[PathBuf]) -> Result<Vec<BundledPackage>, String> {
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
        let module_name = detect_crate_bridge_module(&crate_dir);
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

pub fn infer_go_package_info(
    out_dir: &Path,
    goos: &str,
    goarch: &str,
    cgo_enabled: bool,
) -> Option<(String, String)> {
    let output = Command::new("go")
        .current_dir(out_dir)
        .env("GOOS", goos)
        .env("GOARCH", goarch)
        .env("CGO_ENABLED", if cgo_enabled { "1" } else { "0" })
        .args(["list", "-f", "{{.Name}}\t{{.ImportPath}}", "."])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&output.stdout);
    let (name, import_path) = line.trim().split_once('\t')?;
    if name.is_empty() {
        return None;
    }
    Some((name.to_string(), import_path.to_string()))
}
