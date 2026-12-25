//! A view local stores only the address. Field operations stay ordinary Core IR
//! memory intrinsics, so they see writes through other aliases between reads.
use crate::core_ir::{Decl, Expr, FIELD_MODIFY_PLACE_FIRST, Stmt, Typ, UnifiedModule};
use std::collections::{HashMap, HashSet};

fn named(expr: &Expr, name: &str) -> bool {
    matches!(expr, Expr::Ident(id) if id == name)
}

pub(super) fn lower(module: &mut UnifiedModule) -> Result<(), String> {
    let mut candidates = Vec::new();
    for (index, decl) in module.decls.iter_mut().enumerate() {
        let mut found = false;
        crate::core_opt::map_decl_exprs_mut(std::slice::from_mut(decl), &mut |e| {
            found |= matches!(e, Expr::Call { callee, .. } if named(callee, "view64"));
        });
        if found {
            candidates.push(index);
        }
    }
    if candidates.is_empty() {
        return Ok(());
    }
    let mut names = crate::core_bindings::module_names(&module.decls);
    if names.contains("view64") {
        return Ok(()); // An explicitly defined function wins over the builtin.
    }
    if names.contains("load64") || names.contains("store64") {
        return Err(".in: view64 requires the builtin load64 and store64".into());
    }
    names.extend(["load64".into(), "store64".into()]);
    let layouts: HashMap<_, _> = module
        .decls
        .iter()
        .filter_map(|decl| match decl {
            Decl::Struct { name, fields, .. } => Some((name.clone(), fields.clone())),
            _ => None,
        })
        .collect();
    for index in candidates {
        let Decl::Function { params, body, .. } = &mut module.decls[index] else {
            return Err(".in: view64 requires a function-local binding".into());
        };
        // Separate shadowed locals (including pattern bindings) before replacing
        // fields, and keep local names from intercepting the generated calls.
        crate::core_bindings::normalize_function(params, body, &names);
        Views {
            layouts: &layouts,
            locals: HashMap::new(),
        }
        .body(body)?;
    }
    Ok(())
}

type Fields = Vec<(String, Typ)>;

#[derive(Clone)]
struct Views<'a> {
    layouts: &'a HashMap<String, Fields>,
    locals: HashMap<String, &'a Fields>,
}

fn memory(op: &str, args: Vec<Expr>) -> Expr {
    Expr::Call {
        callee: Box::new(Expr::Ident(op.into())),
        args,
    }
}

