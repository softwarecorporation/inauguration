//! Source-local initialization proof for explicit declarations and Rust moves.
//! This is separate from type inference and from MIR register definition checks.
use super::*;
use crate::compiler::rust_front::{self, result_fields};
use crate::core_ir::{MatchPattern, rust_options, rust_references};
use std::cell::RefCell;

const FORMAT_ARGUMENT: &str = rust_front::FORMAT_ARGUMENT;

#[derive(Clone, Eq, Hash, PartialEq)]
struct Loan {
    source: String,
    // The fields between the source and the borrowed place. No field means
    // the whole source.
    fields: Vec<String>,
    holder: String,
    // Copying out one tuple field forwards only the loans stored in it.
    stored_in: Vec<String>,
    exclusive: bool,
}

#[derive(Clone, Default)]
struct State<'a> {
    types: HashMap<String, Typ>,
    // Calls that need a transfer check, with any 'static argument positions.
    moving_calls: Option<&'a HashMap<&'a str, Vec<usize>>>,
    // One inferred type per lexical binding, even across mutually exclusive
    // branches. Normalization has already given shadowing bindings fresh names.
    lifetimes: Option<&'a RefCell<StaticBorrows>>,
    flow: Flow,
}

// A 'static use constrains every input to the place, including later writes.
// Constraints travel from destination to source only: copying a promoted
// reference into a new binding still lets the new binding borrow a local.
#[derive(Default)]
struct StaticBorrows {
    local: HashSet<Vec<String>>,
    inputs: HashMap<Vec<String>, HashSet<Vec<String>>>,
    required: Vec<(Vec<String>, String)>,
}

impl StaticBorrows {
    fn check(&self) -> Result<(), String> {
        let mut seen = HashSet::new();
        for (place, reason) in &self.required {
            let mut pending = vec![place];
            while let Some(input) = pending.pop() {
                if !seen.insert(input) {
                    continue;
                }
                if (1..=input.len()).any(|n| self.local.contains(&input[..n])) {
                    return Err(reason.clone());
                }
                if let Some(sources) = self.inputs.get(input) {
                    pending.extend(sources);
                }
            }
        }
        Ok(())
    }
}

struct BorrowOrigin {
    // Relative to the initialized value. Tuple fields are independent;
    // every index of an array shares the same lifetime.
    fields: Vec<String>,
    // None is a local borrow. A promoted literal needs no constraint at all.
    source: Option<Vec<String>>,
}

#[derive(Clone, Default)]
struct Flow {
    unreadable: HashSet<String>,
    moved_fields: HashSet<Vec<String>>,
    loans: HashSet<Loan>,
    // A move cancels readability, but never permits a second initialization.
    write_once: HashMap<String, bool>,
}

impl Flow {
    // Each set tracks facts true on at least one path. Only bindings in the
    // enclosing scope can survive a branch, continue or break.
    fn merge(&mut self, other: &Self, scope: &HashMap<String, Typ>) -> bool {
        let size = |f: &Self| f.unreadable.len() + f.loans.len() + f.moved_fields.len();
        let before = size(self);
        self.moved_fields.extend(
            other
                .moved_fields
                .iter()
                .filter(|path| scope.contains_key(&path[0]))
                .cloned(),
        );
        self.unreadable.extend(
            other
                .unreadable
                .iter()
                .filter(|n| scope.contains_key(*n))
                .cloned(),
        );
        self.loans.extend(
            other
                .loans
                .iter()
                .filter(|l| scope.contains_key(&l.holder))
                .cloned(),
        );
        let mut changed = before != size(self);
        for (name, written) in &other.write_once {
            if scope.contains_key(name) {
                let seen = self.write_once.entry(name.clone()).or_default();
                changed |= *written && !*seen;
                *seen |= *written;
            }
        }
        changed
    }
}

struct LoopControl<'a> {
    scope: &'a HashMap<String, Typ>,
    breaks: Option<Flow>,
    continues: Flow,
}

impl LoopControl<'_> {
    fn record_continue(&mut self, state: &State<'_>) {
        self.continues.merge(&state.flow, self.scope);
    }
}

// A single proof walks an immutable function body. Reuse inner loop headers
// when an outer back edge adds another move or loan to their entry state.
type LoopMemo = HashMap<*const Stmt, Flow>;

fn array_value(typ: &Typ) -> bool {
    matches!(typ, Typ::Array(_))
        || matches!(typ, Typ::Named(name) if crate::core_ir::rust_arrays::decode(name).is_some())
}

fn array_borrow(typ: &Typ) -> Option<bool> {
    let Typ::Named(name) = typ else { return None };
    let view = rust_references::decode(name)?;
    array_value(&view.referent).then_some(view.mutable)
}

fn mutable_record(typ: &Typ) -> bool {
    matches!(typ, Typ::Named(name) if rust_references::decode(name)
        .is_some_and(|r| r.mutable && matches!(r.referent, Typ::Named(_)) && !array_value(&r.referent)))
}

// A view is a reference, or an option, tuple or array that holds one.
fn holds_view(typ: &Typ) -> bool {
    if let Typ::Array(element) = typ {
        return holds_view(element);
    }
    let Typ::Named(name) = typ else {
        return false;
    };
    if rust_references::decode(name).is_some() {
        return true;
    }
    if let Some(array) = crate::core_ir::rust_arrays::decode(name) {
        return holds_view(&array.element);
    }
    if let Some(payload) = rust_options::payload(name) {
        return holds_view(&payload);
    }
    crate::core_ir::tuples::fields(name)
        .is_some_and(|fields| fields.iter().any(|(_, field)| holds_view(field)))
}

fn mutates_place(name: &str) -> bool {
    matches!(
        name,
        "vector-push"
            | "vector-extend"
            | "vector-clear"
            | crate::core_ir::INDEX_ASSIGN_VALUE_FIRST
            | crate::core_ir::INDEX_MODIFY_VALUE_FIRST
            | crate::core_ir::INDEX_MODIFY_PLACE_FIRST
            | crate::core_ir::FIELD_MODIFY_VALUE_FIRST
            | crate::core_ir::FIELD_MODIFY_PLACE_FIRST
    )
}

// Only named projections can be moved independently of their siblings.
fn field_path(expr: &Expr) -> Option<Vec<String>> {
    projected_path(expr, &mut |_| false)
}

// A read can cross a dereference or a built-in index. Visit projections
// from the root out so nested indices are evaluated in source order.
fn projected_path<'a>(
    expr: &'a Expr,
    project: &mut impl FnMut(&'a Expr) -> bool,
) -> Option<Vec<String>> {
    match expr {
        Expr::Ident(root) => Some(vec![root.clone()]),
        Expr::Field { base, name } => {
            let mut path = projected_path(base, project)?;
            path.push(name.clone());
            Some(path)
        }
        Expr::Index { base, .. } | Expr::Unary { expr: base, .. } => {
            let path = projected_path(base, project)?;
            project(expr).then_some(path)
        }
        _ => None,
    }
}

// The type of one field of `base`, a record or a reference to one.
fn field_type(
    base: &Expr,
    name: &str,
    facts: &ModuleFacts<'_>,
    env: &HashMap<String, Typ>,
) -> Option<Typ> {
    let record = rust_references::dereferenced(&expr_type(base, facts, env)?);
    let Typ::Named(record) = record else {
        return None;
    };
    let (_, typ) = facts
        .structs
        .get(record.as_str())?
        .iter()
        .find(|(field, _)| field == name)?;
    Some(typ.clone())
}

// Indices can alias, but named fields on either side of an index still
// distinguish sibling places.
fn borrowed_place(expr: &Expr) -> Option<(&str, Vec<String>)> {
    match expr {
        Expr::Ident(name) => Some((name, Vec::new())),
        Expr::Field { base, name } => {
            let (root, mut fields) = borrowed_place(base)?;
            fields.push(name.clone());
            Some((root, fields))
        }
        Expr::Unary { expr, .. } | Expr::Index { base: expr, .. } => borrowed_place(expr),
        Expr::Call { callee, args }
            if matches!(callee.as_ref(), Expr::Ident(name) if name == crate::core_ir::BORROW)
                && let [place] = args.as_slice() =>
        {
            borrowed_place(place)
        }
        _ => None,
    }
}

fn shared_reborrow(value: &Expr) -> Option<&Expr> {
    if let Expr::Unary { op, expr } = value
        && op == rust_references::SHARED_VALUE
        && let Expr::Unary { op, expr } = expr.as_ref()
        && matches!(op.as_str(), rust_references::VIEW_READ | "*")
    {
        return Some(expr);
    }
    None
}

// Only the result of each arm is transferred, including when the expression
// initializes a field or array element rather than a whole binding.
fn result_arms(value: &Expr) -> Option<Vec<&Expr>> {
    match value {
        Expr::Block {
            result: Some(tail), ..
        } => Some(vec![tail]),
        Expr::Conditional {
            then_expr,
            else_expr,
            ..
        } => Some(vec![then_expr, else_expr]),
        Expr::MatchValue { arms, .. } => Some(arms.iter().map(|arm| &arm.value).collect()),
        _ => None,
    }
}

fn static_copy_fields<'a>(typ: &Typ, facts: &ModuleFacts<'a>) -> &'a [(String, Typ)] {
    let Typ::Named(name) = typ else { return &[] };
    if !facts.structs.contains_key(name.as_str()) {
        return &[];
    }
    facts
        .functions
        .get(format!("{name}::{}", rust_references::COPY_RECORD).as_str())
        .and_then(|sig| sig.params.get(1..))
        .unwrap_or_default()
}

// An unconditionally Copy argument needs no transfer check. A restricted
// copy still needs to prove the lifetimes of the particular value it reads.
fn needs_transfer(typ: &Typ, facts: &ModuleFacts<'_>) -> bool {
    consumes_value(typ, facts) || !static_copy_fields(typ, facts).is_empty()
}

