use super::extract::{
    AstShape, TEMPLATE_SUBSTITUTION, ast_expr, ast_stmt, collect_kinds, find_return_expr,
    first_named, last_named, node_txt, normalize_entry, refused_expr, refused_stmt,
};
use crate::core_ir::{Decl, Expr, Stmt, Typ, Visibility};
use crate::core_opt::map_stmt_exprs_mut;
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

const JS_AST: AstShape = AstShape {
    block_kinds: &["statement_block"],
    return_kinds: &["return_statement"],
    expr_stmt_kinds: &["expression_statement"],
    local_decl_kinds: &["lexical_declaration", "variable_declaration"],
    assignment_kinds: &["assignment_expression", "augmented_assignment_expression"],
    if_kinds: &["if_statement"],
    while_kinds: &["while_statement"],
    call_kinds: &["call_expression"],
    arg_container_kinds: &["arguments"],
    arg_wrapper_kinds: &[],
    paren_kinds: &["parenthesized_expression"],
    binary_kinds: &["binary_expression"],
    unary_kinds: &["unary_expression"],
    int_kinds: &["number"],
    string_kinds: &["string"],
    type_kinds: &[],
    local_decl_prefixes: &[],
    shell_first_kinds: &[],
    shell_last_kinds: &["else_clause"],
    try_kinds: &[],
    catch_kinds: &[],
    match_kinds: &[],
    first_assignment_is_let: false,
    strict_args: false,
    binary_precedence: None,
    string_decoder: None,
    number_decoder: None,
};

pub(super) fn extract_js_with_classes(src: &[u8], root: Node<'_>) -> Result<Vec<Decl>, String> {
    extract_js(src, root, false)
}

/// Lower an npm package entry. JavaScript the front cannot compile stays as an
/// explicit refusal; it is neither dropped nor lowered with another meaning.
pub(super) fn extract_js_package(src: &[u8], root: Node<'_>) -> Result<Vec<Decl>, String> {
    extract_js(src, root, true)
}

/// A strict entry is a package: a function may use only the JavaScript that
/// Inauguration compiles, and anything else marks the function as refused.
fn extract_js(src: &[u8], root: Node<'_>, strict: bool) -> Result<Vec<Decl>, String> {
    let mut decls = Vec::new();

    // A package offers only what the top level declares. A function declared
    // inside another function is not visible from elsewhere, so it is not collected.
    let mut func_nodes = Vec::new();
    let mut var_nodes = Vec::new();
    if strict {
        for statement in root.named_children(&mut root.walk()) {
            let declaration = match statement.kind() {
                "export_statement" => statement.child_by_field_name("declaration"),
                _ => Some(statement),
            };
            let Some(declaration) = declaration else {
                continue;
            };
            match declaration.kind() {
                "function_declaration" | "generator_function_declaration" => {
                    func_nodes.push(declaration)
                }
                "lexical_declaration" | "variable_declaration" => var_nodes.push(declaration),
                _ => {}
            }
        }
    } else {
        collect_kinds(
            root,
            &["function_declaration", "generator_function_declaration"],
            &mut func_nodes,
        );
        collect_kinds(
            root,
            &["lexical_declaration", "variable_declaration"],
            &mut var_nodes,
        );
    }
    // The functions the top level declares with `function`.
    let functions: HashSet<String> = func_nodes
        .iter()
        .filter_map(|function| function.child_by_field_name("name"))
        .map(|name| node_txt(src, name).trim().to_string())
        .collect();
    // How many times the top level binds each name. `var f = 42` binds the
    // name of `function f() {}` a second time and leaves a number in it.
    let mut bound: HashMap<String, usize> = HashMap::new();
    let mut names: Vec<Node> = func_nodes
        .iter()
        .filter_map(|function| function.child_by_field_name("name"))
        .collect();
    for declaration in &var_nodes {
        for declarator in declaration
            .named_children(&mut declaration.walk())
            .filter(|child| child.kind() == "variable_declarator")
        {
            names.extend(declarator.child_by_field_name("name"));
        }
    }
    for name in names {
        *bound
            .entry(node_txt(src, name).trim().to_string())
            .or_default() += 1;
    }
    // A name the top level binds may hide `exports`, `module`, `require` or `Object`.
    let mut shadowing: HashSet<String> = bound.keys().cloned().collect();
    for statement in root.named_children(&mut root.walk()) {
        let declaration = match statement.kind() {
            "export_statement" => statement.child_by_field_name("declaration"),
            _ => Some(statement),
        };
        if let Some(class) = declaration.filter(|node| node.kind() == "class_declaration")
            && let Some(name) = class.child_by_field_name("name")
        {
            shadowing.insert(node_txt(src, name).trim().to_string());
        }
    }
    for f in func_nodes {
        if let Some(d) = js_function_decl(src, f, strict) {
            decls.push(d);
        }
    }
    for v in var_nodes {
        let mut vdec_nodes = Vec::new();
        if strict {
            // Only this declaration's own declarators: one nested in an
            // initializer belongs to another scope.
            vdec_nodes.extend(
                v.named_children(&mut v.walk())
                    .filter(|child| child.kind() == "variable_declarator"),
            );
        } else {
            collect_kinds(v, &["variable_declarator"], &mut vdec_nodes);
        }
        for vd in vdec_nodes {
            if let Some(d) = js_var_function(src, vd, strict) {
                decls.push(d);
            }
        }
    }

    // `exports.f = …` and `module.exports.f = …` publish a function.
    let mut exported = Vec::new();
    // A statement at the top level whose effect Inauguration cannot follow.
    let mut unfollowed: Option<String> = None;
    if strict {
        // A later assignment replaces an earlier one, so only the last
        // assignment to a property decides what the package offers.
        let mut assignments: Vec<(String, Option<Decl>)> = Vec::new();
        let mut last: HashMap<String, usize> = HashMap::new();
        let mut marker = false;
        let mut marker_property = false;
        // The statements are read once, in order. One Inauguration cannot
        // follow may change any function of the package.
        for statement in root.named_children(&mut root.walk()) {
            match followed(src, statement, &functions, &shadowing) {
                Followed::Export(property, function) => {
                    marker_property |= property == "__esModule";
                    last.insert(property.clone(), assignments.len());
                    assignments.push((property, function));
                }
                Followed::Marker => marker = true,
                Followed::Declaration => {}
                Followed::Not(kind) => {
                    unfollowed.get_or_insert(kind);
                }
            }
        }
        // The marker makes its property read-only, so a later assignment to
        // that property changes nothing. Inauguration reads neither then.
        if marker && marker_property {
            unfollowed.get_or_insert("expression_statement".to_string());
        }
        for position in 0..assignments.len() {
            let property = assignments[position].0.clone();
            let is_last = last[&property] == position;
            let replaced = !is_last && assignments[last[&property]].1.is_none();
            let Some(decl) = assignments[position].1.take() else {
                continue;
            };
            if is_last {
                exported.push(decl);
            } else if replaced {
                // A later value that is not a function replaced this function.
                // Offer the name as refused, so a program that calls it learns why.
                exported.push(refused_export(
                    &property,
                    "a second definition of the same name",
                ));
            }
        }
    } else {
        for statement in root.named_children(&mut root.walk()) {
            if statement.kind() == "expression_statement"
                && let Some(decl) = js_exported_function(src, statement, strict)
            {
                exported.push(decl);
            }
        }
    }

    let mut class_nodes = Vec::new();
    collect_kinds(root, &["class_declaration"], &mut class_nodes);
    for c in class_nodes {
        if let Some(d) = js_class_decl(src, c) {
            decls.push(d);
        }
    }

    if strict {
        // JavaScript lets a later definition replace an earlier one of the same
        // name. Refuse the name instead of guessing which definition runs.
        let mut definitions: HashMap<String, usize> = HashMap::new();
        for decl in exported
            .iter()
            .chain(decls.iter())
            .filter_map(function_name)
        {
            *definitions
                .entry(decl.trim_start_matches("exports.").to_string())
                .or_default() += 1;
        }
        // A statement Inauguration cannot follow may change any of them.
        if let Some(kind) = unfollowed {
            let marker = format!("a statement at the top level Inauguration cannot follow: {kind}");
            for decl in exported.iter_mut().chain(decls.iter_mut()) {
                if let Decl::Function { body, .. } = decl {
                    body.insert(0, refused_stmt(&marker));
                }
            }
        }
        for decl in exported.iter_mut().chain(decls.iter_mut()) {
            let Decl::Function { name, body, .. } = decl else {
                continue;
            };
            let name = name.trim_start_matches("exports.");
            let defined_again = definitions.get(name) > Some(&1) || bound.get(name) > Some(&1);
            if defined_again {
                body.insert(0, refused_stmt("a second definition of the same name"));
            }
        }
        decls.extend(exported);
    } else {
        // A file run on its own keeps a declared function over an export of
        // the same name, as it did before exports were read.
        for decl in exported {
            if function_name(&decl)
                .is_none_or(|name| !decls.iter().any(|decl| function_name(decl) == Some(name)))
            {
                decls.push(decl);
            }
        }
    }

    rewrite_constructor_calls(&mut decls, &HashMap::new());
    Ok(decls)
}

