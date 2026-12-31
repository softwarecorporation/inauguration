use super::extract::{
    AstShape, ast_body, ast_precedence_binary, extract_fn_nodes, first_named, infer_expr_type,
    integer_arithmetic, node_txt, normalize_entry, simple_bounded_body, strict_simple_bounded_body,
};
use crate::core_ir::{Decl, Expr, Stmt, Typ};
use tree_sitter::Node;

const OCAML_AST: AstShape = AstShape {
    block_kinds: &["sequence_expression"],
    return_kinds: &[],
    expr_stmt_kinds: &[],
    local_decl_kinds: &["let_binding"],
    assignment_kinds: &[],
    if_kinds: &["if_expression"],
    while_kinds: &["while_expression"],
    call_kinds: &["application_expression"],
    arg_container_kinds: &[],
    arg_wrapper_kinds: &[],
    paren_kinds: &["parenthesized_expression"],
    binary_kinds: &["infix_expression"],
    unary_kinds: &["prefix_expression"],
    int_kinds: &["number"],
    string_kinds: &["string"],
    type_kinds: &["constructed_type", "type_variable"],
    local_decl_prefixes: &[],
    shell_first_kinds: &[],
    shell_last_kinds: &[],
    try_kinds: &["try_expression"],
    catch_kinds: &[],
    match_kinds: &["match_expression"],
    first_assignment_is_let: true,
    strict_args: false,
    binary_precedence: None,
    string_decoder: None,
    number_decoder: None,
};

pub(super) fn extract_ocaml(src: &[u8], root: Node<'_>) -> Result<Vec<Decl>, String> {
    extract_fn_nodes(src, root, &["let_binding"], |src, n| {
        // Local bindings belong to the containing function, not the module.
        if n.parent()?.parent()?.kind() == "let_expression" {
            return None;
        }
        let pattern = n.child_by_field_name("pattern")?;
        let name = ocaml_name_from_pattern(src, pattern);
        if pattern.kind() == "value_name"
            && n.named_child_count() == 3
            && let Some(param) = first_named(n, "parameter")
            && let Some(pat) = param.child_by_field_name("pattern")
            && node_txt(src, pat) == node_txt(src, param)
            && let Some(decl) = ml_integer_function(src, &name, pat, n.child_by_field_name("body")?)
        {
            return Some(decl);
        }
        let params = ocaml_params(src, n);
        let body = n
            .child_by_field_name("body")
            .map(|b| ocaml_body(src, b))
            .unwrap_or_default();
        let ret = infer_ocaml_ret(&body);
        Some(Decl::Function {
            name,
            params,
            ret,
            body,
            type_params: vec![],
        })
    })
}

// OCaml and F# both use single-argument application and nested let ... in.
// Only erase a literal unit argument; never drop an unrecognized argument.
pub(super) fn ml_integer_function(
    src: &[u8],
    name: &str,
    param: Node<'_>,
    mut value: Node<'_>,
) -> Option<Decl> {
    if value.has_error() || param.has_error() {
        return None;
    }
    let params = match node_txt(src, param) {
        "()" => vec![],
        id if matches!(param.kind(), "value_pattern" | "long_identifier")
            && id != "_"
            && !id.contains('.') =>
        {
            vec![(id.to_string(), Typ::Int)]
        }
        _ => return None,
    };
    let mut body = Vec::new();
    while matches!(value.kind(), "let_expression" | "declaration_expression") {
        let (binding, pattern, tail) = if value.kind() == "let_expression" {
            let def = first_named(value, "value_definition")?;
            if def.named_child_count() != 1 {
                return None;
            }
            let binding = first_named(def, "let_binding")?;
            let pattern = binding.child_by_field_name("pattern")?;
            if pattern.kind() != "value_name" {
                return None;
            }
            (binding, pattern, value.child_by_field_name("body")?)
        } else {
            let binding = first_named(value, "function_or_value_defn")?;
            let left = first_named(binding, "value_declaration_left")?;
            let pattern = first_named(left, "identifier_pattern")?;
            if node_txt(src, left) != node_txt(src, pattern) {
                return None;
            }
            (binding, pattern, value.child_by_field_name("in")?)
        };
        let id = node_txt(src, pattern);
        if binding.named_child_count() != 2
            || id == "_"
            || !id.chars().all(|c| c.is_alphanumeric() || c == '_')
        {
            return None;
        }
        let init = ml_integer_expr(src, binding.child_by_field_name("body")?)?;
        body.push(Stmt::Let(id.to_string(), Some(Typ::Int), init));
        value = tail;
    }
    let result = ml_integer_expr(src, value)?;
    // A bare identity function is polymorphic, with no integer constraint.
    if body.is_empty() && matches!(result, Expr::Ident(_)) {
        return None;
    }
    body.push(Stmt::Return(Some(result)));
    Some(Decl::Function {
        name: name.to_string(),
        params,
        ret: Typ::Int,
        body,
        type_params: vec![],
    })
}

