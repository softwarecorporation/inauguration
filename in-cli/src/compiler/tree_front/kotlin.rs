use super::extract::{
    AstShape, ast_defined_body, extract_fn_nodes, first_named, named_descendant, node_txt,
    normalize_entry,
};
use crate::core_ir::{Decl, Expr, Stmt, Typ, Visibility};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

const KOTLIN_AST: AstShape = AstShape {
    block_kinds: &["block", "control_structure_body"],
    return_kinds: &["return_expression"],
    expr_stmt_kinds: &[],
    local_decl_kinds: &["property_declaration"],
    assignment_kinds: &["assignment"],
    if_kinds: &["if_expression"],
    while_kinds: &["while_statement", "while_expression"],
    call_kinds: &["call_expression"],
    arg_container_kinds: &["value_arguments"],
    arg_wrapper_kinds: &["value_argument"],
    paren_kinds: &["parenthesized_expression"],
    binary_kinds: &["binary_expression"],
    unary_kinds: &["unary_expression"],
    int_kinds: &["number_literal"],
    string_kinds: &["string_literal"],
    type_kinds: &["user_type", "type"],
    local_decl_prefixes: &[],
    shell_first_kinds: &["control_structure_body"],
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

pub(super) fn extract_kotlin(src: &[u8], root: Node<'_>) -> Result<Vec<Decl>, String> {
    let mut decls = Vec::new();
    let mut method_names = HashSet::new();
    let mut constructors = HashMap::new();
    let mut cursor = root.walk();
    for node in root.named_children(&mut cursor) {
        let Some(class_body) = first_named(node, "class_body").filter(|body| {
            node.kind() == "class_declaration"
                && first_named(*body, "property_declaration").is_some()
        }) else {
            // Fieldless declarations, including abstract signatures, keep
            // their existing free-function representation.
            decls.extend(extract_fn_nodes(
                src,
                node,
                &["function_declaration"],
                kotlin_function,
            )?);
            continue;
        };
        let name = node_txt(
            src,
            node.child_by_field_name("name")
                .ok_or("missing class name")?,
        );
        let is_abstract = first_named(node, "modifiers")
            .and_then(|mods| first_named(mods, "inheritance_modifier"))
            .is_some_and(|modifier| node_txt(src, modifier) == "abstract");
        if first_named(node, "primary_constructor").is_some_and(|ctor| {
            !is_abstract
                || ctor.child_count() != 1
                || ctor.has_error()
                || first_named(ctor, "class_parameters")
                    .is_none_or(|params| params.named_child_count() != 0)
        }) || first_named(node, "delegation_specifiers").is_some()
        {
            return Err(format!(
                "unsupported Kotlin constructor or inheritance: {name}"
            ));
        }
        let mut fields = Vec::new();
        let mut initializers = Vec::new();
        let mut methods = Vec::new();
        let mut members = class_body.walk();
        for member in class_body
            .named_children(&mut members)
            .filter(|m| !m.is_extra())
        {
            match member.kind() {
                "property_declaration" => {
                    let var = first_named(member, "variable_declaration")
                        .ok_or("expected Kotlin field")?;
                    let id = first_named(var, "identifier").ok_or("expected Kotlin field name")?;
                    let literal = first_named(member, "number_literal")
                        .ok_or("expected integer initializer")?;
                    if member.child(0).is_none_or(|token| token.kind() != "var")
                        || member.named_child_count() != 2
                        || node_txt(src, id) == "self"
                        || first_named(var, "user_type")
                            .is_some_and(|ty| node_txt(src, ty) != "Int")
                    {
                        return Err(format!("unsupported Kotlin property in {name}"));
                    }
                    let raw = node_txt(src, literal);
                    let (ty, value) = if var.named_child_count() == 1 {
                        let value = integer_magnitude(raw.strip_suffix('L').unwrap_or(raw))
                            .ok_or("invalid Kotlin integer field initializer")?;
                        let ty = if raw.ends_with('L') || value > i64::from(i32::MAX) {
                            Typ::Named("Long".into())
                        } else {
                            Typ::Int
                        };
                        (ty, value)
                    } else {
                        let value = int_literal(raw, false)
                            .ok_or("invalid Kotlin Int field initializer")?;
                        (Typ::Int, i64::from(value))
                    };
                    let id = node_txt(src, id).to_string();
                    fields.push((id.clone(), ty));
                    initializers.push((id, Expr::IntLit(value)));
                }
                "function_declaration" => {
                    let method = kotlin_function(src, member).ok_or("invalid Kotlin method")?;
                    if let Decl::Function { name, .. } = &method
                        && !method_names.insert(name.clone())
                    {
                        return Err(format!("ambiguous Kotlin method: {name}"));
                    }
                    methods.push(method);
                }
                _ => return Err(format!("unsupported Kotlin member of {name}")),
            }
        }
        // Rename lexical bindings that shadow fields before class desugaring
        // qualifies the remaining bare names as receiver accesses.
        let mut reserved: HashSet<_> = initializers.iter().map(|(id, _)| id.clone()).collect();
        reserved.insert("self".into());
        let receiver = HashMap::from([("this".into(), "self".into())]);
        for method in &mut methods {
            if let Decl::Function { params, body, .. } = method {
                crate::core_bindings::normalize_function_with_references(
                    params, body, &reserved, &receiver,
                );
            }
        }
        decls.push(Decl::Class {
            name: name.into(),
            fields,
            methods,
            visibility: Visibility::Pub,
            extends: None,
            implements: vec![],
            type_params: vec![],
        });
        constructors.insert(name, (!is_abstract).then_some(initializers));
    }
    for decl in &mut decls {
        if let Decl::Function { body, .. } = decl {
            for stmt in body {
                if let Stmt::Let(_, _, value) = stmt
                    && let Expr::Call { callee, args } = value
                    && let Expr::Ident(name) = callee.as_ref()
                    && let Some(fields) = constructors.get(name.as_str())
                    && args.is_empty()
                {
                    let Some(fields) = fields else {
                        return Err(format!("cannot construct abstract Kotlin class: {name}"));
                    };
                    *value = Expr::StructInit {
                        name: name.clone(),
                        fields: fields.clone(),
                    };
                }
            }
        }
    }
    Ok(decls)
}

fn kotlin_function(src: &[u8], n: Node<'_>) -> Option<Decl> {
    let name_n = n.child_by_field_name("name")?;
    let name = normalize_entry(node_txt(src, name_n).trim());
    let params = kotlin_params(src, n);
    let ret = n
        .child_by_field_name("type")
        .map(|t| Typ::Named(node_txt(src, t).trim().to_string()))
        .or_else(|| kotlin_return_type(src, n))
        .unwrap_or(Typ::Void);
    let body = n
        .child_by_field_name("body")
        .or_else(|| first_named(n, "function_body"))
        .map(|b| kotlin_body(src, b))
        .unwrap_or_default();
    Some(Decl::Function {
        name,
        params,
        ret,
        body,
        type_params: vec![],
    })
}

fn kotlin_return_type(src: &[u8], fun: Node<'_>) -> Option<Typ> {
    let params = named_descendant(fun, "function_value_parameters")?;
    let mut after_params = false;
    let mut w = fun.walk();
    for ch in fun.named_children(&mut w) {
        if ch == params {
            after_params = true;
            continue;
        }
        if after_params && matches!(ch.kind(), "user_type" | "type") {
            return Some(Typ::Named(node_txt(src, ch).trim().to_string()));
        }
        if ch.kind() == "function_body" {
            break;
        }
    }
    None
}

fn kotlin_params<'a>(src: &[u8], fun: Node<'a>) -> Vec<(String, Typ)> {
    let mut out = Vec::new();
    let Some(params) = named_descendant(fun, "function_value_parameters") else {
        return out;
    };
    let mut w = params.walk();
    for ch in params.named_children(&mut w) {
        if ch.kind() != "parameter" {
            continue;
        }
        let Some(id) = first_named(ch, "identifier") else {
            continue;
        };
        let pname = node_txt(src, id).trim().to_string();
        let mut ty = Typ::Named("Any".into());
        let mut cw = ch.walk();
        for sub in ch.named_children(&mut cw) {
            if sub.kind() == "user_type" || sub.kind() == "type" {
                ty = Typ::Named(node_txt(src, sub).trim().to_string());
                break;
            }
        }
        out.push((pname, ty));
    }
    out
}