fn function_name(decl: &Decl) -> Option<&str> {
    match decl {
        Decl::Function { name, .. } => Some(name),
        _ => None,
    }
}

fn js_class_decl<'a>(src: &[u8], class_node: Node<'a>) -> Option<Decl> {
    let name_n = class_node.child_by_field_name("name")?;
    let name = node_txt(src, name_n).trim().to_string();
    let body = class_node.child_by_field_name("body")?;

    let mut fields = Vec::new();
    let mut methods = Vec::new();

    let mut field_nodes = Vec::new();
    collect_kinds(
        body,
        &["public_field_definition", "field_definition"],
        &mut field_nodes,
    );
    for f in field_nodes {
        let field_name_n = f
            .child_by_field_name("name")
            .or_else(|| f.child_by_field_name("property"))
            .or_else(|| first_named(f, "property_identifier"));
        if let Some(field_name_n) = field_name_n {
            let field_name = node_txt(src, field_name_n).trim().to_string();
            fields.push((field_name, Typ::Named("Any".into())));
        }
    }

    let mut method_nodes = Vec::new();
    collect_kinds(body, &["method_definition"], &mut method_nodes);
    for m in method_nodes {
        let is_constructor = m
            .child_by_field_name("name")
            .or_else(|| first_named(m, "property_identifier"))
            .is_some_and(|n| node_txt(src, n).trim() == "constructor");
        if is_constructor && let Some(ctor_fields) = js_ctor_fields(src, m) {
            for (fname, fty) in ctor_fields {
                if !fields.iter().any(|(n, _)| n == &fname) {
                    fields.push((fname, fty));
                }
            }
        }
        if let Some(d) = js_method_decl(src, m) {
            methods.push(d);
        }
    }

    let extends = class_node
        .child_by_field_name("superclass")
        .and_then(|sc| first_named(sc, "identifier"))
        .map(|n| node_txt(src, n).trim().to_string());

    Some(Decl::Class {
        name,
        fields,
        methods,
        visibility: Visibility::Pub,
        extends,
        implements: vec![],
        type_params: vec![],
    })
}

fn js_method_decl<'a>(src: &[u8], m: Node<'a>) -> Option<Decl> {
    let name_n = m
        .child_by_field_name("name")
        .or_else(|| first_named(m, "property_identifier"))?;
    let name = node_txt(src, name_n).trim().to_string();
    let (mut body, params) = js_typed_body(src, m, js_formal_params(src, m), false);
    rewrite_this_receiver_in_body(&mut body);
    let ret = js_return_type(&body, &params);
    Some(Decl::Function {
        name,
        params,
        ret,
        body,
        type_params: vec![],
    })
}

/// A CommonJS module publishes `f` with `exports.f = …` or `module.exports.f = …`.
fn js_exported_function(src: &[u8], statement: Node<'_>, strict: bool) -> Option<Decl> {
    let property = exported_property(src, statement)?;
    let assignment = statement.named_child(0)?;
    // A function published only here has no name of its own: `h` in
    // `exports.h = …` is a property, so another function cannot call `h()`.
    let name = format!("{}{property}", if strict { "exports." } else { "" });
    let value = assignment.child_by_field_name("right")?;
    if !matches!(value.kind(), "arrow_function" | "function_expression") {
        return None;
    }
    Some(js_function(src, name, value, strict))
}

/// The property that a top-level `exports.f = …`, `exports["f"] = …` or
/// `module.exports.f = …` statement assigns to.
fn exported_property(src: &[u8], statement: Node<'_>) -> Option<String> {
    let assignment = statement.named_child(0)?;
    if assignment.kind() != "assignment_expression" {
        return None;
    }
    let target = assignment.child_by_field_name("left")?;
    match target.kind() {
        "member_expression"
            if target
                .child_by_field_name("object")
                .is_some_and(|object| is_exports_object(src, object)) =>
        {
            Some(
                node_txt(src, target.child_by_field_name("property")?)
                    .trim()
                    .to_string(),
            )
        }
        "subscript_expression" => {
            let object = target.child_by_field_name("object")?;
            let index = target.child_by_field_name("index")?;
            if !is_exports_object(src, object) || index.kind() != "string" {
                return None;
            }
            // The front reads no escape, so `exports["\x66"]` is not read as `f`.
            if index
                .named_children(&mut index.walk())
                .any(|part| part.kind() != "string_fragment")
            {
                return None;
            }
            let text = node_txt(src, index);
            Some(text[1..text.len().saturating_sub(1)].to_string())
        }
        _ => None,
    }
}

/// What Inauguration follows of one statement at the top level of a package
/// entry.
enum Followed {
    /// A declaration that runs no code while the package loads.
    Declaration,
    /// An assignment to one exported property whose value has no effect, with
    /// the function it assigns when the value is one.
    Export(String, Option<Decl>),
    /// `Object.defineProperty(exports, "__esModule", { value: true });`,
    /// which makes no function of the package change.
    Marker,
    /// A statement with an effect Inauguration does not follow, by its kind.
    Not(String),
}

/// A name written without a Unicode escape. `\u0066` is `f` in JavaScript, and
/// Inauguration compares names as written.
fn plain_identifier(src: &[u8], name: Node<'_>) -> bool {
    name.kind() == "identifier" && !node_txt(src, name).contains('\\')
}

fn followed(
    src: &[u8],
    statement: Node<'_>,
    functions: &HashSet<String>,
    shadowing: &HashSet<String>,
) -> Followed {
    let kind = statement.kind();
    match kind {
        "comment" | "empty_statement" => Followed::Declaration,
        "function_declaration" | "generator_function_declaration"
            if statement.child_by_field_name("decorator").is_none()
                && statement
                    .child_by_field_name("name")
                    .is_some_and(|name| plain_identifier(src, name)) =>
        {
            Followed::Declaration
        }
        "lexical_declaration" | "variable_declaration" => {
            let declarators = statement
                .named_children(&mut statement.walk())
                .filter(|child| child.kind() != "comment")
                .all(|declarator| {
                    declarator.kind() == "variable_declarator"
                        && declarator
                            .child_by_field_name("name")
                            .is_some_and(|name| plain_identifier(src, name))
                        && declarator
                            .child_by_field_name("value")
                            .is_none_or(|value| inert_value(src, value, functions, shadowing))
                });
            if declarators {
                Followed::Declaration
            } else {
                Followed::Not(kind.to_string())
            }
        }
        "export_statement" => match statement.child_by_field_name("declaration") {
            Some(declaration)
                if !matches!(
                    followed(src, declaration, functions, shadowing),
                    Followed::Declaration
                ) =>
            {
                Followed::Not(kind.to_string())
            }
            Some(_) => Followed::Declaration,
            None => Followed::Not(kind.to_string()),
        },
        // `class \u004fbject` hides `Object` in JavaScript. Inauguration compares
        // names as written, so a class named with an escape is not followed.
        "class_declaration"
            if class_runs_nothing(statement)
                && statement
                    .child_by_field_name("name")
                    .is_some_and(|name| plain_identifier(src, name)) =>
        {
            Followed::Declaration
        }
        "expression_statement" => {
            // A directive such as "use strict" is a literal and does nothing.
            let literal = statement.named_child(0).is_some_and(|expression| {
                matches!(
                    expression.kind(),
                    "string" | "number" | "true" | "false" | "null"
                )
            });
            let marker = statement
                .named_child(0)
                .is_some_and(|expression| esmodule_marker(src, expression, shadowing));
            match (!literal, marker) {
                (false, _) => Followed::Declaration,
                (_, true) => Followed::Marker,
                (_, false) => match export_write(src, statement, functions, shadowing) {
                    Some((property, function)) => Followed::Export(property, function),
                    None => Followed::Not(kind.to_string()),
                },
            }
        }
        _ => Followed::Not(kind.to_string()),
    }
}

