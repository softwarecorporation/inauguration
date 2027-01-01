//! Source pattern values through explicit imports and visible module/enum globs.
use super::*;

type Variant = (String, syn::Variant, i64);

fn option_variant(name: &str) -> Option<Variant> {
    Some(match name {
        "Some" => (
            crate::core_ir::rust_options::OWNER.into(),
            syn::parse_quote!(Some(T)),
            1,
        ),
        "None" => (
            crate::core_ir::rust_options::OWNER.into(),
            syn::parse_quote!(None),
            0,
        ),
        _ => return None,
    })
}

fn qualified_option_variant(path: &syn::Path) -> Option<Variant> {
    let mut owner = path.clone();
    let member = owner.segments.pop()?.into_value();
    let variant = option_variant(&member.ident.to_string())?;
    owner.segments.pop_punct();
    let mut source = syn::Type::Path(syn::TypePath {
        qself: None,
        path: owner,
    });
    let resolved = source_signature_type(&source)
        .or_else(|failure| {
            let syn::Type::Path(owner) = &mut source else {
                unreachable!()
            };
            let owner = owner
                .path
                .segments
                .last_mut()
                .ok_or_else(|| unsupported("Option owner"))?;
            if !matches!(owner.arguments, syn::PathArguments::None) {
                return Err(failure);
            }
            owner.arguments = syn::PathArguments::AngleBracketed(syn::parse_quote!(<()>));
            source_signature_type(&source)
        })
        .ok()?;
    let Typ::Named(name) = resolved else {
        return None;
    };
    let fields = crate::core_ir::tuples::fields(&name)?;
    matches!(fields.first(),Some((_,Typ::Named(name))) if name=="#rust-source-signature:std:option:Option").then_some(variant)
}

pub(super) fn identity(value: &Resolved, frame: &Frame) -> Option<Vec<String>> {
    let path = match value.clone().visibility().0 {
        Resolved::Type(Typ::Named(name)) => crate::core_ir::source_types::nominal_identity(&name)?
            .split("::")
            .map(str::to_owned)
            .collect::<Vec<_>>(),
        Resolved::Nominal(obligations) => obligations.into_iter().find_map(|obligation| {
            if let NominalObligation::Application(application) = obligation {
                application.identity
            } else {
                None
            }
        })?,
        _ => return None,
    };
    let (name, module) = path.split_last()?;
    frame
        .catalog
        .modules
        .get(module)?
        .enums
        .contains_key(name)
        .then_some(path)
}

// A private item contributes nothing to a glob. An explicit import of the
// same item is invalid, not a fresh pattern binding.
#[derive(Clone, Copy)]
enum Origin<'a> {
    Direct,
    Qualified,
    Import(&'a Extent),
    Glob,
}

impl Origin<'_> {
    fn visible(self, extent: &Extent, access: &[String], name: &str) -> Result<bool, Failure> {
        if !extent.permits(access) {
            if matches!(self, Self::Glob) {
                return Ok(false);
            }
            return Err(Failure::Invalid(format!("private pattern value `{name}`")));
        }
        if let Self::Import(import) = self
            && !extent.includes(import)
        {
            return Err(Failure::Invalid(format!(
                "source import `{name}` widens target visibility"
            )));
        }
        Ok(true)
    }
}

pub(super) fn resolve(
    path: &syn::Path,
    usage: VariantUse,
) -> Result<Option<PatternValue>, Failure> {
    let Some(frame) = current() else {
        return Ok(None);
    };
    lookup(
        path,
        &frame,
        &frame.module,
        &mut HashSet::new(),
        Origin::Direct,
        usage,
    )
}

