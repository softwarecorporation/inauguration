//! Resolve omitted human types once, across all callers. A slot has at most
//! one concrete type. Nothing unresolved is handed to the Core IR consumers.

use super::types::HumanHeader;
use super::validate::{arithmetic_result, float_result, scalar_method_result};
use crate::core_ir::float32::literal_operand as float_literal;
use crate::core_ir::{Decl, Expr, MatchPattern, Stmt, Typ, UnifiedModule, float32};
use crate::core_ir_verifier::{intrinsic_param_types, intrinsic_return_type};
use std::collections::{HashMap, HashSet};

type Slot = usize;
type Scope = HashMap<String, Slot>;
type Fields = HashMap<String, HashMap<String, Typ>>;

struct Signature {
    params: Vec<Slot>,
    result: Slot,
    inferred: bool,
    has_return: bool,
}

struct MethodCall {
    owner: String,
    method: String,
    args: Vec<Slot>,
    result: Slot,
}

enum Rule {
    Same(Slot, Slot),
    ToFloat32(Slot),
    Compare(Slot, Slot),
    Branches {
        arms: Vec<(Slot, bool)>,
        result: Slot,
    },
    Arithmetic {
        operands: [Slot; 3],
        choices: Vec<[Typ; 3]>,
        op: String,
    },
    Element {
        array: Slot,
        item: Slot,
    },
    Index {
        base: Slot,
        item: Slot,
    },
    Destructure {
        scrutinee: Slot,
        pattern: String,
        bindings: Scope,
    },
    Field {
        base: Slot,
        name: String,
        value: Slot,
    },
}

#[derive(Default)]
struct Inference<'a> {
    signatures: HashMap<String, Signature>,
    // Core IR stores a closure's signature on the expression, not in Typ.
    closures: HashMap<Slot, (Vec<Slot>, Slot)>,
    closure_result: Option<Slot>,
    references: HashMap<String, String>,
    types: Vec<Option<Typ>>,
    rules: Vec<(String, Rule)>,
    methods: Vec<MethodCall>,
    locals: Vec<(Slot, &'a mut Option<Typ>, String)>,
}

impl<'a> Inference<'a> {
    fn slot(&mut self, typ: Option<Typ>) -> Slot {
        self.types.push(typ);
        self.types.len() - 1
    }

    fn same(&mut self, a: Slot, b: Slot, context: &str) {
        if a != b {
            self.rules.push((context.to_owned(), Rule::Same(a, b)));
        }
    }

    fn expect(&mut self, slot: Slot, ty: Typ, context: &str) {
        let explicit = self.slot(Some(ty));
        self.same(slot, explicit, context);
    }

    fn assignment(&self, destination: Slot, value: Slot) -> Rule {
        // Only a declared f32 requests rounding. An inferred parameter must
        // have the same type at every call, independent of source order.
        if self.types[destination]
            .as_ref()
            .is_some_and(float32::is_f32)
        {
            Rule::ToFloat32(value)
        } else {
            Rule::Same(destination, value)
        }
    }

    fn call(&mut self, name: &str, args: &[Slot], owner: &str) -> Result<Option<Slot>, String> {
        let name = self.references.get(name).map_or(name, String::as_str);
        if name == crate::core_ir::ARRAY_REPEAT
            && let [item, count] = args
        {
            self.expect(*count, Typ::Int, owner);
            let array = self.slot(None);
            self.rules
                .push((owner.to_owned(), Rule::Element { array, item: *item }));
            return Ok(Some(array));
        }
        let Some(signature) = self.signatures.get(name) else {
            return Ok(None);
        };
        if signature.params.len() != args.len() {
            return Err(format!(
                ".in: in `{owner}`, `{name}` expects {} arguments, got {}",
                signature.params.len(),
                args.len()
            ));
        }
        for (index, (&arg, &param)) in args.iter().zip(&signature.params).enumerate() {
            self.rules.push((
                format!("argument {} of `{name}` in `{owner}`", index + 1),
                self.assignment(param, arg),
            ));
        }
        Ok(Some(signature.result))
    }

