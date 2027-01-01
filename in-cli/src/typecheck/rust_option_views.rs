//! A view may only reach a non-borrowing use, or a return tied to its inputs.
//! This is intentionally stricter than Rust's general lifetime and move rules.
use super::{Facts, TypeChecker};
use crate::core_ir::{
    BORROW, Decl, Expr, METHOD_MUTABLE_PLACE, METHOD_PREFIX, Stmt, Typ, receiver_name,
    rust_options, rust_references, tuples,
};
use crate::core_opt::{
    collect_assigned_names, expr_has_effects, map_decl_exprs_mut, map_stmt_exprs_mut,
};
use std::collections::{HashMap, HashSet};

fn source<'a>(mut expr: &'a Expr, sources: &HashSet<String>) -> Option<&'a str> {
    // Only trace a helper through a single explicit borrow, never through a
    // nested method that has already accounted for its own receiver.
    if let Expr::Call { callee, args } = expr {
        let Expr::Ident(name) = callee.as_ref() else {
            return None;
        };
        if !sources.contains(name) {
            return None;
        }
        let Some((first, rest)) = args.split_first() else {
            return Some(name);
        };
        if !matches!(first, Expr::Unary { op, .. } if op == rust_references::SHARED_VALUE)
            || !rest.iter().all(|arg| {
                matches!(arg, Expr::IntLit(_) | Expr::BoolLit(_))
                    || matches!(arg, Expr::Unary { op, expr } if op.starts_with("rust-integer-literal") && matches!(expr.as_ref(), Expr::IntLit(_)))
            })
        {
            return None;
        }
        expr = first;
    }
    place(expr)
}

fn place(mut expr: &Expr) -> Option<&str> {
    if let Expr::Unary { op, expr: inner } = expr
        && op == rust_references::SHARED_VALUE
    {
        expr = match inner.as_ref() {
            Expr::Call { callee, args } if matches!(callee.as_ref(), Expr::Ident(name) if name == BORROW) => {
                args.first()?
            }
            value => value,
        };
    }
    while let Expr::Field { base, .. } = expr {
        expr = base;
    }
    match expr {
        Expr::Ident(name) => Some(name),
        _ => None,
    }
}

fn string_literal(expr: &Expr) -> bool {
    matches!(expr, Expr::Unary { op, expr } if op == rust_references::SHARED_VALUE && matches!(expr.as_ref(), Expr::StringLit(_)))
}

// A helper may record effects before its final return, but no earlier exit
// or assignment may replace the literal or parameter we traced.
fn preserves_return(body: &[Stmt], input: Option<&str>) -> bool {
    body.iter().all(|stmt| match stmt {
        Stmt::Expr(Expr::Block { body, result: None }) => preserves_return(body, input),
        Stmt::Expr(expr) => !expr_has_effects(expr),
        Stmt::Assign(name, value) => Some(name.as_str()) != input && !expr_has_effects(value),
        Stmt::If {
            cond,
            then_body,
            else_body,
        } => {
            !expr_has_effects(cond)
                && preserves_return(then_body, input)
                && preserves_return(else_body, input)
        }
        _ => false,
    })
}

pub(super) fn consuming_result(typ: &Typ) -> bool {
    use crate::compiler::rust_front::{source_owned_string, stored_results::scalar_payload};
    use crate::core_ir::source_types::nominal_identity;
    match typ {
        typ if *typ == Typ::Void || scalar_payload(typ) => true,
        Typ::Named(name) => tuples::fields(name).is_some_and(|fields| {
            let [(_, Typ::Named(kind)), (_, ok), (_, error)] = fields.as_slice() else {
                return false;
            };
            // A scalar or non-generic nominal success and an owned String
            // error cannot carry the view beyond the call.
            kind == "#rust-source-signature:std:result:Result"
                && match (ok, error) {
                    (Typ::Void, Typ::Named(name)) => nominal_identity(name).is_some(),
                    (ok, _) if scalar_payload(ok) => source_owned_string(error),
                    (Typ::Named(name), _) => {
                        nominal_identity(name).is_some() && source_owned_string(error)
                    }
                    _ => false,
                }
        }),
        _ => false,
    }
}

