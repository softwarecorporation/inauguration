//! Source-owned enum constructors and discriminant patterns.
use super::*;
use crate::core_ir::rust_options;
use type_aliases::VariantUse;

pub(super) fn zero(typ: &Typ) -> Option<Expr> {
    if let Typ::Named(name) = typ
        && let Some(kind) = crate::core_ir::rust_integer_type_name(name)
    {
        return Some(rust_integer_literal(0, kind));
    }
    if let Some(kind) = crate::core_ir::rust_floats::kind(typ) {
        return Some(crate::core_ir::rust_floats::literal("0.0", Some(kind)));
    }
    match typ {
        Typ::Int => Some(Expr::IntLit(0)),
        Typ::Bool => Some(Expr::BoolLit(false)),
        Typ::Float => Some(Expr::FloatLit(crate::core_ir::FloatVal(0.0))),
        Typ::String => Some(Expr::StringLit(String::new())),
        Typ::Void => Some(Expr::UnitLit),
        _ => None,
    }
}

// Resolve the owner at the use site and its fields in the declaring module.
// Only scalar leaves can pad this inner record; never follow a recursive edge.
fn enum_padding(field: &syn::Field, typ: &Typ) -> Option<Expr> {
    let Typ::Named(name) = typ else { return None };
    if type_aliases::attrs_presence(&field.attrs) != type_aliases::Presence::Active {
        return None;
    }
    let source = type_aliases::source_signature_type(&field.ty).ok()?;
    if let Some(payload) = rust_options::payload(name) {
        if collections::storage(&source).as_ref() != Some(typ) {
            return None;
        }
        return Some(rust_options::value(name.clone(), false, zero(&payload)?));
    }
    let (frame, declared) = type_aliases::enum_declaration(name)?;
    let identity = name.strip_prefix("crate::").unwrap_or(name);
    if source != crate::core_ir::source_types::nominal(identity)
        || !frame.source_is_active()
        || type_aliases::attrs_presence(&declared.item.attrs) != type_aliases::Presence::Active
        || !declared.item.generics.params.is_empty()
        || declared.item.generics.where_clause.is_some()
    {
        return None;
    }
    let _scope = frame.enter();
    let mut variants = HashSet::new();
    let mut fields = vec![("__discriminant".into(), Expr::IntLit(0))];
    for variant in &declared.item.variants {
        match type_aliases::attrs_presence(&variant.attrs) {
            type_aliases::Presence::Inactive => continue,
            type_aliases::Presence::Conditional => return None,
            type_aliases::Presence::Active => {}
        }
        if variant.discriminant.is_some() || !variants.insert(&variant.ident) {
            return None;
        }
        // The sibling catalog indexes enum names but omits imports and aliases.
        if frame.in_library() && !matches!(variant.fields, syn::Fields::Unit) {
            return None;
        }
        for (source, (slot, typ)) in variant.fields.iter().zip(variant_fields(variant)) {
            let exact = type_aliases::source_signature_type(&source.ty).ok()?;
            if type_aliases::attrs_presence(&source.attrs) != type_aliases::Presence::Active
                || typ == Typ::Void
                || (exact != typ && collections::storage(&exact).as_ref() != Some(&typ))
            {
                return None;
            }
            fields.push((format!("{}_{slot}", variant.ident), zero(&typ)?));
        }
    }
    (!variants.is_empty()).then(|| Expr::StructInit {
        name: name.clone(),
        fields,
    })
}

pub(super) fn variant_fields(variant: &syn::Variant) -> impl Iterator<Item = (String, Typ)> {
    variant.fields.iter().enumerate().map(|(index, field)| {
        let name = field
            .ident
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_else(|| index.to_string());
        let mut typ = map_type(&field.ty);
        // map_type also retains unknown spellings. Never use one as proof
        // that a nested module imported a same-named root enum.
        if let Typ::Named(identity) = &typ
            && !identity.contains("::")
            && let syn::Type::Path(path) = &field.ty
            && type_aliases::enum_declaration(identity).is_some()
        {
            if !matches!(type_aliases::resolve(&path.path), Ok(Some(ref owned)) if owned == &typ) {
                typ = crate::core_ir::type_proofs::ResolutionFailure::Unsupported(format!(
                    "unresolved enum payload `{identity}`"
                ))
                .typ();
            } else if type_aliases::nested_in_linked_crate() {
                // Keep the root explicit until the linker assigns its namespace.
                typ = Typ::Named(format!("crate::{identity}"));
            }
        }
        (name, typ)
    })
}

