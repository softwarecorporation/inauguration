#![cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]

use inauguration::parser_registry::{
    ParserCli, ParserId, ResolvedBuildParser, parse_with_resolved, resolve_parser_id_with_env,
};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{fs, time::SystemTime};

const MIXED: &str = "rust { fn twice(x: i64) -> i64 { x * 2 } }\n\
fn main() -> Int:\n  return twice(21)\n";

const ANNOTATION_FREE_MIXED: &str = include_str!("../../apps/in-sample/mixed.inx");
const EXPLICIT_MIXED: &str = "rust {\n  fn twice(x: i64) -> i64 { x * 2 }\n}\n\n\
fn add(a: Int, b: Int) -> Int:\n  return a + b\n\n\
fn main() -> Int:\n  let total: Int = add(8, 13)\n  return twice(total)\n";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "in-inx-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn write(&self, name: &str, source: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, source).unwrap();
        path
    }

    fn cli(&self, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_in"));
        command.current_dir(&self.0).env_remove("IN_PARSER");
        // macOS native output uses the system assembler/linker; parsing and JIT do not.
        if args.first() != Some(&"build") {
            command.env("PATH", "");
        }
        command.args(args).output().unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn assert_runs(fixture: &Fixture, source: &str, expected: i32) -> (String, Option<i32>) {
    fixture.write("main.inx", source);
    let agent = fixture.cli(&["agent", "--path", "main.inx"]);
    assert!(agent.status.success(), "{agent:?}");
    let report: serde_json::Value = serde_json::from_slice(&agent.stdout).unwrap();
    assert_eq!(report["parser_decision"]["parser_id"], "inx");

    let execution = fixture.cli(&["execute", "main.inx", "--verbose"]);
    assert_eq!(execution.status.success(), expected == 0, "{execution:?}");
    let stderr = String::from_utf8_lossy(&execution.stderr);
    let jit_result = stderr
        .lines()
        .find(|line| line.starts_with("[jit] Execution completed with result:"))
        .unwrap_or_else(|| panic!("entry did not execute: {execution:?}"));
    assert_eq!(
        jit_result,
        format!("[jit] Execution completed with result: Int({expected})"),
        "{execution:?}"
    );
    let build = fixture.cli(&["build", "--path", "main.inx", "--out", "program"]);
    assert!(build.status.success(), "{build:?}");
    let status = Command::new(fixture.0.join("program")).status().unwrap();
    assert_eq!(status.code(), Some(expected));
    fs::remove_file(fixture.0.join("program")).unwrap();
    (jit_result.to_string(), status.code())
}

#[test]
fn indented_in_main_calls_rust_in_jit_and_native_builds() {
    assert_runs(&Fixture::new(), MIXED, 42);
}

#[test]
fn eval_keeps_the_original_mixed_file_and_import_directory() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.0.join("src")).unwrap();
    fixture.write("src/pure.in", "add(a, b):\n  return a + b\n");
    for name in ["src/main.inx", "src/main.INX"] {
        fixture.write(
            name,
            "import \"./pure.in\"\nrust { fn twice(x:i64)->i64{x*2} }\nmain:\n  return twice(add(8, 13))\n",
        );
        for output in [
            fixture.cli(&["eval", name, "--verbose"]),
            fixture.cli(&["eval", "--parser", "inx", name, "--verbose"]),
        ] {
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .contains("Execution completed with result: Int(42)"),
                "{name}: {output:?}"
            );
        }
    }
}

#[test]
fn raw_and_plain_rust_names_resolve_to_the_same_binding() {
    assert_runs(
        &Fixture::new(),
        "rust { fn r#inc(r#x:i64)->i64{x+1} fn answer()->i64{inc(40)+r#inc(0)} }\nmain:\n  return answer()\n",
        42,
    );
}

