#[cfg(feature = "inuit")]
fn required_host() -> std::path::PathBuf {
    use std::{env, path::PathBuf, process::Command};

    assert!(
        env::var_os("INUIT_LIB_DIR").is_none(),
        "INUIT_INAUGURATION=required refuses prebuilt archives; unset INUIT_LIB_DIR and put the repo-built `in` on PATH"
    );
    println!("cargo:rerun-if-env-changed=PATH");
    let compiler = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("in"))
        .find(|file| file.is_file())
        .expect("INUIT_INAUGURATION=required needs the repo-built `in` on PATH");
    println!("cargo:rerun-if-changed={}", compiler.display());
    let host = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../shared/inuit/host");
    for input in ["Cargo.toml", "Cargo.lock", "lib.rs"] {
        println!("cargo:rerun-if-changed={}", host.join(input).display());
    }

    // The pinned Inuit build rejects partial linkage. Run it in its own target
    // directory: the outer Cargo holds its target lock, and an unrelated
    // archive in INUIT_LIB_DIR has no verifiable connection to that build.
    let target = env::var("TARGET").unwrap();
    let dir = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("required-host");
    let status = Command::new(env::var_os("CARGO").unwrap())
        .args(["build", "--locked", "--release", "--manifest-path"])
        .arg(host.join("Cargo.toml"))
        .args(["--target", &target, "--target-dir"])
        .arg(&dir)
        .status()
        .expect("run Cargo for the required Inuit host");
    assert!(
        status.success(),
        "required Inuit host build failed: {status}"
    );
    dir.join(target).join("release")
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(inuit_required_host)");
    #[cfg(feature = "inuit")]
    {
        println!("cargo:rerun-if-env-changed=INUIT_LIB_DIR");
        println!("cargo:rerun-if-env-changed=INUIT_INAUGURATION");
        let dir = if std::env::var("INUIT_INAUGURATION").as_deref() == Ok("required") {
            let dir = required_host();
            println!("cargo:rustc-cfg=inuit_required_host");
            dir
        } else {
            std::path::PathBuf::from(std::env::var_os("INUIT_LIB_DIR")
                .expect("set INUIT_LIB_DIR to the directory containing libinuit_for_inauguration.a (see shared/inuit/README.md)"))
        };
        let dir = dir.display();
        println!("cargo:rerun-if-changed={dir}/libinuit_for_inauguration.a");
        println!("cargo:rustc-link-search=native={dir}");
        println!("cargo:rustc-link-lib=static=inuit_for_inauguration");
    }
    println!("cargo:rerun-if-changed=grammars/nim/src/parser.c");
    println!("cargo:rerun-if-changed=grammars/nim/src/tree_sitter/parser.h");
    cc::Build::new()
        .include("grammars/nim/src")
        .file("grammars/nim/src/parser.c")
        .compile("tree-sitter-nim");
    let manifest_dir =
        std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let schema = manifest_dir.join("../../shared/protocol/events.schema.json");
    if schema.exists() {
        println!("cargo:rerun-if-changed={}", schema.display());
    }
}
