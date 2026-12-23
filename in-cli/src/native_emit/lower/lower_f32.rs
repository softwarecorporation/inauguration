//! Try registers alone first, then typed slots across calls and joins.
//! Discard both instructions and call sites if an operation needs the general path.
use super::{
    CodeEmitter, Expr, FunctionInfo, FunctionReferenceKind, PendingCall, Stmt, Typ, aarch64,
};
use crate::core_ir::FloatVal;
use aarch64::REG_SP as SP;
use std::collections::HashMap;

pub(super) fn lower(
    func: &FunctionInfo,
    functions: &HashMap<String, FunctionInfo>,
) -> Option<(CodeEmitter, Vec<PendingCall>)> {
    // A bit-preserving C wrapper can have an entirely integer signature.
    let bits_wrapper = matches!(func.body.as_slice(),
        [Stmt::Return(Some(Expr::Unary { op, .. }))] if op == "float-to-bits-f32");
    let integer_result = func.ret == Typ::Int && (func.float_params.contains(&32) || bits_wrapper);
    if (!integer_result && func.float_result != Some(32))
        || func.params.len() > 8
        || (!func.float_params.is_empty() && func.float_params.len() != func.params.len())
    {
        return None;
    }
    let emit = |framed| {
        let mut registers = Registers {
            code: CodeEmitter::new(),
            functions,
            calls: Vec::new(),
            framed,
            bytes: 0,
            frame_size: 0,
            integer_result,
            names: HashMap::new(),
            // S0–S7 hold arguments. V8–V15 have callee-saved low halves.
            next: 16,
        };
        let reserve = framed.then(|| {
            registers.code.emit_u32(aarch64::stp_pre(29, 30, -16));
            registers.code.emit_u32(aarch64::mov_reg64(29, SP));
            registers.code.emit_insn(0)
        });
        let mut floats = 0;
        let mut words = 0;
        for (i, param) in func.params.iter().enumerate() {
            let register = match (&param.1, func.float_params.get(i).copied().unwrap_or(0)) {
                (Typ::Float, 32) => {
                    floats += 1;
                    Register::Single(floats - 1)
                }
                (Typ::Int, 0) => {
                    words += 1;
                    Register::Word(words - 1)
                }
                _ => return None,
            };
            let location = if framed {
                registers.spill(register)?
            } else {
                register
            };
            registers.names.insert(param.0.as_str(), location);
        }
        registers.block(&func.body)?;
        if let Some(reserve) = reserve {
            let size = registers.frame_size.next_multiple_of(16);
            registers
                .code
                .patch_u32(reserve, aarch64::sub_imm64(SP, SP, size as u16));
        }
        Some((registers.code, registers.calls))
    };
    emit(false).or_else(|| emit(true))
}

#[derive(Clone, Copy)]
enum Register {
    Single(u8),
    Word(u8),
    SavedSingle(u32),
    SavedWord(u32),
}

struct Registers<'a> {
    code: CodeEmitter,
    functions: &'a HashMap<String, FunctionInfo>,
    calls: Vec<PendingCall>,
    framed: bool,
    bytes: u32,
    frame_size: u32,
    integer_result: bool,
    names: HashMap<&'a str, Register>,
    next: u8,
}

impl<'a> Registers<'a> {
    fn spill(&mut self, register: Register) -> Option<Register> {
        let location = match register {
            Register::Single(reg) => {
                self.code.emit_u32(aarch64::str_s(reg, SP, self.bytes));
                self.bytes += 4;
                Register::SavedSingle(self.bytes - 4)
            }
            Register::Word(reg) => {
                self.bytes = self.bytes.next_multiple_of(8);
                self.code.emit_u32(aarch64::str64(reg, SP, self.bytes));
                self.bytes += 8;
                Register::SavedWord(self.bytes - 8)
            }
            _ => return None,
        };
        self.frame_size = self.frame_size.max(self.bytes);
        (self.bytes <= 4080).then_some(location)
    }

