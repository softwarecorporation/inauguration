//! Static Linux process startup, runtime imports and separate RX/RW segments.
use super::*;
use crate::core_ir::{Decl, Typ, UnifiedModule};
use crate::native_emit::NativeSection;
use crate::native_emit::x86_64_lower::{lower_linux_module, patch_absolute_reference};

pub(crate) fn lower_x86_executable(module: &UnifiedModule, entry: &str) -> Result<Vec<u8>, String> {
    lower_executable(module, entry, false)
}

pub(crate) fn lower_x86_executable_with_result_channel(
    module: &UnifiedModule,
    entry: &str,
) -> Result<Vec<u8>, String> {
    lower_executable(module, entry, true)
}

fn lower_executable(
    module: &UnifiedModule,
    entry: &str,
    result_channel: bool,
) -> Result<Vec<u8>, String> {
    let result_tag = module
        .decls
        .iter()
        .find_map(|decl| match decl {
            Decl::Function {
                name, params, ret, ..
            } if name == entry && params.is_empty() => match ret.canonical() {
                Typ::Int => Some(1u8),
                Typ::Bool => Some(2u8),
                Typ::Void => Some(if result_channel { 3u8 } else { 0u8 }),
                Typ::Float if result_channel => Some(4u8),
                // A String is not a process status. Without the channel its
                // entry exits 0, as the JIT does for a string result.
                Typ::String => Some(if result_channel { 5u8 } else { 0u8 }),
                _ => None,
            },
            _ => None,
        })
        .ok_or(if result_channel {
            "native ELF result channel requires a no-argument Int, Bool, Void, Float or String entry"
        } else {
            "native ELF requires a no-argument Int, Bool, Void or String entry"
        })?;
    let returns_status = matches!(result_tag, 1 | 2);
    struct WidthGuard(bool);
    impl Drop for WidthGuard {
        fn drop(&mut self) {
            crate::native_emit::x86_64::set_32bit(self.0);
        }
    }
    let _width = WidthGuard(crate::native_emit::x86_64::is_32bit());
    crate::native_emit::x86_64::set_32bit(false);
    let mut lowered = lower_linux_module(module, entry, TEXT_VADDR)?;
    if !lowered.exports.iter().any(|(name, _)| name == entry) {
        return Err(format!("native ELF entry `{entry}` has no body"));
    }
    let mut imports = std::collections::HashMap::new();
    for symbol in &lowered.externs {
        let code = match symbol.as_str() {
            "malloc" => linux_malloc(),
            "@rt_in_vec_reserve" => linux_vec_reserve(),
            "@rt_in_vec_push" => linux_vec_append(false),
            "@rt_in_vec_extend" => linux_vec_append(true),
            "@rt_in_vec_join" => linux_vec_join(),
            crate::inrt::INRT_STR_CONCAT | "@rt_in_str_concat" => linux_str_concat(),
            "@rt_in_str_substr" => linux_str_substr(),
            "@rt_in_str_contains" => linux_str_match(StringMatch::Contains),
            "@rt_in_str_starts_with" => linux_str_match(StringMatch::Prefix),
            "@rt_in_str_ends_with" => linux_str_match(StringMatch::Suffix),
            "@rt_in_print" => linux_print(),
            "@rt_in_print_int" => linux_print_int(),
            "@rt_in_int_to_string" => linux_int_to_string(),
            // SysV memcpy returns its original destination and clears DF.
            "memcpy" => vec![0x48, 0x89, 0xf8, 0x48, 0x89, 0xd1, 0xfc, 0xf3, 0xa4, 0xc3],
            "abort" => vec![
                0xbf, 134, 0, 0, 0, 0xb8, 231, 0, 0, 0, 0x0f, 0x05, 0x0f, 0x0b,
            ],
            _ => return Err(format!("native ELF unresolved runtime import `{symbol}`")),
        };
        imports.insert(symbol, lowered.code.len());
        lowered.code.extend_from_slice(&code);
    }
    for (symbol, site) in &lowered.extern_calls {
        let target = imports
            .get(symbol)
            .ok_or("native ELF missing runtime import")?;
        let displacement = i32::try_from(*target as i64 - i64::from(*site) - 5)
            .map_err(|_| "native ELF runtime call exceeds rel32")?;
        let start = *site as usize + 1;
        lowered
            .code
            .get_mut(start..start + 4)
            .ok_or("native ELF import patch outside code")?
            .copy_from_slice(&displacement.to_le_bytes());
    }

    // The ELF entry is not a function entry: Linux supplies an aligned stack,
    // not a return address. CALL establishes the SysV ABI for the source entry.
    // R15 is callee-saved and points to [error flag, value, type] in writable data.
    let error_offset = lowered.data.len().next_multiple_of(8);
    lowered.data.resize(error_offset + 24, 0);
    let start = lowered.code.len();
    lowered.code.extend_from_slice(&[0x49, 0xbf]); // movabs r15,error_slot
    let error_site = lowered.code.len();
    lowered.code.extend_from_slice(&0u64.to_le_bytes());
    let displacement =
        i32::try_from(i64::from(lowered.entry_offset) - lowered.code.len() as i64 - 5)
            .map_err(|_| "native ELF entry call exceeds rel32")?;
    lowered.code.push(0xe8);
    lowered.code.extend_from_slice(&displacement.to_le_bytes());
    if result_channel {
        // A runtime error must never produce a valid result record.
        lowered
            .code
            .extend_from_slice(&[0x49, 0x83, 0x3f, 0, 0x0f, 0x85]);
        let error_jump = lowered.code.len();
        lowered.code.extend_from_slice(&0i32.to_le_bytes());
        // A String result writes its own frame and skips the word-sized one.
        let string_frame_jump = (result_tag == 5).then(|| {
            lowered.code.extend_from_slice(&linux_string_result_frame());
            let jump = lowered.code.len();
            lowered.code.extend_from_slice(&[0xe9, 0, 0, 0, 0]);
            jump
        });
        if result_tag == 3 {
            lowered.code.extend_from_slice(&[0x31, 0xc0]); // xor eax,eax
        }
        lowered.code.extend_from_slice(&[
            0x48, 0x83, 0xec, 24, // sub rsp,24
            0x48, 0x89, 0x44, 0x24, 16, // mov [rsp+16],rax
            0xc7, 0x04, 0x24, b'I', b'N', b'R', b'1', // magic
            0xc6, 0x44, 0x24, 4, result_tag, // type
            0x48, 0x89, 0x44, 0x24, 5, // payload
            0xb8, 1, 0, 0, 0, // write
            0xbf, 3, 0, 0, 0, // fd 3
            0x48, 0x89, 0xe6, // buffer
            0xba, 13, 0, 0, 0, // length
            0x0f, 0x05, // syscall
            0x48, 0x83, 0xf8, 13, // cmp rax,13
            0x74, 12, // je success
            0xbf, 125, 0, 0, 0, // failure status
            0xb8, 60, 0, 0, 0, 0x0f, 0x05, // exit
            0x48, 0x8b, 0x44, 0x24, 16, // restore result
            0x48, 0x83, 0xc4, 24, // add rsp,24
        ]);
        if let Some(jump) = string_frame_jump {
            let displacement = i32::try_from(lowered.code.len() - jump - 5)
                .map_err(|_| "native ELF string result branch exceeds rel32")?;
            lowered.code[jump + 1..jump + 5].copy_from_slice(&displacement.to_le_bytes());
        }
        let displacement = i32::try_from(lowered.code.len() - error_jump - 4)
            .map_err(|_| "native ELF result error branch exceeds rel32")?;
        lowered.code[error_jump..error_jump + 4].copy_from_slice(&displacement.to_le_bytes());
    }
    if returns_status {
        lowered.code.extend_from_slice(&[0x48, 0x89, 0xc7]); // mov rdi,rax
    } else {
        lowered.code.extend_from_slice(&[0x31, 0xff]); // xor edi,edi
    }
    lowered.code.extend_from_slice(&[
        0x49, 0x83, 0x3f, 0, // cmp qword [r15],0
        0x74, 5, // je exit; uncaught errors exit nonzero
        0xbf, 1, 0, 0, 0, 0xb8, 60, 0, 0, 0, 0x0f, 0x05, 0x0f, 0x0b,
    ]);
    let data_offset = (PAGE_SIZE + lowered.code.len() as u64).next_multiple_of(PAGE_SIZE);
    let data_base = TEXT_VADDR + data_offset - PAGE_SIZE;
    for reference in &lowered.absolute_refs {
        let base = match reference.target_section {
            NativeSection::Code => TEXT_VADDR,
            NativeSection::Data => data_base,
        };
        patch_absolute_reference(&mut lowered.code, *reference, base, false)?;
    }
    lowered.code[error_site..error_site + 8]
        .copy_from_slice(&(data_base + error_offset as u64).to_le_bytes());
    crate::native_emit::global_data::apply_data_relocations(
        &mut lowered.data,
        &lowered.data_relocations,
        data_base,
        u64::MAX,
    )?;

    let mut out = Vec::new();
    out.extend_from_slice(&ELF_MAGIC);
    out.extend_from_slice(&[ELFCLASS64, ELFDATA2LSB, EV_CURRENT]);
    out.extend_from_slice(&[0; 9]);
    out.extend_from_slice(&ET_EXEC.to_le_bytes());
    out.extend_from_slice(&EM_X86_64.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&(TEXT_VADDR + start as u64).to_le_bytes());
    out.extend_from_slice(&EHDR_SIZE.to_le_bytes());
    out.extend_from_slice(&0u64.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for value in [EHDR_SIZE as u16, PHDR_SIZE as u16, 3, 0, 0, 0] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    segment(
        &mut out,
        PT_LOAD,
        PF_R | PF_X,
        PAGE_SIZE,
        TEXT_VADDR,
        lowered.code.len() as u64,
    );
    segment(
        &mut out,
        PT_LOAD,
        PF_R | 2,
        data_offset,
        data_base,
        lowered.data.len() as u64,
    );
    // PT_GNU_STACK: writable, explicitly non-executable.
    segment(&mut out, 0x6474_e551, PF_R | 2, 0, 0, 0);
    out.resize(PAGE_SIZE as usize, 0);
    out.extend_from_slice(&lowered.code);
    out.resize(
        usize::try_from(data_offset).map_err(|_| "native ELF file offset overflow")?,
        0,
    );
    out.extend_from_slice(&lowered.data);
    Ok(out)
}

fn segment(out: &mut Vec<u8>, kind: u32, flags: u32, offset: u64, address: u64, size: u64) {
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    for value in [offset, address, address, size, size, PAGE_SIZE] {
        out.extend_from_slice(&value.to_le_bytes());
    }
}

fn linux_malloc() -> Vec<u8> {
    // Anonymous mappings implement the existing process-lifetime allocation ABI.
    // mmap(NULL,size,RW,PRIVATE|ANONYMOUS,-1,0), translating Linux errors to NULL.
    use crate::native_emit::x86_64;
    let mut code = vec![0x48, 0x89, 0xfe]; // mov rsi,rdi
    for (register, value) in [(7, 0), (2, 3), (10, 0x22), (8, -1), (9, 0), (0, 9)] {
        code.extend_from_slice(&x86_64::load_i64(register, value));
    }
    code.extend_from_slice(&[
        0x0f, 0x05, 0x48, 0x3d, 0x01, 0xf0, 0xff, 0xff, 0x72, 2, 0x31, 0xc0, 0xc3,
    ]);
    code
}

/// Same word layout and capacity limit as jit_runtime::reserve_array. The
/// anonymous mapping starts zeroed, including the length at offset zero.
fn linux_vec_reserve() -> Vec<u8> {
    use crate::native_emit::x86_64::{self as x, CodeEmitter, RAX, RDI, RSI};
    let mut e = CodeEmitter::new();
    e.emit_insns(&x::load_i64(RDI, 1 << 59));
    e.emit_insns(&x::cmp_rr(RSI, RDI));
    let too_large = e.len();
    e.emit_insns(&x::jcc_near(3, 0));
    e.emit_insns(&x::mov_rr(RDI, RSI));
    e.emit_insns(&x::shl_reg_imm(RDI, 3));
    e.emit_insns(&x::add_rmi8(RDI, 16));
    e.emit_insns(&x::push_r(RSI));
    let allocate = e.len();
    e.emit_insns(&x::call_rel32(0));
    e.emit_insns(&x::pop_r(RSI));
    e.emit_insns(&x::test_rr(RAX, RAX));
    let failed = e.len();
    e.emit_insns(&x::jcc_near(4, 0));
    e.emit_insns(&x::mov_m_r(RAX, 8, RSI));
    e.emit_insns(&[0xc3]);
    for site in [too_large, failed] {
        e.patch_u32(site + 2, e.len() - site - 6);
    }
    e.emit_insns(&x::zero_reg(RAX));
    e.emit_insns(&[0xc3]);
    e.patch_u32(allocate + 1, e.len() - allocate - 5);
    e.emit_insns(&linux_malloc());
    e.bytes
}

/// RSI is the destination header and RDX is a word or a source header.
/// Compute the capacity repeated pushes would reach, then copy at most once.
fn linux_vec_append(extend: bool) -> Vec<u8> {
    use crate::native_emit::x86_64::{self as x, CodeEmitter, R8, R9, RAX, RCX, RDI, RDX, RSI};
    let mut e = CodeEmitter::new();
    let mut failures = Vec::new();
    let mut fail_if = |e: &mut CodeEmitter, cond| {
        failures.push(e.len());
        e.emit_insns(&x::jcc_near(cond, 0));
    };
    e.emit_insns(&x::test_rr(RSI, RSI));
    fail_if(&mut e, 4);
    e.emit_insns(&x::mov_r_m(R8, RSI, 0));
    e.emit_insns(&x::mov_r_m(R9, RSI, 8));
    e.emit_insns(&x::cmp_rr(R8, R9));
    fail_if(&mut e, 7); // length above capacity
    if extend {
        e.emit_insns(&x::test_rr(RDX, RDX));
        fail_if(&mut e, 4);
        e.emit_insns(&x::mov_r_m(RCX, RDX, 0));
        e.emit_insns(&x::mov_r_m(RDI, RDX, 8));
        e.emit_insns(&x::cmp_rr(RCX, RDI));
        fail_if(&mut e, 7);
        e.emit_insns(&x::add_rr(R8, RCX));
    } else {
        e.emit_insns(&x::add_rmi8(R8, 1));
    }
    fail_if(&mut e, 2); // length addition carried
    e.emit_insns(&x::load_i64(RDI, 1 << 59));
    e.emit_insns(&x::cmp_rr(R8, RDI));
    fail_if(&mut e, 3);
    e.emit_insns(&x::mov_rr(RAX, RSI));
    e.emit_insns(&x::cmp_rr(R8, R9));
    let fits = e.len();
    e.emit_insns(&x::jcc_near(6, 0));
    e.emit_insns(&x::cmp_rmi8(R9, 2));
    let large = e.len();
    e.emit_insns(&x::jcc_near(3, 0));
    e.emit_insns(&x::load_i64(R9, 2));
    e.patch_u32(large + 2, e.len() - large - 6);
    let grow = e.len();
    e.emit_insns(&x::add_rr(R9, R9));
    e.emit_insns(&x::cmp_rr(R9, R8));
    e.emit_insns(&x::jcc_near(2, grow as i32 - e.len() as i32 - 6));
    for reg in [RSI, RDX, R8] {
        e.emit_insns(&x::push_r(reg));
    }
    e.emit_insns(&x::mov_rr(RSI, R9));
    let reserve = e.len();
    e.emit_insns(&x::call_rel32(0));
    for reg in [R8, RDX, RSI] {
        e.emit_insns(&x::pop_r(reg));
    }
    e.emit_insns(&x::test_rr(RAX, RAX));
    fail_if(&mut e, 4);
    e.emit_insns(&x::mov_r_m(RCX, RSI, 0));
    e.emit_insns(&x::mov_m_r(RAX, 0, RCX));
    e.emit_insns(&x::add_rmi8(RSI, 16));
    e.emit_insns(&x::mov_rr(RDI, RAX));
    e.emit_insns(&x::add_rmi8(RDI, 16));
    e.emit_insns(&[0xfc, 0xf3, 0x48, 0xa5]); // cld; rep movsq
    e.patch_u32(fits + 2, e.len() - fits - 6);
    e.emit_insns(&x::mov_r_m(RDI, RAX, 0));
    e.emit_insns(&x::shl_reg_imm(RDI, 3));
    e.emit_insns(&x::add_rr(RDI, RAX));
    if extend {
        e.emit_insns(&x::mov_r_m(RCX, RDX, 0));
        e.emit_insns(&x::mov_rr(RSI, RDX));
        e.emit_insns(&x::add_rmi8(RSI, 16));
        e.emit_insns(&x::add_rmi8(RDI, 16));
        e.emit_insns(&[0xfc, 0xf3, 0x48, 0xa5]);
    } else {
        e.emit_insns(&x::mov_m_r(RDI, 16, RDX));
    }
    e.emit_insns(&x::mov_m_r(RAX, 0, R8));
    e.emit_insns(&[0xc3]);
    for site in failures {
        e.patch_u32(site + 2, e.len() - site - 6);
    }
    e.emit_insns(&x::zero_reg(RAX));
    e.emit_insns(&[0xc3]);
    e.patch_u32(reserve + 1, e.len() - reserve - 5);
    e.emit_insns(&linux_vec_reserve());
    e.bytes
}

/// SysV in_vec_join(slots, count, separator). Size first, then copy into one mapping.
fn linux_vec_join() -> Vec<u8> {
    use crate::native_emit::x86_64::{
        self as x, CodeEmitter, R8, R9, R10, R11, RAX, RCX, RDI, RDX, RSI,
    };
    let mut e = CodeEmitter::new();
    let mut failures = Vec::new();
    // Save all three arguments across mmap, aligning the stack for the call.
    for reg in [RDI, RSI, RDX] {
        e.emit_insns(&x::push_r(reg));
    }
    e.emit_insns(&x::mov_rr(R8, RDI));
    e.emit_insns(&x::mov_rr(R9, RSI));
    e.emit_insns(&x::mov_rr(R10, RDX));
    e.emit_insns(&x::load_i64(RDI, 8)); // include the header in checked additions
    let pass = |e: &mut CodeEmitter, failures: &mut Vec<u32>, copy: bool| {
        e.emit_insns(&x::test_rr(R9, R9));
        let empty = e.len();
        e.emit_insns(&x::jcc_near(4, 0));
        let mut append = |e: &mut CodeEmitter| {
            let absent = emit_instring(e, RSI);
            if copy {
                e.emit_insns(&x::mov_rr(RCX, RDX));
                e.emit_insns(&[0xfc, 0xf3, 0xa4]); // cld; rep movsb
            } else {
                e.emit_insns(&x::add_rr(RDI, RDX));
                failures.push(e.len());
                e.emit_insns(&x::jcc_near(2, 0)); // carry
            }
            for site in absent {
                e.patch_u32(site + 2, e.len() - site - 6);
            }
        };
        let next = e.len();
        e.emit_insns(&x::mov_r_m(RSI, R8, 0));
        e.emit_insns(&x::add_rmi8(R8, 8));
        append(e);
        e.emit_insns(&x::sub_rmi8(R9, 1));
        let last = e.len();
        e.emit_insns(&x::jcc_near(4, 0));
        e.emit_insns(&x::mov_rr(RSI, R10));
        append(e);
        e.emit_insns(&x::jmp_rel32(next as i32 - e.len() as i32 - 5));
        for site in [empty, last] {
            e.patch_u32(site + 2, e.len() - site - 6);
        }
    };
    pass(&mut e, &mut failures, false);
    let allocate = e.len();
    e.emit_insns(&x::call_rel32(0));
    e.emit_insns(&x::test_rr(RAX, RAX));
    failures.push(e.len());
    e.emit_insns(&x::jcc_near(4, 0));
    e.emit_insns(&x::mov_rr(R11, RAX));
    e.emit_insns(&x::mov_rr(RDI, RAX));
    e.emit_insns(&x::add_rmi8(RDI, 8));
    for reg in [R10, R9, R8] {
        e.emit_insns(&x::pop_r(reg));
    }
    pass(&mut e, &mut failures, true);
    e.emit_insns(&x::sub_rr(RDI, R11));
    e.emit_insns(&x::sub_rmi8(RDI, 8));
    e.emit_insns(&x::mov_m_r(R11, 0, RDI));
    e.emit_insns(&x::mov_rr(RAX, R11));
    e.emit_insns(&[0xc3]);
    for site in failures {
        e.patch_u32(site + 2, e.len() - site - 6);
    }
    e.emit_insns(&x::load_i64(
        RDI,
        i64::from(crate::inrt::INRT_TRAP_EXIT_CODE),
    ));
    e.emit_insns(&x::load_i64(RAX, 231)); // exit_group
    e.emit_insns(&[0x0f, 0x05, 0x0f, 0x0b]);
    e.patch_u32(allocate + 1, e.len() - allocate - 5);
    e.emit_insns(&linux_malloc());
    e.bytes
}

fn linux_str_substr() -> Vec<u8> {
    use crate::native_emit::x86_64::{self as x, CodeEmitter};
    let mut e = CodeEmitter::new();
    e.emit_insns(&x::mov_rr(8, x::RDX)); // count, before emit_instring loads length
    let mut invalid = emit_instring(&mut e, x::RDI);
    // Unsigned bounds also reject negative offsets and counts without adding them.
    e.emit_insns(&x::sub_rr(x::RDX, x::RSI));
    invalid.push(e.len());
    e.emit_insns(&x::jcc_near(2, 0)); // start > length
    e.emit_insns(&x::cmp_rr(x::RDX, 8));
    invalid.push(e.len());
    e.emit_insns(&x::jcc_near(2, 0)); // count > remaining bytes
    e.emit_insns(&x::add_rr(x::RSI, x::RDI));
    e.emit_insns(&x::sub_rsp_i8(24)); // align and save source and count across malloc
    e.emit_insns(&x::mov_m_r(x::RSP, 0, x::RSI));
    e.emit_insns(&x::mov_m_r(x::RSP, 8, 8));
    e.emit_insns(&x::mov_rr(x::RDI, 8));
    e.emit_insns(&x::add_rmi8(x::RDI, 8));
    let allocate = e.len();
    e.emit_insns(&x::call_rel32(0));
    e.emit_insns(&x::mov_r_m(x::RSI, x::RSP, 0));
    e.emit_insns(&x::mov_r_m(x::RCX, x::RSP, 8));
    e.emit_insns(&x::add_rmi8(x::RSP, 24));
    e.emit_insns(&x::test_rr(x::RAX, x::RAX));
    invalid.push(e.len());
    e.emit_insns(&x::jcc_near(4, 0));
    e.emit_insns(&x::mov_m_r(x::RAX, 0, x::RCX));
    e.emit_insns(&x::mov_rr(x::RDI, x::RAX));
    e.emit_insns(&x::add_rmi8(x::RDI, 8));
    e.emit_insns(&[0xfc, 0xf3, 0xa4, 0xc3]); // cld; rep movsb; ret
    for branch in invalid {
        e.patch_u32(branch + 2, e.len() - branch - 6);
    }
    e.emit_insns(&x::zero_reg(x::RAX));
    e.emit_insns(&[0xc3]);
    e.patch_u32(allocate + 1, e.len() - allocate - 5);
    e.emit_insns(&linux_malloc());
    e.bytes
}

fn linux_str_concat() -> Vec<u8> {
    use crate::native_emit::x86_64::{self as x, CodeEmitter};
    let mut e = CodeEmitter::new();
    // As the JIT wrapper does: a null left operand gives an empty string, and a
    // null right operand leaves the left one unchanged.
    e.emit_insns(&x::test_rr(x::RDI, x::RDI));
    let left_present = e.len();
    e.emit_insns(&x::jcc_near(5, 0));
    e.emit_insns(&x::load_i64(x::RDI, 8));
    e.emit_insns(&x::sub_rsp_i8(8));
    let empty = e.len();
    e.emit_insns(&x::call_rel32(0));
    e.emit_insns(&x::add_rmi8(x::RSP, 8));
    e.emit_insns(&x::test_rr(x::RAX, x::RAX));
    let empty_failed = e.len();
    e.emit_insns(&x::jcc_near(4, 0));
    e.emit_insns(&[0x48, 0xc7, 0x00, 0, 0, 0, 0]); // mov qword [rax],0
    e.emit_insns(&[0xc3]);
    e.patch_u32(left_present + 2, e.len() - left_present - 6);
    // Preserve the inputs and their byte lengths across mmap's syscall ABI.
    e.emit_insns(&x::push_r(7)); // left
    e.emit_insns(&x::push_r(6)); // right
    e.emit_insns(&x::mov_r_m(8, 7, 0));
    e.emit_insns(&x::test_rr(6, 6));
    let null = e.len();
    e.emit_insns(&x::jcc_near(4, 0));
    e.emit_insns(&x::mov_r_m(9, 6, 0));
    let present = e.len();
    e.emit_insns(&x::jmp_rel32(0));
    e.patch_u32(null + 2, e.len() - null - 6);
    e.emit_insns(&x::zero_reg(9));
    e.patch_u32(present + 1, e.len() - present - 5);
    e.emit_insns(&x::push_r(8));
    e.emit_insns(&x::push_r(9));
    e.emit_insns(&x::mov_rr(6, 8));
    e.emit_insns(&x::add_rr(6, 9));
    let sum_overflow = e.len();
    e.emit_insns(&x::jcc_near(2, 0)); // carry
    e.emit_insns(&x::add_rmi8(6, 8)); // instring header
    let header_overflow = e.len();
    e.emit_insns(&x::jcc_near(2, 0));
    e.emit_insns(&x::mov_rr(7, 6)); // malloc(size)
    e.emit_insns(&x::sub_rsp_i8(8)); // align the stack for the helper call
    let allocate = e.len();
    e.emit_insns(&x::call_rel32(0));
    e.emit_insns(&x::add_rmi8(x::RSP, 8));
    e.emit_insns(&x::test_rr(0, 0));
    let allocation_failed = e.len();
    e.emit_insns(&x::jcc_near(4, 0));
    e.emit_insns(&x::mov_r_m(8, 4, 8)); // len(left)
    e.emit_insns(&x::mov_r_m(9, 4, 0)); // len(right)
    e.emit_insns(&x::mov_rr(1, 8));
    e.emit_insns(&x::add_rr(1, 9));
    e.emit_insns(&x::mov_m_r(0, 0, 1)); // header
    e.emit_insns(&x::mov_rr(7, 0));
    e.emit_insns(&x::add_rmi8(7, 8)); // destination payload
    e.emit_insns(&x::mov_r_m(6, 4, 24));
    e.emit_insns(&x::add_rmi8(6, 8)); // left payload
    e.emit_insns(&x::mov_rr(1, 8));
    e.emit_insns(&[0xfc, 0xf3, 0xa4]); // cld; rep movsb
    e.emit_insns(&x::mov_r_m(6, 4, 16));
    e.emit_insns(&x::add_rmi8(6, 8)); // right payload, no word padding
    e.emit_insns(&x::mov_rr(1, 9));
    e.emit_insns(&[0xf3, 0xa4]);
    e.emit_insns(&x::add_rmi8(x::RSP, 32));
    e.emit_insns(&[0xc3]);
    for branch in [
        sum_overflow,
        header_overflow,
        allocation_failed,
        empty_failed,
    ] {
        e.patch_u32(branch + 2, e.len() - branch - 6);
    }
    // Allocation failure must not return an invalid String to generated code.
    e.emit_insns(&x::load_i64(7, i64::from(crate::inrt::INRT_TRAP_EXIT_CODE)));
    e.emit_insns(&x::load_i64(0, 231)); // exit_group
    e.emit_insns(&[0x0f, 0x05, 0x0f, 0x0b]);
    for call in [allocate, empty] {
        e.patch_u32(call + 1, e.len() - call - 5);
    }
    e.emit_insns(&linux_malloc());
    e.bytes
}

/// Largest payload the JIT's instring wrappers accept.
const INSTRING_MAX_BYTES: i32 = 64 * 1024 * 1024;

/// JIT stdlib wrappers a static Linux executable can serve itself, each mapped
/// to the call target of the routine the executable embeds for it. The targets
/// start with `@rt_`, which no source program can spell: a call reaches a
/// routine only through the selection the JIT makes from its wrapper table. A
/// wrapper missing here stays an unresolved import and is refused by name.
pub(crate) fn linux_runtime_builtin(wrapper: &str) -> Option<&'static str> {
    match wrapper {
        "in_str_concat" => Some("@rt_in_str_concat"),
        "in_str_substr" => Some("@rt_in_str_substr"),
        "in_str_contains" => Some("@rt_in_str_contains"),
        "in_str_starts_with" => Some("@rt_in_str_starts_with"),
        "in_str_ends_with" => Some("@rt_in_str_ends_with"),
        "in_print" => Some("@rt_in_print"),
        "in_print_int" => Some("@rt_in_print_int"),
        "in_int_to_string" => Some("@rt_in_int_to_string"),
        _ => None,
    }
}

