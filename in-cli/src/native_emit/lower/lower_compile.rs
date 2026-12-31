//! Native executable / artifact compilation helpers.

use super::{
    LoweringDegradation, NativeLinkage, boundary_from_module, build_assembly, find_sdk_root,
    lower_native_module, native_link_name,
};
use crate::boundary_emit;
use crate::core_ir::{Decl, Typ, UnifiedModule};
use crate::native_emit::macho::{self, MachOImage};
use std::path::{Path, PathBuf};

pub fn compile_native_executable(
    module: &UnifiedModule,
    entry: &str,
    out_path: &Path,
) -> Result<(), String> {
    compile_native_artifact(module, "App", entry, NativeLinkage::Executable, out_path).map(|_| ())
}

pub fn compile_native_executable_for_host(
    module: &UnifiedModule,
    entry: &str,
    out_path: &Path,
) -> Result<(), String> {
    if !host_supports_native_subset() {
        return Err("native-host-unsupported".to_string());
    }
    compile_native_executable(module, entry, out_path)
}

pub fn compile_native_artifact_for_host(
    module: &UnifiedModule,
    module_id: &str,
    entry: &str,
    linkage: NativeLinkage,
    out_path: &Path,
) -> Result<Option<PathBuf>, String> {
    if !host_supports_native_subset() {
        return Err("native-host-unsupported".to_string());
    }
    compile_native_artifact(module, module_id, entry, linkage, out_path)
}

pub fn compile_native_artifact_for_host_with_report(
    module: &UnifiedModule,
    module_id: &str,
    entry: &str,
    linkage: NativeLinkage,
    out_path: &Path,
) -> Result<NativeArtifactOutcome, String> {
    if !host_supports_native_subset() {
        return Err("native-host-unsupported".to_string());
    }
    compile_native_artifact_with_report(module, module_id, entry, linkage, out_path)
}

/// A native artifact plus anything the lowerer could not compile.
#[derive(Debug)]
pub struct NativeArtifactOutcome {
    pub abi_path: Option<PathBuf>,
    pub degradations: Vec<LoweringDegradation>,
}

pub fn compile_native_artifact(
    module: &UnifiedModule,
    module_id: &str,
    entry: &str,
    linkage: NativeLinkage,
    out_path: &Path,
) -> Result<Option<PathBuf>, String> {
    compile_native_artifact_with_report(module, module_id, entry, linkage, out_path)
        .map(|outcome| outcome.abi_path)
}

/// Like [`compile_native_artifact`], but also reports code the lowerer replaced
/// with a runtime trap. Callers that can surface that to the user should prefer
/// this entry point.
pub fn compile_native_artifact_with_report(
    module: &UnifiedModule,
    module_id: &str,
    entry: &str,
    linkage: NativeLinkage,
    out_path: &Path,
) -> Result<NativeArtifactOutcome, String> {
    compile_native_artifact_with_options(module, module_id, entry, linkage, out_path, false)
}

impl NativeLinkage {
    pub(crate) fn host_uses_x86_64_elf(self) -> bool {
        cfg!(all(target_os = "linux", target_arch = "x86_64")) && self == Self::Executable
    }
}

