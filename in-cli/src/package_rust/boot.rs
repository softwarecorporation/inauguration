//! Link freestanding objects without a host CRT, libc or implicit libraries.
use super::*;
use crate::native_emit::{object::x86_object_bytes, x86_64_lower::X86_64CompileResult};
use std::collections::{BTreeSet, HashMap};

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
        declarations: &[ExternDeclaration],
    ) -> Result<(Vec<u8>, Vec<u8>), String> {
        let requested = requested(kernel);
        self.link_freestanding(None, table_size, declarations, &requested, |_| {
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
            // Build the generated crate as it stands, so that an unchanged
            // program links a cached archive. Its members tell which dependency
            // exports each symbol; a member that no dependency names comes from
            // the runtime or from the generated crate itself.
            let standing = fs::read_to_string(dir.join("lib.rs")).ok();
            let (archive, _) = match self.build_crates(&lock, &dir, BOOT_TARGET, true, None) {
                Ok(built) => built,
                // A binding that an earlier program declared may no longer hold.
                Err(error) if standing.is_some() => self
                    .build_crates(&lock, &dir, BOOT_TARGET, true, Some(&[]))
                    .map_err(|_| error)?,
                Err(error) => return Err(error),
            };
            let symbols = run(binutils("nm")
                .args(["-g", "--defined-only", "-P", "-A"])
                .arg(&archive))?;
            definitions = self.definitions(&String::from_utf8_lossy(&symbols));
            // The linker takes one member for a symbol that two dependencies
            // export, without a diagnostic. Refuse before the program's calls
            // are relocated, naming each dependency.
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
                    .any(|declaration| declaration.name == *name)
                {
                    return Err(format!(
                        "Rust export `{name}` is called without a declaration that states its parameters and return"
                    ));
                }
            }
            // The generated crate names each binding, so that Cargo refuses an
            // export of another arity, type or calling convention.
            let source = self.lib_source(&required);
            if fs::read_to_string(dir.join("lib.rs")).ok().as_deref() != Some(source.as_str()) {
                let names = required
                    .iter()
                    .map(|(_, declaration)| format!("`{}`", declaration.name))
                    .collect::<Vec<_>>()
                    .join(", ");
                self.build_crates(&lock, &dir, BOOT_TARGET, true, Some(&required))
                    .map_err(|error| {
                        format!(
                            "a Rust export does not match the declaration of its binding. An export takes and returns only `i64` with the C calling convention. Checked: {names}. {error}"
                        )
                    })?;
            }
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

/// An archive member that defines a symbol, with the dependency it came from.
/// `None` marks the runtime or the generated crate, which no binding names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Provider {
    member: String,
    dependency: Option<usize>,
}

/// Every symbol the archive defines, by the members that define it.
type Definitions = HashMap<String, BTreeSet<Provider>>;

fn requested(image: &X86_64CompileResult) -> BTreeSet<String> {
    image
        .extern_calls
        .iter()
        .map(|(name, _)| name.clone())
        .chain(image.externs.iter().cloned())
        .collect()
}

impl RustPackage {
    fn definitions(&self, symbols: &str) -> Definitions {
        symbols
            .lines()
            .filter_map(|line| {
                let (_, tail) = line
                    .rsplit_once("]: ")
                    .or_else(|| line.rsplit_once("): "))?;
                let (_, member) = line.rsplit_once(['[', '('])?;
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

    /// rustc names the units of a crate `<name>-<hash>.<name>.<hash>-cgu.<n>.rcgu.o`.
    /// Units of one crate are one provider.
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
            member: stem.to_owned(),
            dependency,
        }
    }

    fn label(&self, provider: &Provider) -> String {
        provider
            .dependency
            .map(|index| format!("dependency `{}`", self.crates[index].name))
            .unwrap_or_else(|| format!("archive member `{}`", provider.member))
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