/// A value that has no effect while the package loads: a function, whose body
/// runs when it is called, a literal, the name of a declared function, an
/// operator on such a value, or a call to `require` with a string.
fn inert_value(
    src: &[u8],
    value: Node<'_>,
    functions: &HashSet<String>,
    shadowing: &HashSet<String>,
) -> bool {
    match value.kind() {
        "arrow_function" | "function_expression" => true,
        "number" | "string" | "true" | "false" | "null" => true,
        // A function declaration is initialized before any statement runs.
        "identifier" => functions.contains(node_txt(src, value).trim()),
        "unary_expression" => {
            let operator = value
                .child_by_field_name("operator")
                .is_some_and(|operator| {
                    matches!(node_txt(src, operator), "-" | "+" | "!" | "void" | "typeof")
                });
            operator
                && value
                    .child_by_field_name("argument")
                    .is_some_and(|argument| inert_value(src, argument, functions, shadowing))
        }
        "call_expression" => {
            // A function of the package named `require` is not the one that loads a module.
            let callee = unparenthesized(value.child_by_field_name("function").unwrap_or(value));
            !shadowing.contains("require")
                && plain_identifier(src, callee)
                && node_txt(src, callee) == "require"
                && value
                    .child_by_field_name("arguments")
                    .is_some_and(|arguments| {
                        let mut cursor = arguments.walk();
                        let mut arguments = arguments.named_children(&mut cursor);
                        arguments
                            .next()
                            .is_some_and(|argument| argument.kind() == "string")
                            && arguments.next().is_none()
                    })
        }
        _ => false,
    }
}

/// The name an assignment to an exported property goes through: `exports` for
/// `exports.f`, and `module` for `module.exports.f`.
fn export_binding(src: &[u8], statement: Node<'_>) -> Option<&'static str> {
    let assignment = statement.named_child(0)?;
    let target = assignment.child_by_field_name("left")?;
    let object = match target.kind() {
        "member_expression" | "subscript_expression" => target.child_by_field_name("object")?,
        _ => return None,
    };
    match object.kind() {
        "identifier" if node_txt(src, object) == "exports" => Some("exports"),
        "member_expression" if is_module_exports(src, object) => Some("module"),
        _ => None,
    }
}

/// An assignment to one exported property whose value has no effect, with the
/// function it assigns when the value is one. The property is not read when a
/// name of the top level hides `exports`, or when the property is written with
/// an escape.
fn export_write(
    src: &[u8],
    statement: Node<'_>,
    functions: &HashSet<String>,
    shadowing: &HashSet<String>,
) -> Option<(String, Option<Decl>)> {
    let assignment = statement.named_child(0)?;
    // `exports.f ||= …` and `exports.f += …` are assignments of another meaning.
    let plain = assignment.kind() == "assignment_expression"
        && assignment
            .children(&mut assignment.walk())
            .filter(|token| !token.is_named())
            .all(|token| token.kind() == "=")
        && assignment
            .child_by_field_name("right")
            .is_some_and(|value| inert_value(src, value, functions, shadowing));
    // The assignment goes through one name, and that name must be the one the
    // module system provides.
    let binding = export_binding(src, statement)?;
    if !plain || shadowing.contains(binding) {
        return None;
    }
    let property = exported_property(src, statement)?;
    // `exports.\u0066` is the property `f`.
    (!property.contains('\\'))
        .then(|| (property.clone(), js_exported_function(src, statement, true)))
}

/// Whether an expression is `Object.defineProperty(exports, "__esModule", {
/// value: true });`, which TypeScript writes before the functions it exports.
/// It is the only call to `Object.defineProperty` that Inauguration follows:
/// another descriptor may hold a setter or make a function read-only.
fn esmodule_marker(src: &[u8], expression: Node<'_>, shadowing: &HashSet<String>) -> bool {
    let named = |node: Node<'_>, name: &str| {
        matches!(node.kind(), "identifier" | "property_identifier")
            && !node_txt(src, node).contains('\\')
            && node_txt(src, node).trim() == name
    };
    if expression.kind() != "call_expression"
        || shadowing.contains("Object")
        || shadowing.contains("exports")
    {
        return false;
    }
    let Some(callee) = expression.child_by_field_name("function") else {
        return false;
    };
    let defines = callee.kind() == "member_expression"
        && callee
            .child_by_field_name("object")
            .is_some_and(|object| named(object, "Object"))
        && callee
            .child_by_field_name("property")
            .is_some_and(|property| named(property, "defineProperty"));
    let Some(arguments) = expression
        .child_by_field_name("arguments")
        .filter(|_| defines)
    else {
        return false;
    };
    let members: Vec<Node> = arguments
        .named_children(&mut arguments.walk())
        .filter(|argument| argument.kind() != "comment")
        .collect();
    let [exports, key, descriptor] = members.as_slice() else {
        return false;
    };
    if !named(*exports, "exports")
        || key.kind() != "string"
        || node_txt(src, *key) != "\"__esModule\""
    {
        return false;
    }
    // The descriptor is exactly `{ value: true }`.
    let pairs: Vec<Node> = descriptor
        .named_children(&mut descriptor.walk())
        .filter(|pair| pair.kind() != "comment")
        .collect();
    let [pair] = pairs.as_slice() else {
        return false;
    };
    descriptor.kind() == "object"
        && pair.kind() == "pair"
        && pair
            .child_by_field_name("key")
            .is_some_and(|key| named(key, "value"))
        && pair
            .child_by_field_name("value")
            .is_some_and(|value| value.kind() == "true")
}

/// Whether a class declaration runs no code while the package loads: it has
/// plain methods only, with no heritage, field initializer, static block,
/// computed name or decorator.
fn class_runs_nothing(class: Node<'_>) -> bool {
    let Some(body) = class.child_by_field_name("body") else {
        return false;
    };
    for member in body
        .named_children(&mut body.walk())
        .filter(|member| member.kind() != "comment")
    {
        // A field initializer, a static block or a computed name runs code.
        if member.kind() != "method_definition"
            || member.child_by_field_name("decorator").is_some()
            || member
                .child_by_field_name("name")
                .is_some_and(|name| name.kind() == "computed_property_name")
        {
            return false;
        }
    }
    // An `extends` clause runs code as well.
    class.child_by_field_name("decorator").is_none()
        && class
            .named_children(&mut class.walk())
            .all(|child| matches!(child.kind(), "identifier" | "class_body" | "comment"))
}

/// A function a package offers only as refused, so that a program which
/// calls it learns why.
fn refused_export(property: &str, reason: &str) -> Decl {
    Decl::Function {
        name: format!("exports.{property}"),
        params: vec![],
        ret: Typ::Void,
        body: vec![refused_stmt(reason)],
        type_params: vec![],
    }
}

