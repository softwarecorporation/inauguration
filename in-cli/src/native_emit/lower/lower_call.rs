//! Core IR → AArch64 call lowering.

use super::lower_expr::{lower_expr_into, native_expr_type};
use super::lower_stdlib;
use super::lower_stmt::lower_struct_expr_into_slots;
use super::lower_util::pick_scratch;
use super::{
    FunctionInfo, LocalSlot, LowerCtx, PendingCall, PendingInrtCall, TL_EXTERNAL_REFS,
    TL_NATIVE_MODE, base_struct_name, find_field_offset, is_native_scalar_type, native_link_name,
    native_param_abi_slots, native_struct_fields,
};
use crate::core_ir::{Expr, Typ};
use crate::inrt::{inrt_builtin_param_slots, is_inrt_builtin};
use crate::native_emit::aarch64::{self, CodeEmitter};
use std::collections::HashMap;

/// Copy the bytes in (x0, x1) into a fresh length-prefixed String in x0.
fn emit_string_copy(
    emitter: &mut CodeEmitter,
    ctx: &mut LowerCtx<'_>,
    slots: usize,
) -> Result<(), String> {
    use aarch64::{REG_SP, REG_XZR};
    let ptr = ctx.call_arg_temps[slots];
    let len = ctx.call_arg_temps[slots + 1];
    emitter.emit_u32(aarch64::str64(0, REG_SP, ptr));
    emitter.emit_u32(aarch64::str64(1, REG_SP, len));
    emitter.emit_u32(aarch64::add_imm64(0, 1, 15));
    emitter.emit_u32(aarch64::movz64(2, 3, 0));
    emitter.emit_u32(aarch64::lsr_reg64(0, 0, 2));
    lower_stdlib::emit_stdlib_wrapper_register_call(emitter, ctx, "in_vec_alloc", 0)?;
    emitter.emit_u32(aarch64::cmp_reg64(0, REG_XZR));
    emitter.emit_u32(aarch64::b_cond(1, 8));
    emitter.emit_u32(aarch64::brk(0));
    emitter.emit_u32(aarch64::ldr64(1, REG_SP, len));
    emitter.emit_u32(aarch64::ldr64(2, REG_SP, ptr));
    emitter.emit_u32(aarch64::str64(1, 0, 0));
    let head = emitter.len();
    emitter.emit_u32(aarch64::cmp_reg64(1, REG_XZR));
    let done = emitter.emit_insn(aarch64::b_cond(0, 0));
    emitter.emit_u32(aarch64::sub_imm64(1, 1, 1));
    emitter.emit_u32(aarch64::add_reg64(3, 2, 1));
    emitter.emit_u32(aarch64::ldrb(4, 3, 0));
    emitter.emit_u32(aarch64::add_reg64(3, 0, 1));
    emitter.emit_u32(aarch64::strb(4, 3, 8));
    emitter.emit_u32(aarch64::b(head as i32 - emitter.len() as i32));
    emitter.patch_u32(done, aarch64::b_cond(0, emitter.len() as i32 - done as i32));
    Ok(())
}

// x0 points at the payload. Commit a new edge only after matching every
// byte of a whitespace scalar; x2..x3 then feeds the usual slice copy.
fn trim_bounds(e: &mut CodeEmitter) {
    use aarch64 as a;
    e.emit_u32(a::movz64(8, 8, 0));
    for (edge, limit, backwards) in [(2, 3, false), (3, 2, true)] {
        let head = e.len();
        e.emit_u32(a::mov_reg64(4, edge));
        e.emit_u32(a::mov_zero64(5));
        let mut done = Vec::new();
        let mut matched = Vec::new();
        for words in crate::core_ir::rust_arrays::whitespace_words(backwards) {
            if words.is_empty() {
                break;
            }
            e.emit_u32(a::cmp_reg64(4, limit));
            done.push(e.emit_insn(a::b_cond(0, 0)));
            if backwards {
                e.emit_u32(a::sub_imm64(4, 4, 1));
            }
            e.emit_u32(a::add_reg64(6, 0, 4));
            e.emit_u32(a::ldrb(6, 6, 0));
            if !backwards {
                e.emit_u32(a::add_imm64(4, 4, 1));
            }
            e.emit_u32(a::lsl_reg64(5, 5, 8));
            e.emit_u32(a::orr_reg64(5, 5, 6));
            for &word in words {
                e.emit_insns(&a::load_i64(7, word));
                e.emit_u32(a::cmp_reg64(5, 7));
                matched.push(e.emit_insn(a::b_cond(0, 0)));
            }
        }
        e.emit_u32(a::b(12));
        for site in matched {
            e.patch_u32(site, a::b_cond(0, (e.len() - site) as i32));
        }
        e.emit_u32(a::mov_reg64(edge, 4));
        e.emit_u32(a::b(head as i32 - e.len() as i32));
        for site in done {
            e.patch_u32(site, a::b_cond(0, (e.len() - site) as i32));
        }
    }
}

