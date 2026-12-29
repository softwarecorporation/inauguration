//! Owned Option values retain a tag even when the payload itself is zero.
use super::{
    Expr, MatchPattern, Typ, tuples,
    type_proofs::{self, ResolutionFailure},
};

pub(crate) const SOME: &str = "#rust-option-some";
pub(crate) const NONE: &str = "#rust-option-none";
pub(crate) const OWNER: &str = "in-rust-option";
pub(crate) const SOME_PATTERN: &str = "in-rust-option-some";
pub(crate) const NONE_PATTERN: &str = "in-rust-option-none";
const PREFIX: &str = "in-rust-option-";

pub(crate) fn typ(payload: Typ) -> Typ {
    let Typ::Named(shape) = tuples::typ(&[payload]) else {
        unreachable!("a payload has a singleton shape")
    };
    Typ::Named(format!("{PREFIX}{shape}"))
}

pub(crate) fn payload(name: &str) -> Option<Typ> {
    let fields = tuples::fields(name.strip_prefix(PREFIX)?)?;
    (fields.len() == 1).then(|| fields[0].1.clone())
}

pub(crate) fn fields(name: &str) -> Option<Vec<(String, Typ)>> {
    Some(vec![
        ("tag".into(), Typ::Bool),
        ("value".into(), payload(name)?),
    ])
}

/// Resolve only value tails. Rechecking a block would lose its local bindings
/// and repeat the work of the scoped resolver for each enclosing branch.
pub(crate) fn resolve_none_tail(
    expr: &mut Expr,
    expected: &Typ,
    schema: &impl Fn(&str) -> Option<Vec<(String, Typ)>>,
) -> bool {
    if super::expr_diverges(expr) {
        return true;
    }
    match expr {
        Expr::Block {
            result: Some(tail), ..
        } => resolve_none_tail(tail, expected, schema),
        Expr::Conditional {
            then_expr,
            else_expr,
            ..
        } => {
            resolve_none_tail(then_expr, expected, schema)
                && resolve_none_tail(else_expr, expected, schema)
        }
        Expr::MatchValue { arms, .. } => {
            !arms.is_empty()
                && arms
                    .iter_mut()
                    .all(|arm| resolve_none_tail(&mut arm.value, expected, schema))
        }
        Expr::Call { callee, .. } if matches!(callee.as_ref(), Expr::Ident(name) if name == NONE) => {
            constructor(expr, Some(expected), &[], schema).is_some()
        }
        _ => false,
    }
}

/// A vector's storage alone cannot prove its source borrows or integer widths.
pub(crate) fn vector_payload_failure(expected: &Typ, actual: &Typ) -> Option<ResolutionFailure> {
    let (Typ::Vector(expected), Typ::Vector(actual)) = (expected, actual) else {
        return None;
    };
    // A failed branch join keeps the proof in the element until Some consumes it.
    if let Some(failure) = type_proofs::prefer_failure(
        type_proofs::failure_in_type(expected),
        type_proofs::failure_in_type(actual),
    ) {
        return Some(failure);
    }
    if super::rust_references::same_source_type(expected, actual) {
        return None;
    }
    if matches!(expected.as_ref(), Typ::Generic(_)) || matches!(actual.as_ref(), Typ::Generic(_)) {
        return Some(ResolutionFailure::Unsupported(
            "Option payload requires a proven vector element type".into(),
        ));
    }
    Some(ResolutionFailure::Invalid(
        "Option payload vector element disagrees with its source destination".into(),
    ))
}

