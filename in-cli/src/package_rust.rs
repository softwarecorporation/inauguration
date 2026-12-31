//! Rust crates that a package in `.in` or `.inx` depends on.
//!
//! Cargo fetches the crates that the `inauguration.package` of a package names
//! with `kind: rust`, and compiles them into one static library, so that they
//! share one Rust runtime. `in build` compiles the program of the package to an
//! object for the same target, links the two with `cc`, and an `extern c fn` of
//! the program calls a function that a crate exports with a C interface.

use crate::core_ir::{Decl, Typ, UnifiedModule};
use crate::native_emit::NativeLinkage;
use crate::owned_compile::{OwnedCompileRequest, OwnedEmit};
use crate::package_manifest::{
    PackageDependency, PackageManifest, PackageRoot, discover_package_root, load_package_manifest,
};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

mod boot;

/// The folder of a package where Cargo and the linker write.
const BUILD_DIR: &str = ".build/rust";
const BOOT_TARGET: &str = "x86_64-unknown-none";

pub(crate) fn is_package_source(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("in"))
        || crate::compiler::inx::is_inx(path)
}

/// True when the package that holds `source` depends on a crate of Rust. The
/// dependencies are not checked here: a program that depends on one is refused
/// before it runs in the hosted JIT, which has no crate to call.
pub fn depends_on_rust(source: &Path) -> bool {
    let directory = source.is_dir();
    if !directory && !is_package_source(source) {
        return false;
    }
    discover_package_root(source).is_some_and(|root| {
        if directory && root.root != source {
            return false;
        }
        load_package_manifest(&root.manifest_path).is_ok_and(|manifest| {
            // A directory may have no source at its top level, or only an
            // unrelated Rust file. Follow its own entry, as `in build` does.
            if directory
                && !manifest.entry.as_ref().is_some_and(|entry| {
                    let path = source.join(entry);
                    is_package_source(&path) && path.is_file()
                })
            {
                return false;
            }
            manifest
                .dependencies
                .values()
                .any(PackageDependency::is_rust)
        })
    })
}

/// A C function that the program declares. `params` and `ret` are its
/// signature in the program, to compare with the export of a crate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternDeclaration {
    name: String,
    params: Vec<Typ>,
    ret: Typ,
}

/// The declarations of a program that links its Rust dependencies. A
/// declaration that names an export of a dependency is checked against it.
pub(crate) fn extern_declarations(module: &UnifiedModule) -> Vec<ExternDeclaration> {
    let mut declarations: Vec<ExternDeclaration> = Vec::new();
    for decl in &module.decls {
        let Decl::Function {
            name,
            params,
            ret,
            body,
            ..
        } = decl
        else {
            continue;
        };
        if body.is_empty()
            && !declarations
                .iter()
                .any(|declaration| declaration.name == *name)
        {
            declarations.push(ExternDeclaration {
                name: name.clone(),
                params: params.iter().map(|(_, typ)| typ.clone()).collect(),
                ret: ret.clone(),
            });
        }
    }
    declarations
}

/// Why Cargo could not build the dependencies of a package. `diagnostics` is
/// what Cargo wrote to standard error.
pub(crate) struct Unbuilt {
    pub message: String,
    pub diagnostics: String,
}

impl From<String> for Unbuilt {
    fn from(message: String) -> Self {
        Self {
            message,
            diagnostics: String::new(),
        }
    }
}

/// The largest number of parameters a statement names. A binding with more
/// parameters is left to the linker, as before.
const STATED_PARAMETERS: usize = 16;

/// What the generated library needs to state a binding. An `Int` argument
/// holds an address as well as a whole number, so an export may take a raw
/// pointer for it. An export may return a 32-bit value, which the machine
/// reports as a whole number without a sign.
const STATEMENTS: &str = r#"trait InArgument {}
impl InArgument for i64 {}
impl InArgument for u64 {}
impl InArgument for isize {}
impl InArgument for usize {}
impl<T> InArgument for *const T {}
impl<T> InArgument for *mut T {}
trait InResult {}
impl InResult for i64 {}
impl InResult for u64 {}
impl InResult for isize {}
impl InResult for usize {}
impl InResult for u32 {}
impl InResult for () {}
macro_rules! in_stated {
    ($name:ident, $abi:literal, [$($parameter:ident),*] $result:ident) => {
        const fn $name<$($parameter,)* $result>(
            _export: unsafe extern $abi fn($($parameter,)*) -> $result,
        ) where $($parameter: InArgument,)* $result: InResult {}
    };
}
"#;

/// The declarations of `STATEMENTS` for each number of parameters and each
/// spelling of the C calling convention: `in_c3` lets no panic cross and
/// `in_u3` lets one cross.
fn statements() -> String {
    let mut text = STATEMENTS.to_owned();
    for (spelling, abi) in [("c", "C"), ("u", "C-unwind")] {
        for parameters in 0..=STATED_PARAMETERS {
            let names = (0..parameters)
                .map(|index| format!("P{index}"))
                .collect::<Vec<_>>();
            text.push_str(&format!(
                "in_stated!(in_{spelling}{parameters}, \"{abi}\", [{}] R);\n",
                names.join(", ")
            ));
        }
    }
    text
}

/// How the generated library states one binding: the dependency that exports
/// it and the spelling of the C calling convention, which Rust writes `C` or,
/// when a panic may cross it, `C-unwind`. The statement refers to the export
/// with that convention and the declared number of arguments, and rustc
/// refuses an export that takes or returns anything but what an `Int` holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stated<'a> {
    pub dependency: usize,
    pub abi: &'static str,
    pub declaration: &'a ExternDeclaration,
}

