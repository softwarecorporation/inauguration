//! Resolve `?` at its evaluation point before private source signatures are discarded.
use super::*;
use crate::core_ir::{rust_options, rust_references, type_proofs::ResolutionFailure};

mod tied_views;

pub(super) const MAP_TRIM: &str = "#rust-map-str-trim";
pub(super) const MAP_OWNED: &str = "#rust-map-owned-text";
pub(super) const MAP_TRAIT: &str = "#rust-map-str-trait";
pub(super) const STR_CALLBACK: &str = "#rust-str-callback:";
pub(super) const OK_RETURN: &str = "#rust-ok-return";
pub(super) const INTO_ERROR: &str = "#rust-option-into-error";
pub(super) const STRING_ERROR: &str = "#rust-option-string-error";

#[derive(Clone, PartialEq)]
enum Carrier {
    // A constructor can be known to be Some/None before its payload is inferred.
    Owned(Option<Typ>),
    Borrowed {
        payload: Typ,
        mutable: bool,
    },
    View(Typ),
    StoredResult(Typ, Typ),
    SuccessRecord(Typ),
    ResultCall {
        source_ok: Typ,
        source_error: Typ,
        error: Option<Typ>,
        record: bool,
    },
    MappedError,
    SharedSlice {
        source: Typ,
        item: Typ,
    },
    Integer(String),
    Boolean,
    Text(Typ),
    Other,
}

impl Carrier {
    fn record_call(&self) -> bool {
        matches!(self, Self::ResultCall { record: true, .. })
    }

    fn requires_handling(&self) -> bool {
        matches!(self, Self::ResultCall { source_error, record, .. }
            if *record || source_owned_string(source_error))
    }

    fn join(self, other: Self) -> Self {
        match (self, other) {
            (a, b) if a == b => a,
            // A join cannot hide a call which still needs to be handled.
            (a, _) if a.record_call() => a,
            (_, b) if b.record_call() => b,
            (Self::Owned(_), Self::Owned(_)) => Self::Owned(None),
            _ => Self::Other,
        }
    }

    fn from_type(typ: &Typ) -> Self {
        if *typ == Typ::Bool {
            return Self::Boolean;
        }
        if crate::core_ir::string_view(typ) {
            return Self::Text(typ.clone());
        }
        let Typ::Named(name) = typ else {
            return Self::Other;
        };
        if crate::core_ir::rust_integer_type_name(name).is_some() {
            Self::Integer(name.clone())
        } else if let Some(payload) = rust_options::payload(name) {
            Self::Owned(Some(payload))
        } else if let Some((success, error)) = stored_results::payloads(typ) {
            Self::StoredResult(success, error)
        } else if let Some(item) = rust_options::lookup_view(typ) {
            Self::SharedSlice {
                source: typ.clone(),
                item,
            }
        } else if let Some(reference) = rust_references::decode(name)
            && let Typ::Named(owner) = &reference.referent
            && let Some(payload) = rust_options::payload(owner)
        {
            Self::Borrowed {
                payload,
                mutable: reference.mutable,
            }
        } else if let Some(referent) = rust_references::view_read_type(typ) {
            Self::View(referent)
        } else {
            Self::Other
        }
    }

    // Result<Option<T>, E> can have the same runtime carrier as Option<T>.
    fn source(source: &Typ, runtime: &Typ) -> Self {
        let carrier = Self::from_type(runtime);
        if carrier != Self::Other && collections::storage(source).as_ref() == Some(runtime) {
            carrier
        } else {
            Self::Other
        }
    }
}

type Locals = HashMap<String, Carrier>;

fn checked_method(name: &str) -> bool {
    crate::core_ir::receiver_name(name)
        .and_then(rust_options::CheckedInteger::parse)
        .is_some()
}

fn pattern_scope(locals: &Locals, pattern: &str) -> Locals {
    let mut names = HashSet::new();
    crate::core_bindings::reserve_pattern(pattern, &mut names);
    let mut scope = locals.clone();
    scope.extend(names.into_iter().map(|name| (name, Carrier::Other)));
    scope
}

fn strip_ok_returns(decls: &mut [Decl]) {
    crate::core_opt::map_decl_exprs_mut(decls, &mut |expr| {
        let replacement = if let Expr::Unary { op, expr: inner } = expr
            && op.as_str() == OK_RETURN
        {
            Some(std::mem::replace(inner.as_mut(), Expr::UnitLit))
        } else {
            None
        };
        if let Some(value) = replacement {
            *expr = value;
        }
    });
}

pub(super) fn lower(
    file: &syn::File,
    decls: &mut [Decl],
    checked_callers: &mut HashMap<String, usize>,
    captured: &HashSet<String>,
) {
    let views = tied_views::resolve(file, decls);
    let (signatures, checked_results, consumers) = {
        let mut calls_by_decl: Vec<(bool, HashSet<&str>)> = Vec::with_capacity(decls.len());
        let mut signatures = HashMap::new();
        let mut checked_results = HashSet::new();
        for decl in decls.iter() {
            let Decl::Function {
                name,
                params,
                body,
                type_params,
                ret,
                ..
            } = decl
            else {
                calls_by_decl.push((false, HashSet::new()));
                continue;
            };
            let mut calls = HashSet::new();
            let effects = crate::core_effects::scan_body(body, &mut calls, false);
            if let Some(sources) = views.get(name) {
                signatures.insert(name.clone(), (Carrier::from_type(ret), sources.clone()));
            } else if type_params.is_empty()
                && let Some(signature) = source_signature(body)
                && signature.ordinary_rust_form()
            {
                let result =
                    if let Some((source_ok, source_error)) = source_result(&signature.result) {
                        let error = collections::storage(&source_error);
                        let record = body.iter().any(record_result_marker);
                        // A wrapper or direct match can forward or discard this call's
                        // error. Seed view-borrowing and captured Result functions, then
                        // close over every reachable Result callee including cold arms.
                        if captured.contains(name)
                            || record
                            || (source_direct_result(&signature.result, None).is_some()
                                && (params.iter().zip(&signature.parameters).any(
                                    |((_, runtime), source)| {
                                        rust_options::text_option(runtime)
                                            && rust_options::accepts_view(source, runtime)
                                    },
                                ) || (params
                                    .iter()
                                    .any(|(_, runtime)| *runtime == rust_options::owned_string())
                                    && calls.iter().any(|callee| {
                                        crate::core_ir::receiver_name(callee) == Some("as_deref")
                                    }))))
                        {
                            checked_results.insert(name.clone());
                        }
                        Carrier::ResultCall {
                            source_ok,
                            source_error,
                            error,
                            record,
                        }
                    } else {
                        Carrier::source(&signature.result, ret)
                    };
                signatures.insert(name.clone(), (result, signature.parameters));
            }
            calls_by_decl.push((effects, calls));
        }
        let calls_by_name: HashMap<&str, &HashSet<&str>> = decls
            .iter()
            .zip(&calls_by_decl)
            .filter_map(|(decl, (_, calls))| match decl {
                Decl::Function { name, .. } => Some((name.as_str(), calls)),
                _ => None,
            })
            .collect();
        let mut pending: Vec<String> = checked_results.iter().cloned().collect();
        while let Some(caller) = pending.pop() {
            let Some(callees) = calls_by_name.get(caller.as_str()) else {
                continue;
            };
            for callee in *callees {
                if matches!(
                    signatures.get(*callee),
                    Some((Carrier::ResultCall { .. }, _))
                ) && checked_results.insert((*callee).to_owned())
                {
                    pending.push((*callee).to_owned());
                }
            }
        }
        let consumers: Vec<_> = decls
            .iter()
            .zip(&calls_by_decl)
            .enumerate()
            .filter_map(|(index, (decl, (effects, calls)))| {
                let Decl::Function { name, .. } = decl else {
                    return None;
                };
                (views.contains_key(name)
                    || checked_results.contains(name)
                    || *effects
                    || calls.contains(MAP_TRIM)
                    || calls.contains(MAP_OWNED)
                    || calls.contains(MAP_TRAIT)
                    || calls.contains(FORMAT_VALUE)
                    || calls.contains(INTO_ERROR)
                    || calls.contains(STRING_ERROR)
                    || calls.iter().any(|name| {
                        name.starts_with(integer_try::MAPPED)
                            || signatures
                                .get(*name)
                                .is_some_and(|(result, _)| result.requires_handling())
                            || checked_method(name)
                            || matches!(
                                crate::core_ir::receiver_name(name),
                                Some(
                                    "find_map"
                                        | "and_then"
                                        | "is_none_or"
                                        | "is_some_and"
                                        | "filter"
                                        | "or_else"
                                        | "unwrap_or"
                                        | "unwrap_or_else"
                                        | "map"
                                        | "find"
                                        | "ok"
                                        | "ok_or"
                                        | "to_string"
                                )
                            )
                    }))
                .then_some(index)
            })
            .collect();
        (signatures, checked_results, consumers)
    };
    if consumers.is_empty() {
        strip_ok_returns(decls);
        return;
    }
    // A lowered global can carry only the success slot of a Result. Keep
    // just scalar constants whose source type establishes that distinction.
    let constants = file
        .items
        .iter()
        .filter_map(|item| {
            let syn::Item::Const(declaration) = item else {
                return None;
            };
            if type_aliases::item_presence(item) != type_aliases::Presence::Active {
                return None;
            }
            let typ = type_aliases::source_signature_type(&declaration.ty).ok()?;
            rust_options::copy_scalar(&typ)
                .then(|| (declaration.ident.to_string(), Carrier::from_type(&typ)))
        })
        .collect();
    for index in consumers {
        let Decl::Function {
            name, params, body, ..
        } = &mut decls[index]
        else {
            continue;
        };
        let Some((result, sources)) = signatures.get(name) else {
            continue;
        };
        let (source_ok, source_error, result_error) = match result {
            Carrier::ResultCall {
                source_ok,
                source_error,
                error,
                ..
            } => (Some(source_ok), Some(source_error), error.as_ref()),
            _ => (None, None, None),
        };
        let mut locals: HashMap<_, _> = params
            .iter()
            .zip(sources)
            .map(|((name, runtime), typ)| {
                let carrier = if result.record_call()
                    && source_ok == Some(typ)
                    && collections::storage(typ).as_ref() == Some(runtime)
                {
                    Carrier::SuccessRecord(typ.clone())
                } else {
                    Carrier::source(typ, runtime)
                };
                (name.clone(), carrier)
            })
            .collect();
        let tied_return = matches!(result, Carrier::Owned(Some(text))
            if *text == rust_references::shared_str()
                && matches!(params.as_slice(), [(input, _)]
                    if matches!(locals.get(input), Some(Carrier::Text(t)) if t == text)))
            && tied_views::elided_return(file, name);
        Lowering {
            signatures: &signatures,
            constants: &constants,
            receiver_fields: HashMap::new(),
            shared_fields: HashMap::new(),
            self_i64_sources: HashSet::new(),
            result,
            tied_return,
            source_ok,
            source_error,
            result_error,
            check_error: checked_results.contains(name),
            in_try_body: false,
            propagated: checked_callers.get_mut(name),
        }
        .statements(body, &mut locals);
    }
    strip_ok_returns(decls);
}

