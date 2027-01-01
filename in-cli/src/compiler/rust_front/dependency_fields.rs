//! Public field evidence only. Never synthesize a layout from a partial declaration.
use super::{
    CrateRoot, imports, item_macros,
    type_aliases::{self, Presence, attrs_presence, item_presence},
};
use crate::core_ir::{Typ, rust_boxes};
use std::{collections::HashMap, io::Read, path::Path};
use syn::{Item, Visibility};

fn declaration_attribute(attr: &syn::Attribute) -> bool {
    let path = attr.path();
    if path.is_ident("cfg_attr") {
        return attr
            .parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            )
            .is_ok_and(|args| args.iter().skip(1).all(|meta| meta.path().is_ident("doc")));
    }
    ["cfg", "doc", "derive", "non_exhaustive"]
        .iter()
        .any(|name| path.is_ident(name))
}

fn parse(path: &Path, remaining: &mut usize) -> Option<syn::File> {
    let mut source = String::new();
    let limit = (*remaining).min(256 * 1024);
    if limit == 0 || !path.is_file() {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let result = file.take(limit as u64 + 1).read_to_string(&mut source);
    *remaining = remaining.saturating_sub(result.as_ref().copied().unwrap_or(limit));
    if result.ok()? > limit {
        return None;
    }
    let file = syn::parse_file(&source).ok()?;
    (attrs_presence(&file.attrs) == Presence::Active).then_some(file)
}

fn bindings(file: &syn::File, public: bool) -> HashMap<String, imports::Import> {
    let mut names = HashMap::new();
    for item in &file.items {
        if item_presence(item) == Presence::Inactive {
            continue;
        }
        if !public {
            let shadow = match item {
                Item::Mod(m) => Some(&m.ident),
                Item::ExternCrate(c) => {
                    Some(c.rename.as_ref().map_or(&c.ident, |(_, alias)| alias))
                }
                _ => None,
            };
            if let Some(root) = shadow {
                names.insert(root.to_string(), None);
            }
        }
        if let Item::Use(binding) = item
            && (!public || matches!(binding.vis, Visibility::Public(_)))
        {
            let mut leaves = HashMap::new();
            let glob = imports::import_leaves(
                &binding.tree,
                &[],
                binding.leading_colon.is_some(),
                &mut leaves,
            );
            if glob && !public {
                names.insert("std".into(), None);
                names.insert("alloc".into(), None);
            }
            for (name, path) in leaves {
                names
                    .entry(name)
                    .and_modify(|v| *v = None)
                    .or_insert(path.filter(|_| item_presence(item) == Presence::Active));
            }
        }
    }
    names
}

fn child(dir: &Path, module: &syn::ItemMod, remaining: &mut usize) -> Option<syn::File> {
    if module.content.is_some()
        || module
            .attrs
            .iter()
            .any(|a| a.path().is_ident("path") || a.path().is_ident("cfg_attr"))
    {
        return None;
    }
    let path = dir.join(format!("{}.rs", module.ident));
    if path.is_symlink() || dir.join(module.ident.to_string()).join("mod.rs").exists() {
        return None;
    }
    parse(&path, remaining)
}

fn may_export_macros(item: &syn::Item) -> bool {
    matches!(item, Item::Mod(m) if item_presence(item) != Presence::Inactive
        && m.attrs.iter().any(|a| a.path().is_ident("macro_use")
            || (a.path().is_ident("cfg_attr") && !declaration_attribute(a))))
}

pub(crate) fn read(
    lib: &Path,
    alias: &str,
    name: &str,
    features: &[String],
    target: Option<&[String]>,
    remaining: &mut usize,
) -> Option<HashMap<String, Typ>> {
    type_aliases::with_cargo_cfg(Some(features), target, CrateRoot::Linked, None, || {
        let root = parse(lib, remaining)?;
        let exports = bindings(&root, true);
        let (path, false) = exports.get(name)?.as_ref()? else {
            return None;
        };
        let [prefix, module, original] = path.as_slice() else {
            return None;
        };
        if prefix != "crate" {
            return None;
        }
        let mut definitions = Vec::new();
        let mut source = None;
        for item in &root.items {
            if item_presence(item) == Presence::Inactive {
                continue;
            }
            match item {
                Item::Macro(m) if source.is_none() && m.mac.path.is_ident("macro_rules") => {
                    definitions.push(item.clone())
                }
                Item::Mod(m) if m.ident == module => {
                    if item_presence(item) != Presence::Active || source.is_some() {
                        return None;
                    }
                    source = Some(child(lib.parent()?, m, remaining)?);
                }
                Item::Mod(m) if source.is_none() && may_export_macros(item) => {
                    if item_presence(item) != Presence::Active {
                        return None;
                    }
                    let macros = child(lib.parent()?, m, remaining)?;
                    if macros.items.iter().any(may_export_macros) {
                        return None;
                    }
                    definitions.extend(macros.items.into_iter().filter(
                        |i| matches!(i, Item::Macro(m) if m.mac.path.is_ident("macro_rules")),
                    ));
                }
                _ => {}
            }
        }
        let mut file = source?;
        let imports = bindings(&file, false);
        // The invocation's spelling selects candidates, never the field types.
        // Only the existing lexical expander's output supplies a declaration.
        let mut unresolved_macros = false;
        let mut pending = Vec::new();
        for item in file.items {
            match &item {
                Item::Struct(s) if s.ident == original => definitions.push(item),
                Item::Macro(m) if item_presence(&item) != Presence::Inactive => {
                    // Earlier invocations can install a new definition of the
                    // owner macro. Expand the prefix in lexical order.
                    let candidate = !m.mac.path.is_ident("macro_rules")
                        && syn::parse2::<syn::ItemStruct>(m.mac.tokens.clone())
                            .is_ok_and(|s| s.ident == original);
                    pending.push(item);
                    if candidate {
                        if unresolved_macros {
                            return None;
                        }
                        definitions.append(&mut pending);
                    }
                }
                _ => unresolved_macros |= may_export_macros(&item),
            }
        }
        file.items = definitions;
        item_macros::expand(&mut file).ok()?;
        if file.items.iter().any(|item| {
            matches!(item, Item::Macro(m) if !m.mac.path.is_ident("macro_rules")
                && item_presence(item) != Presence::Inactive)
        }) {
            return None;
        }
        let mut candidates = file.items.iter().filter_map(|item| match item {
            Item::Struct(s) if s.ident == original && item_presence(item) != Presence::Inactive => {
                Some(s)
            }
            _ => None,
        });
        let owner = candidates.next()?;
        if candidates.next().is_some()
            || !matches!(owner.vis, Visibility::Public(_))
            || attrs_presence(&owner.attrs) != Presence::Active
            || !owner.attrs.iter().all(declaration_attribute)
            || !owner.generics.params.is_empty()
        {
            return None;
        }
        let mut fields = HashMap::new();
        for field in &owner.fields {
            if !matches!(field.vis, Visibility::Public(_))
                || attrs_presence(&field.attrs) != Presence::Active
                || !field.attrs.iter().all(declaration_attribute)
            {
                continue;
            }
            if let Some(typ) = field_type(&field.ty, alias, &imports, &exports)
                && fields
                    .insert(field.ident.as_ref()?.to_string(), typ)
                    .is_some()
            {
                return None;
            }
        }
        Some(fields)
    })
}

fn field_type(
    ty: &syn::Type,
    alias: &str,
    imports: &HashMap<String, imports::Import>,
    exports: &HashMap<String, imports::Import>,
) -> Option<Typ> {
    let syn::Type::Path(path) = ty else {
        return None;
    };
    if path.qself.is_some() || path.path.leading_colon.is_some() || path.path.segments.len() != 1 {
        return None;
    }
    let segment = path.path.segments.first()?;
    let (parts, false) = imports.get(&segment.ident.to_string())?.as_ref()? else {
        return None;
    };
    match &segment.arguments {
        syn::PathArguments::None if parts.len() == 3 && parts[0] == "crate" => {
            let mut names = exports
                .iter()
                .filter(|(_, entry)| matches!(entry, Some((p,false)) if p == parts));
            let (name, _) = names.next()?;
            names
                .next()
                .is_none()
                .then(|| Typ::Named(format!("{alias}::{name}")))
        }
        syn::PathArguments::AngleBracketed(args)
            if parts == &["alloc", "boxed", "Box"] || parts == &["std", "boxed", "Box"] =>
        {
            if imports.contains_key(&parts[0]) {
                return None;
            }
            let syn::GenericArgument::Type(inner) = args.args.first()? else {
                return None;
            };
            if args.args.len() != 1
                || !matches!(inner, syn::Type::Path(p) if p.path.get_ident().is_some())
            {
                return None;
            }
            Some(rust_boxes::typ(field_type(inner, alias, imports, exports)?))
        }
        _ => None,
    }
}

#[test]
fn only_unambiguous_active_public_fields_supply_evidence() {
    use std::fs;
    let dir = std::env::temp_dir().join(format!("in-field-schema-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let root = dir.join("lib.rs");
    fs::write(&root, "mod model; pub use crate::model::Owner as Holder; pub use crate::inner::Leaf as Node; mod inner;").unwrap();
    fs::write(dir.join("inner.rs"), "pub struct Leaf;").unwrap();
    let model = dir.join("model.rs");
    let lookup = || read(&root, "dep", "Holder", &[], None, &mut 65536);
    fs::write(&model, "use crate::inner::Leaf; pub struct Owner { pub node:Leaf, private:Leaf, #[cfg(feature=\"off\")] pub hidden:Leaf, pub missing:Other }").unwrap();
    assert_eq!(
        lookup().unwrap(),
        HashMap::from([("node".into(), Typ::Named("dep::Node".into()))])
    );
    assert!(read(&root, "dep", "Holder", &[], None, &mut 8).is_none());
    fs::write(
        &model,
        "use crate::inner::Leaf; use crate::other::Leaf; pub struct Owner { pub node:Leaf }",
    )
    .unwrap();
    assert!(lookup().unwrap().is_empty());
    fs::write(
        &model,
        "use crate::inner::Leaf; unknown!{pub struct Owner { pub node:Leaf }}",
    )
    .unwrap();
    assert!(lookup().is_none());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn shadowed_box_roots_do_not_supply_field_evidence() {
    for root in ["std", "alloc"] {
        let file = syn::parse_file(&format!(
            "use {root}::boxed::Box; use crate::inner::Leaf; pub use crate::inner::Leaf as Node;"
        ))
        .unwrap();
        let exports = bindings(&file, true);
        let ty = syn::parse_str("Box<Leaf>").unwrap();
        assert_eq!(
            field_type(&ty, "dep", &bindings(&file, false), &exports),
            Some(rust_boxes::typ(Typ::Named("dep::Node".into())))
        );
        for binding in [
            format!("use crate::custom as {root};"),
            format!("mod {root} {{}}"),
            format!("extern crate custom as {root};"),
            "use crate::custom::*;".into(),
        ] {
            let mut shadowed = file.clone();
            shadowed.items.push(syn::parse_str(&binding).unwrap());
            assert!(
                field_type(&ty, "dep", &bindings(&shadowed, false), &exports).is_none(),
                "{binding}"
            );
        }
    }
}

#[test]
fn child_imports_and_invocations_can_shadow_an_inherited_owner_macro() {
    use std::fs;
    let dir = std::env::temp_dir().join(format!("in-field-macros-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let root = dir.join("lib.rs");
    fs::write(
        &root,
        "macro_rules! declare { ($($item:tt)*) => { $($item)* } }
        mod model; pub use crate::model::Owner; mod inner { pub struct Leaf; }
        pub use crate::inner::Leaf;",
    )
    .unwrap();
    let model = dir.join("model.rs");
    let lookup = || read(&root, "dep", "Owner", &[], None, &mut 65536);
    let invocation = "use crate::inner::Leaf; declare! { pub struct Owner { pub node: Leaf } }";
    let child = "#[macro_use] mod overrides {
        macro_rules! declare { ($($item:tt)*) => { pub struct Owner {} } }
    }";
    fs::write(&model, format!("{invocation} {child}")).unwrap();
    assert_eq!(lookup().unwrap()["node"], Typ::Named("dep::Leaf".into()));
    fs::write(&model, format!("{child} {invocation}")).unwrap();
    assert!(lookup().is_none_or(|fields| !fields.contains_key("node")));
    let install = "macro_rules! install { () => {
        macro_rules! declare { (pub struct Owner { pub node: Leaf }) => {
            pub struct Owner { node: Leaf }
        } }
    } }
    install!();";
    fs::write(&model, format!("{install} {invocation}")).unwrap();
    assert!(lookup().is_none_or(|fields| !fields.contains_key("node")));
    fs::remove_dir_all(dir).unwrap();
}
