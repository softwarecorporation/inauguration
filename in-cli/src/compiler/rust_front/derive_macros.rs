//! Owned expansion of the procedural macros listed in [`OWNED_MACROS`]
//! and the built-in `Clone` and `Copy` derives for supported source enums,
//! plus the copy proof a struct carries when it derives or implements Copy.
//!
//! After `macro_rules!` expansion, emit declarations using operations the
//! engine implements. Never run a macro crate or call rustc. Leave an
//! unproven derive alone rather than expanding it as something else.
use super::*;
use crate::clap_runtime::{Arg, Command, Kind};
use crate::core_ir::type_proofs::ResolutionFailure;
use std::collections::HashMap;
use std::rc::Rc;
use syn::ext::IdentExt;
use syn::visit::{self, Visit};

/// A procedural macro this compiler expands itself, and what it supports.
pub(crate) struct OwnedMacro {
    /// The macro's name with the crate that declares it.
    pub(crate) path: &'static str,
    /// What the expansion supports. Anything else is refused. The README
    /// names it, and a test keeps the two in step.
    #[allow(dead_code)]
    pub(crate) supports: &'static str,
}

/// Every external procedural macro this compiler expands.
pub(crate) const OWNED_MACROS: &[OwnedMacro] = &[
    OwnedMacro {
        path: "clap::Parser",
        supports: "a struct whose fields are `bool` flags, `String`, `Option<String>`, `Vec<String>`, integers, `f32` and `f64`, enums with `ValueEnum`, or one field with `#[command(subcommand)]`. `#[arg]` accepts `long`, `short`, `default_value`, `default_value_t`, `help`, `value_name`, `value_enum` and `action = clap::ArgAction::SetTrue`. `#[command]` accepts `name`, `version` and `about`.",
    },
    OwnedMacro {
        path: "clap::Subcommand",
        supports: "an enum whose variants are unit variants or struct variants with the fields `clap::Parser` accepts. `#[command]` accepts `name`, `about`, `visible_alias`, `visible_aliases` and `subcommand`.",
    },
    OwnedMacro {
        path: "clap::ValueEnum",
        supports: "an enum of unit variants. A value is the variant's name in kebab case.",
    },
];

/// A module's explicit imports take precedence over `use clap::*`.
#[derive(Default)]
struct ClapImports {
    names: HashMap<String, imports::Import>,
    glob: bool,
    shadowed: bool,
}

impl ClapImports {
    fn of(items: &[syn::Item]) -> Self {
        let mut imports = Self::default();
        let mut relative_glob = false;
        for item in items {
            let presence = type_aliases::item_presence(item);
            if presence == type_aliases::Presence::Inactive {
                continue;
            }
            match item {
                syn::Item::Mod(module) if module.ident == "clap" => imports.shadowed = true,
                syn::Item::ExternCrate(external)
                    if external.ident != "clap"
                        && external
                            .rename
                            .as_ref()
                            .is_some_and(|(_, alias)| alias == "clap") =>
                {
                    imports.shadowed = true;
                }
                syn::Item::Use(item) if presence == type_aliases::Presence::Active => {
                    let absolute = item.leading_colon.is_some();
                    let glob = imports::import_leaves_matching_glob(
                        &item.tree,
                        &[],
                        absolute,
                        &mut imports.names,
                        &["clap".into()],
                    );
                    imports.glob |= absolute && glob;
                    relative_glob |= !absolute && glob;
                }
                _ => {}
            }
        }
        if let Some(binding) = imports.names.get("clap") {
            imports.shadowed |= !matches!(binding, Some((path, _)) if path == &["clap"]);
        }
        imports.glob |= relative_glob && !imports.shadowed;
        imports
    }

    /// The name in `clap` that a derive written as `name` stands for, when the
    /// module imports it from `clap`.
    fn imported_from_clap<'a>(&'a self, name: &'a str) -> Option<&'a str> {
        match self.names.get(name) {
            Some(Some((path, absolute)))
                if (*absolute || !self.shadowed) && path.len() == 2 && path[0] == "clap" =>
            {
                Some(&path[1])
            }
            // Imported from elsewhere, or by two imports that leave it undecided.
            Some(_) => None,
            None if self.glob => Some(name),
            None => None,
        }
    }
}

type DeriveList = syn::punctuated::Punctuated<syn::Path, syn::Token![,]>;

/// The owned derives an item carries. A derive written as a single name is
/// clap's when the item's module imports that name from `clap`.
fn owned(attrs: &[syn::Attribute], imports: &ClapImports) -> Vec<&'static OwnedMacro> {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("derive"))
        .filter_map(|attr| attr.parse_args_with(DeriveList::parse_terminated).ok())
        .flatten()
        .filter_map(|path| {
            let mut segments = path.segments.iter();
            let last = segments.next_back()?;
            let name = last.ident.to_string();
            let imported = match segments.next() {
                None if path.leading_colon.is_none() => imports.imported_from_clap(&name)?,
                Some(owner)
                    if owner.ident == "clap"
                        && owner.arguments.is_none()
                        && segments.next().is_none()
                        && (path.leading_colon.is_some() || !imports.shadowed) =>
                {
                    name.as_str()
                }
                _ => return None,
            };
            OWNED_MACROS
                .iter()
                .find(|owned| owned.path.ends_with(&format!("::{imported}")))
        })
        .collect()
}

/// Expand `clap::Parser` on a struct. Other derives on it are left alone.
pub(super) fn expand_struct(
    item: &syn::ItemStruct,
    items: &[syn::Item],
    base_dir: &Path,
    decls: &mut Vec<Decl>,
) {
    let imports = ClapImports::of(items);
    if !owned(&item.attrs, &imports)
        .iter()
        .any(|macro_| macro_.path == "clap::Parser")
        || type_aliases::attrs_presence(&item.attrs) != type_aliases::Presence::Active
    {
        return;
    }
    let consts = string_consts(items);
    let expansion = Expansion {
        consts: &consts,
        base_dir,
    };
    let name = item.ident.to_string();
    let body = match expansion.command(item) {
        Ok(command) => {
            let spec = serde_json::to_string(&command).expect("a command description serializes");
            let mut body = start(&spec);
            match expansion.structure(item, "__matches", &mut body) {
                Ok(value) => {
                    body.push(Stmt::Return(Some(value)));
                    body
                }
                Err(message) => refusal_body(&message),
            }
        }
        Err(message) => refusal_body(&message),
    };
    decls.push(Decl::Function {
        name: format!("{name}::parse"),
        params: vec![],
        ret: Typ::Named(name),
        body,
        type_params: vec![],
    });
}

/// An impl in a block still participates in Rust method lookup, even though
/// block items do not become method declarations in Core IR.
#[derive(Default)]
pub(super) struct CloneProviders {
    incomplete: bool,
    inherent: HashSet<String>,
}

impl<'ast> Visit<'ast> for CloneProviders {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        if self.incomplete || type_aliases::item_presence(item) == type_aliases::Presence::Inactive
        {
            return;
        }
        let macro_import = |attrs: &[syn::Attribute]| {
            attrs
                .iter()
                .any(|attr| attr.path().is_ident("macro_use") || attr.path().is_ident("cfg_attr"))
        };
        match item {
            syn::Item::Macro(_) => self.incomplete = true,
            syn::Item::Mod(module) if module.content.is_none() || macro_import(&module.attrs) => {
                self.incomplete = true
            }
            syn::Item::ExternCrate(external) if macro_import(&external.attrs) => {
                self.incomplete = true
            }
            _ => visit::visit_item(self, item),
        }
    }

    fn visit_stmt(&mut self, stmt: &'ast syn::Stmt) {
        if let syn::Stmt::Item(item @ (syn::Item::Impl(_) | syn::Item::Mod(_))) = stmt
            && type_aliases::item_presence(item) != type_aliases::Presence::Inactive
        {
            self.incomplete = true;
        } else if !self.incomplete {
            visit::visit_stmt(self, stmt);
        }
    }

    fn visit_item_impl(&mut self, implementation: &'ast syn::ItemImpl) {
        for member in &implementation.items {
            if let syn::ImplItem::Macro(_) = member {
                self.incomplete = true;
                return;
            }
            if let syn::ImplItem::Fn(method) = member
                && method.sig.ident.unraw() == "clone"
                && let Some(receiver) = method.sig.receiver()
                && type_aliases::attrs_presence(&method.attrs) != type_aliases::Presence::Inactive
            {
                let owner = match implementation.self_ty.as_ref() {
                    syn::Type::Path(ty) if implementation.generics.params.is_empty() => {
                        ty.path.segments.last()
                    }
                    _ => None,
                };
                let Some(owner) = owner else {
                    self.incomplete = true;
                    return;
                };
                // A shared inherent receiver takes precedence. Other receiver
                // ranks need both providers visible so lookup can refuse them.
                if method.sig.ident != "clone"
                    || owner.ident != owner.ident.unraw()
                    || (implementation.trait_.is_none()
                        && receiver.reference.is_some()
                        && receiver.mutability.is_none())
                {
                    self.inherent.insert(owner.ident.unraw().to_string());
                }
            }
        }
        visit::visit_item_impl(self, implementation);
    }

    fn visit_trait_item_fn(&mut self, method: &'ast syn::TraitItemFn) {
        if method.default.is_some() && method.sig.ident.unraw() == "clone" {
            self.incomplete = true;
        } else {
            visit::visit_trait_item_fn(self, method);
        }
    }
}

/// `use std::fmt::Debug as Clone` derives Debug instead. A glob, unresolved
/// item macro or macro import likewise prevents proving a built-in name.
fn builtin_clone(item: &syn::ItemEnum, file: &syn::File, frame: &type_aliases::Frame) -> bool {
    let mut derives = HashSet::new();
    for attr in &item.attrs {
        if attr.path().is_ident("cfg")
            || attr.path().is_ident("doc")
            || attr.path().is_ident("allow")
        {
            continue;
        }
        if !attr.path().is_ident("derive") {
            return false;
        }
        let Ok(paths) = attr.parse_args_with(DeriveList::parse_terminated) else {
            return false;
        };
        for path in paths {
            let spelling = compact_rust_tokens(&path);
            let name = match spelling.as_str() {
                "std::clone::Clone"
                    if frame.unshadowed_root_name("std")
                        && !file.attrs.iter().any(|attr| attr.path().is_ident("no_std")) =>
                {
                    "Clone"
                }
                "core::clone::Clone" if frame.unshadowed_root_name("core") => "Clone",
                "::std::clone::Clone" | "::core::clone::Clone"
                    if unary_methods::standard_trait(&path, file, "clone", "Clone") =>
                {
                    "Clone"
                }
                "Clone" | "Copy" | "Debug" | "Eq" | "PartialEq" | "Hash" | "Ord" | "PartialOrd" => {
                    &spelling
                }
                _ => return false,
            };
            if (path.leading_colon.is_none() && !frame.unshadowed_root_name(name))
                || !derives.insert(name.to_owned())
            {
                return false;
            }
        }
    }
    derives.contains("Clone")
        && frame.unshadowed_root_name("derive")
        && !file
            .attrs
            .iter()
            .any(|attr| attr.path().is_ident("cfg_attr") || attr.path().is_ident("no_core"))
}

// Use source identities here: aliases can name the owner, and different
// nominal types can have the same runtime representation.
fn clone_type_mismatch(owner: &syn::Type, actual: &syn::Type) -> bool {
    if matches!(actual, syn::Type::Path(p) if p.path.is_ident("Self")) {
        return false;
    }
    match (
        type_aliases::source_signature_type(owner),
        type_aliases::source_signature_type(actual),
    ) {
        (Ok(expected), Ok(found)) => expected != found,
        _ => false,
    }
}

// Implementations may follow their use or live in a different module. Only
// compare resolved owners, and only require completeness for a whole crate.
#[derive(Default)]
pub(super) struct CopyObligations<'a> {
    declarations: HashMap<String, CopyDeclaration<'a>>,
    copies: Vec<CopyOwner>,
    clones: HashSet<CopyOwner>,
    possible_impls: Vec<(CopyOwner, &'static str)>,
    unresolved_owners: HashSet<&'static str>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct CopyOwner {
    identity: String,
    arguments: Vec<Typ>,
}

impl CopyOwner {
    fn may_cover(&self, target: &Self) -> bool {
        fn matches_type(pattern: &Typ, actual: &Typ, bindings: &mut HashMap<String, Typ>) -> bool {
            if let Typ::Generic(name) = pattern {
                return bindings
                    .entry(name.clone())
                    .or_insert_with(|| actual.clone())
                    == actual;
            }
            if pattern == actual {
                return true;
            }
            let (Typ::Named(p), Typ::Named(a)) = (pattern, actual) else {
                return false;
            };
            if p == "#rust-source-signature:ref" && a == "#rust-source-signature:ref-static" {
                return true;
            }
            let (Some(p), Some(a)) = (
                crate::core_ir::tuples::fields(p),
                crate::core_ir::tuples::fields(a),
            ) else {
                return false;
            };
            p.len() == a.len()
                && p.iter()
                    .zip(&a)
                    .all(|((_, p), (_, a))| matches_type(p, a, bindings))
        }
        let mut bindings = HashMap::new();
        self.identity == target.identity
            && self.arguments.len() == target.arguments.len()
            && self
                .arguments
                .iter()
                .zip(&target.arguments)
                .all(|(p, a)| matches_type(p, a, &mut bindings))
    }

