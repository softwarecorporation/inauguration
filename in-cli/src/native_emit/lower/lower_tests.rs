#![allow(unknown_lints, clippy::chunks_exact_to_as_chunks)]
use super::*;
use crate::boundary_emit;
use crate::core_ir::{
    CatchArm, CoreModuleIdentity, Decl, Expr, FloatVal, LoopKind, Stmt, Typ, UnifiedModule,
};
use crate::inrt;
use crate::inrt::INRT_BUILTINS;
use crate::native_emit::aarch64::{self, CodeEmitter};
use crate::native_emit::macho::ExportSymbol;
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_executable(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "inauguration-native-emit-{}-{}-{name}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn answer_module() -> UnifiedModule {
    UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![Decl::Function {
            name: "answer".into(),
            params: vec![],
            ret: Typ::Int,
            body: vec![Stmt::Return(Some(Expr::IntLit(42)))],
            type_params: vec![],
        }],
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn native_executables_are_ready_while_other_threads_fork() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;
    use std::process::Command;
    use std::sync::{Arc, Barrier};

    let mut module = answer_module();
    // Keep the writer open long enough to overlap forks on both fast CI hosts
    // and emulators, without adding a scheduling hook to the compiler.
    module.decls.push(Decl::Global {
        name: "payload".into(),
        typ: Typ::String,
        init: Some(Box::new(Expr::StringLit("x".repeat(4 * 1024 * 1024)))),
        mutable: true,
        constant_value: false,
    });
    let start = Arc::new(Barrier::new(3));
    std::thread::scope(|scope| {
        for _ in 0..2 {
            let start = start.clone();
            scope.spawn(move || {
                start.wait();
                for _ in 0..128 {
                    let mut command = Command::new("/bin/true");
                    // SAFETY: nanosleep is async-signal-safe. Delay only the
                    // unrelated child before exec closes inherited descriptors.
                    unsafe {
                        command.pre_exec(|| {
                            libc::nanosleep(
                                &libc::timespec {
                                    tv_sec: 0,
                                    tv_nsec: 10_000_000,
                                },
                                std::ptr::null_mut(),
                            );
                            Ok(())
                        });
                    }
                    assert!(command.status().unwrap().success());
                }
            });
        }
        start.wait();
        for _ in 0..32 {
            let path = temp_executable("fork-race");
            compile_native_executable_for_host(&module, "answer", &path).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            let status = Command::new(&path).status();
            std::fs::remove_file(path).unwrap();
            assert_eq!(status.unwrap().code(), Some(42));
        }
    });
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn linux_native_string_concat_preserves_bytes_effects_and_catches() {
    for (source, expected) in [
        (
            include_str!("../../../../conformance/errors/string-catch.in"),
            2,
        ),
        (
            "var trace:Int=0;fn left()->String{trace=trace*10+1;return \"λ\0\";}fn right()->String{trace=trace*10+2;return \"雪\";}fn main()->Int{let value=__inrt_str_concat(__inrt_str_concat(left(),right()),\"!\");if value==\"λ\0雪!\" && trace==12{return 42;}return 7;}",
            42,
        ),
        (
            "fn main()->Int{let a=__inrt_str_concat(\"\",\"abc\");let b=__inrt_str_concat(\"abc\",\"\");let c=__inrt_str_concat(\"\",\"\");if a==\"abc\" && b==\"abc\" && c==\"\"{return 42;}return 7;}",
            42,
        ),
    ] {
        let module = crate::in_lang_parse::parse_in_source(source).unwrap();
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let _profile = crate::native_emit::antidecomp::ProfileGuard::new(profile);
            let path = temp_executable("string-concat");
            compile_native_executable_for_host(&module, "main", &path).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            let status = std::process::Command::new(&path).status();
            std::fs::remove_file(path).unwrap();
            assert_eq!(
                status.unwrap().code(),
                Some(expected),
                "{profile:?}: {source}"
            );
        }
    }
    for source in [
        "fn main()->Int{let value=__inrt_str_concat(\"a\");return 42;}",
        "fn main()->Int{let value=__inrt_str_concat(\"a\",7);return 42;}",
    ] {
        let module = crate::in_lang_parse::parse_in_source(source).unwrap();
        let path = temp_executable("bad-string-concat");
        let error = compile_native_executable_for_host(&module, "main", &path).unwrap_err();
        assert!(!path.exists());
        assert!(
            error.contains("incompatible string concat arguments"),
            "{error}"
        );
    }
}

/// Run a native executable on macOS AArch64: ad-hoc codesign, direct exec (no shell).
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn run_native_exe(path: &std::path::Path) -> std::process::Output {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let sign = std::process::Command::new("codesign")
        .arg("-s")
        .arg("-")
        .arg("-f")
        .arg(path)
        .status()
        .expect("codesign spawn");
    assert!(sign.success(), "codesign failed for native executable");
    std::process::Command::new(path)
        .output()
        .expect("run executable")
}

/// Assert exit code matches, with fallback to otool disassembly check on signal 9.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn assert_exit_or_disasm(
    output: &std::process::Output,
    expected: i32,
    path: &std::path::Path,
    insns: &[&str],
) {
    use std::os::unix::process::ExitStatusExt;
    match output.status.code() {
        Some(code) => assert_eq!(code, expected, "exit {code} != expected {expected}"),
        None if output.status.signal() == Some(9) => {
            let dump = std::process::Command::new("otool")
                .arg("-tV")
                .arg(path)
                .output()
                .expect("otool");
            let text = String::from_utf8_lossy(&dump.stdout);
            for insn in insns {
                assert!(
                    text.contains(insn),
                    "expected '{insn}' in __text; otool:\n{text}"
                );
            }
        }
        other => panic!(
            "unexpected native exit {:?}; stdout={:?} stderr={:?}",
            other, output.stdout, output.stderr
        ),
    }
}

fn return_binary_module(op: &str, lhs: i64, rhs: i64) -> UnifiedModule {
    UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![Decl::Function {
            name: "main".into(),
            params: vec![],
            ret: Typ::Int,
            body: vec![Stmt::Return(Some(Expr::Binary {
                op: op.into(),
                lhs: Box::new(Expr::IntLit(lhs)),
                rhs: Box::new(Expr::IntLit(rhs)),
            }))],
            type_params: vec![],
        }],
    }
}

fn code_contains_insn(code: &[u8], insn: u32) -> bool {
    code.windows(4)
        .step_by(4)
        .any(|bytes| bytes == insn.to_le_bytes())
}

fn assert_contains_divide_failure_path(code: &[u8], branch_distance: i32) {
    assert!(code_contains_insn(
        code,
        aarch64::cmp_reg64(1, aarch64::REG_XZR)
    ));
    assert!(code_contains_insn(
        code,
        aarch64::b_cond(0, branch_distance)
    ));
    assert!(code_contains_insn(code, aarch64::movz64(0, 1, 0)));
}

#[test]
#[cfg(target_arch = "aarch64")]
fn raw_native_lowering_refuses_unknown_field_write() {
    let module = crate::compiler::rust_front::parse_rust_source("struct Point { x: i64 } fn main() -> i64 { let mut point: Point = Point { x: 0 }; point.missing = 42; return 42; }").unwrap();
    let error = lower_module(&module, "main", NativeLinkage::Executable)
        .expect_err("unknown field must fail lowering");
    assert!(error.contains("field `missing` not found"), "{error}");
}

#[test]
fn raw_native_lowering_refuses_unknown_struct_field_read() {
    for source in [
        "struct Point { x: i64 } fn main() -> i64 { let point: Point = Point { x: 42 }; return point.missing; }",
        "struct Inner { value: i64 } struct Outer { inner: Inner } fn main() -> i64 { let outer: Outer = Outer { inner: Inner { value: 42 } }; return outer.inner.missing; }",
    ] {
        let module = crate::compiler::rust_front::parse_rust_source(source).unwrap();
        for result in [
            lower_module(&module, "main", NativeLinkage::Executable).map(|_| ()),
            crate::native_emit::x86_64_lower::lower_module(&module, "main").map(|_| ()),
        ] {
            let error = result.expect_err("unknown field must fail lowering");
            assert!(error.contains("missing"), "{error}");
        }
    }
}

#[test]
fn raw_native_lowering_checks_nested_struct_field_layout() {
    let module = crate::compiler::rust_front::parse_rust_source("struct Inner { first: i64, answer: i64 } struct Outer { inner: Inner } fn main() -> i64 { let outer: Outer = Outer { inner: Inner { first: 7, answer: 42 } }; return outer.inner.answer; }").unwrap();
    lower_module(&module, "main", NativeLinkage::Executable).expect("AArch64 nested read");
    crate::native_emit::x86_64_lower::lower_module(&module, "main").expect("x86 nested read");
}

#[test]
fn lowers_answer_literal_module_to_bytes() {
    let module = answer_module();
    let lowered = lower_module(&module, "answer", NativeLinkage::Executable).expect("lower");
    assert!(lowered.code.len() > ENTRY_STUB_SIZE as usize);
    assert_eq!(&lowered.code[0..4], &inrt::build_entry_stub(32)[0..4]);
}

#[test]
fn lowers_borrowed_path_parameter() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![Decl::Function {
            name: "main".into(),
            params: vec![("path".into(), Typ::Named("Path".into()))],
            ret: Typ::Int,
            body: vec![Stmt::Return(Some(Expr::IntLit(0)))],
            type_params: vec![],
        }],
    };
    lower_module(&module, "main", NativeLinkage::Executable).expect("lower borrowed Path");
}

#[test]
fn compile_native_host_gate() {
    let module = answer_module();
    let path = temp_executable("gate");
    let result = compile_native_executable_for_host(&module, "answer", &path);
    if host_supports_native_subset() {
        result.expect("compile on host");
        assert!(path.exists());
        let _ = std::fs::remove_file(path);
    } else {
        assert_eq!(result.unwrap_err(), "native-host-unsupported");
    }
}

#[test]
fn dylib_lowering_tracks_export_symbols() {
    let module = answer_module();
    let lowered = lower_module(&module, "answer", NativeLinkage::Dylib).expect("lower");
    assert_eq!(lowered.entry_offset, None);
    assert_eq!(lowered.exports.len(), 1);
    assert_eq!(lowered.exports[0].name, "answer");
    assert_eq!(lowered.exports[0].offset, 32);
}

#[test]
fn a_library_fails_on_a_contract_its_entry_cannot_reach() {
    // Every function of a library can be called from outside, so a contract
    // in any of them fails its lowering. An executable keeps the rule of the
    // entry and reports such a contract without failing.
    let mut module = answer_module();
    module.decls.push(crate::core_ir::Decl::Function {
        name: "exported".into(),
        params: vec![],
        ret: crate::core_ir::Typ::Void,
        type_params: vec![],
        body: vec![crate::core_ir::Stmt::Expr(crate::core_ir::Expr::Ident(
            crate::core_ir::type_proofs::ResolutionFailure::Unsupported("exported contract".into())
                .symbol(),
        ))],
    });
    crate::core_ir_verifier::check_entry_contracts(&module, "answer")
        .expect("the entry of an executable reaches no contract");
    for linkage in [NativeLinkage::Dylib, NativeLinkage::StaticLib] {
        let error = lower_module(&module, "answer", linkage).unwrap_err();
        assert!(
            error.contains("unresolved contract in `exported`: exported contract"),
            "{error}"
        );
    }
}

#[test]
fn dylib_compile_emits_abi_json() {
    let mut module = answer_module();
    module.identity = CoreModuleIdentity {
        package: Some("sample.pkg".to_string()),
        module: Some("sample.pkg.native".to_string()),
    };
    let path = temp_executable("dylib");
    let dylib_path = path.with_extension("dylib");
    let result = compile_native_artifact_for_host(
        &module,
        "App",
        "answer",
        NativeLinkage::Dylib,
        &dylib_path,
    );
    if host_supports_native_subset() {
        let abi_path = result.expect("compile dylib on host");
        let abi_path = abi_path.expect("abi path");
        assert!(dylib_path.exists());
        assert!(abi_path.exists());
        let manifest = std::fs::read_to_string(&abi_path).expect("read abi");
        assert!(manifest.contains("\"answer\""));
        assert!(manifest.contains("\"layout_hash\""));
        let parsed: serde_json::Value = serde_json::from_str(&manifest).expect("json");
        assert_eq!(parsed["package"], "sample.pkg");
        assert_eq!(parsed["module"], "sample.pkg.native");
        let _ = std::fs::remove_file(dylib_path);
        let _ = std::fs::remove_file(abi_path);
    } else {
        assert_eq!(result.unwrap_err(), "native-host-unsupported");
    }
}

#[test]
fn native_abi_manifest_carries_module_identity() {
    let mut module = answer_module();
    module.identity = CoreModuleIdentity {
        package: Some("sample.pkg".to_string()),
        module: Some("sample.pkg.native".to_string()),
    };
    let exports = vec![ExportSymbol {
        name: "answer".to_string(),
        offset: 0,
    }];
    let boundary = boundary_from_module(&module, "App", &exports);
    let manifest = boundary_emit::emit_abi_manifest_with_package(
        &boundary,
        module.identity.package.as_deref(),
    );
    let parsed: serde_json::Value = serde_json::from_str(&manifest).expect("json");

    assert_eq!(parsed["package"], "sample.pkg");
    assert_eq!(parsed["module"], "sample.pkg.native");
}

#[test]
fn lowers_expression_statement_for_side_effects() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![
            Decl::Function {
                name: "side".into(),
                params: vec![("value".into(), Typ::Int)],
                ret: Typ::Int,
                body: vec![Stmt::Return(Some(Expr::Ident("value".into())))],
                type_params: vec![],
            },
            Decl::Function {
                name: "main".into(),
                params: vec![],
                ret: Typ::Int,
                body: vec![
                    Stmt::Expr(Expr::Call {
                        callee: Box::new(Expr::Ident("side".into())),
                        args: vec![Expr::IntLit(1)],
                    }),
                    Stmt::Return(Some(Expr::IntLit(2))),
                ],
                type_params: vec![],
            },
        ],
    };

    lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
fn lowers_integer_division_to_aarch64_sdiv() {
    let module = return_binary_module("/", 18, 3);
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");

    assert!(code_contains_insn(&lowered.code, 0x9AC1_0C00));
}

#[test]
fn lowers_integer_modulo_to_aarch64_sdiv_msub() {
    let module = return_binary_module("%", 20, 6);
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");

    assert!(code_contains_insn(&lowered.code, 0x9AC1_0C02));
    assert!(code_contains_insn(&lowered.code, 0x9B01_8040));
}

#[test]
fn lowers_integer_division_by_zero_to_failure_return() {
    let module = return_binary_module("/", 18, 0);
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");

    assert_contains_divide_failure_path(&lowered.code, 12);
}

#[test]
fn lowers_integer_modulo_by_zero_to_failure_return() {
    let module = return_binary_module("%", 18, 0);
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");

    assert_contains_divide_failure_path(&lowered.code, 16);
}

#[test]
fn lowers_string_len_to_aarch64_ldr_offset_8() {
    let mut emitter = CodeEmitter::new();
    let structs = HashMap::new();
    let strings = HashMap::new();
    let mut pending_inrt_calls = Vec::new();
    let mut pending_strings = Vec::new();
    let globals = HashMap::new();
    let global_types = HashMap::new();
    let mut ctx = LowerCtx::new(
        &[],
        &structs,
        &strings,
        &globals,
        &global_types,
        &mut pending_inrt_calls,
        &mut pending_strings,
        "test",
    )
    .unwrap();
    let functions = HashMap::new();
    let mut pending_calls = Vec::new();
    let result = lower_stdlib::lower_stdlib_call(
        &mut emitter,
        &mut ctx,
        "String::len",
        &[Expr::IntLit(0)],
        0,
        &functions,
        &mut pending_calls,
        "test",
    );
    assert!(result.unwrap());
    assert!(code_contains_insn(&emitter.bytes, aarch64::ldr64(0, 0, 8)));
}

#[test]
fn lowers_string_contains_to_native_wrapper_call() {
    let mut emitter = CodeEmitter::new();
    let structs = HashMap::new();
    let strings = HashMap::from([(String::new(), 0)]);
    let mut pending_inrt_calls = Vec::new();
    let mut pending_strings = Vec::new();
    let globals = HashMap::new();
    let global_types = HashMap::new();
    let mut ctx = LowerCtx::new(
        &[],
        &structs,
        &strings,
        &globals,
        &global_types,
        &mut pending_inrt_calls,
        &mut pending_strings,
        "test",
    )
    .unwrap();
    let functions = HashMap::new();
    let mut pending_calls = Vec::new();
    let invalid = lower_stdlib::lower_stdlib_call(
        &mut emitter,
        &mut ctx,
        "String::contains",
        &[Expr::IntLit(0), Expr::IntLit(0)],
        0,
        &functions,
        &mut pending_calls,
        "test",
    )
    .unwrap_err();
    assert!(
        invalid.contains("incompatible stdlib arguments"),
        "{invalid}"
    );
    assert_eq!(emitter.len(), 0);
    let result = lower_stdlib::lower_stdlib_call(
        &mut emitter,
        &mut ctx,
        "String::contains",
        &[
            Expr::StringLit(String::new()),
            Expr::StringLit(String::new()),
        ],
        0,
        &functions,
        &mut pending_calls,
        "test",
    );
    assert!(result.unwrap());
    let words: Vec<u32> = emitter
        .bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_le_bytes(*b))
        .collect();
    let has_bl_or_blr = words
        .iter()
        .any(|w| (*w >> 26) == 0b100101 || (*w == 0xD63F_01E0u32 | (15 << 5)));
    assert!(has_bl_or_blr, "expected a call to the native wrapper");
}

#[test]
fn lowers_bool_literals_as_scalar_values() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![Decl::Function {
            name: "main".into(),
            params: vec![],
            ret: Typ::Int,
            body: vec![Stmt::Return(Some(Expr::BoolLit(true)))],
            type_params: vec![],
        }],
    };

    lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
fn lowers_unary_scalar_expressions() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![
            Decl::Function {
                name: "neg".into(),
                params: vec![],
                ret: Typ::Int,
                body: vec![Stmt::Return(Some(Expr::Unary {
                    op: "-".into(),
                    expr: Box::new(Expr::IntLit(7)),
                }))],
                type_params: vec![],
            },
            Decl::Function {
                name: "not".into(),
                params: vec![],
                ret: Typ::Int,
                body: vec![Stmt::Return(Some(Expr::Unary {
                    op: "!".into(),
                    expr: Box::new(Expr::IntLit(0)),
                }))],
                type_params: vec![],
            },
        ],
    };

    lower_module(&module, "neg", NativeLinkage::Executable).expect("lower");
}

#[test]
fn lowers_in_logical_binary_expressions() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn main() -> Int {
  let n: Int = 2;
  if n == 2 && true || false {
    return 7;
  }
  return 0;
}
"#,
    )
    .expect("parse");

    lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
fn lowers_in_struct_local_field_access() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
struct Point {
  Int x
  Int y
}

fn main() -> Int {
  let p: Point = Point { x: 2, y: 5 };
  return p.y;
}
"#,
    )
    .expect("parse");

    lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
fn lowers_struct_parameter_field_access() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
struct Point {
  Int x
  Int y
}

