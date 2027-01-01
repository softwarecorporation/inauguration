//! An import can introduce a competing conversion even under a different name.
//! Keep only negative trait evidence here, never sibling crate value bindings.
use super::*;
use syn::ext::IdentExt;

pub(super) fn non_traits(
    items: &[syn::Item],
    module: &[String],
    modules: &HashMap<Vec<String>, Rc<Scope>>,
) -> HashMap<String, Extent> {
    let mut known = HashMap::new();
    let mut blocked = HashSet::new();
    let mut forwards = Vec::new();
    for source in items {
        let presence = item_presence(source);
        if presence == Presence::Inactive {
            continue;
        }
        let (ident, visibility) = match source {
            syn::Item::Enum(i) => (&i.ident, &i.vis),
            syn::Item::Struct(i) => (&i.ident, &i.vis),
            syn::Item::Union(i) => (&i.ident, &i.vis),
            syn::Item::Type(i) => (&i.ident, &i.vis),
            syn::Item::Fn(i) => (&i.sig.ident, &i.vis),
            syn::Item::Mod(i) if i.content.is_some() => (&i.ident, &i.vis),
            // A trait and a function can have the same name.
            syn::Item::Trait(i) => {
                blocked.insert(i.ident.unraw().to_string());
                continue;
            }
            syn::Item::TraitAlias(i) => {
                blocked.insert(i.ident.unraw().to_string());
                continue;
            }
            syn::Item::Use(i) => {
                let mut leaves = HashMap::new();
                if imports::import_leaves(&i.tree, &[], i.leading_colon.is_some(), &mut leaves) {
                    return HashMap::new();
                }
                for (name, target) in leaves {
                    if presence == Presence::Active
                        && matches!(i.vis, syn::Visibility::Public(_))
                        && let Some((path, false)) = target
                        && path.len() == 2
                        && !name.starts_with("r#")
                    {
                        forwards.push((name, path));
                    } else {
                        blocked.insert(name.trim_start_matches("r#").to_owned());
                    }
                }
                continue;
            }
            syn::Item::Macro(i) if !i.mac.path.is_ident("macro_rules") => return HashMap::new(),
            _ => continue,
        };
        let name = ident.unraw().to_string();
        let Ok(extent) = visibility_extent(visibility, module) else {
            blocked.insert(name);
            continue;
        };
        if presence != Presence::Active
            || *ident != ident.unraw()
            || known.insert(name.clone(), extent).is_some()
        {
            blocked.insert(name);
        }
    }
    // Resolve a public forwarding import only through a concrete child
    // module. Neither an arbitrary external path nor a glob proves its kind.
    for (name, path) in forwards {
        let mut child = module.to_vec();
        child.push(path[0].clone());
        if !known.contains_key(&path[0])
            || blocked.contains(&path[0])
            || !matches!(
                modules.get(&child).and_then(|s| s.non_traits.get(&path[1])),
                Some(Extent::Public)
            )
            || known.insert(name.clone(), Extent::Public).is_some()
        {
            blocked.insert(name);
        }
    }
    known.retain(|name, _| !blocked.contains(name));
    known
}

impl Frame {
    pub(super) fn non_trait_import(&self, scope: &Scope, name: &str) -> bool {
        if scope.unexpanded_items
            || matches!(
                name,
                "_" | "TryFrom" | "Into" | "ToString" | "From" | "ToOwned"
            )
            || scope.bindings.contains_key(name)
            || scope.values.contains_key(name)
        {
            return false;
        }
        let Some([Binding::Visible(binding, vis)]) = scope.imports.get(name).map(Vec::as_slice)
        else {
            return false;
        };
        let Binding::Import(path, absolute) = binding.as_ref() else {
            return false;
        };
        let Some((root, parts)) = path.split_first() else {
            return false;
        };
        let sibling = self.catalog.library.as_ref() == Some(root) && !self.in_library();
        let mut module = if sibling {
            if !absolute
                && self
                    .locals
                    .iter()
                    .chain(self.catalog.modules.get(&self.module))
                    .any(|scope| {
                        scope.bindings.contains_key(root) || scope.imports.contains_key(root)
                    })
            {
                return false;
            }
            vec![root.clone()]
        } else if root == "crate" && !absolute && self.catalog.owns_crate_root {
            self.root_frame().module
        } else {
            return false;
        };
        let Ok(required) = visibility_extent(vis, &self.module) else {
            return false;
        };
        for (index, part) in parts.iter().enumerate() {
            let Some(extent) = self
                .catalog
                .modules
                .get(&module)
                .and_then(|s| s.non_traits.get(part))
            else {
                return false;
            };
            if !extent.permits(&self.module) || sibling && !matches!(extent, Extent::Public) {
                return false;
            }
            if index + 1 == parts.len() {
                return extent.includes(&required);
            }
            module.push(part.clone());
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_conversions_require_an_unambiguous_visible_nontrait() {
        let caller = syn::parse_file("mod code { use api::emit::{Mode, report}; }").unwrap();
        for (allowed, declarations) in [
            (true, "pub fn report() {}"),
            (false, "fn report() {}"),
            (false, "pub trait report { fn into(self); }"),
            (
                false,
                "pub fn report() {} pub trait report { fn try_from(); }",
            ),
            (false, "#[cfg(unresolved)] pub fn report() {}"),
            (false, "pub fn report() {} pub use external::*;"),
        ] {
            let library = syn::parse_file(&format!("pub mod emit {{ pub enum Mode {{ A }} mod detail {{ {declarations} }} pub use detail::report; }}")).unwrap();
            let frame = Frame::root(Catalog::binary(&caller, "api", &library)).module("code");
            for method in ["into", "to_string", "try_from"] {
                assert_eq!(
                    frame.standard_conversion(method),
                    allowed,
                    "{method}: {declarations}"
                );
            }
        }
    }
}