// Receiver methods have no function-item signature. Resolve their fields in
// the declaring module, while aliases and standard type owners are in scope.
pub(super) fn lower_method(file: &syn::File, implementation: &syn::ItemImpl, decl: &mut Decl) {
    let Decl::Function {
        name,
        params,
        ret,
        body,
        type_params,
    } = decl
    else {
        return;
    };
    if !type_params.is_empty()
        || implementation.trait_.is_some()
        || source_signature(body).is_some()
    {
        return;
    }
    let mut calls = HashSet::new();
    let propagates = crate::core_effects::scan_body(body, &mut calls, false);
    let maps_text = calls.contains(MAP_TRIM)
        || calls.contains(MAP_OWNED)
        || calls.contains(MAP_TRAIT)
        || calls.contains(FORMAT_VALUE);
    let checked = calls.iter().any(|name| checked_method(name));
    let converts_result = calls
        .iter()
        .any(|name| crate::core_ir::receiver_name(name) == Some("ok"));
    if !(maps_text
        || (propagates || checked || converts_result)
            && matches!(Carrier::from_type(ret), Carrier::Owned(_)))
    {
        return;
    }
    let Some(method) = implementation.items.iter().find_map(|item| match item {
        syn::ImplItem::Fn(method)
            if impl_method_symbol(implementation, &method.sig.ident) == *name
                && type_aliases::attrs_presence(&method.attrs)
                    == type_aliases::Presence::Active =>
        {
            Some(method)
        }
        _ => None,
    }) else {
        return;
    };
    let syn::ReturnType::Type(_, output) = &method.sig.output else {
        return;
    };
    let result = type_aliases::source_signature_type(output)
        .map_or(Carrier::Other, |source| Carrier::source(&source, ret));
    if method.sig.asyncness.is_some() || !matches!(result, Carrier::Owned(_)) && !maps_text {
        return;
    }
    let mut locals = Locals::new();
    for ((name, runtime), input) in params.iter().zip(&method.sig.inputs) {
        if let syn::FnArg::Typed(arg) = input
            && let Ok(source) = type_aliases::source_signature_type(&arg.ty)
        {
            locals.insert(name.clone(), Carrier::source(&source, runtime));
        }
    }
    // A checked operand can itself come from `self.method(x)?`. Only a
    // by-value inherent method on this same owner proves its source result.
    let mut self_i64_sources = HashSet::new();
    if checked
        && propagates
        && method
            .sig
            .receiver()
            .is_some_and(|r| r.reference.is_none() && r.colon_token.is_none())
    {
        let signed = Typ::Named(rust_options::I64.into());
        let result = rust_options::typ(signed.clone());
        for member in &implementation.items {
            if let syn::ImplItem::Fn(f) = member
                && type_aliases::attrs_presence(&f.attrs) == type_aliases::Presence::Active
                && f.sig.generics.params.is_empty()
                && f.sig.generics.where_clause.is_none()
                && f.sig.asyncness.is_none()
                && f.sig.unsafety.is_none()
                && f.sig.abi.is_none()
                && f.sig.variadic.is_none()
                && f.sig.inputs.len() == 2
                && f.sig
                    .receiver()
                    .is_some_and(|r| r.reference.is_none() && r.colon_token.is_none())
                && let syn::FnArg::Typed(arg) = &f.sig.inputs[1]
                && type_aliases::source_signature_type(&arg.ty).as_ref() == Ok(&signed)
                && let syn::ReturnType::Type(_, output) = &f.sig.output
                && let Ok(source) = type_aliases::source_signature_type(output)
                && collections::storage(&source).as_ref() == Some(&result)
            {
                self_i64_sources.insert(f.sig.ident.to_string());
            }
        }
    }
    let mut receiver_fields = HashMap::new();
    let mut shared_fields = HashMap::new();
    if let Some(receiver) = method.sig.receiver()
        && let syn::Type::Path(path) = implementation.self_ty.as_ref()
        && let Some(owner) = path.path.get_ident()
        && let Some(record) = file.items.iter().find_map(|item| match item {
            syn::Item::Struct(record)
                if record.ident == *owner
                    && type_aliases::item_presence(item) == type_aliases::Presence::Active =>
            {
                Some(record)
            }
            _ => None,
        })
    {
        // A by-value trait method is considered before the inherent method's
        // autoref. Leave competing implementations to ordinary dot lookup.
        let shared = receiver.reference.is_some()
            && receiver.mutability.is_none()
            && !file.items.iter().any(|item| {
                matches!(item, syn::Item::Impl(i) if i.trait_.is_some()
                    && i.items.iter().any(|member| matches!(member, syn::ImplItem::Fn(f)
                        if f.sig.ident == "as_ref" && f.sig.receiver().is_some_and(|r| r.reference.is_none()))))
            });
        for field in &record.fields {
            if let Some(ident) = &field.ident
                && type_aliases::attrs_presence(&field.attrs) == type_aliases::Presence::Active
                && let Ok(source) = type_aliases::source_signature_type(&field.ty)
                && let Carrier::Owned(Some(payload)) =
                    Carrier::source(&source, &rust_struct_field_type(&field.ty))
            {
                if shared {
                    shared_fields.insert(ident.to_string(), payload.clone());
                }
                let copy = matches!(&payload, Typ::Int | Typ::Bool)
                    || matches!(&payload, Typ::Named(name) if crate::core_ir::rust_integer_type_name(name).is_some());
                if receiver.reference.is_none() || copy {
                    receiver_fields.insert(ident.to_string(), payload);
                }
            }
        }
    }
    Lowering {
        signatures: &HashMap::new(),
        constants: &HashMap::new(),
        receiver_fields,
        shared_fields,
        self_i64_sources,
        result: &result,
        tied_return: false,
        source_ok: None,
        source_error: None,
        result_error: None,
        check_error: false,
        in_try_body: false,
        propagated: None,
    }
    .statements(body, &mut locals);
}

struct Lowering<'a> {
    signatures: &'a HashMap<String, (Carrier, Vec<Typ>)>,
    constants: &'a Locals,
    receiver_fields: HashMap<String, Typ>,
    shared_fields: HashMap<String, Typ>,
    self_i64_sources: HashSet<String>,
    result: &'a Carrier,
    tied_return: bool,
    source_ok: Option<&'a Typ>,
    source_error: Option<&'a Typ>,
    result_error: Option<&'a Typ>,
    check_error: bool,
    in_try_body: bool,
    propagated: Option<&'a mut usize>,
}