impl State<'_> {
    // A write is legal after the last use. Invalidate the old views now and
    // report a conflict only on a subsequent read, including through a copy.
    fn access(&mut self, source: &str, fields: &[String], write: bool) {
        for loan in &self.flow.loans {
            // Two places under one source conflict when one contains the
            // other: a record and one of its fields, or the same field. A
            // field and its sibling, or records in two fields, do not.
            if loan.source == source
                && (write || loan.exclusive)
                && (fields.starts_with(&loan.fields[..]) || loan.fields.starts_with(fields))
            {
                self.flow.unreadable.insert(loan.holder.clone());
            }
        }
    }

    // Borrowing a literal can promote it; borrowing a local initialized to
    // that same literal cannot. A reborrow, however, keeps its origin.
    fn borrow_origins(&self, value: &Expr, facts: &ModuleFacts<'_>) -> Vec<BorrowOrigin> {
        fn promotable(value: &Expr, facts: &ModuleFacts<'_>) -> bool {
            match value {
                Expr::UnitLit
                | Expr::IntLit(_)
                | Expr::FloatLit(_)
                | Expr::StringLit(_)
                | Expr::BoolLit(_) => true,
                Expr::Ident(name) => facts.globals.contains_key(name.as_str()),
                Expr::Unary { op, expr } if op != rust_references::MUTABLE_VALUE => {
                    promotable(expr, facts)
                }
                Expr::Call { callee, args }
                    if matches!(callee.as_ref(), Expr::Ident(name) if name == crate::core_ir::BORROW)
                        && let [place] = args.as_slice() =>
                {
                    promotable(place, facts)
                }
                Expr::StructInit { fields, .. } => {
                    fields.iter().all(|(_, value)| promotable(value, facts))
                }
                Expr::ArrayLit(items) => items.iter().all(|item| promotable(item, facts)),
                _ => false,
            }
        }
        // Expand named tuple and record transfers into the same slots as
        // their literals. Stop at a reference, even for recursive types.
        fn slots(typ: &Typ, facts: &ModuleFacts<'_>) -> Vec<Vec<String>> {
            if let Typ::Named(name) = typ
                && let Some(schema) = facts.structs.get(name.as_str())
            {
                let mut paths = Vec::new();
                for (name, field) in schema.iter().filter(|(_, t)| holds_view(t)) {
                    for mut path in slots(field, facts) {
                        path.insert(0, name.clone());
                        paths.push(path);
                    }
                }
                return paths;
            }
            vec![Vec::new()]
        }
        let value = shared_reborrow(value).unwrap_or(value);
        if let Some(arms) = result_arms(value) {
            return arms
                .into_iter()
                .flat_map(|arm| self.borrow_origins(arm, facts))
                .collect();
        }
        match value {
            Expr::Ident(_) | Expr::Field { .. } | Expr::Index { .. }
                if let Some((root, fields)) = borrowed_place(value)
                    && let Some(typ) = self.types.get(root) =>
            {
                // The borrow of a record can be short while a field read
                // through it still yields a promoted reference.
                let mut bases = Vec::new();
                if !fields.is_empty() && rust_references::aggregate_referent(typ).is_some() {
                    for loan in &self.flow.loans {
                        if loan.holder == root && loan.stored_in.is_empty() {
                            let mut base = vec![loan.source.clone()];
                            base.extend_from_slice(&loan.fields);
                            bases.push(base);
                        }
                    }
                }
                if bases.is_empty() {
                    bases.push(vec![root.to_owned()]);
                }
                let mut origins = Vec::new();
                let paths = expr_type(value, facts, &self.types)
                    .map_or_else(|| vec![Vec::new()], |typ| slots(&typ, facts));
                for mut base in bases {
                    base.extend_from_slice(&fields);
                    for path in &paths {
                        let mut source = base.clone();
                        source.extend_from_slice(path);
                        origins.push(BorrowOrigin {
                            fields: path.clone(),
                            source: Some(source),
                        });
                    }
                }
                origins
            }
            Expr::Field { base, name } => self
                .borrow_origins(base, facts)
                .into_iter()
                .filter(|origin| origin.fields.first().is_none_or(|field| field == name))
                .map(|mut origin| {
                    origin.fields = origin.fields.into_iter().skip(1).collect();
                    origin
                })
                .collect(),
            Expr::Index { base, .. } => self.borrow_origins(base, facts),
            Expr::Unary { op, expr } if crate::core_ir::rust_arrays::value_length(op).is_some() => {
                self.borrow_origins(expr, facts)
            }
            Expr::StructInit { fields, .. } => {
                let mut paths = Vec::new();
                for (field, item) in fields {
                    for mut origin in self.borrow_origins(item, facts) {
                        origin.fields.insert(0, field.clone());
                        paths.push(origin);
                    }
                }
                paths
            }
            Expr::ArrayLit(items) => items
                .iter()
                .flat_map(|item| self.borrow_origins(item, facts))
                .collect(),
            _ if promotable(value, facts) => Vec::new(),
            _ => vec![BorrowOrigin {
                fields: Vec::new(),
                source: None,
            }],
        }
    }

    fn record_borrows(&self, root: &str, fields: &[String], value: &Expr, facts: &ModuleFacts<'_>) {
        let Some(lifetimes) = self.lifetimes else {
            return;
        };
        let mut lifetimes = lifetimes.borrow_mut();
        for origin in self.borrow_origins(value, facts) {
            let mut place = vec![root.to_owned()];
            place.extend_from_slice(fields);
            place.extend(origin.fields);
            if let Some(source) = origin.source {
                lifetimes.inputs.entry(place).or_default().insert(source);
            } else {
                lifetimes.local.insert(place);
            }
        }
    }

    fn write_projection(
        &mut self,
        root: &str,
        fields: &[String],
        value: &Expr,
        facts: &ModuleFacts<'_>,
    ) {
        self.access(root, fields, true);
        if self.moving_calls.is_none() {
            return;
        }
        // A write through &mut also constrains the borrowed record, even
        // when the alias itself is never read again.
        let view = expr_type(value, facts, &self.types).filter(holds_view);
        let owners: Vec<_> = self
            .flow
            .loans
            .iter()
            .filter(|loan| loan.holder == root && loan.stored_in.is_empty() && loan.exclusive)
            .map(|loan| (loan.source.clone(), loan.fields.clone()))
            .collect();
        let mut store = |owner: &str, path: &[String]| {
            self.record_borrows(owner, path, value, facts);
            if let Some(typ) = &view {
                self.bind_view(owner, path, typ, value, false, facts);
            }
        };
        store(root, fields);
        for (owner, mut path) in owners {
            path.extend_from_slice(fields);
            store(&owner, &path);
        }
    }

    // A binding takes ownership of its initializer's result, not of every
    // operand used to compute it. At a join, any returning arm can supply it.
    fn transfer(
        &mut self,
        dest: Option<&str>,
        typ: Option<&Typ>,
        value: &Expr,
        inferred: bool,
        facts: &ModuleFacts<'_>,
    ) -> Result<(), String> {
        if let Some(dest) = dest
            && dest.starts_with(FORMAT_ARGUMENT)
        {
            // A nested format! call reuses these names. The borrow a temporary
            // holds ends with its own call.
            self.flow.loans.retain(|loan| loan.holder != dest);
        }
        if let Some(arms) = result_arms(value) {
            for arm in arms {
                self.transfer(dest, typ, arm, inferred, facts)?;
            }
            return Ok(());
        }
        match value {
            // An explicit format! argument keeps the place it reads borrowed
            // until the call's result has been built. Binding its temporary
            // moves nothing, so a later argument that moves the place leaves
            // the temporary unreadable instead of the place.
            _ if dest.is_some_and(|dest| dest.starts_with(FORMAT_ARGUMENT))
                && let Some((root, field)) = borrowed_place(value)
                && (typ.is_some_and(|t| needs_transfer(t, facts))
                    || matches!(self.types.get(root), Some(Typ::Vector(_)))) =>
            {
                self.access(root, &field, false);
                if let Some(dest) = dest {
                    self.flow.loans.insert(Loan {
                        source: root.into(),
                        fields: field,
                        holder: dest.into(),
                        stored_in: Vec::new(),
                        exclusive: false,
                    });
                }
            }
            Expr::Field { .. }
                if let Some(field_type) = expr_type(value, facts, &self.types)
                    && consumes_value(&field_type, facts)
                    && (dest.is_some() || typ.is_none_or(|expected| expected == &field_type))
                    && let Some(path) = field_path(value) =>
            {
                self.access(&path[0], &path[1..], true);
                self.flow.moved_fields.insert(path);
            }
            Expr::Ident(source)
                if self.types.get(source).is_some_and(|t| {
                    (dest.is_some() || typ.is_none_or(|expected| expected == t))
                        && consumes_value(t, facts)
                }) =>
            {
                self.access(source, &[], true);
                if let Some(dest) = dest {
                    self.inherit_loans(dest, &[], source, &[]);
                }
                self.flow.unreadable.insert(source.clone());
            }
            _ => {
                if let Some(lifetimes) = self.lifetimes
                    && let Expr::Ident(source) = value
                    && let Some(typ @ Typ::Named(name)) = self.types.get(source)
                {
                    for (param, _) in static_copy_fields(typ, facts) {
                        let reason =
                            format!("Copy of `{name}` requires a 'static borrow in `{source}`");
                        let Some(field) = param.strip_prefix(rust_references::STATIC_COPY_FIELD)
                        else {
                            return Err(reason);
                        };
                        let mut place = vec![source.clone()];
                        place.extend(field.split('.').map(String::from));
                        lifetimes.borrow_mut().required.push((place, reason));
                    }
                }
                if let (Some(dest), Some(typ)) = (dest, typ) {
                    self.bind_view(dest, &[], typ, value, inferred, facts);
                }
            }
        }
        Ok(())
    }

    fn inherit_loans(&mut self, holder: &str, path: &[String], alias: &str, fields: &[String]) {
        // Reading p.r copies what is stored in r, not the borrow of p's owner.
        let copies: Vec<_> = self
            .flow
            .loans
            .iter()
            .filter(|loan| loan.holder == alias)
            .filter_map(|loan| {
                let mut stored_in = path.to_vec();
                stored_in.extend_from_slice(loan.stored_in.strip_prefix(fields)?);
                Some(Loan {
                    holder: holder.into(),
                    stored_in,
                    ..loan.clone()
                })
            })
            .collect();
        self.flow.loans.extend(copies);
    }

    fn bind_view(
        &mut self,
        holder: &str,
        path: &[String],
        typ: &Typ,
        value: &Expr,
        inferred: bool,
        facts: &ModuleFacts<'_>,
    ) {
        // &*r reborrows the referent, not the slot containing r. A mutable
        // parent still needs its own exclusivity check below.
        let value = shared_reborrow(value)
            .filter(|r| {
                expr_type(r, facts, &self.types)
                    .as_ref()
                    .is_some_and(rust_references::shared_view)
            })
            .unwrap_or(value);
        if let Some(arms) = result_arms(value) {
            for arm in arms {
                self.bind_view(holder, path, typ, arm, inferred, facts);
            }
            return;
        }
        // Copies of a container keep the loans of its contents. Moving an
        // inferred mutable array reference also consumes the old binding.
        if let Expr::Ident(alias) = value {
            self.inherit_loans(holder, path, alias, &[]);
            if inferred && array_borrow(typ) == Some(true) {
                self.flow.unreadable.insert(alias.clone());
            }
            return;
        }
        if matches!(value, Expr::Field { .. } | Expr::Index { .. })
            && holds_view(typ)
            && let Some((alias, fields)) = borrowed_place(value)
        {
            self.inherit_loans(holder, path, alias, &fields);
            return;
        }
        if array_value(typ)
            && let Some(items) = literal_elements(value)
            && let Some(element) = crate::core_ir::rust_arrays::indexed_element(typ.clone())
            && holds_view(&element)
        {
            for item in items {
                self.bind_view(holder, path, &element, item, false, facts);
            }
            return;
        }
        let Typ::Named(name) = typ else { return };
        // A reference stored in a field of a record borrows its source for as
        // long as the record is read. An option or a result is declared as a
        // record too, but its views are handled below.
        if rust_options::payload(name).is_none()
            && result_fields(name).is_none()
            && let Some(schema) = facts.structs.get(name.as_str())
            && let Expr::StructInit { fields, .. } = value
        {
            for (field, value) in fields {
                if let Some((_, typ)) = schema.iter().find(|(name, _)| name == field)
                    && holds_view(typ)
                {
                    let mut nested = path.to_vec();
                    nested.push(field.clone());
                    self.bind_view(holder, &nested, typ, value, false, facts);
                }
            }
            return;
        }
        let array = array_borrow(typ);
        let direct = rust_references::decode(name);
        // An option of a tuple holds one loan for each view inside the tuple.
        if direct.is_none()
            && let Some(Typ::Named(payload)) = rust_options::payload(name)
            && let Some(elements) = crate::core_ir::tuples::fields(&payload)
        {
            let Expr::StructInit {
                name: option,
                fields,
            } = value
            else {
                return;
            };
            if name == option
                && let [(_, Expr::BoolLit(true)), (_, inner)] = fields.as_slice()
            {
                let items: Vec<&Expr> = match inner {
                    Expr::StructInit { fields, .. } => {
                        fields.iter().map(|(_, item)| item).collect()
                    }
                    Expr::Call { callee, args } if matches!(callee.as_ref(), Expr::Ident(name) if name == crate::core_ir::tuples::VALUE) => {
                        args.iter().collect()
                    }
                    Expr::ArrayLit(items) => items.iter().collect(),
                    _ => return,
                };
                for ((_, typ), item) in elements.iter().zip(items) {
                    if let Typ::Named(element) = typ
                        && let Some(view) = rust_references::decode(element)
                    {
                        self.view_loan(holder, path, item, view.mutable, array_borrow(typ), facts);
                    }
                }
            }
            return;
        }
        let mutable = if let Some(view) = &direct {
            view.mutable
        } else {
            let Some(Typ::Named(payload)) = rust_options::payload(name) else {
                return;
            };
            let Some(view) = rust_references::decode(&payload) else {
                return;
            };
            view.mutable
        };
        let source = match value {
            Expr::Unary { op, expr }
                if direct.is_some() && rust_references::value_kind(op).is_some() =>
            {
                expr.as_ref()
            }
            Expr::StructInit {
                name: option,
                fields,
            } if name == option => {
                let [(_, Expr::BoolLit(true)), (_, inner)] = fields.as_slice() else {
                    return;
                };
                // Without a destination there is no coercion site. Some(r)
                // moves an &mut, whereas Some(&mut *r) explicitly reborrows.
                if inferred
                    && mutable
                    && let Expr::Ident(id) = inner
                {
                    self.inherit_loans(holder, path, id, &[]);
                    self.access(id, &[], true);
                    self.flow.unreadable.insert(id.clone());
                    return;
                }
                inner
            }
            Expr::Call { args, .. } if args.len() == 1 => &args[0],
            _ => return,
        };
        self.view_loan(holder, path, source, mutable, array, facts);
    }

    // Record the loan a view of `source` holds on its source place.
    fn view_loan(
        &mut self,
        holder: &str,
        path: &[String],
        source: &Expr,
        mutable: bool,
        array: Option<bool>,
        facts: &ModuleFacts<'_>,
    ) {
        let Some((root, field)) = borrowed_place(source) else {
            return;
        };
        // A view of a record depends on both the record and its contents.
        self.inherit_loans(holder, path, root, &field);
        if !field.is_empty() {
            // Borrowing &p.r (unlike copying p.r) also borrows the projected
            // place in p's owner. Preserve every possible owner after a join.
            let projected: Vec<_> = self
                .flow
                .loans
                .iter()
                .filter_map(|loan| {
                    if loan.holder != root || loan.stored_in.len() >= field.len() {
                        return None;
                    }
                    let mut fields = loan.fields.clone();
                    fields.extend_from_slice(field.strip_prefix(loan.stored_in.as_slice())?);
                    Some(Loan {
                        holder: holder.into(),
                        stored_in: path.to_vec(),
                        source: loan.source.clone(),
                        fields,
                        exclusive: mutable,
                    })
                })
                .collect();
            self.flow.loans.extend(projected);
        }
        // Reassigning a scalar also ends a borrow of its place, even when a
        // reference to it uses the same runtime word as the value.
        let owner = self.types.get(root);
        if array.is_none()
            && field.is_empty()
            && !owner.is_some_and(crate::core_ir::rust_arrays::scalar)
            && !matches!(owner, Some(Typ::Vector(_) | Typ::String))
            && !matches!(owner, Some(Typ::Named(ty))
                if facts.structs.contains_key(ty.as_str())
                    || rust_references::decode(ty).is_some_and(|r| r.mutable))
        {
            return;
        }
        self.access(root, &field, mutable);
        self.flow.loans.insert(Loan {
            source: root.into(),
            fields: field,
            holder: holder.into(),
            stored_in: path.to_vec(),
            exclusive: mutable,
        });
    }

    fn condition(&self, expr: &Expr) -> Option<bool> {
        // Rust checks moves before folding constant branches. Preserve the
        // verifier's existing constant reasoning for ordinary declarations.
        if self.moving_calls.is_some() {
            None
        } else {
            known_boolean(expr)
        }
    }
}

