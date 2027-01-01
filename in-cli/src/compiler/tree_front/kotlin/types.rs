//! Kotlin integer identity is lost once Core normalizes the native carrier.
//! Check the source bindings and call signatures before that conversion.
use super::super::extract::{collect_kinds, first_named, last_named, node_txt};
use super::{int_literal, integer_magnitude, ungroup};
use crate::core_ir::Typ;
use std::collections::HashMap;
use tree_sitter::Node;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Integer {
    Byte,
    Short,
    Int,
    Long,
}

impl Integer {
    fn named(name: &str) -> Option<Self> {
        match name {
            "Byte" => Some(Self::Byte),
            "Short" => Some(Self::Short),
            "Int" => Some(Self::Int),
            "Long" => Some(Self::Long),
            _ => None,
        }
    }

    // Only a literal can take its type from context. A binding or a sum
    // already has a type, even if its value is known at compile time.
    fn literal(raw: &str, negative: bool, expected: Option<Self>) -> Self {
        let Some(n) = int_literal(raw, negative) else {
            return Self::Long;
        };
        match expected {
            Some(Self::Byte) if i8::try_from(n).is_ok() => Self::Byte,
            Some(Self::Short) if i16::try_from(n).is_ok() => Self::Short,
            Some(Self::Long) => Self::Long,
            _ => Self::Int,
        }
    }
}

pub(super) fn field_literal(raw: &str, written: Option<&str>) -> Result<(Typ, i64), String> {
    let value = integer_magnitude(raw.strip_suffix('L').unwrap_or(raw))
        .ok_or("invalid Kotlin integer field initializer")?;
    let expected = written.and_then(Integer::named);
    let actual = Integer::literal(raw, false, expected);
    if let Some(name) = written
        && expected != Some(actual)
    {
        return Err(format!("invalid Kotlin {name} field initializer"));
    }
    let ty = match actual {
        Integer::Int => Typ::Int,
        Integer::Long => Typ::Named("Long".into()),
        Integer::Byte => Typ::Named("Byte".into()),
        Integer::Short => Typ::Named("Short".into()),
    };
    Ok((ty, value))
}

pub(super) struct Prefix {
    pub at: usize,
    pub declaration: usize,
    pub implicit_receiver: bool,
}

struct Signature {
    scoped: Option<usize>,
    method: bool,
    params: Vec<Option<Integer>>,
    result: Option<Integer>,
}

struct Binding<'s> {
    name: &'s str,
    integer: Option<Integer>,
    class: Option<usize>,
}

