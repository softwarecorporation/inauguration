//! Keep the call's error slot separate from a stored `Result<T, E>` value.
use super::*;

pub(super) const CAPTURE: &str = "#rust-capture-result:";
pub(super) const CAPTURE_DISCARD_ERR: &str = "#rust-capture-result-discard-err";
pub(super) const MAP_ERR: &str = "#rust-map-err-constructor";
pub(super) const MAP_ERR_CAPTURE: &str = "#rust-map-err-capture";
const CHECKED_MAP_ERR: &str = "#rust-checked-map-err";
const OK: &str = "#rust-stored-ok";
const ERR: &str = "#rust-stored-err";
const MATCHED: &str = "#rust-matched-result";

fn variant(path: &syn::Path, locals: &HashMap<String, String>) -> Option<bool> {
    let ident = path.get_ident()?;
    if !(ident == "Ok" || ident == "Err")
        || !type_aliases::current()?.implicit_prelude()
        || ambiguous_primitive_root(path)
        || locals.contains_key(&format!("{LENGTH_LOCAL}{ident}"))
        || type_aliases::enum_variant(path).is_some()
    {
        return None;
    }
    Some(ident == "Ok")
}

pub(super) fn argument(source: &syn::Expr, locals: &mut HashMap<String, String>) -> Expr {
    let mut value = lower_expr_with_types(source, locals);
    if let syn::Expr::Call(call) = unparenthesized(source)
        && let syn::Expr::Path(path) = call.func.as_ref()
        && path.qself.is_none()
        && let Some(ok) = variant(&path.path, locals)
        && let Expr::Call { callee, args } = &mut value
        && args.len() == 1
        && matches!(callee.as_ref(), Expr::Ident(name) if path.path.is_ident(name))
    {
        **callee = Expr::Ident(if ok { OK } else { ERR }.into());
    }
    value
}

pub(super) fn constructor(value: &Expr) -> bool {
    matches!(value, Expr::Call { callee, .. }
        if matches!(callee.as_ref(), Expr::Ident(name) if matches!(name.as_str(), OK | ERR)))
}

pub(crate) fn scalar_payload(typ: &Typ) -> bool {
    *typ == Typ::Bool
        || matches!(typ, Typ::Named(n) if crate::core_ir::rust_integer_type_name(n).is_some())
}

pub(super) fn payloads(typ: &Typ) -> Option<(Typ, Typ)> {
    let Typ::Named(name) = typ else { return None };
    let fields = collections::result_fields(name)?;
    let success = &fields[1].1;
    let error = &fields[2].1;
    // Only an owned String can cross the error slot. A borrowed str has
    // the same runtime representation but cannot outlive its owner.
    if !scalar_payload(success) || !(scalar_payload(error) || *error == Typ::String) {
        return None;
    }
    Some((success.clone(), error.clone()))
}

fn record(typ: &Typ, ok: bool, value: Expr) -> Option<Expr> {
    let Typ::Named(name) = typ else { return None };
    let (success, error) = payloads(typ)?;
    let (left, right) = if ok {
        (value, enums::zero(&error)?)
    } else {
        (enums::zero(&success)?, value)
    };
    Some(Expr::StructInit {
        name: name.clone(),
        fields: vec![
            ("_0".into(), Expr::BoolLit(ok)),
            ("_1".into(), left),
            ("_2".into(), right),
        ],
    })
}

pub(super) fn materialize(value: &mut Expr, typ: &Typ) {
    if constructor(value)
        && let Expr::Call { callee, args } = value
        && let [arg] = args.as_slice()
        && let Some(stored) = record(
            typ,
            matches!(callee.as_ref(), Expr::Ident(name) if name == OK),
            arg.clone(),
        )
    {
        *value = stored;
    }
}

