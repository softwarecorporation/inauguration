//! Macro paths are module-wide. Textual macro_rules bindings start at their
//! declaration, but an import of the same definition is not a second candidate.
use super::super::imports::{glob_sources, import_leaves};
use super::super::type_aliases::{Extent, enabled_by_default, visibility_extent};
use super::{Definition, Presence, Scope, attrs_presence, item_presence, rules};
use quote::ToTokens;
use std::collections::HashMap;
use std::rc::Rc;

#[derive(Clone)]
pub(super) struct Imported {
    pub(super) definition: Definition,
    pub(super) conditions: Vec<syn::Attribute>,
    pub(super) problem: Option<&'static str>,
    visibility: Extent,
    glob: bool,
}
pub(super) type Imports = HashMap<String, Imported>;

// Only merge candidates in the same lexical scope. Two paths to one
// definition do not compete, and explicit imports take priority over globs.
pub(super) fn insert(imports: &mut Imports, name: String, candidate: Imported) -> bool {
    let Some(previous) = imports.get_mut(&name) else {
        imports.insert(name, candidate);
        return true;
    };
    // Prefer the default configuration without stripping cfg from the expansion.
    let rank = |i: &Imported| {
        (
            enabled_by_default(&i.conditions),
            !i.glob,
            i.conditions.is_empty(),
        )
    };
    let priority = rank(&candidate).cmp(&rank(previous));
    if priority.is_gt() {
        *previous = candidate;
        return true;
    }
    fn guards(import: &Imported) -> impl Iterator<Item = String> + '_ {
        import
            .conditions
            .iter()
            .filter(|attr| attr.path().is_ident("cfg") || attr.path().is_ident("cfg_attr"))
            .map(|attr| attr.to_token_stream().to_string())
    }
    if priority.is_lt() || previous.problem.is_some() || !guards(previous).eq(guards(&candidate)) {
        return false;
    }
    previous.problem = candidate.problem.or_else(|| {
        (!Rc::ptr_eq(&previous.definition, &candidate.definition)).then_some(if previous.glob {
            "ambiguous source macro"
        } else {
            "duplicate source macro import"
        })
    });
    previous.problem.is_some()
}

#[derive(Default)]
pub(super) struct MacroPaths {
    definitions: HashMap<Vec<String>, HashMap<usize, Definition>>,
    modules: HashMap<Vec<String>, Imports>,
    visibility: HashMap<Vec<String>, Extent>,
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
    let conditions = if attrs_presence(&item.attrs) == Presence::Conditional {
        item.attrs.clone()
    } else {
        vec![]
    };
    Imported {
        definition,
        conditions,
        visibility: visibility_extent(&item.vis, module)
            .unwrap_or_else(|_| Extent::Module(module.to_vec())),
        problem: None,
        glob: false,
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
                    changed |= insert(
                        paths.modules.entry(module.clone()).or_default(),
                        name,
                        binding,
                    );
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
                        if let Ok(extent) = visibility_extent(&m.vis, module) {
                            self.visibility.insert(child.clone(), extent);
                        }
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
    fn private_module(&self, module: &[String], path: &[String]) -> bool {
        (1..=path.len()).any(|end| {
            self.visibility
                .get(&path[..end])
                .is_some_and(|extent| !extent.permits(module))
        })
    }

    pub(super) fn lookup(&self, module: &[String], path: &[String]) -> Option<Imported> {
        let (name, parent) = path.split_last()?;
        let parent = absolute(module, parent)?;
        let mut binding = self.modules.get(&parent)?.get(name)?.clone();
        if self.private_module(module, &parent) {
            binding.problem = Some("private module in source macro path");
        } else if !binding.visibility.permits(module) {
            binding.problem = Some("private source macro");
        }
        Some(binding)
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
        let mut add = |name: String, source: &Imported, glob: bool, private: bool| {
            let mut binding = imported(module, item, source.definition.clone());
            binding.conditions.extend(source.conditions.iter().cloned());
            binding.glob = glob;
            binding.problem = if private {
                Some("private module in source macro path")
            } else {
                source.problem
            };
            insert(&mut result, name, binding);
        };
        for path in globs {
            if let Some(parent) = absolute(module, &path)
                && let Some(scope) = self.modules.get(&parent)
            {
                let private = self.private_module(module, &parent);
                for (name, source) in scope {
                    if source.visibility.permits(module) {
                        add(name.clone(), source, true, private);
                    }
                }
            }
        }
        for (name, target) in leaves {
            if let Some((path, _)) = target
                && let Some(source) = self.lookup(module, &path)
            {
                add(name, &source, false, false);
            }
        }
        result
    }
}
