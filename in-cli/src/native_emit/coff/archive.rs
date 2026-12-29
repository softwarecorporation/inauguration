//! A single position-independent .text section. Calls within it stay on the
//! compiler's private word ABI; only the adapters have public COFF symbols.
use super::{
    IMAGE_SCN_CNT_CODE, IMAGE_SCN_MEM_EXECUTE, IMAGE_SCN_MEM_READ, MACHINE_AMD64,
    write_section_name,
};
use crate::core_ir::{Decl, Typ, UnifiedModule, float32, is_interrupt_fn};
use crate::native_emit::macho::write_ar_member;
use crate::native_emit::x86_64::{self as x, CodeEmitter, RAX, RCX, RDI, RDX, RSI, RSP};
use crate::native_emit::x86_64_lower::{emit_native_f32_bit_cast, lower_windows_module};
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq)]
enum Arg {
    Word,
    Bool,
    Single,
    Double,
    Record(usize),
}

pub(crate) fn static_archive(
    module: &UnifiedModule,
    entry: &str,
) -> Result<(Vec<u8>, Vec<String>), String> {
    let signatures = float32::lent_signatures();
    let mut functions = BTreeMap::new();
    for decl in &module.decls {
        if matches!(decl, Decl::Struct { .. }) {
            continue;
        }
        let Decl::Function {
            name,
            params,
            ret,
            type_params,
            body,
        } = decl
        else {
            return Err("COFF static libraries support only functions and record types".into());
        };
        let unsupported = || format!("unsupported Microsoft x64 signature for `{name}`");
        let widths = signatures.get(name);
        // Rust skips width recording. Its Float carrier alone cannot distinguish f32 from f64.
        let scalar_width = |typ: &Typ, recorded: Option<u8>| match recorded {
            Some(width @ (32 | 64)) => Ok(width),
            _ if typ.canonical() == Typ::Float => {
                Err(format!("missing Microsoft x64 float width for `{name}`"))
            }
            _ => Ok(0),
        };
        let mut args = Vec::new();
        for (i, (_, typ)) in params.iter().enumerate() {
            args.push(match typ {
                Typ::Int => Arg::Word,
                Typ::Bool => Arg::Bool,
                Typ::Named(record) if matches!(signatures.f32_records.get(record), Some(2 | 4)) => {
                    Arg::Record(signatures.f32_records[record])
                }
                _ => match scalar_width(typ, widths.and_then(|(args, _)| args.get(i)).copied())? {
                    32 => Arg::Single,
                    64 => Arg::Double,
                    _ => return Err(unsupported()),
                },
            });
        }
        let result = scalar_width(ret, widths.and_then(|(_, ret)| *ret))?;
        let private_void_main = name == "main" && !body.is_empty() && *ret == Typ::Void;
        if !type_params.is_empty()
            || is_interrupt_fn(name)
            || params.len() > 16
            || (*ret != Typ::Int && result == 0 && !private_void_main)
            || (body.is_empty()
                && (args.len() > 4 || args.iter().any(|a| *a != Arg::Word) || result != 0))
            || name.is_empty()
            || name.contains('\0')
            || functions.contains_key(name)
        {
            return Err(unsupported());
        }
        functions.insert(name, (args, result));
    }
    let lowered = lower_windows_module(module, entry)?;
    if !lowered.relocations.is_empty()
        || !lowered.data_relocations.is_empty()
        || !lowered.data.is_empty()
    {
        return Err("COFF static libraries do not support absolute or data references".into());
    }
    let mut code = CodeEmitter {
        bytes: lowered.code,
    };
    let mut symbols = BTreeMap::new();
    for (name, body) in lowered.exports {
        if name == "main" {
            continue;
        }
        let (args, result) = functions
            .get(&name)
            .ok_or_else(|| format!("missing Microsoft x64 signature for `{name}`"))?;
        symbols.insert(name, code.len());
        adapter(&mut code, body, args, *result)?;
    }
    if symbols.is_empty() {
        return Err("COFF static library has no exported functions".into());
    }
    let bytes = archive(&code.bytes, &symbols, &lowered.extern_calls)?;
    Ok((bytes, symbols.into_keys().collect()))
}