pub(super) fn method_args<'a>(expr: &'a Expr, method: &str) -> Option<&'a [Expr]> {
    let Expr::Call { callee, args } = expr else {
        return None;
    };
    let Expr::Ident(name) = callee.as_ref() else {
        return None;
    };
    let actual = crate::core_ir::receiver_name(name)
        .or_else(|| name.strip_prefix(crate::core_ir::RUST_CHAR_PATTERN));
    (actual == Some(method)).then_some(args)
}

// Fuse the read-only closure while its binder and captured &str are distinct.
// The first matching pattern wins, even when it leaves an empty string.
fn strip_search(expr: &Expr, locals: &Locals) -> Option<Expr> {
    let [
        iterator,
        Expr::Closure {
            params, ret, body, ..
        },
    ] = method_args(expr, "find_map")?
    else {
        return None;
    };
    let (iterator, reverse) = match method_args(iterator, "rev") {
        Some([iter]) => (iter, true),
        _ => (iterator, false),
    };
    let [Expr::Ident(slice)] = method_args(iterator, "iter")? else {
        return None;
    };
    let Carrier::SharedSlice { item, .. } = locals.get(slice)? else {
        return None;
    };
    let [(param, annotation)] = params.as_slice() else {
        return None;
    };
    let text = rust_references::shared_str();
    let option = rust_options::typ(text.clone());
    let inferred = Typ::Generic("_".into());
    if rust_references::view_read_type(item).as_ref() != Some(&text)
        || annotation != &inferred && annotation != item
        || ret != &inferred && ret != &option
    {
        return None;
    }
    let [Stmt::Return(Some(call))] = body.as_slice() else {
        return None;
    };
    let (prefix, args) = method_args(call, "strip_prefix")
        .map(|args| (true, args))
        .or_else(|| method_args(call, "strip_suffix").map(|args| (false, args)))?;
    let [Expr::Ident(input), pattern] = args else {
        return None;
    };
    let pattern = match pattern {
        Expr::Unary { op, expr } if op == "*" => expr.as_ref(),
        other => other,
    };
    if input == param
        || locals.get(input) != Some(&Carrier::Text(text))
        || !matches!(pattern, Expr::Ident(id) if id == param)
    {
        return None;
    }
    // Indexing a slice of &str reads exactly the shared reference that
    // dereferencing the iterator's &&str would give the pattern matcher.
    Some(search(slice, Expr::IntLit(0), reverse, |pattern| {
        rust_options::strip_str(prefix, Expr::Ident(input.clone()), pattern).0
    }))
}

// `iter().skip(i).map(|s| s.trim()).find(|s| !s.is_empty())` borrows the
// chosen string, not the iterator. Start at i rather than adding to it: even
// usize::MAX must produce None without touching any element.
fn nonempty_text(expr: &Expr, locals: &Locals) -> Option<Expr> {
    let [map, predicate] = method_args(expr, "find")? else {
        return None;
    };
    let [source, transform] = method_args(map, "map")? else {
        return None;
    };
    let (iter, start) = match method_args(source, "skip") {
        Some([iter, start @ Expr::Ident(id)]) if matches!(locals.get(id), Some(Carrier::Integer(name)) if name == "#rust-integer-usize") => {
            (iter, start.clone())
        }
        None => (source, Expr::IntLit(0)),
        _ => return None,
    };
    let [Expr::Ident(slice)] = method_args(iter, "iter")? else {
        return None;
    };
    let Carrier::SharedSlice { item, .. } = locals.get(slice)? else {
        return None;
    };
    let text = rust_references::shared_str();
    if rust_references::view_read_type(item).as_ref() != Some(&text) {
        return None;
    }
    for (callback, method) in [(transform, "trim"), (predicate, "is_empty")] {
        let Expr::Closure {
            params, ret, body, ..
        } = callback
        else {
            return None;
        };
        let [(arg, annotation)] = params.as_slice() else {
            return None;
        };
        let inferred = Typ::Generic("_".into());
        if annotation != &inferred && annotation != item || *ret != inferred {
            return None;
        }
        let [Stmt::Return(Some(value))] = body.as_slice() else {
            return None;
        };
        let call = if method == "is_empty" {
            let Expr::Unary { op, expr } = value else {
                return None;
            };
            if op != "complement" {
                return None;
            }
            expr.as_ref()
        } else {
            value
        };
        if !matches!(method_args(call,method), Some([Expr::Ident(id)]) if id==arg) {
            return None;
        }
    }
    Some(search(slice, start, false, |item| {
        let local = "#trimmed-item";
        let call = |name: &str, args| Expr::Call {
            callee: Box::new(Expr::Ident(name.into())),
            args,
        };
        Expr::Block {
            body: vec![Stmt::Let(
                local.into(),
                Some(text),
                call(
                    &format!("{}trim", crate::core_ir::METHOD_PREFIX),
                    vec![item],
                ),
            )],
            result: Some(Box::new(Expr::Conditional {
                cond: Box::new(call(
                    &format!("{}is_empty", crate::core_ir::METHOD_PREFIX),
                    vec![Expr::Ident(local.into())],
                )),
                then_expr: Box::new(call(rust_options::NONE, vec![])),
                else_expr: Box::new(call(rust_options::SOME, vec![Expr::Ident(local.into())])),
            })),
        }
    }))
}

fn search(slice: &str, start: Expr, reverse: bool, map: impl FnOnce(Expr) -> Expr) -> Expr {
    let found = "#find-map-result";
    let index = "#find-map-index";
    let length = "#find-map-length";
    let id = |name: &str| Expr::Ident(name.into());
    let binary = |op: &str, lhs, rhs| Expr::Binary {
        op: op.into(),
        lhs: Box::new(lhs),
        rhs: Box::new(rhs),
    };
    let at = if reverse {
        binary("-", binary("-", id(length), Expr::IntLit(1)), id(index))
    } else {
        id(index)
    };
    let pattern = Expr::Index {
        base: Box::new(id(slice)),
        index: Box::new(at),
    };
    let word = Typ::Named("#rust-integer-usize".into());
    Expr::Block {
        body: vec![
            Stmt::Let(
                found.into(),
                Some(rust_options::typ(rust_references::shared_str())),
                Expr::Call {
                    callee: Box::new(id(rust_options::NONE)),
                    args: vec![],
                },
            ),
            Stmt::Let(
                length.into(),
                Some(word.clone()),
                Expr::Unary {
                    op: "rust-integer-value-usize".into(),
                    expr: Box::new(Expr::Call {
                        callee: Box::new(id("array-len")),
                        args: vec![id(slice)],
                    }),
                },
            ),
            Stmt::Let(index.into(), Some(word), start),
            Stmt::Loop {
                kind: LoopKind::While,
                cond: Some(binary("<", id(index), id(length))),
                body: vec![
                    Stmt::Assign(found.into(), map(pattern)),
                    Stmt::If {
                        cond: Expr::Field {
                            base: Box::new(id(found)),
                            name: "tag".into(),
                        },
                        then_body: vec![Stmt::Break],
                        else_body: vec![],
                    },
                    Stmt::Assign(index.into(), binary("+", id(index), Expr::IntLit(1))),
                ],
            },
        ],
        result: Some(Box::new(id(found))),
    }
}

fn filter_method_deref(callee: &str, payload: &Typ) -> bool {
    if *payload == rust_references::shared_str() {
        return match crate::core_ir::receiver_name(callee) {
            Some(
                "starts_with" | "ends_with" | "contains" | "strip_prefix" | "strip_suffix"
                | "split_once" | "rsplit_once" | "trim" | "replace" | "len" | "is_empty"
                | "to_string" | "lines",
            ) => true,
            _ => matches!(
                callee.strip_prefix(crate::core_ir::RUST_CHAR_PATTERN),
                Some(
                    "starts_with"
                        | "ends_with"
                        | "contains"
                        | "strip_prefix"
                        | "strip_suffix"
                        | "split_once"
                        | "rsplit_once"
                )
            ),
        };
    }
    matches!(payload, Typ::Named(name) if crate::core_ir::rust_integer_type_name(name).is_some())
        && checked_method(callee)
}

// Keep the filter parameter's borrow depth (&T) while auto-dereferencing only
// the immediate receiver of supported str / checked integer methods.
fn deref_filter_methods(expr: &mut Expr, binding: &str, payload: &Typ) {
    crate::core_opt::map_expr_mut(expr, &mut |node| {
        if let Expr::Call { callee, args } = node
            && let Expr::Ident(name) = callee.as_ref()
            && filter_method_deref(name, payload)
            && let Some(receiver) = args.first_mut()
            && matches!(receiver, Expr::Ident(id) if id == binding)
        {
            *receiver = Expr::Unary {
                op: rust_references::VIEW_READ.into(),
                expr: Box::new(Expr::Ident(binding.into())),
            };
        }
    });
}

