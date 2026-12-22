//! Bound satisfaction uses the same lexical trait/impl catalog as static dispatch.
use super::*;
use crate::core_ir::rust_generics::{TraitMethod, TraitObligation};

/// The bounds of one generic function, split by where each is proved.
#[derive(Default)]
pub(crate) struct Bounds {
    /// Proved by the declaring file's catalog, which lists every implementation.
    pub(crate) proved: Vec<TraitObligation>,
    /// Parameters whose bound names a trait that catalog cannot see. A
    /// specialization proves such a bound at each use, where the method must
    /// resolve to one implementation for the concrete type.
    pub(crate) deferred: Vec<Typ>,
}

pub(super) fn obligations(
    index: &Index,
    function: &syn::ItemFn,
    frame: &Frame,
) -> Result<Option<Bounds>, Failure> {
    if !frame.source_is_active() || attrs_presence(&function.attrs) != Presence::Active {
        return Ok(None);
    }
    let frame = frame.generics(&function.sig.generics);
    let parameters = crate::compiler::rust_front::declared_type_parameters(&function.sig.generics);
    let mut result = Bounds::default();
    let mut seen = Vec::new();
    let mut add = |receiver: Typ,
                   bounds: &syn::punctuated::Punctuated<syn::TypeParamBound, syn::Token![+]>,
                   result: &mut Bounds|
     -> Result<bool, Failure> {
        if let Some(failure) = crate::core_ir::type_proofs::failure_in_type(&receiver) {
            return Err(failure);
        }
        for bound in bounds {
            let syn::TypeParamBound::Trait(bound) = bound else {
                return Ok(false);
            };
            if bound.lifetimes.is_some() || !matches!(bound.modifier, syn::TraitBoundModifier::None)
            {
                return Ok(false);
            }
            match trait_nominal(&bound.path, &frame) {
                Err(failure) if failure.is_invalid() => return Err(failure),
                // A trait imported from another crate is outside this catalog.
                Err(_)
                    if !named(&bound.path, REFUSED_PRELUDE_TRAITS)
                        && deferrable(&receiver, &parameters, &bound.path) =>
                {
                    defer(&receiver, result)
                }
                // A trait of the standard library, named by its crate path or
                // by its prelude name, is outside every source catalog too.
                Ok(None)
                    if standard_library_trait(&bound.path, frame.implicit_prelude())
                        && !named(&bound.path, REFUSED_PRELUDE_TRAITS)
                        && deferrable(&receiver, &parameters, &bound.path) =>
                {
                    defer(&receiver, result)
                }
                // Only local proofs enumerate implementations in this catalog.
                Ok(Some((identity, false))) if !index.incomplete => {
                    if seen.contains(&(receiver.clone(), identity.clone())) {
                        continue;
                    }
                    let Some(implementations) = implementations(index, &identity, &frame)? else {
                        return Ok(false);
                    };
                    let methods = methods(index, &identity, &receiver, &frame)?;
                    seen.push((receiver.clone(), identity));
                    result.proved.push(TraitObligation {
                        receiver: receiver.clone(),
                        implementations,
                        methods,
                    });
                }
                _ => return Ok(false),
            }
        }
        Ok(true)
    };
    for parameter in &function.sig.generics.params {
        let syn::GenericParam::Type(parameter) = parameter else {
            return Ok(None);
        };
        if attrs_presence(&parameter.attrs) != Presence::Active
            || parameter.default.is_some()
            || !add(
                Typ::Generic(parameter.ident.to_string()),
                &parameter.bounds,
                &mut result,
            )?
        {
            return Ok(None);
        }
    }
    if let Some(clause) = &function.sig.generics.where_clause {
        for predicate in &clause.predicates {
            let syn::WherePredicate::Type(predicate) = predicate else {
                return Ok(None);
            };
            if predicate.lifetimes.is_some() {
                return Ok(None);
            }
            let _scope = frame.enter();
            if !add(
                crate::compiler::rust_front::map_type(&predicate.bounded_ty),
                &predicate.bounds,
                &mut result,
            )? {
                return Ok(None);
            }
        }
    }
    Ok((!result.proved.is_empty() || !result.deferred.is_empty()).then_some(result))
}

