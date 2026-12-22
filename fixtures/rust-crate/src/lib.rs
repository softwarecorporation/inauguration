//! A crate of a few lines, for a program in `.in` to call through a C interface.

// Require a native library on both the first link and a cached build.
#[link(name = "z")]
extern "C" {
    fn zlibVersion() -> *const std::ffi::c_char;
}

/// Adds two whole numbers.
#[no_mangle]
pub extern "C" fn fixture_add(a: i64, b: i64) -> i64 {
    // SAFETY: zlibVersion takes no arguments and returns a static string.
    assert!(!unsafe { zlibVersion() }.is_null());
    a + b
}
