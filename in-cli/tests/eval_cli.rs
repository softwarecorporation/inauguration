#![cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]

use std::process::Command;

#[cfg(feature = "parse-extended")]
fn check_refused(file: &str, source: &str) {
    let path = std::env::temp_dir().join(format!("in-{}-{file}", std::process::id()));
    std::fs::write(&path, source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_in"))
        .args(["compile", "--path"])
        .arg(&path)
        .args([
            "--entry",
            "answer",
            "--target",
            "jit",
            "--out",
            "/dev/null",
            "--json",
        ])
        .output()
        .unwrap();
    std::fs::remove_file(path).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        output.status.code(),
        Some(1),
        "{file}: {}",
        report["eval_result"]
    );
    assert!(report["error"].as_str().is_some_and(|e| !e.is_empty()));
    assert!(report["eval_result"].is_null());
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_hare_inline_integer_returns() {
    check_integer_answers(&[
        ("literal.ha", "fn answer() int = { return 37; };", 37),
        (
            "precedence.ha",
            "fn answer() int = { return 9 + 4 * 3; };",
            21,
        ),
        ("group.ha", "fn answer() int = { return (9 + 4) * 3; };", 39),
        ("left.ha", "fn answer() int = { return 25 - 8 - 3; };", 14),
        (
            "negative.ha",
            "fn answer() int = { return 7 - 3 * 5; };",
            -8,
        ),
    ]);
    check_refused(
        "overflow.ha",
        "fn answer() int = { return 2147483647 + 1; };",
    );
    check_refused("effect.ha", "fn answer() int = { effect(); return 37; };");
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_php_incomplete_expressions() {
    check_diagnostic(
        "stored.php",
        "<?php function answer(): int { $fn = function () { return 42; }; return $fn(); }",
        "#unsupported-syntax:expression_statement",
    );
    check_diagnostic(
        "plain.php",
        "<?php function answer(): int { return match (7) { 7 => 42, default => 3 }; }",
        "#unsupported-syntax:return_statement",
    );
    check_refused(
        "match.php",
        "<?php function answer(): int { return match (7) { 7 => 9223372036854775807 + 1 - 9223372036854775807, default => 3 }; }",
    );
    check_refused(
        "closure.php",
        "<?php function answer(): int { return (function () { return 19 + 23; })(); return 9; }",
    );
    check_refused(
        "partial.php",
        "<?php function answer(): int { return 1.5; return 9; }",
    );
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_elixir_signed_minimum() {
    check_integer_answers(&[(
        "minimum.ex",
        "defmodule S do; def answer() do; -9223372036854775808; end; end",
        i64::MIN,
    )]);
    check_refused(
        "below-minimum.ex",
        "defmodule S do; def answer() do; -9223372036854775809; end; end",
    );
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_integer_proof_branches_calls_and_signs() {
    check_diagnostic(
        "branch.php",
        "<?php function answer(): int { if (1 < 2) { return 9223372036854775807 + 1 - 9223372036854775807; } return 42; }",
        "signed 64-bit integer range",
    );
    check_diagnostic(
        "recursive.php",
        "<?php function answer(): int { return answer(); }",
        "signed 64-bit integer range",
    );
    check_diagnostic(
        "negate-min.php",
        "<?php function answer(): int { return -(-9223372036854775807 - 1); }",
        "signed 64-bit integer range",
    );
    check_integer_answers(&[
        (
            "twice.php",
            "<?php function seven(): int { return 7; } function answer(): int { return seven() + 1 - seven(); }",
            1,
        ),
        (
            "twice.ex",
            "defmodule S do; def twice(n) do; n * 2; end; def answer() do; twice(3) + twice(8); end; end",
            22,
        ),
        (
            "negative.php",
            "<?php function answer(): int { return -1; }",
            -1,
        ),
        (
            "positive.php",
            "<?php function answer(): int { return +1; }",
            1,
        ),
        (
            "signed.ex",
            "defmodule S do; def answer() do; +3 - -4; end; end",
            7,
        ),
    ]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_php_and_elixir_integer_range() {
    check_diagnostic(
        "promotion.php",
        "<?php function answer(): int { $x = 9223372036854775807; $y = $x + 1; return $y - $x; }",
        "signed 64-bit integer range",
    );
    check_diagnostic(
        "bignum.ex",
        "defmodule S do; def answer() do; x = 2000000000; y = x * x; y * 3; end; end",
        "signed 64-bit integer range",
    );
    check_diagnostic(
        "call-promotion.php",
        "<?php function largest(): int { return 9223372036854775807; } function answer(): int { return largest() + 1 - largest(); }",
        "signed 64-bit integer range",
    );
    check_diagnostic(
        "call-bignum.ex",
        "defmodule S do; def product() do; 2000000000 * 2000000000; end; def answer() do; product() * 3; end; end",
        "signed 64-bit integer range",
    );
    check_integer_answers(&[
        (
            "call-exact.php",
            "<?php function large(): int { return 9223372036854775806; } function answer(): int { return large() + 1; }",
            i64::MAX,
        ),
        (
            "call-exact.ex",
            "defmodule S do; def product() do; 2000000000 * 2000000000; end; def answer() do; product() * 2; end; end",
            8_000_000_000_000_000_000,
        ),
        (
            "exact.php",
            "<?php function answer(): int { $x = 9223372036854775806; $y = $x + 1; return $y - $x; }",
            1,
        ),
        (
            "exact.ex",
            "defmodule S do; def answer() do; x = 2000000000; y = x * x; y * 2; end; end",
            8_000_000_000_000_000_000,
        ),
    ]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_php_binding_radix() {
    check_integer_answers(&[
        (
            "octal.php",
            "<?php function answer(): int { $x = 012; $y = $x + 1; return $y; }",
            11,
        ),
        (
            "decimal.php",
            "<?php function answer(): int { $x = 12; $y = $x + 1; return $y; }",
            13,
        ),
        (
            "radix.php",
            "<?php function answer(): int { $x = 0x10; $y = $x + 0b10; return $y + 0o10; }",
            26,
        ),
    ]);
    check_refused(
        "invalid-octal.php",
        "<?php function answer(): int { $x = 018; return $x; }",
    );
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_integer_bindings_on_every_front() {
    use inauguration::{
        language_support::LANGUAGE_SUPPORT, parser_registry::parser_id_from_extension,
    };
    let root =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/polyglot-bindings");
    let mut cases = Vec::new();
    for pattern in ["unary", "bound", "derived"] {
        let sources: std::collections::BTreeMap<String, String> =
            serde_json::from_slice(&std::fs::read(root.join(format!("{pattern}.json"))).unwrap())
                .unwrap();
        for front in LANGUAGE_SUPPORT.iter().filter(|f| f.parser_id.is_some()) {
            let ext = parser_id_from_extension(front.extensions[0])
                .unwrap()
                .default_extension();
            cases.push((format!("{pattern}.{ext}"), sources[ext].clone()));
        }
    }
    check_integer_answers(
        &cases
            .iter()
            .map(|(file, src)| (file.as_str(), src.as_str(), 42))
            .collect::<Vec<_>>(),
    );
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_unproved_bindings_stay_refused() {
    check_refused(
        "overflow.cr",
        "def answer() : Int32\n  x = 2147483647\n  y = x + 1\n  return y\nend",
    );
    check_refused("overflow.fs", "let answer () = let x = 2147483647 in x + 1");
    check_refused(
        "overflow.ml",
        "let answer () = let x = 4611686018427387903 in x + 1",
    );
    check_refused(
        "rounded.r",
        "answer <- function() { x <- 2000000000; y <- x * x; return(y + 1) }",
    );
    check_refused(
        "missing.clj",
        "(defn seed [] 37)\n(defn answer [] (let [x (missing)] (+ x 5)))",
    );
    check_refused(
        "effect.d",
        "int answer() { int x = 17; effect(); int y = x + 4; return y * 2; }",
    );
    check_refused(
        "postfix.php",
        "<?php function answer(): int { $x = 17; $y = $x++; return $y; }",
    );
    let programs: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../fixtures/polyglot-bindings/unary.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let cobol = programs["cob"].as_str().unwrap();
    check_diagnostic(
        "decimal.cob",
        &cobol.replace("s9(9) comp-5", "9(3)v99"),
        "COBOL storage",
    );
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_go_octal_index_binding() {
    check_integer_answers(&[(
        "octal-index.go",
        "package main\nfunc answer() int { a := []int{0,1,2,3,4,5,6,7,81}; i := 010; return a[i] }\n",
        81,
    )]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_unproven_collection_indices() {
    check_refused(
        "bounds.java",
        "class Sample { static int answer() { java.util.List<Integer> a = java.util.List.of(8,2); int i = 2; return a.get(i); } }",
    );
    for ty in ["[2]int", "[]int"] {
        check_refused(
            "bounds.go",
            &format!(
                "package main\nfunc answer() int {{ a := {ty}{{8,2}}; i := 2; return a[i] }}\n"
            ),
        );
    }
    check_refused(
        "changed.go",
        "package main\nfunc answer() int { a := []int{8,2}; i := 1; i += 1; return a[i] }\n",
    );
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_go_refused_composite_argument() {
    check_diagnostic(
        "argument.go",
        "package main\nfunc f(n int, a []string) int { return n }\nfunc answer() int { return f(11, []string{7}) }\n",
        "composite literal",
    );
    check_refused(
        "extra.go",
        "package main\nfunc f(n int) int { return n }\nfunc answer() int { return f(11, []string{7}) }\n",
    );
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_go_composite_element_types() {
    // Unsigned underflow followed by division gives i64::MAX on 64-bit Go.
    for ty in ["uint64", "uint"] {
        check_diagnostic(
            "unsigned-element.go",
            &format!(
                "package main\nfunc answer() {ty} {{ a := []{ty}{{0}}; return (a[0] - 1) / 2 }}\n"
            ),
            "unsigned Go collection element arithmetic",
        );
    }
    check_integer_answers(&[(
        "direct-uint64.go",
        "package main\nfunc answer() uint64 { a := []uint64{42}; return a[0] }\n",
        42,
    )]);
    // Go gives 0, not 256. Until the read carries uint8 through arithmetic,
    // refuse instead of performing the addition at machine width.
    check_diagnostic(
        "wrap-element.go",
        "package main\nfunc answer() uint8 { a := []uint8{255}; return a[0] + 1 }\n",
        "narrow Go collection element arithmetic",
    );
    check_refused(
        "element-local.go",
        "package main\nfunc answer() int8 { a := [1]int8{127}; n := a[0]; return n + 1 }\n",
    );
    check_integer_answers(&[(
        "direct-element.go",
        "package main\nfunc answer() uint8 { a := []uint8{255}; return a[0] }\n",
        255,
    )]);
    check_refused(
        "type.go",
        "package main\nfunc answer() int { a := []string{7}; return len(a) }\n",
    );
    check_refused(
        "overflow.go",
        "package main\nfunc answer() int { a := [2]uint8{1,256}; return len(a) }\n",
    );
    check_integer_answers(&[(
        "fits.go",
        "package main\nfunc answer() int { a := [2]uint8{1,255}; return len(a) }\n",
        2,
    )]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_typescript_inexact_numbers() {
    check_refused(
        "strict.ts",
        "function answer(): number { if (9007199254740992 === 9007199254740993) return 7; return 3; }",
    );
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_java_escaped_equals() {
    check_refused(
        "escape.java",
        r#"class Sample { static int answer() { String a = "\141"; if (a.equals("a")) return 7; return 3; } }"#,
    );
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_java_octal_literals() {
    check_integer_answers(&[(
        "octal.java",
        "class Sample { static int answer() { java.util.List<Integer> a = java.util.List.of(012); return a.get(0); } }",
        10,
    )]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_java_long_list_elements() {
    check_refused(
        "long.java",
        "class Sample { static int answer() { java.util.List<Integer> a = java.util.List.of(7L); return a.get(0); } }",
    );
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_java_abstract_instantiation() {
    check_refused(
        "abstract.java",
        "abstract class Sample { int x = 7; int scale(int n) { return x*n; } static int answer() { Sample p = new Sample(); return p.scale(3); } }",
    );
}

#[cfg(feature = "parse-extended")]
fn check_integer_answers(cases: &[(&str, &str, i64)]) {
    let mut failures = Vec::new();
    for &(file, source, expected) in cases {
        let (ok, report) = polyglot_report(file, source);
        let actual = &report["eval_result"]["Int"];
        if !ok || actual != expected {
            failures.push(format!(
                "{file}: expected {expected}, got {actual}: {}",
                report["error"]
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[cfg(feature = "parse-extended")]
fn check_diagnostic(file: &str, source: &str, reason: &str) {
    let path = std::env::temp_dir().join(format!("in-{}-{file}", std::process::id()));
    std::fs::write(&path, source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_in"))
        .args(["compile", "--path"])
        .arg(&path)
        .args([
            "--entry",
            "answer",
            "--target",
            "jit",
            "--out",
            "/dev/null",
            "--json",
        ])
        .output()
        .unwrap();
    std::fs::remove_file(path).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        output.status.code(),
        Some(1),
        "{file}: {}",
        report["eval_result"]
    );
    assert!(
        report["error"].as_str().is_some_and(|e| e.contains(reason)),
        "{}",
        report["error"]
    );
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_java_ternary_update_operand() {
    for update in ["n++", "--n"] {
        check_diagnostic(
            "operand.java",
            &format!(
                "class Sample {{ static int answer() {{ int n = 4; if (true ? {update} > 0 : false) return n; return 1; }} }}"
            ),
            "update",
        );
    }
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_java_unsupported_ternary_condition() {
    for keyword in ["if", "while"] {
        check_diagnostic(
            "condition.java",
            &format!(
                "class Sample {{ static int answer() {{ int i = 1; {keyword} (i > 0 ? 1.5 > 1 : false) return 7; return 3; }} }}"
            ),
            "ternary",
        );
    }
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_typescript_update_before_declaration() {
    for statement in ["if (true)", "while (x < 3)"] {
        for binding in ["let", "const"] {
            check_diagnostic(
                "shadow.ts",
                &format!(
                    "function answer(): number {{ let x = 1; {statement} {{ x++; {binding} x = 2; }} return x; }}"
                ),
                "before declaration",
            );
        }
    }
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_typescript_const_updates() {
    for update in ["x++", "--x"] {
        check_diagnostic(
            "constant.ts",
            &format!("function answer(): number {{ const x = 4; {update}; return x; }}"),
            "const binding",
        );
    }
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_typescript_update_precision() {
    check_diagnostic(
        "precision.ts",
        "function answer(): number { let x = 9007199254740992; x++; return x; }",
        "Number",
    );
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_go_duplicate_parameters() {
    check_diagnostic(
        "duplicate.go",
        "package main\nfunc f(x, x int) int { return x }\nfunc answer() int { return f(3,7) }\n",
        "duplicate Go parameter",
    );
    check_integer_answers(&[(
        "blank.go",
        "package main\nfunc f(_, _ int) int { return 9 }\nfunc answer() int { return f(3,7) }\n",
        9,
    )]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_arithmetic_precedence() {
    check_integer_answers(&[
        (
            "precedence.cr",
            "def answer : Int\n  return 9 + 4 * 3\nend\n",
            21,
        ),
        (
            "negative.cr",
            "def answer : Int\n  return 7 - 3 * 5\nend\n",
            -8,
        ),
        (
            "precedence.scala",
            "def answer(): Int = { 9 + 4 * 3 }\n",
            21,
        ),
        ("negative.scala", "def answer(): Int = { 7 - 3 * 5 }\n", -8),
        ("precedence.hc", "I64 answer() { return 9 + 4 * 3; }\n", 21),
        ("negative.hc", "I64 answer() { return 7 - 3 * 5; }\n", -8),
    ]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_standalone_updates() {
    check_integer_answers(&[
        (
            "postfix.js",
            "function answer() { let x = 1; x++; return x; }",
            2,
        ),
        (
            "increment.js",
            "function answer() { let x = 13; x++; return x; }",
            14,
        ),
        (
            "decrement.js",
            "function answer() { let x = 13; --x; return x; }",
            12,
        ),
        (
            "increment.java",
            "class Sample { static int answer() { int x = 13; x++; return x; } }\n",
            14,
        ),
        (
            "decrement.java",
            "class Sample { static int answer() { int x = 13; --x; return x; } }\n",
            12,
        ),
        (
            "increment.groovy",
            "class Sample { static int answer() { int x = 13; x++; return x } }\n",
            14,
        ),
        (
            "decrement.groovy",
            "class Sample { static int answer() { int x = 13; --x; return x } }\n",
            12,
        ),
        (
            "increment.cs",
            "class Program { public static int answer() { int x = 13; x++; return x; } }\n",
            14,
        ),
        (
            "decrement.cs",
            "class Program { public static int answer() { int x = 13; --x; return x; } }\n",
            12,
        ),
        (
            "increment.dart",
            "int answer() { int x = 13; x++; return x; }\n",
            14,
        ),
        (
            "decrement.dart",
            "int answer() { int x = 13; --x; return x; }\n",
            12,
        ),
    ]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_javascript_update_limits() {
    check_diagnostic(
        "constant.js",
        "function answer() { const x = 4; --x; return x; }",
        "const binding",
    );
    check_diagnostic(
        "precision.js",
        "function answer() { let x = 9007199254740992; x++; return x; }",
        "Number",
    );
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_dart_bitwise_expressions() {
    check_integer_answers(&[
        ("bits.dart", "int answer() { return 13 ^ 6; }\n", 11),
        ("shiftop.dart", "int answer() { return 3 << 2; }\n", 12),
    ]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_ruby_compounds_and_groovy_branch() {
    check_integer_answers(&[
        (
            "add.rb",
            "def answer\n  x = 13\n    x += 5\n    return x\nend\n",
            18,
        ),
        (
            "multiply.rb",
            "def answer\n  x = 13\n    x *= 3\n    return x\nend\n",
            39,
        ),
        (
            "branch.groovy",
            "class Sample { static int answer() { int x = 13; if (x > 2) { x = 7; } else { x = 9; }\n return x } }\n",
            7,
        ),
    ]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_go_base_case_only_returns_when_true() {
    check_integer_answers(&[(
        "control.go",
        "package main\nfunc sum(n int, acc int) int { if n == 0 { return acc }; return sum(n-1, acc+n) }\nfunc answer() int { return sum(4, 2) }\n",
        12,
    )]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_go_grouped_parameters() {
    check_integer_answers(&[
        (
            "recur.go",
            "package main\nfunc sum(n, acc int) int { if n == 0 { return acc }; return sum(n-1, acc+n) }\nfunc answer() int { return sum(4, 2) }\n",
            12,
        ),
        (
            "mixed.go",
            "package main\nfunc mix(a, b int, c int) int { return a-b*c }\nfunc answer() int { return mix(31, 7, 3) }\n",
            10,
        ),
    ]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_java_conditional_values() {
    check_integer_answers(&[
        (
            "ternary.java",
            "class Sample { static int answer() { return 3 > 5 ? 11 : 19; } }\n",
            19,
        ),
        (
            "choose.java",
            "class Sample { static int answer() { int a = 7; return a > 4 ? a * 3 : a - 2; } }\n",
            21,
        ),
        (
            "nested.java",
            "class Sample { static int answer() { int a = 2; return a > 5 ? 9 : a == 2 ? 6 : 4; } }\n",
            6,
        ),
    ]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_ocaml_operator_boundaries() {
    check_diagnostic(
        "operator.ml",
        "let answer () = 1--2\n",
        "OCaml infix operator",
    );
    check_refused("nested.ml", "let answer () = 4 * (1--2)\n");
    check_integer_answers(&[("subtract.ml", "let answer () = 1 - -2\n", 3)]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_typescript_update_statements() {
    check_integer_answers(&[
        (
            "increment.ts",
            "function answer(): number { let x = 13; x++; return x; }\n",
            14,
        ),
        (
            "decrement.ts",
            "function answer(): number { let x = 13; --x; return x; }\n",
            12,
        ),
        (
            "nested.ts",
            "function answer(): number { let a = 9; if (a > 4) { --a; } return a * 2; }\n",
            16,
        ),
    ]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_local_integer_updates() {
    for (file, template) in [
        (
            "local.cr",
            "def answer : Int32\n  total = 7\n  total UPDATE\n  return total\nend\n",
        ),
        (
            "local.d",
            "int answer() { int total = 7; total UPDATE; return total; }",
        ),
        (
            "local.jl",
            "function answer()\n  total = 7\n  total UPDATE\n  return total\nend\n",
        ),
        (
            "local.swift",
            "func answer() -> Int { var total = 7\n total UPDATE\n return total }",
        ),
        (
            "local.pl",
            "sub answer { my $total = 7; $total UPDATE; return $total; }",
        ),
        (
            "local.php",
            "<?php function answer(): int { $total = 7; $total UPDATE; return $total; }",
        ),
        (
            "local.lua",
            "function answer()\n local total = 7\n total UPDATE\n return total\nend",
        ),
        (
            "local.r",
            "answer <- function() { total <- 7; total UPDATE; return(total) }",
        ),
    ] {
        let assign = if template.contains('$') {
            "= $total * 5 - 3"
        } else {
            "= total * 5 - 3"
        };
        check_integer_answers(&[(file, &template.replace("UPDATE", assign), 32)]);
        if !matches!(file, "local.lua" | "local.r") {
            check_integer_answers(&[
                (file, &template.replace("UPDATE", "+= 4"), 11),
                (file, &template.replace("UPDATE", "*= 6"), 42),
            ]);
        }
    }
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_grouping_and_precedence() {
    for (file, template) in [
        ("expr.cr", "def answer : Int32\n  return EXPR\nend\n"),
        ("expr.d", "int answer() { return EXPR; }\n"),
        (
            "expr.erl",
            "-module(probe).\n-export([answer/0]).\nanswer() -> EXPR.\n",
        ),
        (
            "expr.ex",
            "defmodule Sample do\n  def answer do\n    EXPR\n  end\nend\n",
        ),
        ("expr.fs", "let answer () = EXPR\n"),
        ("expr.jl", "function answer()\n  return EXPR\nend\n"),
        ("expr.lua", "function answer()\n  return EXPR\nend\n"),
        ("expr.ml", "let answer () = EXPR\n"),
        (
            "expr.odin",
            "package main\nanswer :: proc() -> int { return EXPR }\n",
        ),
        ("expr.pl", "sub answer { return EXPR; }\n"),
        ("expr.r", "answer <- function() { return(EXPR) }\n"),
        (
            "expr.vb",
            "Module Sample\nFunction answer() As Integer\n  Return EXPR\nEnd Function\nEnd Module\n",
        ),
    ] {
        check_integer_answers(&[
            (file, &template.replace("EXPR", "(9 + 4) * 3"), 39),
            (file, &template.replace("EXPR", "9 + 4 * 3"), 21),
        ]);
    }
    check_integer_answers(&[
        ("group.clj", "(defn answer [] (* (+ 9 4) 3))\n", 39),
        ("precedence.clj", "(defn answer [] (+ 9 (* 4 3)))\n", 21),
        (
            "group.cr",
            "def answer : Int\n  return (9 + 4) * 3\nend\n",
            39,
        ),
        (
            "both.cr",
            "def answer : Int32\n  return (7 - 2) * (3 + 2)\nend\n",
            25,
        ),
    ]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_d_integer_operations() {
    for (body, expected) in [
        ("return 0x20 + 3;", 35),
        ("return 21 ^ 6;", 19),
        ("return 7 << 2;", 28),
        ("return 26 % 7;", 5),
        ("int n = 8; n++; return n;", 9),
        ("int n = 8; --n; return n;", 7),
        ("int n = 8; n %= 3; return n;", 2),
        ("int n = 8; n ^= 3; return n;", 11),
        ("int n = 8; n <<= 3; return n;", 64),
        ("\nint n = 2147483647;\nn++;\nreturn n;\n", -2147483648),
        ("int n = 8; if (n < 3) { n = 7; } return n;", 8),
        (
            "int n = 8; if (n > 3) { n = 7; } else { n = 2; } return n;",
            7,
        ),
        (
            "int n = 8; if (n < 3) { n = 7; } else { n = 2; } return n;",
            2,
        ),
        ("return 8 < 3 ? 11 : 17;", 17),
    ] {
        check_integer_answers(&[(
            "arithmetic.d",
            &format!("int answer() {{ {body} }}"),
            expected,
        )]);
    }
    check_refused(
        "effects.d",
        "int answer() { int n = 1; n++; side(); return n; }",
    );
    check_refused("effects.d", "int answer() {\nside();\nreturn 1;\n}");
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_integer_comparison_ternaries() {
    for (file, template) in [
        ("select.c", "int answer(void) { return EXPR; }"),
        ("select.cpp", "int answer() { return EXPR; }"),
        (
            "select.cs",
            "class Program { public static int answer() { return EXPR; } }",
        ),
        (
            "select.groovy",
            "class Sample { static int answer() { return EXPR } }",
        ),
        ("select.js", "function answer() { return EXPR; }"),
        ("select.ts", "function answer(): number { return EXPR; }"),
        ("select.dart", "int answer() { return EXPR; }"),
    ] {
        check_integer_answers(&[
            (file, &template.replace("EXPR", "4 > 9 ? 13 : 21"), 21),
            (file, &template.replace("EXPR", "4 < 9 ? 13 : 21"), 13),
        ]);
    }
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_dart_integer_operators() {
    check_integer_answers(&[
        ("hex.dart", "int answer() { return 0x2a + 1; }", 43),
        (
            "remainder.dart",
            "int answer() { int n = 17; n %= 6; return n; }",
            5,
        ),
        (
            "negative.dart",
            "int answer() { int n = -17; n %= 6; return n; }",
            1,
        ),
    ]);
    check_refused(
        "zero.dart",
        "int answer() { int n = 17; n %= 0; return n; }",
    );
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_clojure_integer_forms() {
    check_integer_answers(&[
        ("sum.clj", "(defn answer [] (+ 4 6 9))", 19),
        ("negate.clj", "(defn answer [] (- 13))", -13),
        ("choice.clj", "(defn answer [] (if (< 3 1) 5 7))", 7),
        ("binding.clj", "(defn answer [] (let [n 7] (* n 4)))", 28),
    ]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_typescript_array_length() {
    check_integer_answers(&[
        (
            "length.ts",
            "function answer(): number { const a: Array<number> = [8,2,13]; return a[a.length-1] + a[0]; }",
            21,
        ),
        (
            "field.ts",
            "class Meter { length = 9; } function answer(): number { const m = new Meter(); return m.length; }",
            9,
        ),
    ]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_typescript_inferred_instance_method() {
    check_integer_answers(&[(
        "method.ts",
        "class Point { x = 7; scale(n: number) { return this.x*n; } } function answer(): number { let p = new Point(); return p.scale(3); }",
        21,
    )]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_typescript_recursive_strict_comparison() {
    check_integer_answers(&[(
        "recur.ts",
        "function sum(n: number, acc: number): number { if (n === 0) return acc; return sum(n-1, acc+n); } function answer(): number { return sum(4, 2); }",
        12,
    )]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_java_integer_list_reads() {
    check_integer_answers(&[(
        "list.java",
        "class Sample { static int answer() { java.util.List<Integer> a = java.util.List.of(8,2,13); return a.get(a.size()-1) + a.get(0); } }",
        21,
    )]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_java_implicit_constructor() {
    check_integer_answers(&[(
        "method.java",
        "class Sample { int x = 7; int scale(int n) { return x*n; } static int answer() { Sample p = new Sample(); return p.scale(3); } }",
        21,
    )]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_java_string_equality() {
    check_integer_answers(&[(
        "text.java",
        "class Sample { static int answer() { String a = \"xy\"; if (a.equals(\"xyz\")) return 2; if ((a + \"z\").equals(\"xyz\")) return 7; return 3; } }",
        7,
    )]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_go_array_and_slice_indices() {
    check_integer_answers(&[
        (
            "offset.go",
            "package main\nfunc answer() int { a := [3]int{4, 7, 15}; i := 1; return a[i+1] - a[i-1] }\n",
            11,
        ),
        (
            "slice.go",
            "package main\nfunc answer() int { a := []int{8, 2, 13}; return a[len(a)-1] + a[0] }\n",
            21,
        ),
    ]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_conditional_loop_exit() {
    check_integer_answers(&[
        (
            "exit.go",
            "package main\nfunc answer() int { i := 0; for i < 7 { i += 1; if i == 4 { break } }; return i }\n",
            4,
        ),
        (
            "exit.java",
            "class Sample { static int answer() { int i = 0; while (i < 7) { i++; if (i == 4) break; } return i; } }",
            4,
        ),
        (
            "exit.ts",
            "function answer(): number { let i = 0; while (i < 7) { i++; if (i == 4) break; } return i; }",
            4,
        ),
    ]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_assignment_reads_previous_local() {
    check_integer_answers(&[
        (
            "assign.go",
            "package main\nfunc answer() int { x := 13; x = x * 3 + 2; return x }\n",
            41,
        ),
        (
            "assign.v",
            "module main\nfn answer() int { mut x := 13\n    x = x * 3 + 2\n    return x }\n",
            41,
        ),
    ]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_go_proven_unsigned_updates() {
    for ty in ["uint", "uint64", "uintptr"] {
        check_integer_answers(&[
            (
                "unsigned-fits.go",
                &format!(
                    "package main\nfunc answer() {ty} {{ var n {ty} = 7; n += 3; return n }}\n"
                ),
                10,
            ),
            (
                "parameter.go",
                &format!(
                    "package main\nfunc f(n {ty}) {ty} {{ n += 2; return n }}\nfunc answer() {ty} {{ return f(7) }}\n"
                ),
                9,
            ),
        ]);
        for update in ["n -= 8", "n += 9223372036854775807"] {
            let (ok, report) = polyglot_report(
                "range.go",
                &format!(
                    "package main\nfunc answer() {ty} {{ var n {ty} = 7; {update}; return n }}\n"
                ),
            );
            assert!(!ok, "{report}");
        }
    }
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_fixed_width_updates() {
    check_integer_answers(&[
        (
            "wrap.java",
            "class Sample { static int answer() { int x = 2147483647; x++; return x; } }",
            -2147483648,
        ),
        (
            "wrap.cs",
            "class Program { public static int answer() { int x = 2147483647; x += 1; return x; } }",
            -2147483648,
        ),
        (
            "uint.go",
            "package main\nfunc f(x uint8) uint8 { x += 1; return x }\nfunc answer() uint8 { return f(255) }\n",
            0,
        ),
        (
            "signed.go",
            "package main\nfunc f(x int8) int8 { x = x + 1; return x }\nfunc answer() int8 { return f(127) }\n",
            -128,
        ),
    ]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_holyc_mixed_initializer_precedence() {
    for (expr, expected) in [
        ("1 + 4 & 2", 1),
        ("2 << 1 * 3", 12),
        ("7 ^ 3 & 1", 6),
        ("1 | 2 + 1", 4),
        ("8 >> 1 + 1", 5),
    ] {
        check_integer_answers(&[(
            "mixed.hc",
            &format!("I64 answer() {{ I64 x = {expr}; return x; }}"),
            expected,
        )]);
    }
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_holyc_bitwise_initializers() {
    check_integer_answers(&[
        ("bit.hc", "I64 answer() { I64 x = 13 & 6; return x; }", 4),
        ("shift.hc", "I64 answer() { I64 x = 3 << 2; return x; }", 12),
    ]);
}

#[cfg(feature = "parse-extended")]
fn polyglot_report(file: &str, source: &str) -> (bool, serde_json::Value) {
    let path = std::env::temp_dir().join(format!("in-{}-{file}", std::process::id()));
    let entry = if file.ends_with(".blood") || file.ends_with(".icore") {
        "main"
    } else {
        "answer"
    };
    std::fs::write(&path, source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_in"))
        .args(["compile", "--path"])
        .arg(&path)
        .args([
            "--entry",
            entry,
            "--target",
            "jit",
            "--out",
            "/dev/null",
            "--json",
        ])
        .output()
        .unwrap();
    std::fs::remove_file(path).unwrap();
    (
        output.status.success(),
        serde_json::from_slice(&output.stdout).unwrap(),
    )
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_dart_constant_shift_counts() {
    check_integer_answers(&[
        ("shift.dart", "int answer() { return 3 << (1 + 2); }", 24),
        (
            "right.dart",
            "int answer() { return 32 >> (2 * 3 - 4); }",
            8,
        ),
    ]);
    for count in ["1 - 2", "8 * 8"] {
        let (ok, report) = polyglot_report(
            "unsafe.dart",
            &format!("int answer() {{ return 3 << ({count}); }}"),
        );
        assert!(
            !ok && report["error"]
                .as_str()
                .is_some_and(|s| s.contains("shift")),
            "{report}"
        );
    }
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_dart_shift_counts() {
    for count in [-1, 64] {
        let (ok, report) = polyglot_report(
            "count.dart",
            &format!("int answer() {{ return 3 << {count}; }}"),
        );
        assert!(
            !ok && report["error"]
                .as_str()
                .is_some_and(|e| e.contains("shift")),
            "{report}"
        );
    }
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_go_legacy_octal() {
    check_integer_answers(&[(
        "octal.go",
        "package main\nfunc answer() int { x := 3; x = x + 012; return x }\n",
        13,
    )]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_ruby_octal_update() {
    check_integer_answers(&[(
        "octal.rb",
        "def answer\n x = 3\n x += 012\n return x\nend\n",
        13,
    )]);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_ruby_escaped_update() {
    let (ok, report) = polyglot_report(
        "compare.rb",
        "def answer\n x = \"a\"\n x += \"\\nb\"\n return x == \"a\nb\"\nend\n",
    );
    assert!(ok, "{report}");
    assert_eq!(report["eval_result"]["Bool"], true);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_d_benchmark_answer() {
    native_benchmark_answer("d");
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_clojure_benchmark_answer() {
    native_benchmark_answer("clj");
}

#[cfg(feature = "parse-extended")]
fn native_benchmark_answer(extension: &str) {
    let sample = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("../apps/polyglot-sample/sample.{extension}"));
    let out = std::env::temp_dir().join(format!("in-{extension}-answer-{}", std::process::id()));
    let mut compile = Command::new(env!("CARGO_BIN_EXE_in"));
    compile
        .args([
            "compile", "--target", "native", "--entry", "answer", "--path",
        ])
        .arg(sample)
        .arg("--out")
        .arg(&out);
    #[cfg(target_os = "macos")]
    compile.args(["--linkage", "static-lib"]);
    assert!(compile.status().unwrap().success());
    #[cfg(target_os = "linux")]
    let status = Command::new(&out).status().unwrap();
    #[cfg(target_os = "macos")]
    let status = {
        let lib = out.with_extension("dylib");
        assert!(
            Command::new("cc")
                .arg("-shared")
                .arg(format!("-Wl,-force_load,{}", out.display()))
                .arg("-o")
                .arg(&lib)
                .status()
                .unwrap()
                .success()
        );
        let status = Command::new("python3")
            .args([
                "-c",
                "import ctypes,sys; sys.exit(ctypes.CDLL(sys.argv[1]).answer())",
            ])
            .arg(&lib)
            .status()
            .unwrap();
        std::fs::remove_file(lib).unwrap();
        status
    };
    std::fs::remove_file(out).unwrap();
    assert_eq!(status.code(), Some(42));
}

#[cfg(feature = "parse-extended")]
#[test]
fn nim_discard_runs_calls_once_and_preserves_result() {
    let path = std::env::temp_dir().join(format!("discard{}.nim", std::process::id()));
    std::fs::write(
        &path,
        r"proc report(x: int): int =
  echo x
  99
proc noop() = discard
proc run() =
  noop()
  discard report(17)
proc answer(): int =
  run()
  result = 42
  discard report(23)
",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_in"))
        .args(["compile", "--path"])
        .arg(&path)
        .args([
            "--entry",
            "answer",
            "--target",
            "jit",
            "--out",
            "/dev/null",
            "--json",
        ])
        .output()
        .unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let report: serde_json::Value =
        serde_json::from_str(stdout.strip_prefix("17\n23\n").unwrap()).unwrap();
    assert_eq!(report["eval_result"]["Int"], 42);
}

#[test]
fn invalid_source_utf8_seed_build_reports_path_and_byte() {
    use std::fs;
    let root = std::env::temp_dir().join(format!("in-seed-utf8-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let path = root.join("seed.in");
    let out = root.join("program");
    let build = || {
        Command::new(env!("CARGO_BIN_EXE_in"))
            .env_remove("IN_PARSER")
            .args(["build", "--path"])
            .arg(&path)
            .arg("--out")
            .arg(&out)
            .output()
            .unwrap()
    };
    fs::write(&path, b"// \xce\xbb\xff").unwrap();
    let invalid = build();
    assert!(!invalid.status.success() && !out.exists());
    let error = String::from_utf8_lossy(&invalid.stderr);
    assert!(
        error.contains(path.to_str().unwrap()) && error.contains("byte 5: invalid UTF-8"),
        "{invalid:?}"
    );
    fs::write(&path, "// λ界\nfn main() -> Int { return 42; }").unwrap();
    let valid = build();
    assert!(valid.status.success(), "{valid:?}");
    assert_eq!(Command::new(&out).status().unwrap().code(), Some(42));
    fs::remove_dir_all(root).unwrap();
}

#[cfg(feature = "parse-extended")]
#[test]
fn methods_update_receiver_fields_without_capturing_parameters() {
    let root = std::env::temp_dir().join(format!("in-receiver-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let mut results = Vec::new();
    for (file, source) in [
        (
            "counter.go",
            r"package main
type Counter struct { total int }
func (c *Counter) Add(self int) int {
    c.total += self
    return c.total
}
func (c *Counter) Subtract(total int) int {
    c.total = c.total - total
    return total
}
func answer() int {
    counter := Counter{total: 7}
    sum := counter.Add(8)
    amount := counter.Subtract(4)
    return sum * 100 + amount * 10 + counter.total
}",
        ),
        (
            "Counter.kt",
            r"class Counter {
    var total: Int = 7
    fun add(delta: Int): Int {
        total = total + delta
        return total
    }
    fun subtract(total: Int): Int {
        this.total = this.total - total
        return total
    }
}
fun answer(): Int {
    val counter = Counter()
    val sum = counter.add(8)
    val amount = counter.subtract(4)
    return sum * 100 + amount * 10 + counter.total
}",
        ),
        (
            "Counter.swift",
            r"struct Counter {
    var total: Int
    mutating func add(_ delta: Int) -> Int {
        total = total + delta
        return total
    }
    mutating func subtract(_ total: Int) -> Int {
        self.total = self.total - total
        return total
    }
}
func answer() -> Int {
    var counter = Counter(total: 7)
    let sum = counter.add(8)
    let amount = counter.subtract(4)
    let remaining = counter.total
    return sum * 100 + amount * 10 + remaining
}",
        ),
    ] {
        std::fs::write(root.join(file), source).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_in"))
            .current_dir(&root)
            .args([
                "compile",
                "--path",
                file,
                "--entry",
                "answer",
                "--target",
                "jit",
                "--out",
                "/dev/null",
                "--json",
            ])
            .output()
            .unwrap();
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        results.push((
            file,
            report["eval_result"]["Int"].as_i64(),
            report["error"].clone(),
        ));
    }
    std::fs::remove_dir_all(root).unwrap();
    assert!(
        results
            .iter()
            .all(|(_, value, error)| *value == Some(1551) && error.is_null()),
        "{results:?}"
    );
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_kotlin_field_boundaries() {
    for (literal, value) in [("1L", 1_i64), ("2147483648", 2147483648_i64)] {
        for expr in ["total", "take(total)"] {
            let source = format!(
                "fun take(n: Int): Int {{ return n }}\nclass Counter {{ var total = {literal}; fun value(): Int {{ return {expr} }} }}\nfun answer(): Int {{ val c = Counter(); return c.value() }}"
            );
            let (ok, report) = polyglot_report("wrong-field.kt", &source);
            assert!(!ok && report["eval_result"].is_null(), "{source}: {report}");
            assert!(
                report["error"]
                    .as_str()
                    .unwrap()
                    .contains("Kotlin type mismatch"),
                "{report}"
            );
        }
        for (param, expr, expected) in [
            ("Int", "total + 1", value + 1),
            ("Long", "take(total)", value),
        ] {
            let source = format!(
                "fun take(n: {param}): {param} {{ return n }}\nclass Counter {{ var total = {literal}; fun value(): Long {{ return {expr} }} }}\nfun answer(): Long {{ val c = Counter(); return c.value() }}"
            );
            let (ok, report) = polyglot_report("long-use.kt", &source);
            assert!(ok, "{source}: {report}");
            assert_eq!(report["eval_result"]["Int"], expected);
        }
    }
    for source in [
        "class Counter { var total = 1L; fun value(): Int { val n = 2; total = n; return 42 } }\nfun answer(): Int { val c = Counter(); return c.value() }",
        "class Counter { var total = 1L; fun value(): Int { return this.total } }\nfun answer(): Int { val c = Counter(); return c.value() }",
        "class Counter { var total = 1L }\nfun answer(): Int { val c = Counter(); return c.total }",
        "class Counter { var total: Short = 2; fun value(): Int { return total } }\nfun answer(): Int { val c = Counter(); return c.value() }",
    ] {
        let (ok, report) = polyglot_report("field-type.kt", source);
        assert!(!ok && report["eval_result"].is_null(), "{source}: {report}");
    }
    for (field, result, expected) in [("Long = 1L", "Long", 2), ("Byte = 2", "Int", 3)] {
        let source = format!(
            "class Counter {{ var total: {field}; fun value(): {result} {{ return total + 1 }} }}\nfun answer(): {result} {{ val c = Counter(); return c.value() }}"
        );
        let (ok, report) = polyglot_report("field-add.kt", &source);
        assert!(ok, "{source}: {report}");
        assert_eq!(report["eval_result"]["Int"], expected);
    }
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_kotlin_inferred_long_fields() {
    for fields in [
        "var total = 1L",
        "var total = 2147483648",
        "var total = 1L\n var offset: Int = 2\n var value = 2147483648",
    ] {
        let (ok, report) = polyglot_report(
            "inferred.kt",
            &format!("abstract class Counter {{ {fields} }}\nfun answer(): Int {{ return 42 }}"),
        );
        assert!(ok, "{fields}: {report}");
        assert_eq!(report["eval_result"]["Int"], 42);
    }
    for fields in [
        "var total = 9223372036854775808",
        "var total = 1L\n var offset: Int = 2147483648",
    ] {
        let (ok, report) = polyglot_report(
            "invalid-long.kt",
            &format!("abstract class Counter {{ {fields} }}\nfun answer(): Int {{ return 42 }}"),
        );
        assert!(!ok && report["eval_result"].is_null(), "{fields}: {report}");
    }
    let (ok, report) = polyglot_report(
        "read-long.kt",
        "class Counter {\n var total = 2147483648\n fun value(): Long { return total }\n}\nfun answer(): Long { val c = Counter(); return c.value() }",
    );
    assert!(ok, "{report}");
    assert_eq!(report["eval_result"]["Int"], 2147483648_i64);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_kotlin_abstract_receiver() {
    let (ok, report) = polyglot_report(
        "unused.kt",
        "abstract class Counter { var total: Int = 7 }\nfun answer(): Int { return 42 }",
    );
    assert!(ok, "{report}");
    assert_eq!(report["eval_result"]["Int"], 42);
    let (ok, report) = polyglot_report(
        "empty-constructor.kt",
        "abstract class Counter() { var total: Int = 0x7fff_ffff }\nfun answer(): Int { return 42 }",
    );
    assert!(ok, "{report}");
    assert_eq!(report["eval_result"]["Int"], 42);
    for value in ["2147483648", "1L"] {
        let (ok, report) = polyglot_report(
            "invalid-field.kt",
            &format!(
                "abstract class Counter {{ var total: Int = {value} }}\nfun answer(): Int {{ return 42 }}"
            ),
        );
        assert!(!ok && report["eval_result"].is_null(), "{value}: {report}");
        assert!(
            report["error"]
                .as_str()
                .unwrap()
                .contains("invalid Kotlin Int field initializer"),
            "{value}: {report}"
        );
    }
    let (ok, report) = polyglot_report(
        "abstract.kt",
        "abstract class Counter {\n var total: Int = 7\n fun value(): Int { return total }\n}\nfun answer(): Int { val c = Counter(); return c.value() }",
    );
    assert!(!ok && report["eval_result"].is_null(), "{report}");
    assert!(
        report["error"]
            .as_str()
            .unwrap()
            .contains("abstract Kotlin class: Counter"),
        "{report}"
    );
}

#[test]
fn scalar_compound_assignments_keep_the_previous_value() {
    let root = std::env::temp_dir().join(format!("in-compound-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let mut results = Vec::new();
    for (file, source) in [
        (
            "sample.go",
            "package main\nfunc answer() int { x := 13; x += 3; x *= 4; x -= 5; return x }",
        ),
        (
            "sample.v",
            "module main\nfn answer() int {\n mut x := 13\n x += 3\n x *= 4\n x -= 5\n return x\n}",
        ),
        (
            "sample.kt",
            "fun answer(): Int { var x: Int = 13; x += 3; x *= 4; x -= 5; return x }",
        ),
        (
            "sample.dart",
            "int answer() { int x = 13; x += 3; x *= 4; x -= 5; return x; }",
        ),
        (
            "bits.dart",
            "int answer() { int x = 13; x += 3; x *= 4; x -= 5; x ^= 6; x <<= 2; return x; }",
        ),
        (
            "Sample.java",
            "class Sample { static int answer() { int x = 13; x += 3; x *= 4; x -= 5; x %= 17; x ^= 6; x <<= 2; return x; } }",
        ),
        (
            "Sample.groovy",
            "class Sample { static int answer() { int x = 13; x += 3; x *= 4; x -= 5; x %= 17; x ^= 6; x <<= 2; return x } }",
        ),
        (
            "Program.cs",
            "class Program { public static int answer() { int x = 13; x += 3; x *= 4; x -= 5; x %= 17; x ^= 6; x <<= 2; return x; } }",
        ),
        (
            "sample.zig",
            "fn answer() i32 { var x: i32 = 13; x += 3; x *= 4; x -= 5; return x; }",
        ),
    ] {
        std::fs::write(root.join(file), source).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_in"))
            .current_dir(&root)
            .args([
                "compile",
                "--path",
                file,
                "--entry",
                "answer",
                "--target",
                "jit",
                "--out",
                "/dev/null",
                "--json",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{file}: {output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        results.push(report["eval_result"]["Int"].as_i64().unwrap());
    }
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(
        results,
        [59, 59, 59, 59, 244, 56, 56, 56, 59],
        "Go, V, Kotlin, Dart, Dart bits, Java, Groovy, C#, Zig"
    );
}

#[test]
fn c_family_ascii_character_literals_preserve_values() {
    let root = std::env::temp_dir().join(format!("in-char-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    for file in ["main.c", "main.cpp"] {
        std::fs::write(
            root.join(file),
            r"int main(void) {
                int c = ' ';
                while (c == ' ' || c == '\t' || c == '\r') c = '7';
                if (c < '0' || c > '9') return 1;
                if ('\'' != 39 || '\\' != 92 || '\0' != 0) return 2;
                if ('\101' != 'A' || '\x7f' != 127) return 3;
                return (c - '0') * 10 + '\n';
            }",
        )
        .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_in"))
            .current_dir(&root)
            .args([
                "compile",
                "--path",
                file,
                "--target",
                "jit",
                "--out",
                "/dev/null",
                "--json",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{file}: {output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["eval_result"]["Int"], 80, "{file}: {report}");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_kotlin_call_identity() {
    // Kotlin 2.1.21: top-level pick returns 41 in either order, member 42, local 43.
    let top = "fun pick(n: Int): Int { return n }";
    let member = "class Box { fun pick(n: Int): Int { return n + 1 } }";
    let local = "fun other(): Int { fun pick(n: Int): Int { return n + 2 }; return pick(41) }";
    // The same Kotlin result holds even when the member has no body.
    let abstract_member = "abstract class Box {\n    abstract fun pick(n: Int): Int\n}";
    for nested in [member, local, abstract_member] {
        for (a, b) in [(nested, top), (top, nested)] {
            let source = format!("{a}\n{b}\nfun answer(): Int {{ return pick(41) }}");
            let (ok, report) = polyglot_report("pick.kt", &source);
            assert!(ok, "{source}: {report}");
            assert_eq!(report["eval_result"]["Int"], 41, "{source}");
        }
    }
    for (nested, body, expected) in [
        (local, "return other()", 43),
        (member, "val b = Box(); return b.pick(41)", 42),
    ] {
        let source = format!("{top}\n{nested}\nfun answer(): Int {{ {body} }}");
        let (ok, report) = polyglot_report("pick.kt", &source);
        assert!(ok, "{source}: {report}");
        assert_eq!(report["eval_result"]["Int"], expected, "{source}");
    }
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_kotlin_class_separators() {
    // Kotlin 2.1.21 rejects all three missing class braces and prints 2
    // for compact and multiline classes with a real closing brace.
    for field in ["2 // }", "2 /* } */", "\"}\""] {
        let source = format!("class Box {{ var value = {field}\nfun answer(): Int {{ return 41 }}");
        let (ok, report) = polyglot_report("missing-brace.kt", &source);
        assert!(!ok && report["eval_result"].is_null(), "{source}: {report}");
        assert!(
            report["error"]
                .as_str()
                .unwrap()
                .contains("invalid Kotlin syntax"),
            "{report}"
        );
    }
    for body in [
        " var value = 2 ",
        " var value = 2 /* } */ ",
        "\n    var value = 2 // }\n",
    ] {
        let source =
            format!("class Box {{{body}}}\nfun answer(): Int {{ val b = Box(); return b.value }}");
        let (ok, report) = polyglot_report("real-brace.kt", &source);
        assert!(ok, "{source}: {report}");
        assert_eq!(report["eval_result"]["Int"], 2);
    }
    for body in [
        " fun read(): Int { val text = \"}\"; return 2 } ",
        "\n    fun read(): Int {\n        val text = \"}\"\n        return 2\n    }\n",
    ] {
        let source = format!("class Box {{{body}}}\nfun answer(): Int {{ return Box().read() }}");
        let (ok, report) = polyglot_report("string-brace.kt", &source);
        assert!(ok, "{source}: {report}");
        assert_eq!(report["eval_result"]["Int"], 2, "{source}");
    }
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_kotlin_constructor_expressions() {
    // Kotlin 2.1.21 prints 2 in each context and refuses abstract construction.
    let class = "class Box { var value: Int = 2; }";
    for program in [
        "fun answer(): Int { return Box().value }",
        "fun answer(): Int { if (true) { val b = Box(); return b.value }; return 0 }",
        "fun answer(): Int { var n = 0; while (n < 2) { val b = Box(); n = n + b.value }; return n }",
        "class Reader { fun read(): Int { return Box().value } }\nfun answer(): Int { val r = Reader(); return r.read() }",
    ] {
        let source = format!("{class}\n{program}");
        let (ok, report) = polyglot_report("constructor-expr.kt", &source);
        assert!(ok, "{source}: {report}");
        assert_eq!(report["eval_result"]["Int"], 2, "{source}");
    }
    let source = format!("abstract {class}\nfun answer(): Int {{ return Box().value }}");
    let (ok, report) = polyglot_report("constructor-expr.kt", &source);
    assert!(
        !ok && report["error"]
            .as_str()
            .unwrap()
            .contains("cannot construct abstract Kotlin class: Box"),
        "{report}"
    );
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_kotlin_class_scope() {
    // Kotlin 2.1.21 resolves read's parameter to the outer Box and prints 2.
    let source = "class Box { var value: Int = 2 }
fun read(b: Box): Int { return b.value }
fun other(): Int { class Box { var value: Byte = 2 }; return 0 }
fun answer(): Int { val b = Box(); return read(b) }";
    let (ok, report) = polyglot_report("class-scope.kt", source);
    assert!(ok, "{report}");
    assert_eq!(report["eval_result"]["Int"], 2);
    // Kotlin rejects the reverse: the local constructor produces a Byte field.
    let (ok, report) = polyglot_report(
        "class-scope.kt",
        "class Box { var value: Int = 2 }\nfun answer(): Int { class Box { var value: Byte = 3 }; val b = Box(); return b.value }",
    );
    assert!(
        !ok && report["error"]
            .as_str()
            .unwrap()
            .contains("expected Int, got Byte"),
        "{report}"
    );
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_kotlin_receiver_dispatch() {
    // Kotlin 2.1.21 prints 17 and 27 and rejects the duplicate in A.
    for (extra, call, expected) in [
        ("", "get", 17),
        ("; fun twice(): Int { return get() + get() }", "twice", 27),
    ] {
        let source = format!(
            "class A {{ var value = 1; fun get(): Int {{ return value }}{extra} }}\nclass B {{ var value = 7; fun get(): Int {{ return value }} }}\nfun answer(): Int {{ val a = A(); val b = B(); return a.{call}() * 10 + b.get() }}"
        );
        let (ok, report) = polyglot_report("dispatch.kt", &source);
        assert!(ok, "{source}: {report}");
        assert_eq!(report["eval_result"]["Int"], expected);
    }
    let (ok, report) = polyglot_report(
        "dispatch.kt",
        "class A { var value = 1; fun get(): Int { return value }; fun get(): Int { return 7 } }\nfun answer(): Int { return 42 }",
    );
    assert!(
        !ok && report["error"]
            .as_str()
            .unwrap()
            .contains("ambiguous Kotlin function: get"),
        "{report}"
    );
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_kotlin_local_classes() {
    // Kotlin 2.1.21 prints 2 for the local field and 5 for the distinct boxes.
    for (source, expected) in [
        (
            "fun answer(): Byte { class Box { var value: Byte = 2 }; val b = Box(); return b.value }",
            2,
        ),
        (
            "class Box { var value: Int = 2 }\nfun read(b: Box): Int { return b.value }\nfun other(): Byte { class Box { var value: Byte = 3 }; val b: Box = Box(); return b.value }\nfun answer(): Int { val b = Box(); return read(b) + other() }",
            5,
        ),
    ] {
        let (ok, report) = polyglot_report("local-class.kt", source);
        assert!(ok, "{source}: {report}");
        assert_eq!(report["eval_result"]["Int"], expected);
    }
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_kotlin_receiver_widths() {
    // Kotlin 2.1.21 returns 2 at the declared width and rejects each Int return.
    for ty in ["Byte", "Short"] {
        for ret in [ty, "Int"] {
            for body in [
                format!(
                    "fun read(b: Box): {ret} {{ return b.value }}\nfun answer(): {ret} {{ val b = Box(); return read(b) }}"
                ),
                format!("fun answer(): {ret} {{ val b = Box(); val c = b; return c.value }}"),
                format!(
                    "fun answer(): {ret} {{ val b = Box(); val c = b; val d = c; return d.value }}"
                ),
            ] {
                let source = format!("class Box {{ var value: {ty} = 2 }}\n{body}");
                let (ok, report) = polyglot_report("receiver-width.kt", &source);
                if ret == ty {
                    assert!(ok, "{source}: {report}");
                    assert_eq!(report["eval_result"]["Int"], 2);
                } else {
                    assert!(!ok && report["eval_result"].is_null(), "{source}: {report}");
                    assert!(
                        report["error"]
                            .as_str()
                            .unwrap()
                            .contains(&format!("expected Int, got {ty}")),
                        "{report}"
                    );
                }
            }
        }
    }
    // Kotlin 2.1.21 preserves the full Long result across a method call.
    let (ok, report) = polyglot_report(
        "receiver-width.kt",
        "class Box { var value: Long = 2147483648; fun get(): Long { return value } }\nfun answer(): Long { val b = Box(); return b.get() }",
    );
    assert!(ok, "{report}");
    assert_eq!(report["eval_result"]["Int"], 2147483648_i64);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_kotlin_integer_boundaries() {
    for ty in ["Byte", "Short"] {
        for body in [
            "return y",
            "val z = y; return z",
            "var x: Int = 0; x = y; return x",
        ] {
            let (ok, report) = polyglot_report(
                "narrow-return.kt",
                &format!("fun answer(): Int {{ val y: {ty} = 2; {body} }}"),
            );
            assert!(!ok && report["eval_result"].is_null(), "{ty}: {report}");
        }
        let (ok, report) = polyglot_report(
            "narrow-call.kt",
            &format!(
                "fun take(n: Int): Int {{ return n }}\nfun answer(): Int {{ val y: {ty} = 2; return take(y) }}"
            ),
        );
        assert!(!ok && report["eval_result"].is_null(), "{ty}: {report}");
        for (source, expected) in [
            (
                format!("fun answer(): {ty} {{ val y: {ty} = 2; return y }}"),
                2,
            ),
            (
                format!(
                    "fun take(n: {ty}): Int {{ return n + 1 }}\nfun answer(): Int {{ val y: {ty} = 2; return take(y) }}"
                ),
                3,
            ),
            (
                format!(
                    "fun take(n: Int): Int {{ return n }}\nfun answer(): Int {{ val y: {ty} = 2; return take(y + 1) }}"
                ),
                3,
            ),
        ] {
            let (ok, report) = polyglot_report("narrow.kt", &source);
            assert!(ok, "{source}: {report}");
            assert_eq!(report["eval_result"]["Int"], expected);
        }
    }
    for source in [
        "fun answer(): Int { var x: Int = 0; val y = 1L; x = y; return x }",
        "fun answer(): Long { val y = 2; return y }",
        "fun answer(): Int { val y = 2; val z: Byte = y; return z + 1 }",
        "fun answer(): Int { val y = 1L; return y + 1 }",
    ] {
        let (ok, report) = polyglot_report("wrong-width.kt", source);
        assert!(!ok && report["eval_result"].is_null(), "{source}: {report}");
    }
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_kotlin_val_reassignment() {
    for body in [
        "val y = 2; y = 0; return y",
        "var x: Int = 8; val y: Int = 2; y = 0; x /= y; return x",
        "var x: Int = 8; val y: Int = 2; if (x > 0) { y = 0 }; x /= y; return x",
    ] {
        let (ok, report) =
            polyglot_report("reassigned.kt", &format!("fun answer(): Int {{ {body} }}"));
        assert!(!ok && report["eval_result"].is_null(), "{body}: {report}");
        assert!(
            report["error"]
                .as_str()
                .unwrap()
                .contains("Kotlin val reassignment"),
            "{report}"
        );
    }
    let (ok, report) = polyglot_report(
        "shadow.kt",
        "fun answer(): Int { var x: Int = 8; val y: Int = 2; if (x > 0) { var y: Int = 1; y = 0 }; x /= y; return x }",
    );
    assert!(ok, "{report}");
    assert_eq!(report["eval_result"]["Int"], 4);
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_kotlin_compound_divisors() {
    for (start, op, expected) in [(8, "/=", -2), (8, "%=", 2), (-8, "%=", -2)] {
        let (ok, report) = polyglot_report(
            "negative.kt",
            &format!("fun answer(): Int {{ var x: Int = {start}; x {op} -3; return x }}"),
        );
        assert!(ok, "{report}");
        assert_eq!(report["eval_result"]["Int"], expected);
    }
    for (local, update, expected) in [
        ("val y: Byte = (2)", "/=", 4),
        ("val y: Short = (2)", "/=", 4),
        ("var y: Int = 2; if (false) { y = 0 }", "/=", 4),
        ("var y: Int = 2; if ((false)) { y = 0 }", "/=", 4),
        ("val y: Int = -2", "/=", -4),
        ("val y = -2", "/=", -4),
        ("val y: Int = (1 + 1)", "/=", 4),
        ("val y = (1 + 1)", "/=", 4),
        ("var y: Int = 2", "/=", 4),
        ("val y: Byte = 2", "/=", 4),
        ("val y: Short = 3", "%=", 2),
        ("var y: Byte = -2", "/=", -4),
    ] {
        let (ok, report) = polyglot_report(
            "local-divisor.kt",
            &format!("fun answer(): Int {{ var x: Int = 8; {local}; x {update} y; return x }}"),
        );
        assert!(ok, "{local}: {report}");
        assert_eq!(report["eval_result"]["Int"], expected, "{local}");
    }
    for local in [
        "val y: Byte = (1 + 1)",
        "val y: Short = (1 + 1)",
        "var y: Int = 2; y = 0",
        "var y: Int = 2; if (x > 0) { y = 0 }",
        "val y: Int = (1 - 1)",
        "val y: Long = 2L",
        "val y = 2L",
        "val y: Byte = 128",
    ] {
        let (ok, report) = polyglot_report(
            "unsafe-divisor.kt",
            &format!("fun answer(): Int {{ var x: Int = 8; {local}; x /= y; return x }}"),
        );
        assert!(!ok && report["eval_result"].is_null(), "{local}: {report}");
    }
    for (update, expected) in [
        ("/= y", 4),
        ("%= y", 0),
        ("+= 8 / (1 + 1)", 12),
        ("%= (y + 1)", 2),
    ] {
        let (ok, report) = polyglot_report(
            "divisor.kt",
            &format!(
                "fun answer(): Int {{ var x: Int = 8; val y: Int = 2; x {update}; return x }}"
            ),
        );
        assert!(ok, "{update}: {report}");
        assert_eq!(report["eval_result"]["Int"], expected, "{update}");
    }
    for update in ["/= y", "%= (1 - 1)", "/= (65536 * 65536)"] {
        let (ok, report) = polyglot_report(
            "zero.kt",
            &format!(
                "fun answer(): Int {{ var x: Int = 8; val y: Int = 0; x {update}; return x }}"
            ),
        );
        assert!(!ok && report["eval_result"].is_null(), "{update}: {report}");
    }
}

#[cfg(feature = "parse-extended")]
#[test]
fn polyglot_kotlin_compound_width() {
    for (rhs, expected) in [
        ("-1", 1),
        ("0x1", 3),
        ("0b1", 3),
        ("1_0", 12),
        ("-(x + 1)", -1),
        ("-2147483648", -2147483646),
    ] {
        let (ok, report) = polyglot_report(
            "int-operand.kt",
            &format!("fun answer(): Int {{ var x: Int = 2; x += {rhs}; return x }}"),
        );
        assert!(ok, "{rhs}: {report}");
        assert_eq!(report["eval_result"]["Int"], expected, "{rhs}");
    }
    for rhs in ["1L", "2147483648", "(1 + 2L)", "y"] {
        let local = if rhs == "y" { "val y = 1L;" } else { "" };
        let (ok, report) = polyglot_report(
            "wide-operand.kt",
            &format!("fun answer(): Int {{ var x: Int = 0; {local} x += {rhs}; return x }}"),
        );
        assert!(!ok && report["eval_result"].is_null(), "{rhs}: {report}");
        assert!(
            report["error"]
                .as_str()
                .unwrap()
                .contains("Kotlin compound assignment"),
            "{rhs}: {report}"
        );
    }
    let (ok, report) = polyglot_report(
        "intermediate.kt",
        "fun answer(): Int { var x: Int = 1; val y: Int = 2147483647; x += (y + 1) / 2; return x }",
    );
    assert!(ok, "{report}");
    assert_eq!(report["eval_result"]["Int"], -1073741823);
    for decl in ["var x: Int", "var x"] {
        let (ok, report) = polyglot_report(
            "wrap.kt",
            &format!("fun answer(): Int {{ {decl} = 2147483647; x += 1; return x }}"),
        );
        assert!(ok, "{report}");
        assert_eq!(report["eval_result"]["Int"], -2147483648_i64);
    }
    let (ok, report) = polyglot_report(
        "long.kt",
        "fun answer(): Long { var x: Long = 2147483647; x += 1; return x }",
    );
    assert!(!ok && report["eval_result"].is_null(), "{report}");
}

#[test]
fn human_and_canonical_sources_share_imports_types_and_results() {
    use std::fs;
    let root = std::env::temp_dir().join(format!("in-human-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_in"))
            .current_dir(&root)
            .env_remove("IN_PARSER")
            .args(args)
            .output()
            .unwrap()
    };
    fs::write(
        root.join("typed.in"),
        "fn add(a: Int, b: Int) -> Int { return a + b; }",
    )
    .unwrap();
    for (human, signature, expected) in [
        (
            include_str!("../../apps/in-sample/add.in"),
            "fn add(a: Int, b: Int) -> Int",
            5,
        ),
        (
            "add(a,b):\n  return a + b\nmain:\n  let total = if (add(7, 3.5) - 1) * 4 / 2 == 19.0 { 42 } else { 0 }\n  return total",
            "fn add(a: Int, b: Float) -> Float",
            42,
        ),
        (
            "import \"./typed.in\"\nmain:\n  let total = add(13, 29)\n  return total",
            "import \"./typed.in\";",
            42,
        ),
    ] {
        fs::write(root.join("human.in"), human).unwrap();
        let output = run(&["canonicalize", "--path", "human.in"]);
        assert!(output.status.success(), "{output:?}");
        let agent = String::from_utf8(output.stdout).unwrap();
        assert!(
            agent.contains(signature)
                && agent.contains("let total: Int")
                && agent.contains("fn main() -> Int"),
            "{agent}"
        );
        assert_eq!(agent.contains("fn add("), !human.starts_with("import"));
        fs::write(root.join("agent.in"), agent).unwrap();
        let check = run(&["canonicalize", "--path", "agent.in", "--check"]);
        assert!(check.status.success(), "{check:?}");
        for path in ["human.in", "agent.in"] {
            let jit = run(&[
                "compile",
                "--path",
                path,
                "--target",
                "jit",
                "--out",
                "/dev/null",
                "--json",
            ]);
            assert!(jit.status.success(), "{jit:?}");
            let report: serde_json::Value = serde_json::from_slice(&jit.stdout).unwrap();
            assert_eq!(report["execution_started"], true, "{report}");
            assert_eq!(report["eval_result"]["Int"], expected, "{report}");
            let build = run(&["build", "--path", path, "--out", "program"]);
            assert!(build.status.success(), "{build:?}");
            assert_eq!(
                Command::new(root.join("program")).status().unwrap().code(),
                Some(expected)
            );
            fs::remove_file(root.join("program")).unwrap();
        }
    }
    fs::write(
        root.join("human.in"),
        "import \"./typed.in\"\nmain:\n  let result: Int = add(true, 2)\n  return result",
    )
    .unwrap();
    let refused = run(&["canonicalize", "--path", "human.in"]);
    assert!(!refused.status.success() && refused.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("argument 1 of `add`"),
        "{refused:?}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn indexed_float_bits_emit_linkable_words_and_report_invalid_input() {
    let root = std::env::temp_dir().join(format!("in-word-bits-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("probe.in"),
        "fn probe(q: Int) -> f32 { return f32_from_bits(q[0]); }
         fn second(q: Int) -> f32 { return f32_from_bits(q[1]); }",
    )
    .unwrap();
    std::fs::write(
        root.join("invalid.in"),
        "fn probe(q: Int) -> f32 { return f32_from_bits(q > 0); }",
    )
    .unwrap();
    for (target, artifact, magic) in [
        ("aarch64-apple-darwin", "probe.a", b"!<arch>\n".as_slice()),
        ("x86_64-unknown-none", "probe.o", b"\x7fELF".as_slice()),
    ] {
        let compile = |source: &str, out: &str| {
            let output = Command::new(env!("CARGO_BIN_EXE_in"))
                .current_dir(&root)
                .args([
                    "compile",
                    "--path",
                    source,
                    "--target",
                    "native",
                    "--target-triple",
                    target,
                    "--linkage",
                    "static-lib",
                    "--profile",
                    "lean",
                    "--out",
                    out,
                    "--json",
                ])
                .output()
                .unwrap();
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["success"], output.status.success(), "{output:?}");
            report
        };
        let report = compile("probe.in", artifact);
        assert_eq!(report["success"], true, "{report}");
        assert!(
            std::fs::read(root.join(artifact))
                .unwrap()
                .starts_with(magic)
        );
        let refused = compile("invalid.in", "invalid.out");
        assert_eq!(refused["reason_code"], "verify-type-mismatch", "{refused}");
        assert_eq!(refused["success"], false);
        assert!(!root.join("invalid.out").exists());
    }
    // The guest returns software doubles in integer registers. Apple uses C floats.
    std::fs::write(
        root.join("caller.c"),
        r#"
        #ifdef __APPLE__
        typedef float result;
        #else
        typedef unsigned long result;
        #endif
        extern result probe(long *), second(long *);
        int main(void) {
            long words[] = {0x404000003f800000L, 0x40800000c0200000L};
            #ifdef __APPLE__
            return probe(words) != 1.0f || second(words) != -2.5f;
            #else
            return probe(words) != 0x3ff0000000000000UL || second(words) != 0xc004000000000000UL;
            #endif
        }
    "#,
    )
    .unwrap();
    let input = if cfg!(target_os = "macos") {
        "probe.a"
    } else {
        "probe.o"
    };
    assert!(
        Command::new("cc")
            .current_dir(&root)
            .args(["caller.c", input, "-o", "caller"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new(root.join("caller"))
            .status()
            .unwrap()
            .success()
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn selected_conformance_recovers_from_rejected_edits_without_stale_success() {
    use std::fs;
    let root = std::env::temp_dir().join(format!("in-recovery-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    for dir in ["in-cli", "scripts", "conformance"] {
        fs::create_dir(root.join(dir)).unwrap();
    }
    fs::write(root.join("in-cli/Cargo.toml"), "").unwrap();
    fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/run-conformance.sh"),
        root.join("scripts/run-conformance.sh"),
    )
    .unwrap();
    let fixture = "conformance/main.in";
    let source = root.join(fixture);
    let skipped = root.join("conformance/skipped.txt");
    let program = root.join("program");
    let run = |args: &[&str], success: bool| {
        let output = Command::new(env!("CARGO_BIN_EXE_in"))
            .current_dir(&root)
            .env("IN_BIN", env!("CARGO_BIN_EXE_in"))
            .env("NO_COLOR", "1")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.success(), success, "{output:?}");
        String::from_utf8([output.stdout, output.stderr].concat()).unwrap()
    };
    let test = ["test", fixture];
    let build = ["build", "--path", fixture, "--out", "program"];
    let check = |value| {
        fs::write(
            &source,
            format!("// @expect result: {value}\nfn main() -> Int {{ return {value}; }}"),
        )
        .unwrap();
        let report = run(&test, true);
        assert!(
            report.contains(&format!("PASS result: {value}")),
            "{report}"
        );
        assert!(report.contains("TOTAL: 1"));
        run(&build, true);
        assert_eq!(Command::new(&program).status().unwrap().code(), Some(value));
    };
    check(37);
    let accepted = fs::read(&program).unwrap();
    fs::write(
        &source,
        "// @expect result: 37\nfn main() -> Int { return 19; }",
    )
    .unwrap();
    let failure = run(&test, false);
    assert!(failure.contains("expected 37, got Int(19)"), "{failure}");
    fs::write(&skipped, fixture).unwrap();
    let empty = run(&test, false);
    assert!(empty.contains("TOTAL: 0") && empty.contains("No conformance fixtures selected"));
    fs::remove_file(skipped).unwrap();
    fs::write(&source, "fn main() -> Int { return 37;").unwrap();
    assert!(run(&test, false).contains("FAIL parse"));
    assert!(run(&build, false).contains("incomplete declaration"));
    assert_eq!(fs::read(&program).unwrap(), accepted);
    check(73);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn self_host_gate_rejects_ir_only_success() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root =
        std::env::temp_dir().join(format!("in-self-host-gate-{}-{stamp}", std::process::id()));
    for directory in ["in-cli/src", "apps/in-sample", "apps/icore-sample"] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
    }
    std::fs::write(
        root.join("in-cli/Cargo.toml"),
        "[package]\nname=\"self-host-gate-fixture\"\nversion=\"0.0.0\"\nedition=\"2024\"\n",
    )
    .unwrap();
    for name in ["hello.in", "agent-native.in", "try_catch.in"] {
        std::fs::write(
            root.join("apps/in-sample").join(name),
            "fn main() -> Int { return 0; }",
        )
        .unwrap();
    }
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../apps/icore-sample/min.icore"),
        root.join("apps/icore-sample/min.icore"),
    )
    .unwrap();
    let main = root.join("in-cli/src/main.rs");
    let unsupported = "struct Row;trait Other{type Output;}impl Other for Row{type Output=i64;}trait Factory{type Output;fn make()->Self::Output;}impl Factory for Row{type Output=<Self as Other>::Output;fn make()->Self::Output{42}}fn main()->i64{<Row as Factory>::make()}";
    std::fs::write(&main, unsupported).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_in"))
        .current_dir(&root)
        .args([
            "compile",
            "--path",
            "in-cli/src/main.rs",
            "--target",
            "jit",
            "--out",
            "/dev/null",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["success"], true, "{report}");
    assert_eq!(report["reason_code"], "jit-ir-only", "{report}");
    assert_eq!(report["backend_level"], "owned-core-ir-only", "{report}");
    assert_eq!(report["execution_started"], false, "{report}");

    for (source, expected) in [
        ("fn main()->i64{0}", "test ok: self-host compile"),
        (unsupported, "test failed: self-host compile"),
    ] {
        std::fs::write(&main, source).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_in"))
            .current_dir(&root)
            .env("IN_BIN", env!("CARGO_BIN_EXE_in"))
            .args(["test", "--serial"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(expected), "{output:?}");
        if source == unsupported {
            assert!(!output.status.success(), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("source-type-proof:"),
                "{output:?}"
            );
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn standalone_in_runs_without_an_external_toolchain() {
    use std::fs;
    let root = std::env::temp_dir().join(format!("in-standalone-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../conformance");
    // Both programs must work independently of which operations --emit c supports.
    for (fixture, expected) in [
        ("types/float32-arithmetic.in", 7),
        ("classes/class-array-repeat.in", 42),
    ] {
        fs::copy(fixtures.join(fixture), root.join("main.in")).unwrap();
        let cli = |args: &[&str]| {
            let output = Command::new(env!("CARGO_BIN_EXE_in"))
                .current_dir(&root)
                .env("PATH", &root)
                .args(args)
                .args(["--path", "main.in"])
                .output()
                .unwrap();
            assert!(output.status.success(), "{fixture}: {output:?}");
            output.stdout
        };
        let jit = cli(&["compile", "--target", "jit", "--out", "/dev/null", "--json"]);
        let report: serde_json::Value = serde_json::from_slice(&jit).unwrap();
        assert_eq!(report["execution_started"], true, "{fixture}: {report}");
        assert_eq!(
            report["eval_result"]["Int"], expected,
            "{fixture}: {report}"
        );
        cli(&["build", "--out", "program"]);
        let native = root.join("program");
        let status = Command::new(&native).env("PATH", &root).status().unwrap();
        assert_eq!(status.code(), Some(expected), "{fixture}");
        fs::remove_file(native).unwrap();
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn result_channel_captures_void_and_float() {
    let root = std::env::temp_dir().join(format!("in-result-types-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let source = root.join("main.in");
    let native = root.join("native");
    let frame = root.join("result");
    let in_bin = env!("CARGO_BIN_EXE_in");
    for (program, tag, bits) in [
        ("fn main()->void{return;}", 3u8, 0u64),
        ("fn main()->void{let value = 7;return;}", 3u8, 0u64),
        ("fn main()->Float{return 3.75;}", 4u8, 3.75f64.to_bits()),
        ("fn main()->Float{return 0.1;}", 4u8, 0.1f64.to_bits()),
        ("fn main()->Float{return -0.0;}", 4u8, (-0.0f64).to_bits()),
        ("fn main()->Float{return 2.5 + 3.5;}", 4u8, 6.0f64.to_bits()),
    ] {
        std::fs::write(&source, program).unwrap();
        let build = Command::new(in_bin)
            .args(["build", "--path"])
            .arg(&source)
            .arg("--out")
            .arg(&native)
            .arg("--result-channel")
            .output()
            .unwrap();
        assert!(build.status.success(), "{program}: {build:?}");
        let mut expected = b"INR1".to_vec();
        expected.push(tag);
        expected.extend_from_slice(&bits.to_le_bytes());
        for args in [
            vec![
                in_bin,
                "execute",
                source.to_str().unwrap(),
                "--result-channel",
            ],
            vec![native.to_str().unwrap()],
        ] {
            let output = Command::new("sh")
                .args(["-c", "exec \"$@\" 3>\"$FRAME\"", "sh"])
                .args(args)
                .env("FRAME", &frame)
                .output()
                .unwrap();
            assert!(output.status.success(), "{program}: {output:?}");
            assert_eq!(std::fs::read(&frame).unwrap(), expected, "{program}");
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn result_channel_captures_executed_native_and_jit_values() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("in-result-{}-{stamp}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let source = root.join("main.in");
    let native = root.join("native");
    let frame = root.join("result");
    let in_bin = env!("CARGO_BIN_EXE_in");
    for (typ, value, tag, expected) in [
        ("Int", "263", 1, 263i64),
        ("Int", "-257", 1, -257i64),
        ("Bool", "true", 2, 1i64),
        ("Bool", "false", 2, 0i64),
    ] {
        std::fs::write(&source, format!("fn main()->{typ}{{return {value};}}")).unwrap();
        let build = Command::new(in_bin)
            .arg("build")
            .arg("--path")
            .arg(&source)
            .arg("--out")
            .arg(&native)
            .arg("--result-channel")
            .output()
            .unwrap();
        assert!(build.status.success(), "{build:?}");
        let mut expected_frame = b"INR1".to_vec();
        expected_frame.push(tag);
        expected_frame.extend_from_slice(&expected.to_le_bytes());
        for args in [
            vec![
                in_bin,
                "execute",
                source.to_str().unwrap(),
                "--result-channel",
            ],
            vec![native.to_str().unwrap()],
        ] {
            let output = Command::new("sh")
                .args(["-c", "exec \"$@\" 3>\"$FRAME\"", "sh"])
                .args(args)
                .env("FRAME", &frame)
                .output()
                .unwrap();
            assert_eq!(std::fs::read(&frame).unwrap(), expected_frame, "{output:?}");
        }
        let output = Command::new("sh")
            .args(["-c", "exec \"$1\" 3>\"$FRAME\"", "sh"])
            .arg(&native)
            .env("FRAME", &frame)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some((expected as u8).into()));
        let closed = Command::new("sh")
            .args(["-c", "exec \"$1\" 3>&-", "sh"])
            .arg(&native)
            .output()
            .unwrap();
        assert_eq!(closed.status.code(), Some(125));
        let plain_build = Command::new(in_bin)
            .arg("build")
            .arg("--path")
            .arg(&source)
            .arg("--out")
            .arg(&native)
            .output()
            .unwrap();
        assert!(plain_build.status.success(), "{plain_build:?}");
        let plain = Command::new("sh")
            .args(["-c", "exec \"$1\" 3>&-", "sh"])
            .arg(&native)
            .output()
            .unwrap();
        assert_eq!(plain.status.code(), Some((expected as u8).into()));
    }
    std::fs::write(&source, "fn main()->Int{throw 9;return 1;}").unwrap();
    let build = Command::new(in_bin)
        .arg("build")
        .arg("--path")
        .arg(&source)
        .arg("--out")
        .arg(&native)
        .arg("--result-channel")
        .output()
        .unwrap();
    assert!(build.status.success(), "{build:?}");
    let output = Command::new("sh")
        .args(["-c", "exec \"$1\" 3>\"$FRAME\"", "sh"])
        .arg(&native)
        .env("FRAME", &frame)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(std::fs::read(&frame).unwrap().is_empty());
    std::fs::remove_file(&native).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

/// Run a command with descriptor 3 captured to `frame`, as the backend
/// differential does.
fn with_result_channel(command: &Command, frame: &std::path::Path) -> std::process::Output {
    let mut shell = Command::new("sh");
    shell.args(["-c", "exec \"$@\" 3>\"$FRAME\"", "sh"]);
    shell.arg(command.get_program());
    shell.args(command.get_args());
    for (key, value) in command.get_envs() {
        if let Some(value) = value {
            shell.env(key, value);
        }
    }
    shell.env("FRAME", frame).output().unwrap()
}

#[test]
fn rust_option_branches_infer_only_matching_payloads() {
    let root = std::env::temp_dir().join(format!("in-option-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let source = root.join("main.rs");
    let native = root.join("native");
    let frame = root.join("result");
    let bin = env!("CARGO_BIN_EXE_in");
    std::fs::write(
        &source,
        r#"
        fn relay(p: bool, v: Option<u16>) -> Option<u16> {
            let x = if p { v } else { None };
            x
        }
        fn select(p: bool, v: Option<u16>) -> Option<u16> {
            let x = match p { true => None, false => v };
            x
        }
        fn read(v: Option<u16>) -> i64 {
            match v { Some(n) => n as i64, None => 17 }
        }
        fn main() -> i64 {
            read(relay(true, Some(56789u16))) + 100000 * read(relay(false, Some(123u16)))
                + 10000000 * read(select(true, Some(456u16)))
                + 1000000000 * read(select(false, Some(43210u16)))
        }
    "#,
    )
    .unwrap();
    let build = Command::new(bin)
        .args(["build", "--path"])
        .arg(&source)
        .arg("--out")
        .arg(&native)
        .arg("--result-channel")
        .output()
        .unwrap();
    assert!(build.status.success(), "{build:?}");
    let mut expected = b"INR1\x01".to_vec();
    expected.extend_from_slice(&43_210_171_756_789i64.to_le_bytes());
    for command in [
        Command::new(bin)
            .arg("execute")
            .arg(&source)
            .arg("--result-channel"),
        &mut Command::new(&native),
    ] {
        let output = with_result_channel(command, &frame);
        assert_eq!(std::fs::read(&frame).unwrap(), expected, "{output:?}");
    }
    for value in [
        "if p { a } else { b }",
        "match p { true => b, false => a }",
        "if p { None } else { None }",
    ] {
        std::fs::write(&source, format!("fn probe(p:bool,a:Option<u16>,b:Option<u8>)->i64{{let x={value};match x{{Some(_)=>1,None=>0}}}} fn main()->i64{{probe(true,None,None)}}")).unwrap();
        let output = with_result_channel(
            Command::new(bin)
                .arg("execute")
                .arg(&source)
                .arg("--result-channel"),
            &frame,
        );
        assert!(
            !output.status.success() && std::fs::read(&frame).unwrap().is_empty(),
            "{value}: {output:?}"
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

fn string_record(text: &str) -> Vec<u8> {
    let mut record = b"INR1".to_vec();
    record.push(5);
    record.extend_from_slice(&(text.len() as u64).to_le_bytes());
    record.extend_from_slice(text.as_bytes());
    record
}

#[test]
fn result_channel_captures_string_results() {
    let root = std::env::temp_dir().join(format!("in-result-string-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let source = root.join("main.in");
    let native = root.join("native");
    let frame = root.join("result");
    let in_bin = env!("CARGO_BIN_EXE_in");
    for (program, text) in [
        ("fn main()->String{return \"hello\";}", "hello"),
        ("fn main()->String{return \"\";}", ""),
        ("fn main()->String{return \"λ雪\0!\";}", "λ雪\0!"),
        (
            "fn greet(name:String,depth:Int)->String{if depth>0{return greet(name, depth - 1);}return \"hello \"+name;}\nfn main()->String{return greet(\"world\",1);}",
            "hello world",
        ),
        (
            "class Dog{name:String}\nfn main()->String{let d=Dog{name:\"Rex\"};if d.name==\"Rex\"{return \"woof\";}return \"?\";}",
            "woof",
        ),
    ] {
        std::fs::write(&source, program).unwrap();
        let build = Command::new(in_bin)
            .args(["build", "--path"])
            .arg(&source)
            .arg("--out")
            .arg(&native)
            .arg("--result-channel")
            .output()
            .unwrap();
        assert!(build.status.success(), "{program}: {build:?}");
        let captures = |command: &Command| {
            std::fs::remove_file(&frame).ok();
            let output = with_result_channel(command, &frame);
            assert!(output.status.success(), "{program}: {output:?}");
            assert_eq!(
                std::fs::read(&frame).unwrap(),
                string_record(text),
                "{program}"
            );
        };
        let mut execute = Command::new(in_bin);
        execute
            .args(["execute"])
            .arg(&source)
            .arg("--result-channel");
        captures(&execute);
        captures(&Command::new(&native));
        // Without the channel the entry is still accepted and exits 0.
        let plain_build = Command::new(in_bin)
            .args(["build", "--path"])
            .arg(&source)
            .arg("--out")
            .arg(&native)
            .output()
            .unwrap();
        assert!(plain_build.status.success(), "{program}: {plain_build:?}");
        assert_eq!(
            Command::new(&native).output().unwrap().status.code(),
            Some(0)
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn backend_differential_agrees_on_previously_refused_fixtures() {
    let root = std::env::temp_dir().join(format!("in-refused-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let native = root.join("native");
    let frames = [root.join("jit.frame"), root.join("native.frame")];
    let in_bin = env!("CARGO_BIN_EXE_in");
    let conformance = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../conformance");
    // Refused by a native build before String results reached the result
    // channel and the string and print routines were embedded.
    for fixture in [
        "classes/class-basic.in",
        "classes/class-extends.in",
        "classes/class-interface-dispatch.in",
        "classes/class-method-override.in",
        "classes/interface-basic.in",
        "control-flow/match-string.in",
        "errors/throw-caught.in",
        "errors/throw-from-function.in",
        "errors/throw.in",
        "errors/try-catch.in",
        "functions/string-return.in",
        "runtime/print.in",
        "runtime/string-ops.in",
        "types/string-aliases.in",
        "types/string-concat.in",
    ] {
        let source = conformance.join(fixture);
        let build = Command::new(in_bin)
            .args(["build", "--path"])
            .arg(&source)
            .arg("--out")
            .arg(&native)
            .arg("--result-channel")
            .output()
            .unwrap();
        assert!(build.status.success(), "{fixture}: {build:?}");
        let mut execute = Command::new(in_bin);
        execute
            .args(["execute"])
            .arg(&source)
            .arg("--result-channel");
        let run = Command::new(&native);
        let outputs = [
            with_result_channel(&execute, &frames[0]),
            with_result_channel(&run, &frames[1]),
        ];
        let records = [
            std::fs::read(&frames[0]).unwrap(),
            std::fs::read(&frames[1]).unwrap(),
        ];
        assert!(!records[0].is_empty(), "{fixture}: {:?}", outputs[0]);
        assert_eq!(records[0], records[1], "{fixture}");
        assert_eq!(outputs[0].stdout, outputs[1].stdout, "{fixture}");
        // The process status is the entry's value for Int and Bool, and 0
        // for every other type. The JIT command reports a nonzero program
        // status as its own failure.
        let status = match records[1][4] {
            1 | 2 => i64::from_le_bytes(records[1][5..13].try_into().unwrap()) & 255,
            _ => 0,
        };
        assert_eq!(outputs[1].status.code(), Some(status as i32), "{fixture}");
        assert_eq!(
            outputs[0].status.success(),
            status == 0,
            "{fixture}: {:?}",
            outputs[0]
        );
        if status != 0 {
            let stderr = String::from_utf8_lossy(&outputs[0].stderr);
            assert!(
                stderr.contains(&format!("program exited with status {status}")),
                "{fixture}: {stderr}"
            );
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn eval_preserves_zero_unit_prints_and_missing_values() {
    let socket =
        std::env::temp_dir().join(format!("in-eval-test-{}-absent.sock", std::process::id()));
    assert!(!socket.exists());
    for (parser, source, status, stdout, error) in [
        ("rust", "0", 0, "0\n", ""),
        ("javascript", "1.5", 0, "1.5\n", ""),
        ("javascript", "1.5e2", 0, "150\n", ""),
        ("javascript", "1.5 + 2.5", 0, "4\n", ""),
        ("javascript", "-1.5", 0, "-1.5\n", ""),
        ("rust", "fn main(){}", 0, "", ""),
        ("javascript", "print(\"hi\")", 0, "hi", ""),
        ("javascript", "console.log(\"hi\")", 0, "hi", ""),
        ("nim", "1 + 2", 0, "3\n", ""),
        ("nim", "echo \"hi\"", 0, "hi\n", ""),
        ("nim", "echo 42", 0, "42\n", ""),
        ("nim", "echo\"hi\"", 0, "hi\n", ""),
        ("nim", "1 + 2 * 3", 0, "7\n", ""),
        ("nim", "1 / 2", 0, "0.5\n", ""),
        ("nim", "1 + 1 / 2", 0, "1.5\n", ""),
        ("nim", "\"a\" & \"b\"", 0, "ab\n", ""),
        ("nim", "true", 0, "true\n", ""),
        ("nim", "1 < 2", 0, "true\n", ""),
        ("nim", "\"hi\"", 0, "hi\n", ""),
        ("javascript", "1 +", 1, "", ""),
        ("rust", "struct Empty{}", 1, "", "module has no functions"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_in"))
            .env("IN_DAEMON_SOCKET", &socket)
            .args(["eval", "--parser", parser, "--", source])
            .output()
            .expect("execute eval");
        assert_eq!(
            output.status.code(),
            Some(status),
            "{parser}: {source}: {output:?}"
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            stdout,
            "{parser}: {source}"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(error),
            "{parser}: {source}: {output:?}"
        );
    }
}

fn eval_with_fake_daemon(
    args: &[&str],
    response: serde_json::Value,
) -> (std::process::Output, Vec<serde_json::Value>) {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    };
    use std::time::{Duration, Instant};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let socket = std::env::temp_dir().join(format!(
        "in-fake-eval-{}-{}.sock",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let listener = UnixListener::bind(&socket).expect("bind isolated eval socket");
    listener.set_nonblocking(true).unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let server_done = done.clone();
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut requests = Vec::new();
        while !server_done.load(Ordering::Acquire) && Instant::now() < deadline {
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(error) => panic!("accept fake daemon request: {error}"),
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            let answer = if request["command"] == "ping" {
                serde_json::json!({"success":true})
            } else {
                assert_eq!(request["command"], "eval");
                requests.push(request);
                response.clone()
            };
            writeln!(stream, "{answer}").unwrap();
        }
        requests
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_in"))
        .env("IN_DAEMON_SOCKET", &socket)
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn isolated eval client");
    let deadline = Instant::now() + Duration::from_secs(15);
    let timed_out = loop {
        if child.try_wait().unwrap().is_some() {
            break false;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            break true;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let output = child.wait_with_output().unwrap();
    done.store(true, Ordering::Release);
    let requests = server.join().unwrap();
    std::fs::remove_file(socket).unwrap();
    assert!(!timed_out, "eval client exceeded deadline: {output:?}");
    (output, requests)
}

#[test]
fn daemon_receives_resolved_parser_for_inferred_and_auto_sources() {
    for (source, expected_parser) in [
        ("fn main()->i64{42}", "rust"),
        ("function main(){return 1.5;}", "javascript"),
    ] {
        for automatic in [false, true] {
            let args = if automatic {
                vec!["eval", "--parser", "auto", source]
            } else {
                vec!["eval", source]
            };
            let (output, requests) = eval_with_fake_daemon(
                &args,
                serde_json::json!({"success":true,"result":42,"eval_result":{"Int":42}}),
            );
            assert!(output.status.success(), "{output:?}");
            assert_eq!(requests.len(), 1, "{source}: {requests:?}");
            assert_eq!(requests[0]["parser"], expected_parser);
            assert_eq!(requests[0]["code"], source);
        }
    }
}

#[test]
fn daemon_typed_and_legacy_results_render_without_replaying_requests() {
    for (response, expected) in [
        (
            serde_json::json!({"success":true,"result":0,"eval_result":{"Int":0}}),
            "0\n",
        ),
        (
            serde_json::json!({"success":true,"result":1,"eval_result":{"Bool":true}}),
            "true\n",
        ),
        (
            serde_json::json!({"success":true,"eval_result":{"Float":1.5}}),
            "1.5\n",
        ),
        (
            serde_json::json!({"success":true,"eval_result":{"Str":"héllo"}}),
            "héllo\n",
        ),
        (serde_json::json!({"success":true,"result":0}), "0\n"),
    ] {
        let (output, requests) = eval_with_fake_daemon(&["eval", "--parser", "in", "1"], response);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
        assert_eq!(requests.len(), 1, "{requests:?}");
    }
}

#[test]
fn daemon_missing_expression_value_is_an_error_without_statement_retry() {
    let (output, requests) = eval_with_fake_daemon(
        &["eval", "--parser", "in", "1 + 2"],
        serde_json::json!({"success":true,"execution_started":true}),
    );
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("eval expression produced no value"));
    assert_eq!(
        requests.len(),
        1,
        "statement fallback replayed expression: {requests:?}"
    );
}

#[test]
fn daemon_replays_source_output_before_value_and_error_without_retry() {
    for (response, success, stdout) in [
        (
            serde_json::json!({"success":true,"output":"hé\0","eval_result":{"Int":42}}),
            true,
            "hé\x0042\n",
        ),
        (
            serde_json::json!({"success":false,"output":"before","execution_started":true,"error":"program failed"}),
            false,
            "before",
        ),
    ] {
        let (output, requests) =
            eval_with_fake_daemon(&["eval", "--parser", "in", "1+2"], response);
        assert_eq!(output.status.success(), success, "{output:?}");
        assert_eq!(output.stdout, stdout.as_bytes());
        assert_eq!(
            requests.len(),
            1,
            "printed request was replayed: {requests:?}"
        );
        if !success {
            assert!(String::from_utf8_lossy(&output.stderr).contains("program failed"));
        }
    }
}

#[test]
fn daemon_runtime_error_without_output_is_not_replayed() {
    let (output, requests) = eval_with_fake_daemon(
        &["eval", "--parser", "in", "1+2"],
        serde_json::json!({"success":false,"execution_started":true,"error":"runtime failed"}),
    );
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(
        requests.len(),
        1,
        "runtime error was replayed: {requests:?}"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("runtime failed"));
}

#[test]
fn daemon_preexecution_error_retains_statement_fallback() {
    let (output, requests) = eval_with_fake_daemon(
        &["eval", "--parser", "in", "1+2"],
        serde_json::json!({"success":false,"execution_started":false,"error":"compile failed"}),
    );
    assert!(!output.status.success());
    assert_eq!(
        requests.len(),
        2,
        "compile refusal lost fallback: {requests:?}"
    );
}

#[test]
fn local_runtime_error_does_not_reexecute_effectful_expression() {
    let directory = std::env::temp_dir().join(format!("in-eval-once-{}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    let trace = directory.join("trace");
    std::fs::write(&trace, "").unwrap();
    let path = serde_json::to_string(trace.to_str().unwrap()).unwrap();
    let source = format!("{{write-file({path},read-file({path})+\"x\");throw 7;0}}");
    let output = Command::new(env!("CARGO_BIN_EXE_in"))
        .env("IN_DAEMON_SOCKET", directory.join("absent.sock"))
        .args(["eval", "--parser", "in", &source])
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(
        std::fs::read_to_string(&trace).unwrap(),
        "x",
        "executed expression retried: {output:?}"
    );
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn daemon_replays_lossless_bytes_once_before_value_or_error() {
    for success in [true, false] {
        let response = if success {
            serde_json::json!({"success":true,"execution_started":true,"output_bytes":[187],"output":"must not duplicate","eval_result":{"Int":42}})
        } else {
            serde_json::json!({"success":false,"execution_started":true,"output_bytes":[187],"error":"runtime failed"})
        };
        let (output, requests) =
            eval_with_fake_daemon(&["eval", "--parser", "in", "1+2"], response);
        assert_eq!(output.status.success(), success);
        let mut expected = vec![0xbb];
        if success {
            expected.extend_from_slice(b"42\n");
        }
        assert_eq!(output.stdout, expected);
        assert_eq!(requests.len(), 1, "raw output was replayed: {requests:?}");
    }
}

#[test]
fn eval_rejects_compile_only_aggregate_but_preserves_void_execution() {
    let socket = std::env::temp_dir().join(format!(
        "in-aggregate-eval-{}-absent.sock",
        std::process::id()
    ));
    assert!(!socket.exists());
    let aggregate = "struct Pair{x:i64}fn main()->Pair{println!(\"effect\");Pair{x:42}}";
    let output = Command::new(env!("CARGO_BIN_EXE_in"))
        .env("IN_DAEMON_SOCKET", &socket)
        .args(["eval", "--parser", "rust", aggregate])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("compiled but was not executed"));
    let output = Command::new(env!("CARGO_BIN_EXE_in"))
        .env("IN_DAEMON_SOCKET", &socket)
        .args([
            "eval",
            "--parser",
            "rust",
            "fn main(){println!(\"effect\");}",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"effect");
}

#[test]
fn daemon_eval_requires_proven_execution_and_never_replays_legacy_unknown() {
    for (response, success, stdout, error) in [
        (
            serde_json::json!({"success":true,"execution_started":true}),
            true,
            "",
            "",
        ),
        (
            serde_json::json!({"success":true,"execution_started":false}),
            false,
            "",
            "compiled but was not executed",
        ),
        (
            serde_json::json!({"success":true}),
            false,
            "",
            "execution status unavailable",
        ),
        (serde_json::json!({"success":true,"result":0}), true, "", ""),
        (
            serde_json::json!({"success":true,"output":"before"}),
            false,
            "before",
            "execution status unavailable",
        ),
        (
            serde_json::json!({"success":false,"error":"legacy runtime failed"}),
            false,
            "",
            "legacy runtime failed",
        ),
    ] {
        let (output, requests) = eval_with_fake_daemon(
            &["eval", "--parser", "in", "fn main()->Void{return;}"],
            response,
        );
        assert_eq!(output.status.success(), success, "{output:?}");
        assert_eq!(output.stdout, stdout.as_bytes());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(error),
            "{output:?}"
        );
        assert_eq!(requests.len(), 1, "{requests:?}");
    }
    let (output, requests) = eval_with_fake_daemon(
        &["eval", "--parser", "in", "1+2"],
        serde_json::json!({"success":false,"error":"legacy unknown failed"}),
    );
    assert!(!output.status.success());
    assert_eq!(
        requests.len(),
        1,
        "unknown execution state was replayed: {requests:?}"
    );
}

#[test]
fn c_projection_promotes_c_family_shifts_without_coercing_in_operands() {
    if Command::new("clang").arg("--version").output().is_err() {
        return;
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "in-c-projection-fronts-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir(&root).unwrap();
    for (index, (extension, source)) in [
        ("c", "int shift(_Bool value,int count){return value<<count;}int main(){return shift(1,1)+40;}"),
        ("c", "int shift(int value,_Bool count){return value<<count;}int main(){return shift(21,1);}"),
        ("cpp", "int shift(bool value,int count){return value<<count;}int main(){return shift(true,1)+40;}"),
        ("cpp", "int shift(int value,bool count){return value<<count;}int main(){return shift(21,true);}"),
        ("cpp", "int shift(bool value,bool count){return value<<count;}int main(){return shift(true,true)+40;}"),
        ("m", "int shift(_Bool value,int count){return value<<count;}int main(){return shift(1,1)+40;}"),
        ("mm", "int shift(bool value,int count){return value<<count;}int main(){return shift(true,1)+40;}"),
        ("rs", "fn shift(value:u32,count:u32)->u32{value<<count}fn main()->i64{shift(21,1) as i64}"),
    ].into_iter().enumerate() {
        let directory = root.join(index.to_string()); std::fs::create_dir(&directory).unwrap();
        let input = directory.join(format!("input.{extension}"));
        let output = directory.join("output.c"); let object = directory.join("output.o");
        let wrapper = directory.join("wrapper.c"); let executable = directory.join("program");
        std::fs::write(&input, source).unwrap();
        let projected = Command::new(env!("CARGO_BIN_EXE_in")).args(["compile","--path"]).arg(&input).args(["--emit","c","--out"]).arg(&output).output().unwrap();
        assert!(projected.status.success(), "{extension} {source}: {}", String::from_utf8_lossy(&projected.stderr));
        let compiled = Command::new("clang").args(["-std=gnu11","-O2","-Dmain=inauguration_main","-c"]).arg(&output).arg("-o").arg(&object).output().unwrap();
        assert!(compiled.status.success(), "{extension}: {}", String::from_utf8_lossy(&compiled.stderr));
        std::fs::write(&wrapper, "#include <stdint.h>\nint64_t inauguration_main(void);int main(void){return inauguration_main()==42?42:7;}\n").unwrap();
        let linked = Command::new("clang").arg(&object).arg(&wrapper).arg("-o").arg(&executable).output().unwrap();
        assert!(linked.status.success(), "{}", String::from_utf8_lossy(&linked.stderr));
        let executed = Command::new(&executable).output().unwrap();
        assert_eq!(executed.status.code(), Some(42), "{extension}: {source}");
        assert!(executed.stdout.is_empty() && executed.stderr.is_empty());
    }
    let invalid = root.join("invalid.in");
    let output = root.join("invalid.c");
    std::fs::write(&invalid,"fn shift(value:Bool,count:Int)->Int{return value<<count;}fn main()->Int{return shift(true,1);}").unwrap();
    let rejected = Command::new(env!("CARGO_BIN_EXE_in"))
        .args(["compile", "--path"])
        .arg(&invalid)
        .args(["--emit", "c", "--out"])
        .arg(&output)
        .output()
        .unwrap();
    assert!(!rejected.status.success() && !output.exists());
    assert!(
        String::from_utf8_lossy(&rejected.stderr)
            .contains("word shift requires resolved Int operands")
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn c_projection_rejects_nested_invalid_shift_operands_before_writing_source() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root =
        std::env::temp_dir().join(format!("in-c-nested-shifts-{}-{stamp}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let input = root.join("invalid.in");
    let output = root.join("invalid.c");
    for op in ["<<", ">>"] {
        for invalid in ["(\"hello\"+1)", "(true+20)"] {
            for side in [0usize, 1] {
                let expression = if side == 0 {
                    format!("{invalid}{op}1")
                } else {
                    format!("84{op}{invalid}")
                };
                std::fs::write(&input, format!("fn main()->Int{{return {expression};}}\n"))
                    .unwrap();
                let result = Command::new(env!("CARGO_BIN_EXE_in"))
                    .args(["compile", "--path"])
                    .arg(&input)
                    .args(["--emit", "c", "--out"])
                    .arg(&output)
                    .output()
                    .unwrap();
                assert!(
                    !result.status.success() && !output.exists(),
                    "{expression}: {result:?}"
                );
                assert!(
                    String::from_utf8_lossy(&result.stderr)
                        .contains("word shift requires resolved Int operands"),
                    "{expression}: {result:?}"
                );
            }
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn c_projection_rejects_invalid_unsigned_operands_before_writing_source() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "in-c-unsigned-proof-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir(&root).unwrap();
    let input = root.join("invalid.icore");
    let output = root.join("invalid.c");
    for op in ["udiv", "urem"] {
        for bad in [
            serde_json::json!({"kind":"float","value":2.5}),
            serde_json::json!(true),
            serde_json::json!("hello"),
            serde_json::json!({"kind":"binary","op":"+","lhs":"hello","rhs":1}),
            serde_json::json!({"kind":"binary","op":"+","lhs":true,"rhs":1}),
        ] {
            for side in [0usize, 1] {
                let mut args = [serde_json::json!(84), serde_json::json!(2)];
                args[side] = bad.clone();
                let module = serde_json::json!({"icoreVersion":2,"decls":[{"kind":"function","name":"main","params":[],"return":"Int","body":[{"kind":"return","value":{"kind":"binary","op":op,"lhs":args[0],"rhs":args[1]}}]}]});
                std::fs::write(&input, serde_json::to_string(&module).unwrap()).unwrap();
                let result = Command::new(env!("CARGO_BIN_EXE_in"))
                    .args(["compile", "--path"])
                    .arg(&input)
                    .args(["--emit", "c", "--out"])
                    .arg(&output)
                    .output()
                    .unwrap();
                assert!(
                    !result.status.success() && !output.exists(),
                    "{op} {side} {bad}: {result:?}"
                );
                assert!(
                    String::from_utf8_lossy(&result.stderr)
                        .contains("unsigned division requires resolved Int operands"),
                    "{result:?}"
                );
            }
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn c_projection_rejects_invalid_complement_operands_before_writing_source() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "in-c-complement-proof-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir(&root).unwrap();
    let input = root.join("invalid.in");
    let output = root.join("invalid.c");
    for operand in [
        "true",
        "false",
        "1.5",
        "\"hello\"",
        "unknown",
        "(true+1)",
        "(\"hello\"+1)",
    ] {
        std::fs::write(&input, format!("fn main()->Int{{return ~{operand};}}\n")).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_in"))
            .args(["compile", "--path"])
            .arg(&input)
            .args(["--emit", "c", "--out"])
            .arg(&output)
            .output()
            .unwrap();
        assert!(
            !result.status.success() && !output.exists(),
            "{operand}: {result:?}"
        );
        assert!(
            String::from_utf8_lossy(&result.stderr)
                .contains("bitwise complement requires a resolved Int operand"),
            "{result:?}"
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn build_uses_foreign_manifest_entry() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root =
        std::env::temp_dir().join(format!("in-foreign-entry-{}-{stamp}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("entry.rs"),
        "pub fn answer()->i64{42} fn main()->i64{7}",
    )
    .unwrap();
    let manifest = root.join("inauguration.foreign.toml");
    std::fs::write(
        &manifest,
        "[project]\nname=\"entry-test\"\nentry=\"answer\"\n[[sources]]\npath=\"entry.rs\"\n",
    )
    .unwrap();
    let binary = root.join("result");
    let build = Command::new(env!("CARGO_BIN_EXE_in"))
        .arg("build")
        .arg("--path")
        .arg(&manifest)
        .arg("--out")
        .arg(&binary)
        .output()
        .unwrap();
    assert!(build.status.success(), "{build:?}");
    assert_eq!(Command::new(&binary).status().unwrap().code(), Some(42));
    std::fs::remove_dir_all(root).unwrap();
}