/// A bound is proved where a specialization calls one of the trait's methods.
/// Auto traits and `Copy` act without a method call, and the engine does not
/// model what they guarantee, so a bound on one still needs constraint resolution.
const REFUSED_PRELUDE_TRAITS: &[&str] = &[
    "Send",
    "Sync",
    "Unpin",
    "UnwindSafe",
    "RefUnwindSafe",
    "Freeze",
    "Copy",
];
/// The traits the standard prelude brings into scope without a path.
const PRELUDE_TRAITS: &[&str] = &[
    "Copy",
    "Clone",
    "Sized",
    "Default",
    "Drop",
    "Fn",
    "FnMut",
    "FnOnce",
    "Iterator",
    "Extend",
    "IntoIterator",
    "DoubleEndedIterator",
    "ExactSizeIterator",
    "AsRef",
    "AsMut",
    "Into",
    "From",
    "ToString",
    "TryFrom",
    "TryInto",
];
fn named(path: &syn::Path, names: &[&str]) -> bool {
    path.segments
        .last()
        .is_some_and(|segment| names.contains(&segment.ident.to_string().as_str()))
}
fn standard_library_trait(path: &syn::Path, prelude: bool) -> bool {
    path.segments.first().is_some_and(|segment| {
        matches!(segment.ident.to_string().as_str(), "std" | "core" | "alloc")
            || (prelude && path.segments.len() == 1 && named(path, PRELUDE_TRAITS))
    })
}
fn defer(receiver: &Typ, result: &mut Bounds) {
    if !result.deferred.contains(receiver) {
        result.deferred.push(receiver.clone());
    }
}
/// Only a bound on one of the function's own type parameters can wait for its
/// uses. The trait path may carry type arguments but nothing else: associated
/// type bindings, lifetimes, const arguments and `Fn` sugar all need the bound
/// itself to be checked.
fn deferrable(receiver: &Typ, parameters: &[String], path: &syn::Path) -> bool {
    match receiver {
        Typ::Generic(name) if parameters.contains(name) => {}
        _ => return false,
    }
    path.segments
        .iter()
        .all(|segment| match &segment.arguments {
            syn::PathArguments::None => true,
            syn::PathArguments::AngleBracketed(arguments) => arguments
                .args
                .iter()
                .all(|argument| matches!(argument, syn::GenericArgument::Type(_))),
            syn::PathArguments::Parenthesized(_) => false,
        })
}

fn methods(
    index: &Index,
    identity: &Identity,
    receiver: &Typ,
    frame: &Frame,
) -> Result<Vec<TraitMethod>, Failure> {
    let Some((module, declaration)) = index.trait_sources.get(identity) else {
        return Ok(vec![]);
    };
    let declaring = Frame {
        catalog: frame.catalog.clone(),
        module: module.clone(),
        locals: vec![],
    };
    let scalar = |typ: &Typ| {
        matches!(typ, Typ::Void | Typ::Bool)
            || matches!(typ, Typ::Named(name) if crate::core_ir::rust_integer_type_name(name).is_some())
            || crate::core_ir::rust_floats::kind(typ).is_some()
    };
    let mut methods = Vec::new();
    for member in &declaration.items {
        let syn::TraitItem::Fn(method) = member else {
            continue;
        };
        let Some(argument) = method.sig.receiver() else {
            continue;
        };
        // Lookup precedes invocation proofs: an unsupported method can still
        // win receiver priority or make a same-priority call ambiguous.
        let receiver = argument.colon_token.is_none().then(|| {
            if argument.reference.is_some() {
                let op = if argument.mutability.is_some() {
                    crate::core_ir::rust_references::MUTABLE_VALUE
                } else {
                    crate::core_ir::rust_references::SHARED_VALUE
                };
                crate::core_ir::rust_references::value_type(op, receiver.clone())
                    .expect("reference operator supplies a receiver type")
            } else {
                receiver.clone()
            }
        });
        let mut signature = method.sig.clone();
        signature.inputs = signature
            .inputs
            .into_iter()
            .filter(|input| !matches!(input, syn::FnArg::Receiver(_)))
            .collect();
        let signature = match (
            &receiver,
            source_signatures::declaration(&signature, &declaring),
        ) {
            (Some(receiver), Ok(mut signature))
                if !argument.reference.as_ref().is_some_and(|(_, lifetime)| {
                    argument.mutability.is_some() || lifetime.is_some()
                }) && signature.ordinary_rust_form()
                    && signature.parameters.iter().all(&scalar)
                    && scalar(&signature.result) =>
            {
                signature.parameters.insert(0, receiver.clone());
                Some(signature)
            }
            (_, Err(failure)) if failure.is_invalid() => return Err(failure),
            _ => None,
        };
        let mut targets = Vec::new();
        for record in &index.implementations {
            let Some((_, path, _)) = &record.item.trait_ else {
                continue;
            };
            let implementation = Frame {
                catalog: frame.catalog.clone(),
                module: record.module.clone(),
                locals: vec![],
            };
            if !matches!(trait_nominal(path, &implementation)?, Some((owner, false)) if &owner == identity)
            {
                continue;
            }
            let syn::Type::Path(owner) = record.item.self_ty.as_ref() else {
                continue;
            };
            let Some((owner, false)) = nominal(&owner.path, &implementation)? else {
                continue;
            };
            let symbol = super::super::super::impl_method_symbol(&record.item, &method.sig.ident);
            let symbol = record
                .module
                .iter()
                .chain(std::iter::once(&symbol))
                .cloned()
                .collect::<Vec<_>>()
                .join("::");
            targets.push((
                Typ::Named(format!("crate::{}", owner.join("::"))),
                format!("crate::{symbol}"),
            ));
        }
        methods.push(TraitMethod {
            name: method.sig.ident.to_string(),
            receiver,
            signature,
            targets,
        });
    }
    Ok(methods)
}

