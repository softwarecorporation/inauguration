//! A private helper can borrow one vector header alongside scalars and shared
//! slices or text. Leave ordinary by-value vectors in their usual slots.
use super::{Decl, Expr, HashMap, HashSet, Stmt, Typ, type_aliases};
use crate::core_ir::{
    self,
    rust_arrays::{EXTEND_LE_BYTES, EXTEND_SLICE, EXTEND_UTF8},
    rust_callables, rust_references as refs, tuples,
    type_proofs::ResolutionFailure,
};
use crate::{core_bindings, core_opt};

pub(super) fn unsupported() -> ResolutionFailure {
    ResolutionFailure::Unsupported("borrowed Rust vectors require shared header storage".into())
}

fn payload(typ: &Typ, constructor: &str) -> Option<Typ> {
    let Typ::Named(name) = typ else { return None };
    let fields = tuples::fields(name)?;
    let [(_, Typ::Named(tag)), (_, item)] = fields.as_slice() else {
        return None;
    };
    (tag == constructor).then(|| item.clone())
}

// Stmt::Let erases mutability. Carry it on the initializer until names have
// been resolved, so renaming a local or shadowing it cannot transfer the proof.
const MUTABLE_LOCAL: &str = "#rust-mutable-vector-local";
const VECTOR: &str = "#rust-source-signature:std:vec:Vec";

pub(super) fn mark_local(pat: &syn::Pat, typ: Option<&Typ>, value: Expr) -> Expr {
    let (binding, annotation) = match pat {
        syn::Pat::Type(t) => (&*t.pat, Some(&*t.ty)),
        pat => (pat, None),
    };
    if !matches!(binding, syn::Pat::Ident(p) if p.mutability.is_some() && p.by_ref.is_none() && p.subpat.is_none())
        || !matches!(
            (typ, &value),
            (Some(Typ::Vector(_)), Expr::ArrayLit(_) | Expr::Call { .. })
                | (None, Expr::Call { .. })
        )
    {
        return value;
    }
    // A projected Result<Vec<T>, E> can also have runtime type Vec<T>.
    if let Some(ty) = annotation
        && !type_aliases::source_signature_type(ty)
            .is_ok_and(|source| payload(&source, VECTOR).is_some())
    {
        return value;
    }
    Expr::Unary {
        op: MUTABLE_LOCAL.into(),
        expr: Box::new(value),
    }
}

struct VectorParam {
    index: usize,
    arity: usize,
    vector: Typ,
}

fn helper(decl: &Decl, file: &syn::File, records: &HashSet<&str>) -> Option<(String, VectorParam)> {
    let Decl::Function {
        name,
        params,
        ret,
        body,
        type_params,
    } = decl
    else {
        return None;
    };
    if !type_params.is_empty() {
        return None;
    }
    let index = params
        .iter()
        .position(|(_, t)| !core_ir::rust_arrays::scalar(t))?;
    if params[index].1 != unsupported().typ() {
        return None;
    }
    let Stmt::Expr(Expr::Unary { op, .. }) = body.first()? else {
        return None;
    };
    let signature = rust_callables::decode_declaration(op)?;
    if signature.parameters.len() != params.len() {
        return None;
    }
    let input = &signature.parameters[index];
    let vector = payload(input, "#rust-source-signature:ref-mut")?;
    let element = payload(&vector, VECTOR)?;
    // A record has the same vector header, but its elements are not scalar
    // slots. Keep the exact declared identity for forwarding and length reads.
    let element = match &element {
        Typ::Named(tag)
            if let Some(identity) = core_ir::source_types::nominal_identity(tag)
                && records.contains(identity) =>
        {
            Typ::Named(identity.into())
        }
        _ => type_aliases::owned_vector_scalar(element).ok()?,
    };
    // Only later operands are checked for overlap with the exclusive borrow.
    // Earlier arguments must still be scalars, never a slice into the owner.
    for (_, typ) in &params[index + 1..] {
        if !core_ir::rust_arrays::scalar(typ)
            && *typ != refs::shared_str()
            && refs::view_read_type(&core_ir::rust_options::slice_view(typ)?)? != element
        {
            return None;
        }
    }
    if !signature.ordinary_rust_form()
        || signature.result != *ret
        || (*ret != Typ::Void && !core_ir::rust_arrays::scalar(ret))
    {
        return None;
    }
    let mut items = &file.items;
    let mut leaf = name.as_str();
    while let Some((part, rest)) = leaf.split_once("::") {
        leaf = rest;
        items = items.iter().find_map(|item| match item {
            syn::Item::Mod(m)
                if m.ident == part
                    && type_aliases::item_presence(item) == type_aliases::Presence::Active =>
            {
                Some(&m.content.as_ref()?.1)
            }
            _ => None,
        })?;
    }
    let f = items.iter().find_map(|item| match item {
        syn::Item::Fn(f)
            if f.sig.ident == leaf
                && type_aliases::item_presence(item) == type_aliases::Presence::Active =>
        {
            Some(f)
        }
        _ => None,
    })?;
    let syn::FnArg::Typed(arg) = f.sig.inputs.get(index)? else {
        return None;
    };
    // Only project callers of aggregate helpers with a direct header read or
    // forwarding call. An iterator or whole-vector replacement still needs the
    // original contract, even if its signature alone looks like a header borrow.
    if !core_ir::rust_arrays::scalar(&element) {
        let [syn::Stmt::Expr(expr, _)] = f.block.stmts.as_slice() else {
            return None;
        };
        let expr = match expr {
            syn::Expr::Return(ret) => ret.expr.as_deref()?,
            expr => expr,
        };
        match expr {
            syn::Expr::MethodCall(call) if call.method == "len" || call.method == "capacity" => {}
            syn::Expr::Call(_) => {}
            _ => return None,
        }
    }
    (matches!(f.vis, syn::Visibility::Inherited)
        && f.sig.constness.is_none()
        && matches!(&*arg.pat, syn::Pat::Ident(p) if p.by_ref.is_none() && p.subpat.is_none()))
    .then(|| {
        (
            name.clone(),
            VectorParam {
                index,
                arity: params.len(),
                vector: Typ::Vector(Box::new(element)),
            },
        )
    })
}

