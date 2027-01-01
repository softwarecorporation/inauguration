//! Minimal native symbol resolver for JIT code.
//! Falls back to dlsym when function not in module map.
//!
//! # Security
//! Dynamic lookups are restricted. The optional Inuit ABI requires trusted pointers.
//! `system` is deliberately excluded to prevent shell injection through JIT code.

use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

#[derive(Clone, Copy)]
struct NativePtr(*const u8);
// SAFETY: NativePtr wraps a function pointer that is read-only
// after initialization. Multiple threads can read it concurrently.
unsafe impl Send for NativePtr {}
// SAFETY: Same as Send — the pointer is immutable after cache insertion.
unsafe impl Sync for NativePtr {}

fn cache() -> &'static RwLock<HashMap<String, NativePtr>> {
    static C: OnceLock<RwLock<HashMap<String, NativePtr>>> = OnceLock::new();
    C.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Symbols that may be resolved via dlsym. Everything else is rejected to
/// prevent JIT-compiled code from calling arbitrary libc functions.
const DLSYM_ALLOWLIST: &[&str] = &[
    "exit",
    "abort",
    "puts",
    "putchar",
    "printf",
    "malloc",
    "free",
    "memset",
    "memcpy",
    "mmap",
    "bzero",
    "in_env_var",
    "in_env_has",
    "in_env_temp_dir",
    "in_env_current_dir",
    "in_env_set_var",
    "in_env_remove_var",
    "in_fs_read_to_string",
    "in_fs_exists",
    "in_fs_write",
    "in_fs_create_dir",
    "in_fs_remove_file",
    "in_str_contains",
    "in_str_starts_with",
    "in_str_ends_with",
    "in_str_concat",
    "in_json_stringify",
    "in_str_eq",
    "in_str_table_has",
    "in_str_table_get_int",
    "in_vec_join",
    "in_str_trim",
    "in_str_split_lines",
    "in_str_split_spaces",
    "in_str_tokenize_expr",
    "in_str_to_int",
    "in_str_is_int",
    "in_str_index_of",
    "in_str_slice",
    "in_int_to_string",
    "in_path_join",
    "in_path_dirname",
    "in_path_basename",
    "in_path_extname",
    "in_path_normalize",
];

pub fn resolve_native_fn(name: &str) -> Option<*const u8> {
    {
        let c = cache().read().unwrap();
        if let Some(np) = c.get(name) {
            return Some(np.0);
        }
    }

    // Only symbols on the explicit allowlist may be looked up dynamically.
    if !DLSYM_ALLOWLIST.contains(&name) {
        return None;
    }

    let ptr = dlsym_exact(name);
    if ptr.is_none() {
        // macOS C convention
        let u = format!("_{name}");
        if let Some(p) = dlsym_exact(&u) {
            cache()
                .write()
                .unwrap()
                .insert(name.to_string(), NativePtr(p));
            return Some(p);
        }
    }
    if let Some(p) = ptr {
        cache()
            .write()
            .unwrap()
            .insert(name.to_string(), NativePtr(p));
    }
    ptr
}

/// Pre-register selected libc symbols and linked runtime functions on init.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
pub fn bootstrap_jit_native() {
    // Only safe I/O and memory functions.
    // No shell-execution symbols.
    let mut c = cache().write().unwrap();
    for name in &[
        "exit", "puts", "putchar", "printf", "malloc", "free", "memset", "memcpy", "mmap", "bzero",
    ] {
        if let Some(ptr) = dlsym_exact(name) {
            c.insert(name.to_string(), NativePtr(ptr));
        }
    }
    // Pre-register in-cli stdlib wrappers so the JIT can call std::env and
    // std::fs helpers without external libc references.
    register_env_funcs(&mut c);
    register_fs_funcs(&mut c);
    register_str_funcs(&mut c);
    register_path_funcs(&mut c);
    register_vec_funcs(&mut c);
    register_misc_funcs(&mut c);
    register_clap_funcs(&mut c);
    #[cfg(feature = "inuit")]
    for &(_, symbol, pointer, _) in INUIT {
        c.insert(symbol.to_owned(), NativePtr(pointer));
    }
}

