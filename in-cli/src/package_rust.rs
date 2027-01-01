//! Rust crates that a package in `.in` or `.inx` depends on.
//!
//! Cargo fetches the crates that the `inauguration.package` of a package names
//! with `kind: rust`, and compiles them into one static library, so that they
//! share one Rust runtime. `in build` compiles the program of the package to an
//! object for the same target, links the two with `cc`, and an `extern c fn` of
//! the program calls a function that a crate exports with a C interface.
//!
//! rustc checks each export that a declaration names against that declaration.
//! The generated library then gives the export a bridge with a name of its
//! own, and the program calls the bridge. The linker binds the program to the
//! function rustc checked, not to whichever item of a crate owns the raw name.

use crate::core_ir::{Decl, Typ, UnifiedModule};
use crate::native_emit::NativeLinkage;
use crate::owned_compile::{OwnedCompileReport, OwnedCompileRequest, OwnedEmit};
use crate::package_manifest::{
    PackageDependency, PackageManifest, PackageRoot, discover_package_root, load_package_manifest,
};
use std::collections::{BTreeMap, BTreeSet};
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

/// A C function that the program declares. The library can state the binding
/// when each argument is an `Int` and the result is an `Int` or nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternDeclaration {
    name: String,
    /// The number of arguments.
    arguments: usize,
    /// Whether each argument is an `Int` and the result an `Int` or nothing.
    supported: bool,
    /// Whether the program declares no result.
    void: bool,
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
            let void = matches!(ret, Typ::Void);
            let supported = (void || matches!(ret, Typ::Int))
                && params.iter().all(|(_, typ)| matches!(typ, Typ::Int));
            declarations.push(ExternDeclaration {
                name: name.clone(),
                arguments: params.len(),
                supported,
                void,
            });
        }
    }
    declarations
}

/// Every name that the program declares or defines: of a function, with or
/// without a body, of a global, of a class, of a struct, of an interface or
/// of a component. A bridge must take none of them.
pub(crate) fn program_names(module: &UnifiedModule) -> BTreeSet<String> {
    module
        .decls
        .iter()
        .map(|decl| match decl {
            Decl::Function { name, .. }
            | Decl::Global { name, .. }
            | Decl::Struct { name, .. }
            | Decl::Class { name, .. }
            | Decl::Interface { name, .. }
            | Decl::Component { name, .. } => name.clone(),
        })
        .collect()
}

impl ExternDeclaration {
    /// The number of arguments, when the library can state this binding.
    pub(crate) fn stated(&self) -> Option<usize> {
        (self.supported && self.arguments <= STATED_PARAMETERS).then_some(self.arguments)
    }
}

/// The largest number of parameters a statement names. A binding with more
/// parameters is left to the linker, as before.
const STATED_PARAMETERS: usize = 16;

/// What the generated library needs to state a binding. An `Int` argument
/// holds an address as well as a whole number, so an export may take a raw
/// pointer for it. An `Int` result comes back as a whole number, or as an
/// unsigned 32-bit value. A declaration with no result accepts only `()`.
///
/// `in_stated!` states a binding: a statement that names an export with the
/// calling convention, the number of arguments and the kind of result it must
/// have. `in_bridge!` calls one. Each argument reaches the export through
/// `InArgument`, and the result comes back through `InNumber`. An `InInt` is an
/// argument on its way, marked with the type the export takes, so that rustc
/// learns that type from the export itself.
const STATEMENTS: &str = r#"#[allow(dead_code)]
trait InArgument {
    fn from_int(value: i64) -> Self;
}
impl InArgument for i64 {
    fn from_int(value: i64) -> Self {
        value
    }
}
impl InArgument for u64 {
    fn from_int(value: i64) -> Self {
        value as u64
    }
}
impl InArgument for isize {
    fn from_int(value: i64) -> Self {
        value as isize
    }
}
impl InArgument for usize {
    fn from_int(value: i64) -> Self {
        value as usize
    }
}
impl<T> InArgument for *const T {
    fn from_int(value: i64) -> Self {
        value as usize as *const T
    }
}
impl<T> InArgument for *mut T {
    fn from_int(value: i64) -> Self {
        value as usize as *mut T
    }
}
#[allow(dead_code)]
trait InNumber {
    fn to_int(self) -> i64;
}
impl InNumber for i64 {
    fn to_int(self) -> i64 {
        self
    }
}
impl InNumber for u64 {
    fn to_int(self) -> i64 {
        self as i64
    }
}
impl InNumber for isize {
    fn to_int(self) -> i64 {
        self as i64
    }
}
impl InNumber for usize {
    fn to_int(self) -> i64 {
        self as i64
    }
}
impl InNumber for u32 {
    fn to_int(self) -> i64 {
        i64::from(self)
    }
}
#[allow(dead_code)]
trait InNothing {}
impl InNothing for () {}
#[allow(dead_code)]
struct InInt<T>(i64, core::marker::PhantomData<T>);
impl<T> InInt<T> {
    fn new(value: i64) -> Self {
        Self(value, core::marker::PhantomData)
    }
}
#[allow(unused_macros)]
macro_rules! in_stated {
    ($name:ident, $abi:literal, [$($parameter:ident),*] $result_bound:ident $result:ident) => {
        #[allow(dead_code)]
        const fn $name<$($parameter,)* $result>(
            _export: unsafe extern $abi fn($($parameter,)*) -> $result,
        ) where $($parameter: InArgument,)* $result: $result_bound {}
    };
}
#[allow(unused_macros)]
macro_rules! in_bridge {
    ($name:ident, $abi:literal, [$(($parameter:ident, $argument:ident)),* InNumber]) => {
        #[allow(dead_code)]
        fn $name<$($parameter: InArgument,)* R: InNumber>(
            export: unsafe extern $abi fn($($parameter,)*) -> R,
            $($argument: InInt<$parameter>),*
        ) -> i64 {
            unsafe { export($($parameter::from_int($argument.0)),*) }.to_int()
        }
    };
    ($name:ident, $abi:literal, [$(($parameter:ident, $argument:ident)),* InNothing]) => {
        #[allow(dead_code)]
        fn $name<$($parameter: InArgument,)*>(
            export: unsafe extern $abi fn($($parameter,)*) -> (),
            $($argument: InInt<$parameter>),*
        ) {
            unsafe { export($($parameter::from_int($argument.0)),*) }
        }
    };
}
"#;

/// The statements of `STATEMENTS` for each number of parameters: `in_c3`
/// returns a number and lets no panic cross, `in_u3` returns a number and
/// lets one cross, `in_cn3` returns nothing and lets no panic cross, and
/// `in_un3` returns nothing and lets one cross.
fn statements() -> String {
    let mut text = STATEMENTS.to_owned();
    for (spelling, abi, bound) in [
        ("c", "C", "InNumber"),
        ("u", "C-unwind", "InNumber"),
        ("cn", "C", "InNothing"),
        ("un", "C-unwind", "InNothing"),
    ] {
        for parameters in 0..=STATED_PARAMETERS {
            let names = (0..parameters)
                .map(|index| format!("P{index}"))
                .collect::<Vec<_>>();
            text.push_str(&format!(
                "in_stated!(in_{spelling}{parameters}, \"{abi}\", [{}] {bound} R);\n",
                names.join(", ")
            ));
        }
    }
    text
}

/// How the generated library states one binding: the dependency that exports
/// it and the spelling of the C calling convention, which Rust writes `C` or,
/// when a panic may cross it, `C-unwind`. The statement refers to the export
/// with that convention, the declared number of arguments and the declared
/// kind of result, and rustc refuses an export that differs in any of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stated<'a> {
    pub dependency: usize,
    pub abi: &'static str,
    pub declaration: &'a ExternDeclaration,
    /// The symbol of the bridge, which takes no name in `taken`.
    bridge: String,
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
/// `extern "C" fn(i64) -> i64 {name}`: its calling convention, which is
/// empty for a function of the Rust convention, its parameters, its result
/// and its name. A function that returns nothing is reported without a
/// result, and a type of `_` repeats the expected one.
fn reported(text: &str) -> Option<(&str, &str, &str, &str)> {
    let rest = text.strip_prefix("unsafe ").unwrap_or(text);
    let (abi, rest) = match rest.strip_prefix("extern \"") {
        Some(rest) => {
            let (abi, rest) = rest.split_once("\" fn(")?;
            (abi, rest)
        }
        None => ("", rest.strip_prefix("fn(")?),
    };
    let (signature, name) = rest.rsplit_once(" {")?;
    let (params, ret) = match signature.rsplit_once(") -> ") {
        Some((params, ret)) => (params, ret),
        None => (signature.strip_suffix(')')?, "()"),
    };
    Some((abi, params, ret, name.strip_suffix('}')?))
}

