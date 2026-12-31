//! Rust assignment produces Unit; tuple assignees stage all values before stores.
use super::*;
use syn::{ext::IdentExt, visit::Visit};

fn ungroup(mut expr: &syn::Expr) -> &syn::Expr {
    loop {
        expr = match expr {
            syn::Expr::Paren(value) => &value.expr,
            syn::Expr::Group(value) => &value.expr,
            _ => return expr,
        };
    }
}

enum Bytes<'a> {
    LittleEndian(&'a syn::Expr),
    Literal(&'a syn::LitByteStr),
}

fn indexed_local(expr: &syn::Expr) -> Option<(&syn::Ident, &syn::Expr)> {
    let syn::Expr::Index(index) = ungroup(expr) else {
        return None;
    };
    let syn::Expr::Path(base) = ungroup(&index.expr) else {
        return None;
    };
    if base.qself.is_some() {
        return None;
    }
    Some((base.path.get_ident()?, ungroup(&index.index)))
}

fn byte_offset(expr: &syn::Expr) -> Option<i64> {
    let syn::Expr::Lit(syn::ExprLit {
        lit: syn::Lit::Int(lit),
        ..
    }) = ungroup(expr)
    else {
        return None;
    };
    if !matches!(lit.suffix(), "" | "usize") {
        return None;
    }
    lit.base10_parse::<u32>().ok().map(i64::from)
}

fn little_endian_word(expr: &syn::Expr) -> Option<&syn::Expr> {
    let syn::Expr::Reference(source) = ungroup(expr) else {
        return None;
    };
    let syn::Expr::MethodCall(bytes) = ungroup(&source.expr) else {
        return None;
    };
    (source.mutability.is_none()
        && bytes.method == "to_le_bytes"
        && bytes.turbofish.is_none()
        && bytes.args.is_empty())
    .then_some(&bytes.receiver)
}

// Reading the same simple bound twice cannot change the copy length.
fn prefix_copy(call: &syn::ExprMethodCall) -> Option<(&syn::Ident, &syn::Ident, &syn::Ident)> {
    fn prefix(expr: &syn::Expr) -> Option<(&syn::Ident, &syn::Ident)> {
        let (base, syn::Expr::Range(range)) = indexed_local(expr)? else {
            return None;
        };
        let syn::Expr::Path(end) = ungroup(range.end.as_deref()?) else {
            return None;
        };
        if range.start.is_some() || !matches!(range.limits, syn::RangeLimits::HalfOpen(_)) {
            return None;
        }
        Some((base, end.path.get_ident()?))
    }
    if call.method != "copy_from_slice" || call.turbofish.is_some() || call.args.len() != 1 {
        return None;
    }
    let syn::Expr::Reference(input) = ungroup(&call.args[0]) else {
        return None;
    };
    let (dst, end) = prefix(&call.receiver)?;
    let (src, limit) = prefix(&input.expr)?;
    (input.mutability.is_none() && end == limit).then_some((dst, end, src))
}

fn byte_copy_parts(call: &syn::ExprMethodCall) -> Option<(&syn::Ident, i64, i64, Bytes<'_>)> {
    if call.method != "copy_from_slice" || call.turbofish.is_some() || call.args.len() != 1 {
        return None;
    }
    let (base, syn::Expr::Range(range)) = indexed_local(&call.receiver)? else {
        return None;
    };
    if !matches!(range.limits, syn::RangeLimits::HalfOpen(_)) {
        return None;
    }
    let source = match ungroup(call.args.first()?) {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::ByteStr(lit),
            ..
        }) if lit.suffix().is_empty() => Bytes::Literal(lit),
        input => Bytes::LittleEndian(little_endian_word(input)?),
    };
    Some((
        base,
        byte_offset(range.start.as_deref()?)?,
        byte_offset(range.end.as_deref()?)?,
        source,
    ))
}

