use crate::boundary_emit;
use crate::boundary_ir::{BoundaryModule, IN_ABI_VERSION};
use crate::core_ir::UnifiedModule;
use crate::native_emit::NativeLinkage;
use crate::native_emit::coff::{COFF_WINDOWS_TRIPLE, write_exit_process_exe};
use crate::native_emit::elf::{
    AARCH64_LINUX_TRIPLE, ARMV7_LINUX_GNUEABIHF_TRIPLE, ELF_LINUX_TRIPLE, ElfExecutable, ElfObject,
    THUMBV8M_MAIN_NONE_EABI_TRIPLE, X86RelocatableObject, aarch64_linux_exit_code,
    arm32_linux_exit_code, arm32_return_i32_object_code, write_aarch64_executable,
    write_aarch64_object_with_calls, write_arm32_executable, write_arm32_relocatable_object,
    write_thumb_relocatable_object, write_x86_data_object,
};
use crate::native_emit::macho::{MachOImage, write_static_archive};
use crate::native_emit::target::AARCH64_NONE_TRIPLE;
use crate::native_emit::thumb_lower;
use crate::native_emit::wasm::{WASM32_UNKNOWN_TRIPLE, WasmModule, write_scalar_i32_module};
use crate::native_emit::x86_64_lower::{
    X86_64_TRIPLE, lower_module_in_software, lower_module_with_bases, lower_native_module,
};
use crate::target::{ANDROID_ARM64, ANDROID_X86_64, AppleTarget, apple_target};

pub const NATIVE_OBJECT_SUBSET: &str = "native-object-subset";

pub struct NativeObjectRequest<'a> {
    pub target_triple: &'a str,
    pub linkage: NativeLinkage,
    pub entry: &'a str,
    pub exit_code: u8,
    pub module: &'a UnifiedModule,
    pub module_id: &'a str,
    pub base: Option<u64>,
}

pub struct NativeObjectArtifact {
    pub bytes: Vec<u8>,
    pub artifact_kind: &'static str,
    pub backend_level: &'static str,
    pub runtime_level: &'static str,
    pub reason_code: &'static str,
    pub reason: &'static str,
    pub abi_manifest: Option<String>,
}

pub fn emit_native_object(request: &NativeObjectRequest<'_>) -> Option<NativeObjectArtifact> {
    try_emit_native_object(request, false).ok().flatten()
}

/// Distinguish unsupported target selection from a selected backend's failure.
pub(crate) fn try_emit_native_object(
    request: &NativeObjectRequest<'_>,
    package_program: bool,
) -> Result<Option<NativeObjectArtifact>, String> {
    struct WidthGuard(bool);
    impl Drop for WidthGuard {
        fn drop(&mut self) {
            crate::native_emit::x86_64::set_32bit(self.0);
        }
    }
    let _width = WidthGuard(crate::native_emit::x86_64::is_32bit());
    match (request.target_triple, request.linkage) {
        (ELF_LINUX_TRIPLE | ANDROID_X86_64, NativeLinkage::StaticLib) => {
            emit_x86_64_elf_object(request, package_program)
        }
        (ELF_LINUX_TRIPLE, NativeLinkage::Executable) => {
            emit_x86_64_elf_executable(request).map(Some)
        }
        (COFF_WINDOWS_TRIPLE, NativeLinkage::Executable) => {
            Ok(Some(emit_x86_64_pe_executable(request)))
        }
        (COFF_WINDOWS_TRIPLE, NativeLinkage::StaticLib) => {
            crate::native_emit::x86_64::set_32bit(false);
            let (bytes, exports) = super::coff::static_archive(request.module, request.entry)?;
            Ok(Some(NativeObjectArtifact {
                bytes,
                artifact_kind: "coff-static-archive",
                backend_level: "owned-object-subset",
                runtime_level: "none",
                reason_code: NATIVE_OBJECT_SUBSET,
                reason: "AMD64 COFF archive with Microsoft x64 exports and external call relocations",
                abi_manifest: Some(object_abi_manifest(
                    request,
                    exports.iter().map(String::as_str),
                )),
            }))
        }
        (AARCH64_LINUX_TRIPLE | ANDROID_ARM64 | AARCH64_NONE_TRIPLE, NativeLinkage::StaticLib) => {
            emit_aarch64_elf_object(request, package_program)
        }
        (AARCH64_LINUX_TRIPLE, NativeLinkage::Executable) => {
            Ok(Some(emit_aarch64_elf_executable(request)))
        }
        (ARMV7_LINUX_GNUEABIHF_TRIPLE, NativeLinkage::StaticLib) => {
            Ok(emit_arm32_elf_object(request))
        }
        (ARMV7_LINUX_GNUEABIHF_TRIPLE, NativeLinkage::Executable) => {
            Ok(Some(emit_arm32_elf_executable(request)))
        }
        (WASM32_UNKNOWN_TRIPLE, NativeLinkage::StaticLib) => Ok(emit_wasm32_module(request)),
        ("i386-unknown-none", NativeLinkage::StaticLib)
        | ("i686-unknown-none", NativeLinkage::StaticLib)
        | (X86_64_TRIPLE, NativeLinkage::StaticLib) => emit_x86_64_freestanding_object(request),
        (THUMBV8M_MAIN_NONE_EABI_TRIPLE, NativeLinkage::StaticLib) => {
            emit_thumbv8m_freestanding_object(request).map(Some)
        }
        (triple, NativeLinkage::StaticLib) => match apple_target(triple) {
            Some(target) if target.is_intel() => emit_x86_64_macho_archive(request, target),
            Some(target) => emit_aarch64_macho_archive(request, target, package_program),
            None => Ok(None),
        },
        _ => Ok(None),
    }
}

fn emit_thumbv8m_freestanding_object(
    request: &NativeObjectRequest<'_>,
) -> Result<NativeObjectArtifact, String> {
    let result = thumb_lower::lower_module(request.module, request.entry)?;
    let object = ElfObject {
        code: result.code,
        export_name: request.entry.to_string(),
        exports: result
            .exports
            .into_iter()
            .filter(|(name, off)| name != request.entry || *off != 0)
            .collect(),
        undefs: result.externs,
        x86_plt_relocs: vec![],
        thumb_calls: result.relocations,
        thumb_addr_refs: result.addr_relocs,
    };
    let mut bytes = Vec::new();
    write_thumb_relocatable_object(&object, &mut bytes);
    Ok(NativeObjectArtifact {
        bytes,
        artifact_kind: "elf32-relocatable-object",
        backend_level: "owned-native-subset-freestanding-thumb",
        runtime_level: "freestanding-none",
        reason_code: "native-thumbv8m-main-none-eabi-freestanding",
        reason: "inauguration owns ELF32 Thumb-2 freestanding object emission with real Core IR lowering for the owned scalar subset on thumbv8m.main-none-eabi",
        abi_manifest: Some(object_abi_manifest(request, elf_exports(&object))),
    })
}

fn emit_x86_64_pe_executable(request: &NativeObjectRequest<'_>) -> NativeObjectArtifact {
    let mut bytes = Vec::new();
    write_exit_process_exe(request.exit_code, &mut bytes);
    NativeObjectArtifact {
        bytes,
        artifact_kind: "pe-executable",
        backend_level: "owned-native-subset-x86_64",
        runtime_level: "windows-exitprocess",
        reason_code: "native-x86_64-windows-exe-subset",
        reason: "inauguration owns PE32+ executable emission with kernel32 ExitProcess import for const-evaluable scalar entry functions on this target",
        abi_manifest: None,
    }
}