fn sum(p: Point) -> Int {
  return p.x + p.y;
}

fn main() -> Int {
  let p: Point = Point { x: 2, y: 5 };
  return sum(p);
}
"#,
    )
    .expect("parse");

    lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
fn lowers_struct_return_field_access() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
struct Point {
  Int x
  Int y
}

fn make-point() -> Point {
  return Point { x: 2, y: 5 };
}

fn main() -> Int {
  let p: Point = make-point();
  return p.y;
}
"#,
    )
    .expect("parse");

    lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
fn lowers_string_scalar_expressions() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![
            Decl::Function {
                name: "same".into(),
                params: vec![("value".into(), Typ::String)],
                ret: Typ::Int,
                body: vec![
                    Stmt::If {
                        cond: Expr::Binary {
                            op: "==".into(),
                            lhs: Box::new(Expr::Ident("value".into())),
                            rhs: Box::new(Expr::StringLit("ok".into())),
                        },
                        then_body: vec![Stmt::Return(Some(Expr::IntLit(7)))],
                        else_body: vec![],
                    },
                    Stmt::Return(Some(Expr::IntLit(1))),
                ],
                type_params: vec![],
            },
            Decl::Function {
                name: "main".into(),
                params: vec![],
                ret: Typ::Int,
                body: vec![Stmt::Return(Some(Expr::Call {
                    callee: Box::new(Expr::Ident("same".into())),
                    args: vec![Expr::StringLit("ok".into())],
                }))],
                type_params: vec![],
            },
        ],
    };

    lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
fn lowers_local_array_index_expressions() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn main() -> Int {
  let xs: [Int] = [2, 5, 8];
  let i: Int = 1;
  return xs[i];
}
"#,
    )
    .expect("parse");

    lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
fn lowers_local_array_index_assignment() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn main() -> Int {
  let xs: [Int] = [2, 5, 8];
  xs[1] = 9;
  return xs[1];
}
"#,
    )
    .expect("parse");

    lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
fn lowers_array_parameter_index_expressions() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn pick(xs: [Int], i: Int) -> Int {
  return xs[i];
}

fn main() -> Int {
  let xs: [Int] = [2, 5, 8];
  return pick(xs, 2);
}
"#,
    )
    .expect("parse");

    lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
fn lowers_array_return_index_expressions() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn identity(xs: [Int]) -> [Int] {
  return xs;
}

fn main() -> Int {
  let xs: [Int] = [2, 5, 8];
  let ys: [Int] = identity(xs);
  return ys[1];
}
"#,
    )
    .expect("parse");

    lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
fn lowers_local_array_len() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn main() -> Int {
  let values: [Int] = [2, 5, 8];
  return array-len(values);
}
"#,
    )
    .expect("parse");

    lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
fn lowers_split_array_assignment() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn main() -> Int {
  let values: [String] = str-split-lines("one\ntwo");
  return array-len(values);
}
"#,
    )
    .expect("parse");

    lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
#[cfg(target_arch = "aarch64")]
fn jit_executes_split_array_len() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn main() -> Int {
  let values: [String] = str-split-lines("one\ntwo");
  return array-len(values);
}
"#,
    )
    .expect("parse");
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    let function_offsets = vec![(
        "main".into(),
        ENTRY_STUB_SIZE,
        lowered.code.len() as u32 - ENTRY_STUB_SIZE,
    )];
    let mut rt = crate::jit_runtime::JitRuntime::new();
    rt.load(&lowered.code, &function_offsets, &lowered.relocations)
        .expect("jit load");
    assert_eq!(unsafe { rt.invoke("main", &[]).expect("invoke") }, 2);
}

#[test]
#[cfg(target_arch = "aarch64")]
fn jit_executes_split_array_string_index() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn main() -> Int {
  let values: [String] = str-split-lines("one\ntwo");
  return str-eq(values[1], "two");
}
"#,
    )
    .expect("parse");
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    let function_offsets = vec![(
        "main".into(),
        ENTRY_STUB_SIZE,
        lowered.code.len() as u32 - ENTRY_STUB_SIZE,
    )];
    let mut rt = crate::jit_runtime::JitRuntime::new();
    rt.load(&lowered.code, &function_offsets, &lowered.relocations)
        .expect("jit load");
    assert_eq!(unsafe { rt.invoke("main", &[]).expect("invoke") }, 1);
}

#[test]
#[cfg(target_arch = "aarch64")]
fn jit_executes_split_array_string_lookup() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn main() -> Int {
  let values: [String] = str-split-lines("one\ntwo");
  return str-table-has("one|two", values[1]);
}
"#,
    )
    .expect("parse");
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    let function_offsets = vec![(
        "main".into(),
        ENTRY_STUB_SIZE,
        lowered.code.len() as u32 - ENTRY_STUB_SIZE,
    )];
    let mut rt = crate::jit_runtime::JitRuntime::new();
    rt.load(&lowered.code, &function_offsets, &lowered.relocations)
        .expect("jit load");
    assert_eq!(unsafe { rt.invoke("main", &[]).expect("invoke") }, 1);
}

#[test]
fn array_literal_return_uses_owned_writable_storage() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn values() -> [Int] {
  return [2, 5, 8];
}

fn main() -> Int {
  let ys: [Int] = values();
  ys[1] = 42;
  return ys[1];
}
"#,
    )
    .expect("parse");

    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    assert!(lowered.degradations.is_empty());
    #[cfg(target_arch = "aarch64")]
    {
        let offsets = lowered
            .function_offsets
            .iter()
            .map(|(name, offset)| (name.clone(), *offset, 0))
            .collect::<Vec<_>>();
        let mut runtime = crate::jit_runtime::JitRuntime::new();
        runtime
            .load_with_data_relocations(
                &lowered.code,
                &offsets,
                &lowered.relocations,
                &lowered.data,
                &lowered.global_relocs,
                &lowered.data_relocations,
            )
            .unwrap();
        assert_eq!(unsafe { runtime.invoke("main", &[]) }.unwrap(), 42);
    }
}

#[test]
fn lowers_fixed_array_into_iter() {
    let module = crate::compiler::rust_front::parse_rust_source(
        "fn values() -> [i64; 2] { [2, 5] } fn main() { values().into_iter(); }",
    )
    .expect("parse rust");

    lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
fn refuses_unresolved_fixed_array_map_collect_to_aggregate_vec() {
    let mut module = crate::compiler::rust_front::parse_rust_source(
        "struct Item { value: String } fn values() -> [&'static str; 2] { [\"a\", \"b\"] } fn main() -> Vec<Item> { values().into_iter().map(|value| Item { value }).collect() }",
    )
    .expect("parse rust");
    crate::lower_core::desugar_module(&mut module);

    let error = lower_module(&module, "main", NativeLinkage::Executable).unwrap_err();
    assert!(
        error.contains("source-type-proof")
            && error.contains("fixed-array element compatibility requires source type resolution"),
        "{error}"
    );
}

#[test]
fn lowers_bool_and_string_array_argument_return_paths() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn pick-bool(xs: [Bool], i: Int) -> Bool {
  return xs[i];
}

fn identity-strings(xs: [String]) -> [String] {
  return xs;
}

fn main() -> Int {
  let flags: [Bool] = [false, true];
  let words: [String] = ["no", "ok"];
  let returned: [String] = identity-strings(words);
  if pick-bool(flags, 1) && returned[1] == "ok" {
    return 7;
  }
  return 1;
}
"#,
    )
    .expect("parse");

    lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
fn lowers_local_reassignment() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![Decl::Function {
            name: "main".into(),
            params: vec![],
            ret: Typ::Int,
            body: vec![
                Stmt::Let("x".into(), Some(Typ::Int), Expr::IntLit(1)),
                Stmt::Assign("x".into(), Expr::IntLit(2)),
                Stmt::Return(Some(Expr::Ident("x".into()))),
            ],
            type_params: vec![],
        }],
    };

    lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
fn lowers_runtime_if_conditions() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![Decl::Function {
            name: "main".into(),
            params: vec![("flag".into(), Typ::Int)],
            ret: Typ::Int,
            body: vec![
                Stmt::Let("x".into(), Some(Typ::Int), Expr::IntLit(1)),
                Stmt::If {
                    cond: Expr::Ident("flag".into()),
                    then_body: vec![Stmt::Assign("x".into(), Expr::IntLit(2))],
                    else_body: vec![Stmt::Assign("x".into(), Expr::IntLit(3))],
                },
                Stmt::Return(Some(Expr::Ident("x".into()))),
            ],
            type_params: vec![],
        }],
    };

    lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
fn lowers_runtime_while_loop_conditions() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![Decl::Function {
            name: "main".into(),
            params: vec![],
            ret: Typ::Int,
            body: vec![
                Stmt::Let("x".into(), Some(Typ::Int), Expr::IntLit(0)),
                Stmt::Loop {
                    kind: crate::core_ir::LoopKind::While,
                    cond: Some(Expr::Binary {
                        op: "<".into(),
                        lhs: Box::new(Expr::Ident("x".into())),
                        rhs: Box::new(Expr::IntLit(3)),
                    }),
                    body: vec![Stmt::Assign(
                        "x".into(),
                        Expr::Binary {
                            op: "+".into(),
                            lhs: Box::new(Expr::Ident("x".into())),
                            rhs: Box::new(Expr::IntLit(1)),
                        },
                    )],
                },
                Stmt::Return(Some(Expr::Ident("x".into()))),
            ],
            type_params: vec![],
        }],
    };

    lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
#[cfg(target_arch = "aarch64")]
fn jit_branches_on_signed_comparisons_in_loop() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn identity(n: Int) -> Int { return n; }
fn main() -> Int {
  let i = 0 - 2;
  let score = 0;
  while i <= 2 {
    if i < identity(0) { score = score + 10; } else { score = score + 1; }
    if i == 0 { score = score + 100; }
    i = i + 1;
  }
  return score;
}
"#,
    )
    .expect("parse");
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    let function_offsets = lowered
        .function_offsets
        .iter()
        .map(|(name, offset)| (name.clone(), *offset, 0))
        .collect::<Vec<_>>();
    let mut rt = crate::jit_runtime::JitRuntime::new();
    rt.load(&lowered.code, &function_offsets, &lowered.relocations)
        .expect("jit load");
    assert_eq!(unsafe { rt.invoke("main", &[]).expect("invoke") }, 123);
}

#[test]
#[cfg(target_arch = "aarch64")]
fn jit_keeps_signed_division_and_remainders_in_rust_loops() {
    for divisor in [1_i64, 2, 7, 1 << 40, 2_147_483_647, i64::MAX] {
        let module = crate::compiler::rust_front::parse_rust_source(&format!(
            "fn step(mut x: i64, mut n: i64, rem: bool) -> i64 {{
                let delta = 1;
                while n > 0 {{
                    if rem {{ x = x % {divisor}; }} else {{ x = x / {divisor}; }}
                    n -= delta;
                }}
                return x;
            }}
            fn main() -> i64 {{ return step(17, 1, false); }}"
        ))
        .unwrap();
        let lowered = lower_module(&module, "main", NativeLinkage::Executable).unwrap();
        let offsets = lowered
            .function_offsets
            .iter()
            .map(|(name, offset)| (name.clone(), *offset, 0))
            .collect::<Vec<_>>();
        let mut rt = crate::jit_runtime::JitRuntime::new();
        rt.load(&lowered.code, &offsets, &lowered.relocations)
            .unwrap();
        for x in [i64::MIN, -divisor, -19, -1, 0, 19, divisor, i64::MAX] {
            for (rem, expected) in [(0, x / divisor), (1, x % divisor)] {
                assert_eq!(
                    unsafe { rt.invoke("step", &[x, 1, rem]) },
                    Some(expected),
                    "x={x}, divisor={divisor}, rem={rem}"
                );
            }
        }
    }
}

#[test]
fn lowers_vec_iterator_contract() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![
            Decl::Function {
                name: "values".into(),
                params: vec![],
                ret: Typ::Named("Vec".into()),
                body: vec![Stmt::Return(Some(Expr::Call {
                    callee: Box::new(Expr::Ident("Vec::new".into())),
                    args: vec![],
                }))],
                type_params: vec![],
            },
            Decl::Function {
                name: "main".into(),
                params: vec![],
                ret: Typ::Int,
                body: vec![
                    Stmt::Let("count".into(), Some(Typ::Int), Expr::IntLit(0)),
                    Stmt::Loop {
                        kind: LoopKind::For {
                            binding: "value".into(),
                        },
                        cond: Some(Expr::Call {
                            callee: Box::new(Expr::Ident("values".into())),
                            args: vec![],
                        }),
                        body: vec![Stmt::Assign(
                            "count".into(),
                            Expr::Binary {
                                op: "+".into(),
                                lhs: Box::new(Expr::Ident("count".into())),
                                rhs: Box::new(Expr::IntLit(1)),
                            },
                        )],
                    },
                    Stmt::Return(Some(Expr::Ident("count".into()))),
                ],
                type_params: vec![],
            },
        ],
    };

    lower_module(&module, "main", NativeLinkage::Executable).expect("lower Vec iterator");
}

#[test]
#[cfg(target_arch = "aarch64")]
fn jit_executes_vec_for() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![Decl::Function {
            name: "main".into(),
            params: vec![("values".into(), Typ::Named("Vec".into()))],
            ret: Typ::Int,
            body: vec![
                Stmt::Let("sum".into(), Some(Typ::Int), Expr::IntLit(0)),
                Stmt::Loop {
                    kind: LoopKind::For {
                        binding: "value".into(),
                    },
                    cond: Some(Expr::Ident("values".into())),
                    body: vec![Stmt::Assign(
                        "sum".into(),
                        Expr::Binary {
                            op: "+".into(),
                            lhs: Box::new(Expr::Ident("sum".into())),
                            rhs: Box::new(Expr::Ident("value".into())),
                        },
                    )],
                },
                Stmt::Return(Some(Expr::Ident("sum".into()))),
            ],
            type_params: vec![],
        }],
    };
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    let function_offsets = vec![(
        "main".into(),
        ENTRY_STUB_SIZE,
        lowered.code.len() as u32 - ENTRY_STUB_SIZE,
    )];
    let values = [3_u64, 5, 7];
    let mut rt = crate::jit_runtime::JitRuntime::new();
    rt.load(&lowered.code, &function_offsets, &lowered.relocations)
        .expect("jit load");
    let result = unsafe {
        rt.invoke(
            "main",
            &[
                values.as_ptr() as i64,
                values.len() as i64,
                values.len() as i64,
            ],
        )
        .expect("invoke")
    };
    assert_eq!(result, 15);
}

#[test]
#[cfg(target_arch = "aarch64")]
fn jit_executes_loop_break_and_continue() {
    let cases = [
        (crate::in_lang_parse::parse_in_source("fn main() -> Int { let i = 0; let n = 0; while i < 4 { i = i + 1; if i == 2 { continue; } let j = 0; while j < 4 { j = j + 1; if j == 2 { continue; } if j == 4 { break; } n = n + 1; } if i == 3 { break; } n = n + 10; } return n; }").expect("parse while"), 14),
        (crate::in_lang_parse::parse_in_source("fn main() -> Int { let n = 0; for i in 0..4 { if i == 2 { continue; } for j in 0..4 { if j == 2 { continue; } if j == 3 { break; } n = n + 1; } if i == 3 { break; } } return n; }").expect("parse range"), 6),
        (crate::compiler::rust_front::parse_rust_source("fn main() -> i64 { let values: Vec<i64> = vec![2, 3, 5]; let mut sum = 0; for value in values { if value == 3 { continue; } if value == 5 { break; } sum = sum + value; } return sum; }").expect("parse Vec"), 2),
        (crate::in_lang_parse::parse_in_source("fn main() -> Int { let n = 0; try { while n < 3 { n = n + 1; if n == 2 { break; } } } catch (e) { return 0; } return n; }").expect("parse try loop"), 2),
    ];
    for (module, expected) in cases {
        let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
        let offsets = lowered
            .function_offsets
            .iter()
            .map(|(name, offset)| (name.clone(), *offset, 0))
            .collect::<Vec<_>>();
        let mut rt = crate::jit_runtime::JitRuntime::new();
        rt.load(&lowered.code, &offsets, &lowered.relocations)
            .expect("load");
        assert_eq!(unsafe { rt.invoke("main", &[]).expect("invoke") }, expected);
    }
}

#[test]
#[cfg(target_arch = "aarch64")]
fn jit_preserves_nested_binary_operands() {
    let cases = [
        (
            include_str!("../../../../conformance/control-flow/compound-ops.in"),
            25,
        ),
        (
            "fn main() -> Int { let a = 10; let b = 2; let c = 3; return a + (b + c); }",
            15,
        ),
        (
            "fn main() -> Float { let a = 10.0; let b = 2.0; let c = 3.0; return a + (b + c); }",
            15.0_f64.to_bits() as i64,
        ),
        (
            "fn main() -> Float { let a = 10.0; let b = 2.0; let c = 3.0; return (a - b) * (b - c); }",
            (-8.0_f64).to_bits() as i64,
        ),
        (
            "fn main() -> Float { let a = 3.5; return -a; }",
            (-3.5_f64).to_bits() as i64,
        ),
        (
            "fn main() -> Float { let a = 3.5; let b = 2; return a * b; }",
            7.0_f64.to_bits() as i64,
        ),
        (
            "fn main() -> Bool { let a = 1.5; let b = 2; return a < b; }",
            1,
        ),
        (
            "fn main() -> Float { let a = 0.0; return -a; }",
            (-0.0_f64).to_bits() as i64,
        ),
        (
            "fn main() -> Float { let a = 3.5; a *= 2; return a; }",
            7.0_f64.to_bits() as i64,
        ),
        (
            "fn main() -> Float { let a = 10.0; let b = 2.0; let c = 3.0; let total = (a - b) * (b - c); return total * 2.0; }",
            (-16.0_f64).to_bits() as i64,
        ),
        (
            "fn main() -> Float { let a = 3.5; let b = a; return b * 2.0; }",
            7.0_f64.to_bits() as i64,
        ),
        (
            "fn value() -> Float { return 5.0; }\nfn main() -> Float { let a = 10.0; return a + value(); }",
            15.0_f64.to_bits() as i64,
        ),
    ];
    for (source, expected) in cases {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            crate::native_emit::antidecomp::set_profile(profile);
            let module = crate::in_lang_parse::parse_in_source(source).expect("parse");
            let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
            crate::native_emit::antidecomp::clear_profile();
            let offsets = lowered
                .function_offsets
                .iter()
                .map(|(name, offset)| (name.clone(), *offset, 0))
                .collect::<Vec<_>>();
            let mut rt = crate::jit_runtime::JitRuntime::new();
            rt.load(&lowered.code, &offsets, &lowered.relocations)
                .expect("load");
            assert_eq!(
                unsafe { rt.invoke("main", &[]).expect("invoke") },
                expected,
                "{source}"
            );
        }
    }
}

