use super::extract::{
    AstShape, ast_defined_body, collect_kinds, first_named, named_descendant, node_txt,
    normalize_entry,
};
use crate::core_ir::{Decl, Expr, Stmt, Typ, Visibility};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

mod types;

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
    if !root.has_error() {
        return scoped_declarations(src, root);
    }
    // kotlin-ng may stop at the first compact class. Each pass must expose
    // a real closing token, never a missing token or text inside a comment.
    let mut fixed = separate_members(src, root)?;
    loop {
        let tree = parse_kotlin(&fixed)?;
        if !tree.root_node().has_error() {
            return scoped_declarations(&fixed, tree.root_node());
        }
        fixed = separate_members(&fixed, tree.root_node())?;
    }
}

fn separate_members(src: &[u8], root: Node<'_>) -> Result<Vec<u8>, String> {
    let mut fixed = Vec::new();
    let mut start = 0;
    for (at, &byte) in src.iter().enumerate() {
        if byte == b'}'
            && at > 0
            && src[at - 1] != b'\n'
            && let Some(token) = root.descendant_for_byte_range(at, at + 1)
            && token.kind() == "}"
            && !token.is_missing()
            && let Some(parent) = token.parent()
            && (parent.kind() == "class_body"
                || (parent.is_error()
                    && parent
                        .children(&mut parent.walk())
                        .any(|n| n.kind() == "class")))
        {
            fixed.extend_from_slice(&src[start..at]);
            fixed.push(b'\n');
            start = at;
        }
    }
    if start == 0 {
        return Err("invalid Kotlin syntax".into());
    }
    fixed.extend_from_slice(&src[start..]);
    Ok(fixed)
}

fn scoped_declarations(src: &[u8], root: Node<'_>) -> Result<Vec<Decl>, String> {
    // Only scoped names need rewriting. Use the checker's exact token offsets,
    // never textual substitution in comments, literals or unrelated scopes.
    let mut prefixes = types::check(src, root)?;
    if prefixes.is_empty() {
        return declarations(src, root);
    }
    prefixes.sort_unstable_by_key(|p| p.at);
    let mut prefix = "__kt_".to_owned();
    while src.windows(prefix.len()).any(|s| s == prefix.as_bytes()) {
        prefix.push('_');
    }
    let mut renamed = Vec::with_capacity(src.len());
    let mut start = 0;
    for types::Prefix {
        at,
        declaration,
        implicit_receiver,
    } in prefixes
    {
        renamed.extend_from_slice(&src[start..at]);
        if implicit_receiver {
            renamed.extend_from_slice(b"this.");
        }
        renamed.extend_from_slice(format!("{prefix}{declaration}_").as_bytes());
        start = at;
    }
    renamed.extend_from_slice(&src[start..]);
    let tree = parse_kotlin(&renamed)?;
    if tree.root_node().has_error() {
        return Err("invalid scoped Kotlin syntax".into());
    }
    declarations(&renamed, tree.root_node())
}

fn parse_kotlin(src: &[u8]) -> Result<tree_sitter::Tree, String> {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_kotlin_ng::LANGUAGE.into())
        .map_err(|e| e.to_string())?;
    parser
        .parse(src, None)
        .ok_or_else(|| "cannot parse Kotlin declarations".into())
}

