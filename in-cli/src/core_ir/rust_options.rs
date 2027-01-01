//! Owned Option values retain a tag even when the payload itself is zero.
use super::{
    Expr, MatchPattern, Stmt, Typ, rust_references, tuples,
    type_proofs::{self, ResolutionFailure},
};

pub(crate) const SOME: &str = "#rust-option-some";
pub(crate) const NONE: &str = "#rust-option-none";
pub(crate) const OWNER: &str = "in-rust-option";
pub(crate) const SOME_PATTERN: &str = "in-rust-option-some";
pub(crate) const NONE_PATTERN: &str = "in-rust-option-none";
pub(crate) const REBORROW: &str = "#rust-option-reborrow";
pub(crate) const PERMITTED: &str = "#rust-option-consumed";
pub(crate) const I64: &str = "#rust-integer-i64";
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

/// `None` initializes storage without creating a source borrow. A borrowed
/// record occupies one address word, never a zero-filled copy of the record.
pub(crate) fn inactive_borrow(name: &str, fields: &[(String, Expr)]) -> Option<Typ> {
    let [(tag, Expr::BoolLit(false)), (field, value)] = fields else {
        return None;
    };
    if tag != "tag" || field != "value" {
        return None;
    }
    let item = payload(name)?;
    // Only bare borrows need storage here. A nested Option retains its
    // source identity and projects its own inactive payload at its tag.
    if let Expr::StructInit { name, .. } = value
        && matches!(&item, Typ::Named(shape) if shape == name)
    {
        return inactive_tuple(name);
    }
    let view = reference(&item)?;
    if rust_references::aggregate_referent(&item).is_some() {
        return matches!(value, Expr::IntLit(0)).then_some(Typ::Int);
    }
    Some(view.runtime)
}