    fn arm_scope(
        &mut self,
        scrutinee: Slot,
        pattern: &str,
        guard: &'a mut Option<Expr>,
        env: &Scope,
        owner: &str,
    ) -> Result<Scope, String> {
        let mut inner = env.clone();
        match MatchPattern::parse(pattern)? {
            MatchPattern::IdentPat(name) => {
                inner.insert(name, scrutinee);
            }
            MatchPattern::BoolPat(_) => self.expect(scrutinee, Typ::Bool, owner),
            MatchPattern::IntPat(_) => self.expect(scrutinee, Typ::Int, owner),
            MatchPattern::StringPat(_) => self.expect(scrutinee, Typ::String, owner),
            MatchPattern::WildPat | MatchPattern::RestPat => {}
            shape => {
                if let MatchPattern::StructPat { name, .. } = shape {
                    self.expect(scrutinee, Typ::Named(name), owner);
                }
                // Captures shadow outer names now, even if a later call supplies
                // the type needed to resolve fields or array elements.
                let mut names = HashSet::new();
                crate::core_bindings::reserve_pattern(pattern, &mut names);
                let bindings: Scope = names
                    .into_iter()
                    .map(|name| (name, self.slot(None)))
                    .collect();
                inner.extend(bindings.clone());
                self.rules.push((
                    owner.to_owned(),
                    Rule::Destructure {
                        scrutinee,
                        pattern: pattern.to_owned(),
                        bindings,
                    },
                ));
            }
        }
        if let Some(guard) = guard {
            let condition = self.expression(guard, &inner, owner)?;
            self.expect(condition, Typ::Bool, owner);
        }
        Ok(inner)
    }

    fn expression(&mut self, expr: &'a mut Expr, env: &Scope, owner: &str) -> Result<Slot, String> {
        self.expression_into(expr, env, owner, None)
    }