impl Views<'_> {
    fn address(&self, base: &Expr, field: &str) -> Result<Option<Expr>, String> {
        let Expr::Ident(local) = base else {
            return Ok(None);
        };
        let Some(fields) = self.locals.get(local) else {
            return Ok(None);
        };
        let index = fields
            .iter()
            .position(|(name, _)| name == field)
            .ok_or_else(|| format!(".in: unknown view64 field `{local}.{field}`"))?;
        Ok(Some(Expr::Binary {
            op: "+".into(),
            lhs: Box::new(base.clone()),
            rhs: Box::new(Expr::IntLit(index as i64 * 8)),
        }))
    }

    fn expr(&self, expr: &mut Expr) -> Result<(), String> {
        match expr {
            Expr::Field { base, name } => {
                if let Some(addr) = self.address(base, name)? {
                    *expr = memory("load64", vec![addr]);
                } else {
                    self.expr(base)?;
                }
            }
            Expr::Ident(name) if self.locals.contains_key(name) => {
                return Err(format!(".in: view64 `{name}` requires a field"));
            }
            Expr::Call { callee, .. } if named(callee, "view64") => {
                return Err(".in: view64 requires a local binding".into());
            }
            Expr::Block { body, result } => {
                let mut inner = self.clone();
                inner.body(body)?;
                if let Some(result) = result {
                    inner.expr(result)?;
                }
            }
            Expr::Closure { body, .. } => self.clone().body(body)?,
            _ => {
                let mut result = Ok(());
                crate::core_ir::for_each_expr_child_mut(expr, &mut |child| {
                    if result.is_ok() {
                        result = self.expr(child);
                    }
                });
                result?;
            }
        }
        Ok(())
    }

    fn body(&mut self, body: &mut [Stmt]) -> Result<(), String> {
        for stmt in body {
            match stmt {
                Stmt::Let(local, typ, Expr::Call { callee, args }) if named(callee, "view64") => {
                    let [Expr::Ident(record), base, Expr::IntLit(bytes)] = args.as_mut_slice()
                    else {
                        return Err(
                            ".in: expected view64(Struct, address, constant-byte-count)".into()
                        );
                    };
                    let fields = self
                        .layouts
                        .get(record)
                        .ok_or_else(|| format!(".in: unknown view64 struct `{record}`"))?;
                    let mut seen = HashSet::new();
                    if fields.is_empty()
                        || fields.iter().any(|(name, ty)| {
                            *ty != Typ::Int
                                || !super::util::is_ident_name(name)
                                || !seen.insert(name)
                        })
                    {
                        return Err(format!(
                            ".in: view64 `{record}` requires distinct Int fields"
                        ));
                    }
                    let size = fields.len() as i64 * 8;
                    if *bytes != size {
                        return Err(format!(
                            ".in: view64 `{record}` requires exactly {size} bytes, got {bytes}"
                        ));
                    }
                    if typ.is_some() {
                        return Err(".in: view64 requires an unannotated local binding".into());
                    }
                    if let Expr::IntLit(addr) = base
                        && (*addr == 0
                            || *addr % 8 != 0
                            || (*addr as u64).checked_add(size as u64 - 1).is_none())
                    {
                        return Err(".in: view64 requires a non-null, aligned address range without wraparound".into());
                    }
                    self.expr(base)?;
                    self.locals.insert(local.clone(), fields);
                    *stmt = Stmt::Let(
                        local.clone(),
                        Some(Typ::Int),
                        std::mem::replace(base, Expr::UnitLit),
                    );
                }
                Stmt::Assign(name, _) if self.locals.contains_key(name) => {
                    return Err(format!(".in: cannot reassign view64 `{name}`"));
                }
                Stmt::FieldAssign { base, name, value } => {
                    self.expr(value)?;
                    if let Some(addr) = self.address(base, name)? {
                        *stmt = Stmt::Expr(memory(
                            "store64",
                            vec![addr, std::mem::replace(value, Expr::UnitLit)],
                        ));
                    } else {
                        self.expr(base)?;
                    }
                }
                Stmt::Expr(Expr::Call { callee, args })
                    if named(callee, FIELD_MODIFY_PLACE_FIRST) =>
                {
                    if let [base, Expr::StringLit(field), rhs, Expr::StringLit(op)] =
                        args.as_mut_slice()
                        && let Some(addr) = self.address(base, field)?
                    {
                        self.expr(rhs)?;
                        let value = Expr::Binary {
                            op: op.clone(),
                            lhs: Box::new(memory("load64", vec![addr.clone()])),
                            rhs: Box::new(std::mem::replace(rhs, Expr::UnitLit)),
                        };
                        *stmt = Stmt::Expr(memory("store64", vec![addr, value]));
                    } else {
                        for arg in args {
                            self.expr(arg)?;
                        }
                    }
                }
                Stmt::Let(_, _, e)
                | Stmt::Assign(_, e)
                | Stmt::Return(Some(e))
                | Stmt::Expr(e)
                | Stmt::Throw(e) => self.expr(e)?,
                Stmt::IndexAssign { base, index, value } => {
                    for e in [base, index, value] {
                        self.expr(e)?;
                    }
                }
                Stmt::If {
                    cond,
                    then_body,
                    else_body,
                } => {
                    self.expr(cond)?;
                    self.clone().body(then_body)?;
                    self.clone().body(else_body)?;
                }
                Stmt::Loop { cond, body, .. } => {
                    if let Some(cond) = cond {
                        self.expr(cond)?;
                    }
                    self.clone().body(body)?;
                }
                Stmt::Match { scrutinee, arms } => {
                    self.expr(scrutinee)?;
                    for arm in arms {
                        if let Some(guard) = &mut arm.guard {
                            self.expr(guard)?;
                        }
                        self.clone().body(&mut arm.body)?;
                    }
                }
                Stmt::Try { body, catches } => {
                    self.clone().body(body)?;
                    for catch in catches {
                        self.clone().body(&mut catch.body)?;
                    }
                }
                Stmt::Declare(..)
                | Stmt::Return(None)
                | Stmt::Break
                | Stmt::Continue
                | Stmt::Propagate => {}
            }
        }
        Ok(())
    }
}