    fn from_signature(name: &str) -> Option<Self> {
        use crate::core_ir::source_types::nominal_identity;
        if let Some(identity) = nominal_identity(name) {
            return Some(Self {
                identity: identity.to_owned(),
                arguments: vec![],
            });
        }
        let mut fields = crate::core_ir::tuples::fields(name)?.into_iter();
        let (_, Typ::Named(constructor)) = fields.next()? else {
            return None;
        };
        Some(Self {
            identity: nominal_identity(&constructor)?.to_owned(),
            arguments: fields.map(|(_, ty)| ty).collect(),
        })
    }
}

struct CopyDeclaration<'a> {
    scope: type_aliases::Frame,
    generics: &'a syn::Generics,
    attrs: &'a [syn::Attribute],
    fields: Vec<&'a syn::Field>,
}

// An uncertain derive can defer a missing-impl diagnostic, but cannot prove a
// copy. Resolve imports in the record's scope, even after the visitor has left it.
fn derive_presence(
    scope: &type_aliases::Frame,
    attrs: &[syn::Attribute],
    name: &str,
) -> type_aliases::Presence {
    use type_aliases::Presence;
    let module = if name == "Copy" { "marker" } else { "clone" };
    let mut result = Presence::Inactive;
    let mut pending: Vec<_> = attrs
        .iter()
        .filter(|attr| attr.path().is_ident("derive") || attr.path().is_ident("cfg_attr"))
        .map(|attr| (attr.meta.clone(), true))
        .collect();
    while let Some((meta, active)) = pending.pop() {
        let syn::Meta::List(list) = meta else {
            continue;
        };
        if list.path.is_ident("cfg_attr") {
            if let Some(args) = type_aliases::meta_arguments(&list)
                && let Some(presence) = args.first().map(type_aliases::cfg_predicate)
                && presence != Presence::Inactive
            {
                let active = active && presence == Presence::Active;
                pending.extend(args.into_iter().skip(1).map(|attr| (attr, active)));
            }
        } else if list.path.is_ident("derive")
            && let Ok(paths) = list.parse_args_with(DeriveList::parse_terminated)
        {
            for path in paths {
                match scope.standard_trait(&path, module, name) {
                    Some(true) if active => return Presence::Active,
                    Some(true) => result = Presence::Conditional,
                    None if path
                        .segments
                        .last()
                        .is_some_and(|s| s.ident.unraw() == name) =>
                    {
                        result = Presence::Conditional;
                    }
                    _ => {}
                }
            }
        }
    }
    result
}

impl<'a> CopyObligations<'a> {
    /// The declaration paths of the records with a standard `impl Copy`.
    /// An impl for one instantiation, such as `Wrapper<i64>`, copies no
    /// other, so it marks no record.
    pub(super) fn copy_owners(&self) -> type_aliases::CopyImpls {
        self.copies
            .iter()
            .filter(|owner| {
                owner.arguments.iter().all(
                    |argument| matches!(argument, Typ::Generic(name) if name.starts_with('\'')),
                )
            })
            .map(|owner| {
                let required = owner.arguments.iter().enumerate().filter_map(|(i, arg)| {
                    matches!(arg, Typ::Generic(name) if name == "'static").then_some(i)
                });
                (owner.identity.clone(), required.collect())
            })
            .collect()
    }

    pub(super) fn conditional_impl(&mut self, item: &syn::ItemImpl) {
        let Some((None, path, _)) = &item.trait_ else {
            return;
        };
        let Some(frame) = type_aliases::current() else {
            return;
        };
        for (module, name) in [("marker", "Copy"), ("clone", "Clone")] {
            if frame.standard_trait(path, module, name) == Some(false) {
                continue;
            }
            match type_aliases::copy_pattern(&item.self_ty) {
                Ok(Typ::Named(ty)) => self.possible_owner(&ty, name),
                Err(_) => {
                    self.unresolved_owners.insert(name);
                }
                _ => (),
            }
        }
    }

    fn possible_owner(&mut self, ty: &str, name: &'static str) {
        if let Some(owner) = CopyOwner::from_signature(ty) {
            self.possible_impls.push((owner, name));
        }
    }

    pub(super) fn declare(
        &mut self,
        scope: &type_aliases::Frame,
        name: &syn::Ident,
        generics: &'a syn::Generics,
        attrs: &'a [syn::Attribute],
        fields: impl Iterator<Item = &'a syn::Field>,
    ) {
        if let Some(path) = scope.declaration_path(&name.to_string()) {
            self.declarations.insert(
                path.join("::"),
                CopyDeclaration {
                    scope: scope.clone(),
                    generics,
                    attrs,
                    fields: fields.collect(),
                },
            );
        }
    }

    pub(super) fn check(self) -> Result<(), String> {
        use type_aliases::Presence;
        // Visit a nominal field only once, including mutually recursive types.
        let mut pending: Vec<_> = self
            .copies
            .iter()
            .cloned()
            .map(|ty| (ty, Vec::new()))
            .collect();
        // A Copy derive on its own is checked the same way: Copy requires
        // Copy fields. An inactive or conditional declaration is not built.
        for (owner, item) in &self.declarations {
            if derive_presence(&item.scope, item.attrs, "Copy") == Presence::Active
                && type_aliases::attrs_presence(item.attrs) == Presence::Active
                && item.scope.source_is_active()
            {
                // Match a lifetime-only declaration against the same argument
                // slots as `impl<'a> Clone for Holder<'a>`.
                let arguments = if item.generics.type_params().next().is_none()
                    && item.generics.const_params().next().is_none()
                {
                    item.generics
                        .lifetimes()
                        .map(|parameter| Typ::Generic(format!("'{}", parameter.lifetime.ident)))
                        .collect()
                } else {
                    Vec::new()
                };
                pending.push((
                    CopyOwner {
                        identity: owner.clone(),
                        arguments,
                    },
                    Vec::new(),
                ));
            }
        }
        let mut seen = HashSet::new();
        while let Some((ty, mut ancestors)) = pending.pop() {
            if !seen.insert(ty.clone()) {
                continue;
            }
            let owner = &ty.identity;
            let Some(item) = self.declarations.get(owner) else {
                continue;
            };
            // A possible glob candidate, unknown cfg or unresolved name defers
            // this report. Unrepresentable owner arguments defer it for the
            // whole trait: we cannot rule out an alias of this owner.
            let uncertain = |name: &str| {
                self.unresolved_owners.contains(name)
                    || self
                        .possible_impls
                        .iter()
                        .any(|(pattern, kind)| *kind == name && pattern.may_cover(&ty))
            };
            if !self.copies.iter().any(|p| p.may_cover(&ty))
                && !uncertain("Copy")
                && derive_presence(&item.scope, item.attrs, "Copy") == Presence::Inactive
            {
                return Err(format!(
                    "standard Copy requires Copy fields: `{owner}` is not Copy"
                ));
            }
            if !self.clones.iter().any(|p| p.may_cover(&ty))
                && !uncertain("Clone")
                && derive_presence(&item.scope, item.attrs, "Clone") == Presence::Inactive
            {
                return Err(format!("standard Copy requires Clone for `{owner}`"));
            }
            // A recursive declaration can grow its arguments on every substitution.
            // Nested finite uses such as Wrapper<Wrapper<i64>> shrink instead.
            let size: usize = ty
                .arguments
                .iter()
                .map(|t| match t {
                    Typ::Named(n) => n.len(),
                    _ => 1,
                })
                .sum();
            if ancestors.iter().any(|(id, n)| id == owner && *n <= size) {
                continue;
            }
            ancestors.push((owner.clone(), size));
            let _scope = item
                .scope
                .with_type_arguments(item.generics, &ty.arguments)
                .enter();
            let mut children = Vec::new();
            for field in &item.fields {
                if type_aliases::attrs_presence(&field.attrs) != Presence::Active {
                    continue;
                }
                if matches!(&field.ty, syn::Type::Reference(r) if r.mutability.is_some())
                    || type_aliases::copy_pattern(&field.ty)
                        .is_ok_and(|ty| non_copy_field(&ty, &mut children))
                {
                    return Err(format!("standard Copy requires Copy fields in `{owner}`"));
                }
            }
            pending.extend(children.into_iter().map(|child| (child, ancestors.clone())));
        }
        Ok(())
    }
}

fn non_copy_field(ty: &Typ, pending: &mut Vec<CopyOwner>) -> bool {
    let Typ::Named(name) = ty else { return false };
    if let Some(owner) = CopyOwner::from_signature(name) {
        pending.push(owner);
        return false;
    }
    if matches!(
        name.as_str(),
        "#rust-source-signature:std:string:String" | crate::core_ir::source_types::PATH_BUF
    ) {
        return true;
    }
    let Some(fields) = crate::core_ir::tuples::fields(name) else {
        return false;
    };
    let Some((_, Typ::Named(constructor))) = fields.first() else {
        return false;
    };
    match constructor.as_str() {
        "#rust-source-signature:std:vec:Vec"
        | "#rust-source-signature:std:boxed:Box"
        | "#rust-source-signature:ref-mut" => true,
        kind if kind.starts_with("#rust-source-signature:array:")
            || matches!(
                kind,
                "#rust-source-signature:std:option:Option"
                    | "#rust-source-signature:std:result:Result"
                    | "#rust-source-signature:tuple"
            ) =>
        {
            fields[1..]
                .iter()
                .any(|(_, ty)| non_copy_field(ty, pending))
        }
        _ => false,
    }
}

// Validate definite errors even when no caller ever requests a copy. Unknown
// paths and unsupported signatures still cannot supply an ownership proof.
pub(super) fn validate_copy_clone_impl(
    implementation: &syn::ItemImpl,
    obligations: &mut CopyObligations<'_>,
) -> Result<(), String> {
    use type_aliases::Presence;
    let Some((None, path, _)) = &implementation.trait_ else {
        return Ok(());
    };
    let Some(frame) = type_aliases::current() else {
        return Ok(());
    };
    if !frame.source_is_active()
        || type_aliases::attrs_presence(&implementation.attrs) != Presence::Active
    {
        return Ok(());
    }
    for (module, name) in [("marker", "Copy"), ("clone", "Clone")] {
        let standard = frame.standard_trait(path, module, name);
        if standard == Some(false) {
            continue;
        }
        let Ok(signature) = type_aliases::copy_pattern(&implementation.self_ty) else {
            obligations.unresolved_owners.insert(name);
            continue;
        };
        if standard.is_none() {
            if let Typ::Named(ty) = signature {
                obligations.possible_owner(&ty, name);
            }
            continue;
        }
        if implementation.unsafety.is_some() {
            return Err(format!("unsafe impl of safe standard trait `{name}`"));
        }
        let mut has_clone = false;
        for item in &implementation.items {
            if matches!(item, syn::ImplItem::Macro(_) | syn::ImplItem::Verbatim(_)) {
                // An unexpanded member can still supply the required method.
                has_clone = true;
            }
            let syn::ImplItem::Fn(f) = item else { continue };
            let presence = type_aliases::attrs_presence(&f.attrs);
            let is_clone = f.sig.ident.unraw() == "clone";
            has_clone |= is_clone && presence != Presence::Inactive;
            if presence != Presence::Active {
                continue;
            }
            if name == "Copy" {
                return Err("standard Copy has no methods".into());
            }
            if is_clone
                && f.sig.inputs.iter().all(|arg| match arg {
                    syn::FnArg::Receiver(r) => r.attrs.is_empty(),
                    syn::FnArg::Typed(t) => t.attrs.is_empty(),
                })
                && (f.sig.unsafety.is_some()
                    || f.sig.asyncness.is_some()
                    || f.sig.constness.is_some()
                    || f.sig.abi.is_some()
                    || f.sig.variadic.is_some()
                    || !matches!(f.vis, syn::Visibility::Inherited)
                    || f.sig.generics.type_params().next().is_some()
                    || f.sig.generics.const_params().next().is_some()
                    || f.sig.inputs.len() != 1
                    || f.sig.receiver().is_none_or(|r| match r.ty.as_ref() {
                        syn::Type::Reference(reference) => {
                            reference.mutability.is_some()
                                || reference
                                    .lifetime
                                    .as_ref()
                                    .is_some_and(|lt| lt.ident == "static")
                                || clone_type_mismatch(&implementation.self_ty, &reference.elem)
                        }
                        _ => true,
                    })
                    || matches!(f.sig.output, syn::ReturnType::Default)
                    || matches!(&f.sig.output, syn::ReturnType::Type(_, result)
                        if clone_type_mismatch(&implementation.self_ty, result)))
            {
                return Err(
                    "invalid standard Clone signature: expected safe fn clone(&self) -> Self"
                        .into(),
                );
            }
        }
        if name == "Clone" && !has_clone {
            return Err("standard Clone requires a clone method".into());
        }
        if let Typ::Named(ty) = signature
            && let Some(mut owner) = CopyOwner::from_signature(&ty)
        {
            // Bounds on generic impls can defer a diagnostic, never prove a copy.
            if !owner.arguments.is_empty() && implementation.generics.type_params().next().is_some()
            {
                obligations.possible_impls.push((owner, name));
            } else if name == "Copy" {
                // `impl<'a: 'static>` and `where 'a: 'static` restrict the
                // same argument as an explicit `Holder<'static>`.
                let generics = &implementation.generics;
                let bounds = generics
                    .lifetimes()
                    .map(|p| (&p.lifetime, &p.bounds))
                    .chain(
                        generics
                            .where_clause
                            .iter()
                            .flat_map(|clause| &clause.predicates)
                            .filter_map(|predicate| {
                                let syn::WherePredicate::Lifetime(p) = predicate else {
                                    return None;
                                };
                                Some((&p.lifetime, &p.bounds))
                            }),
                    );
                for (lifetime, bounds) in bounds {
                    if bounds.iter().any(|bound| bound.ident == "static") {
                        let bound = format!("'{}", lifetime.ident);
                        for argument in &mut owner.arguments {
                            if matches!(argument, Typ::Generic(name) if *name == bound) {
                                *argument = Typ::Generic("'static".into());
                            }
                        }
                    }
                }
                obligations.copies.push(owner);
            } else {
                obligations.clones.insert(owner);
            }
        }
    }
    Ok(())
}

