//! Consume a primitive TryFrom result directly. No Result value or error payload
//! is materialized, and neither the receiver nor the default is evaluated twice.
use super::*;
use crate::core_ir::{rust_integer_type_name, rust_options, type_proofs::ResolutionFailure};

const OK: &str = "#rust-try-from-ok:";
const OR: &str = "#rust-try-from-or:";
pub(super) const MAPPED: &str = "#rust-try-from-map-error:";

// A type alias to Result<u8, E> has u8 return storage, but is not a u8 owner.
pub(super) fn integer_owner(path: &syn::ExprPath) -> Option<String> {
    let mut owner = path.path.clone();
    owner.segments.pop()?;
    owner.segments.pop_punct();
    if path.qself.is_some()
        || owner.segments.is_empty()
        || (owner.leading_colon.is_some() && owner.segments.len() == 1)
        || ambiguous_primitive_root(&owner)
    {
        return None;
    }
    let source = syn::Type::Path(syn::TypePath {
        qself: None,
        path: owner,
    });
    let Typ::Named(name) = type_aliases::source_signature_type(&source).ok()? else {
        return None;
    };
    rust_integer_type_name(&name).map(str::to_owned)
}

pub(super) fn consumer(
    method: &syn::ExprMethodCall,
    locals: &mut HashMap<String, String>,
    fallible: bool,
) -> Option<Expr> {
    let prefix = if method.method == "ok" && method.args.is_empty() {
        OK
    } else if method.method == "unwrap_or" && method.args.len() == 1 {
        OR
    } else if fallible && method.method == "map_err" && method.args.len() == 1 {
        MAPPED
    } else {
        return None;
    };
    let syn::Expr::Call(call) = unparenthesized(&method.receiver) else {
        return None;
    };
    let syn::Expr::Path(path) = unparenthesized(&call.func) else {
        return None;
    };
    let member = path.path.segments.last()?;
    if member.ident != "try_from"
        || call.args.len() != 1
        || method.turbofish.is_some()
        || !matches!(member.arguments, syn::PathArguments::None)
        || !type_aliases::current()?.standard_conversion("try_from")
    {
        return None;
    }
    let target = integer_owner(path)?;
    let args = if prefix == MAPPED {
        // The conversion error is opaque. Only a wildcard can discard it,
        // and the mapped literal must stay on the failure path.
        let syn::Expr::Closure(map) = unparenthesized(&method.args[0]) else {
            return None;
        };
        if map.asyncness.is_some()
            || map.lifetimes.is_some()
            || map.constness.is_some()
            || map.inputs.len() != 1
            || !matches!(map.inputs.first(), Some(syn::Pat::Wild(p)) if p.attrs.is_empty())
            || !matches!(map.output, syn::ReturnType::Default)
        {
            return None;
        }
        let error = match unparenthesized(&map.body) {
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(text),
                attrs,
            }) if attrs.is_empty() && text.suffix().is_empty() => {
                lower_expr_with_types(&map.body, locals)
            }
            other => literal_string_error(other, locals, "to_string")?,
        };
        vec![lower_expr_with_types(&call.args[0], locals), error]
    } else {
        call.args
            .iter()
            .chain(&method.args)
            .map(|argument| lower_expr_with_types(argument, locals))
            .collect()
    };
    Some(Expr::Call {
        callee: Box::new(Expr::Ident(format!("{prefix}{target}"))),
        args,
    })
}

pub(super) fn produces_option(name: &str) -> bool {
    name.starts_with(OK)
}

pub(super) fn is_consumer(name: &str) -> bool {
    produces_option(name) || name.starts_with(OR)
}

fn owned_type(typ: &syn::Type) -> bool {
    type_aliases::source_signature_type(typ)
        .ok()
        .and_then(|source| collections::storage(&source))
        == Some(map_type(typ))
}