#[test]
#[cfg(target_arch = "aarch64")]
fn memory_operations_read_and_write_the_address_without_a_call() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn main(p: Int) -> Int {
  store64(p, 0x0102030405060708);
  store32(p + 8, 0x0A0B0C0D);
  store16(p + 12, 0x1122);
  store8(p + 14, 0x7F);
  let a: Int = load64(p);
  let b: Int = load32(p + 8);
  let c: Int = load16(p + 12);
  let d: Int = load8(p + 14);
  let e: Int = load8(p + 13);
  return a + b + c + d + e * 256;
}
"#,
    )
    .expect("parse");
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    assert!(
        lowered.external_refs.is_empty(),
        "{:?}",
        lowered.external_refs
    );
    assert!(
        lowered.degradations.is_empty(),
        "{:?}",
        lowered.degradations
    );
    let offsets = lowered
        .function_offsets
        .iter()
        .map(|(name, offset)| (name.clone(), *offset, 0))
        .collect::<Vec<_>>();
    let mut rt = crate::jit_runtime::JitRuntime::new();
    rt.load(&lowered.code, &offsets, &lowered.relocations)
        .expect("jit load");
    let expected = 0x0102_0304_0506_0708_i64 + 0x0A0B_0C0D + 0x1122 + 0x7F + 0x11 * 256;
    // The address is a block of memory the caller lends, as a C caller passes it.
    let mut memory = [0u8; 64];
    let address = memory.as_mut_ptr() as i64;
    assert_eq!(
        unsafe { rt.invoke("main", &[address]).expect("invoke") },
        expected
    );
}

#[test]
#[cfg(target_arch = "aarch64")]
fn a_call_to_a_function_the_module_does_not_define_keeps_its_arguments() {
    // Inuit's entry for the guest stores a byte it has just read:
    // `store8(out + at, load8(from))`. The first argument was evaluated into a
    // register, and the call that gave the second overwrote it.
    use crate::core_ir::{Decl, Expr, Stmt, UnifiedModule};
    crate::native_emit::native_link::bootstrap_jit_native();
    let call = |args: Vec<Expr>| Expr::Call {
        callee: Box::new(Expr::Ident("memcpy".into())),
        args,
    };
    let ident = |name: &str| Expr::Ident(name.into());
    let plus = |left: Expr, right: Expr| Expr::Binary {
        op: "+".into(),
        lhs: Box::new(left),
        rhs: Box::new(right),
    };
    let minus = |left: Expr, right: Expr| Expr::Binary {
        op: "-".into(),
        lhs: Box::new(left),
        rhs: Box::new(right),
    };
    // memcpy(dst, src, 8 + memcpy(dst + 16, src, 1) - (dst + 16))
    let probe = call(vec![
        plus(ident("dst"), Expr::IntLit(16)),
        ident("src"),
        Expr::IntLit(1),
    ]);
    let body = vec![Stmt::Return(Some(call(vec![
        ident("dst"),
        ident("src"),
        plus(
            Expr::IntLit(8),
            minus(probe, plus(ident("dst"), Expr::IntLit(16))),
        ),
    ])))];
    let module = UnifiedModule::new(vec![Decl::Function {
        name: "main".into(),
        params: vec![("dst".into(), Typ::Int), ("src".into(), Typ::Int)],
        ret: Typ::Int,
        body,
        type_params: vec![],
    }]);
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    assert!(
        lowered.degradations.is_empty(),
        "{:?}",
        lowered.degradations
    );
    let offsets = vec![(
        "main".to_string(),
        *lowered.function_offsets.get("main").unwrap(),
        0,
    )];
    let mut rt = crate::jit_runtime::JitRuntime::new();
    rt.load(&lowered.code, &offsets, &lowered.relocations)
        .expect("jit load");
    let source = [1u8, 2, 3, 4, 5, 6, 7, 8];
    let mut target = [0u8; 32];
    let (dst, src) = (target.as_mut_ptr() as i64, source.as_ptr() as i64);
    unsafe { rt.invoke("main", &[dst, src]).expect("invoke") };
    assert_eq!(
        &target[16..17],
        &source[0..1],
        "the call inside the argument"
    );
    assert_eq!(&target[0..8], &source, "the eight bytes copied to `dst`");
}

/// Compiles a library written in `.in`, links it with a program in C as Rust
/// links a test, runs the program and returns what it printed.
#[cfg(target_os = "macos")]
fn c_program_calling(source: &str, program: &str) -> String {
    use crate::native_emit::NativeLinkage;
    let mut module = crate::in_lang_parse::parse_in_library_source(source).unwrap();
    let signatures = crate::core_ir::float32::lower_module(
        &mut module,
        crate::parser_registry::ParserId::In,
        cfg!(target_arch = "aarch64"),
    )
    .unwrap();
    let dir = temp_executable("c-call");
    std::fs::create_dir_all(&dir).unwrap();
    let library = dir.join("libcalled.a");
    let outcome = {
        let _signatures = crate::core_ir::float32::SignatureGuard::lend(signatures);
        crate::native_emit::compile_native_artifact_with_report(
            &module,
            "called",
            "main",
            NativeLinkage::StaticLib,
            &library,
        )
        .unwrap()
    };
    assert!(
        outcome.degradations.is_empty(),
        "{:?}",
        outcome.degradations
    );
    let main = dir.join("main.c");
    let executable = dir.join("program");
    std::fs::write(&main, program).unwrap();
    let link = std::process::Command::new("cc")
        .args(["-Wl,-dead_strip", "-o"])
        .arg(&executable)
        .arg(&main)
        .arg(&library)
        .output()
        .expect("cc");
    let linked = link.status.success();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&link.stdout),
        String::from_utf8_lossy(&link.stderr)
    );
    if linked {
        let run = std::process::Command::new(&executable)
            .output()
            .expect("run the program");
        let printed = String::from_utf8_lossy(&run.stdout).to_string();
        std::fs::remove_dir_all(&dir).ok();
        assert!(run.status.success(), "{printed}");
        return printed;
    }
    std::fs::remove_dir_all(&dir).ok();
    panic!("the program did not link: {text}");
}