pub(crate) fn lower_call(
    emitter: &mut CodeEmitter,
    ctx: &mut LowerCtx<'_>,
    callee: &Expr,
    args: &[Expr],
    rd: u8,
    functions: &HashMap<String, FunctionInfo>,
    pending_calls: &mut Vec<PendingCall>,
    fn_name: &str,
) -> Result<(), String> {
    let Expr::Ident(target) = callee else {
        return Err(format!(
            "native-lower: dynamic call target unsupported in `{fn_name}`"
        ));
    };
    let shadowed = || {
        functions.contains_key(target)
            || ctx.locals.contains_key(target)
            || ctx.param_types.contains_key(target)
            || ctx.global_types.contains_key(target)
    };
    if target == crate::core_ir::rust_arrays::JOIN_STRINGS {
        use aarch64::REG_SP;
        let [slice, separator] = args else {
            return Err("native-lower: invalid Rust slice join arity".into());
        };
        // A later effectful argument can spill the checked view into a local.
        let checked_view = match slice {
            Expr::Ident(name) => ctx.locals.contains_key(name),
            Expr::Call { callee, .. } => matches!(callee.as_ref(), Expr::Ident(name)
                if crate::core_ir::rust_arrays::slice_arity(name).is_some()),
            _ => false,
        };
        if !checked_view
            || shadowed()
            || native_expr_type(slice, ctx, functions).map(|t| t.canonical())
                != Some(Typ::Array(Box::new(Typ::String)))
            || native_expr_type(separator, ctx, functions).map(|t| t.canonical())
                != Some(Typ::String)
        {
            return Err("native-lower: invalid Rust slice join".into());
        }
        let slots = ctx.acquire_call_arg_slots(fn_name, 2)?;
        let ptr = ctx.call_arg_temps[slots];
        let len = ctx.call_arg_temps[slots + 1];
        lower_slice_array(
            emitter,
            ctx,
            slice,
            &Typ::String,
            functions,
            pending_calls,
            fn_name,
        )?;
        emitter.emit_u32(aarch64::str64(0, REG_SP, ptr));
        emitter.emit_u32(aarch64::str64(1, REG_SP, len));
        lower_expr_into(
            emitter,
            ctx,
            separator,
            2,
            functions,
            pending_calls,
            fn_name,
        )?;
        emitter.emit_u32(aarch64::ldr64(0, REG_SP, ptr));
        emitter.emit_u32(aarch64::ldr64(1, REG_SP, len));
        ctx.release_call_arg_temps();
        if !TL_NATIVE_MODE.with(|mode| *mode.borrow()) {
            return lower_stdlib::emit_stdlib_wrapper_register_call(
                emitter,
                ctx,
                "in_vec_join",
                rd,
            );
        }
        ctx.pending_inrt_calls.push(PendingInrtCall {
            site: emitter.emit_insn(aarch64::bl(0)),
            target: target.clone(),
        });
        if rd != 0 {
            emitter.emit_u32(aarch64::mov_reg64(rd, 0));
        }
        return Ok(());
    }
    if let Some(arity) = crate::core_ir::rust_arrays::slice_arity(target) {
        use aarch64::{REG_SP, REG_XZR};
        if args.len() != arity
            || shadowed()
            || args[1..].iter().any(|bound| {
                native_expr_type(bound, ctx, functions).map(|t| t.canonical()) != Some(Typ::Int)
            })
        {
            return Err("native-lower: invalid Rust slice operation".into());
        }
        let base = native_expr_type(&args[0], ctx, functions)
            .map(|t| t.canonical())
            .ok_or("native-lower: unknown slice receiver")?;
        let view = crate::core_ir::rust_arrays::slice_type(target, base.clone())
            .ok_or("native-lower: unsupported slice receiver")?;
        let strings = matches!(&view, Typ::Vector(elem) if **elem == Typ::String);
        let slots = ctx.acquire_call_arg_slots(fn_name, if strings { 5 } else { 3 })?;
        let ptr = ctx.call_arg_temps[slots];
        let len = ctx.call_arg_temps[slots + 1];
        let start = ctx.call_arg_temps[slots + 2];
        // Preserve the receiver and each bound across subsequent calls.
        match &base {
            Typ::String => {
                lower_expr_into(emitter, ctx, &args[0], 0, functions, pending_calls, fn_name)?;
                emitter.emit_u32(aarch64::ldr64(1, 0, 0));
                emitter.emit_u32(aarch64::add_imm64(0, 0, 8));
            }
            Typ::Array(elem) => {
                lower_slice_array(
                    emitter,
                    ctx,
                    &args[0],
                    elem,
                    functions,
                    pending_calls,
                    fn_name,
                )?;
            }
            Typ::Vector(elem) => {
                lower_vector_call_arg(
                    emitter,
                    ctx,
                    &args[0],
                    elem,
                    0,
                    functions,
                    pending_calls,
                    fn_name,
                )?;
            }
            _ => unreachable!(),
        }
        if matches!(view, Typ::Vector(_)) {
            if matches!(base, Typ::Array(_)) {
                // A borrowed slice has no capacity word. Only its length is readable.
                emitter.emit_u32(aarch64::mov_reg64(2, 1));
            }
            super::lower_expr::emit_vector_clone(emitter, ctx, rd);
            if strings {
                // Replace each pointer in the new vector with an owned payload.
                // The allocator clobbers all three vector registers and the index.
                emitter.emit_u32(aarch64::str64(rd, REG_SP, ptr));
                emitter.emit_u32(aarch64::str64(rd + 1, REG_SP, len));
                emitter.emit_u32(aarch64::str64(rd + 1, REG_SP, start));
                let head = emitter.len();
                emitter.emit_u32(aarch64::ldr64(2, REG_SP, start));
                emitter.emit_u32(aarch64::cmp_reg64(2, REG_XZR));
                let done = emitter.emit_insn(aarch64::b_cond(0, 0));
                emitter.emit_u32(aarch64::sub_imm64(2, 2, 1));
                emitter.emit_u32(aarch64::str64(2, REG_SP, start));
                emitter.emit_u32(aarch64::ldr64(0, REG_SP, ptr));
                emitter.emit_u32(aarch64::ldr64_reg_offset(0, 0, 2));
                emitter.emit_u32(aarch64::ldr64(1, 0, 0));
                emitter.emit_u32(aarch64::add_imm64(0, 0, 8));
                emit_string_copy(emitter, ctx, slots + 3)?;
                emitter.emit_u32(aarch64::ldr64(1, REG_SP, ptr));
                emitter.emit_u32(aarch64::ldr64(2, REG_SP, start));
                emitter.emit_u32(aarch64::str64_reg_offset(0, 1, 2));
                emitter.emit_u32(aarch64::b(head as i32 - emitter.len() as i32));
                emitter.patch_u32(done, aarch64::b_cond(0, emitter.len() as i32 - done as i32));
                emitter.emit_u32(aarch64::ldr64(rd, REG_SP, ptr));
                emitter.emit_u32(aarch64::ldr64(rd + 1, REG_SP, len));
                emitter.emit_u32(aarch64::mov_reg64(rd + 2, rd + 1));
            }
            ctx.release_call_arg_temps();
            return Ok(());
        }
        emitter.emit_u32(aarch64::str64(0, REG_SP, ptr));
        emitter.emit_u32(aarch64::str64(1, REG_SP, len));
        if let Some(bound) = args.get(1) {
            lower_expr_into(emitter, ctx, bound, 0, functions, pending_calls, fn_name)?;
        } else if view == Typ::String {
            emitter.emit_u32(aarch64::mov_zero64(0));
        } else {
            return Err("native-lower: Rust trim requires a string".into());
        }
        emitter.emit_u32(aarch64::str64(0, REG_SP, start));
        if let Some(end) = args.get(2) {
            lower_expr_into(emitter, ctx, end, 3, functions, pending_calls, fn_name)?;
        } else {
            emitter.emit_u32(aarch64::ldr64(3, REG_SP, len));
        }
        emitter.emit_u32(aarch64::ldr64(0, REG_SP, ptr));
        emitter.emit_u32(aarch64::ldr64(1, REG_SP, len));
        emitter.emit_u32(aarch64::ldr64(2, REG_SP, start));
        // Unsigned comparisons catch negative bit patterns too. Check an
        // inclusive end before adding one so usize::MAX cannot wrap to zero.
        let inclusive = target == crate::core_ir::rust_arrays::SLICE_INCLUSIVE;
        emitter.emit_u32(aarch64::cmp_reg64(3, 1));
        emitter.emit_u32(aarch64::b_cond(if inclusive { 3 } else { 9 }, 8)); // LO / LS
        emitter.emit_u32(aarch64::brk(0));
        if inclusive {
            emitter.emit_u32(aarch64::add_imm64(3, 3, 1));
        }
        emitter.emit_u32(aarch64::cmp_reg64(2, 3));
        emitter.emit_u32(aarch64::b_cond(9, 8));
        emitter.emit_u32(aarch64::brk(0));
        if view == Typ::String {
            if target == crate::core_ir::rust_arrays::TRIM {
                trim_bounds(emitter);
            }
            // Both byte offsets must be at the end or outside a UTF-8 continuation byte.
            emitter.emit_u32(aarch64::movz64(5, 0xc0, 0));
            emitter.emit_u32(aarch64::movz64(6, 0x80, 0));
            for bound in [2, 3] {
                emitter.emit_u32(aarch64::cmp_reg64(bound, 1));
                let at_end = emitter.emit_insn(aarch64::b_cond(0, 0));
                emitter.emit_u32(aarch64::add_reg64(4, 0, bound));
                emitter.emit_u32(aarch64::ldrb(4, 4, 0));
                emitter.emit_u32(aarch64::and_reg64(4, 4, 5));
                emitter.emit_u32(aarch64::cmp_reg64(4, 6));
                emitter.emit_u32(aarch64::b_cond(1, 8));
                emitter.emit_u32(aarch64::brk(0));
                emitter.patch_u32(
                    at_end,
                    aarch64::b_cond(0, emitter.len() as i32 - at_end as i32),
                );
            }
            // Strings have an inline length prefix, so a substring needs a
            // fresh header and payload, unlike a two-register sequence view.
            emitter.emit_u32(aarch64::add_reg64(0, 0, 2));
            emitter.emit_u32(aarch64::sub_reg64(1, 3, 2));
            emit_string_copy(emitter, ctx, slots)?;
        } else {
            emitter.emit_u32(aarch64::sub_reg64(1, 3, 2));
            emitter.emit_u32(aarch64::movz64(4, 8, 0));
            emitter.emit_u32(aarch64::mul64(2, 2, 4));
            emitter.emit_u32(aarch64::add_reg64(0, 0, 2));
            if rd != 0 {
                emitter.emit_u32(aarch64::mov_reg64(rd + 1, 1));
            }
        }
        if rd != 0 {
            emitter.emit_u32(aarch64::mov_reg64(rd, 0));
        }
        ctx.release_call_arg_temps();
        return Ok(());
    }
    if let Some(payload) = crate::core_ir::rust_boxes::allocation_payload(target) {
        let [value] = args else {
            return Err("native-lower: Box allocation requires one value".into());
        };
        if functions.contains_key(target) {
            return Err("native-lower: private Box allocation cannot be declared".into());
        }
        return lower_box_allocation(
            emitter,
            ctx,
            value,
            &payload,
            rd,
            functions,
            pending_calls,
            fn_name,
        );
    }
    if target == crate::core_ir::COMPILER_UNREACHABLE {
        if !args.is_empty() || functions.contains_key(target) {
            return Err(
                "native-lower: private unreachable requires zero args and cannot be declared"
                    .into(),
            );
        }
        emitter.emit_u32(aarch64::brk(0));
        return Ok(());
    }
    if let Some(public) = crate::core_ir::compiler_print_callee(target) {
        if functions.contains_key(target) {
            return Err("native-lower: private print operation cannot be declared".into());
        }
        let wrapper = crate::native_emit::stdlib_wrappers::wrapper(public)
            .ok_or("native-lower: missing private print wrapper")?;
        return lower_stdlib::emit_stdlib_wrapper_call(
            emitter,
            ctx,
            wrapper,
            target,
            args,
            rd,
            functions,
            pending_calls,
            fn_name,
        );
    }
    if crate::core_ir::is_compiler_callee(target) {
        return Err(format!(
            "native-lower: unresolved private compiler operation `{target}`"
        ));
    }
    if matches!(
        target.as_str(),
        "invoke"
            | "invoke1"
            | "invoke2"
            | "invoke-native"
            | "invoke-native1"
            | "invoke-native2"
            | "invoke_native"
            | "invoke_native1"
            | "invoke_native2"
    ) && !functions.contains_key(target)
    {
        let raw_native = matches!(
            target.as_str(),
            "invoke-native"
                | "invoke-native1"
                | "invoke-native2"
                | "invoke_native"
                | "invoke_native1"
                | "invoke_native2"
        );
        let expected = match target.as_str() {
            "invoke" | "invoke-native" | "invoke_native" => 1,
            "invoke1" | "invoke-native1" | "invoke_native1" => 2,
            _ => 3,
        };
        if args.len() != expected {
            return Err(format!(
                "native-lower: `{target}` requires {expected} arguments"
            ));
        }
        if let Expr::Ident(name) = &args[0]
            && !ctx.locals.contains_key(name)
            && !ctx.params.contains_key(name)
            && !ctx.globals.contains_key(name)
            && let Some(function) = functions.get(name)
        {
            if raw_native && function.may_throw {
                return Err("native-lower: raw native target must be nothrow".into());
            }
            if function.ret.canonical() != Typ::Int
                || function.params.len() != expected - 1
                || function
                    .params
                    .iter()
                    .any(|(_, typ)| typ.canonical() != Typ::Int)
            {
                return Err("native-lower: indirect calls require an Int scalar signature".into());
            }
        } else if native_expr_type(&args[0], ctx, functions).map(|typ| typ.canonical())
            != Some(Typ::Int)
        {
            return Err("native-lower: indirect call target must be an Int address".into());
        }
        for arg in &args[1..] {
            if native_expr_type(arg, ctx, functions).map(|typ| typ.canonical()) != Some(Typ::Int) {
                return Err("native-lower: indirect arguments must be Int scalars".into());
            }
        }
        let base = ctx.acquire_call_arg_slots(fn_name, expected)?;
        for (index, arg) in args.iter().enumerate() {
            lower_expr_into(emitter, ctx, arg, 0, functions, pending_calls, fn_name)?;
            emitter.emit_u32(aarch64::str64(
                0,
                aarch64::REG_SP,
                ctx.call_arg_temps[base + index],
            ));
        }
        emitter.emit_u32(aarch64::ldr64(
            16,
            aarch64::REG_SP,
            ctx.call_arg_temps[base],
        ));
        emitter.emit_u32(aarch64::cmp_reg64(16, aarch64::REG_XZR));
        let valid = emitter.emit_insn(aarch64::b_cond(1, 0));
        if raw_native {
            emitter.emit_u32(aarch64::brk(0));
        } else {
            super::emit_failure_return(emitter, ctx, fn_name)?;
        }
        emitter.patch_u32(
            valid,
            aarch64::b_cond(1, emitter.len() as i32 - valid as i32),
        );
        for index in 1..expected {
            emitter.emit_u32(aarch64::ldr64(
                (index - 1) as u8,
                aarch64::REG_SP,
                ctx.call_arg_temps[base + index],
            ));
        }
        emitter.emit_u32(0xD63F_0000 | (16 << 5));
        ctx.release_call_arg_temps();
        if !raw_native {
            super::lower_stmt::emit_error_check(emitter, ctx, fn_name)?;
        }
        if rd != 0 {
            emitter.emit_u32(aarch64::mov_reg64(rd, 0));
        }
        return Ok(());
    }
    let has_definition = functions
        .get(target)
        .is_some_and(|function| !function.body.is_empty());
    if target == "vector-clear" && !has_definition && args.len() != 1 {
        return Err("native-lower: vector clear requires one argument".into());
    }
    if target == "vector-push" && !has_definition && args.len() != 2 {
        return Err("native-lower: vector push requires two arguments".into());
    }
    if is_inrt_builtin(target) {
        return lower_inrt_call(
            emitter,
            ctx,
            target,
            args,
            rd,
            functions,
            pending_calls,
            fn_name,
        );
    }
    if lower_memory_call(
        emitter,
        ctx,
        target,
        args,
        rd,
        functions,
        pending_calls,
        fn_name,
    )? {
        return Ok(());
    }
    // ponytail: try stdlib intrinsic lowering before external ref fallback
    if lower_stdlib::lower_stdlib_call(
        emitter,
        ctx,
        target,
        args,
        rd,
        functions,
        pending_calls,
        fn_name,
    )? {
        return Ok(());
    }
    // A function the module only declares has no code of its own. Native code
    // does not define it: a call refers to the library that defines it, and
    // passes each argument as the declared signature says.
    let declared = functions
        .get(target)
        .filter(|function| function.body.is_empty());
    let is_native = TL_NATIVE_MODE.with(|m| *m.borrow());
    if !functions.contains_key(target) || (is_native && declared.is_some()) {
        let width = |index: usize| {
            declared
                .and_then(|function| function.float_params.get(index).copied())
                .unwrap_or(0)
        };
        // The convention of C passes eight arguments in registers. A ninth
        // would go on the stack, which this lowering does not write.
        if args.len() > 8 && (is_native || declared.is_some()) {
            return Err(format!(
                "native-lower: a call to `{target}` with more than eight arguments is not supported in `{fn_name}`"
            ));
        }
        // Each argument is saved before the next one is evaluated, since that
        // may be a call that overwrites the registers of an earlier argument.
        let count = args.len().min(8);
        let base = ctx.acquire_call_arg_slots(fn_name, count.max(8))?;
        for (index, arg) in args.iter().take(count).enumerate() {
            lower_expr_into(emitter, ctx, arg, 0, functions, pending_calls, fn_name)?;
            emitter.emit_u32(aarch64::str64(
                0,
                aarch64::REG_SP,
                ctx.call_arg_temps[base + index],
            ));
        }
        // The floats go first: changing them borrows x2 and x3, which may
        // hold an argument of integers already.
        let mut register = 0usize;
        let mut next_float = 0usize;
        for float_first in [true, false] {
            for index in 0..count {
                let slot = ctx.call_arg_temps[base + index];
                let is_float = is_native && width(index) != 0;
                if is_float != float_first {
                    continue;
                }
                if is_float {
                    if next_float >= 8 {
                        return Err(format!(
                            "native-lower: a call to `{target}` with more than eight float arguments is not supported in `{fn_name}`"
                        ));
                    }
                    emitter.emit_u32(aarch64::ldr64(16, aarch64::REG_SP, slot));
                    if width(index) == 32 {
                        carrier_to_f32_register(emitter, 16, next_float as u8);
                    } else {
                        emitter.emit_u32(aarch64::fmov_from_gp(next_float as u8, 16));
                    }
                    next_float += 1;
                } else {
                    emitter.emit_u32(aarch64::ldr64(register as u8, aarch64::REG_SP, slot));
                    register += 1;
                }
            }
        }
        ctx.release_call_arg_temps();
        if is_native {
            // Native mode: emit BL 0 + record external symbol reference
            // Map Rust function names to C/mangled linker names
            let link_name = native_link_name(target);
            let call_site = emitter.len() as u32;
            emitter.emit_u32(aarch64::bl(0));
            TL_EXTERNAL_REFS.with(|refs| refs.borrow_mut().push((call_site, link_name)));
        } else if let Some(native_ptr) =
            crate::native_emit::native_link::resolve_native_fn(match target.as_str() {
                "std::process::exit" | "std::process::abort" => "exit",
                _ => target,
            })
        {
            // JIT mode: use dlsym'd address
            emitter.emit_insns(&aarch64::load_i64(15, native_ptr as usize as i64));
            emitter.emit_u32(0xD63F_01E0u32 | (15 << 5)); // BLR X15
        } else {
            // JIT mode with no dlsym'd symbol. Record the call so the patch pass
            // emits a trap and reports it, rather than fabricating a return 0.
            let call_site = emitter.len() as u32;
            emitter.emit_u32(aarch64::bl(0));
            pending_calls.push(PendingCall {
                site: call_site,
                target: target.clone(),
                kind: super::FunctionReferenceKind::Call,
            });
        }
        // A float result comes back in a register of floats, as the carrier.
        if let Some(bits) = declared.and_then(|function| function.float_result) {
            if bits == 32 {
                f32_register_to_carrier(emitter, 0, 0);
            } else {
                emitter.emit_u32(aarch64::fmov_to_gp(0, 0));
            }
        }
        if rd != 0 {
            emitter.emit_u32(aarch64::mov_reg64(rd, 0));
        }
        return Ok(());
    }
    let Some(target_info) = functions.get(target) else {
        return Err(format!("native-lower: function `{target}` not found"));
    };
    let abi_arg_count = native_param_abi_slots(&target_info.params, ctx.structs, target)?;
    if abi_arg_count > 32 {
        return Err(format!(
            "native-lower: function `{target}` requires {abi_arg_count} ABI argument slots, only 32 are supported"
        ));
    }
    // ponytail: allow mismatched argument counts (rust front generates dup functions with varying sigs)
    let max_args = args.len().min(target_info.params.len());

    let temp_base = ctx.acquire_call_arg_slots(fn_name, abi_arg_count.max(8))?;
    let c_abi = TL_NATIVE_MODE.with(|mode| *mode.borrow());
    let mut words = 0usize;
    // A float argument: its word among the arguments and the width of the float.
    let mut float_words: Vec<(usize, u8)> = Vec::new();
    for (index, (arg, (param_name, typ))) in args
        .iter()
        .take(max_args)
        .zip(&target_info.params)
        .enumerate()
    {
        if let Typ::Named(name) = typ
            && param_name != "self"
            && ctx.structs.contains_key(base_struct_name(name))
        {
            let count =
                native_param_abi_slots(&[(param_name.clone(), typ.clone())], ctx.structs, target)?;
            if count > 0 {
                let fields = aggregate_scratch_fields(
                    ctx,
                    name,
                    ctx.call_arg_temps[temp_base + words],
                    fn_name,
                )?;
                lower_struct_expr_into_slots(
                    emitter,
                    ctx,
                    arg,
                    name,
                    &fields,
                    functions,
                    pending_calls,
                    fn_name,
                )?;
            } else if !matches!(arg, Expr::IntLit(0)) {
                // Zero-width values still evaluate their producers for effects.
                lower_struct_expr_into_slots(
                    emitter,
                    ctx,
                    arg,
                    name,
                    &HashMap::new(),
                    functions,
                    pending_calls,
                    fn_name,
                )?;
            }
            words += count;
        } else {
            let count = lower_call_arg(
                emitter,
                ctx,
                arg,
                typ,
                0,
                functions,
                pending_calls,
                fn_name,
                param_name,
            )? as usize;
            for current in 0..count {
                emitter.emit_u32(aarch64::str64(
                    current as u8,
                    aarch64::REG_SP,
                    ctx.call_arg_temps[temp_base + words + current],
                ));
            }
            let width = target_info.float_params.get(index).copied().unwrap_or(0);
            if count == 1 && c_abi && width != 0 {
                float_words.push((words, width));
            }
            words += count;
        }
    }
    // Each argument is saved before a later argument can clobber its registers.
    // A float argument then goes to a register of floats, in the order of the
    // float parameters, and the others keep the registers of integers.
    let float_count = float_words.len();
    let stack_slots = (words - float_count).saturating_sub(8);
    if float_count > 0 && stack_slots > 0 {
        return Err(format!(
            "native-lower: a call with a float argument and more than eight other arguments to `{target}` in `{fn_name}` is not supported"
        ));
    }
    let mut next_float = 0usize;
    let mut register = 0usize;
    for word in 0..words {
        let slot = ctx.call_arg_temps[temp_base + word];
        let is_float = float_words
            .get(next_float)
            .is_some_and(|(at, _)| *at == word);
        if is_float {
            if next_float >= 8 {
                return Err(format!(
                    "native-lower: a call to `{target}` with more than eight float arguments is not supported in `{fn_name}`"
                ));
            }
            let bits = float_words[next_float].1;
            next_float += 1;
            emitter.emit_u32(aarch64::ldr64(16, aarch64::REG_SP, slot));
            if bits == 32 {
                carrier_to_f32_register(emitter, 16, (next_float - 1) as u8);
            } else {
                emitter.emit_u32(aarch64::fmov_from_gp((next_float - 1) as u8, 16));
            }
        } else if register < 8 {
            emitter.emit_u32(aarch64::ldr64(register as u8, aarch64::REG_SP, slot));
            register += 1;
        }
    }
    let stack_bytes = (stack_slots * 8).next_multiple_of(16) as u16;
    if stack_slots > 0 {
        emitter.emit_u32(aarch64::sub_imm64(
            aarch64::REG_SP,
            aarch64::REG_SP,
            stack_bytes,
        ));
        for index in 0..stack_slots {
            let offset = ctx.call_arg_temps[temp_base + 8 + index] + u32::from(stack_bytes);
            emitter.emit_u32(aarch64::ldr64(15, aarch64::REG_SP, offset));
            emitter.emit_u32(aarch64::str64(15, aarch64::REG_SP, index as u32 * 8));
        }
    }

    let call_site = emitter.len();
    emitter.emit_u32(aarch64::bl(0));
    // Restore SP after stack-based args
    if stack_slots > 0 {
        emitter.emit_u32(aarch64::add_imm64(
            aarch64::REG_SP,
            aarch64::REG_SP,
            stack_bytes,
        ));
    }
    // A float result comes back in a register of floats, as the carrier.
    if let Some(bits) = target_info.float_result.filter(|_| c_abi) {
        if bits == 32 {
            f32_register_to_carrier(emitter, 0, 0);
        } else {
            emitter.emit_u32(aarch64::fmov_to_gp(0, 0));
        }
    }
    pending_calls.push(PendingCall {
        site: call_site,
        target: target.clone(),
        kind: super::FunctionReferenceKind::Call,
    });
    ctx.release_call_arg_temps();
    if functions[target].may_throw {
        super::lower_stmt::emit_error_check(emitter, ctx, fn_name)?;
    }

    if rd != 0 {
        emitter.emit_u32(aarch64::mov_reg64(rd, 0));
    }
    Ok(())
}