fn implementations(
    index: &Index,
    identity: &Identity,
    frame: &Frame,
) -> Result<Option<Vec<Typ>>, Failure> {
    let Some((_, declaration)) = index.trait_sources.get(identity) else {
        return Ok(None);
    };
    // Auto/unsafe traits, supertraits, defaults and associated items need their
    // own obligations. An ordinary bound cannot erase any of those contracts.
    if declaration.unsafety.is_some()
        || declaration.auto_token.is_some()
        || constrained(&declaration.generics)
        || !declaration.supertraits.is_empty()
        || declaration.items.iter().any(|member| {
            !matches!(member, syn::TraitItem::Fn(method)
                if method.default.is_none()
                    && attrs_presence(&method.attrs) == Presence::Active)
        })
    {
        return Ok(None);
    }
    let mut implementations = Vec::new();
    for record in &index.implementations {
        let Some((negative, path, _)) = &record.item.trait_ else {
            continue;
        };
        let declaring = Frame {
            catalog: frame.catalog.clone(),
            module: record.module.clone(),
            locals: vec![],
        }
        .generics(&record.item.generics);
        let Some((trait_id, generic)) = trait_nominal(path, &declaring)? else {
            // Unowned source must not become evidence of a definite impl set.
            return Ok(None);
        };
        if &trait_id != identity {
            continue;
        }
        if generic
            || negative.is_some()
            || record.presence != Presence::Active
            || record.item.unsafety.is_some()
            || record.item.defaultness.is_some()
            || constrained(&record.item.generics)
        {
            return Ok(None);
        }
        let syn::Type::Path(receiver) = record.item.self_ty.as_ref() else {
            return Ok(None);
        };
        if receiver.qself.is_some() {
            return Ok(None);
        }
        let Some((owner, false)) = nominal(&receiver.path, &declaring)? else {
            return Ok(None);
        };
        if index.unmodeled_receivers.contains(&owner) {
            return Ok(None);
        }
        let mut methods = HashSet::new();
        for member in &record.item.items {
            let syn::ImplItem::Fn(method) = member else {
                return Ok(None);
            };
            if attrs_presence(&method.attrs) == Presence::Inactive {
                continue;
            }
            if attrs_presence(&method.attrs) != Presence::Active || method.defaultness.is_some() {
                return Ok(None);
            }
            let name = method.sig.ident.to_string();
            index.member_role(identity, &name)?;
            if !methods.insert(name) {
                return Err(Failure::Invalid(
                    "duplicate source trait implementation member".into(),
                ));
            }
            index.signature(record, method, frame)?;
        }
        if methods.len() != declaration.items.len() {
            return Err(Failure::Invalid(
                "source trait implementation is missing a required member".into(),
            ));
        }
        // Crate-root paths survive bottom-up inline-module prefixing, then use
        // the existing root canonicalization and dependency qualification walk.
        implementations.push(Typ::Named(format!("crate::{}", owner.join("::"))));
    }
    Ok(Some(implementations))
}
