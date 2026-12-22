//! A crate of a few lines, for a program in `.in` to call through a C interface.

/// Adds two whole numbers.
#[no_mangle]
pub extern "C" fn fixture_add(a: i64, b: i64) -> i64 {
    a + b
}
