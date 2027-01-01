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
        let params = swift_params(src, n, norm_swift_type);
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
        other => Typ::Named(value::identifier(other).to_string()),
    }
}

fn swift_params(src: &[u8], func: Node<'_>, resolve: impl Fn(&str) -> Typ) -> Vec<(String, Typ)> {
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
            .map(|t| resolve(node_txt(src, t).trim()))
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
    fn swift_escaped_types_match_their_declarations() {
        use crate::{
            core_ir::UnifiedModule, core_ir_verifier, parser_registry::ParserId, typecheck,
        };

        let src = r#"
            struct Op { let n: Int64; func copy() -> Op { self } }
            func read(_ x: Op) -> Int64 { x.n }
            func main() -> Int64 { let x = Op(n: 42)
                return read(x) }
        "#;
        let plain = parse(src).unwrap();
        assert_eq!(parse(&src.replace("Op", "`Op`")).unwrap(), plain);
        for name in ["`Int`", "`String`", "Number"] {
            let decls = parse(&src.replace("Op", name)).unwrap();
            assert_eq!(
                decls,
                parse(&src.replace("Op", value::identifier(name))).unwrap()
            );
            let module = typecheck::normalize_module(ParserId::Swift, &UnifiedModule::new(decls));
            let report = core_ir_verifier::verify_for_entry(&module, "main");
            assert!(report.ok, "{name}: {report:?}");
        }
        let shadowed = src.replace("Op", "`Int`");
        assert!(parse(&format!("{shadowed}\nstruct Bad {{ let value: Int }}")).is_err());
        assert!(
            parse(&format!(
                "{shadowed}\n@_cdecl(\"bad\") func bad(_ x: Int) -> Int {{ x }}"
            ))
            .is_err()
        );
    }

    #[test]
    fn swift_escaped_underscores_cannot_alias_discards() {
        let src = "struct Op { func read(_ n: Int) -> Int { let _ = 7\nreturn n } }";
        parse(src).unwrap();
        let escaped = src.replace("return n", "return `_`");
        assert!(parse(&escaped.replace("_ n:", "_ `_`:")).is_err());
        assert!(parse(&escaped.replace("let _", "let `_` = n\nlet _")).is_err());
        let field = escaped.replace("struct Op {", "struct Op { let `_`: Int;");
        let explicit = field.replace("return `_`", "return self.`_`");
        assert_eq!(parse(&field).unwrap(), parse(&explicit).unwrap());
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
    fn swift_file_bindings_can_compete_with_free_functions() {
        let src = r#"
            struct Op {
                let n: Int
                func use(_ x: Int) -> Int { 1 + pick(x) }
                func callAsFunction(_ x: Int) -> Int { n * x }
            }
            let pick = Op(n: 3)
            func pick(_ x: Int64) -> Int { 40 }
        "#;
        // Swift calls the value for an Int argument: use(2) returns 7, not 41.
        let global = "let pick = Op(n: 3)";
        for binding in [
            global,
            "let `pick` = Op(n: 3)",
            "let other = 0, pick = Op(n: 3)",
            "let (_, (pick, _)) = (1, (Op(n: 3), 0))",
        ] {
            let case = src.replace(global, binding);
            assert!(parse(&case).is_err(), "ignored {binding}");
        }
        let unrelated = src
            .replace(global, "let (pick: other, y: z) = (pick: Op(n: 3), y: 2)")
            .replace("Int64", "Int");
        parse(&unrelated).unwrap();
        let method = src.replace("func use", "func pick(_ x: Int) -> Int { x + n }\nfunc use");
        let explicit = method.replace("1 + pick", "1 + self.pick");
        assert_eq!(parse(&method).unwrap(), parse(&explicit).unwrap());
    }

    #[test]
    fn swift_calls_refuse_unresolved_extension_overloads() {
        let src = r#"
            struct Op {
                let n: Int
                func use(_ x: Int) -> Int { 1 + pick(x) }
            }
            func pick(_ x: Int) -> Int { 30 + x }
            extension Op { func `pick`(_ x: Int) -> Int { n + x } }
        "#;
        // For Op(n: 3).use(2), the extension returns 6, not the global's 33.
        parse(&src.replace("`pick`", "other")).unwrap();
        assert!(parse(src).is_err());
        let overloaded = src.replace("func use", "func pick(_ x: Int64) -> Int { 40 }\nfunc use");
        assert!(parse(&overloaded).is_err());
        assert!(parse(&overloaded.replace("1 + pick", "1 + self.pick")).is_err());
        let disjoint = overloaded
            .replace("Int64", "Int")
            .replace("`pick`(_", "`pick`(other");
        let expected = parse(&disjoint).unwrap();
        for params in [
            "other x: Int, y: Int = 2",
            "other x: Int, rest: Int...",
            "y: Int = 2, other x: Int",
        ] {
            let alt = disjoint.replace("other x: Int", params);
            assert_eq!(
                parse(&alt).unwrap(),
                expected,
                "disjoint overload with {params}"
            );
        }
        for params in [
            "_ x: Int, y: Int = 2",
            "_ x: Int...",
            "y: Int = 2, _ x: Int",
        ] {
            let alt = overloaded.replace(
                "`pick`(_ x: Int) -> Int { n + x }",
                &format!("`pick`({params}) -> Int {{ 5 }}"),
            );
            assert!(parse(&alt).is_err(), "ignored overload with {params}");
        }
    }

    #[test]
    fn swift_calls_resolve_members_before_globals_and_initializers() {
        let src = r#"
            extension Int { func callAsFunction(_ x: Int) -> Int { self * x } }
            struct Op {
                let n: Int
                func use(_ x: Int) -> Int { 1 + n(x) }
            }
            func n(_ x: Int) -> Int { 30 + x }
        "#;
        assert!(parse(src).is_err());
        // Swift returns 41 for the plain method, but 7 if the field is the better candidate.
        for call in ["n(x)", "self.n(x)"] {
            let source = src.replace("1 + n(x)", &format!("1 + {call}"));
            let with_method = |signature: &str| {
                source.replace("func use", &format!("{signature} {{ 40 }}\nfunc use"))
            };
            parse(&with_method("func n(_ x: Int) -> Int")).unwrap();
            for signature in [
                "func n(_ x: Int64) -> Int",
                "func n(_ x: Int!) -> Int",
                "func n(_ x: Int) -> Int!",
                "static func n(_ x: Int) -> Int",
                "mutating func n(_ x: Int) -> Int",
                "func n(_ x: Int) async -> Int",
                "@available(*, unavailable) func n(_ x: Int) -> Int",
                "@_disfavoredOverload func n(_ x: Int) -> Int",
            ] {
                assert!(
                    parse(&with_method(signature)).is_err(),
                    "selected {signature} for {call}"
                );
            }
        }
        let method = r#"
            struct A { let n: Int }
            struct Op {
                let n: Int
                func A(n: Int) -> Int { self.n + n }
                func use(_ x: Int) -> Int { 1 + A(n: x) }
            }
        "#;
        let explicit = method.replace("1 + A", "1 + self.A");
        assert_eq!(parse(method).unwrap(), parse(&explicit).unwrap());
    }

    #[test]
    fn swift_memberwise_init_requires_unambiguous_labels() {
        let src = r#"
            struct A { let n: Int }
            extension A { init(n: Int64) { self.init(n: Int(n) + 7) } }
            struct Op {
                func read(_ x: Int64) -> Int {
                    let a = A(n: x)
                    return 1 + a.n
                }
            }
        "#;
        assert!(parse(src).is_err());
        let disjoint = src
            .replace("init(n: Int64)", "init(other n: Int64)")
            .replace("_ x: Int64", "_ x: Int");
        let with_default = disjoint.replace("other n: Int64", "other n: Int64, y: Int = 2");
        assert_eq!(parse(&with_default).unwrap(), parse(&disjoint).unwrap());
        assert!(parse(&src.replace("init(n: Int64)", "init(n: Int64, y: Int = 2)")).is_err());
    }

    #[test]
    fn swift_value_entry_preserves_abi_and_rejects_unsupported_semantics() {
        use crate::core_ir::Expr;

        let src = include_str!("../../../../fixtures/swift-interop/Span.swift");
        let decls = parse(src).unwrap();
        assert!(decls.iter().any(
            |d| matches!(d, Decl::Function {name, params, ret: Typ::Int, ..}
            if name == "space_span" && params.len() == 3)
        ));
        let field = |name: &str| Expr::Field {
            base: Box::new(Expr::Ident("self".into())),
            name: name.into(),
        };
        let difference = Stmt::Return(Some(Expr::Binary {
            op: "-".into(),
            lhs: Box::new(field("end")),
            rhs: Box::new(field("start")),
        }));
        assert!(decls.iter().any(|d| matches!(d,
            Decl::Function { name, body, .. }
                if name == "Span__length" && body.as_slice() == std::slice::from_ref(&difference)
        )));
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
            scaled("self.start.byteSwapped"),
            format!("{src}\nfunc read(_ span: Span?) -> Int64? {{ return span?.length() }}"),
            src.replace("by: scale", "other: scale"),
            src.replace("start: lower, end: upper", "end: upper, start: lower"),
            src.replace("_ scale: Int64", "_ scale: Int32"),
            src.replace("func length", "init(start: Int64, end: Int64) { self.start = end; self.end = start }\n    func length"),
        ] {
            assert!(parse(&invalid).is_err(), "accepted {invalid}");
        }
    }
}
