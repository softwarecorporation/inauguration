//! Resolve `?` at its evaluation point before private source signatures are discarded.
use super::*;
use crate::core_ir::{rust_options, rust_references, type_proofs::ResolutionFailure};

#[derive(Clone, PartialEq)]
enum Carrier {
    // A constructor can be known to be Some/None before its payload is inferred.
    Owned(Option<Typ>),
    Borrowed(Typ),
    StoredResult(Typ, Typ),
    ResultCall(Typ),
    Text,
    Other,
}

impl Carrier {
    fn from_type(typ: &Typ) -> Self {
        if crate::core_ir::string_view(typ) {
            return Self::Text;
        }
        let Typ::Named(name) = typ else {
            return Self::Other;
        };
        if let Some(payload) = rust_options::payload(name) {
            Self::Owned(Some(payload))
        } else if let Some((success, error)) = stored_results::payloads(typ) {
            Self::StoredResult(success, error)
        } else if let Some(reference) = rust_references::decode(name)
            && let Typ::Named(owner) = reference.referent
            && let Some(payload) = rust_options::payload(&owner)
        {
            Self::Borrowed(payload)
        } else {
            Self::Other
        }
    }

    // Result<Option<T>, E> can have the same runtime carrier as Option<T>.
    fn source(source: &Typ, runtime: &Typ) -> Self {
        let carrier = Self::from_type(runtime);
        if carrier != Self::Other && collections::storage(source).as_ref() == Some(runtime) {
            carrier
        } else {
            Self::Other
        }
    }
}

type Locals = HashMap<String, Carrier>;

fn pattern_scope(locals: &Locals, pattern: &str) -> Locals {
    let mut names = HashSet::new();
    crate::core_bindings::reserve_pattern(pattern, &mut names);
    let mut scope = locals.clone();
    scope.extend(names.into_iter().map(|name| (name, Carrier::Other)));
    scope
}

pub(super) fn lower(
    decls: &mut [Decl],
    checked_callers: &mut HashMap<String, usize>,
    captured: &HashSet<String>,
) {
    let fallible: Vec<_> = decls
        .iter()
        .enumerate()
        .filter_map(|(index, decl)| {
            let Decl::Function { body, .. } = decl else {
                return None;
            };
            crate::core_effects::scan_body(body, &mut HashSet::new(), false).then_some(index)
        })
        .collect();
    if fallible.is_empty() {
        return;
    }
    let signatures: HashMap<_, _> = decls
        .iter()
        .filter_map(|decl| {
            let Decl::Function {
                name,
                body,
                type_params,
                ret,
                ..
            } = decl
            else {
                return None;
            };
            let signature = source_signature(body)?;
            if !type_params.is_empty() || !signature.ordinary_rust_form() {
                return None;
            }
            let result = if let Some((_, error)) = source_result(&signature.result)
                && let Some(error) = collections::storage(&error)
            {
                Carrier::ResultCall(error)
            } else {
                Carrier::source(&signature.result, ret)
            };
            Some((name.clone(), (result, signature.parameters)))
        })
        .collect();
    for index in fallible {
        let Decl::Function {
            name, params, body, ..
        } = &mut decls[index]
        else {
            continue;
        };
        let Some((result, sources)) = signatures.get(name) else {
            continue;
        };
        let mut locals: HashMap<_, _> = params
            .iter()
            .zip(sources)
            .map(|((name, runtime), typ)| (name.clone(), Carrier::source(typ, runtime)))
            .collect();
        Lowering {
            signatures: &signatures,
            receiver_fields: HashMap::new(),
            shared_fields: HashMap::new(),
            returns_option: matches!(result, Carrier::Owned(_)),
            result_error: match result {
                Carrier::ResultCall(error) => Some(error),
                _ => None,
            },
            captured: captured.contains(name),
            propagated: checked_callers.get_mut(name),
        }
        .statements(body, &mut locals);
    }
}

