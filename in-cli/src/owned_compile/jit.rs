mod scalar_mir;

use crate::core_ir::{Decl, UnifiedModule};
use crate::crate_db;
use crate::dep_resolver;
use crate::jit_runtime;
use crate::native_emit::native_link;
use crate::native_emit::{self, NativeLinkage, antidecomp, lower, x86_64_lower};

use super::native::NativeCompileResult;
use super::report::jobs_for_request;
use super::{CompileTarget, EvalValue, OwnedCompileRequest, OwnedEmit};

/// Which register or pointer the entry's result has to be read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryResultKind {
    Int,
    Bool,
    Float,
    String,
    Void,
    None,
}

/// Resolve a JIT entry name against `module`'s function declarations.
/// Tries: exact match, namespaced (`.<entry>`), then falls
/// back to the first function so library crates without main can compile.
pub fn resolve_jit_entry(module: &UnifiedModule, entry: &str) -> String {
    let mut func_names = module.decls.iter().filter_map(|d| match d {
        Decl::Function { name, .. } => Some(name.as_str()),
        _ => None,
    });

    if func_names.clone().any(|n| n == entry) {
        return entry.to_string();
    }
    let dot_entry = format!(".{entry}");
    if let Some(found) = func_names.clone().find(|n| n.ends_with(&dot_entry)) {
        return found.to_string();
    }
    // Entry not found — use first non-closure function so libs compile
    func_names
        .find(|n| !n.starts_with("__closure_"))
        .map(|s| s.to_string())
        .unwrap_or_else(|| entry.to_string())
}

#[cfg(test)]
pub(crate) fn resolve_module_dependencies(
    module: &UnifiedModule,
    entry: Option<&str>,
    target: super::CompileTarget,
) -> Result<UnifiedModule, String> {
    resolve_module_dependencies_with_bindings(module, &Default::default(), entry, target)
        .map(crate::boundary_ir::CompileArtifact::into_semantic)
}

