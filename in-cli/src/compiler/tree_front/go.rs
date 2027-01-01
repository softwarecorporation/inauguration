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
    number_decoder: Some(go_integer),
};

pub(super) fn go_integer(raw: &str) -> Option<Expr> {
    let digits = raw.replace('_', "").to_ascii_lowercase();
    let (digits, radix) = if let Some(s) = digits.strip_prefix("0x") {
        (s, 16)
    } else if let Some(s) = digits.strip_prefix("0b") {
        (s, 2)
    } else if let Some(s) = digits.strip_prefix("0o") {
        (s, 8)
    } else if digits.starts_with('0') {
        (digits.as_str(), 8)
    } else {
        (digits.as_str(), 10)
    };
    i64::from_str_radix(digits, radix).ok().map(Expr::IntLit)
}

fn norm_go_type(raw: &str) -> Typ {
    match raw.trim() {
        "int" | "int8" | "int16" | "int32" | "int64" | "uint" | "uint8" | "uint16" | "uint32"
        | "uint64" | "uintptr" | "byte" | "rune" => Typ::Int,
        "string" => Typ::String,
        "bool" => Typ::Bool,
        "float32" | "float64" => Typ::Float,
        other if other.starts_with("[]") => Typ::Named(other.to_string()),
        other if other.starts_with('*') => Typ::Named(other.to_string()),
        other => Typ::Named(other.to_string()),
    }
}

// Core Int has no unsigned high half. Prove a straight-line update against
// its initializer, or against every direct call of a scalar parameter.
pub(super) fn unsigned_update_fits(
    src: &[u8],
    target: Node<'_>,
    ty: Node<'_>,
    value: &Expr,
) -> Option<bool> {
    let name = node_txt(src, target);
    let fits = |n| super::extract::checked_integer(value, Some((name, n))).is_some();
    let stmt = target.parent()?.parent()?;
    let decl = ty.parent()?;
    if decl.kind() == "var_spec" {
        if stmt.prev_named_sibling()? != decl.parent()? {
            return None;
        }
        let initial = match decl.child_by_field_name("value") {
            Some(v) => match go_integer(node_txt(src, v))? {
                Expr::IntLit(n) => n,
                _ => return None,
            },
            None => 0,
        };
        return Some(fits(initial));
    }
    let function = decl.parent()?.parent()?;
    if function.kind() != "function_declaration"
        || stmt.prev_named_sibling().is_some()
        || stmt.parent()?.parent()? != function.child_by_field_name("body")?
    {
        return None;
    }
    let index = go_params(src, function)
        .iter()
        .position(|(id, _)| id == name)?;
    let callee = node_txt(src, function.child_by_field_name("name")?);
    let mut calls = Vec::new();
    super::extract::collect_kinds(function.parent()?, &["call_expression"], &mut calls);
    let mut seen = false;
    for call in calls {
        if node_txt(src, call.child_by_field_name("function")?) != callee {
            continue;
        }
        let args = call.child_by_field_name("arguments")?;
        let arg = args
            .named_children(&mut args.walk())
            .filter(|n| !n.is_extra())
            .nth(index)?;
        let Expr::IntLit(n) = go_integer(node_txt(src, arg))? else {
            return None;
        };
        if !fits(n) {
            return Some(false);
        }
        seen = true;
    }
    Some(seen)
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

fn composite_integer(src: &[u8], node: Node<'_>) -> Option<i128> {
    match node.kind() {
        "parenthesized_expression" => composite_integer(src, node.named_child(0)?),
        "unary_expression" => {
            let value = composite_integer(src, node.child_by_field_name("operand")?)?;
            match node_txt(src, node.child_by_field_name("operator")?) {
                "+" => Some(value),
                "-" => value.checked_neg(),
                _ => None,
            }
        }
        "int_literal" => {
            let raw = node_txt(src, node).replace('_', "").to_ascii_lowercase();
            let (digits, radix) = if let Some(digits) = raw.strip_prefix("0x") {
                (digits, 16)
            } else if let Some(digits) = raw.strip_prefix("0b") {
                (digits, 2)
            } else if let Some(digits) = raw.strip_prefix("0o") {
                (digits, 8)
            } else if raw.starts_with('0') && raw.len() > 1 {
                (raw.as_str(), 8)
            } else {
                (raw.as_str(), 10)
            };
            i128::from_str_radix(digits, radix).ok()
        }
        _ => None,
    }
}

fn composite_element(src: &[u8], node: Node<'_>, ty: &str) -> Option<Expr> {
    if node.has_error() || node.is_missing() {
        return None;
    }
    if node.kind() == "parenthesized_expression" {
        return composite_element(src, node.named_child(0)?, ty);
    }
    match ty {
        "string"
            if matches!(
                node.kind(),
                "interpreted_string_literal" | "raw_string_literal"
            ) =>
        {
            ast_expr(src, node, GO_AST)
        }
        "bool" if matches!(node.kind(), "true" | "false") => ast_expr(src, node, GO_AST),
        _ => {
            // Core IR erases Go integer widths, so check constant fit before lowering.
            let (min, max) = match ty {
                "int8" => (i8::MIN as i128, i8::MAX as i128),
                "int16" => (i16::MIN as i128, i16::MAX as i128),
                "int32" | "rune" => (i32::MIN as i128, i32::MAX as i128),
                "int" | "int64" => (i64::MIN as i128, i64::MAX as i128),
                "uint8" | "byte" => (0, u8::MAX as i128),
                "uint16" => (0, u16::MAX as i128),
                "uint32" => (0, u32::MAX as i128),
                "uint" | "uint64" => (0, u64::MAX as i128),
                // Identifiers, calls, and other expressions need Go type information.
                _ => return None,
            };
            let value = composite_integer(src, node)?;
            if !(min..=max).contains(&value) {
                return None;
            }
            // Wider unsigned constants cannot be represented by this literal IR.
            Some(Expr::IntLit(i64::try_from(value).ok()?))
        }
    }
}

pub(super) fn composite_literal(src: &[u8], node: Node<'_>) -> Option<Expr> {
    let ty = node.child_by_field_name("type")?;
    let body = node.child_by_field_name("body")?;
    let mut cursor = body.walk();
    if matches!(ty.kind(), "array_type" | "slice_type") {
        let element_type = node_txt(src, ty.child_by_field_name("element")?).trim();
        let mut items = Vec::new();
        for element in body.named_children(&mut cursor).filter(|n| !n.is_extra()) {
            if element.kind() != "literal_element" {
                return None;
            }
            items.push(composite_element(
                src,
                element.named_child(0)?,
                element_type,
            )?);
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
        let mut names = HashSet::new();
        for (name, _) in &params {
            if name != "_" && !names.insert(name) {
                return Err(format!("duplicate Go parameter `{name}`"));
            }
        }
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