    fn block(&mut self, statements: &'a [Stmt]) -> Option<()> {
        let (Stmt::Return(Some(result)), body) = statements.split_last()? else {
            return None;
        };
        self.statements(body)?;
        if self.integer_result {
            self.word(result)?;
            self.code.emit_u32(aarch64::mov_reg64(0, 9));
        } else {
            let reg = self.value(result)?;
            if reg != 0 {
                self.code.emit_u32(aarch64::fmov_s(0, reg));
            }
        }
        if self.framed {
            self.code.emit_u32(aarch64::mov_reg64(SP, 29));
            self.code.emit_u32(aarch64::ldp_post(29, 30, 16));
        }
        self.code.emit_u32(aarch64::ret());
        Some(())
    }

    // Branch to the caller's destination on `when`, otherwise fall through.
    fn branch_if(&mut self, cond: &'a Expr, when: bool, sites: &mut Vec<(u32, u8)>) -> Option<()> {
        let Expr::Binary { op, lhs, rhs } = cond else {
            return None;
        };
        if matches!(op.as_str(), "&&" | "||") {
            let short = op == "||";
            if short == when {
                self.branch_if(lhs, when, sites)?;
                return self.branch_if(rhs, when, sites);
            }
            let mut skip = Vec::new();
            self.branch_if(lhs, short, &mut skip)?;
            self.branch_if(rhs, when, sites)?;
            return self.patch_here(skip);
        }
        let next = self.next;
        let flags = if let Expr::IntLit(n) = rhs.as_ref() {
            self.word(lhs)?;
            if *n == 0 {
                self.code.emit_u32(aarch64::cmp_reg64(9, 31));
            } else {
                self.code.emit_insns(&aarch64::load_i64(10, *n));
                self.code.emit_u32(aarch64::cmp_reg64(9, 10));
            }
            super::lower_util::comparison_cond(op, false).ok()?
        } else {
            let left = self.value(lhs)?;
            let right = self.value(rhs)?;
            self.code.emit_u32(aarch64::fcmp_s(left, right));
            super::lower_util::comparison_cond(op, true).ok()?
        };
        self.next = next;
        sites.push((self.code.emit_insn(0), flags ^ u8::from(!when)));
        Some(())
    }

    fn patch_here(&mut self, sites: Vec<(u32, u8)>) -> Option<()> {
        for (site, flags) in sites {
            let offset = self.code.len() - site;
            if offset >= 1 << 20 {
                return None;
            }
            self.code
                .patch_u32(site, aarch64::b_cond(flags, offset as i32));
        }
        Some(())
    }

    fn statements(&mut self, body: &'a [Stmt]) -> Option<()> {
        for stmt in body {
            match stmt {
                Stmt::Let(name, ty, value)
                    if self.framed
                        && match ty {
                            Some(ty) => *ty == Typ::Int,
                            None => {
                                matches!(value, Expr::Index { .. } | Expr::IntLit(_))
                                    || matches!(value, Expr::Unary { op, .. } if op == "float-to-bits-f32")
                            }
                        } =>
                {
                    self.word(value)?;
                    let location = self.spill(Register::Word(9))?;
                    self.names.insert(name, location);
                }
                Stmt::Let(name, None | Some(Typ::Float), value) => {
                    let reg = self.value(value)?;
                    let mut location = Register::Single(reg);
                    if self.framed {
                        location = self.spill(location)?;
                    }
                    self.names.insert(name, location);
                }
                Stmt::Assign(name, value) if self.framed => {
                    match *self.names.get(name.as_str())? {
                        Register::SavedSingle(slot) => {
                            let reg = self.value(value)?;
                            self.code.emit_u32(aarch64::str_s(reg, SP, slot));
                        }
                        Register::SavedWord(slot) => {
                            self.word(value)?;
                            self.code.emit_u32(aarch64::str64(9, SP, slot));
                        }
                        _ => return None,
                    }
                }
                Stmt::If {
                    cond,
                    then_body,
                    else_body,
                } if else_body.is_empty() || self.framed => {
                    let mut skip = Vec::new();
                    self.branch_if(cond, false, &mut skip)?;
                    let next = self.next;
                    let names = self.names.clone();
                    if matches!(then_body.last(), Some(Stmt::Return(_))) {
                        self.block(then_body)?;
                    } else if self.framed {
                        self.statements(then_body)?;
                    } else {
                        return None;
                    }
                    self.names.clone_from(&names);
                    self.next = next;
                    let end = (!else_body.is_empty()).then(|| self.code.emit_insn(aarch64::b(0)));
                    self.patch_here(skip)?;
                    if let Some(end) = end {
                        self.statements(else_body)?;
                        self.names = names;
                        self.code
                            .patch_u32(end, aarch64::b((self.code.len() - end).try_into().ok()?));
                    }
                }
                _ => return None,
            }
            if self.framed {
                self.next = 16;
            }
        }
        Some(())
    }

