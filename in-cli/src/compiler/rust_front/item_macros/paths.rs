//! Macro paths are module-wide. Textual macro_rules bindings start at their
//! declaration, but an import of the same definition is not a second candidate.
use super::super::imports::{glob_sources, import_leaves};
use super::{Definition, Presence, Scope, attrs_presence, item_presence, rules};
use std::collections::HashMap;
use std::rc::Rc;

#[derive(Clone)]
pub(super) struct Imported {
    pub(super) definition: Definition,
    conditions: Vec<syn::Attribute>,
    visible_from: Vec<String>,
}
pub(super) type Imports = HashMap<String, Imported>;

pub(super) fn binding(import: Option<&Imported>) -> (Option<&Definition>, &[syn::Attribute]) {
    match import {
        Some(i) => (Some(&i.definition), &i.conditions),
        None => (None, &[]),
    }
}

#[derive(Default)]
pub(super) struct MacroPaths {
    definitions: HashMap<Vec<String>, HashMap<usize, Definition>>,
    modules: HashMap<Vec<String>, Imports>,
}

fn absolute(module: &[String], path: &[String]) -> Option<Vec<String>> {
    let mut base = module.to_vec();
    for segment in path {
        match segment.as_str() {
            "crate" => base.clear(),
            "self" => (),
            "super" => {
                base.pop()?;
            }
            _ => base.push(segment.clone()),
        }
    }
    Some(base)
}

fn imported(module: &[String], item: &syn::ItemUse, definition: Definition) -> Imported {
    let mut visible_from = module.to_vec();
    match &item.vis {
        syn::Visibility::Restricted(v) if v.path.is_ident("crate") => visible_from.clear(),
        syn::Visibility::Restricted(v) if v.path.is_ident("super") => {
            visible_from.pop();
        }
        _ => (),
    }
    let conditions = if attrs_presence(&item.attrs) == Presence::Conditional {
        item.attrs.clone()
    } else {
        vec![]
    };
    Imported {
        definition,
        conditions,
        visible_from,
    }
}

impl MacroPaths {
    pub(super) fn new(items: &[syn::Item]) -> Self {
        let mut paths = Self::default();
        let mut uses = Vec::new();
        paths.collect(items, &[], &mut uses);
        // Resolve forward re-exports until no new names become reachable.
        // Cycles cannot add a binding without a textual definition.
        loop {
            let mut changed = false;
            for (module, item) in &uses {
                for (name, binding) in paths.resolve_use(module, item) {
                    if let std::collections::hash_map::Entry::Vacant(entry) =
                        paths.modules.entry(module.clone()).or_default().entry(name)
                    {
                        entry.insert(binding);
                        changed = true;
                    }
                }
            }
            if !changed {
                return paths;
            }
        }
    }

    fn collect<'a>(
        &mut self,
        items: &'a [syn::Item],
        module: &[String],
        uses: &mut Vec<(Vec<String>, &'a syn::ItemUse)>,
    ) {
        let mut local = Scope::new();
        for (index, item) in items.iter().enumerate() {
            let presence = item_presence(item);
            if presence == Presence::Inactive {
                continue;
            }
            match item {
                syn::Item::Macro(m) if m.mac.path.is_ident("macro_rules") => {
                    if let Some(name) = &m.ident {
                        if presence == Presence::Conditional {
                            local.remove(&name.to_string());
                            continue;
                        }
                        let def = Rc::new(rules(m.mac.tokens.clone()));
                        self.definitions
                            .entry(module.to_vec())
                            .or_default()
                            .insert(index, def.clone());
                        local.insert(name.to_string(), def);
                    }
                }
                syn::Item::Use(u) if u.leading_colon.is_none() => {
                    let mut leaves = HashMap::new();
                    import_leaves(&u.tree, &[], false, &mut leaves);
                    for (alias, target) in leaves {
                        if let Some((path, _)) = target
                            && let [name] = path.as_slice()
                            && let Some(def) = local.get(name)
                        {
                            self.modules
                                .entry(module.to_vec())
                                .or_default()
                                .insert(alias, imported(module, u, def.clone()));
                        }
                    }
                    uses.push((module.to_vec(), u));
                }
                syn::Item::Mod(m) if presence == Presence::Active => {
                    if let Some((_, nested)) = &m.content {
                        let mut child = module.to_vec();
                        child.push(m.ident.to_string());
                        self.collect(nested, &child, uses);
                    }
                }
                _ => (),
            }
        }
    }

    pub(super) fn definition(&self, module: &[String], index: usize) -> Option<Definition> {
        self.definitions.get(module)?.get(&index).cloned()
    }
    pub(super) fn imports(&self, module: &[String]) -> Imports {
        self.modules.get(module).cloned().unwrap_or_default()
    }
    pub(super) fn lookup(&self, module: &[String], path: &[String]) -> Option<&Imported> {
        let (name, parent) = path.split_last()?;
        let binding = self.modules.get(&absolute(module, parent)?)?.get(name)?;
        module.starts_with(&binding.visible_from).then_some(binding)
    }

    pub(super) fn resolve_use(&self, module: &[String], item: &syn::ItemUse) -> Imports {
        let mut result = Imports::new();
        if item.leading_colon.is_some() || self.modules.is_empty() {
            return result;
        }
        let mut leaves = HashMap::new();
        let mut globs = vec![];
        if import_leaves(&item.tree, &[], false, &mut leaves) {
            glob_sources(&item.tree, &mut vec![], &mut globs);
        }
        let mut add = |name: String, source: &Imported| {
            let mut binding = imported(module, item, source.definition.clone());
            binding.conditions.extend(source.conditions.iter().cloned());
            result.insert(name, binding);
        };
        for path in globs {
            if let Some(scope) = absolute(module, &path).and_then(|p| self.modules.get(&p)) {
                for (name, source) in scope {
                    if module.starts_with(&source.visible_from) {
                        add(name.clone(), source);
                    }
                }
            }
        }
        for (name, target) in leaves {
            if let Some((path, _)) = target
                && let Some(source) = self.lookup(module, &path)
            {
                add(name, source);
            }
        }
        result
    }
}