#[test]
fn actual_annotation_free_mixed_sample_matches_explicit_jit_and_native_results() {
    let fixture = Fixture::new();
    let explicit = assert_runs(&fixture, EXPLICIT_MIXED, 42);
    let inferred = assert_runs(&fixture, ANNOTATION_FREE_MIXED, 42);
    assert_eq!(inferred, explicit);
    fixture.write("add.in", "add(a, b):\n  return a + b\n");
    let first = "rust { fn twice(x:i64) -> i64 { x * /* } */ factor() } }";
    let second = "rust { fn r#factor() -> i64 { 2 } }";
    let source = format!(
        "import \"./add.in\"\n{first}\nmain:\n  let sum = add(8, 13)\n  return twice(sum)\n{second}\n"
    );
    assert_runs(&fixture, &source, 42);
    let output = fixture.cli(&["canonicalize", "--path", "main.inx"]);
    assert!(output.status.success(), "{output:?}");
    let canonical = String::from_utf8(output.stdout).unwrap();
    assert!(canonical.contains("fn main() -> Int"));
    assert!(canonical.contains("let sum: Int = add(8, 13)"));
    assert!(!canonical.contains("fn add("));
    assert!(canonical.ends_with(&format!("{first}\n\n{second}\n")));
    assert_eq!(assert_runs(&fixture, &canonical, 42), explicit);
    let check = fixture.cli(&["canonicalize", "--path", "main.inx", "--check"]);
    assert!(check.status.success(), "{check:?}");
}

#[test]
fn regions_share_rust_functions_without_rewriting_comments_or_literals() {
    assert_runs(
        &Fixture::new(),
        "// rust { fn phantom() -> i64 { 999 } }\n\
rust /* } nested /* { */ comment */ {\n\
  fn twice(x: i64) -> i64 { return x * /* } */ 2; }\n\
}\n\
fn main() -> Int:\n  let text: String = \"é rust { } // literal\"\n  return answer()\n\
rust { fn answer() -> i64 { twice(21i64) } }\n",
        42,
    );
}

#[test]
fn bool_parameters_and_plain_in_files_remain_usable() {
    let fixture = Fixture::new();
    assert_runs(
        &fixture,
        "rust { fn yes(x: bool) -> bool { !(!x) } }\n\
fn main() -> Int:\n  if yes(true):\n    return 42\n  return 0\n",
        42,
    );
    fixture.write("main.in", "fn main() -> Int:\n  return 7\n");
    let plain = fixture.cli(&["execute", "main.in", "--verbose"]);
    assert!(
        String::from_utf8_lossy(&plain.stderr).contains("Int(7)"),
        "{plain:?}"
    );
}

#[test]
fn immutable_scalar_rust_local_lets_execute_in_jit_native_and_canonical_form() {
    let fixture = Fixture::new();
    let region = "rust {\n  fn step(x: i64) -> i64 {\n    let base: i64 = x + 1;\n    let doubled = base * 2;\n    let scoped = {\n      let base = doubled - 1;\n      base + 1\n    };\n    return scoped + (base - 21);\n  }\n  fn inc(x: i64) -> i64 { x + 1 }\n  fn check(seed: i64) -> bool {\n    let unused = 1;\n    let wide: i64 = 3000000000;\n    let total = step(seed) + (wide - 3000000000);\n    let ok: bool = total == 42;\n    let seed = ok && !(!ok);\n    seed\n  }\n  fn shadow_and_raw(r#x: i64) -> i64 {\n    let r#base: i64 = { let inc = x; inc };\n    let r#inc = inc(base);\n    let inc = r#inc * 2;\n    inc\n  }\n}";
    let source =
        format!("{region}\nmain:\n  if check(20):\n    return shadow_and_raw(20)\n  return 0\n");
    let expected = assert_runs(&fixture, &source, 42);
    let output = fixture.cli(&["canonicalize", "--path", "main.inx"]);
    assert!(output.status.success(), "{output:?}");
    let canonical = String::from_utf8(output.stdout).unwrap();
    assert!(canonical.contains("fn main() -> Int"));
    assert!(canonical.ends_with(&format!("{region}\n")));
    assert_eq!(assert_runs(&fixture, &canonical, 42), expected);
    let check = fixture.cli(&["canonicalize", "--path", "main.inx", "--check"]);
    assert!(check.status.success(), "{check:?}");
}