#[derive(Default)]
struct Symbols<'s> {
    classes: HashMap<(usize, &'s str), usize>,
    fields: HashMap<(usize, &'s str), Integer>,
    functions: HashMap<(usize, &'s str), Signature>,
}

impl Symbols<'_> {
    fn class(&self, src: &[u8], name: Node<'_>) -> Option<usize> {
        let id = node_txt(src, name);
        std::iter::successors(name.parent(), |n| n.parent())
            .find_map(|scope| self.classes.get(&(scope.id(), id)).copied())
    }
}

struct Scope<'s, 'f> {
    src: &'s [u8],
    prefixes: &'f mut Vec<Prefix>,
    symbols: &'f Symbols<'s>,
    owner: Option<usize>,
    bindings: Vec<Binding<'s>>,
    result: Option<Integer>,
}

fn annotation(src: &[u8], node: Node<'_>) -> Option<Integer> {
    Integer::named(node_txt(src, first_named(node, "user_type")?))
}

pub(super) fn check(src: &[u8], root: Node<'_>) -> Result<Vec<Prefix>, String> {
    let mut prefixes = Vec::new();
    let mut symbols = Symbols::default();
    let mut local_classes = HashMap::new();
    let mut nodes = Vec::new();
    collect_kinds(root, &["class_declaration"], &mut nodes);
    for class in nodes.drain(..) {
        let (Some(name), Some(body)) = (
            class.child_by_field_name("name"),
            first_named(class, "class_body"),
        ) else {
            continue;
        };
        let parent = class.parent().ok_or("missing Kotlin class scope")?;
        if parent.kind() == "block" {
            local_classes.insert(body.id(), name.start_byte());
            prefixes.push(Prefix {
                at: name.start_byte(),
                declaration: name.start_byte(),
                implicit_receiver: false,
            });
        }
        if symbols
            .classes
            .insert((parent.id(), node_txt(src, name)), body.id())
            .is_some()
        {
            return Err(format!("duplicate Kotlin class: {}", node_txt(src, name)));
        }
        let mut cursor = body.walk();
        for prop in body
            .named_children(&mut cursor)
            .filter(|n| n.kind() == "property_declaration")
        {
            let Some(var) = first_named(prop, "variable_declaration") else {
                continue;
            };
            let Some(id) = first_named(var, "identifier") else {
                continue;
            };
            // Check explicit widths even when no use requires a Core layout.
            let written = annotation(src, var);
            let literal = first_named(prop, "number_literal").map(|n| node_txt(src, n));
            if let (Some(expected), Some(raw)) = (written, literal)
                && Integer::literal(raw, false, written) != expected
            {
                return Err(format!("invalid Kotlin {expected:?} field initializer"));
            }
            if let Some(ty) =
                written.or_else(|| literal.map(|raw| Integer::literal(raw, false, None)))
            {
                symbols.fields.insert((body.id(), node_txt(src, id)), ty);
            }
        }
    }
    if !local_classes.is_empty() {
        collect_kinds(root, &["user_type", "call_expression"], &mut nodes);
        for node in nodes.drain(..) {
            let name = if node.kind() == "call_expression" {
                node.named_child(0).ok_or("missing Kotlin callee")?
            } else {
                node
            };
            if let Some(class) = symbols.class(src, name)
                && let Some(&declaration) = local_classes.get(&class)
            {
                prefixes.push(Prefix {
                    at: name.start_byte(),
                    declaration,
                    implicit_receiver: false,
                });
            }
        }
    }
    collect_kinds(root, &["function_declaration"], &mut nodes);
    let mut bodies = Vec::new();
    for fun in nodes {
        let (Some(name), Some(parent)) = (fun.child_by_field_name("name"), fun.parent()) else {
            continue;
        };
        let mut bindings = Vec::new();
        if let Some(args) = first_named(fun, "function_value_parameters") {
            let mut cursor = args.walk();
            for param in args
                .named_children(&mut cursor)
                .filter(|n| n.kind() == "parameter")
            {
                if let Some(id) = first_named(param, "identifier") {
                    bindings.push(Binding {
                        name: node_txt(src, id),
                        integer: annotation(src, param),
                        class: first_named(param, "user_type")
                            .and_then(|ty| symbols.class(src, ty)),
                    });
                }
            }
        }
        let result = annotation(src, fun);
        let method = parent.kind() == "class_body";
        let scoped = (method || parent.kind() == "block").then_some(name.start_byte());
        if let Some(declaration) = scoped {
            prefixes.push(Prefix {
                at: declaration,
                declaration,
                implicit_receiver: false,
            });
        }
        if symbols
            .functions
            .insert(
                (parent.id(), node_txt(src, name)),
                Signature {
                    scoped,
                    method,
                    params: bindings.iter().map(|b| b.integer).collect(),
                    result,
                },
            )
            .is_some()
        {
            return Err(format!(
                "ambiguous Kotlin function: {}",
                node_txt(src, name)
            ));
        }
        if let Some(body) = first_named(fun, "function_body") {
            let owner = std::iter::successors(Some(parent), |n| n.parent())
                .find(|n| n.kind() == "class_body")
                .map(|n| n.id());
            bodies.push((body, bindings, result, owner));
        }
    }
    for (body, bindings, result, owner) in bodies {
        let mut scope = Scope {
            src,
            prefixes: &mut prefixes,
            symbols: &symbols,
            owner,
            bindings,
            result,
        };
        scope.visit(body, result)?;
    }
    Ok(prefixes)
}

impl Scope<'_, '_> {
    fn receiver(&self, node: Node<'_>) -> Option<usize> {
        let node = ungroup(node);
        let name = node_txt(self.src, node);
        if name == "this" {
            return self.owner;
        }
        if node.kind() == "call_expression" {
            return self.symbols.class(self.src, node.named_child(0)?);
        }
        self.bindings.iter().rev().find(|b| b.name == name)?.class
    }

    fn visit(
        &mut self,
        node: Node<'_>,
        expected: Option<Integer>,
    ) -> Result<Option<Integer>, String> {
        let src = self.src;
        let text = |n| node_txt(src, n);
        let mut cursor = node.walk();
        let actual = match node.kind() {
            "function_declaration" | "class_declaration" => None,
            "property_declaration" => {
                if let Some(var) = first_named(node, "variable_declaration")
                    && let Some(id) = first_named(var, "identifier")
                    && let Some(init) = last_named(node)
                {
                    let written = annotation(src, var);
                    let inferred = self.visit(init, written)?;
                    let class = first_named(var, "user_type")
                        .and_then(|ty| self.symbols.class(src, ty))
                        .or_else(|| self.receiver(init));
                    self.bindings.push(Binding {
                        name: text(id),
                        integer: written.or(inferred),
                        class,
                    });
                }
                None
            }
            "identifier" => {
                let id = text(node);
                match self.bindings.iter().rev().find(|b| b.name == id) {
                    Some(b) => b.integer,
                    None => self
                        .owner
                        .and_then(|owner| self.symbols.fields.get(&(owner, id)).copied()),
                }
            }
            "navigation_expression" => {
                let (Some(base), Some(id)) = (node.named_child(0), last_named(node)) else {
                    return Ok(None);
                };
                self.receiver(base)
                    .and_then(|owner| self.symbols.fields.get(&(owner, text(id))).copied())
            }
            "number_literal" => Some(Integer::literal(text(node), false, expected)),
            "unary_expression" => {
                let Some(arg) = node.child_by_field_name("argument") else {
                    return Ok(None);
                };
                let op = node.child_by_field_name("operator").map(text);
                if arg.kind() == "number_literal" && matches!(op, Some("-" | "+")) {
                    Some(Integer::literal(text(arg), op == Some("-"), expected))
                } else {
                    self.visit(arg, None)?.map(|ty| match ty {
                        Integer::Byte | Integer::Short if matches!(op, Some("-" | "+")) => {
                            Integer::Int
                        }
                        _ => ty,
                    })
                }
            }
            "binary_expression" | "assignment" => {
                let (Some(left), Some(right)) = (
                    node.child_by_field_name("left"),
                    node.child_by_field_name("right"),
                ) else {
                    return Ok(None);
                };
                let op = node.child_by_field_name("operator").map(text);
                let lhs = self.visit(left, None)?;
                let rhs = self.visit(right, if op == Some("=") { lhs } else { None })?;
                match (op, lhs, rhs) {
                    (Some("+" | "-" | "*" | "/" | "%"), Some(a), Some(b)) => {
                        Some(if a == Integer::Long || b == Integer::Long {
                            Integer::Long
                        } else {
                            Integer::Int
                        })
                    }
                    _ => None,
                }
            }
            "call_expression" => {
                let Some(callee) = node.named_child(0) else {
                    return Ok(None);
                };
                let functions = &self.symbols.functions;
                let function = if callee.kind() == "navigation_expression" {
                    callee
                        .named_child(0)
                        .and_then(|base| self.receiver(base))
                        .and_then(|owner| functions.get(&(owner, text(last_named(callee)?))))
                } else {
                    std::iter::successors(node.parent(), |n| n.parent())
                        .find_map(|scope| functions.get(&(scope.id(), text(callee))))
                };
                if let Some(f) = function
                    && let Some(declaration) = f.scoped
                {
                    let qualified = callee.kind() == "navigation_expression";
                    let name = if qualified {
                        last_named(callee).ok_or("missing Kotlin method")?
                    } else {
                        callee
                    };
                    self.prefixes.push(Prefix {
                        at: name.start_byte(),
                        declaration,
                        implicit_receiver: f.method && !qualified,
                    });
                }
                if let Some(args) = first_named(node, "value_arguments") {
                    for (i, arg) in args
                        .named_children(&mut cursor)
                        .filter(|n| n.kind() == "value_argument")
                        .enumerate()
                    {
                        let parameter = function.and_then(|f| f.params.get(i).copied().flatten());
                        self.visit(arg, parameter)?;
                    }
                }
                function.and_then(|f| f.result)
            }
            "return_expression"
            | "function_body"
            | "parenthesized_expression"
            | "value_argument" => {
                let Some(value) = last_named(node) else {
                    return Ok(None);
                };
                return self.visit(
                    value,
                    if node.kind() == "return_expression" {
                        self.result
                    } else {
                        expected
                    },
                );
            }
            _ => {
                let saved = self.bindings.len();
                for child in node.named_children(&mut cursor) {
                    self.visit(child, None)?;
                }
                self.bindings.truncate(saved);
                None
            }
        };
        if let (Some(want), Some(got)) = (expected, actual)
            && want != got
        {
            return Err(format!(
                "Kotlin type mismatch: expected {want:?}, got {got:?}"
            ));
        }
        Ok(actual)
    }
}

#[cfg(test)]
mod tests {
    fn check(source: &str) -> Result<(), String> {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_kotlin_ng::LANGUAGE.into())
            .unwrap();
        let tree = parser.parse(source, None).unwrap();
        super::check(source.as_bytes(), tree.root_node()).map(|_| ())
    }

    #[test]
    fn calls_use_their_lexical_scope_or_receiver() {
        let top = "fun pick(n: Int): Int { return n }";
        let class = "class Box { var value = 2; fun pick(n: Long): Long { return n } }";
        for other in [
            class,
            "fun other(): Long { fun pick(n: Long): Long { return n }; return pick(2L) }",
        ] {
            check(&format!(
                "{top}\n{other}\nfun answer(): Int {{ val n = 42; return pick(n) }}"
            ))
            .unwrap();
        }
        let source = format!(
            "{top}\n{class}\nfun answer(): Long {{ val b = Box(); val n = 42; return b.pick(n) }}"
        );
        assert_eq!(
            check(&source).unwrap_err(),
            "Kotlin type mismatch: expected Long, got Int"
        );
    }

    #[test]
    fn field_width_follows_parameters_and_aliases() {
        for ty in ["Byte", "Short"] {
            for ret in [ty, "Int"] {
                for body in [
                    format!(
                        "fun read(b: Box): {ret} {{ return b.value }}\nfun answer(): {ret} {{ val b = Box(); return read(b) }}"
                    ),
                    format!("fun answer(): {ret} {{ val b = Box(); val c = b; return c.value }}"),
                ] {
                    let source = format!("class Box {{ var value: {ty} = 2 }}\n{body}");
                    if ret == ty {
                        check(&source).unwrap();
                    } else {
                        assert_eq!(
                            check(&source).unwrap_err(),
                            format!("Kotlin type mismatch: expected Int, got {ty}")
                        );
                    }
                }
            }
        }
    }
}
