use super::extract::{
    AstShape, ast_expr, ast_return_expr, collect_kinds, decl_fn, extract_fn_nodes, first_named,
    node_txt, normalize_entry, simple_bounded_body,
};
use crate::core_ir::{Decl, Expr, Stmt, Typ, Visibility};
use std::collections::HashSet;
use tree_sitter::Node;

const PERLAST: AstShape = AstShape {
    block_kinds: &["block"],
    return_kinds: &["return_expression"],
    expr_stmt_kinds: &[],
    local_decl_kinds: &[],
    assignment_kinds: &[],
    if_kinds: &["if_statement"],
    while_kinds: &["while_statement"],
    // ponytail: tree-sitter-perl 1.1.2 merged call/expr into binary_expression;
    // call extraction handled in perl-specific code
    call_kinds: &[
        "call_expression_with_spaced_args",
        "call_expression_with_bareword",
        "call_expression_with_args_with_brackets",
    ],
    arg_container_kinds: &["arguments", "array"],
    arg_wrapper_kinds: &[],
    paren_kinds: &[],
    binary_kinds: &["binary_expression"],
    unary_kinds: &["unary_expression"],
    int_kinds: &["integer"],
    string_kinds: &["string_double_quoted"],
    type_kinds: &[],
    local_decl_prefixes: &[],
    shell_first_kinds: &[],
    shell_last_kinds: &[],
    try_kinds: &[],
    catch_kinds: &[],
    match_kinds: &[],
    first_assignment_is_let: false,
    strict_args: false,
    binary_precedence: None,
    string_decoder: None,
    number_decoder: None,
};

pub(super) fn extract_perl(src: &[u8], root: Node<'_>) -> Result<Vec<Decl>, String> {
    let mut decls = Vec::new();

    let mut pkg_nodes = Vec::new();
    collect_kinds(root, &["package_statement"], &mut pkg_nodes);
    // A semicolon package declaration also scopes its following sibling subs.
    let package_start = pkg_nodes.first().map_or(src.len(), Node::start_byte);
    for pkg in pkg_nodes {
        if let Some(d) = perl_package_decl(src, pkg) {
            decls.push(d);
        }
    }

    let mut func_nodes = Vec::new();
    collect_kinds(root, &["function_definition"], &mut func_nodes);
    for f in func_nodes {
        let is_class_method = f.parent().is_some_and(|p| p.kind() == "package_statement");
        if f.parent() == Some(root)
            && f.start_byte() < package_start
            && let Some(block) = f.child_by_field_name("body")
            && let Some(ret) = first_named(block, "return_expression")
            && ret.named_child_count() > 0
            && has_scalar_or_call(block)
            && super::extract::updated_return(src, block, crate::parser_registry::ParserId::Perl)
                .is_none()
            && let Some(name) = f.child_by_field_name("name")
        {
            let name = normalize_entry(node_txt(src, name));
            let decl = integer_sub(src, f, block, &name, &decls).ok_or_else(|| {
                format!("unsupported Perl integer binding, expression or call in sub {name}")
            })?;
            decls.push(decl);
            continue;
        }
        if !is_class_method && let Some(d) = perl_function_decl(src, f) {
            decls.push(d);
        }
    }

    if decls.is_empty() {
        extract_fn_nodes(src, root, &["function_definition"], |src, n| {
            let name_n = n.child_by_field_name("name")?;
            let name = normalize_entry(node_txt(src, name_n).trim());
            Some(decl_fn(name, vec![], Typ::Void))
        })
    } else {
        Ok(decls)
    }
}

fn has_scalar_or_call(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "scalar_variable" | "call_expression_with_args_with_brackets"
    ) || node
        .named_children(&mut node.walk())
        .any(has_scalar_or_call)
}

fn binary_parts<'a, 's>(src: &'s [u8], node: Node<'a>) -> Option<(Node<'a>, &'s str, Node<'a>)> {
    if node.kind() != "binary_expression" || node.named_child_count() != 2 {
        return None;
    }
    let left = node.named_child(0)?;
    let right = node.named_child(1)?;
    let op = std::str::from_utf8(src.get(left.end_byte()..right.start_byte())?).ok()?;
    Some((left, op.trim(), right))
}

