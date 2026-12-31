//! Kotlin integer identity is lost once Core normalizes the native carrier.
//! Check the source bindings and call signatures before that conversion.
use super::super::extract::{collect_kinds, first_named, last_named, node_txt};
use super::{int_literal, integer_magnitude, local_decl};
use crate::core_ir::{Decl, Typ};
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

struct Signature {
    params: Vec<Option<Integer>>,
    result: Option<Integer>,
}

struct Scope<'s, 'f> {
    src: &'s [u8],
    owner: Option<&'s str>,
    fields: &'f HashMap<(&'s str, &'s str), Integer>,
    functions: &'f HashMap<&'s str, Signature>,
    bindings: Vec<(&'s str, Option<Integer>)>,
    result: Option<Integer>,
}

fn annotation(src: &[u8], node: Node<'_>) -> Option<Integer> {
    Integer::named(node_txt(src, first_named(node, "user_type")?))
}

pub(super) fn check(src: &[u8], root: Node<'_>, decls: &[Decl]) -> Result<(), String> {
    let mut fields = HashMap::new();
    for decl in decls {
        if let Decl::Class {
            name,
            fields: members,
            ..
        } = decl
        {
            for (id, ty) in members {
                let ty = match ty {
                    Typ::Int => Some(Integer::Int),
                    Typ::Named(name) => Integer::named(name),
                    _ => None,
                };
                if let Some(ty) = ty {
                    fields.insert((name.as_str(), id.as_str()), ty);
                }
            }
        }
    }
    let mut functions = HashMap::new();
    let mut nodes = Vec::new();
    collect_kinds(root, &["function_declaration"], &mut nodes);
    let mut bodies = Vec::new();
    for fun in nodes {
        let Some(name) = fun.child_by_field_name("name") else {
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
                    bindings.push((node_txt(src, id), annotation(src, param)));
                }
            }
        }
        let result = annotation(src, fun);
        functions.insert(
            node_txt(src, name),
            Signature {
                params: bindings.iter().map(|(_, ty)| *ty).collect(),
                result,
            },
        );
        if let Some(body) = first_named(fun, "function_body") {
            let owner = fun
                .parent()
                .filter(|p| p.kind() == "class_body")
                .and_then(|p| p.parent()?.child_by_field_name("name"))
                .map(|id| node_txt(src, id));
            bodies.push((body, bindings, result, owner));
        }
    }
    for (body, bindings, result, owner) in bodies {
        let mut scope = Scope {
            src,
            fields: &fields,
            owner,
            functions: &functions,
            bindings,
            result,
        };
        scope.visit(body, result)?;
    }
    Ok(())
}

impl Scope<'_, '_> {
    fn visit(
        &mut self,
        node: Node<'_>,
        expected: Option<Integer>,
    ) -> Result<Option<Integer>, String> {
        let src = self.src;
        let text = |n| node_txt(src, n);
        let mut cursor = node.walk();
        let actual = match node.kind() {
            "function_declaration" => None,
            "property_declaration" => {
                if let Some(var) = first_named(node, "variable_declaration")
                    && let Some(id) = first_named(var, "identifier")
                    && let Some(init) = last_named(node)
                {
                    let written = annotation(src, var);
                    let inferred = self.visit(init, written)?;
                    self.bindings.push((text(id), written.or(inferred)));
                }
                None
            }
            "identifier" => {
                let id = text(node);
                match self.bindings.iter().rev().find(|(name, _)| *name == id) {
                    Some((_, ty)) => *ty,
                    None => self
                        .owner
                        .and_then(|class| self.fields.get(&(class, id)).copied()),
                }
            }
            "navigation_expression" => {
                let (Some(base), Some(id)) = (node.named_child(0), last_named(node)) else {
                    return Ok(None);
                };
                let class = if text(base) == "this" {
                    self.owner
                } else {
                    local_decl(src, node, text(base))
                        .and_then(|decl| first_named(decl, "call_expression"))
                        .and_then(|call| call.named_child(0))
                        .map(text)
                };
                class.and_then(|class| self.fields.get(&(class, text(id))).copied())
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
                let name = if callee.kind() == "navigation_expression" {
                    last_named(callee).unwrap_or(callee)
                } else {
                    callee
                };
                let function = self.functions.get(text(name));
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
