//! Validate parsed declarations independently of executable lowering.
use super::*;
use syn::visit::{self, Visit};

fn node<T>(value: &T) -> usize {
    std::ptr::from_ref(value) as usize
}
fn active(attrs: &[syn::Attribute]) -> bool {
    attrs_presence(attrs) == Presence::Active
}
pub(in crate::compiler::rust_front) fn expression_presence(expr: &syn::Expr) -> Presence {
    let attrs = match expr {
        syn::Expr::Array(expr) => &expr.attrs,
        syn::Expr::Assign(expr) => &expr.attrs,
        syn::Expr::Async(expr) => &expr.attrs,
        syn::Expr::Await(expr) => &expr.attrs,
        syn::Expr::Binary(expr) => &expr.attrs,
        syn::Expr::Block(expr) => &expr.attrs,
        syn::Expr::Break(expr) => &expr.attrs,
        syn::Expr::Call(expr) => &expr.attrs,
        syn::Expr::Cast(expr) => &expr.attrs,
        syn::Expr::Closure(expr) => &expr.attrs,
        syn::Expr::Const(expr) => &expr.attrs,
        syn::Expr::Continue(expr) => &expr.attrs,
        syn::Expr::Field(expr) => &expr.attrs,
        syn::Expr::ForLoop(expr) => &expr.attrs,
        syn::Expr::Group(expr) => &expr.attrs,
        syn::Expr::If(expr) => &expr.attrs,
        syn::Expr::Index(expr) => &expr.attrs,
        syn::Expr::Infer(expr) => &expr.attrs,
        syn::Expr::Let(expr) => &expr.attrs,
        syn::Expr::Lit(expr) => &expr.attrs,
        syn::Expr::Loop(expr) => &expr.attrs,
        syn::Expr::Macro(expr) => &expr.attrs,
        syn::Expr::Match(expr) => &expr.attrs,
        syn::Expr::MethodCall(expr) => &expr.attrs,
        syn::Expr::Paren(expr) => &expr.attrs,
        syn::Expr::Path(expr) => &expr.attrs,
        syn::Expr::Range(expr) => &expr.attrs,
        syn::Expr::RawAddr(expr) => &expr.attrs,
        syn::Expr::Reference(expr) => &expr.attrs,
        syn::Expr::Repeat(expr) => &expr.attrs,
        syn::Expr::Return(expr) => &expr.attrs,
        syn::Expr::Struct(expr) => &expr.attrs,
        syn::Expr::Try(expr) => &expr.attrs,
        syn::Expr::TryBlock(expr) => &expr.attrs,
        syn::Expr::Tuple(expr) => &expr.attrs,
        syn::Expr::Unary(expr) => &expr.attrs,
        syn::Expr::Unsafe(expr) => &expr.attrs,
        syn::Expr::While(expr) => &expr.attrs,
        syn::Expr::Yield(expr) => &expr.attrs,
        _ => return Presence::Active,
    };
    attrs_presence(attrs)
}
fn impl_item_presence(item: &syn::ImplItem) -> Presence {
    match item {
        syn::ImplItem::Const(item) => attrs_presence(&item.attrs),
        syn::ImplItem::Fn(item) => attrs_presence(&item.attrs),
        syn::ImplItem::Type(item) => attrs_presence(&item.attrs),
        syn::ImplItem::Macro(item) => attrs_presence(&item.attrs),
        _ => Presence::Active,
    }
}
fn trait_item_presence(item: &syn::TraitItem) -> Presence {
    match item {
        syn::TraitItem::Const(item) => attrs_presence(&item.attrs),
        syn::TraitItem::Fn(item) => attrs_presence(&item.attrs),
        syn::TraitItem::Type(item) => attrs_presence(&item.attrs),
        syn::TraitItem::Macro(item) => attrs_presence(&item.attrs),
        _ => Presence::Active,
    }
}