    fn expression_into(
        &mut self,
        expr: &'a mut Expr,
        env: &Scope,
        owner: &str,
        returned: Option<Slot>,
    ) -> Result<Slot, String> {
        let typ = match expr {
            Expr::UnitLit => Typ::Void,
            Expr::IntLit(_) => Typ::Int,
            Expr::BoolLit(_) => Typ::Bool,
            Expr::StringLit(_) => Typ::String,
            Expr::FloatLit(_) => Typ::Float,
            Expr::Ident(name) => {
                if let Some(slot) = env.get(name) {
                    return Ok(*slot);
                }
                let target = self.references.get(name).unwrap_or(name);
                if !self.signatures.contains_key(target) {
                    return Ok(self.slot(None));
                }
                Typ::Int // A named function value is an address.
            }
            Expr::Call { callee, args } => {
                let actual = args
                    .iter_mut()
                    .map(|arg| self.expression(arg, env, owner))
                    .collect::<Result<Vec<_>, _>>()?;
                let name = match callee.as_mut() {
                    Expr::Ident(name) if !env.contains_key(name.as_str()) => name.as_str(),
                    local => {
                        let target = self.expression(local, env, owner)?;
                        let Some((params, result)) = self.closures.get(&target) else {
                            return Ok(self.slot(None));
                        };
                        if params.len() != actual.len() {
                            return Err(format!(
                                ".in: in `{owner}`, closure expects {} arguments, got {}",
                                params.len(),
                                actual.len()
                            ));
                        }
                        for (&param, arg) in params.iter().zip(actual) {
                            self.rules
                                .push((owner.to_owned(), self.assignment(param, arg)));
                        }
                        return Ok(*result);
                    }
                };
                if let Some(result) = self.call(name, &actual, owner)? {
                    return Ok(result);
                }
                if matches!(name, "f32_from_bits" | "f64_from_bits") && actual.len() == 1 {
                    self.expect(actual[0], Typ::Int, name);
                    return Ok(self.slot(Some(if name == "f32_from_bits" {
                        float32::typ()
                    } else {
                        Typ::Float
                    })));
                }
                if let Some(method) = name.strip_prefix("__method__")
                    && !actual.is_empty()
                {
                    let result = self.slot(None);
                    self.methods.push(MethodCall {
                        owner: owner.to_owned(),
                        method: method.to_owned(),
                        args: actual,
                        result,
                    });
                    return Ok(result);
                }
                if let Some(params) = intrinsic_param_types(name) {
                    for (arg, ty) in actual.into_iter().zip(params) {
                        self.expect(arg, ty.clone(), name);
                    }
                }
                return Ok(self.slot(intrinsic_return_type(name).cloned()));
            }
            Expr::Binary { op, lhs, rhs } => {
                let literals = [float_literal(lhs), float_literal(rhs)];
                let a = self.expression(lhs, env, owner)?;
                let b = self.expression(rhs, env, owner)?;
                match op.as_str() {
                    "&&" | "||" => {
                        self.expect(a, Typ::Bool, owner);
                        self.expect(b, Typ::Bool, owner);
                        Typ::Bool
                    }
                    "==" | "!=" | "<" | ">" | "<=" | ">=" => {
                        self.rules.push((owner.to_owned(), Rule::Compare(a, b)));
                        Typ::Bool
                    }
                    "&" | "|" | "^" | "xor" => {
                        self.same(a, b, owner);
                        return Ok(a);
                    }
                    "+" | "-" | "*" | "/" | "%" | "<<" | ">>" => {
                        let result = self.slot(None);
                        let scalars = [Typ::Int, Typ::Float, Typ::String, float32::typ()];
                        let mut choices = Vec::new();
                        for left in &scalars {
                            for right in &scalars {
                                if (a != b || left == right)
                                    && let Some(ty) = arithmetic_result(op, left, right, literals)
                                {
                                    choices.push([left.clone(), right.clone(), ty]);
                                }
                            }
                        }
                        self.rules.push((
                            owner.to_owned(),
                            Rule::Arithmetic {
                                operands: [a, b, result],
                                choices,
                                op: op.clone(),
                            },
                        ));
                        return Ok(result);
                    }
                    _ => return Ok(self.slot(None)),
                }
            }
            Expr::Unary { op, .. } if op == float32::LITERAL => Typ::Float,
            Expr::Unary { op, expr } => {
                let value = self.expression(expr, env, owner)?;
                if op == "!" {
                    // Negation yields Bool without determining the operand's type.
                    Typ::Bool
                } else if op == "-" {
                    let result = self.slot(None);
                    let choices = [Typ::Int, Typ::Float, float32::typ(), Typ::Bool]
                        .into_iter()
                        .map(|ty| {
                            let output = if ty == Typ::Bool {
                                Typ::Int
                            } else {
                                ty.clone()
                            };
                            [ty.clone(), ty, output]
                        })
                        .collect();
                    self.rules.push((
                        owner.to_owned(),
                        Rule::Arithmetic {
                            operands: [value, value, result],
                            choices,
                            op: op.clone(),
                        },
                    ));
                    return Ok(result);
                } else {
                    return Ok(value);
                }
            }
            Expr::Conditional {
                cond,
                then_expr,
                else_expr,
            } => {
                let condition = self.expression(cond, env, owner)?;
                self.expect(condition, Typ::Bool, owner);
                let left_exits = crate::core_ir::expr_diverges(then_expr);
                let right_exits = crate::core_ir::expr_diverges(else_expr);
                let literals = [float_literal(then_expr), float_literal(else_expr)];
                let left = self.expression(then_expr, env, owner)?;
                let right = self.expression(else_expr, env, owner)?;
                if left_exits {
                    return Ok(right);
                }
                if right_exits {
                    return Ok(left);
                }
                let arms = vec![(left, literals[0]), (right, literals[1])];
                return Ok(self.branches(arms, returned, owner));
            }
            Expr::StructInit { name, fields } => {
                let base = self.slot(Some(Typ::Named(name.clone())));
                for (field, expr) in fields {
                    // Resolve the declared layout before a literal's elements default to Array.
                    let before_value = self.rules.len();
                    let value = self.expression(expr, env, owner)?;
                    self.rules.insert(
                        before_value,
                        (
                            owner.to_owned(),
                            Rule::Field {
                                base,
                                name: field.clone(),
                                value,
                            },
                        ),
                    );
                }
                return Ok(base);
            }
            Expr::Field { base, name } => {
                let base = self.expression(base, env, owner)?;
                let value = self.slot(None);
                self.rules.push((
                    owner.to_owned(),
                    Rule::Field {
                        base,
                        name: name.clone(),
                        value,
                    },
                ));
                return Ok(value);
            }
            Expr::ArrayLit(items) => {
                let array = self.slot(None);
                for item in items {
                    let item = self.expression(item, env, owner)?;
                    self.rules
                        .push((owner.to_owned(), Rule::Element { array, item }));
                }
                return Ok(array);
            }
            Expr::Index { base, index } => {
                let base = self.expression(base, env, owner)?;
                let index = self.expression(index, env, owner)?;
                self.expect(index, Typ::Int, owner);
                let item = self.slot(None);
                self.rules
                    .push((owner.to_owned(), Rule::Index { base, item }));
                return Ok(item);
            }
            Expr::Block { body, result } => {
                let diverges = crate::core_ir::stmts_diverge(body);
                let inner = self.body(body, env.clone(), owner)?;
                if let Some(result) = result {
                    return self.expression(result, &inner, owner);
                }
                return Ok(self.slot((!diverges).then_some(Typ::Void)));
            }
            Expr::MatchValue { scrutinee, arms } => {
                let input = self.expression(scrutinee, env, owner)?;
                let mut values = Vec::new();
                for arm in arms {
                    let inner = self.arm_scope(input, &arm.pattern, &mut arm.guard, env, owner)?;
                    let diverges = crate::core_ir::expr_diverges(&arm.value);
                    let literal = float_literal(&arm.value);
                    let value = self.expression(&mut arm.value, &inner, owner)?;
                    if !diverges {
                        values.push((value, literal));
                    }
                }
                return Ok(self.branches(values, returned, owner));
            }
            Expr::Closure {
                params, ret, body, ..
            } => {
                let mut inner = env.clone();
                let inputs = params
                    .iter()
                    .map(|(name, ty)| {
                        let slot = self.slot(Some(ty.clone()));
                        inner.insert(name.clone(), slot);
                        slot
                    })
                    .collect();
                let result = self.slot(Some(ret.clone()));
                let outer = self.closure_result.replace(result);
                self.body(body, inner, owner)?;
                self.closure_result = outer;
                let slot = self.slot(None);
                self.closures.insert(slot, (inputs, result));
                return Ok(slot);
            }
        };
        Ok(self.slot(Some(typ)))
    }