fn adapter(code: &mut CodeEmitter, body: u32, args: &[Arg], result: u8) -> Result<(), String> {
    // RDI and RSI are nonvolatile on Windows. The private callee takes six
    // words in registers and the rest at the aligned pre-call stack pointer.
    const WORD: [u8; 6] = [RDI, RSI, RDX, RCX, 8, 9];
    const WIN: [u8; 4] = [RCX, RDX, 8, 9];
    code.emit_insns(&x::push_r(RDI));
    code.emit_insns(&x::push_r(RSI));
    let mut scratch = args.len().saturating_sub(6) * 8;
    let record_bytes: usize = args
        .iter()
        .map(|a| match a {
            Arg::Record(n) => n * 8,
            _ => 0,
        })
        .sum();
    let stack = (scratch + record_bytes + 8).next_multiple_of(16) - 8;
    if stack > 127 {
        return Err("Microsoft x64 record arguments exceed adapter frame".into());
    }
    code.emit_insns(&x::sub_rsp_i8(stack as u8));
    // In position order each input is consumed before its register is reused.
    // The f32 conversion only borrows XMM0 and preserves RCX and RDX.
    for (i, &arg) in args.iter().enumerate() {
        if i >= 4 {
            // Saved registers, return PC and four home slots precede argument five.
            code.emit_insns(&x::mov_r_m(RAX, RSP, (stack + 16 + 8 + i * 8) as i32));
        } else if arg == Arg::Single {
            code.emit_insns(&x::movd_xmm_gpr(i as u8, RAX, false));
        } else if arg == Arg::Double {
            code.emit_insns(&x::movq_xmm_gpr(i as u8, RAX, false));
        } else {
            code.emit_insns(&x::mov_rr(RAX, WIN[i]));
        }
        if arg == Arg::Single {
            emit_native_f32_bit_cast(code, false);
        } else if arg == Arg::Bool {
            code.emit_insns(&x::movzx_r8(RAX, RAX));
        } else if let Arg::Record(n) = arg {
            // An eight-byte record arrives packed; a sixteen-byte one arrives
            // by address. The private ABI takes a pointer to widened words.
            code.emit_insns(&x::mov_rr(10, RAX));
            for field in 0..n {
                if n == 2 {
                    code.emit_insns(&x::mov_rr(RAX, 10));
                } else {
                    code.emit_insns(&x::mov_r_m(RAX, 10, (field / 2 * 8) as i32));
                }
                if field % 2 == 1 {
                    code.emit_insns(&x::shr_reg_imm(RAX, 32));
                }
                emit_native_f32_bit_cast(code, false);
                code.emit_insns(&x::mov_m_r(RSP, (scratch + field * 8) as i32, RAX));
            }
            code.emit_insns(&x::lea_rsp_disp(RAX, scratch as u8));
            scratch += n * 8;
        }
        if let Some(&reg) = WORD.get(i) {
            code.emit_insns(&x::mov_rr(reg, RAX));
        } else {
            code.emit_insns(&x::mov_m_r(RSP, ((i - 6) * 8) as i32, RAX));
        }
    }
    let delta = i64::from(body) - i64::from(code.len()) - 5;
    code.emit_insns(&x::call_rel32(
        delta.try_into().map_err(|_| "COFF call out of range")?,
    ));
    if result == 32 {
        emit_native_f32_bit_cast(code, true);
        code.emit_insns(&x::movd_xmm_gpr(0, RAX, true));
    } else if result == 64 {
        code.emit_insns(&x::movq_xmm_gpr(0, RAX, true));
    }
    code.emit_insns(&x::add_rmi8(RSP, stack as u8));
    code.emit_insns(&x::pop_r(RSI));
    code.emit_insns(&x::pop_r(RDI));
    code.emit_insns(&x::ret());
    Ok(())
}