#[test]
fn malformed_unsupported_and_duplicate_source_refuses_execution_and_native_output() {
    let fixture = Fixture::new();
    for (source, reason) in [
        (
            "rust { fn broken( -> i64 { 1 } }\nfn main()->Int{return 0}",
            "Rust syntax",
        ),
        (
            "rust { fn answer() }\nrust { -> i64 { 42 } }\nfn main()->Int{return answer()}",
            "Rust syntax",
        ),
        (
            "rust { fn value()->i64{42}\nfn main()->Int{return 0}",
            "unterminated rust region",
        ),
        (
            "rust { struct Row { x: i64 } }\nfn main()->Int{return 0}",
            "unsupported Rust declaration",
        ),
        (
            "rust { #[cfg(any())] fn hidden()->i64{42} }\nfn main()->Int{return 0}",
            "unsupported Rust signature",
        ),
        (
            "rust { fn value<T>(x:T)->i64{42} }\nfn main()->Int{return 0}",
            "unsupported Rust signature",
        ),
        (
            "rust { fn value(x:&i64)->i64{42} }\nfn main()->Int{return 0}",
            "unsupported Rust parameter",
        ),
        (
            "rust { fn value()->i64{unimplemented!()} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{1u8 as i64} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{let mut x=1; x} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{let x:i64; 0} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{let x=1 else { return 0; }; x} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{let (x,y)=(1,2); x} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{let _=1; 42} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{let ref x=1; 42} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{let x:i32=1; 0} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{let x:&i64=&1; 0} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{#[allow(unused)] let x=1; x} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{let x=1;} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{let x=1; x=2; x} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{let x=x; x} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{let r#x=x; x} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{let a=b; let b=1; a} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{let a={let inner=20; inner}; inner} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn inc(x:i64)->i64{x+1} fn call()->i64{let inc=41; inc(1)} }\nfn main()->Int{return call()}",
            "unsupported Rust body",
        ),
        (
            "rust { fn inc(x:i64)->i64{x+1} fn call()->i64{let r#inc=41; inc(1)} }\nfn main()->Int{return call()}",
            "unsupported Rust body",
        ),
        (
            "rust { fn inc(x:i64)->i64{x+1} fn call()->i64{let f=inc; 42} }\nfn main()->Int{return call()}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{let x=return 42; 0} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{let x={return 42;}; x} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{let unused=1u8 as i64; 42} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{let x=missing; x} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{42;} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value(value:i64)->i64{value(42)} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn inc(x:i64)->i64{x+1} fn call(r#inc:i64)->i64{inc(41)} }\nfn main()->Int{return call(3)}",
            "unsupported Rust body",
        ),
        (
            "rust { fn f(x:i64,r#x:i64)->i64{x} }\nfn main()->Int{return f(1,2)}",
            "unsupported Rust parameter",
        ),
        (
            "rust { fn r#main()->i64{7} fn call()->i64{r#main()} }\nfn main()->Int{return call()}",
            "main must be declared in .in",
        ),
        (
            "rust { fn r#f()->i64{7} fn f()->i64{42} }\nfn main()->Int{return f()}",
            "duplicate Rust function",
        ),
        (
            "rust { fn value()->i64{42} fn value()->i64{7} }\nfn main()->Int{return 0}",
            "duplicate Rust function",
        ),
        (
            "rust { fn value()->i64{42} }\nrust { fn value()->i64{7} }\nfn main()->Int{return 0}",
            "duplicate Rust function",
        ),
        (
            "rust { fn value()->i64{42} }\nfn value()->Int{return 7}\nfn main()->Int{return value()}",
            "duplicate",
        ),
        (
            "rust { fn main()->i64{42} }",
            "main must be declared in .in",
        ),
        ("rust { fn value()->i64{42} }", "main"),
        (
            "fn main()->Int { rust { fn value()->i64{42} } return 0; }",
            "top level",
        ),
        (
            "fn main() -> Int:\n  rust { fn value()->i64{42} }\n  return 0\n",
            "top level",
        ),
        (
            "rust { fn value()->i64{r###\"} rust {\"###} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{\"} rust {\"} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{'\u{7d}'} }\nfn main()->Int{return 0}",
            "unsupported Rust body",
        ),
        (
            "rust { fn value()->i64{42} }\nnot-a-declaration",
            "unknown top-level syntax",
        ),
        (
            "rust { fn twice(x: i64) -> i64 { x * 2 } }\nmain:\n  return 1 +\n",
            "cannot infer return type",
        ),
    ] {
        fixture.write("main.inx", source);
        let agent = fixture.cli(&["agent", "--path", "main.inx"]);
        assert_eq!(agent.status.code(), Some(1), "{source}: {agent:?}");
        let report: serde_json::Value = serde_json::from_slice(&agent.stdout).unwrap();
        assert_eq!(report["parser_decision"]["parser_id"], "inx", "{source}");
        assert!(
            report["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|diagnostic| {
                    diagnostic["code"] == "AGENT_PARSE_FAILED"
                        && diagnostic["parser_id"] == "inx"
                        && diagnostic["message"]
                            .as_str()
                            .is_some_and(|message| message.contains(reason))
                }),
            "{source}: {report}"
        );
        for output in [
            fixture.cli(&["execute", "main.inx", "--verbose"]),
            fixture.cli(&["build", "--path", "main.inx", "--out", "rejected"]),
        ] {
            assert_eq!(output.status.code(), Some(1), "{source}: {output:?}");
            assert!(
                String::from_utf8_lossy(&output.stderr).contains(reason),
                "expected {reason}: {source}: {output:?}"
            );
            assert!(
                !String::from_utf8_lossy(&output.stderr)
                    .contains("Execution completed with result"),
                "invalid source executed: {source}: {output:?}"
            );
        }
        assert!(!fixture.0.join("rejected").exists(), "{source}");
    }
}