    // X9 holds the word and X10 the immediate or index. Restrict the right operand
    // to a literal so nested expressions never spill a live word.
    fn word(&mut self, value: &'a Expr) -> Option<()> {
        match value {
            Expr::Ident(name) => match *self.names.get(name.as_str())? {
                Register::Word(reg) => self.code.emit_u32(aarch64::mov_reg64(9, reg)),
                Register::SavedWord(slot) => self.code.emit_u32(aarch64::ldr64(9, SP, slot)),
                _ => return None,
            },
            Expr::Index { base, index } if matches!(base.as_ref(), Expr::Ident(_)) => {
                if let Expr::IntLit(i @ 0..=4095) = index.as_ref() {
                    self.word(base)?;
                    self.code.emit_u32(aarch64::ldr64(9, 9, *i as u32 * 8));
                } else if matches!(index.as_ref(), Expr::Ident(_)) {
                    // Loading the base identifier only touches X9. LDR scales X10 by eight.
                    self.word(index)?;
                    self.code.emit_u32(aarch64::mov_reg64(10, 9));
                    self.word(base)?;
                    self.code.emit_u32(aarch64::ldr64_reg_offset(9, 9, 10));
                } else {
                    return None;
                }
            }
            Expr::IntLit(n) => self.code.emit_insns(&aarch64::load_i64(9, *n)),
            // FCVTZ saturates in the destination width and maps NaN to zero.
            // A write to W9 zero-extends, so restore the sign for i32 only.
            Expr::Unary { op, expr } if op.starts_with("float-saturate-") => {
                let reg = self.value(expr)?;
                match op.as_str() {
                    "float-saturate-i64" => self.code.emit_u32(aarch64::fcvtzs_x_s(9, reg)),
                    "float-saturate-u32" => self.code.emit_u32(aarch64::fcvtzu_w_s(9, reg)),
                    "float-saturate-i32" => {
                        self.code.emit_u32(aarch64::fcvtzs_w_s(9, reg));
                        self.code.emit_u32(aarch64::sxtw(9, 9));
                    }
                    _ => return None,
                }
            }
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

    fn call(&mut self, callee: &Expr, args: &'a [Expr]) -> Option<u8> {
        let Expr::Ident(name) = callee else {
            return None;
        };
        let target = self.functions.get(name)?;
        if target.may_throw
            || target.body.is_empty()
            || target.float_result != Some(32)
            || target.params.len() != args.len()
            || target.float_params.len() != args.len()
            || args.len() > 8
        {
            return None;
        }
        // Later arguments may call another function. Save the live expression
        // registers and stage every argument before touching ABI registers.
        let live = self.next;
        let saved = self.bytes;
        for reg in 16..live {
            self.spill(Register::Single(reg))?;
        }
        let mut slots = Vec::new();
        for ((arg, (_, typ)), width) in args.iter().zip(&target.params).zip(&target.float_params) {
            self.next = 16;
            let register = match (typ, width) {
                (Typ::Float, 32) => Register::Single(self.value(arg)?),
                (Typ::Int, 0) => {
                    self.word(arg)?;
                    Register::Word(9)
                }
                _ => return None,
            };
            slots.push(self.spill(register)?);
        }
        let (mut s, mut x) = (0, 0);
        for slot in slots {
            match slot {
                Register::SavedSingle(offset) => {
                    self.code.emit_u32(aarch64::ldr_s(s, SP, offset));
                    s += 1;
                }
                Register::SavedWord(offset) => {
                    self.code.emit_u32(aarch64::ldr64(x, SP, offset));
                    x += 1;
                }
                _ => return None,
            }
        }
        self.calls.push(PendingCall {
            site: self.code.emit_insn(aarch64::bl(0)),
            target: name.clone(),
            kind: FunctionReferenceKind::Call,
        });
        for reg in 16..live {
            self.code
                .emit_u32(aarch64::ldr_s(reg, SP, saved + u32::from(reg - 16) * 4));
        }
        self.bytes = saved;
        self.next = live;
        let result = self.allocate()?;
        self.code.emit_u32(aarch64::fmov_s(result, 0));
        Some(result)
    }

    fn value(&mut self, value: &'a Expr) -> Option<u8> {
        match value {
            // min/max expand into scoped temporaries and lazy conditionals. Preserve
            // their NaN payload and signed-zero rules rather than substituting FMIN.
            Expr::Block {
                body,
                result: Some(result),
            } if self.framed => {
                let names = self.names.clone();
                let saved = self.bytes;
                for statement in body {
                    let Stmt::Let(name, None | Some(Typ::Float), expr) = statement else {
                        return None;
                    };
                    let reg = self.value(expr)?;
                    let location = self.spill(Register::Single(reg))?;
                    self.names.insert(name, location);
                }
                let reg = self.value(result)?;
                self.names = names;
                self.bytes = saved;
                Some(reg)
            }
            Expr::Conditional {
                cond,
                then_expr,
                else_expr,
            } if self.framed => {
                if let Expr::BoolLit(test) = cond.as_ref() {
                    return self.value(if *test { then_expr } else { else_expr });
                }
                let mut skip = Vec::new();
                self.branch_if(cond, false, &mut skip)?;
                let next = self.next;
                let yes = self.value(then_expr)?;
                if yes != next {
                    self.code.emit_u32(aarch64::fmov_s(next, yes));
                }
                let end = self.code.emit_insn(aarch64::b(0));
                self.patch_here(skip)?;
                self.next = next;
                let no = self.value(else_expr)?;
                if no != next {
                    self.code.emit_u32(aarch64::fmov_s(next, no));
                }
                let offset = self.code.len() - end;
                if offset >= 1 << 27 {
                    return None;
                }
                self.code.patch_u32(end, aarch64::b(offset as i32));
                self.next = next;
                self.allocate()
            }
            Expr::Ident(name) => match *self.names.get(name.as_str())? {
                Register::Single(reg) => Some(reg),
                Register::SavedSingle(slot) => {
                    let reg = self.allocate()?;
                    self.code.emit_u32(aarch64::ldr_s(reg, SP, slot));
                    Some(reg)
                }
                _ => None,
            },
            Expr::Call { callee, args } if self.framed => self.call(callee, args),
            Expr::Unary { op, expr } if op == "float-sqrt-f32" => {
                let source = self.value(expr)?;
                let reg = self.allocate()?;
                self.code.emit_u32(aarch64::fsqrt_s(reg, source));
                Some(reg)
            }
            Expr::Unary { op, expr } if op == "int-to-float-f32" => {
                self.word(expr)?;
                let reg = self.allocate()?;
                self.code.emit_u32(aarch64::scvtf_s(reg, 9));
                Some(reg)
            }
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