fn lower_box_allocation(
    emitter: &mut CodeEmitter,
    ctx: &mut LowerCtx<'_>,
    value: &Expr,
    payload: &Typ,
    rd: u8,
    functions: &HashMap<String, FunctionInfo>,
    pending_calls: &mut Vec<PendingCall>,
    fn_name: &str,
) -> Result<(), String> {
    let layout = if crate::core_ir::rust_references::aggregate_referent(payload).is_some() {
        Typ::Int
    } else {
        payload.canonical()
    };
    let schema = match layout {
        Typ::Named(name) => Some((
            name.clone(),
            crate::native_emit::struct_layout::arm_fields(ctx.structs, &name)?,
        )),
        Typ::Int | Typ::Bool | Typ::Float | Typ::String | Typ::Void => None,
        _ => return Err("native-lower: Box payload needs an owned word layout".into()),
    };
    let words = schema.as_ref().map_or(1, |(_, fields)| fields.len().max(1));
    let base = ctx.acquire_call_arg_slots(fn_name, words)?;
    let result = (|| {
        if let Some((name, fields)) = &schema {
            let slots = fields
                .iter()
                .enumerate()
                .map(|(index, (field, _))| (field.clone(), ctx.call_arg_temps[base + index]))
                .collect();
            lower_struct_expr_into_slots(
                emitter,
                ctx,
                value,
                name,
                &slots,
                functions,
                pending_calls,
                fn_name,
            )?;
            if fields.is_empty() {
                emitter.emit_u32(aarch64::str64(
                    aarch64::REG_XZR,
                    aarch64::REG_SP,
                    ctx.call_arg_temps[base],
                ));
            }
        } else {
            lower_expr_into(emitter, ctx, value, 0, functions, pending_calls, fn_name)?;
            emitter.emit_u32(aarch64::str64(0, aarch64::REG_SP, ctx.call_arg_temps[base]));
        }
        // Use the runtime's owned allocation arena; no Rust allocator or parser ABI is imported.
        if TL_NATIVE_MODE.with(|mode| *mode.borrow()) {
            emitter.emit_insns(&aarch64::load_i64(0, words as i64));
            let site = emitter.len();
            emitter.emit_u32(aarch64::bl(0));
            ctx.pending_inrt_calls.push(PendingInrtCall {
                site,
                target: crate::inrt::INRT_VECTOR_ALLOC.into(),
            });
        } else {
            emitter.emit_u32(aarch64::mov_reg64(0, 27));
            emitter.emit_insns(&aarch64::load_i64(1, words as i64));
            emitter.emit_insns(&aarch64::load_i64(
                15,
                crate::jit_runtime::allocate_array as *const () as i64,
            ));
            emitter.emit_u32(0xD63F_0000 | (15 << 5));
            emitter.emit_u32(aarch64::add_imm64(0, 0, 16));
        }
        if rd != 0 {
            emitter.emit_u32(aarch64::mov_reg64(rd, 0));
        }
        let scratch = super::pick_scratch(&[rd]);
        for index in 0..words {
            emitter.emit_u32(aarch64::ldr64(
                scratch,
                aarch64::REG_SP,
                ctx.call_arg_temps[base + index],
            ));
            emitter.emit_u32(aarch64::str64(scratch, rd, (index * 8) as u32));
        }
        Ok(())
    })();
    ctx.release_call_arg_temps();
    result
}