// Only inline a closure whose return target cannot be confused with the
// surrounding function. A block with a return or `?` needs its own frame.
impl Lowering<'_> {
    fn lazy_option(
        &mut self,
        method: &str,
        receiver: &mut Expr,
        payload: &Typ,
        callback: &Expr,
        locals: &Locals,
    ) -> Option<(Expr, Carrier)> {
        let Expr::Closure {
            params, ret, body, ..
        } = callback
        else {
            return None;
        };
        fn expression_only(expr: &Expr) -> bool {
            if matches!(
                expr,
                Expr::Block { .. } | Expr::Closure { .. } | Expr::MatchValue { .. }
            ) {
                return false;
            }
            let mut valid = true;
            crate::core_ir::for_each_expr_child(expr, &mut |child| valid &= expression_only(child));
            valid
        }
        let option = rust_options::typ(payload.clone());
        let inferred = Typ::Generic("_".into());
        let value = match body.as_slice() {
            [Stmt::Return(Some(value))] if expression_only(value) => value.clone(),
            _ if method == "or_else"
                && params.is_empty()
                && (ret == &inferred || ret == &option) =>
            {
                // `?` returns from the callback, not the caller. Keep an actual
                // closure call on the None branch and give it its own result.
                let mut assigned = HashSet::new();
                for stmt in body {
                    crate::core_opt::collect_assigned_names(stmt, &mut assigned);
                }
                // A shared slice can travel as a normal call argument. It must
                // never be copied into the scalar closure environment.
                let mut params = vec![];
                let mut args = vec![];
                for name in crate::lower_core::collect_free_vars(body, &[]) {
                    if let Some(Carrier::SharedSlice { source, .. }) = locals.get(&name) {
                        if assigned.contains(&name) {
                            return None;
                        }
                        params.push((name.clone(), source.clone()));
                        args.push(Expr::Ident(name));
                    }
                }
                if args.is_empty() {
                    return None;
                }
                let mut body = body.clone();
                Lowering {
                    signatures: self.signatures,
                    constants: self.constants,
                    receiver_fields: self.receiver_fields.clone(),
                    shared_fields: self.shared_fields.clone(),
                    self_i64_sources: self.self_i64_sources.clone(),
                    result: &Carrier::Owned(Some(payload.clone())),
                    tied_return: false,
                    source_ok: None,
                    source_error: None,
                    result_error: None,
                    check_error: false,
                    in_try_body: false,
                    propagated: None,
                }
                .statements(&mut body, &mut locals.clone());
                let call = Expr::Call {
                    callee: Box::new(Expr::Closure {
                        params,
                        ret: option.clone(),
                        body,
                        captures: vec![],
                    }),
                    args,
                };
                // The generic pass joins the branches before resolving calls
                // through closures. Keep the callback's checked return type.
                let fallback = "#option-callback-result";
                Expr::Block {
                    body: vec![Stmt::Let(fallback.into(), Some(option.clone()), call)],
                    result: Some(Box::new(Expr::Ident(fallback.into()))),
                }
            }
            _ => return None,
        };
        let local = "#lazy-option";
        let field = |name: &str| Expr::Field {
            base: Box::new(Expr::Ident(local.into())),
            name: name.into(),
        };
        let original = Expr::Ident(local.into());
        let mut result = Carrier::Owned(Some(payload.clone()));
        let (cond, present, fallback) = match (method, params.as_slice()) {
            ("map" | "and_then" | "is_some_and" | "is_none_or", [(binding, annotation)])
                if annotation == &inferred || annotation == payload =>
            {
                let input = Carrier::from_type(payload);
                // A strip borrows its receiver, never its pattern. Keep the
                // original view's lifetime and reject unrelated captures.
                let strips_input = method == "and_then"
                    && *payload == rust_references::shared_str()
                    && annotation == &inferred
                    && ret == &inferred
                    && matches!(method_args(&value, "strip_prefix")
                        .or_else(|| method_args(&value, "strip_suffix")),
                        Some([Expr::Ident(id), _]) if id == binding);
                if !matches!(input, Carrier::Integer(_)) && !strips_input {
                    return None;
                }
                let mut scope = locals.clone();
                scope.insert(binding.clone(), input.clone());
                let mut mapped = value;
                let actual = self.expression(&mut mapped, &scope);
                // Check the callback even on None, but run it only on Some.
                // A same-width map or chain can forward the original None.
                let fallback = match method {
                    "map" if actual == input && (ret == &inferred || ret == payload) => {
                        mapped = Expr::Call {
                            callee: Box::new(Expr::Ident(rust_options::SOME.into())),
                            args: vec![mapped],
                        };
                        original
                    }
                    "and_then" if actual == result && (ret == &inferred || ret == &option) => {
                        original
                    }
                    "is_some_and" | "is_none_or"
                        if actual == Carrier::Boolean
                            && (ret == &inferred || ret == &Typ::Bool) =>
                    {
                        result = Carrier::Boolean;
                        Expr::BoolLit(method == "is_none_or")
                    }
                    _ => return None,
                };
                (
                    field("tag"),
                    Expr::Block {
                        body: vec![Stmt::Let(
                            binding.clone(),
                            Some(payload.clone()),
                            field("value"),
                        )],
                        result: Some(Box::new(mapped)),
                    },
                    fallback,
                )
            }
            ("unwrap_or_else", []) if ret == &inferred || ret == payload => {
                // A literal path borrows static text, never a closure local.
                let Expr::Call { callee, args } = &value else {
                    return None;
                };
                if payload != &rust_references::shared_path()
                    || !matches!(callee.as_ref(), Expr::Ident(name) if name == rust_references::PATH_VIEW)
                    || !matches!(args.as_slice(), [Expr::Unary { op, expr }]
                        if op == rust_references::SHARED_VALUE && matches!(expr.as_ref(), Expr::StringLit(_)))
                {
                    return None;
                }
                result = Carrier::from_type(payload);
                (field("tag"), field("value"), value)
            }
            ("or_else", []) if ret == &inferred || ret == &option => {
                let mut fallback = value;
                self.expression(&mut fallback, locals);
                (field("tag"), original, fallback)
            }
            ("filter", [(binding, annotation)]) if ret == &inferred || ret == &Typ::Bool => {
                let view =
                    rust_references::value_type(rust_references::SHARED_VALUE, payload.clone())?;
                if annotation != &inferred && annotation != &view {
                    return None;
                }
                let mut check = value;
                deref_filter_methods(&mut check, binding, payload);
                let mut scope = locals.clone();
                scope.insert(binding.clone(), Carrier::from_type(&view));
                self.expression(&mut check, &scope);
                let borrow = Expr::Unary {
                    op: rust_references::SHARED_VALUE.into(),
                    expr: Box::new(Expr::Call {
                        callee: Box::new(Expr::Ident(crate::core_ir::BORROW.into())),
                        args: vec![field("value")],
                    }),
                };
                let predicate = Expr::Block {
                    body: vec![Stmt::Let(binding.clone(), Some(view), borrow)],
                    result: Some(Box::new(check)),
                };
                (
                    Expr::Binary {
                        op: "&&".into(),
                        lhs: Box::new(field("tag")),
                        rhs: Box::new(predicate),
                    },
                    original,
                    Expr::Call {
                        callee: Box::new(Expr::Ident(rust_options::NONE.into())),
                        args: vec![],
                    },
                )
            }
            _ => return None,
        };
        Some((
            Expr::Block {
                body: vec![Stmt::Let(
                    local.into(),
                    Some(option),
                    std::mem::replace(receiver, Expr::UnitLit),
                )],
                result: Some(Box::new(Expr::Conditional {
                    cond: Box::new(cond),
                    then_expr: Box::new(present),
                    else_expr: Box::new(fallback),
                })),
            },
            result,
        ))
    }

    fn parse_index(&mut self, expr: &mut Expr, locals: &Locals, inferred: bool) -> Option<Carrier> {
        let text = integer_parse::usize_source(expr, inferred)?;
        if self.expression(text, locals) != Carrier::Text(rust_references::shared_str()) {
            return Some(Carrier::Other);
        }
        *expr = Expr::Call {
            callee: Box::new(Expr::Ident(integer_parse::USIZE_OPTION.into())),
            args: vec![std::mem::replace(text, Expr::UnitLit)],
        };
        Some(Carrier::Owned(Some(Typ::Named(
            "#rust-integer-usize".into(),
        ))))
    }

    fn expression(&mut self, expr: &mut Expr, locals: &Locals) -> Carrier {
        if let Some(index) = self.parse_index(expr, locals, false) {
            return index;
        }
        // Stored Results have an initialized scalar success slot even on Err.
        // Only project a stable binding: a call must run once under its handler.
        if let Some([receiver @ Expr::Ident(local)]) = method_args(expr, "ok")
            && let Some(Carrier::StoredResult(success, _)) = locals.get(local)
            && let Typ::Named(name) = rust_options::typ(success.clone())
        {
            // Each block owns a fresh binding. Moving the whole Result consumes
            // a non-Copy error even when only the success slot is projected.
            let temp = "#rust-ok-receiver";
            let field = |name: &str| Expr::Field {
                base: Box::new(Expr::Ident(temp.into())),
                name: name.into(),
            };
            *expr = Expr::Block {
                body: vec![Stmt::Let(temp.into(), None, receiver.clone())],
                result: Some(Box::new(Expr::StructInit {
                    name,
                    fields: vec![("tag".into(), field("_0")), ("value".into(), field("_1"))],
                })),
            };
            return Carrier::Owned(Some(success.clone()));
        }
        if let Expr::Call { callee, args } = expr
            && let Expr::Ident(name) = callee.as_mut()
            && (name == FORMAT_VALUE || crate::core_ir::receiver_name(name) == Some("to_string"))
            && let [receiver] = args.as_mut_slice()
        {
            if matches!(self.expression(receiver, locals), Carrier::Integer(kind) if kind == "#rust-integer-usize")
            {
                *name = integer_parse::USIZE_TEXT.into();
                return Carrier::Text(Typ::String);
            }
            return Carrier::Other;
        }
        if let Some(search) = strip_search(expr, locals).or_else(|| nonempty_text(expr, locals)) {
            *expr = search;
            return Carrier::Owned(Some(rust_references::shared_str()));
        }
        if let Expr::Call { callee, args } = expr
            && let Expr::Ident(name) = callee.as_ref()
            && (matches!(name.as_str(), MAP_TRIM | MAP_OWNED | MAP_TRAIT)
                || crate::core_ir::receiver_name(name) == Some("map"))
            && let [receiver, callback @ ..] = args.as_mut_slice()
        {
            let text = rust_references::shared_str();
            let carrier = self.expression(receiver, locals);
            if let Carrier::Owned(Some(payload)) = &carrier
                && crate::core_ir::receiver_name(name) == Some("map")
                && let [mapper] = callback
                && let Some((mapped, result)) =
                    self.lazy_option("map", receiver, payload, mapper, locals)
            {
                *expr = mapped;
                return result;
            }
            if carrier != Carrier::Owned(Some(text.clone())) {
                return Carrier::Other;
            }
            let owned = name == MAP_OWNED;
            if crate::core_ir::receiver_name(name) == Some("map") {
                let inferred = Typ::Generic("_".into());
                let [
                    Expr::Closure {
                        params, ret, body, ..
                    },
                ] = callback
                else {
                    return Carrier::Other;
                };
                let [(binding, annotation)] = params.as_slice() else {
                    return Carrier::Other;
                };
                if annotation != &inferred && annotation != &text
                    || *ret != inferred && *ret != text
                    || !matches!(body.as_slice(), [Stmt::Return(Some(value))]
                        if matches!(method_args(value, "trim"), Some([Expr::Ident(id)]) if id == binding))
                {
                    return Carrier::Other;
                }
            }
            // Only the live variant holds a string. Construct a fresh None
            // for the owned output: the original still has a borrowed payload.
            let local = "#mapped-text";
            let field = |name: &str| Expr::Field {
                base: Box::new(Expr::Ident(local.into())),
                name: name.into(),
            };
            let target = if name == MAP_TRAIT {
                let [Expr::Ident(symbol)] = callback else {
                    return Carrier::Other;
                };
                symbol.clone()
            } else {
                let method = if owned { "to_string" } else { "trim" };
                format!("{}{method}", crate::core_ir::METHOD_PREFIX)
            };
            let result = if owned { Typ::String } else { text.clone() };
            *expr = Expr::Block {
                body: vec![Stmt::Let(
                    local.into(),
                    Some(rust_options::typ(text)),
                    std::mem::replace(receiver, Expr::UnitLit),
                )],
                result: Some(Box::new(Expr::Conditional {
                    cond: Box::new(field("tag")),
                    then_expr: Box::new(Expr::Call {
                        callee: Box::new(Expr::Ident(rust_options::SOME.into())),
                        args: vec![Expr::Call {
                            callee: Box::new(Expr::Ident(target)),
                            args: vec![field("value")],
                        }],
                    }),
                    else_expr: Box::new(Expr::Call {
                        callee: Box::new(Expr::Ident(rust_options::NONE.into())),
                        args: vec![],
                    }),
                })),
            };
            return Carrier::Owned(Some(result));
        }
        if let Expr::Call { callee, args } = expr
            && let Expr::Ident(name) = callee.as_mut()
            && crate::core_ir::receiver_name(name) == Some("unwrap_or")
            && let [receiver, fallback] = args.as_mut_slice()
        {
            let owner = self.expression(receiver, locals);
            let default = self.expression(fallback, locals);
            // Result<Option<T>, E> shares this storage. Require the original
            // Option before the scoped pass verifies both argument types.
            if let Carrier::Owned(Some(payload)) = owner
                && (rust_options::copy_scalar(&payload)
                    || self.tied_return
                        && payload == rust_references::shared_str()
                        && matches!(default, Carrier::Text(text) if text == payload))
            {
                name.push_str(rust_options::PERMITTED);
                return Carrier::from_type(&payload);
            }
            return Carrier::Other;
        }
        if let Expr::Call { callee, args } = expr
            && let Expr::Ident(name) = callee.as_ref()
            && let Some(
                method @ ("filter" | "or_else" | "unwrap_or_else" | "and_then" | "is_some_and"
                | "is_none_or"),
            ) = crate::core_ir::receiver_name(name)
            && let [receiver, callback] = args.as_mut_slice()
        {
            if let Carrier::Owned(Some(payload)) = self.expression(receiver, locals)
                && let Some((lowered, result)) =
                    self.lazy_option(method, receiver, &payload, callback, locals)
            {
                *expr = lowered;
                return result;
            }
            self.expression(callback, locals);
            return Carrier::Other;
        }
        if let Some(text) = integer_parse::first_line_source(expr) {
            return match self.expression(text, locals) {
                Carrier::Text(_) => Carrier::Owned(Some(rust_references::shared_str())),
                _ => Carrier::Other,
            };
        }
        if let Expr::Call { callee, args } = expr
            && let Expr::Ident(name) = callee.as_mut()
            && let Some(method) = crate::core_ir::receiver_name(name)
            && let [receiver, rest @ ..] = args.as_mut_slice()
        {
            let own_source = matches!(receiver, Expr::Ident(id) if id == "self")
                && self.self_i64_sources.contains(method)
                && rest.len() == 1;
            if own_source
                || rust_options::CheckedInteger::parse(method)
                    .is_some_and(|op| op.rhs_count() == rest.len())
            {
                let owner = if own_source {
                    Carrier::Integer(rust_options::I64.into())
                } else {
                    self.expression(receiver, locals)
                };
                for arg in rest {
                    if self.expression(arg, locals) != owner
                        && !rust_options::unsuffixed_integer_literal(arg)
                    {
                        return Carrier::Other;
                    }
                }
                if let Carrier::Integer(kind) = owner {
                    if !own_source {
                        // A projected Result and a primitive can share storage.
                        // Only a proven source integer reaches primitive dispatch.
                        *name = format!("{kind}::{method}");
                    }
                    return Carrier::Owned(Some(Typ::Named(kind)));
                }
                return Carrier::Other;
            }
        }
        if let Expr::Call { callee, args } = expr
            && let Expr::Ident(name) = callee.as_ref()
            && let Some(
                method @ ("strip_prefix" | "strip_suffix" | "split_once" | "rsplit_once" | "trim"
                | "get" | "first" | "len" | "find"),
            ) = crate::core_ir::receiver_name(name)
                .or_else(|| name.strip_prefix(crate::core_ir::RUST_CHAR_PATTERN))
            && let [receiver, rest @ ..] = args.as_mut_slice()
        {
            let owner = self.expression(receiver, locals);
            for arg in rest.iter_mut() {
                self.expression(arg, locals);
            }
            return match (owner, method) {
                (Carrier::Text(_) | Carrier::SharedSlice { .. }, "len") if rest.is_empty() => {
                    // The length intrinsics return a machine word. Preserve
                    // usize for the scoped operand check after method lookup.
                    *expr = Expr::Unary {
                        op: "rust-integer-value-usize".into(),
                        expr: Box::new(std::mem::replace(expr, Expr::UnitLit)),
                    };
                    Carrier::Integer("#rust-integer-usize".into())
                }
                (Carrier::SharedSlice { item, .. }, "get") if rest.len() == 1 => {
                    Carrier::Owned(Some(item))
                }
                (Carrier::SharedSlice { item, .. }, "first") if rest.is_empty() => {
                    Carrier::Owned(Some(item))
                }
                (Carrier::Text(_), "find") if rest.len() == 1 => {
                    Carrier::Owned(Some(Typ::Named("#rust-integer-usize".into())))
                }
                (Carrier::Text(_), "trim") => Carrier::Text(rust_references::shared_str()),
                (Carrier::Text(_), "split_once" | "rsplit_once") => {
                    Carrier::Owned(Some(rust_options::split_pair()))
                }
                (Carrier::Text(_), "strip_prefix" | "strip_suffix") => {
                    Carrier::Owned(Some(rust_references::shared_str()))
                }
                _ => Carrier::Other,
            };
        }
        if let Some(owner) = rust_options::integer_bound(expr) {
            return Carrier::Integer(owner.into());
        }
        if let Expr::Unary { op, expr: operand } = expr
            && let Some(kind) = op
                .strip_prefix("rust-integer-literal-")
                .or_else(|| op.strip_prefix("rust-integer-value-"))
            && (crate::core_ir::integer_spec(kind).is_some() || matches!(kind, "isize" | "usize"))
        {
            self.expression(operand, locals);
            return Carrier::Integer(format!("#rust-integer-{kind}"));
        }
        match expr {
            Expr::Ident(name) => {
                return locals
                    .get(name)
                    .or_else(|| self.constants.get(name))
                    .cloned()
                    .unwrap_or(Carrier::Other);
            }
            Expr::BoolLit(_) => return Carrier::Boolean,
            Expr::Unary { op, expr } if op == "complement" => {
                return match self.expression(expr, locals) {
                    integer @ Carrier::Integer(_) => integer,
                    _ => Carrier::Other,
                };
            }
            Expr::Binary { op, lhs, rhs }
                if matches!(
                    op.as_str(),
                    "+" | "-"
                        | "*"
                        | "/"
                        | "%"
                        | "&"
                        | "|"
                        | "^"
                        | "<"
                        | "<="
                        | ">"
                        | ">="
                        | "=="
                        | "!="
                ) =>
            {
                let left = self.expression(lhs, locals);
                let right = self.expression(rhs, locals);
                // A mask such as `!7` takes the width of its other operand.
                // An explicit suffix or a projected Result supplies its own.
                let literal = |mut value: &Expr| {
                    while let Expr::Unary { op, expr } = value
                        && op == "complement"
                    {
                        value = expr;
                    }
                    rust_options::unsuffixed_integer_literal(value)
                };
                let integer = match (left, right) {
                    (a @ Carrier::Integer(_), b) if a == b || literal(rhs) => a,
                    (_, b @ Carrier::Integer(_)) if literal(lhs) => b,
                    _ => return Carrier::Other,
                };
                return if matches!(op.as_str(), "<" | "<=" | ">" | ">=" | "==" | "!=") {
                    Carrier::Boolean
                } else {
                    integer
                };
            }
            Expr::Unary { op, expr }
                if op == rust_references::SHARED_VALUE
                    && matches!(expr.as_ref(), Expr::StringLit(_)) =>
            {
                return Carrier::Text(rust_references::shared_str());
            }
            Expr::Field { base, name } if matches!(base.as_ref(), Expr::Ident(id) if id == "self") =>
            {
                return self
                    .receiver_fields
                    .get(name)
                    .map_or(Carrier::Other, |payload| {
                        Carrier::Owned(Some(payload.clone()))
                    });
            }
            Expr::Block { body, result } => {
                let mapped_error = matches!(
                    body.as_slice(),
                    [Stmt::Declare(declared, _), Stmt::Try { .. }]
                        if declared == "#rust-parsed-value"
                ) && matches!(
                    result.as_deref(),
                    Some(Expr::Ident(name)) if name == "#rust-parsed-value"
                );
                let mut scope = locals.clone();
                self.statements(body, &mut scope);
                if mapped_error {
                    return Carrier::MappedError;
                }
                return result
                    .as_mut()
                    .map_or(Carrier::Other, |tail| self.expression(tail, &scope));
            }
            Expr::Conditional {
                cond,
                then_expr,
                else_expr,
            } => {
                self.expression(cond, locals);
                let left = self.expression(then_expr, locals);
                let right = self.expression(else_expr, locals);
                return left.join(right);
            }
            Expr::MatchValue { scrutinee, arms } => {
                self.expression(scrutinee, locals);
                return arms
                    .iter_mut()
                    .filter_map(|arm| {
                        let scope = pattern_scope(locals, &arm.pattern);
                        if let Some(guard) = &mut arm.guard {
                            self.expression(guard, &scope);
                        }
                        let result = self.expression(&mut arm.value, &scope);
                        (!crate::core_ir::expr_diverges(&arm.value)).then_some(result)
                    })
                    .reduce(Carrier::join)
                    .unwrap_or(Carrier::Other);
            }
            Expr::Unary { op, expr } if op == "*" || op == rust_references::VIEW_READ => {
                // The typed resolver still has to prove that the payload is Copy.
                return match self.expression(expr, locals) {
                    Carrier::Borrowed { payload, .. } => Carrier::Owned(Some(payload)),
                    Carrier::View(referent) => Carrier::from_type(&referent),
                    _ => Carrier::Other,
                };
            }
            // A closure's return target is independent of the enclosing function.
            Expr::Closure { .. } => return Carrier::Other,
            _ => {}
        }
        // The wildcard catch wraps its call in Some inside the synthetic Try.
        // Elsewhere a nested call is still a Result, not its erased record.
        let capture = self.in_try_body
            && matches!(expr, Expr::Call { callee, .. }
            if matches!(callee.as_ref(), Expr::Ident(name) if name == rust_options::SOME));
        crate::core_ir::for_each_expr_child_mut(expr, &mut |child| {
            if self.expression(child, locals).record_call() && !capture {
                *child = Expr::Ident(
                    ResolutionFailure::Invalid("a Result call is not its success record".into())
                        .symbol(),
                );
            }
        });
        if let Expr::StructInit { name, .. } = expr {
            if collections::result_fields(name).is_some() {
                return Carrier::from_type(&Typ::Named(name.clone()));
            }
            if self.result.record_call() {
                return Carrier::SuccessRecord(crate::core_ir::source_types::nominal(name));
            }
        }
        if let Expr::Call { callee, .. } = expr
            && let Expr::Ident(name) = callee.as_ref()
        {
            if matches!(name.as_str(), rust_options::SOME | rust_options::NONE)
                || integer_try::produces_option(name)
            {
                return Carrier::Owned(None);
            }
            if !locals.contains_key(name)
                && let Some((carrier, _)) = self.signatures.get(name)
            {
                return carrier.clone();
            }
        }
        Carrier::Other
    }

    fn option_result(
        &mut self,
        value: &mut Expr,
        locals: &Locals,
        body: &mut Vec<Stmt>,
        propagate: bool,
    ) -> Option<Carrier> {
        let error_type = self.source_error?;
        let Expr::Call { callee, args } = value else {
            return None;
        };
        let Expr::Ident(name) = callee.as_ref() else {
            return None;
        };
        let eager = crate::core_ir::receiver_name(name) == Some("ok_or");
        let target = name.strip_prefix(integer_try::MAPPED);
        if !eager && name != INTO_ERROR && name != STRING_ERROR && target.is_none() {
            return None;
        }
        let [receiver, argument] = args.as_slice() else {
            return None;
        };
        let error = "#rust-error-payload";
        let mut argument = argument.clone();
        let binding = if source_owned_string(error_type) {
            let literal = matches!(&argument, Expr::Unary { op, expr }
                if op == rust_references::SHARED_VALUE && matches!(expr.as_ref(), Expr::StringLit(_)));
            // `?` converts &str via From. It cannot infer the target of `.into()`.
            if eager && !literal || literal && !propagate || name == INTO_ERROR && propagate {
                return None;
            }
            if literal {
                argument = Expr::Call {
                    callee: Box::new(Expr::Ident(STRING_FROM.into())),
                    args: vec![argument],
                };
            }
            Stmt::Let(error.into(), Some(Typ::String), argument)
        } else if eager && rust_options::copy_scalar(error_type) {
            let expected = Carrier::from_type(error_type);
            // A direct return supplies the literal's width. Across `?` Rust
            // defaults it to i32 before selecting an error conversion.
            let literal = rust_options::unsuffixed_integer_literal(&argument)
                && matches!(&expected, Carrier::Integer(kind) if !propagate || kind == "#rust-integer-i32");
            if !literal && self.expression(&mut argument, locals) != expected {
                return None;
            }
            Stmt::Let(error.into(), Some(error_type.clone()), argument)
        } else {
            return None;
        };
        let mut input = receiver.clone();
        let payload = match (target, self.expression(&mut input, locals)) {
            (None, Carrier::Owned(Some(payload))) => payload,
            (Some(kind), Carrier::Integer(_)) => {
                input = integer_try::checked_cast(kind, input, None);
                Typ::Named(format!("#rust-integer-{kind}"))
            }
            _ => return None,
        };
        if !rust_options::copy_scalar(&payload) || !propagate && self.source_ok != Some(&payload) {
            return None;
        }
        let local = format!("#option-result-{}", body.len());
        let field = |name: &str| Expr::Field {
            base: Box::new(Expr::Ident(local.clone())),
            name: name.into(),
        };
        body.push(Stmt::Let(
            local.clone(),
            Some(rust_options::typ(payload.clone())),
            input,
        ));
        let mut then_body = vec![];
        // ok_or evaluates its argument even on Some. Only the conversion
        // from a literal to an owned String belongs on the failure path.
        if source_owned_string(error_type) {
            then_body.push(binding);
        } else {
            body.push(binding);
        }
        then_body.push(Stmt::Throw(Expr::Ident(error.into())));
        body.push(Stmt::If {
            cond: Expr::Unary {
                op: "!".into(),
                expr: Box::new(field("tag")),
            },
            then_body,
            else_body: vec![],
        });
        *value = field("value");
        Some(Carrier::from_type(&payload))
    }

    fn statements(&mut self, body: &mut Vec<Stmt>, locals: &mut Locals) {
        let returns_option = matches!(self.result, Carrier::Owned(_));
        let returns_index = matches!(self.result, Carrier::Owned(Some(Typ::Named(name))) if name == "#rust-integer-usize");
        let mut statements = std::mem::take(body).into_iter();
        while let Some(mut stmt) = statements.next() {
            let index_destination = match (&stmt, statements.as_slice()) {
                (Stmt::Let(_, Some(Typ::Named(name)), _), [Stmt::Propagate, ..]) => {
                    name == "#rust-integer-usize"
                }
                // Only the immediately returned binding can carry this type back
                // through `?` without crossing a possible reassignment or shadow.
                (
                    Stmt::Let(local, None, _),
                    [
                        Stmt::Propagate,
                        Stmt::Return(Some(Expr::Call { callee, args })),
                        ..,
                    ],
                ) if returns_index => match (callee.as_ref(), args.as_slice()) {
                    (Expr::Ident(name), [Expr::Ident(value)]) => {
                        name == rust_options::SOME && value == local
                    }
                    (Expr::Ident(name), [condition, Expr::Ident(value)])
                        if crate::core_ir::receiver_name(name) == Some("then_some")
                            && value == local =>
                    {
                        match condition {
                            Expr::BoolLit(_) => true,
                            Expr::Ident(id) => matches!(locals.get(id), Some(Carrier::Boolean)),
                            Expr::Binary { op, .. } => {
                                matches!(op.as_str(), "==" | "!=" | "<" | "<=" | ">" | ">=")
                            }
                            _ => false,
                        }
                    }
                    _ => false,
                },
                _ => false,
            };
            match &mut stmt {
                Stmt::Let(_, _, value) | Stmt::Expr(value) => {
                    let mut borrowed = None;
                    let mut carrier = if matches!(statements.as_slice(), [Stmt::Propagate, ..])
                        && let Some(payload) = self.option_result(value, locals, body, true)
                    {
                        statements.next();
                        payload
                    } else if returns_option
                        && matches!(statements.as_slice(), [Stmt::Propagate, ..])
                        && let Expr::Call { callee, args } = value
                        && let Expr::Ident(name) = callee.as_ref()
                        && let Some(method @ ("as_ref" | "clone")) =
                            crate::core_ir::receiver_name(name)
                        && let [receiver] = args.as_mut_slice()
                        && (method == "clone" || matches!(receiver, Expr::Block { .. }))
                    {
                        // first()? yields &Option<T>. Evaluate the lookup once and
                        // inspect the inner tag before borrowing or cloning T.
                        match self.expression(receiver, locals) {
                            Carrier::Borrowed {
                                payload: item,
                                mutable: false,
                            } => {
                                let temp = format!("#borrowed-option-{}", body.len());
                                body.push(Stmt::Let(
                                    temp.clone(),
                                    None,
                                    std::mem::replace(receiver, Expr::UnitLit),
                                ));
                                borrowed = Some(Expr::Ident(temp));
                                if method == "as_ref" {
                                    Carrier::Owned(rust_references::value_type(
                                        rust_references::SHARED_VALUE,
                                        item,
                                    ))
                                } else {
                                    Carrier::Owned(Some(item))
                                }
                            }
                            _ => Carrier::Other,
                        }
                    } else if index_destination
                        && let Some(index) = self.parse_index(value, locals, true)
                    {
                        index
                    } else {
                        self.expression(value, locals)
                    };
                    let propagates = matches!(statements.as_slice(), [Stmt::Propagate, ..]);
                    if propagates && let Carrier::StoredResult(success, error) = &carrier {
                        statements.next();
                        if self.result_error == Some(error) {
                            let temp = format!("#result-try-{}", body.len());
                            let field = |name: &str| Expr::Field {
                                base: Box::new(Expr::Ident(temp.clone())),
                                name: name.into(),
                            };
                            body.push(Stmt::Let(
                                temp.clone(),
                                None,
                                std::mem::replace(value, field("_1")),
                            ));
                            body.push(Stmt::If {
                                cond: Expr::Unary {
                                    op: "!".into(),
                                    expr: Box::new(field("_0")),
                                },
                                then_body: vec![Stmt::Throw(field("_2"))],
                                else_body: vec![],
                            });
                            carrier = Carrier::from_type(success);
                        } else {
                            body.push(Stmt::Expr(Expr::Ident(
                                ResolutionFailure::Unsupported(
                                    "stored Result ? requires the same owned error type".into(),
                                )
                                .symbol(),
                            )));
                            carrier = Carrier::Other;
                        }
                    } else if propagates && (matches!(carrier, Carrier::Owned(_)) || returns_option)
                    {
                        statements.next();
                        // Only a stable shared place can be projected twice.
                        // Test its tag before taking the payload's address.
                        let mut view = borrowed;
                        if let Some([place]) = method_args(value, "as_ref")
                            && let Some(payload) = (match place {
                                Expr::Field { base, name } if matches!(base.as_ref(), Expr::Ident(id) if id == "self") => {
                                    self.shared_fields.get(name)
                                }
                                Expr::Ident(id) => match locals.get(id) {
                                    Some(Carrier::Borrowed {
                                        payload,
                                        mutable: false,
                                    }) => Some(payload),
                                    _ => None,
                                },
                                _ => None,
                            })
                        {
                            view = Some(place.clone());
                            carrier = Carrier::Owned(rust_references::value_type(
                                rust_references::SHARED_VALUE,
                                payload.clone(),
                            ));
                        }
                        if let Carrier::Owned(payload) = carrier
                            && returns_option
                        {
                            if let Some(count) = self.propagated.as_deref_mut() {
                                *count += 1;
                            }
                            let temp = format!("#option-try-{}", body.len());
                            let field = |name: &str| Expr::Field {
                                base: Box::new(
                                    view.clone().unwrap_or_else(|| Expr::Ident(temp.clone())),
                                ),
                                name: name.into(),
                            };
                            let clone = view.is_some() && method_args(value, "clone").is_some();
                            if clone && payload.as_ref().is_some_and(rust_options::copy_scalar) {
                                *value = field("value");
                            } else if view.is_some() {
                                let reference = Expr::Unary {
                                    op: rust_references::SHARED_VALUE.into(),
                                    expr: Box::new(Expr::Call {
                                        callee: Box::new(Expr::Ident(
                                            crate::core_ir::BORROW.into(),
                                        )),
                                        args: vec![field("value")],
                                    }),
                                };
                                *value = if clone {
                                    Expr::Call {
                                        callee: Box::new(Expr::Ident(
                                            rust_options::CLONE_PAYLOAD.into(),
                                        )),
                                        args: vec![reference],
                                    }
                                } else {
                                    reference
                                };
                            } else {
                                // Method lookup runs after source argument checks. Keep the
                                // proven payload on the temporary so `?` cannot lose a borrow.
                                body.push(Stmt::Let(
                                    temp.clone(),
                                    payload.clone().map(rust_options::typ),
                                    std::mem::replace(value, field("value")),
                                ));
                            }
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
                            carrier = payload.as_ref().map_or(Carrier::Other, Carrier::from_type);
                        } else {
                            body.push(Stmt::Expr(Expr::Ident(
                                ResolutionFailure::Unsupported(
                                    "Option ? requires an owned Option operand and Option return"
                                        .into(),
                                )
                                .symbol(),
                            )));
                            carrier = Carrier::Other;
                        }
                    } else if propagates && (self.check_error || carrier.record_call()) {
                        match &carrier {
                            Carrier::ResultCall {
                                source_ok,
                                source_error,
                                ..
                            } if self.source_error == Some(source_error)
                                && (!carrier.record_call()
                                    || matches!(value, Expr::Call { .. })) =>
                            {
                                carrier = if carrier.record_call() {
                                    Carrier::SuccessRecord(source_ok.clone())
                                } else {
                                    collections::storage(source_ok)
                                        .map_or(Carrier::Other, |runtime| {
                                            Carrier::source(source_ok, &runtime)
                                        })
                                };
                            }
                            Carrier::MappedError => {
                                carrier = Carrier::Other;
                            }
                            _ => {
                                statements.next();
                                // An unowned call or binding has no source error type to
                                // compare. Refuse execution without invalidating unrelated entries.
                                let failure = if carrier == Carrier::Other
                                    && matches!(value, Expr::Call { .. } | Expr::Ident(_))
                                {
                                    ResolutionFailure::Unsupported(
                                        "Result ? operand has no proven source type".into(),
                                    )
                                } else {
                                    ResolutionFailure::Invalid(
                                        "Result ? requires a proven matching error type".into(),
                                    )
                                };
                                body.push(Stmt::Expr(Expr::Ident(failure.symbol())));
                                carrier = Carrier::Other;
                            }
                        }
                    } else if !self.in_try_body
                        && !propagates
                        && (self.check_error
                            && matches!(carrier, Carrier::ResultCall { .. } | Carrier::MappedError)
                            || carrier.requires_handling())
                    {
                        *value = Expr::Ident(
                            ResolutionFailure::Unsupported(
                                "unhandled Result call requires owned Result storage".into(),
                            )
                            .symbol(),
                        );
                        carrier = Carrier::Other;
                    }
                    if let Stmt::Let(local, annotation, value) = &stmt {
                        if carrier == Carrier::Owned(None)
                            && let Some(typ) = annotation
                            && let owned @ Carrier::Owned(Some(_)) = Carrier::from_type(typ)
                        {
                            carrier = owned;
                        } else if rust_options::unsuffixed_integer_literal(value)
                            && let Some(typ) = annotation
                            && let integer @ Carrier::Integer(_) = Carrier::from_type(typ)
                        {
                            carrier = integer;
                        }
                        locals.insert(local.clone(), carrier);
                    }
                }
                Stmt::Declare(name, typ) => {
                    // Only the checked Result conversion guarantees this is
                    // an Option, rather than an erased Result<Option<T>, E>.
                    let carrier = if name == OK_OPTION {
                        Carrier::from_type(typ)
                    } else {
                        Carrier::Other
                    };
                    locals.insert(name.clone(), carrier);
                }
                Stmt::Throw(value) if self.check_error && !self.in_try_body => {
                    // Check E before it reaches the untyped Core error slot.
                    let carrier = self.expression(value, locals);
                    if matches!(carrier, Carrier::SuccessRecord(_)) {
                        *value = Expr::Ident(
                            ResolutionFailure::Invalid(
                                "a success record cannot supply this Err payload".into(),
                            )
                            .symbol(),
                        );
                    } else if matches!(carrier, Carrier::ResultCall { .. } | Carrier::MappedError) {
                        *value = Expr::Ident(
                            ResolutionFailure::Invalid(
                                "Result call cannot supply an Err payload directly".into(),
                            )
                            .symbol(),
                        );
                    } else if let Some(expected) = self.result_error {
                        let name = "#rust-error-payload";
                        // The ordinary checker visits Let, but skips Throw operands.
                        let input = std::mem::replace(value, Expr::Ident(name.into()));
                        body.push(Stmt::Let(name.into(), Some(expected.clone()), input));
                    } else {
                        *value = Expr::Ident(
                            ResolutionFailure::Unsupported(
                                "Result error path requires a supported error payload".into(),
                            )
                            .symbol(),
                        );
                    }
                }
                Stmt::Return(Some(value)) => {
                    let ok_wrapped = {
                        let replacement = if let Expr::Unary { op, expr: inner } = value
                            && op.as_str() == OK_RETURN
                        {
                            Some(std::mem::replace(inner.as_mut(), Expr::UnitLit))
                        } else {
                            None
                        };
                        if let Some(inner) = replacement {
                            *value = inner;
                            true
                        } else {
                            false
                        }
                    };
                    if !ok_wrapped && self.option_result(value, locals, body, false).is_some() {
                        body.push(stmt);
                        continue;
                    }
                    let direct_call = matches!(value, Expr::Call { .. });
                    let carrier = if returns_index
                        && let Some(index) = self.parse_index(value, locals, true)
                    {
                        index
                    } else {
                        self.expression(value, locals)
                    };
                    if self.check_error || carrier.record_call() {
                        let valid = if ok_wrapped && self.result.record_call() {
                            // A reference and its pointee can share a canonical
                            // type, so require a by-value source identity here.
                            matches!(&carrier, Carrier::SuccessRecord(actual) if self.source_ok == Some(actual))
                        } else if ok_wrapped {
                            !matches!(carrier, Carrier::ResultCall { .. } | Carrier::MappedError)
                        } else if crate::core_ir::expr_diverges(value) {
                            true
                        } else {
                            match &carrier {
                                Carrier::ResultCall {
                                    source_ok,
                                    source_error,
                                    ..
                                } => {
                                    direct_call
                                        && self.result.record_call() == carrier.record_call()
                                        && self.source_ok == Some(source_ok)
                                        && self.source_error == Some(source_error)
                                }
                                Carrier::MappedError => self.source_ok.is_some_and(|ok| {
                                    matches!(ok, Typ::Named(name) if name == "#rust-integer-u64")
                                }),
                                _ => false,
                            }
                        };
                        if !valid {
                            *value = Expr::Ident(
                                ResolutionFailure::Invalid(
                                    "Result return requires Ok(...), Err(...), or a matching Result call"
                                        .into(),
                                )
                                .symbol(),
                            );
                        }
                    }
                }
                Stmt::Assign(name, value) => {
                    let carrier = self.expression(value, locals);
                    if self.result.record_call()
                        && let Some(previous @ Carrier::SuccessRecord(_)) = locals.get(name)
                        && previous != &carrier
                    {
                        *value = Expr::Ident(
                            ResolutionFailure::Invalid(
                                "assignment requires the same success record".into(),
                            )
                            .symbol(),
                        );
                    } else if (self.check_error || carrier.record_call())
                        && !self.in_try_body
                        && matches!(carrier, Carrier::ResultCall { .. } | Carrier::MappedError)
                    {
                        *value = Expr::Ident(
                            ResolutionFailure::Invalid(
                                "unhandled Result call cannot escape a checked Result function"
                                    .into(),
                            )
                            .symbol(),
                        );
                    }
                }
                Stmt::Throw(value) => {
                    self.expression(value, locals);
                }
                Stmt::FieldAssign { base, value, .. } | Stmt::IndexAssign { base, value, .. } => {
                    if self.expression(value, locals).record_call() {
                        *value = Expr::Ident(
                            ResolutionFailure::Invalid(
                                "a Result call is not its success record".into(),
                            )
                            .symbol(),
                        );
                    }
                    self.expression(base, locals);
                    if let Stmt::IndexAssign { index, .. } = &mut stmt {
                        self.expression(index, locals);
                    }
                }
                Stmt::If {
                    cond,
                    then_body,
                    else_body,
                } => {
                    self.expression(cond, locals);
                    self.statements(then_body, &mut locals.clone());
                    self.statements(else_body, &mut locals.clone());
                }
                Stmt::Loop { kind, cond, body } => {
                    let source = cond.as_mut().map(|expr| self.expression(expr, locals));
                    let mut scope = locals.clone();
                    if let LoopKind::For { binding } = kind {
                        let item = match source {
                            Some(Carrier::SharedSlice { item, .. }) => Carrier::from_type(&item),
                            _ => Carrier::Other,
                        };
                        scope.insert(binding.clone(), item);
                    }
                    self.statements(body, &mut scope);
                }
                Stmt::Match { scrutinee, arms } => {
                    self.expression(scrutinee, locals);
                    for arm in arms {
                        let mut scope = pattern_scope(locals, &arm.pattern);
                        if let Some(guard) = &mut arm.guard {
                            self.expression(guard, &scope);
                        }
                        self.statements(&mut arm.body, &mut scope);
                    }
                }
                Stmt::Try { body, catches } => {
                    let outer = self.in_try_body;
                    self.in_try_body = true;
                    self.statements(body, &mut locals.clone());
                    self.in_try_body = outer;
                    for catch in catches {
                        self.statements(
                            &mut catch.body,
                            &mut pattern_scope(locals, &catch.pattern),
                        );
                    }
                }
                Stmt::Propagate | Stmt::Return(None) | Stmt::Break | Stmt::Continue => {}
            }
            body.push(stmt);
        }
    }
}