fn copy_destination(call: &syn::ExprMethodCall) -> Option<&syn::Ident> {
    byte_copy_parts(call)
        .map(|parts| parts.0)
        .or_else(|| prefix_copy(call).map(|parts| parts.0))
}

struct Uses {
    name: syn::Ident,
    count: usize,
    stores: usize,
    opaque: bool,
}
impl<'ast> Visit<'ast> for Uses {
    fn visit_ident(&mut self, ident: &'ast syn::Ident) {
        self.count += usize::from(ident.unraw() == self.name);
    }
    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if copy_destination(call).is_some_and(|base| base.unraw() == self.name) {
            self.stores += 1;
        }
        syn::visit::visit_expr_method_call(self, call);
    }
    fn visit_expr_assign(&mut self, assign: &'ast syn::ExprAssign) {
        if indexed_local(&assign.left).is_some_and(|(base, _)| base.unraw() == self.name) {
            self.stores += 1;
        }
        syn::visit::visit_expr_assign(self, assign);
    }
    fn visit_macro(&mut self, _: &'ast syn::Macro) {
        self.opaque = true;
    }
    fn visit_attribute(&mut self, _: &'ast syn::Attribute) {
        self.opaque = true;
    }
}

/// A direct field in an exclusive method already has an addressable header.
/// Reject any other use of self that could hold a loan across this write.
fn writable_field(
    place: &syn::Expr,
    call: &syn::ExprMethodCall,
    prefix: &[syn::Stmt],
    types: &HashMap<String, String>,
) -> bool {
    let syn::Expr::Field(field) = ungroup(place) else {
        return false;
    };
    let syn::Expr::Path(base) = ungroup(&field.base) else {
        return false;
    };
    if BLOCK_DEPTH.get() != 1
        || !types.contains_key("#rust-mut-self")
        || !base.path.is_ident("self")
    {
        return false;
    }
    let mut uses = Uses {
        name: base.path.segments[0].ident.clone(),
        count: 0,
        stores: 0,
        opaque: false,
    };
    uses.visit_expr_method_call(call);
    for stmt in prefix {
        uses.visit_stmt(stmt);
    }
    !uses.opaque && uses.count == 1
}

/// Core lets do not retain `mut`. Only pass the proof through statements
/// that cannot rebind the destination or keep a borrow alive.
fn writable_array(
    call: &syn::ExprMethodCall,
    prefix: &[syn::Stmt],
    types: &HashMap<String, String>,
) -> Option<String> {
    let name = copy_destination(call)?;
    let depth = BLOCK_DEPTH.get();
    let mut writable = types.contains_key(&format!("#rust-array:{depth}:{name}"));
    if depth != 1 && !writable {
        return None;
    }
    let mut uses = Uses {
        name: name.unraw(),
        count: 0,
        stores: 0,
        opaque: false,
    };
    uses.visit_expr_method_call(call);
    if uses.opaque || uses.count != 1 {
        return None;
    }
    // A conditional word binding even before the array could change the width.
    for stmt in prefix {
        uses.count = 0;
        uses.stores = 0;
        uses.visit_stmt(stmt);
        if uses.opaque {
            return None;
        }
        match (uses.count, stmt) {
            (count, _) if count == uses.stores => {}
            (1, syn::Stmt::Local(local)) => {
                // The only use is a byte read. No arm can bind the place by
                // reference or mention it again, even on a cold path.
                if let Some(init) = &local.init
                    && init.diverge.is_none()
                    && let syn::Expr::Match(choice) = ungroup(&init.expr)
                    && let Some((base, index)) = indexed_local(&choice.expr)
                    && base.unraw() == uses.name
                    && byte_offset(index).is_some()
                    && choice.arms.iter().all(|arm| match &arm.pat {
                        syn::Pat::Wild(_) => true,
                        syn::Pat::Lit(pat) => matches!(&pat.lit, syn::Lit::Int(n)
                            if matches!(n.suffix(), "" | "u8") && n.base10_parse::<u8>().is_ok()),
                        _ => false,
                    })
                {
                    continue;
                }
                let pat = match &local.pat {
                    syn::Pat::Type(typed) => &*typed.pat,
                    pat => pat,
                };
                writable = matches!(pat, syn::Pat::Ident(binding) if binding.ident == *name
                    && binding.mutability.is_some() && binding.by_ref.is_none() && binding.subpat.is_none())
                    && local.init.as_ref().is_some_and(|init| {
                        init.diverge.is_none()
                            && matches!(
                                ungroup(&init.expr),
                                syn::Expr::Repeat(_) | syn::Expr::Array(_)
                            )
                    });
            }
            _ => writable = false,
        }
    }
    writable.then(|| name.to_string())
}