// Methods have no function-item signature. Resolve their receiver fields in
// the declaring module, while aliases and standard type owners are in scope.
pub(super) fn lower_method(file: &syn::File, implementation: &syn::ItemImpl, decl: &mut Decl) {
    let Decl::Function {
        name,
        params,
        ret,
        body,
        type_params,
    } = decl
    else {
        return;
    };
    if !type_params.is_empty()
        || implementation.trait_.is_some()
        || !matches!(Carrier::from_type(ret), Carrier::Owned(_))
        || !crate::core_effects::scan_body(body, &mut HashSet::new(), false)
    {
        return;
    }
    let Some(method) = implementation.items.iter().find_map(|item| match item {
        syn::ImplItem::Fn(method)
            if impl_method_symbol(implementation, &method.sig.ident) == *name
                && type_aliases::attrs_presence(&method.attrs)
                    == type_aliases::Presence::Active =>
        {
            Some(method)
        }
        _ => None,
    }) else {
        return;
    };
    let syn::ReturnType::Type(_, output) = &method.sig.output else {
        return;
    };
    if method.sig.asyncness.is_some()
        || !type_aliases::source_signature_type(output)
            .is_ok_and(|source| matches!(Carrier::source(&source, ret), Carrier::Owned(_)))
    {
        return;
    }
    let mut locals = Locals::new();
    for ((name, runtime), input) in params.iter().zip(&method.sig.inputs) {
        if let syn::FnArg::Typed(arg) = input
            && let Ok(source) = type_aliases::source_signature_type(&arg.ty)
        {
            locals.insert(name.clone(), Carrier::source(&source, runtime));
        }
    }
    let mut receiver_fields = HashMap::new();
    let mut shared_fields = HashMap::new();
    if let Some(receiver) = method.sig.receiver()
        && let syn::Type::Path(path) = implementation.self_ty.as_ref()
        && let Some(owner) = path.path.get_ident()
        && let Some(record) = file.items.iter().find_map(|item| match item {
            syn::Item::Struct(record)
                if record.ident == *owner
                    && type_aliases::item_presence(item) == type_aliases::Presence::Active =>
            {
                Some(record)
            }
            _ => None,
        })
    {
        // A by-value trait method is considered before the inherent method's
        // autoref. Leave competing implementations to ordinary dot lookup.
        let shared = receiver.reference.is_some()
            && receiver.mutability.is_none()
            && !file.items.iter().any(|item| {
                matches!(item, syn::Item::Impl(i) if i.trait_.is_some()
                    && i.items.iter().any(|member| matches!(member, syn::ImplItem::Fn(f)
                        if f.sig.ident == "as_ref" && f.sig.receiver().is_some_and(|r| r.reference.is_none()))))
            });
        for field in &record.fields {
            if let Some(ident) = &field.ident
                && type_aliases::attrs_presence(&field.attrs) == type_aliases::Presence::Active
                && let Ok(source) = type_aliases::source_signature_type(&field.ty)
                && let Carrier::Owned(Some(payload)) =
                    Carrier::source(&source, &rust_struct_field_type(&field.ty))
            {
                if shared {
                    shared_fields.insert(ident.to_string(), payload.clone());
                }
                let copy = matches!(&payload, Typ::Int | Typ::Bool)
                    || matches!(&payload, Typ::Named(name) if crate::core_ir::rust_integer_type_name(name).is_some());
                if receiver.reference.is_none() || copy {
                    receiver_fields.insert(ident.to_string(), payload);
                }
            }
        }
    }
    Lowering {
        signatures: &HashMap::new(),
        receiver_fields,
        shared_fields,
        returns_option: true,
        result_error: None,
        captured: false,
        propagated: None,
    }
    .statements(body, &mut locals);
}

struct Lowering<'a> {
    signatures: &'a HashMap<String, (Carrier, Vec<Typ>)>,
    receiver_fields: HashMap<String, Typ>,
    shared_fields: HashMap<String, Typ>,
    returns_option: bool,
    result_error: Option<&'a Typ>,
    captured: bool,
    propagated: Option<&'a mut usize>,
}

