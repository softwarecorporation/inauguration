//! Link freestanding objects without a host CRT, libc or implicit libraries.
use super::*;
use crate::native_emit::{object::x86_object_bytes, x86_64_lower::X86_64CompileResult};
use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::io::Write as _;

impl RustPackage {
    pub fn resolve_boot(source: &Path) -> Result<Option<Self>, String> {
        let Some(root) = discover_package_root(source) else {
            return Ok(None);
        };
        let manifest = load_package_manifest(&root.manifest_path)?;
        let package = Self::from_manifest(root, manifest)?;
        let has_cpp = package
            .manifest
            .dependencies
            .values()
            .any(|dep| dep.kind.as_deref() == Some("cpp"));
        Ok((has_cpp || !package.crates.is_empty()).then_some(package))
    }

    pub fn link_boot(
        &self,
        kernel: &X86_64CompileResult,
        table_size: usize,
        module: &UnifiedModule,
    ) -> Result<(Vec<u8>, Vec<u8>), String> {
        let declarations = extern_declarations(module);
        let requested = requested(kernel);
        self.link_freestanding(None, table_size, &declarations, &requested, |_| {
            x86_object_bytes(kernel, &kernel.exports, true)
        })
    }

    pub(crate) fn link_sci(
        &self,
        image: &mut X86_64CompileResult,
        declarations: &[ExternDeclaration],
    ) -> Result<(), String> {
        let base = image.codegen_base;
        if !base.is_multiple_of(16) {
            return Err("SCI package code requires a 16-byte aligned base".into());
        }
        let requested = requested(image);
        let (code, data) = self.link_freestanding(
            Some(base),
            0,
            declarations,
            &requested,
            |definitions: &Definitions| {
                // Leave non-archive calls as E8 placeholders for the SCI loader.
                // Only the ELF linker sees relocations for calls the archive can
                // satisfy.
                let dynamic = image
                    .extern_calls
                    .extract_if(.., |(name, _)| !definitions.contains_key(name))
                    .collect();
                let imports = image
                    .externs
                    .extract_if(.., |name| !definitions.contains_key(name))
                    .collect();
                let object = x86_object_bytes(image, &image.exports, true)?;
                image.extern_calls = dynamic;
                image.externs = imports;
                Ok(object)
            },
        )?;
        image.code = code;
        image.data = data;
        Ok(())
    }