// At an Option<&str> argument, Some(s.as_str()) has the same coercion as
// Some(&s). Keep the ordinary borrow marker so a moved owner stays invalid.
pub(super) fn borrow_string_arguments(
    target: &str,
    args: &mut [Expr],
    facts: &Facts,
    env: &HashMap<String, Typ>,
) {
    let arity = args.len();
    for index in 0..arity {
        let (prior, rest) = args.split_at_mut(index);
        let (arg, later) = rest.split_first_mut().unwrap();
        let Expr::Call {
            callee,
            args: payload,
        } = arg
        else {
            continue;
        };
        if !matches!(callee.as_ref(), Expr::Ident(name) if name == rust_options::SOME) {
            continue;
        }
        let [
            Expr::Call {
                callee,
                args: receiver,
            },
        ] = payload.as_slice()
        else {
            continue;
        };
        let [Expr::Ident(owner)] = receiver.as_slice() else {
            continue;
        };
        if !matches!(callee.as_ref(), Expr::Ident(name) if receiver_name(name) == Some("as_str"))
            || env.get(owner) != Some(&Typ::String)
            || env.contains_key(target)
        {
            continue;
        }
        let Some(signature) = facts.callable_signatures.get(target) else {
            continue;
        };
        let Some((params, _)) = facts.function_signature(target) else {
            continue;
        };
        if !signature.ordinary_rust_form()
            || !facts
                .generic_parameters
                .get(target)
                .is_some_and(Vec::is_empty)
            || params.len() != arity
            || signature.parameters.len() != arity
            || !rust_options::accepts_view(&signature.parameters[index], &params[index].1)
            || !rust_options::text_option(&params[index].1)
        {
            continue;
        }
        if !consuming_result(&signature.result) {
            continue;
        }
        let mut other_uses = HashSet::new();
        for arg in prior.iter().chain(later.iter()) {
            crate::core_bindings::reserve_expr(arg, &mut other_uses);
        }
        if !other_uses.contains(owner) {
            payload[0] = Expr::Unary {
                op: rust_references::SHARED_VALUE.into(),
                expr: Box::new(Expr::Call {
                    callee: Box::new(Expr::Ident(BORROW.into())),
                    args: vec![Expr::Ident(owner.clone())],
                }),
            };
        }
    }
}

// Only authorize the exact chain leading into a proven consumer. Type
// resolution still owns the receiver, fallback type and normal method lookup.
fn permit(
    expr: &mut Expr,
    input: Option<&[(String, Typ)]>,
    stable: &HashSet<String>,
    sources: &HashSet<String>,
) {
    let tied = |root: &str| {
        stable.contains(root)
            && input.is_none_or(|params| params.iter().any(|(name, _)| name == root))
    };
    // Inference may establish a receiver on a later pass. Lowering just one
    // side of `or` now would destroy the chain that pass needs to prove.
    let mut pending = vec![expr];
    let mut methods = Vec::new();
    while let Some(expr) = pending.pop() {
        let Expr::Call { callee, args } = expr else {
            return;
        };
        let Expr::Ident(name) = callee.as_mut() else {
            return;
        };
        match (receiver_name(name), args.as_mut_slice()) {
            (Some("as_deref"), [receiver]) => {
                if !source(receiver, sources).is_some_and(tied)
                    || input.is_some() && matches!(receiver, Expr::Call { .. })
                {
                    return;
                }
            }
            (Some("or"), [receiver, fallback]) => {
                pending.push(receiver);
                pending.push(fallback);
            }
            (Some("unwrap_or"), [receiver, fallback]) => {
                // A named fallback borrows its owner even when Some wins.
                if !matches!(fallback, Expr::Ident(name) if tied(name))
                    && !string_literal(fallback)
                    && !matches!(&*fallback, Expr::Call { args, .. } if input.is_none() && args.is_empty() && source(fallback, sources).is_some())
                {
                    return;
                }
                pending.push(receiver);
            }
            _ => return,
        }
        methods.push(name);
    }
    for name in methods {
        name.push_str(rust_options::PERMITTED);
    }
}

fn consumers(
    expr: &mut Expr,
    facts: &Facts,
    env: &HashMap<String, Typ>,
    mut visit: impl FnMut(&mut Expr),
) {
    match expr {
        Expr::Binary { op, lhs, rhs } if matches!(op.as_str(), "==" | "!=") => {
            // A string comparison consumes a scalar, never the Option record.
            let text = if string_literal(rhs) {
                lhs
            } else if string_literal(lhs) {
                rhs
            } else {
                return;
            };
            if let Expr::Call { callee, .. } = text.as_ref()
                && matches!(callee.as_ref(), Expr::Ident(name)
                    if !matches!(receiver_name(name), Some("as_deref" | "or")))
            {
                visit(text);
            }
        }
        Expr::Call { callee, args } => {
            let Expr::Ident(name) = callee.as_ref() else {
                return;
            };
            if matches!(
                receiver_name(name),
                Some("is_none" | "is_some" | "len" | "is_empty" | "to_string")
            ) && let [receiver] = args.as_mut_slice()
            {
                visit(receiver);
            } else if !env.contains_key(name)
                && let Some(signature) = facts.callable_signatures.get(name)
                && signature.ordinary_rust_form()
                && consuming_result(&signature.result)
                && facts
                    .generic_parameters
                    .get(name)
                    .is_some_and(Vec::is_empty)
                && let Some((parameters, _)) = facts.function_signature(name)
                && parameters.len() == args.len()
                && parameters.len() == signature.parameters.len()
            {
                for ((arg, (_, typ)), source) in
                    args.iter_mut().zip(parameters).zip(&signature.parameters)
                {
                    if rust_options::accepts_view(source, typ) {
                        visit(arg);
                    }
                }
            }
        }
        _ => {}
    }
}