#[test]
fn native_f32_arithmetic_keeps_intermediate_results_in_single_precision() {
    let mut module = crate::in_lang_parse::parse_in_library_source(
        "fn chain(a: f32, b: f32) -> f32 {\n  let sum: f32 = a + b;\n  let delta: f32 = sum - a;\n  return (delta * b) / a;\n}\nfn wide(a: Float, b: Float) -> f32 { return a - b; }",
    ).unwrap();
    let widths = crate::core_ir::float32::lower_module(
        &mut module,
        crate::parser_registry::ParserId::In,
        true,
    )
    .unwrap();
    let _guard = crate::core_ir::float32::SignatureGuard::lend(widths);
    let lowered = lower_native_module(&module, "chain", NativeLinkage::StaticLib).unwrap();
    let instructions = |name: &str| {
        let start = lowered.function_offsets[name] as usize;
        lowered.code[start..]
            .chunks_exact(4)
            .map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()))
            .take_while(|&insn| insn != aarch64::ret())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        instructions("chain"),
        [
            aarch64::fadd_s(16, 0, 1),
            aarch64::fsub_s(17, 16, 0),
            aarch64::fmul_s(18, 17, 1),
            aarch64::fdiv_s(19, 18, 0),
            aarch64::fmov_s(0, 19),
        ]
    );
    // Rounding the result must not round the inputs before subtraction.
    assert!(instructions("wide").contains(&aarch64::fsub_d(0, 0, 1)));
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn native_f32_nested_calls_preserve_operands_and_branch_assignments() {
    let source = r#"
fn difference(a: f32, b: f32) -> f32 { return a - b; }
fn unpack(word: Int) -> f32 { return f32_from_bits(word); }
fn choose(a: f32, b: f32, words: Int) -> f32 {
  let value = a;
  if a < b {
    value = unpack(words[1]);
  } else {
    value = unpack(words[2]);
  }
  return difference(a, b) + difference(value, difference(b, a));
}
"#;
    let output = c_program_calling(
        source,
        r#"
#include <stdio.h>
extern float choose(float, float, const long *);
int main(void) {
    long words[] = {0, 0x3f000000, 0xc0800000};
    printf("%a %a\n", choose(1, 3, words), choose(5, 2, words));
}"#,
    );
    assert_eq!(output.trim(), "-0x1.cp+1 0x1p+1");
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn native_f32_branches_compare_unordered_values_and_preserve_selected_bits() {
    let mut source = String::from(
        "fn flip(a: f32) -> f32 { return f32_from_bits(a.to_bits() ^ 2147483648); }\n",
    );
    for (i, op) in ["==", "!=", "<", "<=", ">", ">="].iter().enumerate() {
        source.push_str(&format!("fn choose{i}(a: f32, b: f32) -> f32 {{\n  if a {op} b {{ return a; }}\n  return b;\n}}\n"));
    }
    let output = c_program_calling(
        &source,
        r#"
#include <stdio.h>
#include <string.h>
extern float flip(float);
extern float choose0(float,float), choose1(float,float), choose2(float,float),
             choose3(float,float), choose4(float,float), choose5(float,float);
static unsigned bits(float x) { unsigned b; memcpy(&b,&x,4); return b; }
int main(void) {
    float (*choose[])(float,float) = {choose0,choose1,choose2,choose3,choose4,choose5};
    unsigned values[] = {0,0x80000000,1,0xbf800000,0x7f800000,0x7f800123};
    for (int i=0;i<6;i++) {
        float a; memcpy(&a,&values[i],4);
        printf("%08x\n", bits(flip(a)));
        for (int j=0;j<6;j++) {
            float b; memcpy(&b,&values[j],4);
            for (int k=0;k<6;k++) printf("%08x\n",bits(choose[k](a,b)));
        }
    }
    return 0;
}"#,
    );
    let values = [0, 0x80000000, 1, 0xbf800000, 0x7f800000, 0x7f800123].map(f32::from_bits);
    let mut results = output
        .lines()
        .map(|line| u32::from_str_radix(line, 16).unwrap());
    for a in values {
        assert_eq!(results.next(), Some((-a).to_bits()));
        for b in values {
            for take in [a == b, a != b, a < b, a <= b, a > b, a >= b] {
                assert_eq!(results.next(), Some(if take { a } else { b }.to_bits()));
            }
        }
    }
    assert_eq!(results.next(), None);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn native_f32_conversions_saturate_at_the_requested_width() {
    let source = "fn signed32(a: f32) -> Int { return a.to_i32(); }\nfn unsigned32(a: f32) -> Int { return a.to_u32(); }\nfn whole(a: f32) -> Int { return a.to_int(); }\nfn single(a: Int) -> f32 { return a; }";
    let output = c_program_calling(
        source,
        r#"
#include <stdio.h>
#include <string.h>
extern long long signed32(float);
extern long long unsigned32(float), whole(float);
extern float single(long long);
int main(void) {
    unsigned centers[] = {0,0x3f800000,0x4f000000,0x4f800000,0x5f000000,0x7f800000};
    for (int i=0;i<6;i++) for (int j=-2;j<=2;j++) for (int sign=0;sign<=1;sign++) {
        unsigned bits = (centers[i]+j) ^ ((unsigned)sign<<31);
        float a; memcpy(&a,&bits,4);
        long long n = whole(a);
        float back = single(n);
        unsigned b; memcpy(&b,&back,4);
        printf("%u %lld %lld %lld %u\n",bits,signed32(a),unsigned32(a),n,b);
    }
    return 0;
}"#,
    );
    assert_eq!(output.lines().count(), 60);
    for row in output.lines() {
        let values = row
            .split_whitespace()
            .map(|v| v.parse::<i64>().unwrap())
            .collect::<Vec<_>>();
        let a = f32::from_bits(values[0] as u32);
        assert_eq!(
            values[1..],
            [
                a as i32 as i64,
                a as u32 as i64,
                a as i64,
                (a as i64 as f32).to_bits() as i64
            ],
            "{a}"
        );
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn floats_pass_between_a_library_and_a_program_in_c() {
    // A 32-bit float and a 64-bit one as arguments and as results, in the
    // registers of floats, and a call from the library into the C library.
    let printed = c_program_calling(
        "fn scale(value: f32, times: Int) -> f32 {\n  let factor: f32 = times;\n  return value * factor;\n}\nfn widen(value: Float) -> Float { return value * 0.5; }\nfn cover(distance: f32) -> Int {\n  let value: f32 = (0.5 - distance) * 255.0 + 0.5;\n  if value <= 0.0 { return 0; }\n  if value >= 255.0 { return 255; }\n  return value.to_u32();\n}\nfn root_of_c(value: f32) -> f32 { return sqrtf(value); }\nfn through(value: f32) -> f32 { return value; }\nfn bits_of(value: f32) -> Int { return value.to_bits(); }\nfn from_bits(value: Int) -> f32 { return f32_from_bits(value); }\nextern c fn sqrtf(value: f32) -> f32;",
        r#"#include <stdio.h>
#include <string.h>
extern float scale(float, long long);
extern double widen(double);
extern long long cover(float);
extern float root_of_c(float);
extern float through(float);
extern long long bits_of(float);
extern float from_bits(long long);
static unsigned int bits(float value) { unsigned int result; memcpy(&result, &value, 4); return result; }
static float of_bits(unsigned int value) { float result; memcpy(&result, &value, 4); return result; }
int main(void) {
    float value;
    unsigned int bits_of_value = 0x40e17c04;
    memcpy(&value, &bits_of_value, 4);
    double widened = widen(0.1);
    unsigned long long wide;
    memcpy(&wide, &widened, 8);
    // A NaN that is not quiet keeps its bits on both sides of a call.
    unsigned int nan = 0x7f800001;
    printf("%08x %016llx %lld %lld %08x %08x %08x %08x %08x\n", bits(scale(value, 3)), wide,
        cover(0.25f), cover(-3.5f), bits(root_of_c(4.0f)), bits(root_of_c(2.0f)),
        bits(through(of_bits(nan))), bits_of(of_bits(nan)), bits(from_bits(nan)));
    return 0;
}"#,
    );
    fn cover(distance: f32) -> i64 {
        let value = (0.5 - distance) * 255.0 + 0.5;
        if value <= 0.0 {
            0
        } else if value >= 255.0 {
            255
        } else {
            i64::from(value as u32)
        }
    }
    let value = f32::from_bits(0x40e1_7c04);
    let expected = format!(
        "{:08x} {:016x} {} {} {:08x} {:08x} {:08x} {:08x} {:08x}",
        (value * 3.0f32).to_bits(),
        (0.1_f64 * 0.5).to_bits(),
        cover(0.25),
        cover(-3.5),
        4.0f32.sqrt().to_bits(),
        2.0f32.sqrt().to_bits(),
        0x7f80_0001,
        0x7f80_0001,
        0x7f80_0001
    );
    assert_eq!(printed.trim(), expected);
}

#[cfg(target_arch = "aarch64")]
#[test]
fn option_map_of_a_function_with_a_float_passes_the_float_in_native_code() {
    use crate::core_ir::{Decl, Expr, Stmt, Typ, UnifiedModule};
    use crate::native_emit::NativeLinkage;
    let half = |value: &str| Expr::Binary {
        op: "*".into(),
        lhs: Box::new(Expr::Ident(value.into())),
        rhs: Box::new(Expr::FloatLit(crate::core_ir::FloatVal(0.5))),
    };
    let load = |at: Expr| Expr::Call {
        callee: Box::new(Expr::Ident("load64".into())),
        args: vec![at],
    };
    let plus = |left: Expr, right: Expr| Expr::Binary {
        op: "+".into(),
        lhs: Box::new(left),
        rhs: Box::new(right),
    };
    // `Option::map(opt, half)`, with the value of the option a 64-bit float.
    let module = UnifiedModule::new(vec![
        Decl::Function {
            name: "half".into(),
            params: vec![("value".into(), Typ::Float)],
            ret: Typ::Float,
            body: vec![Stmt::Return(Some(half("value")))],
            type_params: vec![],
        },
        Decl::Function {
            name: "main".into(),
            params: vec![("opt".into(), Typ::Int)],
            ret: Typ::Int,
            body: vec![
                Stmt::Let(
                    "mapped".into(),
                    Some(Typ::Int),
                    Expr::Call {
                        callee: Box::new(Expr::Ident("Option::map".into())),
                        args: vec![Expr::Ident("opt".into()), Expr::Ident("half".into())],
                    },
                ),
                Stmt::Return(Some(plus(
                    load(Expr::Ident("mapped".into())),
                    load(plus(Expr::Ident("mapped".into()), Expr::IntLit(8))),
                ))),
            ],
            type_params: vec![],
        },
    ]);
    // In the JIT the argument and the result pass in integer registers, and
    // in native code in registers of floats. Both must give the same value.
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    let native = lower_native_module(&module, "main", NativeLinkage::StaticLib).expect("lower");
    for lowered in [&lowered, &native] {
        assert!(
            lowered.external_refs.is_empty(),
            "{:?}",
            lowered.external_refs
        );
        let offsets = vec![(
            "main".to_string(),
            *lowered.function_offsets.get("main").unwrap(),
            0,
        )];
        let mut rt = crate::jit_runtime::JitRuntime::new();
        rt.load(&lowered.code, &offsets, &lowered.relocations)
            .expect("jit load");
        // An option is a tag and a value: `Some(7.5)`.
        let option: [i64; 2] = [1, (7.5_f64).to_bits() as i64];
        let actual = unsafe { rt.invoke("main", &[option.as_ptr() as i64]) };
        assert_eq!(actual, Some(1 + (3.75_f64).to_bits() as i64));
    }
}

#[cfg(target_arch = "aarch64")]
#[test]
fn a_ninth_float_or_a_ninth_argument_is_refused() {
    use crate::native_emit::NativeLinkage;
    let nine = |unit: &str| -> String {
        (0..9)
            .map(|index| format!("p{index}: {unit}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let call = |name: &str| -> String {
        format!(
            "{name}({})",
            (0..9)
                .map(|_| "1".to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let refuses = |source: &str, message: &str| {
        let mut module = crate::in_lang_parse::parse_in_library_source(source).unwrap();
        let signatures = crate::core_ir::float32::lower_module(
            &mut module,
            crate::parser_registry::ParserId::In,
            true,
        )
        .unwrap();
        let _signatures = crate::core_ir::float32::SignatureGuard::lend(signatures);
        let error =
            lower_native_module(&module, "main", NativeLinkage::StaticLib).expect_err(source);
        assert!(error.contains(message), "{source}: {error}");
    };
    // A ninth float would go into a register that a caller in C does not use.
    refuses(
        &format!(
            "fn many({}) -> f32 {{ return p0; }} fn main() -> Int {{ return 0; }}",
            nine("f32")
        ),
        "more than eight float parameters",
    );
    refuses(
        &format!(
            "extern c fn nine({}) -> f32; fn main() -> Int {{ return nine({}).to_bits(); }}",
            nine("f32"),
            (0..9)
                .map(|_| "1.0".to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        "more than eight arguments",
    );
    // A ninth argument would go on the stack, which the lowering does not write.
    refuses(
        &format!(
            "extern c fn nine({}) -> Int; fn main() -> Int {{ return {}; }}",
            nine("Int"),
            call("nine")
        ),
        "more than eight arguments",
    );
}

#[test]
#[cfg(target_arch = "aarch64")]
fn jit_shares_writable_globals_across_functions() {
    let cases = [
        (
            include_str!("../../../../conformance/types/global-struct-field.in"),
            8,
        ),
        (
            "var count: Int = 3;\nfn bump() -> Int { count = count + 5; return count; }\nfn main() -> Int { bump(); return bump(); }",
            13,
        ),
        (
            "var count: Int = 3;\nfn main() -> Int { let count = 9; return count; }",
            9,
        ),
        (
            "var count: Int = 3;\nfn read(count: Int) -> Int { return count; }\nfn main() -> Int { return read(11); }",
            11,
        ),
        (
            "var value: Float = 1.5;\nfn main() -> Float { value = value + 2.5; return value; }",
            4.0_f64.to_bits() as i64,
        ),
        (
            "struct Value {\n Float amount\n}\nvar value: Value = 0;\nfn main() -> Float { value.amount = 1.5; value.amount = value.amount + 2.5; return value.amount; }",
            4.0_f64.to_bits() as i64,
        ),
    ];
    for (source, expected) in cases {
        for jobs in [1, 2] {
            let module = crate::in_lang_parse::parse_in_source(source).expect("parse");
            let lowered = lower_module_with_jobs(&module, "main", NativeLinkage::Executable, jobs)
                .expect("lower");
            let offsets = lowered
                .function_offsets
                .iter()
                .map(|(name, offset)| (name.clone(), *offset, 0))
                .collect::<Vec<_>>();
            let mut rt = crate::jit_runtime::JitRuntime::new();
            rt.load_with_data_relocations(
                &lowered.code,
                &offsets,
                &lowered.relocations,
                &lowered.data,
                &lowered.global_relocs,
                &lowered.data_relocations,
            )
            .expect("load");
            assert_eq!(
                unsafe { rt.invoke("main", &[]).expect("invoke") },
                expected,
                "{source} with jobs={jobs}"
            );
        }
    }
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn returned_record_preserves_effects_beyond_flat_layout_depth() {
    // Root plus forty nested records exceeds the flat layout walker's depth.
    let mut source = String::from("struct Layer0 { Int value }\n");
    let mut child = String::from("Layer0 { value: 1 }");
    for i in 1..40 {
        source.push_str(&format!("struct Layer{i} {{ Layer{} value }}\n", i - 1));
        child = format!("Layer{i} {{ value: {child} }}");
    }
    source.push_str(&format!(
        r#"
        struct Root {{ Int a; Int b; Layer39 child }}
        var trace: Int = 0;
        fn record(n: Int) -> Int {{ trace = trace * 10 + n; return n; }}
        fn make() -> Root {{ return Root {{ b: record(4), a: record(2), child: {child} }}; }}
        fn main() -> Int {{ make(); return trace; }}
    "#
    ));
    let module = crate::in_lang_parse::parse_in_source(&source).expect("parse");
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    assert!(
        lowered.degradations.is_empty(),
        "{:?}",
        lowered.degradations
    );
    let offsets = lowered
        .function_offsets
        .iter()
        .map(|(name, offset)| (name.clone(), *offset, 0))
        .collect::<Vec<_>>();
    let mut rt = crate::jit_runtime::JitRuntime::new();
    rt.load_with_data_relocations(
        &lowered.code,
        &offsets,
        &lowered.relocations,
        &lowered.data,
        &lowered.global_relocs,
        &lowered.data_relocations,
    )
    .expect("load");
    let jit = unsafe { rt.invoke("main", &[]).expect("invoke") };
    let path = temp_executable("returned-record");
    compile_native_executable(&module, "main", &path).expect("compile");
    let output = run_native_exe(&path);
    std::fs::remove_file(path).unwrap();
    assert_eq!((jit, output.status.code()), (42, Some(42)));
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn native_executable_shares_global_struct_fields() {
    let source = include_str!("../../../../conformance/types/global-struct-field.in");
    for source in [
        source.to_string(),
        format!("var padding: Int = 99;\n{source}"),
    ] {
        let module = crate::in_lang_parse::parse_in_source(&source).expect("parse");
        let path = temp_executable("global-struct");
        compile_native_executable(&module, "main", &path).expect("compile");
        let output = run_native_exe(&path);
        let _ = std::fs::remove_file(&path);
        assert_eq!(output.status.code(), Some(8), "{output:?}");
    }
}

#[test]
fn lower_rejects_loop_jump_outside_loop() {
    for jump in ["break", "continue"] {
        let module = crate::in_lang_parse::parse_in_source(&format!(
            "fn main() -> Int {{ {jump}; return 0; }}"
        ))
        .expect("parse");
        let error =
            lower_module(&module, "main", NativeLinkage::Executable).expect_err("reject jump");
        assert!(error.contains("outside a loop"), "{error}");
    }
}

#[test]
fn lower_accepts_loop_jump_across_try_scope() {
    for jump in ["break", "continue"] {
        let module = crate::in_lang_parse::parse_in_source(&format!("fn main() -> Int {{ let i = 0; while i < 1 {{ try {{ {jump}; }} catch (e) {{ }} i = i + 1; }} return i; }}")).expect("parse");
        let lowered =
            lower_module(&module, "main", NativeLinkage::Executable).expect("lower unwind");
        assert!(lowered.degradations.is_empty());
    }
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn native_executable_executes_continue() {
    let module = crate::in_lang_parse::parse_in_source(include_str!(
        "../../../../conformance/control-flow/continue-compound.in"
    ))
    .expect("parse");
    let path = temp_executable("continue");
    compile_native_executable(&module, "main", &path).expect("compile");
    let output = run_native_exe(&path);
    let _ = std::fs::remove_file(&path);
    assert_eq!(output.status.code(), Some(5), "{output:?}");
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn native_executable_executes_continue_across_nested_try_scopes() {
    let module = crate::in_lang_parse::parse_in_source(include_str!(
        "../../../../conformance/control-flow/continue-try.in"
    ))
    .expect("parse");
    let path = temp_executable("continue-try");
    compile_native_executable(&module, "main", &path).expect("compile");
    let output = run_native_exe(&path);
    let _ = std::fs::remove_file(&path);
    assert_eq!(output.status.code(), Some(43), "{output:?}");
}

#[test]
#[cfg(target_arch = "aarch64")]
fn jit_executes_scalar_vec_literal() {
    let module = crate::compiler::rust_front::parse_rust_source(
        "fn main() -> i64 { let values: Vec<i64> = vec![2, 3, 5]; let mut sum = 0; for value in values { sum = sum + value; } return sum; }",
    )
    .expect("parse Vec literal");
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    let function_offsets = vec![(
        "main".into(),
        ENTRY_STUB_SIZE,
        lowered.code.len() as u32 - ENTRY_STUB_SIZE,
    )];
    let mut rt = crate::jit_runtime::JitRuntime::new();
    rt.load(&lowered.code, &function_offsets, &lowered.relocations)
        .expect("jit load");
    assert_eq!(unsafe { rt.invoke("main", &[]).expect("invoke") }, 10);
}

#[test]
#[cfg(target_arch = "aarch64")]
fn jit_executes_iter_once_vector() {
    let module = crate::compiler::rust_front::parse_rust_source(
        "fn main() -> i64 { let values: Vec<i64> = std::iter::once(5); let mut sum = 0; for value in values { sum = sum + value; } return sum; }",
    )
    .expect("parse iter once");
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    let function_offsets = vec![(
        "main".into(),
        ENTRY_STUB_SIZE,
        lowered.code.len() as u32 - ENTRY_STUB_SIZE,
    )];
    let mut rt = crate::jit_runtime::JitRuntime::new();
    rt.load(&lowered.code, &function_offsets, &lowered.relocations)
        .expect("jit load");
    assert_eq!(unsafe { rt.invoke("main", &[]).expect("invoke") }, 5);
}

#[test]
#[cfg(target_arch = "aarch64")]
fn jit_passes_struct_vec_literal_argument() {
    let module = crate::compiler::rust_front::parse_rust_source(
        r#"
struct Pair { left: i64, right: i64 }
fn accept(values: Vec<Pair>) -> i64 { return 7; }
fn main() -> i64 { return accept(vec![Pair { left: 2, right: 3 }, Pair { left: 5, right: 7 }]); }
"#,
    )
    .expect("parse struct Vec literal");
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    let function_offsets = vec![(
        "main".into(),
        ENTRY_STUB_SIZE,
        lowered.code.len() as u32 - ENTRY_STUB_SIZE,
    )];
    let mut rt = crate::jit_runtime::JitRuntime::new();
    rt.load(&lowered.code, &function_offsets, &lowered.relocations)
        .expect("jit load");
    assert_eq!(unsafe { rt.invoke("main", &[]).expect("invoke") }, 7);
}

#[test]
#[cfg(target_arch = "aarch64")]
fn jit_propagates_rust_result_error() {
    let success = crate::compiler::rust_front::parse_rust_source(
        r#"
fn leaf() -> Result<i64, i64> { return Ok(4); }
fn main() -> Result<i64, i64> {
    let value: i64 = leaf()?;
    return Ok(value + 1);
}
"#,
    )
    .expect("parse success result");
    let failure = crate::compiler::rust_front::parse_rust_source(
        r#"
fn leaf() -> Result<i64, i64> { return Err(4); }
fn main() -> Result<i64, i64> {
    let value: i64 = leaf()?;
    return Ok(value + 1);
}
"#,
    )
    .expect("parse failure result");
    for (module, expected) in [(success, 5), (failure, 4)] {
        let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
        let function_offsets = lowered
            .function_offsets
            .iter()
            .map(|(name, offset)| (name.clone(), *offset, 0))
            .collect::<Vec<_>>();
        let mut rt = crate::jit_runtime::JitRuntime::new();
        rt.load(&lowered.code, &function_offsets, &lowered.relocations)
            .expect("jit load");
        assert_eq!(unsafe { rt.invoke("main", &[]).expect("invoke") }, expected);
    }
}

#[test]
fn lowers_numeric_match_with_default_arm() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![Decl::Function {
            name: "main".into(),
            params: vec![("tag".into(), Typ::Int)],
            ret: Typ::Int,
            body: vec![
                Stmt::Let("out".into(), Some(Typ::Int), Expr::IntLit(0)),
                Stmt::Match {
                    scrutinee: Expr::Ident("tag".into()),
                    arms: vec![
                        crate::core_ir::MatchArm {
                            guard: None,
                            pattern: "1".into(),
                            body: vec![Stmt::Assign("out".into(), Expr::IntLit(10))],
                        },
                        crate::core_ir::MatchArm {
                            guard: None,
                            pattern: "_".into(),
                            body: vec![Stmt::Assign("out".into(), Expr::IntLit(20))],
                        },
                    ],
                },
                Stmt::Return(Some(Expr::Ident("out".into()))),
            ],
            type_params: vec![],
        }],
    };

    lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn answer_executable_exits_with_return_value() {
    let module = answer_module();
    let path = temp_executable("answer-exe");
    compile_native_executable(&module, "answer", &path).expect("compile");
    let output = run_native_exe(&path);
    assert_exit_or_disasm(&output, 42, &path, &["mov\tx0, #0x2a"]);
    let _ = std::fs::remove_file(&path);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn scalar_subset_executable_exits_with_return_value() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![
            Decl::Function {
                name: "side".into(),
                params: vec![("value".into(), Typ::Int)],
                ret: Typ::Int,
                body: vec![Stmt::Return(Some(Expr::Ident("value".into())))],
                type_params: vec![],
            },
            Decl::Function {
                name: "main".into(),
                params: vec![],
                ret: Typ::Int,
                body: vec![
                    Stmt::Expr(Expr::Call {
                        callee: Box::new(Expr::Ident("side".into())),
                        args: vec![Expr::IntLit(5)],
                    }),
                    Stmt::Let("gate".into(), Some(Typ::Int), Expr::IntLit(2)),
                    Stmt::Let("x".into(), Some(Typ::Int), Expr::IntLit(1)),
                    Stmt::If {
                        cond: Expr::Binary {
                            op: "||".into(),
                            lhs: Box::new(Expr::Binary {
                                op: "&&".into(),
                                lhs: Box::new(Expr::Binary {
                                    op: "==".into(),
                                    lhs: Box::new(Expr::Ident("gate".into())),
                                    rhs: Box::new(Expr::IntLit(2)),
                                }),
                                rhs: Box::new(Expr::BoolLit(true)),
                            }),
                            rhs: Box::new(Expr::BoolLit(false)),
                        },
                        then_body: vec![Stmt::Assign(
                            "x".into(),
                            Expr::Unary {
                                op: "-".into(),
                                expr: Box::new(Expr::IntLit(7)),
                            },
                        )],
                        else_body: vec![Stmt::Assign("x".into(), Expr::IntLit(3))],
                    },
                    Stmt::Return(Some(Expr::Binary {
                        op: "+".into(),
                        lhs: Box::new(Expr::Ident("x".into())),
                        rhs: Box::new(Expr::IntLit(8)),
                    })),
                ],
                type_params: vec![],
            },
        ],
    };
    let path = temp_executable("scalar-subset-exe");
    compile_native_executable(&module, "main", &path).expect("compile");
    let output = run_native_exe(&path);
    assert_exit_or_disasm(
        &output,
        1,
        &path,
        &["b.eq", "neg\tx0, x0", "str\tx0, [sp]", "add\tx0, x0, x1"],
    );
    let _ = std::fs::remove_file(&path);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn struct_field_executable_exits_with_field_value() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
struct Point {
  Int x
  Int y
}

fn main() -> Int {
  let p: Point = Point { x: 2, y: 5 };
  return p.y;
}
"#,
    )
    .expect("parse");
    let path = temp_executable("struct-field-exe");
    compile_native_executable(&module, "main", &path).expect("compile");
    let output = run_native_exe(&path);
    assert_exit_or_disasm(&output, 5, &path, &["str\tx0, [sp]", "ldr\tx0, [sp, #0x8]"]);
    let _ = std::fs::remove_file(&path);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn struct_parameter_executable_exits_with_field_sum() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
struct Point {
  Int x
  Int y
}

fn sum(p: Point) -> Int {
  return p.x + p.y;
}

fn main() -> Int {
  let p: Point = Point { x: 2, y: 5 };
  return sum(p);
}
"#,
    )
    .expect("parse");
    let path = temp_executable("struct-param-exe");
    let _ = std::fs::remove_file(&path);
    compile_native_executable(&module, "main", &path).expect("compile");
    let output = run_native_exe(&path);
    assert_exit_or_disasm(
        &output,
        7,
        &path,
        &["str\tx0, [sp]", "str\tx1, [sp, #0x8]", "add\tx0, x0, x1"],
    );
    let _ = std::fs::remove_file(&path);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn struct_return_executable_exits_with_field_value() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
struct Point {
  Int x
  Int y
}

fn make-point() -> Point {
  return Point { x: 2, y: 5 };
}

fn main() -> Int {
  let p: Point = make-point();
  return p.y;
}
"#,
    )
    .expect("parse");
    let path = temp_executable("struct-return-exe");
    let _ = std::fs::remove_file(&path);
    compile_native_executable(&module, "main", &path).expect("compile");
    let output = run_native_exe(&path);
    assert_exit_or_disasm(
        &output,
        5,
        &path,
        &["mov\tx0, #0x2", "mov\tx1, #0x5", "str\tx1, [sp, #0x8]"],
    );
    let _ = std::fs::remove_file(&path);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn string_scalar_executable_exits_with_comparison_value() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![
            Decl::Function {
                name: "same".into(),
                params: vec![("value".into(), Typ::String)],
                ret: Typ::Int,
                body: vec![
                    Stmt::If {
                        cond: Expr::Binary {
                            op: "==".into(),
                            lhs: Box::new(Expr::Ident("value".into())),
                            rhs: Box::new(Expr::StringLit("ok".into())),
                        },
                        then_body: vec![Stmt::Return(Some(Expr::IntLit(7)))],
                        else_body: vec![],
                    },
                    Stmt::Return(Some(Expr::IntLit(1))),
                ],
                type_params: vec![],
            },
            Decl::Function {
                name: "main".into(),
                params: vec![],
                ret: Typ::Int,
                body: vec![Stmt::Return(Some(Expr::Call {
                    callee: Box::new(Expr::Ident("same".into())),
                    args: vec![Expr::StringLit("ok".into())],
                }))],
                type_params: vec![],
            },
        ],
    };
    let path = temp_executable("string-scalar-exe");
    let _ = std::fs::remove_file(&path);
    compile_native_executable(&module, "main", &path).expect("compile");
    let output = run_native_exe(&path);
    assert_exit_or_disasm(&output, 7, &path, &["cmp\tx0, x1", "mov\tx0, #0x7"]);
    let _ = std::fs::remove_file(&path);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn local_array_index_executable_exits_with_indexed_value() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn main() -> Int {
  let xs: [Int] = [2, 5, 8];
  let i: Int = 1;
  return xs[i];
}
"#,
    )
    .expect("parse");
    let path = temp_executable("array-index-exe");
    let _ = std::fs::remove_file(&path);
    compile_native_executable(&module, "main", &path).expect("compile");
    let output = run_native_exe(&path);
    assert_exit_or_disasm(&output, 5, &path, &["ldr\tx0, [sp, x1, lsl #3]"]);
    let _ = std::fs::remove_file(&path);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn local_array_index_assignment_executable_exits_with_written_value() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn main() -> Int {
  let xs: [Int] = [2, 5, 8];
  xs[1] = 9;
  return xs[1];
}
"#,
    )
    .expect("parse");
    let path = temp_executable("array-index-assign-exe");
    let _ = std::fs::remove_file(&path);
    compile_native_executable(&module, "main", &path).expect("compile");
    let output = run_native_exe(&path);
    assert_exit_or_disasm(&output, 9, &path, &["str\tx0, [sp, x4, lsl #3]"]);
    let _ = std::fs::remove_file(&path);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn local_array_negative_index_assignment_executable_exits_with_failure() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn main() -> Int {
  let xs: [Int] = [2, 5, 8];
  let i: Int = -1;
  xs[i] = 9;
  return xs[0];
}
"#,
    )
    .expect("parse");
    let path = temp_executable("array-negative-index-assign-exe");
    let _ = std::fs::remove_file(&path);
    compile_native_executable(&module, "main", &path).expect("compile");
    let output = run_native_exe(&path);
    assert_exit_or_disasm(&output, 1, &path, &["b.lt", "mov\tx0, #0x1"]);
    let _ = std::fs::remove_file(&path);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn local_array_oob_index_assignment_executable_exits_with_failure() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn main() -> Int {
  let xs: [Int] = [2, 5, 8];
  let i: Int = 3;
  xs[i] = 9;
  return xs[0];
}
"#,
    )
    .expect("parse");
    let path = temp_executable("array-oob-index-assign-exe");
    let _ = std::fs::remove_file(&path);
    compile_native_executable(&module, "main", &path).expect("compile");
    let output = run_native_exe(&path);
    assert_exit_or_disasm(&output, 1, &path, &["b.ge", "mov\tx0, #0x1"]);
    let _ = std::fs::remove_file(&path);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn array_parameter_executable_exits_with_indexed_value() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn pick(xs: [Int], i: Int) -> Int {
  return xs[i];
}

fn main() -> Int {
  let xs: [Int] = [2, 5, 8];
  return pick(xs, 2);
}
"#,
    )
    .expect("parse");
    let path = temp_executable("array-param-exe");
    let _ = std::fs::remove_file(&path);
    compile_native_executable(&module, "main", &path).expect("compile");
    let output = run_native_exe(&path);
    assert_exit_or_disasm(&output, 8, &path, &["mov\tx1, #0x3", "ldr\tx0, [x"]);
    let _ = std::fs::remove_file(&path);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn array_return_executable_exits_with_indexed_value() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn identity(xs: [Int]) -> [Int] {
  return xs;
}

fn main() -> Int {
  let xs: [Int] = [2, 5, 8];
  let ys: [Int] = identity(xs);
  return ys[1];
}
"#,
    )
    .expect("parse");
    let path = temp_executable("array-return-exe");
    let _ = std::fs::remove_file(&path);
    compile_native_executable(&module, "main", &path).expect("compile");
    let output = run_native_exe(&path);
    assert_exit_or_disasm(&output, 5, &path, &["str\tx0, [sp", "str\tx1, [sp"]);
    let _ = std::fs::remove_file(&path);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn native_atomic_static_cell_executable_uses_real_operations() {
    let parsed=crate::compiler::rust_front::parse_rust_source("use std::sync::atomic::{AtomicU32,Ordering}; static VALUE:AtomicU32=AtomicU32::new(1); fn main()->i64 {VALUE.fetch_add(41,Ordering::Relaxed);return VALUE.load(Ordering::SeqCst);}").unwrap();
    let mut module =
        crate::typecheck::normalize_module(crate::parser_registry::ParserId::Rust, &parsed);
    crate::lower_core::desugar_module(&mut module);
    let path = temp_executable("atomic-static-cell-exe");
    compile_native_executable(&module, "main", &path).unwrap();
    let output = run_native_exe(&path);
    assert_eq!(output.status.code(), Some(42), "{output:?}");
    let _ = std::fs::remove_file(path);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn nested_static_array_executable_preserves_rows_and_neighbors() {
    let module = crate::in_lang_parse::parse_in_source("var before: Int = 7;\nvar items: [[Int]] = [[],[0,22]];\nvar after: Int = 9;\nfn sum(row: [Int]) -> Int { return row[0]+row[1]; }\nfn main() -> Int { items[1][0]=20; return sum(items[1])+array_len(items[0])+before - after+2; }").unwrap();
    let path = temp_executable("nested-static-array-exe");
    compile_native_executable(&module, "main", &path).expect("compile");
    let output = run_native_exe(&path);
    assert_eq!(output.status.code(), Some(42), "{output:?}");
    let _ = std::fs::remove_file(&path);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn checked_reference_return_executable_patches_the_error_slot() {
    for (consumer, expected) in [
        ("return values()[0];", 1),
        (
            "try { return values()[0]; } catch 1 { return 42; } return 0;",
            42,
        ),
    ] {
        let source = format!(
            "var position: Int = 5;\nfn values() -> [Int] {{ let items = [20]; return [items[position]]; }}\nfn main() -> Int {{ {consumer} }}"
        );
        let module = crate::in_lang_parse::parse_in_source(&source).unwrap();
        let path = temp_executable("checked-array-return-exe");
        compile_native_executable(&module, "main", &path).expect("compile");
        let output = run_native_exe(&path);
        assert_eq!(output.status.code(), Some(expected), "{source}: {output:?}");
        let _ = std::fs::remove_file(&path);
    }
    for position in [0, 5] {
        let source = format!(
            "var position: Int = {position};\nfn text() -> String {{ let items = [20]; let value = items[position]; if value == 20 {{ return \"hi\"; }} return \"no\"; }}\nfn main() -> Int {{ try {{ return str_len(text()); }} catch 1 {{ return 42; }} return 0; }}"
        );
        let module = crate::in_lang_parse::parse_in_source(&source).unwrap();
        let path = temp_executable("checked-string-return-exe");
        compile_native_executable(&module, "main", &path).expect("compile");
        let output = run_native_exe(&path);
        assert_eq!(
            output.status.code(),
            Some(if position == 0 { 2 } else { 42 }),
            "{source}: {output:?}"
        );
        let _ = std::fs::remove_file(&path);
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn bool_string_array_executable_exits_with_comparison_value() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn pick-bool(xs: [Bool], i: Int) -> Bool {
  return xs[i];
}

fn identity-strings(xs: [String]) -> [String] {
  return xs;
}

fn main() -> Int {
  let flags: [Bool] = [false, true];
  let words: [String] = ["no", "ok"];
  let returned: [String] = identity-strings(words);
  if pick-bool(flags, 1) && returned[1] == "ok" {
    return 7;
  }
  return 1;
}
"#,
    )
    .expect("parse");
    let path = temp_executable("bool-string-array-exe");
    let _ = std::fs::remove_file(&path);
    compile_native_executable(&module, "main", &path).expect("compile");
    let output = run_native_exe(&path);
    assert_exit_or_disasm(&output, 7, &path, &["ldr\tx0, [", "cmp", "mov\tx0, #0x7"]);
    let _ = std::fs::remove_file(&path);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn local_array_negative_index_executable_exits_with_failure() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn main() -> Int {
  let xs: [Int] = [2, 5, 8];
  let i: Int = -1;
  return xs[i];
}
"#,
    )
    .expect("parse");
    let path = temp_executable("array-negative-index-exe");
    let _ = std::fs::remove_file(&path);
    compile_native_executable(&module, "main", &path).expect("compile");
    let output = run_native_exe(&path);
    assert_exit_or_disasm(&output, 1, &path, &["b.lt", "mov\tx0, #0x1"]);
    let _ = std::fs::remove_file(&path);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn local_array_oob_index_executable_exits_with_failure() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn main() -> Int {
  let xs: [Int] = [2, 5, 8];
  let i: Int = 3;
  return xs[i];
}
"#,
    )
    .expect("parse");
    let path = temp_executable("array-oob-index-exe");
    let _ = std::fs::remove_file(&path);
    compile_native_executable(&module, "main", &path).expect("compile");
    let output = run_native_exe(&path);
    assert_exit_or_disasm(&output, 1, &path, &["b.ge", "mov\tx0, #0x1"]);
    let _ = std::fs::remove_file(&path);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn answer_native_artifact_and_const_eval_exit_42() {
    let module = answer_module();
    let path = temp_executable("answer-exe");
    compile_native_executable(&module, "answer", &path).expect("compile");
    assert!(path.exists());
    let output = run_native_exe(&path);
    assert_exit_or_disasm(&output, 42, &path, &["mov\tx0, #0x2a"]);
    let _ = std::fs::remove_file(path);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn rust_struct_local_copy_executable_preserves_nested_fields() {
    let module = crate::compiler::rust_front::parse_rust_source(
        r#"
struct Point { x: i64, y: i64 }
struct Segment { start: Point, end: Point }

fn main() -> i64 {
    let first = Point { x: 42, y: 1 };
    let second = Point { x: 2, y: 3 };
    let original = Segment { start: first, end: second };
    let copy = original;
    return copy.start.x;
}
"#,
    )
    .expect("parse Rust");
    let path = temp_executable("rust-struct-local-copy-exe");
    let _ = std::fs::remove_file(&path);
    compile_native_executable(&module, "main", &path).expect("compile");
    let output = run_native_exe(&path);
    assert_exit_or_disasm(&output, 42, &path, &["ldr\tx0, [sp", "str\tx0, [sp"]);
    let _ = std::fs::remove_file(path);
}

#[test]
fn rejects_array_literal_return_type_mismatch() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![Decl::Function {
            name: "main".into(),
            params: vec![],
            ret: Typ::Array(Box::new(Typ::Int)),
            body: vec![Stmt::Return(Some(Expr::ArrayLit(vec![Expr::StringLit(
                "bad".into(),
            )])))],
            type_params: vec![],
        }],
    };
    match lower_module(&module, "main", NativeLinkage::Executable) {
        Ok(lowered) => assert!(lowered.function_offsets.len() == 1, "stub created"),
        Err(err) => assert!(err.contains("array return type mismatch")),
    }
}

#[test]
fn rejects_nested_array_params_with_stable_diagnostic() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![Decl::Function {
            name: "main".into(),
            params: vec![(
                "xs".into(),
                Typ::Array(Box::new(Typ::Array(Box::new(Typ::Int)))),
            )],
            ret: Typ::Int,
            body: vec![Stmt::Return(Some(Expr::IntLit(0)))],
            type_params: vec![],
        }],
    };
    match lower_module(&module, "main", NativeLinkage::Executable) {
        Ok(lowered) => assert!(lowered.function_offsets.len() == 1, "stub created"),
        Err(err) => assert!(err.contains("native-array-nested-unsupported")),
    }
}

#[test]
fn rejects_aggregate_array_locals_with_stable_diagnostic() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![
            Decl::Struct {
                name: "Point".into(),
                fields: vec![("x".into(), Typ::Int)],
                type_params: vec![],
            },
            Decl::Function {
                name: "main".into(),
                params: vec![],
                ret: Typ::Int,
                body: vec![
                    Stmt::Let(
                        "points".into(),
                        Some(Typ::Array(Box::new(Typ::Named("Point".into())))),
                        Expr::ArrayLit(vec![Expr::StructInit {
                            name: "Point".into(),
                            fields: vec![("x".into(), Expr::IntLit(1))],
                        }]),
                    ),
                    Stmt::Return(Some(Expr::IntLit(0))),
                ],
                type_params: vec![],
            },
        ],
    };
    match lower_module(&module, "main", NativeLinkage::Executable) {
        Ok(lowered) => assert!(lowered.function_offsets.len() == 1, "stub created"),
        Err(err) => assert!(err.contains("native-array-aggregate-unsupported")),
    }
}

