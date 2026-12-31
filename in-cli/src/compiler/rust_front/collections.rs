//! Source collection types and concrete storage for ordered maps and stored Results.
use super::*;
use crate::core_ir::rust_references as references;

const MAP: &str = "#rust-btree-map:";
const RESULT: &str = "#rust-stored-result:";

pub(super) fn copied_prefix(
    call: &syn::ExprMethodCall,
    locals: &mut HashMap<String, String>,
) -> Option<Expr> {
    let arguments = call.turbofish.as_ref()?;
    let syn::GenericArgument::Type(syn::Type::Path(vector)) = arguments.args.first()? else {
        return None;
    };
    let mut owner = vector.path.clone();
    let segment = owner.segments.last_mut()?;
    let syn::PathArguments::AngleBracketed(items) = &segment.arguments else {
        return None;
    };
    if !call.args.is_empty()
        || arguments.args.len() != 1
        || vector.qself.is_some()
        || items.args.len() != 1
        || !matches!(
            items.args.first(),
            Some(syn::GenericArgument::Type(syn::Type::Infer(_)))
        )
    {
        return None;
    }
    segment.arguments = syn::PathArguments::None;
    let mut source = call.receiver.as_ref();
    let mut limit = None;
    for method in ["copied", "take", "iter"] {
        let syn::Expr::MethodCall(step) = unparenthesized(source) else {
            return None;
        };
        if step.method != method
            || step.turbofish.is_some()
            || !step.attrs.is_empty()
            || step.args.len() != usize::from(method == "take")
        {
            return None;
        }
        if method == "take" {
            let count = unparenthesized(&step.args[0]);
            if !matches!(count, syn::Expr::Lit(_) | syn::Expr::Path(_)) {
                return None;
            }
            limit = fixed_array_length(count).ok()?;
        }
        source = step.receiver.as_ref();
    }
    // Clamping reads the length twice. Only repeat a local place, never a call.
    let syn::Expr::Path(place) = unparenthesized(source) else {
        return None;
    };
    if place.qself.is_some()
        || !place.attrs.is_empty()
        || !locals.contains_key(&format!("{LENGTH_LOCAL}{}", place.path.get_ident()?))
        || owner
            .segments
            .iter()
            .any(|part| !matches!(part.arguments, syn::PathArguments::None))
        || !type_aliases::standard_collection(
            &owner,
            "#rust-source-signature:std:vec:Vec",
            &["iter", "take", "copied", "collect"],
        )
    {
        return None;
    }
    let limit = limit?;
    let slice: syn::Expr =
        syn::parse_quote!(#place[..if #place.len() < #limit { #place.len() } else { #limit }]);
    Some(Expr::Call {
        callee: Box::new(Expr::Ident(COPIED_PREFIX.into())),
        args: vec![lower_expr_in_position(
            &slice,
            locals,
            ExprPosition::SharedPlace,
        )],
    })
}

/// Preserve the source pair before nominal lowering turns `HashMap<_, _>`
/// into an opaque name. No call-site destination participates in this proof.
pub(super) fn infer_cloned_pair_maps(function: &mut syn::ItemFn) -> bool {
    use syn::ext::IdentExt;
    use type_aliases::{Presence, attrs_presence};

    if !function.sig.generics.params.is_empty()
        || function.sig.generics.where_clause.is_some()
        || attrs_presence(&function.attrs) != Presence::Active
    {
        return false;
    }
    let mut inferred = false;
    for arg in &function.sig.inputs {
        let syn::FnArg::Typed(input) = arg else {
            continue;
        };
        let syn::Type::Reference(view) = input.ty.as_ref() else {
            continue;
        };
        let syn::Type::Slice(slice) = view.elem.as_ref() else {
            continue;
        };
        let syn::Type::Tuple(pair) = slice.elem.as_ref() else {
            continue;
        };
        let syn::Pat::Ident(param) = input.pat.as_ref() else {
            continue;
        };
        if view.mutability.is_some()
            || pair.elems.len() != 2
            || !simple_local_pattern(&input.pat)
            || attrs_presence(&input.attrs) != Presence::Active
        {
            continue;
        }
        // Items are visible throughout their block, even after the initializer.
        if function
            .block
            .stmts
            .iter()
            .any(|s| matches!(s, syn::Stmt::Item(_) | syn::Stmt::Macro(_)))
        {
            return false;
        }
        'locals: for stmt in &mut function.block.stmts {
            let syn::Stmt::Local(local) = stmt else {
                continue;
            };
            // Stop at a shadow or any pattern whose bindings we cannot exclude.
            let binder = match &local.pat {
                syn::Pat::Type(typed) => typed.pat.as_ref(),
                pat => pat,
            };
            let syn::Pat::Ident(id) = binder else { break };
            if id.subpat.is_some() || id.ident.unraw() == param.ident.unraw() {
                break;
            }
            if id.by_ref.is_some() || attrs_presence(&local.attrs) != Presence::Active {
                continue;
            }
            let (syn::Pat::Type(pattern), Some(init)) = (&mut local.pat, &local.init) else {
                continue;
            };
            let syn::Type::Path(map) = pattern.ty.as_mut() else {
                continue;
            };
            if init.diverge.is_some() || map.qself.is_some() {
                continue;
            }
            let mut receiver = init.expr.as_ref();
            for method in ["collect", "cloned", "iter"] {
                let syn::Expr::MethodCall(call) = unparenthesized(receiver) else {
                    continue 'locals;
                };
                if call.method != method
                    || !call.args.is_empty()
                    || call.turbofish.is_some()
                    || !call.attrs.is_empty()
                {
                    continue 'locals;
                }
                receiver = &call.receiver;
            }
            if !matches!(unparenthesized(receiver), syn::Expr::Path(path)
                if path.qself.is_none() && path.attrs.is_empty() && path.path.is_ident(&param.ident))
            {
                continue;
            }
            let mut owner = map.path.clone();
            let Some(segment) = owner.segments.last_mut() else {
                continue;
            };
            segment.arguments = syn::PathArguments::None;
            let Some(segment) = map.path.segments.last_mut() else {
                continue;
            };
            let syn::PathArguments::AngleBracketed(slots) = &mut segment.arguments else {
                continue;
            };
            if segment.ident != "HashMap"
                || slots.args.len() != 2
                || !slots
                    .args
                    .iter()
                    .all(|slot| matches!(slot, syn::GenericArgument::Type(syn::Type::Infer(_))))
                || owner
                    .segments
                    .iter()
                    .any(|part| !matches!(part.arguments, syn::PathArguments::None))
                || !type_aliases::standard_collection(
                    &owner,
                    "#rust-source-signature:std:collections:HashMap",
                    &["iter", "cloned", "collect"],
                )
                || !pair.elems.iter().all(|field| {
                    match type_aliases::source_signature_type(field) {
                        Ok(Typ::Bool) => true,
                        Ok(Typ::Named(name)) => {
                            name == "#rust-source-signature:std:string:String"
                                || crate::core_ir::rust_integer_type_name(&name).is_some()
                                || crate::core_ir::source_types::nominal_identity(&name).is_some()
                        }
                        _ => false,
                    }
                })
            {
                continue;
            }
            slots.args = pair
                .elems
                .iter()
                .cloned()
                .map(syn::GenericArgument::Type)
                .collect();
            inferred = true;
        }
    }
    inferred
}

