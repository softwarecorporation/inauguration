#![cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]

use std::{fs, process::Command};

#[test]
fn blood_executes_complete_files_and_refuses_partial_lowering() {
    let root = std::env::temp_dir().join(format!("in-blood-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_in"))
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap()
    };
    let path = root.join("main.blood");
    let binary = root.join("program");
    let build = || cli(&["build", "--path", "main.blood", "--out", "program"]);
    for (source, expected) in [
        (include_str!("../../apps/polyglot-sample/sample.blood"), 42),
        // The fresh application in anomalyco/blood tools/k2-stage2.sh.
        ("namespace app;\npub fn main() -> u8 { 37 }", 37),
        ("pub fn main() -> u8 { 9 + 4 * 3 }", 21),
        ("pub fn main() -> u8 { (9 + 4) * 3 }", 39),
        ("pub fn main() -> u8 { 25 - 8 - 3 }", 14),
        ("pub fn main() -> u8 { 250u8 + 5u8 }", 255),
        (
            "fn main() -> i64 { let masked = 53 & 15; (masked | 32) ^ 15 }",
            42,
        ),
        (
            "pub fn main() -> u8 { if test_value(3, false) { 7 } else { 0 } }
          priv fn test_value(x: i64, flag: bool) -> bool { return (x * 2 == 6) == flag; }",
            0,
        ),
    ] {
        fs::write(&path, source).unwrap();
        let agent = cli(&["agent", "--path", "main.blood"]);
        assert!(agent.status.success(), "{agent:?}");
        let report: serde_json::Value = serde_json::from_slice(&agent.stdout).unwrap();
        assert_eq!(report["parser_decision"]["parser_id"], "blood");
        if source.starts_with("namespace app;") {
            assert_eq!(report["core_ir_summary"]["identity"]["module"], "app");
        }
        let jit = cli(&["execute", "main.blood", "--verbose"]);
        assert_eq!(jit.status.success(), expected == 0, "{jit:?}");
        assert!(
            String::from_utf8_lossy(&jit.stderr).contains(&format!("Int({expected})")),
            "{jit:?}"
        );
        let output = build();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            Command::new(&binary).status().unwrap().code(),
            Some(expected)
        );
        fs::remove_file(&binary).unwrap();
    }
    for (source, reason) in [
        (
            "fn good() -> i64 { 1 }\nfn main( -> u8 { 2 }",
            "syntax error",
        ),
        (
            "fn main() -> u8 needs { std.sys.Host } { 0 }",
            "needs_clause",
        ),
        (
            "fn main() -> u8 { 1 } fn main() -> u8 { 2 }",
            "duplicate function",
        ),
        ("pub fn main() -> u8 { 256 }", "literal u8"),
        ("pub fn main() -> u8 { 255 + 1 - 1 }", "u8 range"),
        ("pub fn main() -> u8 { 1 - 2 + 3 }", "u8 range"),
        ("pub fn main() -> u8 { 2 * 128 }", "u8 range"),
        ("pub fn main() -> u8 { 1i64 + 2 }", "literal u8"),
        ("fn main() -> i64 { true & 1 }", "operand types"),
        (
            "fn main() -> u8 { if 1 { 2 } else { 3 } }",
            "boolean condition",
        ),
        (
            "fn main() -> i64 { twice(true) } fn twice(x: i64) -> i64 { x * 2 }",
            "argument type mismatch",
        ),
    ] {
        fs::write(&path, source).unwrap();
        let agent = cli(&["agent", "--path", "main.blood"]);
        assert!(!agent.status.success());
        let report: serde_json::Value = serde_json::from_slice(&agent.stdout).unwrap();
        let diagnostic = &report["diagnostics"][0];
        assert_eq!(diagnostic["code"], "AGENT_PARSE_FAILED");
        assert_eq!(diagnostic["parser_id"], "blood");
        assert!(diagnostic["message"].as_str().unwrap().contains(reason));
        for output in [cli(&["execute", "main.blood"]), build()] {
            let message = String::from_utf8_lossy(&output.stderr);
            assert!(
                !output.status.success() && message.contains(reason),
                "{source}: {output:?}"
            );
        }
        assert!(!binary.exists());
    }
    fs::remove_dir_all(root).unwrap();
}