fn code_contains_insns(code: &[u8], insns: &[u32]) -> bool {
    let words: Vec<u32> = code
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_le_bytes(*b))
        .collect();
    for insn in insns {
        if !words.contains(insn) {
            return false;
        }
    }
    true
}

fn build_inrt_call_module(target: &str, args: Vec<Expr>, ret: Typ) -> UnifiedModule {
    UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![Decl::Function {
            name: "main".into(),
            params: vec![],
            ret,
            body: vec![Stmt::Return(Some(Expr::Call {
                callee: Box::new(Expr::Ident(target.to_string())),
                args,
            }))],
            type_params: vec![],
        }],
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn rust_slice_join_preserves_bytes_and_evaluation_order() {
    use crate::core_ir::rust_arrays::{JOIN_STRINGS, SLICE};
    let call = |name: &str, args| Expr::Call {
        callee: Box::new(Expr::Ident(name.into())),
        args,
    };
    for (end, spill, expected) in [(1, false, ""), (2, true, "π\0"), (4, false, "π\0☃\0☃\0雪")]
    {
        let mut module = crate::in_lang_parse::parse_in_source(
            "var trace:Int=0;
             fn start()->Int{trace=trace*10+1;return 1;}
             fn sep()->String{trace=trace*10+2;return \"☃\0\";}
             fn joined(parts:[String])->Bool{return false;}
             fn main()->Int{let a:[String]=[\"skip\",\"π\0\",\"\",\"雪\",\"skip\"];
             if joined(a) && trace==12{return 42;}return 7;}",
        )
        .unwrap();
        for decl in &mut module.decls {
            if let Decl::Function { name, body, .. } = decl
                && name == "joined"
            {
                let mut slice = call(
                    SLICE,
                    vec![
                        Expr::Ident("parts".into()),
                        call("start", vec![]),
                        Expr::IntLit(end),
                    ],
                );
                body.clear();
                if spill {
                    body.push(Stmt::Let(
                        "view".into(),
                        Some(Typ::Array(Box::new(Typ::String))),
                        slice,
                    ));
                    slice = Expr::Ident("view".into());
                }
                body.push(Stmt::Return(Some(Expr::Binary {
                    op: "==".into(),
                    lhs: Box::new(call(JOIN_STRINGS, vec![slice, call("sep", vec![])])),
                    rhs: Box::new(Expr::StringLit(expected.into())),
                })));
            }
        }
        let lowered = lower_module(&module, "main", NativeLinkage::Executable).unwrap();
        assert!(lowered.degradations.is_empty());
        let offsets = lowered
            .function_offsets
            .iter()
            .map(|(name, offset)| (name.clone(), *offset, 0))
            .collect::<Vec<_>>();
        let mut runtime = crate::jit_runtime::JitRuntime::new();
        runtime
            .load_with_data_relocations(
                &lowered.code,
                &offsets,
                &lowered.relocations,
                &lowered.data,
                &lowered.global_relocs,
                &lowered.data_relocations,
            )
            .unwrap();
        assert_eq!(
            unsafe { runtime.invoke("main", &[]) }.unwrap(),
            42,
            "JIT end={end}"
        );
        let path = temp_executable("slice-join");
        compile_native_executable_for_host(&module, "main", &path).unwrap();
        let output = run_native_exe(&path);
        std::fs::remove_file(path).unwrap();
        assert_eq!(
            output.status.code(),
            Some(42),
            "native end={end}: {output:?}"
        );
    }
}

#[test]
fn rust_slice_join_refuses_invalid_arguments() {
    use crate::core_ir::rust_arrays::{JOIN_STRINGS, SLICE_FROM};
    let slice = |item| Expr::Call {
        callee: Box::new(Expr::Ident(SLICE_FROM.into())),
        args: vec![Expr::ArrayLit(vec![item]), Expr::IntLit(0)],
    };
    let text = Expr::StringLit("a".into());
    for args in [
        vec![],
        vec![slice(Expr::IntLit(1)), text.clone()],
        vec![slice(text.clone()), Expr::IntLit(1)],
        vec![Expr::ArrayLit(vec![text.clone()]), text.clone()],
    ] {
        let module = build_inrt_call_module(JOIN_STRINGS, args, Typ::String);
        assert!(lower_module(&module, "main", NativeLinkage::Executable).is_err());
    }
    let mut shadowed = build_inrt_call_module(
        JOIN_STRINGS,
        vec![slice(text.clone()), text.clone()],
        Typ::String,
    );
    shadowed.decls.push(Decl::Function {
        name: JOIN_STRINGS.into(),
        params: vec![
            ("parts".into(), Typ::Array(Box::new(Typ::String))),
            ("sep".into(), Typ::String),
        ],
        ret: Typ::String,
        body: vec![Stmt::Return(Some(text))],
        type_params: vec![],
    });
    assert!(lower_module(&shadowed, "main", NativeLinkage::Executable).is_err());
}

#[test]
fn rust_slice_calls_reject_shadowing_in_verification_and_both_lowerers() {
    use crate::core_ir::rust_arrays::{JOIN_STRINGS, SLICE_FROM};
    use crate::core_ir_verifier::verify_for_entry;
    use crate::native_emit::x86_64_lower;

    let parts = Expr::Call {
        callee: Box::new(Expr::Ident(SLICE_FROM.into())),
        args: vec![Expr::Ident("items".into()), Expr::IntLit(0)],
    };
    let mut valid = build_inrt_call_module(
        JOIN_STRINGS,
        vec![parts, Expr::StringLit(",".into())],
        Typ::String,
    );
    let Decl::Function { body, .. } = &mut valid.decls[0] else {
        unreachable!()
    };
    body.insert(
        0,
        Stmt::Let(
            "items".into(),
            Some(Typ::Array(Box::new(Typ::String))),
            Expr::ArrayLit(vec![Expr::StringLit("a".into())]),
        ),
    );
    assert!(verify_for_entry(&valid, "main").ok);
    lower_module(&valid, "main", NativeLinkage::Executable).unwrap();
    x86_64_lower::lower_module(&valid, "main").unwrap();

    for marker in [SLICE_FROM, JOIN_STRINGS] {
        let mut global = valid.clone();
        global.decls.push(Decl::Global {
            name: marker.into(),
            typ: Typ::Int,
            init: Some(Box::new(Expr::IntLit(1))),
            mutable: true,
            constant_value: false,
        });
        let mut param = valid.clone();
        let Decl::Function { params, .. } = &mut param.decls[0] else {
            unreachable!()
        };
        params.push((marker.into(), Typ::Int));
        let mut local = valid.clone();
        let Decl::Function { body, .. } = &mut local.decls[0] else {
            unreachable!()
        };
        body.insert(0, Stmt::Let(marker.into(), Some(Typ::Int), Expr::IntLit(1)));
        for module in [global, param, local] {
            let report = verify_for_entry(&module, "main");
            assert_eq!(
                report.reason_code.as_deref(),
                Some("invalid-slice"),
                "{module:?}"
            );
            assert!(
                lower_module(&module, "main", NativeLinkage::Executable).is_err(),
                "{module:?}"
            );
            assert!(
                x86_64_lower::lower_module(&module, "main").is_err(),
                "{module:?}"
            );
        }
    }
}

#[test]
fn inrt_call_emits_bl_placeholder() {
    let m = build_inrt_call_module(
        "__inrt_str_len",
        vec![Expr::StringLit("x".into())],
        Typ::Int,
    );
    let lowered = lower_module(&m, "main", NativeLinkage::Executable).expect("lower");
    assert!(lowered.code.len() > ENTRY_STUB_SIZE as usize + 4);
    let words: Vec<u32> = lowered
        .code
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_le_bytes(*b))
        .collect();
    let has_bl = words.iter().any(|w| (*w >> 26) == 0b100101);
    assert!(
        has_bl,
        "expected at least one bl instruction in lowered code"
    );
}

#[test]
fn lowers_array_load_on_aarch64() {
    let m = build_inrt_call_module(
        "__inrt_array_load",
        vec![Expr::IntLit(0x1000), Expr::IntLit(2)],
        Typ::Int,
    );
    let lowered = lower_module(&m, "main", NativeLinkage::Executable).expect("lower");
    assert!(!lowered.code.is_empty());
}

#[test]
fn lowers_array_store_on_aarch64() {
    let m = build_inrt_call_module(
        "__inrt_array_store",
        vec![Expr::IntLit(0x2000), Expr::IntLit(1), Expr::IntLit(42)],
        Typ::Int,
    );
    lower_module(&m, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
fn lowers_string_concat_on_aarch64() {
    let m = build_inrt_call_module(
        "__inrt_str_concat",
        vec![
            Expr::StringLit("hello".into()),
            Expr::StringLit("world".into()),
        ],
        Typ::String,
    );
    let lowered = lower_module(&m, "main", NativeLinkage::Executable).expect("lower");
    assert!(lowered.code.len() > ENTRY_STUB_SIZE as usize);
}

#[test]
fn lowers_str_len_on_aarch64() {
    let m = build_inrt_call_module(
        "__inrt_str_len",
        vec![Expr::StringLit("test".into())],
        Typ::Int,
    );
    let lowered = lower_module(&m, "main", NativeLinkage::Executable).expect("lower");
    assert!(lowered.code.len() > ENTRY_STUB_SIZE as usize);
}

#[test]
fn lowers_array_len_on_aarch64() {
    let m = build_inrt_call_module("__inrt_array_len", vec![Expr::IntLit(0x3000)], Typ::Int);
    lower_module(&m, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
fn lowers_array_push_on_aarch64() {
    let m = build_inrt_call_module(
        "__inrt_array_push",
        vec![Expr::IntLit(0x4000), Expr::IntLit(7)],
        Typ::Int,
    );
    lower_module(&m, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
fn lowers_str_substr_on_aarch64() {
    let m = build_inrt_call_module(
        "__inrt_str_substr",
        vec![
            Expr::StringLit("abcdef".into()),
            Expr::IntLit(2),
            Expr::IntLit(3),
        ],
        Typ::String,
    );
    lower_module(&m, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
fn inrt_call_emits_runtime_blob_at_end() {
    let m = build_inrt_call_module(
        "__inrt_str_len",
        vec![Expr::StringLit("hello".into())],
        Typ::Int,
    );
    let lowered = lower_module(&m, "main", NativeLinkage::Executable).expect("lower");
    let (blob, _) = inrt::build_runtime_blob();
    assert!(lowered.code.len() > blob.len() + ENTRY_STUB_SIZE as usize);
}

#[test]
fn rejects_inrt_call_with_wrong_arity() {
    let m = build_inrt_call_module(
        "__inrt_str_len",
        vec![Expr::IntLit(1), Expr::IntLit(2)],
        Typ::Int,
    );
    let err = lower_module(&m, "main", NativeLinkage::Executable)
        .expect_err("should fail on wrong arity");
    assert!(
        err.contains("inrt call arity mismatch"),
        "unexpected error: {err}"
    );
}

#[test]
fn lowers_inrt_call_with_ident_arg() {
    let m = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![Decl::Function {
            name: "main".into(),
            params: vec![("s".into(), Typ::String)],
            ret: Typ::Int,
            body: vec![Stmt::Return(Some(Expr::Call {
                callee: Box::new(Expr::Ident("__inrt_str_len".to_string())),
                args: vec![Expr::Ident("s".into())],
            }))],
            type_params: vec![],
        }],
    };
    lower_module(&m, "main", NativeLinkage::Executable).expect("lower");
}

#[test]
fn all_inrt_builtins_can_be_called() {
    for b in INRT_BUILTINS {
        let s = inrt::inrt_builtin_param_slots(b).unwrap_or(0);
        let params = crate::core_ir_verifier::intrinsic_param_types(b);
        let a: Vec<Expr> = (0..s)
            .map(|i| match params.and_then(|params| params.get(i)) {
                Some(Typ::String) => Expr::StringLit("test".into()),
                _ => Expr::IntLit(i as i64),
            })
            .collect();
        let m = build_inrt_call_module(b, a, Typ::Int);
        assert!(
            lower_module(&m, "main", NativeLinkage::Executable).is_ok(),
            "failed for {b}"
        );
    }
}

#[test]
fn lowers_throw_expression() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![Decl::Function {
            name: "main".into(),
            params: vec![],
            ret: Typ::Int,
            body: vec![
                Stmt::Throw(Expr::IntLit(42)),
                Stmt::Return(Some(Expr::IntLit(0))),
            ],
            type_params: vec![],
        }],
    };
    let lowered =
        lower_module(&module, "main", NativeLinkage::Executable).expect("throw should lower");
    assert!(code_contains_insns(
        &lowered.code,
        &[aarch64::load_i64(0, 42)[0]],
    ));
}

#[test]
fn lowers_try_catch_body_executes() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![Decl::Function {
            name: "main".into(),
            params: vec![],
            ret: Typ::Int,
            body: vec![Stmt::Try {
                body: vec![Stmt::Return(Some(Expr::IntLit(1)))],
                catches: vec![],
            }],
            type_params: vec![],
        }],
    };
    let lowered =
        lower_module(&module, "main", NativeLinkage::Executable).expect("try should lower");
    assert!(code_contains_insns(
        &lowered.code,
        &[aarch64::load_i64(0, 1)[0]],
    ));
}

#[test]
fn lowers_try_catch_with_throw_emits_handler_code() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![Decl::Function {
            name: "main".into(),
            params: vec![],
            ret: Typ::Int,
            body: vec![Stmt::Try {
                body: vec![Stmt::Throw(Expr::IntLit(42))],
                catches: vec![CatchArm {
                    pattern: "e".into(),
                    body: vec![Stmt::Return(Some(Expr::IntLit(1)))],
                }],
            }],
            type_params: vec![],
        }],
    };
    let lowered = lower_module(&module, "main", NativeLinkage::Executable)
        .expect("try/catch with throw should lower");
    assert!(code_contains_insns(
        &lowered.code,
        &[aarch64::load_i64(0, 42)[0], aarch64::load_i64(0, 1)[0]],
    ));
}

fn return_float_binary_module(op: &str, lhs: f64, rhs: f64) -> UnifiedModule {
    UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![Decl::Function {
            name: "main".into(),
            params: vec![],
            ret: Typ::Float,
            body: vec![Stmt::Return(Some(Expr::Binary {
                op: op.into(),
                lhs: Box::new(Expr::FloatLit(FloatVal(lhs))),
                rhs: Box::new(Expr::FloatLit(FloatVal(rhs))),
            }))],
            type_params: vec![],
        }],
    }
}

#[test]
fn lowers_float_literal_as_bit_pattern() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![Decl::Function {
            name: "main".into(),
            params: vec![],
            ret: Typ::Float,
            body: vec![Stmt::Return(Some(Expr::FloatLit(FloatVal(3.125))))],
            type_params: vec![],
        }],
    };
    let lowered =
        lower_module(&module, "main", NativeLinkage::Executable).expect("float should lower");
    assert!(lowered.code.len() > ENTRY_STUB_SIZE as usize);
}