fn expression_has_declaration(value: &Expr) -> bool {
    if let Expr::Block { body, .. } | Expr::Closure { body, .. } = value
        && body_has_declaration(body)
    {
        return true;
    }
    let mut found = false;
    crate::core_ir::for_each_expr_child(value, &mut |value| {
        if !found {
            found = expression_has_declaration(value);
        }
    });
    found
}
fn body_has_declaration(body: &[Stmt]) -> bool {
    body.iter().any(|stmt| match stmt {
        Stmt::Declare(..) => true,
        Stmt::Let(_, _, value)
        | Stmt::Assign(_, value)
        | Stmt::Expr(value)
        | Stmt::Throw(value)
        | Stmt::Return(Some(value)) => expression_has_declaration(value),
        Stmt::FieldAssign { base, value, .. } => {
            expression_has_declaration(base) || expression_has_declaration(value)
        }
        Stmt::IndexAssign { base, index, value } => [base, index, value]
            .into_iter()
            .any(expression_has_declaration),
        Stmt::If {
            cond,
            then_body,
            else_body,
        } => {
            expression_has_declaration(cond)
                || body_has_declaration(then_body)
                || body_has_declaration(else_body)
        }
        Stmt::Loop { cond, body, .. } => {
            cond.as_ref().is_some_and(expression_has_declaration) || body_has_declaration(body)
        }
        Stmt::Match { scrutinee, arms } => {
            expression_has_declaration(scrutinee)
                || arms.iter().any(|arm| {
                    arm.guard.as_ref().is_some_and(expression_has_declaration)
                        || body_has_declaration(&arm.body)
                })
        }
        Stmt::Try { body, catches } => {
            body_has_declaration(body) || catches.iter().any(|arm| body_has_declaration(&arm.body))
        }
        Stmt::Return(None) | Stmt::Break | Stmt::Continue | Stmt::Propagate => false,
    })
}
fn has_declaration(decls: &[Decl]) -> bool {
    decls.iter().any(|decl| match decl {
        Decl::Function { body, .. } => body_has_declaration(body),
        Decl::Global {
            init: Some(value), ..
        } => expression_has_declaration(value),
        Decl::Class { methods, .. } => has_declaration(methods),
        _ => false,
    })
}

fn join(state: &mut State, normal: &[State]) -> bool {
    if normal.is_empty() {
        return false;
    }
    state.flow = Flow::default();
    for branch in normal {
        state.flow.merge(&branch.flow, &state.types);
    }
    true
}
fn unsupported(owner: &str, feature: &str) -> String {
    format!(
        "definite-initialization-unsupported: `{owner}` contains {feature} with explicit declarations"
    )
}
fn read(path: &[String], state: &State, owner: &str) -> Result<(), String> {
    let name = &path[0];
    if let Some(moved) = state
        .flow
        .moved_fields
        .iter()
        .find(|moved| moved.starts_with(path) || path.starts_with(moved))
    {
        return Err(format!(
            "use of moved or uninitialized `{}` in `{owner}`",
            moved.join(".")
        ));
    }
    if state.flow.unreadable.contains(name) {
        if state.moving_calls.is_some() {
            if name.starts_with(FORMAT_ARGUMENT) {
                return Err(
                    match state.flow.loans.iter().find(|loan| loan.holder == *name) {
                        Some(loan) => format!(
                            "format! moves `{}` in `{owner}` while an earlier argument still borrows it",
                            loan.source
                        ),
                        None => format!(
                            "a later format! argument reassigns a value an earlier argument borrows in `{owner}`"
                        ),
                    },
                );
            }
            return Err(format!(
                "use of moved or uninitialized `{name}` in `{owner}`"
            ));
        }
        Err(format!(
            "definite-initialization: read of `{name}` before assignment in `{owner}`"
        ))
    } else {
        Ok(())
    }
}
// The schema of a record literal the source declares. A record the frontend
// generates, such as a closure's captures, keeps its own rules.
fn record_shape(name: &str, facts: &ModuleFacts<'_>) -> Option<Vec<(String, Typ)>> {
    if name.contains('#') || closure_captures(name) {
        return None;
    }
    facts.structs.get(name).map(|fields| fields.to_vec())
}

// The elements of a tuple or an array literal.
fn literal_elements(value: &Expr) -> Option<&[Expr]> {
    match value {
        Expr::ArrayLit(items) => Some(items),
        Expr::Unary { op, expr } if crate::core_ir::rust_arrays::value_length(op).is_some() => {
            literal_elements(expr)
        }
        Expr::Call { callee, args } if matches!(callee.as_ref(), Expr::Ident(name) if name == crate::core_ir::tuples::VALUE) => {
            Some(args)
        }
        _ => None,
    }
}

// A borrow written as a value, or stored in a field of a record literal.
fn borrows_a_place(value: &Expr) -> bool {
    if let Some(items) = literal_elements(value) {
        return items.iter().any(borrows_a_place);
    }
    if let Some(arms) = result_arms(value) {
        return arms.into_iter().any(borrows_a_place);
    }
    match value {
        Expr::Unary { op, .. } => rust_references::value_kind(op).is_some(),
        Expr::StructInit { fields, .. } => fields.iter().any(|(_, value)| borrows_a_place(value)),
        _ => false,
    }
}

fn expression(
    value: &Expr,
    state: &mut State,
    context: &CompletionContext<'_, '_>,
    owner: &str,
    loop_control: Option<&mut LoopControl<'_>>,
    memo: &mut LoopMemo,
) -> Result<bool, String> {
    expression_result(value, None, state, context, owner, loop_control, memo)
}

