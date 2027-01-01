//! Keep the call's error slot separate from a stored `Result<T, E>` value.
use super::*;

pub(super) const CAPTURE: &str = "#rust-capture-result:";
pub(super) const CAPTURE_DISCARD_ERR: &str = "#rust-capture-result-discard-err:";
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

pub(super) fn scalar_payload(typ: &Typ) -> bool {
    *typ == Typ::Bool
        || matches!(typ, Typ::Named(n) if crate::core_ir::rust_integer_type_name(n).is_some())
}

const RECORD_RESULT: &str = "#rust-direct-record-result";

pub(crate) fn record_result_marker(stmt: &Stmt) -> bool {
    matches!(stmt, Stmt::Expr(Expr::Unary { op, expr })
        if op == RECORD_RESULT && matches!(expr.as_ref(), Expr::UnitLit))
}

// A scalar-looking layout alone is not proof: a Result field, for example,
// can already have lost its error type. Check the declaration in its source
// scope and carry that fact with the function until the Rust move pass.
pub(super) fn mark_record_results(
    file: &syn::File,
    decls: &mut [Decl],
    access: &function_access::FunctionAccessFacts,
) {
    use crate::core_ir::rust_references::{receiver_identity, receiver_nominal_identity};
    use type_aliases::Presence;

    // The declaration determines the move policy, independent of its callers.
    let mut owners: HashSet<_> = decls
        .iter()
        .filter_map(|decl| {
            let Decl::Function { ret, body, .. } = decl else {
                return None;
            };
            let Typ::Named(owner) = ret else { return None };
            if owner.starts_with('#') || owner.contains("::") {
                return None;
            }
            source_direct_result(&source_signature(body)?.result, Some(ret))?;
            Some(owner.as_str())
        })
        .collect();
    if owners.is_empty() {
        return;
    }

    let mut schemas = HashMap::new();
    for decl in decls.iter() {
        match decl {
            Decl::Struct {
                name,
                fields,
                type_params,
            } if owners.contains(name.as_str()) => {
                // ARM returns at most eight scalar words in registers. Keep
                // the original field types for the target-width checks.
                if !type_params.is_empty()
                    || !(1..=8).contains(&fields.len())
                    || schemas.insert(name.as_str(), fields).is_some()
                {
                    owners.remove(name.as_str());
                }
            }
            Decl::Function { name, params, .. } if name.ends_with("::drop") => {
                let Some(key) = params.first().and_then(|(_, ty)| receiver_identity(ty)) else {
                    return;
                };
                let Some(owner) = receiver_nominal_identity(&key) else {
                    return;
                };
                owners.remove(owner);
            }
            _ => {}
        }
    }
    let mut functions = HashSet::new();
    let mut proven = HashSet::new();
    for item in &file.items {
        if let syn::Item::Fn(function) = item {
            let sig = &function.sig;
            if sig.asyncness.is_none()
                && sig.generics.params.is_empty()
                && sig.generics.where_clause.is_none()
                && type_aliases::item_presence(item) == Presence::Active
                && !function.attrs.iter().any(|attr| {
                    attr.path().is_ident("target_feature") || attr.path().is_ident("cfg_attr")
                })
            {
                functions.insert(sig.ident.to_string());
            }
            continue;
        }
        let syn::Item::Struct(record) = item else {
            continue;
        };
        let name = record.ident.to_string();
        if !owners.contains(name.as_str()) {
            continue;
        }
        let Some(schema) = schemas.get(name.as_str()) else {
            continue;
        };
        let syn::Fields::Named(fields) = &record.fields else {
            continue;
        };
        let mut slots = HashSet::new();
        if type_aliases::item_presence(item) == Presence::Active
            && record.generics.params.is_empty()
            && record.generics.where_clause.is_none()
            && fields.named.len() == schema.len()
            && fields
                .named
                .iter()
                .zip(schema.iter())
                .all(|(field, (slot, runtime))| {
                    slots.insert(slot)
                        && field
                            .ident
                            .as_ref()
                            .is_some_and(|ident| ident == slot.as_str())
                        && type_aliases::attrs_presence(&field.attrs) == Presence::Active
                        && scalar_payload(runtime)
                        && type_aliases::source_signature_type(&field.ty).ok().as_ref()
                            == Some(runtime)
                })
        {
            proven.insert(name);
        }
    }
    // Core reserves `Any` for unknown types. Give the proven Rust declaration
    // an unspellable identity before constructing any Result storage shapes.
    if proven.remove("Any") {
        const OWNER: &str = "#rust-record-Any";
        let associated = |name: &str| {
            name.strip_prefix("Any::")
                .map(|item| format!("{OWNER}::{item}"))
        };
        crate::core_bindings::rewrite_nominal_names(
            decls,
            &|name| (name == "Any").then(|| OWNER.to_owned()),
            &associated,
        );
        for decl in decls.iter_mut() {
            if let Decl::Struct { name, .. } = decl
                && name == "Any"
            {
                *name = OWNER.into();
            } else if let Decl::Function { name, .. } = decl
                && let Some(target) = associated(name)
            {
                *name = target;
            }
        }
        proven.insert(OWNER.into());
    }
    for decl in decls {
        if let Decl::Function {
            name,
            ret,
            body,
            type_params,
            ..
        } = decl
            && matches!(&*ret, Typ::Named(owner) if proven.contains(owner))
            && !ret.is_any()
            && ret.canonical() == *ret
            && functions.contains(name)
            && type_params.is_empty()
            && access.contains_function(name)
            && access.validate(name, name).is_none()
            && let Some(signature) = source_signature(body)
            && signature.ordinary_rust_form()
            && let Some((ok, _)) = source_direct_result(&signature.result, Some(ret))
            && collections::storage(&ok).as_ref() == Some(&*ret)
        {
            body.insert(
                1,
                Stmt::Expr(Expr::Unary {
                    op: RECORD_RESULT.into(),
                    expr: Box::new(Expr::UnitLit),
                }),
            );
        }
    }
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

fn record(typ: &Typ, ok: bool, value: Expr, schema: Option<&[(String, Typ)]>) -> Option<Expr> {
    let Typ::Named(name) = typ else { return None };
    let (success, error) = if schema.is_some() {
        let fields = collections::result_fields(name)?;
        (fields[1].1.clone(), fields[2].1.clone())
    } else {
        payloads(typ)?
    };
    let (left, right) = if ok {
        (value, enums::zero(&error)?)
    } else if let (Some(fields), Typ::Named(owner)) = (schema, &success) {
        let fields = fields
            .iter()
            .map(|(name, typ)| Some((name.clone(), enums::zero(typ)?)))
            .collect::<Option<_>>()?;
        (
            Expr::StructInit {
                name: owner.clone(),
                fields,
            },
            value,
        )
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
            None,
        )
    {
        *value = stored;
    }
}

pub(super) fn capture(
    mut call: Expr,
    typ: &Typ,
    destinations: &[Option<Typ>],
    schema: Option<&[(String, Typ)]>,
) -> Option<Expr> {
    let mut body = stage_result_arguments(&mut call, destinations);
    let name = "#rust-returned-result";
    // A catch binding is a Core pattern, so its name must be valid there but
    // impossible to spell as a Rust identifier.
    let caught = "rust-caught-error";
    body.push(Stmt::Declare(name.into(), typ.clone()));
    let mut success = Vec::new();
    if schema.is_some() {
        // Only a successful call initializes the record. Do not embed a
        // fallible record call in an ordinary struct constructor.
        let slot = "#rust-returned-success";
        let Typ::Named(shape) = typ else { return None };
        success.push(Stmt::Declare(
            slot.into(),
            collections::result_fields(shape)?[1].1.clone(),
        ));
        success.push(Stmt::Assign(slot.into(), call));
        call = Expr::Ident(slot.into());
    }
    success.push(Stmt::Assign(name.into(), record(typ, true, call, schema)?));
    body.push(Stmt::Try {
        body: success,
        catches: vec![CatchArm {
            pattern: caught.into(),
            body: vec![Stmt::Assign(
                name.into(),
                record(typ, false, Expr::Ident(caught.into()), schema)?,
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
            CAPTURE_DISCARD_ERR
        } else {
            CAPTURE
        };
        (
            None,
            Expr::Call {
                callee: Box::new(Expr::Ident(format!("{marker}{target}"))),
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
    // Only stored scalar successes can reuse the scrutinee. A direct call
    // always has a fresh temporary, even when its success is a record.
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
