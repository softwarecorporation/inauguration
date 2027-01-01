//! Fixed-format integer programs. A LINKAGE argument can be passed by value
//! in Core IR only because the accepted subprograms never write through it.
use super::integer_functions::checked_integer_functions;
use crate::core_ir::{Decl, Expr, Stmt, Typ};
use std::collections::HashSet;

fn name(s: &str) -> Option<&str> {
    (s.as_bytes().first()?.is_ascii_alphabetic() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then_some(s)
}

fn atom(s: &str) -> Option<Expr> {
    if let Ok(n) = s.parse::<i32>() {
        return Some(Expr::IntLit(n.into()));
    }
    Some(Expr::Ident(name(s)?.into()))
}

pub(super) fn programs(source: &str) -> Option<Vec<Decl>> {
    let source = source.to_ascii_lowercase();
    let lines = source
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            if line.len() > 72 {
                return None;
            }
            line.strip_prefix("       ")?.trim().strip_suffix('.')
        })
        .collect::<Option<Vec<_>>>()?;
    let mut lines = lines.into_iter().peekable();
    let mut functions = Vec::new();
    while lines.peek().is_some() {
        lines.next_if_eq(&"identification division")?;
        let program = name(lines.next()?.strip_prefix("program-id. ")?)?;
        let mut fields = HashSet::new();
        let mut params = Vec::new();
        if lines.next_if_eq(&"data division").is_some() {
            let linkage = match lines.next()? {
                "working-storage section" => false,
                "linkage section" => true,
                _ => return None,
            };
            while lines.peek()?.starts_with("01 ") {
                let field = name(
                    lines
                        .next()?
                        .strip_prefix("01 ")?
                        .strip_suffix(" pic s9(9) comp-5")?,
                )?;
                if linkage {
                    if !params.is_empty() {
                        return None;
                    }
                    params.push((field.to_string(), Typ::Int));
                } else if !fields.insert(field) {
                    return None;
                }
            }
        }
        let procedure = lines.next()?;
        if let [(param, _)] = params.as_slice() {
            if procedure.strip_prefix("procedure division using ")? != param {
                return None;
            }
        } else if procedure != "procedure division" {
            return None;
        }
        let mut body = Vec::new();
        while lines.next_if_eq(&"goback").is_none() {
            let words: Vec<_> = lines.next()?.split_whitespace().collect();
            let (target, value) = match words.as_slice() {
                ["move", src, "to", dest] => (*dest, atom(src)?),
                ["compute", dest, "=", lhs, op @ ("+" | "-" | "*"), rhs] => (
                    *dest,
                    Expr::Binary {
                        op: (*op).into(),
                        lhs: Box::new(atom(lhs)?),
                        rhs: Box::new(atom(rhs)?),
                    },
                ),
                ["call", literal, mode, field] => {
                    let callee = name(literal.strip_prefix('"')?.strip_suffix('"')?)?;
                    let (dest, args) = match *mode {
                        "using" if fields.contains(field) => ("return-code", vec![atom(field)?]),
                        "returning" => (*field, vec![]),
                        _ => return None,
                    };
                    (
                        dest,
                        Expr::Call {
                            callee: Box::new(Expr::Ident(callee.into())),
                            args,
                        },
                    )
                }
                _ => return None,
            };
            body.push(if target == "return-code" {
                Stmt::Return(Some(value))
            } else if fields.contains(target) {
                Stmt::Let(target.into(), Some(Typ::Int), value)
            } else {
                return None;
            });
        }
        if lines.next()?.strip_prefix("end program ")? != program {
            return None;
        }
        functions.push(Decl::Function {
            name: program.into(),
            params,
            ret: Typ::Int,
            body,
            type_params: vec![],
        });
    }
    // A COBOL compilation unit places the caller before its subprograms.
    functions.reverse();
    checked_integer_functions(functions)
}