/// Whether a node is `exports` or `module.exports`.
fn is_exports_object(src: &[u8], object: Node<'_>) -> bool {
    match object.kind() {
        "identifier" => node_txt(src, object) == "exports",
        "member_expression" => is_module_exports(src, object),
        _ => false,
    }
}

fn is_module_exports(src: &[u8], member: Node<'_>) -> bool {
    let object = member.child_by_field_name("object");
    let property = member.child_by_field_name("property");
    object.is_some_and(|object| object.kind() == "identifier" && node_txt(src, object) == "module")
        && property.is_some_and(|property| node_txt(src, property) == "exports")
}

fn js_ctor_fields<'a>(src: &[u8], ctor: Node<'a>) -> Option<Vec<(String, Typ)>> {
    let body = ctor.child_by_field_name("body")?;
    let mut fields = Vec::new();
    let mut assigns = Vec::new();
    collect_kinds(body, &["assignment_expression"], &mut assigns);
    for a in assigns {
        let left = a.child(0).or_else(|| a.child_by_field_name("left"));
        if let Some(left_n) = left
            && left_n.kind() == "member_expression"
        {
            let obj = left_n
                .child_by_field_name("object")
                .or_else(|| left_n.child(0));
            if let Some(obj_n) = obj
                && node_txt(src, obj_n).trim() == "this"
                && let Some(prop) = left_n.child_by_field_name("property")
            {
                let field_name = node_txt(src, prop).trim().to_string();
                fields.push((field_name, Typ::Named("Any".into())));
            }
        }
    }
    Some(fields)
}

fn js_var_function(src: &[u8], vd: Node<'_>, strict: bool) -> Option<Decl> {
    let value = vd.child_by_field_name("value")?;
    if value.kind() != "arrow_function" && value.kind() != "function_expression" {
        return None;
    }
    let name_n = vd.child_by_field_name("name")?;
    Some(js_function(
        src,
        declared_name(src, name_n, strict),
        value,
        strict,
    ))
}

/// The name a declaration binds. A file run on its own looks for a `main`
/// entry under a few spellings; a package must keep each name exactly, or
/// `Main` could be called as `main`.
fn declared_name(src: &[u8], name: Node<'_>, strict: bool) -> String {
    let name = node_txt(src, name).trim();
    if strict {
        name.to_string()
    } else {
        normalize_entry(name)
    }
}

/// Lower a function value: a declaration, an arrow or a function expression.
fn js_function(src: &[u8], name: String, fun: Node<'_>, strict: bool) -> Decl {
    let (mut body, params) = js_typed_body(src, fun, js_formal_params(src, fun), strict);
    if strict && let Some(kind) = unsupported_syntax(src, fun) {
        body.insert(0, refused_stmt(&kind));
    }
    let ret = js_return_type(&body, &params);
    Decl::Function {
        name,
        params,
        ret,
        body,
        type_params: vec![],
    }
}

/// Lower a function body and give String to the parameters it builds strings
/// from. Every other parameter keeps `Any` for the language's type pass.
/// A package function keeps every parameter `Any`: the names here are read
/// without their scopes, so `package_js` infers its strings instead.
fn js_typed_body(
    src: &[u8],
    fun: Node<'_>,
    mut params: Vec<(String, Typ)>,
    strict: bool,
) -> (Vec<Stmt>, Vec<(String, Typ)>) {
    let mut body = fun
        .child_by_field_name("body")
        .map(|body| js_body(src, body))
        .unwrap_or_default();
    // A package function has its strings inferred where every binding has
    // its own scope (`package_js`), so a substitution stays wrapped here.
    if !strict {
        let strings = string_names(&body, &params);
        resolve_template_substitutions(&mut body, &strings);
        for (name, typ) in &mut params {
            if strings.contains(name.as_str()) {
                *typ = Typ::String;
            }
        }
    }
    (body, params)
}

/// Names a function body uses as strings. JavaScript builds a string from a
/// `${x}` substitution and from `+` beside a string, so a parameter used that
/// way is a String. A local counts only when every binding of it in the body
/// builds a string.
fn string_names(body: &[Stmt], params: &[(String, Typ)]) -> HashSet<String> {
    let mut strings = HashSet::new();
    loop {
        let before = strings.len();
        let mut names = Vec::new();
        for stmt in body {
            let mut scanned = stmt.clone();
            map_stmt_exprs_mut(&mut scanned, &mut |expr| match expr {
                Expr::Unary { op, expr: value } if op.as_str() == TEMPLATE_SUBSTITUTION => {
                    if let Expr::Ident(name) = value.as_ref() {
                        names.push(name.clone());
                    }
                }
                Expr::Binary { op, lhs, rhs, .. } if op.as_str() == "+" => {
                    for (value, other) in
                        [(lhs.as_ref(), rhs.as_ref()), (rhs.as_ref(), lhs.as_ref())]
                    {
                        if let Expr::Ident(name) = value
                            && is_string_expr(other, &strings)
                        {
                            names.push(name.clone());
                        }
                    }
                }
                _ => {}
            });
        }
        for name in names {
            if builds_string(&name, body, params, &strings) {
                strings.insert(name);
            }
        }
        // A string local copied from a parameter makes that parameter a string.
        for stmt in body {
            if let Stmt::Let(local, _, Expr::Ident(source)) = stmt
                && strings.contains(local.as_str())
                && params.iter().any(|(param, _)| param == source)
            {
                strings.insert(source.clone());
            }
        }
        if strings.len() == before {
            return strings;
        }
    }
}

fn builds_string(
    name: &str,
    body: &[Stmt],
    params: &[(String, Typ)],
    strings: &HashSet<String>,
) -> bool {
    if params.iter().any(|(param, _)| param.as_str() == name) {
        return true;
    }
    let mut bound = false;
    for stmt in body {
        if let Stmt::Let(local, _, init) = stmt
            && local.as_str() == name
        {
            bound = true;
            let copied_parameter = matches!(init, Expr::Ident(source) if params.iter().any(|(param, _)| param == source));
            if !copied_parameter && !is_string_expr(init, strings) {
                return false;
            }
        }
    }
    bound
}

fn is_string_expr(expr: &Expr, strings: &HashSet<String>) -> bool {
    match expr {
        Expr::StringLit(_) => true,
        Expr::Ident(name) => strings.contains(name),
        Expr::Unary { op, .. } => op == TEMPLATE_SUBSTITUTION,
        Expr::Binary { op, lhs, rhs } => {
            op == "+" && (is_string_expr(lhs, strings) || is_string_expr(rhs, strings))
        }
        _ => false,
    }
}

/// Keep a template substitution only where its value is a string the function
/// already builds. Anything else stays as an explicit refusal.
pub(super) fn resolve_template_substitutions(body: &mut [Stmt], strings: &HashSet<String>) {
    for stmt in body {
        map_stmt_exprs_mut(stmt, &mut |expr| {
            let Expr::Unary { op, expr: value } = expr else {
                return;
            };
            if op.as_str() != TEMPLATE_SUBSTITUTION {
                return;
            }
            if is_string_expr(value, strings) {
                *expr = value.as_ref().clone();
            } else {
                *expr = refused_expr("a template substitution whose value is not a string");
            }
        });
    }
}

pub(super) fn rewrite_this_receiver_in_body(body: &mut [Stmt]) {
    for stmt in body {
        rewrite_this_receiver_in_stmt(stmt);
    }
}