    fn branches(
        &mut self,
        mut arms: Vec<(Slot, bool)>,
        returned: Option<Slot>,
        owner: &str,
    ) -> Slot {
        // A direct recursive return contributes the join itself, not a new width.
        arms.retain(|&(slot, _)| Some(slot) != returned);
        if let [(value, _)] = arms.as_slice() {
            return *value;
        }
        let result = self.slot(None);
        self.rules
            .push((owner.to_owned(), Rule::Branches { arms, result }));
        result
    }

    fn body(&mut self, body: &'a mut [Stmt], mut env: Scope, owner: &str) -> Result<Scope, String> {
        let inferred = self.signatures.get(owner).is_some_and(|sig| sig.inferred);
        for stmt in body {
            match stmt {
                Stmt::Declare(name, ty) => {
                    env.insert(name.clone(), self.slot(Some(ty.clone())));
                }
                Stmt::Let(name, ty, init) => {
                    let literal = matches!(init, Expr::ArrayLit(_));
                    let value = self.expression(init, &env, owner)?;
                    if let Some(ty) = ty {
                        // A literal has no layout until its destination or elements supply one.
                        if literal && matches!(ty, Typ::Array(_) | Typ::Vector(_)) {
                            self.types[value] = Some(ty.clone());
                        }
                        let binding = self.slot(Some(ty.clone()));
                        self.rules
                            .push((name.clone(), self.assignment(binding, value)));
                        env.insert(name.clone(), binding);
                    } else {
                        if inferred && !self.closures.contains_key(&value) {
                            self.locals
                                .push((value, ty, format!("local `{name}` in `{owner}`")));
                        }
                        env.insert(name.clone(), value);
                    }
                }
                Stmt::Assign(name, expr) => {
                    let value = self.expression(expr, &env, owner)?;
                    if let Some(binding) = env.get(name) {
                        self.rules
                            .push((name.clone(), self.assignment(*binding, value)));
                    }
                }
                Stmt::Return(expr) => {
                    let result = if let Some(result) = self.closure_result {
                        result
                    } else if let Some(signature) = self.signatures.get_mut(owner) {
                        signature.has_return = true;
                        signature.result
                    } else {
                        return Err(format!(".in: return in global initializer `{owner}`"));
                    };
                    let returned = self.types[result].is_none().then_some(result);
                    let value = match expr {
                        Some(expr) => self.expression_into(expr, &env, owner, returned)?,
                        None => self.slot(Some(Typ::Void)),
                    };
                    self.rules
                        .push((owner.to_owned(), self.assignment(result, value)));
                }
                Stmt::If {
                    cond,
                    then_body,
                    else_body,
                } => {
                    let cond = self.expression(cond, &env, owner)?;
                    self.expect(cond, Typ::Bool, owner);
                    self.body(then_body, env.clone(), owner)?;
                    self.body(else_body, env.clone(), owner)?;
                }
                Stmt::Loop { cond, body, .. } => {
                    if let Some(cond) = cond {
                        let cond = self.expression(cond, &env, owner)?;
                        self.expect(cond, Typ::Bool, owner);
                    }
                    self.body(body, env.clone(), owner)?;
                }
                Stmt::Expr(expr) | Stmt::Throw(expr) => {
                    self.expression(expr, &env, owner)?;
                }
                Stmt::Match { scrutinee, arms } => {
                    let input = self.expression(scrutinee, &env, owner)?;
                    for arm in arms {
                        let inner =
                            self.arm_scope(input, &arm.pattern, &mut arm.guard, &env, owner)?;
                        self.body(&mut arm.body, inner, owner)?;
                    }
                }
                Stmt::Try { body, catches } => {
                    self.body(body, env.clone(), owner)?;
                    for arm in catches {
                        // A catch pattern binds names, but declares no payload type.
                        let mut inner = env.clone();
                        let mut names = HashSet::new();
                        crate::core_bindings::reserve_pattern(&arm.pattern, &mut names);
                        for name in names {
                            inner.insert(name, self.slot(None));
                        }
                        self.body(&mut arm.body, inner, owner)?;
                    }
                }
                Stmt::FieldAssign { base, name, value } => {
                    let base = self.expression(base, &env, owner)?;
                    let value = self.expression(value, &env, owner)?;
                    self.rules.push((
                        owner.to_owned(),
                        Rule::Field {
                            base,
                            name: name.clone(),
                            value,
                        },
                    ));
                }
                Stmt::IndexAssign { base, index, value } => {
                    let base = self.expression(base, &env, owner)?;
                    let index = self.expression(index, &env, owner)?;
                    self.expect(index, Typ::Int, owner);
                    let item = self.expression(value, &env, owner)?;
                    self.rules
                        .push((owner.to_owned(), Rule::Index { base, item }));
                }
                Stmt::Break | Stmt::Continue | Stmt::Propagate => {}
            }
        }
        Ok(env)
    }

