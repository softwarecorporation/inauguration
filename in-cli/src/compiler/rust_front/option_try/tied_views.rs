//! A borrowed Option may outlive the call, but not the argument it came from.
//! This proof is local to direct calls. It never creates a function-pointer ABI.
use super::*;

// Keep the binder on the source signature. Remove only the occurrences we
// proved equal, so the ordinary source catalog can still resolve their types.
fn inputs(f: &syn::ItemFn, ret: &Typ) -> Option<(usize, Vec<Typ>)> {
    let mut sig = f.sig.clone();
    let syn::GenericParam::Lifetime(param) = sig.generics.params.first()? else {
        return None;
    };
    if sig.generics.params.len() != 1
        || !param.bounds.is_empty()
        || !param.attrs.is_empty()
        || sig.generics.where_clause.is_some()
        || sig.unsafety.is_some()
        || sig.abi.is_some()
        || sig.variadic.is_some()
        || sig.asyncness.is_some()
    {
        return None;
    }
    let lifetime = &param.lifetime.ident;
    let syn::ReturnType::Type(_, result) = &mut sig.output else {
        return None;
    };
    let syn::Type::Path(path) = result.as_mut() else {
        return None;
    };
    let syn::PathArguments::AngleBracketed(args) = &mut path.path.segments.last_mut()?.arguments
    else {
        return None;
    };
    let syn::GenericArgument::Type(syn::Type::Reference(view)) = args.args.first_mut()? else {
        return None;
    };
    if view.lifetime.take()?.ident != *lifetime || view.mutability.is_some() {
        return None;
    }
    let mut source = None;
    for (index, arg) in sig.inputs.iter_mut().enumerate() {
        let syn::FnArg::Typed(arg) = arg else {
            return None;
        };
        if !matches!(&*arg.pat, syn::Pat::Ident(p) if p.by_ref.is_none() && p.subpat.is_none() && p.mutability.is_none())
        {
            return None;
        }
        if let syn::Type::Reference(input) = arg.ty.as_mut()
            && let Some(bound) = input.lifetime.take()
        {
            if bound.ident != *lifetime
                || input.mutability.is_some()
                || source.replace(index).is_some()
            {
                return None;
            }
            if let syn::Type::Slice(slice) = input.elem.as_mut()
                && let syn::Type::Reference(element) = slice.elem.as_mut()
                && element
                    .lifetime
                    .take()
                    .is_some_and(|l| l.ident != *lifetime)
            {
                return None;
            }
        }
    }
    let index = source?;
    let signature = type_aliases::source_callable_signature(&sig, None).ok()?;
    if collections::storage(&signature.result).as_ref() != Some(ret) {
        return None;
    }
    let input = collections::storage(&signature.parameters[index])?;
    let text = rust_references::shared_str();
    if input != text
        && rust_options::slice_view(&input)
            .as_ref()
            .and_then(rust_references::view_read_type)
            != Some(text)
    {
        return None;
    }
    preserves(f, index)?;
    Some((index, signature.parameters))
}

// Only straight-line projections and early None from `?` preserve the origin.
// Check annotations here: lowering a closure or let erases explicit lifetimes.
fn derives(expr: &syn::Expr, tied: &HashSet<String>) -> bool {
    match unparenthesized(expr) {
        syn::Expr::Path(path) => path
            .path
            .get_ident()
            .is_some_and(|id| tied.contains(&id.to_string()) || id == "None"),
        syn::Expr::Try(t) => derives(&t.expr, tied),
        syn::Expr::Call(c) if matches!(c.func.as_ref(), syn::Expr::Path(p) if p.path.is_ident("Some")) => {
            c.args.len() == 1 && derives(&c.args[0], tied)
        }
        syn::Expr::MethodCall(c) if c.turbofish.is_none() => match c.method.to_string().as_str() {
            "trim" | "lines" | "next" | "iter" | "rev" => {
                c.args.is_empty() && derives(&c.receiver, tied)
            }
            "unwrap_or" => {
                c.args.len() == 1 && derives(&c.receiver, tied) && derives(&c.args[0], tied)
            }
            "strip_prefix" | "strip_suffix" | "skip" => {
                c.args.len() == 1
                    && derives(&c.receiver, tied)
                    && matches!(
                        unparenthesized(&c.args[0]),
                        syn::Expr::Path(_)
                            | syn::Expr::Lit(_)
                            | syn::Expr::Unary(syn::ExprUnary {
                                op: syn::UnOp::Deref(_),
                                ..
                            })
                    )
            }
            "find_map" | "map" | "find" if c.args.len() == 1 => {
                let syn::Expr::Closure(cb) = &c.args[0] else {
                    return false;
                };
                if cb.inputs.len() != 1
                    || !matches!(cb.output, syn::ReturnType::Default)
                    || cb.asyncness.is_some()
                    || cb.lifetimes.is_some()
                {
                    return false;
                }
                let pat = match &cb.inputs[0] {
                    syn::Pat::Type(arg) if type_aliases::source_signature_type(&arg.ty).is_ok() => {
                        &*arg.pat
                    }
                    other => other,
                };
                let syn::Pat::Ident(binding) = pat else {
                    return false;
                };
                if binding.by_ref.is_some() || binding.subpat.is_some() {
                    return false;
                }
                let mut scope = tied.clone();
                if c.method == "find_map" {
                    scope.remove(&binding.ident.to_string());
                    derives(&cb.body, &scope)
                } else {
                    scope.insert(binding.ident.to_string());
                    derives(&c.receiver, tied) && (c.method == "find" || derives(&cb.body, &scope))
                }
            }
            _ => false,
        },
        _ => false,
    }
}