fn rewrite_this_receiver_in_stmt(stmt: &mut Stmt) {
    match stmt {
        Stmt::Declare(..) => {}
        Stmt::Let(_, _, expr)
        | Stmt::Assign(_, expr)
        | Stmt::Return(Some(expr))
        | Stmt::Expr(expr)
        | Stmt::Throw(expr) => rewrite_this_receiver_in_expr(expr),
        Stmt::FieldAssign { base, value, .. } => {
            rewrite_this_receiver_in_expr(base);
            rewrite_this_receiver_in_expr(value);
        }
        Stmt::IndexAssign {
            base, index, value, ..
        } => {
            rewrite_this_receiver_in_expr(base);
            rewrite_this_receiver_in_expr(index);
            rewrite_this_receiver_in_expr(value);
        }
        Stmt::If {
            cond,
            then_body,
            else_body,
        } => {
            rewrite_this_receiver_in_expr(cond);
            rewrite_this_receiver_in_body(then_body);
            rewrite_this_receiver_in_body(else_body);
        }
        Stmt::Loop { cond, body, .. } => {
            if let Some(cond) = cond {
                rewrite_this_receiver_in_expr(cond);
            }
            rewrite_this_receiver_in_body(body);
        }
        Stmt::Match { scrutinee, arms } => {
            rewrite_this_receiver_in_expr(scrutinee);
            for arm in arms {
                rewrite_this_receiver_in_body(&mut arm.body);
            }
        }
        Stmt::Try { body, catches } => {
            rewrite_this_receiver_in_body(body);
            for catch in catches {
                rewrite_this_receiver_in_body(&mut catch.body);
            }
        }
        Stmt::Return(None) => {}
        Stmt::Break | Stmt::Continue | Stmt::Propagate => {}
    }
}

fn rewrite_this_receiver_in_expr(expr: &mut Expr) {
    match expr {
        Expr::MatchValue { scrutinee, arms } => {
            rewrite_this_receiver_in_expr(scrutinee);
            for arm in arms {
                if let Some(guard) = &mut arm.guard {
                    rewrite_this_receiver_in_expr(guard);
                }
                rewrite_this_receiver_in_expr(&mut arm.value);
            }
        }
        Expr::Conditional {
            cond,
            then_expr,
            else_expr,
        } => {
            for value in [cond, then_expr, else_expr] {
                rewrite_this_receiver_in_expr(value);
            }
        }
        Expr::Block { body, result } => {
            rewrite_this_receiver_in_body(body);
            if let Some(result) = result {
                rewrite_this_receiver_in_expr(result);
            }
        }
        Expr::Ident(name) if name == "this" => {
            *name = "self".to_string();
        }
        Expr::Unary { expr, .. } => rewrite_this_receiver_in_expr(expr),
        Expr::Binary { lhs, rhs, .. } => {
            rewrite_this_receiver_in_expr(lhs);
            rewrite_this_receiver_in_expr(rhs);
        }
        Expr::StructInit { fields, .. } => {
            for (_, expr) in fields {
                rewrite_this_receiver_in_expr(expr);
            }
        }
        Expr::Field { base, .. } => rewrite_this_receiver_in_expr(base),
        Expr::ArrayLit(items) => {
            for item in items {
                rewrite_this_receiver_in_expr(item);
            }
        }
        Expr::Index { base, index, .. } => {
            rewrite_this_receiver_in_expr(base);
            rewrite_this_receiver_in_expr(index);
        }
        Expr::Call { callee, args, .. } => {
            rewrite_this_receiver_in_expr(callee);
            for arg in args {
                rewrite_this_receiver_in_expr(arg);
            }
        }
        Expr::Closure { body, .. } => rewrite_this_receiver_in_body(body),
        Expr::Ident(_)
        | Expr::UnitLit
        | Expr::IntLit(_)
        | Expr::FloatLit(_)
        | Expr::StringLit(_)
        | Expr::BoolLit(_) => {}
    }
}

type ClassFields = HashMap<String, Vec<(String, Expr)>>;

pub(super) fn rewrite_constructor_calls(
    decls: &mut [Decl],
    defaults: &HashMap<(String, String), Expr>,
) {
    let class_fields: ClassFields = decls
        .iter()
        .filter_map(|decl| match decl {
            Decl::Class { name, fields, .. } => Some((
                name.clone(),
                fields
                    .iter()
                    .map(|(field, _)| {
                        let value = defaults
                            .get(&(name.clone(), field.clone()))
                            .cloned()
                            .unwrap_or(Expr::IntLit(0));
                        (field.clone(), value)
                    })
                    .collect(),
            )),
            _ => None,
        })
        .collect();
    if class_fields.is_empty() {
        return;
    }
    for decl in decls {
        rewrite_constructor_calls_in_decl(decl, &class_fields);
    }
}

fn rewrite_constructor_calls_in_decl(decl: &mut Decl, class_fields: &ClassFields) {
    match decl {
        Decl::Function { body, .. } => rewrite_constructor_calls_in_body(body, class_fields),
        Decl::Class { methods, .. } => {
            for method in methods {
                rewrite_constructor_calls_in_decl(method, class_fields);
            }
        }
        _ => {}
    }
}

fn rewrite_constructor_calls_in_body(body: &mut [Stmt], class_fields: &ClassFields) {
    for stmt in body {
        rewrite_constructor_calls_in_stmt(stmt, class_fields);
    }
}

fn rewrite_constructor_calls_in_stmt(stmt: &mut Stmt, class_fields: &ClassFields) {
    match stmt {
        Stmt::Declare(..) => {}
        Stmt::Let(_, _, expr)
        | Stmt::Assign(_, expr)
        | Stmt::Return(Some(expr))
        | Stmt::Expr(expr)
        | Stmt::Throw(expr) => rewrite_constructor_calls_in_expr(expr, class_fields),
        Stmt::Break | Stmt::Continue => {}
        Stmt::FieldAssign { base, value, .. } => {
            rewrite_constructor_calls_in_expr(base, class_fields);
            rewrite_constructor_calls_in_expr(value, class_fields);
        }
        Stmt::IndexAssign {
            base, index, value, ..
        } => {
            rewrite_constructor_calls_in_expr(base, class_fields);
            rewrite_constructor_calls_in_expr(index, class_fields);
            rewrite_constructor_calls_in_expr(value, class_fields);
        }
        Stmt::If {
            cond,
            then_body,
            else_body,
        } => {
            rewrite_constructor_calls_in_expr(cond, class_fields);
            rewrite_constructor_calls_in_body(then_body, class_fields);
            rewrite_constructor_calls_in_body(else_body, class_fields);
        }
        Stmt::Loop { cond, body, .. } => {
            if let Some(cond) = cond {
                rewrite_constructor_calls_in_expr(cond, class_fields);
            }
            rewrite_constructor_calls_in_body(body, class_fields);
        }
        Stmt::Match { scrutinee, arms } => {
            rewrite_constructor_calls_in_expr(scrutinee, class_fields);
            for arm in arms {
                rewrite_constructor_calls_in_body(&mut arm.body, class_fields);
            }
        }
        Stmt::Try { body, catches } => {
            rewrite_constructor_calls_in_body(body, class_fields);
            for catch in catches {
                rewrite_constructor_calls_in_body(&mut catch.body, class_fields);
            }
        }
        Stmt::Return(None) | Stmt::Propagate => {}
    }
}

