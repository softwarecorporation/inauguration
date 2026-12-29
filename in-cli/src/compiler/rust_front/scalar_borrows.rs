//! Scalar reads normally travel by value. A mutable parameter that writes
//! through its reference must instead share one address with its caller.
use super::{Decl, Expr, HashMap, HashSet, Stmt, Typ, collections};
use crate::core_ir::{
    self, rust_callables, rust_references as refs, tuples, type_proofs::ResolutionFailure,
};
use crate::{core_bindings, core_opt};

fn borrowed(arg: &Expr) -> Option<&Expr> {
    if let Expr::Unary { op, expr } = arg
        && op == refs::MUTABLE_VALUE
        && let Expr::Call { callee, args } = &**expr
        && matches!(&**callee, Expr::Ident(n) if n == core_ir::BORROW)
        && let [place] = args.as_slice()
    {
        return Some(place);
    }
    None
}

fn forwarded(arg: &Expr) -> Option<&str> {
    if let Expr::Ident(id) = arg {
        return Some(id);
    }
    reborrowed(arg)
}

fn reborrowed(arg: &Expr) -> Option<&str> {
    if let Expr::Unary { op, expr } = borrowed(arg)?
        && op == "*"
        && let Expr::Ident(id) = &**expr
    {
        return Some(id);
    }
    None
}

// A reference pattern such as `let &mut q = ...` can have the same lowered
// binder as `let q = ...`. Require plain bindings and visible source uses.
fn plain_bindings(function: &syn::ItemFn) -> bool {
    struct Check(bool);
    impl<'ast> syn::visit::Visit<'ast> for Check {
        fn visit_pat(&mut self, pat: &'ast syn::Pat) {
            self.0 &= matches!(pat, syn::Pat::Ident(p) if p.by_ref.is_none() && p.subpat.is_none())
                || matches!(pat, syn::Pat::Type(_));
            syn::visit::visit_pat(self, pat);
        }
        fn visit_ident(&mut self, id: &'ast syn::Ident) {
            self.0 &= !id.to_string().starts_with("r#");
        }
        fn visit_macro(&mut self, _: &'ast syn::Macro) {
            self.0 = false;
        }
        fn visit_attribute(&mut self, _: &'ast syn::Attribute) {
            self.0 = false;
        }
        fn visit_item(&mut self, _: &'ast syn::Item) {
            self.0 = false;
        }
    }
    let mut check = Check(true);
    syn::visit::Visit::visit_item_fn(&mut check, function);
    check.0
}

// Names are unique after normalization, including a nested `let p = &mut *p`.
// Resolve only dereferences and stores. Leave the original loan intact if it
// escapes or the parent is used through the last statement touching the child.
fn resolve_reborrows(body: &mut [Stmt], formal: &impl Fn(&str) -> Option<usize>) {
    for index in 0..body.len() {
        let (binding, rest) = body[index..].split_first_mut().unwrap();
        if let Stmt::Expr(Expr::Block { body, result: None }) = binding {
            resolve_reborrows(body, formal);
            continue;
        }
        let Stmt::Let(child, None, init) = binding else {
            continue;
        };
        let Some(parent) = reborrowed(init).filter(|id| formal(id).is_some()) else {
            continue;
        };
        let child = child.as_str();
        let mut names = HashSet::new();
        let Some(last) = rest.iter().rposition(|stmt| {
            names.clear();
            core_bindings::reserve_body(std::slice::from_ref(stmt), &mut names);
            names.contains(child)
        }) else {
            continue;
        };
        let live = &mut rest[..=last];
        names.clear();
        core_bindings::reserve_body(live, &mut names);
        if names.contains(parent) {
            continue;
        }
        let mut staged = live.to_vec();
        let mut writes = false;
        for stmt in &mut staged {
            core_opt::map_stmt_exprs_mut(stmt, &mut |expr| match expr {
                Expr::Unary { op, expr }
                    if op == "*" && matches!(&**expr, Expr::Ident(id) if id == child) =>
                {
                    **expr = Expr::Ident(parent.into());
                }
                Expr::Call { callee, args } if matches!(&**callee, Expr::Ident(n) if n == core_ir::RUST_ASSIGNMENT_TARGET) => {
                    if let [Expr::Ident(id), _] = args.as_mut_slice()
                        && id.as_str() == child
                    {
                        *id = parent.into();
                        writes = true;
                    }
                }
                _ => {}
            });
        }
        names.clear();
        core_bindings::reserve_body(&staged, &mut names);
        if writes && !names.contains(child) {
            *binding = Stmt::Expr(Expr::UnitLit);
            live.swap_with_slice(&mut staged);
        }
    }
}

fn slot(id: &str) -> String {
    format!("#rust-scalar-place:{id}")
}

fn load(id: &str) -> Expr {
    Expr::Field {
        base: Box::new(Expr::Ident(slot(id))),
        name: "_0".into(),
    }
}

