use super::extract::{
    AstShape, ast_defined_body, extract_fn_nodes, first_named, node_txt, normalize_entry,
};
use crate::core_ir::{Decl, Stmt, Typ};
use tree_sitter::Node;

mod value;

const SWIFT_AST: AstShape = AstShape {
    block_kinds: &["statements"],
    return_kinds: &["control_transfer_statement"],
    expr_stmt_kinds: &["expression_statement"],
    local_decl_kinds: &["value_binding_pattern"],
    assignment_kinds: &["assignment"],
    if_kinds: &["if_statement"],
    while_kinds: &["while_statement"],
    call_kinds: &["call_expression"],
    arg_container_kinds: &["value_arguments", "call_suffix"],
    arg_wrapper_kinds: &[],
    paren_kinds: &["tuple_expression"],
    binary_kinds: &[
        "infix_expression",
        "comparison_expression",
        "equality_expression",
        "conjunction_expression",
        "disjunction_expression",
        "additive_expression",
        "multiplicative_expression",
        "bitwise_operation",
    ],
    unary_kinds: &["prefix_expression", "postfix_expression"],
    int_kinds: &[
        "integer_literal",
        "hex_literal",
        "oct_literal",
        "bin_literal",
    ],
    string_kinds: &[
        "line_string_literal",
        "multi_line_string_literal",
        "raw_string_literal",
    ],
    type_kinds: &["type", "user_type", "array_type", "optional_type"],
    local_decl_prefixes: &["let ", "var "],
    shell_first_kinds: &[],
    shell_last_kinds: &[],
    try_kinds: &["do_statement"],
    catch_kinds: &["catch_keyword"],
    match_kinds: &["switch_statement"],
    first_assignment_is_let: true,
    strict_args: false,
    binary_precedence: None,
    string_decoder: None,
    number_decoder: None,
};

pub(super) fn extract_swift(src: &[u8], root: Node<'_>) -> Result<Vec<Decl>, String> {
    if let Some(decls) = value::extract(src, root)? {
        return Ok(decls);
    }
    extract_fn_nodes(src, root, &["function_declaration"], |src, n| {
        let name_n = n.child_by_field_name("name")?;
        let name = normalize_entry(node_txt(src, name_n).trim());
        let params = swift_params(src, n);
        let ret = first_named(n, "user_type")
            .map(|t| norm_swift_type(node_txt(src, t).trim()))
            .unwrap_or(Typ::Void);
        let body = n
            .child_by_field_name("body")
            .map(|b| swift_body(src, b))
            .unwrap_or_default();
        Some(Decl::Function {
            name,
            params,
            ret,
            body,
            type_params: vec![],
        })
    })
}

fn norm_swift_type(raw: &str) -> Typ {
    match raw.trim() {
        "Int" | "Int8" | "Int16" | "Int32" | "Int64" | "UInt" | "UInt8" | "UInt16" | "UInt32"
        | "UInt64" => Typ::Int,
        "String" => Typ::String,
        "Bool" => Typ::Bool,
        "Float" | "Double" | "Float32" | "Float64" | "CGFloat" => Typ::Float,
        "Void" | "()" => Typ::Void,
        other => Typ::Named(other.to_string()),
    }
}

fn swift_params(src: &[u8], func: Node<'_>) -> Vec<(String, Typ)> {
    let mut out = Vec::new();
    // ponytail: tree-sitter-swift 0.7.x puts parameter nodes as direct children
    // of function_declaration, not under a named "parameters" field
    for i in 0..func.child_count() {
        let Some(ch) = func.child(i as u32) else {
            continue;
        };
        if ch.kind() != "parameter" {
            continue;
        }
        let name = ch
            .child_by_field_name("name")
            .map(|n| node_txt(src, n).trim().to_string())
            .unwrap_or_else(|| "_".to_string());
        if name == "_" {
            continue;
        }
        let ty = first_named(ch, "user_type")
            .map(|t| norm_swift_type(node_txt(src, t).trim()))
            .unwrap_or(Typ::Named("Any".into()));
        out.push((name, ty));
    }
    out
}