/// Write a String entry result to descriptor 3, then continue with status 0.
/// RAX holds the entry's instring pointer, or null for an empty string. The
/// record is the ordinary 13-byte header with the byte length as its payload,
/// followed by the bytes themselves.
fn linux_string_result_frame() -> Vec<u8> {
    use crate::native_emit::x86_64::{self as x, CodeEmitter};
    let mut e = CodeEmitter::new();
    let mut incomplete = Vec::new();
    e.emit_insns(&x::sub_rsp_i8(24));
    e.emit_insns(&x::mov_m_r(x::RSP, 16, x::RAX)); // keep the pointer for the payload
    e.emit_insns(&x::test_rr(x::RAX, x::RAX));
    let empty = e.len();
    e.emit_insns(&x::jcc_near(4, 0));
    e.emit_insns(&x::mov_r_m(x::RAX, x::RAX, 0)); // the length precedes the payload
    e.patch_u32(empty + 2, e.len() - empty - 6);
    e.emit_insns(&[0xc7, 0x04, 0x24, b'I', b'N', b'R', b'1']);
    e.emit_insns(&[0xc6, 0x44, 0x24, 4, 5]);
    e.emit_insns(&[0x48, 0x89, 0x44, 0x24, 5]);
    e.emit_insns(&x::load_i64(x::RAX, 1)); // write
    e.emit_insns(&x::load_i64(x::RDI, 3));
    e.emit_insns(&x::mov_rr(x::RSI, x::RSP));
    e.emit_insns(&x::load_i64(x::RDX, 13));
    e.emit_insns(&[0x0f, 0x05]);
    e.emit_insns(&x::cmp_rmi32(x::RAX, 13));
    incomplete.push(e.len());
    e.emit_insns(&x::jcc_near(5, 0));
    e.emit_insns(&x::mov_r_m(x::RDX, x::RSP, 5));
    e.emit_insns(&x::test_rr(x::RDX, x::RDX));
    let written = e.len();
    e.emit_insns(&x::jcc_near(4, 0));
    // A nonzero length comes with a nonzero pointer.
    e.emit_insns(&x::mov_r_m(x::RSI, x::RSP, 16));
    e.emit_insns(&x::add_rmi8(x::RSI, 8));
    e.emit_insns(&x::load_i64(x::RDI, 3));
    e.emit_insns(&linux_write_all());
    e.emit_insns(&x::test_rr(x::RDX, x::RDX));
    incomplete.push(e.len());
    e.emit_insns(&x::jcc_near(5, 0)); // bytes remain unwritten
    e.patch_u32(written + 2, e.len() - written - 6);
    e.emit_insns(&x::zero_reg(x::RAX)); // a string is not a process status
    e.emit_insns(&x::add_rmi8(x::RSP, 24));
    let complete = e.len();
    e.emit_insns(&x::jmp_rel32(0));
    // An incomplete or failed write is never a result.
    for site in &incomplete {
        e.patch_u32(*site + 2, e.len() - site - 6);
    }
    e.emit_insns(&x::load_i64(x::RDI, 125));
    e.emit_insns(&x::load_i64(x::RAX, 60)); // exit
    e.emit_insns(&[0x0f, 0x05]);
    e.patch_u32(complete + 1, e.len() - complete - 5);
    e.bytes
}