pub(super) fn lower(decls: &mut [Decl], private: &HashMap<String, &syn::ItemFn>) {
    let mut candidates = HashMap::new();
    for decl in decls.iter() {
        let Decl::Function {
            name, params, body, ..
        } = decl
        else {
            continue;
        };
        if !private.contains_key(name)
            || !params.iter().any(|(_, typ)| refs::has_reference_proof(typ))
        {
            continue;
        }
        let Some(Stmt::Expr(Expr::Unary { op, .. })) = body.first() else {
            continue;
        };
        let Some(signature) = rust_callables::decode_declaration(op) else {
            continue;
        };
        if !signature.ordinary_rust_form() {
            continue;
        }
        for (index, ((_, typ), source)) in params.iter().zip(&signature.parameters).enumerate() {
            if let Typ::Named(key) = typ
                && let Some(view) = refs::decode(key)
                && view.mutable
                && matches!(&view.referent, Typ::Named(n) if core_ir::rust_integer_type_name(n).is_some())
                && collections::storage(source).as_ref() == Some(typ)
            {
                candidates
                    .entry(name.clone())
                    .or_insert_with(HashMap::new)
                    .insert(index, view.referent);
            }
        }
    }
    if candidates.is_empty() {
        return;
    }

    // Follow reborrows backwards from stores, including chains and cycles.
    // A read-only parameter elsewhere keeps its original calling convention.
    let names = core_bindings::module_names(decls);
    let mut writes = HashSet::new();
    let mut forwards = HashMap::<_, Vec<_>>::new();
    for decl in &mut *decls {
        let Decl::Function {
            name, params, body, ..
        } = decl
        else {
            continue;
        };
        let Some(indices) = candidates.get(name) else {
            continue;
        };
        core_bindings::normalize_function(params, body, &names);
        let formal = |id: &str| indices.keys().copied().find(|&index| params[index].0 == id);
        if plain_bindings(private[name]) {
            resolve_reborrows(body, &formal);
        }
        for stmt in body {
            core_opt::map_stmt_exprs_mut(stmt, &mut |expr| {
                let Expr::Call { callee, args } = expr else {
                    return;
                };
                let Expr::Ident(target) = &**callee else {
                    return;
                };
                if target == core_ir::RUST_ASSIGNMENT_TARGET
                    && let [Expr::Ident(id), _] = args.as_slice()
                    && let Some(index) = formal(id)
                {
                    writes.insert((name.clone(), index));
                } else if let Some(slots) = candidates.get(target) {
                    for &index in slots.keys() {
                        if let Some(source) = args.get(index).and_then(forwarded).and_then(formal) {
                            forwards
                                .entry((target.clone(), index))
                                .or_default()
                                .push((name.clone(), source));
                        }
                    }
                }
            });
        }
    }
    if writes.is_empty() {
        return;
    }
    let mut pending: Vec<_> = writes.iter().cloned().collect();
    while let Some(target) = pending.pop() {
        for source in forwards.remove(&target).unwrap_or_default() {
            if writes.insert(source.clone()) {
                pending.push(source);
            }
        }
    }
    candidates.retain(|name, indices| {
        indices.retain(|index, _| writes.contains(&(name.clone(), *index)));
        !indices.is_empty()
    });
    for decl in decls {
        let Decl::Function {
            name, params, body, ..
        } = decl
        else {
            continue;
        };
        let mut used = HashSet::new();
        core_bindings::reserve_body(body, &mut used);
        if !candidates.contains_key(name) && !used.iter().any(|id| candidates.contains_key(id)) {
            continue;
        }
        core_bindings::normalize_function(params, body, &names);
        let mut addresses = HashMap::new();
        if let Some(indices) = candidates.get(name) {
            for (&index, scalar) in indices {
                let (id, typ) = &mut params[index];
                addresses.insert(id.clone(), scalar.clone());
                *id = slot(id);
                *typ = refs::value_type(
                    refs::MUTABLE_VALUE,
                    tuples::typ(std::slice::from_ref(scalar)),
                )
                .unwrap();
            }
        }
        let mut owners = HashMap::new();
        let mut valid = true;
        let mut indirect = 0;
        for stmt in &mut *body {
            core_opt::map_stmt_exprs_mut(stmt, &mut |expr| {
                if matches!(expr, Expr::Ident(id) if candidates.contains_key(id)) {
                    indirect += 1;
                }
                let Expr::Call { callee, args } = expr else {
                    return;
                };
                let Expr::Ident(target) = &**callee else {
                    return;
                };
                let Some(indices) = candidates.get(target) else {
                    return;
                };
                indirect -= 1;
                let mut live = HashSet::new();
                for (index, arg) in args.iter_mut().enumerate() {
                    if !live.is_empty() {
                        let mut reads = HashSet::new();
                        core_bindings::reserve_expr(arg, &mut reads);
                        valid &= reads.is_disjoint(&live);
                    }
                    let Some(expected) = indices.get(&index) else {
                        continue;
                    };
                    if let Some(id) = forwarded(arg)
                        && addresses.get(id) == Some(expected)
                    {
                        live.insert(id.to_owned());
                        live.insert(slot(id));
                        *arg = Expr::Ident(slot(id));
                    } else if let Some(Expr::Ident(id)) = borrowed(arg) {
                        live.insert(id.clone());
                        live.insert(slot(id));
                        valid &= owners.entry(id.clone()).or_insert_with(|| expected.clone())
                            == expected;
                        *arg = Expr::Unary {
                            op: refs::MUTABLE_VALUE.into(),
                            expr: Box::new(Expr::Ident(slot(id))),
                        };
                    } else {
                        valid = false;
                    }
                }
            });
        }
        // A by-value parameter is a fresh local. Keep its parameter ABI and
        // put the initial value into the same kind of slot as a `let mut`.
        for (id, typ) in params {
            if owners.contains_key(id) {
                let source = format!("#rust-scalar-input:{id}");
                let local = std::mem::replace(id, source.clone());
                let index = usize::from(
                    matches!(body.first(), Some(Stmt::Expr(Expr::Unary {op, .. })) if rust_callables::decode_declaration(op).is_some()),
                );
                body.insert(
                    index,
                    Stmt::Let(local, Some(typ.clone()), Expr::Ident(source)),
                );
            }
        }
        let mut initialized = HashSet::new();
        for stmt in &mut *body {
            core_opt::map_stmt_exprs_mut(stmt, &mut |expr| match expr {
                Expr::Unary { op, expr: inner } if op == "*" => {
                    if let Expr::Ident(id) = &**inner
                        && addresses.contains_key(id)
                    {
                        *expr = load(id);
                    }
                }
                Expr::Ident(id) if owners.contains_key(id) => *expr = load(id),
                Expr::Call { callee, args } if matches!(&**callee, Expr::Ident(n) if n == core_ir::RUST_ASSIGNMENT_TARGET) => {
                    if let [Expr::Ident(id), value] = args.as_mut_slice()
                        && addresses.contains_key(id)
                    {
                        *expr = Expr::Block {
                            body: vec![Stmt::FieldAssign {
                                base: Expr::Ident(slot(id)),
                                name: "_0".into(),
                                value: std::mem::replace(value, Expr::UnitLit),
                            }],
                            result: Some(Box::new(Expr::UnitLit)),
                        };
                    }
                }
                Expr::Call { callee, .. } if matches!(&**callee, Expr::Ident(n) if n == core_ir::BORROW) =>
                {
                    let mut reads = HashSet::new();
                    core_bindings::reserve_expr(expr, &mut reads);
                    valid &= !reads.iter().any(|id| id.starts_with("#rust-scalar-place:"));
                }
                Expr::Closure { .. } => {
                    let mut reads = HashSet::new();
                    core_bindings::reserve_expr(expr, &mut reads);
                    valid &= !reads.iter().any(|id| id.starts_with("#rust-scalar-place:"));
                }
                _ => {}
            });
            match stmt {
                Stmt::Let(id, typ, value) if owners.contains_key(id) => {
                    let expected = &owners[id];
                    valid &= match typ {
                        Some(actual) => actual == expected,
                        None => {
                            matches!(value, Expr::Unary { op, .. } if op == "rust-integer-literal"
                            || matches!(expected, Typ::Named(name) if op.strip_prefix("rust-integer-literal-")
                                .is_some_and(|suffix| core_ir::rust_integer_type_name(name) == Some(suffix))))
                        }
                    };
                    let storage = tuples::typ(std::slice::from_ref(expected));
                    let Typ::Named(record) = &storage else {
                        unreachable!()
                    };
                    *value = Expr::StructInit {
                        name: record.clone(),
                        fields: vec![("_0".into(), std::mem::replace(value, Expr::UnitLit))],
                    };
                    *typ = Some(storage);
                    initialized.insert(id.clone());
                    *id = slot(id);
                }
                Stmt::Assign(id, value) if owners.contains_key(id) => {
                    *stmt = Stmt::FieldAssign {
                        base: Expr::Ident(slot(id)),
                        name: "_0".into(),
                        value: std::mem::replace(value, Expr::UnitLit),
                    };
                }
                _ => {}
            }
        }
        used.clear();
        core_bindings::reserve_body(body, &mut used);
        if !valid
            || indirect != 0
            || initialized.len() != owners.len()
            || used
                .iter()
                .any(|id| addresses.contains_key(id) || owners.contains_key(id))
        {
            body.insert(
                0,
                Stmt::Expr(Expr::Ident(
                    ResolutionFailure::Unsupported(
                        "mutable scalar reference needs a distinct, initialized, nonescaping place"
                            .into(),
                    )
                    .symbol(),
                )),
            );
        }
    }
}