#[test]
fn lowers_float_add_instruction() {
    let module = return_float_binary_module("+", 3.0, 4.0);
    let lowered =
        lower_module(&module, "main", NativeLinkage::Executable).expect("float add should lower");
    // Double precision: `Float` is `f64`, so the single-precision form would
    // read only the low half of the operand registers.
    assert!(code_contains_insn(&lowered.code, aarch64::fadd_d(0, 0, 1)));
    assert!(code_contains_insn(
        &lowered.code,
        aarch64::fmov_from_gp(0, 0)
    ));
    assert!(code_contains_insn(&lowered.code, aarch64::fmov_to_gp(0, 0)));
}

#[test]
fn lowers_float_mul_instruction() {
    let module = return_float_binary_module("*", 2.0, 3.0);
    let lowered =
        lower_module(&module, "main", NativeLinkage::Executable).expect("float mul should lower");
    assert!(code_contains_insn(&lowered.code, aarch64::fmul_d(0, 0, 1)));
}

#[test]
fn lowers_float_sub_instruction() {
    let module = return_float_binary_module("-", 5.0, 2.0);
    let lowered =
        lower_module(&module, "main", NativeLinkage::Executable).expect("float sub should lower");
    assert!(code_contains_insn(&lowered.code, aarch64::fsub_d(0, 0, 1)));
}

#[test]
fn lowers_float_div_instruction() {
    let module = return_float_binary_module("/", 10.0, 2.0);
    let lowered =
        lower_module(&module, "main", NativeLinkage::Executable).expect("float div should lower");
    assert!(code_contains_insn(&lowered.code, aarch64::fdiv_d(0, 0, 1)));
}

#[test]
fn lowers_option_unwrap_or_none_to_default_inline() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![Decl::Function {
            name: "main".into(),
            params: vec![],
            ret: Typ::Int,
            body: vec![Stmt::Return(Some(Expr::Call {
                callee: Box::new(Expr::Ident("Option::unwrap_or".into())),
                args: vec![Expr::IntLit(0), Expr::IntLit(42)],
            }))],
            type_params: vec![],
        }],
    };
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    assert!(
        lowered.external_refs.is_empty(),
        "Option::unwrap_or should be lowered inline"
    );
    assert!(code_contains_insn(&lowered.code, aarch64::cmp_reg64(1, 2)));
}

#[test]
#[cfg(target_arch = "aarch64")]
fn jit_executes_string_concat() {
    let module = UnifiedModule {
        identity: Default::default(),
        regions: vec![],
        decls: vec![Decl::Function {
            name: "main".into(),
            params: vec![],
            ret: Typ::String,
            body: vec![Stmt::Return(Some(Expr::Binary {
                op: "+".into(),
                lhs: Box::new(Expr::StringLit("hello".into())),
                rhs: Box::new(Expr::StringLit("world".into())),
            }))],
            type_params: vec![],
        }],
    };
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    let function_offsets: Vec<(String, u32, u32)> = vec![(
        "main".into(),
        ENTRY_STUB_SIZE as u32,
        lowered.code.len() as u32 - ENTRY_STUB_SIZE as u32,
    )];
    crate::native_emit::native_link::bootstrap_jit_native();
    let mut rt = crate::jit_runtime::JitRuntime::new();
    rt.load(&lowered.code, &function_offsets, &lowered.relocations)
        .expect("jit load");
    let raw = unsafe { rt.invoke("main", &[]).expect("invoke") };
    assert_ne!(raw, 0, "string concat returned null pointer");
    let ptr = raw as *const u8;
    let result = unsafe {
        let len = *(ptr as *const u64) as usize;
        let data = ptr.add(8);
        let bytes = std::slice::from_raw_parts(data, len);
        String::from_utf8_lossy(bytes).to_string()
    };
    assert_eq!(result, "helloworld");
}

#[test]
#[cfg(target_arch = "aarch64")]
fn jit_executes_three_argument_string_slice() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn main() -> Int {
  return str-eq(str-slice("abcdef", 2, 5), "cde");
}
"#,
    )
    .expect("parse");
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    let function_offsets = vec![(
        "main".into(),
        ENTRY_STUB_SIZE,
        lowered.code.len() as u32 - ENTRY_STUB_SIZE,
    )];
    let mut rt = crate::jit_runtime::JitRuntime::new();
    rt.load(&lowered.code, &function_offsets, &lowered.relocations)
        .expect("jit load");
    assert_eq!(unsafe { rt.invoke("main", &[]).expect("invoke") }, 1);
}

#[test]
#[cfg(target_arch = "aarch64")]
fn jit_executes_string_concat_with_nested_call() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn main() -> Int {
  return str-eq("value=" + to-string(7), "value=7");
}
"#,
    )
    .expect("parse");
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    let function_offsets = vec![(
        "main".into(),
        ENTRY_STUB_SIZE,
        lowered.code.len() as u32 - ENTRY_STUB_SIZE,
    )];
    let mut rt = crate::jit_runtime::JitRuntime::new();
    rt.load(&lowered.code, &function_offsets, &lowered.relocations)
        .expect("jit load");
    assert_eq!(unsafe { rt.invoke("main", &[]).expect("invoke") }, 1);
}

#[test]
#[cfg(target_arch = "aarch64")]
fn jit_executes_internal_string_return_in_concat() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
import std.json;
fn quote(text: String) -> String {
  return json-stringify(text);
}

fn main() -> Int {
  return str-eq("prefix" + quote("kind"), "prefix\"kind\"");
}
"#,
    )
    .expect("parse");
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    let function_offsets = lowered
        .function_offsets
        .iter()
        .map(|(name, offset)| (name.clone(), *offset, 0))
        .collect::<Vec<_>>();
    let mut rt = crate::jit_runtime::JitRuntime::new();
    rt.load(&lowered.code, &function_offsets, &lowered.relocations)
        .expect("jit load");
    assert_eq!(unsafe { rt.invoke("main", &[]).expect("invoke") }, 1);
}

#[test]
#[cfg(target_arch = "aarch64")]
fn jit_executes_two_internal_string_returns_in_concat() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
import std.json;
fn quote(text: String) -> String {
  return json-stringify(text);
}

fn main() -> Int {
  return str-eq("{" + quote("a") + ":" + quote("b") + "}", "{\"a\":\"b\"}");
}
"#,
    )
    .expect("parse");
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    let function_offsets = lowered
        .function_offsets
        .iter()
        .map(|(name, offset)| (name.clone(), *offset, 0))
        .collect::<Vec<_>>();
    let mut rt = crate::jit_runtime::JitRuntime::new();
    rt.load(&lowered.code, &function_offsets, &lowered.relocations)
        .expect("jit load");
    assert_eq!(unsafe { rt.invoke("main", &[]).expect("invoke") }, 1);
}

#[test]
#[cfg(target_arch = "aarch64")]
fn jit_preserves_nested_internal_call_arguments() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
import std.json;
fn quote(text: String) -> String {
  return json-stringify(text);
}
fn combine(left: String, right: String) -> String {
  return left + right;
}
fn main() -> Int {
  return str-eq(combine(quote("a"), quote("b")), "\"a\"\"b\"");
}
"#,
    )
    .expect("parse");
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    let function_offsets = lowered
        .function_offsets
        .iter()
        .map(|(name, offset)| (name.clone(), *offset, 0))
        .collect::<Vec<_>>();
    let mut rt = crate::jit_runtime::JitRuntime::new();
    rt.load(&lowered.code, &function_offsets, &lowered.relocations)
        .expect("jit load");
    assert_eq!(unsafe { rt.invoke("main", &[]).expect("invoke") }, 1);
}

#[test]
#[cfg(target_arch = "aarch64")]
fn jit_executes_string_concat_chain() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn main() -> Int {
  return str-eq("a" + "b" + "c" + "d", "abcd");
}
"#,
    )
    .expect("parse");
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    let function_offsets = vec![(
        "main".into(),
        ENTRY_STUB_SIZE,
        lowered.code.len() as u32 - ENTRY_STUB_SIZE,
    )];
    let mut rt = crate::jit_runtime::JitRuntime::new();
    rt.load(&lowered.code, &function_offsets, &lowered.relocations)
        .expect("jit load");
    assert_eq!(unsafe { rt.invoke("main", &[]).expect("invoke") }, 1);
}

/// A function the lowerer cannot compile must be reported, and reaching it must
/// abort rather than return a fabricated value.
#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn skipped_function_traps_instead_of_returning_zero() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn nothing() -> void { return; }

fn bad() -> Int {
  let v: [[Int]] = [[1]];
  return 1;
}

fn main() -> Int {
  return bad();
}
"#,
    )
    .expect("parse");

    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    assert_eq!(lowered.degradations.len(), 1, "{:?}", lowered.degradations);
    let degradation = &lowered.degradations[0];
    assert_eq!(degradation.code, DEGRADATION_SKIPPED_FUNCTION);
    assert_eq!(degradation.function, "bad");
    assert!(degradation.reachable, "main calls bad, so its trap is live");

    let path = temp_executable("skipped-trap");
    compile_native_executable(&module, "main", &path).expect("compile");
    let output = run_native_exe(&path);
    assert_eq!(
        output.status.code(),
        Some(i32::from(inrt::INRT_TRAP_EXIT_CODE)),
        "trapped program must not report a normal exit"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("IN3001"), "stderr was {stderr:?}");
    assert!(stderr.contains("bad"), "stderr was {stderr:?}");
    let _ = std::fs::remove_file(&path);
}

/// A trap nothing can reach is dead code, and is reported as such.
#[test]
fn unreachable_skipped_function_is_marked_not_reachable() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn nothing() -> void { return; }

fn unused() -> Int {
  let v: [[Int]] = [[1]];
  return 7;
}

fn main() -> Int {
  return 3;
}
"#,
    )
    .expect("parse");

    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    assert_eq!(lowered.degradations.len(), 1, "{:?}", lowered.degradations);
    assert_eq!(lowered.degradations[0].function, "unused");
    assert!(
        !lowered.degradations[0].reachable,
        "nothing calls unused, so its trap is dead code"
    );
}

/// throw/try/catch writes the flag and value through x27. The JIT runtime points
/// x27 at its error page, but a native executable has no runtime, so it used to
/// write through an unset register and die with a signal. The generated assembly
/// must declare a writable slot and the artifact must run the catch arm.
#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn native_executable_runs_try_catch_without_crashing() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn might-fail(x: Int) -> Int {
  if (x < 0) {
    throw 7;
  }
  return 1;
}

fn main() -> Int {
  try {
    might-fail(-1);
  } catch (e) {
    return 42;
  }
  return 1;
}
"#,
    )
    .expect("parse");

    let path = temp_executable("try-catch");
    compile_native_executable(&module, "main", &path).expect("compile");

    let asm = std::fs::read_to_string(path.with_extension("s")).expect("assembly sidecar");
    assert!(
        asm.contains("_inrt_error_slot"),
        "assembly must declare the error slot:\n{asm}"
    );

    let output = run_native_exe(&path);
    assert_eq!(
        output.status.code(),
        Some(42),
        "the catch arm must run instead of the process dying: {output:?}"
    );
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("s"));
    let _ = std::fs::remove_file(path.with_extension("o"));
}

/// A Float return arrives in v0, so the entry stub must not exit with x0; doing
/// so made the process exit with whatever that register happened to hold.
#[test]
fn float_entry_is_not_an_exit_status() {
    assert_eq!(
        entry_return_kind(&crate::core_ir::Typ::Float),
        EntryReturn::VoidOrReference
    );
    assert_eq!(
        entry_return_kind(&crate::core_ir::Typ::Int),
        EntryReturn::IntLike
    );
    assert_eq!(
        entry_return_kind(&crate::core_ir::Typ::Bool),
        EntryReturn::IntLike
    );
}

/// The embedded string runtime's equality and search builtins have to agree with
/// the Rust wrappers the JIT uses, since only native artifacts call the blob.
/// Each weight below isolates one case: equal, same length but different bytes,
/// different lengths, a substring in the middle, an absent substring, an empty
/// needle, an exact match, and a needle longer than the haystack.
#[test]
#[cfg(target_arch = "aarch64")]
fn jit_executes_the_embedded_string_eq_and_contains() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn main() -> Int {
  let equal: Int = __inrt_str_eq("same", "same");
  let differing: Int = __inrt_str_eq("same", "samo");
  let shorter: Int = __inrt_str_eq("same", "sam");
  let middle: Int = __inrt_str_contains("hello world", "o w");
  let absent: Int = __inrt_str_contains("hello world", "xyz");
  let empty: Int = __inrt_str_contains("hello", "");
  let whole: Int = __inrt_str_contains("hi", "hi");
  let too_long: Int = __inrt_str_contains("hi", "hihi");
  return equal + differing * 10 + shorter * 100 + middle * 1000 + absent * 10000 + empty * 100000 + whole * 1000000 + too_long * 10000000;
}
"#,
    )
    .expect("parse");
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    let function_offsets = vec![(
        "main".into(),
        ENTRY_STUB_SIZE,
        lowered.code.len() as u32 - ENTRY_STUB_SIZE,
    )];
    let mut rt = crate::jit_runtime::JitRuntime::new();
    rt.load(&lowered.code, &function_offsets, &lowered.relocations)
        .expect("jit load");
    let raw = unsafe { rt.invoke("main", &[]).expect("invoke") };
    // 1 for equality, 1000 for the substring, 100000 for the empty needle, and
    // 1000000 for the exact match; every other case must contribute nothing.
    assert_eq!(
        raw, 1_101_001,
        "str_eq/str_contains disagreed with the wrapper semantics"
    );
}