/// Write all of RSI..RSI+RDX to the descriptor in EDI, retrying interrupted
/// and partial writes. A failed or stalled write leaves the unwritten count
/// in RDX and continues with what follows.
fn linux_write_all() -> Vec<u8> {
    use crate::native_emit::x86_64::{self as x, CodeEmitter};
    let mut e = CodeEmitter::new();
    let write = e.len();
    e.emit_insns(&x::load_i64(x::RAX, 1)); // write
    e.emit_insns(&[0x0f, 0x05]);
    e.emit_insns(&x::cmp_rmi32(x::RAX, -libc::EINTR));
    e.emit_insns(&x::jcc_near(4, write as i32 - e.len() as i32 - 6));
    e.emit_insns(&x::test_rr(x::RAX, x::RAX));
    let failed = e.len();
    e.emit_insns(&x::jcc_near(14, 0));
    e.emit_insns(&x::add_rr(x::RSI, x::RAX));
    e.emit_insns(&x::sub_rr(x::RDX, x::RAX));
    e.emit_insns(&x::jcc_near(5, write as i32 - e.len() as i32 - 6));
    e.patch_u32(failed + 2, e.len() - failed - 6);
    e.bytes
}

/// Decode the instring in `pointer` as the JIT wrappers do: RDX takes its
/// byte length and `pointer` its payload. A null or misaligned pointer, or a
/// payload over 64 MiB, reaches the returned jump sites instead.
fn emit_instring(e: &mut crate::native_emit::x86_64::CodeEmitter, pointer: u8) -> Vec<u32> {
    use crate::native_emit::x86_64 as x;
    let mut absent = Vec::new();
    e.emit_insns(&x::test_rr(pointer, pointer));
    absent.push(e.len());
    e.emit_insns(&x::jcc_near(4, 0));
    e.emit_insns(&x::mov_rr(x::RAX, pointer));
    e.emit_insns(&x::load_i64(x::RCX, 7));
    e.emit_insns(&x::and_rr(x::RAX, x::RCX));
    absent.push(e.len());
    e.emit_insns(&x::jcc_near(5, 0)); // misaligned
    e.emit_insns(&x::mov_r_m(x::RDX, pointer, 0));
    e.emit_insns(&x::cmp_rmi32(x::RDX, INSTRING_MAX_BYTES));
    absent.push(e.len());
    e.emit_insns(&x::jcc_near(7, 0)); // over the wrapper's limit
    e.emit_insns(&x::add_rmi8(pointer, 8));
    absent
}