fn rewrite_constructor_calls_in_expr(expr: &mut Expr, class_fields: &ClassFields) {
    match expr {
        Expr::MatchValue { scrutinee, arms } => {
            rewrite_constructor_calls_in_expr(scrutinee, class_fields);
            for arm in arms {
                if let Some(guard) = &mut arm.guard {
                    rewrite_constructor_calls_in_expr(guard, class_fields);
                }
                rewrite_constructor_calls_in_expr(&mut arm.value, class_fields);
            }
        }
        Expr::Conditional {
            cond,
            then_expr,
            else_expr,
        } => {
            for value in [cond, then_expr, else_expr] {
                rewrite_constructor_calls_in_expr(value, class_fields);
            }
        }
        Expr::Block { body, result } => {
            rewrite_constructor_calls_in_body(body, class_fields);
            if let Some(result) = result {
                rewrite_constructor_calls_in_expr(result, class_fields);
            }
        }
        Expr::Call { callee, args, .. } => {
            rewrite_constructor_calls_in_expr(callee, class_fields);
            for arg in args.iter_mut() {
                rewrite_constructor_calls_in_expr(arg, class_fields);
            }
            if let Expr::Ident(name) = callee.as_ref()
                && let Some(class_name) = name.strip_prefix("__new__")
                && let Some(fields) = class_fields.get(class_name)
            {
                let rendered = fields
                    .iter()
                    .enumerate()
                    .map(|(idx, (field, default))| {
                        (field.clone(), args.get(idx).unwrap_or(default).clone())
                    })
                    .collect();
                *expr = Expr::StructInit {
                    name: class_name.to_string(),
                    fields: rendered,
                };
            }
        }
        Expr::Unary { expr, .. } => rewrite_constructor_calls_in_expr(expr, class_fields),
        Expr::Binary { lhs, rhs, .. } => {
            rewrite_constructor_calls_in_expr(lhs, class_fields);
            rewrite_constructor_calls_in_expr(rhs, class_fields);
        }
        Expr::StructInit { fields, .. } => {
            for (_, expr) in fields {
                rewrite_constructor_calls_in_expr(expr, class_fields);
            }
        }
        Expr::Field { base, .. } => rewrite_constructor_calls_in_expr(base, class_fields),
        Expr::ArrayLit(items) => {
            for item in items {
                rewrite_constructor_calls_in_expr(item, class_fields);
            }
        }
        Expr::Index { base, index, .. } => {
            rewrite_constructor_calls_in_expr(base, class_fields);
            rewrite_constructor_calls_in_expr(index, class_fields);
        }
        Expr::Closure { body, .. } => rewrite_constructor_calls_in_body(body, class_fields),
        Expr::Ident(_)
        | Expr::UnitLit
        | Expr::IntLit(_)
        | Expr::FloatLit(_)
        | Expr::StringLit(_)
        | Expr::BoolLit(_) => {}
    }
}

fn js_formal_params(src: &[u8], fun: Node<'_>) -> Vec<(String, Typ)> {
    let mut out = Vec::new();
    if let Some(single) = fun.child_by_field_name("parameter") {
        // `name => …` has one parameter and no parentheses.
        out.push((
            node_txt(src, single).trim().to_string(),
            Typ::Named("Any".into()),
        ));
        return out;
    }
    let Some(plist) = fun.child_by_field_name("parameters") else {
        return out;
    };
    let mut w = plist.walk();
    for ch in plist.named_children(&mut w) {
        if ch.kind() == "required_parameter"
            || ch.kind() == "optional_parameter"
            || ch.kind() == "identifier"
        {
            let id = first_named(ch, "identifier").unwrap_or(ch);
            let name = node_txt(src, id).trim().to_string();
            out.push((name, Typ::Named("Any".into())));
        }
    }
    out
}

fn js_function_decl(src: &[u8], declaration: Node<'_>, strict: bool) -> Option<Decl> {
    let name = declaration.child_by_field_name("name")?;
    Some(js_function(
        src,
        declared_name(src, name, strict),
        declaration,
        strict,
    ))
}

/// The node kinds a package function may contain. Everything else, including
/// a nested function value, keeps the function from being compiled.
const PACKAGE_SYNTAX: &[&str] = &[
    "statement_block",
    "comment",
    "empty_statement",
    "expression_statement",
    "return_statement",
    "if_statement",
    "else_clause",
    "while_statement",
    "lexical_declaration",
    "variable_declaration",
    "variable_declarator",
    "assignment_expression",
    "parenthesized_expression",
    "binary_expression",
    "unary_expression",
    "call_expression",
    "arguments",
    "identifier",
    "number",
    "string",
    "string_fragment",
    "true",
    "false",
    "template_string",
    "template_substitution",
    "escape_sequence",
];
// `%` is missing: JavaScript takes the remainder of two doubles, and
// Inauguration lowers `%` for integers only.
const PACKAGE_BINARY_OPERATORS: &[&str] = &[
    "+", "-", "*", "/", "==", "!=", "===", "!==", "<", ">", "<=", ">=", "&&", "||",
];
const PACKAGE_UNARY_OPERATORS: &[&str] = &["-", "!"];
/// Every JavaScript body is lowered with strict arguments, so an argument
/// that cannot be lowered refuses the call instead of disappearing from it.
const PACKAGE_AST: AstShape = AstShape {
    strict_args: true,
    ..JS_AST
};

/// The first syntax in a package function that Inauguration does not compile.
fn unsupported_syntax(src: &[u8], fun: Node<'_>) -> Option<String> {
    if let Some(parameters) = fun.child_by_field_name("parameters") {
        let other = parameters
            .named_children(&mut parameters.walk())
            .find(|parameter| parameter.kind() != "identifier")
            .map(|parameter| parameter.kind().to_string());
        if other.is_some() {
            return other;
        }
    }
    let mut tokens = fun.walk();
    if fun
        .children(&mut tokens)
        .any(|token| matches!(token.kind(), "async" | "*"))
    {
        return Some("an async or generator function".to_string());
    }
    let body = fun.child_by_field_name("body")?;
    // JavaScript throws when a `const` is assigned. Inauguration would assign.
    let mut scopes = Vec::new();
    if let Some(reason) = assigned_constant(src, body, &mut scopes) {
        return Some(reason);
    }
    // A name this function takes as a parameter or declares as a variable is
    // not one of the package functions. JavaScript throws when it is called,
    // before the declaration as well as after it.
    let mut variables = Vec::new();
    for field in ["parameter", "parameters"] {
        if let Some(list) = fun.child_by_field_name(field) {
            collect_kinds(list, &["identifier"], &mut variables);
        }
    }
    let mut declarations = Vec::new();
    collect_kinds(
        body,
        &["lexical_declaration", "variable_declaration"],
        &mut declarations,
    );
    for declaration in declarations {
        let mut declarators = Vec::new();
        collect_kinds(declaration, &["variable_declarator"], &mut declarators);
        for declarator in declarators {
            if let Some(name) = declarator.child_by_field_name("name")
                && name.kind() == "identifier"
            {
                variables.push(name);
            }
        }
    }
    // The name of a function expression binds that function alone inside it,
    // so a call to that name is not a call to a package function.
    let mut expressions = Vec::new();
    collect_kinds(fun, &["function_expression"], &mut expressions);
    variables.extend(
        expressions
            .into_iter()
            .filter_map(|expression| expression.child_by_field_name("name")),
    );
    if let Some(name) = called_variable(src, body, &variables) {
        return Some(format!("a call to the variable `{name}`"));
    }
    unsupported_node(src, body)
}

/// Whether Inauguration reads a number literal with the value JavaScript
/// gives it. JavaScript reads every number as a double, so the literal must be
/// a decimal, hexadecimal or binary integer that a double holds exactly, or a
/// decimal fraction. Other notations are refused.
fn exact_number(text: &str) -> bool {
    let text = text.replace('_', "");
    let radix = if text.starts_with("0x") || text.starts_with("0X") {
        Some(16)
    } else if text.starts_with("0b") || text.starts_with("0B") {
        Some(2)
    } else {
        None
    };
    if let Some(radix) = radix {
        let digits = &text[2..];
        return !digits.is_empty()
            && digits.chars().all(|digit| digit.is_digit(radix))
            && i64::from_str_radix(digits, radix)
                .is_ok_and(|value| (value as f64) as i128 == value as i128);
    }
    if !text
        .chars()
        .all(|ch| ch.is_ascii_digit() || matches!(ch, '.' | 'e' | 'E' | '+' | '-'))
    {
        return false;
    }
    // `1e999` is Infinity in JavaScript. Inauguration has no literal for it
    // and would drop the expression.
    if text.contains(['.', 'e', 'E']) {
        return text.parse::<f64>().is_ok_and(|value| value.is_finite());
    }
    // `010` is octal in JavaScript. Inauguration would read it as ten.
    if text.len() > 1 && text.starts_with('0') {
        return false;
    }
    // The comparison goes through i128: a cast to i64 would saturate and
    // let i64::MAX pass as exact.
    text.parse::<i64>()
        .is_ok_and(|value| (value as f64) as i128 == value as i128)
}