/// Cargo's output without the escape sequences that color it. A diagnostic
/// that Cargo colors keeps its words between them.
fn plain(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\x1b') {
        plain.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        if rest.starts_with('[') {
            // Parameters follow the bracket, and a byte from `@` to `~` ends it.
            rest = &rest[1..];
            match rest.find(|byte| ('\x40'..='\x7e').contains(&byte)) {
                Some(end) => rest = &rest[end + 1..],
                None => break,
            }
        } else if !rest.is_empty() {
            let mut characters = rest.chars();
            characters.next();
            rest = characters.as_str();
        }
    }
    plain.push_str(rest);
    plain
}

/// The signature rustc reports for a function it could not coerce, as
/// `extern "C" fn(i64) -> i64 {name}`, with its name. A type of `_` repeats
/// the expected one.
fn reported(text: &str) -> Option<(&str, &str, &str, &str)> {
    let rest = text.strip_prefix("unsafe ").unwrap_or(text);
    let rest = rest.strip_prefix("extern \"")?;
    let (abi, rest) = rest.split_once("\" fn(")?;
    let (signature, name) = rest.rsplit_once(" {")?;
    let (params, ret) = signature.rsplit_once(") -> ")?;
    Some((abi, params, ret, name.strip_suffix('}')?))
}

/// Every export whose signature rustc named in a diagnostic.
fn reported_all(diagnostics: &str) -> Vec<(&str, &str, &str, &str)> {
    const FOUND: &str = "found fn item `";
    let mut found = Vec::new();
    let mut rest = diagnostics;
    while let Some(at) = rest.find(FOUND) {
        rest = &rest[at + FOUND.len()..];
        let Some(end) = rest.find('`') else {
            break;
        };
        found.extend(reported(&rest[..end]));
        rest = &rest[end..];
    }
    found
}

/// Whether each type that rustc named for an export is one a declaration of
/// `Int` arguments and an `Int` result accepts. The statement already matched
/// the number of arguments, since rustc names the types of a coercion it
/// refused for the calling convention.
fn acceptable((_, params, ret, _): (&str, &str, &str, &str)) -> bool {
    let whole = |typ: &str| {
        matches!(typ, "_" | "i64" | "u64" | "isize" | "usize")
            || typ.starts_with("*const ")
            || typ.starts_with("*mut ")
    };
    (params.is_empty() || params.split(", ").all(whole))
        && matches!(ret, "_" | "i64" | "u64" | "isize" | "usize" | "u32")
}

impl<'a> Stated<'a> {
    /// The statement of a binding with the calling convention that lets no
    /// panic cross it.
    fn assumed(dependency: usize, declaration: &'a ExternDeclaration) -> Self {
        Self {
            dependency,
            abi: "C",
            declaration,
        }
    }

    /// Whether the library can state this binding.
    fn states(declaration: &ExternDeclaration) -> bool {
        declaration.params.len() <= STATED_PARAMETERS
    }

    /// The statement a library already holds for this binding.
    fn remembered(
        line: &str,
        dependency: usize,
        declaration: &'a ExternDeclaration,
    ) -> Option<Self> {
        let export = format!("(dep{dependency}::{}); }};", declaration.name);
        let call = line
            .trim_end()
            .strip_prefix("const _: () = { in_")?
            .strip_suffix(&export)?;
        let at = call.find(|byte: char| byte.is_ascii_digit())?;
        let (spelling, parameters) = call.split_at(at);
        let abi = match spelling {
            "c" => "C",
            "u" => "C-unwind",
            _ => return None,
        };
        (parameters == declaration.params.len().to_string()).then_some(Self {
            dependency,
            abi,
            declaration,
        })
    }

    /// The statement for this binding once rustc refused the previous one and
    /// named the signature of the export, which the next statement uses when
    /// it is one the declaration accepts. `None` when it is not.
    fn learned(&self, found: (&str, &str, &str, &str)) -> Option<Self> {
        let (_, params, _, _) = found;
        // A coercion rustc refused for its types names them all. One it
        // refused for another number of arguments names the types as well.
        let arguments = if params.is_empty() {
            0
        } else {
            params.split(", ").count()
        };
        let abi = match found.0 {
            "C" => "C",
            "C-unwind" => "C-unwind",
            _ => return None,
        };
        (arguments == self.declaration.params.len() && acceptable(found)).then_some(Self {
            abi,
            ..self.clone()
        })
    }

    fn text(&self) -> String {
        let spelling = if self.abi == "C" { "c" } else { "u" };
        format!(
            "const _: () = {{ in_{spelling}{}(dep{}::{}); }};",
            self.declaration.params.len(),
            self.dependency,
            self.declaration.name
        )
    }
}

/// The Rust dependencies of one package.
pub struct RustPackage {
    location: PackageRoot,
    manifest: PackageManifest,
    crates: Vec<Crate>,
}

/// One crate that a package depends on. Its name is the key of the dependency.
struct Crate {
    name: String,
    /// The requirement of Cargo, as `0.1.0` or `=0.1.0`.
    version: String,
    source: Source,
    default_features: bool,
    features: Vec<String>,
    bytes_u32: Option<String>,
}

enum Source {
    /// crates.io.
    Registry,
    /// A local crate, possibly outside the repository.
    Path(PathBuf),
    /// A repository, at one commit.
    Git { url: String, rev: String },
}