/// Initialize inactive storage without allocating or following a Box pointee.
fn zero(
    typ: &Typ,
    schema: &impl Fn(&str) -> Option<Vec<(String, Typ)>>,
    active: &mut std::collections::HashSet<String>,
) -> Option<Expr> {
    if let Typ::Named(name) = typ {
        if super::rust_boxes::address_payload(name).is_some() {
            return Some(Expr::IntLit(0));
        }
        if super::source_types::is_path(name) {
            return Some(Expr::StringLit(String::new()));
        }
        if let Some(kind) = super::rust_integer_type_name(name) {
            return Some(Expr::Unary {
                op: format!("rust-integer-literal-{kind}"),
                expr: Box::new(Expr::IntLit(0)),
            });
        }
        if let Some(payload) = payload(name) {
            return Some(value(name.clone(), false, zero(&payload, schema, active)?));
        }
        if let Some(reference) = super::rust_references::decode(name) {
            return zero(&reference.runtime, schema, active);
        }
        let fields = schema(name)?;
        if !active.insert(name.clone()) {
            return Some(Expr::Ident(
                super::type_proofs::ResolutionFailure::Invalid(
                    "recursive Option payload has no finite by-value storage".into(),
                )
                .symbol(),
            ));
        }
        let fields = fields
            .into_iter()
            .map(|(name, typ)| Some((name, zero(&typ, schema, active)?)))
            .collect::<Option<Vec<_>>>();
        active.remove(name);
        return Some(Expr::StructInit {
            name: name.clone(),
            fields: fields?,
        });
    }
    Some(match typ {
        Typ::Int => Expr::IntLit(0),
        Typ::Bool => Expr::BoolLit(false),
        Typ::Float => Expr::FloatLit(super::FloatVal(0.0)),
        Typ::String => Expr::StringLit(String::new()),
        Typ::Void => Expr::UnitLit,
        Typ::Vector(_) => vector_literal(typ, Expr::ArrayLit(vec![])),
        _ => return None,
    })
}

// A spill before the aggregate store must materialize the vector header,
// not a fixed array inferred from the literal's first element.
fn vector_literal(typ: &Typ, literal: Expr) -> Expr {
    Expr::Block {
        body: vec![super::Stmt::Let(
            "#option-vector".into(),
            Some(typ.clone()),
            literal,
        )],
        result: Some(Box::new(Expr::Ident("#option-vector".into()))),
    }
}

fn value(name: String, tag: bool, payload: Expr) -> Expr {
    Expr::StructInit {
        name,
        fields: vec![
            ("tag".into(), Expr::BoolLit(tag)),
            ("value".into(), payload),
        ],
    }
}

fn source_option(payload: Typ) -> Typ {
    tuples::typ(&[
        Typ::Named("#rust-source-signature:std:option:Option".into()),
        payload,
    ])
}

fn field(local: &str, name: &str) -> Expr {
    Expr::Field {
        base: Box::new(Expr::Ident(local.into())),
        name: name.into(),
    }
}

/// Stage both arguments in source order. Only a matching pattern proves the
/// byte offset is in bounds and falls on a UTF-8 boundary.
pub(crate) fn strip_str(prefix: bool, text: Expr, pattern: Expr) -> (Expr, Typ) {
    use super::{Stmt, rust_arrays, rust_references};
    let Typ::Named(name) = typ(rust_references::shared_str()) else {
        unreachable!()
    };
    let input = Expr::Ident("#strip-text".into());
    let needle = Expr::Ident("#strip-pattern".into());
    let call = |target: &str, args| Expr::Call {
        callee: Box::new(Expr::Ident(target.into())),
        args,
    };
    let bytes = call("str-len", vec![needle.clone()]);
    let remainder = if prefix {
        call(rust_arrays::SLICE_FROM, vec![input.clone(), bytes])
    } else {
        let end = Expr::Binary {
            op: "-".into(),
            lhs: Box::new(call("str-len", vec![input.clone()])),
            rhs: Box::new(bytes),
        };
        call(
            rust_arrays::SLICE,
            vec![input.clone(), Expr::IntLit(0), end],
        )
    };
    let matches = call(
        if prefix {
            "str-starts-with"
        } else {
            "str-ends-with"
        },
        vec![input, needle],
    );
    let view = Expr::Unary {
        op: rust_references::SHARED_VALUE.into(),
        expr: Box::new(remainder),
    };
    let block = Expr::Block {
        body: vec![
            Stmt::Let("#strip-text".into(), None, text),
            Stmt::Let("#strip-pattern".into(), None, pattern),
        ],
        result: Some(Box::new(Expr::Conditional {
            cond: Box::new(matches),
            then_expr: Box::new(value(name.clone(), true, view)),
            else_expr: Box::new(value(name.clone(), false, Expr::StringLit(String::new()))),
        })),
    };
    (block, Typ::Named(name))
}

