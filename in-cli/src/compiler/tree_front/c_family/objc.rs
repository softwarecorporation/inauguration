//! Closed-world class sends only. No object identity, runtime lookup or inheritance.
use super::{c_body, c_destination_typ, c_expr, extract_c, first_named, node_txt};
use crate::core_ir::{Decl, Expr, Stmt, Typ};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

pub(in crate::compiler::tree_front) fn extract_objc(
    src: &[u8],
    root: Node<'_>,
    cpp: bool,
) -> Result<Vec<Decl>, String> {
    if root.has_error() {
        return Err("invalid or unsupported Objective-C family syntax".into());
    }
    let mut methods = HashSet::new();
    let mut classes = HashSet::new();
    let mut signatures = HashMap::new();
    let mut decls = Vec::new();
    let mut cursor = root.walk();
    for class in root.named_children(&mut cursor) {
        match class.kind() {
            "function_definition" | "declaration" | "comment" => continue,
            "linkage_specification"
                if cpp
                    && class
                        .child_by_field_name("body")
                        .is_some_and(|n| n.kind() == "function_definition")
                    && class
                        .child_by_field_name("value")
                        .is_some_and(|v| node_txt(src, v) == "\"C\"") =>
            {
                continue;
            }
            "class_interface" | "class_implementation" => (),
            kind => return Err(format!("unsupported Objective-C top-level {kind}")),
        }
        let class_name =
            first_named(class, "identifier").ok_or("missing Objective-C class name")?;
        let owner = node_txt(src, class_name);
        classes.insert(owner);
        let mut children = class.walk();
        for item in class.named_children(&mut children) {
            if item == class_name || item.kind() == "comment" {
                continue;
            }
            let method = match item.kind() {
                "implementation_definition" => first_named(item, "method_definition")
                    .ok_or("unsupported Objective-C implementation member")?,
                "method_declaration" => item,
                kind => {
                    return Err(format!(
                        "unsupported Objective-C class member or inheritance: {kind}"
                    ));
                }
            };
            let (name, params, ret, block) = method_signature(src, owner, method)?;
            let signature = (
                ret.clone(),
                params.iter().map(|(_, t)| t.clone()).collect::<Vec<_>>(),
            );
            if signatures
                .insert(name.clone(), signature.clone())
                .is_some_and(|prev| prev != signature)
            {
                return Err(format!("conflicting Objective-C signature: {name}"));
            }
            let Some(block) = block else {
                continue;
            };
            if !methods.insert(name.clone()) {
                return Err(format!("duplicate Objective-C method: {name}"));
            }
            let mut body = c_body(src, block);
            if body.is_empty() {
                body.push(Stmt::Return(None));
            }
            decls.push(Decl::Function {
                name,
                params,
                ret,
                body,
                type_params: vec![],
            });
        }
    }
    validate_dispatch(src, root, &classes, &methods)?;
    decls.extend(extract_c(src, root)?);
    Ok(decls)
}

// Reject ambiguous bindings rather than treating a local object as its namesake class.
fn validate_dispatch(
    src: &[u8],
    node: Node<'_>,
    classes: &HashSet<&str>,
    methods: &HashSet<String>,
) -> Result<(), String> {
    match node.kind() {
        "message_expression" => {
            let (name, _) = selector(src, node)?;
            if !methods.contains(&name) {
                return Err(format!(
                    "unresolved Objective-C class message {name}; dynamic dispatch is unsupported"
                ));
            }
        }
        "declaration"
        | "init_declarator"
        | "method_parameter"
        | "parameter_declaration"
        | "pointer_declarator" => {
            if let Some(id) = first_named(node, "identifier") {
                let name = node_txt(src, id);
                if name == "self" || classes.contains(name) {
                    return Err(format!("unsupported shadowed Objective-C receiver {name}"));
                }
            }
        }
        "@interface" | "@implementation" | "@end" => (),
        kind if kind.starts_with('@') => {
            return Err(format!("unsupported Objective-C runtime construct {kind}"));
        }
        _ => (),
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        validate_dispatch(src, child, classes, methods)?;
    }
    Ok(())
}

