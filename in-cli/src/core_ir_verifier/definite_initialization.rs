//! Source-local initialization proof for explicit declarations and Rust moves.
//! This is separate from type inference and from MIR register definition checks.
use super::*;
use crate::compiler::rust_front::{self, result_fields};
use crate::core_ir::{MatchPattern, rust_options, rust_references};

const FORMAT_ARGUMENT: &str = rust_front::FORMAT_ARGUMENT;

#[derive(Clone, Eq, Hash, PartialEq)]
struct Loan {
    source: String,
    field: Option<String>,
    holder: String,
    exclusive: bool,
    // The nesting level of the statement whose evaluation created a
    // temporary loan. Statements inside that statement sit deeper. Loans of
    // places other than temporaries leave it at zero.
    depth: usize,
}

#[derive(Clone, Default)]
struct State<'a> {
    types: HashMap<String, Typ>,
    moving_calls: Option<&'a HashSet<&'a str>>,
    flow: Flow,
    // Declared locals and parameters. They outlive the statement that
    // declares them, unlike a match binding or a name the compiler generates.
    locals: HashSet<String>,
    // Counts the loans that keep matched text borrowed, so each match in a
    // line of nesting has a holder no other match releases.
    text_holders: usize,
    // The nesting level of the statement being checked. The function body is
    // at level one.
    depth: usize,
}

#[derive(Clone, Default)]
struct Flow {
    unreadable: HashSet<String>,
    loans: HashSet<Loan>,
    // A move cancels readability, but never permits a second initialization.
    write_once: HashMap<String, bool>,
}

