//! Straight-line native functions can keep their inputs and results in S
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
    let (Stmt::Return(Some(result)), body) = func.body.split_last()? else {
        return None;
    };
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
    for stmt in body {
        let Stmt::Let(name, None | Some(Typ::Float), value) = stmt else {
            return None;
        };
        let reg = registers.value(value)?;
        registers.names.insert(name, reg);
    }
    let reg = registers.value(result)?;
    if reg != 0 {
        registers.code.emit_u32(aarch64::fmov_s(0, reg));
    }
    registers.code.emit_u32(aarch64::ret());
    Some(registers.code)
}

struct Registers<'a> {
    code: CodeEmitter,
    names: HashMap<&'a str, u8>,
    next: u8,
}

impl Registers<'_> {
    fn allocate(&mut self) -> Option<u8> {
        let reg = self.next;
        self.next += 1;
        (reg < 32).then_some(reg)
    }

    fn value(&mut self, value: &Expr) -> Option<u8> {
        match value {
            Expr::Ident(name) => self.names.get(name.as_str()).copied(),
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