fn pattern_active(pattern: &syn::Pat) -> bool {
    let attrs = match pattern {
        syn::Pat::Const(pattern) => &pattern.attrs,
        syn::Pat::Ident(pattern) => &pattern.attrs,
        syn::Pat::Lit(pattern) => &pattern.attrs,
        syn::Pat::Macro(pattern) => &pattern.attrs,
        syn::Pat::Or(pattern) => &pattern.attrs,
        syn::Pat::Paren(pattern) => &pattern.attrs,
        syn::Pat::Path(pattern) => &pattern.attrs,
        syn::Pat::Range(pattern) => &pattern.attrs,
        syn::Pat::Reference(pattern) => &pattern.attrs,
        syn::Pat::Rest(pattern) => &pattern.attrs,
        syn::Pat::Slice(pattern) => &pattern.attrs,
        syn::Pat::Struct(pattern) => &pattern.attrs,
        syn::Pat::Tuple(pattern) => &pattern.attrs,
        syn::Pat::TupleStruct(pattern) => &pattern.attrs,
        syn::Pat::Type(pattern) => &pattern.attrs,
        syn::Pat::Wild(pattern) => &pattern.attrs,
        _ => return true,
    };
    active(attrs)
}
// Only active syntax owns declarations. An unknown cfg can still supply an impl.
macro_rules! cfg_visitors {
    ($mode:ident) => {
        cfg_visitors!($mode, visit_item, item: syn::Item, item_presence(item));
        cfg_visitors!($mode, visit_expr, expr: syn::Expr, expression_presence(expr));
        cfg_visitors!($mode, visit_local, local: syn::Local, attrs_presence(&local.attrs));
        cfg_visitors!($mode, visit_impl_item, item: syn::ImplItem, impl_item_presence(item));
        cfg_visitors!($mode, visit_trait_item, item: syn::TraitItem, trait_item_presence(item));
        cfg_visitors!($mode, visit_arm, arm: syn::Arm, attrs_presence(&arm.attrs));
        cfg_visitors!($mode, visit_field_value, field: syn::FieldValue, attrs_presence(&field.attrs));
    };
    ($mode:ident, $method:ident, $node:ident: $ty:ty, $presence:expr) => {
        fn $method(&mut self, $node: &'ast $ty) {
            match $presence {
                Presence::Active => visit::$method(self, $node),
                Presence::Inactive => (),
                Presence::Conditional => cfg_visitors!(@conditional $mode, self, $method, $node),
            }
        }
    };
    (@conditional prepare, $this:ident, $method:ident, $node:ident) => { () };
    (@conditional collect, $this:ident, $method:ident, $node:ident) => {
        visit::$method($this, $node)
    };
    (@conditional validate, $this:ident, $method:ident, $node:ident) => {
        visit::$method(&mut ConditionalImpls {
            frame: $this.frame.clone(),
            modules: $this.modules,
            obligations: &mut $this.obligations,
        }, $node)
    };
}
macro_rules! presence_visitors {
    () => {
        fn visit_pat(&mut self, pattern: &'ast syn::Pat) {
            if pattern_active(pattern) {
                visit::visit_pat(self, pattern);
            }
        }
        fn visit_field(&mut self, field: &'ast syn::Field) {
            if active(&field.attrs) {
                visit::visit_field(self, field);
            }
        }
        fn visit_field_pat(&mut self, field: &'ast syn::FieldPat) {
            if active(&field.attrs) {
                visit::visit_field_pat(self, field);
            }
        }
        fn visit_variant(&mut self, variant: &'ast syn::Variant) {
            if active(&variant.attrs) {
                visit::visit_variant(self, variant);
            }
        }
        fn visit_fn_arg(&mut self, argument: &'ast syn::FnArg) {
            let attrs = match argument {
                syn::FnArg::Receiver(argument) => &argument.attrs,
                syn::FnArg::Typed(argument) => &argument.attrs,
            };
            if active(attrs) {
                visit::visit_fn_arg(self, argument);
            }
        }
        fn visit_generic_param(&mut self, parameter: &'ast syn::GenericParam) {
            let attrs = match parameter {
                syn::GenericParam::Lifetime(parameter) => &parameter.attrs,
                syn::GenericParam::Type(parameter) => &parameter.attrs,
                syn::GenericParam::Const(parameter) => &parameter.attrs,
            };
            if active(attrs) {
                visit::visit_generic_param(self, parameter);
            }
        }
        fn visit_foreign_item(&mut self, item: &'ast syn::ForeignItem) {
            let attrs = match item {
                syn::ForeignItem::Fn(item) => &item.attrs,
                syn::ForeignItem::Static(item) => &item.attrs,
                syn::ForeignItem::Type(item) => &item.attrs,
                syn::ForeignItem::Macro(item) => &item.attrs,
                _ => return,
            };
            if active(attrs) {
                visit::visit_foreign_item(self, item);
            }
        }
    };
}