/// Copying a fieldless enum reads its discriminant, never its `clone` method.
/// Carry the proof as a private operation on this exact nominal owner so it
/// follows module qualification and cannot leak to a namesake in another file.
pub(super) fn enum_copy(item: &syn::ItemEnum, file: &syn::File) -> Option<Decl> {
    use type_aliases::Presence;
    let frame = type_aliases::current()?;
    if !frame.source_is_active()
        || !frame.implicit_prelude()
        || !item.generics.params.is_empty()
        || item.generics.where_clause.is_some()
        || type_aliases::attrs_presence(&item.attrs) != Presence::Active
        || item.variants.iter().any(|v| {
            type_aliases::attrs_presence(&v.attrs) != Presence::Inactive
                && !matches!(v.fields, syn::Fields::Unit)
        })
    {
        return None;
    }
    let owner = &item.ident;
    let mut proofs = HashSet::new();
    let mut attrs: Vec<_> = item.attrs.iter().map(|attr| attr.meta.clone()).collect();
    while let Some(meta) = attrs.pop() {
        let syn::Meta::List(attr) = meta else {
            continue;
        };
        if attr.path.is_ident("derive") {
            for path in attr.parse_args_with(DeriveList::parse_terminated).ok()? {
                if !proofs.insert(compact_rust_tokens(&path)) {
                    return None;
                }
            }
        } else if attr.path.is_ident("cfg_attr") {
            let arguments = type_aliases::meta_arguments(&attr)?;
            let (condition, applied) = arguments.split_first()?;
            match type_aliases::cfg_predicate(condition) {
                Presence::Active => attrs.extend_from_slice(applied),
                Presence::Inactive => {}
                Presence::Conditional => return None,
            }
        }
    }
    // A trait declaration is in the type namespace and cannot shadow a
    // derive. An import, unlike a local trait, can supply a different macro.
    let mut imports = HashMap::new();
    for source in &file.items {
        let presence = type_aliases::item_presence(source);
        if presence == Presence::Inactive {
            continue;
        }
        if let syn::Item::Use(value) = source
            && (presence != Presence::Active
                || imports::import_leaves(
                    &value.tree,
                    &[],
                    value.leading_colon.is_some(),
                    &mut imports,
                ))
        {
            return None;
        }
        let syn::Item::Impl(implementation) = source else {
            continue;
        };
        let Some((None, path, _)) = &implementation.trait_ else {
            continue;
        };
        if !matches!(implementation.self_ty.as_ref(), syn::Type::Path(ty) if ty.qself.is_none() && ty.path.is_ident(owner))
        {
            continue;
        }
        for (module, name) in [("marker", "Copy"), ("clone", "Clone")] {
            let prelude = path.is_ident(name) && frame.unshadowed_prelude_name(name);
            if !prelude && !unary_methods::standard_trait(path, file, module, name) {
                continue;
            }
            if presence != Presence::Active
                || implementation.unsafety.is_some()
                || implementation.defaultness.is_some()
                || !implementation.generics.params.is_empty()
                || implementation.generics.where_clause.is_some()
                || !proofs.insert(name.into())
                || (name == "Copy" && !implementation.items.is_empty())
            {
                return None;
            }
            if name == "Clone" {
                let [syn::ImplItem::Fn(f)] = implementation.items.as_slice() else {
                    return None;
                };
                let syn::ReturnType::Type(_, result) = &f.sig.output else {
                    return None;
                };
                let receiver = f.sig.receiver()?;
                let (_, lifetime) = receiver.reference.as_ref()?;
                let mut params = f.sig.generics.params.iter();
                let late_bound = match (lifetime, params.next()) {
                    (None, None) => true,
                    (Some(lt), None) => lt.ident == "_",
                    (Some(lt), Some(syn::GenericParam::Lifetime(param))) => {
                        param.lifetime == *lt && param.bounds.is_empty() && params.next().is_none()
                    }
                    _ => false,
                };
                if f.sig.ident != "clone"
                    || !matches!(f.vis, syn::Visibility::Inherited)
                    || f.defaultness.is_some()
                    || f.sig.constness.is_some()
                    || f.sig.asyncness.is_some()
                    || f.sig.unsafety.is_some()
                    || f.sig.abi.is_some()
                    || f.sig.variadic.is_some()
                    || !late_bound
                    || f.sig.generics.where_clause.is_some()
                    || f.sig.inputs.len() != 1
                    || receiver.colon_token.is_some()
                    || type_aliases::attrs_presence(&receiver.attrs) != Presence::Active
                    || receiver.mutability.is_some()
                    || !matches!(result.as_ref(), syn::Type::Path(ty) if ty.qself.is_none() && (ty.path.is_ident(owner) || ty.path.is_ident("Self")))
                    || type_aliases::attrs_presence(&f.attrs) != Presence::Active
                {
                    return None;
                }
            }
        }
    }
    if !proofs.contains("Copy")
        || !proofs.contains("Clone")
        || imports
            .keys()
            .any(|name| matches!(name.trim_start_matches("r#"), "Copy" | "Clone" | "derive"))
    {
        return None;
    }
    Some(Decl::Function {
        name: format!("{owner}::{}", crate::core_ir::rust_references::COPY_ENUM),
        params: vec![("self".into(), map_type(&syn::parse_quote!(&#owner)))],
        ret: Typ::Named(owner.to_string()),
        body: vec![Stmt::Return(Some(Expr::StructInit {
            name: owner.to_string(),
            fields: vec![(
                "__discriminant".into(),
                Expr::Field {
                    base: Box::new(Expr::Ident("self".into())),
                    name: "__discriminant".into(),
                },
            )],
        }))],
        type_params: vec![],
    })
}

/// A resolved impl can restrict which lifetime arguments may be copied.
/// A standard derive or an unconditional copy function needs no such proof.
fn copy_requirements(
    item: &syn::Ident,
    generics: &syn::Generics,
    attrs: &[syn::Attribute],
    file: &syn::File,
) -> Option<Vec<usize>> {
    let frame = type_aliases::current()?;
    let path = frame.item_declaration_path(&item.to_string());
    if let Some(required) = type_aliases::copy_impl(&path.join("::")) {
        return Some(required);
    }
    let mut probe: syn::ItemEnum = syn::parse_quote! {
        enum #item {}
    };
    probe.attrs = attrs.to_vec();
    probe.generics = generics.clone();
    (enum_copy(&probe, file).is_some()
        || derive_presence(&frame, attrs, "Copy") == type_aliases::Presence::Active)
        .then(Vec::new)
}

/// A struct that derives or implements Copy reads as a copy. Carry the proof
/// as a private operation on this exact nominal owner, where the move proof
/// reads it. Lowering never calls it.
pub(super) fn struct_copy(item: &syn::ItemStruct, file: &syn::File) -> Option<Decl> {
    // A restricted lifetime can occur inside an array, tuple or type argument.
    struct FieldBorrows<'a> {
        required: Vec<&'a syn::Lifetime>,
        found: bool,
    }
    impl Visit<'_> for FieldBorrows<'_> {
        fn visit_lifetime(&mut self, lifetime: &syn::Lifetime) {
            self.found |= self.required.contains(&lifetime);
        }
    }
    impl FieldBorrows<'_> {
        fn mark(&mut self, path: &str, ty: &syn::Type, params: &mut Vec<(String, Typ)>) {
            match ty {
                syn::Type::Paren(ty) => self.mark(path, &ty.elem, params),
                syn::Type::Group(ty) => self.mark(path, &ty.elem, params),
                syn::Type::Tuple(tuple) => {
                    for (index, item) in tuple.elems.iter().enumerate() {
                        self.mark(&format!("{path}._{index}"), item, params);
                    }
                }
                _ => {
                    self.found = false;
                    self.visit_type(ty);
                    if self.found {
                        let prefix = crate::core_ir::rust_references::STATIC_COPY_FIELD;
                        params.push((format!("{prefix}{path}"), map_type(ty)));
                    }
                }
            }
        }
    }
    let required = copy_requirements(&item.ident, &item.generics, &item.attrs, file)?;
    let mut borrows = FieldBorrows {
        required: item
            .generics
            .lifetimes()
            .enumerate()
            .filter_map(|(i, p)| required.contains(&i).then_some(&p.lifetime))
            .collect(),
        found: false,
    };
    let owner = &item.ident;
    let mut params = vec![("self".into(), map_type(&syn::parse_quote!(&#owner)))];
    // Each field keeps the name the struct declaration gave it: a
    // tuple-struct field is named by its position, a unit struct has none.
    let fields = item
        .fields
        .iter()
        .enumerate()
        .map(|(index, field)| {
            let name = match &field.ident {
                Some(ident) => ident.to_string(),
                None => format!("_{index}"),
            };
            if !borrows.required.is_empty() {
                borrows.mark(&name, &field.ty, &mut params);
            }
            let read = Expr::Field {
                base: Box::new(Expr::Ident("self".into())),
                name: name.clone(),
            };
            (name, read)
        })
        .collect();
    Some(Decl::Function {
        name: format!("{owner}::{}", crate::core_ir::rust_references::COPY_RECORD),
        params,
        ret: Typ::Named(owner.to_string()),
        body: vec![Stmt::Return(Some(Expr::StructInit {
            name: owner.to_string(),
            fields,
        }))],
        type_params: vec![],
    })
}

/// An enum with data that derives or implements Copy reads as a copy too. Its
/// copy function exists only for a fieldless enum, so this marker carries the
/// proof instead. Lowering never calls it.
pub(super) fn data_enum_copy(
    item: &syn::ItemEnum,
    file: &syn::File,
    decls: &[Decl],
) -> Option<Decl> {
    if item
        .variants
        .iter()
        .all(|variant| matches!(variant.fields, syn::Fields::Unit))
    {
        return None;
    }
    if !copy_requirements(&item.ident, &item.generics, &item.attrs, file)?.is_empty() {
        return None;
    }
    let owner = &item.ident;
    let declared = owner.to_string();
    let Some(Decl::Struct { name, .. }) = decls
        .iter()
        .find(|decl| matches!(decl, Decl::Struct { name, .. } if name == &declared))
    else {
        return None;
    };
    Some(Decl::Function {
        name: format!("{name}::{}", crate::core_ir::rust_references::COPY_RECORD),
        params: vec![("self".into(), map_type(&syn::parse_quote!(&#owner)))],
        ret: Typ::Named(name.clone()),
        body: vec![Stmt::Return(Some(Expr::StructInit {
            name: name.clone(),
            fields: vec![(
                "__discriminant".into(),
                Expr::Field {
                    base: Box::new(Expr::Ident("self".into())),
                    name: "__discriminant".into(),
                },
            )],
        }))],
        type_params: vec![],
    })
}

pub(super) fn enum_clone(
    item: &syn::ItemEnum,
    file: &syn::File,
    providers: &std::cell::OnceCell<CloneProviders>,
) -> Option<Decl> {
    let frame = type_aliases::current()?;
    if !item.generics.params.is_empty()
        || item.generics.where_clause.is_some()
        || type_aliases::attrs_presence(&item.attrs) != type_aliases::Presence::Active
        || !builtin_clone(item, file, &frame)
    {
        return None;
    }
    let owner = &item.ident;
    let providers = providers.get_or_init(|| {
        let mut providers = CloneProviders::default();
        providers.visit_file(file);
        providers
    });
    if providers.incomplete || providers.inherent.contains(&owner.unraw().to_string()) {
        return None;
    }
    let field = |name| Expr::Field {
        base: Box::new(Expr::Ident("self".into())),
        name,
    };
    let mut body = Vec::new();
    for (tag, variant) in variants(item).ok()? {
        let member = &variant.ident;
        let args = match &variant.fields {
            syn::Fields::Unit => vec![],
            syn::Fields::Unnamed(fields) if fields.unnamed.len() == 1 => {
                let value = fields.unnamed.first()?;
                if !value.attrs.is_empty()
                    || !frame.unshadowed_root_name("i64")
                    || !matches!(&value.ty, syn::Type::Path(p) if p.qself.is_none() && p.path.is_ident("i64"))
                {
                    return None;
                }
                vec![field(format!("{member}_0"))]
            }
            _ => return None,
        };
        body.push(Stmt::If {
            cond: equals(field("__discriminant".into()), tag as i64),
            then_body: vec![Stmt::Return(Some(call(
                &format!("{owner}::{member}"),
                args,
            )))],
            else_body: vec![],
        });
    }
    if body.is_empty() {
        return None;
    }
    body.push(Stmt::Expr(unreachable()));
    // Distinct from a handwritten `impl Clone`, so normal provider resolution
    // sees and refuses both rather than coalescing them by symbol.
    Some(Decl::Function {
        name: format!("{owner}::#derive-Clone::clone"),
        params: vec![("self".into(), map_type(&syn::parse_quote!(&#owner)))],
        ret: Typ::Named(owner.to_string()),
        body,
        type_params: vec![],
    })
}

/// Expand `clap::Subcommand` on an enum. Other derives on it are left alone.
pub(super) fn expand_enum(
    item: &syn::ItemEnum,
    items: &[syn::Item],
    base_dir: &Path,
    decls: &mut Vec<Decl>,
) {
    let imports = ClapImports::of(items);
    if !owned(&item.attrs, &imports)
        .iter()
        .any(|macro_| macro_.path == "clap::Subcommand")
        || type_aliases::attrs_presence(&item.attrs) != type_aliases::Presence::Active
    {
        return;
    }
    let consts = string_consts(items);
    let expansion = Expansion {
        consts: &consts,
        base_dir,
    };
    let name = item.ident.to_string();
    let mut body = Vec::new();
    if let Err(message) = expansion.subcommand_body(item, "#parent", &mut body) {
        body = refusal_body(&message);
    }
    decls.push(Decl::Function {
        name: format!("{name}::__in_clap_from"),
        params: vec![("#parent".into(), Typ::Int)],
        ret: Typ::Named(name),
        body,
        type_params: vec![],
    });
}

/// The body of a derived function that must not be called: a use fails with
/// the message that names the item and what was not supported.
fn refusal_body(message: &str) -> Vec<Stmt> {
    vec![Stmt::Expr(Expr::Ident(
        ResolutionFailure::Unsupported(message.to_string()).symbol(),
    ))]
}

/// Read the process arguments against a command description. Help and a
/// usage error were printed by then; the program stops as clap stops it:
/// with exit code 0 after help or version, and 2 after a usage error.
fn start(spec: &str) -> Vec<Stmt> {
    let matches = "__matches";
    vec![
        Stmt::Let(
            matches.into(),
            Some(Typ::Int),
            call("clap-matches", vec![Expr::StringLit(spec.to_string())]),
        ),
        Stmt::If {
            cond: Expr::Binary {
                op: "<".into(),
                lhs: Box::new(Expr::Ident(matches.into())),
                rhs: Box::new(Expr::IntLit(0)),
            },
            then_body: vec![Stmt::Expr(Expr::Call {
                callee: Box::new(Expr::Ident("clap-exit".into())),
                args: vec![Expr::Conditional {
                    cond: Box::new(equals(Expr::Ident(matches.into()), -1)),
                    then_expr: Box::new(Expr::IntLit(0)),
                    else_expr: Box::new(Expr::IntLit(2)),
                }],
            })],
            else_body: Vec::new(),
        },
    ]
}

fn call(name: &str, args: Vec<Expr>) -> Expr {
    Expr::Call {
        callee: Box::new(Expr::Ident(name.into())),
        args,
    }
}

fn equals(lhs: Expr, rhs: i64) -> Expr {
    Expr::Binary {
        op: "==".into(),
        lhs: Box::new(lhs),
        rhs: Box::new(Expr::IntLit(rhs)),
    }
}

/// Resolve derives once, in the declaring module rather than the caller's scope.
pub(super) struct DeclaredEnum {
    pub(super) item: syn::ItemEnum,
    derives: Vec<&'static OwnedMacro>,
}

pub(super) fn enum_items(items: &[syn::Item]) -> HashMap<String, Rc<DeclaredEnum>> {
    let mut enums = HashMap::new();
    let mut scope = None;
    for item in items {
        if let syn::Item::Enum(item) = item
            && type_aliases::attrs_presence(&item.attrs) != type_aliases::Presence::Inactive
        {
            let imports = scope.get_or_insert_with(|| ClapImports::of(items));
            enums.insert(
                item.ident.to_string(),
                Rc::new(DeclaredEnum {
                    item: item.clone(),
                    derives: owned(&item.attrs, imports),
                }),
            );
        }
    }
    enums
}

/// The string constants a file declares, by name.
fn string_consts(items: &[syn::Item]) -> HashMap<String, String> {
    items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Const(item) => Some((item.ident.to_string(), literal(&item.expr))),
            _ => None,
        })
        .filter_map(|(name, value)| value.map(|value| (name, value)))
        .collect()
}

/// The variants an enum offers as values: every active variant that is not
/// skipped with `#[value(skip)]`, with its discriminant and its value name.
fn value_variants(item: &syn::ItemEnum) -> Result<Vec<(usize, String)>, String> {
    let mut values = Vec::new();
    for (position, variant) in variants(item)? {
        // Only `skip` is supported on a variant. Any other `value` attribute
        // is refused where the enum is defined, never ignored.
        let attributes = keys(&variant.attrs, "value").map_err(|reason| {
            Expansion::refuse("clap::ValueEnum", &variant.ident.to_string(), reason)
        })?;
        if let Some((key, _)) = attributes
            .iter()
            .find(|(key, value)| !(key == "skip" && value.is_none()))
        {
            return Err(Expansion::refuse(
                "clap::ValueEnum",
                &variant.ident.to_string(),
                format!("`{key}` on a variant is not supported"),
            ));
        }
        if !attributes.is_empty() {
            continue;
        }
        if !matches!(variant.fields, syn::Fields::Unit) {
            return Err(Expansion::refuse(
                "clap::ValueEnum",
                &item.ident.to_string(),
                "every variant that is not skipped must be a unit variant",
            ));
        }
        values.push((position, kebab(&variant.ident.to_string())));
    }
    Ok(values)
}

/// What a field holds.
#[derive(Clone)]
enum Shape {
    Flag,
    Text,
    /// An integer, of the type its type names.
    Integer(String),
    /// A float, of the width its type names.
    Float(crate::core_ir::rust_floats::Kind),
    Optional(Box<Shape>),
    Multiple(Box<Shape>),
    /// The resolved source identity, including its declaring modules.
    Named(String),
}

impl Shape {
    fn of(ty: &syn::Type) -> Result<Self, String> {
        let syn::Type::Path(path) = ty else {
            return Err(format!("`{}`", type_name(ty)));
        };
        let resolved = path_type_name(ty);
        if let Some(name) = resolved
            .as_ref()
            .filter(|name| type_aliases::enum_declaration(name).is_some())
        {
            return Ok(Shape::Named(name.clone()));
        }
        let Some(segment) = (path.qself.is_none()
            && path.path.leading_colon.is_none()
            && path.path.segments.len() == 1)
            .then(|| &path.path.segments[0])
        else {
            return Err(format!("`{}`", type_name(ty)));
        };
        let single = |shape: fn(Box<Shape>) -> Shape| -> Result<Shape, String> {
            let syn::PathArguments::AngleBracketed(arguments) = &segment.arguments else {
                return Err(format!("`{}`", type_name(ty)));
            };
            if arguments.args.len() != 1 {
                return Err(format!("`{}`", type_name(ty)));
            }
            let Some(syn::GenericArgument::Type(inner)) = arguments.args.first() else {
                return Err(format!("`{}`", type_name(ty)));
            };
            Ok(shape(Box::new(Shape::of(inner)?)))
        };
        match segment.ident.to_string().as_str() {
            "bool" => Ok(Shape::Flag),
            "String" => Ok(Shape::Text),
            "u8" | "u16" | "u32" | "u64" | "usize" | "i8" | "i16" | "i32" | "i64" | "isize" => {
                Ok(Shape::Integer(segment.ident.to_string()))
            }
            "f32" | "f64" => Ok(Shape::Float(
                crate::core_ir::rust_floats::Kind::parse(&segment.ident.to_string())
                    .expect("a float type names a width"),
            )),
            "Option" => single(Shape::Optional),
            "Vec" => single(Shape::Multiple),
            _ => resolved
                .map(Shape::Named)
                .ok_or_else(|| format!("`{}`", type_name(ty))),
        }
    }
}

fn type_name(ty: &syn::Type) -> String {
    ty.to_token_stream().to_string()
}

fn field_name(field: &syn::Field) -> String {
    field
        .ident
        .as_ref()
        .map_or_else(String::new, ToString::to_string)
}

/// The keys of helper attributes such as `#[arg(long, default_value = ".")]`.
fn keys(
    attrs: &[syn::Attribute],
    helper: &str,
) -> Result<Vec<(String, Option<syn::Expr>)>, String> {
    let mut keys = Vec::new();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident(helper)) {
        let list = attr
            .parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            )
            .map_err(|error| format!("`{helper}` is not understood: {error}"))?;
        for meta in list {
            let last = |path: &syn::Path| {
                path.segments
                    .last()
                    .map_or_else(String::new, |segment| segment.ident.to_string())
            };
            match meta {
                syn::Meta::Path(path) => keys.push((last(&path), None)),
                syn::Meta::NameValue(value) => keys.push((last(&value.path), Some(value.value))),
                syn::Meta::List(list) => {
                    return Err(format!("`{}` is not supported", last(&list.path)));
                }
            }
        }
    }
    Ok(keys)
}

/// A string, boolean or integer literal as text.
fn literal(expression: &syn::Expr) -> Option<String> {
    let syn::Expr::Lit(syn::ExprLit { lit, .. }) = expression else {
        return None;
    };
    match lit {
        syn::Lit::Str(text) => Some(text.value()),
        syn::Lit::Bool(value) => Some(value.value.to_string()),
        syn::Lit::Int(value) => Some(value.base10_digits().to_string()),
        _ => None,
    }
}

/// A literal, or the name of the variant a path such as `Profile::Lean` names.
fn value_text(expression: &syn::Expr) -> Option<String> {
    if let syn::Expr::Lit(syn::ExprLit {
        lit: syn::Lit::Float(value),
        ..
    }) = expression
    {
        // The value as it was written, without the suffix that names its type
        // and without the separators between its digits, which a float does
        // not parse from text.
        let text = value.token().to_string();
        let text = text.strip_suffix(value.suffix()).unwrap_or(&text);
        return Some(text.replace('_', ""));
    }
    literal(expression).or_else(|| {
        let syn::Expr::Path(path) = expression else {
            return None;
        };
        path.path
            .segments
            .last()
            .filter(|segment| segment.arguments.is_none())
            .map(|segment| kebab(&segment.ident.to_string()))
    })
}

/// Kebab case, as clap names subcommands and values. This is the rule of the
/// `heck` crate, which clap's derive uses. One word ends after a lowercase
/// letter that an uppercase letter follows. Another starts at an uppercase
/// letter that follows uppercase letters and precedes a lowercase one. Any
/// character that is not a letter or a digit separates words.
fn kebab(name: &str) -> String {
    /// The case of the last cased letter of the current word.
    #[derive(Clone, Copy, PartialEq)]
    enum Mode {
        /// No lowercase or uppercase letter yet in this word.
        Boundary,
        Lowercase,
        Uppercase,
    }
    let mut text = String::with_capacity(name.len() + 4);
    let mut first_word = true;
    for word in name.split(|letter: char| !letter.is_alphanumeric()) {
        let letters: Vec<(usize, char)> = word.char_indices().collect();
        let mut start = 0;
        let mut mode = Mode::Boundary;
        for (position, &(index, letter)) in letters.iter().enumerate() {
            let Some(&(next_index, next)) = letters.get(position + 1) else {
                // The rest of the word is the last word.
                if !first_word {
                    text.push('-');
                }
                first_word = false;
                text.extend(word[start..].chars().flat_map(char::to_lowercase));
                break;
            };
            // The mode with this letter, when it starts no new word.
            let with_letter = if letter.is_lowercase() {
                Mode::Lowercase
            } else if letter.is_uppercase() {
                Mode::Uppercase
            } else {
                mode
            };
            if with_letter == Mode::Lowercase && next.is_uppercase() {
                // A word ends after this letter.
                if !first_word {
                    text.push('-');
                }
                text.extend(word[start..next_index].chars().flat_map(char::to_lowercase));
                first_word = false;
                start = next_index;
                mode = Mode::Boundary;
            } else if mode == Mode::Uppercase && letter.is_uppercase() && next.is_lowercase() {
                // A word starts at this letter.
                if !first_word {
                    text.push('-');
                } else {
                    first_word = false;
                }
                text.extend(word[start..index].chars().flat_map(char::to_lowercase));
                start = index;
                mode = Mode::Boundary;
            } else {
                mode = with_letter;
            }
        }
    }
    text
}

/// The name of the package whose source is being compiled, as clap names a
/// command when `#[command(name = "..")]` is absent.
fn package_name(base_dir: &Path) -> Option<String> {
    let directory = crate::cargo_linker::find_crate_dir(base_dir)?;
    crate::cargo_linker::crate_package_name(&directory)
}

/// The version of the package whose source is being compiled.
fn package_version(base_dir: &Path) -> Option<String> {
    let directory = crate::cargo_linker::find_crate_dir(base_dir)?;
    let manifest = std::fs::read_to_string(directory.join("Cargo.toml")).ok()?;
    manifest
        .lines()
        .take_while(|line| !line.starts_with("[dependencies]") && !line.starts_with("[lib]"))
        .find_map(|line| {
            let value = line
                .trim()
                .strip_prefix("version")?
                .trim()
                .strip_prefix('=')?
                .trim();
            Some(
                value
                    .split(" #")
                    .next()
                    .unwrap_or(value)
                    .trim()
                    .trim_matches('"'),
            )
        })
        .map(str::to_string)
}

/// Whether a field carries `#[command(subcommand)]`.
/// Whether a field carries `#[command(subcommand)]`. Any other key of that
/// attribute, or a malformed one, is refused where the item is defined.
fn subcommand_field(
    field: &syn::Field,
    refuse: &impl Fn(String) -> String,
) -> Result<bool, String> {
    let keys = keys(&field.attrs, "command").map_err(refuse)?;
    let mut subcommand = false;
    for (key, value) in keys {
        if key == "subcommand" && value.is_none() {
            subcommand = true;
        } else {
            return Err(refuse(format!(
                "`{key}` on field `{}` is not supported",
                field_name(field)
            )));
        }
    }
    Ok(subcommand)
}

/// Whether a type is `Option<T>`, and `T` if it is.
fn option_inner(ty: &syn::Type) -> Option<&syn::Type> {
    let syn::Type::Path(path) = ty else {
        return None;
    };
    let segment = path.path.segments.last()?;
    if segment.ident != "Option" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return None;
    };
    if arguments.args.len() != 1 {
        return None;
    }
    match arguments.args.first() {
        Some(syn::GenericArgument::Type(inner)) => Some(inner),
        _ => None,
    }
}

/// Resolve in the field's source scope, before looking up its derive.
fn path_type_name(ty: &syn::Type) -> Option<String> {
    let syn::Type::Path(path) = ty else {
        return None;
    };
    if path.qself.is_some() || !path.path.segments.last()?.arguments.is_none() {
        return None;
    }
    if let Ok(Some(Typ::Named(name))) = type_aliases::resolve(&path.path) {
        return Some(name);
    }
    // Preserve the specific refusal for a cfg-dependent local declaration.
    let mut module = type_aliases::current_module_path()?;
    module.push(path.path.get_ident()?.to_string());
    let name = module.join("::");
    let (_, declared) = type_aliases::enum_declaration(&name)?;
    (type_aliases::attrs_presence(&declared.item.attrs) == type_aliases::Presence::Conditional)
        .then_some(name)
}

/// The active variants of an enum, each with its discriminant.
fn variants(item: &syn::ItemEnum) -> Result<Vec<(usize, &syn::Variant)>, String> {
    let mut active = Vec::new();
    for variant in &item.variants {
        match type_aliases::attrs_presence(&variant.attrs) {
            type_aliases::Presence::Active => {}
            type_aliases::Presence::Conditional => {
                return Err(Expansion::refuse(
                    "clap::Subcommand",
                    &item.ident.to_string(),
                    "a variant that depends on cfg predicates is not supported",
                ));
            }
            type_aliases::Presence::Inactive => continue,
        }
        if variant.discriminant.is_some() {
            return Err(Expansion::refuse(
                "clap::Subcommand",
                &item.ident.to_string(),
                "a variant with an explicit discriminant is not supported",
            ));
        }
        active.push((active.len(), variant));
    }
    Ok(active)
}

/// The value of a variant of an enum: the enum's storage with the variant's
/// discriminant, its own fields set and every other field left at zero.
fn variant_value(
    item: &syn::ItemEnum,
    name: &str,
    index: usize,
    fields: &[(&str, Expr)],
    visiting: &mut HashSet<String>,
) -> Result<Expr, String> {
    if !visiting.insert(name.to_string()) {
        return Err(format!("recursive enum `{name}` has no zero value"));
    }
    let mut values = vec![("__discriminant".to_string(), Expr::IntLit(index as i64))];
    for (position, variant) in variants(item)? {
        for (field, typ) in enums::variant_fields(variant) {
            let active = if position == index {
                fields
                    .iter()
                    .find_map(|(name, value)| (*name == field).then(|| value.clone()))
            } else {
                None
            };
            values.push((
                format!("{}_{}", variant.ident, field),
                match active {
                    Some(value) => value,
                    None => zero(&typ, visiting)?,
                },
            ));
        }
    }
    visiting.remove(name);
    Ok(Expr::StructInit {
        name: name.to_string(),
        fields: values,
    })
}

/// A field of an inactive variant keeps a zero value of its type.
fn zero(typ: &Typ, visiting: &mut HashSet<String>) -> Result<Expr, String> {
    let unknown = || format!("a field of type `{typ:?}` has no zero value");
    Ok(match typ {
        Typ::Bool => Expr::BoolLit(false),
        Typ::String => Expr::StringLit(String::new()),
        Typ::Int => Expr::IntLit(0),
        Typ::Vector(_) => Expr::Block {
            body: Vec::new(),
            result: Some(Box::new(Expr::ArrayLit(Vec::new()))),
        },
        Typ::Named(name) => {
            if let Some(kind) = crate::core_ir::rust_integer_type_name(name) {
                rust_integer_literal(0, kind)
            } else if let Some(kind) = crate::core_ir::rust_floats::kind(typ) {
                crate::core_ir::rust_floats::literal("0", Some(kind))
            } else if let Some(payload) = crate::core_ir::rust_options::payload(name) {
                Expr::StructInit {
                    name: name.clone(),
                    fields: vec![
                        ("tag".to_string(), Expr::BoolLit(false)),
                        ("value".to_string(), zero(&payload, visiting)?),
                    ],
                }
            } else if let Some((frame, declared)) = type_aliases::enum_declaration(name) {
                let _scope = frame.enter();
                variant_value(&declared.item, name, 0, &[], visiting)?
            } else {
                return Err(unknown());
            }
        }
        _ => return Err(unknown()),
    })
}

struct Expansion<'a> {
    consts: &'a HashMap<String, String>,
    base_dir: &'a Path,
}

impl Expansion<'_> {
    /// The message that refuses an item and says why.
    fn refuse(macro_: &str, item: &str, reason: impl std::fmt::Display) -> String {
        format!("derive `{macro_}` on `{item}`: {reason}")
    }

    /// clap's description of a `Parser` struct.
    fn command(&self, item: &syn::ItemStruct) -> Result<Command, String> {
        let name = item.ident.to_string();
        let unsupported = |reason: String| Self::refuse("clap::Parser", &name, reason);
        let mut description = Command {
            name: package_name(self.base_dir).unwrap_or_else(|| kebab(&name)),
            version: None,
            about: None,
            aliases: Vec::new(),
            args: Vec::new(),
            subcommands: Vec::new(),
            subcommand_required: false,
        };
        if !item.generics.params.is_empty() {
            return Err(unsupported("generic structs are not supported".into()));
        }
        for (key, value) in keys(&item.attrs, "command").map_err(&unsupported)? {
            match (key.as_str(), value) {
                ("name", Some(value)) => {
                    description.name = literal(&value)
                        .ok_or_else(|| unsupported("`name` must be a string literal".into()))?
                }
                ("about", Some(value)) => {
                    description.about =
                        Some(literal(&value).ok_or_else(|| {
                            unsupported("`about` must be a string literal".into())
                        })?);
                }
                ("version", Some(value)) => {
                    description.version = Some(self.version(&value, &name)?);
                }
                (key, _) => {
                    return Err(unsupported(format!("`{key}` is not supported")));
                }
            }
        }
        let syn::Fields::Named(fields) = &item.fields else {
            return Err(unsupported("the struct must have named fields".into()));
        };
        let mut positional = 0;
        for field in &fields.named {
            if subcommand_field(field, &unsupported)? {
                if !description.subcommands.is_empty() {
                    return Err(unsupported("only one field may carry `subcommand`".into()));
                }
                description.subcommands = self.subcommands(field)?;
                description.subcommand_required = option_inner(&field.ty).is_none();
                continue;
            }
            description
                .args
                .push(self.argument(field, "clap::Parser", &name, &mut positional)?);
        }
        Ok(description)
    }

    fn version(&self, value: &syn::Expr, item: &str) -> Result<String, String> {
        if let Some(text) = literal(value) {
            return Ok(text);
        }
        let syn::Expr::Macro(syn::ExprMacro { mac, .. }) = value else {
            return Err(Self::refuse(
                "clap::Parser",
                item,
                "`version` must be a string literal or `env!(\"CARGO_PKG_VERSION\")`",
            ));
        };
        let variable = syn::parse2::<syn::LitStr>(mac.tokens.clone())
            .ok()
            .map(|text| text.value());
        if mac.path.is_ident("env") && variable.as_deref() == Some("CARGO_PKG_VERSION") {
            return package_version(self.base_dir).ok_or_else(|| {
                Self::refuse(
                    "clap::Parser",
                    item,
                    "`env!(\"CARGO_PKG_VERSION\")` needs the package's Cargo.toml",
                )
            });
        }
        Err(Self::refuse(
            "clap::Parser",
            item,
            "`version` must be a string literal or `env!(\"CARGO_PKG_VERSION\")`",
        ))
    }

    /// The subcommands that a `#[command(subcommand)]` field of type `E` or
    /// `Option<E>` adds, one for each variant of `E`.
    fn subcommands(&self, field: &syn::Field) -> Result<Vec<Command>, String> {
        let ty = option_inner(&field.ty).unwrap_or(&field.ty);
        let name = path_type_name(ty).ok_or_else(|| {
            Self::refuse(
                "clap::Subcommand",
                &field_name(field),
                "the field must name an enum",
            )
        })?;
        let (frame, declared) = type_aliases::enum_declaration(&name).ok_or_else(|| {
            Self::refuse(
                "clap::Subcommand",
                &name,
                "the enum must be declared in the same file",
            )
        })?;
        let _scope = frame.enter();
        let item = &declared.item;
        if type_aliases::attrs_presence(&item.attrs) == type_aliases::Presence::Conditional {
            return Err(Self::refuse(
                "clap::Subcommand",
                &name,
                "the enum depends on cfg predicates that are not decided",
            ));
        }
        if !declared
            .derives
            .iter()
            .any(|macro_| macro_.path == "clap::Subcommand")
        {
            return Err(Self::refuse(
                "clap::Subcommand",
                &name,
                "the enum needs `#[derive(Subcommand)]`",
            ));
        }
        // The same active variants, in the same order, as the constructor
        // reads, so that the index of a matched subcommand selects it.
        variants(item)?
            .into_iter()
            .map(|(_, variant)| self.variant_command(item, variant))
            .collect()
    }

    /// clap's description of one variant of a `Subcommand` enum.
    fn variant_command(
        &self,
        item: &syn::ItemEnum,
        variant: &syn::Variant,
    ) -> Result<Command, String> {
        let name = format!("{}::{}", item.ident, variant.ident);
        let unsupported = |reason: String| Self::refuse("clap::Subcommand", &name, reason);
        let mut description = Command {
            name: kebab(&variant.ident.to_string()),
            version: None,
            about: None,
            aliases: Vec::new(),
            args: Vec::new(),
            subcommands: Vec::new(),
            subcommand_required: false,
        };
        for (key, value) in keys(&variant.attrs, "command").map_err(&unsupported)? {
            match (key.as_str(), value) {
                ("name", Some(value)) => {
                    description.name = literal(&value)
                        .ok_or_else(|| unsupported("`name` must be a string literal".into()))?
                }
                ("about", Some(value)) => {
                    description.about =
                        Some(literal(&value).ok_or_else(|| {
                            unsupported("`about` must be a string literal".into())
                        })?);
                }
                ("visible_alias", Some(value)) => {
                    description.aliases.push(literal(&value).ok_or_else(|| {
                        unsupported("`visible_alias` must be a string literal".into())
                    })?);
                }
                ("visible_aliases", Some(syn::Expr::Array(list))) => {
                    for value in &list.elems {
                        description.aliases.push(literal(value).ok_or_else(|| {
                            unsupported("`visible_aliases` must list string literals".into())
                        })?);
                    }
                }
                (key, _) => {
                    return Err(unsupported(format!("`{key}` is not supported")));
                }
            }
        }
        match &variant.fields {
            syn::Fields::Unit => {}
            syn::Fields::Named(fields) => {
                let mut positional = 0;
                for field in &fields.named {
                    if subcommand_field(field, &unsupported)? {
                        if !description.subcommands.is_empty() {
                            return Err(unsupported(
                                "only one field may carry `subcommand`".into(),
                            ));
                        }
                        description.subcommands = self.subcommands(field)?;
                        description.subcommand_required = option_inner(&field.ty).is_none();
                        continue;
                    }
                    description.args.push(self.argument(
                        field,
                        "clap::Subcommand",
                        &name,
                        &mut positional,
                    )?);
                }
            }
            syn::Fields::Unnamed(_) => {
                return Err(unsupported("tuple variants are not supported".into()));
            }
        }
        Ok(description)
    }

    /// clap's description of one field.
    fn argument(
        &self,
        field: &syn::Field,
        macro_: &str,
        owner: &str,
        positional: &mut usize,
    ) -> Result<Arg, String> {
        let label = format!("field `{}`", field_name(field));
        let unsupported = |reason: String| Self::refuse(macro_, owner, reason);
        let shape = Shape::of(&field.ty)
            .map_err(|reason| unsupported(format!("{label} has an unsupported type {reason}")))?;
        let mut description = Arg {
            id: field_name(field),
            long: None,
            short: None,
            value_name: None,
            default: None,
            help: None,
            kind: Kind::Value,
            positional: None,
            required: true,
            variants: Vec::new(),
            float: None,
            integer: None,
        };
        let mut value_enum = false;
        for (key, value) in keys(&field.attrs, "arg").map_err(&unsupported)? {
            let text = |what: &str| match &value {
                Some(value) => literal(value)
                    .ok_or_else(|| unsupported(format!("`{key}` must be a {what} literal"))),
                None => Err(unsupported(format!("`{key}` needs a value"))),
            };
            match (key.as_str(), &value) {
                ("long", None) => description.long = Some(kebab(&description.id)),
                ("long", _) => description.long = Some(text("string")?),
                ("short", None) => {
                    description.short = Some(
                        description
                            .id
                            .chars()
                            .next()
                            .map(|letter| letter.to_string())
                            .ok_or_else(|| {
                                unsupported(format!("{label} needs a name for `short`"))
                            })?,
                    )
                }
                ("short", Some(value)) => {
                    let syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Char(letter),
                        ..
                    }) = value
                    else {
                        return Err(unsupported("`short` must be a character literal".into()));
                    };
                    description.short = Some(letter.value().to_string());
                }
                ("default_value", Some(value)) => {
                    description.default = Some(
                        literal(value)
                            .or_else(|| {
                                let syn::Expr::Path(path) = value else {
                                    return None;
                                };
                                path.path
                                    .segments
                                    .last()
                                    .filter(|segment| segment.arguments.is_none())
                                    .and_then(|segment| {
                                        self.consts.get(&segment.ident.to_string()).cloned()
                                    })
                            })
                            .ok_or_else(|| {
                                unsupported(
                                    "`default_value` must be a string literal or a string constant"
                                        .into(),
                                )
                            })?,
                    );
                }
                ("default_value_t", Some(value)) => {
                    // A float literal suits a float field, and only a float
                    // field takes its default from a float literal.
                    let float = matches!(
                        value,
                        syn::Expr::Lit(syn::ExprLit {
                            lit: syn::Lit::Float(_),
                            ..
                        })
                    );
                    if float != matches!(shape, Shape::Float(_)) {
                        return Err(unsupported(
                            "`default_value_t` must be a literal of the field's type or a variant"
                                .into(),
                        ));
                    }
                    let text = value_text(value).ok_or_else(|| {
                        unsupported("`default_value_t` must be a literal or a variant".into())
                    })?;
                    if matches!(shape, Shape::Flag) && text != "true" && text != "false" {
                        return Err(unsupported(format!(
                            "`default_value_t` of a `bool` {label} must be `true` or `false`"
                        )));
                    }
                    description.default = Some(text);
                }
                ("help", _) => description.help = Some(text("string")?),
                ("value_name", _) => description.value_name = Some(text("string")?),
                ("value_enum", None) => value_enum = true,
                ("action", Some(value)) => {
                    let syn::Expr::Path(path) = value else {
                        return Err(unsupported(
                            "`action` must be `clap::ArgAction::SetTrue`".into(),
                        ));
                    };
                    let spelled = path
                        .path
                        .segments
                        .iter()
                        .map(|segment| segment.ident.to_string())
                        .collect::<Vec<_>>()
                        .join("::");
                    let accepted = matches!(
                        spelled.as_str(),
                        "clap::ArgAction::SetTrue" | "ArgAction::SetTrue" | "SetTrue"
                    );
                    if !accepted || !matches!(shape, Shape::Flag) {
                        return Err(unsupported(
                            "`action` must be `clap::ArgAction::SetTrue` on a `bool` field".into(),
                        ));
                    }
                }
                (key, _) => {
                    return Err(unsupported(format!("`{key}` on {label} is not supported")));
                }
            }
        }
        let inner = match &shape {
            Shape::Optional(inner) | Shape::Multiple(inner) => Some(inner.as_ref()),
            _ => None,
        };
        description.kind = match (&shape, inner) {
            (Shape::Flag, _) => {
                if description.long.is_none() && description.short.is_none() {
                    return Err(unsupported(format!(
                        "a `bool` {label} needs `long` or `short`"
                    )));
                }
                Kind::Flag
            }
            (Shape::Optional(_), _) => Kind::Optional,
            (Shape::Multiple(_), _) => Kind::Multiple,
            _ => Kind::Value,
        };
        description.required =
            matches!(description.kind, Kind::Value) && description.default.is_none();
        let leaf = inner.unwrap_or(&shape);
        if let Shape::Float(kind) = leaf {
            description.float = Some(match kind {
                crate::core_ir::rust_floats::Kind::F32 => 32,
                crate::core_ir::rust_floats::Kind::F64 => 64,
            });
        }
        if let Shape::Integer(kind) = leaf {
            description.integer = Some(kind.clone());
        }
        if let Shape::Named(name) = leaf {
            // clap reads a type as an enum of values when it derives
            // `ValueEnum`, whether or not the field says `value_enum`.
            let values = self.enum_values(name).map_err(|reason| {
                unsupported(format!(
                    "{label} of type `{name}` needs `value_enum`: {reason}"
                ))
            })?;
            if values.is_empty() {
                return Err(unsupported(format!(
                    "{label} of type `{name}` needs a variant that is not skipped"
                )));
            }
            description.variants = values.into_iter().map(|(_, value)| value).collect();
            description.kind = if matches!(shape, Shape::Optional(_)) {
                Kind::Optional
            } else {
                Kind::Enum
            };
        } else if value_enum {
            return Err(unsupported(format!(
                "`value_enum` on {label} needs an enum type"
            )));
        }
        if description.long.is_none() && description.short.is_none() {
            description.positional = Some(*positional);
            *positional += 1;
        }
        description
            .value_name
            .get_or_insert_with(|| description.id.to_uppercase());
        Ok(description)
    }

    /// The variants an enum offers as values, by discriminant and name.
    fn enum_values(&self, name: &str) -> Result<Vec<(usize, String)>, String> {
        match type_aliases::enum_declaration(name) {
            Some((_, declared))
                if type_aliases::attrs_presence(&declared.item.attrs)
                    == type_aliases::Presence::Conditional =>
            {
                Err(Self::refuse(
                    "clap::ValueEnum",
                    name,
                    "the enum depends on cfg predicates that are not decided",
                ))
            }
            Some((_, declared))
                if declared
                    .derives
                    .iter()
                    .any(|macro_| macro_.path == "clap::ValueEnum") =>
            {
                value_variants(&declared.item)
            }
            _ => Err(format!(
                "`{name}` must derive `ValueEnum` in this file or in the package's library"
            )),
        }
    }

    /// The values of named fields read from the matches `own` describes.
    /// Statements a field needs are appended to `body`.
    fn fields(
        &self,
        fields: &syn::punctuated::Punctuated<syn::Field, syn::Token![,]>,
        owner: &str,
        own: &str,
        body: &mut Vec<Stmt>,
    ) -> Result<Vec<(String, Expr)>, String> {
        let unsupported = |reason: String| Self::refuse("clap::Parser", owner, reason);
        let mut values = Vec::new();
        let mut positional = 0;
        for field in fields {
            if subcommand_field(field, &unsupported)? {
                values.push((field_name(field), self.subcommand_value(field, own, body)?));
                continue;
            }
            let description = self.argument(field, "clap::Parser", owner, &mut positional)?;
            values.push((
                field_name(field),
                self.field_value(field, &description, own, body)?,
            ));
        }
        Ok(values)
    }

    /// Build a `Parser` struct from the matches of its command.
    fn structure(
        &self,
        item: &syn::ItemStruct,
        own: &str,
        body: &mut Vec<Stmt>,
    ) -> Result<Expr, String> {
        let syn::Fields::Named(fields) = &item.fields else {
            return Err(Self::refuse(
                "clap::Parser",
                &item.ident.to_string(),
                "the struct must have named fields",
            ));
        };
        let values = self.fields(&fields.named, &item.ident.to_string(), own, body)?;
        Ok(Expr::StructInit {
            name: item.ident.to_string(),
            fields: values,
        })
    }

    /// The value of a `#[command(subcommand)]` field.
    fn subcommand_value(
        &self,
        field: &syn::Field,
        own: &str,
        body: &mut Vec<Stmt>,
    ) -> Result<Expr, String> {
        let label = format!("field `{}`", field_name(field));
        let ty = option_inner(&field.ty).unwrap_or(&field.ty);
        let name = path_type_name(ty).ok_or_else(|| {
            Self::refuse("clap::Subcommand", &label, "the field must name an enum")
        })?;
        let from = call(
            &format!("{name}::__in_clap_from"),
            vec![Expr::Ident(own.into())],
        );
        if option_inner(&field.ty).is_none() {
            return Ok(from);
        }
        let local = format!("__clap_{}", body.len());
        body.push(Stmt::Let(
            local.clone(),
            Some(map_type(&field.ty)),
            Expr::Conditional {
                cond: Box::new(Expr::Binary {
                    op: "<".into(),
                    lhs: Box::new(call("clap-subcommand", vec![Expr::Ident(own.into())])),
                    rhs: Box::new(Expr::IntLit(0)),
                }),
                then_expr: Box::new(option(None)),
                else_expr: Box::new(option(Some(from))),
            },
        ));
        Ok(Expr::Ident(local))
    }

    /// The value of one field read from the matches `own` describes.
    fn field_value(
        &self,
        field: &syn::Field,
        description: &Arg,
        own: &str,
        body: &mut Vec<Stmt>,
    ) -> Result<Expr, String> {
        let label = format!("field `{}`", field_name(field));
        let id = || Expr::StringLit(description.id.clone());
        let text = || call("clap-value", vec![Expr::Ident(own.into()), id()]);
        let present = || call("clap-present", vec![Expr::Ident(own.into()), id()]);
        let shape = Shape::of(&field.ty).map_err(|reason| {
            Self::refuse("clap::Parser", &label, format!("unsupported type {reason}"))
        })?;
        let leaf = match &shape {
            Shape::Optional(inner) | Shape::Multiple(inner) => inner.as_ref(),
            shape => shape,
        };
        // The value of the field's type without `Option` or `Vec`.
        let leaf_value = |_enum_name: &str, body: &mut Vec<Stmt>| -> Result<Expr, String> {
            match leaf {
                Shape::Text => Ok(text()),
                // The value arrives as the bits of the field's integer type,
                // which matching has checked the text against.
                Shape::Integer(_) => Ok(call("clap-int", vec![Expr::Ident(own.into()), id()])),
                Shape::Float(kind) => {
                    // The bits arrive as the unsigned integer of the float's
                    // width, which is what builds the float.
                    let bits = call(
                        match kind {
                            crate::core_ir::rust_floats::Kind::F32 => "clap-float32-bits",
                            crate::core_ir::rust_floats::Kind::F64 => "clap-float-bits",
                        },
                        vec![Expr::Ident(own.into()), id()],
                    );
                    Ok(call(
                        &format!("#rust-float-{}::from_bits", kind.name()),
                        vec![bits],
                    ))
                }
                Shape::Named(name) => {
                    let positions: Vec<usize> = self
                        .enum_values(name)?
                        .into_iter()
                        .map(|(position, _)| position)
                        .collect();
                    let kind = format!("__clap_{}", body.len());
                    body.push(Stmt::Let(
                        kind.clone(),
                        Some(Typ::Int),
                        call("clap-enum-index", vec![Expr::Ident(own.into()), id()]),
                    ));
                    self.enum_value(name, &kind, &positions)
                }
                _ => Err(Self::refuse(
                    "clap::Parser",
                    &label,
                    "this type cannot be read from the arguments",
                )),
            }
        };
        match description.kind {
            Kind::Flag => Ok(call("clap-flag", vec![Expr::Ident(own.into()), id()])),
            Kind::Enum => leaf_value(&description.id, body),
            Kind::Value => leaf_value(&description.id, body),
            Kind::Optional => {
                let inner = leaf_value(&description.id, body)?;
                let local = format!("__clap_{}", body.len());
                body.push(Stmt::Let(
                    local.clone(),
                    Some(map_type(&field.ty)),
                    Expr::Conditional {
                        cond: Box::new(present()),
                        then_expr: Box::new(option(Some(inner))),
                        else_expr: Box::new(option(None)),
                    },
                ));
                Ok(Expr::Ident(local))
            }
            Kind::Multiple => {
                let Shape::Text = leaf else {
                    return Err(Self::refuse(
                        "clap::Parser",
                        &label,
                        "only `Vec<String>` can be read several times",
                    ));
                };
                Ok(call("clap-values", vec![Expr::Ident(own.into()), id()]))
            }
        }
    }

    /// A value of a `ValueEnum` enum, chosen by the index of its value among
    /// `positions`, the discriminants of the variants it offers.
    fn enum_value(&self, enum_name: &str, kind: &str, positions: &[usize]) -> Result<Expr, String> {
        let (frame, declared) = type_aliases::enum_declaration(enum_name)
            .ok_or_else(|| format!("unresolved enum `{enum_name}`"))?;
        let _scope = frame.enter();
        let variant = |position: &usize| {
            variant_value(
                &declared.item,
                enum_name,
                *position,
                &[],
                &mut HashSet::new(),
            )
        };
        let Some((last, earlier)) = positions.split_last() else {
            return Err(format!("`{enum_name}` has no selectable variant"));
        };
        // The last variant answers an index outside the variants. Matching
        // admits only a value of the variants, so a value that was given
        // always selects its own variant, and every branch has the enum's
        // type.
        let mut value = variant(last)?;
        for (index, position) in earlier.iter().enumerate().rev() {
            value = Expr::Conditional {
                cond: Box::new(equals(Expr::Ident(kind.into()), index as i64)),
                then_expr: Box::new(variant(position)?),
                else_expr: Box::new(value),
            };
        }
        Ok(value)
    }

    /// The body of `E::__in_clap_from`: the value of the variant that the
    /// subcommand matched, read from that subcommand's matches.
    fn subcommand_body(
        &self,
        item: &syn::ItemEnum,
        parent: &str,
        body: &mut Vec<Stmt>,
    ) -> Result<(), String> {
        let index = "__clap_index";
        let own = "__clap_own";
        body.push(Stmt::Let(
            index.into(),
            Some(Typ::Int),
            call("clap-subcommand", vec![Expr::Ident(parent.into())]),
        ));
        body.push(Stmt::Let(
            own.into(),
            Some(Typ::Int),
            call("clap-sub-matches", vec![Expr::Ident(parent.into())]),
        ));
        for (position, variant) in variants(item)? {
            let mut then = Vec::new();
            let fields = match &variant.fields {
                syn::Fields::Named(fields) => {
                    self.fields(&fields.named, &item.ident.to_string(), own, &mut then)?
                }
                syn::Fields::Unnamed(_) => {
                    return Err(Expansion::refuse(
                        "clap::Subcommand",
                        &format!("{}::{}", item.ident, variant.ident),
                        "tuple variants are not supported",
                    ));
                }
                syn::Fields::Unit => Vec::new(),
            };
            let slots: Vec<(&str, Expr)> = fields
                .iter()
                .map(|(name, value)| (name.as_str(), value.clone()))
                .collect();
            let value = variant_value(
                item,
                &item.ident.to_string(),
                position,
                &slots,
                &mut HashSet::new(),
            )?;
            then.push(Stmt::Return(Some(value)));
            body.push(Stmt::If {
                cond: equals(Expr::Ident(index.into()), position as i64),
                then_body: then,
                else_body: Vec::new(),
            });
        }
        body.push(Stmt::Expr(unreachable()));
        Ok(())
    }
}

/// A statement the program cannot reach: the host has already stopped the
/// program on every path that would get here.
fn unreachable() -> Expr {
    call(crate::core_ir::COMPILER_UNREACHABLE, Vec::new())
}

/// A `Some` or `None` value of the destination's `Option` type.
fn option(value: Option<Expr>) -> Expr {
    let (callee, args) = match value {
        Some(value) => (crate::core_ir::rust_options::SOME, vec![value]),
        None => (crate::core_ir::rust_options::NONE, Vec::new()),
    };
    Expr::Block {
        body: Vec::new(),
        result: Some(Box::new(call(callee, args))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn functions(module: &UnifiedModule) -> Vec<(String, String)> {
        module
            .decls
            .iter()
            .filter_map(|decl| match decl {
                Decl::Function { name, body, .. } => Some((name.clone(), format!("{body:?}"))),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_compilers_own_command_line_is_expanded() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut module = crate::cargo_linker::parse_crate_root_artifact(
            &root.join("src/main.rs"),
            root,
            None,
            crate::cargo_linker::CrateRoot::Primary,
        )
        .unwrap()
        .semantic;
        let parser = "inauguration::parser_registry::ParserCli";
        let parser_type = Typ::Named(parser.into());
        let commands = module
            .decls
            .iter()
            .find_map(|decl| match decl {
                Decl::Struct { name, fields, .. } if name == "Commands" => Some(fields),
                _ => None,
            })
            .unwrap();
        for (slot, command) in [
            ("Agent_parser", "tools::cmd_agent"),
            ("Coverage_parser", "tools::cmd_coverage"),
            ("Fix_parser", "tools::cmd_fix"),
        ] {
            assert!(
                commands
                    .iter()
                    .any(|(field, typ)| field == slot && typ == &parser_type),
                "{slot} lost the library's parser type"
            );
            assert!(module.decls.iter().any(|decl| matches!(decl,
                Decl::Function { name, params, .. } if name == command && params.iter().any(|(param, typ)| param == "parser" && typ == &parser_type)
            )), "{command} lost the library's parser type");
        }
        let mut constructors = 0;
        crate::core_opt::map_decl_exprs_mut(&mut module.decls, &mut |expr| {
            if let Expr::StructInit { name, fields } = expr
                && name.rsplit("::").next() == Some("ParserCli")
            {
                assert_eq!(name, parser);
                constructors += 1;
                assert!(fields.iter().any(|(field, value)| field == "Force_0" && matches!(value,
                    Expr::StructInit { name, .. } if name == "inauguration::parser_registry::ParserId"
                )), "{fields:?}");
            }
        });
        assert!(constructors > 0);
        let functions = functions(&module);
        // `src/main/inuit.rs` declares the Inuit subcommand. Its enum is
        // expanded when that file is part of the source.
        let mut expected = vec![
            "Cli::parse",
            "Commands::__in_clap_from",
            "PackageCommands::__in_clap_from",
            "PackCommands::__in_clap_from",
            "PluginAction::__in_clap_from",
            "DaemonAction::__in_clap_from",
        ];
        if root.join("src/main/inuit.rs").is_file() {
            expected.push("inuit::InuitCommand::__in_clap_from");
        }
        for name in &expected {
            assert!(
                functions.iter().any(|(found, _)| found == name),
                "{name} was not produced"
            );
        }
        let generated: Vec<_> = functions
            .iter()
            .filter(|(name, _)| name.ends_with("::parse") || name.ends_with("::__in_clap_from"))
            .collect();
        assert_eq!(generated.len(), expected.len(), "{generated:?}");
        for (name, body) in generated {
            assert!(
                !body.contains("#rust-associated-type-proof:unsupported:"),
                "{name} was refused: {body}"
            );
        }
        let parse = functions
            .iter()
            .find(|(name, _)| name == "Cli::parse")
            .map(|(_, body)| body)
            .unwrap();
        assert!(parse.contains("clap-matches"), "{parse}");
        assert!(parse.contains("Commands::__in_clap_from"), "{parse}");
        assert!(parse.contains(r#"\"variants\":[\"auto\",\"in\",\"icore\"]"#));
        let version = format!("\\\"version\\\":\\\"{}\\\"", env!("CARGO_PKG_VERSION"));
        assert!(parse.contains(&version), "{parse}");
    }

    #[test]
    fn an_unsupported_attribute_is_refused_where_the_item_is_defined() {
        for (source, expected) in [
            (
                "use clap::{Parser};#[derive(Parser)] struct Cli { #[arg(flatten)] common: Common } struct Common; fn main() {}",
                "derive `clap::Parser` on `Cli`: `flatten` on field `common` is not supported",
            ),
            (
                "use clap::{Parser};#[derive(Parser)] struct Cli { #[arg(long)] count: std::sync::Arc<i64> } fn main() {}",
                "derive `clap::Parser` on `Cli`: field `count` has an unsupported type",
            ),
            (
                "use clap::{Parser};#[derive(Parser)] #[command(propagate_version)] struct Cli { #[arg(long)] path: String } fn main() {}",
                "derive `clap::Parser` on `Cli`: `propagate_version` is not supported",
            ),
            (
                "use clap::{Parser, Subcommand};#[derive(Subcommand)] enum Action { Run(String) } #[derive(Parser)] struct Cli { #[command(subcommand)] action: Action } fn main() {}",
                "derive `clap::Subcommand` on `Action::Run`: tuple variants are not supported",
            ),
            (
                "use clap::{Parser};#[derive(Parser)] struct Cli { #[arg(long)] mode: Mode } enum Mode { Fast } fn main() {}",
                "derive `clap::Parser` on `Cli`: field `mode` of type `Mode` needs `value_enum`",
            ),
            (
                "use clap::{Parser, ValueEnum};#[derive(Parser)] struct Cli { #[arg(long)] mode: Mode } #[derive(ValueEnum)] enum Mode { #[value(skip)] Hidden } fn main() {}",
                "derive `clap::Parser` on `Cli`: field `mode` of type `Mode` needs a variant that is not skipped",
            ),
        ] {
            let module =
                crate::compiler::rust_front::parse_rust_artifact_source(source, "refused").unwrap();
            let functions = functions(&module.semantic);
            let refusal = functions
                .iter()
                .find(|(_, body)| body.contains("unsupported:derive `"))
                .map(|(_, body)| body)
                .unwrap_or_else(|| panic!("{source} was not refused: {functions:?}"));
            assert!(refusal.contains(expected), "{source}: {refusal}");
            // Nothing came out of the derive but the refusal.
            for (name, body) in functions
                .iter()
                .filter(|(name, _)| name.ends_with("::parse") || name.ends_with("::__in_clap_from"))
            {
                assert!(body.contains("unsupported:derive `"), "{name}: {body}");
            }
        }
    }

    #[test]
    fn a_derive_the_compiler_does_not_own_is_left_alone() {
        let module = crate::compiler::rust_front::parse_rust_artifact_source(
            "use clap::{Parser};#[derive(Serialize, Clone, Debug)] struct Row { value: i64 } #[derive(Parser)] struct Other; fn main() {}",
            "unowned",
        )
        .unwrap();
        let names: Vec<String> = functions(&module.semantic)
            .into_iter()
            .map(|(name, _)| name)
            .filter(|name| name.contains(':'))
            .collect();
        assert_eq!(names, vec!["Other::parse".to_string()]);
    }

    #[test]
    fn a_derive_written_as_one_name_is_claps_only_when_the_file_imports_it_from_clap() {
        let names = |source: &str| {
            let module =
                crate::compiler::rust_front::parse_rust_artifact_source(source, "imports").unwrap();
            functions(&module.semantic)
                .into_iter()
                .map(|(name, _)| name)
                .filter(|name| name.contains(':'))
                .collect::<Vec<_>>()
        };
        // Imported under that name from another crate, the derive is not
        // clap's, and it is left alone.
        assert_eq!(
            names(
                "use serde::Deserialize as Parser; #[derive(Parser)] struct Row { value: String } fn main() {}"
            ),
            Vec::<String>::new()
        );
        // A name that nothing imports has no owner the front can tell.
        assert_eq!(
            names("#[derive(Parser)] struct Row { value: String } fn main() {}"),
            Vec::<String>::new()
        );
        // A list, a renamed import and a glob all name clap's derives.
        for source in [
            "use clap::{Parser, Subcommand}; #[derive(Parser)] struct Cli { #[command(subcommand)] action: Action } #[derive(Subcommand)] enum Action { Run } fn main() {}",
            "use clap::Parser as FromArguments; #[derive(FromArguments)] struct Cli { #[arg(long)] path: String } fn main() {}",
            "use clap::*; #[derive(Parser)] struct Cli { #[arg(long)] path: String } fn main() {}",
        ] {
            assert!(
                names(source).iter().any(|name| name == "Cli::parse"),
                "{source}"
            );
        }
    }

    #[test]
    fn only_a_clap_glob_supplies_an_unshadowed_parser() {
        for (imports, expected) in [
            ("use clap::*;", true),
            ("use {clap::*, other::Item};", true),
            ("use other::*;", false),
            ("use clap::other::*;", false),
            ("use clap::*; use other::Parser;", false),
            ("use other::Parser; use clap::*;", false),
            ("use other::*; use clap::Parser;", true),
            ("#[cfg(any())] use clap::*;", false),
        ] {
            let file =
                syn::parse_file(&format!("{imports} #[derive(Parser)] struct Cli {{}}")).unwrap();
            let syn::Item::Struct(item) = file.items.last().unwrap() else {
                unreachable!()
            };
            let mut decls = Vec::new();
            expand_struct(item, &file.items, Path::new("."), &mut decls);
            assert_eq!(!decls.is_empty(), expected, "{imports}");
        }
    }

    #[test]
    fn clap_provider_must_not_be_shadowed_or_forwarded() {
        for (imports, derive, expected) in [
            ("mod clap {} use clap::Parser as Read;", "Read", false),
            (
                "use other as clap; use clap::Parser as Read;",
                "Read",
                false,
            ),
            ("use clap::*; use other as clap;", "Parser", false),
            ("extern crate other as clap;", "clap::Parser", false),
            ("mod clap {}", "clap::Parser", false),
            ("mod clap {}", "::clap::Parser", true),
            ("mod clap {} use ::clap::Parser as Read;", "Read", true),
            ("use other as clap; use ::clap::*;", "Parser", true),
            ("#[cfg(any())] mod clap {} use clap::*;", "Parser", true),
            (
                "mod api { pub use clap::Parser; } use api::Parser;",
                "Parser",
                false,
            ),
        ] {
            let file = syn::parse_file(imports).unwrap();
            let item: syn::ItemStruct =
                syn::parse_str(&format!("#[derive({derive})] struct Cli {{}}")).unwrap();
            let imports_in_scope = ClapImports::of(&file.items);
            assert_eq!(
                !owned(&item.attrs, &imports_in_scope).is_empty(),
                expected,
                "{imports} {derive}"
            );
        }
    }

    #[test]
    fn enum_derives_use_only_their_own_modules_imports() {
        let file = syn::parse_file(
            r#"
            use other::ValueEnum;
            use clap::Subcommand;
            use clap::*;
            mod child {
                use clap::ValueEnum;
                use other::Subcommand;
                #[derive(ValueEnum)] enum Mode { Run }
                #[derive(Subcommand)] enum Foreign { Run }
            }
            mod sibling {
                #[derive(Subcommand)] enum Missing { Run }
                #[derive(Parser)] enum Unimported { Run }
            }
        "#,
        )
        .unwrap();
        let _scope = type_aliases::Frame::root(type_aliases::Catalog::new(&file)).enter();
        for (name, expected) in [
            ("child::Mode", true),
            ("child::Foreign", false),
            ("sibling::Missing", false),
            ("sibling::Unimported", false),
        ] {
            let (_, declared) = type_aliases::enum_declaration(name).unwrap();
            assert_eq!(!declared.derives.is_empty(), expected, "{name}");
        }
    }

    #[test]
    fn local_value_enum_uses_its_owner_for_active_and_inactive_fields() {
        for (import, ty) in [
            ("use crate::registry::Mode;", "Mode"),
            ("use crate::registry::Mode as Selection;", "Selection"),
            ("", "crate::registry::Mode"),
        ] {
            let source = format!(
                r#"
                use clap::{{Parser, Subcommand}};
                mod unrelated {{ #[derive(clap::ValueEnum)] pub enum Mode {{ Wrong }} }}
                mod registry {{ #[derive(clap::ValueEnum)] pub enum Mode {{ Auto, #[value(skip)] Force(i64), Manual }} }}
                {import}
                #[derive(Parser)] struct Cli {{ #[command(subcommand)] action: Action }}
                #[derive(Subcommand)] enum Action {{ List, Run {{ #[arg(long, value_enum)] mode: {ty} }} }}
            "#
            );
            let module = super::super::parse_rust_source(&source).unwrap();
            let generated: HashMap<_, _> = functions(&module).into_iter().collect();
            let parse = &generated["Cli::parse"];
            assert!(
                parse.contains(r#"\"variants\":[\"auto\",\"manual\"]"#),
                "{parse}"
            );
            let body = &generated["Action::__in_clap_from"];
            // List needs one zero; Run offers both non-skipped variants.
            assert_eq!(
                body.matches(r#"StructInit { name: "registry::Mode""#)
                    .count(),
                3,
                "{body}"
            );
        }
    }

    #[test]
    fn local_value_enum_cannot_be_borrowed_by_leaf_name() {
        for import in ["", "use crate::missing::Mode;", "use crate::private::Mode;"] {
            let source = format!(
                r#"
                mod unrelated {{ #[derive(clap::ValueEnum)] pub enum Mode {{ Wrong }} }}
                mod private {{ #[derive(clap::ValueEnum)] enum Mode {{ Hidden }} }}
                {import}
                #[derive(clap::Parser)] struct Cli {{ #[arg(long, value_enum)] mode: Mode }}
            "#
            );
            let module = super::super::parse_rust_source(&source).unwrap();
            let generated: HashMap<_, _> = functions(&module).into_iter().collect();
            let parse = &generated["Cli::parse"];
            assert!(
                parse.contains("unsupported:derive `clap::Parser`"),
                "{import}: {parse}"
            );
        }
    }

    #[test]
    fn a_float_literal_is_the_default_of_a_float_field() {
        let module = crate::compiler::rust_front::parse_rust_artifact_source(
            r#"use clap::{Parser};#[derive(Parser)] struct Cli { #[arg(long, default_value_t = 3_90.0)] width: f32, #[arg(long, default_value_t = 2.5_f64)] scale: f64, #[arg(long)] ratio: Option<f32> } fn main() {}"#,
            "floats",
        )
        .unwrap();
        let expanded = functions(&module.semantic);
        let parse = expanded
            .iter()
            .find(|(name, _)| name == "Cli::parse")
            .map(|(_, body)| body)
            .unwrap();
        assert!(!parse.contains("unsupported:derive `"), "{parse}");
        // Runtime defaults have neither digit separators nor type suffixes.
        assert!(parse.contains(r#"\"default\":\"390.0\""#), "{parse}");
        assert!(parse.contains(r#"\"default\":\"2.5\""#), "{parse}");
        // A field of each width builds its float from bits of that width.
        assert!(parse.contains("clap-float32-bits"), "{parse}");
        assert!(parse.contains("#rust-float-f32::from_bits"), "{parse}");
        assert!(parse.contains("clap-float-bits"), "{parse}");
        assert!(parse.contains("#rust-float-f64::from_bits"), "{parse}");
        // A float field and an optional float field both record their width,
        // so that matching refuses text that is not their float.
        assert_eq!(parse.matches(r#"\"float\":32"#).count(), 2, "{parse}");
        assert_eq!(parse.matches(r#"\"float\":64"#).count(), 1, "{parse}");
        // A float default suits only a float field, and a float field takes
        // its default only from a float literal.
        let refusal = "derive `clap::Parser` on `Cli`: `default_value_t` must be a literal of the field's type or a variant";
        for source in [
            r#"use clap::{Parser};#[derive(Parser)] struct Cli { #[arg(long, default_value_t = 390.0)] width: u32 } fn main() {}"#,
            r#"use clap::{Parser};#[derive(Parser)] struct Cli { #[arg(long, default_value_t = 3)] width: f32 } fn main() {}"#,
        ] {
            let module =
                crate::compiler::rust_front::parse_rust_artifact_source(source, "refused").unwrap();
            let lowered = functions(&module.semantic);
            assert!(
                lowered.iter().any(|(_, body)| body.contains(refusal)),
                "{source}: {lowered:?}"
            );
        }
    }

    #[test]
    fn names_take_kebab_case_as_clap_does() {
        // The examples are those of the `heck` crate, whose rule clap uses.
        for (name, expected) in [
            ("CamelCase", "camel-case"),
            ("This is Human case.", "this-is-human-case"),
            (
                "MixedUP CamelCase, with some Spaces",
                "mixed-up-camel-case-with-some-spaces",
            ),
            (
                "mixed_up_ snake_case with some _spaces",
                "mixed-up-snake-case-with-some-spaces",
            ),
            ("kebab-case", "kebab-case"),
            ("SHOUTY_SNAKE_CASE", "shouty-snake-case"),
            ("snake_case", "snake-case"),
            (
                "this-contains_ ALLKinds OfWord_Boundaries",
                "this-contains-all-kinds-of-word-boundaries",
            ),
            ("XMLHttpRequest", "xml-http-request"),
            ("StaticLib", "static-lib"),
            ("BuildAll", "build-all"),
            ("dry_run", "dry-run"),
        ] {
            assert_eq!(kebab(name), expected, "{name}");
        }
    }

    #[test]
    fn an_enum_that_is_not_compiled_does_not_hide_one_that_is() {
        let module = crate::compiler::rust_front::parse_rust_artifact_source(
            r#"use clap::{Parser, ValueEnum};#[derive(Parser)] struct Cli { #[arg(long)] mode: Mode } #[cfg(any())] enum Mode { Hidden } #[derive(ValueEnum)] enum Mode { Fast, Slow } fn main() {}"#,
            "shadowed",
        )
        .unwrap();
        let functions = functions(&module.semantic);
        let parse = functions
            .iter()
            .find(|(name, _)| name == "Cli::parse")
            .map(|(_, body)| body)
            .unwrap();
        assert!(!parse.contains("unsupported:derive `"), "{parse}");
        assert!(
            parse.contains(r#"\"variants\":[\"fast\",\"slow\"]"#),
            "{parse}"
        );
    }

    #[test]
    fn an_enum_whose_presence_is_not_decided_is_refused_when_a_field_asks_for_it() {
        for (source, expected) in [
            (
                r#"use clap::{Parser};#[derive(Parser)] struct Cli { #[arg(long)] mode: Mode } #[cfg(feature = "maybe")] enum Mode { Fast } fn main() {}"#,
                "field `mode` of type `Mode` needs `value_enum`: derive `clap::ValueEnum` on `Mode`: the enum depends on cfg predicates that are not decided",
            ),
            (
                r#"use clap::{Parser, Subcommand};#[derive(Parser)] struct Cli { #[command(subcommand)] action: Action } #[cfg(feature = "maybe")] #[derive(Subcommand)] enum Action { Run } fn main() {}"#,
                "the enum depends on cfg predicates that are not decided",
            ),
        ] {
            let module =
                crate::compiler::rust_front::parse_rust_artifact_source(source, "undecided")
                    .unwrap();
            let functions = functions(&module.semantic);
            assert!(
                functions.iter().any(|(_, body)| body.contains(expected)),
                "{source}: {functions:?}"
            );
        }
    }

    #[test]
    fn a_version_with_a_comment_and_an_unsupported_subcommand_setting() {
        // A comment may follow the version in the manifest.
        let directory =
            std::env::temp_dir().join(format!("inauguration-manifest-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("Cargo.toml"),
            "[package]\nname = \"sample\"\nversion = \"1.2.3\" # release\n",
        )
        .unwrap();
        assert_eq!(package_version(&directory).as_deref(), Some("1.2.3"));
        std::fs::remove_dir_all(&directory).unwrap();
        // Every setting beside `subcommand` on a field is checked.
        let module = crate::compiler::rust_front::parse_rust_artifact_source(
            r#"use clap::{Parser, Subcommand};#[derive(Parser)] struct Cli { #[command(subcommand, arg_required_else_help = true)] action: Action } #[derive(Subcommand)] enum Action { Run } fn main() {}"#,
            "setting",
        )
        .unwrap();
        let functions = functions(&module.semantic);
        assert!(
            functions.iter().any(|(_, body)| body
                .contains("`arg_required_else_help` on field `action` is not supported")),
            "{functions:?}"
        );
    }

    #[test]
    fn the_readme_names_every_owned_macro_with_what_it_supports() {
        let readme =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../README.md")).unwrap();
        for owned in OWNED_MACROS {
            assert!(
                readme.contains(&format!("`{}`", owned.path)),
                "{}",
                owned.path
            );
            assert!(readme.contains(owned.supports), "{}", owned.path);
        }
    }

    #[test]
    fn a_copy_impl_for_a_record_with_a_lifetime_reaches_the_marker_list() {
        let source = "struct Holder<'a> { r: &'a i64 }
            impl<'a> Clone for Holder<'a> { fn clone(&self) -> Holder<'a> { Holder { r: self.r } } }
            impl<'a> Copy for Holder<'a> {}
            fn main() {}";
        let file: syn::File = syn::parse_file(source).unwrap();
        let record = file
            .items
            .iter()
            .find_map(|item| match item {
                syn::Item::Struct(item) => Some(item),
                _ => None,
            })
            .unwrap();
        let implementation = file
            .items
            .iter()
            .find_map(|item| match item {
                syn::Item::Impl(item)
                    if item
                        .trait_
                        .as_ref()
                        .is_some_and(|(_, path, _)| path.is_ident("Copy")) =>
                {
                    Some(item)
                }
                _ => None,
            })
            .unwrap();
        let frame = type_aliases::Frame::root(type_aliases::Catalog::new(&file));
        // Inside the impl's own parameters, the owner query resolves the self
        // type and names the record that declared it.
        let owner = {
            let _parameters = frame.generics(&implementation.generics).enter();
            let Typ::Named(signature) =
                type_aliases::copy_pattern(&implementation.self_ty).unwrap()
            else {
                panic!("the self type of the Copy impl did not resolve");
            };
            CopyOwner::from_signature(&signature).expect("the self type names a record")
        };
        assert_eq!(owner.identity, "Holder");
        assert_eq!(owner.arguments, [Typ::Generic("'a".into())]);
        // The declaration check lists that record, and the marker reads the list
        // under the path it computes inside the record's own parameters.
        crate::compiler::rust_front::parse_rust_source(source).unwrap();
        assert_eq!(type_aliases::copy_impl("Holder"), Some(vec![]));
        let _parameters = frame.generics(&record.generics).enter();
        let path = type_aliases::current()
            .unwrap()
            .item_declaration_path("Holder")
            .join("::");
        assert_eq!(path, "Holder");
        assert_eq!(type_aliases::copy_impl(&path), Some(vec![]));
    }

    #[test]
    fn a_static_bound_restricts_the_matching_copy_argument() {
        for implementation in [
            "impl Copy for Holder<'static> {}",
            "impl<'a: 'static> Copy for Holder<'a> {}",
            "impl<'a> Copy for Holder<'a> where 'a: 'static {}",
        ] {
            let source = format!(
                "struct Holder<'a> {{ r: &'a i64 }}
                 impl<'a> Clone for Holder<'a> {{ fn clone(&self) -> Holder<'a> {{ Holder {{ r: self.r }} }} }}
                 {implementation}
                 fn main() {{}}"
            );
            crate::compiler::rust_front::parse_rust_source(&source).unwrap();
            assert_eq!(
                type_aliases::copy_impl("Holder"),
                Some(vec![0]),
                "{implementation}"
            );
        }
    }

    #[test]
    fn a_copy_impl_for_one_instantiation_marks_no_record() {
        crate::compiler::rust_front::parse_rust_source(
            "#[derive(Clone)] struct Wrapper<T>(T); impl Copy for Wrapper<i64> {} fn main() {}",
        )
        .unwrap();
        assert_eq!(type_aliases::copy_impl("Wrapper"), None);
    }
}