// Lowering projects Result onto its success payload and drops `ref` patterns.
// Check the source of both a conversion and its enclosing Option propagation
// before treating any of these runtime carriers as owned values.
fn owned_storage(f: &syn::ItemFn, propagated: usize, statics: &HashSet<String>) -> bool {
    struct Storage<'a> {
        valid: bool,
        questions: usize,
        statics: &'a HashSet<String>,
        in_unsafe: bool,
    }
    impl<'ast> syn::visit::Visit<'ast> for Storage<'_> {
        fn visit_block(&mut self, block: &'ast syn::Block) {
            let _aliases = type_aliases::block_scope(block);
            let _roots = PrimitiveRootScope::for_block(block);
            syn::visit::visit_block(self, block);
        }
        fn visit_expr_unsafe(&mut self, block: &'ast syn::ExprUnsafe) {
            let previous = std::mem::replace(&mut self.in_unsafe, true);
            syn::visit::visit_expr_unsafe(self, block);
            self.in_unsafe = previous;
        }
        fn visit_item(&mut self, item: &'ast syn::Item) {
            // A block item can hide a parameter before its declaration. Only
            // aliases and imports have already passed lexical lookup here.
            self.valid &= matches!(item, syn::Item::Type(_) | syn::Item::Use(_))
                || type_aliases::item_presence(item) == type_aliases::Presence::Inactive;
        }
        fn visit_pat(&mut self, pat: &'ast syn::Pat) {
            match pat {
                syn::Pat::Reference(_) => self.valid = false,
                syn::Pat::Ident(id)
                    if id.by_ref.is_some()
                        || id.ident.to_string().starts_with("r#")
                        || self.statics.contains(&id.ident.to_string()) =>
                {
                    self.valid = false
                }
                _ => syn::visit::visit_pat(self, pat),
            }
        }
        fn visit_type(&mut self, typ: &'ast syn::Type) {
            self.valid &= owned_type(typ);
        }
        fn visit_expr(&mut self, expr: &'ast syn::Expr) {
            match expr {
                // Aggregate fields, stores through places and closure signatures
                // can have destination types outside the current lexical block.
                syn::Expr::Struct(_) | syn::Expr::Closure(_) | syn::Expr::Reference(_) => {
                    self.valid = false
                }
                syn::Expr::Assign(store) => {
                    // Core locals have lost `mut`. Only a declared mutable static
                    // has a proven destination for an observable effect here.
                    self.valid &= self.in_unsafe
                        && matches!(&*store.left, syn::Expr::Path(path)
                        if path.path.get_ident().is_some_and(|id| self.statics.contains(&id.to_string())));
                }
                syn::Expr::Binary(store) if assign_op_from_binop(&store.op).is_some() => {
                    self.valid = false
                }
                syn::Expr::Const(_) | syn::Expr::Await(_) => self.valid = false,
                syn::Expr::Try(_) => self.questions += 1,
                syn::Expr::Path(path) => {
                    if let Some(member) = path.path.segments.last() {
                        let name = member.ident.to_string();
                        self.valid &= !matches!(name.as_str(), "Ok" | "Err")
                            && (self.in_unsafe || !self.statics.contains(&name));
                        if path.path.segments.len() > 1
                            && matches!(name.as_str(), "MIN" | "MAX" | "BITS")
                        {
                            self.valid &= integer_owner(path).is_some();
                        }
                    }
                }
                _ => {}
            }
            if self.valid {
                syn::visit::visit_expr(self, expr);
            }
        }
    }
    let mut storage = Storage {
        // Destructured and ignored parameters can have synthetic IR names.
        valid: f.sig.constness.is_none()
            && f.sig.inputs.iter().all(|arg| {
                matches!(arg, syn::FnArg::Typed(input)
                if matches!(input.pat.as_ref(), syn::Pat::Ident(id) if id.subpat.is_none()))
            }),
        questions: 0,
        statics,
        in_unsafe: false,
    };
    syn::visit::Visit::visit_item_fn(&mut storage, f);
    // Only a top-level statement can be discharged by option_try::lower.
    storage.valid && storage.questions == propagated
}

fn owned_sources(
    items: &[syn::Item],
    prefix: &str,
    checked: &HashMap<String, usize>,
    unproven: &mut HashSet<String>,
) -> bool {
    let _roots = PrimitiveRootScope::new(primitive_root_bindings(items.iter()), false);
    let statics = items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Static(s)
                if matches!(s.mutability, syn::StaticMutability::Mut(_))
                    && type_aliases::item_presence(item) == type_aliases::Presence::Active =>
            {
                Some(s.ident.to_string())
            }
            _ => None,
        })
        .collect();
    for item in items {
        let presence = type_aliases::item_presence(item);
        if presence == type_aliases::Presence::Inactive {
            continue;
        }
        match item {
            syn::Item::Mod(syn::ItemMod {
                ident,
                content: Some((_, items)),
                ..
            }) => {
                let module = ident.to_string();
                let _aliases = type_aliases::current().map(|frame| frame.module(&module).enter());
                if !owned_sources(items, &format!("{prefix}{module}::"), checked, unproven) {
                    return false;
                }
            }
            // A conflicting impl can use an alias or live outside the caller's
            // module. Do not select the standard conversion through it.
            syn::Item::Impl(item)
                if (item.trait_.is_none() || item.items.iter().any(|member| {
                    use syn::ext::IdentExt;
                    matches!(member, syn::ImplItem::Fn(f)
                        if matches!(f.sig.ident.unraw().to_string().as_str(), "try_from" | "from" | "into")
                            && type_aliases::attrs_presence(&f.attrs) != type_aliases::Presence::Inactive)
                }))
                    && matches!(type_aliases::source_signature_type(&item.self_ty), Ok(Typ::Named(name))
                    if rust_integer_type_name(&name).is_some()) =>
            {
                return false;
            }
            _ if presence != type_aliases::Presence::Active => continue,
            syn::Item::Fn(f) => {
                let name = format!("{prefix}{}", f.sig.ident);
                if unproven.contains(&name)
                    && f.sig.generics.params.is_empty()
                    && owned_storage(f, checked.get(&name).copied().unwrap_or_default(), &statics)
                {
                    unproven.remove(&name);
                }
            }
            syn::Item::Const(syn::ItemConst {
                ident, ty, expr, ..
            })
            | syn::Item::Static(syn::ItemStatic {
                ident, ty, expr, ..
            }) => {
                let name = format!("{prefix}{ident}");
                if unproven.contains(&name)
                    && owned_type(ty)
                    && matches!(
                        expr.as_ref(),
                        syn::Expr::Lit(syn::ExprLit {
                            lit: syn::Lit::Int(_),
                            ..
                        })
                    )
                {
                    unproven.remove(&name);
                }
            }
            _ => {}
        }
    }
    true
}

