//! Native leaf functions can keep their inputs and results in S
//! registers. Discard the trial emission if any step needs the general path.
use super::{CodeEmitter, Expr, FunctionInfo, Stmt, Typ, aarch64};
use crate::core_ir::FloatVal;
use std::collections::HashMap;

pub(super) fn leaf(func: &FunctionInfo) -> Option<CodeEmitter> {
    if func.float_result != Some(32)
        || func.params.len() > 8
        || func.float_params.len() != func.params.len()
        || func.float_params.iter().any(|&width| width != 32)
    {
        return None;
    }
    let mut registers = Registers {
        code: CodeEmitter::new(),
        names: func
            .params
            .iter()
            .enumerate()
            .map(|(i, (name, _))| (name.as_str(), i as u8))
            .collect(),
        // S0–S7 hold arguments. V8–V15 have callee-saved low halves.
        next: 16,
    };
    registers.block(&func.body)?;
    Some(registers.code)
}

struct Registers<'a> {
    code: CodeEmitter,
    names: HashMap<&'a str, u8>,
    next: u8,
}

impl<'a> Registers<'a> {
    fn block(&mut self, statements: &'a [Stmt]) -> Option<()> {
        let (Stmt::Return(Some(result)), body) = statements.split_last()? else {
            return None;
        };
        for stmt in body {
            match stmt {
                Stmt::Let(name, None | Some(Typ::Float), value) => {
                    let reg = self.value(value)?;
                    self.names.insert(name, reg);
                }
                Stmt::If {
                    cond: Expr::Binary { op, lhs, rhs },
                    then_body,
                    else_body,
                } if else_body.is_empty() => {
                    let skip = super::lower_util::comparison_cond(op, true).ok()? ^ 1;
                    let next = self.next;
                    let left = self.value(lhs)?;
                    let right = self.value(rhs)?;
                    self.code.emit_u32(aarch64::fcmp_s(left, right));
                    let branch = self.code.emit_insn(aarch64::b_cond(skip, 0));
                    // The taken arm returns, so its bindings cannot reach the join.
                    let names = self.names.clone();
                    self.block(then_body)?;
                    self.names = names;
                    self.next = next;
                    let offset = self.code.len() - branch;
                    if offset >= 1 << 20 {
                        return None;
                    }
                    self.code
                        .patch_u32(branch, aarch64::b_cond(skip, offset as i32));
                }
                _ => return None,
            }
        }
        let reg = self.value(result)?;
        if reg != 0 {
            self.code.emit_u32(aarch64::fmov_s(0, reg));
        }
        self.code.emit_u32(aarch64::ret());
        Some(())
    }

    // X9 holds the word and X10 the immediate. Restrict the right operand
    // to a literal so nested expressions never spill a live word.
    fn word(&mut self, value: &Expr) -> Option<()> {
        match value {
            Expr::Unary { op, expr } if op == "float-to-bits-f32" => {
                let reg = self.value(expr)?;
                self.code.emit_u32(aarch64::fmov_s_to_gp(9, reg));
            }
            Expr::Binary { op, lhs, rhs } => {
                let Expr::IntLit(n) = rhs.as_ref() else {
                    return None;
                };
                let instruction = match op.as_str() {
                    "+" => aarch64::add_reg64,
                    "&" => aarch64::and_reg64,
                    "^" => aarch64::eor_reg64,
                    ">>" => aarch64::asr_reg64,
                    _ => return None,
                };
                self.word(lhs)?;
                self.code.emit_insns(&aarch64::load_i64(10, *n));
                self.code.emit_u32(instruction(9, 9, 10));
            }
            _ => return None,
        }
        Some(())
    }

    fn allocate(&mut self) -> Option<u8> {
        let reg = self.next;
        self.next += 1;
        (reg < 32).then_some(reg)
    }

    fn value(&mut self, value: &Expr) -> Option<u8> {
        match value {
            Expr::Ident(name) => self.names.get(name.as_str()).copied(),
            Expr::Unary { op, expr } if op == "bits-to-float-f32" => {
                self.word(expr)?;
                let reg = self.allocate()?;
                self.code.emit_u32(aarch64::fmov_s_from_gp(reg, 9));
                Some(reg)
            }
            Expr::FloatLit(FloatVal(x)) if f64::from(*x as f32) == *x => {
                let reg = self.allocate()?;
                self.code
                    .emit_insns(&aarch64::load_i64(9, i64::from((*x as f32).to_bits())));
                self.code.emit_u32(aarch64::fmov_s_from_gp(reg, 9));
                Some(reg)
            }
            // A cast alone can also narrow a wide expression. Require proof
            // that both operands are single-precision values at every step.
            Expr::Unary { op, expr } if op == "float-cast-f32" => {
                let Expr::Binary { op, lhs, rhs } = expr.as_ref() else {
                    return self.value(expr);
                };
                let instruction = match op.as_str() {
                    "+" => aarch64::fadd_s,
                    "-" => aarch64::fsub_s,
                    "*" => aarch64::fmul_s,
                    "/" => aarch64::fdiv_s,
                    _ => return None,
                };
                let lhs = self.value(lhs)?;
                let rhs = self.value(rhs)?;
                let reg = self.allocate()?;
                self.code.emit_u32(instruction(reg, lhs, rhs));
                Some(reg)
            }
            _ => None,
        }
    }
}
