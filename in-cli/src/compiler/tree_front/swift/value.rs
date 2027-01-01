//! Straight-line Swift value functions. Resolve labels and receivers before
//! Core IR, where calls are positional and instance methods are free functions.
use super::{SWIFT_AST, first_named, node_txt, norm_swift_type, swift_params};
use crate::core_ir::{Decl, Expr, Stmt, Typ};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

fn children(n: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    (0..n.named_child_count())
        .filter_map(move |i| n.named_child(i as u32))
        .filter(|c| !c.is_extra())
}

fn field<'a>(src: &'a [u8], n: Node<'a>, key: &str) -> Option<&'a str> {
    Some(node_txt(src, n.child_by_field_name(key)?))
}

fn export(src: &[u8], n: Node<'_>) -> Result<Option<String>, String> {
    let mut symbol = None;
    for attr in first_named(n, "modifiers")
        .into_iter()
        .flat_map(children)
        .filter(|c| c.kind() == "attribute")
    {
        if first_named(attr, "user_type").map(|t| node_txt(src, t)) != Some("_cdecl") {
            continue;
        }
        let Some(name) = first_named(attr, "line_string_literal")
            .map(|s| node_txt(src, s))
            .and_then(|s| s.strip_prefix('"')?.strip_suffix('"'))
        else {
            return Err("expected literal @_cdecl name".into());
        };
        if symbol.is_some()
            || name.is_empty()
            || !name
                .bytes()
                .enumerate()
                .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))
        {
            return Err("invalid or repeated @_cdecl name".into());
        }
        symbol = Some(name.to_owned());
    }
    Ok(symbol)
}

struct Function<'a> {
    node: Node<'a>,
    owner: Option<&'a str>,
    mutating: bool,
    symbol: String,
    labels: Vec<&'a str>,
}

#[derive(Default)]
struct Module<'a> {
    fields: HashMap<&'a str, Vec<&'a str>>,
    mutable_fields: HashSet<(&'a str, &'a str)>,
    functions: HashMap<(Option<&'a str>, &'a str), Function<'a>>,
}

pub(super) fn extract(src: &[u8], root: Node<'_>) -> Result<Option<Vec<Decl>>, String> {
    let mut module = Module::default();
    let mut functions = vec![];
    let mut decls = vec![];
    let mut active = false;
    let mut unsupported_member = None;
    for n in children(root) {
        if n.kind() == "function_declaration" {
            let alias = export(src, n)?;
            active |= alias.is_some();
            // Ordinary integer functions with initialized locals need the same
            // ordered bindings and argument-label checks as exported functions.
            // Leave mutable updates to the existing update lowering.
            if first_named(n, "user_type")
                .is_some_and(|t| matches!(node_txt(src, t), "Int" | "Int64"))
                && let Some(block) = n
                    .child_by_field_name("body")
                    .and_then(|b| first_named(b, "statements"))
                && first_named(block, "property_declaration").is_some()
                && first_named(block, "assignment").is_none()
            {
                active = true;
            }
            functions.push((None, n, alias));
        } else if field(src, n, "declaration_kind") == Some("struct") {
            let Some(name) = field(src, n, "name") else {
                continue;
            };
            let mut fields = vec![];
            for member in n.child_by_field_name("body").into_iter().flat_map(children) {
                match member.kind() {
                    "function_declaration" => {
                        active = true;
                        functions.push((Some(name), member, None));
                    }
                    "property_declaration"
                        if children(member).all(|c| {
                            matches!(
                                c.kind(),
                                "modifiers"
                                    | "value_binding_pattern"
                                    | "pattern"
                                    | "type_annotation"
                            )
                        }) && children(member).filter(|c| c.kind() == "pattern").count()
                            == 1 =>
                    {
                        if let (Some(key), Some("Int" | "Int64")) = (
                            field(src, member, "name"),
                            first_named(member, "type_annotation")
                                .and_then(|t| field(src, t, "name")),
                        ) {
                            fields.push(key);
                            if first_named(member, "value_binding_pattern")
                                .is_some_and(|binding| node_txt(src, binding) == "var")
                            {
                                module.mutable_fields.insert((name, key));
                            }
                        } else {
                            unsupported_member = Some(name);
                        }
                    }
                    _ => unsupported_member = Some(name),
                }
            }
            decls.push(Decl::Struct {
                name: name.into(),
                fields: fields.iter().map(|k| (k.to_string(), Typ::Int)).collect(),
                type_params: vec![],
            });
            if module.fields.insert(name, fields).is_some() {
                unsupported_member = Some(name);
            }
        }
    }
    if !active {
        return Ok(None);
    }
    if let Some(name) = unsupported_member {
        return Err(format!(
            "unsupported Swift struct {name}: expected stored Int or Int64 fields and instance methods"
        ));
    }
    if root.has_error() {
        return Err("invalid Swift value declaration".into());
    }
    let mut symbols = HashSet::new();
    let mut order = vec![];
    for (owner, node, alias) in functions {
        let name = field(src, node, "name").ok_or("missing Swift function name")?;
        // The generic front erases narrow integers. Never claim that ABI for a C entry.
        let word = |n| {
            first_named(n, "user_type").is_some_and(|t| matches!(node_txt(src, t), "Int" | "Int64"))
        };
        if alias.is_some()
            && (!word(node)
                || children(node)
                    .filter(|c| c.kind() == "parameter")
                    .any(|p| !word(p) || first_named(p, "parameter_modifiers").is_some()))
        {
            return Err(format!(
                "Swift @_cdecl {name} requires Int or Int64 parameters and result"
            ));
        }
        let symbol = alias.unwrap_or_else(|| match owner {
            Some(ty) => format!("{ty}__{name}"),
            None => name.to_string(),
        });
        let labels = children(node)
            .filter(|c| c.kind() == "parameter")
            .map(|p| {
                field(src, p, "external_name")
                    .or_else(|| field(src, p, "name"))
                    .unwrap_or("_")
            })
            .collect();
        let key = (owner, name);
        if !symbols.insert(symbol.clone()) || module.functions.contains_key(&key) {
            return Err(format!(
                "duplicate Swift symbol or unsupported overload: {name}"
            ));
        }
        module.functions.insert(
            key,
            Function {
                node,
                owner,
                mutating: first_named(node, "modifiers")
                    .and_then(|m| first_named(m, "mutation_modifier"))
                    .is_some_and(|m| node_txt(src, m) == "mutating"),
                symbol,
                labels,
            },
        );
        order.push(key);
    }
    for key in order {
        let f = &module.functions[&key];
        decls.push(
            module
                .lower(src, f)
                .ok_or_else(|| format!("unsupported Swift value function: {}", f.symbol))?,
        );
    }
    Ok(Some(decls))
}