fn extend_reachable(names: &mut HashSet<String>, edges: &HashMap<String, Vec<String>>) {
    let mut pending: Vec<_> = names.iter().cloned().collect();
    while let Some(name) = pending.pop() {
        for target in edges.get(&name).into_iter().flatten() {
            if names.insert(target.clone()) {
                pending.push(target.clone());
            }
        }
    }
}

pub(super) fn resolve(
    file: &syn::File,
    decls: &mut [Decl],
    checked: HashMap<String, usize>,
    names: &HashSet<String>,
    owns_callers: bool,
) {
    let integer =
        |typ: &Typ| matches!(typ, Typ::Named(name) if rust_integer_type_name(name).is_some());
    let mut functions = HashSet::new();
    let mut projected = HashSet::new();
    let mut callers = HashMap::<String, Vec<String>>::new();
    let mut sources = HashMap::<String, Vec<String>>::new();
    let mut mutable_globals = Vec::new();
    for decl in decls.iter() {
        if let Decl::Global {
            name,
            mutable: true,
            ..
        } = decl
        {
            mutable_globals.push(name);
        }
        let Decl::Function {
            name,
            params,
            ret,
            body,
            type_params,
        } = decl
        else {
            continue;
        };
        let signature = source_signature(body);
        if !type_params.is_empty()
            || signature.as_ref().is_none_or(|source| {
                collections::storage(&source.result).as_ref() != Some(ret)
                    || source.parameters.len() != params.len()
                    || params
                        .iter()
                        .zip(&source.parameters)
                        .any(|((_, runtime), typ)| {
                            collections::storage(typ).as_ref() != Some(runtime)
                        })
            })
        {
            projected.insert(name.clone());
        } else if integer(ret) && signature.is_some_and(|source| source.ordinary_rust_form()) {
            functions.insert(name.clone());
        }
        let mut referenced = HashSet::new();
        crate::core_bindings::reserve_body(body, &mut referenced);
        // Separately loaded items have lost their lexical storage facts by
        // the time they are linked. Only local paths and owned primitives
        // can supply a qualified producer or destination in this proof.
        if referenced.difference(names).any(|target| {
            target
                .rsplit_once("::")
                .is_some_and(|(owner, _)| rust_integer_type_name(owner).is_none())
        }) {
            projected.insert(name.clone());
        }
        for target in referenced.intersection(names) {
            sources
                .entry(name.clone())
                .or_default()
                .push(target.clone());
            callers
                .entry(target.clone())
                .or_default()
                .push(name.clone());
        }
    }
    // A wrapper may pass a projected Result as an integer, or store a checked
    // value in a projected Result destination. Check its producers as well,
    // but never attach new failures to declarations outside the caller chain.
    let mut affected: HashSet<_> = checked.keys().cloned().collect();
    extend_reachable(&mut affected, &callers);
    let mut unproven = affected.clone();
    extend_reachable(&mut unproven, &sources);
    // A separately linked function can otherwise receive a projected Result
    // or borrow from a caller whose source is absent from this unit.
    let owned = owns_callers && owned_sources(&file.items, "", &checked, &mut unproven);
    // The lexical unsafe-block check only knows statics in its own module.
    for global in mutable_globals {
        for caller in callers.get(global).into_iter().flatten() {
            if caller.rsplit_once("::").map(|p| p.0) != global.rsplit_once("::").map(|p| p.0) {
                unproven.insert(caller.clone());
            }
        }
    }
    unproven.extend(projected);
    extend_reachable(&mut unproven, &callers);
    for decl in decls {
        let Decl::Function {
            name, params, body, ..
        } = decl
        else {
            continue;
        };
        if !affected.contains(name) {
            continue;
        }
        if !owned || unproven.contains(name) {
            let position = usize::from(source_signature(body).is_some());
            body.insert(
                position,
                Stmt::Expr(Expr::Ident(
                    ResolutionFailure::Unsupported(
                        "checked conversion or Option ? requires unprojected owned values in one source unit".into(),
                    )
                    .symbol(),
                )),
            );
            continue;
        }
        if !checked.contains_key(name) {
            continue;
        }
        // A shadowing binding must not inherit the parameter or function's proof.
        crate::core_bindings::normalize_function(params, body, names);
        let mut inputs = params
            .iter()
            .filter(|(_, typ)| integer(typ))
            .map(|(name, _)| name.clone())
            .collect();
        for stmt in body {
            crate::core_opt::map_stmt_exprs_mut(stmt, &mut |expr| {
                lower(expr, &inputs, &functions);
            });
            if let Stmt::Let(local, typ, value) = stmt
                && typ.as_ref().is_none_or(integer)
                && integer_value(value, &inputs, &functions, typ.is_some())
            {
                inputs.insert(local.clone());
            }
        }
    }
}