pub(crate) fn lower_inrt_call(
    emitter: &mut CodeEmitter,
    ctx: &mut LowerCtx<'_>,
    target: &str,
    args: &[Expr],
    rd: u8,
    functions: &HashMap<String, FunctionInfo>,
    pending_calls: &mut Vec<PendingCall>,
    fn_name: &str,
) -> Result<(), String> {
    let expected = inrt_builtin_param_slots(target)
        .ok_or_else(|| format!("native-lower: unknown inrt builtin `{target}` in `{fn_name}`"))?;
    if args.len() != expected {
        return Err(format!(
            "native-lower: inrt call arity mismatch for `{target}` in `{fn_name}` (expected {expected} arg(s), got {})",
            args.len()
        ));
    }

    if matches!(target, "__inrt_str_len" | "__inrt_array_len") {
        crate::native_emit::stdlib_wrappers::validate_length_call(
            target,
            functions
                .get(target)
                .map(|function| (function.params.as_slice(), &function.ret)),
            args,
            args.iter()
                .map(|argument| native_expr_type(argument, ctx, functions)),
        )
        .map_err(|error| {
            format!(
                "native-lower: incompatible length {} `{target}`",
                error.category()
            )
        })?;
    }

    let temp_base = ctx.acquire_call_arg_temps(fn_name)?;
    for (i, arg) in args.iter().enumerate() {
        let reg = 0;
        match arg {
            Expr::IntLit(v) => {
                emitter.emit_insns(&aarch64::load_i64(reg, *v));
            }
            Expr::BoolLit(v) => {
                emitter.emit_insns(&aarch64::load_i64(reg, i64::from(*v)));
            }
            Expr::StringLit(v) => {
                let id = ctx.string_id(v)?;
                let adr_site = emitter.emit_insn(aarch64::adr(reg, 0));
                ctx.pending_strings.push(super::PendingString {
                    adr_site,
                    string_index: id,
                    rd: reg,
                });
            }
            Expr::Ident(name) => {
                if let Some(offset) = ctx.params.get(name) {
                    emitter.emit_u32(aarch64::ldr64(reg, aarch64::REG_SP, *offset));
                } else if let Some(LocalSlot::Scalar(offset)) = ctx.locals.get(name) {
                    emitter.emit_u32(aarch64::ldr64(reg, aarch64::REG_SP, *offset));
                } else {
                    return Err(format!(
                        "native-lower: inrt call references unknown param/local `{name}` in `{fn_name}`"
                    ));
                }
            }
            _ if native_expr_type(arg, ctx, functions)
                .is_some_and(|typ| is_native_scalar_type(&typ)) =>
            {
                lower_expr_into(emitter, ctx, arg, reg, functions, pending_calls, fn_name)?;
            }
            _ => {
                return Err(format!(
                    "native-lower: unsupported inrt call arg expression in `{fn_name}`"
                ));
            }
        }
        emitter.emit_u32(aarch64::str64(
            reg,
            aarch64::REG_SP,
            ctx.call_arg_temps[temp_base + i],
        ));
    }
    for i in 0..args.len() {
        emitter.emit_u32(aarch64::ldr64(
            i as u8,
            aarch64::REG_SP,
            ctx.call_arg_temps[temp_base + i],
        ));
    }
    ctx.release_call_arg_temps();

    if !TL_NATIVE_MODE.with(|mode| *mode.borrow()) {
        let wrapper = match target {
            crate::inrt::INRT_PRINT => Some("in_jit_print_bytes"),
            crate::inrt::INRT_PRINT_INT => Some("in_print_int"),
            _ => None,
        };
        if let Some(wrapper) = wrapper {
            return lower_stdlib::emit_stdlib_wrapper_register_call(emitter, ctx, wrapper, rd);
        }
    }

    let call_site = emitter.len();
    emitter.emit_u32(aarch64::bl(0));
    ctx.pending_inrt_calls.push(PendingInrtCall {
        site: call_site,
        target: target.to_string(),
    });

    if rd != 0 {
        emitter.emit_u32(aarch64::mov_reg64(rd, 0));
    }
    Ok(())
}