// Direct calls can use the error slot. A prior binding must retain both arms.
pub(super) fn mapped_try(
    source: &syn::Expr,
    locals: &mut HashMap<String, String>,
    previous: Option<&mut Stmt>,
) -> Option<Expr> {
    let syn::Expr::MethodCall(method) = unparenthesized(source) else {
        return None;
    };
    if method.method != "map_err" || method.turbofish.is_some() || method.args.len() != 1 {
        return None;
    }
    let syn::Expr::Path(mapper) = method.args.first()? else {
        return None;
    };
    if mapper.qself.is_some()
        || mapper.path.segments.len() < 2
        || mapper
            .path
            .segments
            .iter()
            .any(|part| !matches!(part.arguments, syn::PathArguments::None))
    {
        return None;
    }
    let (owner, variant, _) = type_aliases::enum_variant(&mapper.path)?;
    let syn::Fields::Unnamed(fields) = &variant.fields else {
        return None;
    };
    let (frame, declaration) = type_aliases::enum_declaration(&owner)?;
    if fields.unnamed.len() != 1
        || !declaration.item.generics.params.is_empty()
        || !frame.source_is_active()
        || frame.in_library()
        || locals.get(RESULT_RETURN)?
            != &type_to_string(&crate::core_ir::source_types::nominal(&owner))
    {
        return None;
    }
    {
        let _scope = frame.enter();
        let field = fields.unnamed.first()?;
        if type_aliases::attrs_presence(&field.attrs) != type_aliases::Presence::Active
            || !source_owned_string(&type_aliases::source_signature_type(&field.ty).ok()?)
        {
            return None;
        }
    }
    let constructor = format!("{owner}::{}", variant.ident);
    if let syn::Expr::Path(path) = unparenthesized(&method.receiver) {
        // Preserve the original call site and move the entire Result into
        // map_err, even when the success payload itself is Copy.
        let Stmt::Let(binding, None, value) = previous? else {
            return None;
        };
        let Expr::Call { callee, .. } = value else {
            return None;
        };
        let Expr::Ident(target) = callee.as_ref() else {
            return None;
        };
        if path.qself.is_some()
            || !path.path.is_ident(binding.as_str())
            || locals.contains_key(&format!("{LENGTH_LOCAL}{target}"))
        {
            return None;
        }
        *value = Expr::Call {
            callee: Box::new(Expr::Ident(MAP_ERR_CAPTURE.into())),
            args: vec![
                std::mem::replace(value, Expr::UnitLit),
                Expr::Ident(constructor.clone()),
            ],
        };
        let field = |name: &str| Expr::Field {
            base: Box::new(Expr::Ident(MATCHED.into())),
            name: name.into(),
        };
        return Some(Expr::Block {
            body: vec![
                Stmt::Let(MATCHED.into(), None, Expr::Ident(binding.clone())),
                Stmt::If {
                    cond: field("_0"),
                    then_body: vec![],
                    else_body: mapped_throw(&owner, &constructor, field("_2")),
                },
            ],
            result: Some(Box::new(field("_1"))),
        });
    }
    let syn::Expr::Call(call) = unparenthesized(&method.receiver) else {
        return None;
    };
    let syn::Expr::Path(function) = call.func.as_ref() else {
        return None;
    };
    if function.qself.is_some()
        || function
            .path
            .segments
            .iter()
            .any(|part| !matches!(part.arguments, syn::PathArguments::None))
        || function
            .path
            .get_ident()
            .is_some_and(|id| locals.contains_key(&format!("{LENGTH_LOCAL}{id}")))
    {
        return None;
    }
    Some(Expr::Call {
        callee: Box::new(Expr::Ident(MAP_ERR.into())),
        args: vec![
            lower_fallible_expr(&method.receiver, locals),
            Expr::Ident(constructor),
        ],
    })
}

pub(crate) fn library_captures(module: &mut UnifiedModule) -> HashMap<String, HashSet<String>> {
    let mut targets = HashMap::<String, HashSet<String>>::new();
    crate::core_opt::map_decl_exprs_mut(&mut module.decls, &mut |expr| {
        if let Expr::Call { callee, args } = expr
            && matches!(callee.as_ref(), Expr::Ident(name) if matches!(name.as_str(), MAP_ERR | MAP_ERR_CAPTURE))
            && let [Expr::Call { callee, .. }, _] = args.as_slice()
            && let Expr::Ident(name) = callee.as_ref()
            && let Some((library, target)) = name.split_once("::")
        {
            targets
                .entry(library.to_owned())
                .or_default()
                .insert(target.to_owned());
        }
    });
    targets
}