fn archive(
    text: &[u8],
    symbols: &BTreeMap<String, u32>,
    calls: &[(String, u32)],
) -> Result<Vec<u8>, String> {
    let size = |n: usize| u32::try_from(n).map_err(|_| "COFF archive exceeds 4 GiB");
    let count = size(symbols.len())?;
    let mut imports = BTreeMap::new();
    for (name, _) in calls {
        imports.insert(name, 0u32);
    }
    for (index, slot) in imports.values_mut().enumerate() {
        *slot = size(symbols.len() + index)?;
    }
    let relocations = u16::try_from(calls.len()).map_err(|_| "too many COFF relocations")?;
    let mut obj = Vec::new();
    obj.extend(MACHINE_AMD64.to_le_bytes());
    obj.extend(1u16.to_le_bytes());
    obj.extend(0u32.to_le_bytes());
    obj.extend(size(60 + text.len() + calls.len() * 10)?.to_le_bytes());
    obj.extend(size(symbols.len() + imports.len())?.to_le_bytes());
    obj.extend([0; 4]);
    write_section_name(&mut obj, ".text");
    obj.extend([0; 8]);
    obj.extend(size(text.len())?.to_le_bytes());
    obj.extend(60u32.to_le_bytes());
    obj.extend(
        if calls.is_empty() {
            0
        } else {
            size(60 + text.len())?
        }
        .to_le_bytes(),
    );
    obj.extend([0; 4]);
    obj.extend(relocations.to_le_bytes());
    obj.extend([0; 2]);
    obj.extend(
        (IMAGE_SCN_CNT_CODE | IMAGE_SCN_MEM_EXECUTE | IMAGE_SCN_MEM_READ | 0x0050_0000)
            .to_le_bytes(),
    );
    obj.extend(text);
    for (name, site) in calls {
        obj.extend((site + 1).to_le_bytes());
        obj.extend(imports[name].to_le_bytes());
        obj.extend(4u16.to_le_bytes()); // IMAGE_REL_AMD64_REL32
    }
    let mut strings = Vec::new();
    let mut names = Vec::new();
    for name in symbols.keys().chain(imports.keys().copied()) {
        let offset = symbols.get(name);
        if offset.is_some() {
            names.extend(name.as_bytes());
            names.push(0);
        }
        if name.len() <= 8 {
            write_section_name(&mut obj, name);
        } else {
            obj.extend([0; 4]);
            obj.extend(size(4 + strings.len())?.to_le_bytes());
            strings.extend(name.as_bytes());
            strings.push(0);
        }
        obj.extend(offset.copied().unwrap_or(0).to_le_bytes());
        obj.extend([u8::from(offset.is_some()), 0, 0x20, 0, 2, 0]);
    }
    obj.extend(size(4 + strings.len())?.to_le_bytes());
    obj.extend(strings);

    // Both linker members index the same object. The first uses big-endian
    // offsets; the second uses little-endian one-based member indices.
    let first_len = 4 + 4 * symbols.len() + names.len();
    let second_len = 12 + 2 * symbols.len() + names.len();
    let offset = size(8 + 2 * 60 + first_len.next_multiple_of(2) + second_len.next_multiple_of(2))?;
    let mut first = count.to_be_bytes().to_vec();
    let mut second = 1u32.to_le_bytes().to_vec();
    second.extend(offset.to_le_bytes());
    second.extend(count.to_le_bytes());
    for _ in symbols.keys() {
        first.extend(offset.to_be_bytes());
        second.extend(1u16.to_le_bytes());
    }
    first.extend(&names);
    second.extend(names);
    let mut out = Vec::new();
    write_ar_member(&mut out, "/", &first);
    write_ar_member(&mut out, "/", &second);
    write_ar_member(&mut out, "module.obj/", &obj);
    Ok(out)
}