pub(crate) fn lower_call_arg(
    emitter: &mut CodeEmitter,
    ctx: &mut LowerCtx<'_>,
    arg: &Expr,
    typ: &Typ,
    reg: u8,
    functions: &HashMap<String, FunctionInfo>,
    pending_calls: &mut Vec<PendingCall>,
    fn_name: &str,
    param_name: &str,
) -> Result<u8, String> {
    if let Some(Typ::Named(name)) = crate::core_ir::rust_references::aggregate_referent(typ) {
        if super::lower_expr::native_expr_type(arg, ctx, functions)
            .as_ref()
            .and_then(crate::core_ir::rust_references::aggregate_referent)
            .is_some()
        {
            lower_expr_into(emitter, ctx, arg, reg, functions, pending_calls, fn_name)?;
            return Ok(reg + 1);
        }
        let referent = match arg {
            Expr::Unary { op, expr }
                if crate::core_ir::rust_references::value_kind(op).is_some() =>
            {
                expr.as_ref()
            }
            value => value,
        };
        let mutable = matches!(
            typ,
            Typ::Named(raw)
                if crate::core_ir::rust_references::decode(raw).is_some_and(|r| r.mutable)
        );
        if mutable && matches!(referent, Expr::Index { .. }) {
            crate::native_emit::struct_layout::flat_record_fields(ctx.structs, &name)?;
        }
        return lower_struct_ptr_arg(
            emitter,
            ctx,
            referent,
            reg,
            functions,
            pending_calls,
            fn_name,
        );
    }
    match typ {
        Typ::Int | Typ::Bool | Typ::String | Typ::Float => {
            lower_expr_into(emitter, ctx, arg, reg, functions, pending_calls, fn_name)?;
            Ok(reg + 1)
        }
        Typ::Named(struct_name) => {
            if param_name == "self" {
                if matches!(arg, Expr::Index { .. }) {
                    if !matches!(super::lower_expr::native_expr_type(arg, ctx, functions).map(|typ| typ.canonical()), Some(Typ::Named(actual)) if actual == *struct_name)
                    {
                        return Err("native-lower: indexed record receiver type mismatch".into());
                    }
                    crate::native_emit::struct_layout::flat_record_fields(
                        ctx.structs,
                        struct_name,
                    )?;
                }
                // Pass pointer to struct by emitting address of first field into reg
                lower_struct_ptr_arg(emitter, ctx, arg, reg, functions, pending_calls, fn_name)
            } else {
                lower_struct_call_arg(
                    emitter,
                    ctx,
                    arg,
                    struct_name,
                    reg,
                    functions,
                    pending_calls,
                    fn_name,
                )
            }
        }
        Typ::Array(elem) => lower_array_call_arg(
            emitter,
            ctx,
            arg,
            elem,
            reg,
            functions,
            pending_calls,
            fn_name,
        ),
        Typ::Vector(elem) => lower_vector_call_arg(
            emitter,
            ctx,
            arg,
            elem,
            reg,
            functions,
            pending_calls,
            fn_name,
        ),
        Typ::Void => {
            // Zero-width arguments still evaluate their producers for effects.
            lower_expr_into(emitter, ctx, arg, 0, functions, pending_calls, fn_name)?;
            Ok(reg)
        }
        _ => Err(format!(
            "native-lower: unsupported parameter type `{typ:?}` for argument `{param_name}` in `{fn_name}`"
        )),
    }
}

pub(crate) fn lower_vector_call_arg(
    emitter: &mut CodeEmitter,
    ctx: &mut LowerCtx<'_>,
    arg: &Expr,
    elem: &Typ,
    reg: u8,
    functions: &HashMap<String, FunctionInfo>,
    pending_calls: &mut Vec<PendingCall>,
    fn_name: &str,
) -> Result<u8, String> {
    if matches!(
        arg,
        Expr::Conditional { .. } | Expr::Block { .. } | Expr::MatchValue { .. }
    ) {
        let words = 3;
        super::lower_expr::lower_value_control(
            emitter,
            ctx,
            arg,
            functions,
            pending_calls,
            fn_name,
            |emitter, ctx, value, pending_calls| {
                lower_vector_call_arg(
                    emitter,
                    ctx,
                    value,
                    elem,
                    reg,
                    functions,
                    pending_calls,
                    fn_name,
                )
                .map(|_| ())
            },
        )?;
        return Ok(reg + words);
    }

    if let Expr::ArrayLit(items) = arg
        && !matches!(elem, Typ::Named(_))
    {
        let temp = ctx.acquire_call_arg_slots(fn_name, 3)?;
        let header = ctx.call_arg_temps[temp];
        lower_stdlib::lower_vec_literal_into_slots(
            emitter,
            ctx,
            items,
            header,
            header + 8,
            header + 16,
            functions,
            pending_calls,
            fn_name,
        )?;
        for (index, offset) in [header, header + 8, header + 16].into_iter().enumerate() {
            emitter.emit_u32(aarch64::ldr64(reg + index as u8, aarch64::REG_SP, offset));
        }
        ctx.release_call_arg_temps();
        return Ok(reg + 3);
    }
    let (Typ::Named(struct_name), Expr::ArrayLit(items)) = (elem, arg) else {
        return lower_struct_call_arg(
            emitter,
            ctx,
            arg,
            "Vec",
            reg,
            functions,
            pending_calls,
            fn_name,
        );
    };
    let Some(header_offset) = ctx.vec_literal_header_offset else {
        return Err(format!(
            "native-lower: missing Vec argument header in `{fn_name}`"
        ));
    };
    lower_aggregate_vector_literal_into_slots(
        emitter,
        ctx,
        items,
        struct_name,
        header_offset,
        header_offset + 8,
        header_offset + 16,
        functions,
        pending_calls,
        fn_name,
    )?;
    for (index, offset) in [header_offset, header_offset + 8, header_offset + 16]
        .into_iter()
        .enumerate()
    {
        emitter.emit_u32(aarch64::ldr64(reg + index as u8, aarch64::REG_SP, offset));
    }
    Ok(reg + 3)
}

pub(crate) fn lower_aggregate_vector_literal_into_slots(
    emitter: &mut CodeEmitter,
    ctx: &mut LowerCtx<'_>,
    items: &[Expr],
    struct_name: &str,
    ptr_offset: u32,
    len_offset: u32,
    cap_offset: u32,
    functions: &HashMap<String, FunctionInfo>,
    pending_calls: &mut Vec<PendingCall>,
    fn_name: &str,
) -> Result<(), String> {
    let Some((scratch_offset, scratch_words)) = ctx.aggregate_vector_scratch else {
        return Err(format!(
            "native-lower: missing aggregate Vec scratch space in `{fn_name}`"
        ));
    };
    let words = native_param_abi_slots(
        &[("value".to_string(), Typ::Named(struct_name.to_string()))],
        ctx.structs,
        fn_name,
    )?;
    if words > scratch_words {
        return Err(format!(
            "native-lower: aggregate Vec scratch space is too small in `{fn_name}`"
        ));
    }
    for offset in [ptr_offset, len_offset, cap_offset] {
        emitter.emit_u32(aarch64::str64(aarch64::REG_XZR, aarch64::REG_SP, offset));
    }
    let fields = aggregate_scratch_fields(ctx, struct_name, scratch_offset, fn_name)?;
    for item in items {
        lower_struct_expr_into_slots(
            emitter,
            ctx,
            item,
            struct_name,
            &fields,
            functions,
            pending_calls,
            fn_name,
        )?;
        lower_stdlib::emit_vec_push_words(emitter, ctx, ptr_offset, scratch_offset, words)?;
    }
    Ok(())
}