fn preserves(f: &syn::ItemFn, index: usize) -> Option<()> {
    let syn::FnArg::Typed(input) = &f.sig.inputs[index] else {
        return None;
    };
    let mut tied = HashSet::from([pattern_name(&input.pat)?]);
    let (syn::Stmt::Expr(result, None), before) = f.block.stmts.split_last()? else {
        return None;
    };
    for stmt in before {
        let syn::Stmt::Local(local) = stmt else {
            return None;
        };
        let syn::Pat::Ident(id) = &local.pat else {
            return None;
        };
        let init = local.init.as_ref()?;
        if init.diverge.is_some()
            || !local.attrs.is_empty()
            || id.by_ref.is_some()
            || id.subpat.is_some()
            || id.mutability.is_some()
            || !derives(&init.expr, &tied)
        {
            return None;
        }
        tied.insert(id.ident.to_string());
    }
    derives(result, &tied).then_some(())
}

// A single shared input determines the elided lifetime. An explicit 'static
// or a type alias in the output cannot establish this link by storage alone.
pub(super) fn elided_return(file: &syn::File, mut function: &str) -> bool {
    use type_aliases::Presence;
    // Free functions have already acquired their module prefixes. The same
    // spelling in another module says nothing about the returned borrow.
    let mut items = file.items.as_slice();
    while let Some((module, rest)) = function.split_once("::") {
        let mut owners = items.iter().filter(|item| {
            matches!(item, syn::Item::Mod(m) if m.ident == module)
                && type_aliases::item_presence(item) != Presence::Inactive
        });
        let Some(owner @ syn::Item::Mod(m)) = owners.next() else {
            return false;
        };
        let Some((_, children)) = &m.content else {
            return false;
        };
        if owners.next().is_some() || type_aliases::item_presence(owner) != Presence::Active {
            return false;
        }
        items = children;
        function = rest;
    }
    let mut candidates = items.iter().filter(|item| {
        matches!(item, syn::Item::Fn(f) if f.sig.ident == function)
            && type_aliases::item_presence(item) != Presence::Inactive
    });
    let Some(item @ syn::Item::Fn(f)) = candidates.next() else {
        return false;
    };
    let Some(syn::FnArg::Typed(arg)) = f.sig.inputs.first() else {
        return false;
    };
    let syn::ReturnType::Type(_, output) = &f.sig.output else {
        return false;
    };
    let syn::Type::Path(path) = output.as_ref() else {
        return false;
    };
    let Some(owner) = path.path.segments.last() else {
        return false;
    };
    let syn::PathArguments::AngleBracketed(args) = &owner.arguments else {
        return false;
    };
    candidates.next().is_none()
        && type_aliases::item_presence(item) == Presence::Active
        && f.sig.generics.params.is_empty()
        && owner.ident == "Option"
        && matches!(arg.pat.as_ref(), syn::Pat::Ident(id)
            if id.by_ref.is_none() && id.subpat.is_none() && id.mutability.is_none())
        && matches!(args.args.first(), Some(syn::GenericArgument::Type(syn::Type::Reference(view)))
            if view.lifetime.is_none() && view.mutability.is_none())
        && preserves(f, 0).is_some()
}

fn promoted(arg: &Expr) -> bool {
    let Expr::Unary { op, expr } = arg else {
        return false;
    };
    if op != rust_references::SHARED_VALUE {
        return false;
    }
    match expr.as_ref() {
        Expr::StringLit(_) => true,
        Expr::Call { callee, args } if matches!(callee.as_ref(),Expr::Ident(id) if id==crate::core_ir::BORROW) =>
        {
            matches!(args.as_slice(),[Expr::Unary {op,expr}] if crate::core_ir::rust_arrays::value_length(op).is_some()
                && matches!(expr.as_ref(),Expr::ArrayLit(items) if items.iter().all(promoted)))
        }
        _ => false,
    }
}