/// The embedded string runtime has to actually concatenate. The JIT resolved the
/// Rust-side wrapper for every string operation, so the blob's copy loops were
/// never exercised and shipped broken: it copied eight bytes per index, used loop
/// bounds a syscall had clobbered, and wrote past the frame it saved into.
#[test]
#[cfg(target_arch = "aarch64")]
fn jit_executes_the_embedded_string_concat() {
    let module = crate::in_lang_parse::parse_in_source(
        r#"
fn main() -> String {
  return __inrt_str_concat("hello", " world");
}
"#,
    )
    .expect("parse");
    let lowered = lower_module(&module, "main", NativeLinkage::Executable).expect("lower");
    let function_offsets = vec![(
        "main".into(),
        ENTRY_STUB_SIZE,
        lowered.code.len() as u32 - ENTRY_STUB_SIZE,
    )];
    let mut rt = crate::jit_runtime::JitRuntime::new();
    rt.load(&lowered.code, &function_offsets, &lowered.relocations)
        .expect("jit load");
    let raw = unsafe { rt.invoke("main", &[]).expect("invoke") };
    assert_ne!(raw, 0, "concat returned a null string");

    // An instring is an 8-byte length header followed by the bytes.
    let ptr = raw as *const u8;
    let len = unsafe { *(ptr as *const u64) as usize };
    let bytes = unsafe { std::slice::from_raw_parts(ptr.add(8), len) };
    assert_eq!(String::from_utf8_lossy(bytes), "hello world");
}

#[test]
fn raw_conditional_lowering_rejects_condition_and_branch_type_mismatches() {
    for (cond, then_expr, else_expr, expected) in [
        (
            Expr::IntLit(1),
            Expr::IntLit(20),
            Expr::IntLit(22),
            "Bool condition",
        ),
        (
            Expr::BoolLit(true),
            Expr::IntLit(42),
            Expr::FloatLit(FloatVal(42.0)),
            "branch type mismatch",
        ),
    ] {
        let mut module = answer_module();
        let Decl::Function { body, .. } = &mut module.decls[0] else {
            unreachable!()
        };
        *body = vec![Stmt::Return(Some(Expr::Conditional {
            cond: Box::new(cond),
            then_expr: Box::new(then_expr),
            else_expr: Box::new(else_expr),
        }))];
        let arm_error = lower_module(&module, "answer", NativeLinkage::Executable)
            .expect_err("ARM must reject raw mismatch");
        let x86_error = crate::native_emit::x86_64_lower::lower_module(&module, "answer")
            .err()
            .expect("x86 must reject raw mismatch");
        assert!(arm_error.contains(expected), "{arm_error}");
        assert!(x86_error.contains(expected), "{x86_error}");
    }
}

#[test]
fn unit_sequence_layouts_are_rejected_before_storage_allocation() {
    for typ in [
        Typ::Array(Box::new(Typ::Void)),
        Typ::Vector(Box::new(Typ::Void)),
    ] {
        for placement in ["local", "parameter", "return"] {
            let mut module = answer_module();
            let Decl::Function {
                params, ret, body, ..
            } = &mut module.decls[0]
            else {
                unreachable!()
            };
            match placement {
                "local" => body.insert(
                    0,
                    Stmt::Let(
                        "units".into(),
                        Some(typ.clone()),
                        Expr::ArrayLit(vec![Expr::UnitLit]),
                    ),
                ),
                "parameter" => params.push(("units".into(), typ.clone())),
                "return" => {
                    *ret = typ.clone();
                    *body = vec![Stmt::Return(Some(Expr::ArrayLit(vec![Expr::UnitLit])))];
                }
                _ => unreachable!(),
            }
            for error in [
                lower_module(&module, "answer", NativeLinkage::Executable).err(),
                crate::native_emit::x86_64_lower::lower_module(&module, "answer").err(),
            ] {
                let error = error.expect("unit sequence must be refused");
                assert!(
                    error.contains("unit") && error.contains("layout"),
                    "{placement}: {error}"
                );
            }
        }
    }
}

#[test]
fn declared_identifier_spellings_resolve_exact_storage() {
    for name in ["bad value", "bad..value", "回答"] {
        for parameter in [false, true] {
            let module = UnifiedModule {
                identity: Default::default(),
                regions: vec![],
                decls: vec![Decl::Function {
                    name: "main".into(),
                    params: if parameter {
                        vec![(name.into(), Typ::Int)]
                    } else {
                        vec![]
                    },
                    ret: Typ::Int,
                    body: if parameter {
                        vec![Stmt::Return(Some(Expr::Ident(name.into())))]
                    } else {
                        vec![
                            Stmt::Let(name.into(), Some(Typ::Int), Expr::IntLit(42)),
                            Stmt::Return(Some(Expr::Ident(name.into()))),
                        ]
                    },
                    type_params: vec![],
                }],
            };
            let arm = lower_module(&module, "main", NativeLinkage::Executable)
                .expect("ARM declared symbol");
            let x86 = crate::native_emit::x86_64_lower::lower_module(&module, "main")
                .expect("x86 declared symbol");
            #[cfg(target_arch = "aarch64")]
            let (code, relocations, offsets) = (
                &arm.code,
                &arm.relocations,
                arm.function_offsets
                    .iter()
                    .map(|(name, offset)| (name.clone(), *offset, 0))
                    .collect::<Vec<_>>(),
            );
            #[cfg(target_arch = "x86_64")]
            let x86_relocations = x86
                .relocations
                .iter()
                .map(|site| (*site, x86.codegen_base))
                .collect::<Vec<_>>();
            #[cfg(target_arch = "x86_64")]
            let (code, relocations, offsets) = (
                &x86.code,
                &x86_relocations,
                x86.exports
                    .iter()
                    .map(|(name, offset)| (name.clone(), *offset, 0))
                    .collect::<Vec<_>>(),
            );
            #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
            {
                let mut runtime = crate::jit_runtime::JitRuntime::new();
                runtime
                    .load(code, &offsets, relocations)
                    .expect("load exact symbol code");
                let args: &[i64] = if parameter { &[42] } else { &[] };
                assert_eq!(
                    unsafe { runtime.invoke("main", args).expect("invoke exact symbol") },
                    42,
                    "{name}, parameter={parameter}"
                );
            }
            let _ = (arm, x86);
        }
    }
}

#[test]
fn unresolved_identifier_values_are_rejected_by_raw_backends() {
    for name in ["missing", "bad value", "bad..value"] {
        let mut module = answer_module();
        let Decl::Function { body, .. } = &mut module.decls[0] else {
            unreachable!()
        };
        *body = vec![Stmt::Return(Some(Expr::Ident(name.into())))];
        for error in [
            lower_module(&module, "answer", NativeLinkage::Executable).err(),
            crate::native_emit::x86_64_lower::lower_module(&module, "answer").err(),
        ] {
            let error = error.expect("unresolved identifier must not produce code");
            assert!(
                error.contains("unresolved identifier") && error.contains(name),
                "{error}"
            );
        }
    }
}

#[test]
fn function_address_relocations_validate_signed_adr_range() {
    let kind = FunctionReferenceKind::Address { rd: 9 };
    assert_eq!(
        function_reference_insn(0, (1 << 20) - 1, kind).unwrap(),
        aarch64::adr(9, (1 << 20) - 1)
    );
    assert_eq!(
        function_reference_insn(1 << 20, 0, kind).unwrap(),
        aarch64::adr(9, -(1 << 20))
    );
    assert!(function_reference_insn(0, 1 << 20, kind).is_err());
    assert!(function_reference_insn((1 << 20) + 1, 0, kind).is_err());
}

#[test]
fn indirect_calls_stage_addresses_arguments_and_forward_backward_references() {
    for (source, expected) in [
        (
            "fn a_answer()->i64{42} fn main()->i64{invoke(a_answer)}",
            42,
        ),
        (
            "fn z_answer(n:i64)->i64{n+1} fn main()->i64{invoke1(z_answer,41)}",
            42,
        ),
        (
            "fn a_answer(a:i64,b:i64)->i64{a+b} fn main()->i64{invoke2(a_answer,20,22)}",
            42,
        ),
        (
            "static mut CALLS:i64=0; fn next()->i64{unsafe{CALLS+=1;CALLS}} fn answer(a:i64,b:i64)->i64{a*10+b+30} fn main()->i64{invoke2(answer,next(),next())}",
            42,
        ),
        (
            "fn answer(n:i64)->i64{n+1} fn main()->i64{let pointer=answer;invoke1(pointer,41)}",
            42,
        ),
        (
            "fn answer(a:i64,b:i64)->i64{a*10+b+30} fn pointer()->fn(i64,i64)->i64{if true{return answer;}answer} fn one()->i64{1} fn two()->i64{2} fn main()->i64{invoke2(pointer(),invoke(one),invoke(two))}",
            42,
        ),
        (
            "fn answer()->i64{42} fn main()->i64{let pointer=if true{answer}else{answer};invoke(pointer)}",
            42,
        ),
        ("fn main()->i64{let pointer:i64=0;invoke(pointer)}", 1),
    ] {
        let module =
            crate::compiler::rust_front::parse_rust_source(source).expect("parse callback source");
        let arm =
            lower_module(&module, "main", NativeLinkage::Executable).expect("ARM indirect code");
        let x86 = crate::native_emit::x86_64_lower::lower_module(&module, "main")
            .expect("x86 indirect code");
        #[cfg(target_arch = "aarch64")]
        let (code, relocations, offsets, data, globals, data_relocations) = (
            &arm.code,
            &arm.relocations,
            arm.function_offsets
                .iter()
                .map(|(name, offset)| (name.clone(), *offset, 0))
                .collect::<Vec<_>>(),
            &arm.data,
            &arm.global_relocs,
            &arm.data_relocations,
        );
        #[cfg(target_arch = "x86_64")]
        let x86_relocations = x86
            .relocations
            .iter()
            .map(|site| (*site, x86.codegen_base))
            .collect::<Vec<_>>();
        #[cfg(target_arch = "x86_64")]
        let (code, relocations, offsets, data, globals, data_relocations) = (
            &x86.code,
            &x86_relocations,
            x86.exports
                .iter()
                .map(|(name, offset)| (name.clone(), *offset, 0))
                .collect::<Vec<_>>(),
            &x86.data,
            &x86.global_relocs,
            &x86.data_relocations,
        );
        #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
        {
            let mut runtime = crate::jit_runtime::JitRuntime::new();
            runtime
                .load_with_data_relocations(
                    code,
                    &offsets,
                    relocations,
                    data,
                    globals,
                    data_relocations,
                )
                .expect("load indirect code");
            assert_eq!(
                unsafe { runtime.invoke("main", &[]).expect("invoke indirect code") },
                expected,
                "{source}"
            );
        }
        let _ = (arm, x86);
    }
}

#[test]
fn raw_indirect_calls_reject_wrong_arity_and_non_int_abi() {
    for (target, args) in [
        ("invoke", vec![]),
        ("invoke1", vec![Expr::IntLit(0)]),
        ("invoke2", vec![Expr::IntLit(0), Expr::IntLit(1)]),
        ("invoke1", vec![Expr::IntLit(0), Expr::BoolLit(true)]),
        ("invoke", vec![Expr::FloatLit(FloatVal(1.0))]),
    ] {
        let mut module = answer_module();
        let Decl::Function { body, .. } = &mut module.decls[0] else {
            unreachable!()
        };
        *body = vec![Stmt::Return(Some(Expr::Call {
            callee: Box::new(Expr::Ident(target.into())),
            args,
        }))];
        assert!(
            lower_module(&module, "answer", NativeLinkage::Executable).is_err(),
            "ARM {target}"
        );
        assert!(
            crate::native_emit::x86_64_lower::lower_module(&module, "answer").is_err(),
            "x86 {target}"
        );
    }
}

#[test]
fn unsigned_word_ops_use_unsigned_aarch64_encodings() {
    for (op, expected) in [
        ("udiv", 0x9AC1_0800),
        ("urem", 0x9AC1_0802),
        ("lshr", 0x9AC1_2400),
    ] {
        let module = return_binary_module(op, -1, 2);
        let lowered =
            lower_module(&module, "main", NativeLinkage::Executable).expect("unsigned lower");
        assert!(code_contains_insn(&lowered.code, expected), "{op}");
    }
}

#[test]
#[cfg(target_arch = "aarch64")]
fn void_conditional_returns_keep_fallthrough_cleanup() {
    for body in [
        "if flag==0{return;}store64(0,42);",
        "if flag==0{if flag==0{return;}}store64(0,42);",
        "while flag==0{return;}store64(0,42);",
        "if flag==0{return;}store64(0,42);return;",
    ] {
        for (flag, expected) in [(0, 0), (1, 42)] {
            let source = format!(
                "var value:Int=0;\nfn store64(p:Int,v:Int)->Void{{value=v;}}\nfn helper(flag:Int)->Void{{{body}}}\nfn main()->Int{{helper({flag});return value;}}"
            );
            let module = crate::in_lang_parse::parse_in_source(&source).unwrap();
            let result = lower_module(&module, "main", NativeLinkage::Executable).unwrap();
            let offsets: Vec<_> = result
                .function_offsets
                .iter()
                .map(|(name, offset)| (name.clone(), *offset, 0))
                .collect();
            let relocations = result.relocations.clone();
            let mut runtime = crate::jit_runtime::JitRuntime::new();
            runtime
                .load_with_data_relocations(
                    &result.code,
                    &offsets,
                    &relocations,
                    &result.data,
                    &result.global_relocs,
                    &result.data_relocations,
                )
                .unwrap();
            assert_eq!(
                unsafe { runtime.invoke("main", &[]) },
                Some(expected),
                "{source}"
            );
        }
    }
}

#[cfg(all(test, target_arch = "aarch64"))]
mod float_logical_not_regressions {
    use super::*;

    #[test]
    fn float_not_uses_numeric_zero_and_evaluates_once() {
        for (value, expected) in [
            (0.0, true),
            (-0.0, true),
            (2.5, false),
            (f64::INFINITY, false),
            (f64::NEG_INFINITY, false),
            (f64::NAN, false),
        ] {
            let mut module = crate::in_lang_parse::parse_in_source(
                    "var calls:Int=0;\nfn next()->Float{calls+=1;return 0.0;}\nfn main()->Int{if !next()==true && calls==1{return 42;}return 7;}"
                ).unwrap();
            for decl in &mut module.decls {
                if let Decl::Function { name, body, .. } = decl {
                    if name == "next" {
                        body[1] =
                            Stmt::Return(Some(Expr::FloatLit(crate::core_ir::FloatVal(value))));
                    }
                    if name == "main" {
                        for statement in body.iter_mut() {
                            crate::core_opt::map_stmt_exprs_mut(statement, &mut |expr| {
                                if let Expr::BoolLit(truth) = expr {
                                    *truth = expected;
                                }
                            });
                        }
                    }
                }
            }
            let result = lower_module(&module, "main", NativeLinkage::Executable).unwrap();
            let offsets = result
                .function_offsets
                .iter()
                .map(|(name, offset)| (name.clone(), *offset, 0))
                .collect::<Vec<_>>();
            let relocations = result.relocations.clone();
            let mut runtime = crate::jit_runtime::JitRuntime::new();
            runtime
                .load_with_data_relocations(
                    &result.code,
                    &offsets,
                    &relocations,
                    &result.data,
                    &result.global_relocs,
                    &result.data_relocations,
                )
                .unwrap();
            assert_eq!(
                unsafe { runtime.invoke("main", &[]) },
                Some(42),
                "! {value}"
            );
        }
    }
}

#[cfg(test)]
mod selected_inline_length_tests {
    use super::*;

    #[test]
    fn selected_length_declarations_validate_before_emission() {
        for name in ["str-len", "str_len", "array-len", "array_len"] {
            let (typ, value) = if name.starts_with("str") {
                ("String", "\"abc\"")
            } else {
                ("[Int]", "[1,2]")
            };
            for ret in ["Float", "Bool"] {
                let source = format!(
                    "extern asm fn {name}(value:{typ})->{ret};\nfn main()->Int{{let value:{ret}={name}({value});return 42;}}"
                );
                let module = crate::in_lang_parse::parse_in_source(&source).unwrap();
                let error = lower_module(&module, "main", NativeLinkage::Executable)
                    .expect_err("bad selected declaration must refuse");
                assert!(
                    error.contains("incompatible length declaration"),
                    "{name}: {error}"
                );
            }
            let source = format!(
                "extern asm fn {name}(value:{typ})->Int;\nfn main()->Int{{return {name}({value});}}"
            );
            let module = crate::in_lang_parse::parse_in_source(&source).unwrap();
            lower_module(&module, "main", NativeLinkage::Executable).unwrap();
        }
        let module = crate::in_lang_parse::parse_in_source("fn str-len(value:Float)->Float{return value;}\nfn main()->Int{let value:Float=str-len(2.5);return 42;}").unwrap();
        lower_module(&module, "main", NativeLinkage::Executable).unwrap();
    }
}

#[test]
fn reserved_array_length_preserves_raw_pointer_contract() {
    let module = build_inrt_call_module("__inrt_array_len", vec![Expr::IntLit(0x3000)], Typ::Int);
    lower_module(&module, "main", NativeLinkage::Executable).unwrap();
    let module = crate::in_lang_parse::parse_in_source("extern asm fn __inrt_array_len(pointer:Int)->Float;\nfn main()->Int{let value:Float=__inrt_array_len(0);return 42;}").unwrap();
    let error = lower_module(&module, "main", NativeLinkage::Executable)
        .err()
        .unwrap();
    assert!(error.contains("incompatible length declaration"), "{error}");
}