pub(in crate::compiler::rust_front) fn uses_primitive_namespace(
    items: &[syn::Item],
    alias: &syn::Ident,
) -> bool {
    use syn::ext::IdentExt;
    fn starts_with(tree: &syn::UseTree, prefix: &[&str]) -> bool {
        let Some((first, rest)) = prefix.split_first() else {
            return true;
        };
        match tree {
            syn::UseTree::Group(group) => group.items.iter().any(|t| starts_with(t, prefix)),
            syn::UseTree::Path(path) => {
                path.ident.unraw() == *first && starts_with(&path.tree, rest)
            }
            syn::UseTree::Name(name) => rest.is_empty() && name.ident.unraw() == *first,
            syn::UseTree::Rename(name) => rest.is_empty() && name.ident.unraw() == *first,
            syn::UseTree::Glob(_) => false,
        }
    }
    struct PrimitiveUse {
        root: String,
        shadowed: bool,
        found: bool,
    }
    impl PrimitiveUse {
        fn shadows(&self, scope: Scope) -> bool {
            [&self.root, &format!("r#{}", self.root)]
                .into_iter()
                .any(|name| scope.bindings.contains_key(name) || scope.imports.contains_key(name))
        }
    }
    impl<'ast> Visit<'ast> for PrimitiveUse {
        cfg_visitors!(prepare);
        presence_visitors!();
        fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
            let outer = self.shadowed;
            if let Some((_, items)) = &module.content {
                self.shadowed = self.shadows(Scope::items(items.iter(), None));
                visit::visit_item_mod(self, module);
            }
            self.shadowed = outer;
        }
        fn visit_block(&mut self, block: &'ast syn::Block) {
            let outer = self.shadowed;
            let items = block.stmts.iter().filter_map(|stmt| match stmt {
                syn::Stmt::Item(item) => Some(item),
                _ => None,
            });
            self.shadowed |= self.shadows(Scope::items(items, None));
            visit::visit_block(self, block);
            self.shadowed = outer;
        }
        fn visit_path(&mut self, path: &'ast syn::Path) {
            let mut segments = path.segments.iter();
            self.found |= (!self.shadowed || path.leading_colon.is_some())
                && segments
                    .next()
                    .is_some_and(|s| s.ident.unraw() == self.root)
                && segments
                    .next()
                    .is_some_and(|s| s.ident.unraw() == "primitive");
            visit::visit_path(self, path);
        }
        fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
            self.found |= (!self.shadowed || item.leading_colon.is_some())
                && starts_with(&item.tree, &[&self.root, "primitive"]);
        }
    }
    let mut usage = PrimitiveUse {
        root: alias.to_string(),
        shadowed: false,
        found: false,
    };
    items.iter().any(|item| {
        usage.visit_item(item);
        usage.found
    })
}