pub(crate) fn compile_native_artifact_with_options(
    module: &UnifiedModule,
    module_id: &str,
    entry: &str,
    linkage: NativeLinkage,
    out_path: &Path,
    result_channel: bool,
) -> Result<NativeArtifactOutcome, String> {
    if linkage.host_uses_x86_64_elf() {
        let bytes = crate::native_emit::elf::lower_x86_executable(module, entry)?;
        crate::native_emit::write_executable_file(out_path, &bytes)
            .map_err(|error| format!("write native ELF `{}`: {error}", out_path.display()))?;
        return Ok(NativeArtifactOutcome {
            abi_path: None,
            degradations: Vec::new(),
        });
    }
    let mut lowered = lower_native_module(module, entry, linkage)?;
    let degradations = lowered.degradations;

    if linkage == NativeLinkage::Executable && cfg!(target_os = "macos") {
        eprintln!(
            "[native] as+ld path: {} external refs",
            lowered.external_refs.len()
        );
        for (site, name) in &lowered.external_refs {
            eprintln!("[native]   ref at offset {site}: '{name}'");
        }
        // Write assembly source and assemble+link with system tools
        let mapped_exports: Vec<(String, u32)> = lowered
            .exports
            .iter()
            .map(|e| (native_link_name(&e.name), e.offset))
            .collect();

        let mut channel = String::new();
        if result_channel {
            let ret = module.decls.iter().find_map(|decl| match decl {
                Decl::Function {
                    name, params, ret, ..
                } if name == entry && params.is_empty() => Some(ret.canonical()),
                _ => None,
            });
            let tag = match ret {
                Some(Typ::Int) => 1,
                Some(Typ::Bool) => 2,
                Some(Typ::Void) => 3,
                Some(Typ::Float) => 4,
                Some(Typ::String) => 5,
                _ => return Err("Darwin result channel requires a no-argument Int, Bool, Void, Float or String entry".into()),
            };
            let float_width = crate::core_ir::float32::lent_signatures()
                .get(entry)
                .and_then(|(_, result)| *result);
            // The first stub instruction calls the real entry. Replace only the
            // next instruction, before the ordinary stub can clear x0 for exit.
            lowered.external_refs.push((4, "in$result".into()));
            channel.push_str(".text\n.p2align 2\nin$result:\n");
            if !lowered.error_slot_refs.is_empty() {
                let slot = super::INRT_ERROR_SLOT_SYMBOL;
                channel.push_str(&format!(
                    "adrp x9, {slot}@PAGE\nldr x9, [x9, {slot}@PAGEOFF]\ncbnz x9, Luncaught\n"
                ));
            }
            // x0 carries integer, pointer and unannotated Float results. C-ABI
            // Float entries return in d0 (f64) or s0 (f32); widen f32 to the
            // f64 carrier while keeping every NaN payload bit. A String points
            // at a byte count followed by its bytes; null means empty.
            channel.push_str("sub sp, sp, #16\nmov x19, #0\n");
            match ret {
                Some(Typ::Int | Typ::Bool) => channel.push_str("mov x19, x0\n"),
                Some(Typ::Void) => channel.push_str("mov x0, #0\n"),
                Some(Typ::Float) if float_width == Some(32) => channel.push_str(
                    "fmov w0, s0\n\
                     movz w10, #0x7f80, lsl #16\n\
                     and w9, w0, w10\n\
                     cmp w9, w10\n\
                     b.ne Lf32_value\n\
                     ubfx w10, w0, #0, #23\n\
                     cbz w10, Lf32_value\n\
                     ubfx x9, x0, #31, #1\n\
                     lsl x9, x9, #63\n\
                     orr x0, x9, x10, lsl #29\n\
                     movz x9, #0x7ff0, lsl #48\n\
                     orr x0, x0, x9\n\
                     b Lf32_done\n\
                     Lf32_value:\n\
                     fcvt d0, s0\n\
                     fmov x0, d0\n\
                     Lf32_done:\n",
                ),
                Some(Typ::Float) if float_width == Some(64) => channel.push_str("fmov x0, d0\n"),
                Some(Typ::String) => channel.push_str(
                    "add x20, x0, #8\ncbz x0, Lempty\nldr x0, [x0]\nLempty:\nmov x21, x0\n",
                ),
                _ => {}
            }
            channel.push_str(&format!(
                "\
                mov w9, #0x4e49\nmovk w9, #0x3152, lsl #16\nstr w9, [sp]\n\
                mov w9, #{tag}\nstrb w9, [sp, #4]\nstur x0, [sp, #5]\n\
                mov x1, sp\nmov x2, #13\nbl Lwrite_all\n"
            ));
            if ret == Some(Typ::String) {
                channel.push_str("cbz x21, Ldone\nmov x1, x20\nmov x2, x21\nbl Lwrite_all\n");
            }
            channel.push_str(
                r#"
Ldone:
    mov x0, x19
    b Lexit
Luncaught:
    mov x0, #1
    b Lexit
Lwrite_all:
    mov x22, x1
    mov x0, #3
    mov x16, #4
    svc #0x80
    b.cs Lfailed
    cbz x0, Lfailed
    add x1, x22, x0
    subs x2, x2, x0
    b.ne Lwrite_all
    ret
Lfailed:
    mov x0, #125
Lexit:
    mov x16, #1
    svc #0x80
    brk #0
"#,
            );
        }
        let mut asm = build_assembly(
            &lowered.code,
            &mapped_exports,
            &lowered.external_refs,
            &lowered.error_slot_refs,
            &lowered.data,
            &lowered.data_relocations,
            &lowered.global_relocs,
            entry,
        );
        asm.push_str(&channel);
        let asm_path = out_path.with_extension("s");
        std::fs::write(&asm_path, &asm).map_err(|e| format!("write assembly: {e}"))?;

        // Assemble with system assembler
        let obj_path = out_path.with_extension("o");
        let as_output = std::process::Command::new("as")
            .arg("-arch")
            .arg("arm64")
            .arg("-o")
            .arg(&obj_path)
            .arg(&asm_path)
            .output()
            .map_err(|e| format!("as invocation failed: {e}"))?;
        if !as_output.status.success() {
            return Err(format!(
                "assembly failed: {}",
                String::from_utf8_lossy(&as_output.stderr).trim()
            ));
        }

        // Link with system linker
        let sdk_root = find_sdk_root().unwrap_or_else(|| "/".to_string());
        let entry_name = native_link_name(entry);
        let ld_output = std::process::Command::new("ld")
            .arg("-o")
            .arg(out_path)
            .arg(&obj_path)
            .arg("-lSystem")
            .arg("-L")
            .arg(format!("{sdk_root}/usr/lib"))
            .arg("-arch")
            .arg("arm64")
            .arg("-macos_version_min")
            .arg("14.0")
            .arg("-e")
            .arg(&entry_name)
            .output()
            .map_err(|e| format!("ld invocation failed: {e}"))?;
        if !ld_output.status.success() {
            // Surface the linker's own diagnosis: "ld link failed" alone hides
            // which symbol was missing.
            return Err(format!(
                "ld link failed: {}",
                String::from_utf8_lossy(&ld_output.stderr).trim()
            ));
        }

        // Keep .s and .o for debugging; clean up on success
        return Ok(NativeArtifactOutcome {
            abi_path: None,
            degradations,
        });
    }

    // ponytail: writable globals need data relocations in library/object writers.
    if !lowered.global_relocs.is_empty() || !lowered.data_relocations.is_empty() {
        return Err(
            "native-lower: writable globals require the macOS executable assembly path".into(),
        );
    }

    // No external refs: write standalone Mach-O executable
    let install_name = out_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("libin.dylib");
    let install = match linkage {
        NativeLinkage::Dylib => format!("@rpath/{install_name}"),
        NativeLinkage::Executable | NativeLinkage::StaticLib => install_name.to_string(),
    };
    let abi_path = match linkage {
        NativeLinkage::Dylib | NativeLinkage::StaticLib => {
            let boundary = boundary_from_module(module, module_id, &lowered.exports);
            let abi_json = boundary_emit::emit_abi_manifest_with_package(
                &boundary,
                module.identity.package.as_deref(),
            );
            let abi_path = out_path.with_extension("abi.json");
            std::fs::write(&abi_path, abi_json)
                .map_err(|err| format!("write abi manifest `{}`: {err}", abi_path.display()))?;
            Some(abi_path)
        }
        NativeLinkage::Executable => None,
    };
    let image = MachOImage {
        code: lowered.code,
        entry_offset: lowered.entry_offset,
        exports: match linkage {
            NativeLinkage::Executable => Vec::new(),
            NativeLinkage::Dylib | NativeLinkage::StaticLib => lowered.exports,
        },
        external_refs: lowered.external_refs,
        internal_refs: lowered.internal_refs,
    };
    let mut file_bytes = Vec::new();
    macho::write_image(&image, linkage.into(), &install, &mut file_bytes);
    std::fs::write(out_path, &file_bytes)
        .map_err(|err| format!("write native artifact `{}`: {err}", out_path.display()))?;
    Ok(NativeArtifactOutcome {
        abi_path,
        degradations,
    })
}

