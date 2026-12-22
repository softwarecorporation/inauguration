fn main() {
    #[cfg(feature = "inuit")]
    {
        println!("cargo:rerun-if-env-changed=INUIT_LIB_DIR");
        let dir = std::env::var("INUIT_LIB_DIR")
            .expect("set INUIT_LIB_DIR to the directory containing libinuit_for_inauguration.a (see shared/inuit/README.md)");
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