struct Prepared {
    catalog: Catalog,
    module: Vec<String>,
    blocks: HashMap<usize, Rc<Scope>>,
    modules: HashMap<usize, Vec<String>>,
    next_module: usize,
}
impl Prepared {
    fn scope<'a>(
        &mut self,
        items: impl Iterator<Item = &'a syn::Item> + Clone,
        block: bool,
    ) -> Rc<Scope> {
        let mut scope = Scope::items(items.clone(), (!block).then_some(self.module.as_slice()));
        if block {
            scope.declaration_block = Some(self.blocks.len());
        }
        if !block && let Some(original) = self.catalog.modules.get(&self.module) {
            scope.no_implicit_prelude = original.no_implicit_prelude;
        }
        for item in items {
            let syn::Item::Mod(module) = item else {
                continue;
            };
            let presence = item_presence(item);
            if presence == Presence::Inactive || module.content.is_none() {
                continue;
            }
            let mut path = self.module.clone();
            // Conditional alternatives must not overwrite an active namesake.
            path.push(if block || presence == Presence::Conditional {
                self.next_module += 1;
                format!("#lexical-{}:{}", self.next_module, module.ident)
            } else {
                module.ident.to_string()
            });
            self.modules.insert(node(module), path.clone());
            fn replace(binding: &mut Binding, path: &[String]) {
                match binding {
                    Binding::Visible(binding, _) => replace(binding, path),
                    Binding::External | Binding::Module(_) => {
                        *binding = Binding::Module(path.to_vec())
                    }
                    _ => {}
                }
            }
            if let Some(binding) = scope.bindings.get_mut(&module.ident.to_string()) {
                replace(binding, &path);
            }
        }
        Rc::new(scope)
    }
}
impl<'ast> Visit<'ast> for Prepared {
    presence_visitors!();
    // Possible implementations need the same lexical module paths as active ones.
    cfg_visitors!(collect);
    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        let Some((_, items)) = &module.content else {
            return;
        };
        let Some(path) = self.modules.get(&node(module)).cloned() else {
            return;
        };
        let outer = std::mem::replace(&mut self.module, path);
        let scope = self.scope(items.iter(), false);
        self.catalog.modules.insert(self.module.clone(), scope);
        visit::visit_item_mod(self, module);
        self.module = outer;
    }
    fn visit_block(&mut self, block: &'ast syn::Block) {
        let scope = self.scope(
            block.stmts.iter().filter_map(|stmt| match stmt {
                syn::Stmt::Item(item) => Some(item),
                _ => None,
            }),
            true,
        );
        self.blocks.insert(node(block), scope);
        visit::visit_block(self, block);
    }
}

// Conditional subtrees contribute possible impls, never declaration errors.
struct ConditionalImpls<'a, 'ast> {
    frame: Frame,
    modules: &'a HashMap<usize, Vec<String>>,
    obligations: &'a mut derive_macros::CopyObligations<'ast>,
}
impl<'ast> Visit<'ast> for ConditionalImpls<'_, 'ast> {
    cfg_visitors!(collect);
    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        let mut frame = self.frame.module(&module.ident.to_string());
        if let Some(path) = self.modules.get(&node(module)) {
            frame.module.clone_from(path);
        }
        let outer = std::mem::replace(&mut self.frame, frame);
        visit::visit_item_mod(self, module);
        self.frame = outer;
    }
    fn visit_block(&mut self, block: &'ast syn::Block) {
        let frame = self.frame.block(block);
        let outer = std::mem::replace(&mut self.frame, frame);
        visit::visit_block(self, block);
        self.frame = outer;
    }
    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let _scope = self.frame.generics(&item.generics).enter();
        self.obligations.conditional_impl(item);
        visit::visit_item_impl(self, item);
    }
}