/// The caller proves the owner is live for the consuming call. Check both
/// signatures as well as storage: &String and &str have the same carrier.
pub(crate) fn as_deref_str(
    owner: &str,
    (source, receiver): (&Typ, &Typ),
    (destination, result): (&Typ, &Typ),
) -> Option<Expr> {
    use super::rust_references::{SHARED_VALUE, shared_str};
    let string = Typ::Named("#rust-source-signature:std:string:String".into());
    let slice = tuples::typ(&[
        Typ::Named("#rust-source-signature:ref".into()),
        Typ::Named(super::source_types::STR.into()),
    ]);
    let view = shared_str();
    let Typ::Named(name) = result else {
        return None;
    };
    if *receiver != typ(Typ::String)
        || *result != typ(view.clone())
        || *source != source_option(string)
        || *destination != source_option(slice)
    {
        return None;
    }
    let borrowed = Expr::Unary {
        op: SHARED_VALUE.into(),
        expr: Box::new(field(owner, "value")),
    };
    let inactive = zero(&view, &|_| None, &mut Default::default())?;
    Some(Expr::Conditional {
        cond: Box::new(field(owner, "tag")),
        then_expr: Box::new(value(name.clone(), true, borrowed)),
        else_expr: Box::new(value(name.clone(), false, inactive)),
    })
}

/// Stage the receiver once and keep the callback inside the live branch.
pub(crate) fn and_then(
    receiver: &str,
    item: &super::rust_callables::Item,
    result: &str,
    args: &mut Vec<Expr>,
) -> Option<Expr> {
    let signature = &item.signature;
    let input = payload(receiver)?;
    let output = payload(result)?;
    // The callable records the source constructor separately from its tagged layout.
    if !signature.ordinary_rust_form()
        || signature.parameters != std::slice::from_ref(&input)
        || signature.result != source_option(output.clone())
        || !matches!(input, Typ::Named(ref name) if super::rust_integer_type_name(name).is_some())
        || !matches!(output, Typ::Named(ref name) if super::rust_integer_type_name(name).is_some())
    {
        return None;
    }
    let inactive = zero(&output, &|_| None, &mut Default::default())?;
    let local = "#option-and-then";
    Some(Expr::Block {
        body: vec![super::Stmt::Let(
            local.into(),
            Some(Typ::Named(receiver.into())),
            args.remove(0),
        )],
        result: Some(Box::new(Expr::Conditional {
            cond: Box::new(field(local, "tag")),
            then_expr: Box::new(Expr::Call {
                callee: Box::new(Expr::Ident(item.identity.clone())),
                args: vec![field(local, "value")],
            }),
            else_expr: Box::new(value(result.into(), false, inactive)),
        })),
    })
}

