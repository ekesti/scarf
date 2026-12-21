use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use minijinja::syntax::SyntaxConfig;
use minijinja::{Environment, UndefinedBehavior, context};

use super::{DEFAULT_RUNTIME_IMPORT, GenerateOptions, generate};

const TEMPLATES: &[(&str, &str)] = &[
    ("gitignore", include_str!("templates/gitignore.tmpl")),
    ("go.mod", include_str!("templates/go.mod.tmpl")),
    ("Cargo.toml", include_str!("templates/Cargo.toml.tmpl")),
    ("lib.rs", include_str!("templates/lib.rs.tmpl")),
    (
        "bridge_test.go",
        include_str!("templates/bridge_test.go.tmpl"),
    ),
    ("main.go", include_str!("templates/main.go.tmpl")),
    ("Justfile", include_str!("templates/Justfile.tmpl")),
    ("ci.yml", include_str!("templates/ci.yml.tmpl")),
    ("release.yml", include_str!("templates/release.yml.tmpl")),
    ("README.md", include_str!("templates/README.md.tmpl")),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectKind {
    Lib,
    App,
}

#[derive(Clone, Debug)]
pub struct ScaffoldOptions {
    pub out_dir: PathBuf,
    pub module: String,
    pub pkg: String,
    pub crate_name: String,
    pub kind: ProjectKind,
    pub with_async: bool,
    pub with_justfile: bool,
    pub with_ci: bool,
    pub with_release: bool,
    pub runtime_import: String,
    pub force: bool,
    pub gofmt: bool,
}

impl ScaffoldOptions {
    pub fn new(
        out_dir: impl Into<PathBuf>,
        module: impl Into<String>,
        pkg: impl Into<String>,
        crate_name: impl Into<String>,
    ) -> Self {
        Self {
            out_dir: out_dir.into(),
            module: module.into(),
            pkg: pkg.into(),
            crate_name: crate_name.into(),
            kind: ProjectKind::Lib,
            with_async: false,
            with_justfile: true,
            with_ci: true,
            with_release: true,
            runtime_import: DEFAULT_RUNTIME_IMPORT.to_string(),
            force: false,
            gofmt: true,
        }
    }

    pub fn lib_name(&self) -> String {
        self.crate_name.replace('-', "_")
    }
}

#[derive(Clone, Debug)]
pub struct ScaffoldResult {
    pub files: Vec<PathBuf>,
}

pub fn default_pkg_name(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if ch == '_' && !out.is_empty() {
            out.push('_');
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() || !out.as_bytes()[0].is_ascii_alphabetic() || is_reserved_ident(&out) {
        format!("pkg_{out}")
    } else {
        out
    }
}

pub fn default_crate_name(raw: &str) -> String {
    let mut out = String::new();
    let mut last_sep = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_sep = false;
        } else if (ch == '-' || ch == '_' || ch == ' ') && !out.is_empty() && !last_sep {
            out.push('-');
            last_sep = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() || !out.as_bytes()[0].is_ascii_alphabetic() {
        format!("scarf-{out}")
    } else {
        out
    }
}

pub fn validate_pkg_name(pkg: &str) -> Result<(), String> {
    if pkg.is_empty() {
        return Err("Go package name must not be empty".to_string());
    }
    let bytes = pkg.as_bytes();
    if !bytes[0].is_ascii_lowercase() {
        return Err(format!(
            "Go package name {pkg:?} must start with a lowercase ASCII letter"
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
    {
        return Err(format!(
            "Go package name {pkg:?} may only contain lowercase letters, digits, and '_'"
        ));
    }
    if is_reserved_ident(pkg) {
        return Err(format!(
            "Go package name {pkg:?} is a reserved Go or Rust keyword"
        ));
    }
    Ok(())
}

pub fn validate_crate_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("Cargo crate name must not be empty".to_string());
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_alphabetic() {
        return Err(format!(
            "Cargo crate name {name:?} must start with an ASCII letter"
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
    {
        return Err(format!(
            "Cargo crate name {name:?} may only contain ASCII letters, digits, '-', and '_'"
        ));
    }
    Ok(())
}

fn is_reserved_ident(s: &str) -> bool {
    matches!(
        s,
        "break"
            | "case"
            | "chan"
            | "const"
            | "continue"
            | "crate"
            | "default"
            | "defer"
            | "else"
            | "enum"
            | "extern"
            | "fallthrough"
            | "false"
            | "fn"
            | "for"
            | "func"
            | "go"
            | "goto"
            | "if"
            | "impl"
            | "import"
            | "in"
            | "interface"
            | "let"
            | "loop"
            | "main"
            | "map"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "package"
            | "pub"
            | "range"
            | "ref"
            | "return"
            | "select"
            | "self"
            | "static"
            | "struct"
            | "super"
            | "switch"
            | "trait"
            | "true"
            | "type"
            | "unsafe"
            | "use"
            | "var"
            | "where"
            | "while"
            | "async"
            | "await"
            | "dyn"
            | "gen"
    )
}

fn template_env() -> Environment<'static> {
    let mut env = Environment::new();
    env.set_syntax(
        SyntaxConfig::builder()
            .block_delimiters("<%", "%>")
            .variable_delimiters("<<", ">>")
            .comment_delimiters("<#", "#>")
            .keep_trailing_newline(true)
            .build()
            .unwrap(),
    );
    env.set_undefined_behavior(UndefinedBehavior::Strict);
    for &(name, src) in TEMPLATES {
        env.add_template(name, src).unwrap();
    }
    env
}

pub fn scaffold(opts: &ScaffoldOptions) -> Result<ScaffoldResult, String> {
    validate_pkg_name(&opts.pkg)?;
    validate_crate_name(&opts.crate_name)?;
    let module = opts.module.trim();
    if module.is_empty() || module.chars().any(char::is_whitespace) {
        return Err(format!("invalid Go module path: {:?}", opts.module));
    }

    check_target_dir(&opts.out_dir, opts.force)?;
    fs::create_dir_all(&opts.out_dir)
        .map_err(|e| format!("create {}: {e}", opts.out_dir.display()))?;

    let lib_name = opts.lib_name();
    let is_app = opts.kind == ProjectKind::App;
    let go_out_rel = if is_app {
        format!("internal/{}", opts.pkg)
    } else {
        ".".to_string()
    };
    let scarf_ver = env!("CARGO_PKG_VERSION");

    let env = template_env();
    let ctx = context! {
        module => module,
        pkg => &opts.pkg,
        pascal => to_pascal(&opts.pkg),
        crate_name => &opts.crate_name,
        lib_name => &lib_name,
        go_out => &go_out_rel,
        go_version => detect_go_version(),
        scarf_version => scarf_ver,
        scarf_req => cargo_version_req(scarf_ver),
        runtime_import => &opts.runtime_import,
        runtime_import_stmt => super::format_runtime_import(&opts.runtime_import),
        is_app => is_app,
        with_async => opts.with_async,
        with_justfile => opts.with_justfile,
        with_release => opts.with_release,
    };

    let test_rel = if is_app {
        format!("internal/{0}/{0}_test.go", opts.pkg)
    } else {
        format!("{}_test.go", opts.pkg)
    };

    let mut plan: Vec<(&str, String, bool)> = vec![
        ("gitignore", ".gitignore".into(), false),
        ("go.mod", "go.mod".into(), false),
        ("Cargo.toml", "rust/Cargo.toml".into(), false),
        ("lib.rs", "rust/src/lib.rs".into(), false),
        ("bridge_test.go", test_rel, true),
    ];
    if is_app {
        plan.push(("main.go", "main.go".into(), true));
    }
    if opts.with_justfile {
        plan.push(("Justfile", "Justfile".into(), false));
    }
    if opts.with_ci {
        plan.push(("ci.yml", ".github/workflows/ci.yml".into(), false));
    }
    if opts.with_release {
        plan.push(("release.yml", ".github/workflows/release.yml".into(), false));
    }
    plan.push(("README.md", "README.md".into(), false));

    let mut written = Vec::with_capacity(plan.len() + 2);
    let mut go_files_to_fmt = Vec::new();
    for (tmpl_name, rel, is_go) in plan {
        let rendered = env
            .get_template(tmpl_name)
            .unwrap()
            .render(&ctx)
            .map_err(|e| format!("render template {tmpl_name}: {e}"))?;
        let full = opts.out_dir.join(&rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        fs::write(&full, rendered).map_err(|e| format!("write {}: {e}", full.display()))?;
        if is_go {
            go_files_to_fmt.push(full);
        }
        written.push(PathBuf::from(rel));
    }

    let can_gofmt = opts.gofmt && has_gofmt();
    generate(&GenerateOptions {
        input: opts.out_dir.join("rust/src/lib.rs"),
        out_dir: opts.out_dir.join(&go_out_rel),
        pkg: opts.pkg.clone(),
        lib_name,
        module: None,
        embed_dir: None,
        embed_gzip: false,
        runtime_import: opts.runtime_import.clone(),
        gofmt: can_gofmt,
    })?;

    for suffix in ["gen.go", "abi_test.go"] {
        let rel = if is_app {
            format!("internal/{0}/{0}_{suffix}", opts.pkg)
        } else {
            format!("{}_{suffix}", opts.pkg)
        };
        written.push(PathBuf::from(rel));
    }

    if can_gofmt && !go_files_to_fmt.is_empty() {
        let _ = Command::new("gofmt")
            .arg("-w")
            .args(&go_files_to_fmt)
            .status();
    }

    Ok(ScaffoldResult { files: written })
}

fn check_target_dir(dir: &Path, force: bool) -> Result<(), String> {
    if !dir.exists() {
        return Ok(());
    }
    if !dir.is_dir() {
        return Err(format!("{} exists and is not a directory", dir.display()));
    }
    if force {
        return Ok(());
    }
    let mut entries = fs::read_dir(dir).map_err(|e| format!("read {}: {e}", dir.display()))?;
    while let Some(entry) = entries.next().transpose().map_err(|e| e.to_string())? {
        if entry.file_name() == ".git" {
            continue;
        }
        return Err(format!(
            "target directory {} is not empty (pass --force to overwrite)",
            dir.display()
        ));
    }
    Ok(())
}

fn has_gofmt() -> bool {
    Command::new("gofmt").arg("-h").output().is_ok()
}

fn detect_go_version() -> String {
    if let Ok(out) = Command::new("go").args(["env", "GOVERSION"]).output()
        && out.status.success()
    {
        let raw = String::from_utf8_lossy(&out.stdout);
        let ver = raw.trim().strip_prefix("go").unwrap_or(raw.trim());
        if !ver.is_empty() && ver.as_bytes()[0].is_ascii_digit() {
            return ver.to_string();
        }
    }

    "1.24".to_string()
}

fn cargo_version_req(version: &str) -> String {
    let mut parts = version.split('.');
    match (parts.next(), parts.next()) {
        (Some(maj), Some(min)) => format!("{maj}.{min}"),
        _ => version.to_string(),
    }
}

fn to_pascal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for part in s.split('_').filter(|p| !p.is_empty()) {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        ProjectKind, ScaffoldOptions, default_crate_name, default_pkg_name, scaffold,
        validate_crate_name, validate_pkg_name,
    };

    fn unique_tmp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "scarf-scaffold-{tag}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn derives_and_validates_names() {
        assert_eq!(default_pkg_name("my-calc"), "mycalc");
        assert_eq!(default_pkg_name("My_Lib"), "my_lib");
        assert_eq!(default_pkg_name("type"), "pkg_type");
        assert_eq!(default_crate_name("My_Lib"), "my-lib");
        assert_eq!(default_crate_name("calc"), "calc");

        assert!(validate_pkg_name("calc").is_ok());
        assert!(validate_pkg_name("my_calc2").is_ok());
        assert!(validate_pkg_name("MyCalc").is_err());
        assert!(validate_pkg_name("my-calc").is_err());
        assert!(validate_pkg_name("type").is_err());
        assert!(validate_crate_name("my-calc").is_ok());
        assert!(validate_crate_name("123bad").is_err());
    }

    #[test]
    fn scaffolds_library_template_with_generated_bindings() {
        let dir = unique_tmp_dir("lib");
        let mut opts = ScaffoldOptions::new(&dir, "github.com/acme/my-calc", "mycalc", "my-calc");
        opts.gofmt = false;

        let res = scaffold(&opts).expect("scaffold lib");
        assert!(
            res.files
                .iter()
                .any(|p| p == std::path::Path::new("mycalc_gen.go"))
        );
        assert!(dir.join("mycalc_abi_test.go").exists());
        assert!(dir.join("mycalc_test.go").exists());
        assert!(dir.join("Justfile").exists());
        assert!(dir.join(".github/workflows/ci.yml").exists());
        assert!(dir.join(".github/workflows/release.yml").exists());

        let generated = std::fs::read_to_string(dir.join("mycalc_gen.go")).unwrap();
        assert!(
            generated.contains("//scarf:crate name=my-calc path=rust"),
            "{generated}"
        );
        assert!(
            generated.contains("func (l *Library) DotSum("),
            "{generated}"
        );
        assert!(
            generated.contains("func (l *Library) CountUp(n uint32) iter.Seq[uint32]"),
            "{generated}"
        );

        let rel = std::fs::read_to_string(dir.join(".github/workflows/release.yml")).unwrap();
        assert!(rel.contains("x86_64-unknown-linux-gnu"));
        assert!(rel.contains("aarch64-pc-windows-msvc"));
        assert!(rel.contains("--embed-dir libs --embed-gzip"));

        assert!(scaffold(&opts).is_err());
        opts.force = true;
        assert!(scaffold(&opts).is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scaffolds_app_template_with_async_and_custom_toggles() {
        let dir = unique_tmp_dir("app");
        let mut opts = ScaffoldOptions::new(&dir, "github.com/acme/demo-app", "core", "demo-core");
        opts.kind = ProjectKind::App;
        opts.with_async = true;
        opts.with_justfile = false;
        opts.with_ci = false;
        opts.with_release = false;
        opts.gofmt = false;

        scaffold(&opts).expect("scaffold app");
        assert!(dir.join("main.go").exists());
        assert!(dir.join("internal/core/core_gen.go").exists());
        assert!(dir.join("internal/core/core_test.go").exists());
        assert!(!dir.join("Justfile").exists());
        assert!(!dir.join(".github/workflows/ci.yml").exists());
        assert!(!dir.join(".github/workflows/release.yml").exists());

        let generated = std::fs::read_to_string(dir.join("internal/core/core_gen.go")).unwrap();
        assert!(generated.contains("package core"), "{generated}");
        assert!(
            generated.contains("func (l *Library) DelayedDouble(ctx context.Context"),
            "{generated}"
        );
        assert!(
            generated.contains("func (l *Library) StreamTicks(ctx context.Context"),
            "{generated}"
        );

        let cargo = std::fs::read_to_string(dir.join("rust/Cargo.toml")).unwrap();
        assert!(cargo.contains("features = [\"tokio\"]"), "{cargo}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