pub(crate) fn resolve_module_dependencies_with_bindings(
    module: &UnifiedModule,
    bindings: &crate::boundary_ir::UnaryMethodBindings,
    entry: Option<&str>,
    target: super::CompileTarget,
) -> Result<crate::boundary_ir::CompileArtifact, String> {
    let selected_entry = entry.map(|entry| {
        if target == super::CompileTarget::Jit {
            resolve_jit_entry(module, entry)
        } else {
            entry.to_string()
        }
    });
    let entry = selected_entry.as_deref();
    // Lazy dependency resolution: before lowering, resolve external
    // function calls by loading their source crates.
    let crate_db = crate_db::CrateDb::new();
    // Register std, core, alloc in parallel — each crate search is I/O bound.
    std::thread::scope(|s| {
        let crate_db = &crate_db;
        s.spawn(move || {
            for root in &crate_db.search_roots {
                let std_root = root.join("std");
                if std_root.join("src").exists() {
                    crate_db.register_crate("std", std_root);
                    break;
                }
            }
        });
        s.spawn(move || {
            for name in &["core", "alloc"] {
                for root in &crate_db.search_roots {
                    let crate_root = root.join(name);
                    if crate_root.join("src").exists() {
                        crate_db.register_crate(name, crate_root);
                        break;
                    }
                }
            }
        });
    });

    let resolved_module =
        dep_resolver::resolve_deps_for_entry_with_bindings(module, bindings, &crate_db, entry)?;

    // Existing caller modules retain their frontend's validation/compile-only policy.
    // This Rust validation view is needed only when lazy resolution adds source declarations.
    if resolved_module.module.decls.len() == module.decls.len() {
        let mut artifact = crate::boundary_ir::CompileArtifact::from_semantic(module.clone());
        artifact.unary_methods = resolved_module.unary_methods;
        return Ok(artifact);
    }

    // Debug log how many deps were resolved
    if resolved_module.files_parsed > 0 {
        eprintln!(
            "[dep-resolve] parsed {} files, added {} functions",
            resolved_module.files_parsed, resolved_module.functions_added,
        );
    }

    let caller_names: std::collections::HashSet<_> = module
        .decls
        .iter()
        .map(dep_resolver::declaration_name)
        .collect();
    let mut normalized = crate::typecheck::normalize_module(
        crate::parser_registry::ParserId::Rust,
        &resolved_module.module,
    );
    crate::typecheck::TypeChecker::new()
        .resolve_unary_methods(&mut normalized, &resolved_module.unary_methods)?;
    let mut caller_shapes = module.clone();
    crate::lower_core::desugar_module(&mut caller_shapes);
    let caller_functions: std::collections::HashSet<_> = caller_shapes
        .decls
        .iter()
        .filter_map(|decl| {
            if let Decl::Function { name, .. } = decl {
                Some(name.clone())
            } else {
                None
            }
        })
        .collect();
    let caller_globals: std::collections::HashSet<_> = caller_shapes
        .decls
        .iter()
        .filter_map(|decl| {
            if let Decl::Global { name, .. } = decl {
                Some(name.clone())
            } else {
                None
            }
        })
        .collect();
    let mut validation = normalized.clone();
    crate::lower_core::desugar_module(&mut validation);
    if let Some(entry) = entry {
        validation = super::native::native_entry_module(&validation, entry);
        // Import only the functions selected for validation. Otherwise the caller's
        // verifier sees unrelated Rust bodies that dependency resolution skipped.
        let reachable: std::collections::HashSet<_> = validation
            .decls
            .iter()
            .filter_map(|decl| match decl {
                Decl::Function { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        normalized.decls.retain(|decl| match decl {
            Decl::Function { name, .. } => reachable.contains(name.as_str()),
            _ => true,
        });
    }
    for decl in &mut validation.decls {
        match decl {
            Decl::Function { name, body, .. } if caller_functions.contains(name) => body.clear(),
            Decl::Global {
                name,
                init,
                constant_value,
                ..
            } if caller_globals.contains(name) => {
                *init = None;
                *constant_value = false;
            }
            _ => {}
        }
    }
    let report = crate::core_ir_verifier::verify_module(
        &validation,
        &crate::core_ir_verifier::VerifyOptions {
            entry: None,
            require_entry: false,
        },
    );
    if !report.ok {
        return Err(format!(
            "Rust dependency validation failed: {}",
            report
                .reason
                .unwrap_or_else(|| "invalid imported source".into())
        ));
    }
    let mut expanded = module.clone();
    // Normalization removes inline constants and generic templates, and may
    // append specializations. Declaration positions no longer identify owners.
    expanded.decls.extend(
        normalized
            .decls
            .into_iter()
            .filter(|decl| !caller_names.contains(dep_resolver::declaration_name(decl))),
    );
    let mut artifact = crate::boundary_ir::CompileArtifact::from_semantic(expanded);
    artifact.unary_methods = resolved_module.unary_methods;
    Ok(artifact)
}

pub(super) fn host_supports_jit() -> bool {
    lower::host_supports_native_subset() || cfg!(all(target_os = "macos", target_arch = "x86_64"))
}

/// JIT compile: lower to native machine code, load into JitRuntime, invoke entry.
#[cfg(test)]
pub fn compile_jit(
    module: &UnifiedModule,
    module_id: &str,
    request: &OwnedCompileRequest,
) -> Result<NativeCompileResult, String> {
    compile_jit_with_execution_state(module, module_id, request, &mut false)
}

pub(super) fn compile_jit_with_execution_state(
    module: &UnifiedModule,
    _module_id: &str,
    request: &OwnedCompileRequest,
    execution_started: &mut bool,
) -> Result<NativeCompileResult, String> {
    if !host_supports_jit() {
        return Err(
            "jit-host-unsupported: JIT requires macOS AArch64/x86_64 or Linux AArch64/x86_64"
                .to_string(),
        );
    }

    let _profile_guard = antidecomp::ProfileGuard::new(request.profile);

    let entry = request
        .entry
        .as_deref()
        .filter(|name| !name.is_empty())
        .unwrap_or("main");
    let resolved_entry = resolve_jit_entry(module, entry);

    // Rust aggregate ABIs are not consistently represented by every native backend.
    let compile_only = request
        .path
        .extension()
        .is_some_and(|extension| extension == "rs")
        && !rust_entry_can_execute(module, &resolved_entry, entry);
    if !compile_only
        && request
            .path
            .extension()
            .is_some_and(|extension| extension == "rs")
    {
        let reachable = super::native::native_entry_module(module, &resolved_entry);
        let verification = crate::core_ir_verifier::verify_module(
            &reachable,
            &crate::core_ir_verifier::VerifyOptions {
                entry: Some(resolved_entry.clone()),
                require_entry: true,
            },
        );
        if !verification.ok {
            return Err(format!(
                "jit-verification-failed: {}",
                verification
                    .reason
                    .unwrap_or_else(|| "invalid Rust Core IR".into())
            ));
        }
    }

    native_link::bootstrap_jit_native();

    // Scalar results arrive in the integer result register; Float uses its bits
    // and String points to an instring. The declared return type selects decoding.
    let entry_result_kind = module
        .decls
        .iter()
        .find_map(|decl| match decl {
            crate::core_ir::Decl::Function { name, ret, .. } if name == &resolved_entry => {
                Some(match ret.canonical() {
                    crate::core_ir::Typ::Int => EntryResultKind::Int,
                    crate::core_ir::Typ::Bool => EntryResultKind::Bool,
                    crate::core_ir::Typ::Float => EntryResultKind::Float,
                    crate::core_ir::Typ::String => EntryResultKind::String,
                    crate::core_ir::Typ::Void => EntryResultKind::Void,
                    _ => EntryResultKind::None,
                })
            }
            _ => None,
        })
        .unwrap_or(EntryResultKind::None);

    let scalar_mir = if !compile_only {
        scalar_mir::try_lower(module, &resolved_entry)
            .map_err(|reason| format!("jit-lowering-failed: {reason}"))?
    } else {
        None
    };
    let used_scalar_mir = scalar_mir.is_some();
    // Preserve the native backend for sources outside the scalar MIR subset.
    let lowered = if let Some(lowered) = scalar_mir {
        Ok(lowered)
    } else if cfg!(target_arch = "x86_64") {
        x86_64_lower::lower_jit_module(module, &resolved_entry).map(|result| {
            native_emit::lower::LoweredModule {
                code: result.code,
                data: result.data,
                data_relocations: result.data_relocations,
                global_relocs: result.global_relocs,
                entry_offset: Some(result.entry_offset),
                exports: vec![],
                internal_refs: Vec::new(),
                function_offsets: result.exports.into_iter().collect(),
                relocations: result
                    .relocations
                    .into_iter()
                    .map(|o| (o, result.codegen_base))
                    .collect(),
                external_refs: Vec::new(),
                degradations: result.degradations,
                error_slot_refs: Vec::new(),
            }
        })
    } else {
        lower::lower_module_with_jobs(
            module,
            &resolved_entry,
            NativeLinkage::Executable,
            jobs_for_request(request),
        )
    };
    let lowered = match lowered {
        Ok(lowered) => lowered,
        Err(reason)
            if compile_only
                && !crate::config::env_config().strict_lowering
                && (reason.starts_with("unsupported native initializer for global ")
                    || (request.entry.is_none()
                        && reason.starts_with("source-type-proof:")
                        && {
                            let proofs = crate::typecheck::TypeChecker::new()
                                .typed_proof_nodes(&module.decls);
                            !proofs.is_empty() && proofs.values().all(|proof| !proof.is_invalid())
                        })) =>
        {
            return Ok(NativeCompileResult {
                artifact_path: String::new(),
                eval_exit_code: None,
                eval_result: None,
                abi_path: None,
                backend_level: "owned-core-ir-only".into(),
                runtime_level: "not-executed".into(),
                reason_code: "jit-ir-only".into(),
                reason: format!("Rust compile-only module has no native code: {reason}"),
                degradations: Vec::new(),
            });
        }
        Err(reason) => return Err(format!("jit-lowering-failed: {reason}")),
    };

    let degradations = lowered.degradations;

    // Build function offset table for all compiled functions
    let function_offsets: Vec<(String, u32, u32)> = lowered
        .function_offsets
        .iter()
        .map(|(name, &offset)| {
            let next = lowered
                .function_offsets
                .values()
                .filter(|&&o| o > offset)
                .min()
                .copied()
                .unwrap_or(lowered.code.len() as u32);
            (name.clone(), offset, next - offset)
        })
        .collect();

    // Build function offset table for all compiled functions

    let mut rt = jit_runtime::JitRuntime::new();
    rt.load_with_data_relocations(
        &lowered.code,
        &function_offsets,
        &lowered.relocations,
        &lowered.data,
        &lowered.global_relocs,
        &lowered.data_relocations,
    )
    .map_err(|e| format!("jit-load-failed: {e}"))?;

    // Code the lowerer replaced with a trap cannot be executed: the trap writes
    // to stderr and exits, which would take the compiler process down with it.
    // Only traps the entry can reach matter; unreachable ones are dead code.
    if !compile_only && let Some(first) = degradations.iter().find(|d| d.reachable) {
        let live = degradations.iter().filter(|d| d.reachable).count();
        return Err(format!(
            "jit-degraded: {live} reachable function(s) could not be compiled to native code. {}; refusing to execute code that would trap",
            first.describe()
        ));
    }
    let (exit_code, eval_result) = if compile_only {
        (None, None)
    } else {
        *execution_started = true;
        let raw = unsafe { rt.invoke(&resolved_entry, &[]) }.ok_or_else(|| {
            format!("jit-invocation-failed: entry `{resolved_entry}` could not be invoked")
        })?;
        if let Some(value) = rt.invocation_error() {
            return Err(format!(
                "jit-uncaught-error: entry `{resolved_entry}` threw {value}"
            ));
        }
        match entry_result_kind {
            EntryResultKind::Int => (Some(raw as u8), Some(EvalValue::Int(raw))),
            EntryResultKind::Bool => (Some(raw as u8), Some(EvalValue::Bool(raw != 0))),
            EntryResultKind::Float => (Some(0), Some(EvalValue::Float(f64::from_bits(raw as u64)))),
            EntryResultKind::String => {
                let string = decode_jit_string(raw).ok_or_else(|| {
                    format!("jit-string-result-invalid: entry `{resolved_entry}` returned an invalid string reference")
                })?;
                // The decoded string is the value; the pointer is not an exit status.
                (Some(0), Some(EvalValue::Str(string)))
            }
            EntryResultKind::Void
                if matches!(request.emit, Some(super::OwnedEmit::ResultChannel)) =>
            {
                (Some(0), Some(EvalValue::Void))
            }
            EntryResultKind::Void => (Some(0), None),
            EntryResultKind::None => {
                // Unsupported result shapes remain distinct from Void.
                (Some(0), None)
            }
        }
    };

    let reason_code = if compile_only {
        "jit-compiled-only"
    } else {
        "jit-executed"
    };
    let reason = if compile_only {
        "JIT-compiled without execution: Rust module uses Core IR or invocation ABI features that cannot yet be executed"
    } else if used_scalar_mir {
        "JIT-compiled scalar MIR function executed via in-memory MAP_JIT page"
    } else {
        "JIT-compiled native function executed via in-memory MAP_JIT page"
    };

    Ok(NativeCompileResult {
        artifact_path: String::new(),
        eval_exit_code: exit_code,
        eval_result,
        abi_path: None,
        backend_level: "owned-native-jit".to_string(),
        runtime_level: "inrt-jit".to_string(),
        reason_code: reason_code.to_string(),
        reason: reason.to_string(),
        degradations,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExecutionAbiTarget {
    Aarch64,
    X86_64,
    Unsupported,
}

impl ExecutionAbiTarget {
    pub(super) fn host() -> Self {
        if cfg!(target_arch = "x86_64") {
            Self::X86_64
        } else if cfg!(target_arch = "aarch64") {
            Self::Aarch64
        } else {
            Self::Unsupported
        }
    }

    pub(super) fn for_triple(triple: Option<&str>) -> Self {
        let Some(triple) = triple else {
            return Self::host();
        };
        let arch = triple.split('-').next().unwrap_or("");
        match arch {
            "aarch64" | "arm64" | "arm64e" if !triple.ends_with("_ilp32") => Self::Aarch64,
            "x86_64" | "x86_64h" if !triple.ends_with("x32") => Self::X86_64,
            _ => Self::Unsupported,
        }
    }

    pub(super) fn for_request(request: &OwnedCompileRequest) -> Self {
        if request.target == CompileTarget::Jit {
            return Self::host();
        }
        if matches!(request.emit, Some(OwnedEmit::Sci { .. })) {
            let triple = request
                .target_triple
                .as_deref()
                .unwrap_or("x86_64-unknown-none");
            return match Self::for_triple(Some(triple)) {
                Self::X86_64 => Self::X86_64,
                _ => Self::Unsupported,
            };
        }
        Self::for_triple(request.target_triple.as_deref())
    }
}

pub(super) fn rust_entry_can_execute(module: &UnifiedModule, entry: &str, requested: &str) -> bool {
    rust_entry_can_execute_for_target(module, entry, requested, ExecutionAbiTarget::host())
}

pub(super) fn rust_entry_can_execute_for_target(
    module: &UnifiedModule,
    entry: &str,
    requested: &str,
    target: ExecutionAbiTarget,
) -> bool {
    use crate::core_ir::Typ;
    if target == ExecutionAbiTarget::Unsupported {
        return false;
    }
    let scalar = |typ: &Typ| {
        matches!(
            typ.canonical(),
            Typ::Int | Typ::Bool | Typ::Float | Typ::String | Typ::Void
        )
    };
    if entry != requested && !entry.ends_with(&format!(".{requested}")) {
        return false;
    }
    let Some((params, ret)) = module.decls.iter().find_map(|decl| match decl {
        Decl::Function {
            name, params, ret, ..
        } if name == entry => Some((params, ret)),
        _ => None,
    }) else {
        return false;
    };
    if !params.is_empty() || !scalar(ret) {
        return false;
    }
    let reachable = super::native::native_entry_module(module, entry);
    if !crate::typecheck::TypeChecker::new()
        .typed_proof_functions(&reachable.decls)
        .is_empty()
    {
        return false;
    }
    let mut names = std::collections::HashSet::new();
    for decl in &reachable.decls {
        let name = match decl {
            Decl::Struct { name, .. }
            | Decl::Class { name, .. }
            | Decl::Function { name, .. }
            | Decl::Global { name, .. } => name,
            _ => continue,
        };
        // Rust type and value namespaces can collide in the flat Core IR namespace.
        // Such modules cannot yet pass the verification required for execution.
        if !names.insert(name) {
            return false;
        }
    }
    let structs: std::collections::HashMap<&str, &[(String, Typ)]> = reachable
        .decls
        .iter()
        .filter_map(|decl| {
            if let Decl::Struct { name, fields, .. } = decl {
                Some((name.as_str(), fields.as_slice()))
            } else {
                None
            }
        })
        .collect();
    fn layout_words(
        typ: &Typ,
        structs: &std::collections::HashMap<&str, &[(String, Typ)]>,
        active: &mut std::collections::HashSet<String>,
        indirect: &mut std::collections::HashSet<String>,
    ) -> Option<usize> {
        if let Some(Typ::Named(referent)) = crate::core_ir::rust_references::aggregate_referent(typ)
        {
            if indirect.contains(&referent) {
                return Some(1);
            }
            if indirect.len() >= 40 {
                return None;
            }
            indirect.insert(referent.clone());
            // Validate the pointee, but start a new by-value layout path.
            // A Box can close a storage cycle; an inline field never can.
            layout_words(
                &Typ::Named(referent.clone()),
                structs,
                &mut std::collections::HashSet::new(),
                indirect,
            )?;
            indirect.remove(&referent);
            return Some(1);
        }
        match typ.canonical() {
            Typ::Int | Typ::Bool | Typ::Float | Typ::String => Some(1),
            Typ::Vector(item) => {
                layout_words(&item, structs, active, indirect)?;
                Some(3)
            }
            Typ::Named(name) => {
                let fields = structs.get(name.as_str())?;
                if active.len() >= 40 || !active.insert(name.clone()) {
                    return None;
                }
                let words = fields.iter().try_fold(0usize, |total, (_, field)| {
                    total.checked_add(layout_words(field, structs, active, indirect)?)
                });
                active.remove(&name);
                words
            }
            _ => None,
        }
    }
    let return_structs = structs
        .iter()
        .map(|(name, fields)| ((*name).to_string(), fields.to_vec()))
        .collect::<std::collections::HashMap<_, _>>();
    let internal_type = |typ: &Typ| {
        scalar(typ)
            || matches!(typ.canonical(), Typ::Array(item)
            if matches!(item.canonical(), Typ::Int | Typ::Bool | Typ::Float)
                || matches!(item.canonical(), Typ::Named(name)
                    if crate::native_emit::struct_layout::flat_record_fields(&return_structs, &name).is_ok()))
            || matches!(typ.canonical(), Typ::Vector(item)
            if matches!(item.canonical(), Typ::Int | Typ::Bool | Typ::Float | Typ::String)
                || (target == ExecutionAbiTarget::X86_64
                    && crate::core_ir::rust_arrays::record_slot(&item).is_some_and(|name|
                        crate::native_emit::struct_layout::vector_record_fields(&return_structs, name).is_ok())))
    };
    // Callers own a string or local tagged-record slice's storage for the duration
    // of the call. This doesn't establish that the backing storage survives a return.
    let internal_parameter = |typ: &Typ| {
        internal_type(typ)
            || matches!(typ.canonical(), Typ::Array(item)
                if item.canonical() == Typ::String
                    || matches!(item.canonical(), Typ::Named(name)
                        if crate::native_emit::struct_layout::local_record_array_fields(
                            &return_structs,
                            &name,
                        )
                        .is_ok()))
    };
    let parameter_words = |typ: &Typ| {
        // Only callers keep the borrowed slice alive. Do not extend this
        // parameter ABI to aggregate returns or x86 pointer staging.
        if target == ExecutionAbiTarget::Aarch64
            && let Typ::Named(name) = typ.canonical()
            && matches!(
                crate::core_ir::rust_options::payload(&name).map(|t| t.canonical()),
                Some(Typ::Array(_))
            )
        {
            return crate::native_emit::struct_layout::arm_fields(&return_structs, &name)
                .ok()
                .map(|fields| fields.len());
        }
        layout_words(
            typ,
            &structs,
            &mut std::collections::HashSet::new(),
            &mut std::collections::HashSet::new(),
        )
    };
    let supported_return = |ret: &Typ| {
        if internal_type(ret) {
            return true;
        }
        let Typ::Named(name) = ret.canonical() else {
            return false;
        };
        if layout_words(
            ret,
            &structs,
            &mut std::collections::HashSet::new(),
            &mut std::collections::HashSet::new(),
        )
        .is_none()
        {
            return false;
        }
        let layout = match target {
            ExecutionAbiTarget::X86_64 => {
                crate::native_emit::struct_layout::x86_fields(&return_structs, &name)
            }
            ExecutionAbiTarget::Aarch64 => {
                crate::native_emit::struct_layout::arm_fields(&return_structs, &name)
            }
            ExecutionAbiTarget::Unsupported => return false,
        };
        layout.is_ok_and(|fields| {
            // ARM returns words in x0..x7; x86 stages words in a u16-offset frame.
            let max_words = match target {
                ExecutionAbiTarget::X86_64 => usize::from(u16::MAX) / 8,
                ExecutionAbiTarget::Aarch64 => 8,
                ExecutionAbiTarget::Unsupported => return false,
            };
            fields.len() <= max_words
                && fields.iter().all(|(_, typ)| {
                    (scalar(typ) && typ.canonical() != Typ::Void)
                        || (target == ExecutionAbiTarget::X86_64
                            && matches!(typ.canonical(), Typ::Vector(_)))
                })
        })
    };
    reachable.decls.iter().all(|decl| match decl {
        Decl::Function { params, ret, .. } => {
            if !supported_return(ret) {
                return false;
            }
            // A legacy vector header alone does not prove a record payload layout.
            if params.iter().any(|(_, typ)| {
                !internal_parameter(typ)
                    && (!matches!(typ.canonical(), Typ::Named(_)) || parameter_words(typ).is_none())
            }) {
                return false;
            }
            match target {
                ExecutionAbiTarget::X86_64 => {
                    // Each argument occupies one x86_64 call slot (max 16);
                    // named arguments are staged through the scalar-field
                    // pointer ABI, including receivers; unsupported fields stay compile-only.
                    params.len() <= 16
                        && params.iter().all(|(_, typ)| {
                            if internal_parameter(typ) {
                                return true;
                            }
                            let Typ::Named(name) = typ.canonical() else {
                                return false;
                            };
                            crate::native_emit::struct_layout::x86_fields(&return_structs, &name)
                                .is_ok_and(|fields| {
                                    fields.len() <= usize::from(u16::MAX) / 8
                                        && fields.iter().all(|(_, field)| {
                                            (scalar(field) && field.canonical() != Typ::Void)
                                                || matches!(field.canonical(), Typ::Vector(_))
                                        })
                                })
                        })
                }
                ExecutionAbiTarget::Aarch64 => {
                    let words = params.iter().try_fold(0usize, |total, (name, typ)| {
                        if typ.canonical() == Typ::Void {
                            return Some(total);
                        }
                        // A validated array parameter is a pointer/length pair. It
                        // cannot straddle x7 and the stack. This says nothing about
                        // arrays stored inside an aggregate or returned by the callee.
                        if matches!(typ.canonical(), Typ::Array(_)) {
                            return (total != 7).then(|| total.checked_add(2)).flatten();
                        }
                        let layout = parameter_words(typ)?;
                        let words = if (name == "self" && matches!(typ.canonical(), Typ::Named(_)))
                            || crate::core_ir::rust_references::aggregate_referent(typ).is_some()
                        {
                            1
                        } else {
                            layout
                        };
                        total.checked_add(words)
                    });
                    words.is_some_and(|words| words <= 32)
                }
                ExecutionAbiTarget::Unsupported => false,
            }
        }
        _ => true,
    })
}

fn decode_jit_string(raw: i64) -> Option<String> {
    const MAX_BYTES: usize = 64 * 1024 * 1024;
    let ptr = raw as *const u8;
    // Runtime builtins use null for an empty result on invalid input ranges.
    if ptr.is_null() {
        return Some(String::new());
    }
    if !(ptr as usize).is_multiple_of(8) {
        return None;
    }
    let len = unsafe { *(ptr as *const u64) as usize };
    if len > MAX_BYTES {
        return None;
    }
    let data = unsafe { ptr.add(8) };
    let bytes = unsafe { std::slice::from_raw_parts(data, len) };
    Some(String::from_utf8_lossy(bytes).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_struct_arguments_and_receivers_use_the_supported_host_abi() {
        for source in [
            "struct Pair{x:i64,y:i64} fn take(prefix:i64,p:Pair)->i64{prefix+p.x+p.y} fn main()->i64{take(1,if true{Pair{x:20,y:21}}else{Pair{x:0,y:0}})}",
            "struct Reader{value:i64} impl Reader{fn take(&self,items:Vec<i64>)->i64{if items.capacity()>=10{self.value}else{0}}} fn main()->i64{let reader=Reader{value:42};reader.take(Vec::with_capacity(10))}",
        ] {
            let module = crate::compiler::rust_front::parse_rust_source(source).unwrap();
            assert_eq!(
                rust_entry_can_execute(&module, "main", "main"),
                cfg!(any(target_arch = "aarch64", target_arch = "x86_64")),
                "{source}"
            );
        }
    }

    #[test]
    fn aggregate_parameter_execution_requires_known_bounded_layouts() {
        use crate::core_ir::Typ;
        let source = "struct Bag { items: Vec<i64> } impl Bag { fn read(&self) -> i64 { return self.items[0]; } } fn main() -> i64 { let bag: Bag = Bag { items: vec![42] }; return Bag::read(&bag); }";
        let module = crate::compiler::rust_front::parse_rust_source(source).unwrap();
        assert_eq!(
            rust_entry_can_execute(&module, "main", "main"),
            cfg!(any(target_arch = "aarch64", target_arch = "x86_64"))
        );
        for field in [
            Typ::Array(Box::new(Typ::Int)),
            Typ::Named("Opaque".into()),
            Typ::Named("Bag".into()),
            Typ::Generic("T".into()),
            Typ::Vector(Box::new(Typ::Named("Opaque".into()))),
            Typ::Void,
        ] {
            let mut changed = module.clone();
            for decl in &mut changed.decls {
                if let Decl::Struct { name, fields, .. } = decl
                    && name == "Bag"
                {
                    fields[0].1 = field.clone();
                }
            }
            assert!(
                !rust_entry_can_execute(&changed, "main", "main"),
                "{field:?}"
            );
        }
        let mut entry = module.clone();
        for decl in &mut entry.decls {
            if let Decl::Function { name, params, .. } = decl
                && name == "main"
            {
                params.push(("argument".into(), Typ::Int));
            }
        }
        assert!(!rust_entry_can_execute(&entry, "main", "main"));
        let mut wide = module.clone();
        for decl in &mut wide.decls {
            if let Decl::Function { name, params, .. } = decl
                && name == "Bag::read"
            {
                params.extend((0..32).map(|i| (format!("arg{i}"), Typ::Int)));
            }
        }
        assert!(!rust_entry_can_execute(&wide, "main", "main"));
        for decl in &mut wide.decls {
            if let Decl::Function { name, params, .. } = decl
                && name == "Bag::read"
            {
                params.pop();
            }
        }
        assert_eq!(
            rust_entry_can_execute(&wide, "main", "main"),
            cfg!(target_arch = "aarch64")
        );
        for decl in &mut wide.decls {
            if let Decl::Function { name, params, .. } = decl
                && name == "Bag::read"
            {
                params.last_mut().unwrap().1 = Typ::Array(Box::new(Typ::String));
            }
        }
        assert!(!rust_entry_can_execute(&wide, "main", "main"));
    }

    #[test]
    fn rust_execution_keeps_entry_scalar_and_vector_elements_supported() {
        for (source, expected) in [
            (
                "fn work(items: Vec<i64>) -> i64 { items[0] = 20; return items[0]; } fn main() -> i64 { return work(vec![0]); }",
                true,
            ),
            (
                "fn work(mut items:[i64;2])->i64{items[0]=0;items[1]}fn main()->i64{work([20i64,22i64])}",
                true,
            ),
            ("fn main()->[i64;2]{[20i64,22i64]}", false),
            ("fn main() -> Vec<i64> { return vec![20]; }", false),
            (
                "struct Item { x: i64 } fn work(items: Vec<Item>) -> i64 { return 20; } fn main() -> i64 { return work(vec![Item { x: 20 }]); }",
                false,
            ),
        ] {
            let module = crate::compiler::rust_front::parse_rust_source(source).unwrap();
            assert_eq!(
                rust_entry_can_execute(&module, "main", "main"),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn helper_struct_returns_require_known_bounded_scalar_layouts() {
        use crate::core_ir::Typ;
        let source = "struct Entry{value:i64} fn make()->Entry{Entry{value:42}} fn main()->i64{make().value}";
        let parsed = crate::compiler::rust_front::parse_rust_source(source).unwrap();
        assert!(rust_entry_can_execute(&parsed, "main", "main"));
        let nested = crate::compiler::rust_front::parse_rust_source("struct Inner{value:i64} struct Entry{inner:Inner} fn make()->Entry{Entry{inner:Inner{value:42}}} fn main()->i64{make().inner.value}").unwrap();
        assert!(rust_entry_can_execute(&nested, "main", "main"));
        for unsupported in [
            Typ::Void,
            Typ::Array(Box::new(Typ::Int)),
            Typ::Named("Unknown".into()),
            Typ::Named("Entry".into()),
            Typ::Generic("T".into()),
        ] {
            let mut changed = parsed.clone();
            let Decl::Struct { fields, .. } = &mut changed.decls[0] else {
                unreachable!()
            };
            fields[0].1 = unsupported.clone();
            assert!(
                !rust_entry_can_execute(&changed, "main", "main"),
                "{unsupported:?}"
            );
        }
        for words in [8, 9] {
            let mut changed = parsed.clone();
            let Decl::Struct { fields, .. } = &mut changed.decls[0] else {
                unreachable!()
            };
            *fields = (0..words)
                .map(|index| (format!("field{index}"), Typ::Int))
                .collect();
            assert_eq!(
                rust_entry_can_execute(&changed, "main", "main"),
                words <= 8 || cfg!(target_arch = "x86_64"),
                "{words} scalar return words"
            );
        }
        let mut aggregate_entry = parsed.clone();
        let Decl::Function { ret, .. } = aggregate_entry
            .decls
            .iter_mut()
            .find(|decl| matches!(decl, Decl::Function { name, .. } if name == "main"))
            .unwrap()
        else {
            unreachable!()
        };
        *ret = Typ::Named("Entry".into());
        assert!(!rust_entry_can_execute(&aggregate_entry, "main", "main"));
    }

    #[test]
    fn scalar_and_slice_helpers_without_receivers_enforce_target_abi_boundaries() {
        let scalar_helper = |count: usize| {
            let params = (0..count)
                .map(|i| format!("a{i}:i64"))
                .collect::<Vec<_>>()
                .join(",");
            let args = (0..count)
                .map(|i| i.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let source = format!("fn take({params})->i64{{a0}} fn main()->i64{{take({args})}}");
            crate::compiler::rust_front::parse_rust_source(&source).unwrap()
        };
        for (count, aarch64, x86_64) in [
            (16, true, true),
            (17, true, false),
            (32, true, false),
            (33, false, false),
        ] {
            let module = scalar_helper(count);
            assert_eq!(
                rust_entry_can_execute_for_target(
                    &module,
                    "main",
                    "main",
                    ExecutionAbiTarget::Aarch64
                ),
                aarch64,
                "{count} scalar params on aarch64"
            );
            assert_eq!(
                rust_entry_can_execute_for_target(
                    &module,
                    "main",
                    "main",
                    ExecutionAbiTarget::X86_64
                ),
                x86_64,
                "{count} scalar params on x86_64"
            );
            assert!(!rust_entry_can_execute_for_target(
                &module,
                "main",
                "main",
                ExecutionAbiTarget::Unsupported
            ));
        }

        let slice_helper = |prefix: usize, slice_ty: &str, slice_arg: &str, body: &str| {
            let mut params: Vec<String> = (0..prefix).map(|i| format!("a{i}:i64")).collect();
            params.push(format!("items:{slice_ty}"));
            let mut args: Vec<String> = (0..prefix).map(|i| i.to_string()).collect();
            args.push(slice_arg.to_string());
            let source = format!(
                "fn take({})->i64{{{body}}} fn main()->i64{{take({})}}",
                params.join(","),
                args.join(",")
            );
            crate::compiler::rust_front::parse_rust_source(&source).unwrap()
        };
        for (prefix, aarch64, x86_64) in [
            (6, true, true),
            (7, false, true),
            (8, true, true),
            (15, true, true),
            (16, true, false),
            (30, true, false),
            (31, false, false),
        ] {
            let module = slice_helper(prefix, "&[i64]", "&[42]", "items[0]");
            assert_eq!(
                rust_entry_can_execute_for_target(
                    &module,
                    "main",
                    "main",
                    ExecutionAbiTarget::Aarch64
                ),
                aarch64,
                "{prefix} scalars + &[i64] on aarch64"
            );
            assert_eq!(
                rust_entry_can_execute_for_target(
                    &module,
                    "main",
                    "main",
                    ExecutionAbiTarget::X86_64
                ),
                x86_64,
                "{prefix} scalars + &[i64] on x86_64"
            );
        }
        for (slice_ty, slice_arg, body) in [
            ("&[&str]", "&[\"ok\"]", "a0"),
            ("[i64;2]", "[20i64,22i64]", "items[0]"),
        ] {
            let straddling = slice_helper(7, slice_ty, slice_arg, body);
            assert!(!rust_entry_can_execute_for_target(
                &straddling,
                "main",
                "main",
                ExecutionAbiTarget::Aarch64
            ));
            assert!(rust_entry_can_execute_for_target(
                &straddling,
                "main",
                "main",
                ExecutionAbiTarget::X86_64
            ));
            let stacked = slice_helper(8, slice_ty, slice_arg, body);
            assert!(rust_entry_can_execute_for_target(
                &stacked,
                "main",
                "main",
                ExecutionAbiTarget::Aarch64
            ));
        }

        let vector_helper = |vectors: usize, scalars: usize| {
            let mut params: Vec<String> = (0..vectors).map(|i| format!("v{i}:Vec<i64>")).collect();
            params.extend((0..scalars).map(|i| format!("s{i}:i64")));
            let mut args: Vec<String> = (0..vectors).map(|_| "vec![42]".to_string()).collect();
            args.extend((0..scalars).map(|i| i.to_string()));
            let source = format!(
                "fn take({})->i64{{v0[0]}} fn main()->i64{{take({})}}",
                params.join(","),
                args.join(",")
            );
            crate::compiler::rust_front::parse_rust_source(&source).unwrap()
        };
        for (vectors, scalars, aarch64, x86_64) in [
            (10, 2, true, true),
            (11, 0, false, true),
            (1, 15, true, true),
            (1, 16, true, false),
        ] {
            let module = vector_helper(vectors, scalars);
            assert_eq!(
                rust_entry_can_execute_for_target(
                    &module,
                    "main",
                    "main",
                    ExecutionAbiTarget::Aarch64
                ),
                aarch64,
                "{vectors} Vec<i64> + {scalars} i64 on aarch64"
            );
            assert_eq!(
                rust_entry_can_execute_for_target(
                    &module,
                    "main",
                    "main",
                    ExecutionAbiTarget::X86_64
                ),
                x86_64,
                "{vectors} Vec<i64> + {scalars} i64 on x86_64"
            );
        }

        // Unit parameters take 0 ABI words on AArch64 and 1 argument slot on x86_64.
        let unit_before_slice = crate::compiler::rust_front::parse_rust_source(
            "fn take(u:(),a0:i64,a1:i64,a2:i64,a3:i64,a4:i64,a5:i64,items:&[i64])->i64{items[0]} fn main()->i64{take((),0,1,2,3,4,5,&[42])}",
        )
        .unwrap();
        assert!(rust_entry_can_execute_for_target(
            &unit_before_slice,
            "main",
            "main",
            ExecutionAbiTarget::Aarch64
        ));
        assert!(rust_entry_can_execute_for_target(
            &unit_before_slice,
            "main",
            "main",
            ExecutionAbiTarget::X86_64
        ));

        for (scalars, x86_64) in [(15usize, true), (16usize, false)] {
            let mut params = vec!["u:()".to_string()];
            params.extend((0..scalars).map(|i| format!("a{i}:i64")));
            let mut args = vec!["()".to_string()];
            args.extend((0..scalars).map(|i| i.to_string()));
            let source = format!(
                "fn take({})->i64{{a0}} fn main()->i64{{take({})}}",
                params.join(","),
                args.join(",")
            );
            let module = crate::compiler::rust_front::parse_rust_source(&source).unwrap();
            assert!(
                rust_entry_can_execute_for_target(
                    &module,
                    "main",
                    "main",
                    ExecutionAbiTarget::Aarch64
                ),
                "unit + {scalars} scalars on aarch64"
            );
            assert_eq!(
                rust_entry_can_execute_for_target(
                    &module,
                    "main",
                    "main",
                    ExecutionAbiTarget::X86_64
                ),
                x86_64,
                "unit + {scalars} scalars on x86_64"
            );
        }
    }

    #[test]
    fn execution_abi_target_honors_selected_executable_target() {
        assert_eq!(
            ExecutionAbiTarget::for_triple(None),
            ExecutionAbiTarget::host()
        );
        for triple in [
            "aarch64-apple-darwin",
            "aarch64-unknown-linux-gnu",
            "arm64e-apple-darwin",
        ] {
            assert_eq!(
                ExecutionAbiTarget::for_triple(Some(triple)),
                ExecutionAbiTarget::Aarch64,
                "{triple}"
            );
        }
        for triple in [
            "x86_64-unknown-linux-gnu",
            "x86_64-pc-windows-msvc",
            "x86_64-unknown-none",
            "x86_64h-apple-darwin",
        ] {
            assert_eq!(
                ExecutionAbiTarget::for_triple(Some(triple)),
                ExecutionAbiTarget::X86_64,
                "{triple}"
            );
        }
        for triple in [
            "armv7-unknown-linux-gnueabihf",
            "wasm32-unknown-unknown",
            "i386-unknown-none",
            "thumbv8m.main-none-eabi",
            "riscv64gc-unknown-none-elf",
            "aarch64-unknown-linux-gnu_ilp32",
            "x86_64-unknown-linux-gnux32",
        ] {
            assert_eq!(
                ExecutionAbiTarget::for_triple(Some(triple)),
                ExecutionAbiTarget::Unsupported,
                "{triple}"
            );
        }

        let request = |target: CompileTarget,
                       target_triple: Option<&str>,
                       emit: Option<OwnedEmit>| OwnedCompileRequest {
            path: std::path::PathBuf::from("test.rs"),
            module_id: "test".into(),
            parser: crate::parser_registry::ParserCli::Auto,
            target,
            entry: Some("main".into()),
            out: None,
            linkage: NativeLinkage::Executable,
            target_triple: target_triple.map(str::to_owned),
            jobs: 1,
            debug: false,
            profile: crate::emit_profile::EmitProfile::Default,
            emit,
            base: None,
        };
        assert_eq!(
            ExecutionAbiTarget::for_request(&request(
                CompileTarget::Jit,
                Some("x86_64-unknown-linux-gnu"),
                None,
            )),
            ExecutionAbiTarget::host()
        );
        assert_eq!(
            ExecutionAbiTarget::for_request(&request(
                CompileTarget::Jit,
                Some("armv7-unknown-linux-gnueabihf"),
                None,
            )),
            ExecutionAbiTarget::host()
        );
        assert_eq!(
            ExecutionAbiTarget::for_request(&request(CompileTarget::Native, None, None)),
            ExecutionAbiTarget::host()
        );
        assert_eq!(
            ExecutionAbiTarget::for_request(&request(
                CompileTarget::Native,
                Some("x86_64-unknown-linux-gnu"),
                None,
            )),
            ExecutionAbiTarget::X86_64
        );
        assert_eq!(
            ExecutionAbiTarget::for_request(&request(
                CompileTarget::Native,
                Some("aarch64-apple-darwin"),
                None,
            )),
            ExecutionAbiTarget::Aarch64
        );
        assert_eq!(
            ExecutionAbiTarget::for_request(&request(
                CompileTarget::Native,
                Some("armv7-unknown-linux-gnueabihf"),
                None,
            )),
            ExecutionAbiTarget::Unsupported
        );
        assert_eq!(
            ExecutionAbiTarget::for_request(&request(
                CompileTarget::Native,
                None,
                Some(OwnedEmit::Sci { base: 0x1000 }),
            )),
            ExecutionAbiTarget::X86_64
        );
        assert_eq!(
            ExecutionAbiTarget::for_request(&request(
                CompileTarget::Native,
                Some("aarch64-apple-darwin"),
                Some(OwnedEmit::Sci { base: 0x1000 }),
            )),
            ExecutionAbiTarget::Unsupported
        );

        let parsed = crate::compiler::rust_front::parse_rust_source(
            "struct Entry{value:i64} fn make()->Entry{Entry{value:42}} fn main()->i64{make().value}",
        )
        .unwrap();
        for (words, aarch64, x86_64) in [(8, true, true), (9, false, true)] {
            let mut changed = parsed.clone();
            let Decl::Struct { fields, .. } = &mut changed.decls[0] else {
                unreachable!()
            };
            *fields = (0..words)
                .map(|index| (format!("field{index}"), crate::core_ir::Typ::Int))
                .collect();
            assert_eq!(
                rust_entry_can_execute_for_target(
                    &changed,
                    "main",
                    "main",
                    ExecutionAbiTarget::Aarch64
                ),
                aarch64,
                "{words} return words on aarch64"
            );
            assert_eq!(
                rust_entry_can_execute_for_target(
                    &changed,
                    "main",
                    "main",
                    ExecutionAbiTarget::X86_64
                ),
                x86_64,
                "{words} return words on x86_64"
            );
        }
    }

    #[test]
    fn jit_string_decode_rejects_invalid_references() {
        assert_eq!(decode_jit_string(0), Some(String::new()));
        assert_eq!(decode_jit_string(1), None);
        let oversized = u64::MAX;
        assert_eq!(decode_jit_string((&oversized as *const u64) as i64), None);
    }
}

#[cfg(test)]
mod imported_rust_validation_tests {
    use super::*;

    #[test]
    fn dependency_resolution_without_imports_preserves_caller_validation_policy() {
        let module = crate::compiler::rust_front::parse_rust_source(
            "#[cfg(feature=\"one\")] const VALUE:i64=1; #[cfg(not(feature=\"one\"))] const VALUE:i64=2; fn main()->i64{42}"
        ).unwrap();
        assert_eq!(
            module
                .decls
                .iter()
                .filter(|decl| matches!(decl, Decl::Global {name, ..} if name == "VALUE"))
                .count(),
            2
        );
        assert_eq!(
            resolve_module_dependencies(&module, Some("main"), super::super::CompileTarget::Jit)
                .unwrap(),
            module
        );
    }

    use crate::owned_compile::{CompileTarget, EvalValue, compile_owned};
    use crate::parser_registry::ParserCli;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Fixture {
        vendor: std::path::PathBuf,
        caller: std::path::PathBuf,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.vendor);
            let _ = fs::remove_dir_all(&self.caller);
        }
    }

    #[test]
    #[cfg(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64")
    ))]
    fn cpp_callers_cannot_reinterpret_invalid_rust_dependency_values() {
        let id = format!(
            "codex_cross_front_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let vendor_parent = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("vendor");
        fs::create_dir_all(&vendor_parent).unwrap();
        let vendor = vendor_parent.join(&id);
        let caller = std::env::temp_dir().join(&id);
        fs::create_dir(&vendor).unwrap();
        if let Err(error) = fs::create_dir(&caller) {
            fs::remove_dir_all(&vendor).unwrap();
            panic!("create caller fixture: {error}");
        }
        let fixture = Fixture { vendor, caller };
        fs::create_dir(fixture.vendor.join("src")).unwrap();
        fs::write(fixture.vendor.join("src/lib.rs"), "").unwrap();
        for (case, source, valid, promote_caller) in [
            (
                "bad_local",
                "pub fn answer()->i64{let bad:i64=false;bad+42}",
                false,
                false,
            ),
            (
                "bad_condition",
                "pub fn answer()->i64{if 1{42}else{0}}",
                false,
                false,
            ),
            (
                "complement",
                "pub fn answer()->i64{let value:i64=1;!value+44}",
                true,
                false,
            ),
            (
                "bool_not",
                "pub fn answer()->i64{let flag:bool=false;if !flag{42}else{0}}",
                true,
                false,
            ),
            ("caller_promotion", "pub fn answer()->i64{42}", true, true),
        ] {
            let source =
                format!("{source} pub fn unsupported_unused()->usize{{format!(\"unused\").len()}}");
            fs::write(fixture.vendor.join(format!("src/{case}.rs")), source).unwrap();
            let path = fixture.caller.join(format!("{case}.cpp"));
            let body = if promote_caller {
                format!("bool flag=false; long bias=flag; return {id}::{case}::answer()+bias;")
            } else {
                format!("return {id}::{case}::answer();")
            };
            fs::write(&path, format!("namespace {id} {{ namespace {case} {{ long answer(); }} }} int main() {{{body}}}")).unwrap();
            let report = compile_owned(&OwnedCompileRequest {
                path,
                module_id: "cross_front".into(),
                parser: ParserCli::Auto,
                target: CompileTarget::Jit,
                entry: Some("main".into()),
                out: None,
                linkage: NativeLinkage::Executable,
                target_triple: None,
                jobs: 1,
                debug: false,
                profile: crate::emit_profile::EmitProfile::Default,
                emit: None,
                base: None,
            });
            assert_eq!(report.success, valid, "{case}: {report:?}");
            if valid {
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(42)),
                    "{case}: {report:?}"
                );
            } else {
                assert_eq!(
                    report.reason_code.as_deref(),
                    Some("dependency-resolution-failed"),
                    "{case}: {report:?}"
                );
            }
        }
        let library = crate::compiler::rust_front::parse_rust_source(&format!(
            "pub fn exported()->i64{{{id}::bad_local::answer()}}"
        ))
        .unwrap();
        let constants = crate::compiler::rust_front::parse_rust_source(&format!(
            "const A:i64=1;const B:i64=2;const C:i64=3;fn main()->i64{{{id}::complement::answer()}}"
        ))
        .unwrap();
        let resolved =
            resolve_module_dependencies(&constants, Some("main"), CompileTarget::Jit).unwrap();
        assert_eq!(
            &resolved.decls[..constants.decls.len()],
            constants.decls.as_slice()
        );
        assert!(resolved.decls.iter().any(|decl| matches!(decl,
            Decl::Function { name, .. } if name == &format!("{id}::complement::answer"))));
        assert!(
            resolve_module_dependencies(&library, None, super::super::CompileTarget::Jit)
                .err()
                .unwrap()
                .contains("Rust dependency validation failed")
        );
        for (name, requested) in [("namespace.entry", "entry"), ("fallback", "missing")] {
            let mut selected = library.clone();
            let Decl::Function { name: actual, .. } = &mut selected.decls[0] else {
                unreachable!()
            };
            *actual = name.into();
            assert!(
                resolve_module_dependencies(
                    &selected,
                    Some(requested),
                    super::super::CompileTarget::Jit
                )
                .err()
                .unwrap()
                .contains("Rust dependency validation failed"),
                "{name}"
            );
            // Native explicit missing entries must not acquire JIT's first-function fallback.
            assert!(
                resolve_module_dependencies(
                    &selected,
                    Some(requested),
                    super::super::CompileTarget::Native
                )
                .is_ok(),
                "{name}"
            );
        }
    }

    #[test]
    fn nested_tagged_record_slices_are_jit_parameters_but_not_returns() {
        use crate::core_ir::{Expr, Stmt, Typ};

        let e2 = Decl::Struct {
            name: "E2".into(),
            fields: vec![
                ("__discriminant".into(), Typ::Int),
                ("V_0".into(), Typ::String),
            ],
            type_params: vec![],
        };
        let e = Decl::Struct {
            name: "E".into(),
            fields: vec![
                ("__discriminant".into(), Typ::Int),
                ("U_0".into(), Typ::String),
                ("F_0".into(), Typ::Named("E2".into())),
            ],
            type_params: vec![],
        };
        let slice_e = Typ::Array(Box::new(Typ::Named("E".into())));
        let param_module = UnifiedModule::new(vec![
            e2.clone(),
            e.clone(),
            Decl::Function {
                name: "project".into(),
                params: vec![("item".into(), slice_e.clone())],
                ret: Typ::Int,
                body: vec![Stmt::Return(Some(Expr::IntLit(42)))],
                type_params: vec![],
            },
            Decl::Function {
                name: "main".into(),
                params: vec![],
                ret: Typ::Int,
                body: vec![Stmt::Return(Some(Expr::Call {
                    callee: Box::new(Expr::Ident("project".into())),
                    args: vec![Expr::ArrayLit(vec![])],
                }))],
                type_params: vec![],
            },
        ]);
        assert!(rust_entry_can_execute(&param_module, "main", "main"));

        let return_module = UnifiedModule::new(vec![
            e2,
            e,
            Decl::Function {
                name: "make".into(),
                params: vec![],
                ret: slice_e,
                body: vec![Stmt::Return(Some(Expr::ArrayLit(vec![])))],
                type_params: vec![],
            },
            Decl::Function {
                name: "main".into(),
                params: vec![],
                ret: Typ::Int,
                body: vec![
                    Stmt::Expr(Expr::Call {
                        callee: Box::new(Expr::Ident("make".into())),
                        args: vec![],
                    }),
                    Stmt::Return(Some(Expr::IntLit(42))),
                ],
                type_params: vec![],
            },
        ]);
        assert!(!rust_entry_can_execute(&return_module, "main", "main"));

        let plain_nested = UnifiedModule::new(vec![
            Decl::Struct {
                name: "Inner".into(),
                fields: vec![("x".into(), Typ::Int)],
                type_params: vec![],
            },
            Decl::Struct {
                name: "Outer".into(),
                fields: vec![("inner".into(), Typ::Named("Inner".into()))],
                type_params: vec![],
            },
            Decl::Function {
                name: "take".into(),
                params: vec![(
                    "item".into(),
                    Typ::Array(Box::new(Typ::Named("Outer".into()))),
                )],
                ret: Typ::Int,
                body: vec![Stmt::Return(Some(Expr::IntLit(0)))],
                type_params: vec![],
            },
            Decl::Function {
                name: "main".into(),
                params: vec![],
                ret: Typ::Int,
                body: vec![Stmt::Return(Some(Expr::Call {
                    callee: Box::new(Expr::Ident("take".into())),
                    args: vec![Expr::ArrayLit(vec![])],
                }))],
                type_params: vec![],
            },
        ]);
        assert!(!rust_entry_can_execute(&plain_nested, "main", "main"));

        let recursive = UnifiedModule::new(vec![
            Decl::Struct {
                name: "Rec".into(),
                fields: vec![
                    ("__discriminant".into(), Typ::Int),
                    ("Next_0".into(), Typ::Named("Rec".into())),
                ],
                type_params: vec![],
            },
            Decl::Function {
                name: "take".into(),
                params: vec![(
                    "item".into(),
                    Typ::Array(Box::new(Typ::Named("Rec".into()))),
                )],
                ret: Typ::Int,
                body: vec![Stmt::Return(Some(Expr::IntLit(0)))],
                type_params: vec![],
            },
            Decl::Function {
                name: "main".into(),
                params: vec![],
                ret: Typ::Int,
                body: vec![Stmt::Return(Some(Expr::Call {
                    callee: Box::new(Expr::Ident("take".into())),
                    args: vec![Expr::ArrayLit(vec![])],
                }))],
                type_params: vec![],
            },
        ]);
        assert!(!rust_entry_can_execute(&recursive, "main", "main"));
    }
}