/// Use the destination's source payload before integer widths are erased.
pub(crate) fn constructor(
    expr: &mut Expr,
    expected: Option<&Typ>,
    arguments: &[Option<Typ>],
    schema: &impl Fn(&str) -> Option<Vec<(String, Typ)>>,
) -> Option<Typ> {
    let Expr::Call { callee, args } = expr else {
        return None;
    };
    let Expr::Ident(name) = callee.as_ref() else {
        return None;
    };
    let some = match (name.as_str(), args.len()) {
        (SOME, 1) => true,
        (NONE, 0) => false,
        _ => return None,
    };
    let destination = expected.and_then(|typ| match typ {
        Typ::Named(name) => payload(name),
        _ => None,
    });
    let payload_type =
        destination.or_else(|| some.then(|| arguments.first().cloned().flatten()).flatten())?;
    if some && let Some(actual) = arguments.first().and_then(Option::as_ref) {
        use super::source_types::{PATH, PATH_BUF, STR, is_path};
        let reference = |typ: &Typ| match typ {
            Typ::Named(name) => super::rust_references::decode(name),
            _ => None,
        };
        let path = |typ: &Typ| matches!(typ, Typ::Named(name) if is_path(name));
        let agrees = match (reference(&payload_type), reference(actual)) {
            (Some(expected), Some(actual)) => {
                // A destination can dereference a borrow, but cannot add a
                // borrow or move its pointee just because storage is shared.
                let deref = match (&expected.referent, &actual.referent) {
                    (Typ::Named(to), Typ::Named(from)) if to == PATH => from == PATH_BUF,
                    (Typ::Named(to), from) if to == STR && !expected.mutable => {
                        super::string_view(from)
                    }
                    _ => false,
                };
                (!expected.mutable || actual.mutable)
                    && (deref
                        || super::rust_references::same_source_type(
                            &expected.referent,
                            &actual.referent,
                        ))
            }
            (Some(_), None) | (None, Some(_)) => false,
            (None, None) => payload_type == *actual || (!path(&payload_type) && !path(actual)),
        };
        let failure = if agrees {
            vector_payload_failure(&payload_type, actual)
        } else {
            Some(ResolutionFailure::Invalid(
                "Option payload reference disagrees with its source destination".into(),
            ))
        };
        if let Some(failure) = failure {
            *expr = Expr::Ident(failure.symbol());
            return Some(failure.typ());
        }
    }
    let Typ::Named(name) = typ(payload_type.clone()) else {
        unreachable!()
    };
    let payload = if some {
        let source = args.remove(0);
        if matches!(payload_type, Typ::Vector(_)) && matches!(source, Expr::ArrayLit(_)) {
            vector_literal(&payload_type, source)
        } else {
            source
        }
    } else {
        zero(&payload_type, schema, &mut std::collections::HashSet::new())?
    };
    *expr = value(name.clone(), some, payload);
    Some(Typ::Named(name))
}

/// Resolve private variant markers only against a proven Option scrutinee.
pub(crate) fn pattern(
    source: &mut String,
    typ: &Typ,
    schema: &impl Fn(&str) -> Option<Vec<(String, Typ)>>,
) {
    if !source.contains(SOME_PATTERN) && !source.contains(NONE_PATTERN) {
        return;
    }
    fn walk(
        pattern: &mut MatchPattern,
        typ: &Typ,
        schema: &impl Fn(&str) -> Option<Vec<(String, Typ)>>,
    ) {
        // Resolve variant owners on referents, leaving the original borrow
        // intact for typed_bindings to apply to each payload binding.
        if let Typ::Named(owner) = typ
            && let Some(reference) = super::rust_references::decode(owner)
        {
            return walk(pattern, &reference.referent, schema);
        }
        if let MatchPattern::TuplePat(items) = pattern {
            let Typ::Named(owner) = typ else { return };
            let Some(fields) = tuples::fields(owner) else {
                return;
            };
            let rest = items
                .iter()
                .position(|item| matches!(item, MatchPattern::RestPat));
            let count = items.len();
            for (index, item) in items.iter_mut().enumerate() {
                if matches!(item, MatchPattern::RestPat) {
                    continue;
                }
                let slot = if rest.is_some_and(|rest| index > rest) {
                    fields.len().checked_sub(count - index)
                } else {
                    Some(index)
                };
                if let Some((_, field)) = slot.and_then(|slot| fields.get(slot)) {
                    walk(item, field, schema);
                }
            }
            return;
        }
        let MatchPattern::StructPat { name, fields } = pattern else {
            return;
        };
        if matches!(name.as_str(), SOME_PATTERN | NONE_PATTERN) {
            let Typ::Named(owner) = typ else { return };
            let Some(payload) = payload(owner) else {
                return;
            };
            let some = name == SOME_PATTERN;
            let mut projected = vec![("tag".into(), MatchPattern::BoolPat(some))];
            if some {
                if fields.len() != 1 {
                    return;
                }
                let (_, mut inner) = fields.remove(0);
                walk(&mut inner, &payload, schema);
                projected.push(("value".into(), inner));
            }
            *name = owner.clone();
            *fields = projected;
        } else if let Some(declared) = schema(name) {
            for (field, inner) in fields {
                if let Some((_, typ)) = declared.iter().find(|(name, _)| name == field) {
                    walk(inner, typ, schema);
                }
            }
        }
    }
    if let Ok(mut parsed) = MatchPattern::parse(source) {
        walk(&mut parsed, typ, schema);
        *source = crate::core_bindings::render_pattern(&parsed);
    }
}