pub(crate) fn aggregate_scratch_fields(
    ctx: &LowerCtx<'_>,
    struct_name: &str,
    base_offset: u32,
    fn_name: &str,
) -> Result<HashMap<String, u32>, String> {
    fn append_fields(
        fields: &mut HashMap<String, u32>,
        structs: &HashMap<String, Vec<(String, Typ)>>,
        typ: &Typ,
        prefix: &str,
        next_offset: &mut u32,
        fn_name: &str,
        visited: &mut Vec<String>,
    ) -> Result<(), String> {
        if crate::core_ir::rust_references::aggregate_referent(typ).is_some() {
            fields.insert(prefix.to_string(), *next_offset);
            *next_offset += 8;
            return Ok(());
        }
        match typ {
            Typ::Int | Typ::Bool | Typ::String | Typ::Float => {
                fields.insert(prefix.to_string(), *next_offset);
                *next_offset += 8;
            }
            Typ::Array(elem) => {
                super::lower_util::ensure_native_array_element(elem, fn_name, "aggregate field")?;
                for name in ["ptr", "len"] {
                    fields.insert(format!("{prefix}.{name}"), *next_offset);
                    *next_offset += 8;
                }
            }
            Typ::Vector(_) => {
                for name in ["ptr", "len", "cap"] {
                    fields.insert(format!("{prefix}.{name}"), *next_offset);
                    *next_offset += 8;
                }
            }
            Typ::Named(name) => {
                let base = base_struct_name(name).to_string();
                if visited.contains(&base) || visited.len() >= 40 {
                    return Err(format!(
                        "native-lower: recursive aggregate value layout `{name}` in `{fn_name}`"
                    ));
                }
                visited.push(base);
                let nested = native_struct_fields(structs, name, fn_name)?;
                for (field, field_typ) in nested {
                    append_fields(
                        fields,
                        structs,
                        &field_typ,
                        &format!("{prefix}.{field}"),
                        next_offset,
                        fn_name,
                        visited,
                    )?;
                }
                visited.pop();
            }
            _ => {
                return Err(format!(
                    "native-lower: unsupported aggregate Vec element field in `{fn_name}`"
                ));
            }
        }
        Ok(())
    }
    let schema = native_struct_fields(ctx.structs, struct_name, fn_name)?;
    let mut fields = HashMap::new();
    let mut next_offset = base_offset;
    for (field, typ) in schema {
        append_fields(
            &mut fields,
            ctx.structs,
            &typ,
            &field,
            &mut next_offset,
            fn_name,
            &mut Vec::new(),
        )?;
    }
    Ok(fields)
}

pub(crate) fn lower_struct_ptr_arg(
    emitter: &mut CodeEmitter,
    ctx: &mut LowerCtx<'_>,
    arg: &Expr,
    reg: u8,
    functions: &HashMap<String, FunctionInfo>,
    pending_calls: &mut Vec<PendingCall>,
    fn_name: &str,
) -> Result<u8, String> {
    let typ = super::lower_expr::native_expr_type(arg, ctx, functions);
    if (typ
        .as_ref()
        .and_then(crate::core_ir::rust_references::aggregate_referent)
        .is_some()
        || matches!(arg, Expr::Unary { op, .. } if op == crate::core_ir::rust_boxes::DEREF))
        && matches!(typ.as_ref().map(crate::core_ir::rust_references::dereferenced), Some(Typ::Named(name)) if ctx.structs.contains_key(&name))
    {
        // Existing borrows and Box dereferences already address record storage.
        lower_expr_into(emitter, ctx, arg, reg, functions, pending_calls, fn_name)?;
        return Ok(reg + 1);
    }
    if let Expr::Field { base, name } = arg
        && let Some((pointer, offset)) =
            super::lower_expr::borrowed_field_place(ctx, base, name, functions)?
    {
        lower_expr_into(
            emitter,
            ctx,
            pointer,
            reg,
            functions,
            pending_calls,
            fn_name,
        )?;
        emitter.emit_u32(aarch64::add_imm64(reg, reg, offset as u16));
        return Ok(reg + 1);
    }
    if let Expr::Index { base, index } = arg {
        super::lower_expr::lower_record_index_address(
            emitter,
            ctx,
            base,
            index,
            reg,
            functions,
            pending_calls,
            fn_name,
        )?;
        return Ok(reg + 1);
    }
    if let Some((root, field)) = super::lower_util::field_path(arg)
        && !field.is_empty()
    {
        if let Some((pointer, offset)) = ctx.receiver_field(root, &field) {
            emitter.emit_u32(aarch64::ldr64(reg, aarch64::REG_SP, pointer));
            emitter.emit_u32(aarch64::add_imm64(reg, reg, offset as u16));
            return Ok(reg + 1);
        }
        if let Some(LocalSlot::Struct { fields, .. }) = ctx.locals.get(root)
            && let Some(&offset) = find_field_offset(fields, &field)
        {
            emitter.emit_u32(aarch64::add_imm64(reg, aarch64::REG_SP, offset as u16));
            return Ok(reg + 1);
        }
    }
    // Keep legacy pointer fallbacks for opaque or partially materialized field bases.
    if let Expr::Field { base, name } = arg {
        match base.as_ref() {
            Expr::Ident(local) => {
                // Try to find field in the struct's field map
                let _field_found = match ctx.locals.get(local) {
                    Some(LocalSlot::Struct { fields: slots, .. }) => {
                        if let Some(offset) = find_field_offset(slots, name) {
                            let off = *offset;
                            if let Some(boff) = ctx.params.get(local).copied() {
                                emitter.emit_u32(aarch64::ldr64(reg, aarch64::REG_SP, boff));
                                emitter.emit_u32(aarch64::add_imm64(reg, reg, off as u16));
                            } else {
                                emitter.emit_u32(aarch64::add_imm64(
                                    reg,
                                    aarch64::REG_SP,
                                    off as u16,
                                ));
                            }
                            return Ok(reg + 1);
                        }
                        false
                    }
                    _ => false,
                };
                // Field not found: fall back to base struct address (e.g., self.ser where ser == self)
                if let Some(offset) = ctx.params.get(local) {
                    emitter.emit_u32(aarch64::add_imm64(reg, aarch64::REG_SP, *offset as u16));
                    return Ok(reg + 1);
                }
                match ctx.locals.get(local) {
                    Some(LocalSlot::Struct { fields: slots, .. }) => {
                        // Try local struct's base address
                        let min = slots.values().min().copied().unwrap_or(0);
                        emitter.emit_u32(aarch64::add_imm64(reg, aarch64::REG_SP, min as u16));
                        return Ok(reg + 1);
                    }
                    Some(LocalSlot::Scalar(offset)) => {
                        emitter.emit_u32(aarch64::add_imm64(reg, aarch64::REG_SP, *offset as u16));
                        return Ok(reg + 1);
                    }
                    _ => {}
                }
            }
            Expr::Field { .. } => {
                // Nested field: recursively resolve inner field to get base address
                let scratch = if reg == 14 { 15 } else { 14 };
                lower_struct_ptr_arg(
                    emitter,
                    ctx,
                    base,
                    scratch,
                    functions,
                    pending_calls,
                    fn_name,
                )?;
                // scratch now holds address of inner struct
                // Try to resolve the outer field offset by scanning all struct field maps
                let mut found = false;
                for slot in ctx.locals.values() {
                    if let LocalSlot::Struct { fields: slots, .. } = slot {
                        if let Some(&off) = slots.get(name) {
                            emitter.emit_u32(aarch64::add_imm64(reg, scratch, off as u16));
                            found = true;
                            break;
                        }
                    }
                }
                if !found {
                    emitter.emit_u32(aarch64::mov_reg64(reg, scratch));
                }
                return Ok(reg + 1);
            }
            _ => {
                emitter.emit_insns(&aarch64::load_i64(reg, 0));
                return Ok(reg + 1);
            }
        }
    }
    // Handle IntLit(0) — null struct pointer (e.g. Library::open returns null on failure)
    if let Expr::IntLit(val) = arg {
        emitter.emit_insns(&aarch64::load_i64(reg, *val));
        return Ok(reg + 1);
    }
    // Handle Call expr — lower the call, result is the struct pointer
    if let Expr::Call { callee, args } = arg {
        super::lower_call::lower_call(
            emitter,
            ctx,
            callee,
            args,
            reg,
            functions,
            pending_calls,
            fn_name,
        )?;
        return Ok(reg + 1);
    }
    // Handle Unary deref: *x → load from pointer in x
    if let Expr::Unary { op, expr } = arg {
        if op == "*" {
            lower_expr_into(emitter, ctx, expr, reg, functions, pending_calls, fn_name)?;
            emitter.emit_u32(aarch64::ldr64(reg, reg, 0));
            return Ok(reg + 1);
        }
    }
    let Expr::Ident(local) = arg else {
        return Err(format!(
            "native-lower: self argument needs addressable struct storage in `{fn_name}`"
        ));
    };
    if !ctx.locals.contains_key(local)
        && !ctx.params.contains_key(local)
        && let Some(&offset) = ctx.globals.get(local)
    {
        ctx.validate_global_struct(local)?;
        ctx.emit_global_address(emitter, reg, offset);
        return Ok(reg + 1);
    }
    if let Some(&pointer) = ctx.receiver_pointers.get(local) {
        emitter.emit_u32(aarch64::ldr64(reg, aarch64::REG_SP, pointer));
        return Ok(reg + 1);
    }
    match ctx.locals.get(local) {
        Some(LocalSlot::Struct { fields: slots, .. }) => {
            let Some(&first_off) = slots.values().min() else {
                return Err(format!(
                    "native-lower: `self` argument `{local}` has no fields to take address of"
                ));
            };
            emitter.emit_u32(aarch64::add_imm64(reg, aarch64::REG_SP, first_off as u16));
        }
        Some(LocalSlot::Scalar(offset)) => {
            emitter.emit_u32(aarch64::add_imm64(reg, aarch64::REG_SP, *offset as u16));
        }
        Some(LocalSlot::ArrayParam { ptr_offset, .. }) => {
            // Vec parameter: load the data pointer
            emitter.emit_u32(aarch64::ldr64(reg, aarch64::REG_SP, *ptr_offset));
        }
        Some(LocalSlot::Array { offsets, .. }) => {
            // Inline array: address of first element
            let first_off = offsets.first().copied().unwrap_or(0);
            emitter.emit_u32(aarch64::add_imm64(reg, aarch64::REG_SP, first_off as u16));
        }
        _ => {
            // Unknown slot type (complex expression, closure capture): emit 0 as address
            emitter.emit_insns(&aarch64::load_i64(reg, 0));
        }
    }
    Ok(reg + 1)
}