struct Validator<'a, 'ast> {
    frame: Frame,
    blocks: &'a HashMap<usize, Rc<Scope>>,
    modules: &'a HashMap<usize, Vec<String>>,
    failures: Vec<Failure>,
    obligations: derive_macros::CopyObligations<'ast>,
    impl_error: Option<String>,
}
impl Validator<'_, '_> {
    fn aliases(&mut self, scope: &Scope) {
        let _scope = self.frame.enter();
        for alias in &scope.aliases {
            if let Err(failure @ Failure::Invalid(_)) =
                validate_alias_declaration(&syn::Path::from(alias.clone()), &self.frame)
            {
                self.failures.push(failure);
            }
        }
    }
    fn scoped(&mut self, frame: Frame, visit: impl FnOnce(&mut Self)) {
        let outer = std::mem::replace(&mut self.frame, frame);
        visit(self);
        self.frame = outer;
    }
}
macro_rules! generic_visitor {
    ($method:ident, $ty:ty, $($field:ident).+) => {
        fn $method(&mut self, item: &'ast $ty) {
            let frame = self.frame.generics(&item.$($field).+);
            self.scoped(frame, |visitor| visit::$method(visitor, item));
        }
    };
}
impl<'ast> Visit<'ast> for Validator<'_, 'ast> {
    presence_visitors!();
    cfg_visitors!(validate);
    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        let Some(path) = self.modules.get(&node(module)) else {
            return;
        };
        let frame = Frame {
            catalog: self.frame.catalog.clone(),
            module: path.clone(),
            locals: vec![],
        };
        self.scoped(frame, |visitor| {
            if let Some(scope) = visitor
                .frame
                .catalog
                .modules
                .get(&visitor.frame.module)
                .cloned()
            {
                visitor.aliases(&scope);
            }
            visit::visit_item_mod(visitor, module);
        });
    }
    fn visit_block(&mut self, block: &'ast syn::Block) {
        let Some(scope) = self.blocks.get(&node(block)).cloned() else {
            return;
        };
        let mut frame = self.frame.clone();
        frame.locals.push(scope.clone());
        self.scoped(frame, |visitor| {
            visitor.aliases(&scope);
            visit::visit_block(visitor, block);
        });
    }
    fn visit_item_fn(&mut self, function: &'ast syn::ItemFn) {
        let mut frame = self.frame.clone();
        // A nested item cannot capture enclosing generic parameters; keep their names deferred.
        for scope in &mut frame.locals {
            if scope
                .bindings
                .values()
                .any(|binding| matches!(binding, Binding::Generic))
            {
                let mut masked = scope.as_ref().clone();
                for binding in masked.bindings.values_mut() {
                    if matches!(binding, Binding::Generic) {
                        *binding = Binding::Conditional;
                    }
                }
                *scope = Rc::new(masked);
            }
        }
        frame = frame.generics(&function.sig.generics);
        self.scoped(frame, |visitor| visit::visit_item_fn(visitor, function));
    }
    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        self.scoped(self.frame.generics(&item.generics), |visitor| {
            if visitor.impl_error.is_none() {
                let _scope = visitor.frame.enter();
                visitor.impl_error =
                    derive_macros::validate_copy_clone_impl(item, &mut visitor.obligations).err();
            }
            visit::visit_item_impl(visitor, item);
        });
    }
    generic_visitor!(visit_item_trait, syn::ItemTrait, generics);
    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        self.obligations.declare(
            &self.frame,
            &item.ident,
            &item.generics,
            &item.attrs,
            item.fields.iter(),
        );
        self.scoped(self.frame.generics(&item.generics), |v| {
            visit::visit_item_struct(v, item)
        });
    }
    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        let fields = item
            .variants
            .iter()
            .filter(|v| active(&v.attrs))
            .flat_map(|v| v.fields.iter());
        self.obligations.declare(
            &self.frame,
            &item.ident,
            &item.generics,
            &item.attrs,
            fields,
        );
        self.scoped(self.frame.generics(&item.generics), |v| {
            visit::visit_item_enum(v, item)
        });
    }
    fn visit_item_union(&mut self, item: &'ast syn::ItemUnion) {
        self.obligations.declare(
            &self.frame,
            &item.ident,
            &item.generics,
            &item.attrs,
            item.fields.named.iter(),
        );
        self.scoped(self.frame.generics(&item.generics), |v| {
            visit::visit_item_union(v, item)
        });
    }
    generic_visitor!(visit_item_type, syn::ItemType, generics);
    generic_visitor!(visit_impl_item_fn, syn::ImplItemFn, sig.generics);
    generic_visitor!(visit_trait_item_fn, syn::TraitItemFn, sig.generics);
}