/// A branch's own prefix omits the parent statements. Check them before
/// entering an ordinary if with a condition that introduces no bindings.
pub(super) fn branch_places(
    branch: &syn::ExprIf,
    prefix: &[syn::Stmt],
    types: &HashMap<String, String>,
) -> Option<HashMap<String, String>> {
    if !branch.attrs.is_empty()
        || !matches!(
            ungroup(&branch.cond),
            syn::Expr::Path(_) | syn::Expr::Lit(_)
        )
    {
        return None;
    }
    let otherwise = match &branch.else_branch {
        Some((_, other)) => match other.as_ref() {
            syn::Expr::Block(block) if block.attrs.is_empty() => block.block.stmts.as_slice(),
            _ => return None,
        },
        None => &[],
    };
    let mut inner = None;
    for stmt in branch.then_branch.stmts.iter().chain(otherwise) {
        if let syn::Stmt::Expr(syn::Expr::MethodCall(call), Some(_)) = stmt
            && let Some(name) = writable_array(call, prefix, types)
        {
            let key = format!("#rust-array:{}:{name}", BLOCK_DEPTH.get() + 1);
            inner
                .get_or_insert_with(|| types.clone())
                .insert(key, String::new());
        }
    }
    inner
}

pub(super) fn byte_copy(
    call: &syn::ExprMethodCall,
    prefix: &[syn::Stmt],
    types: &mut HashMap<String, String>,
) -> Option<Expr> {
    if call.turbofish.is_some() || call.args.len() != 1 {
        return None;
    }
    if call.method == "copy_from_slice"
        && let syn::Expr::Index(index) = ungroup(&call.receiver)
        && let syn::Expr::Range(range) = ungroup(&index.index)
        && matches!(range.limits, syn::RangeLimits::HalfOpen(_))
        && let syn::Expr::Reference(source) = ungroup(&call.args[0])
        && source.mutability.is_none()
        && (matches!(ungroup(&source.expr), syn::Expr::Path(_))
            || little_endian_word(&call.args[0]).is_some_and(|word| {
                matches!(ungroup(word), syn::Expr::Path(_) | syn::Expr::Lit(_))
            }))
        && writable_field(&index.expr, call, prefix, types)
    {
        return Some(Expr::Call {
            callee: Box::new(Expr::Ident(crate::core_ir::rust_arrays::PATCH_BYTES.into())),
            args: vec![
                lower_expr_with_types(&index.expr, types),
                lower_expr_with_types(range.start.as_deref()?, types),
                lower_expr_with_types(range.end.as_deref()?, types),
                lower_expr_with_types(&source.expr, types),
            ],
        });
    }
    if call.method == "extend_from_slice" {
        use crate::core_ir::rust_arrays::{EXTEND_LE_BYTES, EXTEND_SLICE, EXTEND_UTF8};
        let (operation, source) = if let Some(word) = little_endian_word(&call.args[0]) {
            (EXTEND_LE_BYTES, word)
        } else if let syn::Expr::MethodCall(bytes) = ungroup(&call.args[0])
            && bytes.method == "as_bytes"
            && bytes.args.is_empty()
            && bytes.turbofish.is_none()
            && bytes.attrs.is_empty()
            && matches!(ungroup(&bytes.receiver), syn::Expr::Path(path) if path.qself.is_none() && path.path.get_ident().is_some())
        {
            (EXTEND_UTF8, bytes.receiver.as_ref())
        } else if matches!(ungroup(&call.args[0]), syn::Expr::Path(_)) {
            (EXTEND_SLICE, &call.args[0])
        } else {
            return None;
        };
        let destination = match ungroup(&call.receiver) {
            syn::Expr::Path(place) if operation != EXTEND_SLICE && place.qself.is_none() => {
                Expr::Ident(place.path.get_ident()?.to_string())
            }
            place if writable_field(place, call, prefix, types) => {
                lower_expr_with_types(&call.receiver, types)
            }
            _ => return None,
        };
        return Some(Expr::Call {
            callee: Box::new(Expr::Ident(operation.into())),
            args: vec![destination, lower_expr_with_types(source, types)],
        });
    }
    let name = writable_array(call, prefix, types)?;
    if let Some((_, end, src)) = prefix_copy(call) {
        return Some(Expr::Call {
            callee: Box::new(Expr::Ident(crate::core_ir::rust_arrays::PATCH_BYTES.into())),
            args: vec![
                Expr::Ident(name),
                Expr::IntLit(0),
                Expr::Ident(end.to_string()),
                Expr::Ident(src.to_string()),
            ],
        });
    }
    let (_, lo, hi, source) = byte_copy_parts(call)?;
    use crate::core_ir::rust_arrays::{COPY_BYTE_STRING, COPY_LE_BYTES};
    let (operation, value) = match source {
        Bytes::LittleEndian(word) => (COPY_LE_BYTES, lower_expr_with_types(word, types)),
        Bytes::Literal(bytes) => (
            COPY_BYTE_STRING,
            Expr::ArrayLit(
                bytes
                    .value()
                    .into_iter()
                    .map(|b| Expr::IntLit(i64::from(b)))
                    .collect(),
            ),
        ),
    };
    Some(Expr::Call {
        callee: Box::new(Expr::Ident(operation.into())),
        args: vec![Expr::Ident(name), Expr::IntLit(lo), Expr::IntLit(hi), value],
    })
}