fn map_type(key: Typ, value: Typ) -> Typ {
    let Typ::Named(pair) = crate::core_ir::tuples::typ(&[key, value]) else {
        unreachable!("a pair has a tuple identity")
    };
    Typ::Named(format!("{MAP}{pair}"))
}

fn pair(name: &str) -> Option<Typ> {
    let pair = name.strip_prefix(MAP)?;
    (crate::core_ir::tuples::fields(pair)?.len() == 2).then(|| Typ::Named(pair.into()))
}

pub(crate) fn result_fields(name: &str) -> Option<Vec<(String, Typ)>> {
    let fields = crate::core_ir::tuples::fields(name.strip_prefix(RESULT)?)?;
    (fields.len() == 3 && fields[0].1 == Typ::Bool).then_some(fields)
}

/// Project exact standard source identities into owned storage, not rustc's
/// collection/enum layouts. In particular a stored Result retains both variants.
pub(super) fn storage(source: &Typ) -> Option<Typ> {
    match source {
        Typ::Named(name) if name.starts_with("#rust-source-signature:") => match name.as_str() {
            "#rust-source-signature:std:string:String" => Some(Typ::String),
            // Keep component semantics until method resolution, then store the path as text.
            name if crate::core_ir::source_types::is_path(name) => Some(source.clone()),
            _ => crate::core_ir::source_types::nominal_identity(name)
                .map(|identity| Typ::Named(identity.into())),
        },
        Typ::Named(name) => {
            if let Some(fields) = crate::core_ir::tuples::fields(name) {
                let types = fields.iter().map(|(_, typ)| typ).collect::<Vec<_>>();
                if let Some(Typ::Named(constructor)) = types.first() {
                    match (constructor.as_str(), types.as_slice()) {
                        (
                            "#rust-source-signature:ref" | "#rust-source-signature:ref-mut",
                            [_, value],
                        ) => {
                            if constructor == "#rust-source-signature:ref"
                                && matches!(value, Typ::Named(name) if name == crate::core_ir::source_types::STR)
                            {
                                return Some(references::shared_str());
                            }
                            return references::value_type(
                                if constructor == "#rust-source-signature:ref-mut" {
                                    references::MUTABLE_VALUE
                                } else {
                                    references::SHARED_VALUE
                                },
                                storage(value)?,
                            );
                        }
                        ("#rust-source-signature:slice", [_, item]) => {
                            return Some(Typ::Array(Box::new(storage(item)?)));
                        }
                        ("#rust-source-signature:std:vec:Vec", [_, item]) => {
                            let element =
                                type_aliases::owned_vector_element((*item).clone()).ok()?;
                            return Some(Typ::Vector(Box::new(element)));
                        }
                        ("#rust-source-signature:std:option:Option", [_, value]) => {
                            return Some(crate::core_ir::rust_options::typ(storage(value)?));
                        }
                        ("#rust-source-signature:std:boxed:Box", [_, value]) => {
                            return Some(crate::core_ir::rust_boxes::typ(storage(value)?));
                        }
                        ("#rust-source-signature:std:result:Result", [_, value, error]) => {
                            let Typ::Named(shape) = crate::core_ir::tuples::typ(&[
                                Typ::Bool,
                                storage(value)?,
                                storage(error)?,
                            ]) else {
                                unreachable!("a Result has a tagged storage shape")
                            };
                            return Some(Typ::Named(format!("{RESULT}{shape}")));
                        }
                        ("#rust-source-signature:std:collections:BTreeMap", [_, key, value]) => {
                            return Some(map_type(storage(key)?, storage(value)?));
                        }
                        ("#rust-source-signature:tuple", [_, items @ ..]) => {
                            return Some(crate::core_ir::tuples::typ(
                                &items
                                    .iter()
                                    .copied()
                                    .map(storage)
                                    .collect::<Option<Vec<_>>>()?,
                            ));
                        }
                        _ if constructor.starts_with("#rust-source-signature:") => return None,
                        _ => {}
                    }
                }
                return Some(crate::core_ir::tuples::typ(
                    &types.into_iter().map(storage).collect::<Option<Vec<_>>>()?,
                ));
            }
            crate::core_ir::rust_integer_type_name(name).map(|_| source.clone())
        }
        Typ::Int | Typ::Bool | Typ::Float | Typ::String | Typ::Void => Some(source.clone()),
        _ => None,
    }
}

