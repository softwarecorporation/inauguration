use super::extract::{
    AstShape, ast_defined_body, ast_expr, first_named, node_txt, normalize_entry,
};
use crate::core_ir::{Decl, Expr, Stmt, Typ};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

const GO_AST: AstShape = AstShape {
    block_kinds: &["block", "statement_list"],
    return_kinds: &["return_statement"],
    expr_stmt_kinds: &["expression_statement"],
    local_decl_kinds: &["short_var_declaration", "var_declaration"],
    assignment_kinds: &["assignment_statement"],
    if_kinds: &["if_statement"],
    while_kinds: &["for_statement"],
    call_kinds: &["call_expression"],
    arg_container_kinds: &["argument_list"],
    arg_wrapper_kinds: &[],
    paren_kinds: &["parenthesized_expression"],
    binary_kinds: &["binary_expression"],
    unary_kinds: &["unary_expression"],
    int_kinds: &["int_literal"],
    string_kinds: &["interpreted_string_literal", "raw_string_literal"],
    type_kinds: &["type", "type_identifier"],
    local_decl_prefixes: &[],
    shell_first_kinds: &["block"],
    shell_last_kinds: &[],
    try_kinds: &[],
    catch_kinds: &[],
    match_kinds: &["expression_switch_statement", "type_switch_statement"],
    first_assignment_is_let: false,
    strict_args: false,
    binary_precedence: None,
    string_decoder: None,
    number_decoder: None,
};

fn norm_go_type(raw: &str) -> Typ {
    match raw.trim() {
        "int" | "int8" | "int16" | "int32" | "int64" | "uint" | "uint8" | "uint16" | "uint32"
        | "uint64" | "byte" | "rune" => Typ::Int,
        "string" => Typ::String,
        "bool" => Typ::Bool,
        "float32" | "float64" => Typ::Float,
        other if other.starts_with("[]") => Typ::Named(other.to_string()),
        other if other.starts_with('*') => Typ::Named(other.to_string()),
        other => Typ::Named(other.to_string()),
    }
}

pub(super) fn go_params(src: &[u8], func: Node<'_>) -> Vec<(String, Typ)> {
    let mut out = Vec::new();
    if let Some(plist) = func.child_by_field_name("parameters") {
        let mut w = plist.walk();
        for ch in plist.named_children(&mut w) {
            if ch.kind() != "parameter_declaration" {
                continue;
            }
            let ty = ch
                .child_by_field_name("type")
                .map(|t| norm_go_type(node_txt(src, t).trim()))
                .unwrap_or(Typ::Named("Any".into()));
            let mut cursor = ch.walk();
            let mut names = ch.children_by_field_name("name", &mut cursor).peekable();
            if names.peek().is_none() {
                out.push(("_".into(), ty));
            } else {
                out.extend(names.map(|n| (node_txt(src, n).into(), ty.clone())));
            }
        }
    }
    out
}

pub(super) fn go_body(src: &[u8], body: Node<'_>) -> Vec<Stmt> {
    ast_defined_body(src, body, GO_AST)
}

pub(super) fn go_return_type(src: &[u8], func: Node<'_>) -> Option<Typ> {
    // ponytail: prefer field name; fallback scans only direct children between params and body
    if let Some(node) = func
        .child_by_field_name("result")
        .or_else(|| func.child_by_field_name("return_type"))
    {
        return Some(norm_go_type(node_txt(src, node).trim()));
    }
    let params = func.child_by_field_name("parameters")?;
    let mut saw_params = false;
    let mut w = func.walk();
    for node in func.named_children(&mut w) {
        if node == params {
            saw_params = true;
            continue;
        }
        if saw_params
            && matches!(
                node.kind(),
                "type_identifier" | "simple_type" | "qualified_type"
            )
        {
            return Some(norm_go_type(node_txt(src, node).trim()));
        }
        if node.kind() == "block" {
            break;
        }
    }
    None
}