fn integer_expr(
    src: &[u8],
    node: Node<'_>,
    bound: &HashSet<String>,
    decls: &[Decl],
) -> Option<Expr> {
    let lower = |n| integer_expr(src, n, bound, decls);
    match node.kind() {
        "integer" => super::extract::integer_arithmetic(node_txt(src, node)),
        "scalar_variable" => Some(Expr::Ident(
            bound.get(node_txt(src, node).strip_prefix('$')?)?.clone(),
        )),
        "binary_expression" => {
            let (left, op @ ("+" | "-" | "*"), right) = binary_parts(src, node)? else {
                return None;
            };
            Some(Expr::Binary {
                lhs: Box::new(lower(left)?),
                op: op.into(),
                rhs: Box::new(lower(right)?),
            })
        }
        "call_expression_with_args_with_brackets" if node.named_child_count() == 2 => {
            let target = node.named_child(0)?;
            let name = node_txt(src, target.child_by_field_name("function_name")?);
            let args = node.child_by_field_name("args")?;
            if target.kind() != "call_expression_with_bareword"
                || node_txt(src, target) != name
                || args.kind() != "array"
                || args.named_child_count() > 1
                || !decls.iter().any(|d| {
                    matches!(d, Decl::Function { name: callee, params, ret: Typ::Int, .. }
                    if callee == name && params.len() == args.named_child_count())
                })
            {
                return None;
            }
            let args = args
                .named_children(&mut args.walk())
                .map(lower)
                .collect::<Option<_>>()?;
            Some(Expr::Call {
                callee: Box::new(Expr::Ident(name.into())),
                args,
            })
        }
        _ => None,
    }
}

// Perl's `my ($n) = @_` is a positional parameter only at the start of
// the sub. Every ordinary `my $x = ...` binds after its initializer.
fn integer_sub(
    src: &[u8],
    f: Node<'_>,
    block: Node<'_>,
    name: &str,
    decls: &[Decl],
) -> Option<Decl> {
    if f.has_error() || f.named_child_count() != 2 {
        return None;
    }
    let mut bound = HashSet::new();
    let mut params = Vec::new();
    let mut body = Vec::new();
    let mut cursor = block.walk();
    let count = block.named_child_count().checked_sub(1)?;
    let ret = block.named_child(count as u32)?;
    if ret.kind() != "return_expression" || ret.named_child_count() != 1 {
        return None;
    }
    for (index, stmt) in block.named_children(&mut cursor).take(count).enumerate() {
        let (decl, "=", rhs) = binary_parts(src, stmt)? else {
            return None;
        };
        if decl.kind() != "variable_declaration"
            || decl.named_child_count() != 2
            || node_txt(src, decl.named_child(0)?) != "my"
        {
            return None;
        }
        let target = decl.named_child(1)?;
        let param = target.kind() == "array";
        let scalar = if param {
            if index != 0 || target.named_child_count() != 1 || node_txt(src, rhs) != "@_" {
                return None;
            }
            target.named_child(0)?
        } else {
            target
        };
        let id = node_txt(src, scalar).strip_prefix('$')?;
        if scalar.kind() != "scalar_variable"
            || !id.as_bytes().first()?.is_ascii_alphabetic()
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || bound.contains(id)
        {
            return None;
        }
        if param {
            params.push((id.into(), Typ::Int));
        } else {
            body.push(Stmt::Let(
                id.into(),
                Some(Typ::Int),
                integer_expr(src, rhs, &bound, decls)?,
            ));
        }
        bound.insert(id.to_owned());
    }
    body.push(Stmt::Return(Some(integer_expr(
        src,
        ret.named_child(0)?,
        &bound,
        decls,
    )?)));
    Some(Decl::Function {
        name: name.into(),
        params,
        ret: Typ::Int,
        body,
        type_params: vec![],
    })
}

fn perl_package_decl<'a>(src: &[u8], pkg: Node<'a>) -> Option<Decl> {
    let name_n = pkg.child_by_field_name("name")?;
    let name = node_txt(src, name_n).trim().to_string();
    let (fields, methods) = perl_package_body(src, pkg);
    Some(Decl::Class {
        name,
        fields,
        methods,
        visibility: Visibility::Pub,
        extends: None,
        implements: vec![],
        type_params: vec![],
    })
}

fn perl_package_body<'a>(src: &[u8], pkg: Node<'a>) -> (Vec<(String, Typ)>, Vec<Decl>) {
    let mut fields = Vec::new();
    let mut methods = Vec::new();

    let mut my_nodes = Vec::new();
    collect_kinds(pkg, &["variable_declaration"], &mut my_nodes);
    for my_stmt in my_nodes {
        let mut vars = Vec::new();
        collect_kinds(
            my_stmt,
            &["scalar_variable", "array", "hash", "identifier"],
            &mut vars,
        );
        for v in vars {
            let field_name = node_txt(src, v)
                .trim()
                .trim_start_matches(['$', '@', '%'])
                .to_string();
            if !field_name.is_empty() {
                fields.push((field_name, Typ::Named("Any".into())));
            }
        }
    }

    let mut func_nodes = Vec::new();
    collect_kinds(pkg, &["function_definition"], &mut func_nodes);
    for f in func_nodes {
        if let Some(d) = perl_function_decl(src, f) {
            methods.push(d);
        }
    }

    (fields, methods)
}

