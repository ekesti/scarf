pub mod bundle;
mod go;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

pub const DEFAULT_RUNTIME_IMPORT: &str = "github.com/ekesti/scarf";

pub(crate) fn format_runtime_import(runtime_import: &str) -> String {
    if runtime_import == "scarf" || runtime_import.ends_with("/scarf") {
        format!("{runtime_import:?}")
    } else {
        format!("scarf {runtime_import:?}")
    }
}

/// Configuration for generating Go bindings from a `#[scarf::bridge]` Rust
/// file.
#[derive(Clone, Debug)]
pub struct GenerateOptions {
    pub input: PathBuf,
    pub out_dir: PathBuf,
    pub pkg: String,
    pub lib_name: String,
    /// Optional bridge module name when `input` contains multiple
    /// `#[scarf::bridge]` modules.
    pub module: Option<String>,
    /// Optional relative directory under `out_dir` containing per-platform
    /// shared libraries (`<embed_dir>/<os>_<arch>/<lib>`). When set, writes
    /// 6 build-tagged `<pkg>_embed_<os>_<arch>.go` files that register embedded
    /// bytes via `SetDefaultOptions(scarf.WithEmbedded(...))`.
    pub embed_dir: Option<String>,
    /// When true (with `embed_dir`), embed gzip-compressed `<lib>.gz` files
    /// instead of raw binaries; `scarf` decompresses them on demand.
    pub embed_gzip: bool,
    pub runtime_import: String,
    pub gofmt: bool,
}

impl GenerateOptions {
    pub fn new(
        input: impl Into<PathBuf>,
        out_dir: impl Into<PathBuf>,
        pkg: impl Into<String>,
    ) -> Self {
        let pkg = pkg.into();
        let lib_name = pkg.clone();
        Self {
            input: input.into(),
            out_dir: out_dir.into(),
            pkg,
            lib_name,
            module: None,
            embed_dir: None,
            embed_gzip: false,
            runtime_import: DEFAULT_RUNTIME_IMPORT.to_string(),
            gofmt: true,
        }
    }
}

