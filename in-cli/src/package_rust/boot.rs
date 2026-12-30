//! Link freestanding objects without a host CRT, libc or implicit libraries.
use super::*;
use crate::native_emit::{object::x86_object_bytes, x86_64_lower::X86_64CompileResult};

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
    ) -> Result<(Vec<u8>, Vec<u8>), String> {
        self.link_freestanding(None, table_size, |_| {
            x86_object_bytes(kernel, &kernel.exports, true)
        })
    }

    pub(crate) fn link_sci(&self, image: &mut X86_64CompileResult) -> Result<(), String> {
        let base = image.codegen_base;
        if !base.is_multiple_of(16) {
            return Err("SCI package code requires a 16-byte aligned base".into());
        }
        let (code, data) = self.link_freestanding(Some(base), 0, |symbols| {
            // Leave non-archive calls as E8 placeholders for the SCI loader. Only
            // the ELF linker sees relocations for calls the archive can satisfy.
            let providers: std::collections::HashSet<_> = symbols
                .lines()
                .filter_map(|line| {
                    let mut fields = line.split_whitespace();
                    let name = fields.next()?;
                    matches!(fields.next(), Some("T" | "W")).then_some(name)
                })
                .collect();
            let dynamic = image
                .extern_calls
                .extract_if(.., |(name, _)| !providers.contains(name.as_str()))
                .collect();
            let imports = image
                .externs
                .extract_if(.., |name| !providers.contains(name.as_str()))
                .collect();
            let object = x86_object_bytes(image, &image.exports, true)?;
            image.extern_calls = dynamic;
            image.externs = imports;
            Ok(object)
        })?;
        image.code = code;
        image.data = data;
        Ok(())
    }

    fn link_freestanding(
        &self,
        sci_base: Option<u64>,
        table_size: usize,
        object: impl FnOnce(&str) -> Result<Vec<u8>, String>,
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
        let mut symbols = Vec::new();
        if !self.crates.is_empty() {
            let (archive, _) = self.build_crates(&lock, &dir, BOOT_TARGET, true)?;
            if sci_base.is_some() {
                symbols = run(binutils("nm")
                    .args(["-g", "--defined-only", "-P"])
                    .arg(&archive))?;
            }
            ld.arg(archive);
        }
        fs::write(
            dir.join("kernel.o"),
            object(&String::from_utf8_lossy(&symbols))?,
        )
        .map_err(io)?;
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