fn ml_integer_expr(src: &[u8], node: Node<'_>) -> Option<Expr> {
    match node.kind() {
        "number" | "const" => integer_arithmetic(node_txt(src, node)),
        "value_path" | "long_identifier_or_op" if node.named_child_count() == 1 => {
            let id = node.named_child(0)?;
            matches!(id.kind(), "identifier" | "value_name")
                .then(|| Expr::Ident(node_txt(src, id).to_string()))
        }
        "parenthesized_expression" | "paren_expression" if node.named_child_count() == 1 => {
            ml_integer_expr(src, node.named_child(0)?)
        }
        "infix_expression" => ast_precedence_binary(
            src,
            node,
            &["infix_expression"],
            |op| match op {
                "+" | "-" => Some(1),
                "*" => Some(2),
                _ => None,
            },
            |child| ml_integer_expr(src, child),
        ),
        "application_expression" if node.named_child_count() == 2 => {
            let callee @ Expr::Ident(_) = ml_integer_expr(src, node.named_child(0)?)? else {
                return None;
            };
            let arg = node.named_child(1)?;
            let args = if node_txt(src, arg) == "()" {
                vec![]
            } else {
                vec![ml_integer_expr(src, arg)?]
            };
            Some(Expr::Call {
                callee: Box::new(callee),
                args,
            })
        }
        _ => None,
    }
}

fn infer_ocaml_ret(body: &[Stmt]) -> Typ {
    if let Some(Stmt::Expr(expr) | Stmt::Return(Some(expr))) = body.last() {
        let t = infer_expr_type(expr);
        if t.canonical() == Typ::Named("Any".into()) {
            return Typ::Void;
        }
        return t;
    }
    Typ::Void
}

fn ocaml_name_from_pattern(src: &[u8], pattern: Node<'_>) -> String {
    let mut w = pattern.walk();
    for ch in pattern.named_children(&mut w) {
        if ch.kind() == "value_name" {
            return normalize_entry(node_txt(src, ch).trim());
        }
    }
    normalize_entry(node_txt(src, pattern).trim())
}

fn ocaml_params(src: &[u8], binding: Node<'_>) -> Vec<(String, Typ)> {
    let mut out = Vec::new();
    let mut w = binding.walk();
    for ch in binding.named_children(&mut w) {
        if ch.kind() == "parameter" {
            if ch
                .child_by_field_name("pattern")
                .is_some_and(|p| p.kind() == "unit")
            {
                continue;
            }
            let name = first_named(ch, "value_name")
                .or_else(|| first_named(ch, "value_pattern"))
                .map(|n| node_txt(src, n).trim().to_string())
                .unwrap_or_else(|| "_".to_string());
            out.push((name, Typ::Void));
        }
    }
    out
}

fn ocaml_body(src: &[u8], body: Node<'_>) -> Vec<Stmt> {
    if let Some(stmt) = super::extract::integer_return(src, body) {
        // OCaml lexes adjacent operator characters as one token. The decimal
        // reader must not reinterpret a custom infix such as `--` as two signs.
        let mut infixes = Vec::new();
        super::extract::collect_kinds(body, &["infix_expression"], &mut infixes);
        if infixes.into_iter().any(|expr| {
            expr.child_by_field_name("operator")
                .is_none_or(|op| !matches!(node_txt(src, op), "+" | "-" | "*"))
        }) {
            return vec![super::extract::refused_stmt("OCaml infix operator")];
        }
        return vec![stmt];
    }
    // ponytail: unit literal () = empty body (void return)
    if body.kind() == "unit" {
        return vec![];
    }
    if let Some(stmts) = strict_simple_bounded_body(node_txt(src, body), "=") {
        return stmts;
    }
    let stmts = ast_body(src, body, OCAML_AST);
    if !stmts.is_empty() {
        return stmts;
    }
    simple_bounded_body(node_txt(src, body), "=").unwrap_or_default()
}

// ─── Haskell ───────────────────────────────────────────────────────────