fn inactive_tuple(name: &str) -> Option<Typ> {
    let fields = tuples::fields(name)?
        .into_iter()
        .map(|(_, field)| {
            if let Typ::Named(name) = &field
                && let Some(tuple) = inactive_tuple(name)
            {
                return tuple;
            }
            if rust_references::preserves_view_identity(&field) {
                return rust_references::erase_type(field);
            }
            field
        })
        .collect::<Vec<_>>();
    Some(tuples::typ(&fields))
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
            constructor(expr, Some(expected), &[], true, schema).is_some()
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
        if super::source_types::is_path(name) || name == rust_references::STRING_RESULT {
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
            if rust_references::aggregate_referent(typ).is_some() {
                return Some(Expr::IntLit(0));
            }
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

pub(crate) fn source_string_option() -> Typ {
    source_option(Typ::Named(
        "#rust-source-signature:std:string:String".into(),
    ))
}

pub(crate) fn owned_string() -> Typ {
    typ(Typ::String)
}

fn reference(typ: &Typ) -> Option<rust_references::ReferenceType> {
    let Typ::Named(name) = typ else { return None };
    rust_references::decode(name)
}

/// Only shared slices whose elements already travel in a single word can
/// produce a borrowed view without copying an aggregate or losing an alias.
pub(crate) fn slice_view(receiver: &Typ) -> Option<Typ> {
    let view = reference(receiver)?;
    let Typ::Array(element) = view.referent else {
        return None;
    };
    if view.mutable
        || !(super::rust_arrays::scalar(&element)
            || *element == Typ::String
            || is_str_ref(&element))
    {
        return None;
    }
    rust_references::value_type(rust_references::SHARED_VALUE, *element)
}

pub(crate) fn slice_lookup(
    receiver: &Typ,
    method: &str,
    args: &mut Vec<Expr>,
    schema: &impl Fn(&str) -> Option<Vec<(String, Typ)>>,
) -> Option<(Expr, Typ)> {
    if !matches!((method, args.len()), ("first", 1) | ("get", 2)) {
        return None;
    }
    let item = slice_view(receiver).or_else(|| {
        let view = reference(receiver)?;
        let Typ::Array(element) = view.referent else {
            return None;
        };
        let Typ::Named(owner) = element.as_ref() else {
            return None;
        };
        if view.mutable || schema(owner).is_none() {
            return None;
        }
        let item = rust_references::value_type(rust_references::SHARED_VALUE, *element)?;
        rust_references::aggregate_referent(&item)?;
        Some(item)
    })?;
    let inactive = zero(&item, schema, &mut Default::default())?;
    let Typ::Named(name) = typ(item) else {
        return None;
    };
    let base = Expr::Ident("#get-slice".into());
    let mut body = vec![Stmt::Let("#get-slice".into(), None, args.remove(0))];
    let at = if let Some(index) = args.pop() {
        body.push(Stmt::Let(
            "#get-index".into(),
            Some(Typ::Named("#rust-integer-usize".into())),
            index,
        ));
        Expr::Ident("#get-index".into())
    } else {
        Expr::Unary {
            op: "rust-integer-literal-usize".into(),
            expr: Box::new(Expr::IntLit(0)),
        }
    };
    let length = Expr::Unary {
        op: "rust-integer-value-usize".into(),
        expr: Box::new(Expr::Call {
            callee: Box::new(Expr::Ident("array-len".into())),
            args: vec![base.clone()],
        }),
    };
    let in_bounds = Expr::Binary {
        op: "<".into(),
        lhs: Box::new(at.clone()),
        rhs: Box::new(length),
    };
    let element = Expr::Unary {
        op: rust_references::SHARED_VALUE.into(),
        expr: Box::new(Expr::Index {
            base: Box::new(base),
            index: Box::new(at),
        }),
    };
    let block = Expr::Block {
        body,
        result: Some(Box::new(Expr::Conditional {
            cond: Box::new(in_bounds),
            then_expr: Box::new(value(name.clone(), true, element)),
            else_expr: Box::new(value(name.clone(), false, inactive)),
        })),
    };
    Some((block, Typ::Named(name)))
}

fn is_str_ref(typ: &Typ) -> bool {
    reference(typ).is_some_and(|view| {
        !view.mutable
            && view.runtime == Typ::String
            && matches!(view.referent, Typ::Named(name) if name == super::source_types::STR)
    })
}

pub(crate) fn is_string_view(typ: &Typ) -> bool {
    is_str_ref(typ)
        || matches!(typ, Typ::Named(name) if payload(name).as_ref().is_some_and(is_str_ref))
}

pub(crate) fn text_option(typ: &Typ) -> bool {
    let borrowed = reference(typ);
    let typ = borrowed.as_ref().map_or(typ, |r| &r.referent);
    let Typ::Named(name) = typ else { return false };
    payload(name).is_some_and(|typ| typ.canonical() == Typ::String)
}

// An elided &str or Option<&str> can accept this borrow. The storage type
// alone cannot distinguish those from a static lifetime or a different owner.
pub(crate) fn accepts_view(source: &Typ, storage: &Typ) -> bool {
    let slice = tuples::typ(&[
        Typ::Named("#rust-source-signature:ref".into()),
        Typ::Named(super::source_types::STR.into()),
    ]);
    if is_str_ref(storage) {
        *source == slice
    } else {
        *source == source_option(slice) && *storage == typ(rust_references::shared_str())
    }
}

fn field(local: &str, name: &str) -> Expr {
    Expr::Field {
        base: Box::new(Expr::Ident(local.into())),
        name: name.into(),
    }
}

pub(crate) fn split_pair() -> Typ {
    tuples::typ(&[
        super::rust_references::shared_str(),
        super::rust_references::shared_str(),
    ])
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
    if *receiver != owned_string()
        || *source != source_string_option()
        || *result != typ(rust_references::shared_str())
        || !accepts_view(destination, result)
    {
        return None;
    }
    deref_value(owner, result)
}

fn deref_value(owner: &str, result: &Typ) -> Option<Expr> {
    let Typ::Named(name) = result else {
        return None;
    };
    let borrowed = Expr::Unary {
        op: rust_references::SHARED_VALUE.into(),
        expr: Box::new(field(owner, "value")),
    };
    let inactive = zero(
        &rust_references::shared_str(),
        &|_| None,
        &mut Default::default(),
    )?;
    Some(Expr::Conditional {
        cond: Box::new(field(owner, "tag")),
        then_expr: Box::new(value(name.clone(), true, borrowed)),
        else_expr: Box::new(value(name.clone(), false, inactive)),
    })
}

pub(crate) fn copy_scalar(typ: &Typ) -> bool {
    matches!(typ, Typ::Bool)
        || matches!(typ, Typ::Named(name) if super::rust_integer_type_name(name).is_some())
}

/// The caller proves a scalar Option or a non-escaping view. Stage both
/// eager arguments once, in source order, even when Some wins.
pub(crate) fn permitted_method(expr: &mut Expr, arguments: &[Option<Typ>]) -> Option<Typ> {
    let Expr::Call { callee, args } = expr else {
        return None;
    };
    let Expr::Ident(name) = callee.as_mut() else {
        return None;
    };
    // Restore ordinary lookup even for an unrelated same-named method.
    let original = name.strip_suffix(PERMITTED)?;
    name.truncate(original.len());
    let method = super::receiver_name(name)?;
    let receiver = arguments.first()?.as_ref()?;
    let local = "#option-receiver";
    let mut body = Vec::new();
    let (result, output) = match (method, arguments) {
        ("as_deref", [_]) => {
            let owned = owned_string();
            let source = if receiver == &owned {
                Expr::Unary {
                    op: rust_references::SHARED_VALUE.into(),
                    expr: Box::new(args.remove(0)),
                }
            } else if reference(receiver).is_some_and(|r| {
                r.referent == owned && r.runtime == rust_references::erase_type(owned.clone())
            }) {
                args.remove(0)
            } else {
                return None;
            };
            body.push(Stmt::Let(local.into(), None, source));
            let borrowed = typ(rust_references::shared_str());
            (deref_value(local, &borrowed)?, borrowed)
        }
        ("or" | "unwrap_or", [_, Some(fallback)]) => {
            let Typ::Named(name) = receiver else {
                return None;
            };
            let item = payload(name).filter(|item| is_str_ref(item) || copy_scalar(item))?;
            let (present, output) = if method == "or" {
                (Expr::Ident(local.into()), receiver.clone())
            } else {
                (field(local, "value"), item)
            };
            if fallback != &output
                && !(matches!(&output, Typ::Named(kind) if super::rust_integer_type_name(kind).is_some())
                    && unsuffixed_integer_literal(&args[1]))
            {
                return None;
            }
            body.push(Stmt::Let(local.into(), None, args.remove(0)));
            // Keep the destination for unsuffixed integers and folded text literals.
            body.push(Stmt::Let(
                "#option-fallback".into(),
                Some(output.clone()),
                args.remove(0),
            ));
            (
                Expr::Conditional {
                    cond: Box::new(field(local, "tag")),
                    then_expr: Box::new(present),
                    else_expr: Box::new(Expr::Ident("#option-fallback".into())),
                },
                output,
            )
        }
        _ => return None,
    };
    *expr = Expr::Block {
        body,
        result: Some(Box::new(result)),
    };
    Some(output)
}

/// `bool::then_some` evaluates its argument even for a false receiver. Store
/// both expressions in order; only Copy scalars need no drop on that path.
pub(crate) fn then_some(expr: &mut Expr, arguments: &[Option<Typ>]) -> Option<Typ> {
    let [Some(Typ::Bool), Some(item)] = arguments else {
        return None;
    };
    let Expr::Call { callee, args } = expr else {
        return None;
    };
    let Expr::Ident(name) = callee.as_ref() else {
        return None;
    };
    if super::receiver_name(name) != Some("then_some") || args.len() != 2 || !copy_scalar(item) {
        return None;
    }
    let Typ::Named(owner) = typ(item.clone()) else {
        return None;
    };
    *expr = Expr::StructInit {
        name: owner.clone(),
        fields: vec![
            ("tag".into(), args.remove(0)),
            ("value".into(), args.remove(0)),
        ],
    };
    Some(Typ::Named(owner))
}

pub(crate) fn integer_bound(expr: &Expr) -> Option<&str> {
    let Expr::Ident(name) = expr else { return None };
    let (owner, "MIN" | "MAX") = name.rsplit_once("::")? else {
        return None;
    };
    super::rust_integer_type_name(owner).map(|_| owner)
}

pub(crate) fn unsuffixed_integer_literal(expr: &Expr) -> bool {
    matches!(expr, Expr::Unary { op, .. } if op == "rust-integer-literal")
}

pub(crate) enum CheckedInteger {
    Neg,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

impl CheckedInteger {
    pub(crate) fn parse(method: &str) -> Option<Self> {
        Some(match method {
            "checked_neg" => Self::Neg,
            "checked_add" => Self::Add,
            "checked_sub" => Self::Sub,
            "checked_mul" => Self::Mul,
            "checked_div" => Self::Div,
            "checked_rem" => Self::Rem,
            _ => return None,
        })
    }

    pub(crate) fn rhs_count(&self) -> usize {
        usize::from(!matches!(self, Self::Neg))
    }
}

fn checked_negation(owner: &str, operand: Expr) -> (Expr, Expr) {
    let fits = Expr::Binary {
        op: "!=".into(),
        lhs: Box::new(operand.clone()),
        rhs: Box::new(Expr::Ident(format!("{owner}::MIN"))),
    };
    let negated = Expr::Unary {
        op: rust_references::NEGATE_VALUE.into(),
        expr: Box::new(operand),
    };
    (fits, negated)
}

/// The frontend proves the primitive owner before Result storage is erased.
/// Check the scoped operand widths as well, before replacing the call.
pub(crate) fn checked_integer_method(expr: &mut Expr, arguments: &[Option<Typ>]) -> Option<Typ> {
    let Expr::Call { callee, args } = expr else {
        return None;
    };
    let Expr::Ident(target) = callee.as_ref() else {
        return None;
    };
    let (owner, method) = target.rsplit_once("::")?;
    let kind = super::rust_integer_type_name(owner)?;
    let unsigned = kind.starts_with('u');
    let method = CheckedInteger::parse(method)?;
    if args.len() != 1 + method.rhs_count() || arguments.len() != args.len() {
        return None;
    }
    let operand = Typ::Named(owner.into());
    for (index, (arg, actual)) in args.iter().zip(arguments).enumerate() {
        if actual.as_ref() != Some(&operand)
            && integer_bound(arg) != Some(owner)
            && !(index == 1 && unsuffixed_integer_literal(arg))
        {
            return None;
        }
    }
    let Typ::Named(result) = typ(operand.clone()) else {
        return None;
    };
    let left = "#checked-left";
    let right = "#checked-right";
    let mut body = vec![Stmt::Let(
        left.into(),
        Some(operand.clone()),
        args.remove(0),
    )];
    if let Some(rhs) = args.pop() {
        body.push(Stmt::Let(right.into(), Some(operand), rhs));
    }
    let lhs = || Expr::Ident(left.into());
    let rhs = || Expr::Ident(right.into());
    let min = || Expr::Ident(format!("{owner}::MIN"));
    let max = || Expr::Ident(format!("{owner}::MAX"));
    let literal = |n| Expr::Unary {
        op: format!("rust-integer-literal-{kind}"),
        expr: Box::new(Expr::IntLit(n)),
    };
    let binary = |op: &str, a, b| Expr::Binary {
        op: op.into(),
        lhs: Box::new(a),
        rhs: Box::new(b),
    };
    let choose = |cond, yes, no| Expr::Conditional {
        cond: Box::new(cond),
        then_expr: Box::new(yes),
        else_expr: Box::new(no),
    };
    let (fits, answer) = match method {
        CheckedInteger::Neg if unsigned => (binary("==", lhs(), literal(0)), literal(0)),
        CheckedInteger::Neg => checked_negation(owner, lhs()),
        CheckedInteger::Add if unsigned => (
            binary("<=", lhs(), binary("-", max(), rhs())),
            binary("+", lhs(), rhs()),
        ),
        CheckedInteger::Sub if unsigned => (binary(">=", lhs(), rhs()), binary("-", lhs(), rhs())),
        CheckedInteger::Add | CheckedInteger::Sub => {
            // Shift only the bound that stays representable. Never negate MIN.
            let (sign, shift, op) = if matches!(method, CheckedInteger::Add) {
                (">=", "-", "+")
            } else {
                ("<", "+", "-")
            };
            let fits = choose(
                binary(sign, rhs(), literal(0)),
                binary("<=", lhs(), binary(shift, max(), rhs())),
                binary(">=", lhs(), binary(shift, min(), rhs())),
            );
            (fits, binary(op, lhs(), rhs()))
        }
        CheckedInteger::Mul if unsigned => (
            binary(
                "||",
                binary("==", rhs(), literal(0)),
                binary("<=", lhs(), binary("/", max(), rhs())),
            ),
            binary("*", lhs(), rhs()),
        ),
        CheckedInteger::Mul => {
            // Divide MIN only by a positive factor. With two negatives, MAX / rhs
            // truncates toward zero to the smallest permissible left factor.
            let positive_rhs = choose(
                binary(">", lhs(), literal(0)),
                binary("<=", lhs(), binary("/", max(), rhs())),
                binary(">=", lhs(), binary("/", min(), rhs())),
            );
            let negative_rhs = choose(
                binary(">", lhs(), literal(0)),
                binary(">=", rhs(), binary("/", min(), lhs())),
                binary(">=", lhs(), binary("/", max(), rhs())),
            );
            let fits = choose(
                binary(">", rhs(), literal(0)),
                positive_rhs,
                choose(
                    binary("<", rhs(), literal(0)),
                    negative_rhs,
                    Expr::BoolLit(true),
                ),
            );
            (fits, binary("*", lhs(), rhs()))
        }
        CheckedInteger::Div | CheckedInteger::Rem => {
            // Rust rejects MIN % -1 just like MIN / -1, even though the remainder is zero.
            let mut fits = binary("!=", rhs(), literal(0));
            if !unsigned {
                fits = binary(
                    "&&",
                    fits,
                    binary(
                        "||",
                        binary("!=", lhs(), min()),
                        binary("!=", rhs(), literal(-1)),
                    ),
                );
            }
            let op = if matches!(method, CheckedInteger::Div) {
                "/"
            } else {
                "%"
            };
            (fits, binary(op, lhs(), rhs()))
        }
    };
    *expr = Expr::Block {
        body,
        result: Some(Box::new(choose(
            fits,
            value(result.clone(), true, answer),
            value(result.clone(), false, literal(0)),
        ))),
    };
    Some(Typ::Named(result))
}

/// Stage the receiver once and keep the callback inside the live branch.
pub(crate) fn and_then(
    receiver: &str,
    source: &mut Expr,
    callback: &str,
    callback_type: Option<&Typ>,
    declared_result: Option<&Typ>,
) -> Option<(Expr, Typ)> {
    let input = payload(receiver)?;
    let Typ::Named(owner) = &input else {
        return None;
    };
    let kind = super::rust_integer_type_name(owner)?;
    let local = "#option-and-then";
    let mut present = field(local, "tag");
    let argument = field(local, "value");
    let (result, output, applied) = match (callback_type, declared_result) {
        (Some(Typ::Named(encoded)), Some(Typ::Named(result))) => {
            let item = super::rust_callables::decode_item(encoded)?;
            let signature = &item.signature;
            let output = payload(result)?;
            // The callable records the source constructor separately from its tagged layout.
            if item.identity != callback
                || !signature.ordinary_rust_form()
                || signature.parameters != std::slice::from_ref(&input)
                || signature.result != source_option(output.clone())
                || !matches!(output, Typ::Named(ref name) if super::rust_integer_type_name(name).is_some())
            {
                return None;
            }
            let call = Expr::Call {
                callee: Box::new(Expr::Ident(item.identity)),
                args: vec![argument],
            };
            (result.as_str(), output, call)
        }
        // The private primitive item has signature fn(I) -> Option<I>. Keep
        // the source owner for MIN so isize uses the target's word width.
        (None, None)
            if kind.starts_with('i')
                && callback.strip_suffix("::checked_neg") == Some(owner.as_str()) =>
        {
            let (fits, negated) = checked_negation(owner, argument);
            present = Expr::Binary {
                op: "&&".into(),
                lhs: Box::new(present),
                rhs: Box::new(fits),
            };
            (receiver, input, value(receiver.into(), true, negated))
        }
        _ => return None,
    };
    let inactive = zero(&output, &|_| None, &mut Default::default())?;
    let block = Expr::Block {
        body: vec![Stmt::Let(
            local.into(),
            Some(Typ::Named(receiver.into())),
            std::mem::replace(source, Expr::UnitLit),
        )],
        result: Some(Box::new(Expr::Conditional {
            cond: Box::new(present),
            then_expr: Box::new(applied),
            else_expr: Box::new(value(result.into(), false, inactive)),
        })),
    };
    Some((block, Typ::Named(result.into())))
}

// A catch binding or unsupported pattern has no concrete source type. Keep
// the existing proof rather than invent an invalid program in unrelated code.
fn disagreement(expected: &Typ, actual: &Typ, message: &str) -> ResolutionFailure {
    if let Some(failure) = type_proofs::prefer_failure(
        type_proofs::failure_in_type(expected),
        type_proofs::failure_in_type(actual),
    ) {
        return failure;
    }
    if actual.is_any() || matches!(actual, Typ::Generic(_)) {
        return ResolutionFailure::Unsupported("unresolved Rust Option payload type".into());
    }
    ResolutionFailure::Invalid(message.into())
}

// Forwarding an existing aggregate must not add a borrow or replace its
// owner. A scalar &String can coerce to &str, but Option<&String> cannot.
pub(crate) fn destination_failure(
    expected: &Typ,
    actual: &Typ,
    value: &Expr,
) -> Option<ResolutionFailure> {
    if expected == actual || *actual == Typ::Void && super::expr_diverges(value) {
        return None;
    }
    let conflict = if expected == &Typ::String {
        matches!(actual, Typ::Named(name) if rust_references::uses_string_storage(name))
            || reference(actual).is_some_and(|r| r.runtime == Typ::String)
    } else if let Some(dst) = reference(expected)
        && dst.runtime == Typ::String
        && (dst.referent == Typ::String
            || matches!(&dst.referent, Typ::Named(name) if name == super::source_types::STR))
    {
        // A plain argument may weaken a borrow or deref String to str, but
        // it cannot borrow an owner, invent mutability, or reverse the deref.
        if actual == &Typ::String {
            dst.mutable || dst.referent == Typ::String || !matches!(value, Expr::StringLit(_))
        } else {
            reference(actual).is_some_and(|src| {
                dst.mutable && !src.mutable
                    || dst.referent == Typ::String
                        && matches!(src.referent, Typ::Named(name) if name == super::source_types::STR)
            })
        }
    } else {
        text_option(expected)
            && reference(expected).is_none_or(|dst| {
                reference(actual).is_none_or(|src| {
                    dst.mutable && !src.mutable
                        || !rust_references::same_source_type(&dst.referent, &src.referent)
                })
            })
    };
    conflict.then(|| {
        disagreement(
            expected,
            actual,
            "text value disagrees with its source destination",
        )
    })
}

/// Use the destination's source payload before integer widths are erased.
pub(crate) fn constructor(
    expr: &mut Expr,
    expected: Option<&Typ>,
    arguments: &[Option<Typ>],
    resolve_source: bool,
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
    // Preliminary float and array checks need the shape but cannot resolve
    // the success value of `?`. In particular, the destination alone cannot
    // prove that a borrowed slice element was dereferenced.
    if some && !resolve_source {
        return Some(typ(payload_type));
    }
    if some
        && matches!(arguments, [None])
        && (is_str_ref(&payload_type) || payload_type == Typ::String)
    {
        let failure = ResolutionFailure::Unsupported(
            "Option text payload requires a proven source type".into(),
        );
        *expr = Expr::Ident(failure.symbol());
        return Some(failure.typ());
    }
    if some && let Some(actual) = arguments.first().and_then(Option::as_ref) {
        use super::source_types::{PATH, PATH_BUF, STR, is_path};
        let path = |typ: &Typ| matches!(typ, Typ::Named(name) if is_path(name));
        let agrees = match (reference(&payload_type), reference(actual)) {
            _ if payload_type == Typ::String => actual == &Typ::String,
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
        } else if payload_type.canonical() == Typ::String {
            Some(disagreement(
                &payload_type,
                actual,
                "Option payload reference disagrees with its source destination",
            ))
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

/// Whether a string literal pattern lies under a field that owns a String.
/// Such a literal is borrowed text and cannot match an owned String: rustc
/// rejects it with E0308. A literal at the top level is checked separately.
pub(crate) fn owned_text_literal(
    source: &str,
    typ: &Typ,
    schema: &impl Fn(&str) -> Option<Vec<(String, Typ)>>,
) -> bool {
    fn walk(
        pattern: &MatchPattern,
        typ: &Typ,
        owned: bool,
        schema: &impl Fn(&str) -> Option<Vec<(String, Typ)>>,
    ) -> bool {
        if let Typ::Named(owner) = typ
            && let Some(reference) = super::rust_references::decode(owner)
        {
            return walk(pattern, &reference.referent, owned, schema);
        }
        match pattern {
            MatchPattern::StringPat(_) => owned,
            MatchPattern::TuplePat(items) => {
                let Typ::Named(owner) = typ else {
                    return false;
                };
                let Some(fields) = super::tuples::fields(owner) else {
                    return false;
                };
                items
                    .iter()
                    .zip(fields.iter())
                    .any(|(item, (_, typ))| walk(item, typ, typ == &Typ::String, schema))
            }
            MatchPattern::StructPat { name, fields } => fields.iter().any(|(field, inner)| {
                // A resolved Option pattern names its payload in `value`.
                let field_type = match payload(name) {
                    Some(payload) if field == "value" => Some(payload),
                    _ => schema(name).and_then(|declared| {
                        declared
                            .iter()
                            .find(|(name, _)| name == field)
                            .map(|(_, typ)| typ.clone())
                    }),
                };
                field_type.is_some_and(|typ| walk(inner, &typ, typ == Typ::String, schema))
            }),
            _ => false,
        }
    }
    MatchPattern::parse(source).is_ok_and(|parsed| walk(&parsed, typ, false, schema))
}