impl Lowering<'_> {
    fn expression(&mut self, expr: &mut Expr, locals: &Locals) -> Carrier {
        if let Expr::Call { callee, args } = expr
            && let Expr::Ident(name) = callee.as_ref()
            && let Some(
                method @ ("strip_prefix" | "strip_suffix" | "split_once" | "rsplit_once" | "trim"),
            ) = crate::core_ir::receiver_name(name)
                .or_else(|| name.strip_prefix(crate::core_ir::RUST_CHAR_PATTERN))
            && let [receiver, rest @ ..] = args.as_mut_slice()
        {
            let owner = self.expression(receiver, locals);
            for arg in rest {
                self.expression(arg, locals);
            }
            // Method spelling alone is not proof of an Option result.
            // The typed method resolver checks the pattern and the arity.
            return match (owner, method) {
                (Carrier::Text, "trim") => Carrier::Text,
                (Carrier::Text, "split_once" | "rsplit_once") => {
                    Carrier::Owned(Some(rust_options::split_pair()))
                }
                (Carrier::Text, _) => Carrier::Owned(Some(rust_references::shared_str())),
                _ => Carrier::Other,
            };
        }
        match expr {
            Expr::Ident(name) => return locals.get(name).cloned().unwrap_or(Carrier::Other),
            Expr::Unary { op, expr }
                if op == rust_references::SHARED_VALUE
                    && matches!(expr.as_ref(), Expr::StringLit(_)) =>
            {
                return Carrier::Text;
            }
            Expr::Field { base, name } if matches!(base.as_ref(), Expr::Ident(id) if id == "self") =>
            {
                return self
                    .receiver_fields
                    .get(name)
                    .map_or(Carrier::Other, |payload| {
                        Carrier::Owned(Some(payload.clone()))
                    });
            }
            Expr::Block { body, result } => {
                let mut scope = locals.clone();
                self.statements(body, &mut scope);
                return result
                    .as_mut()
                    .map_or(Carrier::Other, |tail| self.expression(tail, &scope));
            }
            Expr::Conditional {
                cond,
                then_expr,
                else_expr,
            } => {
                self.expression(cond, locals);
                let left = self.expression(then_expr, locals);
                let right = self.expression(else_expr, locals);
                return match (left, right) {
                    (a, b) if a == b => a,
                    (Carrier::Owned(_), Carrier::Owned(_)) => Carrier::Owned(None),
                    _ => Carrier::Other,
                };
            }
            Expr::MatchValue { scrutinee, arms } => {
                self.expression(scrutinee, locals);
                for arm in arms {
                    let scope = pattern_scope(locals, &arm.pattern);
                    if let Some(guard) = &mut arm.guard {
                        self.expression(guard, &scope);
                    }
                    self.expression(&mut arm.value, &scope);
                }
                return Carrier::Other;
            }
            Expr::Unary { op, expr } if op == "*" => {
                // The typed resolver still has to prove that the payload is Copy.
                return match self.expression(expr, locals) {
                    Carrier::Borrowed(payload) => Carrier::Owned(Some(payload)),
                    _ => Carrier::Other,
                };
            }
            // A closure's return target is independent of the enclosing function.
            Expr::Closure { .. } => return Carrier::Other,
            _ => {}
        }
        crate::core_ir::for_each_expr_child_mut(expr, &mut |child| {
            self.expression(child, locals);
        });
        if let Expr::StructInit { name, .. } = expr
            && collections::result_fields(name).is_some()
        {
            return Carrier::from_type(&Typ::Named(name.clone()));
        }
        if let Expr::Call { callee, .. } = expr
            && let Expr::Ident(name) = callee.as_ref()
        {
            if matches!(name.as_str(), rust_options::SOME | rust_options::NONE)
                || integer_try::produces_option(name)
            {
                return Carrier::Owned(None);
            }
            if !locals.contains_key(name)
                && let Some((carrier, _)) = self.signatures.get(name)
            {
                return carrier.clone();
            }
        }
        Carrier::Other
    }

    fn statements(&mut self, body: &mut Vec<Stmt>, locals: &mut Locals) {
        let mut statements = std::mem::take(body).into_iter().peekable();
        while let Some(mut stmt) = statements.next() {
            match &mut stmt {
                Stmt::Let(_, _, value) | Stmt::Expr(value) => {
                    let mut carrier = self.expression(value, locals);
                    if matches!(statements.peek(), Some(Stmt::Propagate))
                        && let Carrier::StoredResult(success, error) = &carrier
                    {
                        statements.next();
                        if self.result_error == Some(error) {
                            let temp = format!("#result-try-{}", body.len());
                            let field = |name: &str| Expr::Field {
                                base: Box::new(Expr::Ident(temp.clone())),
                                name: name.into(),
                            };
                            body.push(Stmt::Let(
                                temp.clone(),
                                None,
                                std::mem::replace(value, field("_1")),
                            ));
                            body.push(Stmt::If {
                                cond: Expr::Unary {
                                    op: "!".into(),
                                    expr: Box::new(field("_0")),
                                },
                                then_body: vec![Stmt::Throw(field("_2"))],
                                else_body: vec![],
                            });
                            carrier = Carrier::from_type(success);
                        } else {
                            body.push(Stmt::Expr(Expr::Ident(
                                ResolutionFailure::Unsupported(
                                    "stored Result ? requires the same owned error type".into(),
                                )
                                .symbol(),
                            )));
                            carrier = Carrier::Other;
                        }
                    } else if matches!(statements.peek(), Some(Stmt::Propagate))
                        && (matches!(carrier, Carrier::Owned(_)) || self.returns_option)
                    {
                        statements.next();
                        // Only a stable shared place can be projected twice.
                        // Test its tag before taking the payload's address.
                        let mut view = None;
                        if let Expr::Call { callee, args } = value
                            && matches!(callee.as_ref(), Expr::Ident(id) if crate::core_ir::receiver_name(id) == Some("as_ref"))
                            && let [place @ Expr::Field { base, name }] = args.as_slice()
                            && matches!(base.as_ref(), Expr::Ident(id) if id == "self")
                            && let Some(payload) = self.shared_fields.get(name)
                        {
                            view = Some(place.clone());
                            carrier = Carrier::Owned(rust_references::value_type(
                                rust_references::SHARED_VALUE,
                                payload.clone(),
                            ));
                        }
                        if let Carrier::Owned(payload) = carrier
                            && self.returns_option
                        {
                            if let Some(count) = self.propagated.as_deref_mut() {
                                *count += 1;
                            }
                            let temp = format!("#option-try-{}", body.len());
                            let field = |name: &str| Expr::Field {
                                base: Box::new(
                                    view.clone().unwrap_or_else(|| Expr::Ident(temp.clone())),
                                ),
                                name: name.into(),
                            };
                            if view.is_some() {
                                *value = Expr::Unary {
                                    op: rust_references::SHARED_VALUE.into(),
                                    expr: Box::new(Expr::Call {
                                        callee: Box::new(Expr::Ident(
                                            crate::core_ir::BORROW.into(),
                                        )),
                                        args: vec![field("value")],
                                    }),
                                };
                            } else {
                                body.push(Stmt::Let(
                                    temp.clone(),
                                    None,
                                    std::mem::replace(value, field("value")),
                                ));
                            }
                            body.push(Stmt::If {
                                cond: Expr::Unary {
                                    op: "!".into(),
                                    expr: Box::new(field("tag")),
                                },
                                then_body: vec![Stmt::Return(Some(Expr::Call {
                                    callee: Box::new(Expr::Ident(rust_options::NONE.into())),
                                    args: vec![],
                                }))],
                                else_body: vec![],
                            });
                            carrier = payload.as_ref().map_or(Carrier::Other, Carrier::from_type);
                        } else {
                            body.push(Stmt::Expr(Expr::Ident(
                                ResolutionFailure::Unsupported(
                                    "Option ? requires an owned Option operand and Option return"
                                        .into(),
                                )
                                .symbol(),
                            )));
                            carrier = Carrier::Other;
                        }
                    }
                    if let Stmt::Let(local, _, _) = &stmt {
                        locals.insert(local.clone(), carrier);
                    }
                }
                Stmt::Declare(name, typ) => {
                    // Only the checked Result conversion guarantees this is
                    // an Option, rather than an erased Result<Option<T>, E>.
                    let carrier = if name == OK_OPTION {
                        Carrier::from_type(typ)
                    } else {
                        Carrier::Other
                    };
                    locals.insert(name.clone(), carrier);
                }
                Stmt::Throw(value) if self.captured && self.result_error.is_some() => {
                    // Check E before it reaches the untyped Core error slot.
                    self.expression(value, locals);
                    let name = "#rust-error-payload";
                    let input = std::mem::replace(value, Expr::UnitLit);
                    *value = Expr::Block {
                        body: vec![Stmt::Let(name.into(), self.result_error.cloned(), input)],
                        result: Some(Box::new(Expr::Ident(name.into()))),
                    };
                }
                Stmt::Assign(_, value) | Stmt::Return(Some(value)) | Stmt::Throw(value) => {
                    self.expression(value, locals);
                }
                Stmt::FieldAssign { base, value, .. } | Stmt::IndexAssign { base, value, .. } => {
                    self.expression(value, locals);
                    self.expression(base, locals);
                    if let Stmt::IndexAssign { index, .. } = &mut stmt {
                        self.expression(index, locals);
                    }
                }
                Stmt::If {
                    cond,
                    then_body,
                    else_body,
                } => {
                    self.expression(cond, locals);
                    self.statements(then_body, &mut locals.clone());
                    self.statements(else_body, &mut locals.clone());
                }
                Stmt::Loop { kind, cond, body } => {
                    if let Some(cond) = cond {
                        self.expression(cond, locals);
                    }
                    let mut scope = locals.clone();
                    if let LoopKind::For { binding } = kind {
                        scope.insert(binding.clone(), Carrier::Other);
                    }
                    self.statements(body, &mut scope);
                }
                Stmt::Match { scrutinee, arms } => {
                    self.expression(scrutinee, locals);
                    for arm in arms {
                        let mut scope = pattern_scope(locals, &arm.pattern);
                        if let Some(guard) = &mut arm.guard {
                            self.expression(guard, &scope);
                        }
                        self.statements(&mut arm.body, &mut scope);
                    }
                }
                Stmt::Try { body, catches } => {
                    self.statements(body, &mut locals.clone());
                    for catch in catches {
                        self.statements(
                            &mut catch.body,
                            &mut pattern_scope(locals, &catch.pattern),
                        );
                    }
                }
                Stmt::Propagate | Stmt::Return(None) | Stmt::Break | Stmt::Continue => {}
            }
            body.push(stmt);
        }
    }
}