pub fn host_supports_native_subset() -> bool {
    cfg!(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
    ))
}

#[cfg(test)]
mod tests {
    use super::super::TL_NATIVE_MODE;
    use super::*;

    #[test]
    fn failed_artifact_lowering_restores_native_mode() {
        TL_NATIVE_MODE.with(|mode| *mode.borrow_mut() = false);
        let mut module = crate::in_lang_parse::parse_in_source("fn main() {}").unwrap();
        module.decls.clear();
        let result = compile_native_artifact_with_report(
            &module,
            "test",
            "missing",
            NativeLinkage::Executable,
            Path::new("unused"),
        );
        let native_mode = TL_NATIVE_MODE.with(|mode| *mode.borrow());
        TL_NATIVE_MODE.with(|mode| *mode.borrow_mut() = false);
        assert!(result.is_err());
        assert!(!native_mode);
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn darwin_result_channel_preserves_f32_and_f64_entry_results() {
        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = TempDir(std::env::temp_dir().join(format!(
            "in-darwin-f32-channel-{}-{stamp}",
            std::process::id()
        )));
        std::fs::create_dir_all(&root.0).unwrap();
        let frame = root.0.join("result");
        let exe = root.0.join("program");
        let snan_f32_bits: u32 = 0xff80_0005;
        let snan_f64_bits: u64 = 0xfff0_0000_a000_0000;
        assert_eq!(snan_f32_bits, 4_286_578_693);
        assert_ne!(f64::from(0.1_f32).to_bits(), 0.1_f64.to_bits());
        let cases = [
            // Fast path (lower_f32): returns only in s0 without touching x0.
            (
                "fn main() -> f32 { return 1.5; }",
                Some(true),
                1.5_f64.to_bits(),
            ),
            (
                "fn main() -> f32 { return 0.1; }",
                Some(true),
                f64::from(0.1_f32).to_bits(),
            ),
            (
                "fn main() -> f32 { return -0.0; }",
                Some(true),
                (-0.0_f64).to_bits(),
            ),
            (
                "fn main() -> f32 { return f32_from_bits(1); }",
                Some(true),
                f64::from(f32::from_bits(1)).to_bits(),
            ),
            (
                "fn main() -> f32 { return f32_from_bits(2139095040); }",
                Some(true),
                f64::INFINITY.to_bits(),
            ),
            (
                "fn main() -> f32 { return f32_from_bits(4286578693); }",
                Some(true),
                snan_f64_bits,
            ),
            // General path (lower_util): while loop bypasses lower_f32 and narrows via emit_function_end.
            (
                "fn main() -> f32 { let x: f32 = 1.0; while x < 2.0 { x = x + 0.5; } return x; }",
                Some(false),
                2.0_f64.to_bits(),
            ),
            (
                "fn main() -> f32 { let x: f32 = 0.1; let i: Int = 0; while i < 1 { i = i + 1; } return x; }",
                Some(false),
                f64::from(0.1_f32).to_bits(),
            ),
            (
                "fn main() -> f32 { let x: f32 = f32_from_bits(4286578693); let i: Int = 0; while i < 1 { i = i + 1; } return x; }",
                Some(false),
                snan_f64_bits,
            ),
            // Comparison with f64 (Float): must preserve full 64-bit precision.
            (
                "fn main() -> Float { return 0.1; }",
                None,
                0.1_f64.to_bits(),
            ),
            (
                "fn main() -> Float { return 3.75; }",
                None,
                3.75_f64.to_bits(),
            ),
            (
                "fn main() -> Float { return -0.0; }",
                None,
                (-0.0_f64).to_bits(),
            ),
        ];
        for (source, expect_fast, expected_bits) in cases {
            let mut module = crate::in_lang_parse::parse_in_source(source).unwrap();
            let signatures = crate::core_ir::float32::lower_module(
                &mut module,
                crate::parser_registry::ParserId::In,
                true,
            )
            .unwrap();
            if let Some(expect_fast) = expect_fast {
                let prepared = crate::lower_core::prepared_native_module(&module);
                let functions =
                    super::super::collect_functions(prepared.as_ref(), &signatures).unwrap();
                assert_eq!(
                    super::super::lower_f32::lower(&functions["main"], &functions).is_some(),
                    expect_fast,
                    "{source}"
                );
            }
            let _guard = crate::core_ir::float32::SignatureGuard::lend(signatures);
            compile_native_artifact_with_options(
                &module,
                "test",
                "main",
                NativeLinkage::Executable,
                &exe,
                true,
            )
            .unwrap();
            std::fs::remove_file(&frame).ok();
            let output = std::process::Command::new("sh")
                .args(["-c", "exec \"$1\" 3>\"$FRAME\"", "sh"])
                .arg(&exe)
                .env("FRAME", &frame)
                .output()
                .unwrap();
            assert!(output.status.success(), "{source}: {output:?}");
            let mut expected = b"INR1".to_vec();
            expected.push(4);
            expected.extend_from_slice(&expected_bits.to_le_bytes());
            assert_eq!(std::fs::read(&frame).unwrap(), expected, "{source}");
        }
    }
}