// A final scalar match consumes a local borrow in place. Neither the guard
// nor an arm may move the owner, store the view or pass it to another call.
fn read_only(expr: &Expr) -> bool {
    match expr {
        Expr::IntLit(_) | Expr::StringLit(_) | Expr::BoolLit(_) | Expr::Ident(_) => true,
        Expr::Unary { op, expr } => op != rust_references::MUTABLE_VALUE && read_only(expr),
        Expr::Binary { lhs, rhs, .. } => read_only(lhs) && read_only(rhs),
        Expr::Block { body, result } => {
            scalar_body(body) && result.as_deref().is_none_or(read_only)
        }
        Expr::Call { callee, args } => {
            matches!(callee.as_ref(), Expr::Ident(name)
            if matches!(crate::core_ir::receiver_name(name),Some("len" | "is_empty")))
                && matches!(args.as_slice(), [arg] if read_only(arg))
        }
        _ => false,
    }
}

fn scalar_body(body: &[Stmt]) -> bool {
    body.iter().all(|stmt| match stmt {
        Stmt::Return(Some(value)) | Stmt::Expr(value) => read_only(value),
        Stmt::If {
            cond,
            then_body,
            else_body,
        } => read_only(cond) && scalar_body(then_body) && scalar_body(else_body),
        _ => false,
    })
}

pub(super) fn resolve(file: &syn::File, decls: &mut [Decl]) -> HashMap<String, Vec<Typ>> {
    let functions: HashMap<_, _> = file
        .items
        .iter()
        .filter_map(|item| {
            let syn::Item::Fn(f) = item else { return None };
            (f.sig.generics.lifetimes().next().is_some()
                && f.sig.generics.type_params().next().is_none()
                && type_aliases::item_presence(item) == type_aliases::Presence::Active)
                .then(|| (f.sig.ident.to_string(), f))
        })
        .collect();
    if functions.is_empty() {
        return HashMap::new();
    }
    let option = rust_options::typ(rust_references::shared_str());
    let mut uses = HashMap::new();
    for decl in decls.iter() {
        if let Decl::Function { name, ret, .. } = decl
            && *ret == option
            && let Some(f) = functions.get(name)
        {
            uses.insert(name.clone(), (inputs(f, ret), 0usize));
        }
    }
    if uses.is_empty() {
        return HashMap::new();
    }
    // The postorder walk counts every reference, including aliases and function
    // values. Discharge only calls whose returned view cannot outlive its owner.
    crate::core_opt::map_decl_exprs_mut(decls, &mut |expr| match expr {
        Expr::Ident(name) => {
            if let Some((_, n)) = uses.get_mut(name) {
                *n += 1;
            }
        }
        Expr::Call { callee, args } => {
            if let Expr::Ident(name) = callee.as_ref()
                && let Some((Some((i, _)), n)) = uses.get_mut(name)
                && args.get(*i).is_some_and(promoted)
            {
                *n -= 1;
            }
        }
        _ => {}
    });
    for decl in decls.iter() {
        if let Decl::Function { ret, body, .. } = decl
            && crate::core_ir::rust_arrays::scalar(ret)
            && let Some(Stmt::Match {
                scrutinee: Expr::Call { callee, args },
                arms,
            }) = body.last()
            && let Expr::Ident(name) = callee.as_ref()
            && let Some((Some((i, _)), n)) = uses.get_mut(name)
            && let Some(arg) = args.get(*i)
            && !promoted(arg)
            && matches!(arg, Expr::Ident(_) | Expr::Unary { .. })
            && args
                .iter()
                .enumerate()
                .all(|(index, value)| index == *i || promoted(value) || read_only(value))
            && arms
                .iter()
                .all(|arm| arm.guard.as_ref().is_none_or(read_only) && scalar_body(&arm.body))
        {
            *n -= 1;
        }
    }
    let mut signatures = HashMap::new();
    for decl in decls {
        if let Decl::Function { name, body, .. } = decl
            && let Some((proof, unmatched)) = uses.remove(name)
        {
            if let (Some((_, types)), 0) = (proof, unmatched) {
                signatures.insert(name.clone(), types);
            } else {
                body.insert(
                    0,
                    Stmt::Expr(Expr::Ident(
                        ResolutionFailure::Unsupported(
                            "borrowed Option return must stay tied to its source argument".into(),
                        )
                        .symbol(),
                    )),
                );
            }
        }
    }
    signatures
}