impl Crate {
    fn new(key: &str, dependency: &PackageDependency, root: &Path) -> Result<Self, String> {
        if key.contains(':') {
            return Err(format!(
                "Rust dependency `{key}` must be named after its crate, as `serde` is, without an ecosystem"
            ));
        }
        if dependency.version.is_empty() {
            return Err(format!(
                "Rust dependency `{key}` needs `version`, a requirement of Cargo"
            ));
        }
        let source = match (dependency.source.as_deref(), dependency.rev.as_deref()) {
            (None, None) => Source::Registry,
            (Some(source), None) if source.starts_with("path:") => {
                let path = root.join(&source["path:".len()..]);
                Source::Path(path.canonicalize().map_err(|err| {
                    format!(
                        "Rust dependency `{key}` is not in {}: {err}",
                        path.display()
                    )
                })?)
            }
            (Some(url), Some(rev)) if !url.starts_with("path:") && is_commit(rev) => Source::Git {
                url: url.to_string(),
                rev: rev.to_string(),
            },
            _ => {
                return Err(format!(
                    "Rust dependency `{key}` needs `version` alone for crates.io, `source: path:<folder>` for a local crate, or `source: <repository>` with `rev: <commit>`, all 40 digits of a commit"
                ));
            }
        };
        let mut default_features = true;
        let mut features = Vec::new();
        let mut bytes_u32 = None;
        for (option, value) in &dependency.build {
            if option == "default-features" {
                default_features = value.parse().map_err(|_| {
                    format!(
                        "Rust dependency `{key}` needs `true` or `false` for `default-features`"
                    )
                })?;
                continue;
            }
            if option == "bytes-u32" {
                if syn::parse_str::<syn::Ident>(value).is_err()
                    || crate::package_discover::sanitize_symbol_component(value) != *value
                {
                    return Err(format!(
                        "Rust dependency `{key}` needs one ASCII function name for `bytes-u32`"
                    ));
                }
                bytes_u32 = Some(value.clone());
                continue;
            }
            if option != "features" {
                return Err(format!(
                    "Rust dependency `{key}` takes `features`, `default-features` or `bytes-u32` under `build`, not `{option}`"
                ));
            }
            features.extend(
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|feature| !feature.is_empty())
                    .map(str::to_string),
            );
        }
        Ok(Self {
            name: key.to_string(),
            version: dependency.version.clone(),
            source,
            default_features,
            features,
            bytes_u32,
        })
    }
}

fn is_commit(rev: &str) -> bool {
    rev.len() == 40 && rev.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The triple of the machine `in` runs on, when its backend writes an object
/// that the linker can bind to a static library of Rust.
fn host_target() -> Result<&'static str, String> {
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("aarch64", "macos") => Ok("aarch64-apple-darwin"),
        ("x86_64", "linux") => Ok("x86_64-unknown-linux-gnu"),
        (arch, os) => Err(format!(
            "a program with Rust dependencies links on Apple Silicon macOS and on x86-64 Linux, not on {arch} {os}"
        )),
    }
}

impl RustPackage {
    /// Select the source and its Rust dependencies from one manifest snapshot.
    pub fn resolve(path: &Path) -> Result<(PathBuf, Option<Self>), String> {
        let directory = path.is_dir();
        if !directory && !is_package_source(path) {
            return Ok((path.to_owned(), None));
        }
        let Some(root) = discover_package_root(path).filter(|root| !directory || root.root == path)
        else {
            return if directory {
                Self::standalone_rust(
                    path,
                    format!("no Rust source found in directory `{}`", path.display()),
                )
            } else {
                Ok((path.to_owned(), None))
            };
        };
        let manifest = match load_package_manifest(&root.manifest_path) {
            Ok(manifest) => manifest,
            Err(error) if directory => {
                return Self::standalone_rust(
                    path,
                    format!("failed to load `{}`: {error}", root.manifest_path.display()),
                );
            }
            Err(error) => {
                eprintln!(
                    "warning: {}: {error}; building {} without package dependencies",
                    root.manifest_path.display(),
                    path.display()
                );
                return Ok((path.to_owned(), None));
            }
        };
        let source = if directory {
            let Some(entry) = &manifest.entry else {
                return Self::standalone_rust(
                    path,
                    format!("no Rust source found in directory `{}`", path.display()),
                );
            };
            let source = path.join(entry);
            if !source.is_file() {
                return Self::standalone_rust(
                    path,
                    format!(
                        "package entry `{}` from `{}` is not a file",
                        source.display(),
                        root.manifest_path.display()
                    ),
                );
            }
            if !is_package_source(&source) {
                return Ok((source, None));
            }
            let canonical = source.canonicalize().map_err(|err| err.to_string())?;
            let owner = discover_package_root(&canonical)
                .ok_or("package entry belongs to a different package")?;
            if owner
                .manifest_path
                .canonicalize()
                .map_err(|err| err.to_string())?
                != root
                    .manifest_path
                    .canonicalize()
                    .map_err(|err| err.to_string())?
            {
                return Err("package entry belongs to a different package".into());
            }
            source
        } else {
            path.to_owned()
        };
        let package = Self::from_manifest(root, manifest)?;
        Ok((source, (!package.crates.is_empty()).then_some(package)))
    }

    fn from_manifest(root: PackageRoot, manifest: PackageManifest) -> Result<Self, String> {
        let mut crates = Vec::new();
        for (key, dependency) in &manifest.dependencies {
            if dependency.is_rust() {
                crates.push(Crate::new(key, dependency, &root.root)?);
            }
        }
        Ok(Self {
            location: root,
            manifest,
            crates,
        })
    }

    fn standalone_rust(dir: &Path, error: String) -> Result<(PathBuf, Option<Self>), String> {
        for candidate in ["src/main.rs", "src/lib.rs", "main.rs", "lib.rs"] {
            let path = dir.join(candidate);
            if path.is_file() {
                return Ok((path, None));
            }
        }
        Err(error)
    }

    fn check_manifest(&self) -> Result<(), String> {
        if load_package_manifest(&self.location.manifest_path)? != self.manifest {
            return Err("Rust dependencies changed during compilation; rebuild the package".into());
        }
        Ok(())
    }

    /// Where the program is written when `in build` names no output.
    pub fn default_output(&self) -> PathBuf {
        self.location.root.join(BUILD_DIR).join("app")
    }