impl Flow {
    // Each set tracks facts true on at least one path. Only bindings in the
    // enclosing scope can survive a branch, continue or break.
    fn merge(&mut self, other: &Self, scope: &HashMap<String, Typ>) -> bool {
        let before = (self.unreadable.len(), self.loans.len());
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
        let mut changed = before != (self.unreadable.len(), self.loans.len());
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

fn array_borrow(typ: &Typ) -> Option<bool> {
    let Typ::Named(name) = typ else { return None };
    let view = rust_references::decode(name)?;
    matches!(view.referent, Typ::Array(_)).then_some(view.mutable)
}

fn mutable_record(typ: &Typ) -> bool {
    matches!(typ, Typ::Named(name) if rust_references::decode(name)
        .is_some_and(|r| r.mutable && matches!(r.referent, Typ::Named(_))))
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

// Sibling fields are disjoint, but an index can alias any other index.
fn borrowed_place(expr: &Expr) -> Option<(&str, Option<&str>)> {
    match expr {
        Expr::Ident(name) => Some((name, None)),
        Expr::Field { base, name } => {
            let (root, field) = borrowed_place(base)?;
            Some((root, field.or(Some(name))))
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

/// The place whose text an expression reads: a borrow, or a range of a
/// String, each of which may wrap the other. An expression that reads no
/// place borrows a temporary.
fn text_place(expr: &Expr) -> Option<&Expr> {
    let Expr::Call { callee, args } = expr else {
        return Some(expr);
    };
    let Expr::Ident(name) = callee.as_ref() else {
        return None;
    };
    if name == crate::core_ir::BORROW {
        return match args.as_slice() {
            [place] => text_place(place),
            _ => None,
        };
    }
    match name.as_str() {
        crate::core_ir::rust_arrays::SLICE
        | crate::core_ir::rust_arrays::SLICE_INCLUSIVE
        | crate::core_ir::rust_arrays::SLICE_FROM => args.first().and_then(text_place),
        _ => None,
    }
}

/// The fields from a place's root to its leaf, outermost first.
fn place_fields(expr: &Expr) -> Vec<&str> {
    let mut fields = Vec::new();
    let mut place = expr;
    loop {
        match place {
            Expr::Field { base, name } => {
                fields.push(name.as_str());
                place = base.as_ref();
            }
            Expr::Unary { expr, .. } | Expr::Index { base: expr, .. } => place = expr.as_ref(),
            Expr::Call { callee, args }
                if matches!(callee.as_ref(), Expr::Ident(name) if name == crate::core_ir::BORROW)
                    && let [inner] = args.as_slice() =>
            {
                place = inner;
            }
            _ => break,
        }
    }
    fields.reverse();
    fields
}

/// The type of one field of a record or tuple type.
fn field_type(typ: &Typ, field: &str, facts: &ModuleFacts<'_>) -> Option<Typ> {
    let Typ::Named(name) = typ else {
        return None;
    };
    // The map stores a reference to each field list. Bind that list here so
    // the lookup borrows it, not a closure's own parameter.
    if let Some(fields) = facts.structs.get(name.as_str())
        && let Some((_, typ)) = fields.iter().find(|(name, _)| name == field)
    {
        return Some(typ.clone());
    }
    let fields = crate::core_ir::tuples::fields(name)?;
    fields
        .iter()
        .find(|(name, _)| name == field)
        .map(|(_, typ)| typ.clone())
}

impl State<'_> {
    // A name the compiler generates ends with its statement, so it is not
    // storage that a later statement can read.
    fn declare(&mut self, name: &str) {
        if !name.starts_with('#') {
            self.locals.insert(name.to_owned());
        }
    }

    // A write is legal after the last use. Invalidate the old views now and
    // report a conflict only on a subsequent read, including through a copy.
    fn access(&mut self, source: &str, field: Option<&str>, write: bool) {
        for loan in &self.flow.loans {
            if loan.source == source
                && (write || loan.exclusive)
                && !matches!((field, loan.field.as_deref()), (Some(a), Some(b)) if a != b)
            {
                self.flow.unreadable.insert(loan.holder.clone());
            }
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
    ) {
        if let Some(dest) = dest
            && dest.starts_with(FORMAT_ARGUMENT)
        {
            // A nested format! call reuses these names. The borrow a temporary
            // holds ends with its own call.
            self.flow.loans.retain(|loan| loan.holder != dest);
        }
        match value {
            Expr::Block {
                result: Some(tail), ..
            } => self.transfer(dest, typ, tail, inferred, facts),
            Expr::Conditional {
                then_expr,
                else_expr,
                ..
            } => {
                self.transfer(dest, typ, then_expr, inferred, facts);
                self.transfer(dest, typ, else_expr, inferred, facts);
            }
            Expr::MatchValue { scrutinee, arms } => {
                let loans = pattern_loans(scrutinee, self, facts).unwrap_or_default();
                // The binding has the scrutinee's type. The type of the whole
                // match may be unknown when another arm returns early.
                let shared = shared_text_view(expr_type(scrutinee, facts, &self.types).as_ref());
                let temporary = borrowed_from_temporary(scrutinee, self, facts)
                    || loans
                        .iter()
                        .any(|loan| loan.source.starts_with("#array-repeat-"));
                for arm in arms {
                    self.transfer(dest, typ, &arm.value, inferred, facts);
                    // A binding that an arm returns lends its loan to the
                    // match result, so moving the owner ends that too.
                    let Some(dest) = dest.filter(|_| shared) else {
                        continue;
                    };
                    if let Expr::Ident(name) = &arm.value
                        && arm.pattern == *name
                    {
                        if temporary {
                            // No owner can be named for this text. Keeping it
                            // in the result is refused when that statement ends.
                            self.flow.loans.insert(Loan {
                                source: String::new(),
                                field: None,
                                holder: dest.into(),
                                exclusive: true,
                                depth: self.depth,
                            });
                        } else {
                            self.flow
                                .loans
                                .extend(loans.iter().cloned().map(|loan| Loan {
                                    holder: dest.into(),
                                    ..loan
                                }));
                        }
                    }
                }
            }
            // Moving a field ends the borrows of that field.
            Expr::Field { .. } if self.moving_calls.is_some() => {
                if let Some((root, field)) = borrowed_place(value) {
                    self.access(root, field, true);
                }
            }
            // An explicit format! argument keeps the place it reads borrowed
            // until the call's result has been built. Binding its temporary
            // moves nothing, so a later argument that moves the place leaves
            // the temporary unreadable instead of the place.
            _ if dest.is_some_and(|dest| dest.starts_with(FORMAT_ARGUMENT))
                && let Some((root, field)) = borrowed_place(value)
                && (typ.is_some_and(|t| consumes_value(t, facts))
                    || matches!(self.types.get(root), Some(Typ::Vector(_)))) =>
            {
                self.access(root, field, false);
                if let Some(dest) = dest {
                    self.flow.loans.insert(Loan {
                        source: root.into(),
                        field: field.map(str::to_owned),
                        holder: dest.into(),
                        exclusive: false,
                        depth: 0,
                    });
                }
            }
            Expr::Ident(source)
                if self.types.get(source).is_some_and(|t| {
                    (dest.is_some() || typ.is_none_or(|expected| expected == t))
                        && consumes_value(t, facts)
                }) =>
            {
                self.access(source, None, true);
                if let Some(dest) = dest {
                    self.inherit_loans(dest, source, None);
                }
                self.flow.unreadable.insert(source.clone());
            }
            _ => {
                if let (Some(dest), Some(typ)) = (dest, typ) {
                    self.bind_view(dest, typ, value, inferred);
                }
            }
        }
    }

    fn inherit_loans(&mut self, holder: &str, alias: &str, field: Option<&str>) {
        // Store original places at every hop, including all alternatives at a join.
        let copies: Vec<_> = self
            .flow
            .loans
            .iter()
            .filter(|loan| loan.holder == alias)
            .map(|loan| Loan {
                holder: holder.into(),
                field: loan.field.clone().or_else(|| field.map(str::to_owned)),
                ..loan.clone()
            })
            .collect();
        self.flow.loans.extend(copies);
    }

    fn transfer_record(&mut self, dest: &str, value: &Expr, facts: &ModuleFacts<'_>) {
        if !facts.result_records.is_empty()
            && matches!(expr_type(value, facts, &self.types), Some(Typ::Named(owner))
                if facts.result_records.contains(owner.as_str()))
        {
            self.transfer(Some(dest), None, value, false, facts);
        }
    }

    fn bind_view(&mut self, holder: &str, typ: &Typ, value: &Expr, inferred: bool) {
        let Typ::Named(name) = typ else { return };
        let array = array_borrow(typ);
        let direct = rust_references::decode(name);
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
            Expr::Ident(alias) => {
                self.inherit_loans(holder, alias, None);
                if array == Some(true) && inferred {
                    self.flow.unreadable.insert(alias.clone());
                }
                return;
            }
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
                    self.access(id, None, true);
                    self.flow.unreadable.insert(id.clone());
                    return;
                }
                inner
            }
            Expr::Call { args, .. } if args.len() == 1 => &args[0],
            _ => return,
        };
        let Some((root, field)) = borrowed_place(source) else {
            return;
        };
        if self
            .types
            .get(root)
            .is_some_and(rust_references::shared_view)
        {
            self.inherit_loans(holder, root, field);
        }
        if array.is_none()
            && field.is_none()
            && !matches!(self.types.get(root), Some(Typ::Vector(_) | Typ::String))
            && !matches!(self.types.get(root), Some(Typ::Named(ty))
            if rust_references::decode(ty).is_some_and(|r| r.mutable))
        {
            return;
        }
        self.access(root, field, mutable);
        self.flow.loans.insert(Loan {
            source: root.into(),
            field: field.map(str::to_owned),
            holder: holder.into(),
            exclusive: mutable,
            depth: 0,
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
fn read(name: &str, state: &State, owner: &str) -> Result<(), String> {
    if state.flow.unreadable.contains(name) {
        if state.moving_calls.is_some() {
            if name.starts_with(FORMAT_ARGUMENT) {
                return Err(
                    match state.flow.loans.iter().find(|loan| loan.holder == name) {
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
fn expression(
    value: &Expr,
    state: &mut State,
    context: &CompletionContext<'_, '_>,
    owner: &str,
    mut loop_control: Option<&mut LoopControl<'_>>,
    memo: &mut LoopMemo,
) -> Result<bool, String> {
    match value {
        Expr::Ident(name) => {
            read(name, state, owner)?;
            state.access(name, None, false);
        }
        Expr::StructInit { name, fields }
            if state.moving_calls.is_some()
                && let Some(shape) = result_fields(name).or_else(|| rust_options::fields(name)) =>
        {
            // Some(s) and Err(s) transfer s before the next argument runs.
            for ((_, value), (_, typ)) in fields.iter().zip(shape) {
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
                if consumes_value(&typ, context.facts) {
                    state.transfer(None, None, value, false, context.facts);
                }
            }
        }
        Expr::Call { callee, args }
            if let Expr::Ident(name) = callee.as_ref()
                && state
                    .moving_calls
                    .is_some_and(|calls| calls.contains(name.as_str())) =>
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
                if !expression(
                    arg,
                    state,
                    context,
                    owner,
                    loop_control.as_deref_mut(),
                    memo,
                )? {
                    return Ok(false);
                }
                let Some((_, typ)) = signature.params.get(index) else {
                    continue;
                };
                if let Some(mutable) = array_borrow(typ)
                    && let Some((root, field)) = borrowed_place(arg)
                {
                    state.access(root, field, mutable);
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
                // A by-value argument moves at its evaluation point. Later
                // arguments in the same call see the updated binding state.
                if matches!(typ, Typ::Named(owner) if context.facts.result_records.contains(owner.as_str()))
                {
                    state.transfer(Some(name.as_str()), None, arg, false, context.facts);
                } else if consumes_value(typ, context.facts) {
                    state.transfer(None, Some(typ), arg, false, context.facts);
                }
            }
            // An implicit mutable receiver is activated after its arguments.
            // A final read in `writer.emit(*byte)` may precede reallocation.
            for ((_, typ), arg) in signature.params.iter().zip(args) {
                if mutable_record(typ)
                    && let Some((root, field)) = borrowed_place(arg)
                {
                    state.access(root, field, true);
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
                && !expression(value, &mut inner, context, owner, loop_control, memo)?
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
            let left_normal = expression(
                then_expr,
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
            let right_normal = expression(
                else_expr,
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
            // The matched text stays borrowed through every guard and arm.
            let held = hold_scrutinee(scrutinee, state, context.facts);
            let mut normal = Vec::new();
            let mut results = Vec::new();
            for arm in arms {
                if held
                    .as_deref()
                    .is_some_and(|holder| scrutinee_replaced(holder, state))
                {
                    return Err(format!(
                        "a match arm replaced the text that a later arm still reads in `{owner}`"
                    ));
                }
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
                if arm.guard.as_ref().and_then(|expr| state.condition(expr)) != Some(false) && {
                    release_scrutinee(held.as_deref(), &mut branch);
                    expression(
                        &arm.value,
                        &mut branch,
                        context,
                        owner,
                        loop_control.as_deref_mut(),
                        memo,
                    )?
                } {
                    // A binding that an arm's result can evaluate to lends its
                    // borrow to the match result, so it stays in scope until
                    // the result has been stored.
                    let mut names = Vec::new();
                    result_bindings(&arm.value, &mut names);
                    for name in names {
                        if branch.flow.loans.iter().any(|loan| loan.holder == name)
                            && let Some(typ) = branch.types.get(name)
                        {
                            results.push((name.to_owned(), typ.clone()));
                        }
                    }
                    normal.push(branch);
                }
            }
            for (binding, typ) in results {
                state.types.insert(binding, typ);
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
            let joined = join(state, &normal);
            // No arm ran, or every arm released it already. Remove the loan
            // this match introduced, and nothing else.
            release_scrutinee(held.as_deref(), state);
            return Ok(joined);
        }
        _ => {
            let mut result = Ok(true);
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
                    if matches!(result, Ok(true))
                        && matches!(value, Expr::StructInit { .. } | Expr::ArrayLit(_))
                    {
                        state.transfer_record(owner, child, context.facts);
                    }
                }
            });
            if !result? {
                return Ok(false);
            }
            if state.moving_calls.is_some()
                && let Expr::Call { callee, args } = value
                && let Expr::Ident(name) = callee.as_ref()
                && mutates_place(name)
                && let Some((root, field)) = args.first().and_then(borrowed_place)
            {
                state.access(root, field, true);
            }
        }
    }
    Ok(completion_expr(value, &state.types, context).has(Completion::NORMAL))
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
    // A binding of a borrowed scrutinee keeps that borrow until its arm
    // ends, as a `let` of the same view would. Moving the owner then
    // invalidates the binding.
    let loans = pattern_loans(scrutinee, state, context.facts)?;
    let temporary = borrowed_from_temporary(scrutinee, state, context.facts);
    for (name, typ) in bindings {
        let shared_view = shared_text_view(Some(&typ));
        result.flow.unreadable.remove(&name);
        result.types.insert(name.clone(), typ);
        if shared_view {
            result.flow.loans.extend(loans.iter().map(|loan| Loan {
                holder: name.clone(),
                ..loan.clone()
            }));
            if temporary {
                // No owner can be named for this text. Keeping it past the
                // statement that created it is refused when that ends.
                result.flow.loans.insert(Loan {
                    source: String::new(),
                    field: None,
                    holder: name,
                    exclusive: true,
                    depth: state.depth,
                });
            }
        }
    }
    Ok(result)
}

fn shared_text_view(typ: Option<&Typ>) -> bool {
    matches!(typ, Some(Typ::Named(name)) if rust_references::decode(name)
        .is_some_and(|view| !view.mutable))
}

fn reference_view(typ: Option<&Typ>) -> bool {
    matches!(typ, Some(Typ::Named(name)) if rust_references::decode(name).is_some())
}

/// The loans a pattern's bindings inherit. A view of an owned String borrows
/// its owner: a local, a field, or, because any index may alias another, a
/// whole container of Strings. A scrutinee variable lends its own loans.
/// Text borrowed from an owned place of another kind cannot be tracked.
fn pattern_loans(
    scrutinee: &Expr,
    state: &State,
    facts: &ModuleFacts<'_>,
) -> Result<Vec<Loan>, String> {
    if let Expr::Unary { op, expr } = scrutinee
        && op == crate::core_ir::rust_references::SHARED_VALUE
    {
        let Some(place) = text_place(expr) else {
            return Ok(Vec::new());
        };
        if matches!(place, Expr::StringLit(_)) {
            return Ok(Vec::new());
        }
        let Some((root, field)) = borrowed_place(place) else {
            return Ok(Vec::new());
        };
        let root_type = state.types.get(root);
        let (owned, other) = match (root_type, field, matches!(place, Expr::Index { .. })) {
            // An element borrows the whole container. The container is the
            // indexed place's own type, so an element of a field is found
            // through the field chain.
            (Some(root), _, true) => {
                let container = place_fields(place)
                    .iter()
                    .try_fold(root.clone(), |typ, field| field_type(&typ, field, facts));
                let element = match &container {
                    Some(Typ::Vector(element) | Typ::Array(element)) => Some((**element).clone()),
                    Some(Typ::Named(name)) => {
                        crate::core_ir::rust_arrays::decode(name).map(|array| array.element)
                    }
                    _ => None,
                };
                (
                    element == Some(Typ::String),
                    element
                        .as_ref()
                        .is_some_and(|typ| !reference_view(Some(typ))),
                )
            }
            (Some(typ), None, false) => (typ == &Typ::String, false),
            // A String at the end of a field chain borrows the outermost field.
            (Some(typ), Some(outermost), false) => {
                let mut leaf = Some(typ.clone());
                for field in place_fields(place) {
                    leaf = leaf.and_then(|typ| field_type(&typ, field, facts));
                }
                // An unresolved leaf stays untrackable when its first field
                // owns a record rather than a reference.
                let unresolved = leaf.is_none()
                    && field_type(typ, outermost, facts)
                        .is_some_and(|typ| !reference_view(Some(&typ)));
                (
                    leaf == Some(Typ::String),
                    leaf.as_ref().is_some_and(|typ| !reference_view(Some(typ))) || unresolved,
                )
            }
            _ => (false, false),
        };
        if owned {
            return Ok(vec![Loan {
                source: root.into(),
                field: field.map(str::to_owned),
                holder: String::new(),
                exclusive: false,
                depth: state.depth,
            }]);
        }
        if other {
            return Err(format!(
                "text borrowed from `{root}` cannot be tracked in this function"
            ));
        }
    }
    // A reference created in this function lends the loans of its owner,
    // including an owner reached through a field. Only a reference with no
    // local owner, such as a parameter, lends nothing.
    if let Some((root, _)) = borrowed_place(scrutinee) {
        return Ok(state
            .flow
            .loans
            .iter()
            .filter(|loan| loan.holder == root)
            .cloned()
            .collect());
    }
    // A value that is itself a match, a conditional or a block result lends
    // the loans of every binding it can evaluate to. That value has no name
    // of its own, so a match holds these loans under its own holder.
    let mut names = Vec::new();
    result_bindings(scrutinee, &mut names);
    Ok(state
        .flow
        .loans
        .iter()
        .filter(|loan| names.contains(&loan.holder.as_str()))
        .map(|loan| Loan {
            holder: String::new(),
            ..loan.clone()
        })
        .collect())
}

/// Text borrowed from a value that no later statement can keep alive.
fn borrowed_from_temporary(scrutinee: &Expr, state: &State, facts: &ModuleFacts<'_>) -> bool {
    let Expr::Unary { op, expr } = scrutinee else {
        return false;
    };
    if op != crate::core_ir::rust_references::SHARED_VALUE
        || matches!(expr.as_ref(), Expr::StringLit(_))
        || expr_type(expr, facts, &state.types) != Some(Typ::String)
    {
        return false;
    }
    match text_place(expr).and_then(borrowed_place) {
        None => true,
        Some((root, _)) => root.starts_with(crate::core_ir::ARRAY_REPEAT),
    }
}

/// The variables an expression can evaluate to: a block's result, either
/// branch of a conditional, any arm of a match, or the expression itself.
fn result_bindings<'a>(expr: &'a Expr, names: &mut Vec<&'a str>) {
    match expr {
        Expr::Ident(name) => names.push(name.as_str()),
        Expr::Block {
            result: Some(inner),
            ..
        } => result_bindings(inner, names),
        Expr::Conditional {
            then_expr,
            else_expr,
            ..
        } => {
            result_bindings(then_expr, names);
            result_bindings(else_expr, names);
        }
        Expr::MatchValue { arms, .. } => {
            for arm in arms {
                result_bindings(&arm.value, names);
            }
        }
        _ => {}
    }
}

/// Keep the text a match reads borrowed while its patterns and guards are
/// checked. The loan is held under a name that only this match uses, so a
/// nested match cannot release it.
fn hold_scrutinee(scrutinee: &Expr, state: &mut State, facts: &ModuleFacts<'_>) -> Option<String> {
    let loans = pattern_loans(scrutinee, state, facts).ok()?;
    if let Some(loan) = loans.into_iter().find(|loan| loan.holder.is_empty()) {
        state.text_holders += 1;
        let holder = format!("#text-scrutinee-{}", state.text_holders);
        let typ = expr_type(scrutinee, facts, &state.types).unwrap_or(Typ::Void);
        state.types.insert(holder.clone(), typ);
        state.flow.loans.insert(Loan {
            holder: holder.clone(),
            ..loan
        });
        return Some(holder);
    }
    // A variable that holds the view already carries its owner's loan.
    borrowed_place(scrutinee).map(|(root, _)| root.to_owned())
}

/// The patterns and guards have been checked against the matched text. The
/// loan this match introduced has done its work: the loans of its bindings
/// and of its result protect any later use.
fn release_scrutinee(holder: Option<&str>, state: &mut State) {
    if let Some(holder) = holder.filter(|holder| holder.starts_with("#text-scrutinee-")) {
        state.flow.loans.retain(|loan| loan.holder != holder);
    }
}

/// Whether the owner of the matched text was replaced since the match began.
fn scrutinee_replaced(holder: &str, state: &State) -> bool {
    state.flow.unreadable.contains(holder)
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
    loop_control: Option<&mut LoopControl<'_>>,
    memo: &mut LoopMemo,
) -> Result<bool, String> {
    // Statements inside another statement's expression, such as the body of
    // a match arm, sit one level deeper than that statement.
    state.depth += 1;
    let result = statement_list(body, state, context, owner, loop_control, memo);
    state.depth -= 1;
    result
}

fn statement_list(
    body: &[Stmt],
    state: &mut State,
    context: &CompletionContext<'_, '_>,
    owner: &str,
    mut loop_control: Option<&mut LoopControl<'_>>,
    memo: &mut LoopMemo,
) -> Result<bool, String> {
    for stmt in body {
        let normal = statement(
            stmt,
            state,
            context,
            owner,
            loop_control.as_deref_mut(),
            memo,
        )?;
        // A temporary ends with its statement, whether or not the statement
        // completes normally.
        end_statement(owner, state)?;
        if !normal {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Text borrowed from a temporary may be read until the end of the statement
/// that created the temporary. Keeping it in a local that outlives that
/// statement is refused. A match binding and a name the compiler generates end
/// with the statement too, and so do the loans they hold.
///
/// Statements inside that statement end earlier and must not end its
/// temporaries, so only loans created at the ending statement's level, or
/// deeper inside it, end here.
fn end_statement(owner: &str, state: &mut State) -> Result<(), String> {
    let ends_now = |loan: &Loan| temporary_loan(loan) && loan.depth >= state.depth;
    if let Some(loan) = state
        .flow
        .loans
        .iter()
        .find(|loan| ends_now(loan) && state.locals.contains(&loan.holder))
    {
        return Err(format!(
            "text borrowed from a temporary is still in use by `{}` in `{owner}`",
            loan.holder
        ));
    }
    state.flow.loans.retain(|loan| !ends_now(loan));
    Ok(())
}

/// A loan of text borrowed from a value that ends with its statement.
fn temporary_loan(loan: &Loan) -> bool {
    loan.source.is_empty() || loan.source.starts_with(crate::core_ir::ARRAY_REPEAT)
}

/// A binding the expression can evaluate to that borrows text from a
/// temporary.
fn temporary_result<'a>(expr: &'a Expr, state: &State) -> Option<&'a str> {
    let mut names = Vec::new();
    result_bindings(expr, &mut names);
    names.into_iter().find(|name| {
        state
            .flow
            .loans
            .iter()
            .any(|loan| loan.holder.as_str() == *name && temporary_loan(loan))
    })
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
            state.declare(name);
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
                state.transfer(
                    Some(name),
                    typ.as_ref(),
                    value,
                    annotation.is_none(),
                    context.facts,
                );
            }
            if let Some(typ) = typ {
                state.types.insert(name.clone(), typ);
            }
            state.declare(name);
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
                state.access(name, None, true);
                state
                    .flow
                    .loans
                    .retain(|loan| loan.holder != *name && loan.source != *name);
                let typ = state.types.get(name).cloned();
                state.transfer(Some(name), typ.as_ref(), value, false, context.facts);
            }
            state.flow.unreadable.remove(name);
            Ok(true)
        }
        Stmt::Expr(value) => expression(value, state, context, owner, loop_control, memo),
        Stmt::Return(value) => {
            if let Some(value) = value {
                if !expression(value, state, context, owner, loop_control, memo)? {
                    return Ok(false);
                }
                if temporary_result(value, state).is_some() {
                    return Err(format!(
                        "text borrowed from a temporary cannot be returned from `{owner}`"
                    ));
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
            if !expression(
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
            // A field has no binding to carry the loan, so the text itself
            // must not come from a temporary.
            if temporary_result(value, state).is_some() {
                return Err(format!(
                    "text borrowed from a temporary is stored in `{name}` in `{owner}`"
                ));
            }
            state.transfer_record(name, value, context.facts);
            if let Some((root, field)) = borrowed_place(base) {
                state.access(root, field.or(Some(name)), true);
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
            if temporary_result(value, state).is_some() {
                return Err(format!(
                    "text borrowed from a temporary is stored in an element in `{owner}`"
                ));
            }
            state.transfer_record(owner, value, context.facts);
            if let Some((root, field)) = borrowed_place(base) {
                state.access(root, field, true);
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
            // The matched text stays borrowed through every guard and arm.
            let held = hold_scrutinee(scrutinee, state, context.facts);
            let mut normal = Vec::new();
            for arm in arms {
                if held
                    .as_deref()
                    .is_some_and(|holder| scrutinee_replaced(holder, state))
                {
                    return Err(format!(
                        "a match arm replaced the text that a later arm still reads in `{owner}`"
                    ));
                }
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
                if arm.guard.as_ref().and_then(|expr| state.condition(expr)) != Some(false) && {
                    release_scrutinee(held.as_deref(), &mut branch);
                    statements(
                        &arm.body,
                        &mut branch,
                        context,
                        owner,
                        loop_control.as_deref_mut(),
                        memo,
                    )?
                } {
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
            let joined = join(state, &normal);
            // No arm ran, or every arm released it already. Remove the loan
            // this match introduced, and nothing else.
            release_scrutinee(held.as_deref(), state);
            Ok(joined)
        }
    }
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
    // Scalar fields establish a return layout, not Copy for their owner.
    if facts.result_records.contains(name.as_str()) {
        return true;
    }
    matches!(facts.structs.get(name.as_str()).copied(), Some([(field, Typ::Int)]) if field == "__discriminant")
        && !copy_payload(typ, facts)
}

/// Run after Rust method lookup, while both source parameter types and Copy
/// providers are still present. A move cancels initialization until assignment.
pub(crate) fn retain_rust_move_proofs(module: &mut UnifiedModule) {
    use crate::core_ir::type_proofs::ResolutionFailure;
    let option_views = module.decls.iter().any(|decl| {
        matches!(decl, Decl::Struct { name, .. } if rust_options::payload(name)
            .is_some_and(|typ| rust_references::has_reference_proof(&typ)))
    });
    let mut facts = module_type_facts(module);
    for decl in &module.decls {
        if let Decl::Function {
            ret: Typ::Named(owner),
            body,
            ..
        } = decl
            && body
                .iter()
                .any(crate::compiler::rust_front::record_result_marker)
        {
            facts.result_records.insert(owner.as_str());
        }
    }
    let moving_calls: HashSet<_> = facts
        .functions
        .iter()
        .filter_map(|(&name, signature)| {
            signature
                .params
                .iter()
                .any(|(_, typ)| {
                    consumes_value(typ, &facts)
                        || array_borrow(typ) == Some(true)
                        || mutable_record(typ)
                })
                .then_some(name)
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
        let may_own = params.iter().any(|(_, typ)| consumes_value(typ, &facts))
            || body.iter().any(|stmt| match stmt {
                Stmt::Let(_, Some(typ), _) => consumes_value(typ, &facts),
                Stmt::Let(_, None, value) => expr_type(value, &facts, &HashMap::new())
                    .is_some_and(|typ| consumes_value(&typ, &facts)),
                _ => false,
            });
        if body_has_declaration(body) {
            declarations.push(index);
        } else if !may_reborrow
            && !may_own
            && !used.iter().any(|name| {
                name.starts_with("#option-try-")
                    || moving_calls.contains(name.as_str())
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
        let mut state = State {
            types: params.iter().cloned().collect(),
            moving_calls: Some(&moving_calls),
            ..State::default()
        };
        for (name, _) in params {
            state.declare(name);
        }
        let context = context.get_or_init(|| CompletionContext::new(module, &facts));
        if let Err(reason) = statements(body, &mut state, context, name, None, &mut LoopMemo::new())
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
