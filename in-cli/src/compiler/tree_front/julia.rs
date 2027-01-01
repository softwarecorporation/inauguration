use super::extract::{
    AstShape, ast_body, ast_expr, collect_kinds, decl_fn, extract_fn_nodes, first_named,
    infer_expr_type, last_named, named_descendant, node_txt, normalize_entry, simple_bounded_body,
};
use crate::core_ir::{Decl, Expr, Stmt, Typ, Visibility};
use tree_sitter::Node;

const JULIAAST: AstShape = AstShape {
    block_kinds: &["block", "compound_statement"],
    return_kinds: &["return_statement"],
    expr_stmt_kinds: &[],
    local_decl_kinds: &[],
    assignment_kinds: &["assignment"],
    if_kinds: &["if_statement"],
    while_kinds: &["while_statement", "for_statement"],
    call_kinds: &["function_call", "call_expression"],
    arg_container_kinds: &["argument_list", "arguments"],
    arg_wrapper_kinds: &[],
    paren_kinds: &["parenthesized_expression"],
    binary_kinds: &["binary_expression"],
    unary_kinds: &["unary_expression"],
    int_kinds: &["integer"],
    string_kinds: &["string", "string_literal"],
    type_kinds: &[],
    local_decl_prefixes: &[],
    shell_first_kinds: &[],
    shell_last_kinds: &[],
    try_kinds: &["try_statement"],
    catch_kinds: &["catch_clause"],
    match_kinds: &[],
    first_assignment_is_let: true,
    strict_args: false,
    binary_precedence: None,
    string_decoder: None,
    number_decoder: None,
};

pub(super) fn extract_julia(src: &[u8], root: Node<'_>) -> Result<Vec<Decl>, String> {
    let mut decls = Vec::new();

    let mut struct_nodes = Vec::new();
    collect_kinds(root, &["struct_definition"], &mut struct_nodes);
    for s in struct_nodes {
        if let Some(d) = julia_struct_decl(src, s) {
            decls.push(d);
        }
    }

    let mut mod_nodes = Vec::new();
    collect_kinds(root, &["module_definition"], &mut mod_nodes);
    for m in mod_nodes {
        let name = m
            .child_by_field_name("name")
            .or_else(|| named_descendant(m, "identifier"))
            .map(|id| node_txt(src, id).trim().to_string());
        if let Some(name) = name {
            let (fields, methods) = julia_module_body(src, m);
            decls.push(Decl::Class {
                name,
                fields,
                methods,
                visibility: Visibility::Pub,
                extends: None,
                implements: vec![],
                type_params: vec![],
            });
        }
    }

    let mut func_nodes = Vec::new();
    collect_kinds(root, &["function_definition"], &mut func_nodes);
    for f in func_nodes {
        let is_in_module = f.parent().is_some_and(|p| p.kind() == "module_definition");
        if !is_in_module && let Some(d) = julia_function_decl(src, f) {
            decls.push(d);
        }
    }

    if decls.is_empty() {
        extract_fn_nodes(src, root, &["function_definition"], |src, n| {
            let sig = first_named(n, "signature").or_else(|| named_descendant(n, "signature"))?;
            let id = named_descendant(sig, "identifier").or_else(|| {
                let mut ids = Vec::new();
                collect_kinds(sig, &["identifier"], &mut ids);
                ids.into_iter().next()
            })?;
            let name = normalize_entry(node_txt(src, id).trim());
            Some(decl_fn(name, vec![], Typ::Void))
        })
    } else {
        Ok(decls)
    }
}

fn julia_struct_decl<'a>(src: &[u8], s: Node<'a>) -> Option<Decl> {
    let name = s
        .child_by_field_name("name")
        .or_else(|| named_descendant(s, "identifier"))
        .map(|id| node_txt(src, id).trim().to_string())?;
    let mut sfields = Vec::new();
    let body = s
        .child_by_field_name("body")
        .or_else(|| first_named(s, "block"));
    if let Some(body) = body {
        let mut w = body.walk();
        for ch in body.named_children(&mut w) {
            if ch.kind() == "identifier" || ch.kind() == "field" {
                sfields.push((
                    node_txt(src, ch).trim().to_string(),
                    Typ::Named("Any".into()),
                ));
            } else if ch.kind() == "parametric_type"
                && let Some(id) = named_descendant(ch, "identifier")
            {
                sfields.push((
                    node_txt(src, id).trim().to_string(),
                    Typ::Named("Any".into()),
                ));
            }
        }
    }
    Some(Decl::Struct {
        name,
        fields: sfields,
        type_params: vec![],
    })
}