fn kotlin_body(src: &[u8], body: Node<'_>) -> Vec<Stmt> {
    if writes_local(src, body, &|decl| {
        decl.child(0).is_some_and(|token| token.kind() == "val") && decl.named_child_count() > 1
    }) {
        return vec![super::extract::refused_stmt("Kotlin val reassignment")];
    }
    ast_defined_body(src, body, KOTLIN_AST)
}

fn writes_local(src: &[u8], node: Node<'_>, matches: &impl Fn(Node<'_>) -> bool) -> bool {
    let target = match node.kind() {
        "assignment" => node.child_by_field_name("left"),
        "unary_expression"
            if node
                .child_by_field_name("operator")
                .is_some_and(|op| matches!(op.kind(), "++" | "--")) =>
        {
            node.child_by_field_name("argument")
        }
        _ => None,
    };
    if let Some(id) = target.filter(|id| id.kind() == "identifier")
        && local_decl(src, node, node_txt(src, id)).is_some_and(matches)
    {
        return true;
    }
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .any(|child| writes_local(src, child, matches))
}

fn integer_magnitude(raw: &str) -> Option<i64> {
    let digits = raw.replace('_', "");
    let (digits, radix) = match digits.as_bytes() {
        [b'0', b'x' | b'X', ..] => (&digits[2..], 16),
        [b'0', b'b' | b'B', ..] => (&digits[2..], 2),
        [b'0', _, ..] => return None,
        _ => (digits.as_str(), 10),
    };
    i64::from_str_radix(digits, radix).ok()
}

