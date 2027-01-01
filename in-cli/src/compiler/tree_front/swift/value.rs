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

pub(super) fn identifier(text: &str) -> &str {
    text.trim_matches('`')
}

// Swift lookup ignores backticks. Keep them in Core IR only when the bare
// name would be normalized to a primitive, including aliases such as Number.
fn nominal_name(name: &str) -> String {
    match crate::typecheck::normalize_type(&Typ::Named(name.into())) {
        Typ::Named(name) => name,
        _ => format!("`{name}`"),
    }
}

fn parameters(n: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    children(n).filter(|c| c.kind() == "parameter")
}

fn parameter_label<'a>(src: &'a [u8], p: Node<'a>) -> &'a str {
    identifier(
        field(src, p, "external_name")
            .or_else(|| field(src, p, "name"))
            .unwrap_or("_"),
    )
}

fn overlaps_call(src: &[u8], decl: Node<'_>, labels: &[&str]) -> bool {
    if !matches!(decl.kind(), "function_declaration" | "init_declaration") {
        return true;
    }
    if decl.child_by_field_name("default_value").is_none()
        && !parameters(decl).any(|p| node_txt(src, p).ends_with("..."))
    {
        return parameters(decl)
            .map(|p| parameter_label(src, p))
            .eq(labels.iter().copied());
    }

    // A default or a variadic may consume no arguments. Keep every possible
    // prefix so skipping one cannot hide an overload with the same next label.
    let mut matched = vec![false; labels.len() + 1];
    matched[0] = true;
    for p in parameters(decl) {
        let label = parameter_label(src, p);
        let variadic = node_txt(src, p).ends_with("...");
        let mut next = vec![false; matched.len()];
        for (i, &arg) in labels.iter().enumerate() {
            next[i + 1] = (matched[i] && arg == label) || (variadic && next[i] && arg == "_");
        }
        // The Swift grammar puts `= expr` beside the parameter, not inside it.
        let following =
            std::iter::successors(p.next_sibling(), |n| n.next_sibling()).find(|n| !n.is_extra());
        if variadic || following.is_some_and(|n| n.kind() == "=") {
            for (slot, prior) in next.iter_mut().zip(&matched) {
                *slot |= prior;
            }
        }
        matched = next;
    }
    matched[labels.len()]
}

// Int and Int64 both become Typ::Int. Keep the Swift distinction until dispatch is settled.
fn word_signature<'a>(src: &'a [u8], n: Node<'a>) -> Option<Vec<&'a str>> {
    parameters(n)
        .chain([n])
        .map(|item| {
            let ty = node_txt(src, first_named(item, "user_type")?);
            let modified = item
                .children(&mut item.walk())
                .any(|c| matches!(c.kind(), "parameter_modifiers" | "!" | "..."));
            (matches!(ty, "Int" | "Int64") && !modified).then_some(ty)
        })
        .collect()
}

// A method beats a callable field only in a true tie. Modifiers, effects and
// generic constraints can change which candidate Swift selects.
fn plain_method_signature<'a>(src: &'a [u8], n: Node<'a>) -> Option<Vec<&'a str>> {
    let plain = n.children(&mut n.walk()).all(|c| {
        c.is_extra()
            || matches!(
                c.kind(),
                "func"
                    | "simple_identifier"
                    | "("
                    | "parameter"
                    | ","
                    | ")"
                    | "->"
                    | "user_type"
                    | "function_body"
            )
    });
    if !plain {
        return None;
    }
    word_signature(src, n)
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
    symbol: String,
    labels: Vec<&'a str>,
}

impl Function<'_> {
    fn binding<'a>(&self, text: &'a str) -> Option<&'a str> {
        let name = identifier(text);
        // An escaped underscore names a value, unlike the discard pattern.
        if name == "_" && text != "_" {
            return None;
        }
        // Only methods reserve `self` for the implicit receiver.
        (self.owner.is_none() || name != "self").then_some(name)
    }

    fn call(&self, labels: &[&str], args: Vec<Expr>) -> Option<Expr> {
        (self.labels == labels).then(|| Expr::Call {
            callee: Box::new(Expr::Ident(self.symbol.clone())),
            args,
        })
    }
}