#[cfg(feature = "inuit")]
unsafe extern "C" {
    fn inuit_render(request: *const (), report: *mut ()) -> u32;
    fn inuit_export_scene(request: *const (), export: *mut ()) -> u32;
    fn inuit_paint(request: *const (), painted: *mut u32) -> u32;
    fn inuit_edit(request: *const (), report: *mut ()) -> u32;
    fn inuit_render_cached(request: *const (), report: *mut (), cache: *mut ()) -> u32;
    // The hosted interface, which draws into a picture and an element tree,
    // and the newer functions of the guest's.
    #[link_name = "inuit_host_render"]
    fn linked_inuit_host_render(request: *const (), report: *mut ()) -> u32;
    fn inuit_controls(request: *const (), export: *mut (), focused: u32) -> u32;
    fn inuit_key(request: *const (), report: *mut ()) -> u32;
}

/// Calls the hosted interface of Inuit with the request and the report the
/// caller lends, and gives the code of the report.
///
/// # Safety
///
/// `request` must point to a readable request of 216 bytes whose pointers are
/// valid for reads, and `report` to a writable report of 32 bytes apart from
/// it, as `inuit_host.h` asks.
#[cfg(feature = "inuit")]
pub unsafe fn inuit_host_render(request: *const (), report: *mut ()) -> u32 {
    // SAFETY: the caller upholds the conditions of the interface, and the
    // function keeps no pointer.
    unsafe { linked_inuit_host_render(request, report) }
}