/// Parses a Rust source file containing `#[scarf::bridge]` and writes
/// `<pkg>_gen.go`, `<pkg>_abi_test.go`, and (when `embed_dir` is set)
/// per-platform `<pkg>_embed_<os>_<arch>.go` files into `opts.out_dir`.
pub fn generate(opts: &GenerateOptions) -> Result<(), String> {
    let src = fs::read_to_string(&opts.input)
        .map_err(|e| format!("read {}: {e}", opts.input.display()))?;
    let schema = scarf_schema::parse::parse_source_file_module(&src, opts.module.as_deref())
        .map_err(|e| format!("parse schema {}: {e}", opts.input.display()))?;
    go::validate_go_names(&schema)?;
    let embed_dir = opts
        .embed_dir
        .as_deref()
        .map(go::normalize_embed_dir)
        .transpose()?;

    fs::create_dir_all(&opts.out_dir)
        .map_err(|e| format!("create {}: {e}", opts.out_dir.display()))?;

    let crate_meta = bundle::detect_crate_meta(&opts.input, &opts.out_dir);
    let bindings_code = go::generate_bindings(
        &schema,
        &opts.pkg,
        &opts.lib_name,
        &opts.runtime_import,
        crate_meta.as_ref(),
    );
    let abi_test_code =
        go::generate_abi_test(&schema, &opts.pkg, &opts.lib_name, &opts.runtime_import);

    let gen_path = opts.out_dir.join(format!("{}_gen.go", opts.pkg));
    let test_path = opts.out_dir.join(format!("{}_abi_test.go", opts.pkg));

    fs::write(&gen_path, bindings_code)
        .map_err(|e| format!("write {}: {e}", gen_path.display()))?;
    fs::write(&test_path, abi_test_code)
        .map_err(|e| format!("write {}: {e}", test_path.display()))?;

    let mut written = vec![gen_path, test_path];

    if let Some(dir) = embed_dir {
        for (os, arch) in go::EMBED_TARGETS {
            let embed_code = go::generate_embed_file(
                &schema.module_name,
                &opts.pkg,
                &opts.lib_name,
                &opts.runtime_import,
                &dir,
                os,
                arch,
                opts.embed_gzip,
            );
            let embed_path = opts
                .out_dir
                .join(format!("{}_embed_{os}_{arch}.go", opts.pkg));
            fs::write(&embed_path, embed_code)
                .map_err(|e| format!("write {}: {e}", embed_path.display()))?;
            written.push(embed_path);
        }
    }

    if opts.gofmt {
        let status = Command::new("gofmt").arg("-w").args(&written).status();
        match status {
            Ok(s) if s.success() => {}
            Ok(s) => return Err(format!("gofmt exited with status {s}")),
            Err(e) => return Err(format!("failed to invoke gofmt: {e}")),
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::go::{EMBED_TARGETS, generate_embed_file, normalize_embed_dir};

    #[test]
    fn normalize_embed_dir_validates_paths() {
        assert_eq!(normalize_embed_dir("libs/").unwrap(), "libs");
        assert_eq!(
            normalize_embed_dir("assets/native").unwrap(),
            "assets/native"
        );
        assert!(normalize_embed_dir("").is_err());
        assert!(normalize_embed_dir("/abs/libs").is_err());
        assert!(normalize_embed_dir("../libs").is_err());
        assert!(normalize_embed_dir("libs\\sub").is_err());
    }

    #[test]
    fn embed_file_generation_matches_platform_names() {
        assert_eq!(EMBED_TARGETS.len(), 6);
        let linux = generate_embed_file(
            "math",
            "math",
            "mylib",
            "github.com/ekesti/scarf",
            "libs",
            "linux",
            "amd64",
            false,
        );
        assert!(linux.contains("//go:build linux && !android && amd64 && !scarf_noembed"));
        assert!(linux.contains("//go:embed libs/linux_amd64/libmylib.so"));
        assert!(linux.contains("SetDefaultOptions(scarf.WithEmbedded(embeddedLib))"));

        let linux_gz = generate_embed_file(
            "math",
            "math",
            "mylib",
            "github.com/ekesti/scarf",
            "libs",
            "linux",
            "amd64",
            true,
        );
        assert!(linux_gz.contains("//go:build linux && !android && amd64 && !scarf_noembed"));
        assert!(linux_gz.contains("//go:embed libs/linux_amd64/libmylib.so.gz"));

        let mac = generate_embed_file(
            "math",
            "math",
            "mylib",
            "github.com/ekesti/scarf",
            "libs",
            "darwin",
            "arm64",
            false,
        );
        assert!(mac.contains("//go:build darwin && !ios && arm64 && !scarf_noembed"));
        assert!(mac.contains("//go:embed libs/darwin_arm64/libmylib.dylib"));

        let win = generate_embed_file(
            "math",
            "math",
            "mylib",
            "github.com/ekesti/scarf",
            "libs",
            "windows",
            "amd64",
            true,
        );
        assert!(win.contains("//go:embed libs/windows_amd64/mylib.dll.gz"));
    }

    #[test]
    fn option_compound_fields_parenthesize_deref_for_wire_encode() {
        let src = r#"
#[scarf::bridge]
pub mod layout {
    #[scarf(pod)]
    pub struct Size { pub w: f32, pub h: f32 }

    #[scarf(export)]
    pub enum Align { Start, Center, End }

    #[scarf(record)]
    pub struct Style {
        pub align: Option<Align>,
        pub size: Option<Size>,
        pub nested: Option<Option<Align>>,
    }

    #[scarf(export)]
    pub fn apply(style: Style) -> Style { style }
}
"#;
        let schema = scarf_schema::parse::parse_source_file(src).unwrap();
        let code = super::go::generate_bindings(
            &schema,
            "layout",
            "layout",
            super::DEFAULT_RUNTIME_IMPORT,
            None,
        );
        assert!(code.contains("(*v.Align).wireEncode(w)"), "{code}");
        assert!(code.contains("(*v.Size).wireEncode(w)"), "{code}");
        assert!(code.contains("(**v.Nested).wireEncode(w)"), "{code}");
        assert!(!code.contains("*v.Align.wireEncode(w)"), "{code}");
        assert!(code.contains("type Align uint32"), "{code}");
        assert!(code.contains("AlignStart Align = 0"), "{code}");
        assert!(code.contains("func (v Align) String() string"), "{code}");
    }

    #[test]
    fn zero_arg_callback_omits_unused_wire_reader_and_reserved_names_rejected() {
        let cb_src = r#"
#[scarf::bridge]
pub mod cbmod {
    #[scarf(callback)]
    pub trait Done {
        fn on_complete(&self);
    }

    #[scarf(export)]
    pub fn run(cb: &dyn Done) { cb.on_complete(); }
}
"#;
        let schema = scarf_schema::parse::parse_source_file(cb_src).unwrap();
        let code = super::go::generate_bindings(
            &schema,
            "cbmod",
            "cbmod",
            super::DEFAULT_RUNTIME_IMPORT,
            None,
        );
        assert!(
            !code.contains("r := scarf.NewWireReader(req)"),
            "zero-arg callback must not emit unused wire reader:\n{code}"
        );

        let bad_src = r#"
#[scarf::bridge]
pub mod badmod {
    #[scarf(export)]
    pub fn open(path: &str) -> bool { !path.is_empty() }
}
"#;
        let bad_schema = scarf_schema::parse::parse_source_file(bad_src).unwrap();
        assert!(super::go::validate_go_names(&bad_schema).is_err());
    }
}