impl Module<'_> {
    fn lower(&self, src: &[u8], f: &Function<'_>) -> Option<Decl> {
        let mut params = swift_params(src, f.node);
        if params.len() != f.labels.len() {
            return None;
        }
        if let Some(owner) = f.owner {
            params.insert(0, ("self".into(), Typ::Named(owner.into())));
        }
        let ret = first_named(f.node, "user_type")
            .map(|t| norm_swift_type(node_txt(src, t)))
            .unwrap_or(Typ::Void);
        let mut locals: HashMap<_, _> = params
            .iter()
            .map(|(name, ty)| (name.clone(), (ty.clone(), name == "self" && f.mutating)))
            .collect();
        let mut body = vec![];
        let block = first_named(f.node.child_by_field_name("body")?, "statements")?;
        for stmt in children(block) {
            let expr = |node| self.expr(src, node, &locals);
            body.push(match stmt.kind() {
                "assignment" if f.mutating => {
                    let target = stmt.child_by_field_name("target")?.named_child(0)?;
                    let Expr::Field { base, name } = expr(target)? else {
                        return None;
                    };
                    if !matches!(base.as_ref(), Expr::Ident(id) if id == "self")
                        || !self.mutable_fields.contains(&(f.owner?, name.as_str()))
                    {
                        return None;
                    }
                    let rhs = expr(stmt.child_by_field_name("result")?)?;
                    let value = match field(src, stmt, "operator")? {
                        "=" => rhs,
                        op @ ("+=" | "-=" | "*=") => Expr::Binary {
                            op: op[..1].into(),
                            lhs: Box::new(Expr::Field {
                                base: base.clone(),
                                name: name.clone(),
                            }),
                            rhs: Box::new(rhs),
                        },
                        _ => return None,
                    };
                    Stmt::FieldAssign {
                        base: *base,
                        name,
                        value,
                    }
                }
                "property_declaration" => {
                    let pattern = stmt.child_by_field_name("name")?;
                    let name = field(src, pattern, "bound_identifier")?;
                    let annotation = first_named(stmt, "type_annotation");
                    if children(stmt).count() != 3 + usize::from(annotation.is_some())
                        || node_txt(src, pattern) != name
                        || locals.contains_key(name)
                    {
                        return None;
                    }
                    let value = expr(stmt.child_by_field_name("value")?)?;
                    let ty = match &value {
                        Expr::StructInit { name, .. } => Typ::Named(name.clone()),
                        Expr::Ident(id) => locals.get(id)?.0.clone(),
                        _ => Typ::Int,
                    };
                    if let Some(annotation) = annotation {
                        match (&ty, field(src, annotation, "name")?) {
                            (Typ::Int, "Int" | "Int64") => {}
                            (Typ::Named(expected), actual) if expected == actual => {}
                            _ => return None,
                        }
                    }
                    let mutable =
                        node_txt(src, first_named(stmt, "value_binding_pattern")?) == "var";
                    locals.insert(name.into(), (ty.clone(), mutable));
                    Stmt::Let(name.into(), Some(ty), value)
                }
                "control_transfer_statement" if node_txt(src, stmt).starts_with("return") => {
                    Stmt::Return(Some(expr(stmt.child_by_field_name("result")?)?))
                }
                _ if children(block).count() == 1 && ret != Typ::Void => {
                    Stmt::Return(Some(expr(stmt)?))
                }
                "call_expression" => Stmt::Expr(expr(stmt)?),
                _ => return None,
            });
        }
        Some(Decl::Function {
            name: f.symbol.clone(),
            params,
            ret,
            body,
            type_params: vec![],
        })
    }

    fn expr(&self, src: &[u8], n: Node<'_>, locals: &HashMap<String, (Typ, bool)>) -> Option<Expr> {
        let lower = |node| self.expr(src, node, locals);
        let owner = |id: &str| match locals.get(id) {
            Some((Typ::Named(ty), _)) => Some(ty.as_str()),
            _ => None,
        };
        let member = |base: &str, name: &str| {
            self.fields
                .get(owner(base)?)?
                .contains(&name)
                .then(|| Expr::Field {
                    base: Box::new(Expr::Ident(base.into())),
                    name: name.into(),
                })
        };
        let text = node_txt(src, n);
        match n.kind() {
            "simple_identifier" | "self_expression" if locals.contains_key(text) => {
                Some(Expr::Ident(text.into()))
            }
            "simple_identifier" => member("self", text),
            "navigation_expression" => member(
                field(src, n, "target")?,
                field(src, n.child_by_field_name("suffix")?, "suffix")?,
            ),
            "integer_literal" => super::super::extract::ast_expr(src, n, SWIFT_AST),
            "tuple_expression" if children(n).count() == 1 => lower(n.named_child(0)?),
            "additive_expression" | "multiplicative_expression" => {
                let lhs = n.child_by_field_name("lhs")?;
                let rhs = n.child_by_field_name("rhs")?;
                let op = std::str::from_utf8(&src[lhs.end_byte()..rhs.start_byte()])
                    .ok()?
                    .trim();
                Some(Expr::Binary {
                    op: op.into(),
                    lhs: Box::new(lower(lhs)?),
                    rhs: Box::new(lower(rhs)?),
                })
            }
            "call_expression" => {
                let callee = n.named_child(0)?;
                let mut labels = vec![];
                let mut args = vec![];
                let suffix = first_named(n, "call_suffix")?;
                if children(suffix).count() != 1 {
                    return None;
                }
                for arg in children(first_named(suffix, "value_arguments")?) {
                    labels.push(field(src, arg, "name").unwrap_or("_"));
                    args.push(lower(arg.child_by_field_name("value")?)?);
                }
                let (receiver, name) = match callee.kind() {
                    "navigation_expression" => (
                        Some(field(src, callee, "target")?),
                        field(src, callee.child_by_field_name("suffix")?, "suffix")?,
                    ),
                    "simple_identifier" => {
                        let name = node_txt(src, callee);
                        if let Some(fields) = self.fields.get(name) {
                            if *fields != labels {
                                return None;
                            }
                            return Some(Expr::StructInit {
                                name: name.into(),
                                fields: labels.into_iter().map(String::from).zip(args).collect(),
                            });
                        }
                        (
                            owner("self")
                                .filter(|ty| self.functions.contains_key(&(Some(*ty), name)))
                                .map(|_| "self"),
                            name,
                        )
                    }
                    _ => return None,
                };
                let ty = if let Some(id) = receiver {
                    args.insert(0, Expr::Ident(id.into()));
                    Some(owner(id)?)
                } else {
                    None
                };
                let f = self.functions.get(&(ty, name))?;
                if f.labels != labels || (f.mutating && !locals.get(receiver?)?.1) {
                    return None;
                }
                Some(Expr::Call {
                    callee: Box::new(Expr::Ident(f.symbol.clone())),
                    args,
                })
            }
            _ => None,
        }
    }
}