    fn solve(&mut self, fields: &Fields) -> Result<(), String> {
        // Each step binds a previously unknown slot or resolves a receiver.
        // A fixed point with missing facts is an error, never a default type.
        loop {
            let mut changed = false;
            for call in std::mem::take(&mut self.methods) {
                let Some(receiver) = &self.types[call.args[0]] else {
                    self.methods.push(call);
                    continue;
                };
                let method = &call.method;
                if let Some(ty) = scalar_method_result(receiver, method, call.args.len() - 1) {
                    self.expect(call.result, ty, &call.owner);
                } else if let Typ::Named(name) = receiver
                    && let Some(result) =
                        self.call(&format!("{name}-{method}"), &call.args, &call.owner)?
                {
                    self.same(call.result, result, &call.owner);
                }
            }
            for (context, rule) in &mut self.rules {
                // A scalar constraint must never turn a callable into a concrete local type.
                let callable = |slot: &Slot| self.closures.contains_key(slot);
                let conflicts = match &*rule {
                    Rule::Same(a, b) | Rule::Compare(a, b) => callable(a) || callable(b),
                    Rule::ToFloat32(value) => callable(value),
                    Rule::Branches { arms, .. } => arms.iter().any(|(slot, _)| callable(slot)),
                    Rule::Arithmetic { operands, .. } => operands.iter().any(callable),
                    Rule::Element { item, .. } | Rule::Index { item, .. } => callable(item),
                    Rule::Field { value, .. } => callable(value),
                    Rule::Destructure { .. } => false,
                };
                if conflicts {
                    return Err(format!(
                        ".in: type conflict in {context}: unexpected closure"
                    ));
                }
                let types = &mut self.types;
                let mut bind = |slot: &mut Option<Typ>, ty: &Typ| -> Result<(), String> {
                    match slot {
                        Some(existing) if existing != ty => {
                            return Err(format!(
                                ".in: type conflict in {context}: {existing:?} and {ty:?}"
                            ));
                        }
                        None => {
                            *slot = Some(ty.clone());
                            changed = true;
                        }
                        _ => {}
                    }
                    Ok(())
                };
                let comparison = matches!(rule, Rule::Compare(..));
                match rule {
                    Rule::Same(a, b) | Rule::Compare(a, b) => {
                        // Comparing to a number cannot fix an unknown argument's
                        // width before we see its callers. f32 can compare to either.
                        if comparison {
                            let numeric = |ty: &Typ| {
                                matches!(ty, Typ::Int | Typ::Float) || float32::is_f32(ty)
                            };
                            match (&types[*a], &types[*b]) {
                                (Some(x), Some(y))
                                    if numeric(x)
                                        && numeric(y)
                                        && (float32::is_f32(x) || float32::is_f32(y)) =>
                                {
                                    continue;
                                }
                                (None, Some(x)) | (Some(x), None) if numeric(x) => continue,
                                _ => {}
                            }
                        }
                        if let Some(ty) = types[*a].clone() {
                            bind(&mut types[*b], &ty)?;
                        } else if let Some(ty) = types[*b].clone() {
                            bind(&mut types[*a], &ty)?;
                        }
                    }
                    Rule::Branches { arms, result } => {
                        if let Some(ty) = arms
                            .iter()
                            .map(|&(slot, _)| slot)
                            .chain([*result])
                            .filter_map(|slot| types[slot].as_ref())
                            .find(|ty| **ty != Typ::Float && !float32::is_f32(ty))
                            .cloned()
                        {
                            bind(&mut types[*result], &ty)?;
                            for &(slot, _) in arms.iter() {
                                bind(&mut types[slot], &ty)?;
                            }
                            continue;
                        }
                        // A nonliteral Float fixes the join even before recursive
                        // operands resolve. Literals alone must wait for a width.
                        if arms
                            .iter()
                            .any(|&(slot, literal)| !literal && types[slot] == Some(Typ::Float))
                        {
                            bind(&mut types[*result], &Typ::Float)?;
                        } else if let Some((&(first, literal), rest)) = arms.split_first()
                            && let Some(initial) = types[first].clone()
                            && let Some((ty, _)) =
                                rest.iter()
                                    .try_fold((initial, literal), |(left, x), &(slot, y)| {
                                        Some((
                                            float_result(&left, types[slot].as_ref()?, [x, y])?,
                                            x && y,
                                        ))
                                    })
                        {
                            bind(&mut types[*result], &ty)?;
                        }
                    }
                    Rule::ToFloat32(value) => {
                        if let Some(ty) = &types[*value]
                            && !matches!(ty, Typ::Int | Typ::Float)
                            && !float32::is_f32(ty)
                        {
                            return Err(format!(
                                ".in: type conflict in {context}: expected f32, got {ty:?}"
                            ));
                        }
                    }
                    Rule::Arithmetic {
                        operands,
                        choices,
                        op,
                    } => {
                        choices.retain(|row| {
                            operands.iter().zip(row).all(|(&slot, ty)| {
                                types[slot].as_ref().is_none_or(|known| known == ty)
                            })
                        });
                        let Some(first) = choices.first() else {
                            return Err(format!(
                                ".in: type conflict in `{context}` for `{op}`: {:?}",
                                operands.map(|i| &types[i])
                            ));
                        };
                        for (i, &slot) in operands.iter().enumerate() {
                            if choices.iter().all(|row| row[i] == first[i]) {
                                bind(&mut types[slot], &first[i])?;
                            }
                        }
                    }
                    Rule::Element { array, item } => {
                        if let Some(Typ::Array(ty) | Typ::Vector(ty)) = types[*array].clone() {
                            bind(&mut types[*item], &ty)?;
                        } else if let Some(ty) = types[*item].clone() {
                            bind(&mut types[*array], &Typ::Array(Box::new(ty)))?;
                        }
                    }
                    // An indexed word can come from an array or an Int address.
                    // Only the base (possibly supplied by a later caller) tells us which.
                    Rule::Index { base, item } => match types[*base].clone() {
                        Some(Typ::Array(ty) | Typ::Vector(ty)) => bind(&mut types[*item], &ty)?,
                        Some(Typ::Int) => bind(&mut types[*item], &Typ::Int)?,
                        Some(ty) => {
                            return Err(format!(".in: cannot index {ty:?} in `{context}`"));
                        }
                        None => {}
                    },
                    Rule::Destructure {
                        scrutinee,
                        pattern,
                        bindings,
                    } => {
                        if let Some(ty) = &types[*scrutinee]
                            && !bindings.is_empty()
                        {
                            let captures = super::validate::value_arm_environment(
                                pattern,
                                ty,
                                &HashMap::new(),
                                fields,
                            )
                            .ok_or_else(|| {
                                format!(".in: `{pattern}` does not match {ty:?} in `{context}`")
                            })?;
                            for (name, slot) in bindings.drain() {
                                bind(&mut types[slot], &captures[&name])?;
                            }
                        }
                    }
                    Rule::Field { base, name, value } => {
                        if let Some(Typ::Named(owner)) = &types[*base]
                            && let Some(ty) = fields.get(owner).and_then(|f| f.get(name))
                        {
                            bind(&mut types[*value], ty)?;
                        }
                    }
                }
            }
            if !changed {
                return Ok(());
            }
        }
    }
}