// Only result positions inherit the consuming parameter. Move each result
// before joining the loans of mutually exclusive branches.
fn expression_result(
    value: &Expr,
    consume: Option<&Typ>,
    state: &mut State,
    context: &CompletionContext<'_, '_>,
    owner: &str,
    mut loop_control: Option<&mut LoopControl<'_>>,
    memo: &mut LoopMemo,
) -> Result<bool, String> {
    match value {
        Expr::Ident(name) => {
            read(std::slice::from_ref(name), state, owner)?;
            state.access(name, &[], false);
        }
        Expr::Field { base, .. } => {
            let mut indices = Vec::new();
            let path = projected_path(value, &mut |projection| match projection {
                Expr::Unary { op, .. } => matches!(op.as_str(), "*" | rust_references::VIEW_READ),
                Expr::Index { base, index }
                    if expr_type(base, context.facts, &state.types)
                        .is_some_and(|t| array_value(&t) || array_borrow(&t).is_some()) =>
                {
                    indices.push(index.as_ref());
                    true
                }
                _ => false,
            });
            if let Some(path) = path {
                for index in indices {
                    if !expression(
                        index,
                        state,
                        context,
                        owner,
                        loop_control.as_deref_mut(),
                        memo,
                    )? {
                        return Ok(false);
                    }
                }
                read(&path, state, owner)?;
                state.access(&path[0], &path[1..], false);
            } else if !expression(base, state, context, owner, loop_control, memo)? {
                // Calls and overloaded indexing (Vec) read their receiver.
                return Ok(false);
            }
        }
        Expr::StructInit { name, fields }
            if state.moving_calls.is_some()
                && let Some(shape) = result_fields(name)
                    .or_else(|| rust_options::fields(name))
                    .or_else(|| record_shape(name, context.facts)) =>
        {
            // Some(s) and Err(s) transfer s before the next argument runs,
            // and so does a field of a record.
            for (name, value) in fields {
                if !expression(
                    value,
                    state,
                    context,
                    owner,
                    loop_control.as_deref_mut(),
                    memo,
                )? {
                    return Ok(false);
                }
                if let Some((_, typ)) = shape.iter().find(|(field, _)| field == name)
                    && needs_transfer(typ, context.facts)
                {
                    state.transfer(None, Some(typ), value, false, context.facts)?;
                }
            }
        }
        Expr::Call { callee, args }
            if let Expr::Ident(name) = callee.as_ref()
                && let Some(required) = state
                    .moving_calls
                    .and_then(|calls| calls.get(name.as_str())) =>
        {
            let signature = context.facts.functions[name.as_str()];
            let mut exclusive = HashSet::new();
            let mut borrowed = HashSet::new();
            for (index, arg) in args.iter().enumerate() {
                // A borrow passed as an argument stays live through the call.
                // An earlier scalar argument may have finished reading it.
                if !exclusive.is_empty() {
                    let mut reads = HashSet::new();
                    crate::core_bindings::reserve_expr(arg, &mut reads);
                    if !exclusive.is_disjoint(&reads) {
                        return Err(format!(
                            "overlapping array borrow in `{owner}` calling `{name}`"
                        ));
                    }
                }
                let parameter = signature.params.get(index).map(|(_, typ)| typ);
                if !expression_result(
                    arg,
                    parameter.filter(|typ| needs_transfer(typ, context.facts)),
                    state,
                    context,
                    owner,
                    loop_control.as_deref_mut(),
                    memo,
                )? {
                    return Ok(false);
                }
                if required.contains(&index)
                    && let Some(lifetimes) = state.lifetimes
                {
                    for origin in state.borrow_origins(arg, context.facts) {
                        let reason = format!(
                            "argument {} of `{name}` requires a 'static borrow",
                            index + 1
                        );
                        let Some(input) = origin.source else {
                            return Err(reason);
                        };
                        lifetimes.borrow_mut().required.push((input, reason));
                    }
                }
                let Some(typ) = parameter else {
                    continue;
                };
                if let Some(mutable) = array_borrow(typ)
                    && let Some((root, field)) = borrowed_place(arg)
                {
                    state.access(root, &field, mutable);
                    // A branch join can leave several possible source places.
                    let sources = state
                        .flow
                        .loans
                        .iter()
                        .filter(|loan| loan.holder == root)
                        .map(|loan| loan.source.as_str());
                    for place in std::iter::once(root).chain(sources) {
                        if exclusive.contains(place) || (mutable && borrowed.contains(place)) {
                            return Err(format!(
                                "overlapping array borrow in `{owner}` calling `{name}`"
                            ));
                        }
                        if mutable {
                            exclusive.insert(place.to_owned());
                        }
                        borrowed.insert(place.to_owned());
                    }
                }
            }
            // An implicit mutable receiver is activated after its arguments.
            // A final read in `writer.emit(*byte)` may precede reallocation.
            for ((_, typ), arg) in signature.params.iter().zip(args) {
                if mutable_record(typ)
                    && let Some((root, field)) = borrowed_place(arg)
                {
                    state.access(root, &field, true);
                }
            }
        }
        Expr::Closure { .. } => return Err(unsupported(owner, "an unlifted closure")),
        Expr::Block { body, result } => {
            let mut inner = state.clone();
            if !statements(
                body,
                &mut inner,
                context,
                owner,
                loop_control.as_deref_mut(),
                memo,
            )? {
                return Ok(false);
            }
            if let Some(value) = result
                && !expression_result(
                    value,
                    consume,
                    &mut inner,
                    context,
                    owner,
                    loop_control,
                    memo,
                )?
            {
                return Ok(false);
            }
            return Ok(join(state, &[inner]));
        }
        Expr::Conditional {
            cond,
            then_expr,
            else_expr,
        } => {
            if !expression(
                cond,
                state,
                context,
                owner,
                loop_control.as_deref_mut(),
                memo,
            )? {
                return Ok(false);
            }
            let truth = state.condition(cond);
            let left_live = truth != Some(false);
            let right_live = truth != Some(true);
            let mut left = state.clone();
            let mut right = state.clone();
            let left_normal = expression_result(
                then_expr,
                consume,
                &mut left,
                context,
                owner,
                if left_live {
                    loop_control.as_deref_mut()
                } else {
                    None
                },
                memo,
            )?;
            let right_normal = expression_result(
                else_expr,
                consume,
                &mut right,
                context,
                owner,
                if right_live { loop_control } else { None },
                memo,
            )?;
            let mut normal = Vec::new();
            if left_normal && left_live {
                normal.push(left);
            }
            if right_normal && right_live {
                normal.push(right);
            }
            return Ok(join(state, &normal));
        }
        Expr::Binary { op, lhs, rhs } if matches!(op.trim(), "&&" | "||" | "and" | "or") => {
            if !expression(
                lhs,
                state,
                context,
                owner,
                loop_control.as_deref_mut(),
                memo,
            )? {
                return Ok(false);
            }
            let mut right = state.clone();
            let is_and = matches!(op.trim(), "&&" | "and");
            let must_right = state.condition(lhs) == Some(is_and);
            let skips_right = state.condition(lhs) == Some(!is_and);
            let normal_right = expression(
                rhs,
                &mut right,
                context,
                owner,
                if !skips_right { loop_control } else { None },
                memo,
            )?;
            let mut normal = Vec::new();
            if !must_right {
                normal.push(state.clone());
            }
            if !skips_right && normal_right {
                normal.push(right);
            }
            return Ok(join(state, &normal));
        }
        Expr::MatchValue { scrutinee, arms } => {
            if !expression(
                scrutinee,
                state,
                context,
                owner,
                loop_control.as_deref_mut(),
                memo,
            )? {
                return Ok(false);
            }
            let mut normal = Vec::new();
            for arm in arms {
                let mut branch = pattern_state(&arm.pattern, scrutinee, state, context, owner)?;
                if let Some(guard) = &arm.guard
                    && !expression(
                        guard,
                        &mut branch,
                        context,
                        owner,
                        loop_control.as_deref_mut(),
                        memo,
                    )?
                {
                    continue;
                }
                if let Some(guard) = &arm.guard
                    && state.condition(guard) != Some(true)
                {
                    state.flow.merge(&branch.flow, &state.types);
                }
                if arm.guard.as_ref().and_then(|expr| state.condition(expr)) != Some(false)
                    && expression_result(
                        &arm.value,
                        consume,
                        &mut branch,
                        context,
                        owner,
                        loop_control.as_deref_mut(),
                        memo,
                    )?
                {
                    normal.push(branch);
                }
            }
            let (_, pending) = completion_match_with_fallthrough(
                scrutinee,
                arms.iter().map(|arm| {
                    (
                        arm.pattern.as_str(),
                        arm.guard.as_ref(),
                        CompletionArm::Value(&arm.value),
                    )
                }),
                &state.types,
                context,
            );
            if pending {
                normal.push(state.clone());
            }
            return Ok(join(state, &normal));
        }
        // A compound assignment to a field names its base and its field in
        // two arguments. It reads and writes that field, not the record that
        // holds it, so a loan on a sibling field stays.
        Expr::Call { callee, args }
            if let Expr::Ident(name) = callee.as_ref()
                && name == crate::core_ir::FIELD_MODIFY_VALUE_FIRST
                && let [base, Expr::StringLit(field), value, op] = args.as_slice() =>
        {
            if let Some(mut path) = field_path(base) {
                path.push(field.clone());
                read(&path, state, owner)?;
                state.access(&path[0], &path[1..], false);
            } else if !expression(
                base,
                state,
                context,
                owner,
                loop_control.as_deref_mut(),
                memo,
            )? {
                return Ok(false);
            }
            for part in [value, op] {
                if !expression(
                    part,
                    state,
                    context,
                    owner,
                    loop_control.as_deref_mut(),
                    memo,
                )? {
                    return Ok(false);
                }
            }
            if let Some(mut path) = field_path(base) {
                // The right side may have moved the record that holds the field.
                path.push(field.clone());
                read(&path, state, owner)?;
                state.access(&path[0], &path[1..], false);
            }
            if let Some((root, mut fields)) = borrowed_place(base) {
                if field_path(base).is_some() {
                    fields.push(field.clone());
                }
                state.access(root, &fields, true);
            }
        }
        _ => {
            let mut result = Ok(true);
            let elements = literal_elements(value);
            crate::core_ir::for_each_expr_child(value, &mut |child| {
                if matches!(result, Ok(true)) {
                    result = expression(
                        child,
                        state,
                        context,
                        owner,
                        loop_control.as_deref_mut(),
                        memo,
                    );
                    // An element of a tuple or an array literal takes ownership
                    // of a consuming value as soon as it is read, as a field of
                    // a record does, so `[s, s]` moves `s` twice.
                    if matches!(result, Ok(true))
                        && state.moving_calls.is_some()
                        && let Some(items) = elements
                        && items.iter().any(|item| std::ptr::eq(item, child))
                    {
                        result = state
                            .transfer(None, None, child, false, context.facts)
                            .map(|()| true);
                    }
                }
            });
            if !result? {
                return Ok(false);
            }
            // Zero drops the element and one moves it. Both evaluate it once.
            if state.moving_calls.is_some()
                && let Expr::Call { callee, args } = value
                && let Expr::Ident(name) = callee.as_ref()
                && name == crate::core_ir::ARRAY_REPEAT
                && let [element, count] = args.as_slice()
                && let Some(typ) = expr_type(element, context.facts, &state.types)
                && needs_transfer(&typ, context.facts)
            {
                if !matches!(count, Expr::IntLit(0 | 1)) && consumes_value(&typ, context.facts) {
                    let place = match element {
                        Expr::Ident(name) => format!(" `{name}`"),
                        _ => String::new(),
                    };
                    return Err(format!(
                        "array repeat requires a Copy element{place} in `{owner}`"
                    ));
                }
                state.transfer(None, None, element, false, context.facts)?;
            }
            if state.moving_calls.is_some()
                && let Expr::Call { callee, args } = value
                && let Expr::Ident(name) = callee.as_ref()
                && name == crate::core_ir::INDEX_ASSIGN_VALUE_FIRST
                && let [place, _, item] = args.as_slice()
                && let Some(typ) = expr_type(place, context.facts, &state.types)
                    .and_then(crate::core_ir::rust_arrays::indexed_element)
                && needs_transfer(&typ, context.facts)
            {
                // Assigning a consuming value into an element moves it.
                state.transfer(None, Some(&typ), item, false, context.facts)?;
            }
            if state.moving_calls.is_some()
                && let Expr::Call { callee, args } = value
                && let Expr::Ident(name) = callee.as_ref()
                && mutates_place(name)
                && let Some((root, field)) = args.first().and_then(borrowed_place)
            {
                if name == crate::core_ir::INDEX_ASSIGN_VALUE_FIRST
                    && let [_, _, item] = args.as_slice()
                {
                    state.write_projection(root, &field, item, context.facts);
                } else {
                    state.access(root, &field, true);
                }
            }
        }
    }
    let normal = completion_expr(value, &state.types, context).has(Completion::NORMAL);
    if normal && consume.is_some() {
        state.transfer(None, consume, value, false, context.facts)?;
    }
    Ok(normal)
}
/// The state inside a match arm. A binding of the pattern is initialized by
/// the match itself. Its type comes from the scrutinee when the engine knows
/// that type and the pattern fits it. Otherwise the binding has an unknown
/// type: a type the engine cannot derive is not a fault in the program.
fn pattern_state<'a>(
    pattern: &str,
    scrutinee: &Expr,
    state: &State<'a>,
    context: &CompletionContext<'_, '_>,
    owner: &str,
) -> Result<State<'a>, String> {
    let pattern = MatchPattern::parse(pattern).map_err(|error| {
        format!("definite-initialization-unsupported: match pattern in `{owner}`: {error}")
    })?;
    let bindings = match expr_type(scrutinee, context.facts, &state.types) {
        Some(typ) => pattern
            .typed_bindings(&typ, &|name| context.facts.structs.get(name).copied())
            .unwrap_or_else(|_| untyped_bindings(&pattern)),
        None => untyped_bindings(&pattern),
    };
    let mut result = state.clone();
    for (name, typ) in bindings {
        result.flow.unreadable.remove(&name);
        result.types.insert(name, typ);
    }
    Ok(result)
}

/// The variables a pattern binds, each with an unknown type.
fn untyped_bindings(pattern: &MatchPattern) -> Vec<(String, Typ)> {
    let mut names = Vec::new();
    bound_names(pattern, &mut names);
    names
        .into_iter()
        .map(|name| (name, Typ::Generic("_".into())))
        .collect()
}