fn lower_slice_array(
    emitter: &mut CodeEmitter,
    ctx: &mut LowerCtx<'_>,
    source: &Expr,
    elem: &Typ,
    functions: &HashMap<String, FunctionInfo>,
    pending_calls: &mut Vec<PendingCall>,
    fn_name: &str,
) -> Result<(), String> {
    if let Expr::Ident(name) = source
        && let Some(LocalSlot::Array { offsets, .. }) = ctx.locals.get(name)
        && offsets.is_empty()
    {
        emitter.emit_u32(aarch64::mov_zero64(0));
        emitter.emit_u32(aarch64::mov_zero64(1));
    } else {
        lower_array_call_arg(
            emitter,
            ctx,
            source,
            elem,
            0,
            functions,
            pending_calls,
            fn_name,
        )?;
    }
    Ok(())
}

pub(crate) fn lower_array_call_arg(
    emitter: &mut CodeEmitter,
    ctx: &mut LowerCtx<'_>,
    arg: &Expr,
    elem: &Typ,
    reg: u8,
    functions: &HashMap<String, FunctionInfo>,
    pending_calls: &mut Vec<PendingCall>,
    fn_name: &str,
) -> Result<u8, String> {
    if let Expr::Unary { op, expr: source } = arg
        && crate::core_ir::rust_references::value_kind(op).is_some()
    {
        return lower_array_call_arg(
            emitter,
            ctx,
            source,
            elem,
            reg,
            functions,
            pending_calls,
            fn_name,
        );
    }
    if let Expr::Unary { op, expr: source } = arg
        && let Some(count) = crate::core_ir::array_copy::count(op)
    {
        if !matches!(super::lower_expr::native_expr_type(source,ctx,functions),Some(Typ::Array(actual)) if actual.canonical()==elem.canonical() || (count==0&&actual.canonical()==Typ::Void))
        {
            return Err("native-lower: array copy argument element type mismatch".into());
        }
        super::lower_expr::lower_array_copy(
            emitter,
            ctx,
            source,
            count,
            reg,
            true,
            functions,
            pending_calls,
            fn_name,
        )?;
        return Ok(reg + 2);
    }
    if matches!(
        arg,
        Expr::Conditional { .. } | Expr::Block { .. } | Expr::MatchValue { .. }
    ) {
        let words = 2;
        super::lower_expr::lower_value_control(
            emitter,
            ctx,
            arg,
            functions,
            pending_calls,
            fn_name,
            |emitter, ctx, value, pending_calls| {
                lower_array_call_arg(
                    emitter,
                    ctx,
                    value,
                    elem,
                    reg,
                    functions,
                    pending_calls,
                    fn_name,
                )
                .map(|_| ())
            },
        )?;
        return Ok(reg + words);
    }

    if matches!(elem.canonical(), Typ::Named(_)) {
        super::lower_util::record_array_fields(elem, ctx.structs)?;
    }
    if let Expr::Ident(name) = arg
        && !ctx.locals.contains_key(name)
        && matches!(
            ctx.global_types.get(name).map(Typ::canonical),
            Some(Typ::Array(_))
        )
    {
        if !matches!(ctx.global_types.get(name), Some(Typ::Array(actual)) if actual.canonical() == elem.canonical())
        {
            return Err(format!(
                "native-lower: global array argument element type mismatch in `{fn_name}`"
            ));
        }
        lower_expr_into(emitter, ctx, arg, reg, functions, pending_calls, fn_name)?;
        return Ok(reg + 2);
    }
    if !is_native_scalar_type(elem)
        && super::lower_util::record_array_fields(elem, ctx.structs)?.is_none()
    {
        return Err(format!(
            "native-lower: array argument must have scalar element type, got `{elem:?}` in `{fn_name}`"
        ));
    }
    let Expr::Ident(local) = arg else {
        super::lower_stmt::lower_array_expr_into_regs(
            emitter,
            ctx,
            arg,
            elem,
            functions,
            pending_calls,
            fn_name,
        )?;
        if reg != 0 {
            emitter.emit_u32(aarch64::mov_reg64(reg + 1, 1));
            emitter.emit_u32(aarch64::mov_reg64(reg, 0));
        }
        return Ok(reg + 2);
    };
    let Some(slot) = ctx.locals.get(local) else {
        return Err(format!(
            "native-lower: array argument references unknown local `{local}` in `{fn_name}`"
        ));
    };
    match slot {
        LocalSlot::Array {
            elem: actual,
            offsets,
        } => {
            if actual != elem {
                return Err(format!(
                    "native-lower: array argument type mismatch in `{fn_name}`"
                ));
            }
            if offsets.is_empty() {
                return Err(format!(
                    "native-lower: unsupported empty array argument in `{fn_name}`"
                ));
            }
            emitter.emit_u32(aarch64::add_imm64(reg, aarch64::REG_SP, offsets[0] as u16));
            emitter.emit_insns(&aarch64::load_i64(reg + 1, offsets.len() as i64));
            Ok(reg + 2)
        }
        LocalSlot::ArrayParam {
            elem: actual,
            ptr_offset,
            len_offset,
        } => {
            if actual != elem {
                return Err(format!(
                    "native-lower: array argument type mismatch in `{fn_name}`"
                ));
            }
            emitter.emit_u32(aarch64::ldr64(reg, aarch64::REG_SP, *ptr_offset));
            emitter.emit_u32(aarch64::ldr64(reg + 1, aarch64::REG_SP, *len_offset));
            Ok(reg + 2)
        }
        _ => Err(format!(
            "native-lower: array argument `{local}` is not an array slot in `{fn_name}`"
        )),
    }
}