/// Emit a strict UTF-8 check of the bytes from RSI up to R8 (exclusive), the
/// test `std::str::from_utf8` applies. RSI and R8 keep their values. Control
/// falls through when every byte is valid; the returned position holds a plain
/// jump that the caller patches to its own exit for invalid input.
fn emit_utf8_check(e: &mut crate::native_emit::x86_64::CodeEmitter) -> u32 {
    use crate::native_emit::x86_64 as x;
    let back =
        |e: &crate::native_emit::x86_64::CodeEmitter, label: u32| label as i32 - e.len() as i32 - 6;
    let mut invalid = Vec::new();
    let mut first = Vec::new();
    e.emit_insns(&x::mov_rr(9, x::RSI)); // cursor
    let next = e.len();
    e.emit_insns(&x::cmp_rr(9, 8));
    let last = e.len();
    e.emit_insns(&x::jcc_near(3, 0)); // the cursor reached the end
    e.emit_insns(&x::movzx_m8(x::RAX, 9));
    e.emit_insns(&x::add_rmi8(9, 1));
    e.emit_insns(&x::cmp_rmi32(x::RAX, 0x80));
    e.emit_insns(&x::jcc_near(2, back(e, next))); // ASCII
    e.emit_insns(&x::cmp_rmi32(x::RAX, 0xc2));
    invalid.push(e.len());
    e.emit_insns(&x::jcc_near(2, 0)); // stray continuation byte or overlong lead
    e.emit_insns(&x::cmp_rmi32(x::RAX, 0xe0));
    let two = e.len();
    e.emit_insns(&x::jcc_near(2, 0));
    e.emit_insns(&x::cmp_rmi32(x::RAX, 0xf0));
    let three = e.len();
    e.emit_insns(&x::jcc_near(2, 0));
    e.emit_insns(&x::cmp_rmi32(x::RAX, 0xf4));
    invalid.push(e.len());
    e.emit_insns(&x::jcc_near(7, 0)); // above U+10FFFF
    // Four-byte leads: F0 and F4 narrow the range of the byte that follows.
    e.emit_insns(&x::load_i64(10, 3));
    e.emit_insns(&x::load_i64(11, 0xbf));
    e.emit_insns(&x::load_i64(x::RCX, 0x80));
    for (lead, low, high) in [(0xf0, 0x90, 0xbf), (0xf4, 0x80, 0x8f)] {
        e.emit_insns(&x::cmp_rmi32(x::RAX, lead));
        let other = e.len();
        e.emit_insns(&x::jcc_near(5, 0));
        e.emit_insns(&x::load_i64(x::RCX, low));
        e.emit_insns(&x::load_i64(11, high));
        e.patch_u32(other + 2, e.len() - other - 6);
    }
    first.push(e.len());
    e.emit_insns(&x::jmp_rel32(0));
    // Three-byte leads: E0 and ED narrow the range of the byte that follows.
    e.patch_u32(three + 2, e.len() - three - 6);
    e.emit_insns(&x::load_i64(10, 2));
    e.emit_insns(&x::load_i64(11, 0xbf));
    e.emit_insns(&x::load_i64(x::RCX, 0x80));
    for (lead, low, high) in [(0xe0, 0xa0, 0xbf), (0xed, 0x80, 0x9f)] {
        e.emit_insns(&x::cmp_rmi32(x::RAX, lead));
        let other = e.len();
        e.emit_insns(&x::jcc_near(5, 0));
        e.emit_insns(&x::load_i64(x::RCX, low));
        e.emit_insns(&x::load_i64(11, high));
        e.patch_u32(other + 2, e.len() - other - 6);
    }
    first.push(e.len());
    e.emit_insns(&x::jmp_rel32(0));
    // Two-byte leads.
    e.patch_u32(two + 2, e.len() - two - 6);
    e.emit_insns(&x::load_i64(10, 1));
    e.emit_insns(&x::load_i64(11, 0xbf));
    e.emit_insns(&x::load_i64(x::RCX, 0x80));
    let continuation = e.len();
    for site in &first {
        e.patch_u32(site + 1, continuation - site - 5);
    }
    // The byte after a lead, which may have a narrower range than the rest.
    e.emit_insns(&x::cmp_rr(9, 8));
    invalid.push(e.len());
    e.emit_insns(&x::jcc_near(3, 0)); // the sequence runs past the end
    e.emit_insns(&x::movzx_m8(x::RAX, 9));
    e.emit_insns(&x::add_rmi8(9, 1));
    e.emit_insns(&x::cmp_rr(x::RAX, x::RCX));
    invalid.push(e.len());
    e.emit_insns(&x::jcc_near(2, 0));
    e.emit_insns(&x::cmp_rr(x::RAX, 11));
    invalid.push(e.len());
    e.emit_insns(&x::jcc_near(7, 0));
    e.emit_insns(&x::sub_rmi8(10, 1));
    e.emit_insns(&x::jcc_near(4, back(e, next)));
    // Any further bytes of the sequence.
    let rest = e.len();
    e.emit_insns(&x::cmp_rr(9, 8));
    invalid.push(e.len());
    e.emit_insns(&x::jcc_near(3, 0));
    e.emit_insns(&x::movzx_m8(x::RAX, 9));
    e.emit_insns(&x::add_rmi8(9, 1));
    e.emit_insns(&x::cmp_rmi32(x::RAX, 0x80));
    invalid.push(e.len());
    e.emit_insns(&x::jcc_near(2, 0));
    e.emit_insns(&x::cmp_rmi32(x::RAX, 0xbf));
    invalid.push(e.len());
    e.emit_insns(&x::jcc_near(7, 0));
    e.emit_insns(&x::sub_rmi8(10, 1));
    e.emit_insns(&x::jcc_near(5, rest as i32 - e.len() as i32 - 6));
    e.emit_insns(&x::jmp_rel32(back(e, next) + 1)); // a five-byte jump
    let valid = e.len();
    e.emit_insns(&x::jmp_rel32(0));
    let exit = e.len();
    for site in invalid {
        e.patch_u32(site + 2, exit - site - 6);
    }
    e.emit_insns(&x::jmp_rel32(0));
    e.patch_u32(last + 2, valid - last - 6);
    e.patch_u32(valid + 1, e.len() - valid - 5);
    exit
}