fn spelling(name: &str) -> &str {
    name.strip_suffix(METHOD_MUTABLE_PLACE).unwrap_or(name)
}

// A lifetime-tied result is still borrowed at the call site. An indirect
// use (including taking the function as a value) has no local lifetime proof.
pub(super) fn prepare(decls: &mut [Decl], facts: &Facts) {
    let mut unmatched = HashMap::<String, usize>::new();
    let mut sources = HashSet::new();
    let owned = rust_options::owned_string();
    let method = |name: &str| {
        name.rsplit_once("::")
            .map(|(_, m)| format!("{METHOD_PREFIX}{m}"))
    };
    for decl in decls.iter() {
        if let Decl::Global {
            name,
            typ,
            init: Some(init),
            mutable: false,
            constant_value: true,
        } = decl
            && rust_options::is_string_view(typ)
            && (matches!(init.as_ref(), Expr::StringLit(_)) || string_literal(init))
        {
            sources.insert(name.clone());
        }
        let Decl::Function {
            name,
            params,
            body,
            ret,
            ..
        } = decl
        else {
            continue;
        };
        if params.is_empty()
            && *ret == owned
            && facts
                .callable_signatures
                .get(name)
                .is_some_and(|signature| {
                    signature.ordinary_rust_form()
                        && signature.result == rust_options::source_string_option()
                })
        {
            sources.insert(name.clone());
        } else if let Some((Stmt::Return(Some(value)), before)) = body.split_last() {
            let input = params.first().map(|(name, _)| name.as_str());
            let literal =
                params.is_empty() && rust_options::is_string_view(ret) && string_literal(value);
            let forwarded = matches!(value, Expr::Ident(id) if Some(id.as_str()) == input)
                && rust_options::text_option(ret)
                && rust_references::has_reference_proof(ret)
                && params.first().is_some_and(|(_, typ)| typ == ret)
                && facts
                    .callable_signatures
                    .get(name)
                    .is_some_and(|s| s.ordinary_rust_form());
            if (literal || forwarded) && preserves_return(before, input) {
                sources.insert(name.clone());
            }
        }
        if let Some(Stmt::Return(Some(Expr::Call { callee, .. }))) = body.last()
            && matches!(callee.as_ref(), Expr::Ident(s) if s.ends_with(rust_options::REBORROW))
        {
            unmatched.insert(name.clone(), 0);
            if let Some(symbol) = method(name) {
                unmatched.insert(symbol, 0);
            }
        }
    }
    if !unmatched.is_empty() {
        map_decl_exprs_mut(decls, &mut |expr| {
            if let Expr::Ident(name) = expr
                && let Some(count) = unmatched.get_mut(spelling(name))
            {
                *count += 1;
            }
        });
    }
    let mut returns = Vec::new();
    for decl in decls {
        if let Decl::Function {
            name,
            body,
            params,
            type_params,
            ..
        } = decl
            && type_params.is_empty()
            && let Some(stable) = prepare_body(body, params, facts, &sources, &mut unmatched)
            && let Some(Stmt::Return(Some(value))) = body.last_mut()
            && let Expr::Call { callee, .. } = value
            && let Expr::Ident(symbol) = callee.as_mut()
            && let Some(original) = symbol.strip_suffix(rust_options::REBORROW)
        {
            symbol.truncate(original.len());
            returns.push((name, value, params, stable));
        }
    }
    for (name, value, params, stable) in returns {
        if unmatched.get(name) == Some(&0)
            && method(name).is_none_or(|m| unmatched.get(&m) == Some(&0))
        {
            permit(value, Some(params), &stable, &sources);
        }
    }
}

fn method_target<'a>(
    method: &str,
    args: &[Expr],
    facts: &'a Facts,
    env: &HashMap<String, Typ>,
) -> Option<&'a str> {
    let receiver = TypeChecker::new().expr_type(args.first()?, facts, env)?;
    let key = rust_references::receiver_identity(&receiver)?;
    let owner = rust_references::receiver_nominal_identity(&key)?;
    facts.structs.get(owner)?;
    let [target] = facts.implementations_of(owner, method) else {
        return None;
    };
    Some(target)
}