/// An assignment to a constant, if the body has one. A name belongs to the
/// innermost block that declares it, so an inner `let x` hides an outer
/// `const x`.
fn assigned_constant(
    src: &[u8],
    node: Node<'_>,
    scopes: &mut Vec<HashMap<String, bool>>,
) -> Option<String> {
    let block = node.kind() == "statement_block";
    if block {
        scopes.push(declarations_of_block(src, node));
    }
    let mut assigned = None;
    if node.kind() == "assignment_expression"
        && let Some(left) = node.child_by_field_name("left")
        && left.kind() == "identifier"
    {
        let name = node_txt(src, left);
        if scopes.iter().rev().find_map(|scope| scope.get(name)) == Some(&true) {
            assigned = Some(name.to_string());
        }
    }
    if assigned.is_none() {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if let Some(name) = assigned_constant(src, child, scopes) {
                assigned = Some(name);
                break;
            }
        }
    }
    if block {
        scopes.pop();
    }
    assigned.map(|name| format!("an assignment to the constant `{name}`"))
}

/// The names the statements directly inside a block declare, with whether
/// each one is a `const`.
fn declarations_of_block(src: &[u8], block: Node<'_>) -> HashMap<String, bool> {
    let mut names = HashMap::new();
    let mut cursor = block.walk();
    for declaration in block
        .named_children(&mut cursor)
        .filter(|child| matches!(child.kind(), "lexical_declaration" | "variable_declaration"))
    {
        let is_const = declaration
            .child_by_field_name("kind")
            .is_some_and(|kind| node_txt(src, kind) == "const");
        let mut declarators = declaration.walk();
        for declarator in declaration
            .named_children(&mut declarators)
            .filter(|child| child.kind() == "variable_declarator")
        {
            if let Some(name) = declarator.child_by_field_name("name")
                && name.kind() == "identifier"
            {
                names.insert(node_txt(src, name).to_string(), is_const);
            }
        }
    }
    names
}

/// The name a call calls, with the parentheses around a callee removed.
fn called_name<'a>(src: &'a [u8], call: Node<'a>) -> Option<&'a str> {
    let callee = unparenthesized(call.child_by_field_name("function")?);
    (callee.kind() == "identifier").then(|| node_txt(src, callee))
}

/// A node with the parentheses around it removed.
fn unparenthesized(mut node: Node<'_>) -> Node<'_> {
    while node.kind() == "parenthesized_expression" {
        let inner = u32::try_from(node.named_child_count() - 1)
            .ok()
            .and_then(|i| node.named_child(i));
        let Some(inner) = inner else { break };
        node = inner;
    }
    node
}

/// A call, anywhere under `node`, to a name in `variables`.
fn called_variable(src: &[u8], node: Node<'_>, variables: &[Node<'_>]) -> Option<String> {
    if node.kind() == "call_expression"
        && let Some(name) = called_name(src, node)
        && variables
            .iter()
            .any(|variable| node_txt(src, *variable) == name)
    {
        return Some(name.to_string());
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if let Some(name) = called_variable(src, child, variables) {
            return Some(name);
        }
    }
    None
}

fn unsupported_node(src: &[u8], node: Node<'_>) -> Option<String> {
    let refused = match node.kind() {
        // The operator decides nothing on its own: the operands are visited next.
        "binary_expression" => match node.child_by_field_name("operator") {
            Some(operator) if !PACKAGE_BINARY_OPERATORS.contains(&node_txt(src, operator)) => {
                return Some(format!("`{}`", node_txt(src, operator)));
            }
            _ => false,
        },
        "unary_expression" => match node.child_by_field_name("operator") {
            Some(operator) if !PACKAGE_UNARY_OPERATORS.contains(&node_txt(src, operator)) => {
                return Some(format!("`{}`", node_txt(src, operator)));
            }
            _ => false,
        },
        // The front keeps a string literal as written between its outer quotes
        // and reads no escape, so both would change the value.
        "string" => {
            let text = node_txt(src, node);
            let inner = text.get(1..text.len().saturating_sub(1)).unwrap_or("");
            node.named_children(&mut node.walk())
                .any(|part| part.kind() != "string_fragment")
                || inner.starts_with(['"', '\''])
                || inner.ends_with(['"', '\''])
        }
        // Inauguration reads a number literal with its JavaScript value only
        // when a double holds it exactly. `0o10`, `1n` and integers beyond
        // 2^53 would be dropped or change value.
        "number" => !exact_number(node_txt(src, node)),
        // An assignment is a statement. Inside an expression the shared
        // lowering would keep only its left side.
        "assignment_expression" => node
            .parent()
            .is_none_or(|parent| parent.kind() != "expression_statement"),
        // A comment between the statements of a block is skipped. Deeper inside
        // a statement the shared lowering would read it as the statement's expression.
        "comment" => node
            .parent()
            .is_none_or(|parent| parent.kind() != "statement_block"),
        // Two declarators would lower as one; the other would be lost.
        "lexical_declaration" | "variable_declaration" => {
            node.named_children(&mut node.walk())
                .filter(|child| child.kind() == "variable_declarator")
                .count()
                != 1
        }
        // A bare `{ … }` statement sits directly inside the body block; the
        // blocks of `if` and `while` hang below those statements instead.
        "statement_block" => node
            .parent()
            .is_some_and(|parent| parent.kind() == "statement_block"),
        // A tagged template passes its substitutions inside one object. The
        // shared lowering would call the function with no argument at all.
        "call_expression"
            if !node
                .named_children(&mut node.walk())
                .any(|child| child.kind() == "arguments") =>
        {
            return Some("a tagged template".to_string());
        }
        _ => !PACKAGE_SYNTAX.contains(&node.kind()),
    };
    if refused {
        return Some(node.kind().to_string());
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if let Some(kind) = unsupported_node(src, child) {
            return Some(kind);
        }
    }
    None
}

/// The type of the first `return`, with the parameters in scope. Parameters the
/// body has not tied to a string stay `Any` for the language's type pass.
pub(super) fn js_return_type(body: &[Stmt], params: &[(String, Typ)]) -> Typ {
    let Some(expr) = find_return_expr(body) else {
        return Typ::Void;
    };
    let checker = crate::typecheck::TypeChecker::new();
    let facts = checker.collect_decl_facts(&[]);
    let env: HashMap<String, Typ> = params.iter().cloned().collect();
    checker
        .expr_type(expr, &facts, &env)
        .unwrap_or_else(|| Typ::Named("Any".into()))
}

pub(super) fn js_body(src: &[u8], body: Node<'_>) -> Vec<Stmt> {
    // `x => expr` has an expression for a body and returns its value.
    if body.kind() != "statement_block" {
        return ast_expr(src, body, PACKAGE_AST)
            .map(|expr| vec![Stmt::Return(Some(expr))])
            .unwrap_or_else(|| vec![refused_stmt(body.kind())]);
    }
    let mut statements = js_block(src, body, PACKAGE_AST);
    let constructor = body.parent().is_some_and(|parent| {
        parent.kind() == "method_definition"
            && parent
                .child_by_field_name("name")
                .is_some_and(|name| node_txt(src, name).trim() == "constructor")
    });
    let mut cursor = body.walk();
    let empty_block = body
        .named_children(&mut cursor)
        .all(|child| matches!(child.kind(), "comment" | "empty_statement"));
    // Only a genuinely empty source block is a Unit definition. Do not turn
    // discarded unsupported syntax into a return, or preempt constructors.
    if empty_block && !constructor && statements.is_empty() {
        statements.push(Stmt::Return(None));
    }
    statements
}

/// The statements of one block of a JavaScript function. A comment between
/// statements is skipped. Every other statement is lowered on its own, so a
/// statement the front would drop stays as a refusal.
fn js_block(src: &[u8], block: Node<'_>, shape: AstShape) -> Vec<Stmt> {
    let mut locals = HashSet::new();
    let mut cursor = block.walk();
    let mut statements = Vec::new();
    for child in block.named_children(&mut cursor) {
        if matches!(child.kind(), "comment" | "empty_statement") {
            continue;
        }
        statements.push(js_statement(src, child, &mut locals, shape));
    }
    statements
}