// Only source-owned operands qualify. A call or parameter returning Result<i64, E>
// otherwise looks exactly like i64 by the time widths are normalized.
fn integer_value(
    expr: &Expr,
    params: &HashSet<String>,
    functions: &HashSet<String>,
    contextual: bool,
) -> bool {
    match expr {
        Expr::Ident(name) => {
            params.contains(name)
                || name.rsplit_once("::").is_some_and(|(owner, member)| {
                    rust_integer_type_name(owner).is_some()
                        && matches!(member, "MIN" | "MAX" | "BITS")
                })
        }
        Expr::Call { callee, .. } => {
            matches!(callee.as_ref(), Expr::Ident(name) if functions.contains(name))
        }
        Expr::Unary { op, expr }
            if op == "-" || op == crate::core_ir::rust_references::NEGATE_VALUE =>
        {
            integer_value(expr, params, functions, contextual)
        }
        Expr::Unary { op, expr } if matches!(expr.as_ref(), Expr::IntLit(_)) => {
            (contextual
                && matches!(
                    op.as_str(),
                    "rust-integer-literal" | "rust-integer-literal-magnitude"
                ))
                || op
                    .strip_prefix("rust-integer-literal-")
                    .is_some_and(|name| {
                        matches!(name, "usize" | "isize")
                            || crate::core_ir::integer_spec(name).is_some()
                    })
        }
        _ => false,
    }
}

fn lower(expr: &mut Expr, params: &HashSet<String>, functions: &HashSet<String>) {
    let Expr::Call { callee, args } = expr else {
        return;
    };
    let Expr::Ident(name) = callee.as_mut() else {
        return;
    };
    let Some(target) = name.strip_prefix(OK).or_else(|| name.strip_prefix(OR)) else {
        return;
    };
    if !integer_value(&args[0], params, functions, false)
        || args
            .get(1)
            .is_some_and(|value| !integer_value(value, params, functions, true))
    {
        *name = ResolutionFailure::Unsupported(
            "primitive TryFrom requires a proven integer source and default".into(),
        )
        .symbol();
        return;
    }
    *expr = checked_cast(target, args.remove(0), args.pop());
}

pub(super) fn checked_cast(target: &str, value: Expr, default: Option<Expr>) -> Expr {
    let source = "#try-from-source";
    let mut body = vec![Stmt::Let(source.into(), None, value)];
    let cast = Expr::Unary {
        op: format!("rust-integer-value-{target}"),
        expr: Box::new(Expr::Unary {
            op: format!("numeric-cast-{target}"),
            expr: Box::new(Expr::Ident(source.into())),
        }),
    };
    let (success, failure) = if let Some(default) = default {
        // unwrap_or evaluates the default even on success, after the receiver.
        let fallback = "#try-from-default";
        body.push(Stmt::Let(
            fallback.into(),
            Some(Typ::Named(format!("#rust-integer-{target}"))),
            default,
        ));
        (cast, Expr::Ident(fallback.into()))
    } else {
        (
            Expr::Call {
                callee: Box::new(Expr::Ident(rust_options::SOME.into())),
                args: vec![cast],
            },
            Expr::Call {
                callee: Box::new(Expr::Ident(rust_options::NONE.into())),
                args: vec![],
            },
        )
    };
    Expr::Block {
        body,
        result: Some(Box::new(Expr::Conditional {
            cond: Box::new(Expr::Unary {
                op: format!("rust-integer-fits-{target}"),
                expr: Box::new(Expr::Ident(source.into())),
            }),
            then_expr: Box::new(success),
            else_expr: Box::new(failure),
        })),
    }
}