fn declarations(src: &[u8], root: Node<'_>) -> Result<Vec<Decl>, String> {
    let mut decls = Vec::new();
    let mut constructors = HashMap::new();
    let mut nodes = Vec::new();
    // Scope resolution has already qualified local classes. An unsupported
    // layout only blocks lowering if the file uses that class.
    collect_kinds(root, &["call_expression", "user_type"], &mut nodes);
    let mut dependencies = HashMap::<_, Vec<_>>::new();
    let mut pending = Vec::new();
    for node in nodes.drain(..) {
        let Some(name) = node.named_child(0) else {
            continue;
        };
        let name = node_txt(src, name);
        if let Some(owner) = std::iter::successors(node.parent(), |p| p.parent())
            .find(|p| p.kind() == "class_declaration")
            .and_then(|class| class.child_by_field_name("name"))
        {
            dependencies
                .entry(node_txt(src, owner))
                .or_default()
                .push(name);
        } else {
            pending.push(name);
        }
    }
    let mut referenced = HashSet::new();
    while let Some(name) = pending.pop() {
        if referenced.insert(name)
            && let Some(children) = dependencies.remove(name)
        {
            pending.extend(children);
        }
    }
    collect_kinds(
        root,
        &["class_declaration", "function_declaration"],
        &mut nodes,
    );
    for node in nodes {
        if node.kind() == "function_declaration" {
            if node.parent().is_none_or(|p| p.kind() != "class_body") {
                decls.extend(kotlin_function(src, node));
            }
            continue;
        }
        let Some(class_body) = first_named(node, "class_body") else {
            continue;
        };
        let name = node_txt(
            src,
            node.child_by_field_name("name")
                .ok_or("missing class name")?,
        );
        let layout = || {
            let is_abstract = node
                .children(&mut node.walk())
                .any(|token| token.kind() == "interface")
                || first_named(node, "modifiers")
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
                        let id =
                            first_named(var, "identifier").ok_or("expected Kotlin field name")?;
                        let literal = first_named(member, "number_literal")
                            .ok_or("expected integer initializer")?;
                        if member.child(0).is_none_or(|token| token.kind() != "var")
                            || member.named_child_count() != 2
                            || node_txt(src, id) == "self"
                            || (var.named_child_count() > 1
                                && first_named(var, "user_type").is_none())
                        {
                            return Err(format!("unsupported Kotlin property in {name}"));
                        }
                        let written = first_named(var, "user_type").map(|ty| node_txt(src, ty));
                        let (ty, value) = types::field_literal(node_txt(src, literal), written)?;
                        let id = node_txt(src, id).to_string();
                        fields.push((id.clone(), ty));
                        initializers.push((id, Expr::IntLit(value)));
                    }
                    "function_declaration" => {
                        let method = kotlin_function(src, member).ok_or("invalid Kotlin method")?;
                        // The checker rejected duplicates within this class and
                        // qualified both calls and methods before Core flattens them.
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
            let class = Decl::Class {
                name: name.into(),
                fields,
                methods,
                visibility: Visibility::Pub,
                extends: None,
                implements: vec![],
                type_params: vec![],
            };
            Ok((class, (!is_abstract).then_some(initializers)))
        };
        match layout() {
            Ok((class, constructor)) => {
                decls.push(class);
                constructors.insert(name, constructor);
            }
            Err(error) if referenced.contains(name) => return Err(error),
            Err(_) => {}
        }
    }
    if !constructors.is_empty() {
        let mut error = None;
        crate::core_opt::map_decl_exprs_mut(&mut decls, &mut |expr| {
            if let Expr::Call { callee, args } = expr
                && let Expr::Ident(name) = callee.as_ref()
                && let Some(fields) = constructors.get(name.as_str())
                && args.is_empty()
            {
                let Some(fields) = fields else {
                    error = Some(format!("cannot construct abstract Kotlin class: {name}"));
                    return;
                };
                *expr = Expr::StructInit {
                    name: name.clone(),
                    fields: fields.clone(),
                };
            }
        });
        if let Some(error) = error {
            return Err(error);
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
    // Generic expression unwrapping would retain only the subject of `when`.
    if named_descendant(body, "when_expression").is_some() {
        return vec![super::extract::refused_stmt("Kotlin when expression")];
    }
    if writes_local(src, body, false, &|decl| {
        decl.child(0).is_some_and(|token| token.kind() == "val") && decl.named_child_count() > 1
    }) {
        return vec![super::extract::refused_stmt("Kotlin val reassignment")];
    }
    ast_defined_body(src, body, KOTLIN_AST)
}

// kotlin-ng leaves both branches unnamed and allows an empty then arm.
// The `else` token, not the position of the first block, separates them.
pub(super) fn if_branches(node: Node<'_>) -> (Option<Node<'_>>, Option<Node<'_>>) {
    let condition = node.child_by_field_name("condition");
    let mut then_node = None;
    let mut else_node = None;
    let mut branch = &mut then_node;
    for child in node.children(&mut node.walk()) {
        if child.kind() == "else" {
            branch = &mut else_node;
        } else if child.is_named() && !child.is_extra() && Some(child) != condition {
            *branch = Some(child);
        }
    }
    (then_node, else_node)
}

fn writes_local(
    src: &[u8],
    node: Node<'_>,
    reachable_only: bool,
    matches: &impl Fn(Node<'_>) -> bool,
) -> bool {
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
    // Unreachable writes still violate val immutability, but cannot change a var.
    let dead = if reachable_only
        && node.kind() == "if_expression"
        && let Some(cond) = node.child_by_field_name("condition")
        && node_txt(src, ungroup(cond)) == "false"
    {
        if_branches(node).0
    } else {
        None
    };
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .any(|child| Some(child) != dead && writes_local(src, child, reachable_only, matches))
}

fn ungroup(mut node: Node<'_>) -> Node<'_> {
    while node.kind() == "parenthesized_expression" {
        let Some(inner) = node.named_child(0) else {
            break;
        };
        node = inner;
    }
    node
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

pub(super) fn compound_assignment(src: &[u8], stmt: Node<'_>, op: Node<'_>) -> Option<Stmt> {
    struct Operand {
        value: Expr,
        long: bool,
    }

    fn literal(raw: &str, negative: bool) -> Option<Operand> {
        let n = integer_magnitude(raw.strip_suffix('L').unwrap_or(raw))?;
        let n = if negative { -n } else { n };
        Some(Operand {
            value: Expr::IntLit(n),
            long: raw.ends_with('L') || i32::try_from(n).is_err(),
        })
    }

    fn operation(lhs: Operand, op: &str, rhs: Operand) -> Option<Operand> {
        let long = lhs.long || rhs.long;
        let (lhs, rhs) = (lhs.value, rhs.value);
        // Fold at Kotlin width so a divisor that wraps to zero stays unsafe.
        if let (Expr::IntLit(a), Expr::IntLit(b)) = (&lhs, &rhs) {
            let (a, b) = (*a, *b);
            let value = match op {
                "+" => a.wrapping_add(b),
                "-" => a.wrapping_sub(b),
                "*" => a.wrapping_mul(b),
                "/" if b != 0 => a.wrapping_div(b),
                "%" if b != 0 => a.wrapping_rem(b),
                _ => return None,
            };
            return Some(Operand {
                value: Expr::IntLit(if long { value } else { i64::from(value as i32) }),
                long,
            });
        }
        let value = match (op, &rhs) {
            // Avoid native signed division overflow for Long.MIN_VALUE / -1.
            ("/", Expr::IntLit(-1)) if long => Expr::Binary {
                op: "-".into(),
                lhs: Box::new(Expr::IntLit(0)),
                rhs: Box::new(lhs),
            },
            ("%", Expr::IntLit(-1)) if long => Expr::IntLit(0),
            ("/" | "%", Expr::IntLit(0)) => return None,
            ("/" | "%", Expr::IntLit(_)) | ("+" | "-" | "*", _) => Expr::Binary {
                op: op.into(),
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
            _ => return None,
        };
        // Overflow belongs to each Int operation, before a parent division.
        let value = if long {
            value
        } else {
            crate::core_ir::integer_cast_expr(value, "int-cast-i32")?
        };
        Some(Operand { value, long })
    }

    fn operand(src: &[u8], stmt: Option<Node<'_>>, node: Node<'_>) -> Option<Operand> {
        match node.kind() {
            "number_literal" => literal(node_txt(src, node), false),
            "unary_expression" => {
                let arg = node.child_by_field_name("argument")?;
                match node.child_by_field_name("operator")?.kind() {
                    "+" => operand(src, stmt, arg),
                    "-" if arg.kind() == "number_literal" => literal(node_txt(src, arg), true),
                    "-" => operation(literal("0", false)?, "-", operand(src, stmt, arg)?),
                    _ => None,
                }
            }
            "identifier" => {
                let name = node_txt(src, node);
                let stmt = stmt?;
                let decl = local_decl(src, stmt, name)?;
                let var = first_named(decl, "variable_declaration")?;
                let ty = first_named(var, "user_type").map(|ty| node_txt(src, ty));
                // Only fold self-contained initializers. A write in a nested
                // branch or on a later loop iteration invalidates a var proof.
                let init = super::extract::last_named(decl)?;
                let constant = operand(src, None, init);
                let long = match (ty, &constant) {
                    (None, Some(n)) if var.named_child_count() == 1 => n.long,
                    (Some("Byte" | "Short" | "Int"), _) => false,
                    (Some("Long"), _) => true,
                    _ => return None,
                };
                let known = if decl.child(0)?.kind() == "val"
                    || !writes_local(src, decl.parent()?, true, &|written| written == decl)
                {
                    constant
                } else if stmt.parent() == decl.parent() {
                    // Only a direct assignment in this block dominates the use.
                    // Stop at the first possible write, including branches and loops.
                    std::iter::successors(stmt.prev_named_sibling(), |n| n.prev_named_sibling())
                        .take_while(|n| *n != decl)
                        .find(|n| writes_local(src, *n, true, &|written| written == decl))
                        .filter(|n| {
                            n.kind() == "assignment"
                                && n.child_by_field_name("operator")
                                    .is_some_and(|op| op.kind() == "=")
                                && n.child_by_field_name("left")
                                    .is_some_and(|id| node_txt(src, id) == name)
                        })
                        .and_then(|n| operand(src, None, n.child_by_field_name("right")?))
                } else {
                    None
                };
                Some(Operand {
                    value: known.map_or_else(|| Expr::Ident(name.into()), |n| n.value),
                    long,
                })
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
    let decl = local_decl(src, stmt, name)?;
    if stmt.has_error() || target.kind() != "identifier" || decl.child(0)?.kind() != "var" {
        return None;
    }
    let var = first_named(decl, "variable_declaration")?;
    let op = op.kind().strip_suffix('=')?;
    let rhs = operand(src, Some(stmt), stmt.child_by_field_name("right")?)?;
    let long = match first_named(var, "user_type").map(|ty| node_txt(src, ty)) {
        Some("Long") => true,
        Some("Int") => false,
        None if var.named_child_count() == 1 => {
            operand(src, None, super::extract::last_named(decl)?)?.long
        }
        _ => return None,
    };
    if rhs.long && !long {
        return None;
    }
    let lhs = Operand {
        value: Expr::Ident(name.into()),
        long,
    };
    Some(Stmt::Assign(name.into(), operation(lhs, op, rhs)?.value))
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