/// The names that `ar` lists for the linker at the start of an archive,
/// where each defined symbol appears once. An archive of GNU `ar` keeps them
/// in a member `/` with big-endian numbers. An archive of BSD `ar`, as on
/// macOS, keeps them in a member `__.SYMDEF`, with the numbers in the order
/// of the machine that wrote it. Reading the index needs no tool, so it works
/// where the tools of the host cannot read the objects that rustc wrote for
/// another machine.
///
/// A symbol of Mach-O carries one underscore in front that is no part of its
/// name. `macho` says whether the archive is one, and only then is that one
/// underscore left off. An archive of ELF keeps its names as they are.
pub(crate) fn archive_symbols(file: &mut std::fs::File, macho: bool) -> Option<BTreeSet<String>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut start = [0u8; 8];
    file.read_exact(&mut start).ok()?;
    if start != *b"!<arch>\n" {
        return None;
    }
    loop {
        let mut header = [0u8; 60];
        file.read_exact(&mut header).ok()?;
        let size = std::str::from_utf8(&header[48..58])
            .ok()?
            .trim_ascii()
            .parse::<usize>()
            .ok()?;
        // A name that does not fit its header follows the header, with its
        // length in place of the name. The size of the member counts the
        // name as well.
        let name = std::str::from_utf8(&header[..16]).ok()?.trim_ascii_end();
        let (stored, following) = match name.strip_prefix("#1/") {
            Some(length) => {
                let length = length.trim_ascii().parse::<usize>().ok()?;
                let mut stored = vec![0u8; length];
                file.read_exact(&mut stored).ok()?;
                (
                    String::from_utf8(stored).ok()?.trim_ascii_end().to_owned(),
                    length,
                )
            }
            None => (name.to_owned(), 0),
        };
        let data = size.checked_sub(following)?;
        if stored == "/" || stored == "/SYM64/" || stored.starts_with("__.SYMDEF") {
            let mut text = vec![0u8; data];
            file.read_exact(&mut text).ok()?;
            let names = match stored.as_str() {
                "/" => gnu_symbols(&text, 4),
                "/SYM64/" => gnu_symbols(&text, 8),
                _ => bsd_symbols(&text),
            }?;
            return Some(if macho {
                names
                    .into_iter()
                    .map(|name| match name.strip_prefix('_') {
                        Some(name) => name.to_owned(),
                        None => name,
                    })
                    .collect()
            } else {
                names
            });
        }
        // A member ends on an even byte. Its size counts a name that follows
        // its header, so the padding is the size's own.
        file.seek(SeekFrom::Current((data + size % 2) as i64))
            .ok()?;
    }
}

/// The index of GNU `ar`: a count and that many offsets to the members that
/// define the symbols, followed by the names. Every number has `width` bytes,
/// from the far end to the near one. An index of eight-byte offsets,
/// `/SYM64/`, counts in eight bytes as well. No more names are read than the
/// count declares.
fn gnu_symbols(text: &[u8], width: usize) -> Option<BTreeSet<String>> {
    let count = match width {
        4 => u32::from_be_bytes(text.get(..4)?.try_into().ok()?) as usize,
        _ => u64::from_be_bytes(text.get(..8)?.try_into().ok()?) as usize,
    };
    let names = text.get(width.checked_mul(count)?.checked_add(width)?..)?;
    Some(
        names
            .split(|byte| *byte == 0)
            .filter(|name| !name.is_empty())
            .take(count)
            .map(|name| String::from_utf8_lossy(name).into_owned())
            .collect(),
    )
}

/// The index of BSD `ar`: the number of bytes of its entries, the entries,
/// each a place in the table of names and an offset to a member, the number
/// of bytes of that table, and the table. Every number has four bytes in the
/// order of the machine that wrote the archive. An index that runs past its
/// end, that holds an entry cut short, or whose table ends before a name
/// does, is no index.
fn bsd_symbols(text: &[u8]) -> Option<BTreeSet<String>> {
    let entries = u32::from_ne_bytes(text.get(..4)?.try_into().ok()?) as usize;
    let end = 4usize.checked_add(entries)?;
    let table_at = end.checked_add(4)?;
    let table_len = u32::from_ne_bytes(text.get(end..table_at)?.try_into().ok()?) as usize;
    let table = text.get(table_at..table_at.checked_add(table_len)?)?;
    // An entry that is cut short by the end of the entries may be missing
    // its name, so the index is malformed.
    let (whole, cut) = text.get(4..end)?.as_chunks::<8>();
    if !cut.is_empty() {
        return None;
    }
    let mut names = BTreeSet::new();
    for entry in whole {
        let place = u32::from_ne_bytes(entry[..4].try_into().ok()?) as usize;
        let name = table.get(place..)?;
        let end = name.iter().position(|byte| *byte == 0)?;
        names.insert(String::from_utf8_lossy(&name[..end]).into_owned());
    }
    Some(names)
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

impl<'a> Stated<'a> {
    /// The statement of a binding with the calling convention that lets no
    /// panic cross it.
    fn assumed(dependency: usize, declaration: &'a ExternDeclaration) -> Self {
        Self::new(dependency, "C", declaration, &mut BTreeSet::new())
    }

    /// A binding that `dependency` exports with a calling convention. The
    /// bridge takes the first of its names that neither the program nor the
    /// archive holds, and keeps that name from the ones after it.
    pub(super) fn new(
        dependency: usize,
        abi: &'static str,
        declaration: &'a ExternDeclaration,
        taken: &mut BTreeSet<String>,
    ) -> Self {
        let first = format!("in_bridge{dependency}_{}", declaration.name);
        let mut bridge = first.clone();
        let mut taken_index = 0;
        while !taken.insert(bridge.clone()) {
            taken_index += 1;
            bridge = format!("{first}_{taken_index}");
        }
        Self {
            dependency,
            abi,
            declaration,
            bridge,
        }
    }

    /// Whether the signature rustc named for an export is one this
    /// declaration accepts.
    fn fits(&self, (_, params, ret, _): (&str, &str, &str, &str)) -> bool {
        let whole = |typ: &str| {
            matches!(typ, "_" | "i64" | "u64" | "isize" | "usize")
                || typ.starts_with("*const ")
                || typ.starts_with("*mut ")
        };
        let arguments = if params.is_empty() {
            0
        } else {
            params.split(", ").count()
        };
        let result = if self.declaration.void {
            matches!(ret, "_" | "()")
        } else {
            matches!(ret, "_" | "i64" | "u64" | "isize" | "usize" | "u32")
        };
        arguments == self.declaration.arguments
            && (params.is_empty() || params.split(", ").all(whole))
            && result
    }

    /// The family of statements and bridges that fits this export: `c`
    /// returns a number and lets no panic cross it, `u` returns a number and
    /// lets one cross, `cn` returns nothing and lets no panic cross it, and
    /// `un` returns nothing and lets one cross.
    fn spelling(&self) -> &'static str {
        match (self.abi, self.declaration.void) {
            ("C", false) => "c",
            (_, false) => "u",
            ("C", true) => "cn",
            (_, true) => "un",
        }
    }

    /// The statement that asks rustc whether the dependency exports the
    /// declaration with this calling convention.
    pub(super) fn text(&self) -> String {
        format!(
            "const _: () = {{ in_{}{}(dep{}::{}); }};",
            self.spelling(),
            self.declaration.arguments,
            self.dependency,
            self.declaration.name
        )
    }

    /// The symbol of the bridge to this export. The program calls it in place
    /// of the raw name, which another item of a dependency may own.
    pub(crate) fn bridge(&self) -> &str {
        &self.bridge
    }

    /// The bridge: a function with that symbol which calls the item rustc
    /// checked. Its body states the binding as the statement does, and the
    /// call to it goes to the item itself, whatever its symbol.
    fn bridge_text(&self) -> String {
        let count = self.declaration.arguments;
        let parameters = (0..count)
            .map(|index| format!("p{index}: i64"))
            .collect::<Vec<_>>()
            .join(", ");
        let arguments = (0..count)
            .map(|index| format!(", InInt::new(p{index})"))
            .collect::<Vec<_>>()
            .concat();
        let result = if self.declaration.void { "" } else { " -> i64" };
        let abi = if self.abi == "C" { "C" } else { "C-unwind" };
        format!(
            "#[no_mangle]\npub unsafe extern \"{abi}\" fn {}({parameters}){result} {{ in_call_{}{count}(dep{}::{}{arguments}) }}\n",
            self.bridge(),
            self.spelling(),
            self.dependency,
            self.declaration.name
        )
    }
}