pub(super) fn member(owner: &Typ, member: &str) -> Option<String> {
    let Typ::Named(name) = owner else {
        return None;
    };
    pair(name)?;
    matches!(member, "new" | "len" | "is_empty").then(|| format!("{name}::{member}"))
}

pub(super) fn retain_helpers(module: &mut UnifiedModule) {
    let maps = std::cell::RefCell::new(std::collections::BTreeSet::new());
    crate::core_bindings::rewrite_named_types(&mut module.decls, &|name| {
        if pair(name).is_some() || result_fields(name).is_some() {
            maps.borrow_mut().insert(name.to_owned());
        }
        None
    });
    crate::core_opt::map_decl_exprs_mut(&mut module.decls, &mut |expr| {
        if let Expr::Ident(target) = expr
            && let Some((owner, _)) = target.rsplit_once("::")
            && pair(owner).is_some()
        {
            maps.borrow_mut().insert(owner.to_owned());
        }
    });
    let mut completed = HashSet::new();
    loop {
        let Some(name) = maps.borrow_mut().pop_first() else {
            break;
        };
        if !completed.insert(name.clone()) {
            continue;
        }
        let first = module.decls.len();
        if let Some(fields) = result_fields(&name) {
            module.decls.push(Decl::Struct {
                name,
                fields,
                type_params: vec![],
            });
        } else {
            let entries = Typ::Vector(Box::new(pair(&name).expect("collected a concrete map")));
            let typ = Typ::Named(name.clone());
            let field = || Expr::Field {
                base: Box::new(Expr::Ident("self".into())),
                name: "entries".into(),
            };
            let length = || Expr::Call {
                callee: Box::new(Expr::Ident("array-len".into())),
                args: vec![field()],
            };
            module.decls.push(Decl::Struct {
                name: name.clone(),
                fields: vec![("entries".into(), entries.clone())],
                type_params: vec![],
            });
            module.decls.push(Decl::Function {
                name: format!("{name}::new"),
                params: vec![],
                ret: typ.clone(),
                body: vec![Stmt::Return(Some(Expr::StructInit {
                    name: name.clone(),
                    fields: vec![(
                        "entries".into(),
                        Expr::Block {
                            body: vec![Stmt::Let(
                                "#map-entries".into(),
                                Some(entries),
                                Expr::ArrayLit(vec![]),
                            )],
                            result: Some(Box::new(Expr::Ident("#map-entries".into()))),
                        },
                    )],
                }))],
                type_params: vec![],
            });
            for (method, ret, result) in [
                ("len", Typ::Named("#rust-integer-usize".into()), length()),
                (
                    "is_empty",
                    Typ::Bool,
                    Expr::Binary {
                        op: "==".into(),
                        lhs: Box::new(length()),
                        rhs: Box::new(Expr::IntLit(0)),
                    },
                ),
            ] {
                module.decls.push(Decl::Function {
                    name: format!("{name}::{method}"),
                    params: vec![("self".into(), typ.clone())],
                    ret,
                    body: vec![Stmt::Return(Some(result))],
                    type_params: vec![],
                });
            }
        }
        crate::core_bindings::rewrite_named_types(&mut module.decls[first..], &|name| {
            if pair(name).is_some() || result_fields(name).is_some() {
                maps.borrow_mut().insert(name.to_owned());
            }
            None
        });
    }
}