fn julia_module_body<'a>(src: &[u8], m: Node<'a>) -> (Vec<(String, Typ)>, Vec<Decl>) {
    let fields = Vec::new();
    let mut methods = Vec::new();

    let body = m
        .child_by_field_name("body")
        .or_else(|| first_named(m, "block"));
    let Some(body) = body else {
        return (fields, methods);
    };

    let mut func_nodes = Vec::new();
    collect_kinds(body, &["function_definition"], &mut func_nodes);
    for f in func_nodes {
        if let Some(d) = julia_function_decl(src, f) {
            methods.push(d);
        }
    }

    (fields, methods)
}

fn julia_function_decl<'a>(src: &[u8], n: Node<'a>) -> Option<Decl> {
    let sig = first_named(n, "signature").or_else(|| named_descendant(n, "signature"))?;
    let id = named_descendant(sig, "identifier").or_else(|| {
        let mut ids = Vec::new();
        collect_kinds(sig, &["identifier"], &mut ids);
        ids.into_iter().next()
    })?;
    let name = normalize_entry(node_txt(src, id).trim());

    if let Some(call) = first_named(sig, "call_expression")
        && call.named_child(0) == Some(id)
        && let Some(args) = first_named(call, "argument_list")
        && let Some(decl) = integer_bindings(src, &name, args, n)
    {
        return Some(decl);
    }
    let params = julia_params(src, &sig);

    let body = super::extract::updated_return(src, n, crate::parser_registry::ParserId::Julia)
        .or_else(|| {
            n.child_by_field_name("body")
                .or_else(|| first_named(n, "block"))
                .or_else(|| last_named(n).filter(|child| child.kind() != "signature"))
                .map(|b| julia_body(src, b))
        })
        .unwrap_or_default();
    let ret = infer_julia_ret(&body);

    Some(Decl::Function {
        name,
        params,
        ret,
        body,
        type_params: vec![],
    })
}

// Julia and R both have untyped parameters and flat statement lists. Only
// specialize complete, straight-line integer bodies with an explicit return.
pub(super) fn integer_bindings(
    src: &[u8],
    name: &str,
    args: Node<'_>,
    block: Node<'_>,
) -> Option<Decl> {
    fn value(src: &[u8], node: Node<'_>) -> Option<Expr> {
        match node.kind() {
            "identifier" => Some(Expr::Ident(node_txt(src, node).into())),
            "argument" if node.child_by_field_name("name").is_none() => {
                value(src, node.child_by_field_name("value")?)
            }
            "integer_literal" | "float" => Some(Expr::IntLit(
                node_txt(src, node).parse::<i32>().ok()?.into(),
            )),
            "binary_expression" | "binary_operator" => {
                let op = node_txt(src, node.child(1)?);
                if node.child_count() != 3 || !matches!(op, "+" | "-" | "*") {
                    return None;
                }
                Some(Expr::Binary {
                    op: op.into(),
                    lhs: Box::new(value(src, node.child(0)?)?),
                    rhs: Box::new(value(src, node.child(2)?)?),
                })
            }
            "call_expression" | "call" if node.named_child_count() == 2 => {
                let callee = node.named_child(0).filter(|id| id.kind() == "identifier")?;
                let args = node.named_child(1)?;
                if node_txt(src, args).contains(';') || node_txt(src, callee) == "return" {
                    return None;
                }
                Some(Expr::Call {
                    callee: Box::new(value(src, callee)?),
                    args: args
                        .named_children(&mut args.walk())
                        .map(|arg| value(src, arg))
                        .collect::<Option<_>>()?,
                })
            }
            _ => None,
        }
    }
    if block.has_error() || args.has_error() || node_txt(src, args).contains(';') {
        return None;
    }
    let mut locals = std::collections::HashSet::from(["return"]);
    let mut params = Vec::new();
    for arg in args.named_children(&mut args.walk()) {
        let id = if arg.kind() == "parameter" && arg.named_child_count() == 1 {
            arg.named_child(0)?
        } else {
            arg
        };
        if id.kind() != "identifier" || !locals.insert(node_txt(src, id)) {
            return None;
        }
        params.push((node_txt(src, id).into(), Typ::Int));
    }
    let mut body = Vec::new();
    let mut stmt = block.named_child(0)?;
    if stmt.kind() == "signature" {
        stmt = stmt.next_named_sibling()?;
    }
    while let Some(next) = stmt.next_named_sibling() {
        let lhs = stmt.child(0)?;
        if !matches!(
            (stmt.kind(), node_txt(src, stmt.child(1)?)),
            ("assignment", "=") | ("binary_operator", "<-")
        ) || lhs.kind() != "identifier"
            || stmt.child_count() != 3
        {
            return None;
        }
        if !locals.insert(node_txt(src, lhs)) {
            return None;
        }
        body.push(Stmt::Let(
            node_txt(src, lhs).into(),
            Some(Typ::Int),
            value(src, stmt.child(2)?)?,
        ));
        stmt = next;
    }
    let result = match stmt.kind() {
        "return_statement" if stmt.named_child_count() == 1 => value(src, stmt.named_child(0)?)?,
        "call" if node_txt(src, stmt.child_by_field_name("function")?) == "return" => {
            let args = stmt.child_by_field_name("arguments")?;
            if args.named_child_count() != 1 {
                return None;
            }
            value(src, args.named_child(0)?)?
        }
        _ => return None,
    };
    if params.is_empty() && body.is_empty() && !matches!(result, Expr::Call { .. }) {
        return None; // Keep closed arithmetic on the checked constant path.
    }
    body.push(Stmt::Return(Some(result)));
    Some(Decl::Function {
        name: name.into(),
        params,
        ret: Typ::Int,
        body,
        type_params: vec![],
    })
}