fn int_literal(raw: &str, negative: bool) -> Option<i32> {
    // Keep suffixes so Long and UInt fail parsing in an Int context.
    let value = integer_magnitude(raw)?;
    i32::try_from(if negative { -value } else { value }).ok()
}

// Kotlin permits a fitting integer literal in a Byte or Short declaration.
// Keep the promoted Int only when no subsequent store can change its width.
pub(super) fn narrow_local(src: &[u8], decl: Node<'_>) -> Option<Stmt> {
    let var = first_named(decl, "variable_declaration")?;
    let ty = node_txt(src, first_named(var, "user_type")?);
    if !matches!(ty, "Byte" | "Short") || decl.named_child_count() != 2 {
        return None;
    }
    let init = decl.named_child(1)?;
    let (literal, negative) = match init.kind() {
        "number_literal" => (init, false),
        "unary_expression" => {
            let op = init.child_by_field_name("operator")?.kind();
            if !matches!(op, "+" | "-") {
                return None;
            }
            (first_named(init, "number_literal")?, op == "-")
        }
        _ => return None,
    };
    let n = int_literal(node_txt(src, literal), negative)?;
    if (ty == "Byte" && i8::try_from(n).is_err())
        || i16::try_from(n).is_err()
        || writes_local(src, decl.parent()?, &|written| written == decl)
    {
        return None;
    }
    let name = node_txt(src, first_named(var, "identifier")?);
    Some(Stmt::Let(
        name.into(),
        Some(Typ::Int),
        crate::core_ir::Expr::IntLit(n.into()),
    ))
}