pub(super) fn composite_literal(src: &[u8], node: Node<'_>) -> Option<Expr> {
    let ty = node.child_by_field_name("type")?;
    let body = node.child_by_field_name("body")?;
    let mut cursor = body.walk();
    if matches!(ty.kind(), "array_type" | "slice_type") {
        let mut items = Vec::new();
        for element in body.named_children(&mut cursor).filter(|n| !n.is_extra()) {
            if element.kind() != "literal_element" {
                return None;
            }
            items.push(ast_expr(src, element.named_child(0)?, GO_AST)?);
        }
        // Short fixed literals need implicit zero values, unlike slices.
        if ty.kind() == "array_type"
            && node_txt(src, ty.child_by_field_name("length")?)
                .parse::<usize>()
                .ok()?
                != items.len()
        {
            return None;
        }
        return Some(Expr::ArrayLit(items));
    }
    let name = first_named(node, "type_identifier")?;
    let mut fields = Vec::new();
    for element in body.named_children(&mut cursor).filter(|n| !n.is_extra()) {
        let key = element.child_by_field_name("key")?;
        let value = element.child_by_field_name("value")?;
        fields.push((node_txt(src, key).into(), ast_expr(src, value, GO_AST)?));
    }
    Some(Expr::StructInit {
        name: node_txt(src, name).into(),
        fields,
    })
}

pub(super) fn extract_go(src: &[u8], root: Node<'_>) -> Result<Vec<Decl>, String> {
    let mut decls = Vec::new();
    let mut methods = HashSet::new();
    let mut cursor = root.walk();
    for node in root.named_children(&mut cursor) {
        if node.kind() == "type_declaration" {
            let mut walk = node.walk();
            for spec in node.named_children(&mut walk) {
                let Some(record) = first_named(spec, "struct_type") else {
                    continue;
                };
                let name = spec
                    .child_by_field_name("name")
                    .ok_or("missing Go struct name")?;
                let list =
                    first_named(record, "field_declaration_list").ok_or("missing Go fields")?;
                let mut fields = Vec::new();
                let mut w = list.walk();
                for field in list.named_children(&mut w).filter(|n| !n.is_extra()) {
                    let ty = field
                        .child_by_field_name("type")
                        .ok_or("missing Go field type")?;
                    let mut names = field.walk();
                    let mut names = field.children_by_field_name("name", &mut names).peekable();
                    names.peek().ok_or("unsupported embedded Go field")?;
                    for id in names {
                        fields.push((node_txt(src, id).into(), norm_go_type(node_txt(src, ty))));
                    }
                }
                decls.push(Decl::Struct {
                    name: node_txt(src, name).into(),
                    fields,
                    type_params: vec![],
                });
            }
            continue;
        }
        if !matches!(node.kind(), "function_declaration" | "method_declaration") {
            continue;
        }
        let id = node
            .child_by_field_name("name")
            .ok_or("missing Go function name")?;
        let mut params = go_params(src, node);
        let mut body = node
            .child_by_field_name("body")
            .map(|b| go_body(src, b))
            .unwrap_or_default();
        let name = if let Some(receiver) = node.child_by_field_name("receiver") {
            let param =
                first_named(receiver, "parameter_declaration").ok_or("missing Go receiver")?;
            let binding = param
                .child_by_field_name("name")
                .ok_or("unnamed Go receiver")?;
            let owner = first_named(param, "pointer_type")
                .and_then(|p| first_named(p, "type_identifier"))
                .ok_or("expected a Go pointer receiver on a named type")?;
            let owner = node_txt(src, owner);
            let method = node_txt(src, id);
            methods.insert(method);
            // Native lowering passes `self` by address and other records by value.
            // Reserve it before binding the receiver so a Go parameter named self stays distinct.
            crate::core_bindings::normalize_function_with_references(
                &mut params,
                &mut body,
                &HashSet::from(["self".into()]),
                &HashMap::from([(node_txt(src, binding).into(), "self".into())]),
            );
            params.insert(0, ("self".into(), Typ::Named(owner.into())));
            format!("{owner}::{method}")
        } else {
            normalize_entry(node_txt(src, id))
        };
        decls.push(Decl::Function {
            name,
            params,
            ret: go_return_type(src, node).unwrap_or(Typ::Void),
            body,
            type_params: vec![],
        });
    }
    // Keep Go's explicit receiver binding: bare identifiers never denote fields.
    for decl in &mut decls {
        if let Decl::Function { body, .. } = decl {
            for stmt in body {
                crate::core_opt::map_stmt_exprs_mut(stmt, &mut |expr| {
                    if let Expr::Call { callee, args } = expr
                        && let Expr::Field { base, name } = callee.as_ref()
                        && methods.contains(name.as_str())
                    {
                        args.insert(0, *base.clone());
                        **callee = Expr::Ident(format!("{}{name}", crate::core_ir::METHOD_PREFIX));
                    }
                });
            }
        }
    }
    Ok(decls)
}