// Every module on a cross-crate path must be public, as must the function
// or the enum and its associated function.
pub(super) fn public_target(file: &syn::File, target: &str) -> bool {
    let (path, method) = target.rsplit_once("::").unwrap_or(("", target));
    let mut items = &file.items;
    let mut modules = path.split("::").filter(|part| !part.is_empty()).peekable();
    while let Some(part) = modules.next() {
        let Some((_, inner)) = items.iter().find_map(|item| match item {
            syn::Item::Mod(m)
                if m.ident == part
                    && matches!(m.vis, syn::Visibility::Public(_))
                    && type_aliases::item_presence(item) == type_aliases::Presence::Active =>
            {
                m.content.as_ref()
            }
            _ => None,
        }) else {
            return modules.peek().is_none() && public_associated_function(items, part, method);
        };
        items = inner;
    }
    items.iter().any(|item| {
        matches!(item, syn::Item::Fn(f) if f.sig.ident == method && matches!(f.vis, syn::Visibility::Public(_)))
            && type_aliases::item_presence(item) == type_aliases::Presence::Active
    })
}

fn public_associated_function(items: &[syn::Item], owner: &str, method: &str) -> bool {
    let public_owner = items.iter().any(|item| {
        matches!(item, syn::Item::Enum(e) if e.ident == owner && matches!(e.vis, syn::Visibility::Public(_)))
            && type_aliases::item_presence(item) == type_aliases::Presence::Active
    });
    public_owner
        && items.iter().any(|item| {
            let syn::Item::Impl(i) = item else {
                return false;
            };
            i.trait_.is_none()
                && i.generics.params.is_empty()
                && compact_rust_tokens(&i.self_ty) == owner
                && type_aliases::item_presence(item) == type_aliases::Presence::Active
                && i.items.iter().any(|member| {
                    let syn::ImplItem::Fn(f) = member else {
                        return false;
                    };
                    f.sig.ident == method
                        && matches!(f.vis, syn::Visibility::Public(_))
                        && f.sig.receiver().is_none()
                        && type_aliases::attrs_presence(&f.attrs) == type_aliases::Presence::Active
                })
        })
}

pub(super) fn certify_mappings(decls: &mut [Decl], targets: &HashSet<String>) {
    if targets.is_empty() {
        return;
    }
    // Carry the check on the declaration itself across crate qualification.
    for decl in decls {
        if let Decl::Function {
            name,
            body,
            type_params,
            ..
        } = decl
            && targets.contains(name)
            && type_params.is_empty()
            && let Some(signature) = source_signature(body)
            && signature.ordinary_rust_form()
            && source_result(&signature.result)
                .is_some_and(|(_, error)| source_owned_string(&error))
        {
            body.insert(
                1,
                Stmt::Expr(Expr::Unary {
                    op: CHECKED_MAP_ERR.into(),
                    expr: Box::new(Expr::UnitLit),
                }),
            );
        }
    }
}