#[test]
fn mixed_syntax_is_never_a_fallback_for_in_or_rust_extensions() {
    let fixture = Fixture::new();
    for name in ["main.in", "main.rs", "main.IN", "main.RS"] {
        let path = fixture.write(name, MIXED);
        let forced = parse_with_resolved(ResolvedBuildParser::CoreIr(ParserId::Inx), &path)
            .expect_err("even forced inx requires its extension");
        assert!(forced.to_string().contains("requires the .inx extension"));
        for output in [
            fixture.cli(&["eval", "--parser", "inx", name, "--verbose"]),
            fixture.cli(&["execute", name]),
            fixture.cli(&["build", "--path", name, "--out", "rejected"]),
        ] {
            assert!(!output.status.success(), "{name}: {output:?}");
            assert!(!String::from_utf8_lossy(&output.stderr).contains("Int(42)"));
        }
        assert!(!fixture.0.join("rejected").exists());
    }
    fixture.write("main.txt", MIXED);
    for source in ["main.txt", MIXED] {
        let refused = fixture.cli(&["eval", "--parser", "inx", source, "--verbose"]);
        assert!(String::from_utf8_lossy(&refused.stderr).contains("requires a .inx file"));
    }
    assert_eq!(
        resolve_parser_id_with_env(Path::new("main.INX"), ParserCli::Auto, None),
        ResolvedBuildParser::CoreIr(ParserId::Inx)
    );
    assert_eq!(
        resolve_parser_id_with_env(Path::new("main.in"), ParserCli::Auto, None),
        ResolvedBuildParser::CoreIr(ParserId::In)
    );
    assert_eq!(
        resolve_parser_id_with_env(Path::new("main.rs"), ParserCli::Auto, None),
        ResolvedBuildParser::CoreIr(ParserId::Rust)
    );
}