pub(super) fn compound_assignment(src: &[u8], stmt: Node<'_>, op: Node<'_>) -> Option<Stmt> {
    use crate::core_ir::Expr;

    fn operation(lhs: Expr, op: &str, rhs: Expr) -> Option<Expr> {
        // Fold at Kotlin width so a divisor that wraps to zero stays unsafe.
        if let (Expr::IntLit(a), Expr::IntLit(b)) = (&lhs, &rhs) {
            let (a, b) = (*a as i32, *b as i32);
            let value = match op {
                "+" => a.wrapping_add(b),
                "-" => a.wrapping_sub(b),
                "*" => a.wrapping_mul(b),
                "/" if b != 0 => a.wrapping_div(b),
                "%" if b != 0 => a.wrapping_rem(b),
                _ => return None,
            };
            return Some(Expr::IntLit(value.into()));
        }
        match op {
            "+" | "-" | "*" => (),
            "/" | "%" if matches!(rhs, Expr::IntLit(n) if n != 0) => (),
            _ => return None,
        }
        // Overflow belongs to each Int operation, before a parent division.
        crate::core_ir::integer_cast_expr(
            Expr::Binary {
                op: op.into(),
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
            "int-cast-i32",
        )
    }

    fn operand(src: &[u8], stmt: Option<Node<'_>>, node: Node<'_>) -> Option<Expr> {
        match node.kind() {
            "number_literal" => Some(Expr::IntLit(
                int_literal(node_txt(src, node), false)?.into(),
            )),
            "unary_expression" => {
                let arg = node.child_by_field_name("argument")?;
                match node.child_by_field_name("operator")?.kind() {
                    "+" => operand(src, stmt, arg),
                    "-" if arg.kind() == "number_literal" => {
                        Some(Expr::IntLit(int_literal(node_txt(src, arg), true)?.into()))
                    }
                    "-" => operation(Expr::IntLit(0), "-", operand(src, stmt, arg)?),
                    _ => None,
                }
            }
            "identifier" => {
                let name = node_txt(src, node);
                let decl = local_decl(src, stmt?, name)?;
                let var = first_named(decl, "variable_declaration")?;
                let ty = first_named(var, "user_type").map(|ty| node_txt(src, ty));
                // Only fold self-contained initializers. A write in a nested
                // branch or on a later loop iteration invalidates a var proof.
                let init = super::extract::last_named(decl)?;
                let constant = operand(src, None, init);
                match (ty, &constant) {
                    (Some("Byte" | "Short"), _) => {
                        narrow_local(src, decl)?;
                        return constant;
                    }
                    (None, Some(_)) if var.named_child_count() == 1 => (),
                    (Some("Int"), _) => (),
                    _ => return None,
                }
                if let Some(value) = constant
                    && (decl.child(0)?.kind() == "val"
                        || !writes_local(src, decl.parent()?, &|written| written == decl))
                {
                    return Some(value);
                }
                Some(Expr::Ident(name.into()))
            }
            "parenthesized_expression" if node.named_child_count() == 1 => {
                operand(src, stmt, node.named_child(0)?)
            }
            "binary_expression" => operation(
                operand(src, stmt, node.child_by_field_name("left")?)?,
                node.child_by_field_name("operator")?.kind(),
                operand(src, stmt, node.child_by_field_name("right")?)?,
            ),
            _ => None,
        }
    }

    let target = stmt.child_by_field_name("left")?;
    let name = node_txt(src, target);
    if stmt.has_error()
        || target.kind() != "identifier"
        || int_local(src, stmt, name)?.child(0)?.kind() != "var"
    {
        return None;
    }
    let value = operation(
        Expr::Ident(name.into()),
        op.kind().strip_suffix('=')?,
        operand(src, Some(stmt), stmt.child_by_field_name("right")?)?,
    )?;
    Some(Stmt::Assign(name.into(), value))
}

fn int_local<'a>(src: &[u8], stmt: Node<'a>, name: &str) -> Option<Node<'a>> {
    let decl = local_decl(src, stmt, name)?;
    let var = first_named(decl, "variable_declaration")?;
    match first_named(var, "user_type") {
        Some(ty) if node_txt(src, ty) == "Int" => (),
        None if var.named_child_count() == 1 => {
            int_literal(node_txt(src, first_named(decl, "number_literal")?), false)?;
        }
        _ => return None,
    }
    Some(decl)
}

fn local_decl<'a>(src: &[u8], stmt: Node<'a>, name: &str) -> Option<Node<'a>> {
    let mut node = stmt;
    loop {
        let block = node.parent()?;
        if block.kind() == "function_declaration" {
            return None;
        }
        if block.kind() != "block" {
            node = block;
            continue;
        }
        while let Some(prev) = node.prev_named_sibling() {
            node = prev;
            if prev.kind() != "property_declaration" {
                continue;
            }
            let var = first_named(prev, "variable_declaration")?;
            if node_txt(src, first_named(var, "identifier")?) != name {
                continue;
            }
            return Some(prev);
        }
        node = block;
    }
}