fn argument<'a>(
    expr: &'a mut Expr,
    helpers: &'a HashMap<String, VectorParam>,
) -> Option<(&'a mut Expr, &'a Typ)> {
    let Expr::Call { callee, args } = expr else {
        return None;
    };
    let Expr::Ident(name) = &**callee else {
        return None;
    };
    let helper = helpers.get(name)?;
    if args.len() != helper.arity {
        return None;
    }
    let (arg, later) = args[helper.index..].split_first_mut()?;
    // The exclusive borrow starts at this argument. Earlier reads are fine.
    if !later.is_empty() {
        let id = match arg {
            Expr::Ident(id) => id.as_str(),
            _ => local(arg)?,
        };
        let mut names = HashSet::new();
        for operand in later {
            core_bindings::reserve_expr(operand, &mut names);
        }
        if names.contains(id) || names.contains(&header(id)) {
            return None;
        }
    }
    Some((arg, &helper.vector))
}

fn local(arg: &Expr) -> Option<&str> {
    if let Expr::Unary { op, expr } = arg
        && op == refs::MUTABLE_VALUE
        && let Expr::Call { callee, args } = &**expr
        && matches!(&**callee, Expr::Ident(n) if n == core_ir::BORROW)
        && let [Expr::Ident(name)] = args.as_slice()
    {
        return Some(name);
    }
    None
}

fn header(name: &str) -> String {
    format!("#rust-vector-place:{name}")
}

// The postorder visitor has already resolved any operation in the operand.
// Reads such as v.push(v[0]) are valid, but a nested push or mutable helper
// call can invalidate the storage reserved by an outer push or index.
fn project_place(
    receiver: &mut Expr,
    operand: Option<&mut Expr>,
    places: &HashSet<String>,
    helpers: &HashMap<String, VectorParam>,
) -> bool {
    let Expr::Ident(id) = receiver else {
        return false;
    };
    if !places.contains(id) {
        return false;
    }
    let root = header(id);
    if let Some(value) = operand {
        let mut conflict = false;
        core_opt::map_expr_mut(value, &mut |inner| {
            if let Expr::Call { callee, args } = inner
                && let Expr::Ident(op) = callee.as_ref()
            {
                let target = if matches!(
                    op.as_str(),
                    "vector-push" | EXTEND_LE_BYTES | EXTEND_SLICE | EXTEND_UTF8
                ) || core_ir::receiver_name(op) == Some("extend_from_slice")
                {
                    args.first()
                } else {
                    helpers.get(op).and_then(|helper| args.get(helper.index))
                };
                conflict |= target.and_then(core_opt::place_root) == Some(root.as_str());
            }
        });
        if conflict {
            return false;
        }
    }
    *receiver = Expr::Field {
        base: Box::new(Expr::Ident(root)),
        name: "_0".into(),
    };
    true
}