fn prepare_body(
    body: &mut [Stmt],
    params: &[(String, Typ)],
    facts: &Facts,
    sources: &HashSet<String>,
    unmatched: &mut HashMap<String, usize>,
) -> Option<HashSet<String>> {
    // Names are already unique across lexical scopes. Count every unaccounted
    // use as a possible move, including other arguments of the same call.
    let mut reads = HashMap::<String, (usize, usize)>::new();
    let mut assigned = HashSet::new();
    let mut candidate = false;
    for stmt in body.iter_mut() {
        map_stmt_exprs_mut(stmt, &mut |expr| {
            if let Expr::Call { callee, .. } = expr
                && let Expr::Ident(name) = callee.as_ref()
                && (receiver_name(name) == Some("as_deref")
                    || name.ends_with(rust_options::REBORROW)
                    || unmatched.contains_key(spelling(name)))
            {
                candidate = true;
            }
        });
        if candidate {
            break;
        }
    }
    if !candidate {
        return None;
    }
    let mut env: HashMap<_, _> = params.iter().cloned().collect();
    let mut matched = Vec::new();
    let checker = TypeChecker::new();
    for stmt in body.iter_mut() {
        if let Stmt::Let(name, typ, value) = stmt {
            if let Some(typ) = typ
                .clone()
                .or_else(|| checker.expr_type(value, facts, &env))
            {
                env.insert(name.clone(), typ);
            }
        } else if let Stmt::Match {
            scrutinee: Expr::Ident(root),
            arms,
        } = stmt
            && let Some((owner, typ)) = params.iter().find(|(name, _)| name == root)
            && !rust_references::has_reference_proof(typ)
        {
            // An owned match parameter transfers its fields to the arm. Only
            // the exact by-value Option binding can start a new borrow there.
            let owned = rust_options::owned_string();
            for arm in arms.iter().filter(|arm| arm.guard.is_none()) {
                if let Some(bindings) =
                    checker.pattern_environment(&arm.pattern, typ, facts, &HashMap::new())
                {
                    let tail = match arm.body.as_slice() {
                        [Stmt::Expr(Expr::Block { body, result: None })] => body.last(),
                        body => body.last(),
                    };
                    // An earlier borrow can end before a final move, but
                    // a borrow in a sibling argument lasts through the call.
                    let mut moves = HashSet::new();
                    let mut siblings = HashSet::new();
                    if let Some(Stmt::Return(Some(Expr::Call { callee, args }))) = tail
                        && let Expr::Ident(target) = callee.as_ref()
                        && let Some((params, _)) = facts.functions.get(target)
                        && params.len() == args.len()
                    {
                        for (arg, (_, typ)) in args.iter().zip(params) {
                            if let Expr::Ident(name) = arg
                                && typ == &owned
                                && moves.insert(name)
                            {
                                continue;
                            }
                            crate::core_bindings::reserve_expr(arg, &mut siblings);
                        }
                    }
                    for (binding, field) in bindings {
                        if field == owned {
                            let final_move =
                                moves.contains(&binding) && !siblings.contains(&binding);
                            env.insert(binding.clone(), field);
                            matched.push((owner, binding, final_move));
                        }
                    }
                }
            }
        }
        collect_assigned_names(stmt, &mut assigned);
        map_stmt_exprs_mut(stmt, &mut |expr| match expr {
            Expr::Ident(name) => reads.entry(name.clone()).or_default().0 += 1,
            Expr::Unary { op, .. } if op == rust_references::SHARED_VALUE => {
                if let Some(owner) = place(expr) {
                    reads.get_mut(owner).expect("postorder borrow").1 += 1;
                }
            }
            Expr::Call { callee, args } => {
                let Expr::Ident(name) = callee.as_mut() else {
                    return;
                };
                if let Some(uses) = unmatched.get_mut(spelling(name)) {
                    // Move a resolved method use from its provisional spelling
                    // to its actual owner. An unrelated method can consume self.
                    if let Some(method) = receiver_name(name) {
                        let Some(target) = method_target(method, args, facts, &env) else {
                            return;
                        };
                        *uses -= 1;
                        let Some(count) = unmatched.get_mut(target) else {
                            return;
                        };
                        *count += 1;
                    }
                    // Explicit borrows were counted at the unary expression.
                    // Count only implicit receiver and parameter borrows here.
                    for arg in args.iter() {
                        if matches!(arg, Expr::Ident(_) | Expr::Field { .. })
                            && let Some(root) = place(arg)
                        {
                            reads.get_mut(root).expect("postorder argument").1 += 1;
                        }
                    }
                } else if let Some(method) = receiver_name(name)
                    && matches!(method, "as_deref" | "is_none" | "is_some")
                    && let [receiver] = args.as_slice()
                    && matches!(receiver, Expr::Ident(_) | Expr::Field { .. })
                    && let Some(root) = place(receiver)
                    && let Some(typ) = checker.expr_type(receiver, facts, &env)
                    && let Typ::Named(owner) = rust_references::aggregate_referent(&typ)
                        .as_ref()
                        .unwrap_or(&typ)
                    && rust_options::payload(owner).is_some()
                {
                    reads.get_mut(root).expect("postorder receiver").1 += 1;
                }
            }
            Expr::Closure { body, .. } => crate::core_bindings::reserve_body(body, &mut assigned),
            _ => {}
        });
    }
    let can_borrow = |name: &str| {
        let copy = env.get(name).is_some_and(rust_options::is_string_view);
        !assigned.contains(name)
            && reads
                .get(name)
                .is_some_and(|&(total, borrowed)| copy || total == 1 || total == borrowed)
    };
    // Prove roots in declaration order. A stable-looking alias is insufficient
    // if its owner moved, or if the alias was bound in an untracked inner scope.
    let mut stable: HashSet<_> = params
        .iter()
        .filter(|(name, _)| can_borrow(name))
        .map(|(name, _)| name)
        .chain(reads.keys().filter(|name| sources.contains(*name)))
        .cloned()
        .collect();
    for (owner, binding, final_move) in matched {
        if stable.contains(owner)
            && (can_borrow(&binding)
                || final_move
                    && !assigned.contains(&binding)
                    && reads
                        .get(&binding)
                        .is_some_and(|&(total, borrowed)| total == borrowed + 1))
        {
            stable.insert(binding);
        }
    }
    for (index, stmt) in body.iter().enumerate() {
        if let Stmt::Let(name, _, value) = stmt
            && can_borrow(name)
        {
            // A fallible call returns its success carrier in the value slot.
            // Only propagation makes that carrier a standalone Option.
            if let Expr::Call { callee, .. } = value
                && let Expr::Ident(target) = callee.as_ref()
                && env.get(name) == Some(&rust_options::owned_string())
                && let Some(signature) = facts.callable_signatures.get(target)
                && signature.result != rust_options::source_string_option()
                && !matches!(body.get(index + 1), Some(Stmt::Propagate))
            {
                continue;
            }
            // Some(s) must be the only move of s. Inferred records can cause
            // another resolution pass after the constructor has been lowered.
            let payload = match value {
                Expr::Call { callee, args } if matches!(callee.as_ref(), Expr::Ident(name) if name == rust_options::SOME) => {
                    args.first()
                }
                Expr::StructInit { name, fields }
                    if rust_options::payload(name) == Some(Typ::String) =>
                {
                    fields
                        .iter()
                        .find(|(field, _)| field == "value")
                        .map(|(_, value)| value)
                }
                _ => None,
            };
            if let Some(Expr::Ident(owner)) = payload
                && (assigned.contains(owner) || reads[owner].0 != reads[owner].1 + 1)
            {
                continue;
            }
            let proven = match source(value, sources) {
                Some(owner) => stable.contains(owner),
                None => {
                    string_literal(value)
                        || !env
                            .get(name)
                            .is_some_and(rust_references::has_reference_proof)
                            && !matches!(value, Expr::Unary { op, .. } if rust_references::value_kind(op).is_some())
                }
            };
            if proven {
                stable.insert(name.clone());
            }
        }
    }
    for stmt in body {
        map_stmt_exprs_mut(stmt, &mut |expr| {
            consumers(expr, facts, &env, |arg| {
                if let Expr::Call { callee, args } = arg
                    && let Expr::Ident(name) = callee.as_ref()
                    && unmatched.contains_key(spelling(name))
                    && let Some(target) = match receiver_name(name) {
                        Some(method) => method_target(method, args, facts, &env),
                        None => Some(name.as_str()),
                    }
                    && let Some(count) = unmatched.get_mut(target)
                {
                    if args.iter().all(|arg| {
                        string_literal(arg)
                            || !matches!(arg, Expr::Call { .. })
                                && place(arg).is_some_and(|root| stable.contains(root))
                    }) {
                        *count -= 1;
                    }
                } else {
                    permit(arg, None, &stable, sources);
                }
            });
        });
    }
    Some(stable)
}
