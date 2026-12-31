use super::extract::{
    AstShape, ast_expr, extract_fn_nodes, infer_expr_type, node_txt, normalize_entry,
};
use super::integer_functions::checked_integer_functions;
use crate::core_ir::{Decl, Expr, Stmt, Typ};
use tree_sitter::Node;

const HASKELL_AST: AstShape = AstShape {
    block_kinds: &["expressions", "declarations"],
    return_kinds: &[],
    expr_stmt_kinds: &[],
    local_decl_kinds: &["local_binds"],
    assignment_kinds: &[],
    if_kinds: &["conditional"],
    while_kinds: &[],
    call_kinds: &["apply"],
    arg_container_kinds: &[],
    arg_wrapper_kinds: &[],
    paren_kinds: &["parens"],
    binary_kinds: &[],
    unary_kinds: &["negation"],
    int_kinds: &["integer"],
    string_kinds: &["string"],
    type_kinds: &["type"],
    local_decl_prefixes: &[],
    shell_first_kinds: &[],
    shell_last_kinds: &[],
    try_kinds: &[],
    catch_kinds: &[],
    match_kinds: &["case", "alternatives"],
    first_assignment_is_let: false,
    strict_args: false,
    binary_precedence: None,
    string_decoder: None,
    number_decoder: None,
};

pub(super) fn extract_haskell(src: &[u8], root: Node<'_>) -> Result<Vec<Decl>, String> {
    if !root.has_error()
        && let Some(decls) = integer_program(src, root)
    {
        return Ok(decls);
    }
    let decls = extract_fn_nodes(src, root, &["function"], |src, n| {
        let name_n = n.child_by_field_name("name")?;
        let name = normalize_entry(node_txt(src, name_n).trim());
        let params = haskell_params(src, n);
        let body = haskell_body(src, n);
        let ret = n
            .child_by_field_name("result")
            .map(|r| Typ::Named(node_txt(src, r).trim().to_string()))
            .unwrap_or_else(|| infer_haskell_ret(&body));
        Some(Decl::Function {
            name,
            params,
            ret,
            body,
            type_params: vec![],
        })
    })?;
    if !decls.is_empty() {
        return Ok(decls);
    }
    let mut fallback = Vec::new();
    for raw in std::str::from_utf8(src).ok().unwrap_or_default().lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("--") {
            continue;
        }
        let Some((left, right)) = line.split_once('=') else {
            continue;
        };
        let left = left.trim();
        let right = right.trim();
        if left.is_empty() || right.is_empty() {
            continue;
        }
        let mut parts = left.split_whitespace();
        let Some(name_part) = parts.next() else {
            continue;
        };
        let name = normalize_entry(name_part);
        let params = parts
            .map(|param| (param.to_string(), Typ::Named("a".into())))
            .collect();
        let Some(body) = simple_haskell_body(right) else {
            continue;
        };
        let ret = infer_haskell_ret(&body);
        fallback.push(Decl::Function {
            name,
            params,
            ret,
            body,
            type_params: vec![],
        });
    }
    Ok(fallback)
}

fn integer_program(src: &[u8], root: Node<'_>) -> Option<Vec<Decl>> {
    let functions = root.child_by_field_name("declarations")?;
    if root
        .named_children(&mut root.walk())
        .any(|n| !matches!(n.kind(), "header" | "declarations"))
    {
        return None;
    }
    let mut decls = Vec::new();
    for f in functions.named_children(&mut functions.walk()) {
        let patterns = f.child_by_field_name("patterns")?;
        if f.kind() != "function" || patterns.named_child_count() != 1 {
            return None;
        }
        let (name, mut result) = equation(src, f, 3)?;
        let mut locals = Vec::new();
        let param = patterns.named_child(0)?;
        let params = match param.kind() {
            "unit" => vec![],
            "variable" => {
                locals.push(node_txt(src, param));
                vec![(locals[0].into(), Typ::Int)]
            }
            _ => return None,
        };
        let mut body = Vec::new();
        while result.kind() == "let_in" {
            let binds = result.child_by_field_name("binds")?;
            let bind = binds.child_by_field_name("decl")?;
            if binds.named_child_count() != 1 || bind.kind() != "bind" {
                return None;
            }
            let (id, rhs) = equation(src, bind, 2)?;
            // Haskell lets scope over their own RHS, including in callee position.
            locals.push(id);
            let value = integer_expr(src, rhs, &locals)?;
            body.push(Stmt::Let(id.into(), Some(Typ::Int), value));
            result = result.child_by_field_name("expression")?;
        }
        body.push(Stmt::Return(Some(integer_expr(src, result, &locals)?)));
        decls.push(Decl::Function {
            name: name.into(),
            params,
            ret: Typ::Int,
            body,
            type_params: vec![],
        });
    }
    checked_integer_functions(decls)
}