/// The variables a pattern binds, by its shape alone.
fn bound_names(pattern: &MatchPattern, names: &mut Vec<String>) {
    match pattern {
        MatchPattern::IdentPat(name) => names.push(name.clone()),
        MatchPattern::TuplePat(items) | MatchPattern::ArrayPat(items) => {
            for item in items {
                bound_names(item, names);
            }
        }
        MatchPattern::StructPat { fields, .. } => {
            for (_, field) in fields {
                bound_names(field, names);
            }
        }
        MatchPattern::WildPat
        | MatchPattern::RestPat
        | MatchPattern::IntPat(_)
        | MatchPattern::StringPat(_)
        | MatchPattern::BoolPat(_) => {}
    }
}
fn statements(
    body: &[Stmt],
    state: &mut State,
    context: &CompletionContext<'_, '_>,
    owner: &str,
    mut loop_control: Option<&mut LoopControl<'_>>,
    memo: &mut LoopMemo,
) -> Result<bool, String> {
    for stmt in body {
        if !statement(
            stmt,
            state,
            context,
            owner,
            loop_control.as_deref_mut(),
            memo,
        )? {
            return Ok(false);
        }
    }
    Ok(true)
}
fn statement(
    stmt: &Stmt,
    state: &mut State,
    context: &CompletionContext<'_, '_>,
    owner: &str,
    mut loop_control: Option<&mut LoopControl<'_>>,
    memo: &mut LoopMemo,
) -> Result<bool, String> {
    match stmt {
        Stmt::Declare(name, typ) => {
            state.types.insert(name.clone(), typ.clone());
            state.flow.unreadable.insert(name.clone());
            Ok(true)
        }
        Stmt::Expr(Expr::Unary { op, expr }) if op == crate::core_ir::RUST_WRITE_ONCE => {
            let Expr::Ident(name) = expr.as_ref() else {
                return Err(unsupported(owner, "an invalid write-once binding"));
            };
            state.flow.write_once.insert(name.clone(), false);
            Ok(true)
        }
        Stmt::Let(name, annotation, value) => {
            if !expression(value, state, context, owner, loop_control, memo)? {
                return Ok(false);
            }
            let typ = annotation
                .clone()
                .or_else(|| expr_type(value, context.facts, &state.types));
            if state.moving_calls.is_some() {
                state.record_borrows(name, &[], value, context.facts);
                state.transfer(
                    Some(name),
                    typ.as_ref(),
                    value,
                    annotation.is_none(),
                    context.facts,
                )?;
            }
            if let Some(typ) = typ {
                state.types.insert(name.clone(), typ);
            }
            state.flow.moved_fields.retain(|path| path[0] != *name);
            state.flow.unreadable.remove(name);
            Ok(true)
        }
        Stmt::Assign(name, value) => {
            if !expression(value, state, context, owner, loop_control, memo)? {
                return Ok(false);
            }
            if let Some(written) = state.flow.write_once.get_mut(name)
                && std::mem::replace(written, true)
            {
                return Err(format!(
                    "cannot assign to immutable binding `{name}` in `{owner}`"
                ));
            }
            if state.moving_calls.is_some() && !matches!(value, Expr::Ident(src) if src == name) {
                state.access(name, &[], true);
                state
                    .flow
                    .loans
                    .retain(|loan| loan.holder != *name && loan.source != *name);
                let typ = state.types.get(name).cloned();
                // Reassignment replaces the value, not the binding's lifetime.
                state.record_borrows(name, &[], value, context.facts);
                state.transfer(Some(name), typ.as_ref(), value, false, context.facts)?;
            }
            state.flow.moved_fields.retain(|path| path[0] != *name);
            state.flow.unreadable.remove(name);
            Ok(true)
        }
        Stmt::Expr(value) => expression(value, state, context, owner, loop_control, memo),
        Stmt::Return(value) => {
            if let Some(value) = value {
                if !expression(value, state, context, owner, loop_control, memo)? {
                    return Ok(false);
                }
                if state.moving_calls.is_some()
                    && function_sig(context.facts, owner)
                        .is_some_and(|sig| rust_references::has_reference_proof(sig.ret))
                    && let Some(root) = crate::core_opt::place_root(value)
                    && (matches!(state.types.get(root), Some(Typ::String | Typ::Vector(_)))
                        || state.flow.loans.iter().any(|loan| {
                            loan.holder == root
                                && matches!(
                                    state.types.get(&loan.source),
                                    Some(Typ::String | Typ::Vector(_))
                                )
                        }))
                {
                    return Err(format!(
                        "reference to local storage `{root}` escapes `{owner}`"
                    ));
                }
            }
            Ok(false)
        }
        Stmt::Break => {
            if let Some(control) = loop_control {
                control
                    .breaks
                    .get_or_insert_default()
                    .merge(&state.flow, control.scope);
            }
            Ok(false)
        }
        Stmt::Continue => {
            if let Some(control) = loop_control {
                control.record_continue(state);
            }
            Ok(false)
        }
        Stmt::Throw(value) => {
            expression(value, state, context, owner, loop_control, memo)?;
            Ok(false)
        }
        Stmt::Propagate => Ok(true),
        Stmt::Try { body, catches } => {
            let entry = state.clone();
            let mut normal = Vec::new();
            let mut success = entry.clone();
            if statements(
                body,
                &mut success,
                context,
                owner,
                loop_control.as_deref_mut(),
                memo,
            )? {
                normal.push(success);
            }
            for catch in catches {
                // A call can throw before any preceding assignment completes.
                // Do not carry success-path writes into a handler's proof.
                let mut handler = entry.clone();
                let pattern = MatchPattern::parse(&catch.pattern)?;
                let binding = match &pattern {
                    MatchPattern::IdentPat(name) => Some(name.clone()),
                    _ => None,
                };
                match pattern {
                    MatchPattern::IdentPat(name) => {
                        handler.flow.unreadable.remove(&name);
                        handler.types.insert(name, Typ::Generic("_".into()));
                    }
                    MatchPattern::WildPat
                    | MatchPattern::IntPat(_)
                    | MatchPattern::BoolPat(_)
                    | MatchPattern::StringPat(_) => {}
                    _ => return Err(unsupported(owner, "an unowned exception pattern")),
                }
                if statements(
                    &catch.body,
                    &mut handler,
                    context,
                    owner,
                    loop_control.as_deref_mut(),
                    memo,
                )? {
                    // The caught value is a handler-local binding, even when
                    // its spelling shadows an uninitialized enclosing local.
                    if let Some(name) = binding {
                        if entry.flow.unreadable.contains(&name) {
                            handler.flow.unreadable.insert(name);
                        } else {
                            handler.flow.unreadable.remove(&name);
                        }
                    }
                    normal.push(handler);
                }
            }
            Ok(join(state, &normal))
        }
        Stmt::FieldAssign { base, name, value } => {
            // Reading the old field leaves the loans on its siblings alone.
            let mut target = None;
            if let Some(mut path) = field_path(base) {
                path.push(name.clone());
                // Writing a field restores it, but its parent must still exist.
                if state.flow.unreadable.contains(&path[0])
                    || state
                        .flow
                        .moved_fields
                        .iter()
                        .any(|p| path.len() > p.len() && path.starts_with(p))
                {
                    read(&path, state, owner)?;
                }
                state.access(&path[0], &path[1..], false);
                target = Some(path);
            } else if !expression(
                base,
                state,
                context,
                owner,
                loop_control.as_deref_mut(),
                memo,
            )? {
                return Ok(false);
            }
            let normal = expression(value, state, context, owner, loop_control, memo)?;
            if let Some(path) = target {
                state
                    .flow
                    .moved_fields
                    .retain(|moved| !moved.starts_with(&path));
            }
            // Assigning a consuming value moves it out of its source.
            if state.moving_calls.is_some()
                && let Some(typ) = field_type(base, name, context.facts, &state.types)
                && needs_transfer(&typ, context.facts)
            {
                state.transfer(None, Some(&typ), value, false, context.facts)?;
            }
            if let Some((root, mut fields)) = borrowed_place(base) {
                fields.push(name.clone());
                state.write_projection(root, &fields, value, context.facts);
            }
            Ok(normal)
        }
        Stmt::IndexAssign { base, index, value } => {
            for value in [base, index, value] {
                if !expression(
                    value,
                    state,
                    context,
                    owner,
                    loop_control.as_deref_mut(),
                    memo,
                )? {
                    return Ok(false);
                }
            }
            // Assigning a consuming value moves it out of its source.
            if state.moving_calls.is_some()
                && let Some(typ) = expr_type(base, context.facts, &state.types)
                && needs_transfer(&typ, context.facts)
            {
                state.transfer(None, Some(&typ), value, false, context.facts)?;
            }
            if let Some((root, field)) = borrowed_place(base) {
                state.write_projection(root, &field, value, context.facts);
            }
            Ok(true)
        }
        Stmt::If {
            cond,
            then_body,
            else_body,
        } => {
            if !expression(
                cond,
                state,
                context,
                owner,
                loop_control.as_deref_mut(),
                memo,
            )? {
                return Ok(false);
            }
            let truth = state.condition(cond);
            let left_live = truth != Some(false);
            let right_live = truth != Some(true);
            let mut left = state.clone();
            let mut right = state.clone();
            let left_normal = statements(
                then_body,
                &mut left,
                context,
                owner,
                if left_live {
                    loop_control.as_deref_mut()
                } else {
                    None
                },
                memo,
            )?;
            let right_normal = statements(
                else_body,
                &mut right,
                context,
                owner,
                if right_live { loop_control } else { None },
                memo,
            )?;
            let mut normal = Vec::new();
            if left_normal && left_live {
                normal.push(left);
            }
            if right_normal && right_live {
                normal.push(right);
            }
            Ok(join(state, &normal))
        }
        Stmt::Loop { kind, cond, body } => {
            let is_for = matches!(kind, crate::core_ir::LoopKind::For { .. });
            if is_for
                && let Some(iter) = cond
                && !expression(
                    iter,
                    state,
                    context,
                    owner,
                    loop_control.as_deref_mut(),
                    memo,
                )?
            {
                return Ok(false);
            }
            let loop_key = std::ptr::from_ref(stmt);
            let scope = &state.types;
            let mut header = state.clone();
            if let Some(previous) = memo.get(&loop_key) {
                header.flow.merge(previous, scope);
            }

            // The header only gains facts about a finite set of bindings.
            // Recheck until all paths through `continue` and fallthrough agree.
            loop {
                let mut after_cond = header.clone();
                let cond_truth = if !is_for && let Some(cond) = cond {
                    if !expression(
                        cond,
                        &mut after_cond,
                        context,
                        owner,
                        loop_control.as_deref_mut(),
                        memo,
                    )? {
                        return Ok(false);
                    }
                    after_cond.condition(cond)
                } else {
                    None
                };

                if cond_truth == Some(false) {
                    // Validate a dead body, but none of its exits reach the caller.
                    state.flow = after_cond.flow.clone();
                    statements(body, &mut after_cond, context, owner, None, memo)?;
                    return Ok(true);
                }

                let mut control = LoopControl {
                    scope,
                    breaks: None,
                    continues: Flow::default(),
                };
                let mut iteration = after_cond.clone();
                if let crate::core_ir::LoopKind::For { binding } = kind {
                    iteration.flow.unreadable.remove(binding);
                }
                let body_normal = statements(
                    body,
                    &mut iteration,
                    context,
                    owner,
                    Some(&mut control),
                    memo,
                )?;
                if body_normal {
                    control.record_continue(&iteration);
                }
                if header.flow.merge(&control.continues, scope) {
                    memo.insert(loop_key, header.flow.clone());
                    continue;
                }

                let mut exits = control.breaks;
                if is_for || (cond.is_some() && cond_truth != Some(true)) {
                    exits.get_or_insert_default().merge(&after_cond.flow, scope);
                }
                let Some(exits) = exits else { return Ok(false) };
                state.flow = exits;
                return Ok(true);
            }
        }
        Stmt::Match { scrutinee, arms } => {
            if !expression(
                scrutinee,
                state,
                context,
                owner,
                loop_control.as_deref_mut(),
                memo,
            )? {
                return Ok(false);
            }
            let mut normal = Vec::new();
            for arm in arms {
                let mut branch = pattern_state(&arm.pattern, scrutinee, state, context, owner)?;
                if let Some(guard) = &arm.guard
                    && !expression(
                        guard,
                        &mut branch,
                        context,
                        owner,
                        loop_control.as_deref_mut(),
                        memo,
                    )?
                {
                    continue;
                }
                if let Some(guard) = &arm.guard
                    && state.condition(guard) != Some(true)
                {
                    state.flow.merge(&branch.flow, &state.types);
                }
                if arm.guard.as_ref().and_then(|expr| state.condition(expr)) != Some(false)
                    && statements(
                        &arm.body,
                        &mut branch,
                        context,
                        owner,
                        loop_control.as_deref_mut(),
                        memo,
                    )?
                {
                    normal.push(branch);
                }
            }
            let (_, pending) = completion_match_with_fallthrough(
                scrutinee,
                arms.iter().map(|arm| {
                    (
                        arm.pattern.as_str(),
                        arm.guard.as_ref(),
                        CompletionArm::Body(&arm.body),
                    )
                }),
                &state.types,
                context,
            );
            if pending {
                normal.push(state.clone());
            }
            Ok(join(state, &normal))
        }
    }
}