// Run after the call has supplied the destination for Some(s.as_str()) and
// as_deref(), but before spilling arguments or erasing source signatures.
pub(crate) fn resolve_mappings(module: &mut UnifiedModule) {
    let mut proofs = HashMap::new();
    let mut names = HashSet::new();
    let mut duplicates = HashSet::new();
    for decl in &mut module.decls {
        let Decl::Function {
            name,
            body,
            params,
            ret,
            ..
        } = decl
        else {
            continue;
        };
        if !names.insert(name.clone()) {
            duplicates.insert(name.clone());
        }
        if let Some(index) = body.iter().position(
            |stmt| matches!(stmt, Stmt::Expr(Expr::Unary { op, .. }) if op == CHECKED_MAP_ERR),
        ) {
            body.remove(index);
        } else {
            continue;
        }
        if let Some(signature) = source_signature(body)
            && signature.ordinary_rust_form()
            && params.len() == signature.parameters.len()
            && let Some((ok, error)) = source_result(&signature.result)
            && source_owned_string(&error)
            && (scalar_payload(&ok)
                || matches!(&ok, Typ::Named(n) if crate::core_ir::source_types::nominal_identity(n).is_some()
                    || crate::core_ir::tuples::fields(n).is_some_and(|fields| matches!(fields.as_slice(),
                        [(_, Typ::Named(tag)), items @ ..] if tag == "#rust-source-signature:tuple"
                            && !items.is_empty() && items.iter().all(|(_, typ)| scalar_payload(typ))))))
            && collections::storage(&ok).as_ref() == Some(ret)
        {
            let inputs = params
                .iter()
                .zip(&signature.parameters)
                .map(|((_, typ), source)| collections::storage(source).filter(|t| t == typ))
                .collect::<Vec<_>>();
            proofs.insert(
                name.clone(),
                (ret.clone(), inputs, collections::storage(&signature.result)),
            );
        }
    }
    let mut captures = std::collections::BTreeSet::new();
    crate::core_opt::map_decl_exprs_mut(&mut module.decls, &mut |expr| {
        if let Expr::Call { callee, args } = expr
            && let Expr::Ident(marker) = callee.as_mut()
            && matches!(marker.as_str(), MAP_ERR | MAP_ERR_CAPTURE)
        {
            if let [
                call @ Expr::Call {
                    callee,
                    args: inputs,
                },
                Expr::Ident(constructor),
            ] = args.as_slice()
                && let Expr::Ident(target) = callee.as_ref()
                && !duplicates.contains(target)
                && !duplicates.contains(constructor)
                && let Some((success, destinations, stored)) = proofs.get(target)
                && inputs.len() == destinations.len()
                && let Some(mapped) = (if marker == MAP_ERR_CAPTURE {
                    stored
                        .as_ref()
                        .and_then(|typ| capture(call.clone(), typ, destinations))
                } else {
                    mapped_call(call.clone(), constructor, success.clone(), destinations)
                })
            {
                if names.contains(constructor) {
                    if marker == MAP_ERR_CAPTURE
                        && let Some(Typ::Named(name)) = stored
                    {
                        captures.insert(name.clone());
                    }
                    *expr = mapped;
                } else {
                    *marker = crate::core_ir::type_proofs::ResolutionFailure::Unsupported(format!(
                        "map_err constructor `{constructor}` lacks owned enum storage"
                    ))
                    .symbol();
                }
            } else {
                *marker = crate::core_ir::type_proofs::ResolutionFailure::Unsupported(
                    "map_err requires a checked Result with owned String error".into(),
                )
                .symbol();
            }
        }
    });
    // These captures appear after the frontend registered explicit Result
    // bindings. A shared schema must still have exactly one declaration.
    for decl in &module.decls {
        if let Decl::Struct { name, .. } = decl {
            captures.remove(name);
        }
    }
    for name in captures {
        module.decls.push(Decl::Struct {
            fields: collections::result_fields(&name).expect("checked stored Result"),
            name,
            type_params: vec![],
        });
    }
}

fn mapped_throw(owner: &str, constructor: &str, error: Expr) -> Vec<Stmt> {
    let mapped = "#rust-mapped-error";
    vec![
        Stmt::Let(
            mapped.into(),
            Some(Typ::Named(owner.into())),
            Expr::Call {
                callee: Box::new(Expr::Ident(constructor.into())),
                args: vec![error],
            },
        ),
        Stmt::Throw(Expr::Ident(mapped.into())),
    ]
}

fn mapped_call(
    mut call: Expr,
    constructor: &str,
    success: Typ,
    destinations: &[Option<Typ>],
) -> Option<Expr> {
    let (owner, _) = constructor.rsplit_once("::")?;
    let mut body = stage_result_arguments(&mut call, destinations);
    let value = "#rust-mapped-success";
    let caught = "rust-caught-error";
    body.push(Stmt::Declare(value.into(), success));
    body.push(Stmt::Try {
        body: vec![Stmt::Assign(value.into(), call)],
        catches: vec![CatchArm {
            pattern: caught.into(),
            body: mapped_throw(owner, constructor, Expr::Ident(caught.into())),
        }],
    });
    Some(Expr::Block {
        body,
        result: Some(Box::new(Expr::Ident(value.into()))),
    })
}

pub(super) fn capture(mut call: Expr, typ: &Typ, destinations: &[Option<Typ>]) -> Option<Expr> {
    let mut body = stage_result_arguments(&mut call, destinations);
    let name = "#rust-returned-result";
    // A catch binding is a Core pattern, so its name must be valid there but
    // impossible to spell as a Rust identifier.
    let caught = "rust-caught-error";
    body.push(Stmt::Declare(name.into(), typ.clone()));
    body.push(Stmt::Try {
        body: vec![Stmt::Assign(name.into(), record(typ, true, call)?)],
        catches: vec![CatchArm {
            pattern: caught.into(),
            body: vec![Stmt::Assign(
                name.into(),
                record(typ, false, Expr::Ident(caught.into()))?,
            )],
        }],
    });
    Some(Expr::Block {
        body,
        result: Some(Box::new(Expr::Ident(name.into()))),
    })
}