#[derive(Default)]
struct Module<'a> {
    fields: HashMap<&'a str, Vec<(&'a str, &'a str)>>,
    functions: HashMap<(Option<&'a str>, &'a str), Function<'a>>,
    extensions: HashMap<&'a str, Vec<(&'a str, Node<'a>)>>,
    file_bindings: HashSet<&'a str>,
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
            functions.push((None, n, alias));
        } else if n.kind() == "property_declaration" {
            // Only leaf patterns bind names. Tuple labels and initializers do not.
            let mut patterns = vec![];
            for name in n.children_by_field_name("name", &mut n.walk()) {
                super::super::extract::collect_kinds(name, &["pattern"], &mut patterns);
            }
            module.file_bindings.extend(
                patterns
                    .into_iter()
                    .filter(|p| first_named(*p, "pattern").is_none())
                    .filter_map(|p| first_named(p, "simple_identifier"))
                    .map(|id| identifier(node_txt(src, id))),
            );
        } else if field(src, n, "declaration_kind") == Some("extension") {
            // Even an extension we cannot lower participates in Swift name lookup.
            let Some(owner) = field(src, n, "name").map(identifier) else {
                continue;
            };
            for member in n.child_by_field_name("body").into_iter().flat_map(children) {
                if let Some(name) = field(src, member, "name") {
                    module
                        .extensions
                        .entry(identifier(name))
                        .or_default()
                        .push((owner, member));
                }
            }
        } else if field(src, n, "declaration_kind") == Some("struct") {
            let Some(name) = field(src, n, "name").map(identifier) else {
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
                        if let (Some(key), Some(ty @ ("Int" | "Int64"))) = (
                            field(src, member, "name"),
                            first_named(member, "type_annotation")
                                .and_then(|t| field(src, t, "name")),
                        ) {
                            fields.push((identifier(key), ty));
                        } else {
                            unsupported_member = Some(name);
                        }
                    }
                    _ => unsupported_member = Some(name),
                }
            }
            decls.push(Decl::Struct {
                name: nominal_name(name),
                fields: fields
                    .iter()
                    .map(|(k, _)| (k.to_string(), Typ::Int))
                    .collect(),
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
    if module
        .fields
        .values()
        .flatten()
        .any(|(_, ty)| module.fields.contains_key(ty))
    {
        return Err("a Swift value field must use the built-in Int or Int64".into());
    }
    if root.has_error() {
        return Err("invalid Swift value declaration".into());
    }
    let mut symbols = HashSet::new();
    let mut order = vec![];
    for (owner, node, alias) in functions {
        let name = field(src, node, "name").ok_or("missing Swift function name")?;
        // The generic front erases narrow integers. Never claim that ABI for a C entry.
        if alias.is_some()
            && word_signature(src, node)
                .is_none_or(|types| types.iter().any(|ty| module.fields.contains_key(ty)))
        {
            return Err(format!(
                "Swift @_cdecl {name} requires Int or Int64 parameters and result"
            ));
        }
        let symbol = alias.unwrap_or_else(|| match owner {
            Some(ty) => format!("{ty}__{name}"),
            None => name.to_string(),
        });
        let labels = parameters(node).map(|p| parameter_label(src, p)).collect();
        let key = (owner, identifier(name));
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
    fn field_type(&self, owner: &str, name: &str) -> Option<&str> {
        self.fields
            .get(owner)?
            .iter()
            .find_map(|&(key, ty)| (key == name).then_some(ty))
    }

    fn extension_members(&self, owner: &str, name: &str) -> impl Iterator<Item = Node<'_>> {
        self.extensions
            .get(name)
            .into_iter()
            .flatten()
            .filter_map(move |&(ty, member)| {
                // Unknown extension targets may be aliases or protocols of this receiver.
                let distinct = self.fields.contains_key(ty) || matches!(ty, "Int" | "Int64");
                (ty == owner || !distinct).then_some(member)
            })
    }

    fn lower(&self, src: &[u8], f: &Function<'_>) -> Option<Decl> {
        let resolve = |raw: &str| {
            let name = identifier(raw);
            if self.fields.contains_key(name) {
                Typ::Named(nominal_name(name))
            } else {
                norm_swift_type(raw)
            }
        };
        let mut params = swift_params(src, f.node, resolve);
        if params.len() != f.labels.len() {
            return None;
        }
        for (name, _) in &mut params {
            let id = f.binding(name)?;
            if id != name.as_str() {
                *name = id.into();
            }
        }
        if let Some(owner) = f.owner {
            params.insert(0, ("self".into(), resolve(owner)));
        }
        let ret = first_named(f.node, "user_type")
            .map(|t| resolve(node_txt(src, t)))
            .unwrap_or(Typ::Void);
        let mut locals: HashMap<_, _> = params.iter().cloned().collect();
        let mut body = vec![];
        let block = first_named(f.node.child_by_field_name("body")?, "statements")?;
        for stmt in children(block) {
            let expr = |node| self.expr(src, node, &locals, f.owner);
            body.push(match stmt.kind() {
                "property_declaration"
                    if children(stmt).filter(|c| c.kind() == "pattern").count() == 1 =>
                {
                    let pattern = stmt.child_by_field_name("name")?;
                    if first_named(pattern, "pattern").is_some() {
                        return None;
                    }
                    let name = f.binding(node_txt(src, pattern))?;
                    let value = expr(stmt.child_by_field_name("value")?)?;
                    let ty = match &value {
                        Expr::StructInit { name, .. } => Typ::Named(name.clone()),
                        Expr::Ident(id) => locals.get(id)?.clone(),
                        _ => Typ::Int,
                    };
                    if name != "_" {
                        locals.insert(name.into(), ty.clone());
                    }
                    Stmt::Let(name.into(), Some(ty), value)
                }
                "control_transfer_statement" if node_txt(src, stmt).starts_with("return") => {
                    Stmt::Return(Some(expr(stmt.child_by_field_name("result")?)?))
                }
                _ if children(block).count() == 1 && ret != Typ::Void => {
                    Stmt::Return(Some(expr(stmt)?))
                }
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

    fn expr(
        &self,
        src: &[u8],
        n: Node<'_>,
        locals: &HashMap<String, Typ>,
        method_owner: Option<&str>,
    ) -> Option<Expr> {
        // tree-sitter-swift can parse `a + b.x` as `(a + b).x`. Rebuild the
        // ungrouped chain only. Argument lists and parentheses stay opaque.
        fn collect<'a>(node: Node<'a>, parts: &mut Vec<Node<'a>>) {
            match node.kind() {
                "additive_expression"
                | "multiplicative_expression"
                | "navigation_expression"
                | "call_expression" => {
                    let mut cursor = node.walk();
                    for child in node.children(&mut cursor).filter(|c| !c.is_extra()) {
                        collect(child, parts);
                    }
                }
                _ => parts.push(node),
            }
        }
        fn binary<'a>(
            parts: &[Node<'a>],
            operators: &[&str],
            lower: impl Fn(&[Node<'a>]) -> Option<Expr>,
        ) -> Option<Expr> {
            let is_op = |n: &Node<'_>| operators.contains(&n.kind());
            let mut terms = parts.split(is_op);
            let mut term = terms.next()?;
            let mut lhs = lower(term)?;
            for op in parts.iter().copied().filter(is_op) {
                // Swift infix operators have whitespace (including comments) on both sides or neither.
                let gap_before = term.last()?.end_byte() < op.start_byte();
                term = terms.next()?;
                let gap_after = op.end_byte() < term.first()?.start_byte();
                if gap_before != gap_after {
                    return None;
                }
                lhs = Expr::Binary {
                    op: op.kind().into(),
                    lhs: Box::new(lhs),
                    rhs: Box::new(lower(term)?),
                };
            }
            Some(lhs)
        }
        let mut parts = Vec::new();
        collect(n, &mut parts);
        binary(&parts, &["+", "-"], |term| {
            binary(term, &["*", "/", "%"], |operand| {
                self.operand(src, operand, locals, method_owner)
            })
        })
    }

    fn operand(
        &self,
        src: &[u8],
        parts: &[Node<'_>],
        locals: &HashMap<String, Typ>,
        method_owner: Option<&str>,
    ) -> Option<Expr> {
        let (&n, suffixes) = parts.split_first()?;
        let lower = |node| self.expr(src, node, locals, method_owner);
        let owner = |id: &str| match locals.get(id) {
            Some(Typ::Named(ty)) => Some(identifier(ty)),
            _ => None,
        };
        let member = |base: &str, name: &str| {
            self.field_type(owner(base)?, name)?;
            Some(Expr::Field {
                base: Box::new(Expr::Ident(base.into())),
                name: name.into(),
            })
        };
        let id = identifier(node_txt(src, n));
        match (n.kind(), suffixes) {
            ("simple_identifier" | "self_expression", []) if locals.contains_key(id) => {
                Some(Expr::Ident(id.into()))
            }
            ("simple_identifier", []) if method_owner.is_some() => member("self", id),
            (_, [suffix]) if suffix.kind() == "navigation_suffix" => {
                member(id, identifier(field(src, *suffix, "suffix")?))
            }
            ("integer_literal", []) => super::super::extract::ast_expr(src, n, SWIFT_AST),
            ("tuple_expression", []) if children(n).count() == 1 => lower(children(n).next()?),
            (_, [callee @ .., call]) if call.kind() == "call_suffix" => {
                // The grammar also uses call_suffix for subscripts and trailing closures.
                let mut suffix = children(*call);
                let arguments = suffix.next()?;
                if arguments.kind() != "value_arguments"
                    || arguments.child(0)?.kind() != "("
                    || suffix.next().is_some()
                {
                    return None;
                }
                let mut labels = vec![];
                let mut args = vec![];
                for arg in children(arguments) {
                    labels.push(identifier(field(src, arg, "name").unwrap_or("_")));
                    args.push(lower(arg.child_by_field_name("value")?)?);
                }
                let (receiver, name) = match callee {
                    [suffix] if suffix.kind() == "navigation_suffix" => (
                        Some((id, owner(id)?)),
                        identifier(field(src, *suffix, "suffix")?),
                    ),
                    [] if n.kind() == "simple_identifier" && !locals.contains_key(id) => {
                        (method_owner.map(|ty| ("self", ty)), id)
                    }
                    _ => return None,
                };
                let overlaps = |decl| overlaps_call(src, decl, &labels);
                if let Some((base, ty)) = receiver {
                    let field = self.field_type(ty, name);
                    let mut extensions = self.extension_members(ty, name);
                    if let Some(method) = self.functions.get(&(Some(ty), name)) {
                        if extensions.any(overlaps) {
                            return None;
                        }
                        let candidates = field
                            .into_iter()
                            .flat_map(|ty| self.extension_members(ty, "callAsFunction"));
                        for other in candidates.filter(|&decl| overlaps(decl)) {
                            if plain_method_signature(src, other)?
                                != plain_method_signature(src, method.node)?
                            {
                                return None;
                            }
                        }
                        args.insert(0, Expr::Ident(base.into()));
                        return method.call(&labels, args);
                    }
                    // Only an unqualified name absent from the receiver can fall back to file scope.
                    if !callee.is_empty() || field.is_some() || extensions.next().is_some() {
                        return None;
                    }
                }
                // A file-scope value can win overload resolution through callAsFunction.
                if self.file_bindings.contains(name) {
                    return None;
                }
                if let Some(fields) = self.fields.get(name) {
                    if fields
                        .iter()
                        .map(|(key, _)| *key)
                        .ne(labels.iter().copied())
                        || self.extension_members(name, "init").any(overlaps)
                    {
                        return None;
                    }
                    return Some(Expr::StructInit {
                        name: nominal_name(name),
                        fields: labels.into_iter().map(String::from).zip(args).collect(),
                    });
                }
                self.functions.get(&(None, name))?.call(&labels, args)
            }
            _ => None,
        }
    }
}