    fn link_freestanding(
        &self,
        sci_base: Option<u64>,
        table_size: usize,
        declarations: &[ExternDeclaration],
        requested: &BTreeSet<String>,
        object: impl FnOnce(&Definitions) -> Result<Vec<u8>, String>,
    ) -> Result<(Vec<u8>, Vec<u8>), String> {
        let dir = self.location.root.join(if sci_base.is_some() {
            ".build/sci"
        } else {
            ".build/boot"
        });
        let io = |err: std::io::Error| format!("link package in {}: {err}", dir.display());
        fs::create_dir_all(&dir).map_err(io)?;
        let lock = self.lock_build(&dir)?;
        let run = |cmd: &mut Command| -> Result<Vec<u8>, String> {
            let output = cmd
                .current_dir(&dir)
                .stdin(lock.try_clone().map_err(io)?)
                .output()
                .map_err(|err| format!("run {:?}: {err}", cmd.get_program()))?;
            if !output.status.success() {
                return Err(format!(
                    "freestanding {BOOT_TARGET} {:?} failed: {}",
                    cmd.get_program(),
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            Ok(output.stdout)
        };
        let binutils = |tool: &str| {
            if cfg!(target_os = "macos") {
                Command::new(format!("x86_64-linux-gnu-{tool}"))
            } else {
                Command::new(tool)
            }
        };
        let mut ld = binutils("ld");
        let text = sci_base.unwrap_or(0x101100);
        let data_floor = if sci_base.is_some() { 0 } else { 0x200000 };
        ld.arg(format!("--defsym=__in_text_base={text}"))
            .arg(format!("--defsym=__in_data_floor={data_floor}"));
        fs::write(dir.join("boot.ld"), include_str!("boot.ld")).map_err(io)?;
        ld.args([
            "-m",
            "elf_x86_64",
            "-static",
            "--gc-sections",
            "--orphan-handling=error",
            "-T",
            "boot.ld",
            "-o",
            "kernel.elf",
        ])
        .arg(format!("--defsym=table_size={table_size}"))
        .args(["kernel.o", "--start-group"]);
        let mut definitions = Definitions::new();
        if !self.crates.is_empty() {
            let (archive, _, found) =
                self.checked_library(&lock, &dir, BOOT_TARGET, true, declarations, requested)?;
            definitions = found;
            ld.arg(archive);
        }
        fs::write(dir.join("kernel.o"), object(&definitions)?).map_err(io)?;
        for (index, (name, dep)) in self.manifest.dependencies.iter().enumerate() {
            if sci_base.is_some() || dep.kind.as_deref() != Some("cpp") {
                continue;
            }
            let source = dep
                .source
                .as_deref()
                .and_then(|s| s.strip_prefix("path:"))
                .ok_or_else(|| format!("C++ dependency `{name}` needs source: path:<file>"))?;
            if dep.rev.is_some() || !dep.build.is_empty() {
                return Err(format!(
                    "C++ dependency `{name}` does not support rev or build options"
                ));
            }
            let path = self
                .location
                .root
                .join(source)
                .canonicalize()
                .map_err(|err| format!("C++ dependency `{name}` at {source}: {err}"))?;
            match path.extension().and_then(|s| s.to_str()) {
                Some("a") => {
                    ld.arg(path);
                }
                Some("cc" | "cpp" | "cxx") => {
                    let object = format!("cpp-{index}.o");
                    run(Command::new("g++")
                        .args([
                            "-std=c++17",
                            "-O2",
                            "-m64",
                            "-mno-red-zone",
                            "-mgeneral-regs-only",
                            "-ffreestanding",
                            "-fno-exceptions",
                            "-fno-rtti",
                            "-fno-stack-protector",
                            "-fno-pic",
                            "-ffunction-sections",
                            "-fdata-sections",
                            "-c",
                            "-o",
                            &object,
                        ])
                        .arg(path))?;
                    ld.arg(object);
                }
                _ => {
                    return Err(format!(
                        "C++ dependency `{name}` needs a .cc, .cpp, .cxx or .a file"
                    ));
                }
            }
        }
        run(ld.arg("--end-group"))?;
        let section = |name: &str| {
            let file = format!("{name}.bin");
            run(binutils("objcopy").args(["-O", "binary", "-j", name, "kernel.elf", &file]))?;
            fs::read(dir.join(file)).map_err(io)
        };
        let code = section(".text")?;
        let data = section(".data")?;
        self.check_manifest()?;
        Ok((code, data))
    }
}

/// A dependency that defines a symbol, with the member of the archive that
/// holds it when no dependency does: the runtime, the generated crate or
/// another object, which no binding names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Provider {
    pub(super) origin: String,
    pub(super) dependency: Option<usize>,
}

/// Every symbol the archive defines, by the dependencies that define it.
pub(super) type Definitions = HashMap<String, BTreeSet<Provider>>;

fn requested(image: &X86_64CompileResult) -> BTreeSet<String> {
    image
        .extern_calls
        .iter()
        .map(|(name, _)| name.clone())
        .chain(image.externs.iter().cloned())
        .collect()
}

impl RustPackage {
    pub(super) fn definitions(&self, symbols: &str) -> Definitions {
        symbols
            .lines()
            .filter_map(|line| {
                let (head, tail) = line
                    .rsplit_once("]: ")
                    .or_else(|| line.rsplit_once("): "))?;
                let (_, member) = head.rsplit_once(['[', '('])?;
                let mut fields = tail.split_whitespace();
                let name = fields.next()?;
                matches!(fields.next(), Some("T" | "W"))
                    .then(|| (name.to_owned(), self.provider(member)))
            })
            .fold(Definitions::new(), |mut definitions, (name, provider)| {
                definitions.entry(name).or_default().insert(provider);
                definitions
            })
    }

    /// The dependency that defines a symbol through an archive member. rustc
    /// names the units of a crate `<name>-<hash>.<name>.<hash>-cgu.<n>.rcgu.o`,
    /// so all units of one crate are one provider.
    fn provider(&self, member: &str) -> Provider {
        let stem = member.strip_suffix(".rcgu.o").unwrap_or(member);
        let stem = match stem.rsplit_once("-cgu.") {
            Some((crate_stem, unit)) if unit.bytes().all(|byte| byte.is_ascii_digit()) => {
                crate_stem
            }
            _ => stem,
        };
        let dependency = self.crates.iter().position(|dependency| {
            let crate_name = dependency.name.replace('-', "_");
            stem.strip_prefix(&format!("{crate_name}-"))
                .is_some_and(|rest| {
                    rest.len() > 16
                        && rest.as_bytes()[16] == b'.'
                        && rest[..16].bytes().all(|byte| byte.is_ascii_hexdigit())
                })
        });
        Provider {
            origin: dependency
                .map(|index| self.crates[index].name.clone())
                .unwrap_or_else(|| stem.to_owned()),
            dependency,
        }
    }

    /// Build the generated crate as it stands, so that an unchanged program
    /// links a cached archive. Its members tell which dependency exports each
    /// symbol; a member that no dependency names comes from the runtime or from
    /// the generated crate itself.
    pub(super) fn checked_library(
        &self,
        lock: &File,
        dir: &Path,
        target: &str,
        release: bool,
        declarations: &[ExternDeclaration],
        requested: &BTreeSet<String>,
    ) -> Result<(PathBuf, Vec<u8>, Definitions), String> {
        let standing = fs::read_to_string(dir.join("lib.rs")).ok();
        let (archive, _) = match self.build_crates(lock, dir, target, release, None) {
            Ok(built) => built,
            // A binding that an earlier program declared may no longer hold.
            Err(error) if standing.is_some() => self
                .build_crates(lock, dir, target, release, Some(&[]))
                .map_err(|_| error.message)?,
            Err(error) => return Err(error.message),
        };
        // A freestanding archive holds ELF objects. The hosted library holds
        // objects of the host. No tool of Apple reads the objects that a newer
        // LLVM builds, so a hosted link on macOS asks rustc instead.
        let freestanding = target == BOOT_TARGET;
        let hosted_macos = cfg!(target_os = "macos") && !freestanding;
        let definitions = if hosted_macos {
            self.probed_definitions(lock, dir, target, declarations)?
        } else {
            let nm = if freestanding {
                "x86_64-linux-gnu-nm"
            } else {
                "nm"
            };
            let listed = Command::new(nm)
                .args(["-A", "-P", "-g", "--defined-only"])
                .arg(&archive)
                .output()
                .map_err(|err| format!("run {nm} on {}: {err}", archive.display()))?;
            if !listed.status.success() {
                return Err(format!(
                    "{nm} could not list {}: {}",
                    archive.display(),
                    String::from_utf8_lossy(&listed.stderr)
                ));
            }
            self.definitions(&String::from_utf8_lossy(&listed.stdout))
        };
        // The linker takes one member for a symbol that two dependencies
        // export, without a diagnostic. Refuse before the program is linked,
        // naming each dependency.
        for name in requested {
            let Some(providers) = definitions.get(name) else {
                continue;
            };
            let labels = providers
                .iter()
                .map(|provider| self.label(provider))
                .collect::<BTreeSet<_>>();
            if labels.len() > 1 {
                return Err(format!(
                    "Rust archive defines `{name}` twice: {}; a binding cannot choose between them",
                    labels.into_iter().collect::<Vec<_>>().join(" and ")
                ));
            }
        }
        let required = self.required(&definitions, declarations);
        for declaration in declarations {
            let Some(providers) = definitions.get(&declaration.name) else {
                continue;
            };
            if !providers
                .iter()
                .any(|provider| provider.dependency.is_some())
            {
                continue;
            }
            let scalars = declaration.params.iter().all(|typ| *typ == Typ::Int)
                && matches!(declaration.ret, Typ::Int | Typ::Void);
            if !scalars {
                return Err(format!(
                    "binding `{}` must take Int parameters and return Int or Void to call a function its Rust dependency exports",
                    declaration.name
                ));
            }
        }
        for name in requested {
            if definitions.get(name).is_some_and(|providers| {
                providers
                    .iter()
                    .any(|provider| provider.dependency.is_some())
            }) && !declarations
                .iter()
                .any(|declaration| declaration.name == name.as_str())
            {
                return Err(format!(
                    "Rust export `{name}` is called without a declaration that states its parameters and return"
                ));
            }
        }
        let (archive, messages) = self.stated_library(lock, dir, target, release, &required)?;
        Ok((archive, messages, definitions))
    }

    /// Build the generated crate with a statement of each binding that names
    /// an export of a dependency. The statement refers to the export with the
    /// signature of that export, so that Cargo refuses to compile it when a
    /// later export has another arity, types or calling convention.
    fn stated_library(
        &self,
        lock: &File,
        dir: &Path,
        target: &str,
        release: bool,
        required: &[(usize, &ExternDeclaration)],
    ) -> Result<(PathBuf, Vec<u8>), String> {
        let build =
            |stated: &[Stated<'_>]| self.build_crates(lock, dir, target, release, Some(stated));
        // A library that already states these bindings keeps what it proved.
        let library = fs::read_to_string(dir.join("lib.rs")).unwrap_or_default();
        let mut stated = required
            .iter()
            .map(|&(dependency, declaration)| {
                let export = format!("= dep{dependency}::{};", declaration.name);
                library
                    .lines()
                    .find(|line| line.trim_end().ends_with(&export))
                    .and_then(|line| Stated::remembered(line, dependency, declaration))
                    .unwrap_or_else(|| Stated::assumed(dependency, declaration))
            })
            .collect::<Vec<_>>();
        let failure = match build(&stated) {
            Ok(built) => return Ok(built),
            Err(failure) => failure,
        };
        // An export may take and return another of the types that hold an
        // Int, or let a panic cross it. rustc points at each statement it
        // could not compile and names the signature of that export. State each
        // one that matches its declaration.
        let reported = reported_all(&failure.diagnostics);
        let library = fs::read_to_string(dir.join("lib.rs")).unwrap_or_default();
        let refused = refused(&failure.diagnostics, &library, "const _:");
        let mut complaints = Vec::new();
        for (position, statement) in stated.iter_mut().enumerate() {
            if !refused.contains(&position) {
                continue;
            }
            let declaration = statement.declaration;
            let name = &declaration.name;
            let dependency = &self.crates[statement.dependency].name;
            let found = reported.iter().find(|(.., export)| *export == name);
            match found.and_then(|found| Stated::learned(*found, statement.dependency, declaration)) {
                Some(learned) => *statement = learned,
                None => complaints.push(match found {
                    Some((abi, params, ret, _)) => format!(
                        "export `{name}` of dependency `{dependency}` does not match its binding: the export is `extern \"{abi}\" fn({params}) -> {ret}`"
                    ),
                    None => format!(
                        "export `{name}` of dependency `{dependency}` does not match its binding"
                    ),
                }),
            }
        }
        if !complaints.is_empty() {
            return Err(complaints.join("\n"));
        }
        build(&stated).map_err(|failure| {
            format!(
                "a Rust export does not match its binding: {}",
                failure.message
            )
        })
    }

    /// Ask rustc which dependency holds each name the program declares. A
    /// second package with the same dependencies and lock file checks a
    /// library that refers to every name in every dependency; rustc refuses
    /// each reference to a name that a dependency lacks. Checking leaves the
    /// library of the package and its compiled dependencies untouched.
    fn probed_definitions(
        &self,
        lock: &File,
        dir: &Path,
        target: &str,
        declarations: &[ExternDeclaration],
    ) -> Result<Definitions, String> {
        let mut probes = self.lib_source(&[]);
        let mut positions = Vec::new();
        for (position, declaration) in declarations.iter().enumerate() {
            for dependency in 0..self.crates.len() {
                writeln!(
                    probes,
                    "fn in_probe_{position}_{dependency}() {{ let _ = dep{dependency}::{}; }}",
                    declaration.name
                )
                .unwrap();
                positions.push((position, dependency));
            }
        }
        if positions.is_empty() {
            return Ok(Definitions::new());
        }
        let io = |err: std::io::Error| format!("check the bindings in {}: {err}", dir.display());
        let probe = dir.join("probe");
        fs::create_dir_all(&probe).map_err(io)?;
        // The same lock file keeps every dependency at the version the package
        // compiled, so that the check compiles nothing but the probes.
        for (name, text) in [
            ("Cargo.toml", Some(self.cargo_manifest())),
            (
                "Cargo.lock",
                fs::read_to_string(dir.join("Cargo.lock")).ok(),
            ),
            ("lib.rs", Some(probes.clone())),
        ] {
            if let Some(text) = text
                && fs::read_to_string(probe.join(name)).ok().as_deref() != Some(text.as_str())
            {
                fs::write(probe.join(name), text).map_err(io)?;
            }
        }
        let mut cargo = Command::new("cargo");
        cargo
            .current_dir(&probe)
            .args(["check", "--lib", "--target", target, "--target-dir"])
            .arg(dir.join("target"));
        // A Cargo that runs inside another one must not share its job server.
        for variable in ["CARGO_MAKEFLAGS", "MAKEFLAGS", "MFLAGS"] {
            cargo.env_remove(variable);
        }
        let checked = cargo
            .stdin(lock.try_clone().map_err(io)?)
            .stderr(Stdio::piped())
            .output()
            .map_err(|err| {
                format!(
                    "run Cargo to check the bindings in {}: {err}",
                    dir.display()
                )
            })?;
        let refused = if checked.status.success() {
            std::collections::HashSet::new()
        } else {
            let diagnostics = plain(&String::from_utf8_lossy(&checked.stderr));
            let refused = refused(&diagnostics, &probes, "fn in_probe_");
            if refused.is_empty() {
                // Nothing points at a probe: Cargo itself did not get that far.
                std::io::stderr()
                    .write_all(checked.stderr.as_slice())
                    .map_err(io)?;
                return Err(format!(
                    "Cargo did not check the bindings of `{}`: {}",
                    self.manifest.name, checked.status
                ));
            }
            refused
        };
        let mut definitions = Definitions::new();
        for (position, (declaration, dependency)) in positions.into_iter().enumerate() {
            if !refused.contains(&position) {
                definitions
                    .entry(declarations[declaration].name.clone())
                    .or_default()
                    .insert(Provider {
                        origin: self.crates[dependency].name.clone(),
                        dependency: Some(dependency),
                    });
            }
        }
        Ok(definitions)
    }

    pub(super) fn label(&self, provider: &Provider) -> String {
        match provider.dependency {
            Some(_) => format!("dependency `{}`", provider.origin),
            None => format!("archive member `{}`", provider.origin),
        }
    }

    /// Each declaration that names an export of a dependency, with that
    /// dependency. The runtime and the generated crate have no item to check.
    fn required<'a>(
        &self,
        definitions: &Definitions,
        declarations: &'a [ExternDeclaration],
    ) -> Vec<(usize, &'a ExternDeclaration)> {
        declarations
            .iter()
            .filter_map(|declaration| {
                definitions
                    .get(&declaration.name)?
                    .iter()
                    .find_map(|provider| provider.dependency)
                    .map(|dependency| (dependency, declaration))
            })
            .collect()
    }
}

/// The positions, among the lines that start with `prefix`, at which rustc
/// refused to compile. It points at the line of each statement it refuses.
pub(super) fn refused(
    diagnostics: &str,
    library: &str,
    prefix: &str,
) -> std::collections::HashSet<usize> {
    let mut position = 0;
    library
        .lines()
        .enumerate()
        .filter(|(_, line)| line.starts_with(prefix))
        .filter_map(|(index, _)| {
            let at_line = diagnostics.contains(&format!("--> lib.rs:{}:", index + 1));
            let found = position;
            position += 1;
            at_line.then_some(found)
        })
        .collect()
}
