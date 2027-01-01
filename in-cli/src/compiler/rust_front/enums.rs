//! Source-owned enum constructors and match patterns.
use super::*;
use type_aliases::{PatternValue, VariantUse};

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
    let (frame, declared) = type_aliases::enum_declaration(name)?;
    let identity = name.strip_prefix("crate::").unwrap_or(name);
    if type_aliases::source_signature_type(&field.ty).ok()?
        != crate::core_ir::source_types::nominal(identity)
        || type_aliases::attrs_presence(&field.attrs) != type_aliases::Presence::Active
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
        let (_, _, tag) = type_aliases::enum_variant(&path)?;
        if !tags.insert(tag) {
            return None;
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

pub(super) fn text_scrutinee(value: Expr) -> Expr {
    Expr::Call {
        callee: Box::new(Expr::Ident(MATCH_TEXT.into())),
        args: vec![value],
    }
}

/// The pattern and scrutinee of an `if let`, a `while let` or a let chain.
/// A literal text pattern reads borrowed text exactly as a match arm does,
/// so the same check refuses an owned String scrutinee.
pub(super) fn let_pattern(source: &syn::Pat, scrutinee: Expr) -> (String, Expr) {
    let lowered = pattern(source);
    let scrutinee = if matches!(
        crate::core_ir::MatchPattern::parse(&lowered),
        Ok(crate::core_ir::MatchPattern::StringPat(_))
    ) {
        text_scrutinee(scrutinee)
    } else {
        scrutinee
    };
    (lowered, scrutinee)
}

pub(super) fn match_parts<'a>(
    value: &'a syn::ExprMatch,
    locals: &'a mut HashMap<String, String>,
) -> (
    Expr,
    impl Iterator<Item = (&'a syn::Arm, String, HashMap<String, String>)>,
) {
    let mut scrutinee = lower_expr_with_types(&value.expr, locals);
    let mut covered = HashMap::new();
    let mut result = Vec::with_capacity(value.arms.len());
    for arm in &value.arms {
        let presence = type_aliases::attrs_presence(&arm.attrs);
        if presence == type_aliases::Presence::Inactive {
            continue;
        }
        // A failed guard tries the next alternative, even if the same value
        // matched both. Expanding in order keeps the original single scrutinee.
        let mut push = |pat: &'a syn::Pat| {
            let (pattern, binding) =
                lower_arm_pattern(pat, locals, arm.guard.is_none().then_some(&mut covered))
                    .unwrap_or_else(|failure| {
                        (
                            format!("#unowned-enum-pattern:{}", failure.symbol()),
                            Some(pat),
                        )
                    });
            result.push((arm, pattern, binding));
        };
        if presence == type_aliases::Presence::Conditional {
            result.push((
                arm,
                "#unowned-enum-pattern:conditional match arm".into(),
                Some(&arm.pat),
            ));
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
    // Only a literal text pattern needs the scrutinee check. A unit struct
    // pattern binds nothing either, but it is checked by its own name.
    if result.iter().any(|(_, pattern, binding)| {
        binding.is_none()
            && matches!(
                crate::core_ir::MatchPattern::parse(pattern),
                Ok(crate::core_ir::MatchPattern::StringPat(_))
            )
    }) {
        scrutinee = text_scrutinee(scrutinee);
    }
    let arms = result.into_iter().map(move |(arm, pattern, binding)| {
        // A text literal is not a local in the guard or the body. Only visit
        // the selected alternative, not its siblings' syntactic identifiers.
        let inner = match binding {
            Some(pat) => match_locals(pat, &value.expr, locals),
            None => locals.clone(),
        };
        (arm, pattern, inner)
    });
    (scrutinee, arms)
}

fn lower_arm_pattern<'a>(
    pattern: &'a syn::Pat,
    locals: &HashMap<String, String>,
    covered: Option<&mut HashMap<String, HashSet<String>>>,
) -> Result<(String, Option<&'a syn::Pat>), crate::core_ir::type_proofs::ResolutionFailure> {
    let ident;
    let path = match pattern {
        syn::Pat::Paren(p) => return lower_arm_pattern(&p.pat, locals, covered),
        syn::Pat::Lit(syn::ExprLit {
            lit: syn::Lit::Str(text),
            attrs,
        }) => {
            if !attrs.is_empty() || !text.suffix().is_empty() {
                return Err(crate::core_ir::type_proofs::ResolutionFailure::Unsupported(
                    "unproven string literal pattern".into(),
                ));
            }
            let literal = crate::core_ir::MatchPattern::StringPat(text.value());
            return Ok((crate::core_bindings::render_pattern(&literal), None));
        }
        syn::Pat::Path(p) if p.qself.is_none() => &p.path,
        syn::Pat::Ident(p)
            if p.by_ref.is_none() && p.mutability.is_none() && p.subpat.is_none() =>
        {
            ident = syn::Path::from(p.ident.clone());
            &ident
        }
        _ => return Ok((lower_pattern(pattern, covered)?, Some(pattern))),
    };
    match type_aliases::resolve_pattern_value(path)? {
        Some(PatternValue::Text { value, .. }) => {
            if path
                .get_ident()
                .is_some_and(|name| locals.contains_key(&format!("{LENGTH_LOCAL}{name}")))
                || path
                    .segments
                    .iter()
                    .any(|s| !matches!(s.arguments, syn::PathArguments::None))
            {
                return Err(crate::core_ir::type_proofs::ResolutionFailure::Unsupported(
                    "unproven constant pattern path".into(),
                ));
            }
            let literal = crate::core_ir::MatchPattern::StringPat(value);
            Ok((crate::core_bindings::render_pattern(&literal), None))
        }
        Some(PatternValue::Variant(variant)) => Ok((
            variant_pattern(pattern, *variant, vec![], covered),
            Some(pattern),
        )),
        // A unit struct matches a value of that struct. The verifier checks
        // the scrutinee's type against the pattern's name.
        Some(PatternValue::Unit(name)) => Ok((format!("{name}{{}}"), None)),
        None => {
            let source = match pattern {
                syn::Pat::Ident(binding) => binding.ident.to_string(),
                _ => pattern.to_token_stream().to_string(),
            };
            Ok((source, Some(pattern)))
        }
    }
}

// A name in matches! may bind rather than compare. Only the same proven
// literal alternatives as a match arm can be lowered without a binding scope.
pub(super) fn text_predicate(
    pattern: &syn::Pat,
    locals: &HashMap<String, String>,
) -> Option<Vec<MatchValueArm>> {
    let mut arms = Vec::new();
    let mut push = |pat: &syn::Pat| {
        let (pattern, None) = lower_arm_pattern(pat, locals, None).ok()? else {
            return None;
        };
        arms.push(MatchValueArm {
            pattern,
            guard: None,
            value: Expr::BoolLit(true),
        });
        Some(())
    };
    if let syn::Pat::Or(or) = pattern {
        or.cases.iter().try_for_each(push)?;
    } else {
        push(pattern)?;
    }
    arms.push(MatchValueArm {
        pattern: "_".into(),
        guard: None,
        value: Expr::BoolLit(false),
    });
    Some(arms)
}

// Splitting an or-pattern must not turn inconsistent bindings into separate
// legal arms. Resolve field types in their declaration's module, not the caller.
fn alternative_bindings(pattern: &syn::Pat) -> Option<HashMap<String, (bool, Typ)>> {
    let mut bindings = HashMap::new();
    match pattern {
        syn::Pat::Lit(_) | syn::Pat::Wild(_) => {}
        syn::Pat::Path(path) if path.qself.is_none() => {
            type_aliases::resolve_pattern_value(&path.path).ok()??;
        }
        syn::Pat::Ident(value)
            if value.by_ref.is_none() && value.mutability.is_none() && value.subpat.is_none() =>
        {
            type_aliases::resolve_pattern_value(&syn::Path::from(value.ident.clone())).ok()??;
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
    // A unit struct matches a value of that struct. The verifier checks the
    // scrutinee's type against the pattern's name.
    if let Ok(Some(PatternValue::Unit(name))) = type_aliases::resolve_pattern_value(path) {
        return Ok(format!("{name}{{}}"));
    }
    // A constant of text is compared with the scrutinee, as a match arm does.
    if let Ok(Some(PatternValue::Text { value, .. })) = type_aliases::resolve_pattern_value(path) {
        let literal = crate::core_ir::MatchPattern::StringPat(value);
        return Ok(crate::core_bindings::render_pattern(&literal));
    }
    let Some(variant) = type_aliases::resolve_enum_variant(path, usage)? else {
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
    Ok(variant_pattern(pattern, variant, payload, covered))
}

fn variant_pattern(
    pattern: &syn::Pat,
    (owner, variant, tag): (String, syn::Variant, i64),
    payload: Vec<(String, String)>,
    covered: Option<&mut HashMap<String, HashSet<String>>>,
) -> String {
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
        return pattern.to_token_stream().to_string();
    }
    if owner == crate::core_ir::rust_options::OWNER {
        let marker = if variant.ident == "Some" {
            crate::core_ir::rust_options::SOME_PATTERN
        } else {
            crate::core_ir::rust_options::NONE_PATTERN
        };
        return format!(
            "{marker}{{{}}}",
            payload
                .into_iter()
                .map(|(field, value)| format!("_{field}:{value}"))
                .collect::<Vec<_>>()
                .join(",")
        );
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
    format!("{owner}{{{}}}", fields.join(","))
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
        let temporary = format!("#enum-field-{index}");
        if bindings.insert(name, temporary.clone()).is_some() {
            return Some(failure());
        }
        body.push(Stmt::Let(
            temporary,
            None,
            lower_expr_with_types(&field.expr, locals),
        ));
    }
    let args = fields
        .named
        .iter()
        .map(|field| {
            let name = field.ident.as_ref()?.to_string();
            Some(Expr::Ident(bindings.get(&name)?.clone()))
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