pub(crate) fn x86_object_bytes(
    result: &crate::native_emit::x86_64_lower::X86_64CompileResult,
    exports: &[(String, u32)],
    is_64: bool,
) -> Result<Vec<u8>, String> {
    let mut legacy_sites = result.relocations.clone();
    let mut typed_sites = result
        .absolute_refs
        .iter()
        .map(|reference| reference.site)
        .collect::<Vec<_>>();
    legacy_sites.sort_unstable();
    typed_sites.sort_unstable();
    if legacy_sites != typed_sites {
        return Err("x86 object is missing absolute relocation metadata".into());
    }
    let calls = result
        .extern_calls
        .iter()
        .map(|(symbol, site)| {
            site.checked_add(1)
                .map(|site| (site, symbol.clone()))
                .ok_or_else(|| "x86 call relocation offset overflow".to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    write_x86_data_object(
        &X86RelocatableObject {
            code: &result.code,
            data: &result.data,
            exports,
            undefs: &result.externs,
            calls: &calls,
            absolute_refs: &result.absolute_refs,
            data_relocations: &result.data_relocations,
        },
        is_64,
    )
}

fn emit_x86_64_elf_object(
    request: &NativeObjectRequest<'_>,
    package_program: bool,
) -> Result<Option<NativeObjectArtifact>, String> {
    crate::native_emit::x86_64::set_32bit(false);
    let mut result = lower_native_module(request.module, request.entry)?;
    // A library leaves main to its caller. The program object is that caller.
    if package_program {
        result.exports = vec![(request.entry.to_string(), result.entry_offset)];
    } else {
        result.exports.retain(|(name, _)| name != "main");
    }
    if request.target_triple == ANDROID_X86_64 {
        if !result.absolute_refs.is_empty() {
            return Err("Android shared objects cannot contain absolute text relocations".into());
        }
        crate::native_emit::x86_64_lower::adapt_sysv_exports(request.module, &mut result)?;
    }
    let bytes = x86_object_bytes(&result, &result.exports, true)?;
    Ok(Some(NativeObjectArtifact {
        bytes,
        artifact_kind: "elf-relocatable-object",
        backend_level: "owned-object-subset",
        runtime_level: "none",
        reason_code: NATIVE_OBJECT_SUBSET,
        reason: "inauguration lowers x86_64 ELF objects with writable data, section-relative absolute references and external call relocations",
        abi_manifest: Some(object_abi_manifest(
            request,
            result.exports.iter().map(|(name, _)| name.as_str()),
        )),
    }))
}

fn emit_aarch64_elf_object(
    request: &NativeObjectRequest<'_>,
    package_program: bool,
) -> Result<Option<NativeObjectArtifact>, String> {
    let mut lowered = crate::native_emit::lower::lower_native_module_for_target(
        request.module,
        request.entry,
        NativeLinkage::StaticLib,
        request.target_triple,
    )?;
    let freestanding = request.target_triple == AARCH64_NONE_TRIPLE;
    if !lowered.global_relocs.is_empty()
        || !lowered.data_relocations.is_empty()
        || (freestanding && !lowered.external_refs.is_empty())
        || !lowered.degradations.is_empty()
    {
        return Ok(None);
    }
    // A private main can precede the first public symbol and still be called.
    let Some(base) = lowered.exports.iter().map(|export| export.offset).min() else {
        return Ok(None);
    };
    if !freestanding && !package_program {
        lowered.exports.retain(|export| export.name != "main");
    }
    let Some(first) = lowered.exports.iter().min_by_key(|export| export.offset) else {
        return Ok(None);
    };
    let primary_offset = first.offset - base;
    let export_name = first.name.clone();
    let mut undefs = Vec::new();
    for (site, symbol) in &mut lowered.external_refs {
        *site -= base;
        if symbol.is_empty() || symbol.contains('\0') {
            return Err("invalid AArch64 ELF import name".into());
        }
        if !undefs.contains(symbol) {
            undefs.push(symbol.clone());
        }
    }
    // Remove only the unused executable-entry prefix.
    // Internal references are PC-relative, so a uniform shift preserves them.
    let object = ElfObject {
        code: lowered.code.split_off(base as usize),
        export_name: export_name.clone(),
        exports: lowered
            .exports
            .into_iter()
            .filter(|export| export.name != export_name)
            .map(|export| (export.name, export.offset - base))
            .collect(),
        undefs,
        thumb_calls: vec![],
        thumb_addr_refs: vec![],
        x86_plt_relocs: vec![],
    };
    let mut bytes = Vec::new();
    write_aarch64_object_with_calls(&object, primary_offset, &lowered.external_refs, &mut bytes);
    Ok(Some(NativeObjectArtifact {
        bytes,
        artifact_kind: "elf-relocatable-object",
        backend_level: if freestanding {
            "owned-native-subset-freestanding"
        } else {
            "owned-native-subset-aarch64-static"
        },
        runtime_level: if freestanding {
            "freestanding-none"
        } else {
            "none"
        },
        reason_code: if freestanding {
            "native-aarch64-unknown-none-freestanding"
        } else {
            NATIVE_OBJECT_SUBSET
        },
        reason: "inauguration emits ELF64 AArch64 relocatable objects with real Core IR function bodies and public function exports",
        abi_manifest: Some(object_abi_manifest(request, elf_exports(&object))),
    }))
}

fn emit_aarch64_elf_executable(request: &NativeObjectRequest<'_>) -> NativeObjectArtifact {
    let exe = ElfExecutable {
        code: aarch64_linux_exit_code(request.exit_code),
        entry_offset: 0,
    };
    let mut bytes = Vec::new();
    write_aarch64_executable(&exe, &mut bytes);
    NativeObjectArtifact {
        bytes,
        artifact_kind: "elf-executable",
        backend_level: "owned-native-subset-aarch64",
        runtime_level: "linux-syscall-exit",
        reason_code: "native-aarch64-linux-exit-subset",
        reason: "inauguration owns ELF64 AArch64 Linux executable emission for const-evaluable scalar entry functions on this target",
        abi_manifest: None,
    }
}

fn emit_arm32_elf_object(request: &NativeObjectRequest<'_>) -> Option<NativeObjectArtifact> {
    // ponytail: ARM32 objects only support pure i32 entries until general body lowering exists.
    let value = i32::try_from(crate::owned_compile::pure_entry_scalar_value(
        request.module,
        request.entry,
    )?)
    .ok()?;
    let object = ElfObject {
        code: arm32_return_i32_object_code(value),
        export_name: request.entry.to_string(),
        exports: vec![],
        undefs: vec![],
        thumb_calls: vec![],
        thumb_addr_refs: vec![],
        x86_plt_relocs: vec![],
    };
    let mut bytes = Vec::new();
    write_arm32_relocatable_object(&object, &mut bytes);
    Some(NativeObjectArtifact {
        bytes,
        artifact_kind: "elf32-relocatable-object",
        backend_level: "owned-object-subset",
        runtime_level: "none",
        reason_code: NATIVE_OBJECT_SUBSET,
        reason: "inauguration owns ELF32 ARM relocatable object emission for const-evaluable scalar entry functions on this target",
        abi_manifest: Some(object_abi_manifest(request, elf_exports(&object))),
    })
}

fn emit_arm32_elf_executable(request: &NativeObjectRequest<'_>) -> NativeObjectArtifact {
    let exe = ElfExecutable {
        code: arm32_linux_exit_code(request.exit_code),
        entry_offset: 0,
    };
    let mut bytes = Vec::new();
    write_arm32_executable(&exe, &mut bytes);
    NativeObjectArtifact {
        bytes,
        artifact_kind: "elf32-executable",
        backend_level: "owned-native-subset-arm32",
        runtime_level: "linux-syscall-exit",
        reason_code: "native-armv7-linux-exit-subset",
        reason: "inauguration owns ELF32 ARM Linux executable emission for const-evaluable scalar entry functions on this target",
        abi_manifest: None,
    }
}

fn emit_x86_64_macho_archive(
    request: &NativeObjectRequest<'_>,
    target: AppleTarget,
) -> Result<Option<NativeObjectArtifact>, String> {
    crate::native_emit::x86_64::set_32bit(false);
    let mut lowered = lower_native_module(request.module, request.entry)?;
    if !lowered.relocations.is_empty()
        || !lowered.absolute_refs.is_empty()
        || !lowered.global_relocs.is_empty()
        || !lowered.data_relocations.is_empty()
        || !lowered.data.is_empty()
    {
        return Err("x86_64 Mach-O does not support absolute relocations or writable data".into());
    }
    lowered.exports.retain(|(name, _)| name != "main");
    if lowered.exports.is_empty() || !lowered.degradations.is_empty() {
        return Err("x86_64 Mach-O requires fully lowered exports".into());
    }
    crate::native_emit::x86_64_lower::adapt_sysv_exports(request.module, &mut lowered)?;
    let mut external_refs = Vec::new();
    for (name, site) in lowered.extern_calls {
        // X86_64_RELOC_BRANCH addresses the displacement, not the E8 opcode.
        let start = site as usize;
        if name.starts_with('@')
            || site >= i32::MAX as u32
            || lowered.code.get(start..start + 5) != Some(&[0xe8, 0, 0, 0, 0])
        {
            return Err(format!(
                "unsupported x86_64 Mach-O call relocation for {name} at {site}"
            ));
        }
        external_refs.push((site + 1, format!("_{name}")));
    }
    let image = MachOImage {
        code: lowered.code,
        entry_offset: None,
        exports: lowered
            .exports
            .into_iter()
            .map(|(name, offset)| super::ExportSymbol { name, offset })
            .collect(),
        external_refs,
        internal_refs: Vec::new(),
    };
    let mut bytes = Vec::new();
    write_static_archive(&image, request.entry, target, &mut bytes);
    Ok(Some(NativeObjectArtifact {
        bytes,
        artifact_kind: "mach-o-static-archive",
        backend_level: "owned-native-subset-x86_64-static",
        runtime_level: "none",
        reason_code: NATIVE_OBJECT_SUBSET,
        reason: "x86_64 Mach-O static archive with SysV scalar exports and external call relocations",
        abi_manifest: Some(object_abi_manifest(
            request,
            image.exports.iter().map(|e| e.name.as_str()),
        )),
    }))
}

fn emit_aarch64_macho_archive(
    request: &NativeObjectRequest<'_>,
    target: AppleTarget,
    package_program: bool,
) -> Result<Option<NativeObjectArtifact>, String> {
    let mut lowered = crate::native_emit::lower::lower_native_module(
        request.module,
        request.entry,
        NativeLinkage::StaticLib,
    )?;
    if !package_program {
        lowered.exports.retain(|export| export.name != "main");
    }
    // The object writer has no writable data section; every export must be fully lowered.
    if lowered.exports.is_empty()
        || !lowered.global_relocs.is_empty()
        || !lowered.data_relocations.is_empty()
        || !lowered.degradations.is_empty()
    {
        return Ok(None);
    }
    let image = MachOImage {
        code: lowered.code,
        entry_offset: None,
        exports: lowered.exports,
        external_refs: lowered.external_refs,
        internal_refs: lowered.internal_refs,
    };
    let mut bytes = Vec::new();
    write_static_archive(&image, request.entry, target, &mut bytes);
    Ok(Some(NativeObjectArtifact {
        bytes,
        artifact_kind: "mach-o-static-archive",
        backend_level: "owned-native-subset-aarch64-static",
        runtime_level: "none",
        reason_code: NATIVE_OBJECT_SUBSET,
        reason: "inauguration emits Mach-O static archives containing real AArch64 Core IR function bodies and external call relocations",
        abi_manifest: Some(object_abi_manifest(
            request,
            image.exports.iter().map(|e| e.name.as_str()),
        )),
    }))
}

fn emit_x86_64_elf_executable(
    request: &NativeObjectRequest<'_>,
) -> Result<NativeObjectArtifact, String> {
    let bytes = super::elf::lower_x86_executable(request.module, request.entry)?;
    Ok(NativeObjectArtifact {
        bytes,
        artifact_kind: "elf-executable",
        backend_level: "owned-native-subset-x86_64",
        runtime_level: "linux-syscall-exit",
        reason_code: "native-x86_64-linux-exit-subset",
        reason: "inauguration lowers x86_64 Linux executable bodies with writable data, error storage and owned runtime imports",
        abi_manifest: None,
    })
}

fn emit_x86_64_freestanding_object(
    request: &NativeObjectRequest<'_>,
) -> Result<Option<NativeObjectArtifact>, String> {
    let is_i386 =
        request.target_triple.starts_with("i386-") || request.target_triple.starts_with("i686-");
    crate::native_emit::x86_64::set_32bit(is_i386);
    // ET_REL section relocations determine final placement, independently of --base.
    // The x86_64 guest has no vector registers, so its floats are computed in software.
    let base = request.base.unwrap_or(0);
    let result = if is_i386 {
        lower_module_with_bases(request.module, request.entry, base, 0)?
    } else {
        lower_module_in_software(request.module, request.entry, base, 0)?
    };
    let bytes = x86_object_bytes(&result, &result.exports, !is_i386)?;
    Ok(Some(NativeObjectArtifact {
        bytes,
        artifact_kind: "elf-relocatable-object",
        backend_level: "owned-native-subset-freestanding",
        runtime_level: "freestanding-none",
        reason_code: if is_i386 {
            "native-i386-unknown-none-freestanding"
        } else {
            "native-x86_64-unknown-none-freestanding"
        },
        reason: if is_i386 {
            "inauguration owns ELF32 i386 relocatable function bodies, writable data and code/data relocations"
        } else {
            "inauguration owns ELF64 x86_64 relocatable function bodies, writable data and code/data relocations"
        },
        abi_manifest: Some(object_abi_manifest(
            request,
            result.exports.iter().map(|(name, _)| name.as_str()),
        )),
    }))
}

fn emit_wasm32_module(request: &NativeObjectRequest<'_>) -> Option<NativeObjectArtifact> {
    // ponytail: this writer only lowers a pure scalar entry until it gains general body lowering.
    let value = i32::try_from(crate::owned_compile::pure_entry_scalar_value(
        request.module,
        request.entry,
    )?)
    .ok()?;
    let module = WasmModule {
        export_name: request.entry.to_string(),
        value,
    };
    let mut bytes = Vec::new();
    write_scalar_i32_module(&module, &mut bytes);
    Some(NativeObjectArtifact {
        bytes,
        artifact_kind: "wasm-module",
        backend_level: "owned-object-subset",
        runtime_level: "none",
        reason_code: NATIVE_OBJECT_SUBSET,
        reason: "inauguration owns WebAssembly module emission for const-evaluable scalar entry functions on this target",
        abi_manifest: None,
    })
}

fn elf_exports(object: &ElfObject) -> impl Iterator<Item = &str> {
    std::iter::once(object.export_name.as_str())
        .chain(object.exports.iter().map(|(name, _)| name.as_str()))
}

fn object_abi_manifest<'a>(
    request: &NativeObjectRequest<'_>,
    exports: impl IntoIterator<Item = &'a str>,
) -> String {
    boundary_emit::emit_abi_manifest_with_package(
        &BoundaryModule {
            abi_version: IN_ABI_VERSION,
            module: request
                .module
                .effective_module_id(request.module_id)
                .to_string(),
            layouts: Vec::new(),
            symbols: crate::native_emit::lower::boundary_symbols(request.module, exports),
            allocators: Vec::new(),
            layout_hash: String::new(),
        }
        .with_layout_hash(),
        request.module.identity.package.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_ir::{CoreModuleIdentity, Decl, Expr, Stmt, Typ, UnifiedModule};

    fn scalar_answer_module() -> UnifiedModule {
        UnifiedModule::with_identity(
            vec![Decl::Function {
                name: "answer".into(),
                params: vec![],
                ret: Typ::Int,
                body: vec![Stmt::Return(Some(Expr::IntLit(42)))],
                type_params: vec![],
            }],
            CoreModuleIdentity::default(),
        )
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn macho_archive_links_and_executes_its_function_body() {
        for (module, caller) in [
            (crate::in_lang_parse::parse_in_library_source("fn _answer() -> Int { return 42; }").unwrap(), "long long _answer(void); int main(void) { return (int)_answer(); }"),
            (scalar_answer_module(), "long long answer(void); int main(void) { return (int)answer(); }"),
            (crate::in_lang_parse::parse_in_library_source("fn next(n: Int) -> Int { return n + 1; }\nfn answer() -> Int { let pointer: Int = next; return invoke_native1(pointer, next(40)); }").unwrap(), "long long answer(void); int main(void) { return (int)answer(); }"),
            (crate::in_lang_parse::parse_in_source("fn helper() -> Int { return 35; }\nfn main() -> Int { return helper() + 7; }\nfn answer() -> Int { return main(); }").unwrap(), "long long answer(void); int main(void) { return (int)answer(); }"),
            (crate::in_lang_parse::parse_in_library_source("fn answer(base: Int) -> Int { base[1] = 7; return (base + 16)[-1] + 35; }").unwrap(), "long long answer(long long); int main(void) { long long words[] = {10, 20, 30, 40}; long long result = answer((long long)words); if (result != 42 || words[0] != 10 || words[1] != 7 || words[2] != 30 || words[3] != 40) return 99; return 42; }"),
            (crate::in_lang_parse::parse_in_library_source("fn answer() -> Int { return _add(5, 37); }").unwrap(), "long long _add(long long a, long long b) { return a + b; } long long answer(void); int main(void) { return (int)answer(); }"),
            (crate::in_lang_parse::parse_in_library_source("fn add(a: Int, b: Int) -> Int { return a + b; }\nfn answer() -> Int { return add(5, 37); }").unwrap(), "long long add(long long, long long); int main(void) { return (int)add(-5, 47); }"),
            (crate::in_lang_parse::parse_in_library_source("fn answer() -> Int { return labs(-42); }").unwrap(), "long long answer(void); int main(void) { return (int)answer(); }"),
            (crate::in_lang_parse::parse_in_library_source("fn helper(value: Int) -> Int { return labs(value); }\nfn answer() -> Int { return helper(-42); }").unwrap(), "long long answer(void); int main(void) { return (int)answer(); }"),
        ] {
        let request = NativeObjectRequest {
            target_triple: "aarch64-apple-darwin",
            linkage: NativeLinkage::StaticLib,
            entry: "answer",
            exit_code: 0,
            module: &module,
            module_id: "App",
            base: None,
        };
        let artifact = emit_native_object(&request).expect("archive");
        let dir = std::env::temp_dir().join(format!(
            "in-archive-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let lib = dir.join("libanswer.a");
        let c = dir.join("caller.c");
        let exe = dir.join("caller");
        std::fs::write(&lib, artifact.bytes).unwrap();
        std::fs::write(&c, caller).unwrap();
        let output = std::process::Command::new("cc")
            .args(["-arch", "arm64"])
            .arg(&c)
            .arg(&lib)
            .arg("-o")
            .arg(&exe)
            .output()
            .unwrap();
        let status = output
            .status
            .success()
            .then(|| std::process::Command::new(&exe).status().unwrap());
        std::fs::remove_dir_all(dir).unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(status.unwrap().code(), Some(42));
        }
    }

    #[test]
    fn aarch64_static_objects_reject_empty_degraded_and_writable_global_modules() {
        let mut degraded = scalar_answer_module();
        degraded.decls.push(Decl::Function {
            name: "unsupported".into(),
            params: vec![],
            ret: Typ::Array(Box::new(Typ::Array(Box::new(Typ::Int)))),
            body: vec![Stmt::Return(Some(Expr::ArrayLit(vec![])))],
            type_params: vec![],
        });
        for module in [
            UnifiedModule::new(Vec::new()),
            degraded,
            crate::in_lang_parse::parse_in_library_source(
                "var count: Int = 3;\nfn answer() -> Int { return count; }",
            )
            .unwrap(),
        ] {
            for target in [
                "aarch64-apple-darwin",
                AARCH64_LINUX_TRIPLE,
                AARCH64_NONE_TRIPLE,
            ] {
                let request = NativeObjectRequest {
                    target_triple: target,
                    linkage: NativeLinkage::StaticLib,
                    entry: "answer",
                    exit_code: 0,
                    module: &module,
                    module_id: "App",
                    base: None,
                };
                assert!(emit_native_object(&request).is_none(), "{target}");
            }
        }
    }

    #[test]
    fn dispatches_x86_64_staticlib_object() {
        let module = crate::in_lang_parse::parse_in_source(
            "fn answer() -> Int { return 42; }\nfn main() -> Int { return answer(); }",
        )
        .unwrap();
        let request = NativeObjectRequest {
            target_triple: ELF_LINUX_TRIPLE,
            linkage: NativeLinkage::StaticLib,
            entry: "answer",
            exit_code: 42,
            module: &module,
            module_id: "App",
            base: None,
        };
        let artifact = emit_native_object(&request).expect("object artifact");
        assert_eq!(artifact.artifact_kind, "elf-relocatable-object");
        assert_eq!(artifact.reason_code, NATIVE_OBJECT_SUBSET);
        assert!(artifact.bytes.windows(6).any(|window| window == b"answer"));
        // Real lowering: `mov rax, 42` inside a real prologue must appear.
        assert!(
            artifact
                .bytes
                .windows(8)
                .any(|w| w == [0x48, 0xB8, 42, 0, 0, 0, 0, 0])
        );
        let abi: BoundaryModule = serde_json::from_str(&artifact.abi_manifest.unwrap()).unwrap();
        assert_eq!(abi.layout_hash, abi.compute_layout_hash());
        assert!(matches!(abi.symbols.as_slice(), [symbol] if symbol.name == "answer"));
    }

    #[test]
    fn hosted_libraries_keep_the_callers_main_out_of_the_abi() {
        let module = crate::in_lang_parse::parse_in_source(
            "fn answer() -> Int { return 42; }\nfn main() -> Int { return answer(); }",
        )
        .unwrap();
        for target_triple in [
            COFF_WINDOWS_TRIPLE,
            "x86_64-apple-darwin",
            AARCH64_LINUX_TRIPLE,
            ANDROID_ARM64,
            "aarch64-apple-darwin",
            "aarch64-apple-ios",
            "aarch64-apple-ios-sim",
            "aarch64-apple-ios-macabi",
        ] {
            let artifact = emit_native_object(&NativeObjectRequest {
                target_triple,
                linkage: NativeLinkage::StaticLib,
                entry: "answer",
                exit_code: 0,
                module: &module,
                module_id: "App",
                base: None,
            })
            .expect("static archive");
            let abi: BoundaryModule =
                serde_json::from_str(&artifact.abi_manifest.unwrap()).unwrap();
            assert!(
                matches!(abi.symbols.as_slice(), [symbol] if symbol.name == "answer"),
                "{target_triple}"
            );
            assert!(
                !artifact.bytes.windows(5).any(|w| w == b"main\0"),
                "{target_triple}"
            );
        }
    }

    #[test]
    fn apple_silicon_package_programs_keep_their_main() {
        let module =
            crate::in_lang_parse::parse_in_source("fn main() -> Int { return 42; }").unwrap();
        let request = NativeObjectRequest {
            target_triple: "aarch64-apple-darwin",
            linkage: NativeLinkage::StaticLib,
            entry: "main",
            exit_code: 0,
            module: &module,
            module_id: "App",
            base: None,
        };
        let archive = try_emit_native_object(&request, true).unwrap().unwrap();
        assert!(archive.bytes.windows(6).any(|w| w == b"_main\0"));
        assert!(emit_native_object(&request).is_none());
    }

    #[test]
    fn coff_checks_the_interrupt_abi_of_the_requested_module() {
        use crate::in_lang_parse::parse_in_library_source;
        let handler =
            parse_in_library_source("interrupt fn answer() -> Int { return 42; }").unwrap();
        let ordinary = parse_in_library_source("fn answer() -> Int { return 42; }").unwrap();
        for (module, accepted) in [(&handler, false), (&ordinary, true)] {
            let request = NativeObjectRequest {
                target_triple: COFF_WINDOWS_TRIPLE,
                linkage: NativeLinkage::StaticLib,
                entry: "answer",
                exit_code: 0,
                module,
                module_id: "App",
                base: None,
            };
            assert_eq!(emit_native_object(&request).is_some(), accepted);
        }
    }

    #[test]
    fn sysv_objects_reject_by_value_records_even_without_float_slots() {
        use crate::core_ir::float32::{SignatureGuard, lower_module};
        use crate::in_lang_parse::parse_in_library_source;
        let export = "by-value parameter `row` for export `take`";
        let import = "by-value import `foreign`";
        for (source, expected) in [
            (
                "struct Row { Int x }\nfn take(row: Row) -> Int { return row.x; }",
                export,
            ),
            (
                "struct Row { Int x }\nfn take(row: Row, scale: f32) -> Int { return row.x; }",
                export,
            ),
            (
                "struct Row { Int x }\nextern c fn foreign(p: Row) -> Int;\nfn take() -> Int { let p = Row { x: 42 }; return foreign(p); }",
                import,
            ),
            (
                "struct Point { f32 x; f32 y }\nextern c fn foreign(p: Point) -> Int;\nfn take() -> Int { let p = Point { x: 1.25, y: -2.5 }; return foreign(p); }",
                import,
            ),
        ] {
            let mut module = parse_in_library_source(source).unwrap();
            let _guard = SignatureGuard::lend(lower_module(&mut module, false).unwrap());
            for target_triple in [ANDROID_X86_64, "x86_64-apple-darwin"] {
                let error = try_emit_native_object(
                    &NativeObjectRequest {
                        target_triple,
                        linkage: NativeLinkage::StaticLib,
                        entry: "take",
                        exit_code: 0,
                        module: &module,
                        module_id: "App",
                        base: None,
                    },
                    false,
                )
                .err()
                .expect("unsafe record ABI");
                assert!(error.contains(expected), "{source}: {error}");
            }
        }

        // Record construction can fail earlier in lowering. Exercise the return
        // guard independently using an already lowered scalar body.
        let scalar = parse_in_library_source("fn make(x: Int) -> Int { return x; }").unwrap();
        let mut result = lower_native_module(&scalar, "make").unwrap();
        let record = parse_in_library_source(
            "struct Row { Int x }\nfn make(x: Int) -> Row { return Row { x: x }; }",
        )
        .unwrap();
        let error =
            crate::native_emit::x86_64_lower::adapt_sysv_exports(&record, &mut result).unwrap_err();
        assert!(
            error.contains("by-value return for export `make`"),
            "{error}"
        );
    }

    #[test]
    fn sysv_objects_require_recorded_float_exports_and_refuse_float_imports() {
        use crate::core_ir::float32::{SignatureGuard, lower_module};
        for (source, imported) in [
            ("fn answer(x: Float) -> Int { return 1; }", false),
            ("fn answer() -> Float { return 2.5; }", false),
            (
                "extern c fn foreign(x: Float) -> Int;\nfn answer() -> Int { return foreign(2.5); }",
                true,
            ),
            (
                "extern c fn foreign() -> Float;\nfn answer() -> Float { return foreign(); }",
                true,
            ),
        ] {
            let mut module = crate::in_lang_parse::parse_in_library_source(source).unwrap();
            let signatures = lower_module(&mut module, false).unwrap();
            for target_triple in [ANDROID_X86_64, "x86_64-apple-darwin", ELF_LINUX_TRIPLE] {
                let request = NativeObjectRequest {
                    target_triple,
                    linkage: NativeLinkage::StaticLib,
                    entry: "answer",
                    exit_code: 0,
                    module: &module,
                    module_id: "App",
                    base: None,
                };
                if target_triple == ELF_LINUX_TRIPLE {
                    assert!(emit_native_object(&request).is_some(), "{source}");
                    continue;
                }
                let error = try_emit_native_object(&request, false)
                    .err()
                    .expect("unrecorded float ABI");
                assert!(
                    error.contains(if imported {
                        "imported float"
                    } else {
                        "`answer`"
                    }),
                    "{error}"
                );
                let _guard = SignatureGuard::lend(signatures.clone());
                assert_eq!(
                    emit_native_object(&request).is_some(),
                    !imported,
                    "{target_triple}: {source}"
                );
            }
        }
    }

    #[test]
    fn x86_object_adapter_refuses_missing_absolute_reference_metadata() {
        let module = crate::in_lang_parse::parse_in_source(
            "var count:Int=41;\nfn main()->Int{count=count+1;return count;}",
        )
        .unwrap();
        crate::native_emit::x86_64::set_32bit(false);
        let mut result = lower_native_module(&module, "main").unwrap();
        assert!(!result.data.is_empty());
        assert!(!result.absolute_refs.is_empty());
        let bytes = x86_object_bytes(&result, &result.exports, true).unwrap();
        let repeated = lower_native_module(&module, "main").unwrap();
        assert_eq!(
            bytes,
            x86_object_bytes(&repeated, &repeated.exports, true).unwrap()
        );
        result.absolute_refs.clear();
        assert!(x86_object_bytes(&result, &result.exports, true).is_err());
    }

    #[test]
    fn x86_64_staticlib_object_relocates_absolute_string_references() {
        let module = UnifiedModule::with_identity(
            vec![Decl::Function {
                name: "answer".into(),
                params: vec![],
                ret: Typ::Int,
                body: vec![
                    Stmt::Let("s".into(), None, Expr::StringLit("hi".into())),
                    Stmt::Return(Some(Expr::IntLit(42))),
                ],
                type_params: vec![],
            }],
            CoreModuleIdentity::default(),
        );
        let request = NativeObjectRequest {
            target_triple: ELF_LINUX_TRIPLE,
            linkage: NativeLinkage::StaticLib,
            entry: "answer",
            exit_code: 42,
            module: &module,
            module_id: "App",
            base: None,
        };
        let artifact = emit_native_object(&request).expect("relocatable string reference");
        assert!(
            artifact
                .bytes
                .windows(10)
                .any(|bytes| bytes == b".rela.text")
        );
        assert!(artifact.bytes.windows(2).any(|bytes| bytes == b"hi"));
        assert!(matches!(try_emit_native_object(&NativeObjectRequest {
            target_triple: "x86_64-apple-ios",
            ..request
        }, false), Err(reason) if reason.contains("absolute relocations")));
    }

    #[test]
    fn intel_macho_rejects_writable_globals() {
        let module = crate::in_lang_parse::parse_in_library_source(
            "var count: Int = 3;\nfn answer() -> Int { return count; }",
        )
        .unwrap();
        let result = try_emit_native_object(
            &NativeObjectRequest {
                target_triple: "x86_64-apple-darwin",
                linkage: NativeLinkage::StaticLib,
                entry: "answer",
                exit_code: 0,
                module: &module,
                module_id: "App",
                base: None,
            },
            false,
        );
        assert!(matches!(result, Err(reason) if reason.contains("writable data")));
    }

    #[test]
    fn intel_macho_relocates_the_call_displacement_and_preserves_c_names() {
        let module = crate::in_lang_parse::parse_in_library_source(
            "extern c fn _add(a: Int, b: Int) -> Int;\nfn answer() -> Int { return _add(5, 37); }",
        )
        .unwrap();
        let archive = emit_native_object(&NativeObjectRequest {
            target_triple: "x86_64-apple-ios-macabi",
            linkage: NativeLinkage::StaticLib,
            entry: "answer",
            exit_code: 0,
            module: &module,
            module_id: "App",
            base: None,
        })
        .unwrap()
        .bytes;
        let start = archive
            .windows(4)
            .position(|w| w == 0xfeedfacfu32.to_le_bytes())
            .unwrap();
        let object = &archive[start..];
        let word = |at: usize| u32::from_le_bytes(object[at..at + 4].try_into().unwrap());
        assert_eq!(
            word(24) & 0x2000,
            0,
            "keep internal calls in one linker atom"
        );
        let section = 32 + 72;
        let text = word(section + 48) as usize;
        let rel = word(section + 56) as usize;
        assert_eq!(word(section + 60), 1);
        assert_eq!(word(rel + 4), 0x2d000001); // external PC-relative branch, symbol 1
        let disp = text + word(rel) as usize;
        assert_eq!(object[disp - 1], 0xe8);
        assert_eq!(word(disp), 0);
        assert!(object.windows(7).any(|w| w == b"\0__add\0"));
    }

    #[test]
    fn dispatches_wasm32_staticlib_module() {
        let module = scalar_answer_module();
        let request = NativeObjectRequest {
            target_triple: WASM32_UNKNOWN_TRIPLE,
            linkage: NativeLinkage::StaticLib,
            entry: "answer",
            exit_code: 0,
            module: &module,
            module_id: "App",
            base: None,
        };
        let artifact = emit_native_object(&request).expect("wasm artifact");
        assert_eq!(artifact.artifact_kind, "wasm-module");
        assert_eq!(artifact.reason_code, NATIVE_OBJECT_SUBSET);
        assert!(artifact.bytes.windows(6).any(|window| window == b"answer"));
        assert!(artifact.abi_manifest.is_none());
        assert!(
            artifact
                .bytes
                .windows(3)
                .any(|bytes| bytes == [0x41, 42, 0x0b])
        );
    }

    #[test]
    fn wasm_constant_writer_rejects_missing_effectful_and_out_of_range_entries() {
        for module in [
            UnifiedModule::new(vec![]),
            crate::in_lang_parse::parse_in_library_source(
                "fn answer() -> Int { print(\"effect\"); return 42; }",
            )
            .unwrap(),
            crate::in_lang_parse::parse_in_library_source(
                "fn answer(x: Int) -> Int { return 42; }",
            )
            .unwrap(),
            crate::in_lang_parse::parse_in_library_source(
                "fn answer() -> Int { return 2147483648; }",
            )
            .unwrap(),
        ] {
            let request = NativeObjectRequest {
                target_triple: WASM32_UNKNOWN_TRIPLE,
                linkage: NativeLinkage::StaticLib,
                entry: "answer",
                exit_code: 0,
                module: &module,
                module_id: "App",
                base: None,
            };
            assert!(emit_native_object(&request).is_none());
        }
    }

    #[test]
    fn ignores_unsupported_target() {
        let module = UnifiedModule::new(Vec::new());
        let request = NativeObjectRequest {
            target_triple: "riscv64gc-unknown-none-elf",
            linkage: NativeLinkage::StaticLib,
            entry: "answer",
            exit_code: 42,
            module: &module,
            module_id: "App",
            base: None,
        };
        assert!(emit_native_object(&request).is_none());
    }

    #[test]
    fn android_only_emits_position_independent_static_objects() {
        let module = scalar_answer_module();
        for (target_triple, machine) in [(ANDROID_ARM64, 183), (ANDROID_X86_64, 62)] {
            let mut request = NativeObjectRequest {
                target_triple,
                linkage: NativeLinkage::StaticLib,
                entry: "answer",
                exit_code: 42,
                module: &module,
                module_id: "App",
                base: None,
            };
            let object = emit_native_object(&request).unwrap();
            assert_eq!(&object.bytes[16..20], &[1, 0, machine, 0]);
            for linkage in [NativeLinkage::Executable, NativeLinkage::Dylib] {
                request.linkage = linkage;
                assert!(emit_native_object(&request).is_none());
            }
            for source in [
                "var count: Int = 3;\nfn answer() -> Int { return count; }",
                "fn answer() -> void { print(\"hello\"); }",
            ] {
                let bad = crate::in_lang_parse::parse_in_library_source(source).unwrap();
                assert!(
                    emit_native_object(&NativeObjectRequest {
                        module: &bad,
                        linkage: NativeLinkage::StaticLib,
                        ..request
                    })
                    .is_none(),
                    "{target_triple}: {source}"
                );
            }
        }
    }

    #[test]
    fn aarch64_elf_only_allows_external_calls_on_hosted_targets() {
        for (source, hosted_ok) in [
            ("fn answer() -> Int { return labs(-42); }", true),
            (
                "extern c fn foreign(x: Int, y: Int) -> Int;\nfn answer() -> Int { return foreign(17, 29); }",
                true,
            ),
            (
                "var count: Int = 3;\nfn answer() -> Int { return count; }",
                false,
            ),
        ] {
            let module = crate::in_lang_parse::parse_in_library_source(source).unwrap();
            for target in [AARCH64_LINUX_TRIPLE, ANDROID_ARM64, AARCH64_NONE_TRIPLE] {
                let request = NativeObjectRequest {
                    target_triple: target,
                    linkage: NativeLinkage::StaticLib,
                    entry: "answer",
                    exit_code: 0,
                    module: &module,
                    module_id: "App",
                    base: None,
                };
                assert_eq!(
                    emit_native_object(&request).is_some(),
                    hosted_ok && target != AARCH64_NONE_TRIPLE,
                    "{target}: {source}"
                );
            }
        }
    }

    fn assert_arm64_elf_refusal(source: &str, targets: &[&str], expected: &str) {
        let module = crate::in_lang_parse::parse_in_library_source(source).unwrap();
        for &target_triple in targets {
            let error = try_emit_native_object(
                &NativeObjectRequest {
                    target_triple,
                    linkage: NativeLinkage::StaticLib,
                    entry: "answer",
                    exit_code: 0,
                    module: &module,
                    module_id: "App",
                    base: None,
                },
                false,
            )
            .err();
            assert!(
                error.as_deref().is_some_and(|e| e.contains(expected)),
                "{target_triple}: {source}: expected {expected}, got {error:?}"
            );
        }
    }

    #[test]
    fn aarch64_elf_rejects_darwin_runtime_with_or_without_an_import() {
        for source in [
            "fn answer() -> Int { return __inrt_str_len(\"abc\"); }",
            "extern c fn foreign(x: Int) -> Int;\nfn answer() -> Int { return foreign(__inrt_str_len(\"abc\")); }",
        ] {
            assert_arm64_elf_refusal(
                source,
                &[AARCH64_LINUX_TRIPLE, ANDROID_ARM64, AARCH64_NONE_TRIPLE],
                "AArch64 ELF objects cannot embed the Darwin syscall runtime",
            );
        }
    }

    #[test]
    fn aarch64_elf_rejects_two_word_integer_record_imports() {
        for (call, expected) in [
            (
                "extern c fn foreign(p: Pair) -> Int;\nfn answer() -> Int { let p = Pair { x: 17, y: 29 }; return foreign(p); }",
                "unsupported record parameter `p` for `foreign`",
            ),
            (
                "extern c fn foreign() -> Pair;\nfn answer() -> Int { let p = foreign(); return p.y; }",
                "unsupported record return for `foreign`",
            ),
        ] {
            let source = format!("struct Pair {{ Int x; Int y }}\n{call}");
            assert_arm64_elf_refusal(&source, &[AARCH64_LINUX_TRIPLE, ANDROID_ARM64], expected);
        }
    }

    #[test]
    fn aarch64_elf_objects_export_real_function_bodies() {
        // The body of main precedes both public functions and is called by one of them.
        let module = crate::in_lang_parse::parse_in_source(
            "fn sum(a: Int, b: Int) -> Int { return a + b; }\nfn main() -> Int { return sum(5, 37); }\nfn z_answer() -> Int { return main(); }",
        ).unwrap();
        for target in [AARCH64_LINUX_TRIPLE, ANDROID_ARM64, AARCH64_NONE_TRIPLE] {
            let request = NativeObjectRequest {
                target_triple: target,
                linkage: NativeLinkage::StaticLib,
                entry: "z_answer",
                exit_code: 0,
                module: &module,
                module_id: "App",
                base: None,
            };
            let artifact = emit_native_object(&request).expect("real object");
            let bytes = artifact.bytes;
            let u64_at = |offset: usize| {
                u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap()) as usize
            };
            let shoff = u64_at(40);
            let text_offset = u64_at(shoff + 64 + 24);
            let text_size = u64_at(shoff + 64 + 32);
            let symtab_offset = u64_at(shoff + 128 + 24);
            let symtab_size = u64_at(shoff + 128 + 32);
            let strtab_offset = u64_at(shoff + 192 + 24);
            let mut exports = Vec::new();
            for symbol in (symtab_offset + 24..symtab_offset + symtab_size).step_by(24) {
                let name_offset =
                    u32::from_le_bytes(bytes[symbol..symbol + 4].try_into().unwrap()) as usize;
                let name = bytes[strtab_offset + name_offset..]
                    .split(|byte| *byte == 0)
                    .next()
                    .unwrap();
                exports.push((
                    std::str::from_utf8(name).unwrap().to_string(),
                    u64_at(symbol + 8) as u32,
                    0,
                ));
            }
            let names: Vec<_> = exports.iter().map(|e| e.0.as_str()).collect();
            if target == AARCH64_NONE_TRIPLE {
                assert_eq!(names, ["main", "sum", "z_answer"]);
                assert_eq!(exports[0].1, 0);
            } else {
                assert_eq!(names, ["sum", "z_answer"], "{target}");
            }
            assert!(exports.windows(2).all(|pair| pair[0].1 < pair[1].1));
            let text = &bytes[text_offset..text_offset + text_size];
            assert_ne!(
                &text[..4],
                &[0, 0, 0, 0],
                "export points at the unused entry prefix"
            );
            #[cfg(target_arch = "aarch64")]
            {
                // Execute the emitted ISA on the host; this does not claim Linux runtime coverage.
                let mut rt = crate::jit_runtime::JitRuntime::new();
                rt.load(text, &exports, &[]).unwrap();
                assert_eq!(unsafe { rt.invoke("sum", &[-5, 68]).unwrap() }, 63);
                assert_eq!(unsafe { rt.invoke("z_answer", &[]).unwrap() }, 42);
            }
        }
    }

    #[test]
    fn dispatches_aarch64_linux_staticlib_object() {
        let module = scalar_answer_module();
        let request = NativeObjectRequest {
            target_triple: "aarch64-unknown-linux-gnu",
            linkage: NativeLinkage::StaticLib,
            entry: "answer",
            exit_code: 42,
            module: &module,
            module_id: "App",
            base: None,
        };
        let artifact = emit_native_object(&request).expect("aarch64 object artifact");
        assert_eq!(artifact.artifact_kind, "elf-relocatable-object");
        assert_eq!(artifact.reason_code, NATIVE_OBJECT_SUBSET);
        assert_eq!(
            u16::from_le_bytes([artifact.bytes[18], artifact.bytes[19]]),
            183
        );
    }

    #[test]
    fn apple_archives_identify_their_link_platform() {
        let module = scalar_answer_module();
        for (target_triple, platform, minos, sdk) in [
            ("aarch64-apple-darwin", 1, 0xe0000, 0xe0000),
            ("aarch64-apple-ios", 2, 0xa0000, 0),
            ("aarch64-apple-ios-sim", 7, 0xe0000, 0),
            ("aarch64-apple-ios-macabi", 6, 0xe0000, 0),
            ("x86_64-apple-darwin", 1, 0xa0c00, 0),
            ("x86_64-apple-ios", 7, 0xa0000, 0),
            ("x86_64-apple-ios-macabi", 6, 0xd0100, 0),
        ] {
            let request = NativeObjectRequest {
                target_triple,
                linkage: NativeLinkage::StaticLib,
                entry: "answer",
                exit_code: 42,
                module: &module,
                module_id: "App",
                base: None,
            };
            let artifact = emit_native_object(&request).expect("macho archive artifact");
            assert_eq!(artifact.artifact_kind, "mach-o-static-archive");
            assert_eq!(artifact.reason_code, NATIVE_OBJECT_SUBSET);
            assert_eq!(&artifact.bytes[..8], b"!<arch>\n");
            assert!(artifact.bytes.windows(7).any(|window| window == b"_answer"));
            let (cpu, subtype) = if target_triple.starts_with("x86_64") {
                (0x01000007, 3)
            } else {
                (0x0100000c, 0)
            };
            let header: Vec<u8> = [0xfeedfacfu32, cpu, subtype, 1]
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect();
            assert!(artifact.bytes.windows(header.len()).any(|w| w == header));
            let command: Vec<u8> = [0x32u32, 24, platform, minos, sdk, 0]
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect();
            assert!(
                artifact.bytes.windows(command.len()).any(|w| w == command),
                "{target_triple}"
            );
            for linkage in [NativeLinkage::Executable, NativeLinkage::Dylib] {
                assert!(emit_native_object(&NativeObjectRequest { linkage, ..request }).is_none());
            }
        }
    }

    #[test]
    fn object_emission_restores_instruction_width_on_success_and_failure() {
        let original = crate::native_emit::x86_64::is_32bit();
        for previous in [false, true] {
            for target in ["i386-unknown-none", X86_64_TRIPLE, ELF_LINUX_TRIPLE] {
                for module in [scalar_answer_module(), UnifiedModule::new(vec![])] {
                    crate::native_emit::x86_64::set_32bit(previous);
                    let request = NativeObjectRequest {
                        target_triple: target,
                        linkage: NativeLinkage::StaticLib,
                        entry: "answer",
                        exit_code: 0,
                        module: &module,
                        module_id: "App",
                        base: None,
                    };
                    let _ = emit_native_object(&request);
                    let actual = crate::native_emit::x86_64::is_32bit();
                    crate::native_emit::x86_64::set_32bit(original);
                    assert_eq!(actual, previous, "{target}");
                }
            }
        }
    }

    #[test]
    fn constant_and_freestanding_writers_refuse_unlowered_bodies() {
        for module in [
            UnifiedModule::new(vec![]),
            UnifiedModule::new(vec![Decl::Function {
                name: "answer".into(),
                params: vec![],
                ret: Typ::Int,
                body: vec![Stmt::Return(Some(Expr::Binary {
                    op: "**".into(),
                    lhs: Box::new(Expr::IntLit(2)),
                    rhs: Box::new(Expr::IntLit(3)),
                }))],
                type_params: vec![],
            }]),
        ] {
            for target in [
                ARMV7_LINUX_GNUEABIHF_TRIPLE,
                "i386-unknown-none",
                "i686-unknown-none",
                X86_64_TRIPLE,
            ] {
                let request = NativeObjectRequest {
                    target_triple: target,
                    linkage: NativeLinkage::StaticLib,
                    entry: "answer",
                    exit_code: 0,
                    module: &module,
                    module_id: "App",
                    base: None,
                };
                assert!(
                    emit_native_object(&request).is_none(),
                    "{target} fabricated a body"
                );
            }
        }
    }

    #[test]
    fn dispatches_arm32_staticlib_object() {
        let module = scalar_answer_module();
        let request = NativeObjectRequest {
            target_triple: "armv7-unknown-linux-gnueabihf",
            linkage: NativeLinkage::StaticLib,
            entry: "answer",
            exit_code: 0,
            module: &module,
            module_id: "App",
            base: None,
        };
        let artifact = emit_native_object(&request).expect("arm32 object artifact");
        assert_eq!(artifact.artifact_kind, "elf32-relocatable-object");
        assert_eq!(artifact.reason_code, NATIVE_OBJECT_SUBSET);
        assert!(
            artifact
                .bytes
                .windows(4)
                .any(|bytes| bytes == 0xe300_002au32.to_le_bytes())
        );
        assert_eq!(artifact.bytes[4], 1);
        assert_eq!(
            u16::from_le_bytes([artifact.bytes[18], artifact.bytes[19]]),
            40
        );
    }

    #[test]
    fn dispatches_aarch64_freestanding_object() {
        let module = scalar_answer_module();
        let request = NativeObjectRequest {
            target_triple: AARCH64_NONE_TRIPLE,
            linkage: NativeLinkage::StaticLib,
            entry: "answer",
            exit_code: 42,
            module: &module,
            module_id: "App",
            base: None,
        };
        let artifact = emit_native_object(&request).expect("aarch64 freestanding artifact");
        assert_eq!(artifact.artifact_kind, "elf-relocatable-object");
        assert_eq!(
            artifact.reason_code,
            "native-aarch64-unknown-none-freestanding"
        );
        assert_eq!(
            u16::from_le_bytes([artifact.bytes[18], artifact.bytes[19]]),
            183
        );
    }

    #[test]
    fn dispatches_x86_64_linux_executable() {
        let module = scalar_answer_module();
        let request = NativeObjectRequest {
            target_triple: ELF_LINUX_TRIPLE,
            linkage: NativeLinkage::Executable,
            entry: "answer",
            exit_code: 42,
            module: &module,
            module_id: "App",
            base: None,
        };
        let artifact = emit_native_object(&request).expect("x86 executable artifact");
        assert_eq!(artifact.artifact_kind, "elf-executable");
        assert_eq!(artifact.reason_code, "native-x86_64-linux-exit-subset");
        assert_eq!(
            u16::from_le_bytes([artifact.bytes[16], artifact.bytes[17]]),
            2
        );
    }

    #[test]
    fn dispatches_aarch64_linux_executable() {
        let module = UnifiedModule::new(Vec::new());
        let request = NativeObjectRequest {
            target_triple: AARCH64_LINUX_TRIPLE,
            linkage: NativeLinkage::Executable,
            entry: "answer",
            exit_code: 42,
            module: &module,
            module_id: "App",
            base: None,
        };
        let artifact = emit_native_object(&request).expect("aarch64 executable artifact");
        assert_eq!(artifact.artifact_kind, "elf-executable");
        assert_eq!(artifact.reason_code, "native-aarch64-linux-exit-subset");
        assert_eq!(
            u16::from_le_bytes([artifact.bytes[18], artifact.bytes[19]]),
            183
        );
    }

    #[test]
    fn dispatches_arm32_linux_executable() {
        let module = UnifiedModule::new(Vec::new());
        let request = NativeObjectRequest {
            target_triple: ARMV7_LINUX_GNUEABIHF_TRIPLE,
            linkage: NativeLinkage::Executable,
            entry: "answer",
            exit_code: 42,
            module: &module,
            module_id: "App",
            base: None,
        };
        let artifact = emit_native_object(&request).expect("arm32 executable artifact");
        assert_eq!(artifact.artifact_kind, "elf32-executable");
        assert_eq!(artifact.reason_code, "native-armv7-linux-exit-subset");
        assert_eq!(artifact.bytes[4], 1);
        assert_eq!(
            u16::from_le_bytes([artifact.bytes[18], artifact.bytes[19]]),
            40
        );
    }

    #[test]
    fn dispatches_thumbv8m_freestanding_object() {
        let module = crate::in_lang_parse::parse_in_source(
            r#"
fn answer() -> Int { return 42 }
fn main() -> void { return }
"#,
        )
        .expect("parse");
        let request = NativeObjectRequest {
            target_triple: THUMBV8M_MAIN_NONE_EABI_TRIPLE,
            linkage: NativeLinkage::StaticLib,
            entry: "answer",
            exit_code: 42,
            module: &module,
            module_id: "App",
            base: None,
        };
        let artifact = emit_native_object(&request).expect("thumbv8m freestanding artifact");
        assert_eq!(artifact.artifact_kind, "elf32-relocatable-object");
        assert_eq!(
            artifact.reason_code,
            "native-thumbv8m-main-none-eabi-freestanding"
        );
        assert_eq!(
            artifact.backend_level,
            "owned-native-subset-freestanding-thumb"
        );
        assert_eq!(artifact.bytes[4], 1);
        assert_eq!(
            u16::from_le_bytes([artifact.bytes[18], artifact.bytes[19]]),
            40
        );
        assert!(artifact.bytes.windows(6).any(|w| w == b"answer"));
        // Real lowering must emit movs r0,#42 (0x202A) somewhere in .text
        assert!(artifact.bytes.windows(2).any(|w| w == [0x2A, 0x20]));
    }

    #[test]
    fn thumbv8m_empty_module_fails_closed() {
        let module = UnifiedModule::new(Vec::new());
        let request = NativeObjectRequest {
            target_triple: THUMBV8M_MAIN_NONE_EABI_TRIPLE,
            linkage: NativeLinkage::StaticLib,
            entry: "answer",
            exit_code: 42,
            module: &module,
            module_id: "App",
            base: None,
        };
        assert!(emit_native_object(&request).is_none());
    }
}

#[cfg(test)]
mod detailed_object_failure_tests {
    use super::*;

    #[test]
    fn checked_dispatch_preserves_backend_errors_and_legacy_option_api() {
        let module =
            crate::in_lang_parse::parse_in_source("fn main(value:Float)->Int{return 42;}").unwrap();
        for target in ["i386-unknown-none", THUMBV8M_MAIN_NONE_EABI_TRIPLE] {
            let request = NativeObjectRequest {
                target_triple: target,
                linkage: NativeLinkage::StaticLib,
                entry: "main",
                exit_code: 0,
                module: &module,
                module_id: "diagnostics",
                base: None,
            };
            let error = match try_emit_native_object(&request, false) {
                Err(error) => error,
                _ => panic!("selected backend must retain its Float ABI failure"),
            };
            assert!(error.contains("Float"), "{target}: {error}");
            assert!(emit_native_object(&request).is_none());
        }
        let valid = crate::in_lang_parse::parse_in_source("fn main()->Int{return 42;}").unwrap();
        for (target, linkage, supported) in [
            (
                "riscv64gc-unknown-none-elf",
                NativeLinkage::StaticLib,
                false,
            ),
            ("aarch64-apple-darwin", NativeLinkage::Executable, false),
            ("i386-unknown-none", NativeLinkage::StaticLib, true),
            (
                THUMBV8M_MAIN_NONE_EABI_TRIPLE,
                NativeLinkage::StaticLib,
                true,
            ),
        ] {
            let request = NativeObjectRequest {
                target_triple: target,
                linkage,
                entry: "main",
                exit_code: 42,
                module: &valid,
                module_id: "diagnostics",
                base: None,
            };
            let artifact = try_emit_native_object(&request, false).unwrap();
            assert_eq!(artifact.is_some(), supported, "{target}");
            if let Some(artifact) = artifact {
                assert_eq!(&artifact.bytes[..4], b"\x7fELF");
            }
            assert_eq!(emit_native_object(&request).is_some(), supported);
        }
    }
}