pub(super) enum Position {
    Tail,
    Statement,
    Value,
}

pub(super) fn matched(
    value: &syn::ExprMatch,
    locals: &mut HashMap<String, String>,
    position: Position,
) -> Option<Expr> {
    let [left, right] = value.arms.as_slice() else {
        return None;
    };
    let arm = |arm: &syn::Arm| {
        let syn::Pat::TupleStruct(pat) = &arm.pat else {
            return None;
        };
        if pat.qself.is_some()
            || arm.guard.is_some()
            || !arm.attrs.is_empty()
            || pat.elems.len() != 1
        {
            return None;
        }
        let ok = variant(&pat.path, locals)?;
        let binding = match pat.elems.first()? {
            syn::Pat::Wild(_) => None,
            syn::Pat::Ident(id) if id.by_ref.is_none() && id.subpat.is_none() => {
                let path = syn::Path::from(id.ident.clone());
                if type_aliases::resolve_enum_variant(&path, type_aliases::VariantUse::ValuePattern)
                    .ok()?
                    .is_some()
                    || type_aliases::source_type_owned(&path).ok()?
                {
                    return None;
                }
                Some(id.ident.to_string())
            }
            _ => return None,
        };
        Some((ok, binding))
    };
    let (left_ok, left_name) = arm(left)?;
    let (right_ok, right_name) = arm(right)?;
    if left_ok == right_ok {
        return None;
    }
    let err_name = if left_ok { &right_name } else { &left_name };
    let (typ, input) = if let Some(target) = result_call_target(&value.expr, locals) {
        let marker = if err_name.is_none() {
            CAPTURE_DISCARD_ERR.into()
        } else {
            format!("{CAPTURE}{target}")
        };
        (
            None,
            Expr::Call {
                callee: Box::new(Expr::Ident(marker)),
                args: vec![lower_fallible_expr(&value.expr, locals)],
            },
        )
    } else {
        let syn::Expr::Path(path) = unparenthesized(&value.expr) else {
            return None;
        };
        let name = path.path.get_ident()?.to_string();
        let typ = Typ::Named(locals.get(&name)?.clone());
        payloads(&typ)?;
        (Some(typ), Expr::Ident(name))
    };
    // A direct wildcard catch uses the same Option as Result::ok().
    let discard = typ.is_none() && err_name.is_none();
    let tag = if discard { "tag" } else { "_0" };
    // A stored Result with a wildcard error only binds Copy successes.
    // A direct call instead owns the temporary containing its success.
    let (mut body, subject) = match input {
        Expr::Ident(name) if err_name.is_none() => (Vec::new(), name),
        _ => (vec![Stmt::Let(MATCHED.into(), typ, input)], MATCHED.into()),
    };
    let field = |name: &str| Expr::Field {
        base: Box::new(Expr::Ident(subject.clone())),
        name: name.into(),
    };
    let branch = |arm: &syn::Arm, binding: Option<String>, ok: bool| {
        let mut scope = match_locals(&arm.pat, &value.expr, locals);
        let mut body = Vec::new();
        if let Some(name) = binding {
            let payload = if discard {
                "value"
            } else if ok {
                "_1"
            } else {
                "_2"
            };
            body.push(Stmt::Let(name, None, field(payload)));
        }
        match position {
            Position::Tail => lower_tail_expr_with_types(&arm.body, &mut body, &mut scope),
            Position::Statement => lower_expr_stmt(&arm.body, &mut body, &mut scope),
            Position::Value => {
                return Expr::Block {
                    body,
                    result: Some(Box::new(lower_match_arm_value(&arm.body, &scope))),
                };
            }
        }
        Expr::Block { body, result: None }
    };
    let left = branch(left, left_name, left_ok);
    let right = branch(right, right_name, right_ok);
    let (success, failure) = if left_ok {
        (left, right)
    } else {
        (right, left)
    };
    let result = if matches!(position, Position::Value) {
        Some(Box::new(Expr::Conditional {
            cond: Box::new(field(tag)),
            then_expr: Box::new(success),
            else_expr: Box::new(failure),
        }))
    } else {
        body.push(Stmt::If {
            cond: field(tag),
            then_body: vec![Stmt::Expr(success)],
            else_body: vec![Stmt::Expr(failure)],
        });
        None
    };
    Some(Expr::Block { body, result })
}