pub(super) fn validate(file: &syn::File, catalog: Rc<Catalog>) -> Result<Vec<Failure>, String> {
    if !active(&file.attrs) || !Frame::root(catalog.clone()).source_is_active() {
        return Ok(vec![]);
    }
    let mut prepared = Prepared {
        catalog: catalog.as_ref().clone(),
        module: vec![],
        blocks: HashMap::new(),
        modules: HashMap::new(),
        next_module: 0,
    };
    let root = prepared.scope(file.items.iter(), false);
    prepared.catalog.modules.insert(vec![], root.clone());
    prepared.visit_file(file);
    let mut validator = Validator {
        frame: Frame::root(Rc::new(prepared.catalog)),
        blocks: &prepared.blocks,
        modules: &prepared.modules,
        failures: vec![],
        obligations: Default::default(),
        impl_error: None,
    };
    validator.aliases(&root);
    validator.visit_file(file);
    if let Some(error) = validator.impl_error {
        return Err(error);
    }
    if validator.frame.at_crate_root() {
        validator.obligations.check()?;
    }
    Ok(validator.failures)
}

#[cfg(test)]
mod tests {
    use super::validate_declarations as validate;
    use super::*;
    fn failures(source: &str) -> Vec<Failure> {
        let file = syn::parse_file(source).unwrap();
        validate(&file, Catalog::new(&file))
    }
    #[test]
    fn unused_alias_declarations_retain_definite_errors_in_all_parsed_bodies() {
        for source in [
            "type A=B;type B=A;fn main()->i64{42}",
            "type A<T>=A<T>;",
            "type Byte=u8;type Byte=u16;",
            "fn unused(){type A=B;type B=A;}",
            "fn outer(){fn unused(){type A=B;type B=A;}}",
            "fn outer(){let closure=||{type A=B;type B=A;};}",
            "fn outer(){let value=unknown({type A=B;type B=A;42});}",
            "const VALUE:i64={type A=B;type B=A;42};",
            "struct Row;impl Row{fn unused(){type A=B;type B=A;}}",
            "trait Row{fn unused(){type A=B;type B=A;}}",
            "mod parent{fn outer(){mod child{type A=B;type B=A;}}}",
            "fn outer(){mod child{type A=self::B;type B=A;}}",
            "fn outer(){mod child{pub type A=u8;pub type A=u16;}type B=child::A;}",
            "fn value(){}type A=(value,);",
            "struct Row<T>{x:T}type A=Row;",
        ] {
            let errors = failures(source);
            assert!(!errors.is_empty(), "{source}");
            assert!(
                errors.iter().all(Failure::is_invalid),
                "{source}: {errors:?}"
            );
        }
    }
    #[test]
    fn alias_scopes_preserve_forward_names_and_lexical_module_identity() {
        for source in [
            "type A=B;type B=u8;",
            "type A=u16;fn outer(){type B=A;type A=u8;}",
            "fn outer(){{type A=u8;}{type A=u16;}}",
            "fn outer(){{mod same{pub type A=u8;}type A=same::A;}{mod same{pub type A=u16;}type A=same::A;}}",
            "type A=u8;fn outer(){type A=u16;mod child{type X=super::A;type Y=self::X;}}",
            "type A=u8;mod parent{type A=u16;fn outer(){mod child{type X=super::A;mod grandchild{type Y=super::X;}}}}",
            "fn value(){}type value=u8;type A=value;",
            "mod parent{pub(super) type A=u8;fn outer(){mod child{type X=super::A;}}}",
            "fn outer(){mod child{type A=u8;}type A=u16;}",
        ] {
            assert!(failures(source).is_empty(), "{source}");
        }
        // Sibling blocks do not share a same-named module's bindings.
        let source = "fn outer(){{mod same{pub type A=u8;}type X=same::A;}{mod same{pub fn A(){}}type X=same::A;}}";
        assert!(!failures(source).is_empty());
    }
    #[test]
    fn alias_validation_defers_cfg_generic_and_opaque_syntax() {
        for source in [
            "#[cfg(any())]type A=A;",
            "#[cfg(feature=\"unknown\")]type A=A;",
            "#[cfg(feature=\"unknown\")]mod child{type A=A;}",
            "#[cfg(feature=\"unknown\")]fn unused(){type A=A;}",
            "fn outer(){#[cfg(any())]fn unused(){type A=A;}}",
            "fn outer(){#[cfg(feature=\"unknown\")]let unused={type A=A;42};}",
            "fn outer(){let unused=#[cfg(any())]{type A=A;42};}",
            "struct Row;impl Row{#[cfg(any())]fn unused(){type A=A;}}",
            "trait Row{#[cfg(feature=\"unknown\")]fn unused(){type A=A;}}",
            "struct Row{#[cfg(any())]field:[u8;{type A=A;1}]}",
            "enum Row{#[cfg(any())]Variant([u8;{type A=A;1}])}",
            "fn outer<T>(){type A=T;fn nested(){type A=T;}}",
            "type A=external::Missing;",
            "opaque!{type A=A;}",
            "fn outer(){opaque!{type A=A;}}",
        ] {
            assert!(failures(source).is_empty(), "{source}");
        }
        assert!(!failures("#[cfg(feature=\"unknown\")]type T=T;type A=A;").is_empty());
    }
    #[test]
    fn generic_parameter_cfg_never_invents_arity_or_duplicate_errors() {
        for source in [
            "struct Row<#[cfg(any())] T>{}type Alias=Row;",
            "fn f<#[cfg(any())] T,T>(){type A=T;}",
            "type T=u8;fn f<#[cfg(any())] T>(){type A=T;}",
            "struct Row<#[cfg(feature=\"unknown\")] T>{}type Alias=Row;",
            "fn f<#[cfg(feature=\"unknown\")] T,T>(){type A=T;}",
        ] {
            assert!(failures(source).is_empty(), "{source}");
        }
        for source in [
            "struct Row<T>{}type Alias=Row;",
            "fn f<T,T>(){type A=T;}",
            "fn f<T,#[cfg(feature=\"unknown\")] T,T>(){type A=T;}",
        ] {
            assert!(!failures(source).is_empty(), "{source}");
        }
    }
    #[test]
    fn source_catalog_retains_conditional_ancestors_and_file_inner_cfg() {
        let file = syn::parse_file("type A=A;").unwrap();
        for presence in [Presence::Conditional, Presence::Inactive] {
            let catalog = Catalog::module_source_with_presence(&file, presence);
            assert!(!Frame::root(catalog.clone()).source_is_active());
            assert!(validate(&file, catalog).is_empty());
        }
        let catalog = Catalog::module_source_with_presence(&file, Presence::Active);
        assert!(Frame::root(catalog.clone()).source_is_active());
        assert!(!validate(&file, catalog).is_empty());
        for source in [
            "#![cfg(any())]type A=A;",
            "#![cfg(feature=\"unknown\")]type A=A;",
        ] {
            let file = syn::parse_file(source).unwrap();
            let catalog = Catalog::module_source(&file);
            assert!(!Frame::root(catalog.clone()).source_is_active());
            assert!(validate(&file, catalog).is_empty());
        }
        let file = syn::parse_file("#![cfg(all())]type A=A;").unwrap();
        assert!(!validate(&file, Catalog::new(&file)).is_empty());
        let file = syn::parse_file("#[cfg(feature=\"unknown\")]mod child{type A=A;}").unwrap();
        let frame = Frame::root(Catalog::new(&file));
        assert!(frame.source_is_active());
        assert!(!frame.module("child").source_is_active());
        assert!(!frame.module("missing").source_is_active());
    }
    #[test]
    fn alias_validation_respects_external_catalog_root_ownership() {
        let file = syn::parse_file("type A=crate::Unknown;type B=B;").unwrap();
        let catalog = Catalog::module_source(&file);
        let errors = validate(&file, catalog);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].is_invalid());
        let file = syn::parse_file("type A=crate::Unknown;type B=self::A;").unwrap();
        assert!(validate(&file, Catalog::module_source(&file)).is_empty());
    }
}