fn field_name(field: &syn::Member) -> String {
    match field {
        syn::Member::Unnamed(index) => format!("_{}", index.index),
        syn::Member::Named(name) => name.to_string(),
    }
}

fn unsupported(compound: bool) -> Stmt {
    Stmt::Expr(Expr::Call {
        callee: Box::new(Expr::Ident(
            if compound {
                crate::core_ir::RUST_COMPOUND_ASSIGNMENT_TARGET
            } else {
                crate::core_ir::RUST_ASSIGNMENT_TARGET
            }
            .into(),
        )),
        args: Vec::new(),
    })
}

fn pure_field_base(expr: &syn::Expr) -> bool {
    match ungroup(expr) {
        syn::Expr::Path(_) => true,
        syn::Expr::Field(field) => pure_field_base(&field.base),
        _ => false,
    }
}

fn store_local(name: String, value: Expr, types: &mut HashMap<String, String>) -> Stmt {
    if let Some(mode) = types.get_mut(&format!("{LENGTH_LOCAL}{name}")) {
        if mode.is_empty() || mode == SCALAR_VECTOR_PARAM {
            return Stmt::Expr(Expr::Ident(
                crate::core_ir::type_proofs::ResolutionFailure::Invalid(format!(
                    "cannot assign to immutable binding `{name}`"
                ))
                .symbol(),
            ));
        }
        if mode == "late" {
            mode.clear();
        }
    }
    Stmt::Assign(name, value)
}

fn immutable_vector_store(target: &syn::Expr, types: &HashMap<String, String>) -> Option<Stmt> {
    let mut place = ungroup(target);
    while let syn::Expr::Field(field) = place {
        place = ungroup(&field.base);
    }
    let (name, _) = indexed_local(place)?;
    if types.get(&name.to_string())?.as_str() != "Vec"
        || !types.get(&format!("{LENGTH_LOCAL}{name}"))?.is_empty()
    {
        return None;
    }
    Some(Stmt::Expr(Expr::Ident(
        crate::core_ir::type_proofs::ResolutionFailure::Invalid(format!(
            "cannot mutate immutable vector `{name}`"
        ))
        .symbol(),
    )))
}