#[cfg(target_arch = "aarch64")]
#[test]
fn array_binding_replacement_preserves_earlier_aliases() {
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        let _guard = crate::native_emit::antidecomp::ProfileGuard::new(profile);
        for source in [
            "fn main()->Int{let rows:[Int]=[20];let alias=rows;rows=[22];return alias[0]+rows[0];}",
            "fn main()->Int{let rows:[Int]=[20];let value:Int=match rows{whole{rows[0]=22;let before=whole[0];whole=[20];before+whole[0]}};return value;}",
            "fn main()->Int{let value:Int=match [20]{whole if ({whole[0]=22;whole=[0];false}){0}other{other[0]+20}};return value;}",
            "var flag:Bool=true;\nfn main()->Int{let rows:[Int]=[20];let other:[Int]=[99];let value:Int=match (if flag{rows}else{other}){whole{rows[0]=22;let before=whole[0];whole=[20];before+whole[0]}};return value;}",
            "fn main()->Int{let rows:[Int]=[20];let value:Int=match ({rows}){whole{rows[0]=22;let before=whole[0];whole=[20];before+whole[0]}};return value;}",
            "fn main()->Int{let rows:[Int]=[20];let alias=rows;rows[0]=22;let observed=alias[0];alias=[20];return observed+alias[0];}",
            "fn main()->Int{let rows:[Int]=[20];let alias=rows;alias[0]=22;alias=[20];return rows[0]+alias[0];}",
            "fn main()->Int{let rows:[Int]=[20];let target:[Int]=[0];target=rows;rows[0]=22;target=[20];return rows[0]+target[0];}",
            "fn main()->Int{let rows:[Int]=[20];let alias=rows;let i=0;while i<2{rows=[22];i+=1;}return alias[0]+rows[0];}",
            "fn main()->Int{let rows:[Int]=[20];let alias=rows;let marker:Int={if true{rows=[22];}0};return alias[0]+rows[0]+marker;}",
            "fn main()->Int{let rows:[Int]=[20];let alias=rows;rows=[22,0];return alias[0]+rows[0]+rows[1];}",
            "var flag:Bool=true;\nfn main()->Int{let rows:[Int]=[20];let alias=rows;if flag{rows=[22];}else{rows=[99];}return alias[0]+rows[0];}",
            "var flag:Bool=false;\nfn main()->Int{let rows:[Int]=[20];let alias=rows;if flag{rows=[99];}else{rows=[22];}return alias[0]+rows[0];}",
            "fn main()->Int{let rows:[Int]=[20];let alias=rows;let ignored:Int={let rows:[Int]=[0];rows=[1];0};rows=[22];return alias[0]+rows[0]+ignored;}",
            "fn make()->[Int]{return [20];}\nfn main()->Int{let rows=make();let alias=rows;rows=[22];return alias[0]+rows[0];}",
            "fn make()->[Int]{let rows:[Int]=[20];let alias=rows;rows=[22];return alias;}\nfn main()->Int{return make()[0]+22;}",
            "struct Holder{[Int] items}\nfn main()->Int{let h=Holder{items:if true{[20,22]}else{[0]}};let alias=h.items;h.items={let x=40;[x,2]};alias[0]=0;return h.items[0]+h.items[1];}",
            "fn main()->Int{let rows:[Bool]=[false];let alias=rows;rows=[true];if !alias[0] && rows[0]{return 42;}return 7;}",
            "fn main()->Int{let rows:[Float]=[20.5];let alias=rows;rows=[21.5];if alias[0]+rows[0]==42.0{return 42;}return 7;}",
            "fn main()->Int{let rows:[String]=[\"old\"];let alias=rows;rows=[\"new\"];if alias[0]==\"old\" && rows[0]==\"new\"{return 42;}return 7;}",
            "fn main()->Int{let rows:[Int]=[];let alias=rows;rows=[42];return array-len(alias)+rows[0];}",
            "fn main()->Int{let rows:[Int]=[42];let alias=rows;rows=[];return alias[0]+array-len(rows);}",
        ] {
            let mut module = crate::in_lang_parse::parse_in_source(source).unwrap();
            crate::lower_core::desugar_module(&mut module);
            crate::core_opt::optimize_with_profile(&mut module.decls, Some("main"), profile);
            let result = lower_module(&module, "main", NativeLinkage::Executable).unwrap();
            let offsets = result
                .function_offsets
                .iter()
                .map(|(name, offset)| (name.clone(), *offset, 0))
                .collect::<Vec<_>>();
            let mut runtime = crate::jit_runtime::JitRuntime::new();
            runtime
                .load_with_data_relocations(
                    &result.code,
                    &offsets,
                    &result.relocations,
                    &result.data,
                    &result.global_relocs,
                    &result.data_relocations,
                )
                .unwrap();
            assert_eq!(
                unsafe { runtime.invoke("main", &[]) },
                Some(42),
                "{profile:?}: {source}"
            );
        }
    }
}

// Append to native_emit/lower/lower_tests.rs; no execution of trap bodies needed.
#[test]
fn unsupported_exhaustive_rust_helper_keeps_explicit_degradation_not_missing_return() {
    let parsed = crate::compiler::rust_front::parse_rust_source(
        "fn helper(left:Option<i64>,right:Option<i64>)->i64{match(left,right){(Some(_),Some(_))=>1,(Some(value),None)|(None,Some(value))=>value,(None,None)=>0}} fn main()->i64{42}"
    ).unwrap();
    let mut module =
        crate::typecheck::normalize_module(crate::parser_registry::ParserId::Rust, &parsed);
    crate::lower_core::desugar_module(&mut module);
    for jobs in [1, 2] {
        let lowered =
            lower_module_with_jobs(&module, "main", NativeLinkage::Executable, jobs).unwrap();
        assert!(
            lowered
                .degradations
                .iter()
                .any(|degradation| degradation.function == "helper" && !degradation.reachable)
        );
    }
}
#[test]
fn supported_partial_return_helper_is_not_hidden_as_a_degradation() {
    let module = crate::in_lang_parse::parse_in_source(
        "fn helper(value:Bool)->Int{if value{return 42;}}fn main()->Int{return 42;}",
    )
    .unwrap();
    for jobs in [1, 2] {
        let error =
            lower_module_with_jobs(&module, "main", NativeLinkage::Executable, jobs).unwrap_err();
        assert!(error.starts_with("missing-return:"), "{error}");
        assert!(error.contains("helper"), "{error}");
    }
}

#[test]
fn arm_vector_arity_checks_preserve_defined_scalar_overrides() {
    for name in ["vector-clear", "vector-push"] {
        let source = format!("fn {name}()->Int{{return 42;}}fn main()->Int{{return {name}();}}");
        let module = crate::in_lang_parse::parse_in_source(&source).unwrap();
        let lowered = lower_module(&module, "main", NativeLinkage::Executable).unwrap();
        assert!(lowered.degradations.is_empty(), "{name}");
        assert!(lowered.function_offsets.contains_key(name));
        #[cfg(all(unix, target_arch = "aarch64"))]
        {
            let offsets: Vec<_> = lowered
                .function_offsets
                .iter()
                .map(|(name, offset)| {
                    let end = lowered
                        .function_offsets
                        .values()
                        .filter(|next| **next > *offset)
                        .min()
                        .copied()
                        .unwrap_or(lowered.code.len() as u32);
                    (name.clone(), *offset, end - *offset)
                })
                .collect();
            let mut runtime = crate::jit_runtime::JitRuntime::new();
            runtime
                .load_with_data_relocations(
                    &lowered.code,
                    &offsets,
                    &lowered.relocations,
                    &lowered.data,
                    &lowered.global_relocs,
                    &lowered.data_relocations,
                )
                .unwrap();
            // This executes the declared override, with no vector storage ABI.
            assert_eq!(unsafe { runtime.invoke("main", &[]) }, Some(42), "{name}");
        }
        for declared in [false, true] {
            let malformed = format!("fn main()->Int{{return {name}();}}");
            let mut module = crate::in_lang_parse::parse_in_source(&malformed).unwrap();
            if declared {
                module.decls.insert(
                    0,
                    Decl::Function {
                        name: name.into(),
                        params: vec![],
                        ret: Typ::Int,
                        body: vec![],
                        type_params: vec![],
                    },
                );
            }
            let error = lower_module(&module, "main", NativeLinkage::Executable).unwrap_err();
            let expected = if name == "vector-clear" {
                "vector clear requires one argument"
            } else {
                "vector push requires two arguments"
            };
            assert!(error.contains(expected), "{error}");
        }
    }
}

/// A word read straight through a pointer is accepted where a local that
/// holds a word is. A static library for the Mac refused the first.
#[test]
fn a_static_library_takes_a_float_from_a_word_read_through_a_pointer() {
    let mut module = crate::in_lang_parse::parse_in_library_source(
        "fn take(words: Int) -> Float {\n  let value: f32 = f32_from_bits(words[2])\n  return value\n}\nfn named(words: Int) -> Float {\n  let word: Int = words[2]\n  let value: f32 = f32_from_bits(word)\n  return value\n}\n",
    )
    .unwrap();
    crate::core_ir::float32::lower_module(&mut module, crate::parser_registry::ParserId::In, true)
        .unwrap();
    let lowered = lower_native_module(&module, "take", NativeLinkage::StaticLib)
        .expect("a word read through a pointer has the type of a word");
    assert!(lowered.exports.iter().any(|export| export.name == "take"));
    let artifact = crate::native_emit::object::emit_native_object(
        &crate::native_emit::object::NativeObjectRequest {
            target_triple: "aarch64-apple-darwin",
            linkage: NativeLinkage::StaticLib,
            entry: "take",
            exit_code: 0,
            module: &module,
            module_id: "App",
            base: None,
        },
    )
    .expect("an archive for the Mac");
    assert!(artifact.bytes.starts_with(b"!<arch>\n"));
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn shared_nested_field_of_indexed_record() {
    use crate::core_ir::rust_references as refs;
    let mut module = crate::in_lang_parse::parse_in_source(
        r#"
struct Inner { Int __discriminant; Int value }
struct Outer { Int __discriminant; Inner child }
fn read(child:Inner)->Int { return child.value; }
fn main()->Int {
    let a:Outer = Outer { __discriminant: 3, child: Inner { __discriminant: 5, value: 17 } };
    let b:Outer = Outer { __discriminant: 7, child: Inner { __discriminant: 9, value: 42 } };
    let rows:[Outer] = [a,b];
    return read(rows[1].child);
}
"#,
    )
    .unwrap();
    let Decl::Function { params, .. } = &mut module.decls[2] else {
        panic!()
    };
    params[0].1 = refs::value_type(refs::SHARED_VALUE, Typ::Named("Inner".into())).unwrap();
    let Decl::Function { body, .. } = &mut module.decls[3] else {
        panic!()
    };
    let [setup @ .., Stmt::Return(Some(Expr::Call { args, .. }))] = body.as_mut_slice() else {
        panic!()
    };
    // Interpret the projection with read inlined, before introducing the shared borrow.
    let projection = Expr::Block {
        body: setup.to_vec(),
        result: Some(Box::new(Expr::Field {
            base: Box::new(args[0].clone()),
            name: "value".into(),
        })),
    };
    let Some(Expr::IntLit(expected)) = crate::lower_core::evaluate_pure_constant(
        &projection,
        crate::integer_semantics::IntegerSemantics::Word64,
    )
    .unwrap() else {
        panic!("expected a constant projection")
    };
    assert_eq!(expected, 42);
    args[0] = Expr::Unary {
        op: refs::SHARED_VALUE.into(),
        expr: Box::new(args[0].clone()),
    };
    let path = temp_executable("indexed-record-borrow");
    compile_native_executable(&module, "main", &path).unwrap();
    let output = run_native_exe(&path);
    std::fs::remove_file(path).unwrap();
    assert_eq!(
        output.status.code().map(i64::from),
        Some(expected),
        "{output:?}"
    );
}

#[test]
fn borrowed_nested_tagged_record_slices_lower_and_preserve_refusals() {
    use crate::core_ir::rust_references;
    use crate::core_ir::{Decl, Expr, Stmt, Typ, UnifiedModule};

    let shared_e =
        rust_references::value_type(rust_references::SHARED_VALUE, Typ::Named("E".into())).unwrap();
    let mutable_e =
        rust_references::value_type(rust_references::MUTABLE_VALUE, Typ::Named("E".into()))
            .unwrap();
    let e2_struct = Decl::Struct {
        name: "E2".into(),
        fields: vec![
            ("__discriminant".into(), Typ::Int),
            ("V_0".into(), Typ::String),
        ],
        type_params: vec![],
    };
    let e_struct = Decl::Struct {
        name: "E".into(),
        fields: vec![
            ("__discriminant".into(), Typ::Int),
            ("U_0".into(), Typ::String),
            ("F_0".into(), Typ::Named("E2".into())),
        ],
        type_params: vec![],
    };
    let make_e = |tag: i64, u: &str, inner_tag: i64, v: &str| Expr::StructInit {
        name: "E".into(),
        fields: vec![
            ("__discriminant".into(), Expr::IntLit(tag)),
            ("U_0".into(), Expr::StringLit(u.into())),
            (
                "F_0".into(),
                Expr::StructInit {
                    name: "E2".into(),
                    fields: vec![
                        ("__discriminant".into(), Expr::IntLit(inner_tag)),
                        ("V_0".into(), Expr::StringLit(v.into())),
                    ],
                },
            ),
        ],
    };

    let read_module = UnifiedModule::new(vec![
        e2_struct.clone(),
        e_struct.clone(),
        Decl::Function {
            name: "project".into(),
            params: vec![("item".into(), Typ::Array(Box::new(Typ::Named("E".into()))))],
            ret: Typ::Int,
            body: vec![
                Stmt::Let(
                    "borrowed".into(),
                    Some(shared_e.clone()),
                    Expr::Unary {
                        op: rust_references::SHARED_VALUE.into(),
                        expr: Box::new(Expr::Index {
                            base: Box::new(Expr::Ident("item".into())),
                            index: Box::new(Expr::IntLit(0)),
                        }),
                    },
                ),
                Stmt::Return(Some(Expr::Binary {
                    op: "+".into(),
                    lhs: Box::new(Expr::Binary {
                        op: "+".into(),
                        lhs: Box::new(Expr::Field {
                            base: Box::new(Expr::Ident("borrowed".into())),
                            name: "__discriminant".into(),
                        }),
                        rhs: Box::new(Expr::Field {
                            base: Box::new(Expr::Field {
                                base: Box::new(Expr::Ident("borrowed".into())),
                                name: "F_0".into(),
                            }),
                            name: "__discriminant".into(),
                        }),
                    }),
                    rhs: Box::new(Expr::Call {
                        callee: Box::new(Expr::Ident("str_len".into())),
                        args: vec![Expr::Field {
                            base: Box::new(Expr::Field {
                                base: Box::new(Expr::Ident("borrowed".into())),
                                name: "F_0".into(),
                            }),
                            name: "V_0".into(),
                        }],
                    }),
                })),
            ],
            type_params: vec![],
        },
        Decl::Function {
            name: "main".into(),
            params: vec![],
            ret: Typ::Int,
            body: vec![
                Stmt::Let(
                    "v".into(),
                    Some(Typ::Named("E".into())),
                    make_e(1, "", 38, "two"),
                ),
                Stmt::Return(Some(Expr::Call {
                    callee: Box::new(Expr::Ident("project".into())),
                    args: vec![Expr::Unary {
                        op: rust_references::SHARED_VALUE.into(),
                        expr: Box::new(Expr::ArrayLit(vec![Expr::Ident("v".into())])),
                    }],
                })),
            ],
            type_params: vec![],
        },
    ]);
    let lowered = lower_module(&read_module, "main", NativeLinkage::Executable)
        .expect("borrowed nested tagged enum slice lowers on AArch64");
    assert!(
        lowered.degradations.is_empty(),
        "valid borrowed nested tagged slice should not degrade: {:?}",
        lowered.degradations
    );
    #[cfg(target_arch = "aarch64")]
    {
        let offsets = lowered
            .function_offsets
            .iter()
            .map(|(name, offset)| (name.clone(), *offset, 0))
            .collect::<Vec<_>>();
        let mut runtime = crate::jit_runtime::JitRuntime::new();
        runtime
            .load_with_data_relocations(
                &lowered.code,
                &offsets,
                &lowered.relocations,
                &lowered.data,
                &lowered.global_relocs,
                &lowered.data_relocations,
            )
            .expect("load ARM64 JIT");
        assert_eq!(unsafe { runtime.invoke("main", &[]) }.unwrap(), 42);
    }

    // Global storage remains refused for nested tagged records.
    let mut global_module = read_module.clone();
    global_module.decls.push(Decl::Global {
        name: "GLOBAL_E".into(),
        typ: Typ::Array(Box::new(Typ::Named("E".into()))),
        init: Some(Box::new(Expr::ArrayLit(vec![make_e(1, "", 0, "two")]))),
        mutable: false,
        constant_value: false,
    });
    assert!(lower_module(&global_module, "main", NativeLinkage::Executable).is_err());

    // Returning a nested tagged record array remains refused.
    let return_module = UnifiedModule::new(vec![
        e2_struct.clone(),
        e_struct.clone(),
        Decl::Function {
            name: "make".into(),
            params: vec![],
            ret: Typ::Array(Box::new(Typ::Named("E".into()))),
            body: vec![Stmt::Return(Some(Expr::ArrayLit(vec![make_e(
                1, "", 0, "two",
            )])))],
            type_params: vec![],
        },
        Decl::Function {
            name: "main".into(),
            params: vec![],
            ret: Typ::Int,
            body: vec![Stmt::Return(Some(Expr::Call {
                callee: Box::new(Expr::Ident("array-len".into())),
                args: vec![Expr::Call {
                    callee: Box::new(Expr::Ident("make".into())),
                    args: vec![],
                }],
            }))],
            type_params: vec![],
        },
    ]);
    assert!(lower_module(&return_module, "make", NativeLinkage::Executable).is_err());
    let degraded = lower_module(&return_module, "main", NativeLinkage::Executable)
        .expect("helper return failure degrades from main");
    assert!(
        degraded.degradations.iter().any(|item| {
            item.code == DEGRADATION_SKIPPED_FUNCTION && item.function == "make" && item.reachable
        }),
        "expected reachable skipped-function degradation for make: {:?}",
        degraded.degradations
    );

    // Index writes, field writes, and mutable element borrows remain refused.
    for (label, stmt) in [
        (
            "index write",
            Stmt::IndexAssign {
                base: Expr::Ident("item".into()),
                index: Expr::IntLit(0),
                value: make_e(0, "a", 0, ""),
            },
        ),
        (
            "field write",
            Stmt::FieldAssign {
                base: Expr::Index {
                    base: Box::new(Expr::Ident("item".into())),
                    index: Box::new(Expr::IntLit(0)),
                },
                name: "U_0".into(),
                value: Expr::StringLit("x".into()),
            },
        ),
        (
            "mutable borrow",
            Stmt::Let(
                "mut_ref".into(),
                Some(mutable_e),
                Expr::Unary {
                    op: rust_references::MUTABLE_VALUE.into(),
                    expr: Box::new(Expr::Index {
                        base: Box::new(Expr::Ident("item".into())),
                        index: Box::new(Expr::IntLit(0)),
                    }),
                },
            ),
        ),
    ] {
        let mut write_module = read_module.clone();
        if let Decl::Function { body, .. } = &mut write_module.decls[2] {
            body.insert(0, stmt);
        }
        assert!(
            lower_module(&write_module, "project", NativeLinkage::Executable).is_err(),
            "{label} must stay refused"
        );
        let degraded = lower_module(&write_module, "main", NativeLinkage::Executable)
            .expect("helper write failure degrades from main");
        assert!(
            degraded.degradations.iter().any(|item| {
                item.code == DEGRADATION_SKIPPED_FUNCTION
                    && item.function == "project"
                    && item.reachable
            }),
            "{label} must degrade project from main: {:?}",
            degraded.degradations
        );
    }

    // Nested arrays and recursive tagged enums remain refused.
    let nested_array = UnifiedModule::new(vec![
        e2_struct,
        e_struct,
        Decl::Function {
            name: "main".into(),
            params: vec![(
                "item".into(),
                Typ::Array(Box::new(Typ::Array(Box::new(Typ::Named("E".into()))))),
            )],
            ret: Typ::Int,
            body: vec![Stmt::Return(Some(Expr::IntLit(0)))],
            type_params: vec![],
        },
    ]);
    assert!(lower_module(&nested_array, "main", NativeLinkage::Executable).is_err());

    let recursive_enum = UnifiedModule::new(vec![
        Decl::Struct {
            name: "Rec".into(),
            fields: vec![
                ("__discriminant".into(), Typ::Int),
                ("Next_0".into(), Typ::Named("Rec".into())),
            ],
            type_params: vec![],
        },
        Decl::Function {
            name: "main".into(),
            params: vec![(
                "item".into(),
                Typ::Array(Box::new(Typ::Named("Rec".into()))),
            )],
            ret: Typ::Int,
            body: vec![Stmt::Return(Some(Expr::IntLit(0)))],
            type_params: vec![],
        },
    ]);
    assert!(lower_module(&recursive_enum, "main", NativeLinkage::Executable).is_err());
}