// An opaque standard error has a known source identity but no owned ABI.
// Keep its tag reserved, without inventing a slot or a way to construct it.
fn opaque_error(owner: &str, variant: &syn::Variant) -> bool {
    let syn::Fields::Unnamed(fields) = &variant.fields else {
        return false;
    };
    if fields.unnamed.len() != 1 {
        return false;
    }
    let field = &fields.unnamed[0];
    let Some((frame, declared)) = type_aliases::enum_declaration(owner) else {
        return false;
    };
    if frame.in_library()
        || !frame.source_is_active()
        || !declared.item.generics.params.is_empty()
        || type_aliases::attrs_presence(&field.attrs) != type_aliases::Presence::Active
    {
        return false;
    }
    let _scope = frame.enter();
    matches!(type_aliases::source_signature_type(&field.ty), Ok(Typ::Named(name)) if name == "#rust-source-signature:std:io:Error")
}

pub(super) fn declarations(item: &syn::ItemEnum) -> Option<Vec<Decl>> {
    let name = item.ident.to_string();
    let mut fields = vec![("__discriminant".into(), Typ::Int)];
    let mut variants = Vec::new();
    let mut tags = HashSet::new();
    for variant in &item.variants {
        match type_aliases::attrs_presence(&variant.attrs) {
            type_aliases::Presence::Inactive => continue,
            type_aliases::Presence::Conditional => return None,
            type_aliases::Presence::Active => {}
        }
        let enum_name = &item.ident;
        let member = &variant.ident;
        let path = syn::parse_quote!(#enum_name::#member);
        let (owner, _, tag) = type_aliases::enum_variant(&path)?;
        if !tags.insert(tag) {
            return None;
        }
        if opaque_error(&owner, variant) {
            continue;
        }
        let payload = variant_fields(variant)
            .map(|(field, typ)| (format!("{member}_{field}"), typ))
            .collect::<Vec<_>>();
        fields.extend(payload.clone());
        variants.push((variant, tag, payload));
    }
    let mut declarations = vec![Decl::Struct {
        name: name.clone(),
        fields: fields.clone(),
        type_params: vec![],
    }];
    // Inactive variant slots are padding. Only materialize a constructor when
    // every slot has an owned representation; recursive/opaque payloads must
    // not be replaced by guessed integer storage.
    let mut defaults = vec![Expr::IntLit(0)];
    for (variant, _, payload) in &variants {
        for (field, (_, typ)) in variant.fields.iter().zip(payload) {
            let Some(value) = zero(typ).or_else(|| enum_padding(field, typ)) else {
                return Some(declarations);
            };
            defaults.push(value);
        }
    }
    for (variant, tag, payload) in variants {
        let params = payload
            .iter()
            .enumerate()
            .map(|(index, (_, typ))| (format!("#enum-arg-{index}"), typ.clone()))
            .collect::<Vec<_>>();
        let mut values = fields
            .iter()
            .map(|(name, _)| name.clone())
            .zip(defaults.clone())
            .collect::<Vec<_>>();
        values[0].1 = Expr::IntLit(tag);
        for ((field, _), (parameter, _)) in payload.iter().zip(&params) {
            if let Some((_, value)) = values.iter_mut().find(|(name, _)| name == field) {
                *value = Expr::Ident(parameter.clone());
            }
        }
        declarations.push(Decl::Function {
            name: format!("{name}::{}", variant.ident),
            params,
            ret: Typ::Named(name.clone()),
            body: vec![Stmt::Return(Some(Expr::StructInit {
                name: name.clone(),
                fields: values,
            }))],
            type_params: vec![],
        });
    }
    Some(declarations)
}

pub(super) fn pattern(pattern: &syn::Pat) -> String {
    lower_pattern(pattern, None)
        .unwrap_or_else(|failure| format!("#unowned-enum-pattern:{}", failure.symbol()))
}

pub(super) fn match_arms(arms: &[syn::Arm]) -> impl Iterator<Item = (&syn::Arm, String)> {
    let mut covered = HashMap::new();
    let mut result = Vec::with_capacity(arms.len());
    for arm in arms {
        let presence = type_aliases::attrs_presence(&arm.attrs);
        if presence == type_aliases::Presence::Inactive {
            continue;
        }
        // A failed guard tries the next alternative, even if the same value
        // matched both. Expanding in order keeps the original single scrutinee.
        let mut push = |pat| {
            let pattern = lower_pattern(pat, arm.guard.is_none().then_some(&mut covered))
                .unwrap_or_else(|failure| format!("#unowned-enum-pattern:{}", failure.symbol()));
            result.push((arm, pattern));
        };
        if presence == type_aliases::Presence::Conditional {
            result.push((arm, "#unowned-enum-pattern:conditional match arm".into()));
        } else if let syn::Pat::Or(or) = &arm.pat
            && let Some(bindings) = or.cases.first().and_then(alternative_bindings)
            && or
                .cases
                .iter()
                .skip(1)
                .all(|pat| alternative_bindings(pat).as_ref() == Some(&bindings))
        {
            or.cases.iter().for_each(push);
        } else {
            push(&arm.pat);
        }
    }
    result.into_iter()
}

// Splitting an or-pattern must not turn inconsistent bindings into separate
// legal arms. Resolve field types in their declaration's module, not the caller.
fn alternative_bindings(pattern: &syn::Pat) -> Option<HashMap<String, (bool, Typ)>> {
    let mut bindings = HashMap::new();
    match pattern {
        syn::Pat::Lit(_) | syn::Pat::Wild(_) => {}
        syn::Pat::Path(path) if path.qself.is_none() => {
            type_aliases::enum_variant(&path.path)?;
        }
        syn::Pat::Ident(value)
            if value.by_ref.is_none() && value.mutability.is_none() && value.subpat.is_none() =>
        {
            type_aliases::enum_variant(&syn::Path::from(value.ident.clone()))?;
        }
        syn::Pat::TupleStruct(value) if value.qself.is_none() => {
            let (owner, variant, _) = type_aliases::enum_variant(&value.path)?;
            let (frame, _) = type_aliases::enum_declaration(&owner)?;
            if variant.fields.len() != value.elems.len() {
                return None;
            }
            let _scope = frame.enter();
            for (pat, (_, typ)) in value.elems.iter().zip(variant_fields(&variant)) {
                match pat {
                    syn::Pat::Wild(_) => {}
                    syn::Pat::Ident(id) if id.by_ref.is_none() && id.subpat.is_none() => {
                        if bindings
                            .insert(id.ident.to_string(), (id.mutability.is_some(), typ))
                            .is_some()
                        {
                            return None;
                        }
                    }
                    _ => return None,
                }
            }
        }
        _ => return None,
    }
    Some(bindings)
}

fn lower_pattern(
    pattern: &syn::Pat,
    covered: Option<&mut HashMap<String, HashSet<String>>>,
) -> Result<String, crate::core_ir::type_proofs::ResolutionFailure> {
    let identifier_path;
    let (path, payload) = match pattern {
        syn::Pat::Paren(value) => return lower_pattern(&value.pat, covered),
        syn::Pat::Lit(value) if matches!(value.lit, syn::Lit::Int(_)) => {
            return Ok(compact_rust_tokens(value));
        }
        syn::Pat::Tuple(value) => {
            let items = value
                .elems
                .iter()
                .map(|child| lower_pattern(child, None))
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(format!("({})", items.join(", ")));
        }
        syn::Pat::TupleStruct(value) => (
            &value.path,
            value
                .elems
                .iter()
                .enumerate()
                .map(|(index, pattern)| {
                    lower_pattern(pattern, None).map(|value| (index.to_string(), value))
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        syn::Pat::Struct(value) => (
            &value.path,
            value
                .fields
                .iter()
                .map(|field| {
                    lower_pattern(&field.pat, None)
                        .map(|value| (compact_rust_tokens(&field.member), value))
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        syn::Pat::Path(value) => (&value.path, vec![]),
        syn::Pat::Ident(value) if value.by_ref.is_none() && value.subpat.is_none() => {
            identifier_path = syn::Path::from(value.ident.clone());
            (&identifier_path, vec![])
        }
        _ => return Ok(pattern.to_token_stream().to_string()),
    };
    let usage = if matches!(pattern, syn::Pat::Struct(_)) {
        VariantUse::StructPattern
    } else {
        VariantUse::ValuePattern
    };
    let Some((owner, variant, tag)) = type_aliases::resolve_enum_variant(path, usage)? else {
        if let syn::Pat::Ident(binding) = pattern {
            // `mut` belongs to the lexical binding, not its match name.
            return Ok(binding.ident.to_string());
        }
        if let syn::Pat::Struct(value) = pattern {
            let mut fields = payload
                .into_iter()
                .map(|(field, child)| format!("{field}:{child}"))
                .collect::<Vec<_>>();
            if value.rest.is_some() {
                fields.push("..".into());
            }
            return Ok(format!(
                "{}{{{}}}",
                compact_rust_tokens(path),
                fields.join(",")
            ));
        }
        return Ok(pattern.to_token_stream().to_string());
    };
    let valid_shape = match (pattern, &variant.fields) {
        (syn::Pat::TupleStruct(pattern), syn::Fields::Unnamed(fields)) => {
            pattern.elems.len() == fields.unnamed.len()
                && !pattern
                    .elems
                    .iter()
                    .any(|pattern| matches!(pattern, syn::Pat::Rest(_)))
        }
        (syn::Pat::Struct(pattern), syn::Fields::Named(fields)) => {
            (pattern.rest.is_some() || pattern.fields.len() == fields.named.len())
                && pattern.fields.iter().all(|field| {
                    fields.named.iter().any(|declared| {
                        declared
                            .ident
                            .as_ref()
                            .is_some_and(|name| *name == compact_rust_tokens(&field.member))
                    })
                })
        }
        (syn::Pat::Path(_) | syn::Pat::Ident(_), syn::Fields::Unit) => true,
        _ => false,
    };
    if !valid_shape {
        return Ok(pattern.to_token_stream().to_string());
    }
    if owner == crate::core_ir::rust_options::OWNER {
        let marker = if variant.ident == "Some" {
            crate::core_ir::rust_options::SOME_PATTERN
        } else {
            crate::core_ir::rust_options::NONE_PATTERN
        };
        return Ok(format!(
            "{marker}{{{}}}",
            payload
                .into_iter()
                .map(|(field, value)| format!("_{field}:{value}"))
                .collect::<Vec<_>>()
                .join(",")
        ));
    }
    let mut payload = payload;
    if opaque_error(&owner, &variant) {
        if !matches!(pattern, syn::Pat::TupleStruct(pat) if matches!(pat.elems.first(), Some(syn::Pat::Wild(_))))
        {
            return Err(crate::core_ir::type_proofs::ResolutionFailure::Unsupported(
                "cannot bind an opaque std::io::Error payload".into(),
            ));
        }
        payload.clear();
    }
    // Only the source catalog knows the closed set of variants. Keep the last
    // arm's owner and bindings but omit its redundant discriminant test.
    let mut tag = tag.to_string();
    if let Some(covered) = covered
        && payload.iter().all(|(_, value)| {
            crate::core_ir::MatchPattern::parse(value)
                .is_ok_and(|pat| pat.irrefutable_after_shape_check())
        })
        && let Some((_, declared)) = type_aliases::enum_declaration(&owner)
        && type_aliases::attrs_presence(&declared.item.attrs) == type_aliases::Presence::Active
    {
        let seen = covered.entry(owner.clone()).or_default();
        if seen.insert(variant.ident.to_string())
            && declared
                .item
                .variants
                .iter()
                .all(|v| match type_aliases::attrs_presence(&v.attrs) {
                    type_aliases::Presence::Inactive => true,
                    type_aliases::Presence::Conditional => false,
                    type_aliases::Presence::Active => seen.contains(&v.ident.to_string()),
                })
        {
            tag = "_".into();
        }
    }
    let mut fields = vec![format!("__discriminant:{tag}")];
    fields.extend(
        payload
            .into_iter()
            .map(|(field, value)| format!("{}_{field}:{value}", variant.ident)),
    );
    Ok(format!("{owner}{{{}}}", fields.join(",")))
}

pub(super) fn path_value(path: &syn::Path, call_target: bool) -> Option<Expr> {
    let (owner, variant, _) = match type_aliases::resolve_enum_variant(path, VariantUse::Expression)
    {
        Ok(Some(variant)) => variant,
        Ok(None) => return None,
        Err(failure) => return Some(Expr::Ident(failure.symbol())),
    };
    if owner == crate::core_ir::rust_options::OWNER {
        if variant.ident == "Some" {
            return Some(Expr::Ident(crate::core_ir::rust_options::SOME.into()));
        }
        if !call_target {
            return Some(Expr::Call {
                callee: Box::new(Expr::Ident(crate::core_ir::rust_options::NONE.into())),
                args: vec![],
            });
        }
    }
    if matches!(variant.fields, syn::Fields::Unnamed(_)) {
        if opaque_error(&owner, &variant) {
            return Some(Expr::Ident(
                crate::core_ir::type_proofs::ResolutionFailure::Unsupported(
                    "constructing std::io::Error requires owned payload storage".into(),
                )
                .symbol(),
            ));
        }
        return Some(Expr::Ident(format!("{owner}::{}", variant.ident)));
    }
    if call_target || matches!(variant.fields, syn::Fields::Named(_)) {
        return Some(Expr::Ident(
            crate::core_ir::type_proofs::ResolutionFailure::Invalid(
                "enum variant requires its declared constructor syntax".into(),
            )
            .symbol(),
        ));
    }
    Some(Expr::Call {
        callee: Box::new(Expr::Ident(format!("{owner}::{}", variant.ident))),
        args: vec![],
    })
}

pub(super) fn record_value(
    value: &syn::ExprStruct,
    locals: &mut HashMap<String, String>,
) -> Option<Expr> {
    let (owner, variant, _) = type_aliases::enum_variant(&value.path)?;
    let syn::Fields::Named(fields) = &variant.fields else {
        return None;
    };
    let failure = || {
        Expr::Ident(
            crate::core_ir::type_proofs::ResolutionFailure::Invalid(
                "enum record constructor requires each declared field exactly once".into(),
            )
            .symbol(),
        )
    };
    if value.rest.is_some() || value.fields.len() != fields.named.len() {
        return Some(failure());
    }
    let mut body = Vec::new();
    let mut bindings = HashMap::new();
    for (index, field) in value.fields.iter().enumerate() {
        let name = compact_rust_tokens(&field.member);
        let input = lower_expr_with_types(&field.expr, locals);
        // None has no effects and needs the constructor parameter's type.
        // Stage every other field in source order before reordering arguments.
        let argument = if matches!(&input, Expr::Call { callee, args } if args.is_empty()
            && matches!(callee.as_ref(), Expr::Ident(name) if name == rust_options::NONE))
        {
            input
        } else {
            let temporary = format!("#enum-field-{index}");
            body.push(Stmt::Let(temporary.clone(), None, input));
            Expr::Ident(temporary)
        };
        if bindings.insert(name, argument).is_some() {
            return Some(failure());
        }
    }
    let args = fields
        .named
        .iter()
        .map(|field| {
            let name = field.ident.as_ref()?.to_string();
            bindings.remove(&name)
        })
        .collect::<Option<Vec<_>>>();
    let Some(args) = args else {
        return Some(failure());
    };
    Some(Expr::Block {
        body,
        result: Some(Box::new(Expr::Call {
            callee: Box::new(Expr::Ident(format!("{owner}::{}", variant.ident))),
            args,
        })),
    })
}
