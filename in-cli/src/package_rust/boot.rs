//! Link the owned kernel object without a host CRT, libc or implicit libraries.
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
        let dir = self.location.root.join(".build/boot");
        let io = |err: std::io::Error| format!("link boot package in {}: {err}", dir.display());
        fs::create_dir_all(&dir).map_err(io)?;
        let lock = self.lock_build(&dir)?;
        let run = |cmd: &mut Command| -> Result<(), String> {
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
            Ok(())
        };
        let object = x86_object_bytes(kernel, &kernel.exports, true)?;
        fs::write(dir.join("kernel.o"), object).map_err(io)?;
        fs::write(dir.join("boot.ld"), include_str!("boot.ld")).map_err(io)?;
        let mut ld = Command::new("ld");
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
        if !self.crates.is_empty() {
            let (archive, _) = self.build_crates(&lock, &dir, BOOT_TARGET, true)?;
            ld.arg(archive);
        }
        for (index, (name, dep)) in self.manifest.dependencies.iter().enumerate() {
            if dep.kind.as_deref() != Some("cpp") {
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
            run(Command::new("objcopy").args(["-O", "binary", "-j", name, "kernel.elf", &file]))?;
            fs::read(dir.join(file)).map_err(io)
        };
        let code = section(".text")?;
        let data = section(".data")?;
        self.check_manifest()?;
        Ok((code, data))
    }
}