/// The helpers of `STATEMENTS` that the bridges of `stated` call.
fn bridges(stated: &[Stated<'_>]) -> String {
    let mut text = STATEMENTS.to_owned();
    let families = stated
        .iter()
        .map(|statement| (statement.spelling(), statement.declaration.arguments))
        .collect::<BTreeSet<_>>();
    for (spelling, count) in families {
        let bound = if spelling == "c" || spelling == "u" {
            "InNumber"
        } else {
            "InNothing"
        };
        let pairs = (0..count)
            .map(|index| format!("(P{index}, a{index})"))
            .collect::<Vec<_>>()
            .join(", ");
        let abi = if spelling.starts_with("c") {
            "C"
        } else {
            "C-unwind"
        };
        writeln!(
            text,
            "in_bridge!(in_call_{spelling}{count}, \"{abi}\", [{pairs} {bound}]);"
        )
        .unwrap();
    }
    for statement in stated {
        text.push_str(&statement.bridge_text());
    }
    text
}

/// The archive that `RustPackage::checked_library` leaves, with the bridge
/// of each binding the program declares, by the name of that binding.
pub(super) struct LinkedLibrary {
    pub archive: PathBuf,
    pub messages: Vec<u8>,
    pub bridges: BTreeMap<String, String>,
    /// The symbols that each package of the last Cargo run defines, by the
    /// name and version of the package.
    pub providers: Vec<(String, BTreeSet<String>)>,
}

/// The symbols that each package of a Cargo run defines, read from the index
/// of the library that Cargo names for it in its messages. Cargo identifies
/// the package there. The objects of a C library that a build script adds
/// belong to no package, so their symbols are not among these.
fn artifact_symbols(messages: &[u8], macho: bool) -> Vec<(String, BTreeSet<String>)> {
    let mut providers = Vec::new();
    for line in String::from_utf8_lossy(messages).lines() {
        let Ok(message) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let Some(id) = message["package_id"].as_str() else {
            continue;
        };
        // The library generated for the package bundles every dependency.
        if id.ends_with("#in-package-deps@0.0.0") {
            continue;
        }
        let mut symbols = BTreeSet::new();
        for file in message["filenames"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|file| file.as_str())
        {
            if let Ok(mut library) = fs::File::open(file)
                && let Some(index) = archive_symbols(&mut library, macho)
            {
                symbols.extend(index);
            }
        }
        if !symbols.is_empty() {
            // The identifier of a package in Cargo names the package and its
            // version as Cargo writes them, which differs between sources.
            providers.push((id.to_owned(), symbols));
        }
    }
    providers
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
    /// gives each one a bridge to that export, as `Stated` describes. A
    /// freestanding target has no standard library and needs a panic handler.
    fn library(&self, target: &str, stated: &[Stated<'_>]) -> String {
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
            lib.push_str(&bridges(stated));
        }
        if target == BOOT_TARGET {
            lib.insert_str(0, "#![no_std]\n#[panic_handler]\nfn panic(_: &core::panic::PanicInfo<'_>) -> ! { loop { core::hint::spin_loop() } }\n");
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
    ) -> Result<(PathBuf, Vec<u8>), String> {
        let io = |err: std::io::Error| {
            format!(
                "build the Rust dependencies of `{}` in {}: {err}",
                self.manifest.name,
                dir.display()
            )
        };
        let mut manifest = self.cargo_manifest();
        if target == BOOT_TARGET {
            manifest.push_str("\n[profile.release]\npanic = \"abort\"\n");
        }
        // `None` keeps a library that an earlier program stated bindings in.
        let keep_library = stated.is_none();
        let lib = self.library(target, stated.unwrap_or(&[]));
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
            return Err(format!(
                "Cargo did not build the Rust dependencies of `{}`: {}",
                self.manifest.name, output.status
            ));
        }
        Ok((profile.join("libin_package_deps.a"), output.stdout))
    }

    /// The number of arguments of the wrapper that the package generates
    /// under a name, when it generates one.
    fn wrapper_arguments(&self, name: &str) -> Option<usize> {
        self.crates.iter().find_map(|dependency| {
            let function = dependency.bytes_u32.as_deref()?;
            let crate_name = crate::package_discover::sanitize_symbol_component(&dependency.name);
            [("in_bytes_", 2), ("in_bytes16_", 3), ("in_buffer_", 3)]
                .into_iter()
                .find(|(prefix, _)| name == format!("{prefix}{crate_name}_{function}"))
                .map(|(_, arguments)| arguments)
        })
    }

    /// A declaration that names a wrapper of the package states the signature
    /// of that wrapper: its Int parameters and its Int result.
    fn check_wrappers(&self, declarations: &[ExternDeclaration]) -> Result<(), String> {
        for declaration in declarations {
            let Some(arguments) = self.wrapper_arguments(&declaration.name) else {
                continue;
            };
            if !declaration.supported || declaration.void || declaration.arguments != arguments {
                return Err(format!(
                    "binding `{}` does not match the wrapper the package generates under that name, which takes {arguments} Int parameters and returns Int",
                    declaration.name
                ));
            }
        }
        Ok(())
    }

    /// Report a declared name that no bridge serves and no wrapper of the
    /// package generates. Its call goes to the raw symbol, which is not
    /// checked. The call is refused when two packages of the build define
    /// that symbol, since the linker would choose between them, and it is
    /// reported when one package defines it or the archive holds it.
    fn unchecked(
        &self,
        name: &str,
        bridges: &BTreeMap<String, String>,
        providers: &[(String, BTreeSet<String>)],
        defined: Option<&std::collections::HashSet<String>>,
    ) -> Result<(), String> {
        if bridges.contains_key(name) || self.wrapper_arguments(name).is_some() {
            return Ok(());
        }
        let owners = providers
            .iter()
            .filter(|(_, symbols)| symbols.contains(name))
            .map(|(package, _)| package.as_str())
            .collect::<Vec<_>>();
        if owners.len() > 1 {
            return Err(format!(
                "Rust export `{name}` is defined by {} and no dependency states it at its root; a binding cannot choose between them",
                owners.join(" and ")
            ));
        }
        let unchecked = format!(
            "binding `{name}` of `{}` is not checked",
            self.manifest.name
        );
        if let [only] = owners.as_slice() {
            eprintln!(
                "warning: {unchecked}: the Rust package `{only}` defines it and no dependency states it at its root"
            );
        } else if defined.is_some_and(|defined| defined.contains(name)) {
            eprintln!(
                "warning: {unchecked}: the Rust archive defines it and no dependency states it at its root"
            );
        }
        Ok(())
    }

    /// Compile the crates with Cargo and link the hosted executable.
    ///
    /// `request` compiled the program object that this links, and `report`
    /// describes that compile. The object names each export by its raw
    /// symbol, so a program with a bridge to an export is lowered once more,
    /// with each of those calls named after its bridge.
    pub fn link(
        &self,
        request: &OwnedCompileRequest,
        lock: &File,
        out: &Path,
        release: bool,
        report: &OwnedCompileReport,
    ) -> Result<(), String> {
        self.check_manifest()?;
        let declarations = &report.extern_declarations;
        let dir = self.location.root.join(BUILD_DIR);
        // The hosted linker takes each member that an object still needs, so
        // a symbol of two dependencies is as ambiguous as in a freestanding
        // image. Every declaration counts as a request here.
        let library = self.checked_library(
            lock,
            &dir,
            host_target()?,
            release,
            declarations,
            &report.program_names,
        )?;
        let LinkedLibrary {
            archive,
            messages,
            bridges,
            providers,
        } = library;
        let io = |err: std::io::Error| format!("link package `{}`: {err}", self.manifest.name);
        // A bridge that took the name of a function of the program would
        // lead the call to that function.
        if let Some(bridge) = bridges
            .values()
            .find(|bridge| report.program_names.contains(bridge.as_str()))
        {
            return Err(format!(
                "bridge `{bridge}` to an export of the Rust dependencies of `{}` takes the name of the program",
                self.manifest.name
            ));
        }
        let macho = host_target()?.contains("-apple-");
        let defined = fs::File::open(&archive)
            .ok()
            .and_then(|mut file| archive_symbols(&mut file, macho))
            .map(|defined| {
                defined
                    .into_iter()
                    .collect::<std::collections::HashSet<_>>()
            });
        if let Some(defined) = &defined
            && let Some(bridge) = bridges
                .values()
                .find(|bridge| !defined.contains(bridge.as_str()))
        {
            return Err(format!(
                "the Rust library of `{}` defines no `{bridge}`, the bridge to an export it checked",
                self.manifest.name
            ));
        }
        for declaration in declarations {
            self.unchecked(&declaration.name, &bridges, &providers, defined.as_ref())?;
        }
        let lowered;
        let wide_externs = if bridges.is_empty() {
            &report.wide_externs
        } else {
            lowered = crate::owned_compile::compile_with_extern_names(request, &bridges);
            if !lowered.success {
                return Err(format!(
                    "lower the program of `{}` to call the exports of its Rust dependencies: {}",
                    self.manifest.name,
                    lowered.error.or(lowered.reason).unwrap_or_default()
                ));
            }
            &lowered.wide_externs
        };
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
                check_providers(&table, &object, &archive, wide_externs, &bridges)?;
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
// A wide binding that has a bridge refers to the archive under the name of
// that bridge.
fn check_providers(
    table: &str,
    object: &Path,
    archive: &Path,
    wide: &[(String, usize)],
    bridges: &BTreeMap<String, String>,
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
                        wide.iter().find(|(name, _)| {
                            name == symbol
                                || bridges.get(name).is_some_and(|bridge| bridge == symbol)
                        })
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
        assert_eq!(package.library("host", &[]), "pub extern crate dep0;\n");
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
            package.library("host", &[]),
            "pub extern crate dep0;\npub extern crate dep1;\npub extern crate dep2;\n"
        );
    }

    #[test]
    fn the_library_bridges_each_binding_with_the_spelling_rustc_names() {
        let (_folder, found) = package(ADDER);
        let package = found.unwrap();
        let declaration = |name: &str, arguments: usize, void: bool| ExternDeclaration {
            name: name.to_owned(),
            arguments,
            supported: true,
            void,
        };
        let add = declaration("fixture_add", 2, false);
        let release = declaration("fixture_release", 1, true);
        let mut unwinding = Stated::assumed(0, &add);
        unwinding.abi = "C-unwind";
        let source = package.library("host", &[unwinding.clone(), Stated::assumed(0, &release)]);
        // Each export has a bridge with the convention rustc named, and each
        // family of helpers that a bridge calls is defined once.
        for expected in [
            "#[no_mangle]\npub unsafe extern \"C-unwind\" fn in_bridge0_fixture_add(p0: i64, p1: i64) -> i64 { in_call_u2(dep0::fixture_add, InInt::new(p0), InInt::new(p1)) }\n",
            "#[no_mangle]\npub unsafe extern \"C\" fn in_bridge0_fixture_release(p0: i64) { in_call_cn1(dep0::fixture_release, InInt::new(p0)) }\n",
            "in_bridge!(in_call_u2, \"C-unwind\", [(P0, a0), (P1, a1) InNumber]);",
            "in_bridge!(in_call_cn1, \"C\", [(P0, a0) InNothing]);",
        ] {
            assert!(source.contains(expected), "{expected}");
        }
        // A family that no bridge calls is left out.
        assert_eq!(source.matches("in_bridge!(").count(), 2);
        assert!(!source.contains("in_call_c2"));
        // A statement still asks rustc about an export, so that it is found.
        let probe = statements();
        for expected in [
            "in_stated!(in_cn0, \"C\", [] InNothing R);",
            "in_stated!(in_u16, \"C-unwind\", [P0, P1, P2, P3, P4, P5, P6, P7, P8, P9, P10, P11, P12, P13, P14, P15] InNumber R);",
            "impl<T> InArgument for *const T {",
        ] {
            assert!(probe.contains(expected), "{expected}");
        }
        assert!(!package.library("host", &[]).contains("InArgument"));
        assert_eq!(
            Stated::assumed(0, &add).text(),
            "const _: () = { in_c2(dep0::fixture_add); };"
        );
        let release_unwinding = Stated::new(0, "C-unwind", &release, &mut BTreeSet::new());
        assert_eq!(
            release_unwinding.text(),
            "const _: () = { in_un1(dep0::fixture_release); };"
        );
        // The library states a binding only with the number of arguments it declares.
        let wide = declaration("fixture_wide", 17, false);
        assert_eq!(wide.stated(), None);
        assert_eq!(add.stated(), Some(2));
    }

    #[test]
    fn an_export_fits_only_the_arguments_and_the_result_that_are_declared() {
        let declaration = |name: &str, arguments: usize, void: bool| ExternDeclaration {
            name: name.to_owned(),
            arguments,
            supported: true,
            void,
        };
        let two = declaration("fixture_add", 2, false);
        let whole = Stated::assumed(0, &two);
        let bare = declaration("fixture_release", 1, true);
        let nothing = Stated::assumed(0, &bare);
        for (found, fits) in [
            // A panic may cross, and an Int may reach a pointer or another
            // whole number.
            (("C-unwind", "u64, u64", "u64", "fixture_add"), true),
            (
                ("C", "*const Request, *mut Report", "u32", "fixture_add"),
                true,
            ),
            (("C", "i64, i64", "_", "fixture_add"), true),
            // Another number of arguments.
            (("C", "i64", "i64", "fixture_add"), false),
            // A narrower argument and another type.
            (("C", "u32, i64", "i64", "fixture_add"), false),
            (("C", "f64, i64", "i64", "fixture_add"), false),
            // No result is not a whole number.
            (("C", "i64, i64", "()", "fixture_add"), false),
        ] {
            assert_eq!(
                whole.fits(found),
                fits,
                "{found:?} for two Int arguments and an Int result"
            );
        }
        for (found, fits) in [
            (("C", "i64", "()", "fixture_release"), true),
            // A whole number is not no result.
            (("C", "i64", "u32", "fixture_release"), false),
            (("C", "i64", "i64", "fixture_release"), false),
            (("C", "i64, i64", "()", "fixture_release"), false),
        ] {
            assert_eq!(
                nothing.fits(found),
                fits,
                "{found:?} for one Int argument and no result"
            );
        }
    }

    #[test]
    fn a_diagnostic_names_the_statement_rustc_refused() {
        let library = "pub extern crate dep0;\nconst _: () = { in_c1(dep0::a); };\nconst _: () = { in_c1(dep0::b); };\nconst _: () = { in_c1(dep0::c); };\n";
        let diagnostics = "error[E0425]: cannot find value\n --> lib.rs:2:22\n\nerror[E0308]: mismatched types\n --> lib.rs:3:22\n  = note: expected fn pointer `unsafe extern \"C\" fn(_) -> _`\n            found fn item `extern \"C-unwind\" fn(u64) -> u64 {b}`\n\nwarning: unused\n --> lib.rs:4:1\n";
        let refused = super::boot::refused_blocks(diagnostics, library, "const _:");
        // The third statement compiled, and the second names another convention.
        let mut refused_lines: Vec<(usize, &str)> = refused.into_iter().collect();
        refused_lines.sort();
        assert_eq!(
            refused_lines
                .iter()
                .map(|(position, _)| *position)
                .collect::<Vec<_>>(),
            [0, 1]
        );
        assert!(
            refused_lines[0].1.contains("E0425") && !refused_lines[0].1.contains("found fn item")
        );
        assert!(reported_all(refused_lines[1].1).contains(&("C-unwind", "u64", "u64", "b")));
        // Cargo colors a diagnostic when a terminal or a host asks for it.
        let colored = "error\x1b[1m[E0308]\x1b[0m: mismatched types\n \x1b[2m--> \x1b[0m\x1b[32mlib.rs\x1b[0m\x1b[2m:\x1b[0m\x1b[32m3\x1b[0m\x1b[2m:\x1b[0m\x1b[32m22\x1b[0m\n\
                     \x1b[1m\x1b[35m= note\x1b[0m\x1b[1m: expected fn pointer `unsafe extern \"C\" fn(_) -> _`\x1b[0m\n\
                     \x1b[1m          found \x1b[0m\x1b[1mfn item\x1b[0m `extern \"C-unwind\" fn(u64) -> u64 {b}`\n";
        let plain = plain(colored);
        assert_eq!(plain.lines().nth(1), Some(" --> lib.rs:3:22"));
        let refused = super::boot::refused_blocks(&plain, library, "const _:");
        assert_eq!(refused.keys().copied().collect::<Vec<_>>(), [1]);
        assert!(reported_all(refused[&1]).contains(&("C-unwind", "u64", "u64", "b")));
        // rustc ends a report with one hint, which names the first of several codes.
        let last = "error[E0308]: mismatched types\n --> lib.rs:3:22\n\nFor more information about this error, try `rustc --explain E0425`.\nerror: could not compile `x` (lib) due to 2 previous errors\n";
        let refused = super::boot::refused_blocks(last, library, "const _:");
        // The report points at the second of the three statements.
        assert_eq!(refused.keys().copied().collect::<Vec<_>>(), [1]);
        assert_eq!(super::boot::code(refused[&1]), "[E0308]");
    }

    #[test]
    fn the_symbol_table_names_what_an_archive_defines() {
        let listed = "libadder.a[adder.o]: rust_add T 0 5\nlibadder.a[first.o]: shared W 0 5\nlibadder.a[first.o]: shared T 0 10\nlibadder.a[adder.o]: in_bytes_adder_sum T 0 5\nlibadder.a[adder.o]: vector T 0 2f\nlibadder.a[adder.o]: undefined U 0 5\n";
        let counts = super::boot::symbols_of(listed);
        let mut names = counts.keys().cloned().collect::<Vec<_>>();
        names.sort();
        assert_eq!(
            names,
            [
                "in_bytes_adder_sum".to_owned(),
                "rust_add".to_owned(),
                "shared".to_owned(),
                "vector".to_owned()
            ]
        );
        // A name that one member defines twice counts once.
        assert_eq!(counts["shared"], 1);
        assert_eq!(counts["rust_add"], 1);
        assert!(super::boot::symbols_of("").is_empty());
    }

    #[test]
    fn a_default_version_of_a_symbol_defines_its_name_once_per_member() {
        // GNU nm lists a symbol that a `.symver` directive gives a default
        // version under `name@@version`. The linker binds the name without
        // the version to it.
        // A symbol under an alias has no size in the listing.
        let counts = super::boot::symbols_of("liba.a[first.o]: hook@@V1 T 0 \n");
        let names: Vec<String> = counts.keys().cloned().collect();
        assert_eq!(names, ["hook".to_owned()]);
        assert_eq!(counts["hook"], 1);
        // Two versions and the plain name in one member are one provider.
        let counts = super::boot::symbols_of(
            "liba.a[first.o]: hook@@V1 T 0 5\nliba.a[first.o]: hook@@V2 T 0 5\nliba.a[first.o]: hook T 0 10\nliba.a[first.o]: shared W 0 5\n",
        );
        assert_eq!(counts["hook"], 1);
        // In two members they are two, and the linker would choose.
        let counts = super::boot::symbols_of(
            "liba.a[first.o]: hook@@V1 T 0 5\nliba.a[second.o]: hook@@V2 T 0 5\n",
        );
        assert_eq!(counts["hook"], 2);
        let counts = super::boot::symbols_of(
            "liba.a[first.o]: hook@@V1 T 0 5\nliba.a[second.o]: hook T 0 10\n",
        );
        assert_eq!(counts["hook"], 2);
        // A version that is not the default defines no name without it.
        let counts = super::boot::symbols_of("liba.a[first.o]: hook@V1 T 0 5\n");
        let names: Vec<String> = counts.keys().cloned().collect();
        assert_eq!(names, ["hook@V1".to_owned()]);
    }

    #[test]
    fn the_live_references_of_a_linked_image_are_read() {
        // The relocations that a link with `--emit-relocs` keeps. A symbol of
        // the image has an address; one that nothing defines has none. The
        // type of a relocation does not tell a call from a load: the
        // instruction before it does.
        let base = 0x101000u64;
        let entry = |at: usize, kind: &str, value: u64, name: &str| {
            format!(
                "{:x}  {:x} {kind} {value:016x} {name} + 0",
                base + at as u64,
                5
            )
        };
        let listed = [
            entry(0x10, "R_X86_64_PLT32", 0, "provider"),
            entry(0x20, "R_X86_64_GOTPCREL", 0, "tagged-report"),
            entry(0x30, "R_X86_64_GOTPCREL", 0, "data_cell"),
            entry(0x40, "R_X86_64_PLT32", base + 8, "bridge"),
        ]
        .join("\n");
        let mut text = vec![0u8; 0x60];
        // A call rel32 ends in E8. A call through the table ends in FF 15.
        text[0x0F] = 0xE8;
        text[0x1E] = 0xFF;
        text[0x1F] = 0x15;
        // A load of a cell of data ends in other bytes.
        text[0x2E] = 0x48;
        text[0x2F] = 0x8B;
        // Its refusal names the eight bytes before the relocation, its
        // displacement and the eight bytes after it. The text goes on.
        text[0x28] = 0xAA;
        text[0x3B] = 0xBB;
        text[0x3C] = 0xCC;
        let (calls, other) = super::boot::live_references(&listed, &text, base);
        let names: Vec<String> = calls.keys().cloned().collect();
        assert_eq!(names, ["provider".to_owned(), "tagged-report".to_owned()]);
        assert_eq!(
            calls["tagged-report"],
            BTreeSet::from(["R_X86_64_GOTPCREL".to_owned()])
        );
        let names: Vec<String> = other.keys().cloned().collect();
        assert_eq!(names, ["data_cell".to_owned()]);
        assert!(
            other["data_cell"]
                .iter()
                .all(|place| place.contains("at 0x101030"))
        );
        let [place] = other["data_cell"].iter().collect::<Vec<_>>()[..] else {
            panic!("one place names the refusal");
        };
        let (_, bytes) = place.split_once("bytes ").expect("the refusal names bytes");
        let bytes = bytes.split_whitespace().collect::<Vec<_>>();
        // Eight bytes before the relocation, its four and eight after it.
        assert_eq!(bytes.len(), 20, "{place}");
        assert_eq!(bytes[0], "aa");
        assert_eq!(bytes[19], "bb");
        // A call that is the last instruction of the text.
        let listed = entry(0x5B, "R_X86_64_GOTPCREL", 0, "last-call");
        text[0x59] = 0xFF;
        text[0x5A] = 0x15;
        let (calls, other) = super::boot::live_references(&listed, &text, base);
        let names: Vec<String> = calls.keys().cloned().collect();
        assert_eq!(names, ["last-call".to_owned()]);
        assert!(other.is_empty());
        // A jump through the table of addresses, by which a compiler ends a
        // function that calls another one in its place.
        text[0x59] = 0xFF;
        text[0x5A] = 0x25;
        let listed = entry(0x5B, "R_X86_64_GOTPCREL", 0, "last-jump");
        let (calls, other) = super::boot::live_references(&listed, &text, base);
        let names: Vec<String> = calls.keys().cloned().collect();
        assert_eq!(names, ["last-jump".to_owned()]);
        assert!(other.is_empty());
        // A jump rel32, by which a compiler that builds without position
        // independent code ends a function that calls another one in its
        // place. It can be the last instruction of the text.
        text[0x5A] = 0xE9;
        let listed = entry(0x5B, "R_X86_64_PLT32", 0, "last-jump-direct");
        let (calls, other) = super::boot::live_references(&listed, &text, base);
        let names: Vec<String> = calls.keys().cloned().collect();
        assert_eq!(names, ["last-jump-direct".to_owned()]);
        assert!(other.is_empty());
        // A call through a register that the table of addresses filled:
        // `mov r11, [rip + disp]` and then `call r11`.
        text[0x4D] = 0x4C;
        text[0x4E] = 0x8B;
        text[0x4F] = 0x1D;
        text[0x54] = 0x41;
        text[0x55] = 0xFF;
        text[0x56] = 0xD3;
        let listed = entry(0x50, "R_X86_64_GOTPCREL", 0, "through-register");
        let (calls, other) = super::boot::live_references(&listed, &text, base);
        let names: Vec<String> = calls.keys().cloned().collect();
        assert_eq!(names, ["through-register".to_owned()]);
        assert!(other.is_empty());
        let (calls, other) = super::boot::live_references("ld: cannot find kernel.o", &[], base);
        assert!(calls.is_empty() && other.is_empty());
    }

    #[test]
    fn the_live_references_know_a_call_through_any_register() {
        // A compiler loads the address into a register and then calls or
        // jumps through it. For a register of the low eight that instruction
        // has two bytes, as `FF D0` for `call rax`, and for one of the high
        // eight it has three, which begin with the prefix 0x41. Either can be
        // the last instruction of the text.
        let base = 0x101000u64;
        // A text of sixteen bytes, the load of a register, its displacement
        // and what follows it.
        let read = |name: &str, load: &[u8; 3], after: &[u8]| {
            let mut text = vec![0u8; 16];
            text.extend_from_slice(load);
            text.extend_from_slice(&[0; 4]);
            text.extend_from_slice(after);
            let listed = format!(
                "{:x}  {:x} R_X86_64_GOTPCREL {:016x} {name} + 0",
                base + 19,
                5,
                0
            );
            super::boot::live_references(&listed, &text, base)
        };
        // `mov rax, [rip + disp32]`, `mov rdi, [rip + disp32]`,
        // `mov r10, [rip + disp32]` and `mov r11, [rip + disp32]`.
        let rax: &[u8; 3] = &[0x48, 0x8B, 0x05];
        let r10: &[u8; 3] = &[0x4C, 0x8B, 0x15];
        let r11: &[u8; 3] = &[0x4C, 0x8B, 0x1D];
        // The call or the jump through the register ends the text.
        for (name, load, after) in [
            ("rax-call", rax, &[0xFF, 0xD0][..]),
            ("rax-jump", rax, &[0xFF, 0xE0]),
            ("rdi-call", &[0x48, 0x8B, 0x3D], &[0xFF, 0xD7]),
            ("r10-call", r10, &[0x41, 0xFF, 0xD2]),
            ("r11-jump", r11, &[0x41, 0xFF, 0xE3]),
        ] {
            let (calls, other) = read(name, load, after);
            assert!(
                calls.contains_key(name) && !other.contains_key(name),
                "{name}"
            );
        }
        // Code follows the call through the register.
        let (calls, other) = read("rax-then-more", rax, &[0xFF, 0xD0, 0xC3, 0x90]);
        assert!(calls.contains_key("rax-then-more") && !other.contains_key("rax-then-more"));
        // What follows the load goes through another register, or is no call
        // at all. The load is a reference of another kind, and it is refused
        // with its place and the bytes around it.
        for (name, load, after) in [
            ("another-register", rax, &[0xFF, 0xD3][..]),
            ("a-high-register", rax, &[0x41, 0xFF, 0xD0]),
            ("without-the-prefix", r10, &[0xFF, 0xD2]),
            ("through-the-table", rax, &[0xFF, 0x15, 0, 0, 0, 0]),
            ("a-return", rax, &[0xC3]),
            ("a-move", rax, &[0x48, 0x89, 0xC0]),
            ("one-byte", rax, &[0xFF]),
            ("nothing", rax, &[]),
        ] {
            let (calls, other) = read(name, load, after);
            assert!(
                !calls.contains_key(name) && other.contains_key(name),
                "{name}"
            );
        }
        // The refusal names the relocation and its place.
        let (_, other) = read("cut", rax, &[0xC3]);
        let place = &other["cut"];
        assert!(
            place
                .iter()
                .any(|place| place.contains("R_X86_64_GOTPCREL at 0x101013, bytes ")),
            "{place:?}"
        );
    }

    #[test]
    fn the_blocks_extern_of_the_sources_of_a_crate_state_their_functions() {
        // The toolchain states the signature of a declaration that is private
        // to a crate in no other way than the plain text of the crate.
        let declared = super::boot::crate_declarations;
        let function = |name: &str, parameters: Option<usize>| super::boot::Declared {
            name: name.to_owned(),
            parameters,
        };
        // libc, in `src/windows/mod.rs`: a line comment lies between the
        // attribute and the function, and one function is variadic.
        assert_eq!(
            declared(
                r#"extern "C" {
    #[link_name = "_execlpe"]
    pub fn execlpe(path: *const c_char, arg0: *const c_char, ...) -> intptr_t;
    #[link_name = "_execv"]
    // DIFF(main): changed to `intptr_t` in e77f551de9
    pub fn execv(prog: *const c_char, argv: *const *const c_char) -> intptr_t;
}
"#
            ),
            [function("_execlpe", None), function("_execv", Some(2))]
        );
        // apple-cf, in `src/raw/generated.rs`: the link name holds an escape,
        // a doc comment follows the attribute and the parameters lie on
        // several lines.
        assert_eq!(
            declared(
                r#"extern "C" {
    #[link_name = "\u{1}_dispatch_queue_create_with_target$V2"]
    /// Apple SDK function `dispatch_queue_create_with_target`.
    pub fn dispatch_queue_create_with_target(
        label: *const ::core::ffi::c_char,
        attr: dispatch_queue_attr_t,
        qos_class: dispatch_qos_class_t,
        relative_priority: ::core::ffi::c_int,
    ) -> dispatch_queue_attr_t;
}
"#
            ),
            [function(
                "\u{1}_dispatch_queue_create_with_target$V2",
                Some(4)
            )]
        );
        // A line that holds only a line comment, and comments inside the list.
        assert_eq!(
            declared(
                r#"#[cfg(unix)]
extern "C" {
    #[link_name = "bare"]
    //
    fn bare(a: i64, // one, with a comma
        b: (i64, i64), /* two, with a comma */ c: i64) -> i64;
}
"#
            ),
            [function("bare", Some(3))]
        );
        // A function without a link name is declared under its own name.
        assert_eq!(
            declared(
                r#"extern "C" {
    fn malloc(size: usize) -> *mut c_void;
    fn r#type(a: i32, b: i32) -> i32;
}
"#
            ),
            [function("malloc", Some(1)), function("type", Some(2))]
        );
        // The forms of a declaration that crates use, and a static that takes
        // no link name.
        assert_eq!(
            declared(
                r#"pub unsafe extern "C" {
    safe fn fill(dest: *mut u8, len: usize) -> i32;
    pub(crate) fn timerfd_create(clockid: c_int, flags: c_int) -> c_int;
    pub unsafe fn other();
    #[link_name = "before_static"]
    pub static S: i32;
    #[link_name = "after"]
    fn after(a: i64);
}
"#
            ),
            [
                function("fill", Some(2)),
                function("timerfd_create", Some(2)),
                function("other", Some(0)),
                function("after", Some(1)),
            ]
        );
        // wasip2 declares one name under two configurations.
        assert_eq!(
            declared(
                r#"pub fn now() -> Instant { unsafe {
    #[cfg(target_arch = "wasm32")]
    #[link(wasm_import_module = "wasi:clocks/monotonic-clock@0.2.12")]
    unsafe extern "C" {
        #[link_name = "now"]
        fn wit_import0() -> i64;
    }
    #[cfg(not(target_arch = "wasm32"))]
    unsafe extern "C" fn wit_import0() -> i64 { unreachable!() }
    #[cfg(target_arch = "wasm64")]
    unsafe extern "C" {
        #[link_name = "now"]
        fn wit_import1(x: *mut u8) -> i64;
    }
    0
} }
"#
            ),
            [function("now", Some(0)), function("now", Some(1))]
        );
        assert_eq!(
            declared(
                r#"extern "C" {
    #[link_name = "generic"]
    #[allow(dead_code)]
    pub fn generic<T: Copy, U>(a: T, b: Vec<U>, c: HashMap<K, Vec<(u8, u8)>, S>, d: Result<fn() -> u8, Error>) -> T;
}
"#
            ),
            [function("generic", Some(4))]
        );
    }

    #[test]
    fn link_names_under_a_condition_and_the_operators_of_constant_generics_are_read() {
        // The reader follows the attributes of a function wherever they give
        // its link name.
        let declared = super::boot::crate_declarations;
        let function = |name: &str, parameters: Option<usize>| super::boot::Declared {
            name: name.to_owned(),
            parameters,
        };
        // libc gives most of its link names through `cfg_attr`. The function
        // is then declared under that name and under its own.
        assert_eq!(
            declared(
                r#"extern "C" {
    #[cfg_attr(gnu_file_offset_bits64, link_name = "lseek64")]
    pub fn lseek(fd: c_int, offset: off_t, whence: c_int) -> off_t;
    #[cfg_attr(target_os = "linux", link_name = "fallocate64")]
    #[cfg(target_os = "linux")]
    pub fn fallocate(fd: c_int, mode: c_int, offset: off_t, len: off_t) -> c_int;
}
"#
            ),
            [
                function("lseek64", Some(3)),
                function("lseek", Some(3)),
                function("fallocate64", Some(4)),
                function("fallocate", Some(4)),
            ]
        );
        // Every link name of the attributes of a function is kept.
        assert_eq!(
            declared(
                r#"extern "C" {
    #[link_name = "first"]
    #[link_name = "second"]
    pub fn twice_named(a: i64) -> i64;
}
"#
            ),
            [function("first", Some(1)), function("second", Some(1))]
        );
        assert_eq!(
            declared(
                r#"extern "C" {
    #[cfg(unix)]
    #[link_name = "under-cfg"]
    fn named(a: i64, b: i64) -> i64;
}
"#
            ),
            [function("under-cfg", Some(2)), function("named", Some(2))]
        );
        // The operators of an expression of constant generics end no group.
        assert_eq!(
            declared(
                r#"extern "C" {
    fn shl(a: [u8; SIZE << 2], b: u32) -> u32;
    fn shr(a: [u8; SIZE >> 2], b: u32) -> u32;
    fn both(a: [u8; (SIZE << 2) >> 1], b: u32) -> u32;
}
"#
            ),
            [
                function("shl", Some(2)),
                function("shr", Some(2)),
                function("both", Some(2)),
            ]
        );
        // An attribute of the kind that follows another one after the
        // condition gives its link name too, and the kind may nest.
        assert_eq!(
            declared(
                r#"extern "C" {
    #[cfg_attr(unix, doc = "d", link_name = "y")]
    pub fn f(a: i64);
    #[cfg_attr(unix, cfg_attr(all(), link_name = "z"))]
    fn g(a: i64, b: i64);
}
"#
            ),
            [
                function("y", Some(1)),
                function("f", Some(1)),
                function("z", Some(2)),
                function("g", Some(2))
            ]
        );
        // The nested kind may follow another attribute after the condition.
        // A reader that took one attribute after the condition lost this
        // form.
        assert_eq!(
            declared(
                r#"extern "C" {
    #[cfg_attr(a, doc = "x", cfg_attr(b, link_name = "c"))]
    fn h(a: i64);
}
"#
            ),
            [function("c", Some(1)), function("h", Some(1))]
        );
        // A comma inside the condition of libc lies inside a group.
        assert_eq!(
            declared(
                r#"extern "C" {
    #[cfg_attr(all(target_os = "freebsd", freebsd11), link_name = "statfs@FBSD_1.0")]
    pub fn statfs(buf: *mut statfs_t) -> c_int;
}
"#
            ),
            [
                function("statfs@FBSD_1.0", Some(1)),
                function("statfs", Some(1))
            ]
        );
    }

    #[test]
    fn every_literal_of_a_string_in_a_block_extern_is_read() {
        let declared = super::boot::crate_declarations;
        let function = |name: &str, parameters: Option<usize>| super::boot::Declared {
            name: name.to_owned(),
            parameters,
        };
        // A parenthesis inside a string in the attribute of a parameter ends
        // no group, and a quote is no group either.
        assert_eq!(
            declared(
                r##"extern "C" {
    fn paren(#[doc = ")"] a: i64, b: i32) -> i32;
    fn raw(#[doc = r#""quoted" (x)"#] a: i64, b: i32) -> i32;
    fn life(x: &'a str, y: &'b str) -> &'a str;
    fn bytes(a: [u8; b"x".len()], b: u8) -> u8;
}
"##
            ),
            [
                function("paren", Some(2)),
                function("raw", Some(2)),
                function("life", Some(2)),
                function("bytes", Some(2)),
            ]
        );
        // A macro takes no link name to the next function.
        assert_eq!(
            declared(
                r#"extern "C" {
    #[link_name = "kept"]
    some_macro!();
    fn next(a: i64);
    #[link_name = "also-kept"]
    other!(a, b);
    pub fn last(b: i64, c: i64);
}
"#
            ),
            [function("next", Some(1)), function("last", Some(2))]
        );
        // A raw string is a link name, and a quote inside a raw string does
        // not end the attribute that holds it.
        assert_eq!(
            declared(
                r##"extern "C" {
    #[doc = r#"a " b"#]
    #[link_name = "real"]
    fn real(a: i64);
    #[link_name = r#"raw-name"#]
    fn raw_fn(a: i64, b: i64);
}
"##
            ),
            [function("real", Some(1)), function("raw-name", Some(2))]
        );
        // The reader reads a literal of a C string like any other literal of a
        // string, although rustc refuses it as a link name.
        assert_eq!(
            declared(r#"extern "C" { #[link_name = c"x"] fn y(); fn z(a: i32); }"#),
            [function("x", Some(0)), function("z", Some(1))]
        );
        // A calling convention written as a raw string opens the block.
        assert_eq!(
            declared(r##"extern r#"C"# { fn raw_abi(a: i64, b: i64) -> i64; }"##),
            [function("raw_abi", Some(2))]
        );
        // A raw string of two hashes keeps its backslashes, as no escape.
        assert_eq!(
            declared(
                r###"extern "C" {
    #[link_name = r##"a\nb"##]
    fn two(a: i64);
}
"###
            ),
            [super::boot::Declared {
                name: "a\\nb".to_owned(),
                parameters: Some(1)
            }]
        );
    }

    #[test]
    fn a_nesting_of_cfg_attr_too_deep_states_no_count_and_costs_no_stack() {
        // Each level of `cfg_attr` costs a frame of the stack, and a file of
        // a crate could hold more levels than the stack holds frames. The
        // reader stops after a few levels.
        let text = |levels: usize| {
            format!(
                "extern \"C\" {{ #[{}link_name = \"deep\"{}] fn deep(a: i64, b: i64); }}",
                "cfg_attr(all(), ".repeat(levels),
                ")".repeat(levels)
            )
        };
        let function = |name: &str, parameters: Option<usize>| super::boot::Declared {
            name: name.to_owned(),
            parameters,
        };
        // The link name and the own name, since the link name is conditional.
        assert_eq!(
            super::boot::crate_declarations(&text(8)),
            [function("deep", Some(2)), function("deep", Some(2))]
        );
        // Beyond the levels that the reader reads, the function states no
        // declaration, whatever stack the reader runs on. A thread of 2 MiB
        // overflowed on 5,000 levels before the reader stopped.
        assert!(super::boot::crate_declarations(&text(1_000)).is_empty());
        let deep = text(50_000);
        let thread = std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(move || super::boot::crate_declarations(&deep))
            .unwrap();
        assert!(thread.join().unwrap().is_empty());
    }

    #[test]
    fn what_a_comment_a_string_or_a_trait_states_is_no_declaration() {
        // The text is read as the compiler reads it.
        let declared = super::boot::crate_declarations;
        let function = |name: &str, parameters: Option<usize>| super::boot::Declared {
            name: name.to_owned(),
            parameters,
        };
        assert_eq!(
            declared(
                r##"extern "C" {
    /* #[link_name = "hidden"] fn hidden(a: i64, b: i64); /* #[link_name = "nested"] fn nested(); */ */
    // #[link_name = "commented"] fn commented(a: i64);
    #[link_name = "real"] fn real(a: i64);
}
const TEXT: &str = "extern \"C\" { #[link_name = \"in_string\"] fn in_string(); }";
const RAW: &str = r#"extern "C" { #[link_name = "in_raw"] fn in_raw(a, b); }"#;
trait Clock { fn now(&self, a: i64) -> i64; }
"##
            ),
            [function("real", Some(1))]
        );
        assert!(
            declared(
                r#"fn f() {} // #[link_name = "tail"] fn tail(a: i64, b: i64);
"#
            )
            .is_empty()
        );
    }

    #[test]
    fn the_reader_of_declarations_ends_on_text_that_never_closes() {
        // Text that a comment, a string, a group or a list leaves open runs to
        // its end, and nothing is read from it that is not there.
        for (name, source) in [
            (r"nothing", r""),
            // An attribute that never closes: on its bracket, on a character
            // of several bytes and on an apostrophe.
            (r"open attribute", r#"extern "C" { #["#),
            (r"multibyte in an attribute", r#"extern "C" { #[doc = "é"#),
            (r"apostrophe in an attribute", r#"extern "C" { #[doc = ""#),
            (r"lone apostrophe", r"'"),
            (r"apostrophe and punctuation", "'\u{2014}"),
            (r"slashes", r"//"),
            (r"comment", r"/*"),
            (r"comment with slash", r"/* /* */"),
            (r"quote", r#"""#),
            (r"raw string", r#"r#""#),
            (r"raw string open", r#"r#"abc"#),
            (r"apostrophe", r"'"),
            (r"three", r"'''"),
            (r"escape", r"'\''"),
            (r"extern", r"extern"),
            (r"extern quote", r#"extern ""#),
            (r"extern brace", r#"extern "C" {"#),
            (r"function", r#"extern "C" { fn f("#),
            (r"generics", r#"extern "C" { #[link_name = "g"] fn g<T("#),
            (r"attribute", r#"#[link_name = ""#),
            (r"code point", r#"#[link_name = "\u{"#),
            (r"byte", r#"#[link_name = "\x4"#),
            (
                r"macro",
                r#"macro_rules! m { () => { extern "C" { #[link_name = "lit"] fn $n($t: i64); } } }"#,
            ),
        ] {
            let found = super::boot::crate_declarations(source);
            assert!(
                found.iter().all(|found| found.parameters.is_none()),
                "{name}: {found:?}"
            );
        }
        // A link name that an attribute gives in a form that cannot be read
        // states no declaration of the function that follows it.
        assert_eq!(
            super::boot::crate_declarations(
                r#"extern "C" { #[link_name = "\q"] fn y(); fn z(a: i32); }"#,
            ),
            [super::boot::Declared {
                name: "z".to_owned(),
                parameters: Some(1)
            }]
        );
    }

    #[test]
    fn declarations_that_count_other_arguments_allow_the_program_when_one_agrees() {
        // A crate may declare one name with different counts under different
        // configurations, and the declaration that holds is not known.
        let agree = super::boot::counts_agree;
        // Nothing states the name, or nothing readable does.
        assert!(agree(&[], 3));
        assert!(agree(&[None], 3));
        assert!(agree(&[Some(1), None], 1));
        // Readable declarations exist and none counts the arguments.
        assert!(!agree(&[Some(1), None], 2));
        assert!(!agree(&[Some(0), Some(1)], 2));
        assert!(agree(&[Some(0), Some(1)], 1));
    }

    /// An archive with one member, as `ar` writes it: a header of 60 bytes
    /// with a name, a modification time, an owner, a group, a mode, a size and
    /// an ending, then the bytes of the member, padded to an even place.
    fn archive_member(name: &str, data: &[u8]) -> Vec<u8> {
        let mut member =
            format!("{name:<16}{:<12}{:<6}{:<6}{:<8}", "0", "0", "0", "100644").into_bytes();
        member.extend_from_slice(format!("{:<10}", data.len()).as_bytes());
        member.extend_from_slice(b"`\n");
        debug_assert_eq!(member.len(), 60);
        member.extend_from_slice(data);
        if data.len() % 2 == 1 {
            member.push(b'\n');
        }
        member
    }

    #[test]
    fn an_archive_index_names_its_symbols_without_a_tool() {
        let mut gnu = b"!<arch>\n".to_vec();
        // The index of GNU `ar`: a count and the places of the members, from
        // the far end of the number to the near one, then the names.
        let mut index = 3u32.to_be_bytes().to_vec();
        index.extend_from_slice(&[0; 12]);
        index.extend_from_slice(b"rust_add\0shared\0in_bridge0_shared\0");
        gnu.extend(archive_member("/", &index));
        gnu.extend(archive_member("adder.o", &[0; 8]));
        // The index of BSD `ar`: the number of bytes of the entries, the
        // entries, each a place in the table of names and an offset to a
        // member, the number of bytes of that table, and the table, all in
        // the order of the machine.
        let mut table = Vec::new();
        let mut entries = Vec::new();
        for name in ["shared", "total"] {
            entries.extend_from_slice(&u32::try_from(table.len()).unwrap().to_ne_bytes());
            entries.extend_from_slice(&[0; 4]);
            table.extend_from_slice(name.as_bytes());
            table.push(0);
        }
        let mut data = (entries.len() as u32).to_ne_bytes().to_vec();
        data.extend_from_slice(&entries);
        data.extend_from_slice(&u32::try_from(table.len()).unwrap().to_ne_bytes());
        data.extend_from_slice(&table);
        let mut bsd = b"!<arch>\n".to_vec();
        // The name field of the header holds the length of a name that
        // follows the header, and that name follows the sixty bytes of
        // the header. The size of the member counts the name as well.
        let mut header = b"#1/12           ".to_vec();
        header.extend_from_slice(format!("{:<12}", 0).as_bytes());
        header.extend_from_slice(format!("{:<6}", 0).as_bytes());
        header.extend_from_slice(format!("{:<6}", 0).as_bytes());
        header.extend_from_slice(b"100644  ");
        header.extend_from_slice(format!("{:<10}", data.len() + 12).as_bytes());
        header.extend_from_slice(b"`\n");
        assert_eq!(header.len(), 60);
        bsd.extend(header);
        bsd.extend_from_slice(b"__.SYMDEF\0\0\0");
        bsd.extend_from_slice(&data);
        for (index, (bytes, expected)) in [
            (gnu, vec!["in_bridge0_shared", "rust_add", "shared"]),
            (bsd, vec!["shared", "total"]),
        ]
        .into_iter()
        .enumerate()
        {
            let path = std::env::temp_dir().join(format!("in-archive-index-{index}"));
            fs::write(&path, &bytes).unwrap();
            let names = fs::File::open(&path)
                .ok()
                .and_then(|mut file| archive_symbols(&mut file, false))
                .expect("an index that can be read");
            fs::remove_file(&path).unwrap();
            assert_eq!(names.into_iter().collect::<Vec<_>>(), expected);
        }
        for (index, bytes) in [
            b"!<arch>\nnot an archive".as_slice(),
            b"not an archive".as_slice(),
        ]
        .into_iter()
        .enumerate()
        {
            let path = std::env::temp_dir().join(format!("in-archive-index-{index}"));
            fs::write(&path, bytes).unwrap();
            assert_eq!(
                fs::File::open(&path)
                    .ok()
                    .and_then(|mut file| archive_symbols(&mut file, false)),
                None
            );
            fs::remove_file(&path).unwrap();
        }
    }

    /// Reads an archive from bytes through the reader, as a file does.
    fn read_archive(bytes: &[u8], macho: bool) -> Option<BTreeSet<String>> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        // Tests run at the same time, so each reads a file of its own.
        static READS: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "in-archive-index-read-{}-{}",
            std::process::id(),
            READS.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&path, bytes).unwrap();
        let names = fs::File::open(&path)
            .ok()
            .and_then(|mut file| archive_symbols(&mut file, macho));
        fs::remove_file(&path).unwrap();
        names
    }

    #[test]
    fn an_underscore_is_left_off_a_symbol_of_macho_only() {
        // Mach-O stores `_shared` for a symbol `shared`, and `__two` for one
        // that begins with an underscore of its own. An archive of ELF keeps
        // both as they are.
        let mut index = 2u32.to_be_bytes().to_vec();
        index.extend_from_slice(&[0; 8]);
        index.extend_from_slice(b"_shared\0__two\0");
        let mut archive = b"!<arch>\n".to_vec();
        archive.extend(archive_member("/", &index));
        assert_eq!(
            read_archive(&archive, true),
            Some(BTreeSet::from(["shared".to_owned(), "_two".to_owned()]))
        );
        assert_eq!(
            read_archive(&archive, false),
            Some(BTreeSet::from(["_shared".to_owned(), "__two".to_owned()]))
        );
    }

    #[test]
    fn a_gnu_index_with_wide_counts_and_offsets_is_read() {
        // An index of eight-byte counts and offsets, `/SYM64/`, holds one
        // symbol that a member at an offset beyond four bytes defines.
        let mut index = 1u64.to_be_bytes().to_vec();
        index.extend_from_slice(&200u64.to_be_bytes());
        index.extend_from_slice(b"shared\0");
        let mut archive = b"!<arch>\n".to_vec();
        archive.extend(archive_member("/SYM64/", &index));
        assert_eq!(
            read_archive(&archive, false),
            Some(BTreeSet::from(["shared".to_owned()]))
        );
    }

    #[test]
    fn a_malformed_index_is_no_index() {
        // A BSD index whose entries and table of names are `entries` and
        // `table`, in a member with a name after its header.
        let bsd = |entries: &[u8], table: &[u8]| -> Vec<u8> {
            let mut data = (entries.len() as u32).to_ne_bytes().to_vec();
            data.extend_from_slice(entries);
            data.extend_from_slice(&(table.len() as u32).to_ne_bytes());
            data.extend_from_slice(table);
            let mut archive = b"!<arch>\n".to_vec();
            archive.extend(archive_member("#1/12", b"__.SYMDEF\0\0\0"));
            // The member holds the twelve bytes of its name and the index.
            archive[56..66].copy_from_slice(format!("{:<10}", data.len() + 12).as_bytes());
            archive.truncate(68);
            archive.extend_from_slice(b"__.SYMDEF\0\0\0");
            archive.extend_from_slice(&data);
            archive
        };
        // One entry and a half: an entry that is cut short makes the index
        // malformed, since a name may be missing from it.
        let mut cut = 0u32.to_ne_bytes().to_vec();
        cut.extend_from_slice(&[0; 4]);
        cut.extend_from_slice(&7u32.to_ne_bytes());
        cut.extend_from_slice(&[0; 3]);
        assert_eq!(
            read_archive(&bsd(&cut, b"shared\0total\0"), false),
            None,
            "an index with an entry that is cut short"
        );
        // An entry whose place in the table of names lies beyond every
        // table. The first number of an entry is that place.
        let mut beyond = u32::MAX.to_ne_bytes().to_vec();
        beyond.extend_from_slice(&[0; 4]);
        assert_eq!(
            read_archive(&bsd(&beyond, b"shared\0"), false),
            None,
            "an index with a place beyond its table"
        );
        // A table of three bytes that ends before the name it holds does.
        assert_eq!(
            read_archive(&bsd(&[0u8; 8], &b"shared\0"[..3]), false),
            None,
            "an index whose table ends before a name"
        );
        // Entries that declare more bytes than the index holds.
        let mut data = 16u32.to_ne_bytes().to_vec();
        data.extend_from_slice(&[0u8; 8]);
        let mut archive = b"!<arch>\n".to_vec();
        archive.extend(archive_member("#1/12", b"__.SYMDEF\0\0\0"));
        archive[56..66].copy_from_slice(format!("{:<10}", data.len() + 12).as_bytes());
        archive.truncate(68);
        archive.extend_from_slice(b"__.SYMDEF\0\0\0");
        archive.extend_from_slice(&data);
        assert_eq!(
            read_archive(&archive, false),
            None,
            "an index that runs past its end"
        );
    }

    #[test]
    fn a_member_with_an_odd_long_name_is_followed_by_its_index() {
        // A name of thirteen bytes and a payload of one byte make a member of
        // fourteen bytes, which needs no second byte of padding.
        let mut named = b"!<arch>\n".to_vec();
        named.extend(archive_member("#1/13", &[b'n'; 14]));
        let mut index = 1u32.to_be_bytes().to_vec();
        index.extend_from_slice(&[0; 4]);
        index.extend_from_slice(b"shared\0");
        named.extend(archive_member("/", &index));
        assert_eq!(
            read_archive(&named, false),
            Some(BTreeSet::from(["shared".to_owned()]))
        );
    }

    /// An archive of GNU `ar` whose index names real members: the offsets
    /// of the index are the places of their headers. `wide` selects the
    /// index of eight-byte numbers.
    fn gnu_archive_with_members(wide: bool) -> Vec<u8> {
        let members = [("first.o", "first"), ("second.o", "second")];
        let mut names = Vec::new();
        for (_, symbol) in members {
            names.extend_from_slice(symbol.as_bytes());
            names.push(0);
        }
        // The index counts its members, names the place of the header of
        // each, and ends with the names. A member of an odd size, the index
        // included, takes one byte of padding.
        let width = if wide { 8 } else { 4 };
        let index_size = width * (1 + members.len()) + names.len();
        let first = 8 + 60 + index_size + index_size % 2;
        // A member holds a header of sixty bytes and eight bytes of data.
        let second = first + 68;
        let mut index = Vec::new();
        for number in [members.len(), first, second] {
            let number = u64::try_from(number).unwrap();
            if wide {
                index.extend_from_slice(&number.to_be_bytes());
            } else {
                index.extend_from_slice(&u32::try_from(number).unwrap().to_be_bytes());
            }
        }
        index.extend_from_slice(&names);
        assert_eq!(index.len(), index_size);
        let mut archive = b"!<arch>\n".to_vec();
        archive.extend(archive_member(if wide { "/SYM64/" } else { "/" }, &index));
        for ((name, _), at) in members.into_iter().zip([first, second]) {
            assert_eq!(archive.len(), at, "the offset of the header of {name}");
            archive.extend(archive_member(name, &[0; 8]));
        }
        archive
    }

    #[test]
    fn an_index_whose_offsets_name_real_members_is_read() {
        for wide in [false, true] {
            assert_eq!(
                read_archive(&gnu_archive_with_members(wide), false),
                Some(BTreeSet::from(["first".to_owned(), "second".to_owned()])),
                "an index of {} bytes",
                if wide { 8 } else { 4 }
            );
        }
    }

    #[test]
    fn a_long_name_with_a_payload_of_two_bytes_is_followed_by_its_index() {
        // A name of thirteen bytes and a payload of two bytes make a member
        // of fifteen bytes, which takes one byte of padding.
        let mut named = b"!<arch>\n".to_vec();
        let name = format!("#1/{:<13}", 13);
        assert_eq!(name.len(), 16);
        let mut header = name.into_bytes();
        header.extend_from_slice(format!("{:<32}", 0).as_bytes());
        header.extend_from_slice(format!("{:<10}", 15).as_bytes());
        header.extend_from_slice(b"`\n");
        assert_eq!(header.len(), 60);
        named.extend(header);
        named.extend_from_slice(b"longname.bin\0");
        named.extend_from_slice(&[7u8; 2]);
        named.push(b'\n');
        let mut index = 1u32.to_be_bytes().to_vec();
        index.extend_from_slice(&[0; 4]);
        index.extend_from_slice(b"shared\0");
        named.extend(archive_member("/", &index));
        assert_eq!(
            read_archive(&named, false),
            Some(BTreeSet::from(["shared".to_owned()]))
        );
    }

    #[test]
    fn a_reported_signature_has_no_result_when_a_function_returns_nothing() {
        // rustc names a function that returns nothing without a result, and a
        // function of the Rust convention without a convention.
        for (text, expected) in [
            (
                "extern \"C-unwind\" fn(i64) {answer}",
                ("C-unwind", "i64", "()", "answer"),
            ),
            (
                "unsafe extern \"C\" fn(u64, *mut Request) {release}",
                ("C", "u64, *mut Request", "()", "release"),
            ),
            ("fn(u64) -> u64 {shared}", ("", "u64", "u64", "shared")),
            ("fn(i64) {other}", ("", "i64", "()", "other")),
        ] {
            assert_eq!(reported(text), Some(expected), "{text}");
        }
        assert_eq!(reported("i32"), None);
    }

    #[test]
    fn a_bridge_takes_no_name_that_is_taken() {
        let declaration = |name: &str| ExternDeclaration {
            name: name.to_owned(),
            arguments: 1,
            supported: true,
            void: false,
        };
        let total = declaration("total");
        let mut taken = BTreeSet::from(["in_bridge0_total".to_owned(), "main".to_owned()]);
        let first = Stated::new(0, "C", &total, &mut taken);
        assert_eq!(first.bridge(), "in_bridge0_total_1");
        let second = Stated::new(0, "C", &total, &mut taken);
        assert_eq!(second.bridge(), "in_bridge0_total_2");
        let other = Stated::new(1, "C", &total, &mut taken);
        assert_eq!(other.bridge(), "in_bridge1_total");
    }

    #[test]
    fn the_names_of_a_program_cover_what_it_declares_and_what_it_defines() {
        use crate::core_ir::Decl;
        let module = UnifiedModule {
            identity: Default::default(),
            regions: Vec::new(),
            decls: vec![
                // A declaration has no body.
                Decl::Function {
                    name: "main".into(),
                    params: Vec::new(),
                    ret: Typ::Int,
                    body: Vec::new(),
                    type_params: Vec::new(),
                },
                Decl::Function {
                    name: "total".into(),
                    params: Vec::new(),
                    ret: Typ::Int,
                    body: vec![crate::core_ir::Stmt::Return(None)],
                    type_params: Vec::new(),
                },
                Decl::Global {
                    name: "bias".into(),
                    typ: Typ::Int,
                    init: None,
                    mutable: false,
                    constant_value: false,
                },
            ],
        };
        assert_eq!(
            program_names(&module),
            ["bias", "main", "total"]
                .map(str::to_owned)
                .into_iter()
                .collect::<BTreeSet<_>>()
        );
    }

    #[test]
    fn a_raw_symbol_that_three_packages_define_is_refused_for_each_of_them() {
        let (_folder, found) = package(ADDER);
        let package = found.unwrap();
        let providers = [("first@0.1.0", "shared"), ("second@0.2.0", "shared")]
            .map(|(package, name)| (package.to_owned(), BTreeSet::from([name.to_owned()])));
        let third = (
            "third@0.3.0".to_owned(),
            BTreeSet::from(["shared".to_owned()]),
        );
        let providers = providers.into_iter().chain([third]).collect::<Vec<_>>();
        let error = package
            .unchecked("shared", &BTreeMap::new(), &providers, None)
            .expect_err("a binding cannot choose between three packages");
        assert!(
            error.contains("`shared` is defined by first@0.1.0 and second@0.2.0 and third@0.3.0"),
            "{error}"
        );
        // A bridge to the symbol keeps the call away from its raw name.
        let bridges = BTreeMap::from([("shared".to_owned(), "in_bridge0_shared".to_owned())]);
        assert!(
            package
                .unchecked("shared", &bridges, &providers, None)
                .is_ok()
        );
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