fn store(target: &syn::Expr, value: Expr, types: &mut HashMap<String, String>) -> Option<Stmt> {
    if let Some(failure) = immutable_vector_store(target, types) {
        return Some(failure);
    }
    match ungroup(target) {
        syn::Expr::Path(path) => assign_lhs_name(&syn::Expr::Path(path.clone()))
            .map(|name| store_local(name, value, types)),
        // Keep the RHS (including any `?`) until the binding and its storage
        // are known. Unproved destinations retain the refusal marker.
        syn::Expr::Unary(deref) if matches!(deref.op, syn::UnOp::Deref(_)) => {
            let syn::Expr::Path(path) = ungroup(&deref.expr) else {
                return None;
            };
            let name = path.path.get_ident().filter(|_| path.qself.is_none())?;
            Some(Stmt::Expr(Expr::Call {
                callee: Box::new(Expr::Ident(crate::core_ir::RUST_ASSIGNMENT_TARGET.into())),
                args: vec![Expr::Ident(name.to_string()), value],
            }))
        }
        syn::Expr::Field(field) => Some(Stmt::FieldAssign {
            base: lower_expr_with_types(&field.base, types),
            name: field_name(&field.member),
            value,
        }),
        syn::Expr::Index(index) => Some(Stmt::Expr(Expr::Call {
            callee: Box::new(Expr::Ident(crate::core_ir::INDEX_ASSIGN_VALUE_FIRST.into())),
            args: vec![
                lower_expr_with_types(&index.expr, types),
                lower_expr_with_types(&index.index, types),
                value,
            ],
        })),
        syn::Expr::Infer(_) => Some(Stmt::Expr(value)),
        _ => None,
    }
}

fn tuple_leaves<'a>(
    target: &'a syn::Expr,
    value: Expr,
    staged: &mut Vec<Stmt>,
    leaves: &mut Vec<(&'a syn::Expr, Expr)>,
) -> bool {
    match ungroup(target) {
        syn::Expr::Tuple(tuple) => {
            let rest = tuple.elems.iter().position(|expr| matches!(ungroup(expr),syn::Expr::Range(range) if range.start.is_none()&&range.end.is_none()&&matches!(range.limits,syn::RangeLimits::HalfOpen(_))));
            if tuple
                .elems
                .iter()
                .filter(|expr| matches!(ungroup(expr), syn::Expr::Range(_)))
                .count()
                != usize::from(rest.is_some())
            {
                return false;
            }
            staged.push(Stmt::Expr(Expr::Call {
                callee: Box::new(Expr::Ident(crate::core_ir::tuples::LET_CHECK.into())),
                args: vec![
                    value.clone(),
                    Expr::IntLit((tuple.elems.len() - usize::from(rest.is_some())) as i64),
                    Expr::BoolLit(rest.is_some()),
                ],
            }));
            for (index, target) in tuple.elems.iter().enumerate() {
                if Some(index) == rest {
                    continue;
                }
                let from_end = rest.is_some_and(|rest| index > rest);
                let field_index = if from_end {
                    tuple.elems.len() - index - 1
                } else {
                    index
                };
                let field = Expr::Call {
                    callee: Box::new(Expr::Ident(crate::core_ir::tuples::LET_FIELD.into())),
                    args: vec![
                        value.clone(),
                        Expr::IntLit(field_index as i64),
                        Expr::BoolLit(from_end),
                    ],
                };
                if !tuple_leaves(target, field, staged, leaves) {
                    return false;
                }
            }
            true
        }
        syn::Expr::Infer(_) => true,
        syn::Expr::Path(_) | syn::Expr::Field(_) | syn::Expr::Index(_) => {
            // Rust source identifiers cannot contain '#'. The enclosing Block
            // scopes these names independently of nested assignments.
            let name = format!("#tuple-let-assignment-leaf-{}", leaves.len());
            staged.push(Stmt::Let(name.clone(), None, value));
            leaves.push((target, Expr::Ident(name)));
            true
        }
        _ => false,
    }
}