fn swift_body(src: &[u8], body: Node<'_>) -> Vec<Stmt> {
    ast_defined_body(src, body, SWIFT_AST)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> Result<Vec<Decl>, String> {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_swift::LANGUAGE.into())
            .unwrap();
        let tree = parser.parse(src, None).unwrap();
        extract_swift(src.as_bytes(), tree.root_node())
    }

    #[test]
    fn swift_value_calls_reject_other_dispatch_instead_of_calling_a_method() {
        let src = r#"
            extension Int { subscript(_ i: Int) -> Int { self + i } }
            struct Op {
                let n: Int
                func n(_ i: Int) -> Int { 40 }
                func callAsFunction(_ x: Int) -> Int { n * x }
                func read(_ n: Op) -> Int { 1 + self.n(0) }
            }
            extension Op {
                func n(_ i: Int, _ body: () -> Int) -> Int { body() }
            }
        "#;
        // Swift's Op(n: 3).read(Op(n: 3)) returns 41 for the method, then 4, 7 and 100.
        parse(src).unwrap();
        for expr in ["self.n[0]", "n(2)", "self.n(0) { 99 }"] {
            let other = src.replace("self.n(0)", expr);
            assert!(parse(&other).is_err(), "lowered {expr} as a method");
        }
        let escaped = src.replace("_ n: Op", "_ `n`: Op");
        parse(&escaped).unwrap();
        assert!(parse(&escaped.replace("self.n(0)", "n(2)")).is_err());
        for binding in ["n", "`n`", "(n)"] {
            let local = src.replace("_ n: Op", "_ arg: Op").replace(
                "1 + self.n(0)",
                &format!("let {binding} = arg\nreturn 1 + n(2)"),
            );
            assert!(parse(&local).is_err(), "ignored local {binding}");
        }
    }

    #[test]
    fn swift_escaped_bindings_still_shadow_fields() {
        let src = "struct Op { let n: Int; func read(_ `n`: Int) -> Int { n + self.n } }";
        let local = src
            .replace("_ `n`:", "_ arg:")
            .replace("n +", "let `n` = arg\nreturn n +");
        for source in [src, &local] {
            let sum = parse(source).unwrap();
            assert_ne!(sum, parse(&source.replace("n +", "self.n +")).unwrap());
            assert_eq!(sum, parse(&source.replace("n +", "`n` +")).unwrap());
        }
        let f = "func f(_ self: Int) -> Int { self + 1 }";
        parse(&format!("{src}\n{f}")).unwrap();
        assert!(parse(&format!("struct Op {{ {f} }}")).is_err());
    }

    #[test]
    fn swift_free_parameter_named_self_does_not_imply_a_receiver() {
        let src = r#"
            struct Op {
                let n: Int
                func pick(_ x: Int) -> Int { n + x }
            }
            func pick(_ x: Int) -> Int { 30 + x }
            func free(_ self: Op) -> Int { 1 + pick(2) }
        "#;
        // For Op(n: 3), Swift returns 33 for the free call and 6 for the method.
        let bare = parse(src).unwrap();
        let method = parse(&src.replace("1 + pick", "1 + self.pick")).unwrap();
        assert_ne!(bare, method);
        assert_eq!(bare, parse(&src.replace("_ self:", "_ `self`:")).unwrap());
        assert!(parse(&src.replace("1 + pick(2)", "1 + n")).is_err());
        parse(&src.replace("1 + pick(2)", "1 + self.n")).unwrap();
    }

    #[test]
    fn swift_escaped_method_names_still_shadow_free_functions() {
        for (method, global) in [("`pick`", "pick"), ("pick", "`pick`")] {
            let src = format!(
                "struct Op {{
                    let n: Int
                    func {method}(_ x: Int) -> Int {{ n + x }}
                    func use(_ x: Int) -> Int {{ 1 + {global}(x) }}
                }}
                func {global}(_ x: Int) -> Int {{ 30 + x }}"
            );
            let explicit = src.replace(&format!("1 + {global}"), &format!("1 + self.{method}"));
            assert_eq!(parse(&src).unwrap(), parse(&explicit).unwrap());
        }
    }

    #[test]
    fn swift_value_entry_preserves_abi_and_rejects_unsupported_semantics() {
        let src = include_str!("../../../../fixtures/swift-interop/Span.swift");
        let decls = parse(src).unwrap();
        assert!(decls.iter().any(
            |d| matches!(d, Decl::Function {name, params, ret: Typ::Int, ..}
            if name == "space_span" && params.len() == 3)
        ));
        assert_eq!(
            parse(&src.replace("end - start", "self.end - self.start")).unwrap(),
            decls
        );
        let scaled = |expr| src.replace("self.length() * factor", expr);
        assert_eq!(
            parse(&scaled("1 - self.length() * factor")).unwrap(),
            parse(&scaled("1 - (self.length() * factor)")).unwrap()
        );
        assert_ne!(
            parse(&scaled("1 - self.length() * factor")).unwrap(),
            parse(&scaled("(1 - self.length()) * factor")).unwrap()
        );
        assert_eq!(
            parse(&scaled("1-self.length()*factor")).unwrap(),
            parse(&scaled("1 - /* gap */ self.length() * factor")).unwrap()
        );
        for invalid in [
            scaled("1- self.length() * factor"),
            scaled("1 -self.length() * factor"),
            scaled("1 - self.length() *factor"),
            scaled("1 - self.length()* factor"),
            src.replace("by: scale", "other: scale"),
            src.replace("start: lower, end: upper", "end: upper, start: lower"),
            src.replace("_ scale: Int64", "_ scale: Int32"),
            src.replace("func length", "init(start: Int64, end: Int64) { self.start = end; self.end = start }\n    func length"),
        ] {
            assert!(parse(&invalid).is_err(), "accepted {invalid}");
        }
    }
}