pub(crate) fn lower_struct_call_arg(
    emitter: &mut CodeEmitter,
    ctx: &mut LowerCtx<'_>,
    arg: &Expr,
    struct_name: &str,
    mut reg: u8,
    functions: &HashMap<String, FunctionInfo>,
    pending_calls: &mut Vec<PendingCall>,
    fn_name: &str,
) -> Result<u8, String> {
    if matches!(
        arg,
        Expr::Conditional { .. } | Expr::Block { .. } | Expr::MatchValue { .. }
    ) {
        let words = super::lower_util::native_param_abi_slots(
            &[("value".into(), Typ::Named(struct_name.into()))],
            ctx.structs,
            fn_name,
        )? as u8;
        super::lower_expr::lower_value_control(
            emitter,
            ctx,
            arg,
            functions,
            pending_calls,
            fn_name,
            |emitter, ctx, value, pending_calls| {
                lower_struct_call_arg(
                    emitter,
                    ctx,
                    value,
                    struct_name,
                    reg,
                    functions,
                    pending_calls,
                    fn_name,
                )
                .map(|_| ())
            },
        )?;
        return Ok(reg + words);
    }

    let resolved_struct = if struct_name == "Self" {
        fn_name
            .split("::")
            .next()
            .filter(|outer| ctx.structs.contains_key(*outer))
            .unwrap_or(struct_name)
    } else {
        base_struct_name(struct_name)
    };
    let Some(fields) = ctx.structs.get(resolved_struct) else {
        // Not a known struct (e.g. enum type): lower as scalar value
        lower_expr_into(emitter, ctx, arg, reg, functions, pending_calls, fn_name)?;
        return Ok(reg + 1);
    };
    match arg {
        Expr::Unary { op, .. } if resolved_struct == "Vec" && op == "vector-clone" => {
            lower_expr_into(emitter, ctx, arg, reg, functions, pending_calls, fn_name)?;
            Ok(reg + 3)
        }
        Expr::Ident(local) => {
            if !ctx.locals.contains_key(local)
                && !ctx.params.contains_key(local)
                && ctx.globals.contains_key(local)
            {
                ctx.validate_global_struct(local)?;
                let fields = fields.clone();
                for (field, _) in fields {
                    ctx.load_global_struct_field(emitter, local, &field, reg, fn_name)?;
                    reg += 1;
                }
                return Ok(reg);
            }

            if let Some(offset) = ctx.params.get(local) {
                // Param as struct pointer: emit address
                emitter.emit_u32(aarch64::add_imm64(reg, aarch64::REG_SP, *offset as u16));
                return Ok(reg + 1);
            }
            match ctx.locals.get(local) {
                Some(LocalSlot::Scalar(_)) => {
                    lower_struct_ptr_arg(emitter, ctx, arg, reg, functions, pending_calls, fn_name)
                }
                Some(LocalSlot::Struct {
                    typ: _,
                    fields: slots,
                }) => {
                    // Struct arg type: accept regardless of name mismatch
                    // (Path vs PathBuf, etc. have same layout)
                    // If any field is non-scalar, pass by pointer instead of flattening
                    let has_non_scalar = fields.iter().any(|(_, ft)| {
                        !matches!(ft, Typ::Int | Typ::Bool | Typ::String | Typ::Float)
                    });
                    if has_non_scalar {
                        return lower_struct_ptr_arg(
                            emitter,
                            ctx,
                            arg,
                            reg,
                            functions,
                            pending_calls,
                            fn_name,
                        );
                    }
                    for (field, field_ty) in fields {
                        if matches!(field_ty, Typ::Int | Typ::Bool | Typ::String | Typ::Float) {
                            if ctx.receiver_pointers.contains_key(local) {
                                super::lower_expr::lower_struct_field_into(
                                    emitter, ctx, arg, field, reg, fn_name,
                                )?;
                            } else if let Some(offset) = find_field_offset(slots, field) {
                                emitter.emit_u32(aarch64::ldr64(reg, aarch64::REG_SP, *offset));
                            }
                            // ponytail: field missing in slot — skip load, reg still advances
                        }
                        reg += 1;
                    }
                    Ok(reg)
                }
                _ => {
                    // Unknown ident (enum variant, constant): emit 0 and treat as scalar
                    emitter.emit_insns(&aarch64::load_i64(reg, 0));
                    Ok(reg + 1)
                }
            }
        }
        Expr::StructInit {
            name: _,
            fields: values,
        } => {
            // Skip type check, just iterate fields
            for (field, field_ty) in fields {
                if matches!(field_ty, Typ::Int | Typ::Bool | Typ::String | Typ::Float) {
                    let Some((_, value)) = values.iter().find(|(n, _)| n == field) else {
                        emitter.emit_insns(&aarch64::load_i64(reg, 0));
                        reg += 1;
                        continue; // skip missing field
                    };
                    lower_expr_into(emitter, ctx, value, reg, functions, pending_calls, fn_name)?;
                } else {
                    emitter.emit_insns(&aarch64::load_i64(reg, 0));
                }
                reg += 1;
            }
            Ok(reg)
        }
        Expr::Call { callee, args } => {
            // Call returning a struct: lower the call, result is in x0..xN
            lower_call(
                emitter,
                ctx,
                callee,
                args,
                0,
                functions,
                pending_calls,
                fn_name,
            )?;
            let slot_count = native_param_abi_slots(
                &[(struct_name.to_string(), Typ::Named(struct_name.to_string()))],
                ctx.structs,
                fn_name,
            )
            .unwrap_or(1);
            if reg != 0 {
                // Copy backward because argument registers can overlap return registers.
                for index in (0..slot_count as u8).rev() {
                    emitter.emit_u32(aarch64::mov_reg64(reg + index, index));
                }
            }
            Ok(reg + slot_count as u8)
        }
        Expr::Field { base, name } => {
            if let Some((root, _)) = super::lower_util::field_path(arg)
                && matches!(ctx.locals.get(root), Some(LocalSlot::Struct { .. }))
            {
                let schema = fields.clone();
                for (field, _) in &schema {
                    super::lower_expr::lower_struct_field_into(
                        emitter, ctx, arg, field, reg, fn_name,
                    )?;
                    reg += 1;
                }
                return Ok(reg);
            }

            // Field access on a local: load field value into register
            if let Expr::Ident(local) = base.as_ref() {
                let offset = ctx.params.get(local).copied().or_else(|| {
                    ctx.locals.get(local).and_then(|s| match s {
                        LocalSlot::Struct { fields, .. } => fields.get(name).copied(),
                        LocalSlot::Scalar(off) => Some(*off),
                        _ => None,
                    })
                });
                if let Some(off) = offset {
                    emitter.emit_u32(aarch64::ldr64(reg, aarch64::REG_SP, off));
                    return Ok(reg + 1);
                }
            }
            emitter.emit_insns(&aarch64::load_i64(reg, 0));
            Ok(reg + 1)
        }
        _ => {
            emitter.emit_insns(&aarch64::load_i64(reg, 0));
            Ok(reg + 1)
        }
    }
}

/// Puts the carrier in `rd` into the register of floats `fp` as a 32-bit
/// float. A float that is not a number changes by whole numbers and keeps
/// every bit. The registers x2 and x3 are borrowed and given back.
fn carrier_to_f32_register(emitter: &mut CodeEmitter, rd: u8, fp: u8) {
    super::lower_expr::emit_f32_bit_conversion(emitter, rd, true);
    emitter.emit_u32(aarch64::fmov_s_from_gp(fp, rd));
}

/// Makes the 32-bit float in the register of floats `fp` the carrier in `rd`,
/// with every bit of a float that is not a number. The registers x2 and x3
/// are borrowed and given back.
fn f32_register_to_carrier(emitter: &mut CodeEmitter, fp: u8, rd: u8) {
    emitter.emit_u32(aarch64::fmov_s_to_gp(rd, fp));
    super::lower_expr::emit_f32_bit_conversion(emitter, rd, false);
}

/// The memory operations of `.in`: a load of 1, 2, 4 or 8 bytes, without a
/// sign, and a store of the same widths. They read and write the address they
/// are given, as on x86_64, so a library that uses them needs nothing else
/// to link. A function of the module that has such a name is the one called.
fn lower_memory_call(
    emitter: &mut CodeEmitter,
    ctx: &mut LowerCtx<'_>,
    target: &str,
    args: &[Expr],
    rd: u8,
    functions: &HashMap<String, FunctionInfo>,
    pending_calls: &mut Vec<PendingCall>,
    fn_name: &str,
) -> Result<bool, String> {
    if functions
        .get(target)
        .is_some_and(|function| !function.body.is_empty())
    {
        return Ok(false);
    }
    type Memory = fn(u8, u8, u32) -> u32;
    let load: Option<Memory> = match target {
        "load8" => Some(aarch64::ldrb),
        "load16" => Some(aarch64::ldrh),
        "load32" => Some(aarch64::ldr32),
        "load64" => Some(aarch64::ldr64),
        _ => None,
    };
    if let Some(load) = load {
        if args.len() != 1 {
            return Err(format!(
                "native-lower: `{target}` requires 1 argument in `{fn_name}`"
            ));
        }
        lower_expr_into(
            emitter,
            ctx,
            &args[0],
            rd,
            functions,
            pending_calls,
            fn_name,
        )?;
        emitter.emit_u32(load(rd, rd, 0));
        return Ok(true);
    }
    let store: Option<Memory> = match target {
        "store8" => Some(aarch64::strb),
        "store16" => Some(aarch64::strh),
        "store32" => Some(aarch64::str32),
        "store64" => Some(aarch64::str64),
        _ => None,
    };
    let Some(store) = store else {
        return Ok(false);
    };
    if args.len() != 2 {
        return Err(format!(
            "native-lower: `{target}` requires 2 arguments in `{fn_name}`"
        ));
    }
    // The address waits in a local while the value is evaluated.
    let temp = ctx.acquire_binop_temp(fn_name)?;
    lower_expr_into(
        emitter,
        ctx,
        &args[0],
        rd,
        functions,
        pending_calls,
        fn_name,
    )?;
    emitter.emit_u32(aarch64::str64(rd, aarch64::REG_SP, temp));
    lower_expr_into(
        emitter,
        ctx,
        &args[1],
        rd,
        functions,
        pending_calls,
        fn_name,
    )?;
    let address = pick_scratch(&[rd]);
    emitter.emit_u32(aarch64::ldr64(address, aarch64::REG_SP, temp));
    emitter.emit_u32(store(rd, address, 0));
    ctx.release_binop_temp();
    if rd != 0 {
        emitter.emit_insns(&aarch64::load_i64(rd, 0));
    }
    Ok(true)
}