/// `print` takes the instring in RDI, as the JIT's `in_print` wrapper does: an
/// absent argument, a payload over 64 MiB or invalid UTF-8 prints nothing.
fn linux_print() -> Vec<u8> {
    use crate::native_emit::x86_64::{self as x, CodeEmitter};
    let mut e = CodeEmitter::new();
    let (silent, invalid) = emit_print_payload(&mut e);
    e.emit_insns(&x::load_i64(x::RDI, 1)); // stdout
    e.emit_insns(&linux_write_all());
    e.patch_u32(invalid + 1, e.len() - invalid - 5);
    for site in &silent {
        e.patch_u32(site + 2, e.len() - site - 6);
    }
    e.emit_insns(&x::zero_reg(x::RAX));
    e.emit_insns(&[0xc3]);
    e.bytes
}

/// Select what `print` writes from the instring in RDI: RSI and RDX then hold
/// the payload and its length, or control reaches the returned sites when
/// nothing is written. The sites hold conditional jumps and the returned
/// position a plain jump.
fn emit_print_payload(e: &mut crate::native_emit::x86_64::CodeEmitter) -> (Vec<u32>, u32) {
    use crate::native_emit::x86_64 as x;
    let mut silent = emit_instring(e, x::RDI);
    e.emit_insns(&x::mov_rr(x::RSI, x::RDI));
    e.emit_insns(&x::test_rr(x::RDX, x::RDX));
    silent.push(e.len());
    e.emit_insns(&x::jcc_near(4, 0)); // empty
    e.emit_insns(&x::mov_rr(8, x::RSI));
    e.emit_insns(&x::add_rr(8, x::RDX));
    (silent, emit_utf8_check(e))
}

