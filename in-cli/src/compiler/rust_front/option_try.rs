//! Resolve statement-level `?` before private source signatures are discarded.
use super::*;
use crate::core_ir::{rust_callables, rust_options, type_proofs::ResolutionFailure};

// Result<Option<T>, E> has the same runtime carrier as Option<T>.
fn source_option(source: &Typ, runtime: &Typ) -> bool {
    matches!(runtime, Typ::Named(name) if rust_options::payload(name).is_some())
        && collections::storage(source).as_ref() == Some(runtime)
}

fn option_value(expr: &Expr, locals: &HashMap<String, bool>, functions: &HashSet<String>) -> bool {
    match expr {
        Expr::Ident(name) => locals.get(name) == Some(&true),
        Expr::Call { callee, .. } => matches!(callee.as_ref(), Expr::Ident(name)
            if matches!(name.as_str(), rust_options::SOME | rust_options::NONE)
                || (!locals.contains_key(name) && functions.contains(name))),
        Expr::Block {
            body,
            result: Some(value),
        } if body.is_empty() => option_value(value, locals, functions),
        Expr::Conditional {
            then_expr,
            else_expr,
            ..
        } => {
            option_value(then_expr, locals, functions) && option_value(else_expr, locals, functions)
        }
        _ => false,
    }
}

pub(super) fn lower(decls: &mut [Decl]) {
    if !decls.iter().any(|decl| {
        matches!(decl, Decl::Function { body, .. }
        if body.iter().any(|stmt| matches!(stmt, Stmt::Propagate)))
    }) {
        return;
    }
    let signatures: HashMap<_, _> = decls
        .iter()
        .filter_map(|decl| {
            let Decl::Function {
                name,
                body,
                type_params,
                ret,
                ..
            } = decl
            else {
                return None;
            };
            let Stmt::Expr(Expr::Unary { op, expr }) = body.first()? else {
                return None;
            };
            let signature = rust_callables::decode_declaration(op)?;
            if !type_params.is_empty()
                || !matches!(expr.as_ref(), Expr::UnitLit)
                || !signature.ordinary_rust_form()
            {
                return None;
            }
            Some((
                name.clone(),
                (source_option(&signature.result, ret), signature.parameters),
            ))
        })
        .collect();
    let functions = signatures
        .iter()
        .filter(|(_, (option, _))| *option)
        .map(|(name, _)| name.clone())
        .collect::<HashSet<_>>();
    for decl in decls {
        let Decl::Function {
            name, params, body, ..
        } = decl
        else {
            continue;
        };
        if !body.iter().any(|stmt| matches!(stmt, Stmt::Propagate)) {
            continue;
        }
        let Some(&(returns_option, ref sources)) = signatures.get(name) else {
            continue;
        };
        let mut locals: HashMap<_, _> = params
            .iter()
            .zip(sources)
            .map(|((name, runtime), typ)| (name.clone(), source_option(typ, runtime)))
            .collect();
        let mut statements = std::mem::take(body).into_iter().peekable();
        while let Some(mut stmt) = statements.next() {
            let value = match &mut stmt {
                Stmt::Let(_, _, value) | Stmt::Expr(value) => value,
                Stmt::Declare(name, _) => {
                    locals.insert(name.clone(), false);
                    body.push(stmt);
                    continue;
                }
                _ => {
                    body.push(stmt);
                    continue;
                }
            };
            let option = option_value(value, &locals, &functions);
            let propagate = matches!(statements.peek(), Some(Stmt::Propagate));
            if propagate && (option || returns_option) {
                statements.next();
                if !option || !returns_option {
                    body.push(Stmt::Expr(Expr::Ident(
                        ResolutionFailure::Unsupported(
                            "Option ? requires an owned Option operand and Option return".into(),
                        )
                        .symbol(),
                    )));
                } else {
                    let temp = format!("#option-try-{}", body.len());
                    let field = |name: &str| Expr::Field {
                        base: Box::new(Expr::Ident(temp.clone())),
                        name: name.into(),
                    };
                    body.push(Stmt::Let(
                        temp.clone(),
                        None,
                        std::mem::replace(value, field("value")),
                    ));
                    body.push(Stmt::If {
                        cond: Expr::Unary {
                            op: "!".into(),
                            expr: Box::new(field("tag")),
                        },
                        then_body: vec![Stmt::Return(Some(Expr::Call {
                            callee: Box::new(Expr::Ident(rust_options::NONE.into())),
                            args: vec![],
                        }))],
                        else_body: vec![],
                    });
                }
            }
            if let Stmt::Let(local, _, _) = &stmt {
                locals.insert(local.clone(), option && !propagate);
            }
            body.push(stmt);
        }
    }
}