fn method_signature<'a>(
    src: &[u8],
    owner: &str,
    method: Node<'a>,
) -> Result<(String, Vec<(String, Typ)>, Typ, Option<Node<'a>>), String> {
    if method.child(0).is_none_or(|n| n.kind() != "+") {
        return Err(
            "unsupported Objective-C instance method; only class methods (+) are executable".into(),
        );
    }
    let mut parts = method.walk();
    let mut parts = method
        .children(&mut parts)
        .filter(|n| !matches!(n.kind(), "+" | ";" | "comment"))
        .peekable();
    let ret = method_type(src, parts.next())?;
    let mut name = format!("objc.{owner}.");
    let mut params = Vec::new();
    while let Some(label) = parts.next_if(|n| n.kind() == "identifier") {
        name.push_str(node_txt(src, label));
        let Some(param) = parts.next_if(|n| n.kind() == "method_parameter") else {
            if !params.is_empty() {
                return Err(format!("missing parameter for {name}"));
            }
            break;
        };
        name.push(':');
        let typ = method_type(src, first_named(param, "method_type"))?;
        if typ == Typ::Void {
            return Err("unsupported Objective-C void parameter".into());
        }
        let id = first_named(param, "identifier").ok_or("missing Objective-C parameter name")?;
        params.push((node_txt(src, id).to_owned(), typ));
    }
    let block = parts.next_if(|n| n.kind() == "compound_statement");
    if parts.next().is_some() || name.ends_with('.') {
        return Err(format!("unsupported Objective-C method signature: {name}"));
    }
    Ok((name, params, ret, block))
}

fn method_type(src: &[u8], node: Option<Node<'_>>) -> Result<Typ, String> {
    let ty = node
        .filter(|n| n.kind() == "method_type")
        .ok_or("expected explicit Objective-C method type")?;
    let text = node_txt(src, ty);
    if !matches!(
        text[1..text.len() - 1].trim(),
        "int" | "bool" | "_Bool" | "float" | "double" | "void"
    ) {
        return Err(format!("unsupported Objective-C method type {text}"));
    }
    Ok(c_destination_typ(
        src,
        first_named(ty, "type_name").ok_or("missing Objective-C type")?,
    ))
}

// Keep the full selector, including colons, distinct from every legal C identifier.
fn selector<'a>(src: &[u8], send: Node<'a>) -> Result<(String, Vec<Node<'a>>), String> {
    let receiver = send
        .child_by_field_name("receiver")
        .filter(|n| n.kind() == "identifier")
        .ok_or("unsupported dynamic Objective-C receiver")?;
    let mut owner = node_txt(src, receiver);
    if owner == "self" {
        let class = std::iter::successors(send.parent(), |n| n.parent())
            .find(|n| n.kind() == "class_implementation")
            .ok_or("Objective-C self outside a class method")?;
        owner = node_txt(
            src,
            first_named(class, "identifier").ok_or("missing Objective-C class")?,
        );
    }
    let mut name = format!("objc.{owner}.");
    let mut args = Vec::new();
    let mut walk = send.walk();
    let mut children = send
        .children(&mut walk)
        .filter(|n| !matches!(n.kind(), "[" | "]" | "comment") && *n != receiver)
        .peekable();
    while let Some(label) = children.next() {
        if label.kind() != "identifier" {
            return Err("unsupported Objective-C message arguments".into());
        }
        name.push_str(node_txt(src, label));
        if children.next_if(|n| n.kind() == ":").is_some() {
            name.push(':');
            args.push(
                children
                    .next()
                    .ok_or("missing Objective-C message argument")?,
            );
        } else if !args.is_empty() || children.peek().is_some() {
            return Err("unsupported Objective-C selector".into());
        }
    }
    Ok((name, args))
}

pub(super) fn message(src: &[u8], send: Node<'_>) -> Result<Expr, String> {
    let (name, args) = selector(src, send)?;
    let args = args
        .into_iter()
        .map(|arg| c_expr(src, arg).ok_or("unsupported Objective-C argument"))
        .collect::<Result<_, _>>()?;
    Ok(Expr::Call {
        callee: Box::new(Expr::Ident(name)),
        args,
    })
}