fn perl_function_decl<'a>(src: &[u8], n: Node<'a>) -> Option<Decl> {
    let name_n = n.child_by_field_name("name")?;
    let name = normalize_entry(node_txt(src, name_n).trim());
    let params = perl_params(src, n);
    let block = n
        .child_by_field_name("body")
        .or_else(|| first_named(n, "block"));
    let (ret, body) = if let Some(stmts) = block.and_then(|b| {
        super::extract::updated_return(src, b, crate::parser_registry::ParserId::Perl)
    }) {
        (Typ::Int, stmts)
    } else if let Some(b) = block
        && !b.has_error()
        && b.named_child_count() == 1
        && let Some(ret) = first_named(b, "return_expression")
        && ret.named_child_count() == 1
        && let Some(expr) = ret.named_child(0)
        && let Some(stmt) = super::extract::integer_return(src, expr)
    {
        (Typ::Int, vec![stmt])
    } else {
        (
            Typ::Void,
            block.map(|b| perl_body(src, b)).unwrap_or_default(),
        )
    };
    Some(Decl::Function {
        name,
        params,
        ret,
        body,
        type_params: vec![],
    })
}

fn perl_params<'a>(src: &[u8], n: Node<'a>) -> Vec<(String, Typ)> {
    let mut out = Vec::new();
    let sig = n.child_by_field_name("signature");
    if let Some(sig) = sig {
        let mut w = sig.walk();
        for ch in sig.named_children(&mut w) {
            let raw = node_txt(src, ch).trim();
            let clean = raw.trim_start_matches(['$', '@', '%']);
            if !clean.is_empty() && ch.kind() != "{" {
                out.push((clean.to_string(), Typ::Named("Any".into())));
            }
        }
    }
    if out.is_empty() {
        let mut body_node = n.child_by_field_name("body");
        if body_node.is_none() {
            body_node = first_named(n, "block");
        }
        if let Some(b) = body_node {
            let mut w = b.walk();
            for ch in b.named_children(&mut w) {
                if ch.kind() == "variable_declaration" {
                    let mut vars = Vec::new();
                    collect_kinds(
                        ch,
                        &["scalar_variable", "array", "hash", "identifier"],
                        &mut vars,
                    );
                    for v in vars {
                        let clean = node_txt(src, v)
                            .trim()
                            .trim_start_matches(['$', '@', '%'])
                            .to_string();
                        if !clean.is_empty() {
                            out.push((clean, Typ::Named("Any".into())));
                        }
                    }
                }
            }
        }
    }
    out
}