fn equation<'a>(src: &'a [u8], n: Node<'a>, fields: usize) -> Option<(&'a str, Node<'a>)> {
    let name = n.child_by_field_name("name")?;
    let rhs = n.child_by_field_name("match")?;
    if n.named_child_count() != fields || name.kind() != "variable" || rhs.named_child_count() != 1
    {
        return None;
    }
    Some((node_txt(src, name), rhs.child_by_field_name("expression")?))
}

fn integer_expr(src: &[u8], n: Node<'_>, locals: &[&str]) -> Option<Expr> {
    let expr = |child| integer_expr(src, child, locals);
    Some(match n.kind() {
        "literal" if n.named_child(0)?.kind() == "integer" => {
            Expr::IntLit(node_txt(src, n).parse().ok()?)
        }
        "variable" => Expr::Ident(node_txt(src, n).into()),
        "parens" => expr(n.child_by_field_name("expression")?)?,
        "apply" => {
            let f = n.child_by_field_name("function")?;
            let name = node_txt(src, f);
            if f.kind() != "variable" || locals.contains(&name) {
                return None;
            }
            let arg = n.child_by_field_name("argument")?;
            Expr::Call {
                callee: Box::new(Expr::Ident(name.into())),
                args: if arg.kind() == "unit" {
                    vec![]
                } else {
                    vec![expr(arg)?]
                },
            }
        }
        "infix" => {
            let lhs = n.child_by_field_name("left_operand")?;
            let rhs = n.child_by_field_name("right_operand")?;
            // Tree-sitter does not resolve Haskell operator fixities.
            if lhs.kind() == "infix" || rhs.kind() == "infix" {
                return None;
            }
            Expr::Binary {
                op: node_txt(src, n.child_by_field_name("operator")?).into(),
                lhs: Box::new(expr(lhs)?),
                rhs: Box::new(expr(rhs)?),
            }
        }
        _ => return None,
    })
}

fn haskell_params(src: &[u8], func: Node<'_>) -> Vec<(String, Typ)> {
    let mut out = Vec::new();
    if let Some(patterns) = func.child_by_field_name("patterns") {
        let mut w = patterns.walk();
        for ch in patterns.named_children(&mut w) {
            let name = match ch.kind() {
                "variable" => node_txt(src, ch).trim().to_string(),
                "wildcard" => "_".to_string(),
                _ => continue,
            };
            out.push((name, Typ::Named("a".into())));
        }
    }
    out
}

fn infer_haskell_ret(body: &[Stmt]) -> Typ {
    if let Some(Stmt::Expr(expr) | Stmt::Return(Some(expr))) = body.last() {
        let t = infer_expr_type(expr);
        return if t.canonical() == Typ::Named("Any".into()) {
            Typ::Void
        } else {
            t
        };
    }
    Typ::Void
}

fn haskell_body(src: &[u8], func: Node<'_>) -> Vec<Stmt> {
    let mut w = func.walk();
    for ch in func.named_children(&mut w) {
        if ch.kind() == "match" {
            if let Some(expr) = ch.child_by_field_name("expression") {
                if let Some(e) = ast_expr(src, expr, HASKELL_AST) {
                    return vec![Stmt::Expr(e)];
                }
            }
        }
    }
    vec![]
}

fn simple_haskell_body(text: &str) -> Option<Vec<Stmt>> {
    Some(vec![Stmt::Expr(simple_haskell_expr(text.trim())?)])
}

fn simple_haskell_expr(text: &str) -> Option<Expr> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(rest) = text.strip_prefix("print ") {
        return Some(Expr::Call {
            callee: Box::new(Expr::Ident("print".into())),
            args: vec![simple_haskell_expr(rest.trim())?],
        });
    }
    if let Some((lhs, rhs)) = text.split_once(" + ") {
        return Some(Expr::Binary {
            op: "+".into(),
            lhs: Box::new(simple_haskell_expr(lhs)?),
            rhs: Box::new(simple_haskell_expr(rhs)?),
        });
    }
    if let Ok(value) = text.parse::<i64>() {
        return Some(Expr::IntLit(value));
    }
    if (text.starts_with('"') && text.ends_with('"'))
        || (text.starts_with('\'') && text.ends_with('\''))
    {
        return Some(Expr::StringLit(text[1..text.len() - 1].to_string()));
    }
    Some(Expr::Ident(text.to_string()))
}

// ─── V ───────────────────────────────────────────────────────────────