pub(super) fn lower(decls: &mut [Decl], constructors: &[Decl], root: Option<&syn::File>) {
    if let Some(file) = root {
        let records = decls
            .iter()
            .filter_map(|d| match d {
                Decl::Struct {
                    name, type_params, ..
                } if type_params.is_empty() => Some(name.as_str()),
                _ => None,
            })
            .collect();
        let helpers: HashMap<_, _> = decls
            .iter()
            .filter_map(|d| helper(d, file, &records))
            .collect();
        project(decls, constructors, &helpers);
    }
    core_opt::map_decl_exprs_mut(decls, &mut |value| {
        if let Expr::Unary { op, expr } = value
            && op == MUTABLE_LOCAL
        {
            *value = std::mem::replace(&mut **expr, Expr::UnitLit);
        }
    });
}

fn project(decls: &mut [Decl], constructors: &[Decl], helpers: &HashMap<String, VectorParam>) {
    let names = core_bindings::module_names(decls);
    for decl in decls {
        let Decl::Function {
            name,
            params,
            body,
            ret,
            ..
        } = decl
        else {
            continue;
        };
        let mut used = HashSet::new();
        core_bindings::reserve_body(body, &mut used);
        if !used.contains(EXTEND_LE_BYTES)
            && !used.contains(EXTEND_UTF8)
            && !helpers.contains_key(name)
            && !used.iter().any(|n| helpers.contains_key(n))
        {
            continue;
        }
        core_bindings::normalize_function(params, body, &names);
        let mut owners = HashMap::new();
        for stmt in &mut *body {
            core_opt::map_stmt_exprs_mut(stmt, &mut |expr| {
                if let Some((arg, expected)) = argument(expr, helpers)
                    && let Some(id) = local(arg)
                {
                    owners.insert(id.to_owned(), expected.clone());
                } else if let Expr::Call { callee, args } = expr
                    && matches!(callee.as_ref(), Expr::Ident(op) if matches!(op.as_str(), EXTEND_LE_BYTES | EXTEND_UTF8))
                    && let [Expr::Ident(id), _] = args.as_slice()
                {
                    owners.insert(
                        id.clone(),
                        Typ::Vector(Box::new(Typ::Named("#rust-integer-u8".into()))),
                    );
                }
            });
        }
        let mut places = HashSet::new();
        let mut forwarded = None;
        if let Some(helper) = helpers.get(name) {
            let (param, typ) = &mut params[helper.index];
            let vector = &helper.vector;
            let storage = tuples::typ(std::slice::from_ref(vector));
            *typ = refs::value_type(refs::MUTABLE_VALUE, storage).unwrap();
            // A forwarded reference is already the address, never a fresh owner.
            owners.remove(param);
            forwarded = Some((param.clone(), vector));
            places.insert(param.clone());
            *param = header(param);
        }
        // Header access does not prove that a push or index can use scalar slots.
        let scalar_place = |place: &Expr| {
            let Expr::Ident(id) = place else { return false };
            let vector = owners
                .get(id)
                .or_else(|| forwarded.as_ref().filter(|(p, _)| p == id).map(|(_, t)| *t));
            matches!(vector, Some(Typ::Vector(item)) if core_ir::rust_arrays::scalar(item))
        };
        let mut valid = true;
        let mut unmatched = 0usize;
        for stmt in &mut *body {
            if let Stmt::Let(id, typ, init) = stmt
                && let Some(expected) = owners.get(id)
            {
                let Expr::Unary { op, expr } = init else {
                    valid = false;
                    break;
                };
                let fresh = match &**expr {
                    Expr::ArrayLit(_) => matches!(typ, Some(Typ::Vector(_))),
                    Expr::Call { callee, .. } => {
                        matches!(&**callee, Expr::Ident(n) if n == core_ir::VECTOR_ALLOCATION
                        || constructors.iter().any(|d| matches!(d, Decl::Function { name, ret, .. } if n == name && ret == expected)))
                    }
                    _ => false,
                };
                if !fresh
                    || op != MUTABLE_LOCAL
                    || typ.as_ref().is_some_and(|t| t != expected
                        && !matches!(t, Typ::Vector(item) if matches!(&**item, Typ::Generic(n) if n == "_")))
                {
                    valid = false;
                    break;
                }
                let storage = tuples::typ(std::slice::from_ref(expected));
                let Typ::Named(record) = &storage else {
                    unreachable!()
                };
                *init = Expr::StructInit {
                    name: record.clone(),
                    fields: vec![("_0".into(), std::mem::replace(&mut **expr, Expr::UnitLit))],
                };
                *typ = Some(storage);
                places.insert(id.clone());
                *id = header(id);
            }
            core_opt::map_stmt_exprs_mut(stmt, &mut |expr| match expr {
                Expr::Index { base, index } if scalar_place(base) => {
                    project_place(base, Some(index), &places, helpers);
                }
                Expr::Call { callee, .. } if matches!(callee.as_ref(), Expr::Ident(n) if helpers.contains_key(n)) =>
                {
                    // Postorder saw the function name even when this call is
                    // inside a branch. Only a proved direct call discharges it.
                    let Some((arg, expected)) = argument(expr, helpers) else {
                        return;
                    };
                    if let Some(id) = local(arg)
                        && places.contains(id)
                        && owners.get(id) == Some(expected)
                    {
                        *arg = Expr::Unary {
                            op: refs::MUTABLE_VALUE.into(),
                            expr: Box::new(Expr::Ident(header(id))),
                        };
                    } else if let Expr::Ident(id) = arg
                        && forwarded
                            .as_ref()
                            .is_some_and(|(p, t)| id == p && *t == expected)
                    {
                        *id = header(id);
                    } else {
                        return;
                    }
                    unmatched -= 1;
                }
                Expr::Call { callee, args } => {
                    let Expr::Ident(method) = &mut **callee else {
                        return;
                    };
                    let Some((receiver, rest)) = args.split_first_mut() else {
                        return;
                    };
                    if !matches!(core_ir::receiver_name(method), Some("len" | "capacity"))
                        && matches!(receiver, Expr::Ident(id) if places.contains(id))
                        && !scalar_place(receiver)
                    {
                        return;
                    }
                    if matches!(method.as_str(), EXTEND_LE_BYTES | EXTEND_UTF8) {
                        valid &= matches!(receiver, Expr::Field { .. })
                            || project_place(receiver, rest.first_mut(), &places, helpers);
                        return;
                    }
                    if core_ir::receiver_name(method) == Some("extend_from_slice")
                        && rest.len() == 1
                        && project_place(receiver, rest.first_mut(), &places, helpers)
                    {
                        if matches!(rest, [Expr::Ident(_)]) {
                            // The byte-copy pass checks the slice and destination element types.
                            *method = EXTEND_SLICE.into();
                        } else if !method.ends_with(core_ir::METHOD_MUTABLE_PLACE) {
                            // The binding of an &mut Vec need not itself be mut.
                            method.push_str(core_ir::METHOD_MUTABLE_PLACE);
                        }
                        return;
                    }
                    // A free function with the same spelling takes a by-value copy.
                    let intrinsic = match (core_ir::receiver_name(method), rest.len()) {
                        (Some("push"), 1) => "vector-push",
                        (Some("len"), 0) => "array-len",
                        (Some("capacity"), 0) => "vector-capacity",
                        _ => return,
                    };
                    if project_place(receiver, rest.first_mut(), &places, helpers) {
                        *method = intrinsic.into();
                    }
                }
                Expr::Ident(n) if helpers.contains_key(n) => unmatched += 1,
                _ if matches!(expr, Expr::Closure { .. })
                    || matches!(expr, Expr::Unary { op, .. } if refs::value_kind(op).is_some()) =>
                {
                    let mut captured = HashSet::new();
                    core_bindings::reserve_expr(expr, &mut captured);
                    valid &= !places.iter().any(|id| captured.contains(&header(id)));
                }
                _ => {}
            });
        }
        // At the final return the caller takes ownership. A borrowed parameter
        // has no entry in owners, and Result<Vec<_>, _> has a different signature.
        if let Some(Stmt::Expr(Expr::Unary { op, .. })) = body.first()
            && let Some(sig) = rust_callables::decode_declaration(op)
            && let Some(item) = payload(&sig.result, VECTOR)
            && *ret == Typ::Vector(Box::new(item))
            && let Some(Stmt::Return(Some(value))) = body.last_mut()
            && let Expr::Ident(id) = value
            && owners.get(id) == Some(ret)
        {
            project_place(value, None, &places, helpers);
        }
        // Only proven operations move to the new storage. Any old name left
        // behind is an escape, assignment, or other unowned use of the vector.
        used.clear();
        core_bindings::reserve_body(body, &mut used);
        if !valid || unmatched != 0 || !places.is_disjoint(&used) {
            body.insert(0, Stmt::Expr(Expr::Ident(unsupported().symbol())));
        }
    }
}