pub(super) fn lower_statement(
    assign: &syn::ExprAssign,
    out: &mut Vec<Stmt>,
    types: &mut HashMap<String, String>,
) {
    if matches!(ungroup(&assign.left), syn::Expr::Tuple(_)) {
        let rhs_name = "#tuple-let-assignment-rhs";
        let mut staged = Vec::new();
        let mut leaves = Vec::new();
        if !tuple_leaves(
            &assign.left,
            Expr::Ident(rhs_name.into()),
            &mut staged,
            &mut leaves,
        ) {
            out.push(unsupported(false));
            return;
        }
        let mut body = vec![Stmt::Let(
            rhs_name.into(),
            None,
            lower_expr_with_types(&assign.right, types),
        )];
        body.extend(staged);
        for (target, value) in leaves {
            let Some(stmt) = store(target, value, types) else {
                out.push(unsupported(false));
                return;
            };
            body.push(stmt);
        }
        out.push(Stmt::Expr(Expr::Block {
            body,
            result: Some(Box::new(Expr::UnitLit)),
        }));
    } else if let syn::Expr::Field(field) = ungroup(&assign.left)
        && !pure_field_base(&field.base)
    {
        if let Some(failure) = immutable_vector_store(&assign.left, types) {
            out.push(failure);
            return;
        }
        // Ordinary Rust assignment evaluates RHS before a computed assignee.
        // Keep simple local/global field chains on their existing fast path.
        let value_name = "#tuple-let-assignment-value";
        out.push(Stmt::Expr(Expr::Block {
            body: vec![
                Stmt::Let(
                    value_name.into(),
                    None,
                    lower_expr_with_types(&assign.right, types),
                ),
                Stmt::FieldAssign {
                    base: lower_expr_with_types(&field.base, types),
                    name: field_name(&field.member),
                    value: Expr::Ident(value_name.into()),
                },
            ],
            result: Some(Box::new(Expr::UnitLit)),
        }));
    } else {
        let value = lower_expr_with_types(&assign.right, types);
        out.push(store(&assign.left, value, types).unwrap_or_else(|| unsupported(false)));
    }
}

pub(super) fn lower_compound(
    assign: &syn::ExprBinary,
    out: &mut Vec<Stmt>,
    types: &mut HashMap<String, String>,
) {
    let Some(op) = assign_op_from_binop(&assign.op) else {
        out.push(unsupported(true));
        return;
    };
    let target = ungroup(&assign.left);
    if let Some(failure) = immutable_vector_store(target, types) {
        out.push(failure);
        return;
    }
    let stmt = match target {
        syn::Expr::Index(index) => Stmt::Expr(Expr::Call {
            callee: Box::new(Expr::Ident(crate::core_ir::INDEX_MODIFY_VALUE_FIRST.into())),
            args: vec![
                lower_expr_with_types(&index.expr, types),
                lower_expr_with_types(&index.index, types),
                lower_expr_with_types(&assign.right, types),
                Expr::StringLit(op.into()),
            ],
        }),
        syn::Expr::Field(field) => Stmt::Expr(Expr::Call {
            callee: Box::new(Expr::Ident(crate::core_ir::FIELD_MODIFY_VALUE_FIRST.into())),
            args: vec![
                lower_expr_with_types(&field.base, types),
                Expr::StringLit(field_name(&field.member)),
                lower_expr_with_types(&assign.right, types),
                Expr::StringLit(op.into()),
            ],
        }),
        syn::Expr::Path(_) | syn::Expr::Unary(_) => {
            let read = if let Some(name) = assign_lhs_name(target) {
                Expr::Ident(name)
            } else if let syn::Expr::Unary(unary) = target
                && matches!(unary.op, syn::UnOp::Deref(_))
                && matches!(ungroup(&unary.expr), syn::Expr::Path(_))
            {
                lower_expr_with_types(target, types)
            } else {
                out.push(unsupported(true));
                return;
            };
            let rhs = lower_expr_with_types(&assign.right, types);
            let update = |value| {
                store(
                    target,
                    Expr::Binary {
                        op: op.into(),
                        lhs: Box::new(read),
                        rhs: Box::new(value),
                    },
                    types,
                )
                .unwrap_or_else(|| unsupported(true))
            };
            // Integer literals need no staging. An expression like
            // `x += { x = 35; 7 }` must still run before reading x.
            if matches!(
                ungroup(&assign.right),
                syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Int(_),
                    ..
                })
            ) {
                update(rhs)
            } else {
                let temp = "#tuple-let-compound-rhs";
                Stmt::Expr(Expr::Block {
                    body: vec![
                        Stmt::Let(temp.into(), None, rhs),
                        update(Expr::Ident(temp.into())),
                    ],
                    result: Some(Box::new(Expr::UnitLit)),
                })
            }
        }
        _ => unsupported(true),
    };
    out.push(stmt);
}