#[test]
fn wrong_call_types_fail_before_execution_or_native_output() {
    let fixture = Fixture::new();
    for source in [
        "rust { fn twice(x:i64)->i64{x*2} }\nfn main()->Int{return twice(true)}",
        "rust { fn twice(x:i64)->i64{x*2} }\nfn main()->Int{return twice()}",
        "rust { fn bad(x:bool)->i64{x*2} }\nfn main()->Int{return bad(true)}",
        "rust { fn bad(x:bool)->i64{x*2} }\nfn main()->Int{return 0}",
    ] {
        fixture.write("main.inx", source);
        for output in [
            fixture.cli(&["execute", "main.inx", "--verbose"]),
            fixture.cli(&["build", "--path", "main.inx", "--out", "rejected"]),
        ] {
            assert_eq!(output.status.code(), Some(1), "{source}: {output:?}");
            assert!(
                !String::from_utf8_lossy(&output.stderr)
                    .contains("Execution completed with result"),
                "{source}: {output:?}"
            );
        }
        assert!(!fixture.0.join("rejected").exists());
    }
}

#[test]
fn wrong_local_types_fail_before_execution_or_native_output() {
    let fixture = Fixture::new();
    for source in [
        "rust { fn bad()->i64{let x:i64=true; x} }\nfn main()->Int{return bad()}",
        "rust { fn bad()->i64{let x:i64=true; 42} }\nfn main()->Int{return 0}",
        "rust { fn bad()->i64{let x:bool=1; 42} }\nfn main()->Int{return 0}",
        "rust { fn bad(flag:bool)->i64{let x=flag*2; 42} }\nfn main()->Int{return 0}",
        "rust { fn bad(flag:bool)->i64{let x=flag; x+1} }\nfn main()->Int{return bad(true)}",
        "rust { fn bad()->i64{let x=1; let x=true; x+1} }\nfn main()->Int{return bad()}",
        "rust { fn bad(x:i64)->i64{let x=x>0; x+1} }\nfn main()->Int{return bad(1)}",
        "rust { fn bad()->i64{let x:i64={let y=true; y}; x} }\nfn main()->Int{return bad()}",
        "rust { fn bad()->i64{let x={let y:i64=true; 42}; x} }\nfn main()->Int{return 0}",
        "rust { fn twice(x:i64)->i64{x*2} fn bad()->i64{let x=twice(true); 42} }\nfn main()->Int{return 0}",
        "rust { fn bad()->i64{let x=3000000000; 42} }\nfn main()->Int{return 0}",
    ] {
        fixture.write("main.inx", source);
        let agent = fixture.cli(&["agent", "--path", "main.inx"]);
        assert_eq!(agent.status.code(), Some(1), "{source}: {agent:?}");
        let report: serde_json::Value = serde_json::from_slice(&agent.stdout).unwrap();
        assert_eq!(report["parser_decision"]["parser_id"], "inx", "{source}");
        assert!(
            report["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|diagnostic| {
                    diagnostic["code"] == "AGENT_PARSE_FAILED" && diagnostic["parser_id"] == "inx"
                }),
            "{source}: {report}"
        );
        for output in [
            fixture.cli(&["execute", "main.inx", "--verbose"]),
            fixture.cli(&["build", "--path", "main.inx", "--out", "rejected"]),
        ] {
            assert_eq!(output.status.code(), Some(1), "{source}: {output:?}");
            assert!(
                !String::from_utf8_lossy(&output.stderr)
                    .contains("Execution completed with result"),
                "{source}: {output:?}"
            );
        }
        assert!(!fixture.0.join("rejected").exists(), "{source}");
    }
}