    /// The manifest of the Cargo package that depends on every crate. Cargo
    /// writes its lockfile beside it and keeps what it compiled under it.
    pub fn cargo_manifest(&self) -> String {
        let mut manifest = String::from(
            "[workspace]\n\n\
             [package]\n\
             name = \"in-package-deps\"\n\
             version = \"0.0.0\"\n\
             edition = \"2021\"\n\n\
             [lib]\n\
             path = \"lib.rs\"\n\
             crate-type = [\"staticlib\"]\n",
        );
        for (index, dependency) in self.crates.iter().enumerate() {
            writeln!(
                manifest,
                "\n[dependencies.dep{index}]\npackage = {:?}\nversion = {:?}",
                dependency.name, dependency.version
            )
            .unwrap();
            match &dependency.source {
                Source::Registry => {}
                Source::Path(path) => {
                    writeln!(manifest, "path = {path:?}").unwrap();
                }
                Source::Git { url, rev } => {
                    writeln!(manifest, "git = {url:?}\nrev = {rev:?}").unwrap();
                }
            }
            if !dependency.default_features {
                manifest.push_str("default-features = false\n");
            }
            if !dependency.features.is_empty() {
                writeln!(manifest, "features = {:?}", dependency.features).unwrap();
            }
        }
        manifest
    }

    /// The source of that package's library. Each crate is named, so that Rust
    /// keeps the code of each one in the static library. `stated` names each
    /// binding of the program with the dependency that exports it; the library
    /// states each one as `Stated` describes.
    fn lib_source(&self, stated: &[Stated<'_>]) -> String {
        let mut lib = String::new();
        for (index, dependency) in self.crates.iter().enumerate() {
            writeln!(lib, "pub extern crate dep{index};").unwrap();
            // Every u32 fits in Int, leaving -1 for invalid arguments.
            if let Some(function) = &dependency.bytes_u32 {
                let name = crate::package_discover::sanitize_symbol_component(&dependency.name);
                writeln!(
                    lib,
                    r#"#[no_mangle]
pub extern "C" fn in_bytes_{name}_{function}(word: i64, count: i64) -> i64 {{
    if count > 8 {{ return -1; }}
    in_bytes16_{name}_{function}(word, 0, count)
}}

#[no_mangle]
pub extern "C" fn in_bytes16_{name}_{function}(first: i64, second: i64, count: i64) -> i64 {{
    let call: fn(&[u8]) -> u32 = dep{index}::{function};
    if !(0..=16).contains(&count) {{ return -1; }}
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&first.to_le_bytes());
    bytes[8..].copy_from_slice(&second.to_le_bytes());
    i64::from(call(&bytes[..count as usize]))
}}

/// # Safety
/// For a valid nonempty range, the caller must keep the prefix initialized,
/// readable in one allocation and unmodified until this call returns.
#[no_mangle]
pub unsafe extern "C" fn in_buffer_{name}_{function}(address: i64, capacity: i64, count: i64) -> i64 {{
    let call: fn(&[u8]) -> u32 = dep{index}::{function};
    if count < 0 || count > capacity {{ return -1; }}
    if count == 0 {{ return i64::from(call(&[])); }}
    if address <= 0 || address.checked_add(capacity).is_none() {{ return -1; }}
    // SAFETY: all package targets are 64-bit. The checks bound the length
    // and exclude null and wraparound; the caller guarantees the storage.
    let bytes = unsafe {{ core::slice::from_raw_parts(address as *const u8, count as usize) }};
    i64::from(call(bytes))
}}"#
                )
                .unwrap();
            }
        }
        if !stated.is_empty() {
            lib.push_str(&statements());
            for statement in stated {
                writeln!(lib, "{}", statement.text()).unwrap();
            }
        }
        lib
    }

    fn object(&self) -> PathBuf {
        self.location
            .root
            .join(BUILD_DIR)
            .join(if cfg!(target_os = "macos") {
                "main.a"
            } else {
                "main.o"
            })
    }

    /// Hold the returned lock through linking: builds share the native object
    /// as well as the generated Cargo package.
    pub fn prepare(&self, request: &mut OwnedCompileRequest) -> Result<File, String> {
        let dir = self.location.root.join(BUILD_DIR);
        fs::create_dir_all(&dir).map_err(|err| format!("create {}: {err}", dir.display()))?;
        if let Some(out) = &request.out {
            self.check_output(out)?;
        }
        request.target_triple = Some(host_target()?.to_string());
        request.linkage = NativeLinkage::StaticLib;
        request.emit = Some(OwnedEmit::PackageProgram);
        request.out = Some(self.object());
        self.lock_build(&dir)
    }

    fn lock_build(&self, dir: &Path) -> Result<File, String> {
        let lock = File::options()
            .create(true)
            .read(true)
            .append(true)
            .open(dir.join("build.lock"))
            .map_err(|err| format!("open build lock in {}: {err}", dir.display()))?;
        lock.lock()
            .map_err(|err| format!("lock {}: {err}", dir.display()))?;
        self.check_manifest()?;
        Ok(lock)
    }

    fn check_output(&self, out: &Path) -> Result<(), String> {
        let io = |err: std::io::Error| format!("check output {}: {err}", out.display());
        let dir = self
            .location
            .root
            .join(BUILD_DIR)
            .canonicalize()
            .map_err(io)?;
        let name = out.file_name().ok_or("expected an executable file name")?;
        let parent = out
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let destination = parent.canonicalize().map_err(io)?.join(name);
        let reserved = |path: &Path| path.starts_with(&dir) && path != dir.join("app");
        if reserved(&destination)
            || (out.is_symlink() && reserved(&out.canonicalize().map_err(io)?))
        {
            return Err(format!(
                "output {} conflicts with Rust package build files",
                out.display()
            ));
        }
        Ok(())
    }