/// Format signed RDI into 32 bytes of stack space the caller must release.
/// RSI points to the digits (including any sign), RDX holds the byte length.
/// Unsigned division also handles the magnitude of `i64::MIN`.
fn emit_decimal(e: &mut crate::native_emit::x86_64::CodeEmitter) {
    use crate::native_emit::x86_64 as x;
    e.emit_insns(&x::sub_rsp_i8(32));
    e.emit_insns(&x::lea_rsp_disp(x::RSI, 32)); // one past the last digit
    e.emit_insns(&x::mov_rr(8, x::RDI)); // keep the sign
    e.emit_insns(&x::mov_rr(x::RAX, x::RDI));
    e.emit_insns(&x::test_rr(x::RAX, x::RAX));
    let negative = e.len();
    e.emit_insns(&x::jcc_near(13, 0));
    e.emit_insns(&x::neg_reg(x::RAX));
    e.patch_u32(negative + 2, e.len() - negative - 6);
    e.emit_insns(&x::load_i64(x::RCX, 10));
    let digit = e.len();
    e.emit_insns(&x::zero_reg(x::RDX));
    e.emit_insns(&x::div_reg(x::RCX));
    e.emit_insns(&x::add_rmi8(x::RDX, b'0'));
    e.emit_insns(&x::sub_rmi8(x::RSI, 1));
    e.emit_insns(&[0x88, 0x16]); // mov [rsi],dl
    e.emit_insns(&x::test_rr(x::RAX, x::RAX));
    e.emit_insns(&x::jcc_near(5, digit as i32 - e.len() as i32 - 6));
    e.emit_insns(&x::test_rr(8, 8));
    let positive = e.len();
    e.emit_insns(&x::jcc_near(13, 0));
    e.emit_insns(&x::sub_rmi8(x::RSI, 1));
    e.emit_insns(&[0xc6, 0x06, b'-']); // mov byte [rsi],'-'
    e.patch_u32(positive + 2, e.len() - positive - 6);
    e.emit_insns(&x::lea_rsp_disp(x::RDX, 32));
    e.emit_insns(&x::sub_rr(x::RDX, x::RSI));
}

fn linux_int_to_string() -> Vec<u8> {
    use crate::native_emit::x86_64::{self as x, CodeEmitter};
    let mut e = CodeEmitter::new();
    e.emit_insns(&x::push_r(x::RDI)); // preserve input and align for malloc
    e.emit_insns(&x::load_i64(x::RDI, 8 + 20)); // header and up to 20 signed bytes
    let allocate = e.len();
    e.emit_insns(&x::call_rel32(0));
    e.emit_insns(&x::pop_r(x::RDI));
    e.emit_insns(&x::test_rr(x::RAX, x::RAX));
    let failed = e.len();
    e.emit_insns(&x::jcc_near(4, 0));
    e.emit_insns(&x::mov_rr(x::R9, x::RAX));
    emit_decimal(&mut e);
    e.emit_insns(&x::mov_rr(x::RAX, x::R9));
    e.emit_insns(&x::mov_m_r(x::RAX, 0, x::RDX));
    e.emit_insns(&x::mov_rr(x::RDI, x::RAX));
    e.emit_insns(&x::add_rmi8(x::RDI, 8));
    e.emit_insns(&x::mov_rr(x::RCX, x::RDX));
    e.emit_insns(&[0xfc, 0xf3, 0xa4]); // cld; rep movsb
    e.emit_insns(&x::add_rmi8(x::RSP, 32));
    e.emit_insns(&[0xc3]);
    e.patch_u32(failed + 2, e.len() - failed - 6);
    e.emit_insns(&x::load_i64(
        x::RDI,
        i64::from(crate::inrt::INRT_TRAP_EXIT_CODE),
    ));
    e.emit_insns(&x::load_i64(x::RAX, 231)); // exit_group
    e.emit_insns(&[0x0f, 0x05, 0x0f, 0x0b]);
    e.patch_u32(allocate + 1, e.len() - allocate - 5);
    e.emit_insns(&linux_malloc());
    e.bytes
}

fn linux_print_int() -> Vec<u8> {
    use crate::native_emit::x86_64::{self as x, CodeEmitter};
    let mut e = CodeEmitter::new();
    emit_decimal(&mut e);
    e.emit_insns(&x::load_i64(x::RDI, 1)); // stdout
    e.emit_insns(&linux_write_all());
    e.emit_insns(&x::add_rmi8(x::RSP, 32));
    e.emit_insns(&x::zero_reg(x::RAX));
    e.emit_insns(&[0xc3]);
    e.bytes
}

enum StringMatch {
    Contains,
    Prefix,
    Suffix,
}

/// As in the JIT wrappers, reject absent arguments and invalid UTF-8 even
/// outside the matching window. Valid UTF-8 can then be compared bytewise.
fn linux_str_match(kind: StringMatch) -> Vec<u8> {
    use crate::native_emit::x86_64::{self as x, CodeEmitter};
    let mut e = CodeEmitter::new();
    let mut absent = Vec::new();
    let mut found = Vec::new();
    // [rsp] needle payload, [rsp+8] needle length, [rsp+16] haystack length,
    // [rsp+24] haystack payload.
    e.emit_insns(&x::sub_rsp_i8(32));
    absent.extend(emit_instring(&mut e, x::RDI));
    e.emit_insns(&x::mov_m_r(x::RSP, 24, x::RDI));
    e.emit_insns(&x::mov_m_r(x::RSP, 16, x::RDX));
    absent.extend(emit_instring(&mut e, x::RSI));
    e.emit_insns(&x::mov_m_r(x::RSP, 0, x::RSI));
    e.emit_insns(&x::mov_m_r(x::RSP, 8, x::RDX));
    e.emit_insns(&x::mov_r_m(x::RSI, x::RSP, 24));
    e.emit_insns(&x::mov_r_m(x::RDX, x::RSP, 16));
    e.emit_insns(&x::mov_rr(8, x::RSI));
    e.emit_insns(&x::add_rr(8, x::RDX));
    let invalid_haystack = emit_utf8_check(&mut e);
    e.emit_insns(&x::mov_r_m(x::RDX, x::RSP, 8));
    e.emit_insns(&x::test_rr(x::RDX, x::RDX));
    found.push(e.len());
    e.emit_insns(&x::jcc_near(4, 0)); // an empty needle is always contained
    e.emit_insns(&x::mov_r_m(x::RSI, x::RSP, 0));
    e.emit_insns(&x::mov_rr(8, x::RSI));
    e.emit_insns(&x::add_rr(8, x::RDX));
    let invalid_needle = emit_utf8_check(&mut e);
    e.emit_insns(&x::mov_r_m(x::RAX, x::RSP, 16));
    e.emit_insns(&x::cmp_rr(x::RAX, x::RDX));
    absent.push(e.len());
    e.emit_insns(&x::jcc_near(2, 0)); // the needle is longer than the haystack
    // R8 is the start of the window, R9 the start of the last one that fits,
    // RCX the start of the needle and R11 its end.
    e.emit_insns(&x::mov_r_m(8, x::RSP, 24));
    if !matches!(kind, StringMatch::Prefix) {
        e.emit_insns(&x::mov_rr(9, 8));
        e.emit_insns(&x::add_rr(9, x::RAX));
        e.emit_insns(&x::sub_rr(9, x::RDX));
    }
    e.emit_insns(&x::mov_rr(x::RCX, x::RSI));
    e.emit_insns(&x::mov_rr(11, x::RSI));
    e.emit_insns(&x::add_rr(11, x::RDX));
    let outer = e.len();
    let window = if matches!(kind, StringMatch::Suffix) {
        9
    } else {
        8
    };
    e.emit_insns(&x::mov_rr(x::RSI, window));
    e.emit_insns(&x::mov_rr(x::RDI, x::RCX));
    let inner = e.len();
    e.emit_insns(&x::cmp_rr(x::RDI, 11));
    found.push(e.len());
    e.emit_insns(&x::jcc_near(3, 0)); // every byte of the needle matched
    e.emit_insns(&x::movzx_m8(x::RAX, x::RSI));
    e.emit_insns(&x::movzx_m8(x::RDX, x::RDI));
    e.emit_insns(&x::cmp_rr(x::RAX, x::RDX));
    let differs = e.len();
    e.emit_insns(&x::jcc_near(5, 0));
    e.emit_insns(&x::add_rmi8(x::RSI, 1));
    e.emit_insns(&x::add_rmi8(x::RDI, 1));
    e.emit_insns(&x::jmp_rel32(inner as i32 - e.len() as i32 - 5));
    if matches!(kind, StringMatch::Contains) {
        e.patch_u32(differs + 2, e.len() - differs - 6);
        e.emit_insns(&x::cmp_rr(8, 9));
        absent.push(e.len());
        e.emit_insns(&x::jcc_near(3, 0)); // no window is left
        e.emit_insns(&x::add_rmi8(8, 1));
        e.emit_insns(&x::jmp_rel32(outer as i32 - e.len() as i32 - 5));
    } else {
        absent.push(differs);
    }
    let present = e.len();
    e.emit_insns(&x::load_i64(x::RAX, 1));
    let done = e.len();
    e.emit_insns(&x::jmp_rel32(0));
    let missing = e.len();
    e.emit_insns(&x::zero_reg(x::RAX));
    e.patch_u32(done + 1, e.len() - done - 5);
    for site in found {
        e.patch_u32(site + 2, present - site - 6);
    }
    for site in absent {
        e.patch_u32(site + 2, missing - site - 6);
    }
    for site in [invalid_haystack, invalid_needle] {
        e.patch_u32(site + 1, missing - site - 5);
    }
    e.emit_insns(&x::add_rmi8(x::RSP, 32));
    e.emit_insns(&[0xc3]);
    e.bytes
}