fn infer_julia_ret(body: &[Stmt]) -> Typ {
    if let Some(Stmt::Expr(expr) | Stmt::Return(Some(expr))) = body.last() {
        let t = infer_expr_type(expr);
        if t.canonical() == Typ::Named("Any".into()) {
            return Typ::Void;
        }
        return t;
    }
    Typ::Void
}

fn julia_params<'a>(src: &[u8], sig: &Node<'a>) -> Vec<(String, Typ)> {
    let mut out = Vec::new();
    let plist = sig
        .child_by_field_name("parameters")
        .or_else(|| named_descendant(*sig, "parameter_list"))
        .or_else(|| {
            let mut lists = Vec::new();
            collect_kinds(*sig, &["parameter_list"], &mut lists);
            lists.into_iter().next()
        });
    let Some(plist) = plist else {
        return out;
    };
    let mut w = plist.walk();
    for ch in plist.named_children(&mut w) {
        let pk = ch.kind();
        if pk == "identifier" {
            out.push((
                node_txt(src, ch).trim().to_string(),
                Typ::Named("Any".into()),
            ));
        } else if pk == "optional_parameter" || pk == "keyword_parameter" {
            if let Some(id) = named_descendant(ch, "identifier") {
                out.push((
                    node_txt(src, id).trim().to_string(),
                    Typ::Named("Any".into()),
                ));
            }
        } else if (pk == "typed_parameter" || pk == "parameter")
            && let Some(id) = named_descendant(ch, "identifier")
        {
            out.push((
                node_txt(src, id).trim().to_string(),
                Typ::Named("Any".into()),
            ));
        }
    }
    out
}

fn julia_body(src: &[u8], body: Node<'_>) -> Vec<Stmt> {
    if body.kind() == "return_statement"
        && !body.has_error()
        && body.named_child_count() == 1
        && body
            .prev_named_sibling()
            .is_some_and(|prev| prev.kind() == "signature")
        && let Some(stmt) = body
            .named_child(0)
            .and_then(|v| super::extract::integer_return(src, v))
    {
        return vec![stmt];
    }
    // ponytail: try expression first (covers call_expression, juxtaposition_expression, etc.)
    if let Some(expr) = ast_expr(src, body, JULIAAST) {
        return vec![Stmt::Expr(expr)];
    }
    let stmts = ast_body(src, body, JULIAAST);
    if !stmts.is_empty() {
        return stmts;
    }
    simple_bounded_body(node_txt(src, body), "=")
        .or_else(|| ast_expr(src, body, JULIAAST).map(|expr| vec![Stmt::Expr(expr)]))
        .unwrap_or_default()
}