// The record the frontend generates for a closure's captures is named
// `__closure_<number>_captures`. A user record keeps its own rules.
fn closure_captures(name: &str) -> bool {
    name.strip_prefix("__closure_")
        .and_then(|rest| rest.strip_suffix("_captures"))
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|digit| digit.is_ascii_digit()))
}

fn consumes_value(typ: &Typ, facts: &ModuleFacts<'_>) -> bool {
    fn copy_payload(typ: &Typ, facts: &ModuleFacts<'_>) -> bool {
        match typ {
            Typ::Int | Typ::Bool | Typ::Float | Typ::Void => true,
            Typ::Named(name) => {
                crate::core_ir::rust_integer_type_name(name).is_some()
                    || crate::core_ir::rust_floats::kind(typ).is_some()
                    || rust_references::shared_view(typ)
                    || rust_options::payload(name).is_some_and(|inner| copy_payload(&inner, facts))
                    || crate::core_ir::tuples::fields(name).is_some_and(|fields| {
                        fields.iter().all(|(_, field)| copy_payload(field, facts))
                    })
                    || facts
                        .declared_functions
                        .contains(format!("{name}::{}", rust_references::COPY_ENUM).as_str())
                    || facts
                        .declared_functions
                        .contains(format!("{name}::{}", rust_references::COPY_RECORD).as_str())
            }
            _ => false,
        }
    }
    let Typ::Named(name) = typ else {
        return matches!(typ, Typ::Vector(_) | Typ::String);
    };
    if let Some(payload) = rust_options::payload(name) {
        return !copy_payload(&payload, facts);
    }
    if let Some(fields) = result_fields(name) {
        return fields.iter().any(|(_, field)| !copy_payload(field, facts));
    }
    // Only a record the source declares is a source value. The records the
    // frontend generates for closures, tuples and collections are not.
    if name.contains('#')
        || closure_captures(name)
        || crate::core_ir::tuples::fields(name).is_some()
        || crate::core_ir::rust_arrays::decode(name).is_some()
    {
        return false;
    }
    // A declared record moves unless a copy function proves that it is Copy.
    facts.structs.contains_key(name.as_str()) && !copy_payload(typ, facts)
}

/// Run after Rust method lookup, while both source parameter types and Copy
/// providers are still present. A move cancels initialization until assignment.
pub(crate) fn retain_rust_move_proofs(module: &mut UnifiedModule) {
    use crate::core_ir::type_proofs::ResolutionFailure;
    // A function may rely on a 'static input only if its callers supply one.
    // Collect the markers before walking any body, including forward calls.
    let mut static_params = HashMap::<_, Vec<usize>>::new();
    for decl in &mut module.decls {
        if let Decl::Function {
            name, params, body, ..
        } = decl
        {
            body.retain(|stmt| {
                if let Stmt::Expr(Expr::Unary { op, expr }) = stmt
                    && op == rust_references::STATIC_PARAMETER
                    && let Expr::Ident(param) = expr.as_ref()
                    && let Some(slot) = params.iter().position(|(p, _)| p == param)
                {
                    static_params.entry(name.clone()).or_default().push(slot);
                    return false;
                }
                true
            });
        }
    }
    let option_views = module.decls.iter().any(|decl| {
        matches!(decl, Decl::Struct { name, .. } if rust_options::payload(name)
            .is_some_and(|typ| rust_references::has_reference_proof(&typ)))
    });
    let facts = module_type_facts(module);
    let check_static = !static_params.is_empty()
        || facts.functions.iter().any(|(name, sig)| {
            name.ends_with(rust_references::COPY_RECORD) && sig.params.len() > 1
        });
    let moving_calls: HashMap<_, _> = facts
        .functions
        .iter()
        .filter_map(|(&name, signature)| {
            let required = static_params.remove(name).unwrap_or_default();
            (!required.is_empty()
                || signature.params.iter().any(|(_, typ)| {
                    needs_transfer(typ, &facts)
                        || array_borrow(typ) == Some(true)
                        || mutable_record(typ)
                }))
            .then_some((name, required))
        })
        .collect();
    let context = std::cell::OnceCell::new();
    let mut failures = Vec::new();
    let mut declarations = Vec::new();
    for (index, decl) in module.decls.iter().enumerate() {
        let Decl::Function {
            name, params, body, ..
        } = decl
        else {
            continue;
        };
        let mut used = HashSet::new();
        crate::core_bindings::reserve_body(body, &mut used);
        let may_reborrow = option_views
            && (params
                .iter()
                .any(|(_, typ)| rust_references::has_reference_proof(typ))
                || body.iter().any(|stmt| {
                    matches!(stmt, Stmt::Let(_, _, Expr::Unary { op, .. })
                if rust_references::value_kind(op) == Some(true))
                }));
        let may_own = params.iter().any(|(_, typ)| needs_transfer(typ, &facts))
            || body.iter().any(|stmt| match stmt {
                Stmt::Let(_, Some(typ), _) => needs_transfer(typ, &facts),
                Stmt::Let(_, None, value) => {
                    expr_type(value, &facts, &HashMap::new())
                        .is_some_and(|typ| needs_transfer(&typ, &facts))
                        || literal_elements(value).is_some_and(|items| {
                            items.iter().any(|item| {
                                expr_type(item, &facts, &HashMap::new())
                                    .is_some_and(|typ| needs_transfer(&typ, &facts))
                            })
                        })
                }
                _ => false,
            });
        // A binding of a view records a loan, so a later write to its owner
        // needs this proof even when nothing else in the function moves.
        let may_view = body.iter().any(|stmt| match stmt {
            Stmt::Let(_, Some(typ), value) => holds_view(typ) || borrows_a_place(value),
            Stmt::FieldAssign { value, .. } => borrows_a_place(value),
            Stmt::Let(_, None, value) | Stmt::Assign(_, value) => {
                borrows_a_place(value)
                    || expr_type(value, &facts, &HashMap::new()).is_some_and(|typ| holds_view(&typ))
            }
            _ => false,
        });
        if body_has_declaration(body) {
            declarations.push(index);
        } else if !may_reborrow
            && !may_own
            && !may_view
            && !used.iter().any(|name| {
                name.starts_with("#option-try-")
                    || moving_calls.contains_key(name.as_str())
                    || mutates_place(name)
                    || matches!(
                        name.as_str(),
                        crate::core_ir::rust_arrays::SLICE_FROM
                            | crate::core_ir::rust_arrays::TO_VEC
                            | crate::core_ir::rust_arrays::JOIN_STRINGS
                    )
                    || facts
                        .functions
                        .get(name.as_str())
                        .is_some_and(|sig| matches!(sig.ret, Typ::Vector(_) | Typ::String))
            })
        {
            continue;
        }
        let lifetimes = RefCell::new(StaticBorrows::default());
        let mut state = State {
            types: params.iter().cloned().collect(),
            moving_calls: Some(&moving_calls),
            lifetimes: check_static.then_some(&lifetimes),
            ..State::default()
        };
        let required = moving_calls.get(name.as_str());
        for (index, (param, typ)) in params.iter().enumerate() {
            if check_static
                && (holds_view(typ)
                    || matches!(typ, Typ::Named(name) if facts.structs.contains_key(name.as_str())))
                && !required.is_some_and(|slots| slots.contains(&index))
            {
                lifetimes.borrow_mut().local.insert(vec![param.clone()]);
            }
        }
        let context = context.get_or_init(|| CompletionContext::new(module, &facts));
        if let Err(reason) = statements(body, &mut state, context, name, None, &mut LoopMemo::new())
            .and_then(|_| lifetimes.borrow().check())
        {
            failures.push((index, ResolutionFailure::Unsupported(reason).symbol()));
        }
    }
    for index in declarations {
        crate::core_opt::map_decl_exprs_mut(&mut module.decls[index..=index], &mut |expr| {
            if matches!(expr, Expr::Unary { op, .. } if op == crate::core_ir::RUST_WRITE_ONCE) {
                *expr = Expr::UnitLit;
            }
        });
    }
    for (index, failure) in failures {
        if let Decl::Function { body, .. } = &mut module.decls[index] {
            body.insert(0, Stmt::Expr(Expr::Ident(failure)));
        }
    }
}

