//! Floating point in software for a machine with no vector registers.
//!
//! The guest `x86_64-unknown-none` runs code in which every operation on a
//! float is a call into [`RUNTIME`], which is written in `.in` with whole
//! numbers only. A float is the 64 bits of its encoding held in an `Int`,
//! which is also how the x86_64 lowering carries a `Float` from one
//! operation to the next, so a call needs no move between kinds of register.
//! Results are the ones IEEE 754 rounds to, so a program gives the same
//! numbers as on a machine whose registers do the work.
//!
//! Only the runtime functions that a module calls, and those that they call,
//! are lowered into it.

pub(crate) const RUNTIME: &str = include_str!("soft_float.in");

const RUNTIME_PREFIX: &str = "in_soft_";

pub(crate) fn is_runtime_function(name: &str) -> bool {
    name.starts_with(RUNTIME_PREFIX)
}

/// The runtime as a module that the lowering can take functions from.
pub(crate) fn runtime() -> Result<crate::core_ir::UnifiedModule, String> {
    crate::in_lang_parse::parse_in_library_source(RUNTIME)
}