// Surface name, C symbol, linked address and number of arguments, each an
// `Int` that holds a pointer or a number of 32 bits.
#[cfg(feature = "inuit")]
pub(super) const INUIT: &[(&str, &str, *const u8, usize)] = &[
    (
        "inuit-host-render",
        "inuit_host_render",
        linked_inuit_host_render as *const u8,
        2,
    ),
    (
        "inuit-controls",
        "inuit_controls",
        inuit_controls as *const u8,
        3,
    ),
    ("inuit-key", "inuit_key", inuit_key as *const u8, 2),
    ("inuit-render", "inuit_render", inuit_render as *const u8, 2),
    (
        "inuit-export-scene",
        "inuit_export_scene",
        inuit_export_scene as *const u8,
        2,
    ),
    ("inuit-paint", "inuit_paint", inuit_paint as *const u8, 2),
    ("inuit-edit", "inuit_edit", inuit_edit as *const u8, 2),
    (
        "inuit-render-cached",
        "inuit_render_cached",
        inuit_render_cached as *const u8,
        3,
    ),
];

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
fn register_env_funcs<S: std::hash::BuildHasher>(
    c: &mut std::collections::HashMap<String, NativePtr, S>,
) {
    c.insert(
        "in_env_var".to_string(),
        NativePtr(crate::native_stdlib::in_env_var as *const u8),
    );
    c.insert(
        "in_env_temp_dir".to_string(),
        NativePtr(crate::native_stdlib::in_env_temp_dir as *const u8),
    );
    c.insert(
        "in_env_current_dir".to_string(),
        NativePtr(crate::native_stdlib::in_env_current_dir as *const u8),
    );
    c.insert(
        "in_env_set_var".to_string(),
        NativePtr(crate::native_stdlib::in_env_set_var as *const u8),
    );
    c.insert(
        "in_env_remove_var".to_string(),
        NativePtr(crate::native_stdlib::in_env_remove_var as *const u8),
    );
    c.insert(
        "in_env_has".to_string(),
        NativePtr(crate::native_stdlib::in_env_has as *const u8),
    );
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
fn register_fs_funcs<S: std::hash::BuildHasher>(
    c: &mut std::collections::HashMap<String, NativePtr, S>,
) {
    c.insert(
        "in_fs_read_to_string".to_string(),
        NativePtr(crate::native_stdlib::in_fs_read_to_string as *const u8),
    );
    c.insert(
        "in_fs_exists".to_string(),
        NativePtr(crate::native_stdlib::in_fs_exists as *const u8),
    );
    c.insert(
        "in_fs_write".to_string(),
        NativePtr(crate::native_stdlib::in_fs_write as *const u8),
    );
    c.insert(
        "in_fs_create_dir".to_string(),
        NativePtr(crate::native_stdlib::in_fs_create_dir as *const u8),
    );
    c.insert(
        "in_fs_remove_file".to_string(),
        NativePtr(crate::native_stdlib::in_fs_remove_file as *const u8),
    );
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
fn register_str_funcs<S: std::hash::BuildHasher>(
    c: &mut std::collections::HashMap<String, NativePtr, S>,
) {
    c.insert(
        "in_str_contains".to_string(),
        NativePtr(crate::native_stdlib::in_str_contains as *const u8),
    );
    c.insert(
        "in_str_starts_with".to_string(),
        NativePtr(crate::native_stdlib::in_str_starts_with as *const u8),
    );
    c.insert(
        "in_str_ends_with".to_string(),
        NativePtr(crate::native_stdlib::in_str_ends_with as *const u8),
    );
    c.insert(
        "in_str_concat".to_string(),
        NativePtr(crate::native_stdlib::in_str_concat as *const u8),
    );
    c.insert(
        "in_str_eq".to_string(),
        NativePtr(crate::native_stdlib::in_str_eq as *const u8),
    );
    c.insert(
        "in_str_table_has".to_string(),
        NativePtr(crate::native_stdlib::in_str_table_has as *const u8),
    );
    c.insert(
        "in_str_table_get_int".to_string(),
        NativePtr(crate::native_stdlib::in_str_table_get_int as *const u8),
    );
    c.insert(
        "in_str_trim".to_string(),
        NativePtr(crate::native_stdlib::in_str_trim as *const u8),
    );
    c.insert(
        "in_str_split_lines".to_string(),
        NativePtr(crate::native_stdlib::in_str_split_lines as *const u8),
    );
    c.insert(
        "in_str_split_spaces".to_string(),
        NativePtr(crate::native_stdlib::in_str_split_spaces as *const u8),
    );
    c.insert(
        "in_str_tokenize_expr".to_string(),
        NativePtr(crate::native_stdlib::in_str_tokenize_expr as *const u8),
    );
    c.insert(
        "in_str_to_int".to_string(),
        NativePtr(crate::native_stdlib::in_str_to_int as *const u8),
    );
    c.insert(
        "in_str_is_int".to_string(),
        NativePtr(crate::native_stdlib::in_str_is_int as *const u8),
    );
    c.insert(
        "in_str_index_of".to_string(),
        NativePtr(crate::native_stdlib::in_str_index_of as *const u8),
    );
    c.insert(
        "in_str_slice".to_string(),
        NativePtr(crate::native_stdlib::in_str_slice as *const u8),
    );
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
fn register_path_funcs<S: std::hash::BuildHasher>(
    c: &mut std::collections::HashMap<String, NativePtr, S>,
) {
    c.insert(
        "in_path_join".to_string(),
        NativePtr(crate::native_stdlib::in_path_join as *const u8),
    );
    c.insert(
        "in_path_dirname".to_string(),
        NativePtr(crate::native_stdlib::in_path_dirname as *const u8),
    );
    c.insert(
        "in_path_basename".to_string(),
        NativePtr(crate::native_stdlib::in_path_basename as *const u8),
    );
    c.insert(
        "in_path_extname".to_string(),
        NativePtr(crate::native_stdlib::in_path_extname as *const u8),
    );
    c.insert(
        "in_path_normalize".to_string(),
        NativePtr(crate::native_stdlib::in_path_normalize as *const u8),
    );
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
fn register_vec_funcs<S: std::hash::BuildHasher>(
    c: &mut std::collections::HashMap<String, NativePtr, S>,
) {
    c.insert(
        "in_vec_extend".to_string(),
        NativePtr(crate::native_stdlib::in_vec_extend as *const u8),
    );
    c.insert(
        "in_vec_join".to_string(),
        NativePtr(crate::native_stdlib::in_vec_join as *const u8),
    );
    c.insert(
        "in_vec_alloc".into(),
        NativePtr(crate::native_stdlib::in_vec_alloc as *const u8),
    );
    c.insert(
        "in_vec_push".to_string(),
        NativePtr(crate::native_stdlib::in_vec_push as *const u8),
    );
    c.insert(
        "in_vec_push_words".to_string(),
        NativePtr(crate::native_stdlib::in_vec_push_words as *const u8),
    );
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
fn register_misc_funcs<S: std::hash::BuildHasher>(
    c: &mut std::collections::HashMap<String, NativePtr, S>,
) {
    c.insert(
        crate::package_runtime::STRING_INVOKE.into(),
        NativePtr(crate::native_stdlib::in_package_invoke_string as *const u8),
    );
    c.insert(
        crate::package_runtime::STRING_QUOTE.into(),
        NativePtr(crate::native_stdlib::in_json_stringify as *const u8),
    );
    c.insert(
        crate::package_runtime::STRING_CONCAT.into(),
        NativePtr(crate::native_stdlib::in_str_concat as *const u8),
    );
    c.insert(
        crate::package_runtime::INVOCATION_FAILED.into(),
        NativePtr(crate::package_runtime::invocation_failed as *const u8),
    );
    c.insert(
        crate::package_runtime::INVOCATION_ERROR.into(),
        NativePtr(crate::native_stdlib::in_package_invocation_error as *const u8),
    );
    c.insert(
        "in_process_run".to_string(),
        NativePtr(crate::native_stdlib::in_process_run as *const u8),
    );
    c.insert(
        "in_json_stringify".to_string(),
        NativePtr(crate::native_stdlib::in_json_stringify as *const u8),
    );
    c.insert(
        "in_print".to_string(),
        NativePtr(crate::native_stdlib::in_print as *const u8),
    );
    c.insert(
        "in_jit_print_bytes".to_string(),
        NativePtr(crate::native_stdlib::in_jit_print_bytes as *const u8),
    );
    c.insert(
        "in_print_int".to_string(),
        NativePtr(crate::native_stdlib::in_print_int as *const u8),
    );
    c.insert(
        "in_int_to_string".to_string(),
        NativePtr(crate::native_stdlib::in_int_to_string as *const u8),
    );
}

/// The JIT host functions behind the compiler's clap derive expansion.
fn register_clap_funcs<S: std::hash::BuildHasher>(
    c: &mut std::collections::HashMap<String, NativePtr, S>,
) {
    for (name, pointer) in [
        (
            "in_clap_exit",
            crate::native_stdlib::in_clap_exit as *const u8,
        ),
        (
            "in_clap_matches",
            crate::native_stdlib::in_clap_matches as *const u8,
        ),
        (
            "in_clap_value",
            crate::native_stdlib::in_clap_value as *const u8,
        ),
        (
            "in_clap_value_at",
            crate::native_stdlib::in_clap_value_at as *const u8,
        ),
        (
            "in_clap_values_into",
            crate::native_stdlib::in_clap_values_into as *const u8,
        ),
        (
            "in_clap_present",
            crate::native_stdlib::in_clap_present as *const u8,
        ),
        (
            "in_clap_count",
            crate::native_stdlib::in_clap_count as *const u8,
        ),
        (
            "in_clap_flag",
            crate::native_stdlib::in_clap_flag as *const u8,
        ),
        (
            "in_clap_enum_index",
            crate::native_stdlib::in_clap_enum_index as *const u8,
        ),
        (
            "in_clap_subcommand",
            crate::native_stdlib::in_clap_subcommand as *const u8,
        ),
        (
            "in_clap_sub_matches",
            crate::native_stdlib::in_clap_sub_matches as *const u8,
        ),
        (
            "in_clap_float_bits",
            crate::native_stdlib::in_clap_float_bits as *const u8,
        ),
        (
            "in_clap_float32_bits",
            crate::native_stdlib::in_clap_float32_bits as *const u8,
        ),
        (
            "in_clap_int",
            crate::native_stdlib::in_clap_int as *const u8,
        ),
    ] {
        c.insert(name.to_string(), NativePtr(pointer));
    }
}

fn dlsym_exact(name: &str) -> Option<*const u8> {
    let c_name = std::ffi::CString::new(name).ok()?;
    // SAFETY: dlsym returns a symbol pointer from the global symbol space
    // (RTLD_DEFAULT). It returns NULL if the symbol is not found. The
    // resulting pointer points to a function in a loaded library that
    // remains resident for the process lifetime. No aliasing concerns
    // because we only read the pointer value (never call through it
    // without the caller's explicit intent via resolve_native_fn).
    let ptr = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c_name.as_ptr()) };
    if ptr.is_null() {
        None
    } else {
        Some(ptr as *const u8)
    }
}

#[cfg(windows)]
fn dlsym_exact(_name: &str) -> Option<*const u8> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(not(windows))]
    fn test_resolve_native_fn_allowlist() {
        let ptr = resolve_native_fn("exit");
        assert!(ptr.is_some());
    }

    #[test]
    fn test_resolve_native_fn_disallowed() {
        let ptr = resolve_native_fn("system");
        assert!(ptr.is_none());
    }

    #[test]
    fn test_resolve_native_fn_cache() {
        cache().write().unwrap().insert(
            "fake_cached_func".to_string(),
            NativePtr(0x1234_usize as *const u8),
        );
        let ptr = resolve_native_fn("fake_cached_func");
        assert_eq!(ptr, Some(0x1234_usize as *const u8));
    }
}