pub(super) fn infer(
    module: &mut UnifiedModule,
    human: &HashMap<String, HumanHeader>,
    pending_globals: &mut HashSet<String>,
    fields: &Fields,
) -> Result<(), String> {
    let mut solver = Inference {
        references: crate::core_bindings::function_references(&module.decls),
        ..Inference::default()
    };
    let mut globals = Scope::new();
    for decl in &module.decls {
        match decl {
            Decl::Function {
                name, params, ret, ..
            } => {
                let header = human.get(name);
                let params = params
                    .iter()
                    .enumerate()
                    .map(|(i, (_, ty))| {
                        let omitted = header.is_some_and(|h| h.omitted_params.contains(&i));
                        solver.slot((!omitted).then(|| ty.clone()))
                    })
                    .collect();
                let result =
                    solver.slot((!header.is_some_and(|h| h.omitted_return)).then(|| ret.clone()));
                solver.signatures.insert(
                    name.clone(),
                    Signature {
                        params,
                        result,
                        inferred: header
                            .is_some_and(|h| h.omitted_return || !h.omitted_params.is_empty()),
                        has_return: false,
                    },
                );
            }
            Decl::Global { name, typ, .. } => {
                globals.insert(
                    name.clone(),
                    solver.slot((!pending_globals.contains(name)).then(|| typ.clone())),
                );
            }
            _ => {}
        }
    }
    for decl in &mut module.decls {
        match decl {
            Decl::Function {
                name, params, body, ..
            } if !body.is_empty() => {
                let sig = &solver.signatures[name];
                let mut scope = globals.clone();
                scope.extend(
                    params
                        .iter()
                        .zip(&sig.params)
                        .map(|((name, _), slot)| (name.clone(), *slot)),
                );
                let result = sig.result;
                solver.body(body, scope, name)?;
                if !solver.signatures[name].has_return
                    && human.get(name).is_some_and(|h| h.omitted_return)
                {
                    solver.expect(result, Typ::Void, name);
                }
            }
            Decl::Global {
                name,
                init: Some(expr),
                ..
            } => {
                let value = solver.expression(expr, &globals, name)?;
                solver
                    .rules
                    .push((name.clone(), solver.assignment(globals[name], value)));
            }
            _ => {}
        }
    }
    solver.solve(fields)?;
    let Inference {
        types,
        signatures,
        locals,
        ..
    } = solver;
    let resolved = |slot: Slot, label: &str| {
        types[slot].clone().ok_or_else(|| {
            format!(".in: cannot infer {label}; provide a concrete call or an explicit type")
        })
    };
    for (slot, typ, label) in locals {
        *typ = Some(resolved(slot, &label)?);
    }
    for decl in &mut module.decls {
        match decl {
            Decl::Function {
                name, params, ret, ..
            } if human.contains_key(name) => {
                let sig = &signatures[name];
                for ((param, ty), &slot) in params.iter_mut().zip(&sig.params) {
                    *ty = resolved(slot, &format!("parameter `{param}` of `{name}`"))?;
                }
                *ret = resolved(sig.result, &format!("return type of `{name}`"))?;
            }
            Decl::Global { name, typ, .. } if pending_globals.contains(name) => {
                if let Some(inferred) = &types[globals[name]] {
                    *typ = inferred.clone();
                    pending_globals.remove(name);
                }
            }
            _ => {}
        }
    }
    Ok(())
}