fn perl_body(src: &[u8], body: Node<'_>) -> Vec<Stmt> {
    // ponytail: tree-sitter-perl 1.1.2 uses binary_expression for both
    // assignments and binary ops, and variable_declaration for my/our.
    // The generic ast_body can't distinguish them, so we handle manually.
    let mut out = Vec::new();
    let mut w = body.walk();
    for ch in body.named_children(&mut w) {
        match ch.kind() {
            "return_expression" => {
                out.push(Stmt::Return(
                    ast_return_expr(src, ch, PERLAST).unwrap_or(None),
                ));
            }
            "call_expression_with_spaced_args" | "call_expression_with_bareword" => {
                if let Some(expr) = ast_expr(src, ch, PERLAST) {
                    out.push(Stmt::Expr(expr));
                }
            }
            "if_statement" | "while_statement" => {
                let kind = ch.kind();
                // condition is wrapped in array child
                let mut cw = ch.walk();
                let cond = ch
                    .named_children(&mut cw)
                    .find(|c| c.kind() == "array")
                    .and_then(|a| a.named_child(0))
                    .and_then(|ex| ast_expr(src, ex, PERLAST));
                let mut cw2 = ch.walk();
                let blocks: Vec<Node<'_>> = ch
                    .named_children(&mut cw2)
                    .filter(|c| c.kind() == "block")
                    .collect();
                if kind == "if_statement" {
                    if let Some(cond) = cond {
                        let then_body = blocks
                            .first()
                            .map(|b| perl_body(src, *b))
                            .unwrap_or_default();
                        let else_body = if blocks.len() > 1 {
                            perl_body(src, blocks[1])
                        } else if let Some(ec) = ch
                            .named_children(&mut ch.walk())
                            .find(|c| c.kind() == "else_clause")
                        {
                            let mut ew = ec.walk();
                            ec.named_children(&mut ew)
                                .find(|b| b.kind() == "block")
                                .map(|b| perl_body(src, b))
                                .unwrap_or_default()
                        } else {
                            vec![]
                        };
                        out.push(Stmt::If {
                            cond,
                            then_body,
                            else_body,
                        });
                    }
                } else {
                    if let Some(cond) = cond {
                        let body = blocks
                            .first()
                            .map(|b| perl_body(src, *b))
                            .unwrap_or_default();
                        out.push(Stmt::Loop {
                            kind: crate::core_ir::LoopKind::While,
                            cond: Some(cond),
                            body,
                        });
                    }
                }
            }
            "binary_expression" => {
                // ponytail: Perl binary_expression has no field names;
                // use positional children: left=named_child(0), right=named_child(1)
                let left = ch.named_child(0);
                let right = ch.named_child(1);
                if let Some(l) = left {
                    match l.kind() {
                        "variable_declaration" => {
                            // my $x = 42
                            let name = l
                                .named_children(&mut l.walk())
                                .find(|c| c.kind() == "scalar_variable")
                                .map(|v| {
                                    node_txt(src, v).trim().trim_start_matches('$').to_string()
                                });
                            if let Some(n) = name {
                                if let Some(r) = right {
                                    if let Some(e) = ast_expr(src, r, PERLAST) {
                                        out.push(Stmt::Let(n, None, e));
                                    }
                                }
                            }
                        }
                        "scalar_variable" => {
                            // $x = 42  (assignment)
                            let name = node_txt(src, l).trim().trim_start_matches('$').to_string();
                            if let Some(r) = right {
                                if let Some(e) = ast_expr(src, r, PERLAST) {
                                    out.push(Stmt::Assign(name, e));
                                }
                            }
                        }
                        _ => {
                            // regular binary expression: 2 + 3 * 4
                            if let Some(e) = ast_expr(src, ch, PERLAST) {
                                out.push(Stmt::Expr(e));
                            }
                        }
                    }
                } else if let Some(e) = ast_expr(src, ch, PERLAST) {
                    out.push(Stmt::Expr(e));
                }
            }
            _ => {
                if let Some(e) = ast_expr(src, ch, PERLAST) {
                    out.push(Stmt::Expr(e));
                }
            }
        }
    }
    if !out.is_empty() {
        return out;
    }
    simple_bounded_body(node_txt(src, body), "=").unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extract(source: &str) -> Result<Vec<Decl>, String> {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_perl::LANGUAGE.into())
            .unwrap();
        let tree = parser.parse(source, None).unwrap();
        extract_perl(source.as_bytes(), tree.root_node())
    }

    #[test]
    fn positional_parameter_and_call_preserve_argument() {
        let decls =
            extract("sub bump { my ($n) = @_; return $n + 5; }\nsub answer { return bump(37); }")
                .unwrap();
        assert!(
            matches!(&decls[0], Decl::Function { params, ret: Typ::Int, body, .. }
            if params == &[("n".to_owned(), Typ::Int)] && matches!(body.as_slice(),
                [Stmt::Return(Some(Expr::Binary { lhs, op, rhs }))]
                if **lhs == Expr::Ident("n".into()) && op == "+" && **rhs == Expr::IntLit(5)))
        );
        assert!(
            matches!(&decls[1], Decl::Function { ret: Typ::Int, body, .. }
            if matches!(body.as_slice(), [Stmt::Return(Some(Expr::Call { callee, args }))]
                if **callee == Expr::Ident("bump".into()) && args == &[Expr::IntLit(37)]))
        );
    }

    #[test]
    fn local_initializers_use_prior_bindings_and_empty_calls() {
        let decls = extract("sub seed { return 17; }\nsub answer { my $x = seed(); my $y = $x + 4; return $y * 2; }").unwrap();
        assert!(
            matches!(&decls[1], Decl::Function { ret: Typ::Int, params, body, .. }
            if params.is_empty() && matches!(body.as_slice(), [
                Stmt::Let(x, _, Expr::Call { callee, args }),
                Stmt::Let(y, _, Expr::Binary { lhs, .. }),
                Stmt::Return(Some(Expr::Binary { lhs: result, .. }))
            ] if **callee == Expr::Ident("seed".into()) && args.is_empty()
                && **lhs == Expr::Ident(x.clone()) && **result == Expr::Ident(y.clone())))
        );
    }

    #[test]
    fn refuses_unproven_integer_bodies() {
        for source in [
            "sub answer { my $x = $x + 1; return $x; }",
            "sub answer { my ($x) = @other; return $x; }",
            "sub answer { my $x = 1; print(2); return $x; }",
            "sub answer { return missing(1); }",
            "sub seed { return 1; } sub answer { return seed(2); }",
        ] {
            assert!(
                extract(source).unwrap_err().contains("unsupported Perl"),
                "{source}"
            );
        }
    }
}