#[cfg(all(test, target_arch = "x86_64", unix))]
mod tests {
    use super::*;
    use crate::native_emit::x86_64::{self as x, CodeEmitter};

    /// Make emitted routine bytes callable, as an executable maps them.
    unsafe fn routine(bytes: &[u8]) -> usize {
        let page = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(page, libc::MAP_FAILED);
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), page as *mut u8, bytes.len());
        }
        page as usize
    }

    /// An instring exactly as generated code holds one: its byte length, then
    /// its bytes, eight-byte aligned. The words keep it alive; the address is
    /// the pointer generated code would hold.
    fn instring(text: &[u8]) -> (Vec<u64>, usize) {
        let mut words = vec![0u64; 1 + text.len().div_ceil(8)];
        words[0] = text.len() as u64;
        unsafe {
            std::slice::from_raw_parts_mut(words.as_mut_ptr().add(1) as *mut u8, text.len())
                .copy_from_slice(text);
        }
        let address = words.as_ptr() as usize;
        (words, address)
    }

    /// The UTF-8 check alone, as a predicate over the bytes at RSI..RSI+RDX.
    fn utf8_valid() -> usize {
        let mut e = CodeEmitter::new();
        // The arguments arrive in RDI and RSI; the check reads RSI..RSI+RDX.
        e.emit_insns(&x::mov_rr(x::RDX, x::RSI));
        e.emit_insns(&x::mov_rr(x::RSI, x::RDI));
        e.emit_insns(&x::mov_rr(8, x::RSI));
        e.emit_insns(&x::add_rr(8, x::RDX));
        let invalid = emit_utf8_check(&mut e);
        e.emit_insns(&x::load_i64(x::RAX, 1));
        e.emit_insns(&[0xc3]);
        e.patch_u32(invalid + 1, e.len() - invalid - 5);
        e.emit_insns(&x::zero_reg(x::RAX));
        e.emit_insns(&[0xc3]);
        unsafe { routine(&e.bytes) }
    }

    /// What `print` decides to write: the byte length in RDX, or the length
    /// of nothing at all.
    fn print_selection() -> usize {
        let mut e = CodeEmitter::new();
        let (silent, invalid) = emit_print_payload(&mut e);
        e.emit_insns(&x::mov_rr(x::RAX, x::RDX));
        e.emit_insns(&[0xc3]);
        e.patch_u32(invalid + 1, e.len() - invalid - 5);
        for site in &silent {
            e.patch_u32(site + 2, e.len() - site - 6);
        }
        e.emit_insns(&x::load_i64(x::RAX, -1));
        e.emit_insns(&[0xc3]);
        unsafe { routine(&e.bytes) }
    }

    #[test]
    fn utf8_check_agrees_with_rust() {
        let valid = utf8_valid();
        let check = |bytes: &[u8]| {
            let (_words, address) = instring(bytes);
            let actual = unsafe {
                let check: unsafe extern "C" fn(usize, usize) -> u8 = std::mem::transmute(valid);
                check(address + 8, bytes.len())
            };
            assert_eq!(
                actual != 0,
                std::str::from_utf8(bytes).is_ok(),
                "{bytes:02x?}"
            );
        };
        for first in 0..=255u8 {
            check(&[]);
            check(&[first]);
            for second in 0..=255u8 {
                check(&[first, second]);
            }
        }
        // Three- and four-byte sequences: every lead class against each byte
        // position, with the other bytes on the range boundaries.
        for lead in [
            0x80u8, 0xC1, 0xC2, 0xDF, 0xE0, 0xE1, 0xED, 0xEF, 0xF0, 0xF1, 0xF3, 0xF4, 0xF5,
        ] {
            for second in 0..=255u8 {
                for third in [0x7Fu8, 0x80, 0x9F, 0xA0, 0xBF, 0xC0] {
                    check(&[lead, second, third]);
                }
            }
            for second in [0x7Fu8, 0x80, 0x8F, 0x90, 0x9F, 0xA0, 0xBF, 0xC0] {
                for third in 0..=255u8 {
                    check(&[lead, second, third]);
                }
                for (third, fourth) in [(0x7Fu8, 0x80u8), (0x80, 0x80), (0xBF, 0xBF), (0x80, 0xC0)]
                {
                    check(&[lead, second, third, fourth]);
                }
            }
            for fourth in 0..=255u8 {
                for (second, third) in [(0x80u8, 0x7Fu8), (0x8F, 0x80), (0x90, 0xBF), (0x80, 0xBF)]
                {
                    check(&[lead, second, third, fourth]);
                }
            }
        }
        for text in ["", "ascii", "λ雪", "a\0b", "😀", "\u{10FFFF}", "é\u{7FF}"] {
            check(text.as_bytes());
        }
    }

    #[test]
    fn print_selects_valid_utf8_and_nothing_else() {
        let select = print_selection();
        let selected = |address: usize| -> Option<usize> {
            let length = unsafe {
                let select: unsafe extern "C" fn(usize) -> usize = std::mem::transmute(select);
                select(address)
            };
            (length != usize::MAX).then_some(length)
        };
        for (text, length) in [
            // An empty string is one of the cases where nothing is written.
            (&b""[..], None),
            (b"x", Some(1)),
            (b"L\xCE\xBB", Some(3)),
            (b"a\0b", Some(3)),
            // Invalid UTF-8 is not printed, as the JIT wrapper does not print it.
            (b"\xFF", None),
            (b"\xC3", None),
            (b"\xED\xA0\x80", None),
            (b"C3\xA9", None),
            (b"ok\xF4\x90\x80\x80", None),
        ] {
            let (_words, address) = instring(text);
            assert_eq!(selected(address), length, "{text:02x?}");
        }
        let (_words, address) = instring(b"");
        assert_eq!(selected(0), None, "a null pointer");
        assert_eq!(selected(address + 1), None, "a misaligned pointer");
        let mut oversized = [0u64; 2];
        oversized[0] = INSTRING_MAX_BYTES as u64 + 1;
        assert_eq!(
            selected(oversized.as_ptr() as usize),
            None,
            "over the limit"
        );
    }

    #[test]
    fn string_matches_agree_with_the_jit_wrappers() {
        use crate::native_stdlib::{in_str_contains, in_str_ends_with, in_str_starts_with};
        type Wrapper = unsafe extern "C" fn(*const u8, *const u8) -> i64;
        let predicates = [
            (StringMatch::Contains, in_str_contains as Wrapper),
            (StringMatch::Prefix, in_str_starts_with),
            (StringMatch::Suffix, in_str_ends_with),
        ]
        .map(|(kind, wrapper)| (unsafe { routine(&linux_str_match(kind)) }, wrapper));
        for (haystack, needle) in [
            (Some(&b"hello world"[..]), Some(&b"world"[..])),
            (Some(&b"hello world"[..]), Some(&b"hello"[..])),
            (Some(&b"equal"[..]), Some(&b"equal"[..])),
            (Some(&b"hello world"[..]), Some(&b""[..])),
            (Some(&b""[..]), Some(&b""[..])),
            (Some(&b"abc"[..]), Some(&b"abcd"[..])),
            (Some(&b"abcabc"[..]), Some(&b"abc"[..])),
            (Some(&b"abcabc"[..]), Some(&b"cabc"[..])),
            (Some("λ雪花".as_bytes()), Some("雪".as_bytes())),
            (Some("λ雪花".as_bytes()), Some("λ雪".as_bytes())),
            (Some("λ雪花".as_bytes()), Some("雪花".as_bytes())),
            (Some(&b"a\0b"[..]), Some(&b"\0"[..])),
            (Some(&b"a\0b"[..]), Some(&b"\0b"[..])),
            (Some(&b"a\0b"[..]), Some(&b"a\0c"[..])),
            (Some(&b"ab\xFF"[..]), Some(&b"ab"[..])),
            (Some(&b"\xFF"[..]), Some(&b""[..])),
            (Some(&b"\xFFab"[..]), Some(&b"ab"[..])),
            (Some(&b"ab"[..]), Some(&b"a\xFF"[..])),
            (Some(&b""[..]), None),
            (None, Some(&b""[..])),
            (None, None),
        ] {
            let (haystack_words, haystack) = haystack.map(instring).unzip();
            let (needle_words, needle) = needle.map(instring).unzip();
            let haystack = haystack.unwrap_or(0) as *const u8;
            let needle = needle.unwrap_or(0) as *const u8;
            for (index, (native, wrapper)) in predicates.into_iter().enumerate() {
                let predicate: Wrapper = unsafe { std::mem::transmute(native) };
                assert_eq!(
                    unsafe { predicate(haystack, needle) },
                    unsafe { wrapper(haystack, needle) },
                    "predicate {index}: {haystack_words:?}, {needle_words:?}"
                );
            }
            drop((haystack_words, needle_words));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn rust_slice_join_matches_the_jit_wrapper() {
        let join: unsafe extern "C" fn(*const *const u8, usize, *const u8) -> *const u8 =
            unsafe { std::mem::transmute(routine(&linux_vec_join())) };
        let strings = ["aπ\0", "", "z"].map(|s| instring(s.as_bytes()));
        let slots = strings.each_ref().map(|(_, ptr)| *ptr as *const u8);
        for separator in ["", "::", "雪\0"] {
            let (_words, sep) = instring(separator.as_bytes());
            for count in 0..=slots.len() {
                let expected = unsafe {
                    crate::native_stdlib::in_vec_join(slots.as_ptr(), count, sep as *const u8)
                };
                let actual = unsafe { join(slots.as_ptr(), count, sep as *const u8) };
                assert!(!actual.is_null());
                unsafe {
                    let size = expected.cast::<u64>().read() as usize + 8;
                    assert_eq!(actual.cast::<u64>().read(), expected.cast::<u64>().read());
                    assert_eq!(
                        std::slice::from_raw_parts(actual, size),
                        std::slice::from_raw_parts(expected, size),
                        "{separator:?} {count}"
                    );
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn int_to_string_agrees_with_the_jit_wrapper() {
        let format: unsafe extern "C" fn(i64) -> *const u8 =
            unsafe { std::mem::transmute(routine(&linux_int_to_string())) };
        for value in [i64::MIN, -10, -1, 0, 9, 10, i64::MAX] {
            let actual = unsafe { format(value) };
            let expected = unsafe { crate::native_stdlib::in_int_to_string(value) };
            assert!(!actual.is_null());
            unsafe {
                let size = expected.cast::<u64>().read() as usize + 8;
                assert_eq!(
                    std::slice::from_raw_parts(actual, size),
                    std::slice::from_raw_parts(expected, size),
                    "{value}"
                );
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn substr_copies_bytes_and_returns_null_only_for_invalid_ranges() {
        let substr: unsafe extern "C" fn(usize, i64, i64) -> *mut u64 =
            unsafe { std::mem::transmute(routine(&linux_str_substr())) };
        let (_words, text) = instring("éabc".as_bytes());
        for (start, count, expected) in [(1, 1, &[0xa9][..]), (2, 3, b"abc"), (5, 0, b"")] {
            let result = unsafe { substr(text, start, count) };
            assert!(!result.is_null());
            unsafe {
                assert_eq!(*result, expected.len() as u64);
                assert_eq!(
                    std::slice::from_raw_parts(result.add(1).cast::<u8>(), expected.len()),
                    expected
                );
                libc::munmap(result.cast(), expected.len() + 8);
            }
        }
        for (start, count) in [(-1, 1), (0, -1), (6, 0), (4, 2), (1, i64::MAX)] {
            assert!(unsafe { substr(text, start, count) }.is_null());
        }
        assert!(unsafe { substr(0, 0, 0) }.is_null());
    }

    #[test]
    fn str_concat_agrees_with_the_jit_wrapper() {
        let native = unsafe { routine(&linux_str_concat()) };
        let bytes = |pointer: *const u8| -> Vec<u8> {
            if pointer.is_null() {
                return Vec::new();
            }
            unsafe {
                std::slice::from_raw_parts(pointer.add(8), *(pointer as *const u64) as usize)
                    .to_vec()
            }
        };
        for (left, right) in [
            (Some(&b"\xCE\xBB"[..]), Some("雪".as_bytes())),
            (Some(&b""[..]), Some(&b""[..])),
            (None, Some(&b"x"[..])),
            (Some(&b"x"[..]), None),
            (None, None),
            (Some(&b"a\0"[..]), Some(&b"\0b"[..])),
            (Some(&b"hello "[..]), Some(&b"world"[..])),
        ] {
            let (left_words, left) = left.map(instring).unzip();
            let (right_words, right) = right.map(instring).unzip();
            let (left, right) = (left.unwrap_or(0), right.unwrap_or(0));
            let actual = unsafe {
                let concat: unsafe extern "C" fn(usize, usize) -> usize =
                    std::mem::transmute(native);
                concat(left, right)
            };
            let expected = unsafe {
                crate::native_stdlib::in_str_concat(left as *const u8, right as *const u8)
            };
            assert_eq!(
                bytes(actual as *const u8),
                bytes(expected),
                "{left:02x?} + {right:02x?}"
            );
            drop((left_words, right_words));
        }
    }

    #[test]
    fn write_all_retries_until_every_byte_is_written() {
        // The routine returns through the code after it, here a return of the
        // count that is still unwritten.
        let mut all = linux_write_all();
        all.extend_from_slice(&x::mov_rr(x::RAX, x::RDX));
        all.push(0xc3);
        let write = unsafe { routine(&all) };
        let text: Vec<u8> = (0..70_000).map(|index| (index % 251) as u8).collect();
        let mut pipes = [0; 2];
        unsafe {
            assert_eq!(libc::pipe(pipes.as_mut_ptr()), 0);
        }
        // More than a pipe holds, so the first write is a partial one.
        let reader = std::thread::spawn(move || {
            let mut written = Vec::new();
            let mut buffer = [0u8; 4096];
            loop {
                let count =
                    unsafe { libc::read(pipes[0], buffer.as_mut_ptr().cast(), buffer.len()) };
                if count <= 0 {
                    break;
                }
                written.extend_from_slice(&buffer[..count as usize]);
            }
            written
        });
        let remaining = unsafe {
            let write: unsafe extern "C" fn(u64, u64, u64) -> u64 = std::mem::transmute(write);
            write(pipes[1] as u64, text.as_ptr() as u64, text.len() as u64)
        };
        unsafe {
            libc::close(pipes[1]);
        }
        assert_eq!(remaining, 0);
        assert_eq!(reader.join().unwrap(), text);
        unsafe {
            libc::close(pipes[0]);
        }
        // A failed write leaves the unwritten count in RDX.
        let remaining = unsafe {
            let write: unsafe extern "C" fn(u64, u64, u64) -> u64 = std::mem::transmute(write);
            write(pipes[1] as u64, text.as_ptr() as u64, text.len() as u64)
        };
        assert_eq!(remaining, text.len() as u64);
    }
}