/// Whether a qualified path's owner is a type the program declares as other
/// than an enum: a struct, a union or a trait.
fn declared_struct_owner(frame: &Frame, owner: &syn::Path) -> bool {
    let Some(ident) = owner.get_ident() else {
        return false;
    };
    (0..=frame.locals.len()).rev().any(|index| {
        let scope = if index == 0 {
            frame.catalog.modules.get(&frame.module).map(Rc::as_ref)
        } else {
            Some(frame.locals[index - 1].as_ref())
        };
        scope.is_some_and(|scope| {
            matches!(
                scope.bindings.get(&ident.to_string()),
                Some(Binding::Visible(binding, _))
                    if matches!(binding.as_ref(), Binding::Nominal(_))
            ) && !scope.enums.contains_key(&ident.to_string())
        })
    })
}

fn lookup(
    path: &syn::Path,
    frame: &Frame,
    access: &[String],
    active: &mut HashSet<Key>,
    origin: Origin<'_>,
    usage: VariantUse,
) -> Result<Option<PatternValue>, Failure> {
    let _guard = frame.enter();
    if path.segments.len() > 1 {
        if let Some(variant) =
            qualified_enum_variant(path).or_else(|| qualified_option_variant(path))
        {
            return Ok(Some(PatternValue::Variant(Box::new(variant))));
        }
        let mut owner = path.clone();
        let Some(member) = owner.segments.pop() else {
            return Ok(None);
        };
        let name = member.into_value().ident;
        owner.segments.pop_punct();
        if let Some(module) = source_module_path(&owner)? {
            let declaring = Frame {
                catalog: frame.catalog.clone(),
                module,
                locals: vec![],
            };
            return lookup(
                &syn::parse_quote!(#name),
                &declaring,
                access,
                active,
                match origin {
                    Origin::Direct => Origin::Qualified,
                    other => other,
                },
                usage,
            );
        }
        // A qualified path names a variant or a constant. When its owner is
        // a type the program declares other than an enum, the member is
        // usually an associated constant, which this catalog does not hold.
        // The path must not fall through to a binding that matches every
        // scrutinee. An enum's variants and any other owner keep the earlier
        // treatment, which lowers them elsewhere.
        if matches!(usage, VariantUse::ValuePattern) && declared_struct_owner(frame, &owner) {
            return Err(unsupported("unresolved qualified value pattern"));
        }
        return Ok(None);
    }
    let Some(name) = path.get_ident().map(ToString::to_string) else {
        return Ok(None);
    };
    let key = (frame.module.clone(), frame.locals.len(), name.clone());
    if !active.insert(key.clone()) {
        return Ok(None);
    }
    let result = (|| {
        for index in (0..=frame.locals.len()).rev() {
            let scope = if index == 0 {
                frame.catalog.modules.get(&frame.module).map(Rc::as_ref)
            } else {
                Some(frame.locals[index - 1].as_ref())
            };
            let Some(scope) = scope else { continue };
            let declaring = Frame {
                catalog: frame.catalog.clone(),
                module: frame.module.clone(),
                locals: frame.locals[..index].to_vec(),
            };
            let _scope = declaring.enter();
            // Ordinary declarations and explicit imports outrank glob imports.
            if matches!(usage, VariantUse::StructPattern) {
                if scope.bindings.contains_key(&name) {
                    return Ok(None);
                }
            } else if let Some(value) = scope.values.get(&name) {
                // In a pattern, falling back to the spelling of a constant
                // creates an unconditional binder instead of an equality test.
                if matches!(usage, VariantUse::ValuePattern) {
                    let Binding::Visible(binding, visibility) = value else {
                        return Err(unsupported("ambiguous value pattern"));
                    };
                    let extent = visibility_extent(visibility, &frame.module)?;
                    if origin.visible(&extent, access, &name)? {
                        match binding.as_ref() {
                            Binding::Constant(syntax) => {
                                return Ok(Some(PatternValue::Text {
                                    key: (frame.module.clone(), index, name.clone()),
                                    value: string_literal(&declaring, syntax)?,
                                }));
                            }
                            Binding::Conditional => {
                                return Err(unsupported("ambiguous value pattern"));
                            }
                            // A pattern binding may shadow a function, but
                            // not a static. As a binder it would match every
                            // scrutinee.
                            Binding::Static => {
                                return Err(unsupported("a match binding cannot shadow a static"));
                            }
                            _ => {}
                        }
                    }
                }
                return Ok(None);
            }
            if let Some(imports) = scope.imports.get(&name) {
                let mut variants = Vec::new();
                for import in imports {
                    let Binding::Visible(binding, visibility) = import else {
                        return Err(unsupported("conditional enum variant import"));
                    };
                    let extent = visibility_extent(visibility, &frame.module)?;
                    if !origin.visible(&extent, access, &name)? {
                        continue;
                    }
                    let Binding::Import(parts, absolute) = binding.as_ref() else {
                        continue;
                    };
                    let source =
                        format!("{}{}", if *absolute { "::" } else { "" }, parts.join("::"));
                    let target = syn::parse_str(&source)
                        .map_err(|_| unsupported("enum variant import path"))?;
                    if let Some(variant) = lookup(
                        &target,
                        &declaring,
                        &frame.module,
                        active,
                        Origin::Import(&extent),
                        usage,
                    )? {
                        variants.push(variant)
                    }
                }
                return unique(variants);
            }
            let mut variants = Vec::new();
            for (parts, absolute, presence, visibility) in &scope.glob_sources {
                if !visibility_extent(visibility, &frame.module)?.permits(access) {
                    continue;
                }
                if *presence != Presence::Active {
                    return Err(unsupported("conditional enum variant glob"));
                }
                let source = format!("{}{}", if *absolute { "::" } else { "" }, parts.join("::"));
                let target: syn::Path = syn::parse_str(&format!("{source}::{name}"))
                    .map_err(|_| unsupported("enum glob variant path"))?;
                if let Some(variant) = lookup(
                    &target,
                    &declaring,
                    &frame.module,
                    active,
                    Origin::Glob,
                    usage,
                )? {
                    variants.push(variant)
                }
            }
            if !variants.is_empty() {
                return unique(variants);
            }
            if matches!(usage, VariantUse::ValuePattern) && scope.unit_structs.contains(&name) {
                // A unit struct named in a pattern is a path pattern, not a
                // binding that matches every scrutinee.
                return Ok(Some(PatternValue::Unit(name.clone())));
            }
        }
        Ok(if matches!(origin, Origin::Direct) {
            option_variant(&name)
                .map(Box::new)
                .map(PatternValue::Variant)
        } else {
            None
        })
    })();
    active.remove(&key);
    result
}

fn string_literal(declaring: &Frame, syntax: &(syn::Type, syn::Expr)) -> Result<String, Failure> {
    // Resolve the referent in the declaration frame, independently of the
    // caller's `str` and before runtime mapping erases the reference.
    if declaring.source_is_active()
        && let syn::Type::Reference(reference) = &syntax.0
        && reference.mutability.is_none()
        && reference
            .lifetime
            .as_ref()
            .is_none_or(|l| l.ident == "static")
        && let syn::Expr::Lit(literal) = super::super::unparenthesized(&syntax.1)
        && literal.attrs.is_empty()
        && let syn::Lit::Str(text) = &literal.lit
        && text.suffix().is_empty()
        && source_signatures::source_type(&reference.elem, declaring)?
            == Typ::Named(crate::core_ir::source_types::STR.into())
    {
        return Ok(text.value());
    }
    Err(unsupported("constant value pattern"))
}

fn unique(variants: Vec<PatternValue>) -> Result<Option<PatternValue>, Failure> {
    let mut selected: Option<PatternValue> = None;
    for variant in variants {
        if let Some(previous) = &selected {
            let same = match (previous, &variant) {
                (PatternValue::Variant(a), PatternValue::Variant(b)) => {
                    a.0 == b.0 && a.1.ident == b.1.ident
                }
                (PatternValue::Text { key: a, .. }, PatternValue::Text { key: b, .. }) => a == b,
                _ => false,
            };
            if !same {
                return Err(Failure::Invalid("ambiguous enum variant import".into()));
            }
        } else {
            selected = Some(variant)
        }
    }
    Ok(selected)
}