    fn build_crates(
        &self,
        lock: &File,
        dir: &Path,
        target: &str,
        release: bool,
        stated: Option<&[Stated<'_>]>,
    ) -> Result<(PathBuf, Vec<u8>), Unbuilt> {
        let io = |err: std::io::Error| {
            format!(
                "build the Rust dependencies of `{}` in {}: {err}",
                self.manifest.name,
                dir.display()
            )
        };
        let mut manifest = self.cargo_manifest();
        // `None` keeps a library that an earlier program stated bindings in.
        let keep_library = stated.is_none();
        let stated = stated.unwrap_or(&[]);
        let mut lib = self.lib_source(stated);
        if target == BOOT_TARGET {
            manifest.push_str("\n[profile.release]\npanic = \"abort\"\n");
            lib.insert_str(0, "#![no_std]\n#[panic_handler]\nfn panic(_: &core::panic::PanicInfo<'_>) -> ! { loop { core::hint::spin_loop() } }\n");
        }
        for (file, text) in [("Cargo.toml", manifest.as_str()), ("lib.rs", lib.as_str())] {
            let current = fs::read_to_string(dir.join(file)).ok();
            let keep = keep_library && file == "lib.rs" && current.is_some();
            if !keep && current.as_deref() != Some(text) {
                fs::write(dir.join(file), text).map_err(io)?;
            }
        }
        let profile = dir
            .canonicalize()
            .map_err(io)?
            .join("target")
            .join(target)
            .join(if release { "release" } else { "debug" });
        // Cargo skips rustc on a cache hit. Keep its link flags beside the archive.
        let flags = profile.join("native-static-libs");
        let mut print = std::ffi::OsString::from("--print=native-static-libs=");
        print.push(&flags);
        let mut cargo = Command::new("cargo");
        // Keep the same open file description locked if the CLI dies while
        // Cargo or cc still uses the shared inputs. Neither reads stdin.
        cargo.stdin(lock.try_clone().map_err(io)?);
        cargo.current_dir(dir).args([
            "rustc",
            "--message-format=json-render-diagnostics",
            "--lib",
            "--target",
            target,
            "--target-dir",
            "target",
        ]);
        if release {
            cargo.arg("--release");
        }
        if target != BOOT_TARGET {
            cargo.arg("--").arg(print);
        }
        // A Cargo that runs inside another one must not share its job server,
        // which this process did not pass on.
        for variable in ["CARGO_MAKEFLAGS", "MAKEFLAGS", "MFLAGS"] {
            cargo.env_remove(variable);
        }
        // Progress and diagnostics reach the user once Cargo ends. A failed
        // statement of a binding leaves the signature rustc named.
        let output = cargo.stderr(Stdio::piped()).output().map_err(|err| {
            format!(
                "run Cargo for the Rust dependencies of `{}`: {err}. Cargo must be on the PATH",
                self.manifest.name
            )
        })?;
        std::io::stderr().write_all(&output.stderr).map_err(io)?;
        if !output.status.success() {
            return Err(Unbuilt {
                message: format!(
                    "Cargo did not build the Rust dependencies of `{}`: {}",
                    self.manifest.name, output.status
                ),
                diagnostics: plain(&String::from_utf8_lossy(&output.stderr)),
            });
        }
        Ok((profile.join("libin_package_deps.a"), output.stdout))
    }

    /// Compile the crates with Cargo and link the hosted executable.
    pub fn link(
        &self,
        lock: &File,
        out: &Path,
        release: bool,
        wide_externs: &[(String, usize)],
        declarations: &[ExternDeclaration],
    ) -> Result<(), String> {
        self.check_manifest()?;
        let dir = self.location.root.join(BUILD_DIR);
        // The hosted linker takes each member that an object still needs, so a
        // symbol of two dependencies is as ambiguous as in a freestanding
        // image. Every declaration counts as a request here.
        let declared = declarations
            .iter()
            .map(|declaration| declaration.name.clone())
            .collect::<BTreeSet<_>>();
        let (archive, messages, _) =
            self.checked_library(lock, &dir, host_target()?, release, declarations, &declared)?;
        let io = |err: std::io::Error| format!("link package `{}`: {err}", self.manifest.name);
        let flags = archive.with_file_name("native-static-libs");
        let libs =
            fs::read_to_string(&flags).map_err(|err| format!("read {}: {err}", flags.display()))?;
        let mut cc = Command::new("cc");
        // Cargo replays build-script messages on cache hits. Keep each path
        // intact, including spaces, and leave Rust-only search paths to rustc.
        for line in String::from_utf8_lossy(&messages).lines() {
            let Ok(message) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            if message["reason"] == "build-script-executed"
                && let Some(paths) = message["linked_paths"].as_array()
            {
                for path in paths.iter().filter_map(|value| value.as_str()) {
                    match path.split_once('=') {
                        Some(("crate" | "dependency", _)) => continue,
                        Some(("framework", dir)) => cc.arg("-F").arg(dir),
                        Some(("native" | "all", dir)) => cc.arg("-L").arg(dir),
                        _ => cc.arg("-L").arg(path),
                    };
                }
            }
        }
        let object = self.object();
        cc.arg(&object).arg(&archive).args(libs.split_whitespace());
        let check_wide = cfg!(target_os = "linux") && !wide_externs.is_empty();
        if cfg!(target_os = "linux") {
            // The program's object holds absolute addresses.
            cc.arg("-no-pie");
        }
        if check_wide {
            cc.env("LC_ALL", "C").arg("-Wl,--cref");
        }
        cc.stdin(lock.try_clone().map_err(io)?)
            .stderr(Stdio::inherit());
        // Only the live lock owner can publish. A failed or orphaned linker
        // never opens the previous executable for writing.
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let staged = out.with_file_name(format!(".in-link-{}-{nonce}", std::process::id()));
        File::create_new(&staged).map_err(io)?;
        let result = (|| {
            let output = cc.arg("-o").arg(&staged).output().map_err(io)?;
            if !output.status.success() {
                return Err(format!(
                    "link package `{}`: {}",
                    self.manifest.name, output.status
                ));
            }
            if check_wide {
                let table = String::from_utf8_lossy(&output.stdout);
                check_providers(&table, &object, &archive, wide_externs)?;
            }
            self.check_manifest()?;
            self.check_output(out)?;
            fs::rename(&staged, out).map_err(io)
        })();
        if result.is_err() {
            let _ = fs::remove_file(staged);
        }
        result
    }
}

// GNU ld lists the definition first and the referring files on indented lines.
fn check_providers(
    table: &str,
    object: &Path,
    archive: &Path,
    wide: &[(String, usize)],
) -> Result<(), String> {
    let (_, rows) = table
        .split_once("Cross Reference Table")
        .ok_or("linker did not report the cross-reference table for wide externs")?;
    let provider = format!("{}(", archive.display());
    let mut current: Option<&(String, usize)> = None;
    for line in rows.lines() {
        if line.starts_with(char::is_whitespace) {
            if let Some((name, count)) = current
                && Path::new(line.trim_start()) == object
            {
                return Err(format!(
                    "Rust archive function `{name}` takes at most eight arguments, got {count}"
                ));
            }
        } else {
            current = line
                .split_once(char::is_whitespace)
                .and_then(|(symbol, file)| {
                    if file.trim_start().starts_with(&provider) {
                        wide.iter().find(|(name, _)| name == symbol)
                    } else {
                        None
                    }
                });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!("in-rust-package-{unique}"));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn manifest(dependencies: &str) -> String {
        format!("name: demo\nversion: 0.1.0\nentry: main.in\ndependencies:\n{dependencies}")
    }

    /// Writes a package with the dependencies of `dependencies`, a crate at
    /// `adder` beside it and an entry, and finds its Rust dependencies. The
    /// folder is returned too, because it is removed when it is dropped.
    fn package(dependencies: &str) -> (Folder, Result<RustPackage, String>) {
        let folder = Folder::new();
        fs::create_dir_all(folder.0.join("adder")).unwrap();
        fs::write(
            folder.0.join("inauguration.package"),
            manifest(dependencies),
        )
        .unwrap();
        fs::write(
            folder.0.join("main.in"),
            "fn main() -> Int { return 42; }\n",
        )
        .unwrap();
        let found = RustPackage::resolve(&folder.0.join("main.in"))
            .and_then(|(_, package)| package.ok_or_else(|| "no crate of Rust".to_string()));
        (folder, found)
    }

    const ADDER: &str = "  adder:\n    kind: rust\n    version: =0.1.0\n    source: path:./adder\n";
    const INUIT: &str = "  inuit-abi:\n    kind: rust\n    version: 0.1.0\n    source: https://github.com/softwarecorporation/inuit\n    rev: f49ac3d2281dbafb5cef4351730b6a8ea5516f3e\n";
    const ZLIB: &str = "  zlib:\n    kind: rust\n    version: 0.5.2\n    build:\n      features: thin, export-symbols\n";
    const HEAD: &str = "[workspace]\n\n[package]\nname = \"in-package-deps\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[lib]\npath = \"lib.rs\"\ncrate-type = [\"staticlib\"]\n";

    #[test]
    fn a_folder_of_the_repository_becomes_a_path_dependency() {
        let (_folder, found) = package(ADDER);
        let package = found.unwrap();
        let path = package.location.root.join("adder").canonicalize().unwrap();
        assert_eq!(
            package.cargo_manifest(),
            format!(
                "{HEAD}\n[dependencies.dep0]\npackage = \"adder\"\nversion = \"=0.1.0\"\npath = {path:?}\n"
            )
        );
        assert_eq!(package.lib_source(&[]), "pub extern crate dep0;\n");
    }

    #[test]
    fn a_version_alone_names_crates_io_and_a_repository_takes_a_commit() {
        let (_folder, found) = package(&format!("{ZLIB}{INUIT}{ADDER}"));
        let package = found.unwrap();
        let path = package.location.root.join("adder").canonicalize().unwrap();
        // The dependencies are kept in the order of their names.
        assert_eq!(
            package.cargo_manifest(),
            format!(
                "{HEAD}\
                 \n[dependencies.dep0]\npackage = \"adder\"\nversion = \"=0.1.0\"\npath = {path:?}\
                 \n\n[dependencies.dep1]\npackage = \"inuit-abi\"\nversion = \"0.1.0\"\ngit = \"https://github.com/softwarecorporation/inuit\"\nrev = \"f49ac3d2281dbafb5cef4351730b6a8ea5516f3e\"\
                 \n\n[dependencies.dep2]\npackage = \"zlib\"\nversion = \"0.5.2\"\nfeatures = [\"thin\", \"export-symbols\"]\n"
            )
        );
        assert_eq!(
            package.lib_source(&[]),
            "pub extern crate dep0;\npub extern crate dep1;\npub extern crate dep2;\n"
        );
    }

    #[test]
    fn the_library_states_each_binding_with_the_spelling_rustc_names() {
        let (_folder, found) = package(ADDER);
        let package = found.unwrap();
        let declaration = |name: &str, params: &[Typ], ret: Typ| ExternDeclaration {
            name: name.to_owned(),
            params: params.to_vec(),
            ret,
        };
        let add = declaration("fixture_add", &[Typ::Int, Typ::Int], Typ::Int);
        let release = declaration("fixture_release", &[Typ::Int], Typ::Void);
        let mut unwinding = Stated::assumed(0, &add);
        unwinding.abi = "C-unwind";
        let source = package.lib_source(&[unwinding.clone(), Stated::assumed(0, &release)]);
        // Each spelling and each number of arguments has one statement.
        for expected in [
            "in_stated!(in_c0, \"C\", [] R);",
            "in_stated!(in_u16, \"C-unwind\", [P0, P1, P2, P3, P4, P5, P6, P7, P8, P9, P10, P11, P12, P13, P14, P15] R);",
            "impl<T> InArgument for *const T {}",
            "const _: () = { in_u2(dep0::fixture_add); };",
            "const _: () = { in_c1(dep0::fixture_release); };",
        ] {
            assert!(source.contains(expected), "{expected}");
        }
        assert!(!package.lib_source(&[]).contains("InArgument"));
        // A library remembers what it proved for a binding.
        let line = "const _: () = { in_u2(dep0::fixture_add); };";
        assert_eq!(Stated::remembered(line, 0, &add), Some(unwinding.clone()));
        for other in [
            "const _: () = { in_u1(dep0::fixture_add); };",
            "const _: () = { in_u2(dep0::fixture_release); };",
            "const _: () = { in_x2(dep0::fixture_add); };",
        ] {
            assert_eq!(Stated::remembered(other, 0, &add), None, "{other}");
        }
        // rustc names each signature it could not coerce, and the next
        // statement takes the convention it names.
        let diagnostics = "found fn item `extern \"C-unwind\" fn(u64, u64) -> _ {fixture_add}`\n\
                          found fn item `unsafe extern \"C\" fn(*const Request, *mut Report) -> u32 {fixture_add}`\n\
                          found fn item `extern \"C\" fn(u32) -> u32 {fixture_add}`\n\
                          found fn item `extern \"Rust\" fn(i64) -> i64 {fixture_add}`\n\
                          found fn item `extern \"C-unwind\" fn(f64) -> u32 {fixture_add}`\n";
        assert_eq!(
            reported_all(diagnostics),
            [
                ("C-unwind", "u64, u64", "_", "fixture_add"),
                ("C", "*const Request, *mut Report", "u32", "fixture_add"),
                ("C", "u32", "u32", "fixture_add"),
                ("Rust", "i64", "i64", "fixture_add"),
                ("C-unwind", "f64", "u32", "fixture_add"),
            ]
        );
        let reported = reported_all(diagnostics);
        for (found, expected) in [
            (&reported[0], Some(unwinding.clone())),
            (&reported[1], Some(Stated::assumed(0, &add))),
            // A narrower argument, another convention and another type do not match.
            (&reported[2], None),
            (&reported[3], None),
            (&reported[4], None),
        ] {
            assert_eq!(
                Stated::assumed(0, &add).learned(*found),
                expected,
                "{found:?}"
            );
        }
        // A binding of more arguments than any statement names is not stated.
        let wide = declaration("fixture_wide", &vec![Typ::Int; 17], Typ::Int);
        assert!(!Stated::states(&wide));
        assert!(Stated::states(&add));
    }

    #[test]
    fn a_diagnostic_names_the_statement_rustc_refused() {
        let library = "pub extern crate dep0;\nconst _: A;\nconst _: B;\nfn in_probe_0_0() {}\n";
        let diagnostics = " --> lib.rs:3:5\n --> lib.rs:12:1\n --> lib.rs:1:1\n";
        assert_eq!(
            super::boot::refused(diagnostics, library, "const _:"),
            [1].into_iter().collect::<std::collections::HashSet<_>>()
        );
        assert!(super::boot::refused(diagnostics, library, "fn in_probe_").is_empty());
    }

    #[test]
    fn two_dependencies_that_export_one_symbol_are_two_providers() {
        let (_folder, found) = package(&format!("{ADDER}{INUIT}"));
        let package = found.unwrap();
        let units = "deps.a[adder-cb415742e4180ea1.adder.df1b8d25a011a0e0-cgu.0.rcgu.o]: rust_add T 0 5\n\
                      deps.a[adder-cb415742e4180ea1.adder.df1b8d25a011a0e0-cgu.1.rcgu.o]: shared W 0 5\n\
                      deps.a[adder-cb415742e4180ea1.adder.df1b8d25a011a0e0.rcgu.o]: shared W 0 5\n\
                      deps.a[inuit_abi-563a149f51e49905.inuit_abi.71de2edf2a0e2d2d-cgu.0.rcgu.o]: shared T 0 5\n\
                      deps.a[in_package_deps-2ee5b2dce49a469c.in_package_deps.aaaa-cgu.0.rcgu.o]: in_bytes_adder_sum T 0 5\n\
                      deps.a[compiler_builtins-ef64629c0e22717c.compiler_builtins.a9d37eaac892a4b3-cgu.283.rcgu.o]: memcpy W 0 2f\n\
                      deps.a[adjust.o]: adjust T 0 5\n";
        let definitions = package.definitions(units);
        // Units of one crate are one provider; a hyphen in the name of a
        // dependency becomes an underscore in the name rustc gives its crate.
        let shared = definitions["shared"]
            .iter()
            .map(|provider| package.label(provider))
            .collect::<Vec<_>>();
        assert_eq!(shared, ["dependency `adder`", "dependency `inuit-abi`"]);
        // The runtime, the generated crate and other objects have no item a
        // binding could name.
        for name in ["memcpy", "in_bytes_adder_sum", "adjust"] {
            assert_eq!(definitions[name].len(), 1);
            assert_eq!(definitions[name].first().unwrap().dependency, None);
        }
        assert_eq!(definitions.get("missing"), None);
    }

    #[test]
    fn a_dependency_that_names_no_place_is_refused() {
        for (dependencies, complaint) in [
            (
                "  adder:\n    kind: rust\n    version: 0.1.0\n    rev: f49ac3d2281dbafb5cef4351730b6a8ea5516f3e\n",
                "needs `version` alone for crates.io",
            ),
            (
                "  adder:\n    kind: rust\n    version: 0.1.0\n    source: https://github.com/softwarecorporation/inuit\n",
                "needs `version` alone for crates.io",
            ),
            (
                "  adder:\n    kind: rust\n    version: 0.1.0\n    source: https://github.com/softwarecorporation/inuit\n    rev: main\n",
                "all 40 digits of a commit",
            ),
            (
                "  adder:\n    kind: rust\n    version: 0.1.0\n    source: path:./nowhere\n",
                "Rust dependency `adder` is not in",
            ),
            (
                "  adder:\n    kind: rust\n    version: 0.1.0\n    source: path:./adder\n    build:\n      default-features: \"false\"\n",
                "needs `true` or `false` for `default-features`",
            ),
            (
                "  adder:\n    kind: rust\n    version: 0.1.0\n    build:\n      default-feature: false\n",
                "not `default-feature`",
            ),
            (
                "  adder:\n    kind: rust\n    version: 0.1.0\n    build:\n      bytes-u32: hash();oops\n",
                "needs one ASCII function name",
            ),
            (
                "  cargo:adder:\n    kind: rust\n    version: 0.1.0\n",
                "without an ecosystem",
            ),
        ] {
            let (_folder, found) = package(dependencies);
            let error = found.err().expect(dependencies);
            assert!(error.contains(complaint), "{dependencies}: {error}");
        }
    }

    #[test]
    fn a_crate_without_a_requirement_is_refused() {
        // A manifest makes `version` a required field. A dependency that came
        // from somewhere else is checked here.
        let error = Crate::new("adder", &PackageDependency::default(), Path::new("/"))
            .err()
            .expect("a dependency without a version");
        assert!(
            error.contains("Rust dependency `adder` needs `version`"),
            "{error}"
        );
    }

    #[test]
    fn discovery_returns_none_for_a_package_without_rust_dependencies() {
        let folder = Folder::new();
        fs::write(
            folder.0.join("inauguration.package"),
            manifest("  lodash:\n    version: 4.17.21\n"),
        )
        .unwrap();
        fs::write(
            folder.0.join("plain.in"),
            "fn main() -> Int { return 42; }\n",
        )
        .unwrap();
        fs::write(folder.0.join("plain.rs"), "fn main() {}\n").unwrap();
        for source in [
            folder.0.join("plain.in"),
            folder.0.join("plain.rs"),
            folder.0.join("nowhere.in"),
        ] {
            assert!(RustPackage::resolve(&source).unwrap().1.is_none());
        }
    }

    #[test]
    fn a_rust_package_is_found_from_the_entry_of_the_package() {
        let (folder, found) = package(ADDER);
        let entry = folder.0.join("main.in");
        let from_entry = found.unwrap();
        assert_eq!(
            from_entry.default_output(),
            folder.0.join(".build/rust/app")
        );
        assert_eq!(
            RustPackage::resolve(&entry)
                .unwrap()
                .1
                .map(|package| package.cargo_manifest()),
            Some(from_entry.cargo_manifest())
        );
    }

    #[test]
    fn directory_entry_must_match_the_selected_manifest() {
        let (folder, _) = package(ADDER);
        let source = folder.0.join("main.in");
        let (entry, selected) = RustPackage::resolve(&folder.0).unwrap();
        assert_eq!(entry, source);
        let other = folder.0.join("other.in");
        fs::copy(&source, &other).unwrap();
        fs::write(
            folder.0.join("inauguration.package"),
            manifest(ADDER).replace("main.in", "other.in"),
        )
        .unwrap();
        assert!(selected.unwrap().check_manifest().is_err());
        assert_eq!(RustPackage::resolve(&folder.0).unwrap().0, other);
        assert_eq!(RustPackage::resolve(&source).unwrap().0, source);
    }

    #[test]
    fn equivalent_entries_share_a_manifest_but_nested_packages_do_not() {
        let (folder, _) = package(ADDER);
        let dir = &folder.0;
        let src = dir.join("src");
        fs::create_dir(&src).unwrap();
        for entry in ["main.in", "src/../main.in"] {
            fs::write(
                dir.join("inauguration.package"),
                manifest(ADDER).replace("main.in", entry),
            )
            .unwrap();
            let (source, package) = RustPackage::resolve(dir).unwrap();
            assert_eq!(
                source.canonicalize().unwrap(),
                dir.join("main.in").canonicalize().unwrap()
            );
            assert!(package.is_some());
        }
        fs::write(src.join("inauguration.package"), manifest(ADDER)).unwrap();
        fs::copy(dir.join("main.in"), src.join("main.in")).unwrap();
        fs::write(
            dir.join("inauguration.package"),
            manifest(ADDER).replace("main.in", "src/main.in"),
        )
        .unwrap();
        assert!(
            RustPackage::resolve(dir)
                .err()
                .unwrap()
                .contains("different package")
        );
    }

    #[test]
    fn switching_between_rust_sources_invalidates_the_build() {
        let (folder, found) = package(ADDER);
        let package = found.unwrap();
        package.check_manifest().unwrap();
        fs::create_dir(folder.0.join("other")).unwrap();
        fs::write(
            folder.0.join("inauguration.package"),
            manifest(&ADDER.replace("./adder", "./other")),
        )
        .unwrap();
        assert!(
            package
                .check_manifest()
                .unwrap_err()
                .contains("Rust dependencies changed")
        );
    }

    #[test]
    fn a_program_that_depends_on_rust_is_known_before_it_runs() {
        let (folder, _) = package(ADDER);
        let entry = folder.0.join("main.in");
        assert!(depends_on_rust(&entry));
        // A crate that cannot be found still makes the program one that
        // depends on Rust.
        fs::write(
            folder.0.join("inauguration.package"),
            manifest("  adder:\n    kind: rust\n    version: 0.1.0\n    source: path:./nowhere\n"),
        )
        .unwrap();
        assert!(depends_on_rust(&entry));
        fs::write(
            folder.0.join("inauguration.package"),
            manifest("  lodash:\n    version: 4.17.21\n"),
        )
        .unwrap();
        assert!(!depends_on_rust(&entry));
        fs::write(folder.0.join("plain.rs"), "fn main() {}\n").unwrap();
        assert!(!depends_on_rust(&folder.0.join("plain.rs")));
    }
}