fn js_statement(
    src: &[u8],
    statement: Node<'_>,
    locals: &mut HashSet<String>,
    shape: AstShape,
) -> Stmt {
    // `if` and `while` are lowered here: the shared lowering would also read a
    // block nested in the body of an `if` as its `else`.
    match statement.kind() {
        "if_statement" => {
            let condition = js_condition(src, statement, shape);
            let then_body = js_branch(
                src,
                statement.child_by_field_name("consequence"),
                locals,
                shape,
            );
            let else_body = js_branch(
                src,
                statement.child_by_field_name("alternative"),
                locals,
                shape,
            );
            Stmt::If {
                cond: condition,
                then_body,
                else_body,
            }
        }
        "while_statement" => Stmt::Loop {
            kind: crate::core_ir::LoopKind::While,
            cond: Some(js_condition(src, statement, shape)),
            body: js_branch(src, statement.child_by_field_name("body"), locals, shape),
        },
        // A bare block keeps its statements, each lowered on its own.
        "statement_block" => Stmt::Expr(Expr::Block {
            body: js_block(src, statement, shape),
            result: None,
        }),
        // Two declarators would lower as one. The other, and what its
        // initializer does, would be lost.
        "lexical_declaration" | "variable_declaration" if declarators(statement) > 1 => {
            refused_stmt(statement.kind())
        }
        _ => match ast_stmt(src, statement, shape, locals) {
            // `return value` must not become `return` when the front cannot
            // lower the value.
            Some(Stmt::Return(None)) if returns_a_value(statement) => {
                refused_stmt("return_statement")
            }
            Some(stmt) if is_unnamed_refusal(&stmt) => refused_stmt(statement.kind()),
            Some(stmt) => stmt,
            None => refused_stmt(statement.kind()),
        },
    }
}

/// Whether a `return` statement has a value. A comment is not one.
fn returns_a_value(statement: Node<'_>) -> bool {
    let mut cursor = statement.walk();
    statement
        .named_children(&mut cursor)
        .any(|child| !child.is_extra())
}

/// How many variables a declaration declares.
fn declarators(statement: Node<'_>) -> usize {
    let mut cursor = statement.walk();
    statement
        .named_children(&mut cursor)
        .filter(|child| child.kind() == "variable_declarator")
        .count()
}

/// Whether a statement is the refusal the shared lowering writes, which names
/// no statement.
fn is_unnamed_refusal(stmt: &Stmt) -> bool {
    matches!(stmt, Stmt::Expr(Expr::Call { callee, args })
        if args.is_empty()
            && matches!(callee.as_ref(), Expr::Ident(name) if name == crate::core_ir::UNSUPPORTED_DEFINED_BODY))
}

fn js_condition(src: &[u8], statement: Node<'_>, shape: AstShape) -> Expr {
    statement
        .child_by_field_name("condition")
        .and_then(|condition| ast_expr(src, condition, shape))
        .unwrap_or_else(|| refused_expr("a condition"))
}

/// The statements of one branch of an `if` or of a `while` body.
fn js_branch(
    src: &[u8],
    branch: Option<Node<'_>>,
    locals: &mut HashSet<String>,
    shape: AstShape,
) -> Vec<Stmt> {
    let Some(mut branch) = branch else {
        return Vec::new();
    };
    if branch.kind() == "else_clause" {
        branch = last_named(branch).unwrap_or(branch);
    }
    // `if (condition);` and `while (condition);` have an empty branch.
    if branch.kind() == "empty_statement" {
        return Vec::new();
    }
    if branch.kind() == "statement_block" {
        js_block(src, branch, shape)
    } else {
        vec![js_statement(src, branch, locals, shape)]
    }
}

#[cfg(test)]
mod empty_definition_tests {
    use super::*;
    fn parse(source: &str) -> Vec<Decl> {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_javascript::LANGUAGE.into())
            .unwrap();
        let tree = parser.parse(source, None).unwrap();
        assert!(!tree.root_node().has_error());
        extract_js_with_classes(source.as_bytes(), tree.root_node()).unwrap()
    }
    #[test]
    fn empty_functions_arrows_and_methods_are_definitions_not_externs() {
        for source in [
            "function main(){}",
            "const main=()=>{}",
            "const main=function(){}",
            "function main(){/* empty */;}",
        ] {
            let decls = parse(source);
            assert!(decls.iter().any(|decl| matches!(decl, Decl::Function{name,body,..} if name=="main" && matches!(body.as_slice(),[Stmt::Return(None)]))), "{source}: {decls:?}");
        }
        let decls = parse("class Row{constructor(){} empty(){}}");
        let Decl::Class { methods, .. } = &decls[0] else {
            panic!("class")
        };
        assert!(methods.iter().any(|decl| matches!(decl,Decl::Function{name,body,..} if name=="constructor" && body.is_empty())));
        assert!(methods.iter().any(|decl| matches!(decl,Decl::Function{name,body,..} if name=="empty" && matches!(body.as_slice(),[Stmt::Return(None)]))));
    }

    #[test]
    fn a_raw_line_break_in_a_template_is_a_line_feed() {
        let decls = parse("exports.lines = () => `a\r\nb\rc`;");
        let function = decls
            .iter()
            .find(|decl| matches!(decl, Decl::Function { name, .. } if name == "lines"))
            .expect("lines");
        assert!(
            matches!(
                function,
                Decl::Function { body, .. }
                    if matches!(body.as_slice(), [Stmt::Return(Some(Expr::StringLit(text)))] if text == "a\nb\nc")
            ),
            "{function:?}"
        );
    }

    fn returned_expression(name: &str, decls: &[Decl]) -> Expr {
        let Some(Decl::Function { body, .. }) = decls
            .iter()
            .find(|decl| matches!(decl, Decl::Function { name: found, .. } if found == name))
        else {
            panic!("{name}: {decls:?}")
        };
        let [Stmt::Return(Some(expr))] = body.as_slice() else {
            panic!("{name}: {body:?}")
        };
        expr.clone()
    }

    #[test]
    fn a_template_escape_is_decoded_and_an_unknown_one_is_refused() {
        let decls = parse("exports.esc = () => `a\\nb\\tc`; exports.other = () => `a\\u0041`;");
        assert_eq!(
            returned_expression("esc", &decls),
            Expr::StringLit("a\nb\tc".to_string())
        );
        assert!(
            matches!(
                returned_expression("other", &decls),
                Expr::Ident(ref name) if name.starts_with("#unsupported-syntax:")
            ),
            "{decls:?}"
        );
    }

    #[test]
    fn commonjs_exports_and_expression_arrows_lower_to_functions() {
        let decls =
            parse("module.exports.twice = n => n * 2;\nexports.title = (n) => `Dr ${n}`;\n");
        let function = |name: &str| {
            decls
                .iter()
                .find(|decl| matches!(decl, Decl::Function { name: found, .. } if found == name))
                .unwrap_or_else(|| panic!("{name}: {decls:?}"))
        };
        assert!(matches!(
            function("twice"),
            Decl::Function { params, ret, body, .. }
                if params == &[("n".to_string(), Typ::Named("Any".into()))]
                    && *ret == Typ::Int
                    && matches!(body.as_slice(), [Stmt::Return(Some(Expr::Binary { op, .. }))] if op == "*")
        ));
        assert!(matches!(
            function("title"),
            Decl::Function { params, ret, body, .. }
                if params == &[("n".to_string(), Typ::String)]
                    && *ret == Typ::String
                    && matches!(
                        body.as_slice(),
                        [Stmt::Return(Some(Expr::Binary { op, lhs, rhs, .. }))]
                            if op == "+"
                                && matches!(lhs.as_ref(), Expr::StringLit(text) if text == "Dr ")
                                && matches!(rhs.as_ref(), Expr::Ident(name) if name == "n")
                    )
        ));
    }
}