pub(super) fn expression(expr: &syn::Expr, types: &mut HashMap<String, String>) -> Expr {
    let mut body = Vec::new();
    match expr {
        syn::Expr::Assign(assign) => lower_statement(assign, &mut body, types),
        syn::Expr::Binary(assign) => lower_compound(assign, &mut body, types),
        _ => body.push(unsupported(false)),
    }
    Expr::Block {
        body,
        result: Some(Box::new(Expr::UnitLit)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn lower(source: &str) -> Expr {
        expression(
            &syn::parse_str::<syn::Expr>(source).unwrap(),
            &mut HashMap::new(),
        )
    }
    #[test]
    fn tuple_stages_every_leaf_before_sequential_repeated_target_stores() {
        let expr = lower("(a,(b,a),_) = make()");
        let Expr::Block {
            body,
            result: Some(unit),
        } = expr
        else {
            panic!("assignment block")
        };
        assert_eq!(*unit, Expr::UnitLit);
        let [
            Stmt::Expr(Expr::Block {
                body,
                result: Some(unit),
            }),
        ] = body.as_slice()
        else {
            panic!("tuple scope")
        };
        assert_eq!(unit.as_ref(), &Expr::UnitLit);
        assert!(
            matches!(&body[0],Stmt::Let(_,_,Expr::Call{callee,..}) if matches!(callee.as_ref(),Expr::Ident(name) if name=="make"))
        );
        let first_store = body
            .iter()
            .position(|stmt| matches!(stmt, Stmt::Assign(..)))
            .unwrap();
        assert_eq!(body[..first_store].iter().filter(|stmt| matches!(stmt,Stmt::Let(name,_,_) if name.starts_with("#tuple-let-assignment-leaf-"))).count(),3);
        let targets = body[first_store..]
            .iter()
            .map(|stmt| match stmt {
                Stmt::Assign(name, _) => name.as_str(),
                _ => panic!("leaf stores"),
            })
            .collect::<Vec<_>>();
        assert_eq!(targets, ["a", "b", "a"]);
    }
    #[test]
    fn assignments_and_compounds_in_value_context_return_unit() {
        for source in [
            "(a)=42",
            "((values[at()]))=next()",
            "(row.x)+=next()",
            "a+=2",
            "_=effect()",
        ] {
            assert!(
                matches!(lower(source),Expr::Block{body,result:Some(unit)} if !body.is_empty()&&*unit==Expr::UnitLit),
                "{source}"
            );
        }
    }
    #[test]
    fn computed_field_stages_rhs_before_base_but_pure_fields_keep_fast_path() {
        let expr = lower("backing()[at()].x = rhs()");
        let Expr::Block { body, .. } = expr else {
            panic!("expression scope")
        };
        let [Stmt::Expr(Expr::Block { body, .. })] = body.as_slice() else {
            panic!("computed place scope")
        };
        assert!(
            matches!(&body[0],Stmt::Let(_,_,Expr::Call{callee,..}) if matches!(callee.as_ref(),Expr::Ident(name) if name=="rhs"))
        );
        assert!(matches!(
            &body[1],
            Stmt::FieldAssign {
                base: Expr::Index { .. },
                value: Expr::Ident(_),
                ..
            }
        ));
        let Expr::Block { body, .. } = lower("row.inner.x=42") else {
            panic!("expression scope")
        };
        assert!(matches!(body.as_slice(), [Stmt::FieldAssign { .. }]));
    }
    #[test]
    fn tuple_rest_uses_existing_typed_from_end_projection() {
        let expr = lower("(a,..,b)=(20,0,22)");
        let mut decls = vec![Decl::Function {
            name: "main".into(),
            params: vec![],
            ret: Typ::Void,
            body: vec![Stmt::Expr(expr)],
            type_params: vec![],
        }];
        let mut from_end = false;
        crate::core_opt::map_decl_exprs_mut(&mut decls, &mut |expr| {
            from_end |= matches!(expr,Expr::Call{callee,args} if matches!(callee.as_ref(),Expr::Ident(name) if name==crate::core_ir::tuples::LET_FIELD)&&matches!(args.as_slice(),[_,Expr::IntLit(0),Expr::BoolLit(true)]));
        });
        assert!(from_end);
    }
    #[test]
    fn unsupported_targets_and_bad_tuple_shapes_cannot_disappear() {
        for source in [
            "*pointer=effect()",
            "[a,b]=[20,22]",
            "Row{x:a}=value",
            "(a,..,..)=value",
            "*pointer+=effect()",
        ] {
            let expr = lower(source);
            let mut decls = vec![Decl::Function {
                name: "main".into(),
                params: vec![],
                ret: Typ::Void,
                body: vec![Stmt::Expr(expr)],
                type_params: vec![],
            }];
            let mut refused = false;
            crate::core_opt::map_decl_exprs_mut(&mut decls, &mut |expr| {
                refused |=
                    matches!(expr,Expr::Ident(name) if name.starts_with("#unsupported-rust-"));
            });
            assert!(refused, "{source}");
        }
        let parsed =
            parse_rust_source("fn main()->i64{let mut a=0;let mut b=0;(a,b)=42;42}").unwrap();
        let normalized =
            crate::typecheck::normalize_module(crate::parser_registry::ParserId::Rust, &parsed);
        assert!(!crate::core_ir_verifier::verify_for_entry(&normalized, "main").ok);
    }
}

#[cfg(test)]
mod refusal_optimization_tests {
    #[test]
    fn unsupported_assignments_remain_refused_after_optimization() {
        for source in [
            "fn main()->i64{let mut value=20;let target=&mut value;*target=42;42}",
            "fn main()->i64{let mut value=20;let target=&mut value;*target+=22;42}",
            "fn main()->i64{let mut a=0;let mut b=0;let ignored=([a,b]=[20,22]);42}",
        ] {
            let parsed = super::super::parse_rust_source(source).unwrap();
            for profile in [
                crate::emit_profile::EmitProfile::Default,
                crate::emit_profile::EmitProfile::Lean,
                crate::emit_profile::EmitProfile::Harden,
            ] {
                let mut module = crate::typecheck::normalize_module(
                    crate::parser_registry::ParserId::Rust,
                    &parsed,
                );
                crate::lower_core::desugar_module(&mut module);
                crate::core_opt::optimize_with_profile(&mut module.decls, Some("main"), profile);
                let report = crate::core_ir_verifier::verify_for_entry(&module, "main");
                assert!(!report.ok, "{source} {profile:?}: {report:?}");
                assert_eq!(report.reason_code.as_deref(), Some("unresolved-symbol"));
            }
        }
    }
}
