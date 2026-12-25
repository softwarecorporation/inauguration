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
        Ok((!package.crates.is_empty()).then_some(package))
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
        let (archive, _) = self.build_crates(&lock, &dir, BOOT_TARGET, true)?;
        ld.arg(archive);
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