fn errors_in_declarations(decls: &[Decl]) -> (HashMap<String, String>, HashMap<String, String>) {
    if !has_declaration(decls) {
        return (HashMap::new(), HashMap::new());
    }
    let mut view = UnifiedModule::new(decls.to_vec());
    crate::core_bindings::normalize_decls(&mut view.decls);
    // Match production ordering while reusing only the structural class phase:
    // no folding, lowering or DCE may erase an obligation before this proof.
    if view
        .decls
        .iter()
        .any(|decl| matches!(decl, Decl::Class { .. }))
    {
        crate::lower_core::desugar_class_declarations(&mut view);
        crate::core_bindings::normalize_decls(&mut view.decls);
    }
    let functions: HashSet<_> = view
        .decls
        .iter()
        .filter_map(|decl| match decl {
            Decl::Function { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect();
    let globals: HashSet<_> = view
        .decls
        .iter()
        .filter_map(|decl| match decl {
            Decl::Global { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect();
    let nodes: HashSet<_> = functions.union(&globals).cloned().collect();
    let mut edges = HashMap::new();
    for decl in &mut view.decls {
        let name = match decl {
            Decl::Function { name, .. } | Decl::Global { name, .. } => name.clone(),
            _ => continue,
        };
        let references = std::cell::RefCell::new(HashSet::new());
        crate::core_bindings::rewrite_nominal_names(
            std::slice::from_mut(decl),
            &|_| None,
            &|name| {
                if nodes.contains(name) {
                    references.borrow_mut().insert(name.to_string());
                }
                None
            },
        );
        edges.insert(name, references.into_inner());
    }
    // Initialization consumes existing type facts, not a new whole-module
    // namespace policy. Normal verifier checks retain their own obligations.
    let facts = module_type_facts(&view);
    let context = CompletionContext::new(&view, &facts);
    let global_types: HashMap<_, _> = facts
        .globals
        .iter()
        .map(|(name, global)| (name.to_string(), global.typ.clone()))
        .collect();
    let mut errors = HashMap::new();
    for decl in &view.decls {
        let result = match decl {
            Decl::Function {
                name, params, body, ..
            } if body_has_declaration(body) => {
                let mut state = State {
                    types: global_types.clone(),
                    ..State::default()
                };
                state.types.extend(params.iter().cloned());
                let mut memo = LoopMemo::new();
                statements(body, &mut state, &context, name, None, &mut memo)
                    .err()
                    .map(|error| (name.clone(), error))
            }
            Decl::Global {
                name,
                init: Some(value),
                ..
            } if expression_has_declaration(value) => {
                let mut state = State {
                    types: global_types.clone(),
                    ..State::default()
                };
                let mut memo = LoopMemo::new();
                expression(
                    value,
                    &mut state,
                    &context,
                    &format!("global {name}"),
                    None,
                    &mut memo,
                )
                .err()
                .map(|error| (name.clone(), error))
            }
            _ => None,
        };
        if let Some((name, error)) = result {
            errors.insert(name, error);
        }
    }
    // Use normalized lexical references, as the retained type-proof query does.
    // This is dependency propagation only: unrelated globals are not roots.
    loop {
        let mut changes = Vec::new();
        for (name, references) in &edges {
            let next = references
                .iter()
                .filter_map(|target| errors.get(target))
                .chain(errors.get(name))
                .min()
                .cloned();
            if next.as_ref() != errors.get(name)
                && let Some(error) = next
            {
                changes.push((name.clone(), error));
            }
        }
        if changes.is_empty() {
            break;
        }
        errors.extend(changes);
    }
    let global_errors = errors
        .iter()
        .filter(|(name, _)| globals.contains(*name))
        .map(|(name, error)| (name.clone(), error.clone()))
        .collect();
    errors.retain(|name, _| functions.contains(name));
    (errors, global_errors)
}
/// Errors keyed by real function names, including actual initializer/callable
/// dependencies. Callers choose executable/export roots; no dummy roots.
pub(crate) fn initialization_errors_by_function(decls: &[Decl]) -> HashMap<String, String> {
    errors_in_declarations(decls).0
}
pub(crate) fn initialization_errors_by_global(decls: &[Decl]) -> HashMap<String, String> {
    errors_in_declarations(decls).1
}
/// Direct whole-module emission treats all emitted functions/initializers as
/// roots. Owned executable selection instead uses the function error query.
pub(crate) fn check_definite_initialization(module: &UnifiedModule) -> Result<(), String> {
    check_definite_initialization_of(module, &|_| true)
}

/// `check_definite_initialization` for the functions and globals `live` names.
/// A declaration the entry cannot reach is not compiled into the executable,
/// so a read before assignment there cannot run.
pub(crate) fn check_definite_initialization_of(
    module: &UnifiedModule,
    live: &impl Fn(&str) -> bool,
) -> Result<(), String> {
    let (functions, globals) = errors_in_declarations(&module.decls);
    let mut beyond = 0;
    let mut errors: Vec<_> = functions
        .into_iter()
        .map(|(name, error)| (name, error, "function"))
        .chain(
            globals
                .into_iter()
                .map(|(name, error)| (name, error, "global")),
        )
        .filter_map(|(name, error, kind)| {
            if live(&name) {
                Some((format!("{kind} {name}"), error))
            } else {
                beyond += 1;
                None
            }
        })
        .collect();
    errors.sort_by(|left, right| left.0.cmp(&right.0));
    if beyond > 0 {
        eprintln!(
            "in: {beyond} declarations the entry cannot reach read a variable before assignment"
        );
    }
    match errors.into_iter().next() {
        Some((_, error)) => Err(error),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rust_contract(source: &str) -> Result<(), String> {
        let module = crate::compiler::rust_front::parse_rust_artifact_source(source, "moves")
            .unwrap()
            .semantic;
        let module =
            crate::typecheck::normalize_module(crate::parser_registry::ParserId::Rust, &module);
        crate::core_ir_verifier::check_execution_contracts(&module)
    }

    #[test]
    fn some_moves_owned_payloads_only() {
        rust_contract("fn main()->i64 { let s=42i64; let wrapped=Some(s); s }").unwrap();
        let error = rust_contract(
            r#"fn main()->i64 { let s=String::from("hi"); let wrapped=Some(s); s.len() as i64 }"#,
        )
        .unwrap_err();
        assert!(error.contains("moved or uninitialized `s`"), "{error}");
    }

    #[test]
    fn consuming_arguments_move_the_selected_result() {
        for argument in [
            "if flag { s } else { t }",
            "match flag { true => s, false => t }",
            "{ s }",
        ] {
            let check = |reset: &str| {
                rust_contract(&format!(
                    r#"fn take(value:String) {{}}
                       fn apply(flag:bool, mut s:String, t:String)->i64 {{
                           take({argument}); {reset} s.len() as i64
                       }}"#
                ))
            };
            check(r#"s=String::from("new");"#).unwrap();
            let error = check("").unwrap_err();
            assert!(
                error.contains("moved or uninitialized `s`"),
                "{argument}: {error}"
            );
        }
    }

    #[test]
    fn consuming_branches_move_only_the_unborrowed_string() {
        for argument in [
            "if flag { t } else { r = &t; s }",
            "{ match flag { true => t, false => { r = &t; s } } }",
        ] {
            rust_contract(&format!(
                "fn take(value: String) {{}}
                 fn apply(flag: bool, s: String, t: String) -> i64 {{
                     let mut r = &s;
                     take({argument});
                     r.len() as i64
                 }}"
            ))
            .unwrap();
        }
    }

    #[test]
    fn wrapping_a_named_mutable_reference_preserves_the_loan_and_moves_it() {
        let check = |tail: &str| {
            rust_contract(&format!(
                "fn main()->i64 {{ let mut v=vec![42u8]; let r=&mut v[0];
                let saved=Some(r); let forwarded=saved; {tail} }}"
            ))
        };
        check("let n=forwarded.is_some(); v.push(7); if n {42} else {0}").unwrap();
        for (tail, name) in [
            ("*r as i64", "r"),
            (
                "v.push(7); if forwarded.is_some() {42} else {0}",
                "forwarded",
            ),
        ] {
            let error = check(tail).unwrap_err();
            assert!(
                error.contains(&format!("moved or uninitialized `{name}`")),
                "{error}"
            );
        }
    }

    #[test]
    fn moving_a_field_preserves_its_siblings_only() {
        let check = |tail: &str| {
            rust_contract(&format!(
                "struct Pair {{ a:String, b:String }} fn take(value:String) {{}}
             fn apply(mut p:Pair)->i64 {{ take({{ p.a }}); {tail} }}"
            ))
        };
        check("p.b.len() as i64").unwrap();
        check(r#"p.a=String::from("ok"); let whole=p; whole.a.len() as i64"#).unwrap();
        for tail in ["p.a.len() as i64", "let whole=p; whole.b.len() as i64"] {
            let error = check(tail).unwrap_err();
            assert!(error.contains("moved or uninitialized `p.a`"), "{error}");
        }
    }

    #[test]
    fn forwarded_optional_borrow_keeps_its_owner() {
        let check = |tail: &str| {
            rust_contract(&format!(
                "fn main()->i64 {{ let mut v=vec![42u8]; let saved=Some(&mut v[0]); let forwarded=saved; {tail} }}"
            ))
        };
        check("let n=forwarded.is_some(); v.push(7); if n {42} else {0}").unwrap();
        let error = check("v.push(7); if forwarded.is_some() {42} else {0}").unwrap_err();
        assert!(
            error.contains("moved or uninitialized `forwarded`"),
            "{error}"
        );
    }

    #[test]
    fn consuming_block_argument_only_leaves_the_destination_readable() {
        let check = |read: &str| {
            rust_contract(&format!(
                r#"fn take(p:String)->String {{ p }} fn main()->i64 {{ let p=String::from("dir"); let destination=take({{ p }}); {read}.len() as i64 }}"#
            ))
        };
        check("destination").unwrap();
        let error = check("p").unwrap_err();
        assert!(error.contains("moved or uninitialized `p`"), "{error}");
    }

    #[test]
    fn shared_reborrow_keeps_the_vector_owner() {
        let check = |tail: &str| {
            rust_contract(&format!(
                "fn main()->i64 {{ let mut v=vec![42u8]; let first=&v[0]; let second=&*first; {tail} }}"
            ))
        };
        check("let n=*second; v.push(7); n as i64").unwrap();
        let error = check("v.push(7); *second as i64").unwrap_err();
        assert!(error.contains("moved or uninitialized `second`"), "{error}");
    }

    #[test]
    fn shared_reborrow_cannot_return_local_string_storage() {
        let error = rust_contract(
            r#"fn escape() -> &'static String {
                let s = String::from("local");
                let view = &s;
                let outer = &view;
                *outer
            }"#,
        )
        .unwrap_err();
        assert!(error.contains("reference to local storage"), "{error}");
    }

    #[test]
    fn chained_shared_reborrows_preserve_each_possible_owner_and_field() {
        let check = |target: &str| {
            rust_contract(&format!(
                "struct Buffer {{ bytes: Vec<u8>, extra: Vec<u8> }}
                 fn apply(flag: bool, mut a: Buffer, mut b: Buffer) -> i64 {{
                     let first = if flag {{ &a.bytes[0] }} else {{ &b.extra[0] }};
                     let second = &*first;
                     let third = &*second;
                     {target}.push(7);
                     *third as i64
                 }}"
            ))
        };
        for target in ["a.extra", "b.bytes"] {
            check(target).unwrap();
        }
        for target in ["a.bytes", "b.extra"] {
            let error = check(target).unwrap_err();
            assert!(
                error.contains("moved or uninitialized `third`"),
                "{target}: {error}"
            );
        }
    }

    fn function(name: &str, body: Vec<Stmt>) -> Decl {
        Decl::Function {
            name: name.into(),
            params: vec![("flag".into(), Typ::Bool)],
            ret: Typ::Int,
            body,
            type_params: vec![],
        }
    }
    fn declare() -> Stmt {
        Stmt::Declare("value".into(), Typ::Int)
    }
    fn assign() -> Stmt {
        Stmt::Assign("value".into(), Expr::IntLit(42))
    }
    fn result() -> Stmt {
        Stmt::Return(Some(Expr::Ident("value".into())))
    }
    fn condition(left: Vec<Stmt>, right: Vec<Stmt>) -> Stmt {
        Stmt::If {
            cond: Expr::Ident("flag".into()),
            then_body: left,
            else_body: right,
        }
    }
    fn module(body: Vec<Stmt>) -> UnifiedModule {
        UnifiedModule::new(vec![function("apply", body)])
    }
    fn check(body: Vec<Stmt>) -> Result<(), String> {
        check_definite_initialization(&module(body))
    }
    fn expect_uninitialized(body: Vec<Stmt>) {
        let error = check(body).unwrap_err();
        assert!(
            error.contains("definite-initialization: read of"),
            "{error}"
        );
    }
    #[test]
    fn literal_comparisons_preserve_initialization_without_width_assumptions() {
        let comparison = |op: &str, left, right| Expr::Binary {
            op: op.into(),
            lhs: Box::new(Expr::IntLit(left)),
            rhs: Box::new(Expr::IntLit(right)),
        };
        for (op, left, right, truth) in [("!=", 1, 0, true), ("==", 1, 0, false)] {
            let cond = comparison(op, left, right);
            assert_eq!(known_boolean(&cond), Some(truth));
            check(vec![
                declare(),
                Stmt::If {
                    cond: cond.clone(),
                    then_body: if truth { vec![assign()] } else { vec![] },
                    else_body: if truth { vec![] } else { vec![assign()] },
                },
                result(),
            ])
            .unwrap();
            expect_uninitialized(vec![
                declare(),
                Stmt::If {
                    cond,
                    then_body: if truth { vec![] } else { vec![assign()] },
                    else_body: if truth { vec![assign()] } else { vec![] },
                },
                result(),
            ]);
        }
        assert_eq!(known_boolean(&comparison("!=", 1_i64 << 32, 0)), None);
        assert_eq!(known_boolean(&Expr::Ident("flag".into())), None);
        let infinite = Stmt::Loop {
            kind: crate::core_ir::LoopKind::While,
            cond: Some(comparison("!=", 1, 0)),
            body: vec![],
        };
        check(vec![
            declare(),
            condition(vec![assign()], vec![infinite]),
            result(),
        ])
        .unwrap();
        check(vec![
            declare(),
            Stmt::Match {
                scrutinee: Expr::Ident("flag".into()),
                arms: vec![crate::core_ir::MatchArm {
                    pattern: "_".into(),
                    guard: Some(comparison("!=", 1, 0)),
                    body: vec![assign()],
                }],
            },
            result(),
        ])
        .unwrap();
    }
    #[test]
    fn declarations_accept_unused_linear_both_branch_and_returning_branch_paths() {
        for body in [
            vec![declare(), Stmt::Return(Some(Expr::IntLit(42)))],
            vec![declare(), assign(), result()],
            vec![
                declare(),
                condition(vec![assign()], vec![assign()]),
                result(),
            ],
            vec![
                declare(),
                condition(vec![Stmt::Return(Some(Expr::IntLit(42)))], vec![assign()]),
                result(),
            ],
        ] {
            let module = module(body);
            check_definite_initialization(&module).unwrap();
            let report = verify_module(
                &module,
                &VerifyOptions {
                    entry: None,
                    require_entry: false,
                },
            );
            assert!(report.ok, "{report:?}");
            crate::typecheck::TypeChecker::new()
                .check_module(&module)
                .unwrap();
        }
    }
    #[test]
    fn declarations_reject_read_partial_branch_zero_iteration_loop_and_self_read_rhs() {
        expect_uninitialized(vec![declare(), result()]);
        expect_uninitialized(vec![declare(), condition(vec![assign()], vec![]), result()]);
        expect_uninitialized(vec![
            declare(),
            Stmt::Loop {
                kind: crate::core_ir::LoopKind::While,
                cond: Some(Expr::Ident("flag".into())),
                body: vec![assign()],
            },
            result(),
        ]);
        expect_uninitialized(vec![
            declare(),
            Stmt::Assign(
                "value".into(),
                Expr::Binary {
                    op: "+".into(),
                    lhs: Box::new(Expr::Ident("value".into())),
                    rhs: Box::new(Expr::IntLit(1)),
                },
            ),
            result(),
        ]);
    }
    #[test]
    fn block_shadowing_cannot_initialize_the_enclosing_declaration() {
        let inner = Stmt::Expr(Expr::Block {
            body: vec![declare(), assign()],
            result: Some(Box::new(Expr::IntLit(42))),
        });
        expect_uninitialized(vec![declare(), inner, result()]);
        let unused_inner = Stmt::Expr(Expr::Block {
            body: vec![declare()],
            result: Some(Box::new(Expr::IntLit(42))),
        });
        check(vec![declare(), assign(), unused_inner, result()]).unwrap();
    }
    #[test]
    fn match_initialization_uses_existing_exhaustiveness_and_checks_guards() {
        let arm = |pattern: &str, guard: Option<Expr>, body: Vec<Stmt>| crate::core_ir::MatchArm {
            pattern: pattern.into(),
            guard,
            body,
        };
        let matched = |arms| Stmt::Match {
            scrutinee: Expr::Ident("flag".into()),
            arms,
        };
        check(vec![
            declare(),
            matched(vec![
                arm("true", None, vec![assign()]),
                arm("false", None, vec![assign()]),
            ]),
            result(),
        ])
        .unwrap();
        check(vec![
            declare(),
            matched(vec![
                arm("true", None, vec![Stmt::Return(Some(Expr::IntLit(42)))]),
                arm("false", None, vec![assign()]),
            ]),
            result(),
        ])
        .unwrap();
        expect_uninitialized(vec![
            declare(),
            matched(vec![arm("true", None, vec![assign()])]),
            result(),
        ]);
        expect_uninitialized(vec![
            declare(),
            matched(vec![
                arm(
                    "true",
                    Some(Expr::Binary {
                        op: "==".into(),
                        lhs: Box::new(Expr::Ident("value".into())),
                        rhs: Box::new(Expr::IntLit(0)),
                    }),
                    vec![assign()],
                ),
                arm("_", None, vec![assign()]),
            ]),
            result(),
        ]);
    }
    #[test]
    fn a_pattern_binds_by_its_shape_when_its_type_cannot_be_derived() {
        let arm = |pattern: &str, body: Vec<Stmt>| crate::core_ir::MatchArm {
            pattern: pattern.into(),
            guard: None,
            body,
        };
        let matched = |scrutinee: Expr, bound: Vec<Stmt>| Stmt::Match {
            scrutinee,
            arms: vec![arm("Row { value: found }", bound), arm("_", vec![assign()])],
        };
        let reading_bound = || vec![Stmt::Assign("value".into(), Expr::Ident("found".into()))];
        let reading_early = || vec![Stmt::Expr(Expr::Ident("value".into())), assign()];
        // `external` has no signature here, so the scrutinee has no known
        // type. In the second match the known type does not fit the pattern.
        let unknown = Expr::Call {
            callee: Box::new(Expr::Ident("external".into())),
            args: vec![],
        };
        for scrutinee in [unknown, Expr::BoolLit(true)] {
            check(vec![
                declare(),
                matched(scrutinee.clone(), reading_bound()),
                result(),
            ])
            .unwrap();
            expect_uninitialized(vec![
                declare(),
                matched(scrutinee, reading_early()),
                result(),
            ]);
        }
    }
    #[test]
    fn conditional_and_short_circuit_assignments_do_not_initialize_skipped_paths() {
        let writes = || Expr::Block {
            body: vec![assign()],
            result: Some(Box::new(Expr::BoolLit(true))),
        };
        check(vec![
            declare(),
            Stmt::Expr(Expr::Conditional {
                cond: Box::new(Expr::Ident("flag".into())),
                then_expr: Box::new(writes()),
                else_expr: Box::new(writes()),
            }),
            result(),
        ])
        .unwrap();
        expect_uninitialized(vec![
            declare(),
            Stmt::Expr(Expr::Binary {
                op: "&&".into(),
                lhs: Box::new(Expr::Ident("flag".into())),
                rhs: Box::new(writes()),
            }),
            result(),
        ]);
    }
    #[test]
    fn exception_paths_join_only_normal_initialized_completions() {
        for statement in [
            Stmt::Try {
                body: vec![],
                catches: vec![],
            },
            Stmt::Throw(Expr::IntLit(1)),
            Stmt::Propagate,
        ] {
            check(vec![
                declare(),
                statement,
                Stmt::Return(Some(Expr::IntLit(42))),
            ])
            .unwrap();
        }
        for handler in [vec![Stmt::Throw(Expr::IntLit(7))], vec![assign()]] {
            check(vec![
                declare(),
                Stmt::Try {
                    body: vec![assign()],
                    catches: vec![crate::core_ir::CatchArm {
                        pattern: "err".into(),
                        body: handler,
                    }],
                },
                result(),
            ])
            .unwrap();
        }
        expect_uninitialized(vec![declare(), Stmt::Throw(Expr::Ident("value".into()))]);
        for handler in [vec![], vec![result()]] {
            expect_uninitialized(vec![
                declare(),
                Stmt::Try {
                    body: vec![assign()],
                    catches: vec![crate::core_ir::CatchArm {
                        pattern: "err".into(),
                        body: handler,
                    }],
                },
                result(),
            ]);
        }
        for handler in [vec![], vec![assign()]] {
            expect_uninitialized(vec![
                declare(),
                Stmt::Try {
                    body: vec![assign()],
                    catches: vec![crate::core_ir::CatchArm {
                        pattern: "value".into(),
                        body: handler,
                    }],
                },
                result(),
            ]);
        }
        let error = check(vec![
            declare(),
            Stmt::Expr(Expr::Closure {
                params: vec![],
                ret: Typ::Int,
                body: vec![Stmt::Return(Some(Expr::IntLit(42)))],
                captures: vec![],
            }),
            Stmt::Return(Some(Expr::IntLit(42))),
        ])
        .unwrap_err();
        assert!(
            error.starts_with("definite-initialization-unsupported:"),
            "{error}"
        );
    }
    #[test]
    fn unused_invalid_global_is_not_a_function_root_but_real_initializer_dependencies_propagate() {
        let bad = Expr::Block {
            body: vec![declare()],
            result: Some(Box::new(Expr::Ident("value".into()))),
        };
        let declarations = vec![
            Decl::Global {
                name: "bad".into(),
                typ: Typ::Int,
                init: Some(Box::new(bad)),
                mutable: false,
                constant_value: false,
            },
            function("clean", vec![Stmt::Return(Some(Expr::IntLit(42)))]),
            function(
                "reader",
                vec![Stmt::Return(Some(Expr::Ident("bad".into())))],
            ),
            function(
                "shadow",
                vec![
                    Stmt::Let("bad".into(), Some(Typ::Int), Expr::IntLit(42)),
                    Stmt::Return(Some(Expr::Ident("bad".into()))),
                ],
            ),
        ];
        let errors = initialization_errors_by_function(&declarations);
        assert!(errors.contains_key("reader"));
        assert!(!errors.contains_key("clean"));
        assert!(!errors.contains_key("shadow"));
        assert!(initialization_errors_by_global(&declarations).contains_key("bad"));
        assert!(check_definite_initialization(&UnifiedModule::new(declarations)).is_err());
    }
    #[test]
    fn declaration_annotations_preserve_generic_deferral_and_existing_metadata_type_facts() {
        let generic = Typ::Generic("T".into());
        check(vec![
            Stmt::Declare("unused".into(), generic),
            Stmt::Return(Some(Expr::IntLit(42))),
        ])
        .unwrap();
        let declarations = vec![
            function("linear", vec![declare(), assign(), result()]),
            function("bad", vec![declare(), result()]),
        ];
        let checked = crate::typecheck::TypeChecker::new().checked_inline_functions(&declarations);
        assert!(checked.contains("linear"));
        assert!(!checked.contains("bad"));
    }
    #[test]
    fn ordinary_programs_do_not_gain_new_type_or_control_flow_requirements() {
        let declarations = vec![function(
            "ordinary",
            vec![Stmt::Return(Some(Expr::Ident("missing".into())))],
        )];
        assert!(initialization_errors_by_function(&declarations).is_empty());
    }
}

#[cfg(test)]
mod class_tests {
    use super::*;
    fn class(body: Vec<Stmt>) -> Decl {
        Decl::Class {
            name: "Row".into(),
            fields: vec![],
            methods: vec![Decl::Function {
                name: "apply".into(),
                params: vec![],
                ret: Typ::Int,
                body,
                type_params: vec![],
            }],
            visibility: crate::core_ir::Visibility::Pub,
            extends: None,
            implements: vec![],
            type_params: vec![],
        }
    }
    #[test]
    fn class_declarations_use_the_existing_method_phase_without_losing_initialization_proof() {
        let bad = UnifiedModule::new(vec![class(vec![
            Stmt::Declare("value".into(), Typ::Int),
            Stmt::Return(Some(Expr::Ident("value".into()))),
        ])]);
        let errors = initialization_errors_by_function(&bad.decls);
        assert!(errors.contains_key("Row_apply"), "{errors:?}");
        assert!(
            check_definite_initialization(&bad)
                .unwrap_err()
                .contains("before assignment")
        );
        let good = UnifiedModule::new(vec![class(vec![
            Stmt::Declare("value".into(), Typ::Int),
            Stmt::Assign("value".into(), Expr::IntLit(42)),
            Stmt::Return(Some(Expr::Ident("value".into()))),
        ])]);
        check_definite_initialization(&good).unwrap();
    }
}

#[cfg(test)]
mod completion_tests {
    use super::*;
    #[test]
    fn a_nonreturning_callee_excludes_the_branch_from_the_normal_initialization_join() {
        let module = UnifiedModule::new(vec![
            Decl::Function {
                name: "halt".into(),
                params: vec![],
                ret: Typ::Void,
                body: vec![Stmt::Loop {
                    kind: crate::core_ir::LoopKind::Infinite,
                    cond: None,
                    body: vec![],
                }],
                type_params: vec![],
            },
            Decl::Function {
                name: "apply".into(),
                params: vec![("flag".into(), Typ::Bool)],
                ret: Typ::Int,
                body: vec![
                    Stmt::Declare("value".into(), Typ::Int),
                    Stmt::If {
                        cond: Expr::Ident("flag".into()),
                        then_body: vec![Stmt::Expr(Expr::Call {
                            callee: Box::new(Expr::Ident("halt".into())),
                            args: vec![],
                        })],
                        else_body: vec![Stmt::Assign("value".into(), Expr::IntLit(42))],
                    },
                    Stmt::Return(Some(Expr::Ident("value".into()))),
                ],
                type_params: vec![],
            },
        ]);
        check_definite_initialization(&module).unwrap();
    }
}
