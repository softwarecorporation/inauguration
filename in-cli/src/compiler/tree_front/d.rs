//! Closed D `int` functions. Use the C grammar for the shared syntax only;
//! evaluate with D's signed 32-bit arithmetic, not C's promotion rules.
use super::extract::{integer_choice, node_txt};
use crate::core_ir::Expr;
use tree_sitter::{Node, Parser};

fn binary(a: i32, op: &str, b: i32) -> Option<i32> {
    Some(match op {
        "+" => a.wrapping_add(b),
        "-" => a.wrapping_sub(b),
        "*" => a.wrapping_mul(b),
        "%" => a.checked_rem(b)?,
        "^" => a ^ b,
        "&" => a & b,
        "|" => a | b,
        "<<" => a.checked_shl(b.try_into().ok()?)?,
        ">>" => a.checked_shr(b.try_into().ok()?)?,
        _ => return None,
    })
}

fn integer(src: &[u8], node: Node<'_>, local: Option<(&str, i32)>, depth: u8) -> Option<i32> {
    let depth = depth.checked_sub(1)?;
    let child = |field| integer(src, node.child_by_field_name(field)?, local, depth);
    match node.kind() {
        "number_literal" => {
            let text = node_txt(src, node);
            if text.len() > 1
                && text.starts_with('0')
                && !text.starts_with("0x")
                && !text.starts_with("0X")
            {
                return None;
            }
            crate::core_ir::parse_int_literal(text)?.try_into().ok()
        }
        "identifier" => local
            .filter(|(name, _)| *name == node_txt(src, node))
            .map(|(_, n)| n),
        "parenthesized_expression" if node.named_child_count() == 1 => {
            integer(src, node.named_child(0)?, local, depth)
        }
        "unary_expression" if node_txt(src, node.child_by_field_name("operator")?) == "-" => {
            Some(child("argument")?.wrapping_neg())
        }
        "binary_expression" => binary(
            child("left")?,
            node_txt(src, node.child_by_field_name("operator")?),
            child("right")?,
        ),
        _ => None,
    }
}

fn update(src: &[u8], stmt: Node<'_>, name: &str, value: i32) -> Option<i32> {
    let expr = match stmt.kind() {
        "compound_statement" if stmt.named_child_count() == 1 => stmt.named_child(0)?,
        _ => stmt,
    };
    if expr.kind() != "expression_statement" {
        return None;
    }
    let expr = expr.named_child(0)?;
    let op = node_txt(src, expr.child_by_field_name("operator")?);
    match expr.kind() {
        "update_expression" if node_txt(src, expr.child_by_field_name("argument")?) == name => {
            binary(value, op.strip_suffix(['+', '-'])?, 1)
        }
        "assignment_expression" if node_txt(src, expr.child_by_field_name("left")?) == name => {
            let rhs = integer(
                src,
                expr.child_by_field_name("right")?,
                Some((name, value)),
                64,
            )?;
            if op == "=" {
                Some(rhs)
            } else {
                binary(value, op.strip_suffix('=')?, rhs)
            }
        }
        _ => None,
    }
}

pub(super) fn integer_return(source: &str) -> Option<Expr> {
    let src = source.as_bytes();
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_c::LANGUAGE.into()).ok()?;
    let tree = parser.parse(src, None)?;
    let root = tree.root_node();
    if root.has_error() || root.named_child_count() != 1 {
        return None;
    }
    let body = root.named_child(0)?.child_by_field_name("body")?;
    let mut cursor = body.walk();
    let mut statements = body.named_children(&mut cursor).filter(|n| !n.is_extra());
    let first = statements.next()?;
    let (ret, local) = if first.kind() == "declaration" {
        if first.named_child_count() != 2
            || node_txt(src, first.child_by_field_name("type")?) != "int"
        {
            return None;
        }
        let decl = first.child_by_field_name("declarator")?;
        let id = decl.child_by_field_name("declarator")?;
        if id.kind() != "identifier" {
            return None;
        }
        let name = node_txt(src, id);
        let mut value = integer(src, decl.child_by_field_name("value")?, None, 64)?;
        loop {
            let stmt = statements.next()?;
            if stmt.kind() == "return_statement" {
                break (stmt, Some((name, value)));
            }
            if stmt.kind() != "if_statement" {
                value = update(src, stmt, name, value)?;
                continue;
            }
            let cond = stmt.child_by_field_name("condition")?.named_child(0)?;
            let operand = |field| {
                integer(
                    src,
                    cond.child_by_field_name(field)?,
                    Some((name, value)),
                    64,
                )
            };
            let (a, b) = (operand("left")?, operand("right")?);
            let taken = match node_txt(src, cond.child_by_field_name("operator")?) {
                "<" => a < b,
                ">" => a > b,
                "<=" => a <= b,
                ">=" => a >= b,
                "==" => a == b,
                "!=" => a != b,
                _ => return None,
            };
            let yes = update(src, stmt.child_by_field_name("consequence")?, name, value)?;
            let no = match stmt.child_by_field_name("alternative") {
                Some(other) => update(src, other.named_child(0)?, name, value)?,
                None => value,
            };
            value = if taken { yes } else { no };
        }
    } else {
        (first, None)
    };
    if ret.kind() != "return_statement"
        || statements.next().is_some()
        || ret.named_child_count() != 1
    {
        return None;
    }
    let expr = ret.named_child(0)?;
    if expr.kind() == "conditional_expression" {
        return integer_choice(src, expr);
    }
    Some(Expr::IntLit(integer(src, expr, local, 64)?.into()))
}
