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
//! Only when the lowering has called the runtime is it read, and only the
//! functions that are called, and those that they call, are lowered into a
//! module. The functions of the runtime have names that the compiler keeps to
//! itself, so a function of a module keeps its own name, whatever it is.

pub(crate) const RUNTIME: &str = include_str!("soft_float.in");

/// A call that the lowering makes to a function of the runtime names the
/// function after this prefix.
const CALL: &str = "@float_call:";

/// The name that a function of the runtime has in a module. It begins with a
/// character that no name in the language can begin with, so it is never the
/// name of a function of the module.
const PRIVATE: &str = "@float_function:";

pub(crate) fn call(name: &str) -> String {
    format!("{CALL}{name}")
}

/// The function of the runtime that a call made by [`call`] names.
pub(crate) fn call_target(target: &str) -> Option<&str> {
    target.strip_prefix(CALL)
}

/// The name that the function `name` of the runtime has in a module.
pub(crate) fn private_name(name: &str) -> String {
    format!("{PRIVATE}{name}")
}

/// Whether a name is that of a function of the runtime in a module.
pub(crate) fn is_private(name: &str) -> bool {
    name.starts_with(PRIVATE)
}

/// The runtime as a module that the lowering can take functions from.
pub(crate) fn runtime() -> Result<crate::core_ir::UnifiedModule, String> {
    #[cfg(test)]
    READS.with(|reads| reads.set(reads.get() + 1));
    crate::in_lang_parse::parse_in_library_source(RUNTIME)
}

#[cfg(test)]
thread_local! {
    /// How many times the thread that runs a test has read the runtime.
    static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many times this thread has read the runtime.
#[cfg(test)]
pub(crate) fn reads() -> usize {
    READS.with(std::cell::Cell::get)
}
