use super::extract::{AstShape, ast_body, collect_kinds, first_named, node_txt, normalize_entry};
use super::integer_functions::checked_integer_functions;
use crate::core_ir::{Decl, Expr, Stmt, Typ};
use tree_sitter::Node;

const LOLCATAST: AstShape = AstShape {
    block_kinds: &["source_file", "function_declaration", "if_statement"],
    return_kinds: &["return_statement"],
    expr_stmt_kinds: &["expression_statement", "print_statement"],
    local_decl_kinds: &["variable_declaration"],
    assignment_kinds: &["assignment"],
    if_kinds: &["if_statement"],
    while_kinds: &["loop_statement"],
    call_kinds: &["function_call"],
    arg_container_kinds: &["argument"],
    arg_wrapper_kinds: &["_expression"],
    paren_kinds: &[],
    binary_kinds: &["binary_expression"],
    unary_kinds: &["unary_expression"],
    int_kinds: &["number"],
    string_kinds: &["string"],
    type_kinds: &[],
    local_decl_prefixes: &["I HAS A "],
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

pub(super) fn extract_lolcat(src: &[u8], root: Node<'_>) -> Result<Vec<Decl>, String> {
    if !root.has_error()
        && let Some(decls) = integer_program(src, root)
    {
        return Ok(decls);
    }
    let mut decls = Vec::new();

    let mut func_nodes = Vec::new();
    collect_kinds(root, &["function_declaration"], &mut func_nodes);
    for n in func_nodes {
        if let Some(d) = lolcat_function_decl(src, n) {
            decls.push(d);
        }
    }

    Ok(decls)
}

fn integer_program(src: &[u8], root: Node<'_>) -> Option<Vec<Decl>> {
    let version = root.named_child(0)?;
    if version.kind() != "version" || node_txt(src, version) != "1.2" {
        return None;
    }
    let mut decls = Vec::new();
    for f in root.named_children(&mut root.walk()).skip(1) {
        if f.kind() != "function_declaration" {
            return None;
        }
        let name = node_txt(src, f.child_by_field_name("name")?);
        if name != normalize_entry(name) {
            return None;
        }
        let mut params = Vec::new();
        let mut body = Vec::new();
        for stmt in f.named_children(&mut f.walk()).skip(1) {
            let id = || {
                let id = node_txt(src, stmt.child_by_field_name("name")?);
                (!matches!(id, "IT" | "WIN" | "FAIL" | "NOOB")).then(|| id.to_string())
            };
            let expr = || integer_expr(src, stmt.child_by_field_name("value")?);
            match stmt.kind() {
                "parameter" if stmt.child_count() == 2 && body.is_empty() => {
                    params.push((id()?, Typ::Int))
                }
                "variable_declaration" => body.push(Stmt::Let(id()?, Some(Typ::Int), expr()?)),
                "return_statement" if stmt.child(0)?.kind() == "FOUND YR" => {
                    body.push(Stmt::Return(Some(expr()?)))
                }
                _ => return None,
            }
        }
        decls.push(Decl::Function {
            name: name.into(),
            params,
            body,
            ret: Typ::Int,
            type_params: vec![],
        });
    }
    checked_integer_functions(decls)
}

fn integer_expr(src: &[u8], n: Node<'_>) -> Option<Expr> {
    Some(match n.kind() {
        "number" => Expr::IntLit(node_txt(src, n).parse().ok()?),
        "identifier" => Expr::Ident(node_txt(src, n).into()),
        "binary_expression" if n.child_count() == 4 => Expr::Binary {
            op: match n.child(0)?.kind() {
                "SUM OF" => "+",
                "DIFF OF" => "-",
                "PRODUKT OF" => "*",
                _ => return None,
            }
            .into(),
            lhs: Box::new(integer_expr(src, n.named_child(0)?)?),
            rhs: Box::new(integer_expr(src, n.named_child(1)?)?),
        },
        "function_call" if n.child((n.child_count() - 1) as u32)?.kind() == "MKAY" => {
            let name = node_txt(src, n.child_by_field_name("name")?);
            let mut args = Vec::new();
            for arg in n.named_children(&mut n.walk()).skip(1) {
                if arg.kind() != "argument" || arg.child_count() != 2 {
                    return None;
                }
                args.push(integer_expr(src, arg.named_child(0)?)?);
            }
            Expr::Call {
                callee: Box::new(Expr::Ident(name.into())),
                args,
            }
        }
        _ => return None,
    })
}

fn lolcat_function_decl<'a>(src: &[u8], n: Node<'a>) -> Option<Decl> {
    let name_n = n.child_by_field_name("name")?;
    let name = normalize_entry(node_txt(src, name_n).trim());
    let params = lolcat_params(src, n);
    let body = ast_body(src, n, LOLCATAST);
    Some(Decl::Function {
        name,
        params,
        ret: Typ::Named("dynamic".into()),
        body,
        type_params: vec![],
    })
}

fn lolcat_params<'a>(src: &[u8], n: Node<'a>) -> Vec<(String, Typ)> {
    let mut params = Vec::new();
    let mut param_nodes = Vec::new();
    collect_kinds(n, &["parameter"], &mut param_nodes);
    for p in param_nodes {
        let name_n = p
            .child_by_field_name("name")
            .or_else(|| first_named(p, "identifier"));
        if let Some(name_n) = name_n {
            let pname = normalize_entry(node_txt(src, name_n).trim());
            params.push((pname, Typ::Named("dynamic".into())));
        }
    }
    params
}
