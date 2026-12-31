//! Straight-line integer lowering and closed-call checks shared across fronts.
use crate::core_ir::{Decl, Expr, Stmt, Typ};
use crate::parser_registry::ParserId;
use std::collections::{HashMap, HashSet};

fn identifier(text: &str) -> Option<&str> {
    let text = text.trim();
    (text.as_bytes().first()?.is_ascii_alphabetic()
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    .then_some(text)
}

pub(super) fn lower(id: ParserId, name: &str, source: &str, previous: &[Decl]) -> Option<Decl> {
    // The self-host front models split_once with a text delimiter.
    let (head, block) = source.trim().split_once("{")?;
    let (prefix, params) = head.trim().split_once("(")?;
    let (params, suffix) = params.split_once(")")?;
    let block = match id {
        ParserId::D if prefix.strip_prefix("int ")?.trim() == name && suffix.is_empty() => {
            block.strip_suffix('}')?
        }
        ParserId::Odin
            if prefix.strip_suffix(":: proc")?.trim() == name && suffix.trim() == "-> int" =>
        {
            block.strip_suffix('}')?
        }
        ParserId::Hare
            if prefix.strip_prefix("fn ")?.trim() == name && suffix.trim() == "int =" =>
        {
            block.strip_suffix("};")?
        }
        _ => return None,
    };
    let param = if params.trim().is_empty() {
        None
    } else {
        let arg = if id == ParserId::D {
            params.trim().strip_prefix("int ")?
        } else {
            params.trim().strip_suffix(": int")?
        };
        Some(identifier(arg)?)
    };
    let block = if id == ParserId::Odin {
        block.trim().trim_end_matches(';')
    } else {
        block.trim().strip_suffix(';')?
    };
    let lines: Vec<_> = block.split(';').map(str::trim).collect();
    statements(id, name, param.as_slice(), &lines, previous)
}

// The simple Fortran and VB fronts are case-insensitive. Accept whole units only,
// with explicit integer signatures and no statements outside the functions.
pub(super) fn line_functions(id: ParserId, source: &str) -> Option<Vec<Decl>> {
    let vb = id == ParserId::VbNet;
    let source = source.to_ascii_lowercase();
    let mut lines = source
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .peekable();
    if vb {
        identifier(lines.next()?.strip_prefix("module ")?)?;
    }
    let mut decls = Vec::new();
    while let Some(header) = lines.next() {
        if vb && header == "end module" {
            if lines.next().is_some() {
                return None;
            }
            break;
        }
        let signature = if vb {
            header
                .strip_prefix("function ")?
                .strip_suffix(" as integer")?
        } else {
            header.strip_prefix("integer function ")?
        };
        let (name, args) = signature.strip_suffix(')')?.split_once("(")?;
        let name = identifier(name)?;
        let param = if args.trim().is_empty() {
            None
        } else if vb {
            Some(identifier(args.strip_suffix(" as integer")?)?)
        } else {
            Some(identifier(args)?)
        };
        let mut declared = HashSet::new();
        let mut block = Vec::new();
        loop {
            let line = lines.next()?;
            if (vb && line == "end function")
                || (!vb && line.strip_prefix("end function ") == Some(name))
            {
                break;
            }
            if !vb && let Some(vars) = line.strip_prefix("integer :: ") {
                if !block.is_empty() {
                    return None;
                }
                for var in vars.split(',') {
                    if !declared.insert(identifier(var)?) {
                        return None;
                    }
                }
                continue;
            }
            if !vb {
                let lhs = identifier(line.split_once("=")?.0)?;
                if lhs != name && !declared.contains(lhs) {
                    return None;
                }
            }
            block.push(line);
        }
        if !vb && param.is_some_and(|p| !declared.contains(p)) {
            return None;
        }
        decls.push(statements(id, name, param.as_slice(), &block, &decls)?);
    }
    if decls.is_empty() || (vb && !source.trim().ends_with("end module")) {
        return None;
    }
    checked_integer_functions(decls)
}

fn statements(
    id: ParserId,
    name: &str,
    params: &[&str],
    lines: &[&str],
    previous: &[Decl],
) -> Option<Decl> {
    let mut names: HashSet<_> = params.iter().copied().collect();
    let mut body = Vec::new();
    if lines.is_empty() {
        return None;
    }
    for (index, &line) in lines.iter().enumerate() {
        let atom = |s: &str| {
            let s = s.trim();
            if names.contains(s) {
                return Some(Expr::Ident(s.into()));
            }
            if !s.bytes().all(|b| b.is_ascii_digit()) || (s.len() > 1 && s.starts_with('0')) {
                return None;
            }
            Some(Expr::IntLit(s.parse::<i32>().ok()?.into()))
        };
        let expression = |s: &str| {
            let s = s.trim();
            // A closed Hare constant takes its int width from the destination.
            if id == ParserId::Hare
                && let Some(Expr::IntLit(n)) = super::extract::integer_arithmetic(s)
            {
                return Some(Expr::IntLit(i32::try_from(n).ok()?.into()));
            }
            if let Some((callee, arg)) = s.strip_suffix(')').and_then(|s| s.split_once("(")) {
                let callee = identifier(callee)?;
                let args = if arg.trim().is_empty() {
                    vec![]
                } else {
                    vec![atom(arg)?]
                };
                if names.contains(callee) || !previous.iter().any(|d| matches!(d,
                    Decl::Function { name, params, ret: Typ::Int, .. } if name == callee && params.len() == args.len()
                )) { return None; }
                return Some(Expr::Call {
                    callee: Box::new(Expr::Ident(callee.into())),
                    args,
                });
            }
            let Some(pos) = s.find(['+', '-', '*']) else {
                return atom(s);
            };
            let value = Expr::Binary {
                op: s[pos..=pos].into(),
                lhs: Box::new(atom(&s[..pos])?),
                rhs: Box::new(atom(&s[pos + 1..])?),
            };
            if matches!(id, ParserId::D | ParserId::Hare) {
                crate::core_ir::integer_cast_expr(value, "int-cast-i32")
            } else {
                Some(value)
            }
        };
        if index + 1 == lines.len() {
            let result = if id == ParserId::Fortran {
                let (lhs, rhs) = line.split_once("=")?;
                if lhs.trim() != name {
                    return None;
                }
                rhs
            } else {
                line.strip_prefix("return ")?
            };
            let value = expression(result)?;
            // Keep the existing closed-expression path for standalone returns.
            if matches!(id, ParserId::D | ParserId::Odin)
                && body.is_empty()
                && params.is_empty()
                && !matches!(value, Expr::Call { .. })
            {
                return None;
            }
            body.push(Stmt::Return(Some(value)));
        } else {
            let (var, init) = match id {
                ParserId::D => line.strip_prefix("int ")?.split_once("=")?,
                ParserId::Hare => line.strip_prefix("let ")?.split_once(": int =")?,
                ParserId::Odin => line.split_once(":=")?,
                ParserId::VbNet => line.strip_prefix("dim ")?.split_once(" as integer =")?,
                ParserId::Fortran => line.split_once("=")?,
                _ => return None,
            };
            let var = identifier(var)?;
            let value = expression(init)?;
            if !names.insert(var) {
                return None;
            }
            body.push(Stmt::Let(var.into(), Some(Typ::Int), value));
        }
    }
    Some(Decl::Function {
        name: name.into(),
        params: params.iter().map(|&p| (p.into(), Typ::Int)).collect(),
        ret: Typ::Int,
        body,
        type_params: vec![],
    })
}

// On fronts where an out-of-range result would round, trap or promote, require
// a closed proof for the new integer bindings. Leave other bodies alone.
pub(super) fn check_bindings(id: ParserId, decls: Vec<Decl>) -> Result<Vec<Decl>, String> {
    let needs_check = decls.iter().any(|d| {
        let Decl::Function { params, body, .. } = d else {
            return false;
        };
        params.iter().any(|(_, ty)| *ty == Typ::Int)
            || body.iter().any(|stmt| {
                matches!(stmt, Stmt::Let(_, Some(Typ::Int), _))
                    || (id == ParserId::Crystal && matches!(stmt, Stmt::Let(..)))
            })
    });
    if !needs_check {
        return Ok(decls);
    }
    checked_integer_functions(decls).ok_or_else(|| {
        format!(
            "{}: cannot prove exact integer bindings and calls",
            id.as_str()
        )
    })
}

// PHP promotes overflowing integers to floats and Elixir grows them to bignums.
// Check module methods in their own scope, before any entry-point aliases.
pub(super) fn check_wide_bindings(id: ParserId, decls: &mut [Decl]) -> Result<(), String> {
    let mut needs_check = false;
    for decl in decls.iter_mut() {
        match decl {
            Decl::Class { methods, .. } => check_wide_bindings(id, methods)?,
            Decl::Function { body, .. } => {
                needs_check |= body.iter().any(|s| {
                    matches!(
                        s,
                        // The straight-line proof must refuse control flow rather
                        // than silently overlooking a nested return or update.
                        Stmt::If { .. }
                            | Stmt::Loop { .. }
                            | Stmt::Match { .. }
                            | Stmt::Try { .. }
                            | Stmt::Let(..)
                            | Stmt::Return(Some(
                                Expr::Binary { .. } | Expr::Unary { .. } | Expr::Call { .. }
                            ))
                    )
                });
            }
            _ => (),
        }
    }
    if !needs_check {
        return Ok(());
    }
    if prove_integer_functions(decls, true).is_none() {
        return Err(format!(
            "{}: cannot prove bindings and arithmetic stay in signed 64-bit integer range",
            id.as_str()
        ));
    }
    // Unary plus is an identity only after ruling out coercions. Native
    // backends have no unary plus instruction.
    crate::core_opt::map_decl_exprs_mut(decls, &mut |e| {
        if let Expr::Unary { op, expr } = e
            && op == "+"
        {
            *e = std::mem::replace(expr.as_mut(), Expr::IntLit(0));
        }
    });
    Ok(())
}

pub(super) fn checked_integer_functions(decls: Vec<Decl>) -> Option<Vec<Decl>> {
    prove_integer_functions(&decls, false)?;
    Some(decls)
}

// Check every operation at its actual arguments, keeping the calls and lets in IR.
fn prove_integer_functions(decls: &[Decl], wide: bool) -> Option<()> {
    struct Proof<'a> {
        functions: HashMap<&'a str, &'a Decl>,
        visited: HashSet<&'a str>,
        remaining: usize,
        wide: bool,
    }
    fn value(
        expr: &Expr,
        locals: &HashMap<&str, i64>,
        proof: &mut Proof<'_>,
        depth: usize,
    ) -> Option<i64> {
        if depth > 64 {
            return None;
        }
        let n = match expr {
            Expr::IntLit(n) => Some(*n),
            Expr::Ident(name) => locals.get(name.as_str()).copied(),
            Expr::Unary { op, expr } => {
                let n = value(expr, locals, proof, depth + 1)?;
                match op.as_str() {
                    "-" => n.checked_neg(),
                    "+" => Some(n),
                    _ => None,
                }
            }
            Expr::Binary { op, lhs, rhs } => {
                let a = value(lhs, locals, proof, depth + 1)?;
                let b = value(rhs, locals, proof, depth + 1)?;
                match op.as_str() {
                    "+" => a.checked_add(b),
                    "-" => a.checked_sub(b),
                    "*" => a.checked_mul(b),
                    _ => None,
                }
            }
            Expr::Call { callee, args } => {
                let Expr::Ident(name) = callee.as_ref() else {
                    return None;
                };
                if locals.contains_key(name.as_str()) {
                    return None;
                }
                let argument = match args.as_slice() {
                    [] => None,
                    [arg] => Some(value(arg, locals, proof, depth + 1)?),
                    _ => return None,
                };
                run(name, argument, proof, depth + 1)
            }
            _ => None,
        }?;
        (proof.wide || i32::try_from(n).is_ok()).then_some(n)
    }
    fn run(name: &str, argument: Option<i64>, proof: &mut Proof<'_>, depth: usize) -> Option<i64> {
        // Only active calls are unavailable. Bound total work as well as depth
        // so a tree of repeated calls cannot grow exponentially.
        proof.remaining = proof.remaining.checked_sub(1)?;
        let (key, function) = proof.functions.remove_entry(name)?;
        let Decl::Function { params, body, .. } = function else {
            return None;
        };
        let mut locals = HashMap::new();
        match (params.as_slice(), argument) {
            ([], None) => (),
            ([(name, Typ::Int)], Some(n)) => {
                locals.insert(name.as_str(), n);
            }
            _ => return None,
        }
        let (Stmt::Return(Some(result)), bindings) = body.split_last()? else {
            return None;
        };
        for binding in bindings {
            let Stmt::Let(name, _, expr) = binding else {
                return None;
            };
            let n = value(expr, &locals, proof, depth)?;
            if locals.insert(name, n).is_some() {
                return None;
            }
        }
        let n = value(result, &locals, proof, depth)?;
        proof.functions.insert(key, function);
        proof.visited.insert(key);
        Some(n)
    }
    let mut functions = HashMap::new();
    for decl in decls {
        if wide && matches!(decl, Decl::Class { .. }) {
            continue;
        }
        let Decl::Function { name, .. } = decl else {
            return None;
        };
        if functions.insert(name.as_str(), decl).is_some() {
            return None;
        }
    }
    let mut proof = Proof {
        remaining: functions.len().saturating_mul(64),
        functions,
        visited: HashSet::new(),
        wide,
    };
    for decl in decls.iter().rev() {
        if let Decl::Function { name, params, .. } = decl
            && params.is_empty()
            && !proof.visited.contains(name.as_str())
        {
            run(name, None, &mut proof, 0)?;
        }
    }
    (proof.visited.len() == proof.functions.len()).then_some(())
}
