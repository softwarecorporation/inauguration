use super::*;
use crate::core_ir::{Decl, Typ, UnifiedModule};
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use super::jit::resolve_jit_entry;
use super::util::artifact_stem;

fn temp_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "inauguration-owned-compile-{}-{}-{name}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn default_request(
    path: PathBuf,
    target: CompileTarget,
    entry: Option<&str>,
    out: Option<PathBuf>,
) -> OwnedCompileRequest {
    OwnedCompileRequest {
        path,
        module_id: "App".to_string(),
        parser: ParserCli::Auto,
        target,
        entry: entry.map(str::to_string),
        out,
        linkage: NativeLinkage::Executable,
        target_triple: None,
        jobs: 1,
        debug: false,
        profile: crate::emit_profile::EmitProfile::Default,
        emit: None,
        base: None,
    }
}

#[test]
fn rust_ordinary_compilation_selects_runtime_not_documentation_items() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("ordinary-source-mode.rs");
    let source = r#"
        #[cfg(any(test, doc, doctest))] mod missing;
        #[cfg(any(test, doc, doctest))] type Word = Missing;
        #[cfg(not(any(test, doc, doctest)))] type Word = u8;
        #[cfg(doc)] fn selected() -> Word { 7 }
        #[cfg(doctest)] fn selected() -> Word { 13 }
        #[cfg(not(any(doc, doctest)))] fn selected() -> Word { 42 }
        fn main() -> i64 { selected() as i64 }
    "#;
    fs::write(&path, source).unwrap();
    for target in [CompileTarget::Jit, CompileTarget::Native] {
        let out = temp_path("ordinary-source-mode-native");
        let report = compile_owned(&default_request(
            path.clone(),
            target,
            Some("main"),
            Some(out.clone()),
        ));
        assert!(
            report.success && report.degradations.is_empty(),
            "{report:?}"
        );
        if target == CompileTarget::Jit {
            assert_eq!(report.eval_result, Some(EvalValue::Int(42)));
        } else {
            assert_eq!(
                std::process::Command::new(&out).status().unwrap().code(),
                Some(42)
            );
            fs::remove_file(out).unwrap();
        }
    }
    fs::write(
        &path,
        "#[cfg(docsrs)]fn selected()->i64{7}#[cfg(not(docsrs))]fn selected()->i64{42}fn main()->i64{selected()}",
    )
    .unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    assert!(!report.success && !report.execution_started, "{report:?}");
    fs::remove_file(path).unwrap();
}

#[test]
fn rust_source_trait_bounds_require_exact_owned_implementations() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("source-trait-bounds.rs");
    for source in [
        "trait Mark{}struct Row{value:i64}impl Mark for Row{}fn choose<T:Mark>(row:T)->T{row}fn main()->i64{choose(Row{value:42}).value}",
        "trait Mark{}struct Row{value:i64}impl Mark for Row{}fn choose<T>(row:T)->T where T:Mark{row}fn main()->i64{choose::<Row>(Row{value:42}).value}",
        "trait Mark{}trait Other{}struct Row{value:i64}impl Mark for Row{}impl Other for Row{}fn choose<T:Mark+Other>(row:T)->T{row}fn main()->i64{choose(Row{value:42}).value}",
        "trait Mark{}struct Row{value:i64}impl Mark for Row{}fn choose(row:impl Mark)->i64{42}fn main()->i64{choose(Row{value:7})}",
        "trait Mark{}struct Row{value:i64}impl Mark for Row{}fn choose<T:Mark>(row:&T)->&T{row}fn main()->i64{let row=Row{value:42};choose(&row).value}",
        "trait Mark{}struct Row{value:i64}impl Mark for Row{}fn choose(row:&impl Mark)->i64{42}fn main()->i64{let row=Row{value:7};choose(&row)}",
        "trait Mark{}struct Row{value:i64}impl Mark for Row{}type Alias=Row;fn choose<T:Mark>(row:T)->T{row}fn main()->i64{choose::<Alias>(Row{value:42}).value}",
        "mod defs{pub trait Mark{}pub struct Row{pub value:i64}impl Mark for Row{}pub fn choose<T:Mark>(row:T)->T{row}}use defs::choose as select;fn main()->i64{select(defs::Row{value:42}).value}",
        "mod defs{pub trait Mark{}pub struct Row{pub value:i64}impl Mark for Row{}}use defs::Mark as Bound;fn choose<T:Bound>(row:T)->T{row}fn main()->i64{choose(defs::Row{value:42}).value}",
        "trait Make{fn make()->f32;}struct Row{value:i64}impl Make for Row{fn make()->f32{7.0}}fn choose<T:Make>(row:T)->T{row}fn main()->i64{choose(Row{value:42}).value}",
        "trait Read{fn read(&self)->f32;}struct Row{value:i64}impl Read for Row{fn read(&self)->f32{7.0}}fn choose<T:Read>(row:T)->T{row}fn main()->i64{choose(Row{value:42}).value}",
        "trait Write{fn write(&mut self,value:i64);}struct Row{value:i64}impl Write for Row{fn write(&mut self,value:i64){self.value=value;}}fn choose<T:Write>(row:T)->T{row}fn main()->i64{choose(Row{value:42}).value}",
        "trait Consume{fn consume(self)->i64;}struct Row{value:i64}impl Consume for Row{fn consume(mut self)->i64{self.value}}fn choose<T:Consume>(row:T)->T{row}fn main()->i64{choose(Row{value:42}).value}",
        "trait Read{fn read(self)->i64;}struct Row{value:i64}impl Read for Row{fn read(self)->i64{self.value}}impl Row{fn read(self)->i64{7}}fn choose<T:Read>(row:T)->i64{row.read()}fn main()->i64{choose(Row{value:42})}",
        "trait Read{fn read(self,left:i64,right:i64)->i64;}struct Row{value:i64}impl Read for Row{fn read(self,left:i64,right:i64)->i64{self.value+left*2-right}}fn choose<T:Read>(row:T)->i64{row.read(19,4)}fn main()->i64{choose(Row{value:8})}",
        "trait Read{fn read(self)->i64;}struct Row{value:i64}impl Read for Row{fn read(self)->i64{self.value}}impl Row{fn read(self)->i64{11}}fn choose<T:Read>(row:T,other:Row)->i64{row.read()+other.read()}fn main()->i64{choose(Row{value:31},Row{value:7})}",
        "trait Read{fn read(self)->i64;}struct Row{value:i64}struct Other{value:i64}impl Read for Row{fn read(self)->i64{self.value}}impl Read for Other{fn read(self)->i64{self.value}}fn choose<T:Read>(row:T)->i64{row.read()}fn main()->i64{choose(Row{value:19})+choose(Other{value:23})}",
        "trait Read{fn read(self)->i64;}struct Row{value:i64}impl Read for Row{fn read(self)->i64{self.value}}fn choose(row:impl Read)->i64{row.read()}fn main()->i64{choose(Row{value:42})}",
        "trait Read{fn read(self)->i64;}struct Row{value:i64}impl Read for Row{fn read(self)->i64{self.value}}fn choose<T:Read>(row:T)->i64 where T:Read{let selected=row;selected.read()}fn main()->i64{choose(Row{value:42})}",
        "mod defs{pub trait Read{fn read(self)->i64;}pub struct Row{pub value:i64}impl Read for Row{fn read(self)->i64{self.value}}pub fn choose<T:Read>(row:T)->i64{row.read()}}use defs::choose as select;fn main()->i64{select(defs::Row{value:42})}",
        "mod defs{pub trait Read{fn read(self)->i64;}pub struct Row{pub value:i64}impl Read for Row{fn read(self)->i64{self.value}}}use defs::Read as Bound;fn choose<T:Bound>(row:T)->i64{row.read()}fn main()->i64{choose(defs::Row{value:42})}",
        "trait Read{fn read(self)->i64;}struct Row{value:i64}struct Other;impl Read for Row{fn read(self)->i64{self.value}}impl Read for Other{fn read(self)->i64{i64::from_str_radix(\"2a\",16).unwrap()}}fn choose<T:Read>(row:T)->i64{row.read()}fn main()->i64{choose(Row{value:42})}",
        "trait Read{fn read(self,value:u8)->i64;}struct Row{value:i64}impl Read for Row{fn read(self,value:u8)->i64{self.value+value as i64}}fn choose<T:Read>(row:T)->i64{row.read(7)}fn main()->i64{choose(Row{value:35})}",
        "trait Read{fn read(self,value:bool)->bool;}struct Row{value:i64}impl Read for Row{fn read(self,value:bool)->bool{value}}fn choose<T:Read>(row:T)->i64{if row.read(true){42}else{7}}fn main()->i64{choose(Row{value:35})}",
        "trait Read{fn read(self,value:f32)->f32;}struct Row{value:i64}impl Read for Row{fn read(self,value:f32)->f32{self.value as f32+value}}fn choose<T:Read>(row:T)->i64{(row.read(4.0)*2.0) as i64}fn main()->i64{choose(Row{value:17})}",
        "trait Read{fn read(&self)->i64;}struct Row{value:i64}impl Read for Row{fn read(&self)->i64{self.value}}impl Row{fn read(&self)->i64{7}}fn choose<T:Read>(row:T)->i64{row.read()}fn main()->i64{choose(Row{value:42})}",
        "trait Read{fn read(&self)->i64;}struct Row{value:i64}impl Read for Row{fn read(&self)->i64{self.value}}impl Row{fn read(&self)->i64{7}}fn choose<T:Read>(row:&T)->i64{row.read()+row.read()}fn main()->i64{let row=Row{value:21};choose(&row)}",
        "trait Read{fn read(&self)->i64;}struct Row{value:i64}impl Read for Row{fn read(&self)->i64{self.value}}fn choose<T:Read>(row:T)->i64{row.read()+row.read()}fn main()->i64{choose(Row{value:21})}",
        "trait Read{fn read(&self,value:f32)->f32;}struct Row{value:i64}impl Read for Row{fn read(&self,value:f32)->f32{self.value as f32+value}}fn choose<T:Read>(row:&T)->i64{(row.read(4.0)*2.0) as i64}fn main()->i64{let row=Row{value:17};choose(&row)}",
        "trait Read{fn read(&self)->i64;}struct Row{left:i64,right:i64}impl Read for Row{fn read(&self)->i64{let mut total=self.left;for i in 0..2{total+=self.right;}total}}fn choose<T:Read>(row:&T)->i64{row.read()+row.read()}fn main()->i64{let row=Row{left:3,right:9};choose(&row)}",
        "trait Take{fn read(self)->i64;}trait Peek{fn read(&self)->i64;}struct Row{value:i64}impl Take for Row{fn read(self)->i64{self.value}}impl Peek for Row{fn read(&self)->i64{self.value+2}}fn take<T:Peek+Take>(row:T)->i64{row.read()}fn peek<T:Take+Peek>(row:&T)->i64{row.read()}fn main()->i64{let row=Row{value:21};take(Row{value:19})+peek(&row)}",
        "trait Take{fn read(self)->i64;}trait Peek{fn read(&self)->i64;}trait Other{fn read(&self)->i64;}struct Row{value:i64}impl Take for Row{fn read(self)->i64{self.value}}impl Peek for Row{fn read(&self)->i64{7}}impl Other for Row{fn read(&self)->i64{11}}fn choose<T:Peek+Other+Take>(row:T)->i64{row.read()}fn main()->i64{choose(Row{value:42})}",
        "trait Take{fn read(self)->i64;}trait Peek{fn read(&self)->Row;}struct Row{value:i64}impl Take for Row{fn read(self)->i64{self.value}}impl Peek for Row{fn read(&self)->Row{Row{value:7}}}fn choose<T:Peek+Take>(row:T)->i64{row.read()}fn main()->i64{choose(Row{value:42})}",
        "trait Take{fn read(self)->Row;}trait Peek{fn read(&self)->i64;}struct Row{value:i64}impl Take for Row{fn read(self)->Row{self}}impl Peek for Row{fn read(&self)->i64{self.value}}fn choose<T:Take+Peek>(row:&T)->i64{row.read()}fn main()->i64{let row=Row{value:42};choose(&row)}",
    ] {
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            let out = temp_path("source-trait-bounds-out");
            let report = compile_owned(&default_request(
                path.clone(),
                target,
                Some("main"),
                Some(out.clone()),
            ));
            assert!(
                report.success && report.degradations.is_empty(),
                "{source}: {report:?}"
            );
            assert!(report.external_invocations.is_empty());
            if target == CompileTarget::Jit {
                assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{source}");
            } else {
                assert_eq!(
                    std::process::Command::new(&out).status().unwrap().code(),
                    Some(42),
                    "{source}"
                );
                fs::remove_file(out).unwrap();
            }
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn rust_bounds_beyond_the_file_catalog_resolve_through_their_uses() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("deferred-trait-bounds.rs");
    // `Read` is imported from another crate, so no catalog of this source lists
    // the trait or its implementations. Each bound is proved where it is used.
    let implementation = "struct Row{value:i64}impl Read for Row{fn read(&self)->i64{self.value}}";
    // Like the compiler's own nested impls, this makes the file catalog incomplete.
    let nested = "fn unrelated(){struct Local;impl Local{fn helper(){}}}";
    for source in [
        format!("{nested}use other::Read;fn show(row:&impl Read)->i64{{row.read()}}{implementation}fn main()->i64{{let row=Row{{value:42}};show(&row)}}"),
        format!("use other::Read;fn show(row:&impl Read)->i64{{row.read()}}{implementation}fn main()->i64{{let row=Row{{value:42}};show(&row)}}"),
        format!("use other::Read;fn show<T:Read>(row:&T)->i64{{row.read()}}{implementation}fn main()->i64{{let row=Row{{value:42}};show(&row)}}"),
        // A bound that the body never uses is accepted without a check.
        "use other::Read;fn show<T:Read>(row:&T)->i64{42}struct Row{value:i64}fn main()->i64{let row=Row{value:42};show(&row)}".to_string(),
        // A bound on a trait of the standard library is proved the same way.
        "struct Row{value:i64}fn show<T:std::fmt::Debug>(row:&T)->i64{42}fn main()->i64{let row=Row{value:42};show(&row)}".to_string(),
        // A method call on a concrete receiver resolves through the same index,
        // here to an implementation in the same file.
        "trait Read{fn read(&self)->i64;}struct Row{value:i64}impl Read for Row{fn read(&self)->i64{self.value}}fn main()->i64{let row=Row{value:42};row.read()}".to_string(),
    ] {
        fs::write(&path, &source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        assert!(
            report.success && report.degradations.is_empty(),
            "{source}: {report:?}"
        );
        assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{source}");
    }
    for source in [
        // No implementation provides the method for the concrete type.
        format!("{nested}use other::Read;fn show(row:&impl Read)->i64{{row.read()}}struct Row{{value:i64}}fn main()->i64{{let row=Row{{value:42}};show(&row)}}"),
        "use other::Read;fn show(row:&impl Read)->i64{row.read()}struct Row{value:i64}fn main()->i64{let row=Row{value:42};show(&row)}".to_string(),
        // Two traits provide the method for the concrete type. Neither is picked.
        "use other::Read;use other::Peek;fn show(row:&impl Read)->i64{row.read()}struct Row{value:i64}impl Read for Row{fn read(&self)->i64{self.value}}impl Peek for Row{fn read(&self)->i64{7}}fn main()->i64{let row=Row{value:42};show(&row)}".to_string(),
        // A trait that no import and no catalog names stays refused.
        "fn show(row:&impl MissingTrait)->i64{row.read()}struct Row{value:i64}fn main()->i64{let row=Row{value:42};show(&row)}".to_string(),
    ] {
        fs::write(&path, &source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        assert!(!report.success, "{source}: {report:?}");
        let reason = report.error.unwrap_or_default();
        if !source.contains("MissingTrait") {
            assert!(
                reason.contains("`read`") && reason.contains("Row"),
                "{source}: {reason}"
            );
        }
    }
    fs::remove_file(&path).unwrap();
}

#[test]
fn rust_fieldless_matches_cover_only_active_unguarded_variants_of_one_enum() {
    check_rust_execution_cases(&[
        (
            true,
            "enum K{A=-7,B=9}use K::B as Last;fn score(k:K)->i64{match k{Last=>40,K::A=>2}}fn main()->i64{score(K::A)+score(Last)}",
        ),
        (
            true,
            "enum K{A,B,#[cfg(any())] C}fn main()->i64{let n=K::B;(match &n{#[cfg(any())] K::B=>3,K::A=>9,K::B if false=>5,K::B=>40})+2}",
        ),
        (
            false,
            "enum K{A,B}fn main()->i64{(match K::A{K::A=>40,K::B if true=>9})+2}",
        ),
        (
            false,
            "enum K{A,B}fn main()->i64{match K::A{K::A=>42,K::A=>7}}",
        ),
        (
            false,
            "enum K{A,B}enum Other{A,B}fn main()->i64{match K::A{K::A=>42,Other::B=>7}}",
        ),
        (
            false,
            "enum K{A=1,B=1}fn main()->i64{match K::B{K::A=>42,_=>7}}",
        ),
    ]);
}

#[test]
fn rust_nested_enum_constructors_preserve_payloads_and_both_tags() {
    for (pattern, value) in [
        ("E::U(op)", r#"E::U("two".to_string())"#),
        ("E::F(E2::V(op))", r#"E::F(E2::V("two".to_string()))"#),
    ] {
        for (input, scrutinee, argument) in [
            ("&E", "Some(item)", "&v"),
            ("Option<&E>", "item", "Some(&v)"),
        ] {
            let source = format!(
                "enum E2{{V(String),X}} enum E{{U(String),F(E2),Nil}}
                 fn read(s:&str)->i64{{39+s.len() as i64}}
                 fn project(item:{input})->i64{{
                     let Some({pattern})={scrutinee} else{{return 0;}};read(op)
                 }}
                 fn main()->i64{{let v={value};project({argument})}}"
            );
            check_rust_execution_cases(&[
                (true, &source),
                (false, &source.replace("s:&str", "s:String")),
            ]);
        }
    }
    check_rust_execution_cases(&[
        (
            true,
            "enum E2{V(String),X} enum E{U(String),F(E2),Nil}
                fn score(v:E)->i64{match v{E::F(E2::V(_))=>9,E::F(E2::X)=>40,E::Nil=>2,_=>7}}
                fn main()->i64{if score(E::F(E2::X))==40&&score(E::Nil)==2{42}else{0}}",
        ),
        (
            true,
            "type Word=bool; mod inner{type Word=i64;pub enum Key{N{n:Word},Empty}}
                enum E{F(inner::Key),Nil}
                fn main()->i64{let v=E::F(inner::Key::N{n:4294967338i64});
                    match v{E::F(inner::Key::N{n})=>if n>1000{n-4294967296i64}else{0},_=>0}}",
        ),
        (
            false,
            "enum Key{V(i64),X} enum Other{V(i64),X} enum E{F(Key),Nil}
                 fn main()->i64{match E::F(Other::V(42)){E::F(Key::V(n))=>n,_=>0}}",
        ),
        (
            false,
            "enum Key{V(i64),X} enum Other{V(i64),X} enum E{F(Key),Nil}
                 fn main()->i64{match E::F(Key::V(42)){E::F(Other::V(n))=>n,_=>0}}",
        ),
        (
            false,
            "enum Key{V(i64),X} enum E{F(Result<Key,i64>),Nil}
                 fn main()->i64{match E::F(Key::V(42)){E::Nil=>0,_=>42}}",
        ),
        (
            false,
            "enum Key{V(Result<i64,bool>),X} enum E{F(Key),Nil}
                 fn main()->i64{match E::F(Key::V(42)){E::Nil=>0,_=>42}}",
        ),
        (
            false,
            "enum Key{V(Missing),X} enum E{F(Key),Nil}
                 fn main()->i64{match E::Nil{E::Nil=>42,_=>0}}",
        ),
        (
            false,
            "enum Key{V(E),X} enum E{F(Key),Nil}
                 fn main()->i64{match E::Nil{E::Nil=>42,_=>0}}",
        ),
    ]);
}

#[test]
fn rust_match_alternatives_retry_guards_and_bind_the_matching_payload() {
    check_rust_execution_cases(&[
        (
            true,
            "fn main()->i64{let mut calls=0;let n=11i64;(match n{11|11 if {calls+=1;calls==2}=>40,_=>5})+calls}",
        ),
        (
            true,
            "enum E{L(i64,i64),R(i64,i64),End}fn read(e:E)->i64{match e{E::End=>5,E::L(x,_)|E::R(_,x)=>x}}fn main()->i64{read(E::L(13,7))+read(E::R(8,29))}",
        ),
        (
            false,
            "enum E{L(i64),R(u8)}fn main()->i64{match E::L(13){E::L(x)|E::R(x)=>42,_=>9}}",
        ),
        (
            false,
            "enum E{L(i64),R(i64),End}fn main()->i64{match E::R(42){E::L(x)|E::R(x) if x>7=>x,E::End=>9}}",
        ),
    ]);
}

#[test]
fn invalid_source_utf8_reports_the_byte_after_a_multibyte_prefix() {
    for name in ["bad.in", "bad.rs"] {
        let path = temp_path(name);
        fs::write(&path, b"// \xce\xbb\xe2\x82").unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Native,
            Some("main"),
            None,
        ));
        fs::remove_file(path).unwrap();
        assert!(!report.success && !report.execution_started);
        assert_eq!(report.reason_code.as_deref(), Some("frontend-read-failed"));
        assert_eq!(report.reason.as_deref(), Some("byte 5: invalid UTF-8"));
    }
}

#[test]
fn invalid_source_utf8_identifies_rust_file_and_import() {
    let dir = temp_path("rust-utf8");
    fs::create_dir(&dir).unwrap();
    let root = dir.join("main.rs");
    let child = dir.join("child.rs");
    fs::write(&root, "mod child; fn main(){child::run();}").unwrap();
    fs::write(&child, b"// \xce\xbb\xff").unwrap();
    for (path, context) in [(&child, "read"), (&root, "read Rust module")] {
        let error = crate::compiler::rust_front::parse_rust_file(path).unwrap_err();
        assert_eq!(
            error,
            format!("{context} {}: byte 5: invalid UTF-8", child.display())
        );
    }
    fs::write(&child, "// λ界\npub fn run(){}").unwrap();
    for path in [&child, &root] {
        crate::compiler::rust_front::parse_rust_file(path).unwrap();
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn invalid_source_utf8_identifies_in_import() {
    let dir = temp_path("in-utf8");
    fs::create_dir(&dir).unwrap();
    let root = dir.join("main.in");
    let child = dir.join("child.in");
    fs::write(
        &root,
        "import \"child.in\";\nfn main() -> Int { return answer(); }",
    )
    .unwrap();
    fs::write(&child, b"// \xce\xbb\xff").unwrap();
    let error = crate::in_lang_parse::parse_in_file(&root).unwrap_err();
    assert_eq!(error, format!("{}: byte 5: invalid UTF-8", child.display()));
    fs::write(&child, "// λ界\nfn answer() -> Int { return 42; }").unwrap();
    crate::in_lang_parse::parse_in_file(&root).unwrap();
    fs::remove_dir_all(dir).unwrap();
}

fn check_rust_refusal(source: &str, diagnostic: &str, declaration: bool) {
    let path = temp_path("refusal.rs");
    fs::write(&path, source).unwrap();
    for target in [CompileTarget::Jit, CompileTarget::Native] {
        let out = temp_path("refusal-native");
        let report = compile_owned(&default_request(
            path.clone(),
            target,
            Some("main"),
            Some(out.clone()),
        ));
        let code = if declaration {
            "frontend-parse-failed"
        } else if target == CompileTarget::Jit {
            "jit-failed"
        } else {
            "native-lowering-failed"
        };
        assert!(
            !report.success && !report.execution_started && !out.exists(),
            "{source}: {report:?}"
        );
        assert_eq!(
            report.reason_code.as_deref(),
            Some(code),
            "{source}: {report:?}"
        );
        assert!(
            report
                .reason
                .as_deref()
                .is_some_and(|s| s.contains(diagnostic)),
            "{source}: {report:?}"
        );
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn rust_clone_declaration_valid_receivers_and_results() {
    check_rust_execution_cases(&[
        (
            true,
            "enum E{A} impl Clone for E{fn clone(self: &Self)->E{E::A}} fn main()->i64{42}",
        ),
        (
            true,
            "enum E{A} type Alias=E; impl Clone for E{fn clone(&self)->Alias{E::A}} fn main()->i64{42}",
        ),
        (
            true,
            "enum E{A} impl Clone for E{fn clone<'a>(&'a self)->Self{E::A}} fn main()->i64{42}",
        ),
    ]);
}

#[test]
fn rust_clone_declaration_bool_result() {
    check_rust_refusal(
        "enum E{A} impl Clone for E{fn clone(&self)->bool{true}} fn main(){}",
        "invalid standard Clone signature",
        true,
    );
}

#[test]
fn rust_clone_declaration_unit_result() {
    check_rust_refusal(
        "enum E{A} impl Clone for E{fn clone(&self)->(){}} fn main(){}",
        "invalid standard Clone signature",
        true,
    );
}

#[test]
fn rust_clone_declaration_typed_mutable_receiver() {
    check_rust_refusal(
        "enum E{A} impl Clone for E{fn clone(self: &mut Self)->Self{E::A}} fn main(){}",
        "invalid standard Clone signature",
        true,
    );
}

#[test]
fn rust_clone_declaration_missing_member() {
    check_rust_refusal(
        "enum E{A} impl Clone for E{} fn main(){}",
        "standard Clone requires a clone method",
        true,
    );
}

#[test]
fn rust_nested_declaration_unsafe_copy() {
    check_rust_refusal(
        "mod child { #[derive(Clone)] enum E{A} unsafe impl Copy for E{} } fn main(){}",
        "unsafe impl of safe standard trait `Copy`",
        true,
    );
}

#[test]
fn rust_nested_declaration_invalid_clone() {
    check_rust_refusal(
        "mod child { enum E{A} impl Clone for E{unsafe fn clone(&self)->Self{E::A}} } fn main(){}",
        "invalid standard Clone signature",
        true,
    );
}

#[test]
fn rust_nested_declaration_imports_and_shadowing() {
    check_rust_execution_cases(&[
        (
            true,
            "mod child { trait Clone {} enum E{A} impl Clone for E{} } fn main()->i64{42}",
        ),
        (
            true,
            "mod child { trait Copy {} enum E{A} impl Copy for E{} } fn main()->i64{42}",
        ),
        (
            true,
            "mod child { #[derive(Clone)] enum E{A} impl Copy for E{} } fn main()->i64{42}",
        ),
    ]);
    // Control: explicit trait aliases were already resolved before plain prelude names.
    check_rust_refusal(
        "mod child { use core::marker::Copy as Duplicate; #[derive(Clone)] enum E{A} unsafe impl Duplicate for E{} } fn main(){}",
        "unsafe impl of safe standard trait `Copy`",
        true,
    );
}

#[test]
fn rust_copy_cfg_unrelated_primitive_import() {
    crate::compiler::rust_front::parse_rust_source("extern crate self as r#core; mod unrelated { pub mod primitive { pub struct T; } } use unrelated::primitive::T; pub fn f() { let _ = T; }").unwrap();
}

#[test]
fn rust_copy_cfg_inactive_primitive_import() {
    crate::compiler::rust_front::parse_rust_source(
        "extern crate self as core; #[cfg(any())] use core::primitive::u8; pub fn probe() {}",
    )
    .unwrap();
}

#[test]
fn rust_copy_cfg_shadowed_primitive_import() {
    crate::compiler::rust_front::parse_rust_source("extern crate self as core; mod m { mod core { pub mod primitive { pub struct T; } } use core::primitive::T; }").unwrap();
}

#[test]
fn rust_copy_cfg_raw_standard_crate() {
    crate::compiler::rust_front::parse_rust_source(
        "extern crate r#core; #[derive(Clone)] struct S; impl core::marker::Copy for S {}",
    )
    .unwrap();
}

#[test]
fn rust_copy_cfg_raw_standard_clone_alias() {
    check_rust_refusal(
        "extern crate r#core as c; struct S; impl c::clone::Clone for S { fn clone(&self) -> bool { false } }",
        "invalid standard Clone signature",
        true,
    );
}

#[test]
fn rust_copy_cfg_raw_extern() {
    crate::compiler::rust_front::parse_rust_source("extern crate self as r#core; pub mod clone { pub trait Clone { fn clone(&self)->bool; } } struct S; impl ::r#core::clone::Clone for S { fn clone(&self)->bool { false } }").unwrap();
}

#[test]
fn rust_copy_cfg_plain_extern() {
    crate::compiler::rust_front::parse_rust_source("extern crate self as core; pub mod clone { pub trait Clone { fn clone(&self)->bool; } } struct S; impl ::core::clone::Clone for S { fn clone(&self)->bool { false } }").unwrap();
}

#[test]
fn rust_copy_cfg_raw_extern_copy() {
    crate::compiler::rust_front::parse_rust_source("extern crate self as r#core; pub mod marker { pub trait Copy {} } struct S; impl ::core::marker::Copy for S {}").unwrap();
}

#[test]
fn rust_copy_cfg_block() {
    crate::compiler::rust_front::parse_rust_source("struct S; impl Copy for S {} fn f() { #[cfg(not(flag))] { impl Clone for S { fn clone(&self)->Self { S } } } }").unwrap();
}

#[test]
fn rust_copy_cfg_local() {
    crate::compiler::rust_front::parse_rust_source("struct S; impl Copy for S {} fn f() { #[cfg(not(flag))] let _ = { impl Clone for S { fn clone(&self)->Self { S } } }; }").unwrap();
}

#[test]
fn rust_copy_cfg_method() {
    crate::compiler::rust_front::parse_rust_source("struct S; impl Copy for S {} impl S { #[cfg(not(flag))] fn f() { impl Clone for S { fn clone(&self)->Self { S } } } }").unwrap();
}

#[test]
fn rust_copy_cfg_default_method() {
    crate::compiler::rust_front::parse_rust_source("struct S; impl Copy for S {} trait A { #[cfg(not(flag))] fn f() { impl Clone for S { fn clone(&self)->Self { S } } } }").unwrap();
}

#[test]
fn rust_copy_cfg_arm() {
    crate::compiler::rust_front::parse_rust_source("struct S; impl Copy for S {} fn f(){match true { #[cfg(not(flag))] true=>{impl Clone for S{fn clone(&self)->Self{S}}} _=>{} }}").unwrap();
}

#[test]
fn rust_copy_cfg_inactive_block() {
    check_rust_refusal(
        "struct S; impl Copy for S {} #[cfg(not(flag))] fn f() { #[cfg(any())] { impl Clone for S { fn clone(&self)->Self { S } } } }",
        "standard Copy requires Clone",
        true,
    );
}

#[test]
fn rust_copy_cfg_inactive_method() {
    check_rust_refusal(
        "struct S; impl Copy for S {} #[cfg(not(flag))] impl S { #[cfg(any())] fn f() { impl Clone for S { fn clone(&self)->Self { S } } } }",
        "standard Copy requires Clone",
        true,
    );
}

#[test]
fn rust_copy_cfg_inactive_local() {
    check_rust_refusal(
        "struct S; impl Copy for S {} #[cfg(not(flag))] fn f() { #[cfg(any())] let _ = { impl Clone for S { fn clone(&self)->Self { S } } }; }",
        "standard Copy requires Clone",
        true,
    );
}

#[test]
fn rust_copy_cfg_inactive_default_method() {
    check_rust_refusal(
        "struct S; impl Copy for S {} #[cfg(not(flag))] trait A { #[cfg(any())] fn f() { impl Clone for S { fn clone(&self)->Self { S } } } }",
        "standard Copy requires Clone",
        true,
    );
}

#[test]
fn rust_copy_cfg_inactive_arm() {
    check_rust_refusal(
        "struct S; impl Copy for S {} #[cfg(not(flag))] fn f(){match true { #[cfg(any())] true=>{impl Clone for S{fn clone(&self)->Self{S}}} _=>{} }}",
        "standard Copy requires Clone",
        true,
    );
}

#[test]
fn rust_copy_cfg_unrelated_owner() {
    check_rust_refusal(
        "struct S; struct Other; impl Copy for S {} #[cfg(not(flag))] impl Clone for Other { fn clone(&self)->Self { Other } }",
        "standard Copy requires Clone",
        true,
    );
}

#[test]
fn rust_copy_cfg_nested_parameters() {
    crate::compiler::rust_front::parse_rust_source("#[derive(Clone)] struct Inner<T>(T); impl<T:Copy> Copy for Inner<((T,T),T)>{} #[derive(Clone)] struct Outer(Inner<((i64,i64),i64)>); impl Copy for Outer{} fn main(){}").unwrap();
    check_rust_refusal(
        "#[derive(Clone)] struct Inner<T>(T); impl<T:Copy> Copy for Inner<((T,T),T)>{} #[derive(Clone)] struct Outer(Inner<((i64,i64),u8)>); impl Copy for Outer{} fn main(){}",
        "standard Copy requires Copy fields",
        true,
    );
}

#[test]
fn rust_copy_last_conditional() {
    for source in [
        "struct S; #[cfg(flag)] impl Clone for S{fn clone(&self)->Self{S}} #[cfg(not(flag))] impl Clone for S{fn clone(&self)->Self{S}} impl Copy for S{} fn main(){}",
        "struct S; impl Copy for S{} #[cfg(flag)] mod a{impl Clone for crate::S{fn clone(&self)->Self{crate::S}}} #[cfg(not(flag))] fn f(){impl Clone for S{fn clone(&self)->Self{S}}} fn main(){}",
        "struct S; impl Copy for S{} #[cfg(not(flag))] mod a{impl Clone for super::S{fn clone(&self)->Self{super::S}}} fn main(){}",
        "struct S; impl Copy for S{} #[cfg(not(flag))] fn f(){impl Clone for S{fn clone(&self)->Self{S}}} fn main(){}",
    ] {
        crate::compiler::rust_front::parse_rust_source(source).unwrap();
    }
}

#[test]
fn rust_copy_last_inactive() {
    check_rust_refusal(
        "struct S; #[cfg(any())] impl Clone for S{fn clone(&self)->Self{S}} impl Copy for S{} fn main(){}",
        "standard Copy requires Clone",
        true,
    );
    check_rust_refusal(
        "struct S; impl Copy for S{} #[cfg(flag)] fn f(){#[cfg(any())] impl Clone for S{fn clone(&self)->Self{S}}} fn main(){}",
        "standard Copy requires Clone",
        true,
    );
}

#[test]
fn rust_copy_last_raw_trait() {
    crate::compiler::rust_front::parse_rust_source(
        "struct S; impl r#Clone for S{fn clone(&self)->Self{S}} impl Copy for S{} fn main(){}",
    )
    .unwrap();
    check_rust_refusal(
        "use core::clone::r#Clone as r#Dup; struct S; impl Dup for S{fn clone(&self)->bool{false}} fn main(){}",
        "invalid standard Clone signature",
        true,
    );
    check_rust_refusal(
        "struct S; impl core::marker::r#Copy for S{} fn main(){}",
        "standard Copy requires Clone",
        true,
    );
}

#[test]
fn rust_copy_last_raw_shadow() {
    check_rust_refusal(
        "struct S; trait r#Clone{fn clone(&self)->Self;} impl r#Clone for S{fn clone(&self)->Self{S}} impl Copy for S{} fn main(){}",
        "standard Copy requires Clone",
        true,
    );
    check_rust_refusal(
        "struct S; impl Copy for S{} mod local{pub trait r#Clone{fn clone(&self)->Self;}} fn main(){use crate::local::*; impl Clone for S{fn clone(&self)->Self{S}}}",
        "standard Copy requires Clone",
        true,
    );
}

#[test]
fn rust_copy_last_repeated_parameter() {
    crate::compiler::rust_front::parse_rust_source(
        "#[derive(Clone)] struct Inner<T>(T); impl<T:Copy> Copy for Inner<(T,T)>{} #[derive(Clone)] struct Outer(Inner<(i64,i64)>); impl Copy for Outer{} fn main(){}",
    ).unwrap();
    check_rust_refusal(
        "#[derive(Clone)] struct Inner<T>(T); impl<T:Copy> Copy for Inner<(T,T)>{} #[derive(Clone)] struct Outer(Inner<(i64,u8)>); impl Copy for Outer{} fn main(){}",
        "standard Copy requires Copy fields",
        true,
    );
}

#[test]
fn rust_copy_uncertain_lifetime() {
    crate::compiler::rust_front::parse_rust_source(
        "struct Inner<T>(T); impl<'a> Clone for Inner<&'a i64>{fn clone(&self)->Self{loop{}}} impl Copy for Inner<&i64>{} fn main(){}",
    ).unwrap();
}

#[test]
fn rust_copy_uncertain_fixed_lifetime() {
    check_rust_refusal(
        "struct Inner<T>(T); impl Clone for Inner<&'static i64>{fn clone(&self)->Self{loop{}}} impl Copy for Inner<&i64>{} fn main(){}",
        "standard Copy requires Clone",
        true,
    );
}

#[test]
fn rust_copy_uncertain_empty_glob() {
    crate::compiler::rust_front::parse_rust_source(
        "use ::std::clone::Clone; mod empty{} struct S; impl Copy for S{} fn main(){use crate::empty::*; impl Clone for S{fn clone(&self)->Self{S}}}",
    ).unwrap();
    for source in [
        "struct S; impl Copy for S{} fn main(){use core::clone::*; impl Clone for S{fn clone(&self)->Self{S}}}",
        "mod names{pub use core::clone::Clone as Dup;} struct S; impl Copy for S{} impl names::Dup for S{fn clone(&self)->Self{S}} fn main(){}",
        "struct S; impl Copy for S{} impl std::prelude::v1::Clone for S{fn clone(&self)->Self{S}} fn main(){}",
    ] {
        crate::compiler::rust_front::parse_rust_source(source).unwrap();
    }
    check_rust_refusal(
        "use ::std::clone::Clone; mod empty{} struct S; fn main(){use crate::empty::*; impl Clone for S{fn clone(&self)->bool{true}}}",
        "invalid standard Clone signature",
        true,
    );
}

#[test]
fn rust_copy_uncertain_shadow_glob() {
    check_rust_refusal(
        "use ::std::clone::Clone; mod local{pub trait Clone{fn clone(&self)->Self;}} struct S; impl Copy for S{} fn main(){use crate::local::*; impl Clone for S{fn clone(&self)->Self{S}}}",
        "standard Copy requires Clone",
        true,
    );
}

#[test]
fn rust_copy_uncertain_generic_pattern() {
    crate::compiler::rust_front::parse_rust_source(
        "#[derive(Clone)] struct Inner<T>(T); impl<T> Copy for Inner<&T>{} #[derive(Clone)] struct Outer(Inner<&'static i64>); impl Copy for Outer{} fn main(){}",
    ).unwrap();
    check_rust_refusal(
        "#[derive(Clone)] struct Inner<T>(T); impl<T> Copy for Inner<&T>{} #[derive(Clone)] struct Outer(Inner<i64>); impl Copy for Outer{} fn main(){}",
        "standard Copy requires Copy fields",
        true,
    );
}

#[test]
fn rust_copy_lexical_nearest_trait() {
    crate::compiler::rust_front::parse_rust_source(
        "use std::clone::Clone; enum E { A } fn main() { trait Clone {} impl Clone for E {} }",
    )
    .unwrap();
}

#[test]
fn rust_copy_lexical_shadow_is_not_evidence() {
    check_rust_execution_cases(&[(
        true,
        "enum E{A} impl Copy for E{} fn main()->i64{use core::clone::Clone as Dup; impl Dup for E{fn clone(&self)->Self{E::A}} 42}",
    )]);
    check_rust_refusal(
        "use std::clone::Clone; enum E{A} impl Copy for E{} fn main(){trait Clone{fn clone(&self)->Self;} impl Clone for E{fn clone(&self)->Self{E::A}}}",
        "standard Copy requires Clone",
        true,
    );
}

#[test]
fn rust_copy_lexical_nested_module() {
    crate::compiler::rust_front::parse_rust_source(
        "enum E { A } impl Copy for E {} fn main() { mod nested { impl Clone for crate::E { fn clone(&self) -> Self { Self::A } } } }",
    ).unwrap();
}

#[test]
fn rust_copy_lexical_nested_invalid_member() {
    check_rust_refusal(
        "enum E{A} fn main(){mod nested{impl Clone for crate::E{fn clone(&self)->bool{true}}}}",
        "invalid standard Clone signature",
        true,
    );
}

#[test]
fn rust_copy_lexical_local_owner() {
    check_rust_execution_cases(&[(
        true,
        "fn main()->i64{#[derive(Clone)] struct S; impl Copy for S{} 42}",
    )]);
    check_rust_refusal(
        "fn main(){struct S; impl Copy for S{}}",
        "standard Copy requires Clone",
        true,
    );
    check_rust_refusal(
        "#[derive(Clone)] struct S; fn main(){struct S; impl Copy for S{}}",
        "standard Copy requires Clone",
        true,
    );
}

#[test]
fn rust_copy_lexical_applied_field() {
    check_rust_execution_cases(&[
        (
            true,
            "#[derive(Clone,Copy)] struct Inner<T>(T); #[derive(Clone)] struct Outer(Inner<i64>); impl Copy for Outer{} fn main()->i64{42}",
        ),
        (
            true,
            "#[derive(Clone)] struct Inner<T>(T); impl Copy for Inner<i64>{} #[derive(Clone)] struct Outer(Inner<i64>); impl Copy for Outer{} fn main()->i64{42}",
        ),
    ]);
    check_rust_refusal(
        "#[derive(Clone)] struct Inner<T>(T); #[derive(Clone)] struct Outer(Inner<i64>); impl Copy for Outer{} fn main(){}",
        "standard Copy requires Copy fields",
        true,
    );
    check_rust_refusal(
        "#[derive(Clone)] struct Inner<T>(T); impl Copy for Inner<u8>{} #[derive(Clone)] struct Outer(Inner<i64>); impl Copy for Outer{} fn main(){}",
        "standard Copy requires Copy fields",
        true,
    );
    check_rust_refusal(
        "#[derive(Clone,Copy)] struct Inner<T>(T); #[derive(Clone)] struct Outer(Inner<String>); impl Copy for Outer{} fn main(){}",
        "standard Copy requires Copy fields",
        true,
    );
}

#[test]
fn rust_copy_scope_block_clone() {
    crate::compiler::rust_front::parse_rust_source(
        "enum E { A } impl Copy for E {} fn main() { impl Clone for E { fn clone(&self) -> Self { E::A } } }",
    ).unwrap();
    check_rust_refusal(
        "enum E{A} impl Copy for E{} fn main(){trait Clone{} impl Clone for E{}}",
        "standard Copy requires Clone",
        true,
    );
}

#[test]
fn rust_copy_scope_block_invalid_member() {
    check_rust_execution_cases(&[(
        true,
        "enum E{A} fn main()->i64{#[cfg(any())] impl Clone for E{} 42}",
    )]);
    check_rust_refusal(
        "enum E{A} fn main(){impl Clone for E{fn clone(&self)->bool{false}}}",
        "invalid standard Clone signature",
        true,
    );
}

#[test]
fn rust_copy_scope_struct_clone() {
    check_rust_execution_cases(&[(
        true,
        "#[derive(Clone)] struct S; impl Copy for S{} fn main()->i64{42}",
    )]);
    check_rust_refusal(
        "struct S; impl Copy for S{} fn main(){}",
        "standard Copy requires Clone",
        true,
    );
}

#[test]
fn rust_copy_scope_union_clone() {
    check_rust_execution_cases(&[(
        true,
        "#[derive(Clone)] union U{n:i64} impl Copy for U{} fn main()->i64{42}",
    )]);
    check_rust_refusal(
        "union U{n:i64} impl Copy for U{} fn main(){}",
        "standard Copy requires Clone",
        true,
    );
}

#[test]
fn rust_copy_scope_struct_fields() {
    check_rust_execution_cases(&[(
        true,
        "#[derive(Clone)] struct S(i64); impl Copy for S{} fn main()->i64{42}",
    )]);
    check_rust_refusal(
        "#[derive(Clone)] struct S(String); impl Copy for S{} fn main(){}",
        "standard Copy requires Copy fields",
        true,
    );
}

#[test]
fn rust_copy_scope_array_element() {
    check_rust_execution_cases(&[(
        true,
        "#[derive(Clone)] enum E{A([i64;1])} impl Copy for E{} fn main()->i64{42}",
    )]);
    check_rust_refusal(
        "#[derive(Clone)] enum E{A([String;1])} impl Copy for E{} fn main(){}",
        "standard Copy requires Copy fields",
        true,
    );
}

#[test]
fn rust_copy_scope_named_field() {
    check_rust_execution_cases(&[
        (
            true,
            "#[derive(Clone,Copy)] enum Inner{A} #[derive(Clone)] enum E{A(Inner)} impl Copy for E{} fn main()->i64{42}",
        ),
        (
            true,
            "#[derive(Clone)] enum Inner{A} #[derive(Clone)] enum E{A(Inner)} impl Copy for E{} impl Copy for Inner{} fn main()->i64{42}",
        ),
    ]);
    check_rust_refusal(
        "#[derive(Clone)] enum Inner{A} #[derive(Clone)] enum E{A(Inner)} impl Copy for E{} fn main(){}",
        "standard Copy requires Copy fields",
        true,
    );
}

#[test]
fn rust_copy_scope_disabled_derive() {
    check_rust_execution_cases(&[(
        true,
        "#[cfg_attr(all(),derive(Clone))] enum E{A} impl Copy for E{} fn main()->i64{42}",
    )]);
    check_rust_refusal(
        "#[cfg_attr(any(),derive(Clone))] enum E{A} impl Copy for E{} fn main(){}",
        "standard Copy requires Clone",
        true,
    );
}

#[test]
fn rust_copy_scope_unrelated_attribute() {
    check_rust_execution_cases(&[(
        true,
        "#[cfg_attr(all(),allow(dead_code),derive(Clone))] enum E{A} impl Copy for E{} fn main()->i64{42}",
    )]);
    check_rust_refusal(
        "#[cfg_attr(all(),allow(dead_code))] enum E{A} impl Copy for E{} fn main(){}",
        "standard Copy requires Clone",
        true,
    );
}

#[test]
fn rust_copy_declaration_missing_clone() {
    check_rust_execution_cases(&[
        (
            true,
            "enum E{A} impl Copy for E{} impl Clone for E{fn clone(&self)->Self{E::A}} fn main()->i64{42}",
        ),
        (
            true,
            "enum E{A} impl Copy for E{} mod child{impl Clone for super::E{fn clone(&self)->Self{super::E::A}}} fn main()->i64{42}",
        ),
    ]);
    check_rust_refusal(
        "enum E{A} impl Copy for E{} fn main(){}",
        "standard Copy requires Clone",
        true,
    );
    check_rust_refusal(
        "enum E{A} impl Copy for E{} mod child{#[derive(Clone)] enum E{A}} fn main(){}",
        "standard Copy requires Clone",
        true,
    );
}

#[test]
fn rust_copy_declaration_non_copy_field() {
    check_rust_execution_cases(&[(
        true,
        "#[derive(Clone)] enum E{A(i64)} impl Copy for E{} fn main()->i64{42}",
    )]);
    check_rust_refusal(
        "#[derive(Clone)] enum E{A(String)} impl Copy for E{} fn main(){}",
        "standard Copy requires Copy fields",
        true,
    );
}

#[test]
fn rust_invalid_standard_impls_fail_without_a_copy_use() {
    check_rust_execution_cases(&[(
        true,
        "#[derive(Clone)] enum Flag{On} impl Copy for Flag{} fn main()->i64{let _=Flag::On;42}",
    )]);
    check_rust_refusal(
        "#[derive(Clone)] enum Flag{On} unsafe impl Copy for Flag{} fn main(){let _=Flag::On;}",
        "unsafe impl of safe standard trait `Copy`",
        true,
    );
    check_rust_refusal(
        "enum Flag{On} impl Clone for Flag{unsafe fn clone(&self)->Self{Flag::On}} fn main(){let _=Flag::On;}",
        "invalid standard Clone signature",
        true,
    );
}

#[cfg(target_arch = "x86_64")]
fn generic_record_programs() -> [(String, String, String); 2] {
    [
        ("struct Pair<T>{a:T,b:T}", "Pair<i64>"),
        ("struct Pair<const N:usize>{a:i64,b:i64}", "Pair<2>"),
    ]
    .map(|(declaration, result)| {
        let trace = |fields: &str| {
            format!(
                r#"{declaration}
                static mut TRACE:i64=0;
                fn record(n:i64)->i64 {{ unsafe {{ TRACE=TRACE*10+n; }} n }}
                fn make()->{result} {{ Pair {{ {fields} }} }}
                fn main()->i64 {{ make(); unsafe {{ TRACE }} }}"#
            )
        };
        let read_back = format!(
            "{declaration} fn make()->{result} {{ Pair {{ b:2, a:4 }} }}
             fn main()->i64 {{ let pair = make(); pair.a*10 + pair.b }}"
        );
        (
            trace("b:record(4),a:record(2)"),
            trace("a:record(2),b:record(4)"),
            read_back,
        )
    })
}

#[test]
#[cfg(target_arch = "x86_64")]
fn rust_generic_record_returns_preserve_initializer_order() {
    for (reverse, forward, read_back) in generic_record_programs() {
        for (source, expected) in [(reverse, 42), (forward, 24), (read_back, 42)] {
            let path = temp_path("generic-record.rs");
            let out = temp_path("generic-record-native");
            fs::write(&path, &source).unwrap();
            let report = compile_owned(&default_request(
                path.clone(),
                CompileTarget::Native,
                Some("main"),
                Some(out.clone()),
            ));
            fs::remove_file(path).unwrap();
            assert!(report.success, "{source}: {report:?}");
            let status = std::process::Command::new(&out).status().unwrap();
            fs::remove_file(out).unwrap();
            assert_eq!(status.code(), Some(expected), "{source}");
        }
    }
}

#[test]
#[cfg(target_arch = "x86_64")]
fn rust_generic_record_returns_jit_execution_boundary() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let jit = |source: &str| {
        let path = temp_path("generic-record.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(path).unwrap();
        report
    };
    let [
        (typed_reverse, typed_forward, typed_read),
        (const_reverse, const_forward, const_read),
    ] = generic_record_programs();
    for source in [typed_reverse, typed_forward, const_reverse, const_forward] {
        let report = jit(&source);
        assert!(
            report.success && !report.execution_started,
            "{source}: {report:?}"
        );
        assert_eq!(
            report.reason_code.as_deref(),
            Some("jit-compiled-only"),
            "{report:?}"
        );
        assert_eq!(report.eval_result, None);
        assert_eq!(report.eval_exit_code, None);
    }
    let typed = jit(&typed_read);
    assert!(!typed.success && !typed.execution_started, "{typed:?}");
    assert!(
        typed
            .error
            .as_deref()
            .is_some_and(|error| error.contains("jit-verification-failed")
                && error.contains("field `b` in struct `Pair`: expected T, got Int")),
        "{typed:?}"
    );
    let concrete = jit(&const_read);
    assert!(
        concrete.success && concrete.execution_started,
        "{concrete:?}"
    );
    assert_eq!(concrete.eval_result, Some(EvalValue::Int(42)));
}

#[test]
fn rust_discarded_initializer_preserves_field_effects_in_source_order() {
    check_rust_execution_cases(&[(
        true,
        r#"
        struct Pair { first: i64, second: i64 }
        static mut TRACE: i64 = 0;
        fn record(n: i64) -> i64 { unsafe { TRACE = TRACE * 10 + n; } n }
        fn main() -> i64 {
            Pair { second: record(4), first: record(2) };
            unsafe { TRACE }
        }
    "#,
    )]);
}

#[test]
fn rust_discarded_initializer_keeps_named_aggregate_fields() {
    check_rust_execution_cases(&[(
        true,
        r#"
        struct Pair { first: i64, second: i64 }
        fn main() -> i64 {
            let kept = Pair { second: 2, first: 4 };
            Pair { first: 7, second: 9 };
            kept.first * 10 + kept.second
        }
    "#,
    )]);
}

#[test]
fn rust_enum_copy_refuses_unsafe_impl() {
    check_rust_refusal(
        r#"#[derive(Clone)] enum Flag { On }
           unsafe impl core::marker::Copy for Flag {}
           impl Flag { fn take(self) -> i64 { 42 } fn read(&self) -> i64 { self.take() } }
           fn main() -> i64 { Flag::On.read() }"#,
        "unsafe impl of safe standard trait `Copy`",
        true,
    );
}

#[test]
fn rust_enum_copy_requires_a_valid_clone_signature() {
    for signature in ["fn clone(&'_ self)", "fn clone<'a>(&'a self)"] {
        let source = format!(
            "enum Flag {{ On }} impl Clone for Flag {{ {signature} -> Self {{ Flag::On }} }}
             impl Copy for Flag {{}}
             impl Flag {{ fn take(self) -> i64 {{ 42 }} fn read(&self) -> i64 {{ self.take() }} }}
             fn main() -> i64 {{ Flag::On.read() }}"
        );
        check_rust_execution_cases(&[(true, &source)]);
    }
    check_rust_refusal(
        r#"enum Flag { On }
           impl Clone for Flag { unsafe fn clone(&self) -> Self { Flag::On } }
           impl core::marker::Copy for Flag {}
           impl Flag { fn take(self) -> i64 { 42 } fn read(&self) -> i64 { self.take() } }
           fn main() -> i64 { Flag::On.read() }"#,
        "invalid standard Clone signature",
        true,
    );
}

#[test]
fn rust_nested_copy_uses_crate_and_module_extern_bindings() {
    for (prefix, local, root, valid) in [
        ("", "", "std", true),
        ("#![no_std]", "", "std", false),
        ("#![no_std] extern crate std;", "", "std", true),
        (
            "#![no_std] extern crate std as library;",
            "",
            "library",
            true,
        ),
        ("#![no_std]", "extern crate std;", "std", true),
        ("#![no_std]", "extern crate std;", "::std", false),
    ] {
        let source = format!(
            "{prefix} mod child {{ {local} #[derive(Clone)] enum Flag {{ On }}
            impl {root}::marker::Copy for Flag {{}}
            impl Flag {{ fn take(self)->i64{{42}} fn read(&self)->i64{{self.take()}} }}
            pub fn run()->i64{{Flag::On.read()}} }} fn main()->i64{{child::run()}}"
        );
        if valid {
            check_rust_execution_cases(&[(true, &source)]);
        } else {
            check_rust_refusal(
                &source,
                "through a reference without a proven Copy implementation",
                false,
            );
        }
    }
}

#[test]
fn rust_enum_copy_requires_an_available_crate_under_no_std() {
    for (prefix, root, accepted) in [
        ("", "core", true),
        ("extern crate std;", "std", true),
        ("extern crate std as library;", "library", true),
        ("extern crate std as library;", "std", false),
        ("", "std", false),
    ] {
        let source = format!(
            "#![no_std] {prefix} #[derive(Clone)] enum Flag {{ On }}
             impl {root}::marker::Copy for Flag {{}}
             impl Flag {{ fn take(self) -> i64 {{ 42 }} fn read(&self) -> i64 {{ self.take() }} }}
             fn main() -> i64 {{ Flag::On.read() }}"
        );
        if accepted {
            check_rust_execution_cases(&[(true, &source)]);
        } else {
            check_rust_refusal(
                &source,
                "through a reference without a proven Copy implementation",
                false,
            );
        }
    }
}

#[test]
fn rust_borrowed_enum_calls_copy_only_proven_values_after_receiver_lookup() {
    check_rust_execution_cases(&[
        (
            true,
            r#"enum Flag { Off, On }
               impl Clone for Flag { fn clone(&self) -> Self { Flag::Off } }
               impl core::marker::Copy for Flag {}
               impl Flag {
                   fn score(self) -> i64 { match self { Flag::Off => 9, Flag::On => 21 } }
                   fn read(&self) -> i64 { let r = &self; Flag::score(**r) + self.score() }
               }
               fn main() -> i64 { Flag::On.read() }"#,
        ),
        (
            true,
            r#"#[derive(Clone, Copy)] enum Flag { Off, On }
               trait Rank: Sized { fn score(self) -> i64 { 7 } }
               impl Rank for &Flag { fn score(self) -> i64 { 29 } }
               impl Flag {
                   fn score(self) -> i64 { 13 }
                   fn read(&self) -> i64 { self.score() + (*self).score() }
               }
               fn main() -> i64 { Flag::On.read() }"#,
        ),
        (
            false,
            r#"#[derive(Clone)] enum Flag { On }
               trait Copy {} impl Copy for Flag {}
               impl Flag { fn take(self) -> i64 { 42 } fn read(&self) -> i64 { self.take() } }
               fn main() -> i64 { Flag::On.read() }"#,
        ),
        (
            false,
            r#"#[derive(Clone, Copy)] enum Flag { On }
               impl Flag { fn take(self) -> i64 { 42 } fn read(&self) -> i64 { Flag::take(self) } }
               fn main() -> i64 { Flag::On.read() }"#,
        ),
        (
            false,
            r#"#[derive(Clone, Copy)] enum Flag { On }
               trait Rank: Sized { fn score(self) -> i64 { 42 } }
               impl Rank for Flag { fn score(self) -> i64 { 9 } }
               fn read(value: &Flag) -> i64 { Rank::score(value) }
               fn main() -> i64 { read(&Flag::On) }"#,
        ),
    ]);
}

#[test]
fn rust_enum_arguments_move_once_per_reachable_path() {
    check_rust_execution_cases(&[
        (
            false,
            r#"enum Flag { On, Off }
               impl Flag { fn take(self) -> i64 { 21 } fn twice(self) -> i64 { self.take() + self.take() } }
               fn main() -> i64 { Flag::Off.twice() }"#,
        ),
        (
            false,
            r#"enum Flag { On, Off }
               fn take(f: Flag) -> i64 { 21 }
               fn main() -> i64 { let f = Flag::On; let a = take(f); f = Flag::Off; a + take(f) }"#,
        ),
        (
            false,
            r#"enum Flag { On, Off }
               fn take(f: Flag) -> i64 { 21 }
               fn main() -> i64 {
                   let mut f = Flag::On; let a = take(f);
                   if true { f = Flag::Off; }
                   a + take(f)
               }"#,
        ),
        (
            true,
            r#"enum Flag { On, Off }
               impl Flag { fn take(self) -> i64 { match self { Flag::On => 13, _ => 29 } } }
               fn choose(mut flag: Flag, b: bool) -> i64 {
                   let n = if b { flag.take() } else { Flag::take(flag) };
                   { flag = Flag::Off; }
                   n + flag.take()
               }
               fn main() -> i64 { choose(Flag::On, true) }"#,
        ),
    ]);
}

#[test]
fn rust_derived_enum_clone_preserves_the_active_variant_and_requires_source_proof() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("enum-clone.rs");
    let request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
    fs::write(
        &path,
        r#"#[derive(Debug, Clone)] enum Sample { Floor, First(i64), Second(i64) }
           fn read(x: &Sample) -> i64 {
               match x.clone() {
                   Sample::First(n) => n + 3,
                   Sample::Second(n) => n * 2,
                   _ => 5,
               }
           }
           fn main() -> i64 {
               read(&Sample::Floor) + read(&Sample::First(-4)) + read(&Sample::Second(19))
           }"#,
    )
    .unwrap();
    let report = compile_owned(&request);
    assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{report:?}");

    for (implementation, expected) in [
        ("", 42),
        ("impl Flag { fn clone(&self) -> Flag { Flag::Off } }", 9),
        (
            "impl Flag { fn clone(&mut self) -> Flag { Flag::Off } }",
            42,
        ),
        (
            "mod m { impl crate::Flag { pub fn clone(&self) -> crate::Flag { crate::Flag::Off } } }",
            9,
        ),
        (
            "#[cfg(any())] const _: () = { impl Flag { fn clone(&self) -> Flag { Flag::Off } } };",
            42,
        ),
    ] {
        let source = format!(
            "#[derive(::core::clone::Clone)] enum Flag {{ Off, On }} {implementation}
             fn main() -> i64 {{ let mut x = Flag::On; match x.clone() {{ Flag::On => 42, _ => 9 }} }}"
        );
        fs::write(&path, source).unwrap();
        let report = compile_owned(&request);
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Int(expected)),
            "{report:?}"
        );
    }

    for (outside, inside) in [
        ("", "impl Flag { fn clone(&self) -> Flag { Flag::Off } }"),
        (
            "",
            "trait Pick { fn clone(self) -> Flag; } impl Pick for Flag { fn clone(self) -> Flag { Flag::Off } }",
        ),
        (
            "const _: () = { impl Flag { fn clone(&self) -> Flag { Flag::Off } } };",
            "",
        ),
        ("impl Flag { fn r#clone(&self) -> Flag { Flag::Off } }", ""),
        ("impl r#Flag { fn clone(&self) -> Flag { Flag::Off } }", ""),
    ] {
        let source = format!(
            "#[derive(Clone)] enum Flag {{ Off, On }} {outside}
             fn main() -> i64 {{ {inside} let mut x = Flag::On; match x.clone() {{ Flag::On => 42, _ => 9 }} }}"
        );
        fs::write(&path, &source).unwrap();
        let report = compile_owned(&request);
        assert!(
            !report.success && !report.execution_started,
            "{source}: {report:?}"
        );
    }

    check_rust_execution_cases(&[(
        true,
        r#"mod core {} use std::fmt::Debug as Clone;
           #[derive(::core::clone::Clone)] enum Flag { On, Off }
           fn duplicate(x: &Flag) -> Flag { x.clone() }
           fn main() -> i64 { match duplicate(&Flag::On) { Flag::On => 42, _ => 9 } }"#,
    )]);

    for declaration in [
        "enum Flag { On, Off }",
        "use std::fmt::Debug as Clone; #[derive(Clone)] enum Flag { On, Off }",
        "use std::fmt::Debug as r#Clone; #[derive(Clone)] enum Flag { On, Off }",
        "#![no_std] #[derive(std::clone::Clone)] enum Flag { On, Off }",
        "mod core { pub mod clone { pub use std::fmt::Debug as Clone; } } #[derive(core::clone::Clone)] enum Flag { On, Off }",
        "#[derive(other::Clone)] enum Flag { On, Off }",
        "#[derive(Clone)] enum Flag { On, Off } impl Clone for Flag { fn clone(&self) -> Flag { Flag::Off } }",
        "#[derive(Clone)] enum Flag { On, Off } use missing::*;",
        "#[derive(Clone)] enum Flag { On, Extra(String) }",
        "#[derive(Clone)] enum Flag { On, Extra(u64) }",
        "#[derive(Clone)] enum Flag { On, #[cfg(unknown)] Off }",
    ] {
        let source = format!(
            "{declaration} fn duplicate(x: &Flag) -> Flag {{ x.clone() }}
             fn main() -> i64 {{ match duplicate(&Flag::On) {{ Flag::On => 42, _ => 9 }} }}"
        );
        fs::write(&path, &source).unwrap();
        let report = compile_owned(&request);
        assert!(
            !report.success && !report.execution_started,
            "{source}: {report:?}"
        );
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn cargo_binary_uses_its_library_enum_in_signatures_patterns_and_clap() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let root = temp_path("cargo-enum");
    let src = root.join("src");
    let api = root.join("api");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&api).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        r#"[package]
name = "command-app"
version = "0.1.0"
edition = "2021"
[lib]
name = "choices"
path = "api/root.rs"
[features]
default = ["enabled"]
enabled = []
"#,
    )
    .unwrap();
    fs::write(
        api.join("root.rs"),
        r#"#[cfg(feature = "enabled")] pub mod registry;
           #[cfg(not(feature = "enabled"))] pub mod registry { pub enum Mode { Wrong } }
           pub enum Id { A, B }
           pub mod other { pub enum Mode { Wrong } }"#,
    )
    .unwrap();
    let registry = api.join("registry.rs");
    let entry = src.join("main.rs");
    fs::write(
        src.join("tools.rs"),
        r#"use choices::registry::Mode;
           pub fn score(mode: Mode) -> i64 {
               match mode { Mode::Auto => 19, Mode::Manual => 42, _ => 5 }
           }"#,
    )
    .unwrap();
    fs::write(
        &registry,
        "pub enum Mode { Auto, Force(crate::Id), Manual }",
    )
    .unwrap();
    fs::write(
        &entry,
        r#"mod tools;
           pub enum Id { Wrong }
           use choices::registry::Mode;
           fn answer() -> i64 { tools::score(Mode::Manual) }
           fn main() { let _ = answer(); }"#,
    )
    .unwrap();
    let request = default_request(entry.clone(), CompileTarget::Jit, Some("answer"), None);
    let run = |args: &[&str], expected| {
        let argv = args.iter().map(|s| s.to_string()).collect();
        let report = crate::clap_runtime::with_process_arguments(argv, || compile_owned(&request));
        assert!(
            report.success && report.execution_started && report.degradations.is_empty(),
            "{args:?}: {report:?}"
        );
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Int(expected)),
            "{args:?}"
        );
    };
    run(&["sample"], 42);
    for invalid in [
        "pub enum Other { Auto, Manual }",
        "pub(crate) enum Mode { Auto, Manual }",
        // No import of `crate::Id`: the binary's matching layout is not a substitute.
        "pub enum Mode { Auto, Force(Id), Manual }",
    ] {
        fs::write(&registry, invalid).unwrap();
        let report = compile_owned(&request);
        assert!(
            !report.success && !report.execution_started,
            "{invalid}: {report:?}"
        );
    }

    fs::write(
        &registry,
        r#"use clap::ValueEnum;
           #[derive(ValueEnum)] pub enum Mode { Auto, #[value(skip)] Force(crate::Id), Manual }"#,
    )
    .unwrap();
    fs::write(
        &entry,
        r#"mod tools;
           pub enum Id { Wrong(i64) }
           use choices::registry::Mode as Selection;
           use clap::{Parser, Subcommand};
           #[derive(Parser)] struct Cli { #[command(subcommand)] action: Action }
           #[derive(Subcommand)] enum Action {
               List, Run { #[arg(long, value_enum, default_value_t = Selection::Auto)] mode: Selection }
           }
           fn answer() -> i64 {
               let cli = Cli::parse();
               match cli.action { Action::Run { mode } => tools::score(mode), _ => 7 }
           }
           fn main() { let _ = answer(); }"#,
    )
    .unwrap();
    run(&["sample", "list"], 7);
    run(&["sample", "run"], 19);
    run(&["sample", "run", "--mode=manual"], 42);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn clap_derives_parse_arguments_like_clap() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("clap-derives.rs");
    let definitions = r#"use clap::{Parser, Subcommand, ValueEnum};#[derive(Parser)]#[command(name = "sample")]struct Cli{#[arg(long,short,default_value = ".")]path:String,#[arg(long)]verbose:bool,#[arg(long)]out:Option<String>,#[arg(long,default_value_t = false)]json:bool,#[arg(long,default_value_t = Mode::Fast)]mode:Mode,#[arg(long,default_value_t = 390.0)]width:f32,#[command(subcommand)]action:Action}#[derive(Subcommand)]enum Action{#[cfg(any())]Hidden,Run,List}#[derive(ValueEnum)]enum Mode{Fast,Slow}"#;
    let check = r#"fn main()->i64{let cli=Cli::parse();let mut score=0;if cli.path=="a.in"{score+=1;}if cli.verbose{score+=2;}if cli.json{score+=4;}match cli.out{Some(out)=>if out=="b.out"{score+=8;},None=>{}}match cli.mode{Mode::Fast=>{},Mode::Slow=>score+=64}if cli.width==100.5f32{score+=128;}match cli.action{Action::Run=>score+=16,Action::List=>score+=32}score}"#;
    let compile = |source: &str, arguments: &[&str]| {
        fs::write(&path, source).unwrap();
        let mut argv = vec!["sample".to_string()];
        argv.extend(arguments.iter().map(|argument| argument.to_string()));
        let request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
        crate::clap_runtime::with_process_arguments(argv, || compile_owned(&request))
    };
    let source = format!("{definitions}{check}");
    for (arguments, expected) in [
        (
            &["--path", "a.in", "--verbose", "--out", "b.out", "run"][..],
            27,
        ),
        (&["--path=a.in", "--out=b.out", "list"][..], 41),
        (&["-pa.in", "run"][..], 17),
        (&["run"][..], 16),
        (&["--path", "a.in", "--mode=slow", "run"][..], 81),
        (&["--path", "a.in", "--width=100.5", "run"][..], 145),
    ] {
        let report = compile(&source, arguments);
        assert!(
            report.success && report.degradations.is_empty(),
            "{arguments:?}: {report:?}"
        );
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Int(expected)),
            "{arguments:?}"
        );
    }
    let local = r#"
        use clap::{Parser, Subcommand};
        mod other { #[derive(clap::ValueEnum)] pub enum Mode { Wrong } }
        mod registry { #[derive(clap::ValueEnum)] pub enum Mode { Auto, Manual } }
        use crate::registry::Mode;
        #[derive(Parser)] struct Cli { #[command(subcommand)] action: Action }
        #[derive(Subcommand)] enum Action { List, Run { #[arg(long, value_enum)] mode: Mode } }
        fn main() -> i64 {
            let cli = Cli::parse();
            let mut score = 0;
            match cli.action {
                Action::List => score = 7,
                Action::Run { mode } => match mode { Mode::Auto => score = 19, Mode::Manual => score = 42 },
            }
            score
        }
    "#;
    for (arguments, expected) in [(&["list"][..], 7), (&["run", "--mode=manual"][..], 42)] {
        let report = compile(local, arguments);
        assert!(
            report.success && report.degradations.is_empty(),
            "{report:?}"
        );
        assert_eq!(report.eval_result, Some(EvalValue::Int(expected)));
    }
    // An integer option is read as its type, with its default when it was
    // not given.
    let integers = r#"use clap::{Parser, Subcommand};#[derive(Parser)]#[command(name = "sample")]struct Numbers{#[arg(long,default_value_t = 3)]count:u8,#[command(subcommand)]action:Action}#[derive(Subcommand)]enum Action{Run}fn main()->i64{let numbers=Numbers::parse();if numbers.count==7{256}else{numbers.count as i64}}"#;
    for (arguments, expected) in [(&["run"][..], 3), (&["--count=7", "run"][..], 256)] {
        let report = compile(integers, arguments);
        assert!(
            report.success && report.degradations.is_empty(),
            "{arguments:?}: {report:?}"
        );
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Int(expected)),
            "{arguments:?}"
        );
    }
    // `--` ends the options: what follows is positional, flags included. The
    // `Vec<String>` positional needs the AArch64 backend's vector runtime.
    if cfg!(target_arch = "aarch64") {
        let tail = r#"use clap::{Parser};#[derive(Parser)]#[command(name = "sample")]struct Cli{#[arg(long)]verbose:bool,rest:Vec<String>}fn main()->i64{let cli=Cli::parse();if cli.rest.len()==2&&!cli.verbose{42}else{7}}"#;
        let report = compile(tail, &["--", "--verbose", "-p"]);
        assert!(
            report.success && report.degradations.is_empty(),
            "{report:?}"
        );
        assert_eq!(report.eval_result, Some(EvalValue::Int(42)));
    }
    // Ending the process can only be observed from outside it, so a child
    // process of this test runs the programs that stop. As in clap, a usage
    // error goes to the error output and help to the standard output.
    if std::env::var_os("IN_CLAP_DERIVE_CHILD").is_none() {
        // Each case: its name, its exit code, the text it prints and whether
        // that text goes to the standard output.
        let cases = [
            ("usage", 2, "Usage: sample", false),
            (
                "value",
                2,
                "error: invalid value 'bogus' for '--mode <MODE>'",
                false,
            ),
            (
                "float",
                2,
                "error: invalid value 'abc' for '--width <WIDTH>': invalid float literal",
                false,
            ),
            ("help", 0, "Usage: sample", true),
            ("subcommand-help", 0, "Usage: list", true),
            (
                "repeat",
                2,
                "error: the argument '--path <PATH>' cannot be used multiple times",
                false,
            ),
            (
                "integer",
                2,
                "error: invalid value 'abc' for '--count <COUNT>': invalid digit found in string",
                false,
            ),
            (
                "missing",
                2,
                "a value is required for '--out <OUT>' but none was supplied",
                false,
            ),
        ];
        for (case, expected, text, on_stdout) in cases {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "owned_compile::tests::clap_derives_parse_arguments_like_clap",
                    "--nocapture",
                ])
                .env("IN_CLAP_DERIVE_CHILD", case)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(expected), "{case}");
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(
                (stdout.contains(text), stderr.contains(text)),
                (on_stdout, !on_stdout),
                "{case}: {stdout}{stderr}"
            );
        }
        fs::remove_file(&path).unwrap();
        return;
    }
    let case = std::env::var("IN_CLAP_DERIVE_CHILD").unwrap();
    let report = match case.as_str() {
        // A usage error, a value outside an enumerated option, text that is
        // not a float or an integer, a repeated option and an option without
        // its value stop the program with exit code 2, as they do in clap.
        // Help asked for in a subcommand prints that subcommand's help.
        "usage" => compile(&source, &["--other", "x"]),
        "value" => compile(&source, &["--mode=bogus", "run"]),
        "float" => compile(&source, &["--width=abc", "run"]),
        "help" => compile(&source, &["--help"]),
        "subcommand-help" => compile(&source, &["list", "--help"]),
        "repeat" => compile(&source, &["--path", "a.in", "--path", "b.in", "run"]),
        "integer" => compile(integers, &["--count=abc", "run"]),
        "missing" => compile(&source, &["--path", "a.in", "--out"]),
        _ => unreachable!(),
    };
    panic!("the program did not stop: {report:?}");
}

#[test]
fn standard_library_functions_with_a_wrapper_use_it_instead_of_source() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("stdlib-wrappers.rs");
    let source =
        r#"fn main()->i64{let directory=std::env::temp_dir();if directory.len()>0{42}else{7}}"#;
    fs::write(&path, source).unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    assert!(
        report.success && report.degradations.is_empty(),
        "{report:?}"
    );
    assert_eq!(report.eval_result, Some(EvalValue::Int(42)));
    // A call to the library's function by its full path keeps the surface
    // name of its wrapper instead of being lowered from the library's source.
    let parsed = crate::compiler::rust_front::parse_rust_source(
        r#"fn main()->i64{let path=std::env::current_dir().unwrap();path.len() as i64}"#,
    )
    .unwrap();
    assert!(
        format!("{:?}", parsed.decls).contains("env-current-dir"),
        "{:?}",
        parsed.decls
    );
    // The wrapper is used only for the library's function. A program's own
    // function of that name, bare or under a path of its own, is called.
    for source in [
        r#"fn current_dir()->i64{42}fn main()->i64{current_dir()}"#,
        r#"mod util{pub fn current_dir()->i64{42}}fn main()->i64{util::current_dir()}"#,
        r#"mod std{pub mod env{pub fn current_dir()->i64{42}}}fn main()->i64{std::env::current_dir()}"#,
    ] {
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        assert!(
            report.success && report.degradations.is_empty(),
            "{source}: {report:?}"
        );
        assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{source}");
    }
    fs::remove_file(&path).unwrap();
}

#[test]
fn a_path_as_a_result_payload_needs_no_library_source() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("path-payload.rs");
    // The library's own definitions of the path types depend on the target
    // and are not read. A `Result` that carries a path, written out in full
    // or named by an alias, is resolved from the path's type alone.
    for source in [
        r#"mod m{use std::path::PathBuf;pub fn echo(text:&str)->std::result::Result<PathBuf,u64>{Ok(text)}}fn main()->i64{let c=m::echo("x");42}"#,
        r#"mod m{use crate::R;use std::path::PathBuf;pub fn echo(text:&str)->R<PathBuf>{Ok(text)}}type R<T>=std::result::Result<T,u64>;fn main()->i64{let c=m::echo("x");42}"#,
    ] {
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        assert!(
            report.success && report.degradations.is_empty(),
            "{source}: {report:?}"
        );
        assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{source}");
    }
    fs::remove_file(&path).unwrap();
}

#[test]
fn javascript_assignments_store_what_the_source_stores() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("counter.js");
    // A method stores into a field of its object, and a compound assignment
    // keeps its operator. Neither statement is dropped.
    let source = r#"class Counter {
  constructor(start) {
    this.value = start;
  }
  inc() {
    this.value = this.value + 1;
    return this.value;
  }
}
function main() {
  const c = new Counter(41);
  const first = c.inc();
  c.inc();
  let n = 5;
  n += 2;
  const a = [1, 2];
  a[0] = 9;
  return c.value * 10000 + first * 1000 + n * 10 + a[0];
}
"#;
    fs::write(&path, source).unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    assert!(
        report.success && report.degradations.is_empty(),
        "{report:?}"
    );
    assert_eq!(
        report.eval_result,
        Some(EvalValue::Int(43 * 10000 + 42 * 1000 + 7 * 10 + 9))
    );
    fs::remove_file(&path).unwrap();
}

#[test]
fn javascript_a_statement_the_front_cannot_lower_stops_the_program() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("unlowered.js");
    // `return value` used to become `return`, and the program exited 0 where
    // Node returns 5.
    fs::write(
        &path,
        "function main() {\n  return /ab/.test(\"ab\") ? 5 : 6;\n}\n",
    )
    .unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    assert!(!report.success, "{report:?}");
    assert!(
        format!("{report:?}").contains("return_statement"),
        "{report:?}"
    );
    fs::remove_file(&path).unwrap();
}

#[test]
fn direct_match_binders_preserve_the_scrutinees_string_receiver() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("parse-match-binding.rs");
    for binder in ["value", "text"] {
        let source = format!(
            r#"
            fn read(value: &str) -> Result<u64, i64> {{
                match value {{ {binder} => {binder}.parse::<u64>().map_err(|_| 91i64) }}
            }}
            fn main() -> Result<i64, i64> {{ Ok(read("42")? as i64) }}
        "#
        );
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{report:?}");
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn while_let_loops_while_the_value_matches() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("while-let.rs");
    // Every turn tests the value again and stops when it no longer matches.
    // The binding is a variable of the body, even where a function of the
    // same name exists, and `continue` tests the value once more.
    for (source, expected) in [
        (
            "fn next(count:i64)->Option<i64>{if count<3{Some((count+1)*10)}else{None}}fn sum()->i64{let mut count=0;let mut sum=0;while let Some(value)=next(count){sum+=value;count+=1;}sum}fn main()->i64{sum()}",
            60,
        ),
        (
            "fn value()->i64{5}fn next(count:i64)->Option<i64>{if count<2{Some(count+1)}else{None}}fn last()->i64{let mut count=0;let mut found=0;while let Some(value)=next(count){if value==2{found=value;}count+=1;}found}fn main()->i64{value()+last()}",
            7,
        ),
        (
            "fn next(count:i64)->Option<i64>{if count<5{Some(count)}else{None}}fn kept()->i64{let mut count=0;let mut sum=0;while let Some(n)=next(count){count+=1;if n==1||n==3{continue;}sum+=n;}sum}fn main()->i64{kept()}",
            6,
        ),
    ] {
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        assert!(
            report.success && report.degradations.is_empty(),
            "{source}: {report:?}"
        );
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Int(expected)),
            "{source}"
        );
    }
    fs::remove_file(&path).unwrap();
}

#[test]
fn a_loop_in_the_position_of_a_value_runs_its_body() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("loop-values.rs");
    for (statement, expected) in [
        ("let _ = while n < 3 { n += 1; };", 3),
        ("let _ = for index in 0..3 { n += 1; };", 3),
        ("let _ = loop { n += 1; if n >= 3 { break; } };", 3),
    ] {
        // A loop has no value. Used as one, it still runs for its effect.
        fs::write(
            &path,
            format!("fn main() -> i64 {{ let mut n = 0; {statement} n }}"),
        )
        .unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        assert!(
            report.success && report.degradations.is_empty(),
            "{statement}: {report:?}"
        );
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Int(expected)),
            "{statement}"
        );
    }
    fs::remove_file(&path).unwrap();
}

#[test]
fn a_labelled_jump_is_refused_instead_of_leaving_the_innermost_loop() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("labelled-jump.rs");
    // A loop carries no label in the intermediate code, so the jump is
    // refused where the entry reaches it.
    fs::write(
        &path,
        "fn main() -> i64 { 'outer: loop { loop { break 'outer; } } 42 }",
    )
    .unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    let error = format!("{:?}", report.reason);
    assert!(!report.success, "{report:?}");
    assert!(
        error.contains("labelled `break` is not supported"),
        "{error}"
    );
    // Where the entry cannot reach it, the jump is information only.
    fs::write(
        &path,
        "fn dead() -> i64 { 'outer: loop { loop { continue 'outer; } } 42 } fn main() -> i64 { 42 }",
    )
    .unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    assert!(report.success, "{report:?}");
    assert_eq!(report.eval_result, Some(EvalValue::Int(42)));
    fs::remove_file(&path).unwrap();
}

#[test]
fn a_call_through_a_function_value_is_refused_not_declared_invalid() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("function-value.rs");
    let definitions = "struct Row{value:i64}fn apply(shape:fn(Box<Row>)->Row)->Row{shape(Box::new(Row{value:1}))}";
    // A call through a function value is owned only with a signature of
    // plain integers. Elsewhere it is an unresolved contract, so a program
    // whose entry does not reach it compiles.
    fs::write(
        &path,
        format!("{definitions}fn unused()->i64{{apply(|inner|*inner).value}}fn main()->i64{{42}}"),
    )
    .unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    assert!(
        report.success && report.degradations.is_empty(),
        "{report:?}"
    );
    assert_eq!(report.eval_result, Some(EvalValue::Int(42)));
    // When the entry reaches the call, the program is refused for what it is:
    // a call the engine does not lower, and not a fault in the program.
    fs::write(
        &path,
        format!("{definitions}fn main()->i64{{apply(|inner|*inner).value}}"),
    )
    .unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    let error = format!("{:?}", report.reason);
    assert!(!report.success, "{report:?}");
    assert!(
        error.contains("unresolved contract in `main`: callable value source type is unresolved"),
        "{error}"
    );
    assert!(!error.contains("invalid Rust associated type"), "{error}");
    fs::remove_file(&path).unwrap();
}

#[test]
fn rust_result_propagation_distinguishes_unresolved_operands_from_invalid_ones() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("result-propagation.rs");
    for (operand, live, valid) in [
        (r#"std::fs::read("x").map_err(|_|7u8)"#, false, true),
        (r#"std::fs::read("x").map_err(|_|7u8)"#, true, false),
        ("char::from_digit(2,10).ok_or(7u8)", false, true),
        ("char::from_digit(2,10).ok_or(7u8)", true, false),
        ("false", false, false),
        ("other()", false, false),
    ] {
        let entry = if live { "observe()" } else { "42" };
        let source = format!(
            "fn other()->Result<i64,i64>{{Err(1i64)}}
             fn read()->Result<i64,u8>{{let _value={operand}?; Ok(42)}}
             fn observe()->i64{{match read(){{Ok(n)=>n,Err(_)=>7}}}}
             fn main()->i64{{{entry}}}"
        );
        fs::write(&path, &source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        assert_eq!(report.success, valid, "{source}: {report:?}");
        assert_eq!(report.execution_started, valid, "{source}: {report:?}");
        if valid {
            assert_eq!(report.eval_result, Some(EvalValue::Int(42)));
        } else {
            assert_eq!(
                report
                    .reason
                    .as_deref()
                    .unwrap()
                    .contains("invalid Rust associated type"),
                !live,
                "{source}: {report:?}"
            );
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn a_match_on_a_value_of_unknown_type_does_not_fail_the_compile() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("match-unknown-scrutinee.rs");
    // A function that is used as a value has its body checked for
    // initialization. There the engine does not know the type of the value a
    // match inspects, and that is not a fault in the program.
    fs::write(
        &path,
        "enum InError{Message(String)}type Result<T>=std::result::Result<T,InError>;\
         fn parse_base(value:&str)->Result<u64>{if let Some(stripped)=value.strip_prefix(\"0x\"){\
         u64::from_str_radix(stripped,16).map_err(|_|InError::Message(String::new()))}else{Ok(0)}}\
         fn run(base:Option<&str>)->Result<()>{let parsed_base=base.map(parse_base).transpose()?;Ok(())}\
         fn main()->i64{42}",
    )
    .unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    assert!(report.success, "{report:?}");
    assert_eq!(report.eval_result, Some(EvalValue::Int(42)));
    // The prefix match now lowers. The enum-valued error still cannot be
    // carried by the scalar error slot, and must stay isolated from main.
    let [degradation] = report.degradations.as_slice() else {
        panic!("{report:?}");
    };
    assert_eq!(degradation.function, "parse_base");
    assert_eq!(degradation.code, "IN3001");
    assert!(!degradation.reachable);
    assert!(
        degradation
            .reason
            .contains("unsupported throw payload type")
            || degradation
                .reason
                .contains("missing struct initializer layout"),
        "{degradation:?}"
    );
    fs::remove_file(&path).unwrap();
}

#[test]
fn an_uninitialized_read_the_entry_cannot_reach_does_not_fail_the_compile() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("unreached-uninitialized-read.rs");
    // The entry cannot reach `dead`, so its read cannot run and is reported
    // as information only.
    fs::write(
        &path,
        "fn dead()->i64{let value:i64;value}fn main()->i64{42}",
    )
    .unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    assert!(report.success, "{report:?}");
    assert_eq!(report.eval_result, Some(EvalValue::Int(42)));
    assert!(
        !report
            .degradations
            .iter()
            .any(|degradation| { degradation.reason.contains("definite-initialization") }),
        "{report:?}"
    );
    fs::remove_file(&path).unwrap();
}

#[test]
fn rust_source_trait_bounds_cannot_erase_unproved_contracts() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("source-trait-bounds-refusal.rs");
    for source in [
        "fn unrelated(){struct Local;impl Local{}}#[cfg(feature=\"maybe\")]trait Mark{}struct Row{value:i64}fn choose<T:Mark>(row:T)->T{row}fn main()->i64{choose(Row{value:42}).value}",
        "fn unrelated(){struct Local;impl Local{}}use other::Read;trait Mark{}struct Row{value:i64}impl Mark for Row{}fn choose<T:Read+Mark>(row:T)->T{row}fn main()->i64{choose(Row{value:42}).value}",
        "trait Mark{}struct Row{value:i64}fn choose<T:Mark>(row:T)->T{row}fn main()->i64{choose(Row{value:42}).value}",
        "trait Mark{}struct Row{value:i64}fn choose(row:&impl Mark)->i64{42}fn main()->i64{let row=Row{value:7};choose(&row)}",
        "trait Mark{}struct Row{value:i64}impl Mark for Row{}fn choose<T:Mark>(row:T)->i64{42}fn main()->i64{let row=Row{value:7};choose(&row)}",
        "trait Mark{}struct Row{value:i64}impl Mark for Row{}impl Mark for Row{}fn choose<T:Mark>(row:T)->T{row}fn main()->i64{choose(Row{value:42}).value}",
        "trait Mark{}struct Row{value:i64}#[cfg(feature=\"maybe\")]impl Mark for Row{}fn choose<T:Mark>(row:T)->T{row}fn main()->i64{choose(Row{value:42}).value}",
        "trait Mark{}struct Row{value:i64}#[cfg(any())]impl Mark for Row{}fn choose<T:Mark>(row:T)->i64{42}fn main()->i64{let unused=choose(Row{value:7});42}",
        "mod left{pub trait Mark{}}mod right{pub trait Mark{}}struct Row{value:i64}impl right::Mark for Row{}fn choose<T:left::Mark>(row:T)->T{row}fn main()->i64{choose(Row{value:42}).value}",
        "trait Mark{}struct Row{value:i64}impl Mark for Row{}fn choose<T:Mark>(row:T)->T{Row{value:42}}fn main()->i64{choose(Row{value:7}).value}",
        "trait Mark{}struct Row{value:i64}impl Mark for Row{}fn choose<T:Mark>(row:T)->T{let a=row;row}fn main()->i64{choose(Row{value:42}).value}",
        "trait Make{fn make()->bool;}struct Row{value:i64}impl Make for Row{fn make()->i64{42}}fn choose<T:Make>(row:T)->T{row}fn main()->i64{choose(Row{value:42}).value}",
        "trait Make{fn make()->i64;}struct Row{value:i64}impl Make for Row{}fn choose<T:Make>(row:T)->T{row}fn main()->i64{choose(Row{value:42}).value}",
        "trait Read{fn read(&self)->i64;}struct Row{value:i64}impl Read for Row{fn read(&mut self)->i64{42}}fn choose<T:Read>(row:T)->T{row}fn main()->i64{choose(Row{value:42}).value}",
        "trait Read{fn read(&self)->i64;}struct Row{value:i64}impl Read for Row{fn read(self)->i64{42}}fn choose<T:Read>(row:T)->T{row}fn main()->i64{choose(Row{value:42}).value}",
        "trait Read{fn read(&self)->f32;}struct Row{value:i64}impl Read for Row{fn read(&self)->f64{42.0}}fn choose<T:Read>(row:T)->T{row}fn main()->i64{choose(Row{value:42}).value}",
        "trait Read{fn read(&self,value:&str)->i64;}struct Row{value:i64}impl Read for Row{fn read(&self,value:&'static str)->i64{42}}fn choose<T:Read>(row:T)->T{row}fn main()->i64{choose(Row{value:42}).value}",
        "trait Mark{}mod left{pub struct Row{pub value:i64}}mod right{pub struct Row{pub value:i64}}impl Mark for left::Row{}fn choose<T:Mark>(row:T)->T{row}fn main()->i64{choose(right::Row{value:42}).value}",
        "trait Mark:Missing{}struct Row{value:i64}impl Mark for Row{}fn choose<T:Mark>(row:T)->T{row}fn main()->i64{choose(Row{value:42}).value}",
        "trait Mark{}struct Row{value:i64}impl<T> Mark for T{}fn choose<T:Mark>(row:T)->T{row}fn main()->i64{choose(Row{value:42}).value}",
        "type Mark=i64;struct Row{value:i64}fn choose<T:Mark>(row:T)->T{row}fn main()->i64{choose(Row{value:42}).value}",
        "trait Read{fn read(self)->i64;}struct Row{value:i64}impl Read for Row{fn read(self)->i64{self.value}}fn choose<T:Read>(row:T)->i64{row.read()+row.read()}fn main()->i64{choose(Row{value:21})}",
        "trait Read{fn read(self)->i64;}struct Row{value:i64}impl Read for Row{fn read(self)->i64{self.value}}fn choose<T:Read>(row:T)->T{row.read()}fn main()->i64{choose(Row{value:42}).value}",
        "trait Read{fn read(self,value:i64)->i64;}struct Row{value:i64}impl Read for Row{fn read(self,value:i64)->i64{self.value+value}}fn choose<T:Read>(row:T)->i64{row.read(true)}fn main()->i64{choose(Row{value:41})}",
        "trait Read{fn read(self,value:i64)->i64;}struct Row{value:i64}impl Read for Row{fn read(self,value:i64)->i64{self.value+value}}fn choose<T:Read>(row:T)->i64{row.read()}fn main()->i64{choose(Row{value:42})}",
        "trait Read{fn read(self)->i64;}trait Other{fn read(self)->i64;}struct Row{value:i64}impl Read for Row{fn read(self)->i64{self.value}}impl Other for Row{fn read(self)->i64{7}}fn choose<T:Read+Other>(row:T)->i64{row.read()}fn main()->i64{choose(Row{value:42})}",
        "trait Read{fn read(self)->i64;}struct Row{value:i64}impl Row{fn read(self)->i64{self.value}}fn choose<T:Read>(row:T)->i64{row.read()}fn main()->i64{choose(Row{value:42})}",
        "trait Read{fn read(self)->i64;}struct Row{value:i64}impl Read for Row{fn read(self)->i64{self.value}}fn choose<T>(row:T)->i64{row.read()}fn main()->i64{choose(Row{value:42})}",
        "trait Read{fn read(self,value:i64)->i64;}struct Row{value:i64}impl Read for Row{fn read(self,value:i64)->i64{self.value+value}}fn choose<T:Read,U>(row:T,value:U)->i64{row.read(value)}fn main()->i64{choose(Row{value:1},41i64)}",
        "trait Read{fn read(self,value:i64)->i64;}struct Row{value:i64}impl Read for Row{fn read(self,value:i64)->i64{self.value+value}}fn choose<T:Read>(row:T)->i64{let unused=row.read(41u64);42}fn main()->i64{choose(Row{value:1})}",
        "trait Read{fn read(self,value:u8)->i64;}struct Row{value:i64}impl Read for Row{fn read(self,value:u8)->i64{self.value+value as i64}}fn choose<T:Read>(row:T)->i64{row.read(256)}fn main()->i64{choose(Row{value:1})}",
        "trait Read{fn read(self)->i64;}struct Row{value:i64}impl Read for Row{fn read(self)->i64{self.value}}fn choose<T:Read>(row:T)->bool{row.read()}fn main()->i64{if choose(Row{value:42}){42}else{7}}",
        "trait Read{fn read(self)->i64;}struct Row{value:i64}impl Read for Row{fn read(self)->i64{self.value}}fn choose<T:Read>(row:&T)->i64{row.read()}fn main()->i64{let row=Row{value:42};choose(&row)}",
        "trait Read{fn read(&'static self)->i64;}struct Row{value:i64}impl Read for Row{fn read(&'static self)->i64{self.value}}fn choose<T:Read>(row:&T)->i64{row.read()}fn main()->i64{let row=Row{value:42};choose(&row)}",
        "trait Take{fn read(self)->i64;}trait Other{fn read(self)->Row;}struct Row{value:i64}impl Take for Row{fn read(self)->i64{self.value}}impl Other for Row{fn read(self)->Row{self}}fn choose<T:Take+Other>(row:T)->i64{row.read()}fn main()->i64{choose(Row{value:42})}",
        "trait Take{fn read(self)->Row;}trait Peek{fn read(&self)->i64;}struct Row{value:i64}impl Take for Row{fn read(self)->Row{self}}impl Peek for Row{fn read(&self)->i64{self.value}}fn choose<T:Take+Peek>(row:T)->i64{row.read()}fn main()->i64{choose(Row{value:42})}",
        "trait Peek{fn read(&self)->i64;}trait Other{fn read(&self)->Row;}struct Row{value:i64}impl Peek for Row{fn read(&self)->i64{self.value}}impl Other for Row{fn read(&self)->Row{Row{value:7}}}fn choose<T:Peek+Other>(row:&T)->i64{row.read()}fn main()->i64{let row=Row{value:42};choose(&row)}",
        "trait Take{fn read(self,value:i64)->i64;}trait Peek{fn read(&self)->i64;}struct Row{value:i64}impl Take for Row{fn read(self,value:i64)->i64{self.value+value}}impl Peek for Row{fn read(&self)->i64{self.value}}fn choose<T:Take+Peek>(row:T)->i64{row.read()}fn main()->i64{choose(Row{value:42})}",
        "trait Write{fn read(&mut self)->i64;}trait Peek{fn read(&self)->i64;}struct Row{value:i64}impl Write for Row{fn read(&mut self)->i64{7}}impl Peek for Row{fn read(&self)->i64{self.value}}fn choose<T:Write+Peek>(row:&mut T)->i64{row.read()}fn main()->i64{let mut row=Row{value:42};choose(&mut row)}",
    ] {
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            let out = temp_path("source-trait-bounds-refusal-out");
            let report = compile_owned(&default_request(
                path.clone(),
                target,
                Some("main"),
                Some(out.clone()),
            ));
            assert!(
                !report.success && !report.execution_started,
                "{source}: {report:?}"
            );
            assert_eq!(report.eval_result, None);
            assert_eq!(report.artifact_path, None);
            assert!(report.external_invocations.is_empty());
            assert!(!out.exists());
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn rust_item_macros_own_generated_layouts_and_preserve_contexts() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("item-macros.rs");
    for source in [
        r#"
            macro_rules! keyword { (pub pub) => {}; (struct struct) => {}; }
            macro_rules! record {
                ($(#[$attr:meta])* $pub:ident $struct:ident $name:ident $body:tt) => {
                    keyword!(pub $pub); keyword!(struct $struct);
                    $(#[$attr])* $pub $struct $name $body
                    impl $name {
                        fn summary(&self) -> String {
                            let label = "row";
                            format!("{label }")
                        }
                    }
                };
            }
            record! { #[repr(C)] pub struct Row { pub left: i64, pub right: i64 } }
            fn read(row: &Row) -> i64 { row.left * 2 + row.right }
            fn main() -> i64 { read(&Row { left: 17, right: 8 }) }
        "#,
        r#"
            macro_rules! function {
                ($name:ident $body:tt) => {
                    fn $name() -> i64 { let local = 19; $body; local + 23 }
                };
            }
            function!(answer { let local = 7; let _ = local; });
            fn main() -> i64 { answer() }
        "#,
        r#"
            fn local() -> i64 { 42 }
            macro_rules! function {
                () => { fn answer() -> i64 { let local = local(); { let local = 7; let _ = local; } local } };
            }
            function!();
            fn main() -> i64 { answer() }
        "#,
        r#"
            macro_rules! method {
                ($args:tt, $body:tt) => {
                    struct Row { field: i64 }
                    impl Row { fn read$args -> i64 { $body } }
                };
            }
            method!((&self), { self.field });
            fn main() -> i64 { Row { field: 42 }.read() }
        "#,
        r#"
            #[macro_use] mod definitions {
                macro_rules! rows {
                    ($($name:ident($($field:ident),*));*) => {
                        $(struct $name { $($field: i64),* })*
                    };
                }
            }
            rows!(Empty(); Row(left, right); Last());
            fn main() -> i64 { let row = Row { left: 19, right: 23 }; row.left + row.right }
        "#,
        r#"
            macro_rules! inner {
                (repr(C)) => { struct Wrong; };
                ($attr:meta) => { #[$attr] struct Row { value: i64 } };
            }
            macro_rules! outer { ($attr:meta) => { inner!($attr); }; }
            outer!(repr(C));
            fn main() -> i64 { Row { value: 42 }.value }
        "#,
        r#"
            macro_rules! compile_error { () => { struct Row { value: i64 } }; }
            macro_rules! outer { () => { compile_error!(); }; }
            outer!();
            fn main() -> i64 { Row { value: 42 }.value }
        "#,
    ] {
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            let out = temp_path("item-macros-native");
            let report = compile_owned(&default_request(
                path.clone(),
                target,
                Some("main"),
                Some(out.clone()),
            ));
            assert!(report.success, "{source}: {report:?}");
            assert!(report.external_invocations.is_empty(), "{report:?}");
            if target == CompileTarget::Jit {
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(42)),
                    "{source}: {report:?}"
                );
            } else {
                assert_eq!(
                    std::process::Command::new(&out).status().unwrap().code(),
                    Some(42),
                    "{source}"
                );
                fs::remove_file(out).unwrap();
            }
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn rust_item_macros_refuse_ambiguity_and_receiver_capture() {
    let path = temp_path("invalid-item-macros.rs");
    for source in [
        "macro_rules! m { ($($x:ident)* last) => {}; } m!(last); fn main()->i64{42}",
        "macro_rules! m { ($(($x:ident))* (last)) => {}; } m!((last)); fn main()->i64{42}",
        "macro_rules! m { ($($($x:ident)*)*) => {}; } m!(); fn main()->i64{42}",
        "macro_rules! m { ($body:tt) => {struct Row{value:i64}impl Row{fn read(&self)->i64{$body}}}; } m!({self.value}); fn main()->i64{42}",
        "macro_rules! m { ($arg:tt) => {struct Row{value:i64}impl Row{fn read(&self)->i64{let _=format!(\"{}\",$arg);42}}}; } m!(self); fn main()->i64{42}",
        "macro_rules! m { ($body:tt) => {struct Row{value:i64}impl Row{fn read(&self)->Vec<i64>{$body}}}; } m!({vec![self.value;1]}); fn main()->i64{42}",
        "macro_rules! m { ($body:tt) => {struct Row{value:i64}impl Row{fn read(&self)->String{$body}}}; } m!({format!(\"{self}\")}); fn main()->i64{42}",
        "fn local()->i64{42} macro_rules! m { () => {fn answer()->i64{let local=7;fn inner()->i64{local()}inner()}}; } m!(); fn main()->i64{answer()}",
        "macro_rules! m { () => {compile_error!(\"invalid declaration\");}; } m!(); fn main()->i64{42}",
    ] {
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            let out = temp_path("invalid-item-macros-native");
            let report = compile_owned(&default_request(
                path.clone(),
                target,
                Some("main"),
                Some(out.clone()),
            ));
            assert!(
                !report.success && !report.execution_started,
                "{source}: {report:?}"
            );
            assert!(report.external_invocations.is_empty(), "{report:?}");
            assert!(!out.exists(), "{report:?}");
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn rust_box_as_ref_borrows_only_known_records() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("box-as-ref.rs");
    let valid = [
        "struct Wrap{row:Box<Row>}fn view(w:&Wrap)->&Row{w.row.as_ref()}fn main()->i64{let w=Wrap{row:Box::new(Row{left:13,right:29})};let r=view(&w);r.left+r.right}",
        "fn read(row:&Row)->i64{row.left+row.right}fn main()->i64{let b=Box::new(Row{left:13,right:29});read(b.as_ref())}",
        "fn view(b:&Box<Row>)->&Row{b.as_ref()}fn main()->i64{let b=Box::new(Row{left:13,right:29});let r=view(&b);r.left+r.right}",
        "fn view(b:&mut Box<Row>)->&Row{b.as_ref()}fn main()->i64{let mut b=Box::new(Row{left:13,right:29});let n=view(&mut b).left;n+b.as_ref().right}",
        "static mut CALLS:i64=0;fn make()->Box<Row>{unsafe{CALLS+=1;}Box::new(Row{left:7,right:41})}fn main()->i64{let n=make().as_ref().right;n+unsafe{CALLS}}",
        "enum Cell{Number{value:i64},Empty}fn read(b:&Box<Cell>)->i64{match b.as_ref(){Cell::Number{value}=>*value,Cell::Empty=>7,_=>9}}fn main()->i64{let b=Box::new(Cell::Number{value:42});read(&b)}",
        "trait Read{fn as_ref(&self)->i64;}impl Read for Box<Row>{fn as_ref(&self)->i64{42}}fn main()->i64{let b=Box::new(Row{left:3,right:7});b.as_ref()}",
        "impl Row{fn as_ref(&self)->i64{7}}fn main()->i64{let b=Box::new(Row{left:3,right:42});b.as_ref().right}",
    ];
    let invalid = [
        "fn main()->i64{let b=Box::new(Row{left:13,right:29});b.as_ref(7).right}",
        "fn main()->i64{let b=Box::new(Unknown{value:7});let r=b.as_ref();42}",
        "struct Empty{}fn main()->i64{let b=Box::new(Empty{});let r=b.as_ref();42}",
        "fn main()->i64{let b=Box::new(42i64);let r=b.as_ref();42}",
        "fn main()->i64{let b=Box::new(Box::new(Row{left:13,right:29}));let r=b.as_ref();42}",
        "fn main()->i64{let b=Box::new((13i64,29i64));let r=b.as_ref();42}",
        "fn main()->i64{let b=Box::new(Some(42i64));let r=b.as_ref();42}",
        "fn main()->i64{let map=std::collections::BTreeMap::<u64,bool>::new();let b=Box::new(map);let r=b.as_ref();42}",
        "fn main()->i64{let row=Row{left:13,right:29};let b=Box::new(&row);let r=b.as_ref();42}",
        "fn main()->i64{let row=Row{left:13,right:29};let r=row.as_ref();42}",
        "struct Other{left:i64,right:i64}fn read(other:&Other)->i64{other.right}fn main()->i64{let b=Box::new(Row{left:3,right:42});read(b.as_ref())}",
        "fn take(row:Row)->i64{row.right}fn main()->i64{let b=Box::new(Row{left:7,right:42});take(b.as_ref())}",
        "fn write(row:&mut Row){row.right=42;}fn main()->i64{let b=Box::new(Row{left:3,right:7});write(b.as_ref());b.right}",
        "impl Row{fn write(&mut self){self.right=42;}}fn main()->i64{let b=Box::new(Row{left:3,right:7});let r=b.as_ref();r.write();b.right}",
        "fn main()->i64{let b=Box::new(Row{left:3,right:7});let r=b.as_ref();r.right=42;r.right}",
        "struct Wrap{row:Row}fn main()->i64{let b=Box::new(Wrap{row:Row{left:3,right:7}});let r=b.as_ref();r.row.right=42;r.row.right}",
        "struct Bag{items:Vec<i64>}fn main()->i64{let b=Box::new(Bag{items:vec![3,7]});let r=b.as_ref();r.items[1]=42;r.items[1]}",
        "struct Wrap{row:Row}fn write(row:&mut Row){row.right=42;}fn main()->i64{let b=Box::new(Wrap{row:Row{left:3,right:7}});let r=b.as_ref();write(&mut r.row);r.row.right}",
        "struct Wrap{row:Box<Row>}trait Take{fn as_ref(self)->i64;}impl Take for Box<Row>{fn as_ref(self)->i64{42}}fn take(w:&Wrap)->i64{w.row.as_ref()}fn main()->i64{let w=Wrap{row:Box::new(Row{left:3,right:7})};take(&w)}",
        "trait A{fn as_ref(&self)->i64;}impl A for Box<Row>{fn as_ref(&self)->i64{7}}trait B{fn as_ref(&self)->i64;}impl B for Box<Row>{fn as_ref(&self)->i64{11}}fn main()->i64{let b=Box::new(Row{left:3,right:7});let r=b.as_ref();42}",
    ];
    let cases = invalid
        .into_iter()
        .map(|body| (body, false))
        .chain(valid.into_iter().map(|body| (body, true)));
    for (body, accepted) in cases {
        let source = format!("struct Row{{left:i64,right:i64}}{body}");
        fs::write(&path, &source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            let out = temp_path("box-as-ref-native");
            let report = compile_owned(&default_request(
                path.clone(),
                target,
                Some("main"),
                Some(out.clone()),
            ));
            assert!(
                report.external_invocations.is_empty(),
                "{source}: {report:?}"
            );
            assert_eq!(report.success, accepted, "{source}: {report:?}");
            if !accepted {
                assert!(!report.execution_started, "{source}: {report:?}");
                assert!(!out.exists(), "{source}: {report:?}");
            } else if target == CompileTarget::Jit {
                assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{source}");
            } else {
                assert_eq!(
                    std::process::Command::new(&out).status().unwrap().code(),
                    Some(42),
                    "{source}"
                );
                fs::remove_file(out).unwrap();
            }
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn rust_option_reborrows_keep_record_addresses_without_moving_the_record() {
    check_rust_execution_cases(&[
        (
            true,
            r#"struct Row { value: i64 }
               fn main() -> i64 {
                   let mut row = Row { value: 19 }; let r = &mut row;
                   let v: Option<&mut Row> = Some(r);
                   let old = match v { Some(t) => t.value, None => 9 };
                   r.value += 4;
                   old + r.value
               }"#,
        ),
        (
            false,
            r#"struct Row { value: i64 }
               fn main() -> i64 {
                   let mut row = Row { value: 19 }; let r = &mut row;
                   let old = { let v = Some(r); match v { Some(t) => t.value, None => 9 } };
                   r.value += 4;
                   old + r.value
               }"#,
        ),
        (
            false,
            r#"struct Row { value: i64 }
               fn view(r: &mut Row) -> Option<&Row> { Some(r) }
               fn main() -> i64 {
                   let mut row = Row { value: 19 }; let r = &mut row;
                   let v = view(r); let alias = v;
                   let old = match v { Some(t) => t.value, None => 9 };
                   r.value += 4;
                   match alias { Some(t) => old + t.value, None => 7 }
               }"#,
        ),
        (
            true,
            r#"struct Row { value: i64 }
               fn main() -> i64 {
                   let mut row = Row { value: 21 }; let r = &mut row;
                   let v: Option<&Row> = Some(&*r);
                   match v { Some(t) => t.value * 2, None => 9 }
               }"#,
        ),
        (
            true,
            r#"struct Row { value: i64 }
               impl Row {
                   fn sum(&self, x: Option<&Row>, extra: &i64) -> i64 {
                       match x { Some(r) => r.value + self.value + *extra, None => 9 }
                   }
               }
               fn add(a: &Row, b: &mut Row) -> i64 { a.sum(Some(b), &(1 + 2)) }
               fn main() -> i64 { add(&Row { value: 1 }, &mut Row { value: 38 }) }"#,
        ),
        (
            false,
            r#"struct Row { value: i64 }
               impl Row {
                   fn sum(&self, x: Option<&Row>) -> i64 {
                       match x { Some(r) => r.value + self.value, None => 9 }
                   }
               }
               fn add(a: &Row, b: &mut Row) -> i64 { let v = Some(b); a.sum(v) }
               fn main() -> i64 { add(&Row { value: 1 }, &mut Row { value: 41 }) }"#,
        ),
        (
            false,
            r#"struct Row { value: i64 }
               fn main() -> i64 {
                   let mut row = Row { value: 21 }; let r = &mut row;
                   let v: Option<Row> = Some(*r);
                   match v { Some(t) => t.value * 2, None => 9 }
               }"#,
        ),
    ]);
}

#[test]
fn rust_borrowed_record_parameters_preserve_caller_storage() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("borrowed-record.rs");
    for body in [
        "fn main()->i64{let mut rows=[Row{left:3,right:7},Row{left:11,right:17}];for row in &mut rows{update(row);}rows[0].right+rows[1].right+4}",
        "fn main()->i64{let mut rows=[Row{left:3,right:7},Row{left:11,right:17}];for row in rows.iter_mut(){update(row);}rows[0].right+rows[1].right+4}",
        "fn read(row:&Row)->i64{row.left+row.right}fn main()->i64{let rows=[Row{left:3,right:7},Row{left:11,right:17}];let mut sum=4;for row in rows.iter(){sum+=read(row);}sum}",
        "fn main()->i64{let mut rows=[Row{left:3,right:7},Row{left:11,right:17},Row{left:5,right:13}];for row in &mut rows{if row.left==3{continue;}update(row);break;}rows[0].right+rows[1].right+rows[2].right-6}",
        "fn apply(rows:&mut[Row;2]){for row in rows{update(row);}}fn main()->i64{let mut rows=[Row{left:3,right:7},Row{left:11,right:17}];apply(&mut rows);rows[0].right+rows[1].right+4}",
        "fn apply(rows:&mut[Row])->i64{for row in &mut *rows{update(row);}let mut sum=4;for row in &*rows{sum+=row.right;}sum}fn main()->i64{let mut rows=[Row{left:3,right:7},Row{left:11,right:17}];apply(&mut rows)}",
        "fn read(row:&Row)->i64{row.left+row.right}fn sum(rows:&[Row;2])->i64{let mut result=4;for row in rows{result+=read(row);}result}fn main()->i64{let rows=[Row{left:3,right:7},Row{left:11,right:17}];sum(&rows)}",
        "impl Row{fn read(&self)->i64{self.right}}fn main()->i64{let b=Box::new(Row{left:7,right:42});b.read()}",
        "impl Row{fn read(&self)->i64{self.right}}fn get(b:&Box<Row>)->i64{b.read()}fn main()->i64{let b=Box::new(Row{left:7,right:42});get(&b)}",
        "impl Row{fn read(&self)->i64{self.right}}static mut CALLS:i64=0;fn make()->Box<Row>{unsafe{CALLS+=1;}Box::new(Row{left:7,right:41})}fn main()->i64{let result=make().read();result+unsafe{CALLS}}",
        "impl Row{fn read(&self)->i64{self.right}}trait Read{fn read(&self)->i64;}impl Read for Box<Row>{fn read(&self)->i64{42}}fn main()->i64{let b=Box::new(Row{left:3,right:7});b.read()}",
        "fn make()->Box<Row>{Box::new(Row{left:19,right:23})}fn main()->i64{let mut value=make();update(&mut value);value.right}",
        "fn apply<T>(value:&mut Row,unused:T){value.right+=value.left;}fn make()->Box<Row>{Box::new(Row{left:19,right:23})}fn main()->i64{let mut value=make();apply(&mut value,7u8);value.right}",
        "fn make(left:i64,right:i64)->Box<Row>{Box::new(Row{left,right})}fn read(value:&Row)->i64{value.right}fn main()->i64{let mut value=make(19,23);let guard=make(3,7);update(&mut value);read(&value)+guard.right-7}",
        "fn main()->i64{let mut value=Box::<Row>::new(Row{left:19,right:3});value.right=23;update(&mut value);value.right}",
        "type Owned=Box<Row>;fn main()->i64{let mut value=Owned::new(Row{left:19,right:23});update(&mut value);let result=*value;result.right}",
        "fn main()->i64{let row=Row{left:19,right:23};let value=Box::<&Row>::new(&row);value.left+value.right}",
        "fn main()->i64{let mut row=Row{left:19,right:23};let mut value=Box::<&mut Row>::new(&mut row);value.right+=value.left;row.right}",
        "fn read(value:&&Row)->i64{value.left+value.right}fn main()->i64{let row=Row{left:19,right:23};let value=Box::<&Row>::new(&row);read(&value)}",
        "fn apply(value:&mut&mut Row){value.right+=value.left;}fn main()->i64{let mut row=Row{left:19,right:23};let mut value=Box::<&mut Row>::new(&mut row);apply(&mut value);row.right}",
        "fn main()->i64{let mut value=Box::new(Box::new(Row{left:19,right:23}));value.right+=value.left;value.right}",
        "struct Node{value:i64,next:Option<Box<Node>>}fn make()->Box<Node>{Box::new(Node{value:19,next:Some(Box::new(Node{value:23,next:None}))})}fn main()->i64{let node=make();match node.next{Some(tail)=>node.value+tail.value,None=>9}}",
        "fn main()->i64{let value:Option<Box<Row>>=None;match value{Some(row)=>row.left,None=>42}}",
        "static mut CALLS:i64=0;fn make()->Box<Row>{unsafe{CALLS+=1;}Box::new(Row{left:19,right:22})}fn main()->i64{let row=*make();row.left+row.right+unsafe{CALLS}}",
        "fn main()->i64{let value=Box::<i64>::new(42);*value}",
        "fn read(value:&Box<i64>)->i64{**value}fn main()->i64{let value=Box::new(42i64);read(&value)}",
        "fn read(value:&&Box<i64>)->i64{***value}fn main()->i64{let value=Box::new(40i64);let reference=&value;read(&reference)+2}",
        "fn read(value:&Box<Box<Row>>)->i64{(***value).left+(***value).right}fn main()->i64{let value=Box::new(Box::new(Row{left:19,right:23}));read(&value)}",
        "fn take(value:Box<Box<Row>>)->Box<Row>{*value}fn main()->i64{let value=take(Box::new(Box::new(Row{left:19,right:23})));value.left+value.right}",
        "fn read(value:&Box<Row>)->i64{(**value).left+(**value).right}fn main()->i64{let value=Box::new(Row{left:19,right:23});read(&value)}",
        "fn apply(value:&mut Box<Row>){(**value).right+=(**value).left;}fn main()->i64{let mut value=Box::new(Row{left:19,right:23});apply(&mut value);value.right}",
        "static mut CALLS:i64=0;fn reference(value:&Box<Row>)->&Box<Row>{unsafe{CALLS+=1;}value}fn main()->i64{let value=Box::new(Row{left:19,right:40});let result=(&**reference(&value)).right;result+unsafe{CALLS}+1}",
        "fn boxed<T>(value:T)->Box<T>{Box::new(value)}fn main()->i64{let mut value=boxed(Row{left:19,right:23});update(&mut value);value.right}",
        "use std::boxed::Box as Heap;fn main()->i64{let mut value=Heap::new(Row{left:19,right:23});update(&mut value);value.right}",
        "fn main()->i64{let mut value=Row{left:19,right:23};update(&mut value);value.right}",
        "struct Bag{items:Vec<i64>}fn apply(bag:&mut Bag){bag.items[0]+=bag.items[1];}fn main()->i64{let mut bag=Bag{items:vec![19,23]};apply(&mut bag);bag.items[0]}",
        "fn main()->i64{let mut value=Row{left:19,right:23};let alias=&mut value;update(alias);value.right}",
        "struct Outer{guard:i64,row:Row}fn main()->i64{let mut outer=Outer{guard:7,row:Row{left:19,right:23}};update(&mut outer.row);outer.row.right+outer.guard-7}",
        "struct Outer{guard:i64,row:Row}fn relay(outer:&mut Outer){update(&mut outer.row);}fn main()->i64{let mut outer=Outer{guard:7,row:Row{left:19,right:23}};relay(&mut outer);outer.row.right+outer.guard-7}",
        "fn copy(mut value:Row){value.right=0;}fn read(value:&Row)->i64{value.right}fn main()->i64{let mut value=Row{left:19,right:23};update(&mut value);copy(value);read(&value)}",
        "struct Holder<'a>{guard:i64,row:&'a mut Row}fn relay(holder:&mut Holder){update(holder.row);}fn main()->i64{let mut value=Row{left:19,right:23};let mut holder=Holder{guard:7,row:&mut value};relay(&mut holder);holder.row.right+holder.guard-7}",
        "struct Holder<'a>{guard:i64,row:&'a mut Row}fn main()->i64{let mut value=Row{left:19,right:23};let holder=Holder{guard:7,row:&mut value};let guard=holder.guard;holder.row.right+=holder.row.left;value.right+guard-7}",
        "struct Outer{guard:i64,row:Row}fn replace(outer:&mut Outer){outer.row=Row{left:19,right:23};}fn main()->i64{let mut outer=Outer{guard:7,row:Row{left:3,right:5}};replace(&mut outer);outer.row.left+outer.row.right+outer.guard-7}",
        "struct Outer{guard:i64,row:Row}struct Wrap<'a>{outer:&'a mut Outer}fn replace(wrapper:&mut Wrap){wrapper.outer.row=Row{left:19,right:23};}fn main()->i64{let mut outer=Outer{guard:7,row:Row{left:3,right:5}};let mut wrapper=Wrap{outer:&mut outer};replace(&mut wrapper);outer.row.left+outer.row.right+outer.guard-7}",
        "fn relay(value:&mut Row)->&mut Row{while value.left<19{value.left+=1;}value}fn main()->i64{let mut value=Row{left:17,right:23};let alias=relay(&mut value);update(alias);value.right}",
        "struct Outer{guard:i64,row:Row}fn project(outer:&mut Outer)->&mut Row{while outer.row.left<19{outer.row.left+=1;}&mut outer.row}fn main()->i64{let mut outer=Outer{guard:7,row:Row{left:17,right:23}};let alias=project(&mut outer);update(alias);outer.row.right+outer.guard-7}",
        "struct Outer{guard:i64,row:Row}fn apply<T>(row:&mut Row,unused:T){row.right=row.right+row.left;}fn relay(outer:&mut Outer){match outer{Outer{row,guard:_}=>apply(row,7u8)}}fn main()->i64{let mut outer=Outer{guard:7,row:Row{left:19,right:23}};relay(&mut outer);outer.row.right+outer.guard-7}",
        "struct Outer{guard:i64,row:Row}fn apply<T>(row:&mut Row,unused:T){row.right=row.right+row.left;}fn relay(outer:&mut Outer){match outer{Outer{row,guard:_}if row.left==19=>apply(row,7u8),_=>()}}fn main()->i64{let mut outer=Outer{guard:7,row:Row{left:19,right:23}};relay(&mut outer);outer.row.right+outer.guard-7}",
        "struct Outer{guard:i64,row:Row}struct Wrap<'a>{outer:&'a mut Outer}fn apply<T>(row:&mut Row,unused:T){row.right=row.right+row.left;}fn relay(wrapper:&mut Wrap){match wrapper{Wrap{outer:Outer{row,guard:_}}=>apply(row,7u8)}}fn main()->i64{let mut outer=Outer{guard:7,row:Row{left:19,right:23}};let mut wrapper=Wrap{outer:&mut outer};relay(&mut wrapper);outer.row.right+outer.guard-7}",
        "fn read(value:&i64)->i64{*value}fn main()->i64{let row=Row{left:40,right:7};read(&row.left)+2}",
        "fn copy(v:&Option<u16>)->Option<u16>{*v}fn relay(v:Option<u16>)->Option<u16>{copy(&v)}fn main()->i64{match relay(Some(300u16)){Some(n)=>n as i64-258,None=>9}}",
        "fn copy(v:&Option<u16>)->Option<u16>{*v}fn relay(v:Option<u16>)->Option<u16>{copy(&v)}fn main()->i64{match relay(None){Some(_)=>9,None=>42}}",
        "fn read(value:&&i64)->i64{**value}fn main()->i64{let value=40i64;let reference=&value;read(&reference)+2}",
        "fn read(value:&bool)->bool{*value}fn main()->i64{let value=true;if read(&value){42}else{7}}",
        "fn read(value:&f64)->f64{*value}fn main()->i64{let value=40.5f64;if read(&value)+1.5f64==42.0f64{42}else{7}}",
        "static mut CALLS:i64=0;fn reference(value:&i64)->&i64{unsafe{CALLS+=1;}value}fn main()->i64{let value=40i64;let result=*reference(&value);result+unsafe{CALLS}+1}",
        "enum Cell{Number{value:i64},Empty}fn read(cell:&Cell)->i64{match cell{Cell::Number{value}=>*value,Cell::Empty=>7,_=>9}}fn main()->i64{read(&Cell::Number{value:42})}",
    ] {
        let source = format!(
            "#[derive(Clone,Copy)]struct Row{{left:i64,right:i64}}fn update(value:&mut Row){{value.right+=value.left;}}{body}"
        );
        fs::write(&path, &source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            let out = temp_path("borrowed-record-native");
            let report = compile_owned(&default_request(
                path.clone(),
                target,
                Some("main"),
                Some(out.clone()),
            ));
            assert!(report.success, "{source}: {report:?}");
            if target == CompileTarget::Jit {
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(42)),
                    "{source}: {report:?}"
                );
            } else {
                assert_eq!(
                    std::process::Command::new(&out).status().unwrap().code(),
                    Some(42),
                    "{source}"
                );
                fs::remove_file(out).unwrap();
            }
        }
    }
    for source in [
        "struct Row{left:i64,right:i64}fn apply<T>(row:&mut Row,tag:T){row.right=42;}fn main()->i64{let rows=[Row{left:3,right:7}];for row in &rows{apply(row,7u8);}42}",
        "struct Row{n:i64}fn sum(rows:&[Row])->i64{let mut s=0;for row in &rows{s+=row.n;}s}fn main()->i64{sum(&[Row{n:42}])}",
        "struct Row{n:i64}fn apply(rows:&[Row]){for row in &mut *rows{row.n=42;}}fn main()->i64{apply(&[Row{n:7}]);42}",
        "struct Row{left:i64,right:i64}fn apply(rows:&[Row;1]){for row in rows.iter_mut(){row.right=42;}}fn main()->i64{42}",
        "struct Row{left:i64,right:i64}fn main()->i64{let rows=[Row{left:3,right:7}];for row in rows.iter(7){row.right;}42}",
        "struct Row{n:i64}struct Other{n:i64}impl Other{fn read(&self)->i64{self.n}}fn main()->i64{let b=Box::new(Row{n:42});b.read()}",
        "struct Row{n:i64}impl Row{fn read(&self)->i64{self.n}}fn main()->i64{let b=Box::new(Box::new(Row{n:42}));b.read()}",
        "struct Row{n:i64}impl Row{fn read(&mut self)->i64{self.n}}fn get(b:&Box<Row>)->i64{b.read()}fn main()->i64{let b=Box::new(Row{n:42});get(&b)}",
        "struct Row{n:i64}impl Row{fn read(self)->i64{self.n}}fn get(b:&Box<Row>)->i64{b.read()}fn main()->i64{let b=Box::new(Row{n:42});get(&b)}",
        "struct Row{n:i64}trait Read{fn read(&self)->i64;}impl Read for Row{fn read(&self)->i64{self.n}}fn main()->i64{let b=Box::new(Row{n:42});b.read()}",
        "struct Row{n:i64}impl Row{fn read(&self)->i64{self.n}}trait Read{fn read(&self)->i64;}impl Read for Row{fn read(&self)->i64{7}}fn main()->i64{let b=Box::new(Row{n:42});b.read()}",
        "struct Row{n:i64}impl Row{fn read(&self)->i64{self.n}}trait Read{fn read(&self)->i64;}impl Read for Box<Row>{fn read(&self)->i64{7}}trait Peek{fn read(&self)->i64;}impl Peek for Box<Row>{fn read(&self)->i64{11}}fn main()->i64{let b=Box::new(Row{n:42});b.read()}",
        "struct Row{left:i64,right:i64}fn apply(value:&mut Row){value.right=42;}fn main()->i64{let value=Box::new(Row{left:19,right:23});apply(&value);42}",
        "struct Row{left:i64,right:i64}fn main()->i64{let value:Box<Row>=Box::new(&Row{left:19,right:23});42}",
        "struct Row{left:i64,right:i64}fn main()->i64{let value:Box<u32>=Box::<i64>::new(42);42}",
        "struct Row{left:i64,right:i64}fn main()->i64{let value=Box::<Row>::new(42);42}",
        "fn main()->i64{let value=Box::<&i64>::new(42);42}",
        "fn main()->i64{let value=Box::<&mut f64>::new(42.0);42}",
        "struct Row{left:i64,right:i64}fn main()->i64{let value=Box::new::<Row>(Row{left:19,right:23});42}",
        "fn duplicate<T>(value:Box<T>)->(Box<T>,Box<T>){(value,value)}fn main()->i64{let values=duplicate(Box::new(42i64));42}",
        "fn invalid<T>(value:T)->Box<T>{Box::new(1)}fn main()->i64{let value=invalid(true);42}",
        "fn invalid(value:&i64)->Box<&i64>{Box::<&i64>::new(42)}fn main()->i64{42}",
        "fn copy(v:&Option<u16>)->Option<u8>{*v}fn main()->i64{let v=copy(&Some(300u16));42}",
        "fn copy(v:&Option<Box<i64>>)->Option<Box<i64>>{*v}fn main()->i64{let v=copy(&Some(Box::new(7i64)));42}",
        "fn main()->i64{let value:Option<i64>=None;match value{Some(x)if x>0=>x,None=>42}}",
        "fn main()->i64{let value:Option<i64>=Some(7);match value{Some(0)=>42,None=>9}}",
        "struct Row{left:i64,right:i64}struct Outer{row:Row}fn apply<T>(row:&mut Row,unused:T){row.right=row.right+row.left;}fn relay(outer:&Outer){match outer{Outer{row}=>apply(row,7u8)}}fn main()->i64{let outer=Outer{row:Row{left:19,right:23}};relay(&outer);42}",
        "struct Row{left:i64,right:i64}struct Outer{row:Row}struct Wrap<'a>{outer:&'a mut Outer}fn apply<T>(row:&mut Row,unused:T){row.right=row.right+row.left;}fn relay(wrapper:&Wrap){match wrapper{Wrap{outer:Outer{row}}=>apply(row,7u8)}}fn main()->i64{let mut outer=Outer{row:Row{left:19,right:23}};let wrapper=Wrap{outer:&mut outer};relay(&wrapper);42}",
    ] {
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        assert!(
            !report.success && !report.execution_started,
            "{source}: {report:?}"
        );
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn rust_shared_loop_pattern_copies_one_borrow_before_option_construction() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("rust-loop-view.rs");
    let request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
    for target in ["&str", "&&str", "&String", "String", "&u8"] {
        let source = format!(
            r#"fn count(items: &[&str]) -> i64 {{
                let mut total = 0;
                for &item in items {{
                    let view: Option<{target}> = Some(item);
                    total += match view {{ Some(s) => s.len() as i64, None => 90 }};
                }}
                total
            }}
            fn main() -> i64 {{ count(&["cat", "π"]) + 37 }}"#
        );
        fs::write(&path, &source).unwrap();
        let report = compile_owned(&request);
        if target == "&str" {
            assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{report:?}");
        } else {
            assert!(
                !report.success && !report.execution_started,
                "{source}: {report:?}"
            );
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn rust_array_arguments_keep_literal_and_parameter_string_borrows() {
    check_rust_execution_cases(&[
        (
            true,
            r#"fn read(words: [&str; 2]) -> i64 { words[0].len() as i64 * 5 + words[1].len() as i64 }
               fn choose(value: &str) -> i64 { read(["--target", value]) }
               fn main() -> i64 { choose("cp") }"#,
        ),
        (
            false,
            r#"fn read(words: [String; 2]) -> i64 { 42 }
               fn choose(value: &str) -> i64 { read(["--target".to_string(), value]) }
               fn main() -> i64 { choose("cp") }"#,
        ),
    ]);
}

#[test]
fn rust_option_text_only_requires_borrows_on_live_payloads() {
    check_rust_execution_cases(&[
        (
            true,
            "fn check(stop:bool)->bool {
                 let x:Option<String>=if stop{return false}else{None}; x.is_none()
             }
             fn main()->i64{if check(false) && !check(true){42}else{0}}",
        ),
        (
            false,
            "fn check(stop:bool)->bool {
                 let x:Option<String>=if stop{()}else{None}; x.is_none()
             }
             fn main()->i64{if check(false){42}else{0}}",
        ),
        (
            true,
            "fn main()->i64{
                 let s=String::new(); let a:Option<(&String,)>=None;
                 let b:Option<(&String,)>=Some((&s,));
                 if a.is_none() && b.is_some(){42}else{0}
             }",
        ),
        (
            false,
            "fn main()->i64{let s=String::new(); let x:Option<(&String,)>=Some((s,));42}",
        ),
        (
            true,
            r#"fn place(s: &str) -> Option<(&str, Option<&str>)> {
                   if s.is_empty() { None } else { Some((s, None)) }
               }
               fn main() -> i64 {
                   if place("").is_none() && place("root").is_some() { 42 } else { 0 }
               }"#,
        ),
        (
            false,
            r#"fn place(s: &str) -> Option<(&str, Option<&str>)> {
                   Some((s, Some(String::new())))
               }
               fn main() -> i64 { if place("root").is_some() { 42 } else { 0 } }"#,
        ),
    ]);
}

#[test]
fn rust_option_vector_propagation_preserves_the_element_type() {
    check_rust_execution_cases(&[
        (
            true,
            "fn bytes(has:bool)->Option<Vec<u8>>{if has{Some(vec![42u8,11])}else{None}}
             fn first(has:bool)->Option<u8>{let v=bytes(has)?;Some(v[0])}
             fn main()->i64{if first(false).is_some(){return 1;}
                 match first(true){Some(n)=>n as i64,None=>2}}",
        ),
        (
            false,
            "fn first(v:Option<Vec<u16>>)->Option<u8>{let bytes=v?;Some(bytes[0])}
             fn main()->i64{let _=first(None);42}",
        ),
        (
            false,
            "fn first(v:&Option<Vec<u8>>)->Option<u8>{let bytes=v?;Some(bytes[0])}
             fn main()->i64{let _=first(&None);42}",
        ),
    ]);
}

#[test]
fn rust_option_payloads_preserve_reference_depth_and_string_ownership() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("option-borrows.rs");
    let request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
    for (target, input, accepted) in [
        ("&str", "Some(*r)", true),
        ("&str", "Some(&owner)", true),
        ("&str", "Some(&owner[..])", true),
        ("&String", "Some(&x[..])", false),
        ("&String", "Some(&owner[..])", false),
        ("String", "Some(x.to_string())", true),
        ("&&str", "Some(*r)", false),
        ("String", "Some(*r)", false),
        ("&str", "Some(x.to_string())", false),
        ("&String", "Some(x)", false),
        ("&str", "prebuilt", false),
        ("&str", "if true { Some(x) } else { prebuilt }", false),
    ] {
        let source = format!(
            r#"type Text = &'static str;
               fn main() -> i64 {{
                   let x: Text = "catπ";
                   let r: &&str = &x;
                   let owner: String = x.to_string();
                   let prebuilt: Option<&String> = Some(&owner);
                   let view: Option<{target}> = {input};
                   match view {{ Some(s) => s.len() as i64 + 37, None => 9 }}
               }}"#
        );
        fs::write(&path, &source).unwrap();
        let report = compile_owned(&request);
        if accepted {
            assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{report:?}");
        } else {
            assert!(
                !report.success && !report.execution_started,
                "{source}: {report:?}"
            );
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn rust_option_coerces_function_items_only_at_construction() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("option-callback.rs");
    let shape = "struct Shape{decoder:Option<fn(i64)->i64>}fn decode(x:i64)->i64{x+1}";
    for operator in ["", "fn negate(x:i64)->i64{-x}"] {
        for (valid, program) in [
            (
                true,
                "fn main()->i64{let s=Shape{decoder:Some(decode)};match s.decoder{Some(f)=>f(41),None=>9}}",
            ),
            (
                false,
                "fn main()->i64{let d=Some(decode);let s=Shape{decoder:d};42}",
            ),
            (
                false,
                "fn wrong(x:u64)->u64{x}const S:Shape=Shape{decoder:Some(wrong)};fn main()->i64{42}",
            ),
        ] {
            let source = format!("{shape}{operator}{program}");
            fs::write(&path, &source).unwrap();
            let report = compile_owned(&default_request(
                path.clone(),
                CompileTarget::Jit,
                Some("main"),
                None,
            ));
            if valid {
                assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{report:?}");
            } else {
                assert!(
                    !report.success && !report.execution_started,
                    "{source}: {report:?}"
                );
            }
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn rust_mutable_methods_use_the_callers_current_binding_and_reference() {
    check_rust_execution_cases(&[
        (
            true,
            "struct Row{n:i64}impl Row{fn bump(&mut self){self.n+=5;}}fn call(mut row:Row)->i64{let saved={let row=Row{n:17};row.n};row.bump();saved+row.n}fn main()->i64{call(Row{n:20})}",
        ),
        (
            true,
            "struct Row{n:i64}impl Row{fn bump(&mut self){self.n+=5;}}fn main()->i64{let mut row=Row{n:37};let r=&mut row;r.bump();row.n}",
        ),
        (
            true,
            "struct Row{n:i64}impl Row{fn iter(&mut self)->i64{self.n}}fn main()->i64{Row{n:42}.iter()}",
        ),
        (
            true,
            "struct Row{n:i64}impl Row{fn bump(&mut self){self.n+=5;}}struct Parent<'a>{row:&'a mut Row}fn main()->i64{let mut row=Row{n:37};let p=Parent{row:&mut row};p.row.bump();row.n}",
        ),
        (
            true,
            "struct Row{n:i64}impl Row{fn bump(&mut self){self.n+=5;}}fn make()->Option<Row>{Some(Row{n:37})}fn main()->i64{let Some(mut row)=make()else{return 11;};row.bump();row.n}",
        ),
        (
            true,
            "struct Row{n:i64}impl Row{fn bump(&mut self){self.n+=5;}}fn make()->Result<Row,i64>{Ok(Row{n:37})}fn main()->i64{let Ok(mut row)=make()else{return 11;};(&mut row).bump();row.n}",
        ),
        (
            false,
            "struct Row{n:i64}impl Row{fn bump(&mut self){self.n+=5;}}fn main()->i64{let mut row=Row{n:37};let Some(row)=Some(row)else{return 11;};row.bump();row.n}",
        ),
        (
            false,
            "struct Row{n:i64}impl Row{fn bump(&mut self){self.n+=5;}}struct Parent<'a>{row:&'a mut Row}fn main()->i64{let mut row=Row{n:37};let p=&Parent{row:&mut row};p.row.bump();row.n}",
        ),
        (
            false,
            "struct Row{n:i64}impl Row{fn read(&self)->i64{self.n}}fn main()->i64{let row=Row{n:42};(&mut row).read()}",
        ),
        (
            false,
            "struct Row{n:i64}impl Row{fn iter(&mut self)->i64{self.n}}fn main()->i64{let mut row=Row{n:4};let row=Row{n:row.n+7};row.iter()}",
        ),
        (
            false,
            "struct Row{n:i64}impl Row{fn read(&mut self)->i64{self.n}}fn main()->i64{let row=Row{n:42};let mut r=&row;r.read()}",
        ),
        (
            false,
            "struct Row{n:i64}impl Row{fn read(&mut self)->i64{self.n}}fn call(row:Row)->i64{row.read()}fn main()->i64{call(Row{n:42})}",
        ),
    ]);
}

#[test]
fn rust_option_and_then_checks_function_items_and_short_circuits() {
    check_rust_execution_cases(&[
        (
            true,
            "static mut CALLS:i64=0;fn read()->Option<i64>{unsafe{CALLS+=10;}Some(0)}fn next(x:i64)->Option<i64>{unsafe{CALLS+=1;}Some(x+31)}fn main()->i64{let Some(v)=read().and_then(next)else{return 9;};v+unsafe{CALLS}}",
        ),
        (
            true,
            "static mut CALLS:i64=0;fn read()->Option<i64>{unsafe{CALLS+=10;}None}fn next(x:i64)->Option<i64>{unsafe{CALLS+=1;}Some(x)}fn main()->i64{if read().and_then(next).is_none(){32+unsafe{CALLS}}else{9}}",
        ),
        (
            true,
            "fn next(x:u16)->Option<u8>{None}fn main()->i64{let x:Option<u16>=Some(300);if x.and_then(next).is_none(){42}else{9}}",
        ),
        (
            false,
            "fn next(x:u8)->Option<u8>{Some(x)}fn main()->i64{let x:Option<u16>=Some(300);let _=x.and_then(next);42}",
        ),
        (
            false,
            "fn next(x:u16)->Option<u16>{Some(x)}fn main()->i64{let x:Option<u16>=Some(300);let y:Option<u8>=x.and_then(next);42}",
        ),
        (
            false,
            "fn next(x:i64)->i64{x}fn main()->i64{let x:Option<i64>=None;let _=x.and_then(next);42}",
        ),
        (
            false,
            "struct Row{tag:bool,value:i64}fn next(x:i64)->Option<i64>{Some(x)}fn main()->i64{let x=Row{tag:true,value:42};let _=x.and_then(next);42}",
        ),
    ]);
}

#[test]
fn rust_option_and_then_checked_neg_requires_the_exact_signed_item() {
    check_rust_execution_cases(&[
        (
            true,
            r#"static mut CALLS:i64=0;
            fn read(x:i64)->Option<i64>{unsafe{CALLS+=1;}Some(x)}
            fn fold(x:i64)->Option<i64>{read(x).and_then(i64::checked_neg)}
            fn main()->i64{
                let Some(v)=fold(-42)else{return 1;};
                let Some(zero)=fold(0)else{return 2;};
                if fold(i64::MIN).is_some(){return 3;}
                if unsafe{CALLS}!=3{return 4;}
                v+zero
            }"#,
        ),
        (
            true,
            "static mut CALLS:i64=0;fn read()->Option<i64>{unsafe{CALLS+=1;}None}fn main()->i64{if read().and_then(i64::checked_neg).is_none(){41+unsafe{CALLS}}else{9}}",
        ),
        (
            true,
            "type Word=core::primitive::i8;fn fold(x:Option<Word>)->Option<i8>{x.and_then(Word::checked_neg)}fn main()->i64{let Some(v)=fold(Some(-127))else{return 1;};if fold(Some(-128)).is_none(){v as i64-85}else{9}}",
        ),
        (
            true,
            "fn main()->i64{let x:Option<i16>=Some(300);let y:Option<i32>=Some(-342);let Some(a)=x.and_then(i16::checked_neg)else{return 1;};let Some(b)=y.and_then(i32::checked_neg)else{return 2;};a as i64+b as i64}",
        ),
        (
            true,
            "fn main()->i64{let x:Option<isize>=Some(isize::MIN);if x.and_then(core::primitive::isize::checked_neg).is_none(){42}else{9}}",
        ),
        (
            true,
            "mod custom{pub fn checked_neg(x:i64)->Option<i64>{Some(x+2)}}fn main()->i64{let x:Option<i64>=Some(40);let Some(v)=x.and_then(custom::checked_neg)else{return 9;};v}",
        ),
        (
            false,
            "fn main()->i64{let x:Option<i64>=None;let _=x.and_then(i32::checked_neg);42}",
        ),
        (
            false,
            "fn main()->i64{let x:Option<i64>=None;let _=x.and_then(i64::wrapping_neg);42}",
        ),
        (
            false,
            "fn main()->i64{let x:Option<i64>=Some(-42);let _=x.and_then(isize::checked_neg);42}",
        ),
        (
            false,
            "fn main()->i64{let x:Option<u64>=Some(42);let _=x.and_then(i64::checked_neg);42}",
        ),
        (
            false,
            "fn main()->i64{let x:Option<i64>=None;let y:Option<i32>=x.and_then(i64::checked_neg);42}",
        ),
        (
            false,
            "type Wrapped=Result<i64,i64>;fn main()->i64{let x:Option<i64>=None;let _=x.and_then(Wrapped::checked_neg);42}",
        ),
        (
            false,
            "mod core{pub mod primitive{pub struct i64;}}fn main()->i64{let x:Option<i64>=None;let _=x.and_then(core::primitive::i64::checked_neg);42}",
        ),
        (
            false,
            "struct Row{tag:bool,value:i64}fn main()->i64{let x=Row{tag:true,value:-42};let _=x.and_then(i64::checked_neg);42}",
        ),
    ]);
}

#[test]
fn rust_vector_word_appends_evaluate_once_and_grow_the_callers_header() {
    check_rust_execution_cases(&[
        (
            true,
            "static mut CALLS:i64=0;
             fn word()->i32{unsafe{CALLS+=1;}-128}
             fn emit(dst:&mut Vec<u8>, value:u16){dst.extend_from_slice(&value.to_le_bytes());}
             fn bytes()->Vec<u8>{let mut code=Vec::with_capacity(1);code.push(13);
                 emit(&mut code,0x2a00);code.extend_from_slice(&word().to_le_bytes());code}
             fn main()->i64{let v=bytes();if v.len()==7 && v[0]==13 && v[1]==0 && v[3]==128
                 && v[6]==255 && unsafe{CALLS}==1 {v[2]as i64}else{0}}",
        ),
        (
            true,
            "struct Buffer { bytes: Vec<u8> }
             impl Buffer {fn emit(&mut self,n:u32){self.bytes.extend_from_slice(&n.to_le_bytes());}}
             fn main()->i64{let mut b=Buffer{bytes:Vec::with_capacity(1)};
                 b.emit(0x80012a03);b.emit(0x04050607);
                 if b.bytes.len()==8 && b.bytes[3]==128 && b.bytes[4]==7 && b.bytes[7]==4
                 {b.bytes[1]as i64}else{0}}",
        ),
        (
            false,
            "struct Buffer{bytes:Vec<u8>}
             impl Buffer{fn emit(&self,n:u32){self.bytes.extend_from_slice(&n.to_le_bytes());}}
             fn main()->i64{let b=Buffer{bytes:Vec::new()};b.emit(1);42}",
        ),
        (
            false,
            "struct Buffer{bytes:Vec<u8>}
             impl Buffer{fn emit(&mut self,n:u32){self.bytes.extend_from_slice(&n.to_le_bytes());}}
             fn main()->i64{let mut b=Buffer{bytes:vec![42u8]};let first=&b.bytes[0];
                 b.emit(1);*first as i64}",
        ),
        (
            false,
            "struct Buffer{bytes:Vec<u8>}
             fn main()->i64{let mut b=Buffer{bytes:vec![42u8]};let first=&b.bytes[0];
                 b.bytes.push(7);*first as i64}",
        ),
        (
            false,
            "struct Buffer{bytes:Vec<u8>}
             fn main()->i64{let mut b=Buffer{bytes:vec![42u8]};let first=&b.bytes[0];
                 b.bytes[0]=23;*first as i64}",
        ),
        (
            true,
            "struct Buffer{bytes:Vec<u8>,extra:Vec<u8>}
             fn main()->i64{let mut b=Buffer{bytes:vec![42u8],extra:vec![21u8]};
                 let first=&b.bytes[0];b.extra.push(7);let n=*first;b.bytes[0]=23;n as i64}",
        ),
        (
            false,
            "fn main()->i64{let v:Vec<u8>=Vec::new();v.extend_from_slice(&1u32.to_le_bytes());42}",
        ),
        (
            false,
            "fn main()->i64{let mut v:Vec<i8>=Vec::new();v.extend_from_slice(&1u32.to_le_bytes());42}",
        ),
        (
            false,
            "fn main()->i64{let mut v=vec![42u8];let x=&v[0];v.extend_from_slice(&1u32.to_le_bytes());*x as i64}",
        ),
    ]);
}

#[test]
fn rust_slice_extension_preserves_the_source_and_updates_the_owner() {
    check_rust_execution_cases(&[
        (
            true,
            r#"fn write(out:&mut Vec<u8>,name:&str){
                   out.push(name.len() as u8);out.extend_from_slice(name.as_bytes());
               }
               fn main()->i64{let mut v=Vec::<u8>::with_capacity(1);
                   write(&mut v,"π\0*");write(&mut v,"");
                   if v.len()==6 && v[0]==4 && v[1]==207 && v[2]==128 && v[3]==0 && v[5]==0
                       {v[4] as i64}else{1}}"#,
        ),
        (false, r#"fn main()->i64{let mut v=Vec::<i8>::new();let s="*";v.extend_from_slice(s.as_bytes());42}"#),
        (false, r#"fn main()->i64{let v=Vec::<u8>::new();let s="*";v.extend_from_slice(s.as_bytes());42}"#),
        (false, r#"fn main()->i64{let mut v=Vec::<u8>::new();let s=42usize;v.extend_from_slice(s.as_bytes());42}"#),
        (
            true,
            "fn emit(v:&mut Vec<u8>,n:u8){v.extend_from_slice(&[0x0f,n,0xff]);}
             fn main()->i64{let mut v=vec![0x66u8];emit(&mut v,42);v.extend_from_slice(&[]);
                 if v.len()==4 && v[0]==0x66 && v[1]==15 && v[3]==255 {v[2] as i64}else{7}}",
        ),
        (
            true,
            "fn main()->i64{let mut v=Vec::<f64>::with_capacity(1);v.push(-8.25);
                 v.extend_from_slice(&[0.5,7.0,42.75]);
                 if v[0]==-8.25 && v[1]==0.5 && v[2]==7.0 && v[3]==42.75 {42}else{2}}",
        ),
        (
            true,
            "fn main()->i64{let mut v:Vec<u8>=vec![40];v.extend_from_slice(&[v[0],v.len() as u8]);
                 (v[1]+v[2]+1) as i64}",
        ),
        (false, "fn main()->i64{let v:Vec<u8>=vec![];v.extend_from_slice(&[42]);42}"),
        (false, "fn main()->i64{let mut v:Vec<u8>=vec![];v.extend_from_slice(&[1,42i8]);42}"),
        (false, "fn main()->i64{let mut v:Vec<u8>=vec![];v.extend_from_slice(&[256]);42}"),
        (false, "fn main()->i64{let mut v:Vec<u8>=vec![];v.extend_from_slice([42]);42}"),
        (false, "fn main()->i64{let mut v=vec![42u8];let x=&v[0];v.extend_from_slice(&[1]);*x as i64}"),
        (
            true,
            "struct Emitter{bytes:Vec<u8>}
             impl Emitter{fn emit(&mut self,bytes:&[u8]){self.bytes.extend_from_slice(bytes);}}
             fn main()->i64{let mut e=Emitter{bytes:vec![97u8]};let bytes=[0u8,255,2,3,4,5,6,7,8,42];
                  let empty:[u8;0]=[];e.emit(&bytes);e.emit(&[]);e.emit(&empty);e.emit(&bytes);
                  if e.bytes.len()==21 && e.bytes[0]==97 && e.bytes[2]==255 && e.bytes[11]==0
                     && bytes[9]==42 {e.bytes[20] as i64}else{0}}",
        ),
        (
            false,
            "struct Emitter{bytes:Vec<u8>}
             impl Emitter{fn emit(&mut self,bytes:&[u8]){self.bytes.extend_from_slice(bytes);}}
             fn main()->i64{let mut e=Emitter{bytes:Vec::new()};e.emit(&[1i16]);42}",
        ),
        (
            false,
            "struct Emitter{bytes:Vec<u8>}
             impl Emitter{fn emit(&mut self,bytes:&[u8]){self.bytes.extend_from_slice(bytes);}}
             fn main()->i64{let mut e=Emitter{bytes:Vec::new()};e.emit([1u8]);42}",
        ),
        (
            false,
            "struct Emitter{bytes:Vec<u8>}
             impl Emitter{fn emit(&mut self,bytes:&[i8]){self.bytes.extend_from_slice(bytes);}}
             fn main()->i64{let mut e=Emitter{bytes:Vec::new()};e.emit(&[2i8]);42}",
        ),
    ]);
}

#[test]
fn rust_vector_byte_patches_preserve_adjacent_values_and_check_source_types() {
    check_rust_execution_cases(&[
        (
            true,
            "struct Buffer { bytes: Vec<u8> }
             impl Buffer {
                 fn patch(&mut self, off:u32, value:u32) {
                     let data=value.to_le_bytes();
                     self.bytes[off as usize..off as usize+4].copy_from_slice(&data);
                 }
                 fn tag(&mut self, i:usize, value:i16) {
                     self.bytes[i..i+2].copy_from_slice(&value.to_le_bytes());
                 }
             }
             fn main()->i64{let mut b=Buffer{bytes:vec![13u8,12,11,10,9,8,7,6]};
                 b.patch(1,0x812a0304);b.tag(5,-2);
                 if b.bytes.len()==8 && b.bytes[0]==13 && b.bytes[1]==4 && b.bytes[2]==3
                     && b.bytes[4]==129 && b.bytes[5]==254 && b.bytes[6]==255 && b.bytes[7]==6
                 {b.bytes[3]as i64}else{0}}",
        ),
        (
            false,
            "struct Buffer{bytes:Vec<u8>}
             impl Buffer{fn patch(&self,x:u16){self.bytes[0..2].copy_from_slice(&x.to_le_bytes());}}
             fn main()->i64{let b=Buffer{bytes:vec![0u8,1]};b.patch(4);42}",
        ),
        (
            false,
            "struct Buffer{bytes:Vec<u8>}
             impl Buffer{fn patch(&mut self,i:u32,x:u16){self.bytes[i..i+2].copy_from_slice(&x.to_le_bytes());}}
             fn main()->i64{let mut b=Buffer{bytes:vec![0u8,1]};b.patch(0,4);42}",
        ),
    ]);
}

#[test]
fn rust_scalar_option_fallback_checks_width_and_runs_after_the_receiver() {
    check_rust_execution_cases(&[
        (
            true,
            "static mut TRACE:i64=0;
             fn sib(base:u8)->Option<u8>{unsafe{TRACE=TRACE*10+4;}if base==4{Some(0x24)}else{None}}
             fn other()->u8{unsafe{TRACE=TRACE*10+2;}6}
             fn main()->i64{let b=sib(4).unwrap_or(other());let c=sib(1).unwrap_or(6);
                 if unsafe{TRACE}==424 {b as i64+c as i64}else{1}}",
        ),
        (
            false,
            "fn f(n:Option<u8>)->u8{n.unwrap_or(42u16)}fn main()->i64{f(Some(42))as i64}",
        ),
        (
            false,
            "fn f(n:Option<u8>)->u8{n.unwrap_or(256)}fn main()->i64{f(Some(42))as i64}",
        ),
        (
            false,
            "fn f()->Result<Option<u8>,i64>{Ok(Some(42))}fn main()->i64{f().unwrap_or(7)as i64}",
        ),
    ]);
}

#[test]
fn rust_checked_offsets_use_the_source_width_and_signedness() {
    check_rust_execution_cases(&[
        (
            true,
            r#"const INVALID: u32 = 1;
               fn range(start: usize, len: usize, base: usize, size: usize) -> Result<u32,u32> {
                   let offset = start.checked_sub(base).ok_or(INVALID)?;
                   if offset.checked_add(len).is_none_or(|end| end > size) || offset > u32::MAX as usize {
                       return Err(INVALID);
                   }
                   Ok(offset as u32)
               }
               fn main() -> i64 {
                   let a = match range(47, 2, 7, 42) { Ok(x) => x, Err(_) => 0 };
                   let b = match range(6, 0, 7, 42) { Ok(_) => 0, Err(e) => e };
                   let c = match range(8, usize::MAX, 7, 42) { Ok(_) => 0, Err(e) => e };
                   (a + b + c) as i64
               }"#,
        ),
        (
            true,
            r#"static mut TRACE: i64 = 0;
               fn input() -> Option<i64> { unsafe { TRACE = TRACE * 10 + 4; } Some(7) }
               fn code() -> u32 { unsafe { TRACE = TRACE * 10 + 2; } 13 }
               fn f() -> Result<i64,u32> { input().ok_or(code()) }
               fn main() -> i64 { match f() { Ok(n) => if n == 7 { unsafe { TRACE } } else { 1 }, Err(_) => 2 } }"#,
        ),
        (
            false,
            "fn get()->Result<u32,u32>{Ok(42)}
             fn f(n:Option<u32>)->Result<u32,u32>{let x=n.ok_or(get())?;Ok(x)}
             fn main()->i64{match f(Some(42)){Ok(n)=>n as i64,Err(_)=>2}}",
        ),
        (
            true,
            r#"fn size(start: usize, value: &str, extra: &[u8]) -> Option<usize> {
                   start.checked_add(extra.len()).and_then(|n| n.checked_add(value.len()))
               }
               fn main() -> i64 {
                   if size(usize::MAX - 1, "λ", &[]).is_some() { return 1; }
                   size(37, "λ", &[1,2,3]).unwrap_or(0) as i64
               }"#,
        ),
        (
            false,
            r#"fn size(start: u64, text: &str) -> Option<u64> { start.checked_add(text.len()) }
               fn main() -> i64 { size(40, "λ").unwrap_or(0) as i64 }"#,
        ),
        (
            true,
            r#"fn end(start: usize, value: &str) -> Option<usize> {
                   start.checked_add(value.len()).and_then(|n| n.checked_add(7)).map(|n| n & !7)
               }
               fn main() -> i64 {
                   if end(usize::MAX - 7, "x").is_some() { return 1; }
                   (end(31, "λ").unwrap_or(0) + 2) as i64
               }"#,
        ),
        (
            false,
            "fn f(n:Option<usize>)->Option<usize>{n.map(|x| !7u32 & x)}
             fn main()->i64{let _=f(None);42}",
        ),
        (
            true,
            r#"fn fits(count: usize, limit: usize) -> bool {
                   count.checked_mul(8).and_then(|slots| slots.checked_add(16))
                       .is_some_and(|end| end <= limit)
               }
               fn main() -> i64 {
                   if fits(4,47) || !fits(4,48) || fits(usize::MAX/8, usize::MAX) { return 1; }
                   if 0usize.checked_sub(1).is_none_or(|n| n > 8) &&
                      !40usize.checked_add(2).is_none_or(|n| n > 42) { 42 } else { 2 }
               }"#,
        ),
        (
            false,
            "fn f(x:Option<usize>)->bool{x.is_none_or(|n|n>1u64)}fn main()->i64{let _=f(None);42}",
        ),
        (
            false,
            "fn f(x:Option<u8>)->Option<u8>{x.and_then(|n|n+1)}fn main()->i64{let _=f(None);42}",
        ),
        (
            true,
            r#"fn align_up(addr: u64, alignment: u64) -> Option<u64> {
                   addr.checked_add(alignment - 1).map(|value| value & !(alignment - 1))
               }
               fn main() -> i64 {
                   if align_up(u64::MAX, 8).is_some() { return 1; }
                   let Some(a) = align_up(33, 8) else { return 2; };
                   let Some(b) = align_up(2, 2) else { return 3; };
                   (a + b) as i64
               }"#,
        ),
        (
            false,
            "fn f(x:Option<u8>)->Option<u8>{x.map(|v:u16|v as u8)}fn main()->i64{let _=f(None);42}",
        ),
        (
            false,
            "fn f(x:Option<u8>)->Option<u8>{x.map(async |v|v+1)}fn main()->i64{let _=f(None);42}",
        ),
        (
            true,
            r#"fn end(base: usize, count: usize) -> Option<usize> {
                   let bytes = count.checked_mul(8)?;
                   base.checked_add(bytes)
               }
               fn main() -> i64 {
                   if end(1, usize::MAX).is_some() || end(usize::MAX, 1).is_some() { return 1; }
                   if 0usize.checked_sub(1).is_some() || u8::MAX.checked_add(1).is_some() { return 2; }
                   if i16::MIN.checked_rem(-1).is_some() || i8::MIN.checked_neg().is_some() { return 3; }
                   let Some(max) = end(usize::MAX, 0) else { return 4; };
                   let Some(q) = u64::MAX.checked_div(2) else { return 5; };
                   if max != usize::MAX || q != 9223372036854775807u64 { return 6; }
                   let Some(offset) = end(2, 5) else { return 7; }; offset as i64
               }"#,
        ),
        (
            false,
            "fn end(base:usize,n:u64)->Option<usize>{base.checked_add(n)}fn main()->i64{let _=end(41,1);42}",
        ),
        (
            false,
            "fn f()->Result<usize,u8>{Ok(42)}fn main()->i64{let _=f().checked_sub(1);42}",
        ),
    ]);
}

#[test]
fn rust_checked_i64_methods_guard_arithmetic_and_propagate_none() {
    check_rust_execution_cases(&[
        (
            true,
            r#"#[derive(Clone, Copy)] struct Word { reject: i64 }
               impl Word {
                   fn normalize_word(self, x: i64) -> Option<i64> {
                       if x == self.reject { None } else { Some(x) }
                   }
                   fn fold(self, a: i64, b: i64, add: bool) -> Option<i64> {
                       let left = self.normalize_word(a)?;
                       let right = self.normalize_word(b)?;
                       let value = if add { left.checked_add(right)? } else { left.checked_neg()? };
                       Some(value)
                   }
               }
               fn main() -> i64 {
                   let word = Word { reject: 17 };
                   if word.fold(17, 1, true).is_some() || word.fold(1, 17, true).is_some() { return 1; }
                   if word.fold(i64::MAX, 1, true).is_some() || word.fold(i64::MIN, 1, false).is_some() { return 2; }
                   let Some(sum) = word.fold(i64::MIN, i64::MAX, true) else { return 3; };
                   let Some(neg) = word.fold(-43, i64::MIN, false) else { return 4; };
                   sum + neg
               }"#,
        ),
        (
            true,
            r#"fn sum(a: i64, b: i64) -> Option<i64> { let x = a.checked_add(b)?; Some(x) }
               fn equals(a: i64, b: i64, expected: i64) -> bool {
                   let Some(v) = sum(a, b) else { return false; }; v == expected
               }
               fn main() -> i64 {
                   if sum(i64::MAX, 1).is_some() || sum(i64::MIN, -1).is_some() { return 1; }
                   if sum(1, i64::MAX).is_some() || sum(-1, i64::MIN).is_some() { return 2; }
                   if !equals(i64::MAX - 1, 1, i64::MAX) || !equals(i64::MIN + 1, -1, i64::MIN) { return 3; }
                   if !equals(0, i64::MIN, i64::MIN) || !equals(i64::MAX, i64::MIN, -1) { return 4; }
                   if !equals(i64::MAX, 0, i64::MAX) || !equals(i64::MIN, 0, i64::MIN) { return 5; }
                   42
               }"#,
        ),
        (
            true,
            r#"static mut TRACE: i64 = 0;
               fn mark(d: i64, x: i64) -> i64 { unsafe { TRACE = TRACE * 10 + d; } x }
               fn fold(a: Option<i64>, b: i64) -> Option<i64> {
                   let left = a?;
                   let sum = mark(1, left).checked_add(mark(2, b))?;
                   let neg = mark(3, sum).checked_neg()?;
                   Some(mark(4, neg))
               }
               fn main() -> i64 {
                   if fold(None, 1).is_some() || fold(Some(i64::MAX), 1).is_some() { return 1; }
                   if fold(Some(i64::MIN), 0).is_some() { return 2; }
                   let Some(v) = fold(Some(-40), -2) else { return 3; };
                   if unsafe { TRACE } == 121231234 { v } else { 4 }
               }"#,
        ),
        (
            true,
            r#"type Signed = core::primitive::i64;
               fn neg(value: Signed) -> Option<Signed> { Some(value.checked_neg()?) }
               fn add(value: Signed) -> Option<Signed> { value.checked_add(2) }
               fn main() -> i64 {
                   if i64::MIN.checked_neg().is_some() || i64::MAX.checked_add(1).is_some() { return 1; }
                   let Some(lo) = neg(i64::MAX) else { return 2; };
                   let Some(zero) = neg(0) else { return 3; };
                   if lo != i64::MIN + 1 || zero != 0 { return 4; }
                   let Some(answer) = add(40) else { return 5; }; answer
               }"#,
        ),
        (
            true,
            "struct Row{n:i64}impl Row{fn checked_neg(self)->Option<i64>{Some(self.n+2)}}fn main()->i64{let r=Row{n:40};let Some(v)=r.checked_neg()else{return 9;};v}",
        ),
        (
            false,
            "fn f(x:i64,y:u64)->Option<i64>{Some(x.checked_add(y)?)}fn main()->i64{let _=f(20,22);42}",
        ),
        (
            false,
            "fn f(x:i64)->Option<i64>{Some(x.checked_add(1isize)?)}fn main()->i64{let _=f(41);42}",
        ),
        (
            false,
            "fn f(x:i32)->Option<i64>{Some(x.checked_neg()?)}fn main()->i64{let _=f(-42);42}",
        ),
        (
            false,
            "fn f(x:u64)->Option<i64>{Some(x.checked_add(1i64)?)}fn main()->i64{let _=f(41);42}",
        ),
        (
            false,
            "fn f(x:i64)->Option<i32>{x.checked_neg()}fn main()->i64{let _=f(-42);42}",
        ),
        (
            false,
            "fn read()->Result<i64,u8>{Ok(-42)}fn f()->Option<i64>{Some(read().checked_neg()?)}fn main()->i64{let _=f();42}",
        ),
        (
            false,
            "struct Row{n:i64}fn f(x:i64)->Option<i64>{let x=Row{n:x};Some(x.checked_add(2)?)}fn main()->i64{let _=f(40);42}",
        ),
        (
            false,
            "fn f(x:i64)->Option<i64>{Some(x.checked_add()?)}fn main()->i64{let _=f(42);42}",
        ),
        (
            false,
            "fn f(x:i64)->Option<i64>{Some(x.checked_neg::<i64>()?)}fn main()->i64{let _=f(-42);42}",
        ),
        (false, "fn main()->i64{let x:i64=-42;x.checked_neg()?}"),
    ]);
}

#[test]
fn rust_checked_i64_binary_methods_guard_bounds_and_divisors() {
    check_rust_execution_cases(&[
        (
            true,
            r#"#[derive(Clone, Copy)] struct Word { reject: i64 }
               impl Word {
                   fn normalize_word(self, x: i64) -> Option<i64> {
                       if x == self.reject { None } else { Some(x) }
                   }
                   fn fold(self, op: i64, a: i64, b: i64) -> Option<i64> {
                       let left = self.normalize_word(a)?;
                       let right = self.normalize_word(b)?;
                       let value = match op {
                           0 => left.checked_sub(right)?,
                           1 => left.checked_mul(right)?,
                           2 => left.checked_div(right)?,
                           _ => left.checked_rem(right)?,
                       };
                       Some(value)
                   }
               }
               fn main() -> i64 {
                   let w = Word { reject: 17 };
                   if w.fold(0, 0, i64::MIN).is_some() || w.fold(0, i64::MAX, -1).is_some() { return 1; }
                   if w.fold(0, i64::MIN, 1).is_some() || w.fold(1, 0, 17).is_some() { return 2; }
                   let Some(hi) = w.fold(0, -1, i64::MIN) else { return 3; };
                   let Some(lo) = w.fold(0, -1, i64::MAX) else { return 4; };
                   if hi != i64::MAX || lo != i64::MIN { return 5; }
                   let Some(q) = w.fold(2, -87, 2) else { return 6; };
                   let Some(r) = w.fold(3, -87, 2) else { return 7; };
                   if q != -43 || r != -1 { return 8; }
                   let Some(product) = w.fold(1, 7, 6) else { return 9; }; product
               }"#,
        ),
        (
            true,
            r#"fn product(a: i64, b: i64) -> Option<i64> { a.checked_mul(b) }
               fn equals(a: i64, b: i64, expected: i64) -> bool {
                   let Some(v) = product(a, b) else { return false; }; v == expected
               }
               fn main() -> i64 {
                   if product(i64::MIN, -1).is_some() || product(-1, i64::MIN).is_some() { return 1; }
                   if product(3074457345618258603, 3).is_some() || product(-3074457345618258603, -3).is_some() { return 2; }
                   if product(-4611686018427387905, 2).is_some() || product(2, -4611686018427387905).is_some() { return 3; }
                   if !equals(-4611686018427387904, 2, i64::MIN) || !equals(2, -4611686018427387904, i64::MIN) { return 4; }
                   if !equals(-3074457345618258602, -3, i64::MAX - 1) || !equals(i64::MAX, 1, i64::MAX) { return 5; }
                   if !equals(i64::MIN, 0, 0) || !equals(0, i64::MIN, 0) || !equals(0, 0, 0) { return 6; }
                   42
               }"#,
        ),
        (
            true,
            r#"fn pair(a: i64, b: i64, quotient: i64, remainder: i64) -> bool {
                   let Some(q) = a.checked_div(b) else { return false; };
                   let Some(r) = a.checked_rem(b) else { return false; };
                   q == quotient && r == remainder
               }
               fn main() -> i64 {
                   if i64::MIN.checked_div(-1).is_some() || i64::MIN.checked_rem(-1).is_some() { return 1; }
                   if 7i64.checked_div(0).is_some() || 7i64.checked_rem(0).is_some() { return 2; }
                   if !pair(-7, 3, -2, -1) || !pair(7, -3, -2, 1) || !pair(-7, -3, 2, -1) { return 3; }
                   if !pair(i64::MIN, 1, i64::MIN, 0) || !pair(i64::MIN, i64::MIN, 1, 0) { return 4; }
                   if !pair(i64::MAX, i64::MIN, 0, i64::MAX) || !pair(1, -1, -1, 0) { return 5; }
                   42
               }"#,
        ),
        (
            true,
            r#"static mut TRACE: i64 = 0;
               fn mark(d: i64, x: i64) -> i64 { unsafe { TRACE = TRACE * 10 + d; } x }
               fn trace() -> i64 { let n = unsafe { TRACE }; unsafe { TRACE = 0; } n }
               fn fold(a: i64, b: i64, d: i64, r: i64) -> Option<i64> {
                   let diff = mark(1, a).checked_sub(mark(2, b))?;
                   let product = mark(3, diff).checked_mul(mark(4, 2))?;
                   let q = mark(5, product).checked_div(mark(6, d))?;
                   let rem = mark(7, q).checked_rem(mark(8, r))?;
                   Some(mark(9, rem))
               }
               fn main() -> i64 {
                   if fold(i64::MIN, 1, 0, 0).is_some() || trace() != 12 { return 1; }
                   if fold(i64::MAX, 0, 0, 0).is_some() || trace() != 1234 { return 2; }
                   if fold(1, 1, 0, 0).is_some() || trace() != 123456 { return 3; }
                   if fold(-4611686018427387904, 0, 1, -1).is_some() || trace() != 12345678 { return 4; }
                   let Some(v) = fold(68, 4, 3, 64) else { return 5; };
                   if trace() == 123456789 { v } else { 6 }
               }"#,
        ),
        (
            true,
            "struct Row{n:i64}impl Row{fn checked_div(self,x:i64)->Option<i64>{Some(self.n+x)}}fn main()->i64{let r=Row{n:42};let Some(v)=r.checked_div(0)else{return 9;};v}",
        ),
        (
            false,
            "fn f(x:i64)->Option<i64>{x.checked_sub(1isize)}fn main()->i64{let _=f(43);42}",
        ),
        (
            false,
            "fn f(x:i64,y:u64)->Option<i64>{Some(x.checked_mul(y)?)}fn main()->i64{let _=f(6,7);42}",
        ),
        (
            false,
            "fn f(x:i64)->Option<i64>{Some(x.checked_div()?)}fn main()->i64{let _=f(42);42}",
        ),
        (
            false,
            "fn f(x:i32)->Option<i64>{x.checked_rem(3i64)}fn main()->i64{let _=f(43);42}",
        ),
        (
            false,
            "fn read()->Result<i64,u8>{Ok(2)}fn f(x:i64)->Option<i64>{Some(x.checked_div(read())?)}fn main()->i64{let _=f(84);42}",
        ),
    ]);
}

#[test]
fn rust_option_trimmed_views_do_not_outlive_their_owner() {
    check_rust_execution_cases(&[
        (
            true,
            r#"struct Config { repo_slug: Option<String> }
               impl Config {
                   fn text(&self) -> String {
                       let raw = self.repo_slug.as_deref().unwrap_or("").trim();
                       if raw.is_empty() { return "fallback".to_string(); }
                       raw.to_string()
                   }
               }
               fn main() -> i64 {
                   let a = Config { repo_slug: Some(String::from(" π ")) };
                   let b = Config { repo_slug: None };
                   if a.text() == "π" && b.text() == "fallback" { 42 } else { 0 }
               }"#,
        ),
        (
            false,
            r#"fn stale(x:&Option<String>)->&'static str{
                   let raw=x.as_deref().unwrap_or("").trim(); if raw.is_empty(){return "";} raw
               }
               fn main()->i64{let _=stale(&None);42}"#,
        ),
        (
            false,
            r#"fn main()->i64{
                   let raw=Some(String::from(" tmp ")).as_deref().unwrap_or("").trim();
                   if raw.is_empty(){0}else{42}
               }"#,
        ),
    ]);
}

#[test]
fn rust_option_as_deref_borrows_owned_strings_for_the_consuming_call() {
    check_rust_execution_cases(&[
        (
            true,
            "struct Key { n:i64 } impl Key { fn as_deref<T>(self)->i64 { self.n+2 } } fn main()->i64 { let key=Key{n:40}; key.as_deref::<u8>() }",
        ),
        (
            true,
            r#"fn read(left:i64,s:Option<&str>,right:i64)->i64{let Some(text)=s else{return 3;};left+text.len()as i64+right}fn pass(value:Option<String>)->i64{let bias=30;read(bias,value.as_deref(),5)}fn main()->i64{pass(Some("rust".to_string()))+pass(None)}"#,
        ),
        (
            true,
            r#"type Text=std::string::String;type Maybe=std::option::Option<Text>;type Slice=str;fn read(s:Option<&Slice>)->i64{let Some(v)=s else{return 2;};if v.is_empty(){40}else{1}}fn pass(value:Maybe)->i64{read(value.as_deref())}fn main()->i64{pass(Some("".to_string()))+pass(None)}"#,
        ),
        (
            true,
            r#"struct Error;type R<T>=Result<T,Error>;static mut SCORE:i64=0;
            fn read(s:Option<&str>)->R<()>{if let Some(v)=s{unsafe{SCORE+=v.len()as i64;}}else{unsafe{SCORE+=40;}}Ok(())}
            fn pass(v:Option<String>)->R<()>{read(v.as_deref())}
            fn main()->i64{let _=pass(Some("ok".to_string()));let _=pass(None);unsafe{SCORE}}"#,
        ),
        (
            false,
            "fn read(s:Option<&str>)->i64{42}fn pass(v:Option<i64>)->i64{read(v.as_deref())}fn main()->i64{pass(None)}",
        ),
        (
            false,
            "type Text=String;fn read(s:Option<&Text>)->i64{42}fn pass(v:Option<String>)->i64{read(v.as_deref())}fn main()->i64{pass(None)}",
        ),
        (
            false,
            "type Wrong=Option<Result<String,i64>>;fn read(s:Option<&str>)->i64{42}fn pass(v:Wrong)->i64{read(v.as_deref())}fn main()->i64{pass(None)}",
        ),
        (
            false,
            "fn read(s:Option<&'static str>)->i64{42}fn pass(v:Option<String>)->i64{read(v.as_deref())}fn main()->i64{pass(None)}",
        ),
        (
            false,
            r#"fn echo(s:Option<&str>)->Option<&str>{s}fn pass(v:Option<String>,other:&str)->Option<&str>{echo(v.as_deref())}fn main()->i64{let _=pass(None,"");42}"#,
        ),
        (
            false,
            "fn read(s:Option<&str>)->i64{42}fn make()->Option<String>{None}fn main()->i64{let view=make().as_deref();read(view)}",
        ),
        (
            false,
            "fn read(s:Option<&str>)->i64{42}fn pass(v:Option<String>)->i64{let moved=v;read(v.as_deref())}fn main()->i64{pass(None)}",
        ),
        (
            false,
            "fn read(s:Option<&str>,other:Option<String>)->i64{42}fn pass(v:Option<String>)->i64{read(v.as_deref(),v)}fn main()->i64{pass(None)}",
        ),
        (
            false,
            "fn read(s:Option<&str>)->i64{42}fn pass(v:Option<String>)->i64{read(v.as_deref::<u8>())}fn main()->i64{pass(None)}",
        ),
    ]);
}

fn check_rust_execution_cases(cases: &[(bool, &str)]) {
    let targets = [
        (CompileTarget::Jit, super::jit::host_supports_jit()),
        (
            CompileTarget::Native,
            crate::native_emit::lower::host_supports_native_subset(),
        ),
    ];
    for &(valid, source) in cases {
        let path = temp_path("execution.rs");
        fs::write(&path, source).unwrap();
        for (target, available) in targets {
            if !available {
                continue;
            }
            let out = temp_path("execution-native");
            let report = compile_owned(&default_request(
                path.clone(),
                target,
                Some("main"),
                Some(out.clone()),
            ));
            assert_eq!(report.success, valid, "{source}: {report:?}");
            if !valid {
                assert!(!report.execution_started && !out.exists());
            } else if target == CompileTarget::Jit {
                assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{source}");
            } else {
                assert_eq!(
                    std::process::Command::new(&out).status().unwrap().code(),
                    Some(42),
                    "{source}"
                );
                fs::remove_file(out).unwrap();
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_move_and_borrow_controls_execute_with_the_expected_value() {
    check_rust_execution_cases(&[
        (
            true,
            r#"fn take(value:String){} fn main()->i64 {let a=String::from("gone"); let b=String::from("hi"); take({a}); b.len() as i64+40}"#,
        ),
        (
            true,
            "fn relay(x:&i64)->&i64{x} fn main()->i64{let n=42i64; *relay(&n)}",
        ),
        (
            true,
            "fn add(x:i64)->i64{x+2} fn main()->i64{let n=40u8; add(n as i64)}",
        ),
    ]);
}

#[test]
fn rust_loop_exits_and_back_edges_preserve_bindings_and_moves() {
    check_rust_execution_cases(&[
        (
            true,
            "fn main()->i64{let mut x=1;while x<2{let x=10;break;}x=42;x}",
        ),
        (
            false,
            "fn main()->i64{let x=1;loop{let mut x=10;break;}x=42;x}",
        ),
        (true, "fn main()->i64{let x:i64;loop{x=42;break;}x}"),
        (true, "fn main()->i64{let x:i64;if true{x=42;}else{x=9;}x}"),
        (false, "fn main()->i64{let x:i64;if false{x=7;}x=42;x}"),
        (false, "fn main()->i64{let x:i64;loop{x=1;break;}x=42;x}"),
        (
            false,
            "fn main()->i64{let x:i64;let mut i=0;while i<2{x=1;i+=1;}42}",
        ),
        (
            false,
            r#"fn take(s:String){}fn main()->i64{let s=String::from("hi");let mut i=0;while i<2{take(s);i+=1;continue;}42}"#,
        ),
        (
            false,
            r#"fn take(s:String){}fn main()->i64{let s=String::from("hi");while true{take(s);break;}take(s);42}"#,
        ),
        (
            true,
            r#"fn take(s:String){}fn main()->i64{let mut s=String::from("hi");let mut i=0;while i<2{take(s);s=String::from("again");i+=1;}take(s);42}"#,
        ),
        (
            false,
            r#"fn main()->i64{let s=String::from("ab");let mut t=String::from("c");t=s;s.len()as i64+40}"#,
        ),
        (
            true,
            r#"fn main()->i64{let mut s=String::from("ab");let t:String;t=s;s=String::from("x");t.len()as i64+40*s.len()as i64}"#,
        ),
        (
            false,
            r#"fn pick(b:bool,s:String,t:String)->i64{let r=if b{&s}else{&t};let u=s;r.len()as i64+40}
               fn main()->i64{pick(false,String::from("x"),String::from("ab"))}"#,
        ),
    ]);
}

#[test]
fn rust_integer_loops_preserve_live_parameters_and_update_order() {
    check_rust_execution_cases(&[
        (
            true,
            "fn score(mut a:i64,mut b:i64,c:i64,d:i64,e:i64,f:i64,mut rounds:i64)->i64 {
                while rounds>0 {
                    a+=4095;
                    b-=4096;
                    if rounds%2==1 { a=a+c*d; } else { b=b+e%f; }
                    rounds-=1;
                }
                a+b
            } fn main()->i64{score(10,11,2,5,11,7,3)}",
        ),
        (
            true,
            "fn sum(mut x:i64)->i64{while x<7{x+=1;}x}
             fn main()->i64{let mut n=0i64;let mut i=0i64;while i<2{n+={n=35;sum(2)};i+=1;}n}",
        ),
    ]);
}

#[test]
fn rust_let_chains_short_circuit_and_scope_each_pattern() {
    check_rust_execution_cases(&[
        (
            true,
            r#"fn label() -> Option<&'static str> { Some("one") }
               fn main() -> i64 {
                   if let Some(s) = label() && let Some(n) = Some(s.len() as i64) && n == 3 {
                       39 + n
                   } else { 9 }
               }"#,
        ),
        (
            true,
            r#"fn main() -> i64 {
                   let n = 37; let mut trace = 0;
                   let result = if let Some(n) = Some(11) && n > 14
                       && let Some(b) = { trace += 100; Some(true) } && b { 9 } else { n };
                   while let Some(k) = Some(5) && trace < 3 && let Some(b) = Some(k == 5) && b {
                       trace += k;
                   }
                   result + trace
               }"#,
        ),
        (
            false,
            r#"fn main() -> i64 {
                   if let Some(n) = Some(11) && let Some(b) = Some(false) && b { n } else { n + 31 }
               }"#,
        ),
    ]);
}

#[test]
fn rust_let_else_preserves_matching_scope_effects_and_divergence() {
    if !super::jit::host_supports_jit() {
        return;
    }
    for source in [
        "struct Pair{x:i64,y:i64}fn main()->i64{let Pair{x,y}=(Pair{x:20,y:22})else{return 9;};x+y}",
        "struct Row{tag:i64,value:i64}fn main()->i64{let Row{tag:0,value}=(Row{tag:1,value:9})else{return 42;};value}",
        "fn main()->i64{let value=41;let (0,value)=(1,9)else{return value+1;};value}",
        r#"enum Item { Use(i64), Other }
        static mut ORDER:i64=0;
        fn read(n:i64)->Option<Item>{unsafe{ORDER=ORDER*10+1;}Some(Item::Use(n))}
        fn main()->i64{
            let item=30;
            let Some(item @ Item::Use(_))=read(item) else{return 9;};
            unsafe{ORDER=ORDER*10+2;}
            match item {Item::Use(n)=>n+unsafe{ORDER},_=>0}
        }"#,
        r#"enum Item { Use(i64), Other }
        fn check(value:Option<Item>,item:i64)->i64{
            let Some(item @ Item::Use(_))=value else{return item;};
            9
        }
        fn main()->i64{check(Some(Item::Other),40)+check(None,2)}"#,
        r#"enum Item { Use(i64), Other }
        fn main()->i64{
            let mut n=0;
            while n<2 {
                n+=1;
                let statement:Option<Item>=Some(Item::Other);
                let Some(item @ Item::Use(_))=&statement else{continue;};
                return 9;
            }
            40+n
        }"#,
        "static mut CALLS:i64=0;fn read()->(i64,i64){unsafe{CALLS+=1;}(0,41)}fn main()->i64{let(0,value)=read()else{return 9;};value+unsafe{CALLS}}",
        "fn main()->i64{let mut n=0;while n<2{n+=1;let(0,value)=(n,9)else{continue;};return value;}42}",
        "enum Node{Number(i64),Ident(String),End}fn read(node:&Node)->i64{let Node::Ident(text)=node else{return 9;};text.len()as i64+40}fn main()->i64{read(&Node::Ident(\"2a\".to_string()))}",
        "enum Node{Number(i64),Ident(String),End}fn read(node:Node)->i64{let Node::Number(value)=node else{return 42;};value}fn main()->i64{read(Node::End)}",
        "enum Node{Data{x:i64,y:i64},End}static mut N:i64=0;fn step()->i64{unsafe{N+=1;N}}fn main()->i64{let Node::Data{x,y}=(Node::Data{y:step(),x:step()})else{return 9;};x*20+y+1}",
        "enum State{Cold=-7,Hot=9}fn main()->i64{match State::Hot{State::Cold=>9,State::Hot=>42,_=>0}}",
        "enum State{Cold=-7,Hot=9}use State::*;fn main()->i64{match State::Hot{Cold=>9,Hot=>42,_=>0}}",
        "enum State{Cold=-7,Hot=9}use State::{Cold,Hot};fn main()->i64{match Hot{Cold=>9,Hot=>42,_=>0}}",
        "enum State{Cold=-7,Hot=9}use State as Mode;fn main()->i64{match Mode::Hot{Mode::Cold=>9,Mode::Hot=>42,_=>0}}",
        "mod states{pub enum State{Cold,Hot}pub use State::*;}use states::*;fn main()->i64{match Hot{Cold=>9,Hot=>42,_=>0}}",
        "enum State{Cold,Hot}use State::Hot as Warm;fn main()->i64{let Warm=State::Cold else{return 42;};9}",
        "enum First{Tag}enum Second{Tag}use First::*;fn main()->i64{use Second::Tag;match Second::Tag{Tag=>42,_=>9}}",
        "enum Outcome{Ok(i64),Err(i64)}use Outcome::*;fn read()->Outcome{Ok(42)}fn main()->i64{match read(){Ok(value)=>value,Err(_)=>9,_=>0}}",
        "enum Outcome{Ok(i64),Err(i64)}use Outcome::*;fn read()->Outcome{Err(42)}fn main()->i64{match read(){Ok(_)=>9,Err(value)=>value,_=>0}}",
        "enum Outcome{Ok(i64),Err(i64)}use Outcome::*;fn main()->i64{let mut result=9;if let Err(value)=Err(42){result=value;}result}",
        "fn read()->Option<u32>{Some(42)}fn main()->i64{let Some(value)=read()else{return 9;};value as i64}",
        "fn read()->Option<u32>{None}fn main()->i64{let Some(value)=read()else{return 42;};value as i64}",
        "fn read()->Option<u32>{Some(0)}fn main()->i64{match read(){None=>9,Some(value)=>value as i64+42,_=>0}}",
        "fn read()->Option<i64>{Some(0)}fn main()->i64{let x=read();if x.is_some(){if x.is_none(){9}else{42}}else{0}}",
        "fn check(x:&Option<i64>)->i64{if x.is_none(){4}else{2}}fn main()->i64{let a:Option<i64>=None;let b:Option<i64>=Some(0);check(&a)*10+check(&b)}",
        "static mut CALLS:i64=0;fn read()->Option<i64>{unsafe{CALLS+=1;}None}fn main()->i64{if read().is_none(){41+unsafe{CALLS}}else{9}}",
        "struct Row{error:Option<i64>}fn check(row:&Row)->i64{if row.error.is_some(){2}else{4}}fn main()->i64{check(&Row{error:None})*10+check(&Row{error:Some(0)})}",
        "struct Part{value:i64}fn read()->Option<Part>{Some(Part{value:42})}fn main()->i64{let x=read();if x.is_none(){return 9;}let Some(part)=x else{return 3;};part.value}",
        "struct Row{tag:bool}impl Row{fn is_some(&self)->bool{!self.tag}}fn main()->i64{let x=Row{tag:false};if x.is_some(){42}else{9}}",
        "use core::option::Option::{Some as Present,None as Empty};type Maybe=Option<u32>;fn read()->Maybe{Present(42)}fn main()->i64{match read(){Empty=>9,Present(value)=>value as i64,_=>0}}",
        "fn read()->Option<Option<u32>>{Some(Some(42))}fn main()->i64{match read(){Some(Some(value))=>value as i64,_=>9}}",
        "fn f<T>(_:&T)->i64{7}fn main()->i64{let v:Option<(Option<i64>,bool)>=Some((Some(1),true));if let Some((None,x))=&v{f(x)}else{42}}",
        "fn f<T>(_:&T)->i64{42}fn main()->i64{let v:Option<(Option<i64>,bool)>=Some((None,true));if let Some((None,x))=&v{f(x)}else{7}}",
        "const flag:bool=false;fn main()->i64{let v:Option<bool>=Some(true);if let Some(FLAG)=&v{if *FLAG && !flag{42}else{9}}else{0}}",
        "mod hidden{const flag:bool=false;pub fn unrelated(){}}use hidden::*;fn main()->i64{let v:Option<bool>=Some(true);if let Some(flag)=&v{if *flag{42}else{9}}else{0}}",
        "mod hidden{#[cfg(custom)]const flag:bool=false;pub fn unrelated(){}}use hidden::*;fn main()->i64{let v:Option<bool>=Some(true);if let Some(flag)=&v{if *flag{42}else{9}}else{0}}",
        "struct S{f:bool}fn main()->i64{let v=S{f:true};match v{S{f:FLAG}=>if FLAG{42}else{9},_=>7}}",
        "const S:bool=false;struct S{f:bool}fn main()->i64{let v=S{f:true};match v{S{f:x}=>if x{42}else{7},_=>7}}",
        "struct Wrapper{inner:Option<Option<i64>>}fn main()->i64{let v=Wrapper{inner:Some(Some(1))};match v{Wrapper{inner:Some(Some(1))}=>42,_=>7}}",
        "struct Wrapper{inner:(Option<i64>,bool)}fn f<T>(_:&T)->i64{7}fn main()->i64{let v:Option<Wrapper>=Some(Wrapper{inner:(Some(1),true)});if let Some(Wrapper{inner:(None,x)})=&v{f(x)}else{42}}",
        "struct Wrapper{inner:(Option<i64>,bool)}fn f<T>(_:&T)->i64{42}fn main()->i64{let v:Option<Wrapper>=Some(Wrapper{inner:(None,true)});if let Some(Wrapper{inner:(None,x)})=&v{f(x)}else{7}}",
        "fn id<T>(value:Option<T>)->Option<T>{value}fn read()->Option<u32>{Some(42)}fn main()->i64{let Some(value)=id(read())else{return 9;};value as i64}",
        "fn relay(v:Option<u16>)->Option<u16>{v}fn main()->i64{let Some(n)=relay(Some(300u16))else{return 9;};if n==300u16{42}else{7}}",
        "fn read(value:Option<u32>)->i64{match value{Some(value)=>value as i64,_=>9}}fn main()->i64{read(Some(42))}",
        "use core::option::Option::*;fn read()->Option<u32>{Some(42)}fn main()->i64{let Some(value)=read()else{return 9;};value as i64}",
        "mod mir{pub type VReg=u32;}use mir::*;fn read()->Result<Option<VReg>,String>{Ok(Some(42))}fn main()->Result<i64,String>{let Some(value)=read()?else{return Ok(9);};Ok(value as i64)}",
        "fn read()->Option<&'static str>{Some(\"2a\")}fn main()->i64{let Some(value)=read()else{return 9;};value.len()as i64+40}",
        "fn read()->Option<&'static str>{None}fn main()->i64{let Some(value)=read()else{return 42;};value.len()as i64}",
        "fn read<'a>(value:&'a str)->Option<&'a str>{Some(value)}fn main()->i64{let Some(value)=read(\"2a\")else{return 9;};value.len()as i64+40}",
        "struct Row{left:i64,right:i64}fn read<'a>(row:&'a Row)->Option<&'a Row>{Some(row)}fn main()->i64{let row=Row{left:19,right:23};let Some(value)=read(&row)else{return 9;};value.left+value.right}",
        "struct Row{left:i64,right:i64}fn read<'a>(row:&'a Row)->Option<&'a Row>{None}fn main()->i64{let row=Row{left:19,right:23};let Some(value)=read(&row)else{return row.left+row.right;};value.right}",
        "struct Row{left:i64,right:i64}fn read<'a>(row:&'a mut Row)->Option<&'a mut Row>{while row.left<19{row.left+=1;}Some(row)}fn main()->i64{let mut row=Row{left:17,right:23};let Some(value)=read(&mut row)else{return 9;};value.right+=value.left;row.right}",
        "mod data{pub struct Row{pub left:i64,pub right:i64}}type Pair=data::Row;fn read<'a>(row:&'a mut Pair)->Option<&'a Pair>{Some(row)}fn main()->i64{let mut row=Pair{left:19,right:23};let Some(value)=read(&mut row)else{return 9;};value.left+value.right}",
        "mod data{pub struct Row{pub x:i64,pub y:i64}}use data::Row as Pair;fn read()->Option<Pair>{Some(data::Row{x:19,y:23})}fn main()->i64{let Some(value)=read()else{return 9;};value.x+value.y}",
        "mod data{pub struct Row{pub x:i64,pub y:i64}}use data::Row as Pair;type Record=(Pair,i64);fn read()->Option<Record>{Some((data::Row{x:13,y:7},22))}fn main()->i64{let Some(value)=read()else{return 9;};value.0.x+value.0.y+value.1}",
        "struct Pair{x:i64,y:i64}fn read()->Option<Pair>{None}fn main()->i64{let Some(value)=read()else{return 42;};value.x+value.y}",
        "struct Row{name:String,items:Vec<i64>}fn read()->Option<Row>{None}fn main()->i64{let Some(value)=read()else{return 42;};value.name.len()as i64+value.items.len()as i64}",
    ] {
        let path = temp_path("owned-let-else.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            let out = temp_path("owned-let-else-native");
            let report = compile_owned(&default_request(
                path.clone(),
                target,
                Some("main"),
                Some(out.clone()),
            ));
            assert!(report.success, "{source}: {report:?}");
            if target == CompileTarget::Jit {
                assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{report:?}");
            } else {
                assert_eq!(
                    std::process::Command::new(&out).status().unwrap().code(),
                    Some(42)
                );
                fs::remove_file(out).unwrap();
            }
        }
        fs::remove_file(path).unwrap();
    }
    for source in [
        "fn main()->i64{let (0,value)=(1,9)else{(0,42)};value}",
        "enum Item{Use(i64)}fn main()->i64{let Some(item @ Item::Use(n))=Some(Item::Use(42))else{return 0;};n}",
        "enum Item{Use(i64)}fn main()->i64{let Some(ref item @ Item::Use(_))=Some(Item::Use(42))else{return 0;};42}",
        "enum Item{Use(i64)}fn main()->i64{let Some(item @ Item::Missing(_))=Some(Item::Use(42))else{return 0;};42}",
        "enum Item{Use(i64)}enum Other{Use(i64)}fn main()->i64{let Some(item @ Other::Use(_))=Some(Item::Use(42))else{return 0;};42}",
        "enum Item{Use(i64)}fn read()->Result<Item,i64>{Ok(Item::Use(42))}fn main()->i64{let Ok(item @ Item::Use(_))=read()else{return 0;};42}",
        "enum Item{Use(i64)}fn main()->i64{let Some(item @ Item::Use(_))=Some(Item::Use(42))else{9};42}",
        "const FLAG:bool=false;fn f<T>(_:&T)->i64{7}fn main()->i64{let v:Option<(Option<i64>,bool)>=Some((Some(1),true));if let Some((Some(x),FLAG))=&v{f(x)}else{42}}",
        "const flag:bool=false;fn f<T>(_:&T)->i64{7}fn main()->i64{let v:Option<(Option<i64>,bool)>=Some((Some(1),false));if let Some((Some(x),flag))=&v{f(x)}else{42}}",
        "mod hidden{pub const flag:bool=false;pub fn unrelated(){}}use hidden::*;fn main()->i64{let v:Option<bool>=Some(true);if let Some(flag)=&v{7}else{0}}",
        "mod hidden{#[cfg(custom)]pub const flag:bool=false;pub fn unrelated(){}}use hidden::*;fn main()->i64{let v:Option<bool>=Some(true);if let Some(flag)=&v{7}else{0}}",
        "const FLAG:bool=false;struct S{f:bool}fn main()->i64{let v=S{f:true};match v{S{f:FLAG}=>7,_=>42}}",
        "enum First{Tag}enum Second{Tag}use First::*;use Second::*;fn main()->i64{match First::Tag{Tag=>9,_=>42}}",
        "enum First{Tag}enum Second{Tag}use First::*;use Second::*;fn main()->i64{if false{match First::Tag{Tag=>9,_=>42};}42}",
        "fn read()->Option<u32>{Some(42u64)}fn main()->i64{let Some(value)=read()else{return 9;};value as i64}",
        "fn main()->i64{match (true,42u32){Some(value)=>value as i64,_=>9}}",
        "fn main()->i64{let x:Option<i64>=None;if x.is_some(1){42}else{9}}",
        "fn read()->Option<&'missing str>{Some(\"x\")}fn main()->i64{let Some(value)=read()else{return 9;};value.len()as i64}",
        "struct Pair{x:i64,y:i64}struct Other{x:i64,y:i64}fn read()->Option<Pair>{Some(Other{x:19,y:23})}fn main()->i64{let Some(value)=read()else{return 9;};value.x+value.y}",
        "struct Row{left:i64,right:i64}struct Other{left:i64,right:i64}fn read<'a>(row:&'a Other)->Option<&'a Row>{Some(row)}fn main()->i64{let row=Other{left:19,right:23};let Some(value)=read(&row)else{return 9;};value.left+value.right}",
        "struct Row{left:i64,right:i64}fn read<'a>(row:&'a Row)->Option<&'a mut Row>{Some(row)}fn main()->i64{let row=Row{left:19,right:23};let Some(value)=read(&row)else{return 9;};value.left+value.right}",
        "struct Row{left:i64,right:i64}fn read<'a>(row:&'a Row)->Option<Row>{Some(row)}fn main()->i64{let row=Row{left:19,right:23};let Some(value)=read(&row)else{return 9;};value.left+value.right}",
        "struct Row{left:i64,right:i64}fn read<'a>(row:Row)->Option<&'a Row>{Some(row)}fn main()->i64{let row=Row{left:19,right:23};let Some(value)=read(row)else{return 9;};value.left+value.right}",
        "struct Row{left:i64,right:i64}fn read<'a>(row:&'a Row)->Option<&'a mut Row>{Some(row)}fn main()->i64{42}",
        "struct Node{next:Node}fn read()->Option<Node>{None}fn main()->i64{let Some(value)=read()else{return 42;};9}",
    ] {
        let path = temp_path("owned-let-else-invalid.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        assert!(
            !report.success && !report.execution_started,
            "{source}: {report:?}"
        );
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_result_let_else_distinguishes_success_from_error_before_binding() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("result-let-else.rs");
    let source = r#"
        mod fs {
            pub fn metadata(path: i64) -> Result<i64, i64> {
                if path == 0 { return Err(0); }
                Ok(path + 1)
            }
            pub struct Entries { pub count: i64 }
            pub fn read_dir(path: i64) -> Result<Entries, i64> {
                if path == 0 { return Err(9); }
                Ok(Entries { count: path })
            }
            pub fn available(entries: &Entries) -> Result<i64, i64> {
                if entries.count < 0 { return Err(0); }
                Ok(entries.count)
            }
        }
        fn is_unix_executable_file(path: i64) -> bool {
            let Ok(meta) = fs::metadata(path) else { return false; };
            meta & 0o111 != 0
        }
        fn count(path: i64) -> i64 {
            let bins = 0;
            let Ok(entries) = fs::read_dir(path) else { return bins; };
            let Ok(bins) = fs::available(&entries) else { return bins + 2; };
            bins
        }
        fn nested(path: i64) -> Result<i64, i64> {
            let Ok(value) = fs::metadata(fs::metadata(path)?) else { return Ok(99); };
            Ok(value)
        }
        fn handle(path: i64) -> i64 {
            let Ok(value) = nested(path) else { return 17; };
            value
        }
        enum Other { Ok(i64), Missing }
        fn other(path: i64) -> Other {
            if path == 0 { return Other::Missing; }
            Other::Ok(path)
        }
        fn custom(path: i64) -> i64 {
            use Other::Ok;
            let Ok(value) = other(path) else { return 19; };
            value
        }
        static mut ORDER: i64 = 0;
        fn mark(digit: i64, value: i64) -> i64 {
            unsafe { ORDER = ORDER * 10 + digit; }
            value
        }
        fn read(n: i64, add: i64) -> core::result::Result<u32, i64> {
            mark(3, 0);
            if n == 11 { return Err(0); }
            Ok((n + add) as u32)
        }
        fn checked(value: i64) -> i64 {
            let Ok(value) = read(mark(1, value), mark(2, 5)) else {
                return mark(4, value + 5);
            };
            mark(5, value as i64)
        }
        fn main() -> i64 {
            if is_unix_executable_file(0) || !is_unix_executable_file(7) { return 7; }
            if count(0) != 0 || count(-1) != 2 || count(13) != 13 { return 10; }
            if handle(0) != 17 || handle(-1) != 99 || handle(5) != 7 { return 11; }
            if custom(0) != 19 || custom(13) != 13 { return 12; }
            let a = checked(21);
            let b = checked(11);
            if unsafe { ORDER } != 12351234 { return 8; }
            let mut n = 0;
            let mut sum = 0;
            while n < 3 {
                n += 1;
                let Ok(step) = fs::metadata(n - 1) else { continue; };
                sum += step;
            }
            if sum != 5 { return 9; }
            a + b
        }
    "#;
    let shadowed = r#"
        enum Other { Ok(i64), Missing }
        fn read() -> Result<Other, i64> { Err(0) }
        fn main() -> i64 {
            let read = || -> Other { Other::Ok(42) };
            let Other::Ok(x) = read() else { return 7; };
            x
        }
    "#;
    for source in [source, shadowed] {
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            let out = temp_path("result-let-else-native");
            let report = compile_owned(&default_request(
                path.clone(),
                target,
                Some("main"),
                Some(out.clone()),
            ));
            assert!(report.success, "{source}: {report:?}");
            if target == CompileTarget::Jit {
                assert!(report.execution_started, "{report:?}");
                assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{report:?}");
            } else {
                let status = std::process::Command::new(&out).status().unwrap();
                fs::remove_file(out).unwrap();
                assert_eq!(status.code(), Some(42));
            }
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn rust_result_let_else_rejects_unproven_calls_and_patterns() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("unproven-result-let-else.rs");
    for source in [
        "fn read()->i64{42}fn main()->i64{let Ok(x)=read()else{return 7;};x}",
        "enum Result{Ok(i64),Err(i64)}fn read()->Result{Result::Ok(42)}fn main()->i64{let Ok(x)=read()else{return 7;};42}",
        "enum Other{Ok(i64)}fn read()->Result<i64,i64>{Ok(42)}fn main()->i64{use Other::Ok;let Ok(x)=read()else{return 7;};42}",
        "enum Other{Ok(i64)}fn read()->Result<Other,i64>{Ok(Other::Ok(42))}fn main()->i64{use Other::Ok;let Ok(x)=read()else{return 7;};x}",
        "struct Ok(i64);fn read()->Result<i64,i64>{Err(0)}fn main()->i64{let Ok(x)=read()else{return 7;};42}",
        "fn read()->Result<i64,i64>{Ok(42)}fn main()->i64{let read=||42;let Ok(x)=read()else{return 7;};42}",
        "fn read()->Result<i64,i64>{Ok(42)}mod fs{pub fn read()->i64{42}}fn main()->i64{let Ok(x)=fs::read()else{return 7;};x}",
        "mod fs{fn read()->Result<i64,i64>{Ok(42)}}fn main()->i64{let Ok(x)=fs::read()else{return 7;};x}",
        "#[cfg(custom)]fn read()->Result<i64,i64>{Ok(42)}fn main()->i64{let Ok(x)=read()else{return 7;};x}",
        "fn read()->Result<i64,i64>{Ok(42)}fn main()->i64{let Ok(x)=read()else{7};x}",
        "fn read()->Result<i64,i64>{Ok(42)}fn main()->i64{let r=read();let Ok(x)=r else{return 7;};x}",
        "fn read()->Result<i64,i64>{Ok(42)}fn main()->i64{let Ok(ref x)=read()else{return 7;};42}",
        "const X:i64=9;fn read()->Result<i64,i64>{Ok(42)}fn main()->i64{let Ok(X)=read()else{return 7;};42}",
        "use std::fs;fn main()->i64{let Ok(meta)=fs::metadata(\".\")else{return 7;};42}",
        "use std::fs;fn main()->i64{let Ok(entries)=fs::read_dir(\".\")else{return 7;};42}",
    ] {
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            let out = temp_path("unproven-result-let-else-native");
            let report = compile_owned(&default_request(
                path.clone(),
                target,
                Some("main"),
                Some(out.clone()),
            ));
            assert!(
                !report.success && !report.execution_started && !out.exists(),
                "{source}: {report:?}"
            );
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn rust_option_string_as_deref_preserves_borrows_and_eager_fallbacks() {
    if !super::jit::host_supports_jit() || !native_backend::native_subset_host_available() {
        return;
    }
    let accepted = [
        r#"fn score(entry:Option<&str>)->i64{let Some(s)=entry else{return 4;};s.len() as i64}
           fn main()->i64{let a:Option<String>=None;let b:Option<String>=Some("λ".to_string());
               score(a.as_deref())*10+score(b.as_deref())}"#,
        r#"struct Identity{module:Option<String>,package:Option<String>}
           struct UnifiedModule{identity:Identity}
           const DEFAULT_MODULE:&str="App";
           impl UnifiedModule{fn effective_module_id<'a>(&'a self,requested:&'a str)->&'a str{
               if requested!="App"{return requested;}
               self.identity.module.as_deref().or(self.identity.package.as_deref()).unwrap_or(requested)}}
           fn main()->i64{let a=UnifiedModule{identity:Identity{module:None,package:Some("pkg".to_string())}};
               let b=UnifiedModule{identity:Identity{module:None,package:None}};
               let c=UnifiedModule{identity:Identity{module:Some("mod".to_string()),package:Some("pkg".to_string())}};
               let owned:String=c.effective_module_id("App").to_string();
               if a.effective_module_id("App")=="pkg" && b.effective_module_id(DEFAULT_MODULE)=="App"
                   && owned=="mod" && a.effective_module_id("other")=="other"{42}else{9}}"#,
        r#"static mut TRACE:i64=0;
           fn step(x:&Option<String>,digit:i64)->&Option<String>{unsafe{TRACE=TRACE*10+digit;}x}
           fn fallback()->&'static str{unsafe{TRACE=TRACE*10+3;}"fallback"}
           fn main()->i64{let x:Option<String>=Some("first".to_string());let y:Option<String>=Some("second".to_string());
               if step(&x,1).as_deref().or(step(&y,2).as_deref()).unwrap_or(fallback())=="first"
                   && unsafe{TRACE==123} && x.is_some(){42}else{9}}"#,
        r#"type Text=std::string::String;type Maybe=Option<Text>;type Slice=str;
           fn read(bias:i64,s:Option<&Slice>,tail:i64)->i64{let Some(text)=s else{return 3;};bias+text.len()as i64+tail}
           fn pass(value:Maybe)->i64{let bias=30;read(bias,value.as_deref(),5)}
           fn main()->i64{pass(Some("rust".to_string()))+pass(None)}"#,
        r#"fn check(x:&mut Option<String>)->i64{if x.as_deref().unwrap_or("missing")==""{42}else{9}}
           fn main()->i64{let mut x:Option<String>=Some("".to_string());check(&mut x)}"#,
        r#"struct InError;type Result<T>=std::result::Result<T,InError>;static mut SCORE:i64=0;
           const DEFAULT_BENCH_METRICS:&str=".brisk/hotreload/metrics/latest.ndjson";
           fn cmd_bench(root:&str,metrics:&str)->Result<()>{
               if root=="root" && metrics==".brisk/hotreload/metrics/latest.ndjson"{unsafe{SCORE=42;}}Ok(())}
           struct Bench{metrics:Option<String>,compare:bool}
           impl Bench{fn execute(self)->Result<()>{match self{Bench{metrics,compare}=>{
               if compare && metrics.is_some(){return Ok(());}let root:String="root".to_string();
               cmd_bench(&root,metrics.as_deref().unwrap_or(DEFAULT_BENCH_METRICS))}}}}
           fn main()->i64{let b=Bench{metrics:None,compare:false};let _=b.execute();unsafe{SCORE}}"#,
        r#"type Name=std::string::String;type Maybe=std::option::Option<Name>;
           fn get()->Maybe{Some("ab".to_string())}
           fn main()->i64{let other:Option<std::path::PathBuf>=None;
               let Some(name)=get() else{return 8;};
               if name=="ab" && "different"!=name && other.is_none(){
                   get().as_deref().unwrap_or("missing").len() as i64+40}else{9}}"#,
        r#"fn check(x:&Option<String>)->bool{x.as_deref().unwrap_or("missing")=="left" && x.is_some()}
           fn main()->i64{let s:String="ok".to_string();let original:Option<&String>=Some(&s);
               let text:Option<&str>=Some(&s);let x:Option<String>=Some("left".to_string());
               let Some(owner)=&x else{return 8;};let borrowed:Option<&String>=Some(owner);
               if owner=="left" && "right"!=owner && original.is_some() && text.is_some()
                   && borrowed.is_some() && check(&x){42}else{9}}"#,
        r#"struct Option{tag:bool,value:i64}impl Option{fn as_deref(&self)->i64{self.value+1}}
           fn main()->i64{let x=Option{tag:false,value:41};x.as_deref()}"#,
        r#"fn len(_: &str)->usize{9}fn is_empty(_: &str)->bool{false}fn to_string(_: &str)->i64{9}
           fn main()->i64{let x:Option<String>=None;let t:String=x.as_deref().unwrap_or("ab").to_string();
               if t=="ab" && x.as_deref().unwrap_or("").is_empty(){
                   x.as_deref().unwrap_or("ab").len()as i64+40}else{9}}"#,
        r#"struct A{v:Option<String>}impl A{fn pick(&self)->&str{self.v.as_deref().unwrap_or("a")}}
           struct B{v:Option<String>}impl B{fn pick(self)->i64{42}}
           fn main()->i64{let a=A{v:None};let b=B{v:None};if a.pick()=="a"{b.pick()}else{9}}"#,
        r#"struct A{}impl A{fn get(&self)->String{"ok".to_string()}}
           fn read(x:Option<String>)->i64{if x.as_deref().unwrap_or("bad")=="ok"{42}else{9}}
           fn main()->i64{let a=A{};let y=a.get();let x=Some(y);read(x)}"#,
        r#"fn main()->i64{let a=Some("owned".to_string());let b=Some("other".to_string());
               let alias=&b;if a.as_deref().or(alias.as_deref()).unwrap_or("bad")=="owned" && b.is_some(){42}else{9}}"#,
        r#"fn main()->i64{let s:String="ok".to_string();let fallback:&str=&s;let x:Option<String>=None;
               if x.as_deref().unwrap_or(fallback)=="ok"{42}else{9}}"#,
        r#"fn float_pass()->f64{1.0f64}fn id<T>(x:T)->T{x}fn take<T>(x:&str,n:T)->T{n}
           fn main()->i64{let x:Option<String>=Some(id::<String>("ok".to_string()));
               let Some(v)=x else{return 7;};let s:String=id(v);let result=take(&s,42i64);
               let y=Some(s);if y.as_deref().unwrap_or("bad")=="ok"{result}else{9}}"#,
        r#"fn get(ok:bool)->Result<String,i64>{if ok{Ok("yes".to_string())}else{Err(3)}}
           fn main()->i64{let Ok(s)=get(true) else{return 7;};let a=Some(s);
               let b=get(false).ok();let c=get(true).ok();
               if a.as_deref().unwrap_or("bad")=="yes" && b.as_deref().is_none()
                   && c.as_deref().unwrap_or("bad")=="yes"{42}else{9}}"#,
    ];
    let refused = [
        r#"fn main()->i64{let x:Option<u32>=Some(2u32);if x.as_deref().is_some(){42}else{9}}"#,
        r#"fn main()->i64{let x:Option<Vec<u8>>=None;if x.as_deref().is_none(){42}else{9}}"#,
        r#"fn main()->i64{let x:Option<Box<i64>>=None;if x.as_deref().is_none(){42}else{9}}"#,
        r#"fn main()->i64{let x:Option<std::path::PathBuf>=None;if x.as_deref().is_none(){42}else{9}}"#,
        r#"fn main()->i64{let x:Option<std::path::PathBuf>=None;let Some(p)=x else{return 42;};
               let y=Some(p);if y.as_deref().unwrap_or("bad")=="bad"{9}else{10}}"#,
        r#"fn main()->i64{let x:Option<std::path::PathBuf>=None;let Some(p)=x else{return 42;};
               let y:Option<String>=Some(p);if y.as_deref().unwrap_or("bad")=="bad"{9}else{10}}"#,
        r#"fn convert(p:std::path::PathBuf)->i64{let y:Option<String>=Some(p);if y.as_deref().is_some(){42}else{9}}
           fn main()->i64{let x:Option<std::path::PathBuf>=None;let Some(p)=x else{return 42;};convert(p)}"#,
        r#"fn main()->i64{let x:Option<Result<String,u8>>=None;if x.as_deref().is_none(){42}else{9}}"#,
        r#"fn unused(_: [i64;1])->f64{1.0f64}fn get()->Result<String,i64>{Ok("ok".to_string())}
           fn main()->i64{let x:Option<String>=Some(get());if x.as_deref().is_some(){42}else{9}}"#,
        r#"fn get()->Result<String,i64>{Ok("ok".to_string())}
           fn main()->i64{let x:Option<String>=Some(if true{get()}else{get()});if x.as_deref().is_some(){42}else{9}}"#,
        r#"fn get()->Result<String,i64>{Ok("ok".to_string())}
           fn main()->i64{let s:String=get();let x=Some(s);if x.as_deref().is_some(){42}else{9}}"#,
        r#"fn main()->i64{let s:String="borrowed";let x=Some(s);if x.as_deref().is_some(){42}else{9}}"#,
        r#"fn main()->i64{let x:Option<String>=Some("ok".to_string());let Some(s)=&x else{return 7;};
               let owned:String="ok".to_string();if s==owned{42}else{9}}"#,
        r#"struct String{value:i64}fn main()->i64{let x:Option<String>=None;if x.as_deref().is_none(){42}else{9}}"#,
        r#"fn main()->i64{let x:Option<String>=Some("borrowed");if x.as_deref().is_some(){42}else{9}}"#,
        r#"fn read(x:Option<String>)->i64{if x.as_deref().is_some(){42}else{9}}
           fn main()->i64{let x=Some("borrowed");read(x)}"#,
        r#"struct A{}impl A{fn get(&self)->&str{"ok"}}
           fn main()->i64{let a=A{};let y=a.get();let x:Option<String>=Some(y);
               if x.as_deref().unwrap_or("bad")=="ok"{42}else{9}}"#,
        r#"fn read(x:Option<String>)->i64{if x.as_deref().is_none(){42}else{9}}
           fn main()->i64{let x:Option<std::path::PathBuf>=None;read(x)}"#,
        r#"struct A{v:Option<String>}fn main()->i64{let x:Option<&str>=Some("ok");
               let a=A{v:x};if a.v.as_deref().is_some(){42}else{9}}"#,
        r#"fn view(x:&Option<String>)->&str{x.as_deref().unwrap_or("ok")}
           fn main()->i64{let x:Option<String>=None;if view(x)=="ok"{42}else{9}}"#,
        r#"fn main()->i64{let x:Option<String>=None;if x.as_deref()==42{9}else{42}}"#,
        r#"fn main()->i64{let x:Option<String>=None;if x.as_deref()=="bad"{9}else{42}}"#,
        r#"fn main()->i64{let x:Option<String>=None;if x.as_deref(1).is_none(){42}else{9}}"#,
        r#"fn main()->i64{let x:Option<String>=None;x.as_deref().unwrap_or(42u32) as i64}"#,
        r#"fn main()->i64{let x:Option<String>=None;let y:Option<u32>=None;if x.as_deref().or(y).is_some(){42}else{9}}"#,
        r#"fn main()->i64{let x:Option<String>=None;let v=x.as_deref();let y:Option<String>=v;if y.is_none(){42}else{9}}"#,
        r#"fn main()->i64{let x:Option<String>=None;let y:Option<&String>=x.as_deref();if y.is_none(){42}else{9}}"#,
        r#"fn main()->i64{let x:Option<String>=None;let y:Option<&mut str>=x.as_deref();if y.is_none(){42}else{9}}"#,
        r#"fn main()->i64{let x:Option<String>=None;let v=x.as_deref().unwrap_or("no");let y:String=v;y.len()as i64+40}"#,
        r#"fn view(x:&Option<String>)->&'static str{x.as_deref().unwrap_or("no").to_string()}
           fn main()->i64{let x:Option<String>=None;view(&x).len()as i64+40}"#,
        r#"struct A{v:Option<String>}impl A{fn view(&self)->&str{self.v.as_deref().unwrap_or("ok")}}
           fn main()->i64{let a=A{v:None};let y:&'static str=a.view().to_string();if y=="ok"{42}else{9}}"#,
        r#"fn f(x:&Option<String>)->&String{x.as_deref().unwrap_or("no")}fn main()->i64{let x:Option<String>=None;f(&x).len()as i64+40}"#,
        r#"type Text=String;fn read(v:Option<&Text>)->i64{42}fn main()->i64{let x:Option<String>=None;read(x.as_deref())}"#,
        r#"fn take<T>(x:Option<&str>,n:T)->T{n}
           fn main()->i64{let x:String="ok".to_string();let v:Option<&String>=Some(&x);take::<i64>(v,42i64)}"#,
        r#"fn main()->i64{let x:Option<String>=None;let y:Option<&str>=Some("bad".to_string());if x.as_deref().or(y).is_some(){42}else{9}}"#,
        r#"fn read(x:&Option<String>)->i64{if x.as_deref().is_some(){42}else{9}}
           fn main()->i64{let x:Option<&str>=Some("ok");read(&x)}"#,
        r#"fn get(x:&Option<String>,n:u32)->i64{if x.as_deref().is_none(){n as i64}else{9}}fn main()->i64{let x:Option<String>=None;get(&x,42u64)}"#,
        r#"fn read(v:Option<&'static str>)->i64{42}fn main()->i64{let x:Option<String>=None;read(x.as_deref())}"#,
        r#"fn echo(v:Option<&str>)->Option<&str>{v}fn pass(x:Option<String>,other:&str)->Option<&str>{echo(x.as_deref())}
           fn main()->i64{let _=pass(None,"");42}"#,
        r#"fn get()->Option<String>{None}fn main()->i64{let view=get().as_deref();if view.is_none(){42}else{9}}"#,
        r#"fn read(v:Option<&str>)->i64{42}fn pass(x:Option<String>)->i64{let moved=x;read(x.as_deref())}fn main()->i64{pass(None)}"#,
        r#"fn read(v:Option<&str>,other:Option<String>)->i64{42}fn pass(x:Option<String>)->i64{read(x.as_deref(),x)}fn main()->i64{pass(None)}"#,
        r#"fn read(v:Option<&str>,other:Option<String>)->i64{42}fn id(x:&Option<String>)->&Option<String>{x}
           fn pass(x:Option<String>)->i64{read(id(&x).as_deref(),x)}fn main()->i64{pass(None)}"#,
        r#"fn main()->i64{let x=Some("ok".to_string());let a=&x;let nested=a;let moved=x;
               if nested.as_deref().unwrap_or("bad")=="ok"{42}else{9}}"#,
        r#"fn main()->i64{let x:Option<String>=None;if true{let alias=&x;let moved=x;
               if alias.as_deref().is_none(){return 42;}}9}"#,
        r#"fn main()->i64{let mut x:Option<String>=Some("ok".to_string());let a=&x;x=None;
               if a.as_deref().unwrap_or("bad")=="ok"{42}else{9}}"#,
        r#"struct Bench{metrics:Option<String>}fn execute(b:Bench)->i64{match b{Bench{metrics}=>{
               let moved=metrics;if metrics.as_deref().is_none(){42}else{9}}}}
           fn main()->i64{execute(Bench{metrics:None})}"#,
        r#"struct Bench{metrics:Option<String>}fn execute(b:Bench)->i64{let moved=b;match b{Bench{metrics}=>{
               if metrics.as_deref().is_none(){42}else{9}}}}
           fn main()->i64{execute(Bench{metrics:None})}"#,
        r#"fn view(x:&Option<String>)->Option<&str>{x.as_deref()}fn read(v:Option<&'static str>)->i64{42}
           fn main()->i64{let x:Option<String>=None;read(view(&x))}"#,
        r#"fn view(x:&Option<String>)->&str{x.as_deref().unwrap_or("hi")}fn read(v:&'static str)->i64{42}
           fn main()->i64{let x:Option<String>=None;read(view(&x))}"#,
        r#"fn view(x:&Option<String>)->&str{x.as_deref().unwrap_or("hi")}fn read(s:&str,x:Option<String>)->i64{42}
           fn main()->i64{let x:Option<String>=None;read(view(&x),x)}"#,
        r#"struct T{a:Option<String>}impl T{fn pick<'a>(&'a self,d:&'a str)->&'a str{self.a.as_deref().unwrap_or(d)}}
           fn read(s:&'static str)->i64{42}fn main()->i64{let t=T{a:None};read(t.pick("hi"))}"#,
        r#"struct T{a:Option<String>}impl T{fn is_some(self)->bool{true}}
           fn main()->i64{let t=T{a:None};let _=t.is_some();if t.a.as_deref().is_none(){42}else{9}}"#,
        r#"struct A{v:Option<String>}impl A{fn pick(&self)->&str{self.v.as_deref().unwrap_or("a")}}
           struct B{v:Option<String>}impl B{fn pick(self)->i64{42}}
           fn main()->i64{let a=A{v:None};let b=B{v:None};if a.pick()=="a"&&b.pick()==42&&b.v.as_deref().is_none(){42}else{9}}"#,
        r#"fn read(v:Option<&str>)->i64{42}fn main()->i64{let x:Option<String>=None;read(x.as_deref::<u8>())}"#,
        r#"fn leak(x:&Option<String>)->&'static str{x.as_deref().unwrap_or("hi")}
           fn main()->i64{let x:Option<String>=None;leak(&x).len()as i64+40}"#,
        r#"fn leak(x:&Option<String>)->&str{let y:Option<String>=None;x.as_deref().or(y.as_deref()).unwrap_or("hi")}
           fn main()->i64{let x:Option<String>=None;leak(&x).len()as i64+40}"#,
        r#"fn leak(x:&Option<String>)->&str{let t="abc".to_string();if x.is_some(){return &t;}
               x.as_deref().unwrap_or("ok")}
           fn main()->i64{let x:Option<String>=None;if leak(&x)=="ok"{42}else{9}}"#,
        r#"fn main()->i64{let s="ab".to_string();let moved=s;let x=Some(s);
               if x.as_deref().unwrap_or("bad")=="ab"{42}else{9}}"#,
        r#"fn leak<'a>(x:&'a Option<String>,mut other:&'a str)->&'a str{
               let s:String="ok".to_string();other=&s;x.as_deref().unwrap_or(other)}
           fn main()->i64{let x:Option<String>=None;if leak(&x,"bad")=="ok"{42}else{9}}"#,
        r#"fn main()->i64{let s="ok".to_string();let fallback:&str=&s;let moved=s;let x=Some("x".to_string());
               if x.as_deref().unwrap_or(fallback)=="x"{42}else{9}}"#,
        r#"fn main()->i64{let mut x:Option<String>=None;let view=x.as_deref().unwrap_or("hi");x=None;view.len()as i64+40}"#,
    ];
    let path = temp_path("option-string.rs");
    let out = temp_path("option-string-native");
    for (source, valid) in accepted
        .into_iter()
        .map(|s| (s, true))
        .chain(refused.map(|s| (s, false)))
    {
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            let report = compile_owned(&default_request(
                path.clone(),
                target,
                Some("main"),
                Some(out.clone()),
            ));
            if !valid {
                assert!(
                    !report.success && !report.execution_started && !out.exists(),
                    "{source}: {report:?}"
                );
                continue;
            }
            assert!(
                report.success && report.degradations.is_empty(),
                "{source}: {report:?}"
            );
            if target == CompileTarget::Jit {
                assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{source}");
            } else {
                assert_eq!(
                    std::process::Command::new(&out).status().unwrap().code(),
                    Some(42),
                    "{source}"
                );
                fs::remove_file(&out).unwrap();
            }
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn rust_ordered_map_aliases_construct_owned_empty_storage() {
    if !super::jit::host_supports_jit() {
        return;
    }
    for source in [
        "type Bindings=std::collections::BTreeMap<(String,String),Result<String,String>>;fn main()->i64{let map=Bindings::new();if map.is_empty() && map.len()==0usize{42}else{9}}",
        "use std::collections::BTreeMap as Ordered;type Bindings<T>=Ordered<(String,String),Result<T,String>>;fn main()->i64{let map=Bindings::<String>::new();if map.is_empty(){42}else{9}}",
        "fn main()->i64{let map=std::collections::BTreeMap::<u64,bool>::new();if map.len()==0usize{42}else{9}}",
        "mod types{pub struct Other;}use crate::types::*;type Bindings=std::collections::BTreeMap<String,Result<String,String>>;fn main()->i64{let map=Bindings::new();if map.is_empty(){42}else{9}}",
        "mod std{pub mod collections{pub struct BTreeMap;}}type Bindings=::std::collections::BTreeMap<String,bool>;fn main()->i64{let map=Bindings::new();if map.is_empty(){42}else{9}}",
    ] {
        let path = temp_path("owned-map.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            let out = temp_path("owned-map-native");
            let report = compile_owned(&default_request(
                path.clone(),
                target,
                Some("main"),
                Some(out.clone()),
            ));
            assert!(report.success, "{source}: {report:?}");
            if target == CompileTarget::Jit {
                assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{report:?}");
            } else {
                assert_eq!(
                    std::process::Command::new(&out).status().unwrap().code(),
                    Some(42)
                );
                fs::remove_file(out).unwrap();
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_stored_results_preserve_the_error_across_calls_and_propagation() {
    check_rust_execution_cases(&[
        (
            true,
            r#"type Answer = Result<i64, i64>;
            fn step(x: Answer) -> Answer { Ok(x? * 3 + 2) }
            fn main() -> i64 {
                let x: Answer = Ok(8);
                let a = match step(x) { Ok(n) => n, Err(_) => 0 };
                match step(Err(6)) { Err(e) => a + e * 2 + 4, Ok(_) => 1 }
            }"#,
        ),
        (
            true,
            r#"fn fail() -> Result<i64,i64> { Err(42) }
            fn step(x: Result<i64,i64>) -> Result<i64,i64> { let n = x?; Ok(n + 1) }
            fn run() -> Result<i64,i64> {
                match step(Ok(fail()?)) { Ok(n) => Ok(n), Err(_) => Ok(9) }
            }
            fn main() -> i64 { match run() { Ok(_) => 3, Err(n) => n } }"#,
        ),
        (
            false,
            "fn f(x:Result<i64,i64>)->Result<i64,u8>{Ok(x?)}
                 fn main()->i64{match f(Ok(42)){Ok(n)=>n,Err(_)=>3}}",
        ),
        (
            false,
            "fn f(x:Result<i64,i64>)->Result<i64,i64>{Ok(x?)}
                 fn main()->i64{match f(Err(42u8)){Ok(n)=>n,Err(e)=>e}}",
        ),
        (
            false,
            "fn f()->Result<i64,i64>{Err(false)}
                 fn main()->i64{match f(){Ok(n)=>n,Err(e)=>e}}",
        ),
        (
            false,
            "fn f(x:Result<i64,i64>)->Result<i64,i64>{Ok(x?)}
                 fn main()->i64{let Err=|e:i64|e;match f(Err(42)){Ok(n)=>n,Err(_)=>0}}",
        ),
    ]);
}

#[test]
fn rust_result_capture_preserves_argument_destinations() {
    check_rust_execution_cases(&[
        (
            true,
            r#"fn plan(h: Option<&str>) -> Result<i64, i64> {
                   if h.is_some() { Ok(40) } else { Err(2) }
               }
               fn pass(h: Option<String>) -> Result<i64, i64> { plan(h.as_deref()) }
               fn main() -> i64 {
                   let a = match pass(Some("yes".to_string())) { Ok(n) => n, Err(_) => 0 };
                   match pass(None) { Err(e) => a + e, Ok(_) => 7 }
               }"#,
        ),
        (
            true,
            r#"type Byte = Option<u8>;
               fn read(base: i64, byte: Byte, flag: Option<bool>) -> Result<i64, i64> {
                   if flag.is_some() { return Err(9); }
                   let Some(n) = byte else { return Err(base); };
                   Ok(base + n as i64)
               }
               fn main() -> i64 {
                   let Ok(a) = read(40, Some(2), None) else { return 1; };
                   let Some(b) = read(a, Some(0), None).ok() else { return 2; };
                   match read(b, None, None) { Ok(_) => 3, Err(e) => e }
               }"#,
        ),
        (
            true,
            r#"static mut ORDER: i64 = 0;
               fn mark(n: i64) -> i64 { unsafe { ORDER = ORDER * 10 + n; } n }
               fn fail() -> Result<i64, i64> { Err(mark(2)) }
               fn take(a: i64, b: Option<i64>, c: i64, d: i64) -> Result<i64, i64> { Ok(mark(4)) }
               fn run() -> Result<i64, i64> {
                   match take(mark(1), None, fail()?, mark(3)) { Ok(v) => Ok(v), Err(_) => Ok(9) }
               }
               fn main() -> i64 {
                   match run() { Err(e) => if e == 2 && unsafe { ORDER } == 12 { 42 } else { 1 }, Ok(_) => 2 }
               }"#,
        ),
        (
            false,
            r#"fn pass(h: Option<String>) -> Result<i64, i64> { Ok(42) }
               fn main() -> i64 { match pass(Some("borrowed")) { Ok(n) => n, Err(_) => 3 } }"#,
        ),
        (
            false,
            "fn read(x:Option<u8>)->Result<i64,i64>{Ok(42)}
             fn main()->i64{match read(Some(2u32)){Ok(n)=>n,Err(_)=>3}}",
        ),
        (
            false,
            "fn read(x:Option<i64>)->Result<i64,i64>{Ok(42)}
             fn main()->i64{let x:Option<u64>=None;let Ok(v)=read(x)else{return 9;};v}",
        ),
    ]);
}

#[test]
fn rust_borrowed_text_consumers_require_the_source_result_destination() {
    check_rust_execution_cases(&[
        (
            true,
            r#"struct Profile { base: i64 }
               impl Profile {
                   fn plan(profile: Self, h: Option<&str>) -> Result<i64, i64> {
                       if h.is_some() { Ok(profile.base) } else { Err(3) }
                   }
               }
               fn pass(h: Option<String>) -> Result<i64, i64> {
                   Profile::plan(Profile { base: 39 }, h.as_deref())
               }
               fn main() -> i64 {
                   let n = match pass(Some("out".to_string())) { Ok(v) => v, Err(_) => 0 };
                   match pass(None) { Err(e) => n + e, Ok(_) => 1 }
               }"#,
        ),
        (
            false,
            "struct Profile; impl Profile {
                 fn plan(h:Option<&str>)->Result<i64,u8>{Err(2u8)}
             }
             fn pass(h:Option<String>)->Result<i64,i64>{let n=Profile::plan(h.as_deref())?;Ok(n)}
             fn main()->i64{match pass(None){Ok(n)=>n,Err(_)=>42}}",
        ),
        (
            true,
            r#"type Answer = Result<bool, i64>;
               fn plan(h: Option<&str>) -> Answer { Ok(h.is_some()) }
               fn pass(h: Option<String>) -> Result<bool, i64> { return plan(h.as_deref()); }
               fn main() -> i64 {
                   match pass(Some("yes".to_string())) { Ok(v) => if v { 42 } else { 1 }, Err(_) => 2 }
               }"#,
        ),
        (
            true,
            r#"fn plan(h: Option<&str>) -> Result<bool, i64> {
                   if h.is_some() { Ok(true) } else { Err(2) }
               }
               fn pass(h: Option<String>) -> Result<i64, i64> {
                   let found = plan(h.as_deref())?;
                   Ok(if found { 40 } else { 9 })
               }
               fn main() -> i64 {
                   let a = match pass(Some("yes".to_string())) { Ok(n) => n, Err(_) => 0 };
                   match pass(None) { Err(e) => a + e, Ok(_) => 7 }
               }"#,
        ),
        (
            true,
            "fn read(h:Option<&str>)->i64{if h.is_none(){42}else{0}}
             fn pass(h:Option<String>)->Result<i64,i64>{Ok(read(h.as_deref()))}
             fn main()->i64{match pass(None){Ok(n)=>n,Err(_)=>1}}",
        ),
        (
            false,
            r#"fn plan(h:Option<&str>)->Result<i64,i64>{Err(1)}
               fn pass(h:Option<String>)->Result<i64,u8>{plan(h.as_deref())}
               fn main()->i64{let h=Some(String::from("w"));let r=pass(h);42}"#,
        ),
        (
            false,
            "fn plan(h:Option<&str>)->Result<i64,i64>{Ok(1)}
             fn pass(h:Option<String>)->Result<u8,i64>{plan(h.as_deref())}
             fn main()->i64{let r=pass(None);42}",
        ),
        (
            false,
            r#"fn plan(h:Option<&str>)->Result<i64,i64>{Ok(1)}
               fn pass(h:Option<String>)->i64{plan(h.as_deref())}
               fn main()->i64{let h=Some(String::from("w"));let r=pass(h);42}"#,
        ),
        (
            false,
            "fn read(h:Option<&str>)->i64{42}
             fn pass(h:Option<String>)->Result<i64,i64>{read(h.as_deref())}
             fn main()->i64{match pass(None){Ok(n)=>n,Err(_)=>1}}",
        ),
        (
            false,
            "fn plan(h:Option<&str>)->Result<i64,i64>{Ok(42)}
             fn pass(h:Option<String>)->Result<i64,i64>{Ok(plan(h.as_deref()))}
             fn main()->i64{match pass(None){Ok(n)=>n,Err(_)=>1}}",
        ),
        (
            false,
            "fn plan(h:Option<&str>)->Result<i64,i64>{Ok(42)}
             fn pass(h:Option<String>)->Result<i64,u8>{let n=plan(h.as_deref())?;Ok(n)}
             fn main()->i64{match pass(None){Ok(n)=>n,Err(_)=>1}}",
        ),
        (
            false,
            "fn plan(h:Option<&str>)->Result<i64,i64>{Err(42u8)}
             fn pass(h:Option<String>)->Result<i64,i64>{plan(h.as_deref())}
             fn main()->i64{match pass(None){Ok(_)=>1,Err(e)=>e}}",
        ),
        (
            false,
            r#"fn plan(h:Option<&str>)->Result<i64,&str>{Err("bad")}
               fn pass(h:Option<String>)->Result<i64,&'static str>{plan(h.as_deref())}
               fn main()->i64{let r=pass(None);42}"#,
        ),
        (
            false,
            "fn plan(h:Option<&str>)->Result<i64,i64>{Ok(42)}
             fn pass(h:Option<String>)->Result<i64,i64>{let moved=h;plan(h.as_deref())}
             fn main()->i64{match pass(None){Ok(n)=>n,Err(_)=>1}}",
        ),
    ]);
}

#[test]
fn rust_direct_record_results_transfer_success_and_discard_only_the_error() {
    check_rust_execution_cases(&[
        (
            true,
            "struct Plan { dual: bool, n: i64 }
             fn plan(h: Option<&str>) -> Result<Plan, i64> { Ok(Plan { dual: h.is_some(), n: 42 }) }
             fn main() -> i64 { match plan(None) { Ok(v) => { let moved = v; if moved.dual { 9 } else { moved.n } }, Err(_) => 8 } }",
        ),
        (
            true,
            "struct ResolvedEmit { dual: bool }
             fn plan(h: Option<&str>) -> Result<ResolvedEmit, String> { Ok(ResolvedEmit { dual: h.is_some() }) }
             fn load(h: Option<String>) -> Result<i64, String> {
                 let v = plan(h.as_deref())?;
                 Ok(if !v.dual { 42 } else { 9 })
             }
             fn main() -> i64 { match load(None) { Ok(n) => n, Err(_) => 8 } }",
        ),
        (
            true,
            r#"struct ResolvedEmit { dual: bool }
               fn plan(h: Option<&str>) -> Result<ResolvedEmit, String> { Ok(ResolvedEmit { dual: h.is_some() }) }
               fn pass(h: Option<String>) -> Result<ResolvedEmit, String> { plan(h.as_deref()) }
               fn rewrap(h: Option<String>) -> Result<ResolvedEmit, String> { let v = plan(h.as_deref())?; Ok(v) }
               fn load(h: Option<String>) -> Result<i64, String> {
                   let v = plan(h.as_deref())?;
                   Ok(if v.dual { 12 } else { 10 })
               }
               fn main() -> i64 {
                   let a = match pass(None) { Ok(v) => if !v.dual { 9 } else { 1 }, Err(_) => 2 };
                   let b = match rewrap(Some(String::from("rp"))) { Ok(v) => if v.dual { 11 } else { 1 }, Err(_) => 3 };
                   let c = match load(None) { Ok(n) => n, Err(_) => 4 };
                   let d = match load(Some(String::from("rp"))) { Ok(n) => n, Err(_) => 5 };
                   if a == 9 && b == 11 && c == 10 && d == 12 { 42 } else { 0 }
               }"#,
        ),
        (
            true,
            r#"struct Plan { amount: i64 }
               fn plan(h:Option<&str>)->Result<Plan,String>{
                   if h.is_none() { return Err(String::from("missing")); }
                   Ok(Plan { amount: 22 })
               }
               fn pass(h:Option<String>)->Result<Plan,String>{plan(h.as_deref())}
               fn load(h:Option<String>)->Result<i64,String>{let v=plan(h.as_deref())?;Ok(v.amount)}
               fn main()->i64{
                   let a=match pass(None){Err(_)=>10,Ok(_)=>1};
                   let b=match load(None){Ok(_)=>2,Err(e)=>if e=="missing" {10}else{3}};
                   match pass(Some(String::from("ok"))){Ok(v)=>a+b+v.amount,Err(_)=>4}
               }"#,
        ),
    ]);
}

#[test]
fn rust_direct_record_results_require_nominal_error_layout_and_move_proofs() {
    check_rust_execution_cases(&[
        (
            false,
            "struct A{n:i64}struct B{n:i64}
            fn plan(h:Option<&str>)->Result<A,String>{Ok(A{n:42})}
            fn pass(h:Option<String>)->Result<B,String>{plan(h.as_deref())}
            fn main()->i64{match pass(None){Ok(v)=>v.n,Err(_)=>1}}",
        ),
        (
            false,
            "struct A{n:i64}struct B{n:i64}
            fn plan()->Result<A,String>{Ok(B{n:42})}
            fn main()->i64{match plan(){Ok(v)=>v.n,Err(_)=>1}}",
        ),
        (
            false,
            "struct A{n:i64}
            fn plan()->Result<A,i64>{let v=A{n:42};Ok(&v)}
            fn main()->i64{match plan(){Ok(v)=>v.n,Err(_)=>1}}",
        ),
        (
            false,
            "struct Any{n:i64}
            fn plan()->Result<Any,i64>{Ok(Any{n:42})}
            fn main()->i64{match plan(){Ok(v)=>v.n,Err(_)=>1}}",
        ),
        (
            false,
            "struct A{n:i64}
            fn plan(h:Option<&str>)->Result<A,u8>{Ok(A{n:42})}
            fn load(h:Option<String>)->Result<i64,i64>{let v=plan(h.as_deref())?;Ok(v.n)}
            fn main()->i64{match load(None){Ok(v)=>v,Err(_)=>1}}",
        ),
        (
            false,
            "struct A{n:i64}
            fn plan(h:Option<&str>)->Result<A,i64>{Ok(A{n:42})}
            fn pass(h:Option<String>)->Result<A,u8>{plan(h.as_deref())}
            fn main()->i64{match pass(None){Ok(v)=>v.n,Err(_)=>1}}",
        ),
        (
            false,
            r#"struct A{n:i64}
            fn plan()->Result<A,String>{if false{return Err("borrowed");}Ok(A{n:42})}
            fn main()->i64{match plan(){Ok(v)=>v.n,Err(_)=>1}}"#,
        ),
        (
            false,
            r#"struct A{n:i64}
            fn plan()->Result<A,&'static str>{Err("borrowed")}
            fn main()->i64{match plan(){Ok(_)=>1,Err(_)=>42}}"#,
        ),
        (
            false,
            "struct A{n:i64}
            fn plan(h:Option<&str>)->Result<A,String>{Ok(A{n:42})}
            fn pass(h:Option<String>)->Result<A,String>{let moved=h;plan(h.as_deref())}
            fn main()->i64{match pass(None){Ok(v)=>v.n,Err(_)=>1}}",
        ),
        (
            false,
            "struct A{n:i64}
            fn plan()->Result<A,i64>{Ok(A{n:42})}
            fn main()->i64{match plan(){Ok(v)=>{let moved=v;v.n},Err(_)=>1}}",
        ),
        (
            false,
            "struct A{n:i64}fn take(v:A)->i64{v.n}
            fn plan(h:Option<&str>)->Result<A,String>{Ok(A{n:42})}
            fn load(h:Option<String>)->Result<i64,String>{let v=plan(h.as_deref())?;take(v);Ok(v.n)}
            fn main()->i64{match load(None){Ok(v)=>v,Err(_)=>1}}",
        ),
        (
            false,
            "struct A{n:i64}
            fn plan()->Result<A,i64>{Ok(A{n:42})}
            fn main()->i64{match plan(){Ok(v)=>{let moved=Some(v);v.n},Err(_)=>1}}",
        ),
        (
            false,
            "struct A{n:i64}fn plan()->Result<A,i64>{Err(42)}
            fn main()->i64{match plan(){Ok(_)=>1,Err(e)=>e}}",
        ),
        (
            false,
            "struct A{n:i64}fn plan()->Result<A,i64>{Ok(A{n:42})}
            fn main()->i64{let r=plan();match plan(){Ok(_)=>r.n,Err(_)=>1}}",
        ),
        (
            false,
            "struct A{n:i64}fn plan()->Result<A,i64>{Ok(A{n:42})}
            fn main()->i64{match plan(){Ok(_)=>plan().n,Err(_)=>1}}",
        ),
        (
            false,
            "struct A{n:i64}async fn plan()->Result<A,i64>{Ok(A{n:42})}
            fn main()->i64{match plan(){Ok(v)=>v.n,Err(_)=>1}}",
        ),
        // A record taken out of a field of a holder moves the holder.
        (
            false,
            "struct A{n:i64}struct H{a:A}
            fn plan()->Result<A,i64>{Ok(A{n:42})}
            fn main()->i64{match plan(){Ok(v)=>{let h=H{a:v};let moved=h.a;h.a.n},Err(_)=>1}}",
        ),
        // A holder that contains a record moves with it.
        (
            false,
            "struct A{n:i64}struct H{a:A}
            fn plan()->Result<A,i64>{Ok(A{n:42})}
            fn main()->i64{match plan(){Ok(v)=>{let h=H{a:v};let moved=h;h.a.n},Err(_)=>1}}",
            ),
            // A holder stays readable while nothing is taken out of it.
            (
            true,
            "struct A{n:i64}struct H{a:A}
            fn plan()->Result<A,i64>{Ok(A{n:42})}
            fn main()->i64{match plan(){Ok(v)=>{let h=H{a:v};h.a.n},Err(_)=>1}}",
            ),
            // A record two holders deep moves the binding that holds the outer one.
            (
            false,
            "struct A{n:i64}struct H{a:A}struct O{h:H}
            fn plan()->Result<A,i64>{Ok(A{n:42})}
            fn main()->i64{match plan(){Ok(v)=>{let o=O{h:H{a:v}};let moved=o.h;o.h.a.n},Err(_)=>1}}",
            ),
        (
            false,
            "struct A{n:&'static str}fn plan()->Result<A,i64>{Err(1)}
            fn main()->i64{match plan(){Ok(_)=>1,Err(_)=>42}}",
        ),
        (
            false,
            "struct A{n:Result<bool,i64>}fn plan()->Result<A,i64>{Err(1)}
            fn main()->i64{match plan(){Ok(_)=>1,Err(_)=>42}}",
        ),
        (
            false,
            "struct A<T>{n:T}fn plan()->Result<A<i64>,i64>{Err(1)}
            fn main()->i64{match plan(){Ok(_)=>1,Err(_)=>42}}",
        ),
        (
            false,
            "struct A{n:i64}impl Drop for A{fn drop(&mut self){}}
            fn plan()->Result<A,i64>{Ok(A{n:42})}
            fn main()->i64{match plan(){Ok(v)=>v.n,Err(_)=>1}}",
        ),
        (
            false,
            "struct A{a:i64,b:i64,c:i64,d:i64,e:i64,f:i64,g:i64,h:i64,i:i64}
            fn plan()->Result<A,i64>{Err(1)}
            fn main()->i64{match plan(){Ok(_)=>1,Err(_)=>42}}",
        ),
    ]);
}

#[test]
fn rust_checked_string_errors_keep_the_conversion_and_propagation_boundaries() {
    check_rust_execution_cases(&[
        (
            true,
            r#"fn next(n:u8)->Result<u8,String>{
                   let b=n.checked_add(1).ok_or_else(||"overflow".to_string())?;Ok(b)
               }
               fn main()->i64{match next(255){Ok(_)=>0,Err(msg)=>if msg=="overflow"{42}else{1}}}"#,
        ),
        (
            false,
            r#"fn next(n:u8)->Result<u8,String>{
                   let b=n.checked_add(1).ok_or_else(||"overflow"tag.to_string())?;Ok(b)
               }
               fn main()->i64{match next(255){Ok(_)=>0,Err(msg)=>if msg=="overflow"{42}else{1}}}"#,
        ),
        (
            false,
            r#"fn byte(n:usize)->Result<u8,String>{
                   let b=u8::try_from(n).map_err(|_|"range"tag)?;Ok(b)
               }
               fn main()->i64{match byte(256){Ok(_)=>0,Err(_)=>42}}"#,
        ),
        (
            false,
            r#"fn byte(n:usize)->Result<u8,String>{
                   let b=u8::try_from(n).map_err(|_|"range"tag.to_string())?;Ok(b)
               }
               fn main()->i64{match byte(256){Ok(_)=>0,Err(_)=>42}}"#,
        ),
        (
            false,
            r#"fn byte(n:usize)->Result<u8,String>{
                   let b=u8::try_from(n).map_err(|_|#[unknown] "range")?;Ok(b)
               }
               fn main()->i64{match byte(256){Ok(_)=>0,Err(_)=>42}}"#,
        ),
        (
            true,
            r#"fn byte(n:usize)->Result<u8,String>{
                   let b=u8::try_from(n).map_err(|_|"too large".to_string())?;
                   let value=b.checked_add(1).ok_or_else(||"overflow".to_string())?;
                   Ok(value)
               }
               fn main()->i64{
                   let a=match byte(39){Ok(n)=>n as i64,Err(_)=>0};
                   let b=match byte(255){Err(msg)=>if msg=="overflow"{1}else{0},Ok(_)=>0};
                   match byte(256){Err(msg)=>if msg=="too large"{a+b+1}else{0},Ok(_)=>3}
               }"#,
        ),
        (
            true,
            r#"fn signed(n:i64)->Result<u8,String>{
                   let b=u8::try_from(n).map_err(|_|"range")?;Ok(b)
               }
               fn main()->i64{
                   let a=match signed(40){Ok(n)=>n as i64,Err(_)=>1};
                   match signed(-1){Err(s)=>if s=="range"{a+2}else{0},Ok(_)=>3}
               }"#,
        ),
        (
            false,
            r#"fn byte(n:usize)->Result<u16,String>{
                   let b=u8::try_from(n).map_err(|_|"range".to_string())?;Ok(b)
               }
               fn main()->i64{match byte(42){Ok(n)=>n as i64,Err(_)=>1}}"#,
        ),
        (
            false,
            r#"fn word()->Result<usize,u8>{Ok(42)}
               fn byte()->Result<u8,String>{
                   let b=u8::try_from(word()).map_err(|_|"bad".to_string())?;Ok(b)
               }
               fn main()->i64{match byte(){Ok(n)=>n as i64,Err(_)=>1}}"#,
        ),
        (
            false,
            r#"trait Other{fn to_string(self)->String;}
               impl Other for &str{fn to_string(self)->String{String::new()}}
               fn byte(n:usize)->Result<u8,String>{
                   let b=u8::try_from(n).map_err(|_|"range".to_string())?;Ok(b)
               }
               fn main()->i64{match byte(256){Ok(_)=>0,Err(_)=>42}}"#,
        ),
        (
            false,
            r#"fn next(n:u64)->Result<u64,String>{
                   let b=n.checked_add(1).ok_or_else(||"overflow".into())?;Ok(b)
               }
               fn main()->i64{match next(41){Ok(n)=>n as i64,Err(_)=>1}}"#,
        ),
    ]);
}

#[test]
fn rust_scalar_string_results_discard_wildcard_errors_and_validate_every_error_path() {
    check_rust_execution_cases(&[
        (
            true,
            r#"fn read(failed:bool)->Result<i64,String>{
                   if failed { return Err("outside λ".into()); }
                   Ok(19)
               }
               fn main()->i64{
                   let a=match read(false){Ok(n)=>n,Err(_)=>0};
                   match read(true){Ok(_)=>0,Err(s)=>if s=="outside λ"{a+23}else{0}}
               }"#,
        ),
        (
            false,
            r#"trait Convert { fn into(self)->String; }
               impl Convert for &str { fn into(self)->String{String::new()} }
               fn read()->Result<i64,String>{Err("ambiguous".into())}
               fn main()->i64{match read(){Ok(n)=>n,Err(_)=>42}}"#,
        ),
        (
            true,
            r#"fn end(base: u64, size: u64) -> Result<u64, String> {
                   let addr = base.checked_add(size).ok_or("end overflow")?;
                   addr.checked_add(7).map(|v| v & !7u64).ok_or_else(|| "align overflow".into())
               }
               fn main() -> i64 {
                   let a = match end(30, 3) { Ok(v) => v, Err(_) => 0 };
                   let b = match end(u64::MAX, 1) { Ok(_) => 0, Err(_) => 1 };
                   let c = match end(u64::MAX, 0) { Ok(_) => 0, Err(_) => 1 };
                   a as i64 + b + c
               }"#,
        ),
        (
            false,
            r#"fn read(x:Option<u8>)->Result<u8,String>{x.ok_or("borrowed")}
               fn main()->i64{match read(Some(42)){Ok(n)=>n as i64,Err(_)=>1}}"#,
        ),
        (
            true,
            r#"type Answer = Result<bool, String>;
               fn plan(h: Option<&str>) -> Answer { Ok(h.is_some()) }
               fn pass(h: Option<String>) -> Result<bool, String> { plan(h.as_deref()) }
               fn main() -> i64 {
                   let a = match pass(None) { Ok(v) => if !v { 20 } else { 1 }, Err(_) => 2 };
                   let b = match pass(Some(String::from("rp"))) { Ok(v) => if v { 22 } else { 3 }, Err(_) => 4 };
                   a + b
               }"#,
        ),
        (
            true,
            r#"fn plan_bool(h: Option<&str>) -> Result<bool, String> { Ok(h.is_some()) }
               fn plan_num(h: Option<&str>) -> Result<i64, String> { Ok(if h.is_some() { 22 } else { 9 }) }
               fn load_bool(h: Option<String>) -> Result<i64, String> {
                   let ok = plan_bool(h.as_deref())?;
                   Ok(if !ok { 20 } else { 5 })
               }
               fn load_num(h: Option<String>) -> Result<i64, String> {
                   let n = plan_num(h.as_deref())?;
                   Ok(if n == 22 { 22 } else { 9 })
               }
               fn main() -> i64 {
                   let a = match load_bool(None) { Ok(n) => n, Err(_) => 1 };
                   let b = match load_num(Some(String::from("rp"))) { Ok(n) => n, Err(_) => 2 };
                   a + b
               }"#,
        ),
        (
            true,
            r#"fn plan(h: Option<&str>) -> Result<i64, String> {
                   if h.is_some() { Ok(22) } else { Err("missing".to_string()) }
               }
               fn pass(h: Option<String>) -> Result<i64, String> { plan(h.as_deref()) }
               fn load(h: Option<String>) -> Result<i64, String> {
                   let n = plan(h.as_deref())?;
                   Ok(n)
               }
               fn after_discard() -> Result<i64, String> {
                   let recovered = match pass(None) { Ok(_) => 0, Err(_) => 10 };
                   let again = match load(None) { Err(_) => 10, Ok(_) => 1 };
                   let live = load(Some(String::from("ok")))?;
                   Ok(recovered + again + live)
               }
               fn main() -> i64 {
                   let total = match after_discard() { Ok(n) => n, Err(_) => 3 };
                   let tail = match pass(None) { Ok(_) => 5, Err(_) => 0 };
                   total + tail
               }"#,
        ),
        (
            true,
            r#"fn plan(h: Option<&str>) -> Result<i64, String> {
                   if false { return Err(String::from("cold")); }
                   Ok(if h.is_some() { 42 } else { 9 })
               }
               fn pass(h: Option<String>) -> Result<i64, String> { plan(h.as_deref()) }
               fn main() -> i64 {
                   match pass(Some(String::from("yes"))) { Ok(n) => n, Err(_) => 8 }
               }"#,
        ),
        (
            true,
            r#"fn plan(h: Option<&str>) -> Result<i64, String> {
                   if h.is_some() { Ok(40) } else { Err("no".to_string()) }
               }
               fn pass(h: Option<String>) -> Result<i64, String> { plan(h.as_deref()) }
               fn main() -> i64 {
                   match pass(None) { Ok(_) => 13, Err(e) => if e == "no" { 42 } else { 9 } }
               }"#,
        ),
        (
            true,
            r#"fn plan(h: Option<&str>) -> Result<i64, String> { Err("no".to_string()) }
               fn pass(h: Option<String>) -> Result<i64, String> { plan(h.as_deref()) }
               fn main() -> i64 { match pass(None) { Ok(_) => 13, Err(_e) => 42 } }"#,
        ),
        (
            true,
            r#"fn main() -> i64 {
                   let r: Result<i64, String> = Ok(42);
                   match r { Ok(n) => n, Err(_) => 8 }
               }"#,
        ),
        (
            true,
            r#"fn step(r: Result<i64, String>) -> Result<i64, String> { Ok(r?) }
               fn main() -> i64 { match step(Ok(42)) { Ok(n) => n, Err(_) => 8 } }"#,
        ),
        (
            true,
            r#"fn step(r: Result<i64, String>) -> Result<i64, String> { Ok(r?) }
               fn main() -> i64 {
                   let r: Result<i64, String> = Err(String::new());
                   let _ = r;
                   let n = match r { Ok(_) => 1, Err(_) => 17 };
                   match step(r) { Err(s) => if s == "" { n+25 } else { 2 }, Ok(_) => 0 }
               }"#,
        ),
        (
            false,
            r#"fn main() -> i64 {
                   let r: Result<i64, String> = Err(String::from("used"));
                   let n = match r { Ok(n) => n, Err(_s) => 42 };
                   let moved = r; n
               }"#,
        ),
        (
            false,
            r#"fn pair(a: Result<i64, String>, b: Result<i64, String>) -> i64 { 42 }
               fn main() -> i64 { let s = String::from("a"); pair(Err(s), Err(s)) }"#,
        ),
        (
            false,
            r#"fn step(r: Result<i64, String>) -> Result<i64, String> {
                   let n = r?; let moved = r; Ok(n)
               }
               fn main() -> i64 { match step(Ok(42)) { Ok(n) => n, Err(_) => 8 } }"#,
        ),
        (
            false,
            r#"fn plan(h: Option<&str>) -> Result<i64, String> {
                   if false { return Err("bad"); }
                   Ok(42)
               }
               fn pass(h: Option<String>) -> Result<i64, String> { plan(h.as_deref()) }
               fn main() -> i64 { match pass(None) { Ok(n) => n, Err(_) => 8 } }"#,
        ),
        (
            false,
            r#"fn plan(h: Option<&str>) -> Result<i64, String> {
                   if false { return Err(h.unwrap()); }
                   Ok(42)
               }
               fn pass(h: Option<String>) -> Result<i64, String> { plan(h.as_deref()) }
               fn main() -> i64 { match pass(None) { Ok(n) => n, Err(_) => 8 } }"#,
        ),
        (
            false,
            r#"fn plan(h: Option<&str>) -> Result<i64, String> {
                   let s = String::from("bad");
                   if false { return Err(&s); }
                   Ok(42)
               }
               fn pass(h: Option<String>) -> Result<i64, String> { plan(h.as_deref()) }
               fn main() -> i64 { match pass(None) { Ok(n) => n, Err(_) => 8 } }"#,
        ),
        (
            false,
            r#"fn helper() -> Result<i64, String> { Err("bad") }
               fn plan(h: Option<&str>) -> Result<i64, String> {
                   if false { return helper(); }
                   Ok(42)
               }
               fn pass(h: Option<String>) -> Result<i64, String> { plan(h.as_deref()) }
               fn main() -> i64 { match pass(None) { Ok(n) => n, Err(_) => 8 } }"#,
        ),
        (
            false,
            r#"fn plan(h: Option<&str>) -> Result<i64, String> {
                   if false { return Err(false); }
                   Ok(42)
               }
               fn pass(h: Option<String>) -> Result<i64, String> { plan(h.as_deref()) }
               fn main() -> i64 { match pass(None) { Ok(n) => n, Err(_) => 8 } }"#,
        ),
        (
            false,
            r#"fn plan(h: Option<&str>) -> Result<i64, String> {
                   if false { return Err(1i64); }
                   Ok(42)
               }
               fn pass(h: Option<String>) -> Result<i64, String> { plan(h.as_deref()) }
               fn main() -> i64 { match pass(None) { Ok(n) => n, Err(_) => 8 } }"#,
        ),
        (
            false,
            r#"fn plan(h: Option<&str>) -> Result<u8, String> { Ok(42) }
               fn pass(h: Option<String>) -> Result<i64, String> { plan(h.as_deref()) }
               fn main() -> i64 { match pass(None) { Ok(n) => n, Err(_) => 8 } }"#,
        ),
        (
            false,
            r#"fn plan(h: Option<&str>) -> Result<i64, String> {
                   if false { return Ok(1u8); }
                   Ok(42)
               }
               fn pass(h: Option<String>) -> Result<i64, String> { plan(h.as_deref()) }
               fn main() -> i64 { match pass(None) { Ok(n) => n, Err(_) => 8 } }"#,
        ),
        (
            false,
            r#"fn plan(h: Option<&str>) -> Result<i64, i64> { Ok(42) }
               fn load(h: Option<String>) -> Result<i64, String> {
                   let n = plan(h.as_deref())?;
                   Ok(n)
               }
               fn main() -> i64 { match load(None) { Ok(n) => n, Err(_) => 8 } }"#,
        ),
        (
            false,
            r#"fn wrong() -> Result<i64, u8> { Err(1) }
               fn plan(h: Option<&str>) -> Result<i64, i64> {
                   if false { let _ = wrong()?; }
                   Ok(42)
               }
               fn pass(h: Option<String>) -> Result<i64, i64> { plan(h.as_deref()) }
               fn main() -> i64 { match pass(None) { Ok(n) => n, Err(_) => 8 } }"#,
        ),
        (
            false,
            r#"fn plan(h: Option<&str>) -> Result<i64, &str> { Ok(42) }
               fn pass(h: Option<String>) -> Result<i64, &'static str> { plan(h.as_deref()) }
               fn main() -> i64 { match pass(None) { Ok(n) => n, Err(_) => 8 } }"#,
        ),
        (
            false,
            r#"struct String;
               fn plan(h: Option<&str>) -> Result<i64, String> { Ok(42) }
               fn pass(h: Option<std::string::String>) -> Result<i64, String> { plan(h.as_deref()) }
               fn main() -> i64 { match pass(None) { Ok(n) => n, Err(_) => 8 } }"#,
        ),
        (
            false,
            r#"fn plan(h: Option<&str>) -> Result<i64, String> { Ok(42) }
               fn pass(h: Option<String>) -> Result<i64, String> { plan(h.as_deref()) }
               fn main() -> i64 { let r = pass(None); 42 }"#,
        ),
    ]);
}

#[test]
fn rust_format_captures_read_text_and_unsigned_indices() {
    check_rust_execution_cases(&[
        (
            true,
            r#"fn main()->i64{
                   let mut text="old";
                   let out=format!("{text}{}", { text="new"; "!" });
                   if out=="new!" {42}else{0}
               }"#,
        ),
        (
            true,
            r#"const PREFIX:&str="array-copy:";
               fn operation(count:usize)->String{format!("{PREFIX}{count}")}
               fn main()->i64{
                   if operation(42)=="array-copy:42" && operation(usize::MAX)=="array-copy:18446744073709551615" {42}else{0}
               }"#,
        ),
        (
            true,
            r#"fn describe(s:String,n:usize)->i64{
                   let text=format!("λ{{{s}}}:{}:{s}",n);
                   if text=="λ{ok}:7:ok" && s=="ok" {42}else{0}
               }
               fn main()->i64{describe(String::from("ok"),7)}"#,
        ),
        (false, r#"fn main()->i64{let text=format!("{missing}");42}"#),
        (false, r#"fn main()->i64{let text=format!("broken {");42}"#),
        (
            false,
            r#"fn main()->i64{let n=2usize;let text=format!("{n:04x}");42}"#,
        ),
        (
            false,
            r#"struct String{n:usize}fn main()->i64{let x=String{n:1};let s=format!("{x}");42}"#,
        ),
    ]);
}

#[test]
fn rust_format_borrows_span_the_whole_call() {
    if !super::jit::host_supports_jit() {
        return;
    }
    // Rust borrows each format! argument until every argument has been
    // evaluated, so a later argument cannot move what an earlier one borrows.
    for source in [
        r#"fn take(s: String) -> String { s }
           fn main() -> i64 {
               let s = String::from("hi");
               let text = format!("{}{}", s, take(s));
               if text == "hihi" { 42 } else { 0 }
           }"#,
        r#"fn take(s: String) -> String { s }
           fn main() -> i64 {
               let s = String::from("hi");
               let r = &s;
               let text = format!("{}{}", r, take(s));
               if text == "hihi" { 42 } else { 0 }
           }"#,
    ] {
        check_rust_refusal(
            source,
            "format! moves `s` in `main` while an earlier argument still borrows it",
            false,
        );
    }
    // Formatting borrows, so the String is still readable once the call ends,
    // also when the call is nested inside a later argument. An owned copy made
    // before the move is the only formatted value.
    check_rust_execution_cases(&[
        (
            true,
            r#"fn main() -> i64 {
               let s = String::from("hi");
               let n = 2usize;
               let text = format!("{}{}", s, n);
               if text == "hi2" && s == "hi" { 42 } else { 0 }
           }"#,
        ),
        (
            true,
            r#"fn take(s: String) -> String { s }
               fn main() -> i64 {
                   let s = String::from("hi");
                   let n = 2usize;
                   let text = format!("{}{}", format!("{}{}", s, n), take(s));
                   if text == "hi2hi" { 42 } else { 0 }
               }"#,
        ),
        (
            true,
            r#"fn take(s: String) -> String { s }
               fn main() -> i64 {
                   let s = String::from("hi");
                   let owned = String::from(&s);
                   let text = format!("{}{}", owned, take(s));
                   if text == "hihi" { 42 } else { 0 }
               }"#,
        ),
    ]);
}

#[test]
fn rust_index_parsing_retains_the_target_width_and_eager_option_argument() {
    check_rust_execution_cases(&[
        (
            true,
            r#"fn read(s:&str)->Option<usize>{let n=s.parse().ok()?; Some(n)}
               fn canonical(s:&str)->Option<usize>{let n=s.parse().ok()?; (s==n.to_string()).then_some(n)}
               fn main()->i64{
                   let a=match read("+17"){Some(n)=>n as i64,None=>1};
                   let b=match canonical("25"){Some(n)=>n as i64,None=>2};
                   if canonical("025").is_none(){a+b}else{0}
               }"#,
        ),
        (
            false,
            r#"fn read(s:&str)->Option<usize>{let n=s.parse::<u32>().ok()?; Some(n)}
               fn main()->i64{let n=read("42");42}"#,
        ),
        (
            false,
            r#"fn read(s:&str)->Option<usize>{let n=s.parse().ok()?; let n=42usize; Some(n)}
               fn main()->i64{let n=read("42");42}"#,
        ),
        (
            true,
            r#"fn length(op:&str)->Option<usize>{
                   let digits=op.strip_prefix("array:")?;
                   let n:usize=digits.parse().ok()?;
                   (digits==n.to_string()).then_some(n)
               }
               fn score(op:&str)->i64{match length(op){Some(n)=>n as i64,None=>3}}
               fn main()->i64{score("array:36")+score("array:036")+score("array:+1")+score("array:0")}"#,
        ),
        (
            true,
            r#"fn read(s:&str)->Option<usize>{s.parse::<usize>().ok()}
               fn main()->i64{
                   let a=match read("+42"){Some(n)=>n as i64,None=>1};
                   match read("18446744073709551616"){Some(_)=>7,None=>a}
               }"#,
        ),
        (
            true,
            r#"const PREFIX:&str="arity:";
               fn decode(op:&str)->Option<usize>{op.strip_prefix(PREFIX)?.parse().ok()}
               fn score(op:&str)->i64{match decode(op){Some(n)=>n as i64,None=>3}}
               fn main()->i64{score("arity:+36")+score("other:1")+score("arity:-1")}"#,
        ),
        (
            true,
            r#"struct Reader{base:i64}
               impl Reader { fn read(&self,s:&str)->Option<usize>{s.parse().ok()} }
               fn main()->i64{let r=Reader{base:2};match r.read("40"){Some(n)=>r.base+n as i64,None=>0}}"#,
        ),
        (
            false,
            r#"fn read(s:&str)->Option<usize>{s.parse::<u32>().ok()}
               fn main()->i64{let n=read("42");42}"#,
        ),
        (
            true,
            r#"static mut TRACE:i64=0;
               fn flag()->bool{unsafe{TRACE=TRACE*10+4;}false}
               fn arg()->i64{unsafe{TRACE=TRACE*10+2;}7}
               fn main()->i64{match flag().then_some(arg()){Some(_)=>9,None=>unsafe{TRACE}}}"#,
        ),
        (
            false,
            r#"fn read(s:&str)->Option<u64>{s.parse::<usize>().ok()}
               fn main()->i64{let n=read("42");42}"#,
        ),
        (
            false,
            r#"fn invalid(n:usize)->Option<u64>{true.then_some(n)}
               fn main()->i64{let v=invalid(3);42}"#,
        ),
    ]);
}

#[test]
fn rust_result_ok_catches_the_receiver_but_not_its_arguments() {
    check_rust_execution_cases(&[
        (
            true,
            r#"fn read(n: i64) -> Result<i64, i64> {
                   if n > 0 { Ok(n) } else { Err(0) }
               }
               fn parse(n: Option<i64>) -> Option<i64> { Some(read(n?).ok()? + 4) }
               fn score(n: Option<i64>) -> i64 {
                   match parse(n) { Some(x) => x, None => 7 }
               }
               fn main() -> i64 { score(Some(24)) + score(Some(0)) + score(None) }"#,
        ),
        (
            true,
            r#"fn read(x: i64) -> Result<i64, i64> {
                   if x > 0 { Ok(x) } else { Err(17) }
               }
               fn test() -> Result<i64, i64> { let v = read(read(0)?).ok(); Ok(9) }
               fn main() -> i64 { let Ok(v) = test() else { return 42; }; v }"#,
        ),
        (
            true,
            r#"fn number(s: &str) -> Option<u64> { Some(u64::from_str_radix(s, 16).ok()? + 2) }
               fn main() -> i64 {
                   let overflow = "18446744073709551616".parse::<u64>().ok();
                   let a = match overflow { Some(_) => 9, None => 3 };
                   let b = match number("fg") { Some(_) => 1, None => 5 };
                   match number("+20") { Some(n) => a + b + n as i64, None => 16 }
               }"#,
        ),
        (
            true,
            "struct Row { n: i64 } impl Row { fn ok(self) -> i64 { self.n + 1 } }
             fn get() -> Row { Row { n: 41 } } fn main() -> i64 { get().ok() }",
        ),
        (
            false,
            "fn get() -> Result<i64,i64> { Ok(7) }
             fn main() -> i64 { let get = || 42i64; let ignored = get().ok(); 42 }",
        ),
        (
            false,
            "mod m { fn get() -> Result<i64,i64> { Ok(7) } }
             fn main() -> i64 { let ignored = m::get().ok(); 42 }",
        ),
        (
            false,
            "fn get() -> Result<u64,i64> { Ok(7) }
             fn main() -> i64 { let wrong: Option<i64> = get().ok(); 42 }",
        ),
    ]);
}

#[test]
fn rust_owned_u64_parsing_preserves_values_errors_and_mapping_effects() {
    if !super::jit::host_supports_jit() {
        return;
    }
    for (text, radix) in [
        ("2a", 16),
        ("+2A", 16),
        ("0", 10),
        ("101010", 2),
        ("16", 36),
        ("18446744073709551615", 10),
        ("ffffffffffffffff", 16),
        ("18446744073709551616", 10),
        ("10000000000000000", 16),
        ("2", 2),
        ("-1", 10),
        ("", 10),
        ("+", 10),
        (" 42", 10),
        ("42 ", 10),
        ("0x2a", 16),
        ("42\0", 10),
        ("٤٢", 10),
    ] {
        let main = match u64::from_str_radix(text, radix) {
            Ok(expected) => format!(
                "let value=read({text:?},{radix})?;Ok(if value=={expected}u64 && unsafe{{COUNT}}==0 {{42}}else{{9}})"
            ),
            Err(_) => format!(
                "if let Err(_)=read({text:?},{radix}){{return Ok(unsafe{{COUNT}}+41);}}Ok(9)"
            ),
        };
        let source = format!(
            "static mut COUNT:i64=0;fn mapped()->i64{{unsafe{{COUNT+=1;}}91}}fn read(text:&str,radix:u32)->Result<u64,i64>{{if radix==10{{text.parse::<u64>().map_err(|_|mapped())}}else{{Ok(u64::from_str_radix(text,radix).map_err(|_|mapped())?+0u64)}}}}fn main()->Result<i64,i64>{{{main}}}"
        );
        let path = temp_path("owned-u64-parse.rs");
        fs::write(&path, &source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            let out = temp_path("owned-u64-parse-native");
            let request = default_request(path.clone(), target, Some("main"), Some(out.clone()));
            let report = compile_owned(&request);
            assert!(report.success, "{text:?}/{radix}: {report:?}");
            if target == CompileTarget::Jit {
                assert!(report.execution_started, "{report:?}");
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(42)),
                    "{text:?}/{radix}"
                );
            } else {
                assert_eq!(
                    std::process::Command::new(&out).status().unwrap().code(),
                    Some(42),
                    "{text:?}/{radix}"
                );
                fs::remove_file(out).unwrap();
            }
        }
        fs::remove_file(path).unwrap();
    }
    for source in [
        "fn main()->Result<u64,i64>{u64::from_str_radix(42,16).map_err(|_|91)}",
        "fn main()->Result<u64,i64>{u64::from_str_radix(\"2a\",16u64).map_err(|_|91)}",
        "fn main()->Result<u64,i64>{u64::from_str_radix(\"2a\").map_err(|_|91)}",
        "fn main()->Result<u64,i64>{u64::from_str_radix(\"bad\",10).map_err(|error|error)}",
        "fn main()->Result<u64,i64>{u64::from_str_radix(\"bad\",10).map_err(|_|{return 91;})}",
        "fn main()->Result<i64,i64>{let first=u64::from_str_radix(\"bad\",10).map_err(|_|91);let second=u64::from_str_radix(\"42\",10).map_err(|_|92);if let Err(_)=first{return Ok(42);}Ok(9)}",
        "fn main()->Result<i64,i64>{u64::from_str_radix(\"bad\",10).map_err(|_|91);Ok(42)}",
        "struct str{value:i64}impl str{fn parse<T>(&self)->Result<u64,i64>{Ok(self.value as u64)}}fn read(text:&str)->Result<u64,i64>{text.parse::<u64>().map_err(|_|91)}fn main()->Result<u64,i64>{read(&str{value:7})}",
        "mod own{pub struct String{pub value:i64}impl String{pub fn parse<T>(&self)->Result<u64,i64>{Ok(self.value as u64)}}}fn read(text:&own::String)->Result<u64,i64>{text.parse::<u64>().map_err(|_|91)}fn main()->Result<u64,i64>{read(&own::String{value:7})}",
    ] {
        let path = temp_path("owned-u64-parse-unsupported.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        assert!(
            !report.success && !report.execution_started,
            "{source}: {report:?}"
        );
        fs::remove_file(path).unwrap();
    }
    for radix in [1, 37] {
        let path = temp_path("owned-u64-invalid-radix.rs");
        let source = format!(
            "fn main()->Result<u64,i64>{{u64::from_str_radix(\"42\",{radix}).map_err(|_|91)}}"
        );
        fs::write(&path, &source).unwrap();
        let out = temp_path("owned-u64-invalid-radix-native");
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Native,
            Some("main"),
            Some(out.clone()),
        ));
        assert!(report.success, "{report:?}");
        assert!(
            std::process::Command::new(&out)
                .status()
                .unwrap()
                .code()
                .is_none(),
            "out-of-range radix must panic, not map to an error"
        );
        fs::remove_file(out).unwrap();
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_generic_shared_slices_keep_each_callers_length_and_values() {
    check_borrowed_slices(&[r#"fn size<T>(xs: &[T]) -> usize { xs.len() }
           fn second<T>(xs: &[T]) -> &T { &xs[1] }
           fn main() -> i64 {
               let a: [i64; 3] = [7i64, 39i64, 15i64];
               let b: [i64; 2] = [5i64, 23i64];
               if size(&a) == 3 && size::<i64>(&b) == 2 && *second(&b) == 23 {
                   *second::<i64>(&a) + size(&a) as i64
               } else { 0 }
           }"#]);
}

#[test]
fn rust_character_array_search_uses_one_text_receiver() {
    check_rust_execution_cases(&[
        (
            true,
            r#"fn separator(name:&str)->bool{name.contains(['/', '\\'])}
                    fn main()->i64{
                        let s="πa\0z";
                        if separator("a/b") && separator("b\\c") && !separator("abc")
                            && s.starts_with(['x','π']) && s.ends_with(['z','π'])
                            && s.contains(['x','q','\0']) && !s.starts_with(['z','a'])
                            && !s.ends_with(['a','π']) {42}else{1}
                    }"#,
        ),
        (
            true,
            r#"fn main()->i64{
                        let mut calls=0;
                        let result={calls+=1;"abc"}.contains(['x','b']);
                        if result && calls==1 {42}else{1}
                    }"#,
        ),
        (
            true,
            r#"fn has_delimiter(s:String)->i64 {
                    let found=s.contains([',',';']);
                    if found && !s.ends_with([',',';']) && s.len()==3 {42}else{1}
                }
                fn main()->i64{has_delimiter(String::from("a;b"))}"#,
        ),
        (
            false,
            r#"fn main()->i64{let n:i64="abc".contains(['a','c']);42}"#,
        ),
        (
            false,
            r#"fn main()->i64{let _="abc".contains(['a',"bc"]);42}"#,
        ),
        (false, r#"fn main()->i64{let _="abc".contains('a','b');42}"#),
        (
            false,
            r#"trait Check{fn contains(&self,p:[char;2])->bool;}
                    impl Check for String{fn contains(&self,p:[char;2])->bool{false}}
                    fn main()->i64{let s="abc".to_string();if s.contains(['a','x']){42}else{7}}"#,
        ),
    ]);
}

#[test]
fn rust_borrowed_slices_preserve_lengths_and_element_values() {
    let mut sources = vec![
        "const NAMES:&[&str]=&[\"four\",\"π\"];fn main()->i64{(NAMES[0].len()*10+NAMES[1].len())as i64}",
        "fn sum(items:&[i64])->i64{items[0]+items[1]}fn main()->i64{sum(&[20,22])}",
        "fn put(items:&mut[i64]){items[0]=40;}fn main()->i64{let mut items=[20,2];put(&mut items);items[0]+items[1]}",
    ];
    if cfg!(any(
        target_arch = "aarch64",
        all(target_arch = "x86_64", target_os = "linux")
    )) {
        sources.extend([
            "fn sum(a:&[i64])->i64{a[0]+a[1]}fn main()->i64{let a=[9,20,22,4];sum(&a[1..3])}",
            "fn main()->i64{let a=vec![9,20,22,4];let b=&a[1..];let c=&b[..=1];c[0]+c[1]}",
            "fn main()->i64{let a=[9i64,3,8];let mut b=(&a[1..]).to_vec();b[0]=12;a[1]*10+b[0]}",
            r#"fn main()->i64 {
                   let mut a:Vec<i64>=vec![9,12,8];
                   let b=a[1..=1].to_vec(); let c=(&a).to_vec();
                   a[1]=3;
                   if c[1]==b[0] { a[1]*10+b[0] } else { 0 }
               }"#,
            "fn main()->i64{let a=[9u8,32,8];let mut n=0i64;let b:Vec<u8>=a[{n+=1;1}..2].to_vec();n*10+b[0] as i64}",
            r#"fn to_vec(_: &[i64]) -> Vec<i64> { vec![99] }
               struct Score { value:i64 }
               impl Score { fn to_vec<T>(&self, n:i64) -> i64 { self.value+n } }
               fn copy(s:&[i64]) -> Vec<i64> { s.to_vec() }
               fn main() -> i64 {
                   let a=[1,20,30]; let score=Score{value:18};
                   let mut b=copy(&a[1..]); b[0]=2;
                   if a[3..].to_vec().is_empty() { a[1]+score.to_vec::<u8>(b[0])+a.to_vec()[0]*2 } else { 0 }
               }"#,
            "fn sum(s:&[i64])->i64{let mut n=0;for x in s[1..].iter(){n+=*x;}n}fn main()->i64{sum(&[9,17,25])}",
            "fn sum(s:&[i64])->i64{let mut n=0;for x in (&s[1..]).iter(){n+=*x;}n}fn main()->i64{sum(&[9,17,25])}",
            r#"fn iter(s:&[i64])->i64{s[0]}
               struct Score { value:i64 }
               impl Score { fn iter(&self)->i64 { self.value } }
               fn main()->i64 {
                   let a=[3,11,21,99]; let score=Score{value:7};
                   let mut n=iter(&a)+score.iter();
                   for x in a[1..=1].iter(){n+=*x;}
                   for x in (&a[2..3]).iter(){n+=*x;}
                   n
               }"#,
            "fn main()->i64{let a=[8,20,22,5];let mut n=0usize;let b=&a[{n+=1;n}..{n+=2;n}];if n==3{b[0]+b[1]}else{0}}",
            "fn main()->i64{let a:[i64;0]=[];let b=[9,42];if a[..].is_empty() && b[2..].is_empty() && b[..1].len()==1{b[1..][0]}else{0}}",
            "fn main()->i64{let text=\"aπb\";let part=&text[1..=2];if part==\"π\" && text[4..].is_empty(){42}else{1}}",
            r#"fn suffix(target: &str) -> String { target[5..].to_string() }
               fn main() -> i64 {
                   if suffix("@str_πabc") == "πabc" && suffix("@str_").is_empty() { 42 } else { 7 }
               }"#,
            r#"fn starts_with(_s: &str, _p: &str) -> bool { false }
               fn matches(text: &str, pattern: &str) -> bool {
                   text[1..].starts_with(pattern) && text[..4].ends_with(pattern)
                       && text.contains("π\0x") && !text.ends_with(pattern)
                       && text[1..].starts_with('π') && text.ends_with('\u{78}')
                       && text.contains('\0') && !text.contains('>')
                       && !text.starts_with(pattern) && text[5..].starts_with("")
                       && !starts_with(text, "a")
               }
               fn main() -> i64 { if matches("aπ\0x", "π\0") { 42 } else { 7 } }"#,
            r#"fn join(xs: &[&str], sep: &str) -> String { xs[1..=3].join(sep) }
               fn main() -> i64 {
                   let xs = ["omit", "π\0", "", "end", "skip"];
                   if join(&xs, "::") == "π\0::::end" && xs[2..2].join("x") == ""
                       && xs[3..4].join("!") == "end" && xs[..2].join("") == "omitπ\0"
                   { 42 } else { 7 }
               }"#,
            r#"fn main() -> i64 {
                   let xs = vec!["skip", "ab", "z"];
                   let mut n = 0usize;
                   let joined = xs[{ n += 1; n }..].join({ n += 1; "λ" });
                   if n == 2 && joined == "abλz" && xs.join("-") == "skip-ab-z" { 42 } else { 7 }
               }"#,
        ]);
    }
    if cfg!(target_arch = "aarch64") {
        sources.push(
            r#"fn main() -> i64 {
                   let parts:Vec<String>=vec!["crate".to_string(),"πx".to_string(),"".to_string()];
                   let mut b=parts[1..].to_vec();
                   if b[0]!="πx" || !b[1].is_empty() { return 1; }
                   b[0]="_abcdefghijkl"[1..].to_string();
                   (parts[1].len()*10+b[0].len()) as i64
               }"#,
        );
    }
    check_borrowed_slices(&sources);
}

#[test]
fn rust_slice_get_borrows_only_in_bounds_and_evaluates_the_index_once() {
    check_rust_execution_cases(&[
        (
            true,
            r#"fn head(xs:&[i64])->Option<i64>{Some(*xs.first()?)}
               fn score(xs:&[i64])->i64{match head(xs){Some(n)=>n,None=>11}}
               fn main()->i64{score(&[31,17])+score(&[])}"#,
        ),
        (
            true,
            r#"fn read(xs:&[String])->i64{let Some(s)=xs.first() else{return 12;};s.len()as i64}
               fn main()->i64{let xs=[String::from("two"),String::from("wrong")];
                   read(&xs)*10+read(&[])}"#,
        ),
        (
            true,
            r#"enum Field{Text(String),Empty} enum Row{Cell(Field),Missing}
               fn read(xs:&[Row], index:usize)->i64{
                   let Some(Row::Cell(Field::Text(s)))=xs.get(index) else{return 6;};
                   s.len()as i64
               }
               fn main()->i64{let rows=[Row::Missing,Row::Cell(Field::Text("two".to_string()))];
                   read(&rows,1)*10+read(&rows,0)+read(&[],0)}"#,
        ),
        (
            false,
            r#"enum Row{Text(String),Missing}
               fn take(s:String)->i64{s.len()as i64}
               fn read(xs:&[Row])->i64{let Some(Row::Text(s))=xs.first() else{return 0;};take(s)}
               fn main()->i64{read(&[Row::Text("two".to_string())])}"#,
        ),
        (
            false,
            "fn first(xs:&[i64],n:i64)->i64{n}fn read(xs:&[i64])->i64{xs.first(42)}fn main()->i64{read(&[1])}",
        ),
        (
            true,
            r#"fn read(xs:&[i64], i:usize)->Option<i64>{
                   let mut count=0i64;
                   let r=xs.get({count+=1;i})?;
                   Some(*r+count)
               }
               fn score(xs:&[i64], i:usize)->i64{match read(xs,i){Some(n)=>n,None=>5}}
               fn main()->i64{
                   score(&[7,31],1)+score(&[7,31],2)+score(&[],usize::MAX)
               }"#,
        ),
        (
            true,
            r#"fn read(xs:&[String])->Option<String>{let s=xs.get(1)?;Some(s.clone())}
               fn main()->i64{
                   let xs=["wrong".to_string(),"ok".to_string()];
                   match read(&xs){Some(s)=>if s=="ok"{42}else{4},None=>7}
               }"#,
        ),
        (
            true,
            r#"fn next_value(args: &[String], index: &mut usize) -> Option<String> {
                   let next = args.get(*index)?;
                   if next.starts_with('-') && next != "-" { return None; }
                   *index += 1;
                   Some(next.clone())
               }
               fn main()->i64 {
                   let mut n = 1usize;
                   let xs = ["wrong".to_string(), "ok".to_string()];
                   match next_value(&xs, &mut n) {
                       Some(w) => if w=="ok" {40+n as i64} else {3}, None => 7
                   }
               }"#,
        ),
        (
            false,
            "fn read(xs:&[i64],i:i64)->Option<i64>{Some(*xs.get(i)?)}fn main()->i64{let n=read(&[42],0);42}",
        ),
        (
            false,
            "fn read(xs:&[i64])->Option<i64>{Some(xs.get(0)?)}fn main()->i64{let n=read(&[42]);42}",
        ),
        (
            false,
            "fn read(xs:&[i64])->Option<i64>{let r=xs.get(0)?;Some(r)}fn main()->i64{let n=read(&[42]);42}",
        ),
    ]);
}

#[test]
fn rust_assert_checks_unsigned_multiples_without_duplicating_effects() {
    check_rust_execution_cases(&[
        (
            true,
            "fn check(shift:u8)->i64{assert!(shift.is_multiple_of(16) && shift<=48,);shift as i64}
                fn main()->i64{check(32)+10}",
        ),
        (
            true,
            "fn valid(n:u64,d:u64)->bool{n.is_multiple_of(d)}
                fn main()->i64{if valid(0,0)&&!valid(7,0)&&valid(u64::MAX,3){42}else{0}}",
        ),
        (
            true,
            "fn main()->i64{let mut n=0;assert!({n+=1;n==1});#[cfg(any())] assert!(false);n+41}",
        ),
        (false, "fn main()->i64{assert!(1);42}"),
        (
            false,
            "fn main()->i64{assert!(16u8.is_multiple_of(4u16));42}",
        ),
        (
            false,
            "fn main()->i64{assert!(true);use core::stringify as assert;42}",
        ),
        (
            false,
            "macro_rules! assert {($e:expr)=>{}} mod child{pub fn run()->i64{assert!(true);42}}fn main()->i64{child::run()}",
        ),
    ]);
}

#[test]
fn rust_option_map_preserves_qualified_str_callbacks() {
    check_rust_execution_cases(&[
        (
            true,
            r#"trait Alt { fn trim(&self)->&str; }
               impl Alt for str { fn trim(&self)->&str { "wrong" } }
               mod chosen {
                   pub trait Alt { fn trim(&self)->&str; }
                   impl Alt for str { fn trim(&self)->&str { "tag" } }
               }
               fn custom(x:Option<&str>)->i64 {
                   match x.map(<str as chosen::Alt>::trim) {
                       Some(t)=>if t=="tag" {31} else {5}, None=>7
                   }
               }
               fn builtin(x:Option<&str>)->i64 {
                   match x.map(str::trim) { Some(t)=>if t=="λπ" {11} else {5}, None=>7 }
               }
               fn main()->i64 { custom(Some("  λπ\n"))+builtin(Some("  λπ\n")) }"#,
        ),
        (
            true,
            r#"static mut TRACE:i64=0;
               trait Alt { fn trim(&self)->&str; }
               impl Alt for str { fn trim(&self)->&str { unsafe { TRACE=TRACE*10+2; } self } }
               fn read(x:Option<&str>)->Option<&str> { unsafe { TRACE=TRACE*10+1; } x }
               fn score(x:Option<&str>)->i64 {
                   match read(x).map(<str as Alt>::trim) {
                       Some(t)=>if t==" π " {31} else {5}, None=>11
                   }
               }
               fn main()->i64 {
                   let miss=score(None);
                   let hit=score(Some(" π "));
                   if unsafe { TRACE }==112 { miss+hit } else { 9 }
               }"#,
        ),
        (
            false,
            r#"trait Alt { fn trim(&self)->&str; } impl Alt for str { fn trim(&self)->&str { self } }
               mod other { pub trait Alt { fn trim(&self)->&str; } }
               fn bad(x:Option<&str>)->i64 { if x.map(<str as other::Alt>::trim).is_none(){42}else{9} }
               fn main()->i64 { bad(None) }"#,
        ),
        (
            false,
            r#"struct str;
               trait Alt { fn trim(&self)->&::core::primitive::str; }
               impl Alt for str { fn trim(&self)->&::core::primitive::str { "tag" } }
               fn bad(x:Option<&::core::primitive::str>)->i64 { if x.map(<str as Alt>::trim).is_none(){42}else{9} }
               fn main()->i64 { bad(None) }"#,
        ),
        (
            false,
            "trait Alt { fn trim(&self)->&str; } impl Alt for str { fn trim(&self)->&str { self } }
             fn bad(x:Option<String>)->i64 { if x.map(<str as Alt>::trim).is_none(){42}else{9} }
             fn main()->i64 { bad(None) }",
        ),
        (
            false,
            "trait Alt { fn trim(&self)->u8; } impl Alt for str { fn trim(&self)->&str { self } }
             fn bad(x:Option<&str>)->i64 { if x.map(<str as Alt>::trim).is_none(){42}else{9} }
             fn main()->i64 { bad(None) }",
        ),
        (
            false,
            "trait Alt { fn trim(&self)->&str; } impl Alt for str { fn trim(&mut self)->&str { self } }
             fn bad(x:Option<&str>)->i64 { if x.map(<str as Alt>::trim).is_none(){42}else{9} }
             fn main()->i64 { bad(None) }",
        ),
        (
            false,
            "trait Alt { unsafe fn trim(&self)->&str; } impl Alt for str { unsafe fn trim(&self)->&str { self } }
             fn bad(x:Option<&str>)->i64 { if x.map(<str as Alt>::trim).is_none(){42}else{9} }
             fn main()->i64 { bad(None) }",
        ),
        (
            false,
            "type Text=str; trait Alt { fn trim(&self)->&str; }
             impl Alt for str { fn trim(&self)->&str { self } }
             impl Alt for Text { fn trim(&self)->&str { self } }
             fn bad(x:Option<&str>)->i64 { if x.map(<str as Alt>::trim).is_none(){42}else{9} }
             fn main()->i64 { bad(None) }",
        ),
    ]);
}

#[test]
fn rust_option_predicates_and_fallbacks_run_only_on_their_live_branch() {
    check_rust_execution_cases(&[
        (
            true,
            r#"fn copy(input:Option<&str>)->Option<String>{input.map(str::trim).map(str::to_owned)}
               fn main()->i64{
                   let n=match copy(Some(" π ")){Some(text)=>text.len()as i64,None=>7};
                   if copy(None).is_none(){n+40}else{8}
               }"#,
        ),
        (
            false,
            "fn bad(x:Option<&str>)->Option<&str>{x.map(str::to_string)}
             fn main()->i64{if bad(None).is_none(){42}else{7}}",
        ),
        (
            true,
            r#"fn score(x:Option<&str>)->i64{
                   match x.map(str::trim).filter(|s| !s.is_empty()) {
                       Some(t) if t=="α β"=>40,Some(_)=>7,None=>1
                   }
               }
               fn main()->i64{score(Some("  α β\u{2003}"))+score(Some(" \t"))+score(None)}"#,
        ),
        (
            false,
            "fn bad(x:Option<String>)->i64{if x.map(str::trim).is_some(){9}else{42}}
             fn main()->i64{bad(None)}",
        ),
        (
            false,
            "fn bad(x:Option<&str>)->i64{if x.map(|s:&'static str|s.trim()).is_some(){9}else{42}}
             fn main()->i64{bad(None)}",
        ),
        (
            false,
            "fn bad(x:Option<&str>)->i64{if x.map(|s| -> &'static str {s.trim()}).is_some(){9}else{42}}
             fn main()->i64{bad(None)}",
        ),
        (
            false,
            "mod str{pub fn trim(x:i64)->i64{x}}
             fn bad(x:Option<&::core::primitive::str>)->i64{if x.map(str::trim).is_some(){9}else{42}}
             fn main()->i64{bad(None)}",
        ),
        (
            true,
            "fn select(n:Option<i64>,d:i64)->Option<i64>{
                 let x=n.filter(|n: &i64| *n>10).or_else(||Some(12/d))?;
                 Some(x)
             }
             fn main()->i64{
                 let a=match select(Some(36),0){Some(v)=>v,None=>0};
                 let b=match select(Some(5),2){Some(v)=>v,None=>0};
                 a+b
             }",
        ),
        (
            true,
            "fn f(n:Option<i64>)->Option<i64>{let a=n.filter(|v| 84/ *v>0)?;Some(a)}
             fn main()->i64{match f(None){Some(_)=>0,None=>42}}",
        ),
        (
            true,
            "fn f(n:Option<i64>)->Option<i64>{let a=n.filter(|v| *v==42)?;Some(a)}
             fn main()->i64{match f(Some(42)){Some(n)=>n,None=>0}}",
        ),
        (
            false,
            "fn f(n:Option<i64>)->Option<i64>{let a=n.filter(|v| v>0)?;Some(a)}
             fn main()->i64{let v=f(None);42}",
        ),
        (
            false,
            "fn f(n:Option<i64>)->Option<i64>{let a=n.filter(|v:i64| v>0)?;Some(a)}
             fn main()->i64{let v=f(None);42}",
        ),
        (
            false,
            "fn f(n:Option<i64>)->Option<i64>{let a=n.or_else(||Some(1u64))?;Some(a)}
             fn main()->i64{let v=f(Some(42));42}",
        ),
    ]);
}

#[test]
fn rust_find_map_tests_patterns_in_iterator_order_and_stops_at_the_first_hit() {
    check_rust_execution_cases(&[
        (
            true,
            r#"fn width(src:&str, prefixes:&[&str])->Option<usize>{
                   let line=src.lines().next()?;
                   let text=line.trim();
                   let tail=prefixes.iter().find_map(|p|text.strip_prefix(p))?;
                   Some(tail.len())
               }
               fn main()->i64{
                   let first=match width(" π:hi\nother", &["?","π","π:"]){Some(n)=>n,None=>9};
                   let miss=match width("π:hi", &[]){Some(_)=>8,None=>12};
                   first as i64*10+miss
               }"#,
        ),
        (
            true,
            r#"fn width(s:&str, ps:&[&str])->i64{
                   match ps.iter().rev().find_map(|p:&&str| s.strip_suffix(*p)) {
                       Some(n)=>n.len() as i64,None=>8
                   }
               }
               fn main()->i64{width("ab:π", &["π",":π"])+40}"#,
        ),
        (
            false,
            r#"fn f(s:&str,ps:&[&str])->Option<usize>{
                   let tail=ps.iter().find_map(|p:&str|s.strip_prefix(p))?;Some(tail.len())
               }fn main()->i64{let n=f("abc",&["a"]);42}"#,
        ),
    ]);
}

#[test]
fn rust_split_once_preserves_both_views_and_overlapping_matches() {
    check_rust_execution_cases(&[
        (
            true,
            r#"fn pair(t:&str)->Option<i64>{
                   let (a,b)=t.split_once('π')?;
                   Some((a.len()*10+b.len()) as i64)
               }
               fn main()->i64 {
                   let x=match pair("🚀πβ"){Some(n)=>n,None=>7};
                   match "a:::b".rsplit_once("::") {
                       Some(p)=>if p.0=="a:" && p.1=="b"{x}else{5},None=>9
                   }
               }"#,
        ),
        (
            false,
            r#"fn pair(t:&str)->Option<(&str,String)>{t.split_once(":")}
               fn main()->i64{let p=pair("a:b");42}"#,
        ),
    ]);
}

#[test]
fn a_split_on_a_chained_receiver_keeps_its_literal_pattern() {
    // trim() lends a view of its receiver, so a split chained on it borrows
    // the same text as a split on a name and its pair stays readable.
    check_rust_execution_cases(&[
        (
            true,
            r#"fn pair(t:&str)->Option<i64>{let (a,b)=t.trim().split_once('{')?;Some(1)}
               fn main()->i64{pair("ab{cd").unwrap_or(0)+41}"#,
        ),
        (
            true,
            r#"fn pair(t:&str)->Option<i64>{
                   let (a,b)=t.trim().split_once('{')?;
                   Some((a.len()*10+b.len()) as i64)
               }
               fn main()->i64{pair("abcd{ef").unwrap_or(0)}"#,
        ),
        (
            true,
            r#"fn pair(t:&str)->Option<i64>{
                   let s=t.trim();
                   let (a,b)=s.split_once('{')?;
                   Some((a.len()*10+b.len()) as i64)
               }
               fn main()->i64{pair("abcd{ef").unwrap_or(0)}"#,
        ),
        // The String to_string() returns is dropped at the end of its
        // statement, so the pair it lent cannot be read after it.
        (
            false,
            r#"fn pair(t:&str)->Option<i64>{let (a,b)=t.to_string().split_once('{')?;Some(a.len() as i64)}
               fn main()->i64{pair("ab{cd").unwrap_or(0)}"#,
        ),
    ]);
}

#[test]
fn rust_replace_preserves_text_boundaries_evaluation_order_and_method_identity() {
    check_rust_execution_cases(&[
        (
            true,
            r#"fn payload(code:&str)->String {
                   let code=code.replace("echo ","print(");
                   code[6..code.len()-1].to_string()
               }
               fn main()->i64 {
                   let out="console.log(π);println(x)".replace("console.log(","print(").replace("println(","print(");
                   if payload("echo 42;")=="42" && out=="print(π);print(x)" {42} else {1}
               }"#,
        ),
        (
            true,
            r#"fn change(s:&str,p:&str,r:&str)->String { s.replace(p,r) }
               fn main()->i64 {
                   if change("π\0🚀π\0","π\0","λ\0!")=="λ\0!🚀λ\0!"
                       && change("π\0🚀","","|")=="|π|\0|🚀|" && change("","","x")=="x"
                       && change("aaaaa","aa","aaa")=="aaaaaaa" && change("abcabc","abc","")==""
                       && change("abc","abcd","x")=="abc" && change("abc","bcx","z")=="abc"
                   {42} else {2}
               }"#,
        ),
        (
            true,
            r#"fn main()->i64 {
                   let mut n=0i64;
                   let out={n=n*10+1;"xababa"}[1..].replace({n=n*10+2;"aba"},{n=n*10+3;"!"});
                   if n==123 && out=="!ba" {42} else {3}
               }"#,
        ),
        (
            true,
            r#"fn replace(_s:&str,_a:&str,_b:&str)->String { "free".to_string() }
               struct Score{n:i64}
               impl Score {fn replace(&self,_a:&str,_b:&str)->i64 {self.n}}
               fn main()->i64 {
                   let score=Score{n:42}; let s=String::from("aa");
                   let a=String::from("a"); let b=String::from("b");
                   let out:String=s.replace(&a,&b);
                   if out=="bb" && s=="aa" && replace("aa","a","b")=="free" {
                       score.replace("a","b")
                   } else {4}
               }"#,
        ),
        (false, r#"fn main()->i64{let v="a".replace("a");42}"#),
        (
            false,
            r#"fn main()->i64{let v="a".replace("a".to_string(),"b");42}"#,
        ),
        (
            false,
            r#"fn main()->i64{let v="a".replace("a","b".to_string());42}"#,
        ),
        (
            false,
            r#"fn main()->i64{let v="a".replace::<i32>("a","b");42}"#,
        ),
        (
            false,
            r#"fn main()->i64{let v:&str="a".replace("a","b");42}"#,
        ),
        (
            false,
            r#"fn replace(_s:&[i64],_a:&str,_b:&str)->i64{42}
               fn main()->i64{let xs=[1i64];xs[..].replace("a","b")}"#,
        ),
        (
            false,
            r#"trait Other{fn replace(&self,n:i64)->i64;}
               impl Other for String{fn replace(&self,n:i64)->i64{n}}
               fn main()->i64{let s=String::from("a");let v=s.replace("a","b");42}"#,
        ),
    ]);
}

#[test]
fn rust_first_line_distinguishes_crlf_empty_lines_and_a_bare_cr() {
    check_rust_execution_cases(&[
        (
            true,
            r#"fn width(t:&str)->Option<usize>{Some(t.lines().next()?.len())}
               fn score(t:&str)->i64{match width(t){Some(n)=>n as i64,None=>30}}
               fn main()->i64 {
                   score("")+score("\nignored")+score("π🐈\r\nx")+score("a\r\r\nb")+score("abc\r")
               }"#,
        ),
        (
            true,
            r#"fn main()->i64 {
                   let mut n=0i64;
                   let head={n+=1;"π\nrest"}.lines().next();
                   match head{Some(s)=>n*40+s.len() as i64,None=>9}
               }"#,
        ),
        (
            false,
            r#"fn f(t:&str)->Option<String>{t.lines().next()}fn main()->i64{let s=f("x");42}"#,
        ),
    ]);
}

#[test]
fn rust_option_search_keeps_the_borrowed_output_tied_to_its_input() {
    check_rust_execution_cases(&[
        (
            true,
            r#"fn cut<'a>(prefixes:&[&str],s:&'a str)->Option<&'a str>{
                   let line=s.lines().next()?;
                   let text=line.trim();
                   let found=prefixes.iter().find_map(|p| text.strip_prefix(p))?;
                   Some(found)
               }
               fn main()->i64{
                   let source=String::from("  π:ok\nignored");
                   match cut(&["a","π","π:"],&source){
                       Some(s)=>if s==":ok"{42}else{1},None=>8
                   }
               }"#,
        ),
        (
            true,
            r#"fn line<'a>(items:&'a [&'a str],start:usize)->Option<&'a str>{
                    items.iter().skip(start).map(|v| v.trim()).find(|v| !v.is_empty())
               }
               fn main()->i64{
                   let n=match line(&["skip","  ","\u{3000}π ","last"],1){Some(t)=>t.len() as i64,None=>7};
                   match line(&["wrong"],usize::MAX){None=>n+40,Some(_)=>3}
               }"#,
        ),
        (
            false,
            r#"fn bad<'a>(s:&'a str,ps:&[&str])->Option<&'a str>{let s=ps[0];Some(s.trim())}
               fn main()->i64{if bad("s",&["x"]).is_some(){42}else{7}}"#,
        ),
        (
            false,
            r#"fn view<'a>(s:&'a str)->Option<&'a str>{s.lines().next()}
               fn leak(s:&str)->Option<&'static str>{view(s)}
               fn main()->i64{if leak("text").is_some(){42}else{7}}"#,
        ),
    ]);
}

#[test]
fn rust_strip_matches_once_and_preserves_the_optional_slice() {
    check_rust_execution_cases(&[
        (
            true,
            r##"mod methods {
                    const PREFIX:&str="#receiver-method:";
                    const MUTABLE:&str="#mutable-place";
                    pub fn name(s:&str)->Option<&str>{
                        let method=s.strip_prefix(PREFIX)?;
                        Some(method.strip_suffix(MUTABLE).unwrap_or(method))
                    }
                }
                fn main()->i64{
                    let a=match methods::name("#receiver-method:π#mutable-place"){Some(t)=>t=="π",None=>false};
                    let b=match methods::name("#receiver-method:calm"){Some(t)=>t=="calm",None=>false};
                    if a && b && methods::name("ordinary").is_none(){42}else{0}
                }"##,
        ),
        (
            false,
            r#"fn name(s:&str)->Option<&str>{Some(s)}
               mod methods {
                   pub fn name(s:&str)->Option<&'static str>{
                       let rest=s.strip_prefix("a")?;
                       Some(rest.strip_suffix("b").unwrap_or(rest))
                   }
               }
               fn main()->i64{let _=methods::name("abc");42}"#,
        ),
        (
            false,
            r#"fn leak<'a>(s:&'a str,other:&str)->Option<&'a str>{
                   let rest=s.strip_prefix("a")?;
                   Some(rest.strip_suffix("b").unwrap_or(other))
               }
               fn main()->i64{let _=leak("abc","abc");42}"#,
        ),
        (
            true,
            r#"fn parse_base(value:&str)->i64 {
                   if let Some(stripped)=value.strip_prefix("0x"){stripped.len() as i64}else{0}
               }
               fn main()->i64 {parse_base("0x10") + parse_base("10") + 40}"#,
        ),
        (
            true,
            r#"fn unquote(t:&str) -> Option<&str> {
                   let rest = t.strip_prefix('«')?;
                   rest.strip_suffix("»")
               }
               fn main()->i64 {
                   let a=match unquote("«π»"){Some(s)=>s.len() as i64,None=>7};
                   let b=match unquote("«»"){Some(s)=>s.len() as i64,None=>6};
                   let c=match unquote("π»"){Some(_)=>15,None=>10};
                   match unquote("«"){Some(_)=>9,None=>a+b+c+30}
               }"#,
        ),
        (
            true,
            r#"fn main()->i64 {
                   let mut n=0i64;
                   let x={n=n*10+1;"abcd"}.strip_suffix({n=n*10+2;"d"});
                   match x {Some(s)=>n+s.len() as i64*10,None=>7}
               }"#,
        ),
        (false, r#"fn main()->i64 {let x="abc".strip_suffix(3);42}"#),
        (
            false,
            r#"fn bad(t:&str)->Option<String>{t.strip_prefix("!")}fn main()->i64{let s=bad("!abc");42}"#,
        ),
    ]);
}

#[cfg(any(
    target_arch = "aarch64",
    all(target_arch = "x86_64", target_os = "linux")
))]
#[test]
fn rust_trim_preserves_borrowed_strings_and_evaluation_order() {
    check_borrowed_slices(&[
        r#"fn field(t: &str, idx: usize) -> &str { t[idx + 1..].trim() }
        struct Score { value: i64 }
        impl Score { fn trim(&self) -> i64 { self.value } }
        fn main() -> i64 {
            let score = Score { value: 42 };
            let mut n = 0usize;
            let text = { n += 1; "xx π y" }[{ n += 1; n }..{ n += 3; n }].trim();
            let t = "  x=\u{3000}π x\u{85}\t".trim();
            let value = field(t, 1);
            if value == "π x" && value.len() == 4 && "".trim().is_empty()
                && "\u{a0}\u{2007}\n".trim().is_empty() && " \u{200b} ".trim() == "\u{200b}"
                && n == 5 && text == "π" { score.trim() } else { 7 }
        }"#,
        r#"struct Record { value: i64 }
           impl Record { fn trim<T>(self, other: T) -> T { other } }
           fn main() -> i64 { let s = Record { value: 5 }; s.trim::<i64>(42i64) }"#,
        r#"fn pass<T>(s: T) -> T { s }
           fn owned(a: String, b: String) -> i64 {
               if a == "snow" && b == "π" { 42 } else { 7 }
           }
           fn main() -> i64 {
               owned(pass(" snow ".trim()).to_string(), " π\u{85}".trim().to_string())
           }"#,
    ]);
}

fn check_borrowed_slices(sources: &[&str]) {
    if !super::jit::host_supports_jit() {
        return;
    }
    for &source in sources {
        let path = temp_path("borrowed-slice.rs");
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(
                report.success && report.execution_started,
                "{source}: {report:?}"
            );
            assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{source}");
            let out = temp_path("borrowed-slice-native");
            request.target = CompileTarget::Native;
            request.out = Some(out.clone());
            let report = compile_owned(&request);
            assert!(
                report.success && report.degradations.is_empty(),
                "{source}: {report:?}"
            );
            assert_eq!(
                std::process::Command::new(&out).status().unwrap().code(),
                Some(42),
                "{source}"
            );
            fs::remove_file(out).unwrap();
        }
        fs::remove_file(path).unwrap();
    }
}

#[cfg(any(
    all(unix, target_arch = "aarch64"),
    all(target_arch = "x86_64", target_os = "linux")
))]
#[test]
fn rust_slice_bounds_trap_before_access() {
    use std::os::unix::process::ExitStatusExt;
    for expression in [
        "assert!(a[0]==2);42",
        "a[2..1].len() as i64",
        "a[..=2].len() as i64",
        "a[..=usize::MAX].len() as i64",
        "\"π\"[1..].len() as i64",
        "\"π\"[..1].len() as i64",
        "\"π\"[1..].trim().len() as i64",
        "\"π\"[..1].trim().len() as i64",
        "let mut n=0;for x in a[3..].iter(){n+=*x;}n",
        "a[3..].to_vec().len() as i64",
    ] {
        let path = temp_path("slice-bound.rs");
        let out = temp_path("slice-bound-native");
        fs::write(&path, format!("fn main()->i64{{let a=[1,2];{expression}}}")).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Native,
            Some("main"),
            Some(out.clone()),
        ));
        assert!(report.success, "{expression}: {report:?}");
        let status = std::process::Command::new(&out).status().unwrap();
        let trap = if cfg!(target_arch = "x86_64") {
            libc::SIGILL
        } else {
            libc::SIGTRAP
        };
        assert_eq!(status.signal(), Some(trap), "{expression}");
        fs::remove_file(out).unwrap();
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_slice_copies_little_endian_words_into_the_original_array_once() {
    if !super::jit::host_supports_jit() {
        return;
    }
    for source in [
        r#"fn main() -> i64 {
            let mut bytes = [99u8; 6];
            let mut calls = 0i64;
            bytes[1..5].copy_from_slice(&{ calls += 1; 0x81fe0201u32 }.to_le_bytes());
            if calls == 1 && bytes[0] == 99 && bytes[1] == 1 && bytes[2] == 2
                && bytes[3] == 254 && bytes[4] == 129 && bytes[5] == 99 { 42 } else { 7 }
        }"#,
        r#"fn fill(word: u64) -> i64 {
            let mut bytes: [u8; 12] = [0; 12];
            bytes[0..4].copy_from_slice(&(-2i32).to_le_bytes());
            bytes[4..12].copy_from_slice(&word.to_le_bytes());
            if bytes[0] == 254 && bytes[3] == 255 && bytes[4] == 8 && bytes[5] == 7
                && bytes[10] == 2 && bytes[11] == 129 { 42 } else { 7 }
        }
        fn main() -> i64 { fill(0x8102030405060708u64) }"#,
        r#"fn fill(a: &mut [u8; 8]) {
            let n = match a[0] { 42 => 0x01025344u32, _ => 11u32 };
            a[0..4].copy_from_slice(&n.to_le_bytes());
        }
        fn main() -> i64 {
            let mut first = [42u8; 8];
            let mut other = [99u8; 8];
            fill(&mut first);
            fill(&mut other);
            if first[0] == 68 && first[1] == 83 && first[2] == 2 && first[3] == 1
                && first[4] == 42 && other[0] == 11 && other[1] == 0 && other[4] == 99
            { 42 } else { 7 }
        }"#,
        r#"fn write(header: &mut [u8; 16], base: u64, len: usize) {
            let address = if len == 0 { 0u64 } else { base };
            header[5..13].copy_from_slice(&address.to_le_bytes());
        }
        fn main() -> i64 {
            let mut bytes = [99u8; 16];
            if true { bytes[0..2].copy_from_slice(&0x6301u16.to_le_bytes()); }
            else { bytes[0] = 0xe9; }
            bytes[2..5].copy_from_slice(b"S\0\xff");
            let ptr = &mut bytes;
            write(ptr, 0x8102030405060708u64, 7);
            if bytes[0] == 1 && bytes[1] == 99 && bytes[2] == 83 && bytes[3] == 0 && bytes[4] == 255
                && bytes[5] == 8 && bytes[12] == 129 && bytes[13] == 99 { 42 } else { 7 }
        }"#,
    ] {
        let path = temp_path("slice-bytes.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            let out = temp_path("slice-bytes-native");
            let report = compile_owned(&default_request(
                path.clone(),
                target,
                Some("main"),
                Some(out.clone()),
            ));
            assert!(report.success, "{source}: {report:?}");
            if target == CompileTarget::Jit {
                assert!(report.execution_started);
                assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{source}");
            } else {
                assert_eq!(
                    std::process::Command::new(&out).status().unwrap().code(),
                    Some(42),
                    "{source}"
                );
                fs::remove_file(out).unwrap();
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_slice_unsupported_sources_do_not_execute() {
    if !super::jit::host_supports_jit() {
        return;
    }
    for source in [
        "fn f<T>(a:&[T])->i64{42}fn main()->i64{let a=[1i64,2i64];f::<u64>(&a)}",
        "fn f<T>(a:&[T],b:T)->i64{42}fn main()->i64{let a=[1i64,2i64];f(&a,7u64)}",
        "fn f<T>(a:&[T;3])->i64{42}fn main()->i64{let a=[1i64,2i64];f(&a)}",
        "fn f<T>(a:&mut[T])->i64{42}fn main()->i64{let a=[1i64,2i64];f(&a)}",
        "fn f<T>(a:&[T],v:T)->i64{a[0]=v;42}fn main()->i64{let a=[1i64,2i64];f(&a,7i64)}",
        "fn f<T>(a:&[T])->&T{&a[0]}fn main()->i64{let a=[1i64,2i64];let r=f(&a);*r}",
        "fn main()->i64{let a=[1,2];a[1u32..].len() as i64}",
        "fn main()->i64{let a=[1,2];let b=a[1..].to_string();42}",
        "fn trim(_: &[i64])->i64{42}fn main()->i64{let a=[1,2];a[..].trim()}",
        r#"fn main()->i64{let b="abc".trim(1);42}"#,
        r#"fn main()->i64{let b="abc"[..].trim::<i64>();42}"#,
        r#"fn main()->i64{let b=42i64.trim();42}"#,
        r#"fn main()->i64{let b=" snow ".trim().to_string(7);42}"#,
        r#"fn take(_:String)->i64{42}fn main()->i64{take(" snow ".trim())}"#,
        r#"fn take(_:String)->i64{42}fn main()->i64{let t=" snow ".trim();take(t)}"#,
        r#"fn take(_:&mut str)->i64{42}fn main()->i64{take(" snow ".trim())}"#,
        r#"fn take<T>(_:T)->i64{42}fn main()->i64{take::<String>(" snow ".trim())}"#,
        r#"struct Record { value: i64 }
           impl Record { fn trim<T>(self, other: T) -> T { other } }
           fn main() -> i64 { let s = Record { value: 5 }; let t = s.trim::<bool>(42i64); 42 }"#,
        "fn main()->i64{let b=\"abc\"[1..].to_string(7);42}",
        r#"fn main()->i64{let b="abc"[1..].starts_with(7);42}"#,
        r#"fn main()->i64{let b="abc"[1..].ends_with("b", "c");42}"#,
        r#"fn main()->i64{let b="abc".contains("bc"[..].to_string());42}"#,
        r#"struct S { n: i64 } impl S { fn contains(&self, _: &str) -> bool { true } }
           fn main()->i64{let s=S{n:7};if s.contains('a'){42}else{7}}"#,
        r#"fn main()->i64{let b="abc".starts_with::<i32>("a");42}"#,
        r#"fn starts_with(_: &[i64], _: &str) -> bool { true }
           fn main()->i64{let a=[1,2];if a[1..].starts_with("a"){42}else{7}}"#,
        r#"fn join(_: &[i64], _: &str) -> i64 { 42 }
           fn main()->i64{let a=[1,2];a[..].join("x")}"#,
        r#"fn main()->i64{let a=["abc"];a[..].join();42}"#,
        r#"fn main()->i64{let a=["abc"];a[..].join("a", "b");42}"#,
        r#"fn main()->i64{let a=["abc"];a[..].join("a"[..].to_string());42}"#,
        r#"fn main()->i64{let a=["abc"];a[..].join::<i32>("a");42}"#,
        r#"type P = std::path::Path;
           fn check(p: &P) -> bool { p.starts_with("a") }
           fn main()->i64{if check("abc"){42}else{7}}"#,
        r#"use std::path::PathBuf as P;
           fn check(p: P) -> bool { p.ends_with("c") }
           fn main()->i64{if check("abc"[..].to_string()){42}else{7}}"#,
        "fn main()->i64{let a=[1,2];let b=a[1..].iter(7);42}",
        "fn main()->i64{let a=[1,2];let b=a[1..].iter::<i64>();42}",
        "fn main()->i64{let a=[1,2];let b=(&a[1..]).iter::<i64>();42}",
        "fn main()->i64{let mut a=[1,2];let b=a[1..].iter_mut();42}",
        "fn main()->i64{let b=\"abc\"[1..].iter();42}",
        "fn main()->i64{let a=[1,2];let b=(&a[1..]).to_vec(7);42}",
        "fn main()->i64{let a=[1,2];let b=a.to_vec::<i64>();42}",
        "fn main()->i64{let b=\"abc\".to_vec();42}",
        "fn main()->i64{let a:Vec<u8>=vec![1,2];let b:Vec<u16>=a.to_vec();42}",
        "fn main()->i64{let a=[1u8,2];let b:Vec<u16>=a[1..].to_vec();42}",
        "fn main()->i64{let s=&[1,2u8][..];let b:Vec<u16>=s.to_vec();42}",
        "fn main()->i64{let b:Vec<f32>=(&[1.0,2.0f64][1..]).to_vec();42}",
        "fn main()->i64{let b:Vec<u8>=(&[1,256][..]).to_vec();42}",
        "fn main()->i64{let a=[1,256];let s=&a[..1];let b:Vec<u8>=s.to_vec();42}",
        "fn main()->i64{let a=[1,2];let b:Vec<u8>=a.to_vec();let c:Vec<u16>=a.to_vec();42}",
        "fn main()->i64{let a=[1,2];let s=&a[1..];let b:Vec<u8>=a.to_vec();let c:Vec<u16>=s.to_vec();42}",
        "fn main()->i64{let a=[1,2];let b=a.to_vec();let d:u16=b[0];let c:Vec<u8>=a.to_vec();42}",
        "fn main()->i64{let a=[1,256];let b=a;let c:Vec<u8>=b.to_vec();42}",
        "fn main()->i64{let a=[1,2];let mut b=a[..].to_vec();let c:Vec<u8>=a.to_vec();b[0]=300;42}",
        "fn main()->i64{let a=[256];let b=a.to_vec();let n:u8=b[0];42}",
        "fn main()->i64{let a=[\"abc\"];let b:Vec<String>=a.to_vec();42}",
        "struct Row{x:i64}fn main()->i64{let a=[Row{x:42}];let b=a.to_vec();42}",
        "fn main()->i64{let a=[1,2];let b=a[1..];42}",
        "fn main()->i64{let mut a=[1,2];let b=&mut a[1..];b[0]=42;a[1]}",
        "fn main()->i64{let mut a=[1,2];let b=&a[1..];b[0]=42;a[1]}",
        "struct S{}fn main()->i64{let a=S{};let b=&a[1..];42}",
    ] {
        let path = temp_path("unsupported-slice.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            let out = temp_path("unsupported-slice-native");
            let report = compile_owned(&default_request(
                path.clone(),
                target,
                Some("main"),
                (target == CompileTarget::Native).then(|| out.clone()),
            ));
            assert!(
                !report.success && !report.execution_started && !out.exists(),
                "{source}: {report:?}"
            );
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_slice_byte_stores_require_proven_storage_and_width_before_execution() {
    for source in [
        r#"fn main()->i64{let mut a=[0u8;4];a[1..3].copy_from_slice(b"ABC");42}"#,
        r#"fn main()->i64{let mut a=[0u8;4];a[2..5].copy_from_slice(b"ABC");42}"#,
        r#"fn fill(a:&[u8;4]){a[0..3].copy_from_slice(b"ABC");}fn main()->i64{fill(&[0u8;4]);42}"#,
        r#"fn fill(a:&mut[u8;4]){a[0..3].copy_from_slice(b"ABC");}fn main()->i64{let mut a=[0u8;3];fill(&mut a);42}"#,
        r#"fn fill(a:&mut[u8;4]){a[0..3].copy_from_slice(b"ABC");}fn main()->i64{let mut a=[0u8;4];fill(&a);42}"#,
        r#"fn fill(a:&mut[u8;4]){a[0..3].copy_from_slice(b"ABC");}fn main()->i64{let mut a=[0u16;4];fill(&mut a);42}"#,
        r#"fn fill(a:&mut[u8;4]){a[0..3].copy_from_slice(b"ABC");}fn main()->i64{let mut a=[0u8;4];let r=&a;fill(&mut a);r[0]as i64}"#,
        r#"fn fill(a:&mut[u8;4],b:&mut[u8;4]){a[0..3].copy_from_slice(b"ABC");}fn main()->i64{let mut a=[0u8;4];fill(&mut a,&mut a);42}"#,
        "fn main()->i64{let mut a=[0u8;4];a[1..5].copy_from_slice(&42u32.to_le_bytes());42}",
        "fn main()->i64{let mut a=[0u8;4];a[3..1].copy_from_slice(&42u16.to_le_bytes());42}",
        "fn main()->i64{let mut a=[0u8;4];a[0..3].copy_from_slice(&42u32.to_le_bytes());42}",
        "fn main()->i64{let mut a=[0u8;4];a[0..4].copy_from_slice(&42u16.to_le_bytes());42}",
        "fn main()->i64{let mut a=[0u8;4];a[0..4].copy_from_slice(&42.to_le_bytes());42}",
        "fn main()->i64{let mut a=[42u8;4];let n=match a[0]{42=>1u32,7=>2u64,_=>3u32};a[0..4].copy_from_slice(&n.to_le_bytes());42}",
        "fn main()->i64{let mut a=[42u8;4];let n=match a[0]{42=>1u32,_=>2i32};a[0..4].copy_from_slice(&n.to_le_bytes());42}",
        "fn main()->i64{let mut a=[42u8;4];let n=match a[0]{42=>1u16,_=>2u16};a[0..4].copy_from_slice(&n.to_le_bytes());42}",
        "fn main()->i64{let mut a=[42u8;4];let r=match a[0]{ref b=>b};a[0..4].copy_from_slice(&1u32.to_le_bytes());*r as i64}",
        "fn main()->i64{let mut a=[42u8;4];let r=&a;let n=match a[0]{42=>1u32,_=>2u32};a[0..4].copy_from_slice(&n.to_le_bytes());r[0] as i64}",
        "fn main()->i64{let mut a=[0u16;4];a[0..4].copy_from_slice(&42u32.to_le_bytes());42}",
        "fn main()->i64{let a=[0u8;4];a[0..4].copy_from_slice(&42u32.to_le_bytes());42}",
        "fn main()->i64{let mut a=[0u8;4];let a=[1u8;4];a[0..4].copy_from_slice(&42u32.to_le_bytes());42}",
        "fn main()->i64{let mut a=[0u8;4];let b=&a;a[0..4].copy_from_slice(&42u32.to_le_bytes());b[0] as i64}",
        "fn main()->i64{let mut a=[0u8;4];a[0..4].copy_from_slice(&{a=[1u8;4];42u32}.to_le_bytes());42}",
        "fn main()->i64{let mut a=[0u8;4];#[cfg(any())]a[0..4].copy_from_slice(&1u32.to_le_bytes());42}",
        "fn main()->i64{let mut a=[0u8,#[cfg(any())]0u8];a[0..2].copy_from_slice(&1u16.to_le_bytes());42}",
        "fn main()->i64{let w=1u16;#[cfg(any())]let w=2u32;let mut a=[0u8;4];a[0..4].copy_from_slice(&w.to_le_bytes());42}",
        "fn main()->i64{let w=1u16;#[cfg(any())]let w=2u32;{let mut a=[0u8;4];a[0..4].copy_from_slice(&w.to_le_bytes());a[0] as i64}}",
        "fn main()->i64{let mut a=[0u8;4];let word:u32=true;a[0..4].copy_from_slice(&word.to_le_bytes());42}",
        "fn fill(w:u32){let mut a=[0u8;4];a[0..4].copy_from_slice(&w.to_le_bytes());}fn main()->i64{fill(true);42}",
        "struct Row{x:u32}impl Row{fn fill(&self,w:u32)->i64{let mut a=[0u8;4];a[0..4].copy_from_slice(&w.to_le_bytes());a[0] as i64}}fn main()->i64{let row=Row{x:0u32};row.fill(true)}",
        "fn write(a:&mut[u8;4]){a[0..4].copy_from_slice(&42u32.to_le_bytes());}fn main()->i64{let a=[0u8;2];write(&a);42}",
    ] {
        let path = temp_path("unsupported-byte-store.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            let out = temp_path("unsupported-byte-store");
            let report = compile_owned(&default_request(
                path.clone(),
                target,
                Some("main"),
                Some(out.clone()),
            ));
            assert!(
                !report.success && !report.execution_started && !out.exists(),
                "{source}: {report:?}"
            );
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_result_aliases_preserve_success_payloads_and_source_obligations() {
    if !super::jit::host_supports_jit() {
        return;
    }
    for (source, expected) in [
        (
            "enum Error{Bad}type Result<T>=std::result::Result<T,Error>;fn check(value:&std::result::Result<i64,bool>)->bool{std::result::Result::is_ok(value)}fn value()->Result<i64>{Ok(42)}fn main()->Result<i64>{value()}",
            Some(EvalValue::Int(42)),
        ),
        (
            "use core::result::Result as Outcome;type Result<T,E>=Outcome<T,E>;fn value()->Result<i64,bool>{Ok(42)}fn main()->Result<i64,bool>{value()}",
            Some(EvalValue::Int(42)),
        ),
        (
            r#"fn unused(_: [i64;1])->f64{1.0f64}
               type R<T>=std::result::Result<T,i64>;fn get()->R<String>{Ok("ok".to_string())}
               fn main()->R<i64>{let s=get()?;if s!="ok"{return Ok(7);}
                   let x:Option<String>=Some(get()?);
                   if x.as_deref().unwrap_or("missing")=="ok"{Ok(42)}else{Ok(9)}}"#,
            Some(EvalValue::Int(42)),
        ),
        (
            "mod std{pub mod result{pub type Result=bool;}}type Answer=std::result::Result;fn main()->Answer{true}",
            Some(EvalValue::Bool(true)),
        ),
        (
            "type Answer=std::result::Result<i64>;fn main()->Answer{42}",
            None,
        ),
        (
            "type Answer=std::result::Result<i64,Missing>;fn main()->Answer{42}",
            None,
        ),
        (
            "const Error:i64=7;type Answer=std::result::Result<i64,Error>;fn main()->Answer{42}",
            None,
        ),
    ] {
        let path = temp_path("result-alias.rs");
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert_eq!(report.success, expected.is_some(), "{source}: {report:?}");
            assert_eq!(report.eval_result, expected, "{source}: {report:?}");
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_named_scalar_reborrow_releases_the_parent_after_last_use() {
    for (valid, body) in [
        (true, "let q=&mut *p; *q=*q*10+2;"),
        (true, "let q=&mut *p; *q+=3; let v=*q; *p=v*6;"),
        (true, "{let p=&mut *p; *p=*p*10+1;} *p+=1;"),
        (false, "let q=&mut *p; *p=17; *q=23;"),
        (false, "let q=&mut *p; let v=*p; *q=v+1;"),
        (false, "let q=&mut *p; *q+=3; *p=17; let v=*q;"),
        (false, "let q=p; *q=23; *p=17;"),
        (false, "let q=&*p; *q=42;"),
        (false, "let q=&mut *p; *q=42u64;"),
        (false, "let &mut q=&mut *p; *q=42;"),
        (false, "let q=&mut *p; *q+=1; let q=4i64; *q=42;"),
        (false, "let q=&mut *p; *q+=1; let r=q; *p=17; *r=23;"),
    ] {
        let source = format!(
            "fn update(p:&mut i64){{{body}}}fn main()->i64{{let mut n:i64=4;update(&mut n);n}}"
        );
        check_rust_execution_cases(&[(valid, &source)]);
    }
}

#[test]
fn rust_scalar_writes_reach_the_caller_across_reborrows_and_early_returns() {
    check_rust_execution_cases(&[
        (
            true,
            "fn add(p:&mut i64){*p+={*p=35;7};}fn main()->i64{let mut n=5i64;add(&mut n);n}",
        ),
        (
            true,
            r#"fn digit(p: &mut i64, d: i64) { *p = *p * 10 + d; }
               fn update(p: &mut i64, next: Option<i64>) -> Option<i64> {
                   digit(&mut *p, 1);
                   *p = next?;
                   digit(p, 2);
                   Some(*p)
               }
               fn main() -> i64 {
                   let mut a: i64 = 3;
                   let mut b: i64 = 7;
                   let x = match update(&mut a, None) { Some(_) => 99, None => a };
                   match update(&mut b, Some(1)) { Some(n) => x + b + n - 13, None => 9 }
               }"#,
        ),
        (
            true,
            r#"fn pair(a: &mut i64, b: &mut i64) { *a = *a * 2; *b = *a + *b; }
               fn main() -> i64 {
                   let mut a: i64 = 8;
                   let mut b: i64 = 10;
                   pair(&mut a, &mut b);
                   a + b
               }"#,
        ),
        (
            false,
            r#"fn pair(a: &mut i64, b: &mut i64) { *a = 3; *b = *a + 1; }
               fn main() -> i64 { let mut n = 5; pair(&mut n, &mut n); n }"#,
        ),
        (
            false,
            r#"fn bad(p: &mut i64) { if false { *p = 37u64; } }
               fn main() -> i64 { let mut n = 42; bad(&mut n); n }"#,
        ),
        (
            false,
            r#"fn bad(p: &mut i64) { *p = &37i64; }
               fn main() -> i64 { let mut n = 4; bad(&mut n); n }"#,
        ),
        (
            false,
            r#"fn bad<'a>() -> &'a mut i64 { let mut n: i64 = 42; &mut n }
               fn main() -> i64 { *bad() }"#,
        ),
    ]);
}

#[test]
fn rust_nested_option_try_returns_from_the_enclosing_function() {
    check_rust_execution_cases(&[
        (
            true,
            r#"fn read(flag: bool, v: Option<i64>) -> Option<i64> {
                   let n = match flag { true => v, false => None }?;
                   Some(n + 2)
               }
               fn main() -> i64 {
                   let a = match read(false, Some(1)) { Some(_) => 0, None => 7 };
                   match read(true, Some(33)) { Some(n) => n + a, None => 11 }
               }"#,
        ),
        (
            false,
            r#"fn read(flag: bool, v: Option<i64>) -> Option<i64> {
                   let n = match flag { true => v, false => Some(2u64) }?;
                   Some(n)
               }
               fn main() -> i64 { let n = read(true, Some(42)); 42 }"#,
        ),
        (
            true,
            r#"type Maybe = Option<Option<i64>>;
               fn read(x: Maybe, take: Option<bool>) -> Option<i64> {
                   if take? { Some(x?? + 3) } else { Some(7) }
               }
               fn score(x: Maybe, b: Option<bool>) -> i64 {
                   match read(x, b) { Some(n) => n, None => 5 }
               }
               fn main() -> i64 {
                   score(Some(Some(17)), Some(true)) + score(Some(None), Some(true))
                       + score(None, Some(true)) + score(None, Some(false)) + score(None, None)
               }"#,
        ),
        (
            true,
            r#"struct Reader { item: Option<i64>, trace: i64 }
               impl Reader {
                   fn read(&mut self) -> Option<i64> {
                       self.trace = self.trace + 1;
                       let item = self.item?;
                       self.trace = self.trace + 10;
                       Some(item)
                   }
               }
               fn main() -> i64 {
                   let mut a = Reader { item: None, trace: 0 };
                   let mut b = Reader { item: Some(30), trace: 0 };
                   let x = match a.read() { Some(_) => 99, None => a.trace };
                   match b.read() { Some(n) => x + n + b.trace, None => 7 }
               }"#,
        ),
        (
            true,
            r#"struct Row { left: i64, right: i64 }
               struct Reader { item: Option<Row> }
               impl Reader {
                   fn read(&self) -> Option<i64> {
                       let row = self.item.as_ref()?;
                       Some(row.right - row.left)
                   }
               }
               fn main() -> i64 {
                   let a = Reader { item: None };
                   let b = Reader { item: Some(Row { left: 3, right: 40 }) };
                   let v = match a.read() { Some(_) => 7, None => 5 };
                   match b.read() { Some(n) => v + n, None => 9 }
               }"#,
        ),
        (
            false,
            r#"struct Row { value: i64 }
               struct Reader { item: Option<Row> }
               impl Reader {
                   fn read(&self) -> Option<i64> { let row = self.item?; Some(row.value) }
               }
               fn main() -> i64 {
                   let b = Reader { item: Some(Row { value: 42 }) };
                   match b.read() { Some(n) => n, None => 9 }
               }"#,
        ),
        (
            false,
            r#"struct Row { value: i64 }
               fn read(x: Option<Row>) -> Option<i64> { let r: &Row = x?; Some(r.value) }
               fn main() -> i64 { match read(Some(Row { value: 42 })) { Some(n) => n, None => 7 } }"#,
        ),
        (
            false,
            r#"fn read(x: Result<Option<i64>, i64>) -> Option<i64> { Some(x??) }
               fn main() -> i64 { let n = read(Ok(Some(42))); 42 }"#,
        ),
    ]);
}

#[test]
fn rust_option_try_returns_none_before_effects_and_preserves_owners() {
    if !super::jit::host_supports_jit() {
        return;
    }
    check_rust_refusal(
        "struct S{n:i64}impl S{fn read(&self,ref x:Option<i64>)->Option<i64>{let v=x?;Some(v)}}fn main(){let s=S{n:0};let v=s.read(Some(42i64));}",
        "Option ? requires an owned Option operand and Option return",
        false,
    );
    for (source, expected) in [
        (
            r#"
            static mut TRACE: i64 = 0;
            type Maybe<T> = std::option::Option<T>;
            fn next(ok: bool) -> Maybe<usize> {
                unsafe { TRACE = TRACE * 10 + 1; }
                if ok { Some(0usize) } else { None }
            }
            fn convert(ok: bool) -> Option<bool> {
                let index = next(ok)?;
                unsafe { TRACE = TRACE * 10 + 2; }
                Some(index == 0usize)
            }
            fn main() -> i64 {
                match convert(false) { Some(_) => return 7, None => {} }
                let result = match convert(true) { Some(v) => v, None => false };
                if result && unsafe { TRACE } == 112 { 42 } else { 8 }
            }
        "#,
            Some(EvalValue::Int(42)),
        ),
        (
            "fn read(x:Option<usize>)->Option<usize>{let v=x?;Some(v)}fn main()->i64{let x=if true{None}else{Some(42usize)};match read(x){Some(_)=>7,None=>42}}",
            Some(EvalValue::Int(42)),
        ),
        (
            "fn read(x:i64)->Option<usize>{let value=if x<0{None}else{Some(x as usize)};let index=value?;Some(index)}fn main()->i64{match read(42){Some(v)=>v as i64,None=>7}}",
            Some(EvalValue::Int(42)),
        ),
        (
            r#"struct Info<'a>{text:&'a str,suffix:Option<u8>}
               fn suffix()->Option<Option<u8>>{Some(Some(40u8))}
               fn read(text:&str)->Option<Info<'_>>{let suffix=suffix()?;Some(Info{text,suffix})}
               fn main()->i64{match read("ab"){Some(x)=>match x.suffix{Some(n)=>n as i64+x.text.len() as i64,None=>8},None=>7}}"#,
            Some(EvalValue::Int(42)),
        ),
        (
            r#"struct Info<'a>{text:&'a str}
               fn read(a:&str,b:&str)->Option<Info<'_>>{Some(Info{text:a})}
               fn main()->i64{let x=read("ab","c");42}"#,
            None,
        ),
        (
            r#"struct Info<'a>{text:&'a str}
               fn read(a:&str)->Option<Info<'static>>{Some(Info{text:a})}
               fn main()->i64{let x=read("ab");42}"#,
            None,
        ),
        (
            "fn read(x:Option<i64>)->Option<i64>{let a=x?;let b=x?;Some(a+b)}fn main()->i64{match read(Some(21)){Some(v)=>v,None=>7}}",
            Some(EvalValue::Int(42)),
        ),
        (
            "fn read(x:Option<String>)->Option<i64>{let a=x?;let b=x?;Some(42)}fn main(){let v=read(None);}",
            None,
        ),
        (
            "fn read(x:Option<&mut i64>)->Option<i64>{let a=x?;let b=x?;Some(42)}fn main(){let v=read(None);}",
            None,
        ),
        (
            "fn read()->Option<i64>{let x=Some(Box::new(42i64));let a=x?;let b=x?;Some(42)}fn main(){let v=read();}",
            None,
        ),
        (
            "fn get()->Result<Option<usize>,i64>{Ok(Some(42usize))}fn read()->Result<Option<usize>,i64>{let v=get()?;Ok(v)}fn main()->i64{let value=read();42}",
            Some(EvalValue::Int(42)),
        ),
        (
            "fn get()->Result<Option<usize>,i64>{Ok(Some(42usize))}fn read()->Option<usize>{let v=get()?;v}fn main(){let v=read();}",
            None,
        ),
        (
            "fn read(x:&Option<usize>)->Option<usize>{let v=x?;Some(v)}fn main(){let v=read(&Some(42usize));}",
            None,
        ),
        (
            "fn read(ref x:Option<usize>)->Option<usize>{let v=x?;Some(v)}fn main(){let v=read(Some(42usize));}",
            None,
        ),
        (
            "struct S{n:i64}impl S{fn read(&self,ref x:i64)->i64{42}}fn main()->i64{S{n:0}.read(1)}",
            Some(EvalValue::Int(42)),
        ),
        (
            "struct S{n:i64}impl S{fn read(&self,ref x:i64)->i64{*x+1}}fn main()->i64{S{n:0}.read(41)}",
            Some(EvalValue::Int(42)),
        ),
        (
            "fn read(x:Option<usize>)->Option<usize>{let ref y=x;let v=y?;Some(v)}fn main(){let v=read(Some(42usize));}",
            None,
        ),
        (
            "fn get()->Result<Option<i64>,u8>{Ok(Some(1i64))}fn read()->Option<i64>{let mut x=Some(42i64);x=get();let v=x?;Some(v)}fn main(){let v=read();}",
            None,
        ),
        (
            "fn get()->Option<i64>{Ok(Some(42i64))}fn read()->Option<i64>{let v=get()?;Some(v)}fn main(){let v=read();}",
            None,
        ),
        (
            "fn take(x:Result<i64,u8>)->i64{42}fn read(x:Option<i64>)->Option<i64>{let v=x?;Some(take(v))}fn main(){let v=read(Some(42i64));}",
            None,
        ),
        (
            "fn read(x:Option<i64>)->Option<i64>{let n=x?;Some(n)}fn main(){let v:Result<Option<i64>,u8>=read(None);}",
            None,
        ),
        (
            "fn read(x:Option<usize>)->Result<Option<usize>,i64>{let v=x?;Ok(Some(v))}fn main(){let v=read(Some(1usize));}",
            None,
        ),
        (
            "struct Option{tag:bool,value:usize}fn read(x:Option)->std::option::Option<usize>{let v=x?;Some(v)}fn main(){let v=read(Option{tag:true,value:42});}",
            None,
        ),
        (
            "fn read(x:Option<usize>)->Option<u64>{let v:u64=x?;Some(v)}fn main(){let v=read(Some(42usize));}",
            None,
        ),
    ] {
        let path = temp_path("option-try.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(path).unwrap();
        assert_eq!(report.success, expected.is_some(), "{source}: {report:?}");
        assert_eq!(
            report.execution_started,
            expected.is_some(),
            "{source}: {report:?}"
        );
        assert_eq!(report.eval_result, expected, "{source}: {report:?}");
    }
}

#[test]
fn rust_unused_constants_do_not_require_runtime_contracts() {
    if !super::jit::host_supports_jit() {
        return;
    }
    for (source, executes) in [
        (
            "#[cfg(unknown)]mod optional{pub const UNUSED:i64=7;}fn main()->i64{42}",
            true,
        ),
        (
            "#[cfg(unknown)]mod optional{pub const VALUE:i64=7;}fn main()->i64{optional::VALUE+35}",
            false,
        ),
        (
            "#[cfg(unknown)]mod optional{pub static UNUSED:i64=7;}fn main()->i64{42}",
            false,
        ),
        ("const UNUSED:i64=missing();fn main()->i64{42}", false),
        ("const BAD:u8=256;fn main()->i64{42}", false),
        (
            "const UNUSED:i64=7;fn main()->i64{let UNUSED=42;UNUSED}",
            true,
        ),
    ] {
        let path = temp_path("unused-constant.rs");
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert_eq!(
                report.success && report.execution_started,
                executes,
                "{source} {profile:?}: {report:?}"
            );
            if executes {
                assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{report:?}");
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn linux_native_executables_execute_bodies_and_error_paths() {
    for (source, status) in [
        (
            "var value:Int=19;fn add(x:Int)->Int{return x+23;}fn main()->Int{value=add(value);return value;}",
            42,
        ),
        ("fn main()->void{return;}", 0),
        ("fn main()->Bool{return true;}", 1),
        ("fn main()->Int{return 298;}", 42),
        (
            "fn fail()->Int{throw 9;}fn main()->Int{try{fail();return 7;}catch 9{return 42;}return 8;}",
            42,
        ),
        ("fn fail()->Int{throw 9;}fn main()->Int{return fail();}", 1),
        (
            "fn values()->[Int]{return [20,22];}fn main()->Int{let items=values();return items[0]+items[1];}",
            42,
        ),
    ] {
        let path = temp_path("linux-native-runtime.in");
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            for target_triple in [None, Some("x86_64-unknown-linux-gnu")] {
                let out = temp_path("linux-native-runtime");
                let mut request = default_request(
                    path.clone(),
                    CompileTarget::Native,
                    Some("main"),
                    Some(out.clone()),
                );
                request.profile = profile;
                request.target_triple = target_triple.map(str::to_owned);
                let report = compile_owned(&request);
                assert!(
                    report.success && report.degradations.is_empty(),
                    "{source} {profile:?} {target_triple:?}: {report:?}"
                );
                assert_eq!(&fs::read(&out).unwrap()[..4], b"\x7fELF");
                assert_eq!(
                    std::process::Command::new(&out).status().unwrap().code(),
                    Some(status),
                    "{source} {profile:?} {target_triple:?}"
                );
                fs::remove_file(out).unwrap();
            }
        }
        fs::remove_file(path).unwrap();
    }
}

/// Programs a Linux native build refused before String results reached the
/// result channel and the string and print routines were embedded.
const LINUX_REFUSED_FIXTURES: [&str; 15] = [
    "classes/class-basic.in",
    "classes/class-extends.in",
    "classes/class-interface-dispatch.in",
    "classes/class-method-override.in",
    "classes/interface-basic.in",
    "control-flow/match-string.in",
    "errors/throw-caught.in",
    "errors/throw-from-function.in",
    "errors/throw.in",
    "errors/try-catch.in",
    "functions/string-return.in",
    "runtime/print.in",
    "runtime/string-ops.in",
    "types/string-aliases.in",
    "types/string-concat.in",
];

fn linux_fixture(fixture: &str) -> OwnedCompileRequest {
    // The cross-target route emits the same executable on every host.
    let out = temp_path("linux-refused-fixture");
    let mut request = default_request(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../conformance")
            .join(fixture),
        CompileTarget::Native,
        Some("main"),
        Some(out),
    );
    request.target_triple = Some("x86_64-unknown-linux-gnu".to_string());
    request
}

#[test]
fn linux_executables_build_the_previously_refused_fixtures() {
    for fixture in LINUX_REFUSED_FIXTURES {
        let request = linux_fixture(fixture);
        let report = compile_owned(&request);
        assert!(
            report.success && report.degradations.is_empty(),
            "{fixture}: {report:?}"
        );
        let out = request.out.unwrap();
        assert_eq!(&fs::read(&out).unwrap()[..4], b"\x7fELF", "{fixture}");
        fs::remove_file(out).unwrap();

        // The result channel takes the entry's String result as well.
        let source = fs::read_to_string(&request.path).unwrap();
        let module = in_lang_parse::parse_in_source(&source).unwrap();
        let module = super::native::native_entry_module(&module, "main");
        let executable =
            crate::native_emit::elf::lower_x86_executable_with_result_channel(&module, "main");
        let executable = executable.expect("{fixture}: result channel executable");
        assert_eq!(&executable[..4], b"\x7fELF", "{fixture}");
    }
}

#[test]
fn linux_runtime_routines_serve_only_what_the_jit_serves() {
    let out = temp_path("linux-runtime-selection");
    for (source, error) in [
        // A wrapper with no embedded routine is refused by name.
        (
            "fn main()->Int{let text=read-file(\"x\");return str-len(text);}",
            "native ELF unresolved runtime import `read-file`",
        ),
        // The runtime's own names are not wrapper calls. The JIT refuses them
        // as imports, so an executable does too.
        (
            "fn main()->Int{__inrt_print(\"x\");return 0;}",
            "unresolved runtime import `__inrt_print`",
        ),
        (
            "fn main()->Int{__inrt_print_int(1);return 0;}",
            "unresolved runtime import `__inrt_print_int`",
        ),
        (
            "fn main()->Int{if __inrt_str_eq(\"a\",\"a\"){return 0;}return 1;}",
            "unresolved runtime import `__inrt_str_eq`",
        ),
        (
            "fn main()->Int{if __inrt_str_contains(\"ab\",\"a\"){return 0;}return 1;}",
            "unresolved runtime import `__inrt_str_contains`",
        ),
        // A call with another contract never reaches a routine.
        (
            "fn main()->Int{print(42);return 0;}",
            "expected String, got Int",
        ),
        (
            "fn main()->Int{print-int(\"42\");return 0;}",
            "expected Int, got String",
        ),
        ("fn main()->Int{print();return 0;}", "expects 1 args, got 0"),
        (
            "fn main()->Int{if str_eq(\"a\"){return 0;}return 1;}",
            "expects 2 args, got 1",
        ),
        (
            "fn print(value:Int)->Void;\nfn main()->Int{print(42);return 0;}",
            "incompatible native runtime declaration `print`",
        ),
        (
            "fn print(value:String)->Int;\nfn main()->Int{return print(\"x\");}",
            "incompatible native runtime declaration `print`",
        ),
        (
            "fn str_eq(left:Int,right:Int)->Bool;\nfn main()->Int{if str_eq(1,1){return 0;}return 1;}",
            "incompatible string equality declaration",
        ),
    ] {
        let path = temp_path("linux-runtime-refusal.in");
        fs::write(&path, source).unwrap();
        let mut request =
            default_request(path, CompileTarget::Native, Some("main"), Some(out.clone()));
        request.target_triple = Some("x86_64-unknown-linux-gnu".to_string());
        let report = compile_owned(&request);
        assert!(!report.success, "{source}: {report:?}");
        assert!(
            report
                .error
                .as_deref()
                .is_some_and(|message| message.contains(error)),
            "{source}: expected {error:?}, got {report:?}"
        );
        assert!(!out.exists(), "{source} wrote an artifact");
    }
    // A body of the program's own keeps its meaning, as it does in the JIT.
    for (source, status) in [
        (
            "fn print(value:Int)->Int{return value+1;}\nfn main()->Int{return print(20);}",
            21,
        ),
        (
            "fn print(value:String)->Void{__inrt_print_int(str-len(value));}\nfn main()->Int{print(\"abc\");return 0;}",
            -1,
        ),
    ] {
        let path = temp_path("linux-runtime-body.in");
        fs::write(&path, source).unwrap();
        let mut request =
            default_request(path, CompileTarget::Native, Some("main"), Some(out.clone()));
        request.target_triple = Some("x86_64-unknown-linux-gnu".to_string());
        let report = compile_owned(&request);
        if status < 0 {
            // The body itself calls a name the runtime does not serve.
            assert!(!report.success, "{source}: {report:?}");
            assert!(
                report
                    .error
                    .as_deref()
                    .is_some_and(|error| error.contains("__inrt_print_int")),
                "{source}: {report:?}"
            );
            continue;
        }
        assert!(report.success, "{source}: {report:?}");
        assert_eq!(&fs::read(&out).unwrap()[..4], b"\x7fELF", "{source}");
        fs::remove_file(&out).unwrap();
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn linux_native_executables_print_and_concat_like_the_jit() {
    for (source, stdout, status) in [
        (
            include_str!("../../../conformance/runtime/print.in"),
            "value:42-70-9223372036854775808",
            0,
        ),
        (
            "fn main()->Int{print(\"Lλ\");print(\"\");print(\"雪\0tail\");print_int(0);print(\"|\");print-int(-1234567890);print(\"|\");print_int(9223372036854775807);print(\"R🦀\");return 37;}",
            "Lλ雪\0tail0|-1234567890|9223372036854775807R🦀",
            37,
        ),
        (
            "fn main()->Int{print-int(-9223372036854775807-1);return 0;}",
            "-9223372036854775808",
            0,
        ),
        (
            "fn greet(name:String,depth:Int)->String{if depth>0{return greet(name, depth - 1);}return \"hello \"+name;}\nfn main()->Int{let r=greet(\"world\",1);print(r);if r==\"hello world\"{return 0;}return 1;}",
            "hello world",
            0,
        ),
        (
            "fn main()->Int{print(str-concat(\"a\",\"λ\"));print(str_concat(\"b\",\"\"));return 0;}",
            "aλb",
            0,
        ),
    ] {
        let path = temp_path("linux-native-print.in");
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            for target_triple in [None, Some("x86_64-unknown-linux-gnu")] {
                let out = temp_path("linux-native-print");
                let mut request = default_request(
                    path.clone(),
                    CompileTarget::Native,
                    Some("main"),
                    Some(out.clone()),
                );
                request.profile = profile;
                request.target_triple = target_triple.map(str::to_owned);
                let report = compile_owned(&request);
                assert!(
                    report.success && report.degradations.is_empty(),
                    "{source} {profile:?} {target_triple:?}: {report:?}"
                );
                let output = std::process::Command::new(&out).output().unwrap();
                assert_eq!(
                    output.status.code(),
                    Some(status),
                    "{profile:?}: {output:?}"
                );
                assert_eq!(
                    output.stdout,
                    stdout.as_bytes(),
                    "{profile:?} {target_triple:?}"
                );
                assert!(output.stderr.is_empty(), "{output:?}");
                fs::remove_file(out).unwrap();
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn base_report_populates_fields_correctly() {
    let request = default_request(
        PathBuf::from("test.in"),
        CompileTarget::Jit,
        Some("main"),
        None,
    );
    let started = std::time::Instant::now();
    let jobs = 4;
    let report = base_report(&request, jobs, started);
    assert_eq!(report.schema_version, 1);
    assert!(report.owned);
    assert_eq!(report.path, "test.in");
    assert_eq!(report.module_id, "App");
    assert_eq!(report.target, "jit");
    assert_eq!(report.entry.as_deref(), Some("main"));
    assert_eq!(report.linkage, "executable");
    assert_eq!(report.frontend_level, "unsupported");
    assert_eq!(report.semantic_level, "failed");
    assert_eq!(report.backend_level, "owned-native-subset");
    assert_eq!(report.runtime_level, "inrt-jit");
    assert_eq!(report.jobs, 4);
    assert!(!report.success);

    let request_native =
        default_request(PathBuf::from("test2.in"), CompileTarget::Native, None, None);
    let report_native = base_report(&request_native, 1, started);
    assert_eq!(report_native.backend_level, "contract-only");
    assert_eq!(report_native.runtime_level, "none");
}

#[test]
fn unknown_statements_refuse_before_execution_across_profiles() {
    let statement = crate::core_ir::UNSUPPORTED_DEFINED_BODY;
    for (extension, text, marker) in [
        (
            "java",
            "class Probe { public static int main() { int x = 42; synchronized (\"lock\") { x = 7; } return x; } }",
            statement,
        ),
        (
            "py",
            "def main() -> int:\n    assert 0\n    return 42\n",
            statement,
        ),
        (
            "lua",
            "function main() local value = {42}; return end",
            statement,
        ),
        (
            "lua",
            "function main() local value = helper(1, function() end, 2); return end",
            statement,
        ),
        (
            "lua",
            "function main() local value = 1LL; return end",
            "#unsupported-number-literal",
        ),
        (
            "lua",
            "function main() local value = 0b10; return end",
            "#unsupported-number-literal",
        ),
        (
            "lua",
            "function main() print(0x2LL); return end",
            "#unsupported-number-literal",
        ),
        (
            "lua",
            "function main() global value = print(\"side\"); return end",
            statement,
        ),
    ] {
        let source = temp_path(&format!("unknown-statement.{extension}"));
        fs::write(&source, text).unwrap();
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(!report.success, "{extension} {profile:?}: {report:?}");
            assert!(!report.execution_started, "{report:?}");
            assert!(report.eval_result.is_none(), "{report:?}");
            assert!(
                report
                    .reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains(marker)),
                "{report:?}"
            );
        }
        fs::remove_file(source).unwrap();
    }
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_dynamic_string_concat_preserves_payloads_and_operand_order() {
    let original = "var trace:Int=0;\nvar word:String=\"λ\0\";\nfn left()->String{trace=trace*10+1;return word;}\nfn right()->String{trace=trace*10+2;return \"雪\";}\nfn stringentry()->String{return (left()+right())+\"!\";}\nfn main()->Int{let result=stringentry();if result==\"λ\0雪!\" && trace==12{return 42;}return 0;}";
    let canonical = crate::in_canonical::canonicalize_in_source(original).unwrap();
    for text in [original, canonical.as_str()] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path("dynamic-string-concat.in");
            fs::write(&source, text).unwrap();
            let mut request = default_request(
                source.clone(),
                CompileTarget::Jit,
                Some("stringentry"),
                None,
            );
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{profile:?} {text}: {report:?}");
            assert_eq!(report.eval_result, Some(EvalValue::Str("λ\0雪!".into())));
            request.entry = Some("main".into());
            let report = compile_owned(&request);
            assert!(report.success, "{profile:?} {text}: {report:?}");
            assert_eq!(report.eval_result, Some(EvalValue::Int(42)));
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_typed_string_globals_preserve_layout_values_and_mutability() {
    for (original, expected) in [
        (
            "const first:String=\"left\";\nvar sentinel:Int=42;\nconst second:String=\"right\";\nfn stringentry()->String{return second;}\nfn main()->Int{if first==\"left\" && second==\"right\" && sentinel==42{return 42;}return 0;}",
            "right",
        ),
        (
            "const empty:String=\"\";\nconst unicode:String=\"你好🦀\";\nconst multiline:String=\"first\n  //literal\n\n尾\";\nfn stringentry()->String{return multiline;}\nfn main()->Int{if empty==\"\" && unicode==\"你好🦀\" && multiline==\"first\\n  //literal\\n\\n尾\"{return 42;}return 0;}",
            "first\n  //literal\n\n尾",
        ),
        (
            "var text:String=\"initial\";\nconst other:String=\"other\";\nconst untouched:String=\"constant\";\nfn mutate()->String{if text!=\"initial\"{return \"wrong initial value\";}text=\"changed\";if text!=\"changed\"{return \"wrong replacement\";}text=other;return text;}\nfn stringentry()->String{return mutate();}\nfn main()->Int{let result=mutate();if result==\"other\" && other==\"other\" && untouched==\"constant\"{return 42;}return 0;}",
            "other",
        ),
    ] {
        let canonical = crate::in_canonical::canonicalize_in_source(original)
            .unwrap_or_else(|error| panic!("{original}: {error}"));
        for (form, text) in [("original", original), ("canonical", canonical.as_str())] {
            for profile in [
                crate::emit_profile::EmitProfile::Default,
                crate::emit_profile::EmitProfile::Lean,
                crate::emit_profile::EmitProfile::Harden,
            ] {
                let source = temp_path("typed-string-global.in");
                fs::write(&source, text).unwrap();
                let mut request = default_request(
                    source.clone(),
                    CompileTarget::Jit,
                    Some("stringentry"),
                    None,
                );
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(report.success, "{form} {profile:?} {text}: {report:?}");
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Str(expected.into())),
                    "{form} {profile:?} {text}"
                );
                request.entry = Some("main".into());
                let report = compile_owned(&request);
                assert!(report.success, "{form} {profile:?} {text}: {report:?}");
                assert_eq!(report.eval_result, Some(EvalValue::Int(42)));
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                {
                    let binary = temp_path("typed-string-global-native");
                    request.target = CompileTarget::Native;
                    request.out = Some(binary.clone());
                    let report = compile_owned(&request);
                    assert!(report.success, "{form} {profile:?} {text}: {report:?}");
                    assert_eq!(
                        std::process::Command::new(&binary).status().unwrap().code(),
                        Some(42),
                        "{form} {profile:?} {text}"
                    );
                    fs::remove_file(binary).unwrap();
                }
                fs::remove_file(source).unwrap();
            }
        }
    }
}

#[test]
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_typed_string_globals_retain_initializer_and_immutability_refusals() {
    for (text, code, reason) in [
        (
            "var text:String=make();\nfn make()->String{return \"runtime\";}\nfn main()->Int{return 42;}",
            None,
            "initializer",
        ),
        (
            "const text:String=42;\nfn main()->Int{return 42;}",
            Some("verify-type-mismatch"),
            "initializer expected String",
        ),
        (
            "const text:String=\"fixed\";\nfn main()->Int{text=\"changed\";return 42;}",
            Some("verify-immutable-global"),
            "cannot assign to constant global",
        ),
    ] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path("typed-string-global-refusal.in");
            fs::write(&source, text).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(!report.success, "{profile:?} {text}: {report:?}");
            assert!(report.eval_result.is_none(), "{report:?}");
            if let Some(code) = code {
                assert_eq!(report.reason_code.as_deref(), Some(code), "{report:?}");
            }
            assert!(
                report.reason.as_deref().unwrap_or("").contains(reason),
                "{report:?}"
            );
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_conditional_headers_preserve_quoted_braces_and_expression_effects() {
    for original in [
        "fn main()->Int {if \"{\"==\"{\" {return 42;} return 0;}",
        "fn main()->Int {var count:Int=0;while \"}\"==\"}\" && count<1 {count+=1;} return count+41;}",
        "fn main()->Int {let value=(if \"{\"==\"{\" {42} else {0});return value;}",
        "fn main()->Int {if \"{\"!=\"{\" {return 0;} else if \"}\"==\"}\" {return 42;} else {return 0;}}",
        "fn main()->Int {let value=(if false {0} else if \"{\"==\"{\" {42} else {0});return value;}",
        "fn main()->Int {var calls:Int=0;if ({calls+=1;calls==1}) {return calls+41;} return 0;}",
        "fn main()->Int {var checks:Int=0;var turns:Int=0;while ({checks+=1;turns<1}) {turns+=1;} return checks+turns+39;}",
        "struct Flag {Bool ready}\nfn main()->Int {if (Flag {ready:true}).ready {return 42;} return 0;}",
        "struct Flag {Bool ready}\nfn main()->Int {while (Flag {ready:true}).ready {return 42;} return 0;}",
    ] {
        let canonical = crate::in_canonical::canonicalize_in_source(original)
            .unwrap_or_else(|error| panic!("{original}: {error}"));
        for (form, text) in [("original", original), ("canonical", canonical.as_str())] {
            for profile in [
                crate::emit_profile::EmitProfile::Default,
                crate::emit_profile::EmitProfile::Lean,
                crate::emit_profile::EmitProfile::Harden,
            ] {
                let source = temp_path("conditional-header.in");
                fs::write(&source, text).unwrap();
                let mut request =
                    default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(report.success, "{form} {profile:?} {text}: {report:?}");
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(42)),
                    "{form} {profile:?} {text}"
                );
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                {
                    let binary = temp_path("conditional-header-native");
                    request.target = CompileTarget::Native;
                    request.out = Some(binary.clone());
                    let report = compile_owned(&request);
                    assert!(report.success, "{form} {profile:?} {text}: {report:?}");
                    assert_eq!(
                        std::process::Command::new(&binary).status().unwrap().code(),
                        Some(42),
                        "{form} {profile:?} {text}"
                    );
                    fs::remove_file(binary).unwrap();
                }
                fs::remove_file(source).unwrap();
            }
        }
    }
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn unit_aggregate_layouts_refuse_until_zero_width_storage_is_supported() {
    for text in [
        "fn main()->i64{let items=[()];match items[0]{()=>42}}",
        "struct Pair{unit:(),answer:i64}fn main()->i64{let value=Pair{unit:(),answer:42};value.answer}",
        "fn main()->i64{let value=((),42);value.1}",
        "fn main()->i64{let items=vec![()];if items.len()==1{42}else{0}}",
    ] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path("unit-layout-refused.rs");
            fs::write(&source, text).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(!report.success, "{text} {profile:?}: {report:?}");
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn inline_constants_refuse_runtime_dependencies_and_invalid_unused_values() {
    for text in [
        "fn main()->i64{let runtime=42;let value=const{runtime};value}",
        "fn runtime()->i64{42}fn main()->i64{let value=const{runtime()};value}",
        "static VALUE:i64=42;fn main()->i64{let value=const{VALUE};value}",
        "fn runtime()->i64{0}fn main()->i64{let value=const{if true{42}else{runtime()}};value}",
        "fn main()->i64{let value=const{let invalid:i64=false;42};value}",
        "struct Pair{x:i64}fn main()->i64{let value=const{let invalid=Pair{x:false};42};value}",
        "fn main()->i64{let value=const{9223372036854775807+1};value}",
        "fn main()->i64{let value=const{return 42;};value}",
    ] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path("inline-const-refused.rs");
            fs::write(&source, text).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(!report.success, "{text} {profile:?}: {report:?}");
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_inline_constants_execute_only_folded_values() {
    for text in [
        "fn main()->i64{let value=const {let base=20;base+22};value}",
        "fn main()->i64{let value=const{let mut x=20;let y={x+=1;x};x+y};value}",
        "fn main()->i64{let value=const {let mut sum=0;let mut i=0;while i<7{sum+=i;i+=1;}sum*2};value}",
        "const BASE:i64=20;fn main()->i64{let value=const{BASE+22};value}",
        "fn main()->i64{let value=const{if true{42}else{0}};value}",
        "fn main()->i64{let value=const{let a=[20,22];a[0]+a[1]};value}",
        "struct Pair{x:i64,y:i64}fn main()->i64{let value=const{Pair{x:20,y:22}};value.x+value.y}",
        "fn main()->i64{let value=const{(const{20})+22};value}",
        "fn main()->i64{let value=const{let yes=true;yes && true};if value{42}else{0}}",
        "fn main()->i64{let value=const{\"answer\"};if value==\"answer\"{42}else{0}}",
        "fn main()->i64{let value=const{let mut a=[20,0];a[1]=22;a};value[0]+value[1]}",
    ] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path("inline-const.rs");
            fs::write(&source, text).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{text} {profile:?}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{text} {profile:?}"
            );
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                let binary = temp_path("inline-const-native");
                request.target = CompileTarget::Native;
                request.out = Some(binary.clone());
                let report = compile_owned(&request);
                assert!(report.success, "{text} {profile:?}: {report:?}");
                assert_eq!(
                    std::process::Command::new(&binary).status().unwrap().code(),
                    Some(42),
                    "{text} {profile:?}"
                );
                fs::remove_file(binary).unwrap();
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_unit_values_preserve_types_effects_parameters_and_returns() {
    for text in [
        "fn main()->i64{let x=match (){()=>42};x}",
        "fn main()->i64{match (){()=>42}}",
        "fn main()->i64{let mut x=0;match (){()=>{x=42;}}x}",
        "static mut CALLS:i64=0;fn unit(){unsafe{CALLS+=1;}}fn main()->i64{match unit(){()=>unsafe{CALLS+41}}}",
        "fn unit()->(){()}fn main()->i64{let x=match unit(){()=>42};x}",
        "fn main()->i64{let u:()=if true{()}else{()};let x=match u{()=>42};x}",
        "fn take(unit:())->i64{let alias=unit;match alias{()=>42}}fn main()->i64{take(())}",
        "fn take(a:i64,unit:(),b:i64)->i64{match unit{()=>a+b}}fn main()->i64{take(20,(),22)}",
        "static mut CALLS:i64=0;fn touch()->(){unsafe{CALLS+=1;}return ();}fn main()->i64{let value=touch();match value{()=>unsafe{CALLS+41}}}",
        "static mut CALLS:i64=0;fn touch(){unsafe{CALLS+=1;}}fn relay(){return touch();}fn main()->i64{relay();unsafe{CALLS+41}}",
        "static mut CALLS:i64=0;fn touch(){unsafe{CALLS+=1;}}fn take(a:i64,unit:(),b:i64)->i64{match unit{()=>a+b}}fn main()->i64{take(20,touch(),unsafe{CALLS+21})}",
        "fn main()->i64{let x=match (){u if u==()=>42,_=>0};x}",
        "fn main()->i64{if ()==(){42}else{0}}",
        "fn main()->i64{let x=const{()};match x{()=>42}}",
        "fn main()->i64{let x=const{let y=42;};match x{()=>42}}",
        "fn choose(flag:bool)->(){if flag{return ();}()}fn main()->i64{let x=choose(true);match x{()=>42}}",
    ] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path("unit-value.rs");
            fs::write(&source, text).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{text} {profile:?}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{text} {profile:?}"
            );
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                let binary = temp_path("unit-value-native");
                request.target = CompileTarget::Native;
                request.out = Some(binary.clone());
                let report = compile_owned(&request);
                assert!(report.success, "{text} {profile:?}: {report:?}");
                assert_eq!(
                    std::process::Command::new(&binary).status().unwrap().code(),
                    Some(42),
                    "{text} {profile:?}"
                );
                fs::remove_file(binary).unwrap();
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_match_values_preserve_selected_effects_bindings_and_control_flow() {
    for text in [
        "fn main()->i64{let tag=1;let value=match tag{0=>20,1=>42,_=>0};value}",
        "fn main()->i64{let x=match 1{n if {return 42;}=>0,_=>0};x}",
        "fn main()->i64{let x=match true{true=>42,false=>0};x}",
        "static mut CALLS:i64=0;fn source()->i64{unsafe{CALLS+=1;}2}fn main()->i64{let x=match source(){0=>0,n if n==2=>41,_=>0};unsafe{x+CALLS}}",
        "fn main()->i64{let mut x=20;let y=match 1{0=>{x=0;0},_=>{x+=1;x}};x+y}",
        "fn main()->i64{let x=20;let y=match 22{x=>x};x+y}",
        "fn main()->i64{let x=match 0{0=>return 42,_=>0};x}",
        "fn main()->i64{let x:i64=match true{true=>return 42,false=>return 0};x}",
        "fn main()->i64{let mut v=match 1{0=>vec![0],_=>vec![20]};v.push(22);v[0]+v[1]}",
        "fn take(prefix:i64,v:Vec<i64>)->i64{prefix+v[0]+v[1]}fn main()->i64{take(1,match 1{0=>vec![0],_=>vec![20,21]})}",
        "struct Pair{x:i64,y:i64}fn main()->i64{let p=match false{true=>Pair{x:0,y:0},false=>Pair{x:20,y:22}};p.x+p.y}",
        "fn main()->i64{let p=match 1{0=>(0,0),_=>(20,22)};p.0+p.1}",
        "fn main()->i64{let x=match (20,22){(a,b) if a==20=>a+b,_=>0};x}",
        "fn main()->i64{let x=match [20,22]{[a,b] if a==20=>a+b,_=>0};x}",
        "fn main()->i64{let x=if let (20,value)=(20,42){value}else{0};x}",
        "fn main()->i64{let mut sum=0;for i in 0..3{let x=match i{1=>continue,_=>i};sum+=x;}sum+40}",
        "fn main()->i64{let mut sum=0;while sum<1{let x=match sum{0=>{sum=42;break;},_=>0};sum+=x;}sum}",
        "static mut CALLS:i64=0;fn main()->i64{let x=match 1{n if {unsafe{CALLS+=1;}false}=>0,n if n==1=>41,_=>0};unsafe{x+CALLS}}",
        "fn main()->i64{let mut values=[20,22];let x=match values{[a,b] if {values[0]=0;true}=>a+b,_=>0};x}",
        "fn main()->i64{let x=match 1{0=>0,_=>match true{true=>42,false=>0}};x}",
        "fn main()->i64{let x=match false{true=>0.0,false=>42.0};x as i64}",
        "fn main()->i64{let x=match 1{0=>\"no\",_=>\"yes\"};if x==\"yes\"{42}else{0}}",
    ] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path("match-value.rs");
            fs::write(&source, text).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{text} {profile:?}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{text} {profile:?}"
            );
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                let binary = temp_path("match-value-native");
                request.target = CompileTarget::Native;
                request.out = Some(binary.clone());
                let report = compile_owned(&request);
                assert!(report.success, "{text} {profile:?}: {report:?}");
                assert_eq!(
                    std::process::Command::new(&binary).status().unwrap().code(),
                    Some(42),
                    "{text} {profile:?}"
                );
                fs::remove_file(binary).unwrap();
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_conditional_and_block_values_preserve_scope_effects_and_control_flow() {
    for text in [
        "static mut CALLS:i64=0;fn take(unit:())->i64{unsafe{CALLS+41}}fn main()->i64{take({unsafe{CALLS+=1;}})}",
        "fn main()->i64{let x=if {return 42;}{0}else{1};x}",
        "fn main()->i64{let x=if true{{return 42;}}else{0};x}",
        "static mut CALLS:i64=0;fn touch(){unsafe{CALLS+=1;}}fn main()->i64{let unit=touch();unsafe{CALLS+41}}",
        "static mut CALLS:i64=0;fn main()->i64{let mut n=0;for i in 0..3{unsafe{CALLS+=1;if CALLS>3{return 0;}}let x=if i<2{continue;}else{42};n=x;}n}",
        "fn take(prefix:i64,v:Vec<i64>)->i64{prefix+v[0]+v[1]} fn main()->i64{take(1,if false{vec![0]}else{vec![20,21]})}",
        "struct Pair{x:i64,y:i64} fn take(prefix:i64,p:Pair)->i64{prefix+p.x+p.y} fn main()->i64{take(1,if true{Pair{x:20,y:21}}else{Pair{x:0,y:0}})}",
        "fn values()->Vec<i64>{let v=if true{return Vec::with_capacity(10);}else{vec![0]};v} fn main()->i64{let mut v=values();v.push(42);if v.capacity()>=10{v[0]}else{0}}",
        "fn main()->i64{let choose=|flag:bool| if flag{let value=42;value}else{0};choose(true)}",
        "fn main()->i64{let mut v=if true{vec![20]}else{vec![0]};v.push(22);v[0]+v[1]}",
        "fn main()->i64{let v:Vec<i64>=if false{vec![0]}else{vec![20,22]};v[0]+v[1]}",
        "fn main()->i64{let mut x=20;let y={x+=1;x};x+y}",
        "fn main()->i64{let x=20;let y={let x=22;x};x+y}",
        "fn main()->i64{let x=if false{0}else if true{42}else{1};x}",
        "fn take(x:i64,y:i64)->i64{x+y} fn main()->i64{let mut x=20;take({x+=1;x},{x+=1;x})-1}",
        "static mut CALLS:i64=0;fn count()->bool{unsafe{CALLS+=1;}false} fn main()->i64{let x=if count(){unsafe{CALLS+=100;}0}else{41};unsafe{x+CALLS}}",
        "fn main()->i64{let x=if true{return 42;}else{0};x}",
        "fn main()->i64{let x:i64=if true{return 42;}else{return 0;};x}",
        "fn take(v:Vec<i64>)->i64{v[0]+v[1]} fn main()->i64{take(if false{vec![0]}else{vec![20,22]})}",
        "struct Pair{x:i64,y:i64} fn main()->i64{let p=if false{Pair{x:0,y:0}}else{let x=20;Pair{x,y:22}};p.x+p.y}",
        "fn main()->i64{let mut i=0;let mut n=0;while i<3{i+=1;let x=if i<3{continue;}else{42};n=x;}n}",
        "fn main()->i64{let mut x=0;while true{let y=if true{x=42;break;}else{0};x=y;}x}",
        "fn main()->i64{let values={let x=20;[x,22]};values[0]+values[1]}",
        "fn main()->i64{let mut v:Vec<i64>=if false{Vec::with_capacity(1)}else{Vec::with_capacity(10)};v.push(42);if v.capacity()>=10{v[0]}else{0}}",
        "fn main()->i64{let y={let x=20;x+22};y}",
        "fn main()->i64{let value=if false{0.0}else{42.0};value as i64}",
        "fn main()->i64{let value=if false{false}else{true};if value{42}else{0}}",
        "fn main()->i64{let text=if false{\"wrong\"}else{let name=\"answer\";name};if text==\"answer\"{42}else{0}}",
        "fn main()->i64{let pair=if false{(0,0)}else{let x=20;(x,22)};pair.0+pair.1}",
        "fn main()->i64{(if true{[20,22]}else{[0,0]})[1]+20}",
        "fn main()->i64{let ignored={return 42;};0}",
        "fn main()->i64{let ignored={return 42;1}*0;0}",
        "fn main()->i64{let mut x=0;let y={x=42;7}*0;x+y}",
        "fn main()->i64{let ignored={return 42;true}&&false;0}",
        "struct Pair{x:i64,y:i64} impl Pair{fn sum(&self)->i64{self.x+self.y}} fn main()->i64{{let p=Pair{x:20,y:22};p}.sum()}",
    ] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path("conditional-block.rs");
            fs::write(&source, text).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{text} {profile:?}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{text} {profile:?}"
            );
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                let binary = temp_path("conditional-block-native");
                request.target = CompileTarget::Native;
                request.out = Some(binary.clone());
                let report = compile_owned(&request);
                assert!(report.success, "{text} {profile:?}: {report:?}");
                assert_eq!(
                    std::process::Command::new(&binary).status().unwrap().code(),
                    Some(42),
                    "{text} {profile:?}"
                );
                fs::remove_file(binary).unwrap();
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_dependency_modules_expand_before_verification_and_optimization() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let crate_name = format!("in_dependency_probe_{}_{}", std::process::id(), nonce);
    let vendor = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("vendor");
    let dependency = vendor.join(&crate_name);
    let sources = dependency.join("src");
    fs::create_dir_all(&sources).unwrap();
    for (name, value) in [("left", 20), ("right", 22)] {
        fs::write(sources.join(format!("{name}.rs")), format!(
            "static VALUE:i64={value};struct Entry{{value:i64}}fn helper(value:i64)->i64{{if value>0{{return value;}}0}}fn make()->Entry{{Entry{{value:VALUE}}}}pub fn answer()->i64{{helper(make().value)}}"
        )).unwrap();
    }
    for extension in ["rs", "in"] {
        let source = temp_path(&format!("dependency-before-verification.{extension}"));
        let ret = if extension == "rs" { "i64" } else { "Int" };
        fs::write(&source, format!(
        "fn main()->{ret}{{let first={crate_name}::left::answer;return invoke(first)+{crate_name}::right::answer();}}"
    )).unwrap();
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{profile:?}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{profile:?}: {report:?}"
            );
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                let binary = temp_path("dependency-before-verification-native");
                request.target = CompileTarget::Native;
                request.out = Some(binary.clone());
                let report = compile_owned(&request);
                assert!(report.success, "{profile:?}: {report:?}");
                assert_eq!(
                    std::process::Command::new(&binary).status().unwrap().code(),
                    Some(42)
                );
                if profile == crate::emit_profile::EmitProfile::Default {
                    let dependency_source = sources.join("right.rs");
                    let original = fs::read_to_string(&dependency_source).unwrap();
                    let changed = original.replace("VALUE:i64=22", "VALUE:i64=24");
                    assert_ne!(changed, original);
                    fs::write(&dependency_source, &changed).unwrap();
                    let updated = compile_owned(&request);
                    assert!(updated.success && !updated.cache_hit, "{updated:?}");
                    assert_eq!(
                        std::process::Command::new(&binary).status().unwrap().code(),
                        Some(44)
                    );
                    let cached = compile_owned(&request);
                    assert!(cached.success && cached.cache_hit, "{cached:?}");
                    assert_eq!(
                        std::process::Command::new(&binary).status().unwrap().code(),
                        Some(44)
                    );
                    fs::write(&dependency_source, &original).unwrap();
                    let restored = compile_owned(&request);
                    assert!(restored.success && !restored.cache_hit, "{restored:?}");
                    assert_eq!(
                        std::process::Command::new(&binary).status().unwrap().code(),
                        Some(42)
                    );
                    fs::write(&dependency_source, &changed).unwrap();
                    request.profile = crate::emit_profile::EmitProfile::Lean;
                    let alternate = compile_owned(&request);
                    assert!(alternate.success, "{alternate:?}");
                    assert_eq!(
                        std::process::Command::new(&binary).status().unwrap().code(),
                        Some(44)
                    );
                    fs::write(&dependency_source, original).unwrap();
                    request.profile = crate::emit_profile::EmitProfile::Default;
                    let restored = compile_owned(&request);
                    assert!(restored.success && !restored.cache_hit, "{restored:?}");
                    assert_eq!(
                        std::process::Command::new(&binary).status().unwrap().code(),
                        Some(42)
                    );
                }
                fs::remove_file(binary).unwrap();
            }
        }
        fs::remove_file(source).unwrap();
    }
    fs::remove_dir_all(dependency).unwrap();
    let _ = fs::remove_dir(vendor);
}

#[test]
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_function_addresses_preserve_targets_and_indirect_arguments() {
    for text in [
        "fn answer()->Int{return 42;}\nfn main()->Int{let pointer:Int=answer;return invoke(pointer);}",
        "fn next(value:Int)->Int{return value+1;}\nfn main()->Int{let pointer:Int=next;return invoke1(pointer,41);}",
        "fn add(a:Int,b:Int)->Int{return a+b;}\nfn main()->Int{let pointer:Int=add;return invoke2(pointer,20,22);}",
        "fn add(a:Int,b:Int)->Int{return a+b;}\nfn pointer()->Int{return add;}\nfn twenty()->Int{return 20;}\nfn twenty_two()->Int{return 22;}\nfn main()->Int{return invoke2(pointer(),twenty(),twenty_two());}",
        "fn next(value:Int)->Int{return value+1;}\nfn main()->Int{let pointers:[Int]=[next];return invoke1(pointers[0],41);}",
        "fn target(value:Int)->Int{return value+1;}\nfn main()->Int{let pointer:Int=target;if pointer!=0{return 42;}return 0;}",
        "fn fail(value:Int)->Int{throw value;return 0;}\nfn bridge()->Int{let pointer:Int=fail;return invoke1(pointer,7);}\nfn main()->Int{try {bridge();return 0;} catch 7 {return 42;} return 0;}",
    ] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path("function-address.in");
            fs::write(&source, text).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{text} {profile:?}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{text} {profile:?}"
            );
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                let binary = temp_path("function-address-native");
                request.target = CompileTarget::Native;
                request.out = Some(binary.clone());
                let report = compile_owned(&request);
                assert!(report.success, "{text} {profile:?}: {report:?}");
                assert_eq!(
                    std::process::Command::new(&binary).status().unwrap().code(),
                    Some(42),
                    "{text} {profile:?}"
                );
                fs::remove_file(binary).unwrap();
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn icore_symbol_names_resolve_declared_parameters_exactly() {
    for (extension, text) in [
        (
            "icore",
            "{\"icoreVersion\": 2, \"decls\": [{\"kind\": \"function\", \"name\": \"take\", \"params\": [{\"name\": \"bad value\", \"type\": \"Int\"}], \"return\": \"Int\", \"body\": [{\"kind\": \"if\", \"cond\": {\"kind\": \"binary\", \"op\": \"==\", \"lhs\": {\"kind\": \"ident\", \"name\": \"bad value\"}, \"rhs\": 42}, \"then_body\": [{\"kind\": \"return\", \"value\": {\"kind\": \"ident\", \"name\": \"bad value\"}}], \"else_body\": [{\"kind\": \"return\", \"value\": 0}]}]}, {\"kind\": \"function\", \"name\": \"main\", \"params\": [], \"return\": \"Int\", \"body\": [{\"kind\": \"return\", \"value\": {\"kind\": \"call\", \"callee\": \"take\", \"args\": [42]}}]}]}",
        ),
        (
            "icore",
            "{\"icoreVersion\": 2, \"decls\": [{\"kind\": \"function\", \"name\": \"take\", \"params\": [{\"name\": \"bad..value\", \"type\": \"Int\"}], \"return\": \"Int\", \"body\": [{\"kind\": \"if\", \"cond\": {\"kind\": \"binary\", \"op\": \"==\", \"lhs\": {\"kind\": \"ident\", \"name\": \"bad..value\"}, \"rhs\": 42}, \"then_body\": [{\"kind\": \"return\", \"value\": {\"kind\": \"ident\", \"name\": \"bad..value\"}}], \"else_body\": [{\"kind\": \"return\", \"value\": 0}]}]}, {\"kind\": \"function\", \"name\": \"main\", \"params\": [], \"return\": \"Int\", \"body\": [{\"kind\": \"return\", \"value\": {\"kind\": \"call\", \"callee\": \"take\", \"args\": [42]}}]}]}",
        ),
        (
            "icore",
            "{\"icoreVersion\": 2, \"decls\": [{\"kind\": \"function\", \"name\": \"take\", \"params\": [{\"name\": \"данные\", \"type\": \"Int\"}], \"return\": \"Int\", \"body\": [{\"kind\": \"if\", \"cond\": {\"kind\": \"binary\", \"op\": \"==\", \"lhs\": {\"kind\": \"ident\", \"name\": \"данные\"}, \"rhs\": 42}, \"then_body\": [{\"kind\": \"return\", \"value\": {\"kind\": \"ident\", \"name\": \"данные\"}}], \"else_body\": [{\"kind\": \"return\", \"value\": 0}]}]}, {\"kind\": \"function\", \"name\": \"main\", \"params\": [], \"return\": \"Int\", \"body\": [{\"kind\": \"return\", \"value\": {\"kind\": \"call\", \"callee\": \"take\", \"args\": [42]}}]}]}",
        ),
        (
            "icore",
            "{\"icoreVersion\": 2, \"decls\": [{\"kind\": \"function\", \"name\": \"take\", \"params\": [{\"name\": \"正常\", \"type\": \"Int\"}], \"return\": \"Int\", \"body\": [{\"kind\": \"if\", \"cond\": {\"kind\": \"binary\", \"op\": \"==\", \"lhs\": {\"kind\": \"ident\", \"name\": \"正常\"}, \"rhs\": 42}, \"then_body\": [{\"kind\": \"return\", \"value\": {\"kind\": \"ident\", \"name\": \"正常\"}}], \"else_body\": [{\"kind\": \"return\", \"value\": 0}]}]}, {\"kind\": \"function\", \"name\": \"main\", \"params\": [], \"return\": \"Int\", \"body\": [{\"kind\": \"return\", \"value\": {\"kind\": \"call\", \"callee\": \"take\", \"args\": [42]}}]}]}",
        ),
    ] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path(&format!("symbol-name.{extension}"));
            fs::write(&source, text).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{text} {profile:?}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{text} {profile:?}"
            );
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                let binary = temp_path("shared-symbol-name-native");
                request.target = CompileTarget::Native;
                request.out = Some(binary.clone());
                let report = compile_owned(&request);
                assert!(report.success, "{text} {profile:?}: {report:?}");
                assert_eq!(
                    std::process::Command::new(&binary).status().unwrap().code(),
                    Some(42),
                    "{text} {profile:?}"
                );
                fs::remove_file(binary).unwrap();
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn shared_unit_fronts_preserve_void_values_and_matches() {
    for (extension, text) in [
        (
            "in",
            "fn unit()->void {return ();}\nfn main()->Int {let value=unit();let answer=(match (value) {() -> {42}});return answer;}",
        ),
        (
            "icore",
            "{\"icoreVersion\": 2, \"decls\": [{\"kind\": \"function\", \"name\": \"main\", \"params\": [], \"return\": \"Int\", \"body\": [{\"kind\": \"return\", \"expr\": {\"kind\": \"match-value\", \"scrutinee\": {\"kind\": \"unit\"}, \"arms\": [{\"pattern\": \"()\", \"value\": 42}]}}]}]}",
        ),
    ] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path(&format!("unit-value.{extension}"));
            fs::write(&source, text).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{text} {profile:?}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{text} {profile:?}"
            );
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                let binary = temp_path("shared-unit-value-native");
                request.target = CompileTarget::Native;
                request.out = Some(binary.clone());
                let report = compile_owned(&request);
                assert!(report.success, "{text} {profile:?}: {report:?}");
                assert_eq!(
                    std::process::Command::new(&binary).status().unwrap().code(),
                    Some(42),
                    "{text} {profile:?}"
                );
                fs::remove_file(binary).unwrap();
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn shared_match_value_fronts_execute_and_preserve_errors() {
    for (extension, text) in [
        (
            "in",
            "fn main()->Int {let value=(match (20) {value if value==20 -> {let extra=22;value+extra} _ -> {0}});return value;}",
        ),
        (
            "in",
            "fn maybe()->Int {let value=(match (true) {true -> {throw 7;0} false -> {0}});return value;}\nfn main()->Int {try {maybe();return 0;} catch 7 {return 42;} return 0;}",
        ),
        (
            "in",
            "fn main()->Int {var sum:Int=0;for i in 0..3 {let value=(match (i) {1 -> {continue;} _ -> {i}});sum+=value;}return sum+40;}",
        ),
        (
            "icore",
            "{\"icoreVersion\": 2, \"decls\": [{\"kind\": \"function\", \"name\": \"main\", \"params\": [], \"return\": \"Int\", \"body\": [{\"kind\": \"return\", \"expr\": {\"kind\": \"match-value\", \"scrutinee\": 20, \"arms\": [{\"pattern\": \"value\", \"guard\": {\"kind\": \"binary\", \"op\": \"==\", \"lhs\": {\"kind\": \"ident\", \"name\": \"value\"}, \"rhs\": 20}, \"value\": {\"kind\": \"binary\", \"op\": \"+\", \"lhs\": {\"kind\": \"ident\", \"name\": \"value\"}, \"rhs\": 22}}, {\"pattern\": \"_\", \"value\": 0}]}}]}]}",
        ),
    ] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path(&format!("match-value.{extension}"));
            fs::write(&source, text).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{text} {profile:?}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{text} {profile:?}"
            );
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                let binary = temp_path("shared-match-value-native");
                request.target = CompileTarget::Native;
                request.out = Some(binary.clone());
                let report = compile_owned(&request);
                assert!(report.success, "{text} {profile:?}: {report:?}");
                assert_eq!(
                    std::process::Command::new(&binary).status().unwrap().code(),
                    Some(42),
                    "{text} {profile:?}"
                );
                fs::remove_file(binary).unwrap();
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn shared_conditional_block_fronts_execute_and_preserve_errors() {
    for (extension, text) in [
        (
            "in",
            "fn main()->Int { let base=20; let chosen=(if (false) {0} else {let local=22;local}); return base+chosen; }",
        ),
        (
            "in",
            "fn maybe()->Int {let x=({throw 7;0});return x;}\nfn main()->Int {try {maybe();return 0;} catch 7 {return 42;} return 0;}",
        ),
        (
            "in",
            "fn main()->Int {var sum:Int=0;for i in 0..3 {let value=({if i==1 {continue;} i});sum+=value;} return sum+40;}",
        ),
        (
            "icore",
            "{\"icoreVersion\": 2, \"decls\": [{\"kind\": \"function\", \"name\": \"main\", \"params\": [], \"return\": \"Int\", \"body\": [{\"kind\": \"return\", \"expr\": {\"kind\": \"conditional\", \"cond\": true, \"then\": {\"kind\": \"block\", \"body\": [{\"kind\": \"let\", \"name\": \"base\", \"type\": \"Int\", \"value\": 20}], \"result\": {\"kind\": \"binary\", \"op\": \"+\", \"lhs\": {\"kind\": \"ident\", \"name\": \"base\"}, \"rhs\": 22}}, \"else\": 0}}]}]}",
        ),
    ] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path(&format!("conditional-block.{extension}"));
            fs::write(&source, text).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{text} {profile:?}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{text} {profile:?}"
            );
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                let binary = temp_path("shared-conditional-block-native");
                request.target = CompileTarget::Native;
                request.out = Some(binary.clone());
                let report = compile_owned(&request);
                assert!(report.success, "{text} {profile:?}: {report:?}");
                assert_eq!(
                    std::process::Command::new(&binary).status().unwrap().code(),
                    Some(42),
                    "{text} {profile:?}"
                );
                fs::remove_file(binary).unwrap();
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
fn owned_compile_rejects_primitive_field_read_and_write() {
    for source in [
        "fn main() -> i64 { let mut value: i64 = 0; value.missing = 42; return value; }",
        "fn main() -> i64 { let value: i64 = 42; return value.missing; }",
        "fn value() -> f64 { return 42.0; } fn main() -> i64 { value().missing = 0; return 42; }",
        "struct Point { x: i64 } fn main() -> i64 { let mut point: Point = Point { x: 0 }; point.x.missing = 42; return point.x; }",
    ] {
        let path = temp_path("primitive-field.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(path).unwrap();
        assert!(!report.success, "{report:?}: {source}");
        assert_eq!(
            report.reason_code.as_deref(),
            Some("verify-invalid-field-base"),
            "{report:?}: {source}"
        );
        assert!(report.eval_result.is_none());
    }
}

#[test]
fn owned_compile_rejects_unknown_field_write_before_execution() {
    let path = temp_path("unknown-field.rs");
    fs::write(&path, "struct Point { x: i64 } fn main() -> i64 { let mut point: Point = Point { x: 0 }; point.missing = 42; return 42; }").unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    fs::remove_file(path).unwrap();
    assert!(!report.success, "{report:?}");
    assert_eq!(
        report.reason_code.as_deref(),
        Some("verify-unknown-struct-field")
    );
    assert!(report.eval_result.is_none());
}

#[test]
fn rust_integer_vector_sort_mutates_the_original_in_element_order() {
    check_rust_execution_cases(&[
        (true, "fn pick(mut v:Vec<u64>)->i64{v.sort_unstable();if v[0]==3 && v[1]==3 && v[2]==42 && v[3]==0x8000000000000000u64 && v[4]==u64::MAX{42}else{7}}
                fn main()->i64{pick(vec![u64::MAX,3,42,0x8000000000000000u64,3])}"),
        (true, "fn main()->i64{let mut v:Vec<i64>=vec![17,-3,2,-40];v.sort_unstable();v.push(9);v.sort_unstable();if v[0]==-40&&v[1]==-3&&v[2]==2&&v[3]==9&&v[4]==17{42}else{7}}"),
        (false, "fn main()->i64{let v:Vec<u64>=vec![9,2];v.sort_unstable();42}"),
        (false, "fn main()->i64{let mut v:Vec<u8>=vec![9,2];if false{v.sort_unstable(1);}42}"),
        (true, "fn main()->i64{let mut v:Vec<i64>=vec![23,19];let q=&v[0];let first=*q;v.sort_unstable();first+v[0]}"),
        (false, "fn main()->i64{let mut v:Vec<i64>=vec![23,19];let q=&v[0];v.sort_unstable();let first=*q;42}"),
        (false, "fn main()->i64{let mut v:Vec<i64>=vec![23,19];let q=v;v.sort_unstable();42}"),
    ]);
}

#[test]
fn rust_owned_text_moves_but_a_shared_string_view_does_not() {
    check_rust_execution_cases(&[
        (
            true,
            r#"enum Check { Text(String), Other }
            fn same(c:&Check, actual:String)->bool{match c{Check::Text(expected)=>actual==*expected,_=>false}}
            fn main()->i64{let c=Check::Text(String::from("ok"));
                if same(&c,"ok".to_string())&&!same(&c,"no".to_string()){42}else{7}}"#,
        ),
        (
            true,
            r#"fn check(p:&String)->bool{*p!="no" && *p=="ok"}
            fn main()->i64{let s=String::from("ok");if check(&s)&&s==" ok ".trim()&&s.as_str()==s{42}else{7}}"#,
        ),
        (
            true,
            r#"enum E{Unary{op:String},Other}
            fn read(s:&String)->i64{39+s.len()as i64}
            fn project(item:&mut E)->i64{let E::Unary{op}=item else{return 0;};read(op)}
            fn main()->i64{let mut v=E::Unary{op:String::from("two")};project(&mut v)}"#,
        ),
        (
            false,
            r#"struct E{op:String} fn read(s:&String)->i64{39+s.len()as i64}
            fn project(item:E)->i64{match item{E{op}=>read(op)}}
            fn main()->i64{let v=E{op:String::from("two")};project(v)}"#,
        ),
        (
            false,
            r#"enum E{Unary(String),Other} fn edit(s:&mut String)->i64{39+s.len()as i64}
            fn project(item:&E)->i64{let E::Unary(op)=item else{return 0;};edit(op)}
            fn main()->i64{let v=E::Unary(String::from("two"));project(&v)}"#,
        ),
        (
            false,
            r#"fn main()->i64{let a=String::from("a");let b=&a;if *b==b{42}else{0}}"#,
        ),
        (
            false,
            r#"fn main()->i64{let a=String::from("a");let b=&a;if a==***b{42}else{0}}"#,
        ),
        (
            false,
            r#"fn main()->i64{let a=String::from("a");let b=&a;if false{let moved=*b;}42}"#,
        ),
        (
            true,
            r#"fn main()->i64{let s=String::from("a");let copy=String::from(&s);40+(s.len()+copy.len())as i64}"#,
        ),
        (
            false,
            r#"fn main()->i64{let s=String::from("a");let moved=String::from(s);41+s.len()as i64}"#,
        ),
        (
            false,
            r#"fn bad(s:&str)->&str{let local=String::from(s);&local}fn main()->i64{41+bad("a").len()as i64}"#,
        ),
    ]);
}

#[test]
fn rust_vector_helpers_reborrow_the_same_header_at_the_declared_position() {
    check_rust_execution_cases(&[
        (true, "fn emit(n:i64,out:&mut Vec<i64>,base:i64){if n>0{emit(n-1,out,base);}out.push(base+n);}
                fn main()->i64{let mut v=Vec::new();emit(2,&mut v,13);if v.len()==3&&v[0]==13&&v[1]==14&&v[2]==15{42}else{7}}"),
        (true, "fn put(out:&mut Vec<u8>,n:u8){out.push(n);}fn relay(x:u8,v:&mut Vec<u8>){put(v,x);}
                fn bytes()->Vec<u8>{let mut v=Vec::with_capacity(1);relay(19,&mut v);relay(23,&mut v);v}
                fn main()->i64{let v=bytes();(v[0]+v[1])as i64}"),
        (true, "fn put(v:&mut Vec<u8>,n:u8){v.push(n);}
                fn section(v:&mut Vec<u8>,id:u8,src:&[u8]){v.push(id);put(v,src.len() as u8);v.extend_from_slice(src);}
                fn main()->i64{let mut v=Vec::<u8>::with_capacity(1);let src=[0u8,42,255];
                    section(&mut v,7,&src);section(&mut v,9,&[]);
                    if v.len()==7 && v[0]==7 && v[1]==3 && v[2]==0 && v[4]==255
                       && v[5]==9 && v[6]==0 && src[1]==42 {v[3] as i64}else{1}}"),
        (false, "fn add(v:&mut Vec<u8>,src:&[u8]){v.extend_from_slice(src);}
                 fn main()->i64{let mut v=vec![42u8];add(&mut v,&v[..]);42}"),
        (false, "fn add(v:&mut Vec<u8>,src:&[u8]){v.extend_from_slice(src);}
                 fn main()->i64{let mut v=vec![42u8];add(&mut v,&[2i8]);42}"),
        (false, "fn add(v:&mut Vec<u8>,src:&[u8]){v.extend_from_slice(src);}
                 fn main()->i64{let mut v=vec![42u8];add(&mut v,[2u8]);42}"),
        (true, "fn fill(v:&mut Vec<i64>)->i64{v.push(1);21}
                fn main()->i64{let mut v=vec![20i64];let n=fill(&mut v);v.push(n);v[0]+v[1]+v[2]}"),
        (true, "fn fill(v:&mut Vec<i64>)->i64{v.push(1);21}
                fn main()->i64{let mut v=vec![20i64];let mut w=vec![7i64];v.push(fill(&mut w));v[0]+v[1]+w[1]}"),
        (false, "fn fill(v:&mut Vec<i64>)->i64{v.push(1);21}
                 fn main()->i64{let mut v=vec![20i64];v.push(fill(&mut v));42}"),
        (false, "fn fill(v:&mut Vec<i64>)->i64{v.push(1);21}
                 fn main()->i64{let mut v=vec![42i64];v[{fill(&mut v);0}]}"),
        (false, "fn put(out:&mut Vec<u8>,n:u8){out.push(n);}fn main()->i64{let mut v=Vec::<u16>::new();put(&mut v,12);42}"),
        (false, "fn put(out:&mut Vec<u8>,n:u8){out.push(n);}fn main()->i64{let mut v=vec![1u8];put(&mut v,v[0]);42}"),
    ]);
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn rust_jit_executes_explicit_scalar_vector_constructors() {
    for text in [
        "fn v()->i64 { 20 } fn push(_items:Vec<i64>, _n:i64) {}
         fn fill(v:&mut Vec<i64>){v.push(v[0]+2);}
         fn main()->i64{let mut v=vec![v()];fill(&mut v);if v.len()==2{v[0]+v[1]}else{0}}",
        "fn fill(v:&mut Vec<bool>){v.push(true);}
         fn main()->i64{let mut v=Vec::<bool>::new();fill(&mut v);if v.len()==1 && v[0]{42}else{0}}",
        "mod numbers { pub fn start()->i64 {20} } use numbers::start;
         struct Batch { extra:i64 } #[inline] fn pick(b:Batch)->i64 { b.extra }
         fn fill(v:&mut Vec<i64>) { v.push(2); v.push(3); v.push(4); v.push(5); v.push(6); }
         fn relay(v:&mut Vec<i64>) { fill(v); v.push(16); }
         fn main()->i64 {
             let mut v:Vec<i64> = Vec::with_capacity(1);
             v.push(pick(Batch{ extra:start() }));
             let before=v.capacity();
             relay(&mut v);
             if v.len()==7 && v.capacity()>=7 && v.capacity()>before {v[0]+v[5]+v[6]} else {0}
         }",
        "fn main()->i64{let mut items=vec![20];items.extend(vec![22]);items[0]+items[1]}",
        "struct Bag{tag:i64,items:Vec<i64>}fn make()->Bag{Bag{tag:7,items:vec![13,22]}}fn take(bag:Bag)->i64{bag.tag+bag.items[0]+bag.items[1]}fn main()->i64{take(make())}",
        "mod Vec{pub fn with_capacity(value:i64)->i64{value}} fn main()->i64{Vec::with_capacity(42)}",
        "struct Reader{value:i64} impl Reader{fn take(&self,items:Vec<i64>)->i64{if items.capacity()>=10{self.value}else{0}}} fn main()->i64{let reader=Reader{value:42};reader.take(Vec::with_capacity(10))}",
        "struct Bag{items:Vec<i64>} fn main()->i64{let mut bag=Bag{items:Vec::new()};bag.items=Vec::with_capacity(10);if bag.items.capacity()>=10{42}else{0}}",
        "fn main()->i64{let items:Vec<i64>=Vec::with_capacity(10).clone();if items.capacity()==0 && items.len()==0{42}else{0}}",
        "fn main()->i64{let mut items:Vec<i64>=Vec::with_capacity(10);let before=items.len();items.push(42);if before==0 && items.capacity()>=10{items[0]}else{0}}",
        "fn main()->i64{let mut items=Vec::with_capacity(2);items.push(20);items.push(22);if items.capacity()>=2{items[0]+items[1]}else{0}}",
        "fn main()->i64{let mut items=std::vec::Vec::<f64>::with_capacity(3);items.push(42.0);items[0] as i64}",
        "fn main()->i64{let mut items=alloc::vec::Vec::<_>::with_capacity(3);items.push(true);if items[0]{42}else{0}}",
        "fn source()->Vec<i64>{Vec::with_capacity(10)} fn main()->i64{let mut items=source();items.push(42);if items.capacity()>=10{items[0]}else{0}}",
        "fn take(items:Vec<i64>)->i64{if items.len()==0 && items.capacity()>=10{42}else{0}} fn main()->i64{take(Vec::with_capacity(10))}",
        "struct Bag{items:Vec<i64>} fn main()->i64{let mut bag=Bag{items:Vec::with_capacity(10)};bag.items.push(42);if bag.items.capacity()>=10{bag.items[0]}else{0}}",
        "fn main()->i64{let make=||->Vec<i64>{Vec::with_capacity(10)};let mut items=make();items.push(42);if items.capacity()>=10{items[0]}else{0}}",
        "static mut CALLS:i64=0;fn count()->i64{unsafe{CALLS+=1;}10} fn main()->i64{let mut items=Vec::<i64>::with_capacity(count());items.push(41);unsafe{items[0]+CALLS}}",
        "fn main()->i64{let mut items=Vec::<i64>::with_capacity(0);if items.capacity()!=0{return 0;}items.push(20);items.push(22);items[0]+items[1]}",
        "fn main()->i64{let mut items=Vec::new();items.push(42);if items.capacity()>items.len(){42}else{0}}",
        "fn main()->i64{let mut items:Vec<i64>=Vec::new();let before=items.capacity();items.extend(vec![1,2,3,4,5,6,7,8,9,10]);if before==0 && items.capacity()>=items.len(){42}else{0}}",
        "struct Bag{items:Vec<i64>} fn main()->i64{let bag=Bag{items:vec![20,22]};if bag.items.capacity()>=2{42}else{0}}",
        "static mut CALLS:i64=0;fn source()->Vec<i64>{unsafe{CALLS+=1;}vec![42]} fn main()->i64{let capacity=source().capacity();unsafe{if capacity>=1 && CALLS==1{42}else{0}}}",
        "fn main()->i64{let items=vec![42];if items.clone().capacity()>=1{42}else{0}}",
        "fn capacity(flag:bool)->i64{0} fn main()->i64{let items=vec![42];if items.capacity()>=1{42}else{0}}",
        "fn capacity(items:Vec<i64>)->i64{42} fn main()->i64{let items=vec![1];items.capacity()}",
        "fn main()->i64{let mut items=vec![20,22];items.extend(vec![]);items[0]+items[1]}",
        "fn main()->i64{let mut items=vec![20.0,22.0];items.extend(vec![]);(items[0]+items[1]) as i64}",
        "fn main()->i64{let mut items=vec![true];items.extend([]);if items[0]{42}else{0}}",
        "fn main()->i64{let mut items=vec![20];let source=[22];items.extend(source);items[0]+items[1]}",
        "fn main()->i64{let mut items:Vec<i64>=Vec::new();items.extend(vec![1,2,3,4,5,6,7,8,9,10]);items.len()+items[9]+22}",
        "fn main()->i64{let mut items=vec![20,22];let empty:Vec<i64>=vec![];items.extend(empty);items[0]+items[1]}",
        "static mut CALLS:i64=0;fn source()->Vec<i64>{unsafe{CALLS+=1;}vec![20,21]} fn main()->i64{let mut items:Vec<i64>=Vec::new();items.extend(source());unsafe{items[0]+items[1]+CALLS}}",
        "fn main()->i64{let mut items=Vec::new();items.extend(vec![20,22]);items[0]+items[1]}",
        "fn extend(items:Vec<bool>,source:Vec<i64>)->i64{42} fn main()->i64{let items=Vec::new();items.extend(vec![1])}",
        "fn source()->Vec<i64>{vec![20,22]} fn main()->i64{let mut items:Vec<i64>=Vec::new();items.extend(source());items[0]+items[1]}",
        "struct Bag{items:Vec<i64>} fn main()->i64{let mut bag=Bag{items:vec![20]};let other=vec![22];bag.items.extend(other);bag.items[0]+bag.items[1]}",
        "fn main()->i64{let mut items=vec![20,1];let source=items.clone();items.extend(source);items[0]+items[2]+items[1]+items[3]}",
        "fn main()->i64{let mut items=vec![true];items.extend(vec![false]);if items[0] && !items[1]{42}else{0}}",
        "fn main()->i64{let mut items=vec![20.0];items.extend(vec![22.0]);(items[0]+items[1]) as i64}",
        "fn main()->i64{let mut items=Vec::<i64>::new();items.push(42);items[0]}",
        "fn main()->i64{let mut items=Vec::<_>::new();items.push(42);items[0]}",
        "fn values()->Vec<i64>{Vec::<_>::new()} fn main()->i64{let mut items=values();items.push(42);items[0]}",
        "fn main()->i64{let mut items=std::vec::Vec::<_>::new();items.push(true);if items[0]{42}else{0}}",
        "fn main()->i64{let mut items=alloc::vec::Vec::<_>::new();items.push(42.0);items[0] as i64}",
        "fn main()->i64{let mut items=std::vec::Vec::new();items.push(42);items[0]}",
        "fn main()->i64{let mut items=alloc::vec::Vec::new();items.push(20);items.push(22);items[0]+items[1]}",
        "fn values()->Vec<i64>{std::vec::Vec::<i64>::new()} fn main()->i64{let mut items=values();items.push(42);items[0]}",
        "fn main()->i64{let mut items=alloc::vec::Vec::<f64>::new();items.push(42.0);items[0] as i64}",
        "fn main()->i64{let mut items=Vec::<bool>::new().clone();items.push(true);if items[0]{42}else{0}}",
        "fn take(items:Vec<i64>)->i64{items.len()+42} fn main()->i64{take(Vec::<i64>::new())}",
        "struct Bag{items:Vec<i64>} fn main()->i64{let mut bag=Bag{items:Vec::<i64>::new()};bag.items.push(42);bag.items[0]}",
        "fn main()->i64{let make=|| Vec::<i64>::new();let mut items=make();items.push(42);items[0]}",
    ] {
        let path = temp_path("explicit-vector.rs");
        fs::write(&path, text).unwrap();
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{text} {profile:?}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{text} {profile:?}: {report:?}"
            );
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn rust_jit_preserves_vector_return_storage_after_optimization() {
    let path = temp_path("vector-return-storage.rs");
    fs::write(&path, "fn values()->Vec<i64>{vec![20,22]} fn main()->i64{let mut items=values();items.push(0);items[0]+items[1]}").unwrap();
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
        request.profile = profile;
        let report = compile_owned(&request);
        assert!(report.success, "{profile:?}: {report:?}");
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Int(42)),
            "{profile:?}: {report:?}"
        );
    }
    fs::remove_file(path).unwrap();
}

#[test]
#[cfg(all(unix, target_arch = "aarch64"))]
fn rust_jit_executes_known_aggregate_parameters() {
    for source in [
        "struct Bag { items: Vec<i64> } impl Bag { fn replace(&mut self) -> i64 { self.items = vec![20, 22]; return self.items[0] + self.items[1]; } } fn main() -> i64 { let mut bag: Bag = Bag { items: vec![0] }; return Bag::replace(&mut bag); }",
        "struct Bag { items: Vec<i64> } struct Wrapper { bag: Bag } impl Wrapper { fn replace(&mut self) -> i64 { self.bag.items = vec![20, 22]; return self.bag.items[0] + self.bag.items[1]; } } fn main() -> i64 { let mut wrapper: Wrapper = Wrapper { bag: Bag { items: vec![0] } }; return Wrapper::replace(&mut wrapper); }",
        "struct Bag { items: Vec<i64> } impl Bag { fn replace(&mut self, other: Bag) -> i64 { self.items = other.items; return self.items[0] + self.items[1]; } } fn main() -> i64 { let mut bag: Bag = Bag { items: vec![0] }; let other: Bag = Bag { items: vec![20, 22] }; return Bag::replace(&mut bag, other); }",
        "struct Inner { value: i64 } struct Wrapper { left: Inner, right: Inner } impl Wrapper { fn answer(&mut self) -> i64 { self.left.value = 20; return self.left.value + self.right.value; } } fn main() -> i64 { let mut wrapper: Wrapper = Wrapper { left: Inner { value: 0 }, right: Inner { value: 22 } }; return Wrapper::answer(&mut wrapper); }",
        "struct Empty {} impl Empty { fn answer(&self, value: i64) -> i64 { return value; } } fn main() -> i64 { let empty: Empty = Empty {}; return Empty::answer(&empty, 42); }",
        "struct Pair { x: i64, y: f64 } fn answer(value: Pair) -> i64 { return value.x + value.y as i64; } fn main() -> i64 { return answer(Pair { x: 20, y: 22.0 }); }",
        "struct Pair { x: i64, y: i64 } fn answer(value: Pair, a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64) -> i64 { return value.x + value.y + a + b + c + d + e + f + g; } fn main() -> i64 { return answer(Pair { x: 20, y: 15 }, 1, 1, 1, 1, 1, 1, 1); }",
        "struct Bag { items: Vec<i64> } impl Bag { fn answer(&mut self, other: Bag, a: i64, b: i64, c: i64, d: i64, e: i64) -> i64 { self.items = other.items; return self.items[0] + self.items[1] + a + b + c + d + e; } } fn main() -> i64 { let mut bag: Bag = Bag { items: vec![0] }; let other: Bag = Bag { items: vec![20, 17] }; return Bag::answer(&mut bag, other, 1, 1, 1, 1, 1); }",
    ] {
        let path = temp_path("aggregate-parameters.rs");
        fs::write(&path, source).unwrap();
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{profile:?}: {report:?}: {source}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{profile:?}: {report:?}: {source}"
            );
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
#[cfg(all(unix, target_arch = "aarch64"))]
fn jit_executes_typed_saturating_float_casts() {
    for source in [
        "fn main() -> i64 { let items: Vec<f64> = vec![20.0, 22.0]; return (items[0] + items[1]) as i64; }",
        "struct Point { x: f64 } fn main() -> i64 { let point = Point { x: 42.9 }; return point.x as i64; }",
        "fn value() -> f64 { return 1000.5; } fn main() -> i64 { if value() as i8 == 127 { return 42; } return 0; }",
        "fn value() -> f64 { return -42.9; } fn main() -> i64 { return (value() as u8) as i64 + 42; }",
        "fn value() -> f64 { return 9223372036854775808.0; } fn main() -> i64 { let value: i64 = (value() as u64) as i64; if value < 0 { return 42; } return 0; }",
        "fn value() -> f64 { return 0.0 / 0.0; } fn main() -> i64 { return (value() as i64) + 42; }",
        "const LIMIT: i8 = 1000.0 as i8; fn main() -> i64 { return LIMIT as i64 - 85; }",
    ] {
        let path = temp_path("float-cast.rs");
        fs::write(&path, source).unwrap();
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{profile:?}: {report:?}: {source}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{profile:?}: {report:?}: {source}"
            );
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
#[cfg(all(unix, target_arch = "aarch64"))]
fn jit_compiles_contextual_vector_literals_through_validation() {
    for source in [
        "fn bytes() -> Option<Vec<u8>> { let xs = vec![11, 31]; let ys = xs; Some(ys) }
         fn main() -> i64 { match bytes() { Some(xs) => (xs[0] + xs[1]) as i64, None => 9 } }",
        "fn choose(p: bool, other: Vec<u8>) -> Option<Vec<u8>> {
             let empty = vec![];
             let xs = match p { true => if p { vec![11, 31] } else { other }, false => empty };
             Some(xs)
         }
         fn main() -> i64 { match choose(true, vec![1, 2]) { Some(xs) => (xs[0] + xs[1]) as i64, None => 9 } }",
        r#"fn words() -> Option<Vec<String>> { Some(vec!["ab"[1..].to_string()]) }
           fn main() -> i64 { match words() { Some(xs) => if xs[0] == "b" { 42 } else { 3 }, None => 9 } }"#,
        "fn main() -> i64 { let values: Vec<i64> = vec![20, 22]; let mut sum = 0; for value in values { sum += value; } return sum; }",
        "struct Bag { items: Vec<i64> } fn main() -> i64 { let bag = Bag { items: vec![20, 22] }; return bag.items[0] + bag.items[1]; }",
        "fn values() -> Vec<i64> { return vec![20, 22]; } fn main() -> i64 { let items: Vec<i64> = values(); let mut sum = 0; for value in items { sum += value; } return sum; }",
        "fn accept(items: Vec<i64>) -> i64 { return items[0] + items[1]; } fn main() -> i64 { return accept(vec![20, 22]); }",
        "fn accept(items: Vec<i64>) -> i64 { return items[0] + items[1]; } fn main() -> i64 { return accept(vec![accept(vec![20, 22]), 0]); }",
        "struct Bag { items: Vec<i64> } fn main() -> i64 { let values: Vec<i64> = vec![20, 22]; let bag = Bag { items: values }; return bag.items[0] + bag.items[1]; }",
        "fn main() -> i64 { let mut items: Vec<i64> = vec![]; items = vec![20, 22]; return items[0] + items[1]; }",
        "fn values() -> Vec<i64> { return vec![]; } fn main() -> i64 { let items: Vec<i64> = values(); let mut sum = 42; for value in items { sum += value; } return sum; }",
        "fn main() -> i64 { let mut items: Vec<i64> = vec![0, 22]; items[0] = 20; return items[0] + items[1]; }",
        "fn main() -> f64 { let items: Vec<f64> = vec![20.0, 22.0]; return items[0] + items[1]; }",
        "fn accept(items: Vec<i64>) -> i64 { items[0] = 20; return items[0] + items[1]; } fn main() -> i64 { return accept(vec![0, 22]); }",
        "fn accept(items: Vec<f64>) -> f64 { items[0] = 20.0; return items[0] + items[1]; } fn main() -> f64 { return accept(vec![0.0, 22.0]); }",
    ] {
        let path = temp_path("vector-literal.rs");
        fs::write(&path, source).unwrap();
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{profile:?}: {report:?}: {source}");
            assert_eq!(
                report.eval_result,
                Some(if source.contains("fn main() -> f64") {
                    EvalValue::Float(42.0)
                } else {
                    EvalValue::Int(42)
                }),
                "{profile:?}: {report:?}: {source}"
            );
        }
        fs::remove_file(&path).unwrap();
    }
}

#[test]
fn native_target_reports_host_status() {
    let source_path = temp_path("native.in");
    fs::write(&source_path, "fn main() -> void { return; }\n").unwrap();

    let report = compile_owned(&default_request(
        source_path.clone(),
        CompileTarget::Native,
        Some("main"),
        None,
    ));

    if native_backend::native_subset_host_available() {
        assert!(!report.success);
        assert!(
            report
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("--out"))
        );
    } else {
        assert!(!report.success);
        assert!(
            matches!(
                report.reason_code.as_deref(),
                Some(native_backend::NATIVE_BACKEND_NOT_IMPLEMENTED)
                    | Some("native-lowering-failed")
            ),
            "unexpected reason_code: {:?}",
            report.reason_code
        );
    }

    fs::remove_file(source_path).unwrap();
}

#[test]
fn jit_executes_stdlib_process_run_with_string_result() {
    for (imports, name) in [
        ("", "process-run"),
        ("", "process_run"),
        (
            "import std.process;\ncapability process.spawn;\n",
            "process-run",
        ),
        (
            "import std.process;\ncapability process.spawn;\n",
            "process_run",
        ),
    ] {
        let source_path = temp_path("stdlib-process-run.in");
        fs::write(
            &source_path,
            format!("{imports}fn main() -> String {{ return {name}(\"printf hello\"); }}\n"),
        )
        .unwrap();
        let report = compile_owned(&default_request(
            source_path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(source_path).unwrap();
        if !super::jit::host_supports_jit() {
            assert!(!report.success, "{report:?}");
            assert!(
                report
                    .error
                    .as_deref()
                    .is_some_and(|error| error.starts_with("jit-host-unsupported:")),
                "{report:?}"
            );
            continue;
        }
        assert!(report.success, "{imports}/{name}: {report:?}");
        assert_eq!(report.reason_code.as_deref(), Some("jit-executed"));
        assert_eq!(report.eval_result, Some(EvalValue::Str("hello".into())));
    }
}

#[test]
fn native_compile_rejects_missing_explicit_entry() {
    let source_path = temp_path("native-missing-entry.in");
    let out_path = temp_path("native-missing-entry.out");
    fs::write(&source_path, "fn main() -> Int { return 42; }\n").unwrap();

    let report = compile_owned(&default_request(
        source_path.clone(),
        CompileTarget::Native,
        Some("answer"),
        Some(out_path.clone()),
    ));

    assert!(!report.success, "{:?}", report);
    assert_eq!(
        report.reason_code.as_deref(),
        Some("verify-missing-entry-symbol")
    );

    fs::remove_file(source_path).unwrap();
    let _ = fs::remove_file(out_path);
}

#[test]
fn native_staticlib_emits_x86_64_linux_object_file() {
    let source_path = temp_path("x86-object.in");
    let out_path = temp_path("x86-object.o");
    fs::write(
        &source_path,
        "fn answer() -> Int { return 42; }\nfn main() -> void { return; }\n",
    )
    .unwrap();
    let mut request = default_request(
        source_path.clone(),
        CompileTarget::Native,
        Some("answer"),
        Some(out_path.clone()),
    );
    request.linkage = NativeLinkage::StaticLib;
    request.target_triple = Some("x86_64-unknown-linux-gnu".to_string());

    let report = compile_owned(&request);

    assert!(report.success, "{:?}", report);
    assert_eq!(report.backend_level, "owned-object-subset");
    assert_eq!(report.runtime_level, "none");
    assert_eq!(report.reason_code.as_deref(), Some("native-object-subset"));
    assert_eq!(
        report.artifact_path.as_deref(),
        Some(out_path.to_str().unwrap())
    );
    let bytes = fs::read(&out_path).expect("object bytes");
    assert_eq!(&bytes[0..4], b"\x7FELF");
    assert_eq!(u16::from_le_bytes([bytes[16], bytes[17]]), 1);
    assert_eq!(u16::from_le_bytes([bytes[18], bytes[19]]), 62);

    fs::remove_file(source_path).unwrap();
    fs::remove_file(&out_path).unwrap();
    let _ = fs::remove_file(out_path.with_extension("abi.json"));
}

#[test]
fn dual_emit_writes_runtime_and_harden_artifacts() {
    let source_path = temp_path("dual-emit.in");
    let runtime_out = temp_path("dual-runtime.o");
    let harden_out = temp_path("dual-harden.o");
    let sample = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../examples/compile/antidecomp_sample.in");
    let source = fs::read_to_string(&sample).unwrap_or_else(|_| {
        concat!(
            "fn mix(a: Int, b: Int) -> Int {\n",
            "  let s: Int = a + b;\n",
            "  let t: Int = s * 3;\n",
            "  return t - a;\n",
            "}\n",
            "fn gate(n: Int) -> Int {\n",
            "  if n > 0 {\n",
            "    return mix(n, 2);\n",
            "  } else {\n",
            "    return mix(1, n);\n",
            "  }\n",
            "}\n",
            "fn main() -> Int {\n",
            "  return gate(7);\n",
            "}\n",
        )
        .to_string()
    });
    fs::write(&source_path, source).unwrap();

    let mut runtime_req = default_request(
        source_path.clone(),
        CompileTarget::Native,
        Some("main"),
        Some(runtime_out.clone()),
    );
    runtime_req.linkage = NativeLinkage::StaticLib;
    runtime_req.target_triple = Some("x86_64-unknown-none".to_string());
    runtime_req.profile = crate::emit_profile::EmitProfile::Default;

    let mut harden_req = runtime_req.clone();
    harden_req.out = Some(harden_out.clone());
    harden_req.profile = crate::emit_profile::EmitProfile::Harden;

    let runtime_report = compile_owned(&runtime_req);
    let harden_report = compile_owned(&harden_req);

    if !runtime_report.success || !harden_report.success {
        let msg = format!("{runtime_report:?} / {harden_report:?}");
        if msg.contains("not implemented")
            || msg.contains("NATIVE_BACKEND")
            || msg.contains("native-lowering-failed")
        {
            eprintln!("skip dual_emit_writes_runtime_and_harden_artifacts: {msg}");
            let _ = fs::remove_file(&source_path);
            let _ = fs::remove_file(&runtime_out);
            let _ = fs::remove_file(&harden_out);
            return;
        }
        panic!("dual-emit owned compile failed: {msg}");
    }

    assert!(runtime_out.is_file(), "runtime artifact missing");
    assert!(harden_out.is_file(), "harden artifact missing");
    let runtime_bytes = fs::read(&runtime_out).expect("read runtime");
    let harden_bytes = fs::read(&harden_out).expect("read harden");
    assert_ne!(
        runtime_bytes, harden_bytes,
        "runtime and harden artifacts must differ"
    );
    for name in [b"\0mix\0".as_slice(), b"\0gate\0".as_slice()] {
        for artifact in [&runtime_bytes, &harden_bytes] {
            assert!(
                artifact.windows(name.len()).any(|symbol| symbol == name),
                "both library profiles must preserve exported helper names"
            );
        }
    }
    assert_eq!(
        &harden_bytes[..4.min(harden_bytes.len())],
        b"\x7fELF",
        "harden respects the requested ELF object target"
    );

    assert_eq!(
        u16::from_le_bytes(harden_bytes[16..18].try_into().unwrap()),
        1,
        "harden must preserve static-library linkage"
    );
    assert_eq!(harden_report.runtime_level, "freestanding-none");

    fs::remove_file(source_path).unwrap();
    fs::remove_file(&runtime_out).unwrap();
    fs::remove_file(&harden_out).unwrap();
    let _ = fs::remove_file(runtime_out.with_extension("abi.json"));
    let _ = fs::remove_file(harden_out.with_extension("abi.json"));
}

#[test]
fn native_staticlib_emits_aarch64_linux_object_file() {
    let source_path = temp_path("aarch64-object.in");
    let out_path = temp_path("aarch64-object.o");
    fs::write(
        &source_path,
        "fn answer() -> Int { return 42; }\nfn main() -> void { return; }\n",
    )
    .unwrap();
    let mut request = default_request(
        source_path.clone(),
        CompileTarget::Native,
        Some("answer"),
        Some(out_path.clone()),
    );
    request.linkage = NativeLinkage::StaticLib;
    request.target_triple = Some("aarch64-unknown-linux-gnu".to_string());

    let report = compile_owned(&request);

    assert!(report.success, "{:?}", report);
    assert_eq!(report.backend_level, "owned-native-subset-aarch64-static");
    assert_eq!(report.runtime_level, "none");
    assert_eq!(report.reason_code.as_deref(), Some("native-object-subset"));
    let bytes = fs::read(&out_path).expect("object bytes");
    assert_eq!(&bytes[0..4], b"\x7FELF");
    assert_eq!(u16::from_le_bytes([bytes[16], bytes[17]]), 1);
    assert_eq!(u16::from_le_bytes([bytes[18], bytes[19]]), 183);

    fs::remove_file(source_path).unwrap();
    fs::remove_file(&out_path).unwrap();
    let _ = fs::remove_file(out_path.with_extension("abi.json"));
}

#[test]
fn native_staticlib_emits_arm32_linux_object_file() {
    let source_path = temp_path("arm32-object.in");
    let out_path = temp_path("arm32-object.o");
    fs::write(
        &source_path,
        "fn answer() -> Int { return 42; }\nfn main() -> void { return; }\n",
    )
    .unwrap();
    let mut request = default_request(
        source_path.clone(),
        CompileTarget::Native,
        Some("answer"),
        Some(out_path.clone()),
    );
    request.linkage = NativeLinkage::StaticLib;
    request.target_triple = Some("armv7-unknown-linux-gnueabihf".to_string());

    let report = compile_owned(&request);

    assert!(report.success, "{:?}", report);
    assert_eq!(report.backend_level, "owned-object-subset");
    assert_eq!(report.runtime_level, "none");
    assert_eq!(report.reason_code.as_deref(), Some("native-object-subset"));
    let bytes = fs::read(&out_path).expect("object bytes");
    assert_eq!(&bytes[0..4], b"\x7FELF");
    assert_eq!(bytes[4], 1);
    assert_eq!(u16::from_le_bytes([bytes[16], bytes[17]]), 1);
    assert_eq!(u16::from_le_bytes([bytes[18], bytes[19]]), 40);

    fs::remove_file(source_path).unwrap();
    fs::remove_file(&out_path).unwrap();
    let _ = fs::remove_file(out_path.with_extension("abi.json"));
}

#[test]
fn native_staticlib_emits_aarch64_macho_archive() {
    let source_path = temp_path("macho-staticlib.in");
    let out_path = temp_path("macho-staticlib.a");
    fs::write(
        &source_path,
        "fn answer() -> Int { return 42; }\nfn main() -> void { return; }\n",
    )
    .unwrap();
    let mut request = default_request(
        source_path.clone(),
        CompileTarget::Native,
        Some("answer"),
        Some(out_path.clone()),
    );
    request.linkage = NativeLinkage::StaticLib;
    request.target_triple = Some("aarch64-apple-darwin".to_string());

    let report = compile_owned(&request);

    assert!(report.success, "{:?}", report);
    assert_eq!(report.backend_level, "owned-native-subset-aarch64-static");
    assert_eq!(report.runtime_level, "none");
    assert_eq!(report.reason_code.as_deref(), Some("native-object-subset"));
    let bytes = fs::read(&out_path).expect("archive bytes");
    assert_eq!(&bytes[..8], b"!<arch>\n");
    assert!(bytes.windows(7).any(|window| window == b"_answer"));

    fs::remove_file(source_path).unwrap();
    fs::remove_file(&out_path).unwrap();
    let _ = fs::remove_file(out_path.with_extension("abi.json"));
}

/// The names that an ELF object defines as global symbols. A static library
/// for a target of ELF with x86_64 is one such object.
fn elf_global_symbols(object: &[u8]) -> Vec<String> {
    fn read(bytes: &[u8], at: usize, width: usize) -> usize {
        bytes[at..at + width]
            .iter()
            .rev()
            .fold(0, |value, byte| (value << 8) | usize::from(*byte))
    }
    assert!(object.starts_with(b"\x7fELF"), "not an ELF object");
    let mut names = Vec::new();
    let sections = read(object, 0x28, 8);
    let count = read(object, 0x3c, 2);
    let width = read(object, 0x3a, 2);
    for index in 0..count {
        let section = sections + index * width;
        // A table of symbols.
        if read(object, section + 4, 4) != 2 {
            continue;
        }
        let symbols = read(object, section + 24, 8);
        let length = read(object, section + 32, 8);
        let strings = read(
            object,
            sections + read(object, section + 40, 4) * width + 24,
            8,
        );
        for symbol in (symbols..symbols + length).step_by(24) {
            // Global or weak, and defined in this object.
            if matches!(object[symbol + 4] >> 4, 1 | 2) && read(object, symbol + 6, 2) != 0 {
                let start = strings + read(object, symbol, 4);
                let end = start + object[start..].iter().position(|&byte| byte == 0).unwrap();
                names.push(String::from_utf8_lossy(&object[start..end]).into_owned());
            }
        }
    }
    names.sort();
    names
}

#[test]
fn x86_64_linux_static_library_exports_every_function() {
    let source_path = temp_path("x86-exports.in");
    let out_path = temp_path("x86-exports.a");
    fs::write(
        &source_path,
        "fn helper(a: Int) -> Int { return a + 1; }\nfn answer() -> Int { return helper(41); }\nfn main() -> void { return; }\n",
    )
    .unwrap();
    let mut request = default_request(
        source_path.clone(),
        CompileTarget::Native,
        Some("main"),
        Some(out_path.clone()),
    );
    request.linkage = NativeLinkage::StaticLib;
    request.target_triple = Some("x86_64-unknown-linux-gnu".to_string());

    let report = compile_owned(&request);

    assert!(report.success, "{:?}", report);
    // A program links a library by the names of its functions. It brings a
    // `main` of its own, so the linker refuses a second one from the library.
    assert_eq!(
        elf_global_symbols(&fs::read(&out_path).unwrap()),
        ["answer", "helper"]
    );

    fs::remove_file(source_path).unwrap();
    fs::remove_file(&out_path).unwrap();
    let _ = fs::remove_file(out_path.with_extension("abi.json"));
}

#[test]
fn native_executable_emits_x86_64_linux_elf_file() {
    let source_path = temp_path("x86-executable.in");
    let out_path = temp_path("x86-executable");
    fs::write(
        &source_path,
        "fn answer() -> Int { return 42; }\nfn main() -> void { return; }\n",
    )
    .unwrap();
    let mut request = default_request(
        source_path.clone(),
        CompileTarget::Native,
        Some("answer"),
        Some(out_path.clone()),
    );
    request.linkage = NativeLinkage::Executable;
    request.target_triple = Some("x86_64-unknown-linux-gnu".to_string());

    let report = compile_owned(&request);

    assert!(report.success, "{:?}", report);
    assert_eq!(report.backend_level, "owned-native-subset-x86_64");
    assert_eq!(report.runtime_level, "linux-syscall-exit");
    assert_eq!(
        report.reason_code.as_deref(),
        Some("native-x86_64-linux-exit-subset")
    );
    let bytes = fs::read(&out_path).expect("executable bytes");
    assert_eq!(&bytes[0..4], b"\x7FELF");
    assert_eq!(u16::from_le_bytes([bytes[16], bytes[17]]), 2);
    assert_eq!(u16::from_le_bytes([bytes[18], bytes[19]]), 62);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&out_path).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        fs::remove_file(&out_path).unwrap();
        request.target_triple = None;
        let host = compile_owned(&request);
        assert!(host.success, "{host:?}");
        assert_eq!(host.reason_code, report.reason_code);
        assert_eq!(host.reason, report.reason);
        assert_eq!(host.backend_level, report.backend_level);
        assert_eq!(host.runtime_level, report.runtime_level);
        assert_eq!(fs::read(&out_path).unwrap(), bytes);
    }

    fs::remove_file(source_path).unwrap();
    fs::remove_file(&out_path).unwrap();
}

#[test]
fn native_executable_emits_aarch64_linux_elf_file() {
    let source_path = temp_path("aarch64-linux-executable.in");
    let out_path = temp_path("aarch64-linux-executable");
    fs::write(
        &source_path,
        "fn answer() -> Int { return 42; }\nfn main() -> void { return; }\n",
    )
    .unwrap();
    let mut request = default_request(
        source_path.clone(),
        CompileTarget::Native,
        Some("answer"),
        Some(out_path.clone()),
    );
    request.linkage = NativeLinkage::Executable;
    request.target_triple = Some("aarch64-unknown-linux-gnu".to_string());

    let report = compile_owned(&request);

    assert!(report.success, "{:?}", report);
    assert_eq!(report.backend_level, "owned-native-subset-aarch64");
    assert_eq!(report.runtime_level, "linux-syscall-exit");
    assert_eq!(
        report.reason_code.as_deref(),
        Some("native-aarch64-linux-exit-subset")
    );
    let bytes = fs::read(&out_path).expect("executable bytes");
    assert_eq!(&bytes[0..4], b"\x7FELF");
    assert_eq!(bytes[4], 2);
    assert_eq!(u16::from_le_bytes([bytes[16], bytes[17]]), 2);
    assert_eq!(u16::from_le_bytes([bytes[18], bytes[19]]), 183);

    fs::remove_file(source_path).unwrap();
    fs::remove_file(&out_path).unwrap();
}

#[test]
fn native_executable_emits_arm32_linux_elf_file() {
    let source_path = temp_path("arm32-linux-executable.in");
    let out_path = temp_path("arm32-linux-executable");
    fs::write(
        &source_path,
        "fn answer() -> Int { return 42; }\nfn main() -> void { return; }\n",
    )
    .unwrap();
    let mut request = default_request(
        source_path.clone(),
        CompileTarget::Native,
        Some("answer"),
        Some(out_path.clone()),
    );
    request.linkage = NativeLinkage::Executable;
    request.target_triple = Some("armv7-unknown-linux-gnueabihf".to_string());

    let report = compile_owned(&request);

    assert!(report.success, "{:?}", report);
    assert_eq!(report.backend_level, "owned-native-subset-arm32");
    assert_eq!(report.runtime_level, "linux-syscall-exit");
    assert_eq!(
        report.reason_code.as_deref(),
        Some("native-armv7-linux-exit-subset")
    );
    let bytes = fs::read(&out_path).expect("executable bytes");
    assert_eq!(&bytes[0..4], b"\x7FELF");
    assert_eq!(bytes[4], 1);
    assert_eq!(u16::from_le_bytes([bytes[16], bytes[17]]), 2);
    assert_eq!(u16::from_le_bytes([bytes[18], bytes[19]]), 40);

    fs::remove_file(source_path).unwrap();
    fs::remove_file(&out_path).unwrap();
}

#[test]
fn native_executable_emits_windows_pe_exe_file() {
    let source_path = temp_path("windows-executable.in");
    let out_path = temp_path("windows-executable.exe");
    fs::write(
        &source_path,
        "fn answer() -> Int { return 42; }\nfn main() -> void { return; }\n",
    )
    .unwrap();
    let mut request = default_request(
        source_path.clone(),
        CompileTarget::Native,
        Some("answer"),
        Some(out_path.clone()),
    );
    request.linkage = NativeLinkage::Executable;
    request.target_triple = Some("x86_64-pc-windows-msvc".to_string());

    let report = compile_owned(&request);

    assert!(report.success, "{:?}", report);
    assert_eq!(report.backend_level, "owned-native-subset-x86_64");
    assert_eq!(report.runtime_level, "windows-exitprocess");
    assert_eq!(
        report.reason_code.as_deref(),
        Some("native-x86_64-windows-exe-subset")
    );
    let bytes = fs::read(&out_path).expect("exe bytes");
    assert_eq!(&bytes[0..2], b"MZ");
    let pe_off = u32::from_le_bytes(bytes[0x3C..0x40].try_into().unwrap()) as usize;
    assert_eq!(&bytes[pe_off..pe_off + 4], b"PE\0\0");
    assert_eq!(
        u16::from_le_bytes(bytes[pe_off + 4..pe_off + 6].try_into().unwrap()),
        0x8664
    );
    assert!(bytes.windows(12).any(|window| window == b"KERNEL32.dll"));
    assert!(bytes.windows(11).any(|window| window == b"ExitProcess"));

    fs::remove_file(source_path).unwrap();
    fs::remove_file(&out_path).unwrap();
}

#[test]
fn native_executable_emits_aarch64_darwin_app_bundle() {
    let source_path = temp_path("darwin-app.in");
    let out_path = temp_path("Answer.app");
    fs::write(
        &source_path,
        "fn answer() -> Int { return 42; }\nfn main() -> void { return; }\n",
    )
    .unwrap();
    let mut request = default_request(
        source_path.clone(),
        CompileTarget::Native,
        Some("answer"),
        Some(out_path.clone()),
    );
    request.linkage = NativeLinkage::Executable;
    request.target_triple = Some("aarch64-apple-darwin".to_string());

    let report = compile_owned(&request);

    assert!(report.success, "{:?}", report);
    assert_eq!(report.backend_level, "owned-native-subset-aarch64-app");
    assert_eq!(report.runtime_level, "macos-app-bundle");
    assert_eq!(
        report.reason_code.as_deref(),
        Some("native-aarch64-darwin-app-subset")
    );
    let executable = out_path
        .join("Contents/MacOS")
        .join(artifact_stem(&out_path, "App"));
    assert!(executable.exists());
    assert!(out_path.join("Contents/Info.plist").exists());

    fs::remove_file(source_path).unwrap();
    let _ = fs::remove_dir_all(&out_path);
}

#[test]
fn native_executable_emits_linux_appdir() {
    let source_path = temp_path("linux-appdir.in");
    let out_path = temp_path("Answer.AppDir");
    fs::write(
        &source_path,
        "fn answer() -> Int { return 42; }\nfn main() -> void { return; }\n",
    )
    .unwrap();
    let mut request = default_request(
        source_path.clone(),
        CompileTarget::Native,
        Some("answer"),
        Some(out_path.clone()),
    );
    request.linkage = NativeLinkage::Executable;
    request.target_triple = Some("x86_64-unknown-linux-gnu".to_string());

    let report = compile_owned(&request);

    assert!(report.success, "{:?}", report);
    assert_eq!(report.backend_level, "owned-native-subset-x86_64-appdir");
    assert_eq!(report.runtime_level, "linux-appdir");
    assert_eq!(
        report.reason_code.as_deref(),
        Some("native-x86_64-linux-appdir-subset")
    );
    assert!(out_path.join("AppRun").exists());
    assert!(out_path.join("answer.desktop").exists());

    fs::remove_file(source_path).unwrap();
    let _ = fs::remove_dir_all(&out_path);
}

#[test]
fn native_executable_appimage_fails_closed() {
    let source_path = temp_path("linux-appimage.in");
    let out_path = temp_path("Answer.AppImage");
    fs::write(
        &source_path,
        "fn answer() -> Int { return 42; }\nfn main() -> void { return; }\n",
    )
    .unwrap();
    let mut request = default_request(
        source_path.clone(),
        CompileTarget::Native,
        Some("answer"),
        Some(out_path.clone()),
    );
    request.linkage = NativeLinkage::Executable;
    request.target_triple = Some("x86_64-unknown-linux-gnu".to_string());

    let report = compile_owned(&request);

    assert!(!report.success, "{:?}", report);
    assert_eq!(report.backend_level, "contract-only");
    assert_eq!(
        report.reason_code.as_deref(),
        Some("native-package-not-implemented")
    );
    assert!(!out_path.exists());

    fs::remove_file(source_path).unwrap();
}

#[test]
fn explicit_unsupported_native_target_fails_closed() {
    let source_path = temp_path("unsupported-target.in");
    let out_path = temp_path("unsupported-target.o");
    fs::write(
        &source_path,
        "fn answer() -> Int { return 42; }\nfn main() -> void { return; }\n",
    )
    .unwrap();
    let mut request = default_request(
        source_path.clone(),
        CompileTarget::Native,
        Some("answer"),
        Some(out_path.clone()),
    );
    request.linkage = NativeLinkage::StaticLib;
    request.target_triple = Some("riscv64gc-unknown-none-elf".to_string());

    let report = compile_owned(&request);

    assert!(!report.success, "{:?}", report);
    assert_eq!(report.backend_level, "contract-only");
    assert_eq!(
        report.reason_code.as_deref(),
        Some("native-target-not-implemented")
    );
    assert!(!out_path.exists());

    fs::remove_file(source_path).unwrap();
}

#[test]
fn explicit_aarch64_darwin_executable_target_fails_closed() {
    let source_path = temp_path("unsupported-macho-executable.in");
    let out_path = temp_path("unsupported-macho-executable");
    fs::write(
        &source_path,
        "fn answer() -> Int { return 42; }\nfn main() -> void { return; }\n",
    )
    .unwrap();
    let mut request = default_request(
        source_path.clone(),
        CompileTarget::Native,
        Some("answer"),
        Some(out_path.clone()),
    );
    request.linkage = NativeLinkage::Executable;
    request.target_triple = Some("aarch64-apple-darwin".to_string());

    let report = compile_owned(&request);

    assert!(!report.success, "{:?}", report);
    assert_eq!(report.backend_level, "contract-only");
    assert_eq!(
        report.reason_code.as_deref(),
        Some("native-target-not-implemented")
    );
    assert!(!out_path.exists());

    fs::remove_file(source_path).unwrap();
}

#[test]
fn native_staticlib_emits_wasm32_module() {
    let source_path = temp_path("wasm-object.in");
    let out_path = temp_path("wasm-object.wasm");
    fs::write(
        &source_path,
        "fn answer() -> Int { return 42; }\nfn main() -> void { return; }\n",
    )
    .unwrap();
    let mut request = default_request(
        source_path.clone(),
        CompileTarget::Native,
        Some("answer"),
        Some(out_path.clone()),
    );
    request.linkage = NativeLinkage::StaticLib;
    request.target_triple = Some("wasm32-unknown-unknown".to_string());

    let report = compile_owned(&request);

    assert!(report.success, "{:?}", report);
    assert_eq!(report.backend_level, "owned-object-subset");
    assert_eq!(report.runtime_level, "none");
    assert_eq!(report.reason_code.as_deref(), Some("native-object-subset"));
    let bytes = fs::read(&out_path).expect("wasm bytes");
    assert_eq!(&bytes[0..4], b"\0asm");
    assert!(bytes.windows(6).any(|window| window == b"answer"));

    fs::remove_file(source_path).unwrap();
    fs::remove_file(&out_path).unwrap();
}

#[test]
fn native_answer_entry_compiles_on_aarch64_host() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let source_path = temp_path("answer.in");
    let out_path = temp_path("answer.bin");
    fs::write(
        &source_path,
        "fn answer() -> Int { return 42; }\nfn main() -> void { return; }\n",
    )
    .unwrap();

    let report = compile_owned(&default_request(
        source_path.clone(),
        CompileTarget::Native,
        Some("answer"),
        Some(out_path.clone()),
    ));
    assert!(report.success, "{:?}", report);
    assert_eq!(report.backend_level, "owned-native-subset");
    assert_eq!(report.runtime_level, "inrt-native");
    assert_eq!(report.eval_exit_code, Some(42));
    assert!(out_path.exists());

    fs::remove_file(source_path).unwrap();
    fs::remove_file(out_path).unwrap();
}

#[test]
fn native_polyglot_answer_entries_compile_on_aarch64_host() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let cases = [
        (
            "sample.js",
            "function answer() {\n  return 42;\n}\n\nfunction main() {}\n",
        ),
        (
            "sample.ts",
            "function answer(): number {\n  return 42;\n}\n\nfunction main(): void {}\n",
        ),
        (
            "sample.py",
            "def answer() -> int:\n    return 42\n\ndef main() -> None:\n    pass\n",
        ),
        (
            "sample.rb",
            "def answer\n  return 42\nend\n\ndef main\nend\n",
        ),
        (
            "sample.zig",
            "fn answer() i32 {\n    return 42;\n}\n\npub fn main() void {}\n",
        ),
        #[cfg(feature = "parse-extended")]
        (
            "sample.php",
            "<?php\n\nfunction answer(): int {\n    return 42;\n}\n\nfunction main(): void {\n}\n",
        ),
        (
            "Sample.java",
            "class Sample {\n  static int answer() {\n    return 42;\n  }\n\n  public static void main(String[] args) {}\n}\n",
        ),
    ];
    for (name, source) in cases {
        let source_path = temp_path(name);
        fs::write(&source_path, source).unwrap();
        let out_path = temp_path(&format!(
            "polyglot-{}.bin",
            source_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("sample")
        ));
        let report = compile_owned(&default_request(
            source_path.clone(),
            CompileTarget::Native,
            Some("answer"),
            Some(out_path.clone()),
        ));
        assert!(report.success, "{}: {report:?}", source_path.display());
        assert_eq!(report.eval_exit_code, Some(42), "{}", source_path.display());
        assert!(out_path.exists(), "{}", source_path.display());
        fs::remove_file(source_path).unwrap();
        fs::remove_file(out_path).unwrap();
    }
}

#[test]
fn report_has_empty_external_invocations() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let source_path = temp_path("external.in");
    fs::write(&source_path, "fn main() -> void { return; }\n").unwrap();

    let report = compile_owned(&default_request(
        source_path.clone(),
        CompileTarget::Jit,
        None,
        None,
    ));

    assert!(report.external_invocations.is_empty());
    assert!(report.success);

    fs::remove_file(source_path).unwrap();
}

#[test]
fn bare_source_without_entry_keeps_main_through_optimization() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let source_path = temp_path("bare-main.in");
    fs::write(
        &source_path,
        "fn helper() -> Int { return 3; }\n\nfn main() -> Int { return helper(); }\n",
    )
    .unwrap();

    // No entry is named, so the optimizer must not fall back to a kernel entry
    // name and delete `main` along with everything it calls. A stripped module
    // fails lowering with "module has no functions" and returns no result.
    let report = compile_owned(&default_request(
        source_path.clone(),
        CompileTarget::Jit,
        None,
        None,
    ));

    assert!(report.success, "{report:?}");
    assert!(
        report.typed_function_count >= 1,
        "optimizer emptied the module: {report:?}"
    );
    assert_eq!(report.eval_exit_code, Some(3), "{report:?}");
    fs::remove_file(source_path).unwrap();
}

/// A Float entry's value comes back in the integer result register as its `f64`
/// bit pattern, so the JIT can report it; the exit status still cannot carry it
/// and stays 0.
#[test]
fn float_entry_reports_its_value_without_an_exit_status() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let source_path = temp_path("float-main.in");
    fs::write(&source_path, "fn main() -> Float { return 2.5 + 3.5; }\n").unwrap();

    let report = compile_owned(&default_request(
        source_path.clone(),
        CompileTarget::Jit,
        None,
        None,
    ));

    assert!(report.success, "{report:?}");
    assert_eq!(report.eval_exit_code, Some(0), "{report:?}");
    assert_eq!(
        report.eval_result,
        Some(crate::owned_compile::EvalValue::Float(6.0)),
        "{report:?}"
    );
    fs::remove_file(source_path).unwrap();
}

#[test]
fn report_to_json_roundtrip_fields() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let source_path = temp_path("json.in");
    fs::write(&source_path, "fn main() -> void { return; }\n").unwrap();

    let report = compile_owned(&default_request(
        source_path.clone(),
        CompileTarget::Jit,
        None,
        None,
    ));
    let json = report_to_json(&report).unwrap();
    assert!(json.contains("\"schema_version\": 1"));
    assert!(json.contains("\"owned\": true"));
    assert!(json.contains("\"external_invocations\": []"));

    fs::remove_file(source_path).unwrap();
}

#[test]
fn report_to_json_serialization_format() {
    let started = std::time::Instant::now();
    let request = OwnedCompileRequest {
        path: std::path::PathBuf::from("/fake/path"),
        module_id: "test_module".to_string(),
        parser: crate::parser_registry::ParserCli::In,
        target: CompileTarget::Native,
        entry: None,
        out: None,
        linkage: crate::native_emit::NativeLinkage::Executable,
        target_triple: None,
        jobs: 1,
        debug: false,
        profile: crate::emit_profile::EmitProfile::Default,
        emit: None,
        base: None,
    };

    let mut report = crate::owned_compile::report::base_report(&request, 1, started);
    report.timing_micros = 12345;
    report.timing_waves_us = Some(vec![12345]);

    let json = crate::owned_compile::report_to_json(&report).expect("Failed to serialize report");

    assert!(json.contains("\"schema_version\": 1"));
    assert!(json.contains("\"owned\": true"));
    assert!(json.contains("\"path\": \"/fake/path\""));
    assert!(json.contains("\"module_id\": \"test_module\""));
    assert!(json.contains("\"target\": \"native\""));
    assert!(json.contains("\"linkage\": \"executable\""));
    assert!(json.contains("\"frontend_level\": \"unsupported\""));
    assert!(json.contains("\"semantic_level\": \"failed\""));
    assert!(json.contains("\"backend_level\": \"contract-only\""));
    assert!(json.contains("\"runtime_level\": \"none\""));
    assert!(json.contains("\"success\": false"));
    assert!(json.contains("\"timing_micros\": 12345"));
}

#[test]
fn report_carries_core_identity_metadata() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let source_path = temp_path("identity.in");
    fs::write(
        &source_path,
        "package agents.video;\nmodule agents.video.main;\nfn main() -> Int { return 7; }\n",
    )
    .unwrap();

    let report = compile_owned(&default_request(
        source_path.clone(),
        CompileTarget::Jit,
        None,
        None,
    ));

    assert!(report.success, "{:?}", report);
    let identity = report.module_identity.as_ref().expect("module identity");
    assert_eq!(identity.package.as_deref(), Some("agents.video"));
    assert_eq!(identity.module.as_deref(), Some("agents.video.main"));
    assert_eq!(identity.requested_module_id, "App");
    assert_eq!(identity.effective_module_id, "agents.video.main");

    fs::remove_file(source_path).unwrap();
}

#[test]
fn report_defaults_identity_metadata_without_source_identity() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let source_path = temp_path("default-identity.in");
    fs::write(&source_path, "fn main() -> void { return; }\n").unwrap();

    let report = compile_owned(&default_request(
        source_path.clone(),
        CompileTarget::Jit,
        None,
        None,
    ));

    assert!(report.success, "{:?}", report);
    let identity = report.module_identity.as_ref().expect("module identity");
    assert_eq!(identity.package, None);
    assert_eq!(identity.module, None);
    assert_eq!(identity.requested_module_id, "App");
    assert_eq!(identity.effective_module_id, "App");

    fs::remove_file(source_path).unwrap();
}

#[test]
fn jit_execution_does_not_reuse_report_cache() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let source_path = temp_path("cache.in");
    fs::write(&source_path, "fn main() -> void { return; }\n").unwrap();
    let first = compile_owned(&default_request(
        source_path.clone(),
        CompileTarget::Jit,
        None,
        None,
    ));
    assert!(!first.cache_hit);
    let second = compile_owned(&default_request(
        source_path.clone(),
        CompileTarget::Jit,
        None,
        None,
    ));
    assert!(!second.cache_hit);
    assert_eq!(first.success, second.success);
    fs::remove_file(source_path).unwrap();
}

#[test]
fn resolve_jit_entry_exact_match() {
    let module = UnifiedModule::new(vec![Decl::Function {
        name: "main".into(),
        params: vec![],
        ret: Typ::Int,
        body: vec![],
        type_params: vec![],
    }]);
    assert_eq!(resolve_jit_entry(&module, "main"), "main");
}

#[test]
fn resolve_jit_entry_namespaced() {
    let module = UnifiedModule::new(vec![Decl::Function {
        name: "package.main".into(),
        params: vec![],
        ret: Typ::Int,
        body: vec![],
        type_params: vec![],
    }]);
    assert_eq!(resolve_jit_entry(&module, "main"), "package.main");
}

#[test]
fn resolve_jit_entry_suffix_dot() {
    let module = UnifiedModule::new(vec![Decl::Function {
        name: "foo.bar.main".into(),
        params: vec![],
        ret: Typ::Int,
        body: vec![],
        type_params: vec![],
    }]);
    assert_eq!(resolve_jit_entry(&module, "main"), "foo.bar.main");
}

#[test]
fn resolve_jit_entry_no_match_falls_through() {
    let module = UnifiedModule::new(vec![Decl::Function {
        name: "other".into(),
        params: vec![],
        ret: Typ::Int,
        body: vec![],
        type_params: vec![],
    }]);
    // Falls through to first non-closure function for library mode
    assert_eq!(resolve_jit_entry(&module, "main"), "other");
}

#[test]
fn resolve_jit_entry_prefers_exact_over_namespaced() {
    let module = UnifiedModule::new(vec![
        Decl::Function {
            name: "main".into(),
            params: vec![],
            ret: Typ::Int,
            body: vec![],
            type_params: vec![],
        },
        Decl::Function {
            name: "package.main".into(),
            params: vec![],
            ret: Typ::Int,
            body: vec![],
            type_params: vec![],
        },
    ]);
    assert_eq!(resolve_jit_entry(&module, "main"), "main");
}

#[test]
fn resolve_jit_entry_non_dot_suffix_not_matched() {
    // "also_main" ends with "main" but char before is '_', not '.'
    let module = UnifiedModule::new(vec![Decl::Function {
        name: "also_main".into(),
        params: vec![],
        ret: Typ::Int,
        body: vec![],
        type_params: vec![],
    }]);
    // Falls through to first non-closure function for library mode
    assert_eq!(resolve_jit_entry(&module, "main"), "also_main");
}

#[test]
fn compilation_restores_the_callers_emission_profile() {
    use crate::emit_profile::EmitProfile;
    use crate::native_emit::antidecomp;
    let module = crate::in_lang_parse::parse_in_source(
        "fn add(a: Int, b: Int) -> Int { return a + b; }\nfn main() -> Int { return add(5, 37); }",
    )
    .unwrap();
    let previous = antidecomp::current_profile();
    antidecomp::set_profile(EmitProfile::Lean);
    let request = default_request(
        PathBuf::from("profile.in"),
        CompileTarget::Native,
        Some("main"),
        None,
    );
    // Missing output fails without executing the entry.
    assert!(super::native::compile_native(&module, "App", &request).is_err());
    let actual = antidecomp::current_profile();
    antidecomp::set_profile(previous);
    assert_eq!(actual, EmitProfile::Lean);
    if super::jit::host_supports_jit() {
        for entry in ["main", "absent"] {
            antidecomp::set_profile(EmitProfile::Lean);
            let request = default_request(
                PathBuf::from("profile.in"),
                CompileTarget::Jit,
                Some(entry),
                None,
            );
            let target_module = if entry == "main" {
                module.clone()
            } else {
                UnifiedModule::new(Vec::new())
            };
            let result = super::jit::compile_jit(&target_module, "App", &request);
            let actual = antidecomp::current_profile();
            antidecomp::set_profile(previous);
            assert_eq!(result.is_ok(), entry == "main");
            if entry == "main" {
                assert_eq!(result.unwrap().eval_exit_code, Some(42));
            }
            assert_eq!(actual, EmitProfile::Lean, "{entry}");
        }
    }
}

#[test]
fn cross_target_exit_stubs_reject_observable_entry_bodies() {
    let module = crate::in_lang_parse::parse_in_source(
        "fn main() -> Int { print(\"runtime-only\"); return 42; }",
    )
    .unwrap();
    for target in [
        "aarch64-unknown-linux-gnu",
        "armv7-unknown-linux-gnueabihf",
        "x86_64-pc-windows-msvc",
    ] {
        let out = temp_path("side-effect-native");
        let mut request = default_request(
            PathBuf::from("effects.in"),
            CompileTarget::Native,
            Some("main"),
            Some(out.clone()),
        );
        request.target_triple = Some(target.into());
        let result = super::native::compile_native(&module, "App", &request);
        assert!(
            matches!(result, Err(ref error) if error.contains("pure scalar exit entry")),
            "{target}: {:?}",
            result.err()
        );
        assert!(!out.exists(), "{target} wrote an incomplete artifact");
    }
    // The Linux x86-64 backend lowers the body and embeds the print routine.
    let out = temp_path("side-effect-native");
    let mut request = default_request(
        PathBuf::from("effects.in"),
        CompileTarget::Native,
        Some("main"),
        Some(out.clone()),
    );
    request.target_triple = Some("x86_64-unknown-linux-gnu".into());
    let result = super::native::compile_native(&module, "App", &request);
    assert!(result.is_ok(), "{:?}", result.err());
    assert_eq!(&fs::read(&out).unwrap()[..4], b"\x7fELF");
    fs::remove_file(out).unwrap();
}

#[test]
fn resolve_jit_entry_empty_name_uses_library_fallback() {
    let module = UnifiedModule::new(vec![Decl::Function {
        name: "answer".into(),
        params: vec![],
        ret: Typ::Int,
        body: vec![],
        type_params: vec![],
    }]);
    assert_eq!(resolve_jit_entry(&module, ""), "answer");
    assert_eq!(resolve_jit_entry(&UnifiedModule::new(vec![]), ""), "");
}

#[test]
fn native_backends_reject_aggregate_catches() {
    for pattern in ["[value]", "(value, other)"] {
        let mut module = crate::in_lang_parse::parse_in_source(
            "fn main() -> Int { try { throw 42; } catch error { return 1; } return 2; }",
        )
        .unwrap();
        if let Decl::Function { body, .. } = &mut module.decls[0]
            && let crate::core_ir::Stmt::Try { catches, .. } = &mut body[0]
        {
            catches[0].pattern = pattern.into();
        }
        for result in [
            crate::native_emit::lower::lower_module(&module, "main", NativeLinkage::Executable)
                .map(|_| ()),
            crate::native_emit::x86_64_lower::lower_module(&module, "main").map(|_| ()),
        ] {
            let error = result.expect_err("unsupported catch must not run unconditionally");
            assert!(error.contains("unsupported catch pattern"), "{error}");
        }
    }
}

#[test]
fn native_matches_reject_unsupported_and_incompatible_patterns() {
    for body in [
        "match 5 { [value] { return 1; } _ { return 2; } } return 3;",
        "match false { 0 { return 1; } _ { return 2; } } return 3;",
        "match 5 { 5 { return 1; } _ { return 2; } } return 3;",
    ] {
        let mut module =
            crate::in_lang_parse::parse_in_source(&format!("fn main() -> Int {{ {body} }}"))
                .unwrap();
        if body.starts_with("match 5 { 5") {
            module.decls.push(crate::core_ir::Decl::Struct {
                name: "Point".into(),
                fields: vec![("x".into(), crate::core_ir::Typ::Int)],
                type_params: vec![],
            });
            if let crate::core_ir::Decl::Function { body, .. } = &mut module.decls[0]
                && let crate::core_ir::Stmt::Match { arms, .. } = &mut body[0]
            {
                arms[0].pattern = "Point {}".into();
            } else {
                panic!("expected match fixture");
            }
        }
        for optimized in [false, true] {
            if optimized {
                crate::core_opt::optimize_with_profile(
                    &mut module.decls,
                    Some("main"),
                    crate::emit_profile::EmitProfile::Default,
                );
            }
            for result in [
                crate::native_emit::lower::lower_module(&module, "main", NativeLinkage::Executable)
                    .map(|_| ()),
                crate::native_emit::x86_64_lower::lower_module(&module, "main").map(|_| ()),
            ] {
                let error = result.unwrap_err();
                assert!(
                    error.contains("unsupported match pattern")
                        || error.contains("compatible scrutinee")
                        || error.contains("is not an array")
                        || error.contains("unsupported array-len argument"),
                    "{error}"
                );
            }
        }
    }
}

#[test]
fn aarch64_aggregate_returns_refuse_register_overflow() {
    let parsed = crate::compiler::rust_front::parse_rust_source("fn wide()->(i64,i64,i64,i64,i64,i64,i64,i64,i64) {(1,2,3,4,5,6,7,8,9)} fn main()->i64 {wide().0}").unwrap();
    let mut module =
        crate::typecheck::normalize_module(crate::parser_registry::ParserId::Rust, &parsed);
    crate::lower_core::desugar_module(&mut module);
    assert!(crate::core_ir_verifier::verify_for_entry(&module, "main").ok);
    let error = crate::native_emit::lower::lower_module(&module, "wide", NativeLinkage::Executable)
        .err()
        .unwrap();
    assert!(error.contains("exceeds eight scalar fields"), "{error}");
}

#[test]
fn native_apis_refuse_nonvoid_fallthrough_across_profiles() {
    for source in [
        "fn main()->Int{42;}",
        "fn helper(flag:Bool)->Int{if flag{return 42;}}fn main()->Int{return helper(false);}",
    ] {
        let module = crate::in_lang_parse::parse_in_source(source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            let _profile = crate::native_emit::antidecomp::ProfileGuard::new(profile);
            for result in [
                crate::native_emit::lower::lower_module(&module, "main", NativeLinkage::Executable)
                    .map(|_| ()),
                crate::native_emit::x86_64_lower::lower_module(&module, "main").map(|_| ()),
                crate::native_emit::thumb_lower::lower_module(&module, "main").map(|_| ()),
                crate::native_emit::c_backend::emit_c_module(&module).map(|_| ()),
            ] {
                let error = result.unwrap_err();
                assert!(
                    error.contains("missing-return"),
                    "{source}: {profile:?}: {error}"
                );
            }
        }
    }
    for source in [
        "fn main()->Int{return 42;}",
        "fn main()->Int{while true{continue;}}",
    ] {
        let module = crate::in_lang_parse::parse_in_source(source).unwrap();
        crate::native_emit::lower::lower_module(&module, "main", NativeLinkage::Executable)
            .unwrap();
        crate::native_emit::x86_64_lower::lower_module(&module, "main").unwrap();
    }
}

#[test]
fn native_backends_refuse_unresolved_private_compiler_operations() {
    for source in [
        "fn main()->i64 {let pair=(20,22);let borrowed=&pair;let(a,b)=borrowed;*a+*b}",
        "fn main()->i64 {let pair=(20,22);let borrowed=&pair;borrowed.0}",
        "fn answer(value:i64)->i64 {42} fn main()->i64 {let value=1;value.answer()}",
    ] {
        let parsed = crate::compiler::rust_front::parse_rust_source(source).unwrap();
        let mut module =
            crate::typecheck::normalize_module(crate::parser_registry::ParserId::Rust, &parsed);
        crate::lower_core::desugar_module(&mut module);
        for result in [
            crate::native_emit::lower::lower_module(&module, "main", NativeLinkage::Executable)
                .map(|_| ()),
            crate::native_emit::x86_64_lower::lower_module(&module, "main").map(|_| ()),
        ] {
            let error = result.unwrap_err();
            assert!(
                error.contains("unresolved private compiler operation"),
                "{source}: {error}"
            );
        }
    }
}

#[test]
fn flat_struct_array_patterns_use_typed_record_slots() {
    let parsed = crate::compiler::rust_front::parse_rust_source("struct Point {x:i64,y:i64} fn main()->i64 { let values=[Point{x:20,y:22}]; match values {[Point{x:20,y:22}]=>42,_=>0} }").unwrap();
    let mut module =
        crate::typecheck::normalize_module(crate::parser_registry::ParserId::Rust, &parsed);
    crate::lower_core::desugar_module(&mut module);
    assert!(crate::core_ir_verifier::verify_for_entry(&module, "main").ok);
    crate::native_emit::lower::lower_module(&module, "main", NativeLinkage::Executable).unwrap();
    crate::native_emit::x86_64_lower::lower_module(&module, "main").unwrap();
}

#[test]
fn nested_struct_arrays_refuse_unsupported_layouts() {
    let module = crate::in_lang_parse::parse_in_source("struct Point{Int x;Int y} struct Nested{Point point} fn main()->Int{let values:[Nested]=[Nested{point:Point{x:20,y:22}}];return 42;}").unwrap();
    for result in [
        crate::native_emit::lower::lower_module(&module, "main", NativeLinkage::Executable)
            .map(|_| ()),
        crate::native_emit::x86_64_lower::lower_module(&module, "main").map(|_| ()),
    ] {
        let error = result.unwrap_err();
        assert!(
            error.contains("unsupported flat record field `Nested.point`"),
            "{error}"
        );
    }
}

#[test]
fn inisa_refuses_matches_without_selection_semantics() {
    for source in [
        "fn main()->Int {match 1 {1 {return 42;} _ {return 0;}} return 0;}",
        "fn main()->Int {let values=[1]; match values {[1] {return 42;} _ {return 0;}} return 0;}",
    ] {
        let module = crate::in_lang_parse::parse_in_source(source).unwrap();
        assert!(
            crate::native_emit::inisa::compile_program(&module, "main")
                .err()
                .unwrap()
                .contains("match execution is unsupported")
        );
    }
}

#[test]
fn c_patterns_refuse_multiple_rests() {
    let module = crate::in_lang_parse::parse_in_source("fn main()->Int {let values=[1,2]; match values {[1,..,..] {return 1;} _ {return 2;}} return 0;}").unwrap();
    assert!(
        crate::native_emit::c_backend::emit_c_module(&module)
            .unwrap_err()
            .contains("unsupported match pattern")
    );
}

#[test]
fn native_string_patterns_reject_non_string_scrutinees() {
    let module = crate::in_lang_parse::parse_in_source(
        "fn main() -> Int { match 123 { \"text\" { return 1; } _ { return 2; } } return 3; }",
    )
    .unwrap();
    for result in [
        crate::native_emit::lower::lower_module(&module, "main", NativeLinkage::Executable)
            .map(|_| ()),
        crate::native_emit::x86_64_lower::lower_module(&module, "main").map(|_| ()),
    ] {
        assert!(
            result
                .unwrap_err()
                .contains("string pattern requires a String scrutinee")
        );
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn substring_builtin_copies_bytes_and_checks_ranges() {
    for (text, start, count, expected) in [
        ("abcdefghijk", 1, 9, "bcdefghij"),
        ("éabc", 2, 2, "ab"),
        ("abc", 3, 0, ""),
        ("abc", 0, 3, "abc"),
        ("abc", -1, 1, ""),
        ("abc", 0, -1, ""),
        ("abc", 4, 0, ""),
        ("abc", 2, 2, ""),
        ("abc", i64::MAX, 1, ""),
        ("abc", 1, i64::MAX, ""),
    ] {
        let source = temp_path("substring-range.in");
        fs::write(
            &source,
            format!(
                "fn main() -> String {{ return __inrt_str_substr({text:?}, {start}, {count}); }}"
            ),
        )
        .unwrap();
        let report = compile_owned(&default_request(
            source.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(source).unwrap();
        assert!(report.success, "{text:?}/{start}/{count}: {report:?}");
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Str(expected.into())),
            "{text:?}/{start}/{count}"
        );
    }
    let null_source = temp_path("substring-null.in");
    fs::write(
        &null_source,
        "fn main() -> String { return __inrt_str_substr(0, 0, 0); }",
    )
    .unwrap();
    let report = compile_owned(&default_request(
        null_source.clone(),
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    fs::remove_file(null_source).unwrap();
    assert!(!report.success, "{report:?}");
    assert_eq!(report.reason_code.as_deref(), Some("verify-type-mismatch"));
    let source = temp_path("substring-native.in");
    let binary = temp_path("substring-native");
    fs::write(&source, "fn main() -> Int { let value = __inrt_str_substr(\"abcdefghijk\", 1, 9); if __inrt_str_eq(value, \"bcdefghij\") { return 42; } return 1; }").unwrap();
    let report = compile_owned(&default_request(
        source.clone(),
        CompileTarget::Native,
        Some("main"),
        Some(binary.clone()),
    ));
    assert!(report.success, "{report:?}");
    assert_eq!(
        std::process::Command::new(&binary).status().unwrap().code(),
        Some(42)
    );
    fs::remove_file(source).unwrap();
    fs::remove_file(binary).unwrap();
}

#[test]
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn native_vectors_construct_grow_and_preserve_fields() {
    for text in [
        "fn fill(v:&mut Vec<i64>) {let mut n=1;while n<=16 {v.push(n);n+=1;}}
         fn relay(v:&mut Vec<i64>) {fill(v);v.push(3);}
         fn main()->i64 {
             let mut v=Vec::<i64>::with_capacity(1);
             v.push(20);let before=v.capacity();relay(&mut v);v.push(3);
             if v.len()==19 && v.capacity()>=19 && v.capacity()>before {v[0]+v[16]+v[17]+v[18]} else {0}
         }",
        "fn main()->i64 {let mut items=Vec::new();items.push(20);items.push(22);items[0]+items[1]}",
        "fn main()->i64 {let items=vec![20,22];items[0]+items[1]}",
        "fn main()->i64 {let mut items=Vec::new();let mut index=0;while index<10 {items.push(index);index+=1;}items.len()+items[8]+items[9]+15}",
        "struct Bag {items:Vec<i64>} struct Outer {id:i64,bag:Bag} impl Outer {fn fill(&mut self) {let mut index=0;while index<10 {self.bag.items.push(index);index+=1;}}} fn main()->i64 {let mut outer=Outer{id:15,bag:Bag{items:Vec::new()}};outer.fill();outer.bag.items.len()+outer.bag.items[8]+outer.bag.items[9]+outer.id}",
        "fn main()->i64 {let mut items=Vec::new();items.push(20.0);items.push(22.0);(items[0]+items[1]) as i64}",
        "fn main()->i64 {let mut items=Vec::new();items.push(true);items.push(false);if items[0] && !items[1] {42} else {0}}",
    ] {
        let source = temp_path("vector-native.rs");
        let binary = temp_path("vector-native");
        fs::write(&source, text).unwrap();
        let report = compile_owned(&default_request(
            source.clone(),
            CompileTarget::Native,
            Some("main"),
            Some(binary.clone()),
        ));
        assert!(report.success, "{text}: {report:?}");
        assert_eq!(
            std::process::Command::new(&binary).status().unwrap().code(),
            Some(42),
            "{text}"
        );
        fs::remove_file(source).unwrap();
        fs::remove_file(binary).unwrap();
    }
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn native_vector_runtime_refuses_invalid_headers_and_failed_allocations() {
    for text in [
        "fn main()->i64 {__inrt_vector_push(0,42);0}",
        "fn main()->i64 {__inrt_vector_push(1,42);0}",
        "fn main()->i64 {let mut items:Vec<i64>=Vec::new();items.len=1;items.push(42);0}",
        "fn main()->i64 {let mut items:Vec<i64>=Vec::new();items.cap=4;items.push(42);0}",
        "fn main()->i64 {let mut items:Vec<i64>=Vec::new();items.ptr=8;items.cap=576460752303423488;items.push(42);0}",
        "fn main()->i64 {let mut items:Vec<i64>=Vec::new();items.ptr=8;items.len=288230376151711744;items.cap=288230376151711744;items.push(42);0}",
    ] {
        let source = temp_path("vector-invalid-native.rs");
        let binary = temp_path("vector-invalid-native");
        fs::write(&source, text).unwrap();
        let report = compile_owned(&default_request(
            source.clone(),
            CompileTarget::Native,
            Some("main"),
            Some(binary.clone()),
        ));
        assert!(report.success, "{text}: {report:?}");
        let output = std::process::Command::new(&binary).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(crate::inrt::INRT_TRAP_EXIT_CODE as i32),
            "{text}: {output:?}"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("invalid vector header or allocation failure"),
            "{output:?}"
        );
        fs::remove_file(source).unwrap();
        fs::remove_file(binary).unwrap();
    }
}

#[test]
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn native_vector_clones_preserve_independent_storage_and_returns() {
    for text in [
        "fn main()->i64{let v=vec![42];v.clone().clear();v[0]}",
        "struct Bag{items:Vec<i64>} impl Bag{fn reset(&mut self){self.items.clear();self.items.push(42);}} fn main()->i64{let mut bag=Bag{items:vec![1,2]};bag.reset();bag.items[0]}",
        "static mut CALLS:i64=0;fn source()->Vec<i64>{unsafe{CALLS+=1;}vec![1]} fn main()->i64{source().clear();unsafe{CALLS+41}}",
        "fn main()->i64{let mut v=Vec::<i64>::with_capacity(10);v.push(1);let cap=v.capacity();v.clear();if v.len()!=0 || v.capacity()!=cap{return 0;}v.push(42);v[0]}",
        "fn main()->i64{let mut v=Vec::<i64>::new();v.clear();v.clear();v.push(42);v[0]}",
        "struct Bag{items:Vec<i64>} struct Outer{bag:Bag} fn main()->i64{let mut o=Outer{bag:Bag{items:vec![1,2]}};o.bag.items.clear();o.bag.items.push(42);o.bag.items[0]}",
        "fn main()->i64{let mut v=vec![1.0];v.clear();v.push(42.0);v[0] as i64}",
        "fn main()->i64{let mut v=vec![false];v.clear();v.push(true);if v.len()==1 && v[0]{42}else{0}}",
        "fn main()->i64{let mut v=Vec::<i64>::new();let mut i=0;while i<10{v.push(i);i+=1;}v.clear();v.extend([20,22]);v[0]+v[1]}",
        "fn clear(v:Vec<i64>)->i64{42} fn main()->i64{let v=vec![1];v.clear()}",
        "fn clear(flag:bool)->i64{0} fn main()->i64{let mut v=vec![1];v.clear();v.push(42);v[0]}",
        "struct Bag{answer:i64} impl Bag{fn clear(&self)->i64{self.answer}} fn clear(flag:bool)->i64{0} fn main()->i64{let bag=Bag{answer:42};bag.clear()}",
        "fn main()->i64{let mut items=vec![20];items.extend(vec![22]);items[0]+items[1]}",
        "mod Vec{pub fn with_capacity(value:i64)->i64{value}} fn main()->i64{Vec::with_capacity(42)}",
        "struct Reader{value:i64} impl Reader{fn take(&self,items:Vec<i64>)->i64{if items.capacity()>=10{self.value}else{0}}} fn main()->i64{let reader=Reader{value:42};reader.take(Vec::with_capacity(10))}",
        "struct Bag{items:Vec<i64>} fn main()->i64{let mut bag=Bag{items:Vec::new()};bag.items=Vec::with_capacity(10);if bag.items.capacity()>=10{42}else{0}}",
        "fn main()->i64{let items:Vec<i64>=Vec::with_capacity(10).clone();if items.capacity()==0 && items.len()==0{42}else{0}}",
        "fn main()->i64{let mut items:Vec<i64>=Vec::with_capacity(10);let before=items.len();items.push(42);if before==0 && items.capacity()>=10{items[0]}else{0}}",
        "fn main()->i64{let mut items=Vec::with_capacity(2);items.push(20);items.push(22);if items.capacity()>=2{items[0]+items[1]}else{0}}",
        "fn main()->i64{let mut items=std::vec::Vec::<f64>::with_capacity(3);items.push(42.0);items[0] as i64}",
        "fn main()->i64{let mut items=alloc::vec::Vec::<_>::with_capacity(3);items.push(true);if items[0]{42}else{0}}",
        "fn source()->Vec<i64>{Vec::with_capacity(10)} fn main()->i64{let mut items=source();items.push(42);if items.capacity()>=10{items[0]}else{0}}",
        "fn take(items:Vec<i64>)->i64{if items.len()==0 && items.capacity()>=10{42}else{0}} fn main()->i64{take(Vec::with_capacity(10))}",
        "struct Bag{items:Vec<i64>} fn main()->i64{let mut bag=Bag{items:Vec::with_capacity(10)};bag.items.push(42);if bag.items.capacity()>=10{bag.items[0]}else{0}}",
        "fn main()->i64{let make=||->Vec<i64>{Vec::with_capacity(10)};let mut items=make();items.push(42);if items.capacity()>=10{items[0]}else{0}}",
        "static mut CALLS:i64=0;fn count()->i64{unsafe{CALLS+=1;}10} fn main()->i64{let mut items=Vec::<i64>::with_capacity(count());items.push(41);unsafe{items[0]+CALLS}}",
        "fn main()->i64{let mut items=Vec::<i64>::with_capacity(0);if items.capacity()!=0{return 0;}items.push(20);items.push(22);items[0]+items[1]}",
        "fn main()->i64{let mut items=Vec::new();items.push(42);if items.capacity()>items.len(){42}else{0}}",
        "fn main()->i64{let mut items:Vec<i64>=Vec::new();let before=items.capacity();items.extend(vec![1,2,3,4,5,6,7,8,9,10]);if before==0 && items.capacity()>=items.len(){42}else{0}}",
        "struct Bag{items:Vec<i64>} fn main()->i64{let bag=Bag{items:vec![20,22]};if bag.items.capacity()>=2{42}else{0}}",
        "static mut CALLS:i64=0;fn source()->Vec<i64>{unsafe{CALLS+=1;}vec![42]} fn main()->i64{let capacity=source().capacity();unsafe{if capacity>=1 && CALLS==1{42}else{0}}}",
        "fn main()->i64{let items=vec![42];if items.clone().capacity()>=1{42}else{0}}",
        "fn capacity(flag:bool)->i64{0} fn main()->i64{let items=vec![42];if items.capacity()>=1{42}else{0}}",
        "fn capacity(items:Vec<i64>)->i64{42} fn main()->i64{let items=vec![1];items.capacity()}",
        "fn main()->i64{let mut items=vec![20,22];items.extend(vec![]);items[0]+items[1]}",
        "fn main()->i64{let mut items=vec![20.0,22.0];items.extend(vec![]);(items[0]+items[1]) as i64}",
        "fn main()->i64{let mut items=vec![true];items.extend([]);if items[0]{42}else{0}}",
        "fn main()->i64{let mut items=vec![20];let source=[22];items.extend(source);items[0]+items[1]}",
        "fn main()->i64{let mut items:Vec<i64>=Vec::new();items.extend(vec![1,2,3,4,5,6,7,8,9,10]);items.len()+items[9]+22}",
        "fn main()->i64{let mut items=vec![20,22];let empty:Vec<i64>=vec![];items.extend(empty);items[0]+items[1]}",
        "static mut CALLS:i64=0;fn source()->Vec<i64>{unsafe{CALLS+=1;}vec![20,21]} fn main()->i64{let mut items:Vec<i64>=Vec::new();items.extend(source());unsafe{items[0]+items[1]+CALLS}}",
        "fn main()->i64{let mut items=Vec::new();items.extend(vec![20,22]);items[0]+items[1]}",
        "fn extend(items:Vec<bool>,source:Vec<i64>)->i64{42} fn main()->i64{let items=Vec::new();items.extend(vec![1])}",
        "fn source()->Vec<i64>{vec![20,22]} fn main()->i64{let mut items:Vec<i64>=Vec::new();items.extend(source());items[0]+items[1]}",
        "struct Bag{items:Vec<i64>} fn main()->i64{let mut bag=Bag{items:vec![20]};let other=vec![22];bag.items.extend(other);bag.items[0]+bag.items[1]}",
        "fn main()->i64{let mut items=vec![20,1];let source=items.clone();items.extend(source);items[0]+items[2]+items[1]+items[3]}",
        "fn main()->i64{let mut items=vec![true];items.extend(vec![false]);if items[0] && !items[1]{42}else{0}}",
        "fn main()->i64{let mut items=vec![20.0];items.extend(vec![22.0]);(items[0]+items[1]) as i64}",
        "fn main()->i64{let mut items=Vec::<i64>::new();items.push(42);items[0]}",
        "fn main()->i64{let mut items=Vec::<_>::new();items.push(42);items[0]}",
        "fn values()->Vec<i64>{Vec::<_>::new()} fn main()->i64{let mut items=values();items.push(42);items[0]}",
        "fn main()->i64{let mut items=std::vec::Vec::<_>::new();items.push(true);if items[0]{42}else{0}}",
        "fn main()->i64{let mut items=alloc::vec::Vec::<_>::new();items.push(42.0);items[0] as i64}",
        "fn main()->i64{let mut items=std::vec::Vec::new();items.push(42);items[0]}",
        "fn main()->i64{let mut items=alloc::vec::Vec::new();items.push(20);items.push(22);items[0]+items[1]}",
        "fn values()->Vec<i64>{std::vec::Vec::<i64>::new()} fn main()->i64{let mut items=values();items.push(42);items[0]}",
        "fn values()->Vec<i64>{vec![20,22]} fn main()->i64{let mut items=values();items.push(0);items[0]+items[1]}",
        "fn main()->i64 {let mut items=vec![20,22];let copied=items.clone();items[0]=0;copied[0]+copied[1]}",
        "fn main()->i64 {let items=vec![42];items.clone()[0]}",
        "fn main()->i64 {let items:Vec<i64>=Vec::new();let mut copied=items.clone();copied.push(42);items.len()+copied[0]}",
        "fn take(prefix:i64,items:Vec<i64>)->i64 {prefix+items[0]+items[1]} fn main()->i64 {let items=vec![20,21];take(1,items.clone())}",
        "struct Bag {items:Vec<i64>} struct Outer {bag:Bag} fn main()->i64 {let mut outer=Outer{bag:Bag{items:vec![20,22]}};let copied=outer.bag.items.clone();outer.bag.items[0]=0;copied[0]+copied[1]}",
        "static mut CALLS:i64=0;fn values()->Vec<i64> {unsafe{CALLS+=1;}vec![20,21]} fn main()->i64 {let copied=values().clone();unsafe{copied[0]+copied[1]+CALLS}}",
        "fn main()->i64 {let items=vec![20.0,22.0];let mut copied=items.clone();copied[0]=0.0;(items[0]+copied[1]) as i64}",
        "fn main()->i64 {let items=vec![true,false];let mut copied=items.clone();copied[0]=false;if items[0] && !copied[0] && !copied[1] {42} else {0}}",
    ] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path("vector-clone-native.rs");
            let binary = temp_path("vector-clone-native");
            fs::write(&source, text).unwrap();
            let mut request = default_request(
                source.clone(),
                CompileTarget::Native,
                Some("main"),
                Some(binary.clone()),
            );
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{text} {profile:?}: {report:?}");
            assert_eq!(
                std::process::Command::new(&binary).status().unwrap().code(),
                Some(42),
                "{text} {profile:?}"
            );
            fs::remove_file(source).unwrap();
            fs::remove_file(binary).unwrap();
        }
    }
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn native_vector_allocation_refuses_overflow_and_failed_mapping() {
    for capacity in ["-1", "576460752303423488", "1125899906842624"] {
        let source = temp_path("vector-allocation-invalid.rs");
        let binary = temp_path("vector-allocation-invalid");
        fs::write(
            &source,
            format!(
                "fn main()->i64{{let items=Vec::<i64>::with_capacity({capacity});items.len()}}"
            ),
        )
        .unwrap();
        let report = compile_owned(&default_request(
            source.clone(),
            CompileTarget::Native,
            Some("main"),
            Some(binary.clone()),
        ));
        assert!(report.success, "{capacity}: {report:?}");
        let output = std::process::Command::new(&binary).output().unwrap();
        assert_eq!(output.status.code(), Some(70), "{capacity}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("invalid vector header or allocation failure")
        );
        fs::remove_file(source).unwrap();
        fs::remove_file(binary).unwrap();
    }
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn native_vector_extend_refuses_invalid_descriptors() {
    for text in [
        "fn main()->i64{__inrt_vector_extend(0,0,0,0);0}",
        "fn main()->i64{__inrt_vector_extend(1,0,0,0);0}",
        "fn main()->i64{__inrt_vector_extend(8,0,1,1);0}",
        "fn main()->i64{__inrt_vector_extend(8,1,1,1);0}",
        "fn main()->i64{__inrt_vector_extend(8,8,2,1);0}",
        "fn main()->i64{__inrt_vector_extend(8,0,0,1152921504606846976);0}",
    ] {
        let source = temp_path("vector-extend-invalid.rs");
        let binary = temp_path("vector-extend-invalid");
        fs::write(&source, text).unwrap();
        let report = compile_owned(&default_request(
            source.clone(),
            CompileTarget::Native,
            Some("main"),
            Some(binary.clone()),
        ));
        assert!(report.success, "{text}: {report:?}");
        let output = std::process::Command::new(&binary).output().unwrap();
        assert_eq!(output.status.code(), Some(70), "{text}: {output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("invalid vector header"));
        fs::remove_file(source).unwrap();
        fs::remove_file(binary).unwrap();
    }
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn native_vector_clone_refuses_invalid_descriptors_and_failed_allocations() {
    for text in [
        "fn main()->i64 {__inrt_vector_clone(0,1,0);0}",
        "fn main()->i64 {__inrt_vector_clone(1,1,1);0}",
        "fn main()->i64 {__inrt_vector_clone(0,0,1);0}",
        "fn main()->i64 {__inrt_vector_clone(8,0,1152921504606846976);0}",
        "fn main()->i64 {__inrt_vector_clone(8,576460752303423488,576460752303423488);0}",
    ] {
        let source = temp_path("vector-clone-invalid-native.rs");
        let binary = temp_path("vector-clone-invalid-native");
        fs::write(&source, text).unwrap();
        let report = compile_owned(&default_request(
            source.clone(),
            CompileTarget::Native,
            Some("main"),
            Some(binary.clone()),
        ));
        assert!(report.success, "{text}: {report:?}");
        let output = std::process::Command::new(&binary).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(crate::inrt::INRT_TRAP_EXIT_CODE as i32),
            "{text}: {output:?}"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("invalid vector header or allocation failure"),
            "{output:?}"
        );
        fs::remove_file(source).unwrap();
        fs::remove_file(binary).unwrap();
    }
}

#[test]
fn owned_jit_refuses_reachable_declarations_without_implementations() {
    if !super::jit::host_supports_jit() {
        return;
    }
    for name in ["foreign.in", "foreign.inx"] {
        let path = temp_path(name);
        let request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
        let declarations = "extern c fn fixture_add(a: Int, b: Int) -> Int;\n\
            fn indirect() -> Int { return fixture_add(19, 23); }";
        fs::write(
            &path,
            format!("{declarations}\nmain:\n  return indirect()\n"),
        )
        .unwrap();
        let report = compile_owned(&request);
        assert!(!report.success && !report.execution_started, "{report:?}");
        assert!(
            report
                .error
                .as_deref()
                .is_some_and(|e| e.contains("fixture_add")),
            "{report:?}"
        );

        fs::write(
            &path,
            format!("{declarations}\nfn noop() -> Void {{}}\nmain:\n  noop()\n  return 42\n"),
        )
        .unwrap();
        let report = compile_owned(&request);
        fs::remove_file(path).unwrap();
        assert!(report.success && report.execution_started, "{report:?}");
        assert_eq!(report.eval_result, Some(EvalValue::Int(42)));
    }
}

#[test]
fn owned_jit_uses_runtime_builtin_result_types() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (typ, expression, expected) in [
        ("String", "\"\"", EvalValue::Str(String::new())),
        ("String", "\"é🙂\"", EvalValue::Str("é🙂".into())),
        (
            "String",
            "path_join(\"/tmp\", \"file\")",
            EvalValue::Str("/tmp/file".into()),
        ),
        (
            "String",
            "__inrt_str_concat(\"a\", \"b\")",
            EvalValue::Str("ab".into()),
        ),
        (
            "String",
            "__inrt_str_substr(\"abcd\", 1, 2)",
            EvalValue::Str("bc".into()),
        ),
        ("Bool", "__inrt_str_eq(\"a\", \"a\")", EvalValue::Bool(true)),
        (
            "Bool",
            "__inrt_str_contains(\"abcd\", \"bc\")",
            EvalValue::Bool(true),
        ),
        (
            "Bool",
            "__inrt_str_starts_with(\"abcd\", \"cd\")",
            EvalValue::Bool(false),
        ),
        (
            "Bool",
            "__inrt_str_ends_with(\"abcd\", \"cd\")",
            EvalValue::Bool(true),
        ),
    ] {
        let source = temp_path("builtin-result.in");
        fs::write(
            &source,
            format!("fn main() -> {typ} {{ return {expression}; }}"),
        )
        .unwrap();
        for out in [None, Some(temp_path("builtin-result.jit"))] {
            let report = compile_owned(&default_request(
                source.clone(),
                CompileTarget::Jit,
                Some("main"),
                out,
            ));
            assert!(report.success, "{expression}: {report:?}");
            assert_eq!(report.eval_result, Some(expected.clone()), "{expression}");
        }
        fs::remove_file(source).unwrap();
    }
}

#[test]
fn owned_jit_preserves_caught_scalar_payload_types() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (typ, value, expected) in [
        ("Int", "7", EvalValue::Int(7)),
        ("Bool", "true", EvalValue::Bool(true)),
        ("Float", "3.75", EvalValue::Float(3.75)),
        ("String", "\"value\"", EvalValue::Str("value".into())),
    ] {
        let source = temp_path("catch-payload.in");
        fs::write(
            &source,
            format!(
                "fn main() -> {typ} {{ try {{ throw {value}; }} catch error {{ return error; }} }}"
            ),
        )
        .unwrap();
        let report = compile_owned(&default_request(
            source.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(source).unwrap();
        assert!(report.success, "{typ}: {report:?}");
        assert_eq!(report.eval_result, Some(expected), "{typ}");
    }
}

#[test]
fn owned_jit_rejects_constant_writes_in_exception_bodies() {
    for body in [
        "try { count = 7; } catch error { return 9; } return count;",
        "try { throw 42; } catch error { count = 7; } return count;",
    ] {
        let source = temp_path("try-constant.in");
        fs::write(
            &source,
            format!("const count: Int = 0;\nfn main() -> Int {{ {body} }}"),
        )
        .unwrap();
        let report = compile_owned(&default_request(
            source.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(source).unwrap();
        assert!(!report.success, "{body}: {report:?}");
        assert!(
            report
                .error
                .as_deref()
                .is_some_and(|error| error.contains("cannot assign to constant global")),
            "{body}: {report:?}"
        );
        assert_eq!(report.eval_result, None);
    }
}

#[test]
fn owned_jit_preserves_error_type_through_calls_and_rethrows() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        for body in [
            "try { fail(); } catch 0 { return 1; } catch false { return 2; } return 3;",
            "try { try { fail(); } catch value { let alias = value; throw alias; } } catch 0 { return 1; } catch false { return 2; } return 3;",
            "try { throw 0 == 1; } catch 0 { return 1; } catch false { return 2; } return 3;",
        ] {
            let source = temp_path("typed-error.in");
            fs::write(
                &source,
                format!(
                    "fn fail() -> Int {{ throw false; return 0; }}\nfn main() -> Int {{ {body} }}"
                ),
            )
            .unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            fs::remove_file(source).unwrap();
            assert!(report.success, "{profile:?}: {body}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(2)),
                "{profile:?}: {body}"
            );
        }
    }
}

#[test]
fn owned_jit_selects_catches_and_reports_unmatched_errors() {
    if !super::jit::host_supports_jit() {
        return;
    }
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        for (catches, handled) in [
            ("catch 41 { return 1; } catch 42 { return 2; }", true),
            ("catch 41 { return 1; }", false),
        ] {
            let source = temp_path("catch-dispatch.in");
            fs::write(&source, format!("fn fail() -> Int {{ throw 42; return 0; }}\nfn main() -> Int {{ try {{ fail(); }} {catches} return 3; }}")).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            fs::remove_file(source).unwrap();
            assert_eq!(report.success, handled, "{profile:?}: {report:?}");
            if handled {
                assert_eq!(report.eval_result, Some(EvalValue::Int(2)));
            } else {
                assert_eq!(
                    report.error.as_deref(),
                    Some("jit-uncaught-error: entry `main` threw 42")
                );
                assert_eq!(report.eval_result, None);
            }
        }
    }
}

#[test]
fn native_backends_reject_dynamic_call_targets() {
    use crate::core_ir::{Expr, Stmt};
    for callee in [
        Expr::Field {
            base: Box::new(Expr::IntLit(0)),
            name: "method".into(),
        },
        Expr::Call {
            callee: Box::new(Expr::Ident("make".into())),
            args: vec![],
        },
        Expr::IntLit(42),
    ] {
        let mut module =
            crate::in_lang_parse::parse_in_source("fn main() -> Int { return 0; }").unwrap();
        if let Decl::Function { body, .. } = &mut module.decls[0] {
            *body = vec![Stmt::Return(Some(Expr::Call {
                callee: Box::new(callee),
                args: vec![],
            }))];
        }
        for result in [
            crate::native_emit::lower::lower_module(&module, "main", NativeLinkage::Executable)
                .map(|_| ()),
            crate::native_emit::x86_64_lower::lower_module(&module, "main").map(|_| ()),
        ] {
            let error = result.expect_err("dynamic call cannot silently return zero");
            assert!(error.contains("dynamic call target unsupported"), "{error}");
        }
        if native_backend::native_subset_host_available() {
            let request = default_request(
                PathBuf::from("dynamic-call.in"),
                CompileTarget::Jit,
                Some("main"),
                None,
            );
            let error = super::jit::compile_jit(&module, "App", &request)
                .err()
                .expect("dynamic call must fail");
            assert!(error.starts_with("jit-lowering-failed:"), "{error}");
            assert!(error.contains("dynamic call target unsupported"), "{error}");
        }
    }
}

#[test]
fn owned_jit_reports_uncaught_errors_before_decoding_results() {
    if !super::jit::host_supports_jit() {
        return;
    }
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        for (typ, tail) in [
            ("Int", "return 7;"),
            ("Bool", "return true;"),
            ("Float", "return 1.5;"),
            ("String", "return \"value\";"),
            ("void", "return;"),
        ] {
            let source = temp_path("uncaught-error.in");
            fs::write(&source, format!("fn fail() -> Int {{ throw 42; return 0; }}\nfn main() -> {typ} {{ fail(); {tail} }}")).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            fs::remove_file(source).unwrap();
            assert!(!report.success, "{profile:?}/{typ}: {report:?}");
            assert_eq!(
                report.error.as_deref(),
                Some("jit-uncaught-error: entry `main` threw 42"),
                "{profile:?}/{typ}: {report:?}"
            );
            assert_eq!(report.eval_result, None);
            assert_eq!(report.eval_exit_code, None);
        }
    }
}

#[test]
fn owned_jit_stops_effects_after_throwing_calls() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        for main in [
            "try { throw 42; count = 7; } catch error { return count; } return -1;",
            "try { fail(); count = 8; } catch error { return count; } return -1;",
        ] {
            let source = temp_path("throw-flow.in");
            fs::write(&source, format!("var count: Int = 0;\nfn fail() -> Int {{ throw 42; count = 7; return 0; }}\nfn main() -> Int {{ {main} }}")).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            fs::remove_file(source).unwrap();
            assert!(report.success, "{profile:?}: {main}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(0)),
                "{profile:?}: {main}"
            );
        }
    }
}

#[test]
fn owned_jit_preserves_shadowed_bindings() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        for (text, expected) in [
            (
                "var count: Int = 0;\nfn read() -> Int { return count; }\nfn main() -> Int { count = 42; let count = 7; return read(); }",
                42,
            ),
            (
                "fn shadow(x: Int) -> Int { let x = x + 1; return x; }\nfn main() -> Int { return shadow(41); }",
                42,
            ),
            (
                "fn main() -> Int { let x = 1; let before = x; let x = 7; return before + x; }",
                8,
            ),
            (
                "fn main() -> Int { var x = 1; if true { let x = 7; x = x + 1; } return x; }",
                1,
            ),
        ] {
            let source = temp_path("shadowed-bindings.in");
            fs::write(&source, text).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            fs::remove_file(source).unwrap();
            assert!(report.success, "{profile:?}: {text}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(expected)),
                "{profile:?}: {text}"
            );
        }
    }
}

#[test]
fn inlining_preserves_argument_call_evaluation() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        for (callee, main, expected) in [
            (
                "fn twice(x: Int) -> Int { return x + x; }",
                "return twice(next());",
                2,
            ),
            (
                "fn twice(x: Int) -> Int { return x + x; }",
                "let result = twice(next()); return result;",
                2,
            ),
            (
                "fn unused(x: Int) -> Int { return 7; }",
                "let result = unused(next()); return count;",
                1,
            ),
            (
                "fn unused(x: Int) -> Void { return; }",
                "unused(next()); return count;",
                1,
            ),
            (
                "fn combine(x: Int) -> Int { return next() + x; }",
                "return combine(count);",
                1,
            ),
            (
                "fn combine() -> Int { let snapshot = count; return next() + snapshot; }",
                "return combine();",
                1,
            ),
            (
                "fn addtwice(x: Int) -> Void { count = count + x; count = count + x; }",
                "count = 1; addtwice(count); return count;",
                3,
            ),
            (
                "fn helper() -> Void { let temp = 7; count = temp; }",
                "let temp = 42; helper(); return count + temp;",
                49,
            ),
            (
                "fn helper() -> Void { return; count = 2; }",
                "count = 1; helper(); return count;",
                1,
            ),
            (
                "var shared: Int = 42;\nfn read() -> Int { return shared; }",
                "let shared = 7; return read();",
                42,
            ),
            (
                "var shared: Int = 42;\nfn read() -> Int { let copy = shared; return copy; }",
                "let shared = 7; return read();",
                42,
            ),
        ] {
            let source = temp_path("inline-argument-effects.in");
            fs::write(&source, format!("var count: Int = 0;\nfn next() -> Int {{ count = count + 1; return count; }}\n{callee}\nfn main() -> Int {{ {main} }}\n")).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            fs::remove_file(source).unwrap();
            assert!(report.success, "{profile:?}: {main}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(expected)),
                "{profile:?}: {main}: {report:?}"
            );
        }
    }
}

#[test]
fn harden_jit_preserves_typed_float_results() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let source = temp_path("harden-float.in");
    fs::write(
        &source,
        "var x: Float = 1.25;\nfn main() -> Float { x = 1.25; return x + 2.5; }\n",
    )
    .unwrap();
    let mut request = default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
    request.profile = crate::emit_profile::EmitProfile::Harden;
    let report = compile_owned(&request);
    fs::remove_file(source).unwrap();
    assert!(report.success, "{report:?}");
    assert_eq!(
        report.eval_result,
        Some(EvalValue::Float(3.75)),
        "{report:?}"
    );
    assert_eq!(report.runtime_level, "inrt-jit");
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn harden_native_preserves_host_target_and_executes_at_runtime() {
    let source = temp_path("harden-native.in");
    let out = temp_path("harden-native");
    fs::write(&source, "fn main() -> Int { return 42; }\n").unwrap();
    let mut request = default_request(
        source.clone(),
        CompileTarget::Native,
        Some("main"),
        Some(out.clone()),
    );
    request.profile = crate::emit_profile::EmitProfile::Harden;
    let report = compile_owned(&request);
    fs::remove_file(source).unwrap();
    assert!(report.success, "{report:?}");
    assert_eq!(report.runtime_level, "inrt-native");
    assert_eq!(&fs::read(&out).unwrap()[..4], &[0xcf, 0xfa, 0xed, 0xfe]);
    let status = std::process::Command::new(&out).status().unwrap();
    fs::remove_file(out).unwrap();
    assert_eq!(status.code(), Some(42));
}

#[test]
fn owned_rust_jit_executes_primitive_entries() {
    if !super::jit::host_supports_jit() {
        return;
    }
    for (source, expected) in [
        ("fn main() -> i64 { return 42; }", EvalValue::Int(42)),
        (
            "fn main() -> f64 { return 1.25 + 2.5; }",
            EvalValue::Float(3.75),
        ),
        ("fn main() -> bool { return true; }", EvalValue::Bool(true)),
        (
            "fn main() -> i64 { let mut sum = 0; for mut item in 1..4 { sum = sum + item; item = 99; } return sum; }",
            EvalValue::Int(6),
        ),
        (
            "struct Point { x: i64 } fn unused(point: Point) -> Point { return point; } fn main() -> i64 { return 42; }",
            EvalValue::Int(42),
        ),
    ] {
        let path = temp_path("rust-jit.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(&path).unwrap();
        assert!(report.success, "{report:?}");
        assert_eq!(
            report.reason_code.as_deref(),
            Some("jit-executed"),
            "{report:?}"
        );
        assert_eq!(report.eval_result, Some(expected));
    }
}

#[test]
fn owned_rust_jit_retains_compile_only_for_uninvocable_entries() {
    if !super::jit::host_supports_jit() {
        return;
    }
    for source in [
        "struct Point { x: i64 } static VALUES: [i64;2]=[20,22]; fn main() -> Point { return Point { x: 42 }; }",
        "struct Point { x: i64 } fn main() -> Point { return Point { x: 42 }; }",
        "fn main(value: i64) -> i64 { return value; }",
        "fn helper() -> i64 { return 42; }",
    ] {
        let path = temp_path("rust-abi.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            None,
            None,
        ));
        fs::remove_file(&path).unwrap();
        assert!(report.success, "{report:?}");
        assert_eq!(report.reason_code.as_deref(), Some("jit-compiled-only"));
        assert_eq!(report.eval_exit_code, None);
        assert_eq!(report.eval_result, None);
    }
}

#[test]
fn owned_rust_integer_inference_executes_backward_unsigned_constraints() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("rust-integer-inference-unsigned.rs");
    fs::write(&path, "fn next(at:usize)->usize{at+1}fn main()->i64{let opening=1;let delimiter=opening+1;let mut at=delimiter;at=next(at);if at==3usize{42}else{7}}")
        .unwrap();
    for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
        let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
        request.profile = profile;
        let report = compile_owned(&request);
        assert!(report.success, "{profile:?}: {report:?}");
        assert!(report.execution_started, "{profile:?}: {report:?}");
        assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{report:?}");
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn owned_rust_integer_inference_keeps_valid_selfhost_compile_only() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("rust-integer-inference-selfhost.rs");
    fs::write(
        &path,
        include_str!("../../tests/fixtures/rust_integer_inference_selfhost.rs"),
    )
    .unwrap();
    for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
        let mut request = default_request(path.clone(), CompileTarget::Jit, None, None);
        request.profile = profile;
        let report = compile_owned(&request);
        assert!(report.success, "{profile:?}: {report:?}");
        assert_eq!(report.reason_code.as_deref(), Some("jit-compiled-only"));
        assert!(
            report.degradations.iter().any(|degradation| {
                degradation.code == "IN3001" && !degradation.reason.is_empty()
            }),
            "{profile:?}: {report:?}"
        );
        assert!(!report.execution_started);
        assert_eq!(report.eval_exit_code, None);
        assert_eq!(report.eval_result, None);
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn owned_rust_compile_only_reports_unsupported_global_data_without_execution() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let path = temp_path("rust-static-ir-only.rs");
    fs::write(&path, "struct Bag { value: i64 } static VALUE: i64=make(); fn make() -> i64 { return 42; } fn main() -> Bag { return Bag { value: 42 }; }").unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        None,
        None,
    ));
    fs::remove_file(&path).unwrap();
    assert!(report.success, "{report:?}");
    assert_eq!(report.reason_code.as_deref(), Some("jit-ir-only"));
    assert_eq!(report.backend_level, "owned-core-ir-only");
    assert_eq!(report.runtime_level, "not-executed");
    assert_eq!(report.eval_result, None);
    assert_eq!(report.eval_exit_code, None);
    assert_eq!(report.artifact_path, None);
    assert!(
        report
            .reason
            .unwrap()
            .contains("unsupported native initializer for global `VALUE`")
    );
    let path = temp_path("rust-static-executable.rs");
    fs::write(
        &path,
        "static VALUE: i64=make(); fn make() -> i64 { return 42; } fn main() -> i64 { return 42; }",
    )
    .unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        None,
        None,
    ));
    fs::remove_file(&path).unwrap();
    assert!(!report.success, "{report:?}");
    assert_eq!(report.eval_result, None);
}

#[test]
fn owned_rust_compile_only_keeps_unsupported_type_contracts_without_executing() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let unsupported = "struct Row;trait Other{type Output;}impl Other for Row{type Output=i64;}trait Factory{type Output;fn make()->Self::Output;}impl Factory for Row{type Output=<Self as Other>::Output;fn make()->Self::Output{42}}fn main()->i64{<Row as Factory>::make()}";
    let invalid = "struct Row{x:i64}impl std::ops::Neg for Row{type Output=Self::Output;fn neg(self)->Self::Output{77}}fn main()->i64{-Row{x:42}}";
    let unused_invalid = format!(
        "{unsupported} struct Bad;trait Broken{{type Output;fn work()->i64;}}impl Broken for Bad{{type Output=Self::Output;fn work()->i64{{let unused:Self::Output;42}}}}"
    );
    let mixed = unused_invalid.replace(
        "fn main()->i64{<Row as Factory>::make()}",
        "fn main()->i64{<Row as Factory>::make()+<Bad as Broken>::work()}",
    );
    for (name, source, entry, expected) in [
        ("unsupported", unsupported, None, true),
        ("explicit-entry", unsupported, Some("main"), false),
        ("invalid", invalid, None, false),
        ("unused-invalid", unused_invalid.as_str(), None, false),
        ("mixed", mixed.as_str(), None, false),
    ] {
        let path = temp_path(&format!("rust-type-proof-ir-only-{name}.rs"));
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            let mut request = default_request(path.clone(), CompileTarget::Jit, entry, None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert_eq!(report.success, expected, "{name} {profile:?}: {report:?}");
            assert!(!report.execution_started, "{report:?}");
            assert_eq!(report.eval_result, None);
            assert_eq!(report.eval_exit_code, None);
            assert_eq!(report.artifact_path, None);
            if expected {
                assert_eq!(report.reason_code.as_deref(), Some("jit-ir-only"));
                assert_eq!(report.backend_level, "owned-core-ir-only");
                assert_eq!(report.runtime_level, "not-executed");
            } else if name == "unused-invalid" {
                assert_eq!(
                    report.reason_code.as_deref(),
                    Some("rust-invalid-associated-type")
                );
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn owned_rust_compile_only_preserves_unsupported_pattern_shadowing() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "fn helper(len:u64)->i64{let Ok(len)=usize::try_from(len)else{return 7;};let end:usize=len;end as i64}fn main()->i64{helper(42u64)}",
        "fn helper(len:u64,align:u64)->i64{let(Ok(align),Ok(len))=(usize::try_from(align.max(1)),usize::try_from(len))else{return 7;};let end:usize=len+align;end as i64}fn main()->i64{helper(41u64,1u64)}",
    ] {
        let path = temp_path("rust-pattern-shadow-ir-only.rs");
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            let mut request = default_request(path.clone(), CompileTarget::Jit, None, None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{source} {profile:?}: {report:?}");
            assert_eq!(report.reason_code.as_deref(), Some("jit-ir-only"));
            assert_eq!(report.backend_level, "owned-core-ir-only");
            assert_eq!(report.runtime_level, "not-executed");
            assert!(!report.execution_started);
            assert_eq!(report.eval_result, None);
            assert_eq!(report.eval_exit_code, None);
            assert_eq!(report.artifact_path, None);
            assert_eq!(report.executable_path, None);
            assert!(report.external_invocations.is_empty());
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn owned_rust_verifies_before_execution_or_emission() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (source, message) in [
        (
            "fn main() -> i64 { return missing_value; }",
            "unresolved identifier",
        ),
        (
            "struct Pair{x:i64,y:i64}struct Other{x:i64,y:i64}type Record=(Pair,i64);fn read()->Record{(Other{x:13,y:7},22)}fn main()->i64{let value=read();value.0.x+value.0.y+value.1}",
            "return type mismatch in `read`",
        ),
    ] {
        let path = temp_path("rust-invalid.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            let out = temp_path("rust-invalid-native");
            let report = compile_owned(&default_request(
                path.clone(),
                target,
                Some("main"),
                Some(out.clone()),
            ));
            assert!(!report.success && !report.execution_started, "{report:?}");
            assert!(
                report
                    .error
                    .as_deref()
                    .is_some_and(|error| error.contains(message)),
                "{report:?}"
            );
            assert_eq!(report.eval_exit_code, None);
            assert!(!out.exists());
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn owned_rust_jit_inclusive_ranges_include_the_endpoint() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (source, expected) in [
        (
            "fn main() -> i64 { let mut sum = 0; for i in 1..=3 { sum = sum + i; } return sum; }",
            6,
        ),
        (
            "fn main() -> i64 { let mut count = 0; for i in 7..=3 { count = count + 1; } return count; }",
            0,
        ),
        (
            "fn main() -> i64 { let mut count = 0; for i in 9223372036854775807..=9223372036854775807 { count = count + 1; } return count; }",
            1,
        ),
        (
            "fn main() -> i64 { let mut count = 0; for i in 9223372036854775806..=9223372036854775807 { count = count + 1; continue; } return count; }",
            2,
        ),
        (
            "fn main() -> i64 { let mut end = 3; let mut sum = 0; for mut i in 1..=end { sum = sum + i; end = 0; i = 99; } return sum; }",
            6,
        ),
        (
            "fn main() -> i64 { let mut count = 0; for i in 1..=2 { for i in 1..=2 { count = count + 1; continue; } } return count; }",
            4,
        ),
    ] {
        let path = temp_path("rust-inclusive.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(&path).unwrap();
        assert!(report.success, "{report:?}");
        assert_eq!(report.reason_code.as_deref(), Some("jit-executed"));
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Int(expected)),
            "{source}"
        );
    }
}

#[test]
fn owned_rust_jit_loop_temporaries_preserve_user_names() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (source, expected) in [
        (
            "fn main() -> i64 { let __for_items_0 = 100; let mut sum = 0; for item in [1, 2, 3] { sum = sum + item; } return __for_items_0 + sum; }",
            106,
        ),
        (
            "fn main() -> i64 { let __for_0 = 100; let __for_end_0 = 200; let mut sum = 0; for item in 1..3 { sum = sum + item; } return __for_0 + __for_end_0 + sum; }",
            303,
        ),
        (
            "fn sum(__for_0: i64) -> i64 { let mut result = 0; for item in 1..=3 { result = result + item; } return __for_0 + result; } fn main() -> i64 { return sum(100); }",
            106,
        ),
        (
            "fn main() -> i64 { let mut sum = 0; for mut __for_0 in 1..=3 { sum = sum + __for_0; __for_0 = 99; } return sum; }",
            6,
        ),
        (
            "fn __for_0() -> i64 { return 100; } fn main() -> i64 { let mut sum = 0; for item in 1..3 { sum = sum + item; } return __for_0() + sum; }",
            103,
        ),
    ] {
        let path = temp_path("rust-loop-names.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(&path).unwrap();
        assert!(report.success, "{report:?}");
        assert_eq!(report.reason_code.as_deref(), Some("jit-executed"));
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Int(expected)),
            "{source}"
        );
    }
}

#[test]
fn owned_rust_jit_complement_preserves_operand_type() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (source, expected) in [
        (
            "fn main() -> bool { let len = true; return !len; }",
            EvalValue::Bool(false),
        ),
        ("fn main() -> i64 { return !1_i64; }", EvalValue::Int(-2)),
        (
            "fn main() -> i64 { let value = 3; return !value; }",
            EvalValue::Int(-4),
        ),
        (
            "fn invert(value: i64) -> i64 { return !value; } fn main() -> i64 { return invert(3); }",
            EvalValue::Int(-4),
        ),
        (
            "fn number(value: i64) -> i64 { if value == 0 { return 1; } else { return 2; } } fn main() -> i64 { return !number(0); }",
            EvalValue::Int(-2),
        ),
        ("fn main() -> i64 { return !(1 + 2); }", EvalValue::Int(-4)),
        ("fn main() -> i64 { return !!1; }", EvalValue::Int(1)),
        (
            "fn main() -> bool { return !true; }",
            EvalValue::Bool(false),
        ),
        (
            "fn invert(value: bool) -> bool { return !value; } fn main() -> bool { return invert(false); }",
            EvalValue::Bool(true),
        ),
        (
            "fn main() -> bool { return !(1 < 2); }",
            EvalValue::Bool(false),
        ),
        (
            "fn main() -> i64 { let values = [1, 2]; return !values[0]; }",
            EvalValue::Int(-2),
        ),
    ] {
        let path = temp_path("rust-complement.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(&path).unwrap();
        assert!(report.success, "{report:?}");
        assert_eq!(report.reason_code.as_deref(), Some("jit-executed"));
        assert_eq!(report.eval_result, Some(expected), "{source}");
    }
}

#[test]
fn owned_rust_jit_complement_refuses_nonintegral_operands() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "fn main() -> f64 { return !1.25; }",
        "fn main() -> String { return !\"text\"; }",
    ] {
        let path = temp_path("rust-invalid-complement.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(&path).unwrap();
        assert!(!report.success, "{report:?}");
        assert!(
            report
                .error
                .as_deref()
                .is_some_and(|error| error.contains("complement operand")),
            "{report:?}"
        );
        assert_eq!(report.eval_result, None);
    }
}

#[test]
fn owned_in_jit_bitwise_complement_handles_negative_operands() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../conformance/types/bitwise-complement.in");
    let report = compile_owned(&default_request(
        path,
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    assert!(report.success, "{report:?}");
    assert_eq!(report.eval_result, Some(EvalValue::Int(42)));
}

#[test]
fn owned_rust_jit_preserves_conditional_returns_and_tail_values() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "fn answer(value: bool) -> i64 { if value { return 41; } return 42; } fn main() -> i64 { return answer(true) + answer(false); }",
        "fn answer(value: bool) -> i64 { if value { return 41; } else { let ignored = 99; } return 42; } fn main() -> i64 { return answer(true) + answer(false); }",
        "fn answer(value: bool) -> i64 { if value { 41 } else { 42 } } fn main() -> i64 { answer(true) + answer(false) }",
        "fn answer(value: bool) -> i64 { return if value { 41 } else { 42 }; } fn main() -> i64 { answer(true) + answer(false) }",
        "fn answer(value: bool) -> i64 { match value { true => 41, false => 42 } } fn main() -> i64 { answer(true) + answer(false) }",
        "fn answer(value: bool) -> i64 { return match value { true => 41, false => 42 }; } fn main() -> i64 { answer(true) + answer(false) }",
    ] {
        let path = temp_path("rust-return-flow.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(&path).unwrap();
        assert!(report.success, "{source}: {report:?}");
        assert_eq!(report.reason_code.as_deref(), Some("jit-executed"));
        assert_eq!(report.eval_result, Some(EvalValue::Int(83)), "{source}");
    }
    for source in [
        "fn main() -> i64 { { 99; } return 42; }",
        "fn main() -> i64 { { let value = 42; value } }",
        "fn main() -> i64 { match true { true => { let ignored = 1; }, false => { let ignored = 2; } }; return 42; }",
        "fn main() -> i64 { if false { return 1; } else if false { return 2; } else { let ignored = 3; } return 42; }",
    ] {
        let path = temp_path("rust-statement-flow.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(&path).unwrap();
        assert!(report.success, "{source}: {report:?}");
        assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{source}");
    }
}

#[test]
fn owned_rust_jit_refuses_missing_values() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "fn main() -> i64 { 42; }",
        "fn answer(value: i64) -> i64 { match value { 1 => 41, 2 => 42 } } fn main() -> i64 { answer(3) }",
    ] {
        let path = temp_path("rust-missing-value.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(&path).unwrap();
        assert!(!report.success, "{source}: {report:?}");
        assert_eq!(report.eval_result, None);
    }
}

#[test]
fn owned_rust_jit_unit_tails_execute_in_the_enclosing_function() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "fn main() { for item in 0..3 { let ignored = item; } }",
        "fn main() { while false { } }",
        "fn main() { loop { break; } }",
        "fn main() { let mut value = 0; value = 1 }",
        "fn main() { let mut value = 0; value += 1 }",
    ] {
        let path = temp_path("rust-unit-tail.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(&path).unwrap();
        assert!(report.success, "{source}: {report:?}");
        assert_eq!(report.reason_code.as_deref(), Some("jit-executed"));
        assert_eq!(report.eval_result, None);
        assert_eq!(report.eval_exit_code, Some(0));
    }
}

#[test]
fn owned_rust_jit_tail_branches_preserve_primitive_result_types() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (source, expected) in [
        (
            "fn answer(value: bool) -> f64 { if value { 1.25 } else { 2.75 } } fn main() -> f64 { answer(true) + answer(false) }",
            EvalValue::Float(4.0),
        ),
        (
            "fn answer(value: bool) -> bool { if value { false } else { true } } fn main() -> bool { answer(false) }",
            EvalValue::Bool(true),
        ),
        (
            "fn answer(value: bool) -> &'static str { if value { \"left\" } else { \"right\" } } fn main() -> &'static str { answer(false) }",
            EvalValue::Str("right".into()),
        ),
    ] {
        let path = temp_path("rust-tail-types.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(&path).unwrap();
        assert!(report.success, "{source}: {report:?}");
        assert_eq!(report.reason_code.as_deref(), Some("jit-executed"));
        assert_eq!(report.eval_result, Some(expected));
    }
}

#[test]
fn owned_rust_jit_match_guards_select_the_first_successful_arm() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "fn main() -> i64 { match true { true if false => 1, _ => 42 } }",
        "fn accepted(value: i64) -> bool { if value == 3 { return true; } else { return false; } } fn main() -> i64 { match 3 { value if value < 0 => 1, value if accepted(value) => value + 39, _ => 2 } }",
        "fn main() -> i64 { let value = 42; match 3 { value if false => 1, _ => value } }",
        "fn main() -> i64 { let __match_value_0 = 40; let __match_done_0 = 2; match 3 { value if value > 0 => __match_value_0 + __match_done_0, _ => 0 } }",
    ] {
        let path = temp_path("rust-match-guards.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(&path).unwrap();
        assert!(report.success, "{source}: {report:?}");
        assert_eq!(report.reason_code.as_deref(), Some("jit-executed"));
        assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{source}");
    }
}

#[test]
fn owned_guarded_matches_share_lowering_across_frontends() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for fixture in ["match-guard-effects.in", "match-guard.icore"] {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../conformance/control-flow")
            .join(fixture);
        let report = compile_owned(&default_request(
            path,
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        assert!(report.success, "{report:?}");
        assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{fixture}");
    }
}

#[test]
fn owned_match_guards_require_boolean_conditions() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (suffix, source) in [
        (
            "rs",
            "fn bad() -> bool { return 1; } fn main() -> i64 { match true { true if bad() => 1, _ => 42 } }",
        ),
        ("rs", "fn main() -> i64 { if 1 { 42 } else { 0 } }"),
        (
            "rs",
            "fn main() -> i64 { match 3 { value if 1 => 1, _ => 42 } }",
        ),
        (
            "in",
            "fn main() -> Int { match 3 { value if 1 { return 1; } _ { return 42; } } }",
        ),
    ] {
        let path = temp_path(&format!("invalid-guard.{suffix}"));
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(path).unwrap();
        assert!(!report.success, "{report:?}");
        assert_eq!(report.eval_result, None);
    }
}

#[test]
fn raw_native_guard_lowering_preserves_effect_order() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let source = include_str!("../../../conformance/control-flow/match-guard-effects.in");
    let module = crate::in_lang_parse::parse_in_source(source).unwrap();
    let request = default_request(
        PathBuf::from("direct-guard.in"),
        CompileTarget::Jit,
        Some("main"),
        None,
    );
    let result = super::jit::compile_jit(&module, "GuardEffects", &request).unwrap();
    assert_eq!(result.eval_result, Some(EvalValue::Int(42)));
}

#[test]
fn owned_rust_user_range_is_not_replaced_by_numeric_iteration() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let path = temp_path("rust-user-range.rs");
    fs::write(&path, "fn range(start: i64, end: i64) -> [i64; 2] { return [10, 20]; } fn main() -> i64 { let mut sum = 0; for item in range(1, 2) { sum = sum + item; } return sum; }").unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    fs::remove_file(path).unwrap();
    assert!(report.success, "{report:?}");
    assert_eq!(report.reason_code.as_deref(), Some("jit-executed"));
    assert_eq!(report.eval_result, Some(EvalValue::Int(30)));
}

#[test]
fn owned_rust_range_syntax_does_not_call_a_user_range_function() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let path = temp_path("rust-range-syntax.rs");
    fs::write(&path, "fn range(start: i64, end: i64) -> i64 { return 99; } fn main() -> i64 { let mut sum = 0; for item in 1..4 { sum = sum + item; } return sum; }").unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    fs::remove_file(path).unwrap();
    assert!(report.success, "{report:?}");
    assert_eq!(report.eval_result, Some(EvalValue::Int(6)));
}

#[test]
fn owned_rust_noninlined_range_call_retains_its_array_abi() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let path = temp_path("rust-range-array-abi.rs");
    fs::write(&path, "fn range(start: i64, end: i64) -> [i64; 2] { if start == 1 { return [10, 20]; } else { return [30, 40]; } } fn main() -> i64 { let mut sum = 0; for item in range(1, 2) { sum = sum + item; } return sum; }").unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    fs::remove_file(path).unwrap();
    assert!(report.success, "{report:?}");
    assert_eq!(report.reason_code.as_deref(), Some("jit-executed"));
    assert!(report.execution_started);
    assert_eq!(report.eval_result, Some(EvalValue::Int(30)));
    assert_eq!(report.eval_exit_code, Some(30));
}

#[test]
#[cfg(target_arch = "x86_64")]
fn raw_x86_user_range_iterator_executes_the_function_result() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let source = "fn range(start: i64, end: i64) -> [i64; 2] { if start == 1 { return [10, 20]; } else { return [30, 40]; } } fn main() -> i64 { let mut sum = 0; for item in range(1, 2) { sum = sum + item; } return sum; }";
    let module = crate::compiler::rust_front::parse_rust_source(source).unwrap();
    let request = default_request(
        PathBuf::from("direct-range.in"),
        CompileTarget::Jit,
        Some("main"),
        None,
    );
    let result = super::jit::compile_jit(&module, "RangeCall", &request).unwrap();
    assert_eq!(result.eval_result, Some(EvalValue::Int(30)));
}

#[test]
fn owned_rust_open_ranges_iterate_from_their_start() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (source, expected) in [
        (
            "fn main() -> i64 { for item in 1.. { return item; } return 2; }",
            1,
        ),
        (
            "fn main() -> i64 { let mut sum = 0; for mut item in 1.. { sum = sum + item; if item == 3 { break; } item = 99; } return sum; }",
            6,
        ),
        (
            "fn main() -> i64 { let mut sum = 0; for item in 1.. { if item < 3 { continue; } sum = sum + item; if item == 4 { break; } } return sum; }",
            7,
        ),
        (
            "fn main() -> i64 { let mut count = 0; for item in 9223372036854775807.. { count = count + 1; if count == 2 { return item; } } return 0; }",
            i64::MIN,
        ),
    ] {
        let path = temp_path("rust-open-range.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(&path).unwrap();
        assert!(report.success, "{source}: {report:?}");
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Int(expected)),
            "{source}"
        );
    }
}

#[test]
fn owned_in_open_ranges_evaluate_the_start_once() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../conformance/control-flow/range-open-effects.in");
    let report = compile_owned(&default_request(
        path,
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    assert!(report.success, "{report:?}");
    assert_eq!(report.eval_result, Some(EvalValue::Int(8)));
}

#[test]
fn owned_range_iterators_do_not_invent_missing_bounds() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (suffix, source) in [
        (
            "rs",
            "fn main() -> i64 { for item in ..3 { return item; } return 42; }",
        ),
        (
            "rs",
            "fn main() -> i64 { for item in ..=3 { return item; } return 42; }",
        ),
        (
            "rs",
            "fn main() -> i64 { for item in .. { return item; } return 42; }",
        ),
        (
            "in",
            "fn main() -> Int { for item in ..3 { return item; } return 42; }",
        ),
        (
            "in",
            "fn main() -> Int { for item in 1..= { return item; } return 42; }",
        ),
    ] {
        let path = temp_path(&format!("invalid-range.{suffix}"));
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(&path).unwrap();
        assert!(!report.success, "{source}: {report:?}");
        assert_eq!(report.eval_result, None);
    }
}

#[test]
fn owned_rust_array_repeats_preserve_count() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (source, expected) in [
        (
            "fn main() -> i64 { let mut sum = 0; for value in [7; 3] { sum = sum + value; } return sum; }",
            21,
        ),
        (
            "fn main() -> i64 { let values = [7; 3]; let mut sum = 0; for value in values { sum = sum + value; } return sum; }",
            21,
        ),
        (
            "fn main() -> i64 { let mut sum = 0; for value in [7; 0] { sum = sum + value; } return sum; }",
            0,
        ),
        (
            "const COUNT: usize = 1 + 2; fn main() -> i64 { let mut sum = 0; for value in [7; COUNT] { sum = sum + value; } return sum; }",
            21,
        ),
        (
            "fn main() -> i64 { let mut sum = 0; for value in [true; 3] { if value { sum = sum + 1; } } return sum; }",
            3,
        ),
        ("const N: i64 = 42; fn main() -> i64 { N }", 42),
        (
            "fn main() -> i64 { let __array_repeat_0 = 100; let mut sum = 0; for value in [7; 3] { sum = sum + value; } return sum + __array_repeat_0; }",
            121,
        ),
        (
            "fn main() -> i64 { let mut sum = 0; for value in [\"x\"; 3] { if value == \"x\" { sum = sum + 1; } } return sum; }",
            3,
        ),
        (
            "const COUNT: usize = 3; fn main() -> i64 { let mut sum = 0; for value in [7; COUNT] { sum = sum + value; } let COUNT = 0; return sum + COUNT; }",
            21,
        ),
        (
            "struct Row{value:i64}fn choose<T>(a:T,b:T)->T{a}fn step()->i64{2}fn read(row:Row)->i64{match row{Row{value}=>{return choose(value,[step();1][0]);}}}fn main()->i64{read(Row{value:42})}",
            42,
        ),
        (
            "struct Data{value:i64}struct Row{data:Data}fn choose<T>(data:&Data,unused:T)->i64{data.value}fn step()->i64{2}fn read(row:&Row)->i64{match row{Row{data}=>{return choose(data,[step();1][0]);}}}fn main()->i64{read(&Row{data:Data{value:42}})}",
            42,
        ),
    ] {
        let path = temp_path("rust-array-repeat.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(&path).unwrap();
        assert!(report.success, "{source}: {report:?}");
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Int(expected)),
            "{source}"
        );
    }
}

#[test]
fn owned_array_repeats_preserve_effect_order() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (source, expected) in [
        (
            "var calls: Int = 0; fn step() -> Int { calls += 1; return calls; } fn main() -> Int { var sum: Int = 0; for value in array-repeat(step(), 3) { sum += value; } return sum + calls * 10; }",
            13,
        ),
        (
            "var calls: Int = 0; fn step() -> Int { calls += 1; return calls; } fn main() -> Int { var sum: Int = 0; for value in array-repeat(step(), 0) { sum += value; } return calls; }",
            1,
        ),
        (
            "var calls: Int = 0; fn step() -> Int { calls += 1; return calls; } fn main() -> Int { if false && array-len(array-repeat(step(), 3)) > 0 { return 99; } return calls; }",
            0,
        ),
        (
            "var calls: Int = 0; fn step() -> Int { calls += 1; return calls; } fn main() -> Int { while array-repeat(step(), 1)[0] < 3 { continue; } return calls; }",
            3,
        ),
        (
            "var calls: Int = 0; fn step() -> Int { calls += 1; return calls; } fn combine(a: Int, b: Int, c: Int) -> Int { return a + b * 10 + c * 100; } fn main() -> Int { return combine(step(), array-len(array-repeat(step(), 3)), step()) + calls * 1000; }",
            3331,
        ),
        (
            "var calls: Int = 0; fn step() -> Int { calls += 1; throw 5; } fn main() -> Int { try { let values: [Int] = array-repeat(step(), 0); return 9; } catch e { return calls + 41; } }",
            42,
        ),
        (
            "fn main() -> Int { var count: Int = 0; for item in [\"..\", \"x\"] { count += 1; } return count; }",
            2,
        ),
        (
            "var calls: Int = 0; fn index() -> Int { calls += 1; return 0; } fn value() -> Int { calls += 1; return calls; } fn main() -> Int { let values: [Int] = [0]; index-assign-value-first(values, index(), value()); return values[0] * 10 + calls; }",
            12,
        ),
        (
            "var calls: Int = 0; fn index() -> Int { calls += 1; return 0; } fn value() -> Int { throw 5; } fn main() -> Int { let values: [Int] = [0]; try { index-assign-value-first(values, index(), value()); return 9; } catch e { return calls + 42; } }",
            42,
        ),
    ] {
        let path = temp_path("array-repeat-effects.in");
        fs::write(
            &path,
            source.replace("; fn", ";\nfn").replace("} fn", "}\nfn"),
        )
        .unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(&path).unwrap();
        assert!(report.success, "{source}: {report:?}");
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Int(expected)),
            "{source}"
        );
    }
}

#[test]
fn owned_array_repeat_counts_require_supported_constants() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "fn main() -> i64 { let count = 3; let mut sum = 0; for value in [7; count] { sum = sum + value; } return sum; }",
        "const COUNT: usize = 3; fn main() -> i64 { let COUNT = 1; let mut sum = 0; for value in [7; COUNT] { sum = sum + value; } return sum; }",
        "fn main() -> i64 { let mut sum = 0; for value in [7; -1] { sum = sum + value; } return sum; }",
        "fn main() -> i64 { let mut sum = 0; for value in [7; 4097] { sum = sum + value; } return sum; }",
    ] {
        let path = temp_path("unsupported-repeat-count.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(&path).unwrap();
        assert!(!report.success, "{source}: {report:?}");
        assert_eq!(report.eval_result, None);
    }
}

#[test]
fn owned_class_array_repeats_use_field_types() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../conformance/classes/class-array-repeat.in");
    let report = compile_owned(&default_request(
        path,
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    assert!(report.success, "{report:?}");
    assert_eq!(report.eval_result, Some(EvalValue::Int(42)));
}

#[test]
fn owned_scalar_struct_parameters_preserve_layout_and_stack_arguments() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "struct Pair {\n Int a\n Int b\n}\nfn score(pair: Pair, z: Int) -> Int { var sum: Int = 0; for i in 0..2 { sum += pair.a + pair.b; } return sum + z; }\nfn main() -> Int { let pair = Pair { a: 3, b: 4 }; return score(pair, 28); }",
        "struct Pair {\n Int a\n Int b\n}\nfn score(pair: Pair, z: Int) -> Int { var sum: Int = 0; for i in 0..2 { sum += pair.a + pair.b; } return sum + z; }\nfn main() -> Int { return score(Pair { a: 3, b: 4 }, 28); }",
        "struct Pair {\n Int a\n Int b\n}\nfn score(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, pair: Pair) -> Int { var sum: Int = 0; for i in 0..1 { sum += a + b + c + d + e + f + pair.a + pair.b; } return sum; }\nfn main() -> Int { let pair = Pair { a: 10, b: 11 }; return score(1, 2, 3, 4, 5, 6, pair); }",
    ] {
        let path = temp_path("scalar-struct-arguments.in");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(&path).unwrap();
        assert!(report.success, "{source}: {report:?}");
        assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{source}");
    }
}

#[test]
fn owned_rust_compile_time_constants_copy_values_at_use() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (source, expected) in [
        (
            r#"fn decode(x: i64) -> i64 { x + 1 }
               struct Shape { decoder: Option<fn(i64) -> i64> }
               const SHAPE: Shape = Shape { decoder: Some(decode) };
               fn main() -> i64 {
                   match SHAPE.decoder { Some(f) => f(41), _ => 9 }
               }"#,
            EvalValue::Int(42),
        ),
        (
            "const TEXT: &str = \"constant\"; fn main() -> &str { TEXT }",
            EvalValue::Str("constant".into()),
        ),
        (
            "const VALUES: [i64; 2] = [7, 14]; fn main() -> i64 { let mut first = VALUES; first[0] = 100; let second = VALUES; first[1] + second[0] + second[1] + 7 }",
            EvalValue::Int(42),
        ),
        (
            "mod first { pub const COUNT: usize = 3; pub fn calc() -> i64 { let mut sum = 0; for value in [7; COUNT] { sum = sum + value; } return sum; } } mod second { pub const COUNT: usize = 2; pub fn calc() -> i64 { let mut sum = 0; for value in [7; COUNT] { sum = sum + value; } return sum; } } fn main() -> i64 { first::calc() + second::calc() + 7 }",
            EvalValue::Int(42),
        ),
    ] {
        let path = temp_path("compile-time-constants.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(&path).unwrap();
        assert!(report.success, "{source}: {report:?}");
        assert_eq!(report.eval_result, Some(expected), "{source}");
    }
}

#[test]
fn rust_tuple_source_types_do_not_depend_on_other_float_functions() {
    check_rust_execution_cases(&[
        (
            true,
            r#"fn score(t:&str)->f64{
                   match t.split_once(':'){
                       Some(p)=>if p.0=="π" && p.1=="x"{32.5}else{0.0},
                       None=>9.5
                   }
               }
               fn main()->i64{(score("π:x") + score("π")) as i64}"#,
        ),
        (
            true,
            "fn pair()->(u8,i32){(40u8,2)} fn main()->i64{let p=pair();p.0 as i64+p.1 as i64}",
        ),
        (
            false,
            "fn pair()->(u8,i32){(40u8,2u32)} fn main()->i64{let p=pair();p.0 as i64+p.1 as i64}",
        ),
        (
            false,
            "fn pair()->(f32,i32){(40.0,2u32)} fn main()->i64{let p=pair();p.0 as i64+p.1 as i64}",
        ),
    ]);
}

#[test]
fn rust_text_constants_keep_their_borrow_in_branch_values() {
    check_rust_execution_cases(&[
        (
            true,
            r#"const LEFT: &str = "left";
               const RIGHT: &str = "right";
               fn pick(key: &str) -> Option<&'static str> {
                   Some(match key { "a" => LEFT, "b" => RIGHT, _ => return None })
               }
               fn main() -> i64 {
                   let Some(a) = pick("a") else { return 1; };
                   let Some(b) = pick("b") else { return 2; };
                   if a == "left" && b == "right" && pick("c").is_none() { 42 } else { 3 }
               }"#,
        ),
        (
            true,
            r#"const CODE: &str = "native";
               const ALIAS: &str = CODE;
               struct Row { code: &'static str }
               fn row(ready: bool) -> Row { Row { code: if ready { ALIAS } else { "other" } } }
               fn main() -> i64 {
                   if row(true).code == "native" && row(false).code == "other" { 42 } else { 4 }
               }"#,
        ),
        (
            false,
            r#"const LABEL: &str = "label";
               fn pick(key: &str, s: String) -> Option<&'static str> {
                   Some(match key { "a" => LABEL, "b" => s, _ => return None })
               }
               fn main() -> i64 { if pick("b", "owned".to_string()).is_some() { 42 } else { 5 } }"#,
        ),
        (
            false,
            r#"const CODE: &str = "native";
               struct Row { code: &'static str }
               fn row(ready: bool, s: String) -> Row { Row { code: if ready { CODE } else { s } } }
               fn main() -> i64 { if row(false, "owned".to_string()).code == "owned" { 42 } else { 6 } }"#,
        ),
        (
            false,
            r#"const LABEL: &str = "label";
               fn main() -> i64 { let owned: String = LABEL; owned.len() as i64 + 37 }"#,
        ),
    ]);
}

#[test]
fn owned_large_repeat_respects_native_frame_limits() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let path = temp_path("large-repeat.rs");
    fs::write(&path, "fn main() -> i64 { let mut sum = 0; for value in [7; 600] { sum = sum + value; } return sum; }").unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    fs::remove_file(path).unwrap();
    if cfg!(target_arch = "aarch64") {
        assert!(!report.success, "{report:?}");
        assert!(
            report
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("stack frame")),
            "{report:?}"
        );
        assert_eq!(report.eval_result, None);
    } else {
        assert!(report.success, "{report:?}");
        assert_eq!(report.eval_result, Some(EvalValue::Int(4200)));
    }
}

#[test]
fn owned_rust_indexed_compound_assignments_store_results() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (op, initial, rhs, expected) in [
        ("+", 7, 21, 28),
        ("-", 7, 2, 5),
        ("*", 7, 3, 21),
        ("/", 21, 3, 7),
        ("%", 21, 4, 1),
        ("&", 7, 3, 3),
        ("|", 4, 3, 7),
        ("^", 7, 3, 4),
        ("<<", 3, 2, 12),
        (">>", 12, 2, 3),
    ] {
        let path = temp_path("indexed-compound-store.rs");
        let source = format!(
            "fn main() -> i64 {{ let mut values = [{initial}, 14]; values[0] {op}= {rhs}; values[0] + values[1] }}"
        );
        fs::write(&path, &source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(path).unwrap();
        assert!(report.success, "{source}: {report:?}");
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Int(expected + 14)),
            "{source}"
        );
    }
}

#[test]
fn owned_indexed_compound_stores_preserve_value_first_effects() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (source, expected) in [
        (
            "var calls: Int = 0;\nfn index() -> Int { calls += 1; return 0; }\nfn value() -> Int { calls += 1; return calls; }\nfn main() -> Int { let values: [Int] = [10]; index-modify-value-first(values, index(), value(), \"+\"); return values[0] * 10 + calls; }",
            112,
        ),
        (
            "var calls: Int = 0;\nfn index() -> Int { calls += 1; return 0; }\nfn value() -> Int { throw 5; }\nfn main() -> Int { let values: [Int] = [10]; try { index-modify-value-first(values, index(), value(), \"+\"); return 9; } catch e { return calls + 42; } }",
            42,
        ),
        (
            "fn value(values: [Int]) -> Int { values[0] = 100; return 1; }\nfn main() -> Int { let values: [Int] = [10]; index-modify-value-first(values, 0, value(values), \"+\"); return values[0]; }",
            101,
        ),
        (
            "fn main() -> Int { let values: [Int] = [0, 0, 0]; values[1 + 1] = 7; return values[2]; }",
            7,
        ),
        (
            "fn write(values: [Int]) -> Int { values[1] = 99; return 7; }\nfn main() -> Int { let values: [Int] = [10]; return write(values) + values[0]; }",
            11,
        ),
    ] {
        let path = temp_path("compound-store-effects.in");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(path).unwrap();
        assert!(report.success, "{source}: {report:?}");
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Int(expected)),
            "{source}"
        );
    }
}

#[test]
fn owned_rust_float_indexed_compound_assignment() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let path = temp_path("float-indexed-compound.rs");
    fs::write(
        &path,
        "fn main() -> f64 { let mut values = [1.5]; values[0] += 2.0; values[0] }",
    )
    .unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    fs::remove_file(path).unwrap();
    assert!(report.success, "{report:?}");
    assert_eq!(report.eval_result, Some(EvalValue::Float(3.5)));
}

#[test]
fn owned_rust_field_compound_assignments_update_original_storage() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (op, initial, rhs, expected) in [
        ("+", 21, 21, 42),
        ("-", 21, 7, 14),
        ("*", 7, 3, 21),
        ("/", 21, 3, 7),
        ("%", 21, 4, 1),
        ("&", 7, 3, 3),
        ("|", 4, 3, 7),
        ("^", 7, 3, 4),
        ("<<", 3, 2, 12),
        (">>", 12, 2, 3),
    ] {
        let path = temp_path("field-compound.rs");
        let source = format!(
            "struct Counter {{ value: i64 }} fn main() -> i64 {{ let mut counter = Counter {{ value: {initial} }}; counter.value {op}= {rhs}; counter.value }}"
        );
        fs::write(&path, &source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(path).unwrap();
        assert!(report.success, "{source}: {report:?}");
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Int(expected)),
            "{source}"
        );
    }
}

#[test]
fn owned_field_compounds_read_after_rhs_effects() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let path = temp_path("field-compound-effects.in");
    fs::write(&path, "struct Counter {\n Int value\n}\nvar counter: Counter = 0;\nfn value() -> Int { counter.value = 100; return 1; }\nfn main() -> Int { counter.value = 21; field-modify-value-first(counter, \"value\", value(), \"+\"); return counter.value; }").unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    fs::remove_file(path).unwrap();
    assert!(report.success, "{report:?}");
    assert_eq!(report.eval_result, Some(EvalValue::Int(101)));
}

#[test]
fn owned_rust_float_field_compound_assignment() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let path = temp_path("float-field-compound.rs");
    fs::write(&path, "struct Counter { value: f64 } fn main() -> f64 { let mut counter = Counter { value: 1.5 }; counter.value += 2.0; counter.value }").unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    fs::remove_file(path).unwrap();
    assert!(report.success, "{report:?}");
    assert_eq!(report.eval_result, Some(EvalValue::Float(3.5)));
}

#[test]
fn owned_field_compound_throw_preserves_original_field() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let path = temp_path("field-compound-throw.in");
    fs::write(&path, "struct Counter {\n Int value\n}\nvar counter: Counter = 0;\nfn value() -> Int { throw 5; }\nfn main() -> Int { counter.value = 21; try { field-modify-value-first(counter, \"value\", value(), \"+\"); return 9; } catch e { return counter.value + 21; } }").unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    fs::remove_file(path).unwrap();
    assert!(report.success, "{report:?}");
    assert_eq!(report.eval_result, Some(EvalValue::Int(42)));
}

#[test]
fn owned_rust_boolean_bitwise_operations_preserve_boolean_results() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (source, expected) in [
        ("fn main() -> bool { true & false }", false),
        ("fn main() -> bool { true | false }", true),
        ("fn main() -> bool { true ^ true }", false),
        (
            "fn combine(a: bool, b: bool) -> bool { for i in 0..1 { if i == 0 { return a ^ b; } } return false; } fn main() -> bool { combine(true, false) }",
            true,
        ),
        (
            "fn combine(a: bool) -> bool { for i in 0..1 { if i == 0 { return a ^ a; } } return true; } fn main() -> bool { combine(true) }",
            false,
        ),
        (
            "fn main() -> bool { let mut values = [true]; values[0] &= false; values[0] }",
            false,
        ),
        (
            "struct Flag { value: bool } fn main() -> bool { let mut flag = Flag { value: false }; flag.value |= true; flag.value }",
            true,
        ),
    ] {
        let path = temp_path("bool-bitwise.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(path).unwrap();
        assert!(report.success, "{source}: {report:?}");
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Bool(expected)),
            "{source}"
        );
    }
}

#[test]
fn owned_boolean_bitwise_operators_evaluate_both_operands() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (op, left, right, negate) in [
        ("&", "false", "true", "!"),
        ("|", "true", "false", ""),
        ("^", "true", "false", ""),
    ] {
        let source = format!(
            "var calls: Int = 0;\nfn left() -> Bool {{ calls = calls * 10 + 1; return {left}; }}\nfn right() -> Bool {{ calls = calls * 10 + 2; return {right}; }}\nfn main() -> Int {{ let result: Bool = left() {op} right(); if {negate}result {{ return calls + 30; }} return 99; }}"
        );
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let path = temp_path("bool-bitwise-effects.in");
            fs::write(&path, &source).unwrap();
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            fs::remove_file(path).unwrap();
            assert!(report.success, "{source}: {profile:?}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{source}: {profile:?}"
            );
        }
    }
}

#[test]
fn owned_bitwise_operands_do_not_mix_boolean_float_and_integer_types() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "fn main() -> bool { true & 1 }",
        "fn main() -> i64 { 1 | false }",
        "fn main() -> i64 { 1.5 ^ 2.0 }",
        "fn main() -> i64 { true << false }",
    ] {
        let path = temp_path("invalid-bitwise.rs");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(path).unwrap();
        assert!(!report.success, "{source}: {report:?}");
        assert_eq!(report.eval_result, None);
    }
    for (source, expected) in [
        ("int main() { return true & false; }", 0),
        ("int main() { return true | 4; }", 5),
        ("int main() { return true << 2; }", 4),
        (
            "int combine(bool left, bool right) { return left | right; } int main() { return combine(true, false); }",
            1,
        ),
    ] {
        let path = temp_path("cpp-bool-bitwise.cpp");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(path).unwrap();
        assert!(report.success, "{source}: {report:?}");
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Int(expected)),
            "{source}"
        );
    }
}

#[test]
fn owned_c_for_loops_preserve_updates_and_control_flow() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for extension in ["c", "cpp"] {
        for (source, expected) in [
            (
                "int main() { for (int i = 0; i < 1; i++) { return 42; } return 0; }",
                42,
            ),
            (
                "int main() { int sum = 0; for (int i = 0; i < 5; ++i) { if (i == 2) continue; sum = sum + i; } return sum; }",
                8,
            ),
            (
                "int main() { int sum = 0; for (int i = 0; i < 7; i += 2) { sum += i; } return sum; }",
                12,
            ),
            (
                "int main() { int i = 42; for (int i = 0; i < 3; i++) {} return i; }",
                42,
            ),
            (
                "int main() { int sum = 0; for (int i = 4; i > 0; i--) { if (i == 2) break; sum = sum + i; } return sum; }",
                7,
            ),
            (
                "int main() { int i = 0; for (;;) { i = i + 1; if (i == 42) return i; } }",
                42,
            ),
            (
                "int main() { int sum = 0; for (int i = 0; i < 3; i = i + 1) { int j = 0; while (j < 2) { j = j + 1; continue; } sum = sum + i; } return sum; }",
                3,
            ),
            (
                "int main() { int i = 0; for (i = 2; i < 4; i++) i = i + 1; return i; }",
                4,
            ),
            (
                "int combine(bool left, bool right) { for (int i = 0; i < 1; i++) { return left | right; } return 0; } int main() { return combine(true, false); }",
                1,
            ),
        ] {
            let path = temp_path(&format!("c-for.{extension}"));
            fs::write(&path, source).unwrap();
            let report = compile_owned(&default_request(
                path.clone(),
                CompileTarget::Jit,
                Some("main"),
                None,
            ));
            fs::remove_file(path).unwrap();
            assert!(report.success, "{extension}: {source}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(expected)),
                "{extension}: {source}"
            );
        }
    }
}

#[test]
fn owned_c_unsupported_loop_parts_are_refused_instead_of_dropped() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for extension in ["c", "cpp"] {
        for source in [
            "int main() { for (int i = 0; i < 1; i++) { switch (i) { case 0: return 42; } } return 0; }",
            "int main() { int values[1]; for (int i = 0; i < 1; values[i]++) { return 42; } return 0; }",
        ] {
            let path = temp_path(&format!("unsupported-c-for.{extension}"));
            fs::write(&path, source).unwrap();
            let report = compile_owned(&default_request(
                path.clone(),
                CompileTarget::Jit,
                Some("main"),
                None,
            ));
            fs::remove_file(path).unwrap();
            assert!(!report.success, "{extension}: {source}: {report:?}");
            assert_eq!(report.eval_result, None);
        }
    }
}

#[test]
fn owned_c_global_storage_is_shared_and_zero_initialized() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for extension in ["c", "cpp"] {
        for source in [
            "int value = 20; int helper() { value = 40; return 2; } int main() { helper(); return value + 2; }",
            "extern int value = 42; int main() { return value; }",
            "int /* const */ value = 41; int main() { value++; return value; }",
            "int value; int main() { return value + 42; }",
            "int first = 20, second = 22; int main() { return first + second; }",
            "static int value = 21; int helper() { value = value * 2; return value; } int main() { helper(); return value; }",
            "const int value = 42; int main() { return value; }",
            "int value = 42; int main() { { int value = 0; value++; } return value; }",
        ] {
            let path = temp_path(&format!("c-global.{extension}"));
            fs::write(&path, source).unwrap();
            let report = compile_owned(&default_request(
                path.clone(),
                CompileTarget::Jit,
                Some("main"),
                None,
            ));
            fs::remove_file(path).unwrap();
            assert!(report.success, "{extension}: {source}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{extension}: {source}"
            );
        }
    }
}

#[test]
fn owned_c_global_definitions_preserve_refusal_boundaries() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for extension in ["c", "cpp"] {
        for source in [
            "const int value = 42; int main() { value = 0; return value; }",
            "extern int value; int main() { return value; }",
            "int helper() { return 42; } int value = helper(); int main() { return value; }",
            "int values[2]; int main() { return 42; }",
        ] {
            let path = temp_path(&format!("unsupported-c-global.{extension}"));
            fs::write(&path, source).unwrap();
            let report = compile_owned(&default_request(
                path.clone(),
                CompileTarget::Jit,
                Some("main"),
                None,
            ));
            fs::remove_file(path).unwrap();
            assert!(!report.success, "{extension}: {source}: {report:?}");
            assert_eq!(report.eval_result, None);
        }
    }
}

#[test]
fn owned_cpp_compound_assignment_reads_target_after_rhs_once() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (op, expected) in [
        ("+", 43),
        ("-", 37),
        ("*", 120),
        ("/", 13),
        ("%", 1),
        ("&", 0),
        ("|", 43),
        ("^", 43),
        ("<<", 320),
        (">>", 5),
    ] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = format!(
                "int value = 21; int calls = 0; int helper() {{ calls++; value = 40; return 3; }} int main() {{ value {op}= helper(); return value + calls * 1000; }}"
            );
            let path = temp_path("cpp-compound-order.cpp");
            fs::write(&path, &source).unwrap();
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            fs::remove_file(path).unwrap();
            assert!(report.success, "{source}: {profile:?}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(expected + 1000)),
                "{source}: {profile:?}"
            );
        }
    }
    for (source, expected) in [
        (
            "int value = 20; int helper() { value = 40; return 2; } int main() { value += helper(); return value; }",
            42,
        ),
        (
            "int value = 40; int main() { int result = 0; { int value = 20; value += 2; result = value; } return result + value; }",
            62,
        ),
        (
            "int __array_repeat_0 = 40; int main() { int value = 20; value += 2; return value + __array_repeat_0; }",
            62,
        ),
        (
            "int step = 0; int calls = 0; int helper() { calls++; step = 2; return 2; } int main() { for (; step < 4; step += helper()) {} return step + calls * 1000; }",
            1004,
        ),
    ] {
        let path = temp_path("cpp-compound-place.cpp");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(path).unwrap();
        assert!(report.success, "{source}: {report:?}");
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Int(expected)),
            "{source}"
        );
    }
}

#[test]
fn owned_c_integer_literal_radices_reach_native_unchanged() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for extension in ["c", "cpp"] {
        for literal in [
            "0x2A",
            "0X2a",
            "052",
            "0b101010",
            "42ULL",
            "0x2Aul",
            "0xFF - 0xD5",
        ] {
            let path = temp_path(&format!("c-radix.{extension}"));
            fs::write(
                &path,
                format!("int value = {literal}; int main() {{ return value; }}"),
            )
            .unwrap();
            let report = compile_owned(&default_request(
                path.clone(),
                CompileTarget::Jit,
                Some("main"),
                None,
            ));
            fs::remove_file(path).unwrap();
            assert!(report.success, "{extension}: {literal}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{extension}: {literal}"
            );
        }
    }
    for literal in ["4'2", "0'52", "0x2'A", "0b10'1010"] {
        let path = temp_path("cpp-separated-int.cpp");
        fs::write(&path, format!("int main() {{ return {literal}; }}")).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(path).unwrap();
        assert!(report.success, "{literal}: {report:?}");
        assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{literal}");
    }
}

#[test]
fn owned_c_local_declarators_preserve_order_dependencies_and_scope() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for extension in ["c", "cpp"] {
        for source in [
            "int value = 0; int helper() { value = 42; return 1; } int main() { int first = 0, ignored = helper(); return value; }",
            "int calls = 0; int first() { calls = calls * 10 + 1; return 0; } int second() { calls = calls * 10 + 2; return 0; } int main() { int a = first(), b = second(); return calls + 30; }",
            "int main() { int first = 20, second = first + 2; return first + second; }",
            "int value = 99; int main() { int value = 20, second = value + 2; return value + second; }",
            "int main() { for (int i = 0, j = 40; i < 2; i++) { if (i == 1) return j + i + 1; } return 0; }",
            "int main() { int i = 42; for (int i = 0, j = 0; i < 1; i++) { j++; } return i; }",
            "int calls = 0; int first() { calls = calls * 10 + 1; return 0; } int second() { calls = calls * 10 + 2; return 0; } int main() { for (int a = first(), b = second(); a < 1; a++) { return calls + 30; } return 0; }",
        ] {
            for profile in [
                crate::emit_profile::EmitProfile::Default,
                crate::emit_profile::EmitProfile::Lean,
                crate::emit_profile::EmitProfile::Harden,
            ] {
                let path = temp_path(&format!("c-local-declarators.{extension}"));
                fs::write(&path, source).unwrap();
                let mut request =
                    default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
                request.profile = profile;
                let report = compile_owned(&request);
                fs::remove_file(path).unwrap();
                assert!(
                    report.success,
                    "{extension}: {profile:?}: {source}: {report:?}"
                );
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(42)),
                    "{extension}: {profile:?}: {source}"
                );
            }
        }
    }
}

#[test]
fn owned_c_unsupported_later_declarators_are_not_discarded() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for extension in ["c", "cpp"] {
        for source in [
            "int main() { int first = 42, *pointer = 0; return first; }",
            "int main() { int first = 42, second; return first; }",
            "int main() { int first = 42, values[2] = {1, 2}; return first; }",
        ] {
            let path = temp_path(&format!("unsupported-c-local-declarators.{extension}"));
            fs::write(&path, source).unwrap();
            let report = compile_owned(&default_request(
                path.clone(),
                CompileTarget::Jit,
                Some("main"),
                None,
            ));
            fs::remove_file(path).unwrap();
            assert!(!report.success, "{extension}: {source}: {report:?}");
            assert_eq!(report.eval_result, None);
        }
    }
}

#[test]
fn owned_c_numeric_boolean_conversions_preserve_control_flow_and_effects() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for extension in ["c", "cpp"] {
        for source in [
            "int main() { if (42) return 42; return 0; }",
            "int main() { if (0) return 0; return 42; }",
            "int main() { int count = 2, sum = 0; while (count) { count--; sum += 21; } return sum; }",
            "int main() { int sum = 0; for (int i = 2; i; i--) { sum += 21; } return sum; }",
            "int main() { int result = !0; result = result && 7; return result * 42; }",
            "int main() { return (!0) * 42; }",
            "int main() { return (7 && 9) * 42; }",
            "bool *identity(bool *value) { return value; } int main() { if (identity(0)) return 0; return 42; }",
            "int main() { bool value = 2; return value * 42; }",
            "bool value = 2; int main() { value = 7; return value * 42; }",
            "int convert(bool value) { return value; } int main() { return convert(7) * 42; }",
            "bool convert(int value) { return value; } int main() { return convert(7) * 42; }",
            "double value; int main() { if (value) return 0; return 42; }",
            "double value; int main() { bool result = value; if (!result) return 42; return 0; }",
            "int calls = 0; int left() { calls = calls * 10 + 1; return 0; } int right() { calls = calls * 10 + 2; return 7; } int main() { if (left() && right()) return 0; return calls + 41; }",
            "int calls = 0; int left() { calls = calls * 10 + 1; return 7; } int right() { calls = calls * 10 + 2; return 9; } int main() { if (left() || right()) return calls + 41; return 0; }",
            "int calls = 0; int left() { calls = calls * 10 + 1; return 7; } int right() { calls = calls * 10 + 2; return 9; } int main() { if (left() && right()) return calls + 30; return 0; }",
            "int calls = 0; int left() { calls = calls * 10 + 1; return 0; } int right() { calls = calls * 10 + 2; return 9; } int main() { if (left() || right()) return calls + 30; return 0; }",
        ] {
            for profile in [
                crate::emit_profile::EmitProfile::Default,
                crate::emit_profile::EmitProfile::Lean,
                crate::emit_profile::EmitProfile::Harden,
            ] {
                let path = temp_path(&format!("c-numeric-bool.{extension}"));
                fs::write(&path, source).unwrap();
                let mut request =
                    default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
                request.profile = profile;
                let report = compile_owned(&request);
                fs::remove_file(path).unwrap();
                assert!(
                    report.success,
                    "{extension}: {profile:?}: {source}: {report:?}"
                );
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(42)),
                    "{extension}: {profile:?}: {source}"
                );
            }
        }
    }
}

#[test]
fn owned_non_c_frontends_keep_strict_boolean_operands() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (extension, source) in [
        ("rs", "fn main() -> i64 { if 42 { return 42; } return 0; }"),
        (
            "rs",
            "fn main() -> i64 { if 1 && 2 { return 42; } return 0; }",
        ),
        ("in", "fn main() -> Int { if 42 { return 42; } return 0; }"),
        (
            "in",
            "fn main() -> Int { let value: Bool = 2; if value { return 42; } return 0; }",
        ),
    ] {
        let path = temp_path(&format!("strict-bool.{extension}"));
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(path).unwrap();
        assert!(!report.success, "{extension}: {source}: {report:?}");
        assert_eq!(report.eval_result, None);
    }
}

#[test]
fn raw_c_floating_conditions_preserve_zero_and_nan_truth_values() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (value, expected) in [
        (0.0, 0),
        (-0.0, 0),
        (1.0, 42),
        (-1.0, 42),
        (f64::INFINITY, 42),
        (f64::NEG_INFINITY, 42),
        (f64::NAN, 42),
    ] {
        let mut module = crate::in_lang_parse::parse_in_source(
            "var value: Float = 0.0;\nfn main() -> Int { if value { return 42; } return 0; }",
        )
        .unwrap();
        let crate::core_ir::Decl::Global { init, .. } = &mut module.decls[0] else {
            panic!("missing global");
        };
        *init = Some(Box::new(crate::core_ir::Expr::FloatLit(
            crate::core_ir::FloatVal(value),
        )));
        let module =
            crate::typecheck::normalize_module(crate::parser_registry::ParserId::C, &module);
        let request = default_request(
            PathBuf::from("raw-c-float-condition.icore"),
            CompileTarget::Jit,
            Some("main"),
            None,
        );
        let result = super::jit::compile_jit(&module, "FloatingConditions", &request).unwrap();
        assert_eq!(
            result.eval_result,
            Some(EvalValue::Int(expected)),
            "{value:?}"
        );
    }
}

#[test]
fn raw_c_boolean_stores_use_field_and_element_types() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "struct Flag { Bool value }\nfn main() -> Int { let flag: Flag = Flag { value: false }; flag.value = 2; if flag.value { return 42; } return 0; }",
        "fn main() -> Int { let flags = [false]; flags[0] = 2; if flags[0] { return 42; } return 0; }",
    ] {
        let module = crate::in_lang_parse::parse_in_source(source).unwrap();
        let module =
            crate::typecheck::normalize_module(crate::parser_registry::ParserId::C, &module);
        let request = default_request(
            PathBuf::from("raw-c-bool-store.icore"),
            CompileTarget::Jit,
            Some("main"),
            None,
        );
        let result = super::jit::compile_jit(&module, "BooleanStores", &request).unwrap();
        assert_eq!(result.eval_result, Some(EvalValue::Int(42)), "{source}");
    }
}

#[test]
fn owned_cpp_condition_initializers_keep_effects_bindings_and_scope() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "int value = 0; int helper() { value = 42; return 1; } int main() { if (int ignored = helper(); true) return value; return 0; }",
        "int value = 0; int helper() { value = 42; return 1; } int main() { if (helper(); 7) return value; return 0; }",
        "int value = 0; int helper() { value = 42; return 0; } int main() { if (int result = helper(); result) return 0; else return value; }",
        "int result = 42; int main() { if (int result = 0; result) return 0; return result; }",
        "int main() { if (int result = 42) return result; return 0; }",
        "int main() { if (bool result = 7) return result * 42; return 0; }",
        "int value = 0; int helper() { value = 42; return 1; } int main() { if (/* comment */ int ignored = helper(); true) return value; return 0; }",
    ] {
        let path = temp_path("cpp-condition-init.cpp");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(path).unwrap();
        assert!(report.success, "{source}: {report:?}");
        assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{source}");
    }
}

#[test]
fn owned_cpp_scalar_conversion_does_not_guess_objects_or_references() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "struct Painting { operator bool() { return true; } }; Painting value; int main() { if (value) return 42; return 0; }",
        "struct Double { operator bool() { return true; } }; Double value; int main() { if (value) return 42; return 0; }",
        "struct Bool { operator bool() { return true; } }; Bool value; int main() { if (value) return 42; return 0; }",
        "struct u8 { operator bool() { return true; } }; u8 value; int main() { if (value) return 42; return 0; }",
        "void clear(bool &value) { value = false; } int main() { bool value = true; clear(value); return value; }",
        "long double value = 1; int main() { if (value / 2) return 42; return 0; }",
    ] {
        let path = temp_path("cpp-non-scalar-conversion.cpp");
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(path).unwrap();
        assert!(!report.success, "{source}: {report:?}");
        assert_eq!(report.eval_result, None);
    }
}

#[test]
fn owned_c_parameter_assignment_reuses_the_parameter_frame_slot() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for extension in ["c", "cpp"] {
        for source in [
            "void reset(int value) { value = 0; } int main() { reset(1); return 42; }",
            "int reset(int value) { value = 42; return value; } int main() { return reset(1); }",
            "bool reset(bool value) { value = false; return value; } int main() { if (reset(true)) return 0; return 42; }",
            "int last(int a, int b, int c, int d, int e, int f, int g, int h, int value) { value = 42; return value; } int main() { return last(0,0,0,0,0,0,0,0,1); }",
        ] {
            let path = temp_path(&format!("c-param-store.{extension}"));
            fs::write(&path, source).unwrap();
            let report = compile_owned(&default_request(
                path.clone(),
                CompileTarget::Jit,
                Some("main"),
                None,
            ));
            fs::remove_file(path).unwrap();
            assert!(report.success, "{extension}: {source}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{extension}: {source}"
            );
        }
    }
}

#[test]
fn owned_stack_arguments_survive_later_argument_calls() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let source = r#"int helper(int a, int b, int c, int d, int e, int f, int g, int h, int i) {
    for (int n = 0; n < 1; n++) { return 2; }
    return 0;
}
int combine(int a, int b, int c, int d, int e, int f, int g, int h, int i, int j) {
    return i * 10 + j;
}
int main() { return combine(0,0,0,0,0,0,0,0,4,helper(0,0,0,0,0,0,0,0,99)); }
"#;
    for extension in ["c", "cpp"] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let path = temp_path(&format!("stack-argument-effects.{extension}"));
            fs::write(&path, source).unwrap();
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            fs::remove_file(path).unwrap();
            assert!(report.success, "{extension}: {profile:?}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{extension}: {profile:?}"
            );
        }
    }
}

#[test]
fn owned_native_calls_stage_many_scalar_and_aggregate_words() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let params = (0..32)
        .map(|index| format!("int p{index}"))
        .collect::<Vec<_>>()
        .join(",");
    let args = (0..32)
        .map(|index| if index == 0 || index == 31 { "21" } else { "0" })
        .collect::<Vec<_>>()
        .join(",");
    let scalar = format!(
        "int combine({params}) {{ for (int i = 0; i < 1; i++) {{ return p0 + p31; }} return 0; }} int main() {{ return combine({args}); }}"
    );
    let fields = (0..10)
        .map(|index| format!("Int f{index}"))
        .collect::<Vec<_>>()
        .join("\n");
    let values = (0..10)
        .map(|index| {
            format!(
                "f{index}: {}",
                if index == 0 || index == 9 { 21 } else { 0 }
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let aggregate = format!(
        "struct Wide {{\n{fields}\n}}\nfn combine(value: Wide) -> Int {{ for i in 0..1 {{ return value.f0 + value.f9; }} return 0; }}\nfn main() -> Int {{ let value: Wide = Wide {{ {values} }}; return combine(value); }}"
    );
    for (extension, source) in [("c", scalar), ("in", aggregate)] {
        let path = temp_path(&format!("many-argument-words.{extension}"));
        fs::write(&path, &source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(path).unwrap();
        assert!(report.success, "{source}: {report:?}");
        assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{source}");
    }
}

#[test]
fn owned_c_decimal_floating_literals_reach_native_values() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for extension in ["c", "cpp"] {
        for source in [
            "double value = 1.5; int main() { if (value > 1.0) return 42; return 0; }",
            "double value = 1.25e1; int main() { if (value == 12.5) return 42; return 0; }",
            "double value = .5; int main() { if (value + .5 == 1.) return 42; return 0; }",
            "double value = 1e-3; int main() { if (value == 0.001) return 42; return 0; }",
            "float value = 0.1f; int main() { if (value > 0.1) return 42; return 0; }",
            "double twice(double value) { for (int i = 0; i < 1; i++) return value * 2.0; return 0.0; } int main() { if (twice(1.5) == 3.0) return 42; return 0; }",
            "bool value = .5; int main() { if (value) return 42; return 0; }",
        ] {
            let path = temp_path(&format!("c-float-literal.{extension}"));
            fs::write(&path, source).unwrap();
            let report = compile_owned(&default_request(
                path.clone(),
                CompileTarget::Jit,
                Some("main"),
                None,
            ));
            fs::remove_file(path).unwrap();
            assert!(report.success, "{extension}: {source}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{extension}: {source}"
            );
        }
    }
    let path = temp_path("cpp-float-separator.cpp");
    fs::write(
        &path,
        "double value = 1'2.5; int main() { if (value == 12.5) return 42; return 0; }",
    )
    .unwrap();
    let report = compile_owned(&default_request(
        path.clone(),
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    fs::remove_file(path).unwrap();
    assert!(report.success, "{report:?}");
    assert_eq!(report.eval_result, Some(EvalValue::Int(42)));
}

#[test]
fn owned_cpp_while_declarations_reevaluate_and_keep_scope() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "int calls = 0; int next() { calls++; if (calls < 3) return 1; return 0; } int main() { int sum = 0; while (int value = next()) { sum += 21; if (sum > 42) return 99; } return sum; }",
        "int calls = 0; int next() { calls++; if (calls < 3) return 1; return 0; } int main() { int iterations = 0; while (int value = next()) { iterations++; if (iterations > 2) return 99; continue; } return calls + 39; }",
        "int value = 42; int main() { while (int value = 0) { return 0; } return value; }",
        "int main() { while (bool value = 2) { return value * 42; } return 0; }",
        "int calls = 0; int next() { calls++; return 1; } int main() { while (int value = next()) { break; } return calls + 41; }",
    ] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let path = temp_path("cpp-while-decl.cpp");
            fs::write(&path, source).unwrap();
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            fs::remove_file(path).unwrap();
            assert!(report.success, "{profile:?}: {source}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{profile:?}: {source}"
            );
        }
    }
}

#[test]
fn owned_c_do_while_keeps_posttest_effects_continue_and_scope() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for extension in ["c", "cpp"] {
        for source in [
            "int main() { int value = 0; do { value++; } while (0); return value + 41; }",
            "int calls = 0; int condition() { calls++; return 0; } int main() { int value = 0; do { value = 1; continue; } while (condition()); return value + calls + 40; }",
            "int calls = 0; int condition() { calls++; return 1; } int main() { do { break; } while (condition()); return calls + 42; }",
            "int value = 0; int main() { int iterations = 0; do { int value = 7; iterations++; if (iterations > 1) return 99; continue; } while (value); return iterations + 41; }",
            "int main() { int value = 0; do { value++; int inner = 0; while (inner < 2) { inner++; continue; } } while (value < 2); return value + 40; }",
            "int main() { int value = 0; do value++; while (value < 2); return value + 40; }",
        ] {
            for profile in [
                crate::emit_profile::EmitProfile::Default,
                crate::emit_profile::EmitProfile::Lean,
                crate::emit_profile::EmitProfile::Harden,
            ] {
                let path = temp_path(&format!("c-do-while.{extension}"));
                fs::write(&path, source).unwrap();
                let mut request =
                    default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
                request.profile = profile;
                let report = compile_owned(&request);
                fs::remove_file(path).unwrap();
                assert!(
                    report.success,
                    "{extension}: {profile:?}: {source}: {report:?}"
                );
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(42)),
                    "{extension}: {profile:?}: {source}"
                );
            }
        }
    }
}

#[test]
fn owned_c_numeric_conversions_preserve_effects_and_truncate() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for extension in ["c", "cpp"] {
        for source in [
            "double widen(int value) { return value; } int narrow(double value) { return value; } int main() { return narrow(widen(40) + 2.75); }",
            "int main() { double value = 41; value = value + 1.9; int result = value; return result; }",
            "int main() { double value = -42.9; return -value; }",
            "int main() { double value = true; return value + 41; }",
            "int calls = 0; double next() { calls++; return 41.9; } int take(int value) { return value; } int main() { return take(next()) + calls; }",
            "int main() { double value = 40.75; return value + 1.5; }",
            "double value = 42; int main() { return value; }",
            "int main() { double value = -0.5; return -value * 84; }",
            "int narrow(double value) { return value; } int main() { return narrow(-42.9) + 84; }",
            "int main() { double value = 42.75; return (value > 42) + 41; }",
        ] {
            for profile in [
                crate::emit_profile::EmitProfile::Default,
                crate::emit_profile::EmitProfile::Lean,
                crate::emit_profile::EmitProfile::Harden,
            ] {
                let path = temp_path(&format!("c-numeric-conversion.{extension}"));
                fs::write(&path, source).unwrap();
                let mut request =
                    default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
                request.profile = profile;
                let report = compile_owned(&request);
                fs::remove_file(path).unwrap();
                assert!(
                    report.success,
                    "{extension}: {profile:?}: {source}: {report:?}"
                );
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(42)),
                    "{extension}: {profile:?}: {source}"
                );
            }
        }
    }
}

#[test]
fn owned_c_numeric_casts_preserve_value_and_effects() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for extension in ["c", "cpp"] {
        for source in [
            "unsigned char value = 298; int main() { return value; }",
            "unsigned char callback(int value) { return 42; } int check(unsigned char (*cb)(int)) { if (cb == callback) return 42; return 7; } int main() { return check(callback); }",
            "unsigned char callback(int value) { return 42; } int check(unsigned char cb(int)) { if (cb == callback) return 42; return 7; } int main() { return check(callback); }",
            "unsigned char callback(int value) { return 42; } unsigned char (*factory(void))(int) { return callback; } int main() { if (factory() == callback) return 42; return 7; }",
            "unsigned char (answer)(int *pointer) { return 298; } int main() { return answer(0); }",
            "int main() { unsigned char value = 298; return value; }",
            "int main() { unsigned short value = 65578; return value; }",
            "int main() { unsigned char value = 0; value = 298; return value; }",
            "int main() { unsigned char value = 255; value += 43; return value; }",
            "int main() { unsigned char value = 255; value++; return value + 42; }",
            "int answer(unsigned char value) { return value; } int main() { return answer(298); }",
            "unsigned char answer() { return 298; } int main() { return answer(); }",
            "int answer(unsigned char); int main() { return answer(298); } int answer(unsigned char value) { return value; }",
            "int calls = 0; int next() { calls++; return 298; } int main() { unsigned char value = next(); if (calls != 1) return 0; return value; }",
            "int calls = 0; int next() { calls++; return 298; } int main() { unsigned char value = 0; value = next(); if (calls != 1) return 0; return value; }",
            "int calls = 0; int next() { calls++; return 298; } int answer(unsigned char value) { return value; } int main() { int value = answer(next()); if (calls != 1) return 0; return value; }",
            "int calls = 0; int next() { calls++; return 298; } unsigned char answer() { return next(); } int main() { int value = answer(); if (calls != 1) return 0; return value; }",
            "int main() { int value = 298; { unsigned char value = 298; if (value != 42) return 0; } if (value != 298) return 0; return 42; }",
            "int main() { unsigned char value = 298; { int value = 298; if (value != 298) return 0; } return value; }",
            "int main() { int value = 298; return (unsigned char)value; }",
            "int main() { int value = 298; return (unsigned /* width */ char)value; }",
            "int main() { int value = -214; return (unsigned char)value; }",
            "int main() { int value = 65578; return (unsigned short)value; }",
            "int main() { int value = -65494; return (short unsigned int)value; }",
            "int main() { int value = -42; return (signed char)value + 84; }",
            "int main() { int value = -32768; return (signed short)value + 32810; }",
            "int main() { double value = -42.9; return (signed char)value + 84; }",
            "int main() { double value = 42.9; return (unsigned char)value; }",
            "int main() { _Bool value = 1; return (unsigned short)value + 41; }",
            "int main() { int value = 65834; return (unsigned char)(unsigned short)value; }",
            "int main() { long long value = 4294967338; return (unsigned int)value; }",
            "int main() { long long value = 4294967295; return (signed int)value + 43; }",
            "int calls = 0; int next() { calls++; return 298; } int main() { int value = (const unsigned char)next(); return value + calls - 1; }",
            "int main() { double value = 42.9; return (int)value; }",
            "int main() { int value = 21; return (int)((double)value * 2.0); }",
            "int main() { double value = -0.5; return (int)((double)(int)value + 42.0); }",
            "int main() { double value = -42.9; return (int)value + 84; }",
            "int calls = 0; double next() { calls++; return 41.9; } int main() { return (int)next() + calls; }",
            "int main() { double value = 2.5; return (int)((_Bool)value) + 41; }",
            "int main() { int value = 42; return (const int)value; }",
            "int calls = 0; double next() { calls++; return 2.5; } int main() { return (int)(_Bool)next() + calls + 40; }",
            "int main() { double value = -0.0; return (int)(_Bool)value + 42; }",
        ] {
            let source = if extension == "cpp" {
                format!("struct u8 {{}}; {source}")
            } else {
                source.to_owned()
            };
            let source = source.replace("_Bool", if extension == "cpp" { "bool" } else { "_Bool" });
            for profile in [
                crate::emit_profile::EmitProfile::Default,
                crate::emit_profile::EmitProfile::Lean,
                crate::emit_profile::EmitProfile::Harden,
            ] {
                let path = temp_path(&format!("c-numeric-cast.{extension}"));
                fs::write(&path, &source).unwrap();
                let mut request =
                    default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
                request.profile = profile;
                let report = compile_owned(&request);
                fs::remove_file(path).unwrap();
                assert!(
                    report.success,
                    "{extension}: {profile:?}: {source}: {report:?}"
                );
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(42)),
                    "{extension}: {profile:?}: {source}"
                );
            }
        }
    }
}

#[test]
fn raw_unsigned_word_operations_preserve_values_and_checked_failure_effects() {
    use crate::core_ir::Expr;
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (op, expected) in [("udiv", i64::MAX), ("urem", 1), ("lshr", i64::MAX)] {
        for zero in [false, true] {
            if zero && op == "lshr" {
                continue;
            }
            let right = if zero { 0 } else { 2 };
            let expected = if op == "lshr" {
                4611686018427387903
            } else {
                expected
            };
            let tail = if zero {
                "let result=helper(); if trace==12 && result==1 {return 42;} return 7;".to_owned()
            } else {
                format!(
                    "let result=helper(); if trace==123 && result=={expected} {{return 42;}} return 7;"
                )
            };
            let source = format!(
                "var trace:Int=0;\nfn left()->Int{{trace=trace*10+1;return -1;}}\nfn right()->Int{{trace=trace*10+2;return {right};}}\nfn helper()->Int{{let answer=left()/right();trace=trace*10+3;return answer;}}\nfn main()->Int{{{tail}}}"
            );
            let mut module = crate::in_lang_parse::parse_in_source(&source).unwrap();
            crate::core_opt::map_decl_exprs_mut(&mut module.decls, &mut |expr| {
                if let Expr::Binary { op: operator, .. } = expr
                    && operator == "/"
                {
                    *operator = op.into();
                }
            });
            for profile in [
                crate::emit_profile::EmitProfile::Default,
                crate::emit_profile::EmitProfile::Lean,
                crate::emit_profile::EmitProfile::Harden,
            ] {
                let mut request = default_request(
                    PathBuf::from("raw-unsigned.in"),
                    CompileTarget::Jit,
                    Some("main"),
                    None,
                );
                request.profile = profile;
                let result = super::jit::compile_jit(&module, "UnsignedEffects", &request).unwrap();
                assert_eq!(
                    result.eval_result,
                    Some(EvalValue::Int(42)),
                    "{op}: zero={zero}: {profile:?}"
                );
            }
        }
    }
}

#[test]
fn owned_c_unsigned_expressions_refuse_unrepresented_mixed_integer_ranks() {
    for extension in ["c", "cpp"] {
        for source in [
            "int main(){unsigned int value=1; long long other=-1; if(value>other)return 42;return 7;}",
            "int main(){unsigned int value=1; if(value<4294967295)return 42;return 7;}",
            "int main(){unsigned int value=1; return value+4294967296U;}",
        ] {
            let path = temp_path(&format!("c-unsigned-unknown-rank.{extension}"));
            fs::write(&path, source).unwrap();
            let report = compile_owned(&default_request(
                path.clone(),
                CompileTarget::Jit,
                Some("main"),
                None,
            ));
            fs::remove_file(path).unwrap();
            assert!(!report.success, "{source}: {report:?}");
            assert!(
                report
                    .reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("unsupported-c-integer-rank")),
                "{source}: {report:?}"
            );
        }
    }
}

#[test]
fn owned_c_unsigned_integer_expressions_preserve_width_order_and_effects() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for extension in ["c", "cpp"] {
        for source in [
            "int main(){unsigned int value=4294967295; if(value>0)return 42;return 7;}",
            "int main(){unsigned int value=1; if(value>-1)return 7;return 42;}",
            "int main(){unsigned int value=4294967295; if(value+1==0)return 42;return 7;}",
            "int main(){if(0xffffffff>0 && 1U < -1 && 4294967295u > 0)return 42;return 7;}",
            "int main(){unsigned int value=4294967295; if((value+2)*2-4==4294967294U)return 42;return 7;}",
            "int main(){unsigned int value=4294967295; if(value/2==2147483647 && value%2==1)return 42;return 7;}",
            "int main(){unsigned int value=2147483648U; if((value>>31)==1 && (value<<1)==0)return 42;return 7;}",
            "int main(){unsigned int value=1; if(-value==4294967295U && ~value==4294967294U)return 42;return 7;}",
            "int main(){unsigned int value=4294967295; int negative=-1; if(value==negative && !(value!=negative))return 42;return 7;}",
            "int main(){unsigned char value=255; if(value+1==256 && -value==-255)return 42;return 7;}",
            "int main(){unsigned int value=4294967295; double other=4294967295.0; if(value==other)return 42;return 7;}",
            "unsigned int source(){return 4294967295U;} int main(){if(source()>0 && source()/2==2147483647)return 42;return 7;}",
            "int calls=0; unsigned int source(){calls++;return 4294967295U;} int main(){if(source()/2==2147483647 && calls==1)return 42;return 7;}",
            "int calls=0; unsigned int source(){calls++;return 4294967295U;} int main(){if(1 || source()>0){if(calls==0)return 42;}return 7;}",
            "int main(){unsigned int value=1; if(value+!0==2)return 42;return 7;}",
            "int main(){unsigned int value=4294967295U; value++; if(value!=0)return 7; value--; if(value!=4294967295U)return 7; value+=2; value*=2; if(value==2)return 42;return 7;}",
            "int main(){if(-1U==4294967295U && 1U < -1U)return 42;return 7;}",
            "int main(){unsigned char small=0; unsigned int value=1; value+=~small; if(value==0)return 42;return 7;}",
            "int main(){unsigned char small=1; unsigned int value=1; value+=-small; if(value==0)return 42;return 7;}",
            "int main(){unsigned char small=255; if(+small+1==256 && +1U < -1)return 42;return 7;}",
        ] {
            for profile in [
                crate::emit_profile::EmitProfile::Default,
                crate::emit_profile::EmitProfile::Lean,
                crate::emit_profile::EmitProfile::Harden,
            ] {
                let path = temp_path(&format!("c-unsigned-expressions.{extension}"));
                fs::write(&path, source).unwrap();
                let mut request =
                    default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
                request.profile = profile;
                let report = compile_owned(&request);
                fs::remove_file(path).unwrap();
                assert!(
                    report.success,
                    "{extension}: {profile:?}: {source}: {report:?}"
                );
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(42)),
                    "{extension}: {profile:?}: {source}: {report:?}"
                );
            }
        }
    }
}

#[test]
fn owned_c_numeric_casts_refuse_pointer_object_and_extended_types() {
    for extension in ["c", "cpp"] {
        for source in [
            "int main() { int value = 42; return (int*)value; }",
            "int main() { int value = 42; return (long double)value; }",
            "int main() { int value = 42; return (Unknown)value; }",
        ] {
            let path = temp_path(&format!("c-unsupported-cast.{extension}"));
            fs::write(&path, source).unwrap();
            let request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            let report = compile_owned(&request);
            fs::remove_file(path).unwrap();
            assert!(!report.success, "{extension}: {source}: {report:?}");
            assert_eq!(report.eval_result, None);
        }
    }
}

#[test]
fn rust_primitive_from_executes_only_proven_conversions() {
    assert_primitive_conversions(&[
        (
            "fn hash(data:&[u8])->u64{let mut n=0u64;for &byte in data{n^=u64::from(byte);}n}fn main()->i64{hash(&[255u8,213u8]) as i64}",
            Some(42),
        ),
        (
            "fn widen(byte:u8)->u64{u64::from(byte)}fn main()->i64{(widen(255)-213) as i64}",
            Some(42),
        ),
        (
            "fn delta(a:u32,b:u32)->i64{i64::from(a)-i64::from(b)}fn main()->i64{delta(2147483689,2147483647)}",
            Some(42),
        ),
        (
            "fn flag(b:bool)->usize{usize::from(b)}fn main()->i64{i64::from(u8::from(3u8>2u8))+flag(false) as i64+flag(true) as i64+40}",
            Some(42),
        ),
        (
            "fn main()->i64{41+i64::from(16u64.is_multiple_of(8))-i64::from(17u64.is_multiple_of(8))}",
            Some(42),
        ),
        (
            "fn main()->i64{core::primitive::i64::from(-8i8)+50}",
            Some(42),
        ),
        (
            "fn main()->u64{let mut n=0u64;for &byte in [42u8]{n+=u64::from(byte);}n}",
            None,
        ),
        ("fn main()->u64{u64::from(42)}", None),
        ("fn main()->u64{u64::from(&42u8)}", None),
        ("fn main()->u64{let n=42;u64::from(n)}", None),
        ("fn main()->u64{u64::from(42u8 as i8)}", None),
        ("fn main()->u64{u64::from(42usize)}", None),
        ("fn main()->usize{usize::from(42u32)}", None),
        ("fn main()->u64{u64::from(42i8)}", None),
        ("fn main()->i8{i8::from(42u8)}", None),
        ("fn main()->u8{u8::from(42u16)}", None),
        ("fn main()->u8{u8::from(1.0)}", None),
        ("fn main()->u8{u8::from()}", None),
        ("fn main()->u8{u8::from(true,false)}", None),
    ]);
}

#[test]
fn rust_primitive_try_from_checks_before_casting_and_requires_source_identity() {
    assert_primitive_conversions(&[
        (
            r#"
            #[cfg(unix)]
            use std::os::unix::ffi::OsStrExt;
            static mut TRACE: i64 = 0;
            static mut READS: i64 = 0;
            fn next(value: i64) -> i64 {
                unsafe { TRACE = TRACE * 10 + 1; }
                value
            }
            fn fallback() -> i32 {
                unsafe { TRACE = TRACE * 10 + 2; }
                17i32
            }
            fn read(matches: i64) -> Option<usize> {
                let index = usize::try_from(matches).ok()?;
                unsafe { READS = READS + 1; }
                Some(index)
            }
            mod exit {
                type Status = i32;
                pub fn code(status: i64) -> Status { Status::try_from(status).unwrap_or(2) }
            }
            fn index_at(index: i64) -> usize { usize::try_from(index).unwrap_or(usize::MAX) }
            fn wide(x: u64) -> i64 { i64::try_from(x).unwrap_or(-3i64) }
            fn narrow(x: u64) -> u8 { u8::try_from(x).unwrap_or(19u8) }
            fn byte(x: i64) -> u8 { u8::try_from(x).unwrap_or(19u8) }
            fn from_size(x: usize) -> u64 { u64::try_from(x).unwrap_or(7u64) }
            fn main() -> i64 {
                match read(-1) { Some(_) => return 1, None => {} }
                match read(0) { Some(v) => if v != 0usize { return 2; }, None => return 3 }
                if unsafe { READS } != 1 { return 12; }
                if index_at(-1) != usize::MAX || index_at(3) != 3usize { return 4; }
                if exit::code(-2147483649) != 2 || exit::code(2147483648) != 2 { return 5; }
                if exit::code(-2147483648) != i32::MIN || exit::code(2147483647) != i32::MAX { return 6; }
                if wide(9223372036854775807u64) != i64::MAX || wide(9223372036854775808u64) != -3 || wide(u64::MAX) != -3 { return 7; }
                if narrow(255) != 255 || narrow(256) != 19 || narrow(u64::MAX) != 19 { return 8; }
                if byte(-1) != 19 || byte(0) != 0 || byte(255) != 255 || byte(256) != 19 { return 9; }
                if from_size(usize::MAX) != u64::MAX { return 10; }
                let ok = i32::try_from(next(32)).unwrap_or(fallback());
                let bad = i32::try_from(next(i64::MIN)).unwrap_or(fallback());
                if ok != 32 || bad != 17 || unsafe { TRACE } != 1212 { return 11; }
                let x = 42u8;
                let high: u64 = 9223372036854775808;
                let value = i64::try_from(x).unwrap_or(8);
                if i64::try_from(high).unwrap_or(9) != 9 { return 13; }
                value
            }
            "#,
            Some(42),
        ),
        (
            "fn main()->usize{usize::try_from(&1i64).unwrap_or(2)}",
            None,
        ),
        (
            "fn read(x:i64)->i64{i64::try_from(x).unwrap_or(3)}fn main()->i64{let v=42;read(&v)}",
            None,
        ),
        ("fn main()->usize{usize::try_from(1.0).unwrap_or(2)}", None),
        (
            "fn main()->usize{usize::try_from(3i64,4).unwrap_or(2)}",
            None,
        ),
        ("fn main()->i32{i32::try_from(1i64).unwrap_or(2u32)}", None),
        (
            "fn read(x:i64)->Option<u64>{usize::try_from(x).ok()}fn main(){let v=read(3);}",
            None,
        ),
        (
            "fn read(x:i64)->Result<usize,i64>{let v=usize::try_from(x).ok()?;Ok(v)}fn main(){let v=read(3);}",
            None,
        ),
        (
            "fn read(x:i64)->Result<usize,u8>{usize::try_from(x).unwrap_or(2)}fn main(){let v=read(1);}",
            None,
        ),
        (
            "fn read(x:i64)->Result<Option<usize>,u8>{usize::try_from(x).ok()}fn main(){let v=read(1);}",
            None,
        ),
        (
            "type R=Result<i64,u8>;fn main(){let v=i64::try_from(42u64).unwrap_or(3);let x:R=v;}",
            None,
        ),
        (
            "fn take(x:Result<i64,u8>){}fn main(){take(i64::try_from(42u64).unwrap_or(3))}",
            None,
        ),
        (
            "fn read(x:i64)->i64{i64::try_from(x).unwrap_or(0)}fn wrap(x:i64)->i64{read(x)}fn main(){let n:Result<i64,u8>=wrap(42);}",
            None,
        ),
        (
            "fn get()->Result<i64,u8>{Ok(42i64)}fn read(x:i64)->i32{i32::try_from(x).unwrap_or(2)}fn main()->i32{read(get())}",
            None,
        ),
        (
            "fn get()->Result<i64,u8>{Ok(42i64)}fn read()->i64{get()}fn main()->i64{i64::try_from(read()).unwrap_or(2)}",
            None,
        ),
        (
            "fn fallback()->i64{Ok(42i64)}fn main()->i64{i64::try_from(u64::MAX).unwrap_or(fallback())}",
            None,
        ),
        (
            "static mut R:Result<i64,u8>=3i64;fn main(){unsafe{R=i64::try_from(42u8).unwrap_or(0);}}",
            None,
        ),
        (
            "mod m{pub static mut X:i64=42;}fn read(x:i64)->i64{i64::try_from(x).unwrap_or(3)}fn main()->i64{read(m::X)}",
            None,
        ),
        (
            "static mut X:i64=42;fn read(x:i64)->i64{i64::try_from(x).unwrap_or(3)}fn main()->i64{read(self::X)}",
            None,
        ),
        (
            "fn read(x:i64)->i64{x=42i64;i64::try_from(x).unwrap_or(0)}fn main()->i64{read(2)}",
            None,
        ),
        (
            "struct Row{n:Result<i64,u8>}fn main(){let row=Row{n:i64::try_from(42u64).unwrap_or(3)};}",
            None,
        ),
        (
            "type N=Result<i64,u8>;fn main()->i64{i64::try_from(N::MAX).unwrap_or(3)}",
            None,
        ),
        (
            "fn read(x:i64)->usize{let x=&x;usize::try_from(x).unwrap_or(2)}fn main()->usize{read(3)}",
            None,
        ),
        (
            "fn read(ref x:i64)->i64{i64::try_from(x).unwrap_or(3)}fn main()->i64{read(42)}",
            None,
        ),
        (
            "fn read(x:i64)->i64{const x:&i64=&1;i64::try_from(x).unwrap_or(0)}fn main()->i64{read(42)}",
            None,
        ),
        (
            "fn read(_:i64)->i64{i64::try_from(arg_1).unwrap_or(1)}fn main()->i64{read(42)}",
            None,
        ),
        ("fn main()->i64{Ok(i64::try_from(42u8).unwrap_or(2))}", None),
        (
            "fn main()->i64{let x=i64::try_from(42u8).unwrap_or(2);let v=x?;v}",
            None,
        ),
        (
            "const fn read(x:i64)->i64{i64::try_from(x).unwrap_or(2)}fn main()->i64{read(42)}",
            None,
        ),
        (
            "fn get()->Result<i32,i32>{Ok(3)}fn main()->usize{usize::try_from(get()).unwrap_or(2)}",
            None,
        ),
        (
            "fn read(x:Result<i64,i32>)->usize{usize::try_from(x).unwrap_or(2)}fn main()->usize{read(Ok(3))}",
            None,
        ),
        (
            "fn fallback()->Result<i32,i64>{Ok(0)}fn main()->i32{i32::try_from(3i64).unwrap_or(fallback())}",
            None,
        ),
        (
            "type Number=Result<i32,i32>;fn main()->i32{Number::try_from(1i64).unwrap_or(2)}",
            None,
        ),
        (
            "mod std{pub mod primitive{}}fn main()->usize{std::primitive::usize::try_from(1i64).unwrap_or(2)}",
            None,
        ),
        (
            "mod std{pub trait Other{fn try_from(n:i64)->Result<i64,i64>;}impl Other for i64{fn try_from(_:i64)->Result<i64,i64>{Ok(1)}}}fn main()->i64{use std::Other;i64::try_from(42i64).unwrap_or(3)}",
            None,
        ),
        (
            "trait Other{fn try_from(n:i64)->Result<i32,i64>;}impl Other for i32{fn try_from(_:i64)->Result<i32,i64>{Ok(91)}}fn main()->i32{i32::try_from(3i64).unwrap_or(2)}",
            None,
        ),
        (
            "trait Other{const r#try_from:fn(u8)->Result<i64,u8>;}impl Other for i64{const r#try_from:fn(u8)->Result<i64,u8>=|_|Ok(91);}fn main()->i64{i64::try_from(42u8).unwrap_or(0)}",
            None,
        ),
        (
            "mod m{type N=i64;impl N{fn try_from(x:u8)->Result<i64,u8>{Ok(7i64)}}}fn main()->i64{i64::try_from(42u8).unwrap_or(3)}",
            None,
        ),
        (
            "impl std::convert::TryFrom<u8> for i64{type Error=u8;fn try_from(x:u8)->Result<i64,u8>{Ok(7)}}fn main()->i64{i64::try_from(42u8).unwrap_or(3)}",
            None,
        ),
    ]);
}

#[test]
fn rust_primitive_try_from_requires_one_source_unit_for_caller_and_producer() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let root = temp_path("cargo-checked");
    let src = root.join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(
        src.join("lib.rs"),
        "use std::convert::TryFrom;
         pub fn checked(x:i64)->i64{i64::try_from(x).unwrap_or(3)}
         pub fn source()->Result<i64,u8>{Ok(42)}
         pub fn plain(x:i64)->i64{x}",
    )
    .unwrap();
    let entry = src.join("main.rs");
    let request = default_request(entry.clone(), CompileTarget::Jit, Some("answer"), None);
    // An unavailable Cargo graph must not turn the sibling into a primary root.
    for (edition, dependencies, prelude) in [
        ("2024", "", true),
        ("2018", "", false),
        ("2024", "[dependencies]\nmissing = {path='absent'}", false),
    ] {
        fs::write(
            root.join("Cargo.toml"),
            format!(
                r#"[package]
name = "sample"
version = "0.1.0"
edition = "{edition}"
[workspace]
{dependencies}
"#
            ),
        )
        .unwrap();
        for (body, expected) in [
            ("sample::plain(42)", Some(EvalValue::Int(42))),
            ("local(42)", Some(EvalValue::Int(42))),
            (
                "i64::try_from(42u8).unwrap_or(0)",
                prelude.then_some(EvalValue::Int(42)),
            ),
            ("let x:Result<i64,u8>=sample::checked(42);42", None),
            ("local(sample::source())", None),
        ] {
            fs::write(
                &entry,
                format!("fn local(x:i64)->i64{{use std::convert::TryFrom as _;i64::try_from(x).unwrap_or(3)}}fn answer()->i64{{{body}}}fn main(){{let _x=answer();}}"),
            )
            .unwrap();
            let report = compile_owned(&request);
            assert_eq!(
                report.success,
                expected.is_some(),
                "edition {edition} prelude={prelude} {body}: {report:?}"
            );
            assert_eq!(report.execution_started, expected.is_some(), "{body}");
            assert_eq!(report.eval_result, expected, "{body}");
        }
    }
    fs::remove_dir_all(root).unwrap();
}

fn assert_primitive_conversions(cases: &[(&str, Option<i64>)]) {
    if !super::jit::host_supports_jit() || !native_backend::native_subset_host_available() {
        return;
    }
    let path = temp_path("primitive-from.rs");
    let out = temp_path("primitive-from-native");
    for &(source, expected) in cases {
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            let report = compile_owned(&default_request(
                path.clone(),
                target,
                Some("main"),
                Some(out.clone()),
            ));
            if let Some(value) = expected {
                assert!(
                    report.success && report.degradations.is_empty(),
                    "{source}: {report:?}"
                );
                if target == CompileTarget::Jit {
                    assert_eq!(report.eval_result, Some(EvalValue::Int(value)));
                } else {
                    assert_eq!(
                        std::process::Command::new(&out).status().unwrap().code(),
                        Some(value as i32)
                    );
                    fs::remove_file(&out).unwrap();
                }
            } else {
                assert!(
                    !report.success && !report.execution_started && !out.exists(),
                    "{source}: {report:?}"
                );
            }
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn owned_rust_integer_casts_truncate_and_extend() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "fn main() -> i64 { let value: i64 = 298; return (value as u8) as i64; }",
        "fn main() -> i64 { let value: i64 = 170; return (value as i8) as i64 + 128; }",
        "fn main() -> i64 { let value: i64 = 65578; return (value as u16) as i64; }",
        "fn main() -> i64 { let value: i64 = 32768; return (value as i16) as i64 + 32810; }",
        "fn main() -> i64 { let value: i64 = 4294967338; return (value as u32) as i64; }",
        "fn main() -> i64 { let value: i64 = 2147483648; return (value as i32) as i64 + 2147483690; }",
        "fn main() -> i64 { let value: i64 = -214; return (value as u8) as i64; }",
        "fn main() -> i64 { let value: bool = true; return (value as u8) as i64 + 41; }",
        "fn main() -> i64 { let value: bool = false; return (value as i64) + 42; }",
        "fn main() -> i64 { let value: i64 = 42; return (value as usize) as isize as i64; }",
        "fn main() -> i64 { let value: i64 = 298; return (value as core::primitive::u8) as i64; }",
        "fn main() -> i64 { let value: i64 = 298; return (value as ::std::primitive::u8) as i64; }",
    ] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let path = temp_path("rust-integer-cast.rs");
            fs::write(&path, source).unwrap();
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            fs::remove_file(path).unwrap();
            assert!(report.success, "{profile:?}: {source}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{profile:?}: {source}"
            );
        }
    }
}

#[test]
fn owned_rust_floating_width_casts_round_and_keep_values() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "fn main() -> i64 { let value = 16777217.0; if (value as f32) as f64 == 16777216.0 { return 42; } return 0; }",
        "fn main() -> i64 { let value: f64 = 16777217.0; if (value as f32) as f64 == 16777216.0 { return 42; } return 0; }",
        "fn value() -> f64 { return 16777217.0; } fn main() -> i64 { if (value() as f32) as f64 == 16777216.0 { return 42; } return 0; }",
        "fn main() -> i64 { let value = 0.1f32; if (value as f64) > 0.1f64 { return 42; } return 0; }",
        "fn main() -> i64 { let value = 42f32; if value as f64 == 42f64 { return 42; } return 0; }",
        "fn main() -> i64 { let value: f64 = 42.5; if value as ::core::primitive::f64 == 42.5 { return 42; } return 0; }",
    ] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let path = temp_path("rust-float-width.rs");
            fs::write(&path, source).unwrap();
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            fs::remove_file(path).unwrap();
            assert!(report.success, "{profile:?}: {source}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{profile:?}: {source}"
            );
        }
    }
}

#[test]
fn owned_signed_shift_sources_preserve_sign_and_compound_updates() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (extension, source) in [
        (
            "in",
            include_str!("../../../conformance/types/signed-shift-effects.in"),
        ),
        (
            "rs",
            "fn half(value: i64, count: i64) -> i64 { return value >> count; } fn main() -> i64 { let mut value: i64 = -168; value >>= 1; return -half(value, 1); }",
        ),
        (
            "c",
            "long long value = -84; long long ones = -1; long long minimum = -9223372036854775807LL - 1; int main() { int count = 1; if ((ones >> count) != -1) return 99; count = 63; if ((minimum >> count) != -1) return 99; count = 1; value >>= count; return -value; }",
        ),
        (
            "cpp",
            "long long value = -84; long long ones = -1; long long minimum = -9223372036854775807LL - 1; int main() { int count = 1; if ((ones >> count) != -1) return 99; count = 63; if ((minimum >> count) != -1) return 99; count = 1; value >>= count; return -value; }",
        ),
    ] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let path = temp_path(&format!("signed-shift.{extension}"));
            fs::write(&path, source).unwrap();
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            fs::remove_file(path).unwrap();
            assert!(report.success, "{extension}: {profile:?}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{extension}: {profile:?}"
            );
        }
    }
}

#[test]
fn owned_in_index_compound_updates_evaluate_place_once_before_rhs() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        include_str!("../../../conformance/types/array-return-writable.in"),
        include_str!("../../../conformance/control-flow/in-index-compound-effects.in"),
        "var trace: Int = 0;\nfn base() -> [Int] { trace = trace * 10 + 1; return [39]; }\nfn index() -> Int { trace = trace * 10 + 2; return 0; }\nfn rhs() -> Int { trace = trace * 10 + 3; return 2; }\nfn main() -> Int { base()[index()] += rhs(); return trace - 81; }",
        "fn mutate(values: [Float]) -> Float { values[0] = 40.0; return 2.0; }\nfn main() -> Int { var values: [Float] = [20.0]; values[0] += mutate(values); if values[0] == 22.0 { return 42; } return 0; }",
        "var calls: Int = 0;\nfn index() -> Int { calls += 1; return calls - 1; }\nfn main() -> Int { var values = [39, 0]; values[index()] += 2; return values[0] + calls; }",
        "var trace: Int = 0;\nfn index() -> Int { trace = trace * 10 + 1; return 0; }\nfn rhs() -> Int { trace = trace * 10 + 2; return 2; }\nfn main() -> Int { var values = [28]; values[index()] += rhs(); return values[0] + trace; }",
        "fn mutate(values: [Int]) -> Int { values[0] = 40; return 2; }\nfn main() -> Int { var values = [20]; values[0] += mutate(values); return values[0] + 20; }",
        "fn main() -> Int { var values = [-84]; values[0] >>= 1; return -values[0]; }",
        "fn main() -> Int { var values = [21]; values[0] <<= 1; return values[0]; }",
    ] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let path = temp_path("in-index-compound.in");
            fs::write(&path, source).unwrap();
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            fs::remove_file(path).unwrap();
            assert!(report.success, "{profile:?}: {source}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{profile:?}: {source}"
            );
        }
    }
}

#[test]
fn owned_global_field_projection_does_not_discard_constructor_effects() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        for (source, expected) in [
            (
                "struct Point { Int x; Int y }\nvar calls: Int = 0;\nfn effect() -> Int { calls += 1; return 0; }\nvar seed: Int = Point { x: 42, y: effect() }.x;\nfn main() -> Int { return seed + calls; }",
                None,
            ),
            (
                "struct Point { Int x; Int y }\nvar seed: Int = Point { x: 42, y: 0 }.x;\nfn main() -> Int { return seed; }",
                Some(EvalValue::Int(42)),
            ),
        ] {
            let path = temp_path("global-field-projection.in");
            fs::write(&path, source).unwrap();
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            fs::remove_file(path).unwrap();
            assert_eq!(
                report.success,
                expected.is_some(),
                "{profile:?}: {report:?}"
            );
            assert_eq!(report.eval_result, expected, "{profile:?}: {report:?}");
        }
    }
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn malformed_string_literals_and_patterns_refuse_execution() {
    let mut sources = vec![("in", r#"fn main()->String{return "a"b"c";}"#.to_string())];
    for pattern in [r#""a"b""#, r#""a\""#] {
        sources.push((
            "icore",
            serde_json::json!({
                "icoreVersion":2,
                "decls":[{"kind":"function","name":"main","params":[],"return":"Int","body":[{
                    "kind":"match","scrutinee":{"kind":"string","value":"a"},
                    "arms":[{"pattern":pattern,"body":[{"kind":"return","value":42}]},
                            {"pattern":"_","body":[{"kind":"return","value":0}]}]
                }]}]
            })
            .to_string(),
        ));
    }
    for (extension, source) in sources {
        let path = temp_path(&format!("malformed-string.{extension}"));
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        assert!(!report.success, "{report:?}");
        assert!(report.eval_result.is_none(), "{report:?}");
        let reason = report.reason.as_deref().unwrap_or("");
        assert!(
            reason.contains("pattern") || reason.contains("unresolved identifier"),
            "{report:?}"
        );
        fs::remove_file(path).unwrap();
    }
}

#[test]
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn in_struct_patterns_execute_statement_value_and_guarded_arms() {
    let schema = "struct Entry {\n Int value\n String text\n}\n";
    for body in [
        r#"match entry { Entry {value:x,text:"a,b{c}"} {return x+22;} _ {return 0;} }"#,
        r#"match entry { Entry {value:x,text:"a,b{c}"} if false -> {return 0;} Entry {value:x,text:"a,b{c}"} if x==20 -> {return x+22;} _ {return 0;} }"#,
        r#"return match entry { Entry {value:x,text:"a,b{c}"} -> {x+22} _ {0} };"#,
    ] {
        let path = temp_path("struct-match.in");
        fs::write(&path, format!("{schema}fn main()->Int{{let entry:Entry=Entry{{value:20,text:\"a,b{{c}}\"}};{body}}}")).unwrap();
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{body}: {profile:?}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{body}: {profile:?}: {report:?}"
            );
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                let binary = temp_path("struct-match-native");
                request.target = CompileTarget::Native;
                request.out = Some(binary.clone());
                let report = compile_owned(&request);
                assert!(report.success, "{body}: {profile:?}: {report:?}");
                assert_eq!(
                    std::process::Command::new(&binary).status().unwrap().code(),
                    Some(42)
                );
                fs::remove_file(binary).unwrap();
            }
        }
        let canonical =
            crate::in_canonical::canonicalize_in_source(&fs::read_to_string(&path).unwrap())
                .unwrap();
        fs::write(&path, canonical).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        assert!(report.success, "{body}: {report:?}");
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Int(42)),
            "{body}: {report:?}"
        );
        fs::remove_file(path).unwrap();
    }
}

#[test]
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn in_multiline_strings_preserve_exact_runtime_text_and_canonical_output() {
    for expected in [
        "{",
        "}",
        "before\n//inside\nend",
        "before  \n  after\n\nend",
        "first\nprotocol:\n//literal\nlast",
        "first\\\n",
        "π:\n  // λ\n🦀}",
    ] {
        let literal = expected.replace('"', "\\\"");
        for source in [
            format!("fn main()->String{{return \"{literal}\";}}\n"),
            format!("fn main()->String{{\n let text:String=\"{literal}\";\n return text;\n}}\n"),
            format!("fn main()->String:\n  let text:String=\"{literal}\";\n  return text;\n"),
        ] {
            let path = temp_path("multiline-string.in");
            for text in [
                &source,
                &crate::in_canonical::canonicalize_in_source(&source).unwrap(),
            ] {
                fs::write(&path, text).unwrap();
                for profile in [
                    crate::emit_profile::EmitProfile::Default,
                    crate::emit_profile::EmitProfile::Lean,
                    crate::emit_profile::EmitProfile::Harden,
                ] {
                    let mut request =
                        default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
                    request.profile = profile;
                    let report = compile_owned(&request);
                    assert!(report.success, "{source}: {profile:?}: {report:?}");
                    assert_eq!(
                        report.eval_result,
                        Some(EvalValue::Str(expected.into())),
                        "{source}: {profile:?}: {report:?}"
                    );
                }
            }
            fs::remove_file(path).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn match_scrutinee_boundaries_execute_without_consuming_following_blocks() {
    for source in [
        r#"struct Entry { Int value }
fn main()->Int {match (Entry{value:42}) {Entry{value:answer}{return answer;}}}"#,
        r#"fn main()->Int {match ({42}) {42{return 42;} _{return 0;}}}"#,
        r#"struct Entry { Int value }
fn main()->Int {match [42] {[answer] {return answer;} _ {return 0;}}}"#,
        r#"fn main()->Int {match "{" {"{"{return 42;} _{return 0;}}}"#,
        r#"fn main()->Int {return match "{" {"{"{42} _{0}};}"#,
        r#"fn main()->Int {let value=42;match value {answer: {return answer;}} {0;}}"#,
    ] {
        let path = temp_path("match-header.in");
        for text in [
            source.to_string(),
            crate::in_canonical::canonicalize_in_source(source).unwrap(),
        ] {
            fs::write(&path, &text).unwrap();
            for profile in [
                crate::emit_profile::EmitProfile::Default,
                crate::emit_profile::EmitProfile::Lean,
                crate::emit_profile::EmitProfile::Harden,
            ] {
                let mut request =
                    default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(report.success, "{profile:?}: {text}: {report:?}");
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(42)),
                    "{profile:?}: {text}: {report:?}"
                );
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn rust_static_string_globals_use_native_data_storage() {
    let source = temp_path("rust-static-string.rs");
    fs::write(&source, "static TEXT:&str=\"λ\"; static VALUE:i64=42; fn main()->i64{if TEXT==\"λ\" {return VALUE;}0}").unwrap();
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        let mut request = default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
        request.profile = profile;
        let report = compile_owned(&request);
        assert!(report.success, "{profile:?}: {report:?}");
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Int(42)),
            "{profile:?}: {report:?}"
        );
    }
    fs::remove_file(source).unwrap();
}

#[test]
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_explicit_global_receiver_methods_respect_parameter_and_local_shadows() {
    for (original, expected) in [
        (
            "var number:Int=42;\nfn main()->String{return number.toStr();}",
            "42",
        ),
        (
            "const number:Int=42;\nstruct Item{Int x}\nfn Item-toStr(value:Item)->String{return \"item\";}\nfn parameter(number:Item)->String{return number.toStr();}\nfn local()->String{let number:Item=Item{x:1};return number.toStr();}\nfn main()->String{if parameter(Item{x:2})!=\"item\" || local()!=\"item\"{return \"wrong shadow\";}return number.toStr();}",
            "42",
        ),
    ] {
        let canonical = crate::in_canonical::canonicalize_in_source(original).unwrap();
        for text in [original, canonical.as_str()] {
            for profile in [
                crate::emit_profile::EmitProfile::Default,
                crate::emit_profile::EmitProfile::Lean,
                crate::emit_profile::EmitProfile::Harden,
            ] {
                let source = temp_path("explicit-global-receiver.in");
                fs::write(&source, text).unwrap();
                let mut request =
                    default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(report.success, "{profile:?} {text}: {report:?}");
                assert_eq!(report.eval_result, Some(EvalValue::Str(expected.into())));
                fs::remove_file(source).unwrap();
            }
        }
    }
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn native_integer_strings_preserve_extremes_lifetimes_and_print_digits() {
    let cases = [
        ("(-9223372036854775807 - 1)", "-9223372036854775808"),
        ("9223372036854775807", "9223372036854775807"),
        ("0", "0"),
        ("-1", "-1"),
        ("1", "1"),
        ("9", "9"),
        ("10", "10"),
        ("-10", "-10"),
        ("1000000000000", "1000000000000"),
    ];
    let mut body = String::new();
    for (index, (value, _)) in cases.iter().enumerate() {
        body.push_str(&format!("let text{index}=convert({value});"));
    }
    for (index, (_, expected)) in cases.iter().enumerate() {
        body.push_str(&format!(
            "if text{index}!=\"{expected}\"{{return \"wrong digits\";}}"
        ));
    }
    body.push_str("return text0+\"|\"+text1+\"|\"+text2;");
    let expected = "-9223372036854775808|9223372036854775807|0";
    let printed = "-9223372036854775808|9223372036854775807";
    let original = format!(
        "var calls:Int=0;\nfn convert(value:Int)->String{{calls+=1;return value.toStr();}}\nfn stringentry()->String{{{body}}}\nfn main()->Int{{let result=stringentry();if result!=\"{expected}\" || calls!={}{{return 0;}}__inrt_print_int((-9223372036854775807 - 1));__inrt_print(\"|\");__inrt_print_int(9223372036854775807);return 42;}}",
        cases.len()
    );
    let canonical = crate::in_canonical::canonicalize_in_source(&original).unwrap();
    for text in [original.as_str(), canonical.as_str()] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path("native-integer-string.in");
            let binary = temp_path("native-integer-string");
            fs::write(&source, text).unwrap();
            let mut request = default_request(
                source.clone(),
                CompileTarget::Jit,
                Some("stringentry"),
                None,
            );
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{profile:?} {report:?}");
            assert_eq!(report.eval_result, Some(EvalValue::Str(expected.into())));
            request.target = CompileTarget::Native;
            request.entry = Some("main".into());
            request.out = Some(binary.clone());
            let report = compile_owned(&request);
            assert!(
                report.success && report.degradations.is_empty(),
                "{profile:?} {report:?}"
            );
            let output = std::process::Command::new(&binary).output().unwrap();
            assert_eq!(output.status.code(), Some(42), "{profile:?}: {output:?}");
            assert_eq!(output.stdout, printed.as_bytes(), "{profile:?}");
            fs::remove_file(binary).unwrap();
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_inferred_globals_preserve_values_and_constant_chains() {
    let original = "const selected=alias;\nconst alias=prefix;\nconst prefix=\"λ\";\nvar word=\"雪\";\nvar enabled=true;\nvar ratio=1.5;\nvar values=[20,22];\nfn stringentry()->String{return selected+\"|\"+word;}\nfn floatentry()->Float{return ratio;}\nfn main()->Int{if enabled && ratio==1.5 && values[0]+values[1]==42 && stringentry()==\"λ|雪\"{return 42;}return 0;}";
    let canonical = crate::in_canonical::canonicalize_in_source(original).unwrap();
    for text in [original, canonical.as_str()] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path("inferred-global-values.in");
            fs::write(&source, text).unwrap();
            let mut request = default_request(
                source.clone(),
                CompileTarget::Jit,
                Some("stringentry"),
                None,
            );
            request.profile = profile;
            for (entry, expected) in [
                ("stringentry", EvalValue::Str("λ|雪".into())),
                ("floatentry", EvalValue::Float(1.5)),
                ("main", EvalValue::Int(42)),
            ] {
                request.entry = Some(entry.into());
                let report = compile_owned(&request);
                assert!(report.success, "{entry} {profile:?} {text}: {report:?}");
                assert_eq!(report.eval_result, Some(expected), "{entry} {profile:?}");
            }
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                let binary = temp_path("inferred-global-values");
                request.target = CompileTarget::Native;
                request.out = Some(binary.clone());
                let report = compile_owned(&request);
                assert!(
                    report.success && report.degradations.is_empty(),
                    "{profile:?} {text}: {report:?}"
                );
                let output = std::process::Command::new(&binary).output().unwrap();
                assert_eq!(output.status.code(), Some(42), "{profile:?}: {output:?}");
                fs::remove_file(binary).unwrap();
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
fn owned_macos_x86_jit_decodes_results_and_recreates_runtime_state() {
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        for (extension, text, expected) in [
            (
                "in",
                "var state:Int=41;\nfn main()->Int{state=state+1;return state;}",
                Some(EvalValue::Int(42)),
            ),
            ("in", "fn main()->Int{return 43;}", Some(EvalValue::Int(43))),
            (
                "in",
                "var state:Int=41;\nfn main()->Int{state=state+1;return state;}",
                Some(EvalValue::Int(42)),
            ),
            (
                "in",
                "fn main()->Bool{return true;}",
                Some(EvalValue::Bool(true)),
            ),
            (
                "in",
                "fn main()->Float{return 1.25+2.5;}",
                Some(EvalValue::Float(3.75)),
            ),
            ("in", "fn main()->void{return;}", None),
            (
                "rs",
                "struct Point{x:i64} fn make()->Point{Point{x:42}} fn main()->i64{make().x}",
                Some(EvalValue::Int(42)),
            ),
        ] {
            let path = temp_path(&format!("macos-x86-public-jit.{extension}"));
            fs::write(&path, text).unwrap();
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            fs::remove_file(path).unwrap();
            assert!(report.success, "{profile:?}/{text}: {report:?}");
            assert_eq!(
                report.reason_code.as_deref(),
                Some("jit-executed"),
                "{report:?}"
            );
            assert_eq!(
                report.eval_result, expected,
                "{profile:?}/{text}: {report:?}"
            );
        }
    }
    // Enabling in-memory execution must not advertise native artifact support.
    assert!(!crate::native_emit::lower::host_supports_native_subset());
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_global_initializers_snapshot_earlier_scalar_and_string_values() {
    let original = r#"var word:String="λ雪";
var sentinel:Int=42;
var selected:String=word;
var original:Int=20;
var copied:Int=original;
var flag:Bool=true;
var copiedflag:Bool=flag;
var number:Float=1.5;
var copiednumber:Float=number;
fn stringentry()->String{word="changed";return selected;}
fn main()->Int{word="changed";original=1;flag=false;number=2.5;if selected!="λ雪" || word!="changed" || copied!=20 || !copiedflag || copiednumber!=1.5 || sentinel!=42{return 0;}return 42;}
"#;
    let canonical = crate::in_canonical::canonicalize_in_source(original).unwrap();
    for text in [original, canonical.as_str()] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path("initial-global-snapshots.in");
            fs::write(&source, text).unwrap();
            let mut request = default_request(
                source.clone(),
                CompileTarget::Jit,
                Some("stringentry"),
                None,
            );
            request.profile = profile;
            for (entry, expected) in [
                ("stringentry", EvalValue::Str("λ雪".into())),
                ("main", EvalValue::Int(42)),
            ] {
                request.entry = Some(entry.into());
                let report = compile_owned(&request);
                assert!(report.success, "{profile:?}/{entry}: {report:?}");
                assert_eq!(report.eval_result, Some(expected), "{profile:?}/{entry}");
            }
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                let binary = temp_path("initial-global-snapshots");
                request.target = CompileTarget::Native;
                request.out = Some(binary.clone());
                let report = compile_owned(&request);
                assert!(
                    report.success && report.degradations.is_empty(),
                    "{profile:?}: {report:?}"
                );
                assert_eq!(
                    std::process::Command::new(&binary).status().unwrap().code(),
                    Some(42)
                );
                fs::remove_file(binary).unwrap();
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_array_initializers_snapshot_earlier_scalar_and_string_values() {
    let original = r#"var word:String="λ雪";
var seed:Int=20;
var flag:Bool=true;
var number:Float=1.5;
var words:[[String]]=[[word,""]];
var values:[Int]=[seed,22];
var flags:[[Bool]]=[[flag]];
var numbers:[[Float]]=[[number]];
var sentinel:Int=42;
fn stringentry()->String{word="changed";return words[0][0];}
fn main()->Int{word="changed";seed=1;flag=false;number=2.5;if words[0][0]!="λ雪" || words[0][1]!="" || values[0]+values[1]!=42 || !flags[0][0] || numbers[0][0]!=1.5 || sentinel!=42{return 0;}values[0]=21;if seed!=1 || values[0]!=21{return 0;}return 42;}
"#;
    let canonical = crate::in_canonical::canonicalize_in_source(original).unwrap();
    for text in [original, canonical.as_str()] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path("array-initial-snapshots.in");
            fs::write(&source, text).unwrap();
            let mut request = default_request(
                source.clone(),
                CompileTarget::Jit,
                Some("stringentry"),
                None,
            );
            request.profile = profile;
            for (entry, expected) in [
                ("stringentry", EvalValue::Str("λ雪".into())),
                ("main", EvalValue::Int(42)),
            ] {
                request.entry = Some(entry.into());
                let report = compile_owned(&request);
                assert!(report.success, "{profile:?}/{entry}: {report:?}");
                assert_eq!(report.eval_result, Some(expected), "{profile:?}/{entry}");
            }
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                let binary = temp_path("array-initial-snapshots");
                request.target = CompileTarget::Native;
                request.out = Some(binary.clone());
                let report = compile_owned(&request);
                assert!(
                    report.success && report.degradations.is_empty(),
                    "{profile:?}: {report:?}"
                );
                assert_eq!(
                    std::process::Command::new(&binary).status().unwrap().code(),
                    Some(42)
                );
                fs::remove_file(binary).unwrap();
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_declared_function_aliases_preserve_overrides_and_exact_collisions() {
    for original in [
        "var calls:Int=0;\nfn env-temp-dir()->Int{calls+=1;return 42;}\nfn main()->Int{let result=env_temp_dir();if calls!=1{return 0;}return result;}",
        "fn answer-name-more()->Int{return 42;}\nfn main()->Int{return answer_name-more();}",
        "fn answer-name()->Int{return 0;}\nfn answer_name()->Int{return 42;}\nfn main()->Int{return answer_name();}",
    ] {
        let canonical = crate::in_canonical::canonicalize_in_source(original).unwrap();
        for text in [original, canonical.as_str()] {
            for profile in [
                crate::emit_profile::EmitProfile::Default,
                crate::emit_profile::EmitProfile::Lean,
                crate::emit_profile::EmitProfile::Harden,
            ] {
                let source = temp_path("function-alias.in");
                fs::write(&source, text).unwrap();
                let mut request =
                    default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(report.success, "{profile:?} {text}: {report:?}");
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(42)),
                    "{profile:?} {text}"
                );
                fs::remove_file(source).unwrap();
            }
        }
    }
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_aliased_incompatible_wrapper_declarations_remain_refused() {
    let source = temp_path("aliased-wrapper-contract.in");
    fs::write(
        &source,
        "extern rust fn env-temp-dir()->Float;\nfn main()->Float{return env_temp_dir();}\n",
    )
    .unwrap();
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        let mut request = default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
        request.profile = profile;
        let report = compile_owned(&request);
        assert!(!report.success, "{profile:?}: {report:?}");
        assert!(
            report
                .reason
                .as_deref()
                .unwrap_or_default()
                .contains("incompatible"),
            "{profile:?}: {report:?}"
        );
    }
    fs::remove_file(source).unwrap();
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_defined_intrinsics_keep_effects_and_override_inline_and_host_calls() {
    let original = "var calls:Int=0;\nfn env-temp-dir()->Int{calls+=1;return 42;}\nfn process-run(value:Int)->Int{calls+=1;return value;}\nfn str-len(value:Int)->Int{calls+=1;return value;}\nfn vector-clear(value:Int)->Int{calls+=1;return value;}\nfn main()->Int{if env_temp_dir()!=42 || process_run(42)!=42 || str_len(42)!=42 || vector_clear(42)!=42 || calls!=4{return 0;}return 42;}";
    let canonical = crate::in_canonical::canonicalize_in_source(original).unwrap();
    for text in [original, canonical.as_str()] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path("defined-intrinsic-override.in");
            fs::write(&source, text).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{profile:?}: {report:?}");
            assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{profile:?}");
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                let binary = temp_path("defined-intrinsic-override");
                request.target = CompileTarget::Native;
                request.out = Some(binary.clone());
                let report = compile_owned(&request);
                assert!(
                    report.success && report.degradations.is_empty(),
                    "{profile:?}: {report:?}"
                );
                assert_eq!(
                    std::process::Command::new(&binary).status().unwrap().code(),
                    Some(42)
                );
                fs::remove_file(binary).unwrap();
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_string_array_globals_preserve_nested_values_and_mutable_slots() {
    let original = r#"var before:Int=20;
var words:[String]=["λ","雪",""];
var nested:[[String]]=[["left","right"],["tail"]];
var after:Int=22;
fn stringentry()->String{return nested[1][0];}
fn main()->Int{if before+after!=42 || words[0]!="λ" || words[1]!="雪" || words[2]!="" || nested[0][1]!="right" || stringentry()!="tail"{return 0;}words[0]="changed";if words[0]=="changed" && words[1]=="雪"{return 42;}return 0;}"#;
    let canonical = crate::in_canonical::canonicalize_in_source(original).unwrap();
    for text in [original, canonical.as_str()] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path("string-array-globals.in");
            fs::write(&source, text).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{profile:?} {text}: {report:?}");
            assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{profile:?}");
            request.entry = Some("stringentry".into());
            let report = compile_owned(&request);
            assert!(report.success, "{profile:?}: {report:?}");
            assert_eq!(report.eval_result, Some(EvalValue::Str("tail".into())));
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                let binary = temp_path("string-array-globals");
                request.entry = Some("main".into());
                request.target = CompileTarget::Native;
                request.out = Some(binary.clone());
                let report = compile_owned(&request);
                assert!(
                    report.success && report.degradations.is_empty(),
                    "{profile:?}: {report:?}"
                );
                assert_eq!(
                    std::process::Command::new(&binary).status().unwrap().code(),
                    Some(42)
                );
                fs::remove_file(binary).unwrap();
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_string_array_globals_return_embedded_nul_payloads() {
    let expected = "λ\0雪";
    let original =
        format!("var words:[String]=[\"{expected}\",\"\"];\nfn main()->String{{return words[0];}}");
    let canonical = crate::in_canonical::canonicalize_in_source(&original).unwrap();
    for text in [original.as_str(), canonical.as_str()] {
        let source = temp_path("string-array-nul.in");
        fs::write(&source, text).unwrap();
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{profile:?} {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Str(expected.into())),
                "{profile:?}"
            );
        }
        fs::remove_file(source).unwrap();
    }
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_rust_string_array_statics_execute_reads() {
    let source = temp_path("rust-string-array-static.rs");
    fs::write(&source,r#"static WORDS: [&str;2]=["λ","雪"]; fn main()->i64{if WORDS[0]=="λ" && WORDS[1]=="雪"{return 42;}return 0;}"#).unwrap();
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        let mut request = default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
        request.profile = profile;
        let report = compile_owned(&request);
        assert!(report.success, "{profile:?} {report:?}");
        assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{profile:?}");
    }
    fs::remove_file(source).unwrap();
}

#[test]
fn owned_quoted_catch_patterns_preserve_original_and_canonical_execution() {
    if !super::jit::host_supports_jit() {
        return;
    }
    for literal in [r#""a{b""#, r#""a}b""#, r#""escaped\"{,}雪""#] {
        let original = format!(
            "fn main()->Int {{try {{throw {literal};}} catch \"different {{ pattern\" {{return 1;}}\n catch ({literal}) {{return 42;}} catch _ {{return 0;}}}}\n"
        );
        let canonical = crate::in_canonical::canonicalize_in_source(&original).unwrap();
        for text in [original.as_str(), canonical.as_str()] {
            let source = temp_path("quoted-catch-boundary.in");
            fs::write(&source, text).unwrap();
            for profile in [
                crate::emit_profile::EmitProfile::Default,
                crate::emit_profile::EmitProfile::Lean,
                crate::emit_profile::EmitProfile::Harden,
            ] {
                let mut request =
                    default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(report.success, "{profile:?}: {text}: {report:?}");
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(42)),
                    "{profile:?}: {text}"
                );
            }
            fs::remove_file(source).unwrap();
        }
    }
}
#[test]
fn owned_for_headers_preserve_quoted_braces_and_iterator_evaluation() {
    if !super::jit::host_supports_jit() {
        return;
    }
    for original in [
        r#"fn main()->Int{let count=0;for text in ["a{b","雪}c"] {if text=="a{b" || text=="雪}c"{count=count+1;}}return count+40;}"#,
        r#"var calls:Int=0;
fn values(text:String)->[Int]{calls=calls+1;if text=="λ\"{雪}"{return [20,22];}return [0,0];}
fn main()->Int{let sum=0;for value in values("λ\"{雪}") {sum=sum+value;}if calls==1{return sum;}return 0;}"#,
    ] {
        let canonical = crate::in_canonical::canonicalize_in_source(original).unwrap();
        for (form, text) in [("original", original), ("canonical", canonical.as_str())] {
            for profile in [
                crate::emit_profile::EmitProfile::Default,
                crate::emit_profile::EmitProfile::Lean,
                crate::emit_profile::EmitProfile::Harden,
            ] {
                let source = temp_path("for-header-values.in");
                fs::write(&source, text).unwrap();
                let mut request =
                    default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
                request.profile = profile;
                let report = compile_owned(&request);
                fs::remove_file(source).unwrap();
                assert!(report.success, "{form}/{profile:?}/{text}: {report:?}");
                assert_eq!(
                    report.reason_code.as_deref(),
                    Some("jit-executed"),
                    "{report:?}"
                );
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(42)),
                    "{form}/{profile:?}/{text}: {report:?}"
                );
            }
        }
    }
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_whole_struct_matches_copy_values_and_preserve_guard_scopes() {
    for original in [
        r#"struct Packet{Int x;Float weight;Bool ready;String label}
fn main()->Int{let p:Packet=Packet{x:20,weight:1.5,ready:true,label:"λ雪"};match p {whole {p.x=0;p.label="changed";if whole.x==20 && whole.weight==1.5 && whole.ready && whole.label=="λ雪"{return whole.x+22;}return 0;}}return 0;}"#,
        r#"struct Packet{Int x;Float weight;Bool ready;String label}
var calls:Int=0;
fn make()->Packet{calls+=1;return Packet{x:20,weight:1.5,ready:true,label:"λ雪"};}
fn reject(value:Packet)->Bool{calls+=10;return false;}
fn main()->Int{let whole:Int=999;let result:Int=0;match make(){whole if reject(whole){return 0;}whole {if whole.weight==1.5 && whole.ready && whole.label=="λ雪"{result=whole.x+22;}}}if whole!=999 || calls!=11{return 0;}return result;}"#,
    ] {
        let canonical = crate::in_canonical::canonicalize_in_source(original).unwrap();
        for text in [original, canonical.as_str()] {
            let source = temp_path("whole-struct-match.in");
            fs::write(&source, text).unwrap();
            for profile in [
                crate::emit_profile::EmitProfile::Default,
                crate::emit_profile::EmitProfile::Lean,
                crate::emit_profile::EmitProfile::Harden,
            ] {
                let mut request =
                    default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(
                    report.success && report.degradations.is_empty(),
                    "{profile:?}: {report:?}"
                );
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(42)),
                    "{profile:?}: {text}"
                );
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                {
                    let binary = temp_path("whole-struct-match-native");
                    request.target = CompileTarget::Native;
                    request.out = Some(binary.clone());
                    let report = compile_owned(&request);
                    assert!(
                        report.success && report.degradations.is_empty(),
                        "{profile:?}: {report:?}"
                    );
                    assert_eq!(
                        std::process::Command::new(&binary).status().unwrap().code(),
                        Some(42)
                    );
                    fs::remove_file(binary).unwrap();
                }
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_canonical_closures_preserve_typed_values_and_nested_calls() {
    for original in [
        "fn main()->Int{let f=fn(value:Float)->Float{let copy=value;return copy;};if f(1.5)==1.5{return 42;}return 0;}",
        "fn main()->Int{let f=fn()->Int{let inner=fn(value:Int)->Int{return value+1;};return inner(41);};return f();}",
        "fn main()->Int{let value:Int=999;let f=fn(value:Int)->Int{return value;};return f(42);}",
        "fn main()->Int{return (fn(value:Int)->Int{return value;})(42);}",
        "fn main()->Int{let f=fn(flag:Bool,text:String)->Int{if flag && text==\"λ雪\"{return 42;}return 0;};return f(true,\"λ雪\");}",
        "var calls:Int=0;\nfn main()->Int{let f=fn()->void{calls=42;return;};f();return calls;}",
        "fn main()->Int{return fn(value:Int)->Int{return value;}(42);}",
    ] {
        let canonical = crate::in_canonical::canonicalize_in_source(original).unwrap();
        for text in [original, canonical.as_str()] {
            let source = temp_path("canonical-closure.in");
            fs::write(&source, text).unwrap();
            for profile in [
                crate::emit_profile::EmitProfile::Default,
                crate::emit_profile::EmitProfile::Lean,
                crate::emit_profile::EmitProfile::Harden,
            ] {
                let mut request =
                    default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(
                    report.success && report.degradations.is_empty(),
                    "{profile:?}: {report:?}"
                );
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(42)),
                    "{profile:?}: {text}"
                );
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn owned_scalar_array_struct_fields_preserve_layout_lifetime_and_effects() {
    for original in [
        "struct Holder{[Int] items}\nfn main()->Int{let h=Holder{items:[20,22]};return h.items[0]+h.items[1];}",
        "struct Holder{Int before;[Int] items;Int after}\nfn main()->Int{let h=Holder{before:20,items:[],after:22};if array-len(h.items)!=0{return 0;}return h.before+h.after;}",
        "struct Holder{Int before;[Int] items;Int after}\nfn main()->Int{let h=Holder{before:10,items:[20],after:12};return h.before+h.items[0]+h.after;}",
        "struct Holder{Int before;[Int] items;Int after}\nfn main()->Int{let h=Holder{before:10,items:[1,2,3],after:26};return h.before+h.items[0]+h.items[1]+h.items[2]+h.after;}",
        "struct Holder{Int before;[Int] items;Int after}\nstruct Outer{Int before;Holder holder;Int after}\nfn main()->Int{let h=Outer{before:1,holder:Holder{before:2,items:[20,16],after:2},after:1};return h.before+h.holder.before+h.holder.items[0]+h.holder.items[1]+h.holder.after+h.after;}",
        "struct Holder{[Int] items}\nfn id(items:[Int])->[Int]{return items;}\nfn sum(items:[Int])->Int{return items[0]+items[1];}\nfn main()->Int{let h=Holder{items:[20,22]};let items=id(h.items);return sum(items);}",
        "struct Holder{Int before;[Int] items;Int after}\nfn id(value:Holder)->Holder{return value;}\nfn make()->Holder{let value=Holder{before:1,items:[20,20],after:1};return id(value);}\nfn main()->Int{let first=make();let second=make();return first.before+first.items[0]+first.items[1]+first.after+second.items[0]-20;}",
        "struct Holder{Int before;[Int] items;Int after}\nfn main()->Int{let h=Holder{before:10,items:[0],after:12};h.items=[20];return h.before+h.items[0]+h.after;}",
        "struct Holder{Int before;[Int] items;Int after}\nfn Holder-replace(self:Holder,items:[Int])->Int{self.items=items;return 0;}\nfn main()->Int{let h=Holder{before:10,items:[0],after:12};h.replace([20]);return h.before+h.items[0]+h.after;}",
        "struct Holder{[Int] items}\nfn main()->Int{let values:[Int]=[0,22];let h=Holder{items:values};values[0]=20;let alias=h.items;alias[1]=22;return h.items[0]+h.items[1];}",
        "struct Holder{Int before;[Int] items;Int after}\nvar calls:Int=0;\nfn next()->Int{calls+=1;return 20;}\nfn main()->Int{let h=Holder{before:1,items:[next(),20],after:1};if calls!=1{return 0;}return h.before+h.items[0]+h.items[1]+h.after;}",
        "struct Holder{[Int] items}\nfn fail()->[Int]{throw 9;return [0];}\nfn main()->Int{let h=Holder{items:[20,22]};try{h.items=fail();return 0;}catch 9{return h.items[0]+h.items[1];}return 0;}",
        "struct Holder{[Bool] flags;[Float] amounts;[String] words;Int after}\nfn main()->Int{let h=Holder{flags:[true,false],amounts:[1.5,2.5],words:[\"λ雪\",\"\"],after:42};if !h.flags[0] || h.flags[1] || h.amounts[0]!=1.5 || h.amounts[1]!=2.5 || h.words[0]!=\"λ雪\" || h.words[1]!=\"\"{return 0;}return h.after;}",
        "struct Holder{[Int] items}\nfn values(h:Holder)->[Int]{return h.items;}\nfn make()->[Int]{let h=Holder{items:[20,22]};return values(h);}\nfn main()->Int{let items=make();return items[0]+items[1];}",
        "struct Holder{Int x;[Int] items;Int y}\nfn total(a:Int,b:Int,c:Int,d:Int,e:Int,f:Int,g:Int,h:Holder,z:Int)->Int{return a+b+c+d+e+f+g+h.x+h.items[0]+h.items[1]+h.y+z;}\nfn main()->Int{return total(1,1,1,1,1,1,1,Holder{x:1,items:[20,12],y:1},1);}",
        "struct Holder{[Int] items}\nvar trace:Int=0;\nfn first()->Int{trace=trace*10+1;return 1;}\nfn fail()->Int{trace=trace*10+2;throw 9;}\nfn last()->Int{trace=999;return 0;}\nfn main()->Int{let h=Holder{items:[20,22]};try{h.items=[first(),fail(),last()];return 0;}catch 9{if trace==12{return h.items[0]+h.items[1];}}return 0;}",
        "class Holder{flags:[Bool];amounts:[Float];words:[String];fn change()->Int{flags[0]=true;amounts[0]=2.5;words[0]=\"λ雪\";return 0;}}\nfn main()->Int{let h=Holder{flags:[false],amounts:[0.0],words:[\"\"]};h.change();if h.flags[0] && h.amounts[0]==2.5 && h.words[0]==\"λ雪\"{return 42;}return 0;}",
        "struct Holder{[Int] items}\nfn main()->Int{let h=Holder{items:if true{[20,22]}else{[0]}};let alias=h.items;h.items={let x=40;[x,2]};alias[0]=0;return h.items[0]+h.items[1];}",
        "class Holder{items:[Int];fn index()->Int{items=[0];return 0;}}\nfn main()->Int{let h=Holder{items:[42]};return h.items[h.index()];}",
    ] {
        let canonical = crate::in_canonical::canonicalize_in_source(original).unwrap();
        for text in [original, canonical.as_str()] {
            let source = temp_path("array-struct-fields.in");
            fs::write(&source, text).unwrap();
            for profile in [
                crate::emit_profile::EmitProfile::Default,
                crate::emit_profile::EmitProfile::Lean,
                crate::emit_profile::EmitProfile::Harden,
            ] {
                let mut request =
                    default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(
                    report.success && report.degradations.is_empty(),
                    "{profile:?}/{text}: {report:?}"
                );
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(42)),
                    "{profile:?}/{text}: {report:?}"
                );
                let binary = temp_path("array-struct-fields-native");
                request.target = CompileTarget::Native;
                request.out = Some(binary.clone());
                let report = compile_owned(&request);
                assert!(
                    report.success && report.degradations.is_empty(),
                    "{profile:?}/{text}: {report:?}"
                );
                assert_eq!(
                    std::process::Command::new(&binary).status().unwrap().code(),
                    Some(42),
                    "{profile:?}/{text}"
                );
                fs::remove_file(binary).unwrap();
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
fn canonical_components_preserve_full_native_metadata_sidecars() {
    let original = r#"component Services {
 target "aarch64-unknown-none"
 deterministic true
 checkpoint full
 import first: Reader
 import second: Writer
 export public-reader: Reader
 export public-writer: Writer
 capability console: DebugConsole(write)
 capability memory: PhysicalMemory(discover, map, protect)
}
interface Reader {
 fn read()->Int
}
interface Writer {
 fn write(value:Int)->void
}
fn main()->Int{return 42;}
"#;
    let canonical = crate::in_canonical::canonicalize_in_source(original).unwrap();
    let before = crate::in_lang_parse::parse_in_source(original).unwrap();
    let after = crate::in_lang_parse::parse_in_source(&canonical).unwrap();
    assert_eq!(before, after, "{canonical}");
    assert!(
        after
            .decls
            .iter()
            .any(|decl| matches!(decl, Decl::Component { name, .. } if name == "Services"))
    );
    let mut baseline: Option<serde_json::Value> = None;
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        for text in [original, canonical.as_str()] {
            let source = temp_path("canonical-component.in");
            let artifact = temp_path("canonical-component.o");
            let metadata = artifact.with_extension("component-metadata.json");
            fs::write(&source, text).unwrap();
            let mut request = default_request(
                source.clone(),
                CompileTarget::Native,
                Some("main"),
                Some(artifact.clone()),
            );
            request.target_triple = Some("aarch64-unknown-none".into());
            request.linkage = NativeLinkage::StaticLib;
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(
                report.success && report.degradations.is_empty(),
                "{profile:?}: {report:?}"
            );
            let bytes = fs::read(&artifact).unwrap();
            assert_eq!(&bytes[..4], b"\x7fELF");
            assert_eq!(u16::from_le_bytes([bytes[16], bytes[17]]), 1);
            assert_eq!(u16::from_le_bytes([bytes[18], bytes[19]]), 183);
            let value: serde_json::Value =
                serde_json::from_slice(&fs::read(&metadata).expect("component metadata sidecar"))
                    .unwrap();
            assert_eq!(value["component"], "Services");
            assert_eq!(value["target"], "aarch64-unknown-none");
            assert_eq!(value["entry"], "main");
            assert_eq!(value["deterministic"], true);
            assert_eq!(value["checkpoint"], "full");
            assert_eq!(
                value["imports"],
                serde_json::json!([
                    {"name":"first", "interface":"Reader"},
                    {"name":"second", "interface":"Writer"}
                ])
            );
            assert_eq!(
                value["exports"],
                serde_json::json!([
                    {"name":"public-reader", "interface":"Reader"},
                    {"name":"public-writer", "interface":"Writer"}
                ])
            );
            let capabilities = serde_json::json!([
                {"name":"console", "capability_type":"DebugConsole", "args":["write"]},
                {"name":"memory", "capability_type":"PhysicalMemory", "args":["discover","map","protect"]}
            ]);
            assert_eq!(value["capabilities_required"], capabilities);
            assert_eq!(value["capabilities_exported"], capabilities);
            if let Some(expected) = &baseline {
                assert_eq!(&value, expected, "{profile:?}: {text}");
            } else {
                baseline = Some(value);
            }
            fs::remove_file(source).unwrap();
            fs::remove_file(&artifact).unwrap();
            fs::remove_file(metadata).unwrap();
            let _ = fs::remove_file(artifact.with_extension("abi.json"));
        }
    }
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_structured_producer_field_projections_preserve_values_and_effects() {
    for original in [
        // Both condition directions select the array header from the chosen producer.
        #[cfg(target_arch = "aarch64")]
        "struct Holder{[Int] items}\nfn main()->Int{let first=(if true{Holder{items:[20,22]}}else{Holder{items:[0]}}).items;let second=(if false{Holder{items:[0]}}else{Holder{items:[20,22]}}).items;return first[0]+second[1];}",
        // The projection crosses nested nominal layout and retains adjacent fields.
        #[cfg(target_arch = "aarch64")]
        "struct Inner{Int before;[Int] items;Int after}\nstruct Outer{Int before;Inner inner;Int after}\nfn main()->Int{let values=(if true{Outer{before:1,inner:Inner{before:2,items:[20,22],after:3},after:4}}else{Outer{before:0,inner:Inner{before:0,items:[0],after:0},after:0}}).inner.items;return values[0]+values[1];}",
        // Scalar/String fields share the same root preservation rule.
        "struct Entry{Int value;String text;Bool ready;Float weight}\nfn main()->Int{let value=(if true{Entry{value:42,text:\"λ雪\",ready:true,weight:1.5}}else{Entry{value:0,text:\"wrong\",ready:false,weight:0.0}}).value;let text=(if false{Entry{value:0,text:\"wrong\",ready:false,weight:0.0}}else{Entry{value:42,text:\"λ雪\",ready:true,weight:1.5}}).text;if text==\"λ雪\"{return value;}return 0;}",
        // A block producer keeps its lexical locals and evaluates once.
        #[cfg(target_arch = "aarch64")]
        "struct Holder{[Int] items}\nvar calls:Int=0;\nfn make()->Holder{calls+=1;return Holder{items:[20,21]};}\nfn main()->Int{let values=({let local=make();local}).items;return values[0]+values[1]+calls;}",
        // Match-value producer only evaluates the selected arm.
        #[cfg(target_arch = "aarch64")]
        "struct Holder{[Int] items}\nvar calls:Int=0;\nfn make()->Holder{calls+=1;return Holder{items:[20,21]};}\nfn fail()->Holder{throw 9;return Holder{items:[0]};}\nfn main()->Int{let values=(match 1{0 -> {fail()} _ -> {make()}}).items;return values[0]+values[1]+calls;}",
        // Every constructor field runs, including unprojected siblings; the
        // unselected conditional branch must not run or throw.
        #[cfg(target_arch = "aarch64")]
        "struct Holder{Int before;[Int] items;Int after}\nvar calls:Int=0;\nfn before()->Int{calls=calls*10+1;return 0;}\nfn after()->Int{calls=calls*10+2;return 0;}\nfn fail()->Holder{throw 9;return Holder{before:0,items:[0],after:0};}\nfn main()->Int{let values=(if true{Holder{before:before(),items:[20,22],after:after()}}else{fail()}).items;if calls!=12{return 0;}return values[0]+values[1];}",
        // A throwing selected producer cannot commit a field replacement.
        #[cfg(target_arch = "aarch64")]
        "struct Holder{[Int] items}\nfn fail()->Holder{throw 9;return Holder{items:[0]};}\nfn main()->Int{let saved=Holder{items:[20,22]};try{saved.items=(if true{fail()}else{Holder{items:[0]}}).items;return 0;}catch 9{return saved.items[0]+saved.items[1];}return 0;}",
    ] {
        let canonical = crate::in_canonical::canonicalize_in_source(original).unwrap();
        for text in [original, canonical.as_str()] {
            let source = temp_path("producer-field-projection.in");
            fs::write(&source, text).unwrap();
            for profile in [
                crate::emit_profile::EmitProfile::Default,
                crate::emit_profile::EmitProfile::Lean,
                crate::emit_profile::EmitProfile::Harden,
            ] {
                let mut request =
                    default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(
                    report.success && report.degradations.is_empty(),
                    "{profile:?}: {report:?}"
                );
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(42)),
                    "{profile:?}: {text}"
                );
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                {
                    let artifact = temp_path("producer-field-projection-native");
                    request.target = CompileTarget::Native;
                    request.out = Some(artifact.clone());
                    let report = compile_owned(&request);
                    assert!(
                        report.success && report.degradations.is_empty(),
                        "{profile:?}: {report:?}"
                    );
                    assert_eq!(
                        std::process::Command::new(&artifact)
                            .status()
                            .unwrap()
                            .code(),
                        Some(42)
                    );
                    fs::remove_file(&artifact).unwrap();
                    let _ = fs::remove_file(artifact.with_extension("abi.json"));
                }
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_nested_scalar_leaf_stores_preserve_receivers_types_and_effects() {
    for original in [
        "struct Inner{Int value}\nstruct Outer{Int before;Inner inner;Int after}\nfn main()->Int{let value=Outer{before:10,inner:Inner{value:0},after:12};value.inner.value=20;return value.before+value.inner.value+value.after;}",
        // Implicit receiver field roots must retain the complete nested path.
        "struct Inner{Int value}\nclass Outer{before:Int;inner:Inner;after:Int;fn change()->Int{inner.value=20;return 0;}}\nfn main()->Int{let value=Outer{before:10,inner:Inner{value:0},after:12};value.change();return value.before+value.inner.value+value.after;}",
        "struct Inner{Bool ready;Float weight;String text}\nstruct Outer{Int before;Inner inner;Int after}\nfn main()->Int{let value=Outer{before:20,inner:Inner{ready:false,weight:0.0,text:\"wrong\"},after:22};value.inner.ready=true;value.inner.weight=1.5;value.inner.text=\"λ雪\";if value.inner.ready && value.inner.weight==1.5 && value.inner.text==\"λ雪\"{return value.before+value.after;}return 0;}",
        "struct Inner{Int value}\nstruct Outer{Inner inner}\nvar calls:Int=0;\nfn next()->Int{calls+=1;return 41;}\nfn main()->Int{let value=Outer{inner:Inner{value:0}};value.inner.value=next();return value.inner.value+calls;}",
        "struct Inner{Int value}\nstruct Outer{Inner inner}\nfn fail()->Int{throw 9;return 0;}\nfn main()->Int{let value=Outer{inner:Inner{value:42}};try{value.inner.value=fail();return 0;}catch 9{return value.inner.value;}return 0;}",
        "struct Inner{Int value}\nstruct Outer{Inner inner}\nvar value:Int=999;\nfn original()->Int{return value;}\nfn main()->Int{let value=Outer{inner:Inner{value:0}};value.inner.value=42;if original()!=999{return 0;}return value.inner.value;}",
    ] {
        let canonical = crate::in_canonical::canonicalize_in_source(original).unwrap();
        for text in [original, canonical.as_str()] {
            let source = temp_path("nested-leaf-store.in");
            fs::write(&source, text).unwrap();
            for profile in [
                crate::emit_profile::EmitProfile::Default,
                crate::emit_profile::EmitProfile::Lean,
                crate::emit_profile::EmitProfile::Harden,
            ] {
                let mut request =
                    default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(
                    report.success && report.degradations.is_empty(),
                    "{profile:?}: {report:?}"
                );
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(42)),
                    "{profile:?}: {text}"
                );
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                {
                    let artifact = temp_path("nested-leaf-store-native");
                    request.target = CompileTarget::Native;
                    request.out = Some(artifact.clone());
                    let report = compile_owned(&request);
                    assert!(
                        report.success && report.degradations.is_empty(),
                        "{profile:?}: {report:?}"
                    );
                    assert_eq!(
                        std::process::Command::new(&artifact)
                            .status()
                            .unwrap()
                            .code(),
                        Some(42)
                    );
                    fs::remove_file(&artifact).unwrap();
                    let _ = fs::remove_file(artifact.with_extension("abi.json"));
                }
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_raw_native_calls_preserve_scalar_abi_order_and_wrappers() {
    for text in [
        "fn answer()->Int{return 42;}\nfn main()->Int{return invoke-native(answer);}",
        "fn next(value:Int)->Int{return value+1;}\nfn main()->Int{let pointer:Int=next;return invoke_native1(pointer,41);}",
        "var calls:Int=0;\nfn add(a:Int,b:Int)->Int{return a+b;}\nfn pointer()->Int{calls=calls*10+1;return add;}\nfn first()->Int{calls=calls*10+2;return 20;}\nfn second()->Int{calls=calls*10+3;return 22;}\nfn main()->Int{let value=invoke-native2(pointer(),first(),second());if calls==123{return value;}return 0;}",
        "fn invoke(pointer:Int)->Int{return invoke-native(pointer);}\nfn invoke1(pointer:Int,value:Int)->Int{return invoke-native1(pointer,value);}\nfn answer()->Int{return 42;}\nfn next(value:Int)->Int{return value+1;}\nfn main()->Int{return invoke(answer)+invoke1(next,41)-42;}",
    ] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path("raw-native-call.in");
            fs::write(&source, text).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(
                report.success && report.degradations.is_empty(),
                "{text}: {report:?}"
            );
            assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{text}");
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                let binary = temp_path("raw-native-call");
                request.target = CompileTarget::Native;
                request.out = Some(binary.clone());
                let report = compile_owned(&request);
                assert!(
                    report.success && report.degradations.is_empty(),
                    "{text}: {report:?}"
                );
                assert_eq!(
                    std::process::Command::new(&binary).status().unwrap().code(),
                    Some(42)
                );
                fs::remove_file(binary).unwrap();
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[test]
fn owned_raw_native_calls_emit_freestanding_objects_and_refuse_bad_contracts() {
    let source = temp_path("raw-native-contract.in");
    let artifact = temp_path("raw-native-contract.o");
    for triple in ["x86_64-unknown-none", "aarch64-unknown-none"] {
        fs::write(
            &source,
            "fn answer()->Int{return 42;}\nfn main()->Int{return invoke-native(answer);}",
        )
        .unwrap();
        let mut request = default_request(
            source.clone(),
            CompileTarget::Native,
            Some("main"),
            Some(artifact.clone()),
        );
        request.target_triple = Some(triple.into());
        request.linkage = NativeLinkage::StaticLib;
        let report = compile_owned(&request);
        assert!(
            report.success && report.degradations.is_empty(),
            "{triple}: {report:?}"
        );
        assert_eq!(&fs::read(&artifact).unwrap()[..4], b"\x7fELF");
        for text in [
            "fn main()->Int{return invoke-native(0);}",
            "fn main()->Int{return invoke-native1(1,true);}",
            "fn main()->Int{return invoke-native2(1,42);}",
            "fn bad(value:Float)->Int{return 42;}\nfn main()->Int{return invoke-native1(bad,41);}",
            "fn bad(value:Int)->Int{throw 7;return value;}\nfn main()->Int{return invoke-native1(bad,42);}",
        ] {
            fs::write(&source, text).unwrap();
            fs::write(&artifact, b"preserve output").unwrap();
            let report = compile_owned(&request);
            assert!(!report.success, "{triple}/{text}: {report:?}");
            assert_eq!(fs::read(&artifact).unwrap(), b"preserve output");
        }
    }
    fs::remove_file(source).unwrap();
    fs::remove_file(artifact).unwrap();
}

#[test]
fn owned_word_port_io_emits_real_x86_instructions_and_checks_contracts() {
    let source = temp_path("word-port-io.in");
    let artifact = temp_path("word-port-io.o");
    fs::write(&source, "fn main()->Int{outw(0x3f8,42);return inw(0x3f8);}").unwrap();
    let mut request = default_request(
        source.clone(),
        CompileTarget::Native,
        Some("main"),
        Some(artifact.clone()),
    );
    request.target_triple = Some("x86_64-unknown-none".into());
    request.linkage = NativeLinkage::StaticLib;
    let report = compile_owned(&request);
    assert!(
        report.success && report.degradations.is_empty(),
        "{report:?}"
    );
    let bytes = fs::read(&artifact).unwrap();
    assert_eq!(&bytes[..4], b"\x7fELF");
    // Compile only: privileged port instructions must never execute on the host.
    assert!(
        bytes.windows(2).any(|pair| pair == [0x66, 0xef]),
        "missing OUT DX,AX"
    );
    assert!(
        bytes.windows(2).any(|pair| pair == [0x66, 0xed]),
        "missing IN AX,DX"
    );
    for name in ["inb", "inw", "inl", "outb", "outw", "outl"] {
        let output = name.starts_with("out");
        let invalid = if output {
            vec![
                format!("{name}(1);"),
                format!("{name}(1,2,3);"),
                format!("{name}(true,2);"),
                format!("{name}(1,2.0);"),
            ]
        } else {
            vec![
                format!("{name}();"),
                format!("{name}(1,2);"),
                format!("{name}(true);"),
            ]
        };
        for call in invalid {
            fs::write(&source, format!("fn main()->Int{{{call}return 42;}}")).unwrap();
            fs::write(&artifact, b"preserve output").unwrap();
            let report = compile_owned(&request);
            assert!(!report.success, "{call}: {report:?}");
            assert_eq!(fs::read(&artifact).unwrap(), b"preserve output");
        }
    }
    fs::remove_file(source).unwrap();
    fs::remove_file(artifact).unwrap();
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn owned_declared_word_io_names_preserve_function_overrides() {
    let source = temp_path("word-io-overrides.in");
    fs::write(&source, "fn outw(value:Int)->Int{return value;}\nfn inw(value:Int)->Int{return value;}\nfn main()->Int{return outw(20)+inw(22);}").unwrap();
    let request = default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
    let report = compile_owned(&request);
    assert!(
        report.success && report.degradations.is_empty(),
        "{report:?}"
    );
    assert_eq!(report.eval_result, Some(EvalValue::Int(42)));
    fs::remove_file(source).unwrap();
}

#[test]
fn sci_generated_services_fail_before_writing_output() {
    let source = temp_path("sci-array.in");
    fs::write(&source, "fn main()->[Int]{return [1,2];}").unwrap();
    for existing in [false, true] {
        let artifact = temp_path("array.sci");
        if existing {
            fs::write(&artifact, b"sentinel").unwrap();
        }
        let mut request = default_request(
            source.clone(),
            CompileTarget::Native,
            Some("main"),
            Some(artifact.clone()),
        );
        request.target_triple = Some("x86_64-unknown-none".into());
        request.emit = Some(OwnedEmit::Sci { base: 0x100000 });
        let report = compile_owned(&request);
        assert!(!report.success, "{report:?}");
        assert_eq!(report.reason_code.as_deref(), Some("sci-lowering-failed"));
        let error = report.error.as_deref().unwrap();
        assert!(
            error.contains("allocator") && error.contains("failure handler"),
            "{error}"
        );
        if existing {
            assert_eq!(fs::read(&artifact).unwrap(), b"sentinel");
            fs::remove_file(artifact).unwrap();
        } else {
            assert!(!artifact.exists());
        }
    }
    fs::remove_file(source).unwrap();
}

#[test]
fn sci_components_preserve_canonical_metadata_and_clear_stale_sidecars() {
    let original = r#"component Services {
 target "x86_64-unknown-none"
 deterministic true
 checkpoint full
 import reader: Reader
 export writer: Writer
 capability console: DebugConsole(write)
 capability memory: PhysicalMemory(discover, map, protect)
}
interface Reader {
 fn read()->Int
}
interface Writer {
 fn write(value:Int)->void
}
var counter:Int=40;
fn main()->Int{counter+=1;return counter;}
"#;
    let canonical = crate::in_canonical::canonicalize_in_source(original).unwrap();
    let plain = "fn main()->Int{return 42;}";
    for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
        for text in [original, canonical.as_str()] {
            let source = temp_path("sci-metadata.in");
            fs::write(&source, text).unwrap();
            let mut baseline = None;
            for sci in [false, true] {
                let artifact = temp_path(if sci { "component.sci" } else { "component.o" });
                let metadata = artifact.with_extension("component-metadata.json");
                let mut request = default_request(
                    source.clone(),
                    CompileTarget::Native,
                    Some("main"),
                    Some(artifact.clone()),
                );
                request.target_triple = Some("x86_64-unknown-none".into());
                request.linkage = NativeLinkage::StaticLib;
                request.profile = profile;
                request.emit = sci.then_some(OwnedEmit::Sci { base: 0x100000 });
                let report = compile_owned(&request);
                assert!(
                    report.success && report.degradations.is_empty(),
                    "{profile:?}: {report:?}"
                );
                let bytes = fs::read(&artifact).unwrap();
                if sci {
                    assert!(bytes.len() > crate::native_emit::sci::SCI_MANIFEST_SIZE);
                    assert_eq!(
                        u64::from_le_bytes(bytes[..8].try_into().unwrap()),
                        crate::native_emit::sci::SCI_MAGIC
                    );
                    assert_eq!(
                        u64::from_le_bytes(bytes[16..24].try_into().unwrap()),
                        0x100040
                    );
                } else {
                    assert_eq!(&bytes[..4], b"\x7fELF");
                }
                let mut value: serde_json::Value =
                    serde_json::from_slice(&fs::read(&metadata).unwrap()).unwrap();
                if sci {
                    let layout: crate::boundary_ir::SciLayout =
                        serde_json::from_value(value["sci_layout"].clone()).unwrap();
                    use sha2::Digest;
                    assert_eq!(
                        layout.artifact_sha256,
                        sha2::Sha256::digest(&bytes)
                            .iter()
                            .map(|byte| format!("{byte:02x}"))
                            .collect::<String>()
                    );
                    assert_eq!(layout.image_size, bytes.len() as u64);
                    assert_eq!(layout.load_base, 0x100000);
                    assert_eq!(
                        value["code_sections"],
                        serde_json::json!([
                            {"name":".text","offset":layout.text_offset,"size":layout.text_size,"flags":"rx"}
                        ])
                    );
                    assert_eq!(
                        value["data_sections"],
                        serde_json::json!([
                            {"name":".data","offset":layout.data_offset,"size":layout.data_size,"flags":"rw"}
                        ])
                    );
                    assert_eq!(layout.data_size, 8);
                    assert_eq!((layout.load_base + layout.data_offset) % 4096, 0);
                    assert_eq!(value["memory"]["static_data"], 8);
                } else {
                    assert!(value.get("sci_layout").is_none());
                }
                assert_eq!(value["target"], "x86_64-unknown-none");
                assert_eq!(value["entry"], "main");
                assert_eq!(
                    value["imports"],
                    serde_json::json!([{"name":"reader","interface":"Reader"}])
                );
                assert_eq!(
                    value["exports"],
                    serde_json::json!([{"name":"writer","interface":"Writer"}])
                );
                assert_eq!(
                    value["capabilities_required"],
                    serde_json::json!([
                        {"name":"console","capability_type":"DebugConsole","args":["write"]},
                        {"name":"memory","capability_type":"PhysicalMemory","args":["discover","map","protect"]}
                    ])
                );
                // Only the declaration metadata is shared between object and
                // raw SCI artifacts; their lowered byte layouts differ.
                for field in ["code_sections", "data_sections", "sci_layout", "memory"] {
                    value.as_object_mut().unwrap().remove(field);
                }
                if let Some(expected) = &baseline {
                    assert_eq!(&value, expected);
                } else {
                    baseline = Some(value);
                }

                // Reusing the exact artifact path must remove its old generated metadata.
                fs::write(&source, plain).unwrap();
                let report = compile_owned(&request);
                assert!(report.success, "{report:?}");
                assert!(!metadata.exists(), "stale metadata: {}", metadata.display());
                fs::remove_file(&artifact).unwrap();
                // A fresh component-free build also produces no sidecar.
                let report = compile_owned(&request);
                assert!(report.success, "{report:?}");
                assert!(!metadata.exists());
                fs::remove_file(&artifact).unwrap();
                let _ = fs::remove_file(artifact.with_extension("abi.json"));
                fs::write(&source, text).unwrap();
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
#[test]
fn owned_float_logical_not_uses_numeric_zero_once() {
    let original = "var calls:Int=0;\nfn next()->Float{calls+=1;return -0.0;}\nfn norm(value:Float)->Bool{return !value;}\nfn main()->Int{if !next()==false{return 7;}if calls!=1{return 7;}if norm(0.0)==false{return 7;}if norm(-0.0)==false{return 7;}if norm(2.5)==true{return 7;}if norm(1.0/0.0)==true{return 7;}if norm(0.0/0.0)==true{return 7;}return 42;}";
    let canonical = crate::in_canonical::canonicalize_in_source(original).unwrap();
    for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
        for text in [original, canonical.as_str()] {
            let source = temp_path("float-not.in");
            fs::write(&source, text).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(
                report.success && report.degradations.is_empty(),
                "{profile:?}: {report:?}"
            );
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{profile:?}: {report:?}"
            );
            let _ = fs::remove_file(source);
        }
    }
}

#[test]
fn explicit_native_backend_failure_preserves_reason_code_and_detail() {
    let source = temp_path("native-failure-detail.in");
    fs::write(&source, "fn main(value:Float)->Int{return 42;}").unwrap();
    for target in ["i386-unknown-none", "thumbv8m.main-none-eabi"] {
        let out = temp_path("native-failure-detail.o");
        let mut request = default_request(
            source.clone(),
            CompileTarget::Native,
            Some("main"),
            Some(out.clone()),
        );
        request.target_triple = Some(target.into());
        request.linkage = NativeLinkage::StaticLib;
        for existing in [false, true] {
            if existing {
                fs::write(&out, b"preserve artifact").unwrap();
            }
            let report = compile_owned(&request);
            assert!(!report.success, "{report:?}");
            assert_eq!(
                report.reason_code.as_deref(),
                Some("native-target-not-implemented")
            );
            let error = report.error.as_deref().unwrap();
            assert!(
                error.contains("backend:") && error.contains("Float"),
                "{error}"
            );
            assert_eq!(report.reason.as_deref(), Some(error));
            if existing {
                assert_eq!(fs::read(&out).unwrap(), b"preserve artifact");
            } else {
                assert!(!out.exists());
            }
        }
        fs::remove_file(out).unwrap();
    }
    fs::remove_file(source).unwrap();
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
fn jit_result_type_uses_exact_resolved_entry() {
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        for (extension, source, entry, expected, exit) in [
            (
                "icore",
                r#"{"icoreVersion":2,"decls":[{"kind":"function","name":"App.main","params":[],"return":"Bool","body":[{"kind":"return","value":false}]},{"kind":"function","name":"main","params":[],"return":"Int","body":[{"kind":"return","value":42}]}]}"#,
                Some("main"),
                EvalValue::Int(42),
                42,
            ),
            (
                "in",
                "fn App.main()->Bool{return true;}",
                None,
                EvalValue::Bool(true),
                1,
            ),
            (
                "in",
                "fn App.main()->Bool{return true;}",
                Some("App.main"),
                EvalValue::Bool(true),
                1,
            ),
        ] {
            let path = temp_path(&format!("entry-kind.{extension}"));
            fs::write(&path, source).unwrap();
            let mut request = default_request(path.clone(), CompileTarget::Jit, entry, None);
            request.profile = profile;
            // Preserve the complete declaration surface so the earlier suffix
            // declaration cannot disappear under executable DCE.
            request.linkage = NativeLinkage::StaticLib;
            let report = compile_owned(&request);
            assert!(report.success, "{profile:?}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(expected),
                "{profile:?}: {report:?}"
            );
            assert_eq!(report.eval_exit_code, Some(exit));
            fs::remove_file(path).unwrap();
        }
    }
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
fn owned_scalar_mir_executes_and_preserves_native_fallback() {
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        for (source, expected, uses_mir) in [
            (
                "fn add(x:Int,y:Int)->Int{return x+y;}fn main()->Int{return add(20,22);}",
                Some(EvalValue::Int(42)),
                true,
            ),
            (
                "fn f(n:Int)->Int{if n==0{return 1;}return n*f(n - 1);}fn main()->Int{return f(3)*7;}",
                Some(EvalValue::Int(42)),
                true,
            ),
            (
                "fn yes()->Bool{return true;}fn main()->Bool{return yes();}",
                Some(EvalValue::Bool(true)),
                true,
            ),
            (
                "fn nop()->Void{return;}fn main()->Void{nop();return;}",
                None,
                true,
            ),
            (
                "fn main()->String{return \"hello\";}",
                Some(EvalValue::Str("hello".into())),
                false,
            ),
            (
                "var denominator:Int=0;fn main()->Int{return 42/denominator;}",
                Some(EvalValue::Int(1)),
                false,
            ),
            (
                "var denominator:Int=0;fn main()->Int{return 42%denominator;}",
                Some(EvalValue::Int(1)),
                false,
            ),
            // Checked arithmetic preserves its current-function failure boundary.
            (
                "fn inner(denominator:Int)->Int{return 42/denominator;}fn main()->Int{return 100+inner(0);}",
                Some(EvalValue::Int(101)),
                false,
            ),
            (
                "fn inner(denominator:Int)->Int{return 42%denominator;}fn main()->Int{return 100+inner(0);}",
                Some(EvalValue::Int(101)),
                false,
            ),
            // A mutable global preserves a nonconstant checked-division fallback.
            (
                "var denominator:Int=2;fn main()->Int{return 84/denominator;}",
                Some(EvalValue::Int(42)),
                false,
            ),
        ] {
            let path = temp_path("scalar-mir.in");
            fs::write(&path, source).unwrap();
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{profile:?} {source}: {report:?}");
            assert_eq!(report.eval_result, expected, "{profile:?} {source}");
            assert_eq!(report.reason_code.as_deref(), Some("jit-executed"));
            assert_eq!(
                report
                    .reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("scalar MIR")),
                uses_mir,
                "{report:?}"
            );
            fs::remove_file(path).unwrap();
        }
        let path = temp_path("scalar-mir-error.in");
        fs::write(&path, "fn main()->Int{throw 42;return 0;}").unwrap();
        let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
        request.profile = profile;
        let report = compile_owned(&request);
        assert!(!report.success, "{report:?}");
        assert_eq!(
            report.error.as_deref(),
            Some("jit-uncaught-error: entry `main` threw 42"),
            "{report:?}"
        );
        assert!(report.execution_started);
        fs::remove_file(path).unwrap();
        let path = temp_path("scalar-mir-compile-only.rs");
        fs::write(&path, "fn main()->(i64,i64){(20,22)}").unwrap();
        let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
        request.profile = profile;
        let report = compile_owned(&request);
        assert!(report.success, "{report:?}");
        assert_eq!(report.reason_code.as_deref(), Some("jit-compiled-only"));
        assert!(report.eval_result.is_none());
        assert!(
            !report
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("scalar MIR"))
        );
        fs::remove_file(path).unwrap();
    }
}

#[test]
#[cfg(any(
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
fn owned_scalar_mir_uses_resolved_entry_and_normalized_calls() {
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        for (source, entry) in [
            ("fn App.main()->Int{return 42;}", None),
            ("fn App.main()->Int{return 42;}", Some("App.main")),
            ("fn answer()->Int{return 42;}", None),
            (
                "fn answer-value()->Int{return 42;}fn main()->Int{return answer_value();}",
                Some("main"),
            ),
        ] {
            let path = temp_path("scalar-mir-resolved.in");
            fs::write(&path, source).unwrap();
            let mut request = default_request(path.clone(), CompileTarget::Jit, entry, None);
            request.profile = profile;
            // Existing executable DCE does not retain library-only entry names.
            request.linkage = NativeLinkage::StaticLib;
            let report = compile_owned(&request);
            assert!(report.success, "{profile:?} {source}: {report:?}");
            assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{report:?}");
            assert_eq!(report.eval_exit_code, Some(42));
            assert_eq!(report.reason_code.as_deref(), Some("jit-executed"));
            assert!(
                report
                    .reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("scalar MIR")),
                "{report:?}"
            );
            fs::remove_file(path).unwrap();
        }
    }
}

#[test]
fn owned_scalar_mir_preserves_native_intrinsic_contracts() {
    if !super::jit::host_supports_jit() {
        return;
    }
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        for (name, diagnostic) in [
            (
                "__inrt_atomic_order_0",
                "canonical atomic intrinsic name is redeclared",
            ),
            ("__inrt_print_int", "inrt call arity mismatch"),
        ] {
            let path = temp_path("scalar-mir-reserved.in");
            // Recursion prevents inlining from erasing the reserved call.
            fs::write(&path, format!("fn {name}(n:Int,m:Int)->Int{{if n==0{{return 42;}}return {name}(n - 1,m);}}fn main()->Int{{return {name}(3,0);}}")).unwrap();
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            request.linkage = NativeLinkage::StaticLib;
            let report = compile_owned(&request);
            // Native x86 permits this defined runtime-name override; ARM dispatches the builtin.
            if cfg!(target_arch = "x86_64") && name == "__inrt_print_int" {
                assert!(report.success, "{profile:?} {name}: {report:?}");
                assert!(report.execution_started, "{report:?}");
                assert_eq!(report.eval_result, Some(EvalValue::Int(42)));
                assert_eq!(report.eval_exit_code, Some(42));
                assert_eq!(report.reason_code.as_deref(), Some("jit-executed"));
            } else {
                assert!(!report.success, "{profile:?} {name}: {report:?}");
                assert!(!report.execution_started, "{report:?}");
                assert_eq!(report.eval_result, None);
                assert!(
                    report
                        .error
                        .as_deref()
                        .is_some_and(|error| error.contains(diagnostic)),
                    "{report:?}"
                );
            }
            assert!(
                !report
                    .reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("scalar MIR")),
                "{report:?}"
            );
            fs::remove_file(path).unwrap();
        }
    }
}

#[test]
fn executable_jit_keeps_resolved_fallback_before_dce() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("entry-dce.rs");
    fs::write(&path, "fn answer()->i64{42}").unwrap();
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        // The fallback remains deliberately compile-only under the existing
        // Rust entry policy; executable DCE must still preserve its definition.
        let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
        request.profile = profile;
        assert_eq!(request.linkage, NativeLinkage::Executable);
        let report = compile_owned(&request);
        assert!(report.success, "{report:?}");
        assert_eq!(report.reason_code.as_deref(), Some("jit-compiled-only"));
        assert!(!report.execution_started);
        assert_eq!(report.eval_result, None);
        // Exact entry spelling remains actually invocable under the same linkage.
        request.entry = Some("answer".into());
        let report = compile_owned(&request);
        assert!(report.success, "{report:?}");
        assert_eq!(report.eval_result, Some(EvalValue::Int(42)));
        assert!(report.execution_started);
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn jit_without_optimizer_root_keeps_library_discovery_policy() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("entry-less-library.rs");
    fs::write(&path, "fn first()->i64{20} fn second()->i64{22}").unwrap();
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        let mut request = default_request(path.clone(), CompileTarget::Jit, None, None);
        request.profile = profile;
        let report = compile_owned(&request);
        assert!(report.success, "{report:?}");
        assert_eq!(report.reason_code.as_deref(), Some("jit-compiled-only"));
        assert_eq!(
            report.typed_function_count, 2,
            "both discovery functions must remain: {report:?}"
        );
        assert!(!report.execution_started);
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn python_augmented_rhs_preserves_lazy_branches_and_old_binding_order() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("python-augmented.py");
    for (rhs, expected) in [
        ("(10 if False else 22)", 42),
        ("(value := 40)", 60),
        ("next_value(10 if False else 22)", 42),
    ] {
        fs::write(&path, format!("def next_value(value:int)->int:\n    return value\ndef main()->int:\n    value=20\n    value += {rhs}\n    return value\n")).unwrap();
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{rhs} {profile:?}: {report:?}");
            assert!(report.execution_started, "{report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(expected)),
                "{rhs} {profile:?}"
            );
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn icore_explicit_float_helpers_preserve_values_and_type_boundaries() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("explicit-float.icore");
    let original = serde_json::json!({"icoreVersion":2,"decls":[
        {"kind":"function","name":"mix","params":[{"name":"left","type":"Float"},{"name":"right","type":"Float"}],"return":"Float","body":[{"kind":"return","value":{"kind":"binary","op":"+","lhs":{"kind":"ident","name":"left"},"rhs":{"kind":"ident","name":"right"}}}]},
        {"kind":"function","name":"main","params":[],"return":"Float","body":[{"kind":"return","value":{"kind":"call","callee":"mix","args":[{"kind":"float","value":20.5},{"kind":"float","value":21.5}]}}]}
    ]});
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        for (op, expected) in [
            ("+", 42.0f64),
            ("-", -1.0),
            ("*", 440.75),
            ("/", 20.5 / 21.5),
        ] {
            let mut module = original.clone();
            module["decls"][0]["body"][0]["value"]["op"] = op.into();
            fs::write(&path, serde_json::to_string(&module).unwrap()).unwrap();
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(
                report.success && report.execution_started,
                "{op} {profile:?}: {report:?}"
            );
            let Some(EvalValue::Float(actual)) = report.eval_result else {
                panic!("{report:?}")
            };
            assert_eq!(actual.to_bits(), expected.to_bits(), "{op} {profile:?}");
        }
        for (value, expected) in [
            (serde_json::json!(-0.0), -0.0f64),
            (serde_json::json!(9007199254740993u64), 9007199254740992.0),
        ] {
            let mut module = original.clone();
            module["decls"][1]["body"][0]["value"] =
                serde_json::json!({"kind":"float","value":value});
            fs::write(&path, serde_json::to_string(&module).unwrap()).unwrap();
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(
                report.success && report.execution_started,
                "{profile:?}: {report:?}"
            );
            let Some(EvalValue::Float(actual)) = report.eval_result else {
                panic!("{report:?}")
            };
            assert_eq!(actual.to_bits(), expected.to_bits());
        }
        for op in ["xor", "^", "&", "|"] {
            let mut module = original.clone();
            module["decls"][0]["body"][0]["value"]["op"] = op.into();
            fs::write(&path, serde_json::to_string(&module).unwrap()).unwrap();
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(
                !report.success && !report.execution_started,
                "{op} {profile:?}: {report:?}"
            );
            assert_eq!(report.eval_result, None);
            assert!(
                report
                    .reason_code
                    .as_deref()
                    .is_some_and(|code| code.starts_with("verify-")),
                "{report:?}"
            );
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn icore_shifts_execute_parameterized_helpers_with_word_counts() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("canonical-shifts.icore");
    let original = serde_json::json!({"icoreVersion":2,"decls":[
        {"kind":"function","name":"shift","params":[{"name":"left","type":"Int"},{"name":"right","type":"Int"}],"return":"Int","body":[{"kind":"return","value":{"kind":"binary","op":"<<","lhs":{"kind":"ident","name":"left"},"rhs":{"kind":"ident","name":"right"}}}]},
        {"kind":"function","name":"main","params":[],"return":"Int","body":[{"kind":"return","value":{"kind":"call","callee":"shift","args":[1,1]}}]}
    ]});
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        for (op, left, count, expected) in [
            ("<<", 21i64, 1i64, 42i64),
            (">>", 84, 1, 42),
            ("<<", 1, 32, 4294967296),
            ("<<", 1, 64, 1),
            ("<<", 1, -1, i64::MIN),
            (">>", i64::MIN, 64, i64::MIN),
            (">>", i64::MIN, -1, -1),
            (">>", -84, 1, -42),
            ("lshr", -84, 1, 9223372036854775766),
            ("lshr", -84, 64, -84),
            ("lshr", -84, -1, 1),
        ] {
            let mut module = original.clone();
            module["decls"][0]["body"][0]["value"]["op"] = op.into();
            module["decls"][1]["body"][0]["value"]["args"] = serde_json::json!([left, count]);
            fs::write(&path, serde_json::to_string(&module).unwrap()).unwrap();
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(
                report.success && report.execution_started,
                "{op} {count} {profile:?}: {report:?}"
            );
            assert!(
                report
                    .reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("scalar MIR")),
                "{op} {count} {profile:?}: {report:?}"
            );
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(expected)),
                "{op} {count} {profile:?}: {report:?}"
            );
        }
        for op in ["<<", ">>"] {
            for invalid in ["Float", "Bool", "Mixed"] {
                let mut module = original.clone();
                module["decls"][0]["body"][0]["value"]["op"] = op.into();
                if invalid == "Mixed" {
                    module["decls"][0]["params"][1]["type"] = "Bool".into();
                    module["decls"][1]["body"][0]["value"]["args"] = serde_json::json!([1, true]);
                } else {
                    module["decls"][0]["return"] = invalid.into();
                    for param in module["decls"][0]["params"].as_array_mut().unwrap() {
                        param["type"] = invalid.into();
                    }
                    module["decls"][1]["body"] = serde_json::json!([{"kind":"return","value":42}]);
                }
                fs::write(&path, serde_json::to_string(&module).unwrap()).unwrap();
                let mut request =
                    default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(
                    !report.success && !report.execution_started && report.eval_result.is_none(),
                    "{op} {invalid} {profile:?}: {report:?}"
                );
                assert!(
                    report
                        .reason_code
                        .as_deref()
                        .is_some_and(|code| code.starts_with("verify-")),
                    "{report:?}"
                );
            }
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn canonical_bitwise_operators_execute_parameterized_helpers() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("canonical-xor.icore");
    for source in [
        r#"{"icoreVersion":2,"decls":[{"kind":"function","name":"mix","params":[{"name":"left","type":"Int"},{"name":"right","type":"Int"}],"return":"Int","body":[{"kind":"return","value":{"kind":"binary","op":"xor","lhs":{"kind":"ident","name":"left"},"rhs":{"kind":"ident","name":"right"}}}]},{"kind":"function","name":"main","params":[],"return":"Int","body":[{"kind":"return","value":{"kind":"call","callee":"mix","args":[63,21]}}]}]}"#,
        r#"{"icoreVersion":2,"decls":[{"kind":"function","name":"mix","params":[{"name":"left","type":"Bool"},{"name":"right","type":"Bool"}],"return":"Bool","body":[{"kind":"return","value":{"kind":"binary","op":"xor","lhs":{"kind":"ident","name":"left"},"rhs":{"kind":"ident","name":"right"}}}]},{"kind":"function","name":"main","params":[],"return":"Int","body":[{"kind":"if","cond":{"kind":"call","callee":"mix","args":[true,false]},"then_body":[{"kind":"return","value":42}],"else_body":[{"kind":"return","value":7}]}]}]}"#,
    ] {
        let original: serde_json::Value = serde_json::from_str(source).unwrap();
        let boolean = original["decls"][0]["return"] == "Bool";
        for op in ["xor", "&", "|"] {
            let cases = if boolean {
                vec![
                    (serde_json::json!([false, false]), 7),
                    (serde_json::json!([false, true]), 42),
                    (serde_json::json!([true, false]), 42),
                    (serde_json::json!([true, true]), 7),
                ]
            } else {
                vec![(
                    match op {
                        "&" => serde_json::json!([63, 42]),
                        "|" => serde_json::json!([40, 2]),
                        _ => serde_json::json!([63, 21]),
                    },
                    42,
                )]
            };
            for (args, xor_expected) in cases {
                let expected = if boolean {
                    let left = args[0].as_bool().unwrap();
                    let right = args[1].as_bool().unwrap();
                    match (op, left, right) {
                        ("&", true, true) => 42,
                        ("&", _, _) => 7,
                        ("|", false, false) => 7,
                        ("|", _, _) => 42,
                        _ => xor_expected,
                    }
                } else {
                    42
                };
                let mut module = original.clone();
                module["decls"][0]["body"][0]["value"]["op"] = op.into();
                let field = if boolean { "cond" } else { "value" };
                module["decls"][1]["body"][0][field]["args"] = args;
                fs::write(&path, serde_json::to_string(&module).unwrap()).unwrap();
                for profile in [
                    crate::emit_profile::EmitProfile::Default,
                    crate::emit_profile::EmitProfile::Lean,
                    crate::emit_profile::EmitProfile::Harden,
                ] {
                    let mut request =
                        default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
                    request.profile = profile;
                    let report = compile_owned(&request);
                    assert!(
                        report.success && report.execution_started,
                        "{op} {profile:?}: {report:?}"
                    );
                    assert_eq!(
                        report.eval_result,
                        Some(EvalValue::Int(expected)),
                        "{op} {profile:?}: {report:?}"
                    );
                }
            }
            if !boolean {
                for invalid in ["String", "Mixed"] {
                    let mut module = original.clone();
                    module["decls"][0]["body"][0]["value"]["op"] = op.into();
                    if invalid == "String" {
                        module["decls"][0]["return"] = "String".into();
                        for param in module["decls"][0]["params"].as_array_mut().unwrap() {
                            param["type"] = "String".into();
                        }
                        module["decls"][1]["body"] =
                            serde_json::json!([{"kind":"return","value":42}]);
                    } else {
                        module["decls"][0]["params"][1]["type"] = "Bool".into();
                        module["decls"][1]["body"][0]["value"]["args"] =
                            serde_json::json!([5, true]);
                    }
                    fs::write(&path, serde_json::to_string(&module).unwrap()).unwrap();
                    for profile in [
                        crate::emit_profile::EmitProfile::Default,
                        crate::emit_profile::EmitProfile::Lean,
                        crate::emit_profile::EmitProfile::Harden,
                    ] {
                        let mut request =
                            default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
                        request.profile = profile;
                        let report = compile_owned(&request);
                        assert!(
                            !report.success && !report.execution_started,
                            "{op} {invalid} {profile:?}: {report:?}"
                        );
                        assert_eq!(report.eval_result, None);
                        assert!(
                            report
                                .reason_code
                                .as_deref()
                                .is_some_and(|code| code.starts_with("verify-")),
                            "{report:?}"
                        );
                    }
                }
            }
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn lua_return_inference_refuses_unowned_operator_semantics_before_execution() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("lua-return-proof.lua");
    for (body, expected) in [
        (
            "if 63 ~ 21 == 42 then return 42 else return 7 end",
            Some(42),
        ),
        (
            "local value=63; if value ~ 21 == 42 then return 42 else return 7 end",
            Some(42),
        ),
        (
            "if bitvalue() ~ 21 == 42 then return 42 else return 7 end",
            Some(42),
        ),
        ("if true ~ false then return 42 else return 7 end", None),
        (
            "if 63.0 ~ 21.0 == 42 then return 42 else return 7 end",
            None,
        ),
        ("if 63.5 ~ 21 == 42 then return 42 else return 7 end", None),
        ("if 20 ~= 22 then return 42 else return 7 end", Some(42)),
        (
            "if flag() ~= false then return 42 else return 7 end",
            Some(42),
        ),
        (
            "if flag() ~= true then return 42 else return 7 end",
            Some(7),
        ),
        ("if 42 ~= 42 then return 42 else return 7 end", Some(7)),
        ("if 20.0 ~= 22.0 then return 42 else return 7 end", Some(42)),
        ("if 42.0 ~= 42.0 then return 42 else return 7 end", Some(7)),
        (
            "if true ~= false then return 42 else return 7 end",
            Some(42),
        ),
        ("if true ~= true then return 42 else return 7 end", Some(7)),
        (
            "if \"a\" ~= \"b\" then return 42 else return 7 end",
            Some(42),
        ),
        (
            "if \"a\" ~= \"a\" then return 42 else return 7 end",
            Some(7),
        ),
        (
            "local value=20;if value ~= 22 then return 42 else return 7 end",
            Some(42),
        ),
        (
            "local value=20.0;if value ~= 22.0 then return 42 else return 7 end",
            Some(42),
        ),
        (
            "local value=true;if value ~= false then return 42 else return 7 end",
            Some(42),
        ),
        (
            "local value=\"a\";if value ~= \"b\" then return 42 else return 7 end",
            Some(42),
        ),
        ("if 1 ~= 1.0 then return 42 else return 7 end", None),
        ("if 1 ~= true then return 42 else return 7 end", None),
        ("if true & true then return 42 else return 7 end", None),
        ("if false | true then return 42 else return 7 end", None),
        ("if 5 & 3 == 1 then return 42 else return 7 end", Some(42)),
        ("if 5 | 2 == 7 then return 42 else return 7 end", Some(42)),
        (
            "local value=5; if value & 3 == 1 then return 42 else return 7 end",
            Some(42),
        ),
        (
            "local value=5; if value | 2 == 7 then return 42 else return 7 end",
            Some(42),
        ),
        (
            "if \"12\" + \"30\" == \"1230\" then return 42 else return 7 end",
            None,
        ),
        (
            "if 20 + 22 == 42 then return 42 else return 7 end",
            Some(42),
        ),
        (
            "if 20.0 + 22.0 == 42.0 then return 42 else return 7 end",
            Some(42),
        ),
        (
            "local value=20; if value + 22 == 42 then return 42 else return 7 end",
            Some(42),
        ),
        (
            "local value=20.0; if value + 22.0 == 42.0 then return 42 else return 7 end",
            Some(42),
        ),
        ("if 3 / 2 == 1 then return 42 else return 7 end", None),
        (
            "if 3.0 / 2.0 == 1.5 then return 42 else return 7 end",
            Some(42),
        ),
        (
            "local value=3.0; if value / 2.0 == 1.5 then return 42 else return 7 end",
            Some(42),
        ),
        ("if -5 % 2 == -1 then return 42 else return 7 end", None),
        ("if 2 ^ 3 == 1 then return 42 else return 7 end", None),
        ("if 1 << 64 == 1 then return 42 else return 7 end", None),
        ("if -8 >> 1 == -4 then return 42 else return 7 end", None),
        ("if 0 and true then return 42 else return 7 end", None),
        (
            "local flag=true; if not flag then return 42 else return 7 end",
            Some(7),
        ),
        (
            "local flag=true; if flag and true then return 42 else return 7 end",
            Some(42),
        ),
        (
            "local flag=false; if flag or true then return 42 else return 7 end",
            Some(42),
        ),
        (
            "if flag() and true then return 42 else return 7 end",
            Some(42),
        ),
        ("if not flag() then return 42 else return 7 end", Some(7)),
        ("return not 0", None),
        ("return -5 % 2", None),
        ("return 2 ^ 3", None),
        ("local value = 5; value = value % 2; return value", None),
        ("local value = 20 + 22; return value", Some(42)),
        ("local value = -1 + 43; return value", Some(42)),
        (
            "local value = -0x8000000000000000 - 0x7fffffffffffffd6; return value",
            Some(42),
        ),
        ("local value = 20; value = 42; return value", Some(42)),
    ] {
        fs::write(
            &path,
            format!("function flag() return true end\nfunction bitvalue() return 63 end\nfunction main()\n{body}\nend\n"),
        )
        .unwrap();
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            if let Some(value) = expected {
                assert!(report.success, "{body} {profile:?}: {report:?}");
                assert!(report.execution_started, "{report:?}");
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(value)),
                    "{body} {profile:?}"
                );
            } else {
                assert!(!report.success, "{body} {profile:?}: {report:?}");
                assert!(!report.execution_started, "{report:?}");
                assert_eq!(report.eval_result, None, "{body} {profile:?}");
            }
        }
    }
    fs::remove_file(path).unwrap();
}

#[cfg(feature = "parse-extended")]
#[test]
fn objective_c_class_messages_execute_owned_bodies() {
    if !super::jit::host_supports_jit() {
        return;
    }
    for (file, source, expected) in [
        (
            "class.m",
            r#"
            @interface Scale
            + (int)scale:(int)n by:(int)k;
            @end
            @implementation Offset
            + (int)value { return 7; }
            @end
            @implementation Scale
            + (int)scale:(int)n by:(int)k {
                int result = n * k;
                if (result > 10) return result - [self value];
                return 0;
            }
            + (int)value { return 3; }
            @end
            int main(void) { return [Scale scale:[Offset value] by:5]; }
        "#,
            32,
        ),
        (
            "mixed.mm",
            r#"
            constexpr int adjustment = 5;
            extern "C" constexpr int twice(int x) { return x * 2; }
            @implementation Score
            + (int)adjust:(int)x { return twice(x) + adjustment; }
            @end
            int main() { return [Score adjust:19]; }
        "#,
            43,
        ),
    ] {
        let path = temp_path(file);
        fs::write(&path, source).unwrap();
        let report = compile_owned(&default_request(
            path.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        fs::remove_file(path).unwrap();
        assert!(
            report.success && report.execution_started,
            "{file}: {report:?}"
        );
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Int(expected)),
            "{report:?}"
        );
    }
}

#[cfg(feature = "parse-extended")]
#[test]
fn objective_c_rejects_unsupported_dispatch_before_execution() {
    for file in ["reject.m", "reject.mm"] {
        let path = temp_path(file);
        for (source, diagnostic) in [
            (
                "int main(){return [receiver performAction];}",
                "dynamic dispatch",
            ),
            (
                "int main(){@autoreleasepool {return 2;}}",
                "@autoreleasepool",
            ),
            (
                "@implementation A + (int)value{return 2;} @end int main(){int A=1;return [A value];}",
                "shadowed",
            ),
            (
                "@interface A + (int)value; @end int main(){return [A value];}",
                "unresolved",
            ),
            (
                "@interface A + (int)value; @end @implementation A + (double)value{return 2.5;} @end int main(){return 1;}",
                "conflicting",
            ),
            (
                "@implementation A - (int)value{return 2;} @end int main(){return 0;}",
                "instance method",
            ),
            (
                "@implementation A + (id)value{return 2;} @end int main(){return 0;}",
                "method type",
            ),
            (
                "@implementation A + (int)value{return 2;} @end int main(){return [A value:3];}",
                "objc.A.value:",
            ),
            (
                "@implementation A + (int)value{return 2;} + (int)value{return 3;} @end int main(){return [A value];}",
                "duplicate",
            ),
        ] {
            fs::write(&path, source).unwrap();
            let report = compile_owned(&default_request(
                path.clone(),
                CompileTarget::Jit,
                Some("main"),
                None,
            ));
            assert!(
                !report.success && !report.execution_started && report.eval_result.is_none(),
                "{report:?}"
            );
            assert!(
                report
                    .error
                    .as_deref()
                    .is_some_and(|s| s.contains(diagnostic)),
                "{source}: {report:?}"
            );
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn objective_c_free_functions_normalize_numeric_values_without_runtime_support() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let path = temp_path("objc-numeric.m");
    for source in [
        "int shift(_Bool value,int count){return value<<count;}int main(){return shift(1,1)+40;}",
        "int shift(int value,_Bool count){return value<<count;}int main(){return shift(21,1);}",
        "int shift(_Bool value,_Bool count){return value<<count;}int main(){return shift(1,1)+40;}",
        "int calculate(_Bool value){return value+41;}int main(){return calculate(1);}",
    ] {
        fs::write(&path, source).unwrap();
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(
                report.success && report.execution_started,
                "{source} {profile:?}: {report:?}"
            );
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{source} {profile:?}: {report:?}"
            );
        }
    }
    for (source, reason) in [
        ("int main(){return objc_runtime_missing();}", "verify-"),
        (
            "int main(){return [receiver performAction];}",
            "frontend-parse-failed",
        ),
    ] {
        fs::write(&path, source).unwrap();
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(
                !report.success && !report.execution_started && report.eval_result.is_none(),
                "{source} {profile:?}: {report:?}"
            );
            assert!(
                report
                    .reason_code
                    .as_deref()
                    .is_some_and(|code| code.starts_with(reason)),
                "{report:?}"
            );
        }
    }
    fs::remove_file(path).unwrap();
    let generic = temp_path("strict-bool-shift.in");
    fs::write(&generic,"fn shift(value:Bool,count:Int)->Int{return value<<count;}fn main()->Int{return shift(true,1);}").unwrap();
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        let mut request = default_request(generic.clone(), CompileTarget::Jit, Some("main"), None);
        request.profile = profile;
        let report = compile_owned(&request);
        assert!(
            !report.success && !report.execution_started && report.eval_result.is_none(),
            "{profile:?}: {report:?}"
        );
        assert_eq!(report.reason_code.as_deref(), Some("verify-type-mismatch"));
    }
    fs::remove_file(generic).unwrap();
}

#[test]
fn objective_c_numeric_normalization_preserves_word32_artifact_target() {
    let path = temp_path("objc-word32.m");
    fs::write(
        &path,
        "int shift(_Bool value,_Bool count){return value<<count;}int main(){return shift(1,1)+40;}",
    )
    .unwrap();
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        let output = temp_path("objc-word32.o");
        let mut request = default_request(
            path.clone(),
            CompileTarget::Native,
            Some("main"),
            Some(output.clone()),
        );
        request.profile = profile;
        request.linkage = NativeLinkage::StaticLib;
        request.target_triple = Some("i386-unknown-none".into());
        let report = compile_owned(&request);
        assert!(
            report.success && !report.execution_started,
            "{profile:?}: {report:?}"
        );
        let bytes = fs::read(&output).unwrap();
        assert_eq!(&bytes[..4], b"\x7fELF");
        assert_eq!(bytes[4], 1, "ELF32 class");
        assert_eq!(
            u16::from_le_bytes(bytes[16..18].try_into().unwrap()),
            1,
            "relocatable object"
        );
        assert_eq!(
            u16::from_le_bytes(bytes[18..20].try_into().unwrap()),
            3,
            "i386 machine"
        );
        fs::remove_file(output).unwrap();
    }
    fs::remove_file(path).unwrap();
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
#[test]
fn boolean_negation_structured_consumers_keep_integer_results() {
    for body in [
        "let values=[-value];return values[0];",
        "let result=(if(value){-value}else{0});return result;",
    ] {
        let text = format!(
            "fn norm(value:Bool)->Int{{{body}}}fn main()->Int{{if norm(false)!=0{{return 7;}}return norm(true);}}"
        );
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            let source = temp_path("boolean-negation-structured.in");
            fs::write(&source, &text).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(
                report.success && report.degradations.is_empty(),
                "{body} {profile:?}: {report:?}"
            );
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(-1)),
                "{body} {profile:?}: {report:?}"
            );
            let _ = fs::remove_file(source);
        }
    }
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
#[test]
fn logical_not_conditions_preserve_integer_receiver_methods_and_validation() {
    for (operand, truth) in [
        ("!42", false),
        ("!2.5", false),
        ("!\"hello\"", false),
        ("!(-0.0)", true),
        ("!true", false),
    ] {
        let conditional = format!(
            "(if({operand}){{{}}}else{{{}}})",
            if truth { 42 } else { 0 },
            if truth { 0 } else { 42 }
        );
        for body in [
            format!("return {conditional}.toStr();"),
            format!("let result={conditional};return result.toStr();"),
            format!("let result=[{conditional}];return result[0].toStr();"),
            format!("match {conditional}{{captured{{return captured.toStr();}}}}"),
            format!("let result:Int={conditional};return result.toStr();"),
        ] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                let source = temp_path("logical-not-inference.in");
                fs::write(&source, format!("fn main()->String{{{body}}}")).unwrap();
                let mut request =
                    default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(
                    report.success && report.execution_started && report.degradations.is_empty(),
                    "{body} {profile:?}: {report:?}"
                );
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Str("42".into())),
                    "{body} {profile:?}: {report:?}"
                );
                let _ = fs::remove_file(source);
            }
        }
    }
    for (text, code) in [
        (
            "fn main()->Bool{return !missing;}",
            "verify-unresolved-symbol",
        ),
        (
            "fn sink()->Void{return;}fn main()->Bool{return !sink();}",
            "verify-type-mismatch",
        ),
        ("fn main()->Bool{return !();}", "verify-type-mismatch"),
    ] {
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            let source = temp_path("logical-not-invalid.in");
            fs::write(&source, text).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(
                !report.success && !report.execution_started,
                "{text} {profile:?}: {report:?}"
            );
            assert_eq!(
                report.reason_code.as_deref(),
                Some(code),
                "{text} {profile:?}: {report:?}"
            );
            assert!(report.artifact_path.is_none(), "{report:?}");
            let _ = fs::remove_file(source);
        }
    }
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
#[test]
fn array_literal_scalar_values_materialize_once_across_profiles() {
    use crate::emit_profile::EmitProfile;
    let mut nested = "true".to_string();
    for _ in 0..8 {
        nested = format!("![{nested}]");
    }
    let nested_source = format!(
        "struct Row{{Int x;Bool flag}}fn consume(a:Int,b:Int,c:Int,d:Int,e:Int,f:Int,g:Int,row:Row)->Int{{if row.flag{{return 7;}}return a+b+c+d+e+f+g+row.x;}}fn main()->Int{{return consume(1,2,3,4,5,6,7,Row{{x:14,flag:{nested}}});}}"
    );
    for text in [
        nested_source.as_str(),
        "fn norm(value:[Int])->Bool{return !value;}fn main()->Int{if norm([1,2]){return 7;}return 42;}",
        "var calls:Int=0;fn norm(value:[Int])->Bool{calls+=1;return !value;}fn main()->Int{if norm([1,2])||calls!=1{return 7;}return 42;}",
        "fn main()->Int{let values=[1,2];if !values{return 7;}return 42;}",
        "var trace:Int=0;fn left()->Int{trace=trace*10+1;return 1;}fn right()->Int{trace=trace*10+2;return 2;}fn main()->Int{if ![left(),right()]||trace!=12{return 7;}return 42;}",
        "var trace:Int=0;fn item()->Int{trace+=1;return 1;}fn main()->Int{if false&&![item()]{return 7;}if trace!=0{return 7;}return 42;}",
        "fn sum(a:Int,b:Int)->Int{return a+b;}fn main()->Int{if sum(42,if ![1,2]{7}else{0})!=42{return 7;}return 42;}",
        "fn main()->Int{if (if true{![1,2]}else{true}){return 7;}return 42;}",
        "fn main()->Int{let value=(match (true){true -> {![1,2]}false -> {true}});if value{return 7;}return 42;}",
        "fn main()->Int{let value={let unused=0;![1,2]};if value{return 7;}return 42;}",
        "struct Row{Int x;Int y}fn main()->Int{if ![Row{x:20,y:22}]{return 7;}return 42;}",
        "fn main()->Int{let values=[0];values[0]=if ![1,2]{7}else{42};return values[0];}",
    ] {
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            let source = temp_path("array-scalar-value.in");
            fs::write(&source, text).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(
                report.success && report.execution_started && report.degradations.is_empty(),
                "{text} {profile:?}: {report:?}"
            );
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{text} {profile:?}: {report:?}"
            );
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                let binary = temp_path("array-scalar-value-native");
                request.target = CompileTarget::Native;
                request.out = Some(binary.clone());
                let report = compile_owned(&request);
                assert!(report.success, "{text} {profile:?}: {report:?}");
                assert_eq!(
                    std::process::Command::new(&binary).status().unwrap().code(),
                    Some(42),
                    "{text} {profile:?}"
                );
                fs::remove_file(binary).unwrap();
            }
            fs::remove_file(source).unwrap();
        }
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn scalar_array_values_reject_unmaterializable_layouts() {
    for text in [
        "fn main()->Bool{return ![()];}",
        "fn main()->Bool{return ![[1],[2]];}",
        "struct Inner{Int x}struct Outer{Inner inner}fn main()->Bool{return ![Outer{inner:Inner{x:42}}];}",
    ] {
        for profile in [
            crate::emit_profile::EmitProfile::Default,
            crate::emit_profile::EmitProfile::Lean,
            crate::emit_profile::EmitProfile::Harden,
        ] {
            let source = temp_path("array-scalar-invalid.in");
            fs::write(&source, text).unwrap();
            let mut request =
                default_request(source.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(
                !report.success && !report.execution_started && report.eval_result.is_none(),
                "{text} {profile:?}: {report:?}"
            );
            assert!(report.artifact_path.is_none(), "{report:?}");
            fs::remove_file(source).unwrap();
        }
    }
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
#[test]
fn rust_retained_neg_dispatch_executes_generic_owned_shared_mutable_and_field_proofs() {
    for (name, source, expected) in [
        (
            "three-receivers",
            r#"
            struct Row{x:i64}
            impl std::ops::Neg for Row{type Output=i64;fn neg(self)->i64{77}}
            impl std::ops::Neg for &Row{type Output=i64;fn neg(self)->i64{88}}
            impl std::ops::Neg for &mut Row{type Output=i64;fn neg(self)->i64{99}}
            fn negate<T:std::ops::Neg<Output=i64>>(value:T)->i64{-value}
            fn main()->i64{let mut row=Row{x:42};negate(Row{x:42})+negate(&row)+negate(&mut row)}
        "#,
            264,
        ),
        (
            "borrowed-field",
            r#"
            struct Row{x:i64}struct Holder<'a>{value:&'a Row}
            impl std::ops::Neg for Row{type Output=i64;fn neg(self)->i64{77}}
            impl std::ops::Neg for &Row{type Output=i64;fn neg(self)->i64{88}}
            fn apply(holder:&Holder)->i64{-holder.value}
            fn main()->i64{let row=Row{x:42};let holder=Holder{value:&row};apply(&holder)}
        "#,
            88,
        ),
        (
            "retained-borrowed-fields",
            r#"
            struct Row { left:i64, right:i64 }
            impl std::ops::Neg for &Row {
                type Output=i64;
                fn neg(self)->i64 {
                    let mut value=self.right;
                    while value>self.left { value-=1; }
                    value+self.right
                }
            }
            fn main()->i64 { let row=Row{left:19,right:23}; -(&row) }
        "#,
            42,
        ),
        (
            "retained-reference-self-return",
            r#"
            struct Row { left:i64, right:i64 }
            impl<'a> std::ops::Neg for &'a Row {
                type Output=Self;
                fn neg(self)->Self {
                    let mut value=self.right;
                    while value>self.left { value-=1; }
                    self
                }
            }
            fn main()->i64 {
                let row=Row{left:19,right:23};
                let returned=-(&row);
                returned.left+returned.right
            }
        "#,
            42,
        ),
        (
            "two-forwarding-aliases",
            r#"
            struct Row{x:i64}
            impl std::ops::Neg for &Row{type Output=i64;fn neg(self)->i64{88}}
            mod child {
                mod nested {pub fn negate<T:std::ops::Neg<Output=i64>>(value:T)->i64{-value}}
                pub use nested::negate as relay;
            }
            use child::relay as run;
            fn main()->i64{let row=Row{x:42};run(&row)}
        "#,
            88,
        ),
        (
            "primitive-generic",
            r#"fn negate<T:std::ops::Neg<Output=T>>(value:T)->T{-value}fn main()->i64{negate(42i64)}"#,
            -42,
        ),
    ] {
        let path = temp_path(&format!("retained-neg-{name}.rs"));
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            for target in [CompileTarget::Jit, CompileTarget::Native] {
                let out = temp_path("retained-neg-native");
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(report.success, "{name} {target:?} {profile:?}: {report:?}");
                if target == CompileTarget::Jit {
                    assert_eq!(
                        report.eval_result,
                        Some(EvalValue::Int(expected)),
                        "{name} {profile:?}: {report:?}"
                    );
                } else {
                    assert_eq!(
                        std::process::Command::new(&out).status().unwrap().code(),
                        Some((expected & 255) as i32),
                        "{name} {profile:?}"
                    );
                    fs::remove_file(out).unwrap();
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
#[test]
fn rust_callable_bounds_execute_exact_function_items_and_anonymous_parameters() {
    for source in [
        "static mut ORDER:i32=0;fn visit<F:FnMut(i32)>(mut f:F){f(4);f(2);}fn record(x:i32){unsafe{ORDER=ORDER*10+x;}}fn main()->i32{visit(record);unsafe{ORDER}}",
        "static mut VALUE:i64=0;fn visit<T>(x:T,mut f:impl FnMut(T)->()){f(x);}fn save(x:i64)->(){unsafe{VALUE=x;}}fn main()->i64{visit(42i64,save);unsafe{VALUE}}",
        "fn apply<F:FnMut(i64)->i64>(value:i64,mut f:F)->i64{f(value)}fn plus(value:i64)->i64{value+2}fn main()->i64{apply(40i64,plus)}",
        "fn apply(value:i64,mut f:impl FnMut(i64)->i64)->i64{f(value)}fn plus(value:i64)->i64{value+2}fn main()->i64{apply(40i64,plus)}",
        "use std::ops::FnMut as Callback;fn apply<F>(value:i64,mut f:F)->i64 where F:Callback(i64)->i64{f(value)}fn plus(value:i64)->i64{value+2}fn main()->i64{apply(40i64,plus)}",
        "mod nested{pub fn apply(value:i64,mut f:impl FnMut(i64)->i64)->i64{f(value)}}use nested::apply as run;fn plus(value:i64)->i64{value+2}fn main()->i64{run(40i64,plus)}",
        "fn apply<T>(value:T,mut f:impl FnMut(T)->i64)->i64{f(value)}fn plus(value:i64)->i64{value+2}fn main()->i64{apply(40i64,plus)}",
        "struct __in_impl_trait_0{value:i64}fn apply(mut f:impl FnMut(i64)->i64)->__in_impl_trait_0{__in_impl_trait_0{value:f(40i64)}}fn plus(value:i64)->i64{value+2}fn main()->i64{apply(plus).value}",
        "fn apply<F:FnMut(i64)->i64>(value:i64,f:&mut F)->i64{f(value)}fn plus(value:i64)->i64{value+2}fn main()->i64{let mut f=plus;apply(40i64,&mut f)}",
        "fn apply<F:FnMut(i64)->i64>(mut f:F)->i64{f(17i64)+f(21i64)}fn plus(value:i64)->i64{value+2}fn main()->i64{apply(plus)}",
        "fn apply<F:FnMut(i64)->i64>(mut f:F)->i64{let mut sum=0i64;for value in [17i64,21i64]{sum+=f(value);}sum}fn plus(value:i64)->i64{value+2}fn main()->i64{apply(plus)}",
        "fn apply(mut f:impl FnMut(i64,i64)->i64,mut g:impl FnMut()->i64)->i64{f(17i64,g())}fn plus(a:i64,b:i64)->i64{a+b+2}fn seed()->i64{23}fn main()->i64{apply(plus,seed)}",
        "fn tagged<T>(name:&str,value:T,other:T)->T{if name==\"signal\"{value}else{other}}fn apply<F:FnMut(i64)->i64>(mut f:F)->i64{f(40i64)}fn plus(value:i64)->i64{value+2}fn main()->i64{tagged(\"signal\",apply(plus),7i64)}",
    ] {
        let path = temp_path("callable-bound.rs");
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            for target in [CompileTarget::Jit, CompileTarget::Native] {
                let out = temp_path("callable-bound-native");
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(
                    report.success && report.degradations.is_empty(),
                    "{source} {target:?} {profile:?}: {report:?}"
                );
                if target == CompileTarget::Jit {
                    assert_eq!(
                        report.eval_result,
                        Some(EvalValue::Int(42)),
                        "{source}: {report:?}"
                    );
                } else {
                    assert_eq!(
                        std::process::Command::new(&out).status().unwrap().code(),
                        Some(42),
                        "{source}"
                    );
                    fs::remove_file(out).unwrap();
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
#[test]
fn rust_callable_bounds_refuse_unproved_signatures_traits_and_explicit_anonymous_slots() {
    for source in [
        "fn visit<F:FnMut(i32)>(mut f:F){f(1);}fn take(_:i32)->i32{1}fn main(){visit(take);}",
        "fn visit<F:FnMut(i32)>(mut f:F){f(1);}fn take(_:u32){}fn main(){visit(take);}",
        "fn visit<F:FnMut(i32)>(mut f:F){f(1u32);}fn take(_:i32){}fn main(){visit(take);}",
        "fn visit<F:FnMut(i32)>(mut f:F){let unit=f(1);}fn take(_:i32){}fn main(){visit(take);}",
        "fn visit<F:FnMut(())>(mut f:F){f(());}fn take(_:()){}fn main(){visit(take);}",
        "fn visit<F:FnMut(i32)>(f:&mut F){f(1);}fn take(_:i32){}fn main(){visit(&mut take);}",
        "fn visit<T>(x:T,mut f:impl FnMut(T)){f(x);}fn take(_:&i32){}fn main(){visit(&1i32,take);}",
        "fn visit<F:FnMut(i32)>(mut f:F){f(1);}fn take(_:i32){}fn main(){visit(take as fn(i32));}",
        "fn visit(f:fn(i32)){f(1);}fn take(_:i32){}fn main(){visit(take);}",
        "fn apply<F:FnMut(u64)->i64>(mut f:F)->i64{42}fn plus(value:i64)->i64{value+2}fn main()->i64{apply(plus)}",
        "fn apply<F:FnMut(i64)->u64>(mut f:F)->i64{42}fn plus(value:i64)->i64{value+2}fn main()->i64{apply(plus)}",
        "fn apply<F:FnMut(i64)->i64+Unknown>(mut f:F)->i64{42}fn plus(value:i64)->i64{value+2}fn main()->i64{apply(plus)}",
        "trait FnMut{}fn apply<F:FnMut(i64)->i64>(mut f:F)->i64{42}fn plus(value:i64)->i64{value+2}fn main()->i64{apply(plus)}",
        "fn apply(mut f:impl FnMut(i64)->i64)->i64{42}fn plus(value:i64)->i64{value+2}fn main()->i64{apply::<fn(i64)->i64>(plus)}",
        "mod nested{pub fn apply(mut f:impl FnMut(i64)->i64)->i64{42}}use nested::apply as run;fn plus(value:i64)->i64{value+2}fn main()->i64{run::<fn(i64)->i64>(plus)}",
        "fn apply<F:FnMut(i64)->i64>(mut f:F)->i64{42}unsafe fn plus(value:i64)->i64{value+2}fn main()->i64{apply(plus)}",
        "fn apply<F:FnMut(i64)->i64>(mut f:F)->i64{42}extern \"C\" fn plus(value:i64)->i64{value+2}fn main()->i64{apply(plus)}",
        "#![no_implicit_prelude] mod nested{pub fn apply(mut f:impl FnMut(i64)->i64)->i64{42}}fn plus(value:i64)->i64{value+2}fn main()->i64{nested::apply(plus)}",
        "trait FnMut{}mod nested{use super::FnMut;pub fn apply(mut f:impl FnMut(i64)->i64)->i64{42}}fn plus(value:i64)->i64{value+2}fn main()->i64{nested::apply(plus)}",
        "fn apply(mut f:impl FnMut(i64)->i64)->i64{42}fn main()->i64{let unused=apply::<fn(i64)->i64>;42}",
        "type A=A;fn apply<F:FnMut(A)->i64>(mut f:F)->i64{42}fn plus(value:i64)->i64{value+2}fn main()->i64{apply(plus)}",
        "fn apply<T>(value:T,mut f:impl FnMut(i64)->i64)->T{40i64}fn plus(value:i64)->i64{value+2}fn main()->i64{apply(42i64,plus)}",
        "fn apply<F:FnMut(i64)->i64>(mut f:F)->F{plus}fn plus(value:i64)->i64{value+2}fn main()->i64{let f=apply(plus);f(40i64)}",
        "fn apply<T>(value:T,mut f:impl FnMut(T)->i64)->i64{f(40i64)}fn plus(value:i64)->i64{value+2}fn main()->i64{apply(42i64,plus)}",
        "fn apply<F:FnMut(i64)->i64>(mut f:F)->i64{let first=f;let second=f;42}fn plus(value:i64)->i64{value+2}fn main()->i64{apply(plus)}",
        "mod nested{pub fn apply<T>(value:T,mut f:impl FnMut(i64)->i64)->T{40i64}}use nested::apply as run;fn plus(value:i64)->i64{value+2}fn main()->i64{run(42i64,plus)}",
        "fn apply<T>(values:Vec<T>,mut f:impl FnMut(i64)->i64)->i64{for value in values{let first=value;let second=value;}42}fn plus(value:i64)->i64{value+2}fn main()->i64{apply(vec![1i64],plus)}",
        "fn apply<F:FnMut(i64)->i64>(f:F)->i64{f(40i64)}fn plus(value:i64)->i64{value+2}fn main()->i64{apply(plus)}",
        "fn apply<F:FnMut(i64)->i64>(mut f:F)->i64{let g=f;g(40i64)}fn plus(value:i64)->i64{value+2}fn main()->i64{apply(plus)}",
        "fn apply<F:FnMut(i64)->i64>(name:String,mut f:F)->i64{42}fn plus(value:i64)->i64{value+2}fn main()->i64{apply(\"borrowed\",plus)}",
    ] {
        let path = temp_path("callable-bound-unproved.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            let out = temp_path("callable-bound-unproved-native");
            let report = compile_owned(&default_request(
                path.clone(),
                target,
                Some("main"),
                Some(out.clone()),
            ));
            assert!(
                !report.success
                    && !report.execution_started
                    && report.artifact_path.is_none()
                    && !out.exists(),
                "{source}: {report:?}"
            );
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn retained_neg_bounds_do_not_discharge_unrelated_or_wrong_source_obligations() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "struct Row{x:i64}impl std::ops::Neg for Row{type Output=i64;fn neg(self)->i64{77}}fn negate<T:std::ops::Neg<Output=i64>+MissingTrait>(value:T)->i64{-value}fn main()->i64{negate(Row{x:42})}",
        "struct Row{x:i64}impl std::ops::Neg for Row{type Output=i64;fn neg(self)->i64{77}}fn negate<T:MissingTrait>(value:T)->i64{-value}fn main()->i64{negate(Row{x:42})}",
        "trait Neg{type Output;}struct Row{x:i64}impl std::ops::Neg for Row{type Output=i64;fn neg(self)->i64{77}}fn negate<T:Neg<Output=i64>>(value:T)->i64{-value}fn main()->i64{negate(Row{x:42})}",
        "fn negate<T:std::ops::Neg<Output=u64>>(value:T)->u64{-value}fn main()->i64{negate(42i64) as i64}",
        "struct Row{x:i64}impl std::ops::Neg for Row{type Output=i32;fn neg(self)->i32{42}}fn negate<T:std::ops::Neg<Output=i32>>(value:T)->i64{-value}fn main()->i64{negate(Row{x:42})}",
        "fn negate<T:std::ops::Neg<Output=T>>(value:T)->T{-value}fn main()->i64{negate(42u64) as i64}",
    ] {
        let path = temp_path("retained-neg-bound-unproved.rs");
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            for target in [CompileTarget::Jit, CompileTarget::Native] {
                let artifact = temp_path("retained-neg-bound-unproved-artifact");
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(artifact.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(
                    !report.success && !report.execution_started && report.eval_result.is_none(),
                    "{source} {target:?} {profile:?}: {report:?}"
                );
                assert!(
                    report.artifact_path.is_none()
                        && report.executable_path.is_none()
                        && report.external_invocations.is_empty()
                        && !artifact.exists(),
                    "{report:?}"
                );
            }
        }
        fs::remove_file(path).unwrap();
    }
}
#[test]
fn raw_dependency_artifacts_retain_neg_output_proof_until_generic_normalization() {
    use crate::core_ir::{Expr, Stmt, rust_generics};
    let dependency=crate::compiler::rust_front::parse_rust_artifact_source("pub struct Row{x:i64}impl std::ops::Neg for Row{type Output=usize;fn neg(self)->usize{42}}pub fn negate<T:std::ops::Neg<Output=usize>>(value:T)->usize{-value}","dep").unwrap();
    let mut main =
        crate::compiler::rust_front::parse_rust_artifact_source("fn main()->i64{42}", "main")
            .unwrap();
    crate::cargo_linker::merge_dependency_artifacts(&mut main, vec![("dep".into(), dependency)])
        .unwrap();
    let mut proofs = Vec::new();
    crate::core_opt::map_decl_exprs_mut(&mut main.semantic.decls, &mut |expression| {
        if let Expr::Unary { op, .. } = expression
            && let Some(proof) = rust_generics::decode_neg_implementation(op)
        {
            proofs.push(proof);
        }
    });
    assert_eq!(
        proofs.len(),
        1,
        "raw artifact merge must retain authoritative proof"
    );
    assert_eq!(
        proofs[0].output,
        crate::core_ir::Typ::Named("#rust-integer-usize".into())
    );
    let normalized =
        crate::typecheck::normalize_module(crate::parser_registry::ParserId::Rust, &main.semantic);
    for decl in &normalized.decls {
        if let crate::core_ir::Decl::Function { body, .. } = decl {
            assert!(!body.iter().any(|statement|matches!(statement,Stmt::Expr(Expr::Unary{op,..})if rust_generics::is_neg_implementation(op))),"private implementation metadata must be removed before emission");
        }
    }
}

#[test]
fn retained_neg_post_inline_failure_aborts_before_execution() {
    let path = temp_path("ambiguous-post-inline-neg.rs");
    fs::write(
        &path,
        r#"
        struct Row{x:i64}
        impl std::ops::Neg for Row{type Output=i64;fn neg(self)->i64{77}}
        impl std::ops::Neg for Row{type Output=i64;fn neg(self)->i64{99}}
        fn negate<T:std::ops::Neg<Output=i64>>(value:T)->i64{-value}
        fn main()->i64{negate(Row{x:42})}
    "#,
    )
    .unwrap();
    for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
        let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
        request.profile = profile;
        let report = compile_owned(&request);
        assert!(!report.success, "{profile:?}: {report:?}");
        assert_eq!(
            report.reason_code.as_deref(),
            Some("rust-unary-resolution-failed"),
            "{profile:?}: {report:?}"
        );
        assert!(report.reason.as_deref().unwrap_or("").contains("ambiguous"));
        assert!(report.eval_result.is_none());
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn directory_rust_crate_root_is_parsed_once_and_retains_neg_binding() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let root = temp_path("retained-root-project");
    let src = root.join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(root.join("Cargo.toml"), "[package]\nname=\"retained-root-control\"\nversion=\"0.1.0\"\nedition=\"2021\"\n[lib]\npath=\"src/lib.rs\"\n").unwrap();
    fs::write(src.join("lib.rs"), "struct Row{x:i64}impl std::ops::Neg for Row{type Output=i64;fn neg(self)->i64{77}}fn main()->i64{-Row{x:42}}").unwrap();
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        let mut request = default_request(src.clone(), CompileTarget::Jit, Some("main"), None);
        request.profile = profile;
        let report = compile_owned(&request);
        assert!(
            report.success && report.execution_started,
            "{profile:?}: {report:?}"
        );
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Int(77)),
            "{profile:?}: {report:?}"
        );
    }
    #[cfg(unix)]
    {
        let alias = src.join("alias.rs");
        std::os::unix::fs::symlink(src.join("lib.rs"), &alias).unwrap();
        let report = compile_owned(&default_request(
            alias,
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        assert!(
            report.success && report.execution_started,
            "canonical source identity: {report:?}"
        );
        assert_eq!(report.eval_result, Some(EvalValue::Int(77)));
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn distinct_rust_extra_sources_cannot_share_a_neg_proof_target_origin() {
    let root = temp_path("retained-extra-conflict");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("a.rs"), "struct Row{x:i64}impl std::ops::Neg for Row{type Output=i64;fn neg(self)->i64{77}}fn main()->i64{-Row{x:42}}").unwrap();
    fs::write(root.join("b.rs"), "struct Row{x:i64}impl std::ops::Neg for Row{type Output=i64;fn neg(self)->i64{88}}fn unrelated()->i64{42}").unwrap();
    for profile in [
        crate::emit_profile::EmitProfile::Default,
        crate::emit_profile::EmitProfile::Lean,
        crate::emit_profile::EmitProfile::Harden,
    ] {
        let artifact = root.join(format!("{profile:?}.artifact"));
        let mut request = default_request(
            root.clone(),
            CompileTarget::Jit,
            Some("main"),
            Some(artifact.clone()),
        );
        request.profile = profile;
        let report = compile_owned(&request);
        assert!(
            !report.success && !report.execution_started,
            "{profile:?}: {report:?}"
        );
        assert_eq!(
            report.reason_code.as_deref(),
            Some("dependency-resolution-failed"),
            "{report:?}"
        );
        assert_eq!(report.eval_result, None);
        assert!(!artifact.exists());
    }
    fs::remove_dir_all(root).unwrap();
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
#[test]
fn inline_argument_snapshots_preserve_order_once_lazy_and_nonlocal_exit() {
    for (name, source) in [
        (
            "duplicated-unused-lazy",
            "var trace:Int=0;fn touch(value:Int)->Int{trace=trace*10+value;return value;}fn duplicate(value:Int)->Int{return value+value;}fn ignore(value:Int)->Int{return 42;}fn positive(value:Int)->Bool{return value>0;}fn main()->Int{let first=duplicate(touch(1));let second=ignore(touch(2));if false&&positive(touch(3)){return 7;}if true||positive(touch(4)){if first==2&&second==42&&trace==12{return 42;}}return 7;}",
        ),
        (
            "global-before-write",
            "var state:Int=20;fn mutate()->Int{state=22;return 22;}fn combine(left:Int,right:Int)->Int{return left+right;}fn main()->Int{let result=combine(state,mutate());if result==42&&state==22{return 42;}return 7;}",
        ),
        (
            "argument-order",
            "var trace:Int=0;fn touch(value:Int)->Int{trace=trace*10+value;return value;}fn reverse(left:Int,right:Int)->Int{return right*10+left;}fn main()->Int{let value=reverse(touch(1),touch(2));if value==21&&trace==12{return 42;}return 7;}",
        ),
        (
            "nonlocal-exit",
            "fn ignore(value:Int)->Int{return 7;}fn main()->Int{return ignore({if true{return 42;}7});}",
        ),
    ] {
        let path = temp_path(&format!("inline-snapshot-{name}.in"));
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{name} {profile:?}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(42)),
                "{name} {profile:?}: {report:?}"
            );
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn inline_snapshots_preserve_unused_argument_type_validation() {
    let path = temp_path("inline-snapshot-invalid-argument.in");
    fs::write(&path, "fn text()->String{return \"wrong\";}fn ignore(value:Int)->Int{return 42;}fn main()->Int{return ignore(text());}").unwrap();
    for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
        let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
        request.profile = profile;
        let report = compile_owned(&request);
        assert!(!report.success, "{profile:?}: {report:?}");
        assert_eq!(
            report.reason_code.as_deref(),
            Some("verify-type-mismatch"),
            "{profile:?}: {report:?}"
        );
        assert!(!report.execution_started, "{profile:?}: {report:?}");
    }
    fs::remove_file(path).unwrap();
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
#[test]
fn effectful_snapshot_inlining_preserves_array_formal_refusals_across_profiles() {
    for (name, source) in [
        (
            "effectful-wrong-array",
            r#"fn ignore(value:[i64;2])->i64{42}fn producer(flag:bool)->&'static str{if flag{return "left";}return "right";}fn main()->i64{ignore(producer(true))}"#,
        ),
        (
            "pure-wrong-array-with-effect",
            r#"fn ignore(value:[i64;2],side:i64)->i64{42}fn producer(flag:bool)->i64{if flag{return 1;}return 2;}fn main()->i64{ignore("wrong",producer(true))}"#,
        ),
    ] {
        let path = temp_path(&format!("snapshot-proof-{name}.rs"));
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(!report.success, "{name} {profile:?}: {report:?}");
            assert!(
                report.eval_result.is_none(),
                "{name} {profile:?}: {report:?}"
            );
            assert!(!report.execution_started, "{name} {profile:?}: {report:?}");
        }
        fs::remove_file(path).unwrap();
    }
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
#[test]
fn rust_impl_local_associated_outputs_execute_and_refuse_unresolved_contracts() {
    for (name, source, expected) in [
        (
            "owned",
            "struct Row{x:i64}impl std::ops::Neg for Row{type Output=i64;fn neg(self)->Self::Output{let value:Self::Output=77;value}}fn main()->i64{-Row{x:42}}\n",
            Some(77),
        ),
        (
            "borrowed",
            "struct Row{x:i64}impl std::ops::Neg for &Row{type Output=i64;fn neg(self)->Self::Output{88}}fn main()->i64{let value=Row{x:42};-&value}\n",
            Some(88),
        ),
        (
            "aggregate",
            "struct Row{x:i64}impl std::ops::Neg for Row{type Output=Self;fn neg(self)->Self::Output{self}}fn main()->i64{(-Row{x:42}).x}\n",
            Some(42),
        ),
        (
            "u64-output",
            "struct Row{x:i64}impl std::ops::Neg for Row{type Output=u64;fn neg(self)->Self::Output{18446744073709551615u64}}fn main()->i64{if (-Row{x:42})==18446744073709551615u64{42}else{7}}\n",
            Some(42),
        ),
        (
            "trait-alias",
            "use std::ops::Neg as Minus;struct Row{x:i64}impl Minus for Row{type Output=i64;fn neg(self)->Self::Output{77}}fn main()->i64{-Row{x:42}}",
            Some(77),
        ),
        (
            "scoped-traits",
            "struct Row{x:i64}trait Other{type Output;fn other(self)->Self::Output;}impl Other for Row{type Output=u64;fn other(self)->Self::Output{42u64}}impl std::ops::Neg for Row{type Output=i64;fn neg(self)->Self::Output{77}}fn main()->i64{if (-Row{x:42})==77&&<Row as Other>::other(Row{x:42})==42u64{42}else{7}}",
            Some(42),
        ),
        (
            "qualified-projection",
            "struct Row{x:i64}trait Other{type Output;}impl Other for Row{type Output=i64;}impl std::ops::Neg for Row{type Output=<Self as Other>::Output;fn neg(self)->Self::Output{77}}fn main()->i64{-Row{x:42}}",
            None,
        ),
        (
            "cycle-invalid",
            "struct Row{x:i64}impl std::ops::Neg for Row{type Output=Self::Output;fn neg(self)->Self::Output{77}}fn main()->i64{-Row{x:42}}",
            None,
        ),
        (
            "signature-invalid",
            "struct Row{x:i64}impl std::ops::Neg for Row{type Output=i64;fn neg(self)->u64{77}}fn main()->i64{-Row{x:42}}",
            None,
        ),
    ] {
        let path = temp_path(&format!("associated-output-{name}.rs"));
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            if let Some(expected) = expected {
                assert!(report.success, "{name} {profile:?}: {report:?}");
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(expected)),
                    "{name} {profile:?}: {report:?}"
                );
            } else {
                assert!(!report.success, "{name} {profile:?}: {report:?}");
                assert!(!report.execution_started, "{name} {profile:?}: {report:?}");
                assert!(
                    report.eval_result.is_none(),
                    "{name} {profile:?}: {report:?}"
                );
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_value_only_associated_cycles_refuse_even_in_dead_conditions() {
    for condition in [
        "if false { Self::Output::new(); }",
        "false && { Self::Output::new(); true };",
        "true || { Self::Output::new(); false };",
    ] {
        let source = format!(
            "struct Row;trait Build{{type Output;fn make()->i64;}}impl Build for Row{{type Output=Self::Output;fn make()->i64{{{condition}42}}}}fn main()->i64{{<Row as Build>::make()}}"
        );
        let parsed = crate::compiler::rust_front::parse_rust_source(&source).unwrap();
        let error = crate::native_emit::c_backend::emit_c_module(&parsed).unwrap_err();
        assert!(error.contains("source-type-proof"), "{error}");
        let path = temp_path("associated-value-only-cycle.rs");
        fs::write(&path, &source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                let out = temp_path("associated-value-only-cycle.artifact");
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(
                    !report.success,
                    "{condition} {target:?} {profile:?}: {report:?}"
                );
                assert!(!report.execution_started, "{report:?}");
                assert_eq!(report.eval_result, None);
                assert_eq!(report.artifact_path, None);
                assert!(!out.exists());
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
#[test]
fn rust_tuple_references_preserve_negation_receiver_identity() {
    for (name, source, expected) in [
        (
            "direct-borrow",
            "struct Row{x:i64}impl std::ops::Neg for Row{type Output=i64;fn neg(self)->i64{77}}impl std::ops::Neg for &Row{type Output=i64;fn neg(self)->i64{88}}fn evaluate()->i64{let row=Row{x:42};-&row}fn main()->i64{evaluate()}",
            88,
        ),
        (
            "inferred-tuple",
            "struct Row{x:i64}impl std::ops::Neg for Row{type Output=i64;fn neg(self)->i64{77}}impl std::ops::Neg for &Row{type Output=i64;fn neg(self)->i64{88}}fn evaluate()->i64{let row=Row{x:42};let pair=(&row,0i64);-pair.0}fn main()->i64{evaluate()}",
            88,
        ),
        (
            "typed-tuple",
            "struct Row{x:i64}impl std::ops::Neg for Row{type Output=i64;fn neg(self)->i64{77}}impl std::ops::Neg for &Row{type Output=i64;fn neg(self)->i64{88}}fn evaluate()->i64{let row=Row{x:42};let pair:(&Row,i64)=(&row,0);-pair.0}fn main()->i64{evaluate()}",
            88,
        ),
        (
            "tuple-return",
            "struct Row{x:i64}impl std::ops::Neg for Row{type Output=i64;fn neg(self)->i64{77}}impl std::ops::Neg for &Row{type Output=i64;fn neg(self)->i64{88}}fn reference(row:&Row)->(&Row,i64){(row,0)}fn evaluate()->i64{let row=Row{x:42};-reference(&row).0}fn main()->i64{evaluate()}",
            88,
        ),
        (
            "tuple-ufcs",
            "struct Row{x:i64}impl std::ops::Neg for Row{type Output=i64;fn neg(self)->i64{77}}impl std::ops::Neg for &Row{type Output=i64;fn neg(self)->i64{88}}fn evaluate()->i64{let row=Row{x:42};let pair=(&row,0i64);<&Row as std::ops::Neg>::neg(pair.0)}fn main()->i64{evaluate()}",
            88,
        ),
        (
            "combined-shapes",
            "struct Row{x:i64}impl std::ops::Neg for Row{type Output=i64;fn neg(self)->i64{77}}impl std::ops::Neg for &Row{type Output=i64;fn neg(self)->i64{88}}fn main()->i64{let row=Row{x:42};let borrowed=(&row,0i64);let owned=(Row{x:1},0i64);-borrowed.0+-owned.0}",
            165,
        ),
    ] {
        let path = temp_path(&format!("tuple-reference-{name}.rs"));
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(report.success, "{name} {profile:?}: {report:?}");
            assert_eq!(
                report.eval_result,
                Some(EvalValue::Int(expected)),
                "{name} {profile:?}: {report:?}"
            );
        }
        fs::remove_file(path).unwrap();
    }
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
#[test]
fn rust_associated_cycles_cannot_disappear_through_zero_argument_inlining() {
    for (name, output, entry, expected) in [
        ("cycle", "Self::Output", "<Row as Other>::make()", None),
        ("concrete", "i64", "<Row as Other>::make()", Some(42)),
        ("unused-cycle", "Self::Output", "42", None),
    ] {
        let source = format!(
            "trait Other{{type Output;fn make()->Self::Output;}}struct Row;\
             impl Other for Row{{type Output={output};fn make()->Self::Output{{42}}}}\
             fn main()->i64{{{entry}}}"
        );
        let path = temp_path(&format!("associated-cycle-{name}.rs"));
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            if let Some(expected) = expected {
                assert!(
                    report.success && report.execution_started,
                    "{name} {profile:?}: {report:?}"
                );
                assert_eq!(
                    report.eval_result,
                    Some(EvalValue::Int(expected)),
                    "{name} {profile:?}: {report:?}"
                );
            } else {
                assert!(
                    !report.success && !report.execution_started,
                    "{name} {profile:?}: {report:?}"
                );
                assert!(
                    report.eval_result.is_none(),
                    "{name} {profile:?}: {report:?}"
                );
                assert_eq!(
                    report.reason_code.as_deref(),
                    Some("rust-invalid-associated-type")
                );
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_integer_source_errors_refuse_all_profiles_without_artifacts() {
    for source in [
        "mod hidden{fn helper()->i64{42}}fn main()->i64{crate::hidden::helper()}",
        "mod hidden{pub type helper=i64;fn helper()->i64{42}}fn main()->i64{crate::hidden::helper()}",
        "fn Value(){}type Byte=Value;fn main()->i64{let value:Byte;42}",
        "fn Value(){}type Byte=Value;fn main()->i64{if false{let value:Byte;}42}",
        "fn main()->i64{u8::wrapping_add(true,1);42}",
        "fn main()->i64{u8::wrapping_add(1,1.0);42}",
        "fn main(args:Vec<String>)->i64{u8::wrapping_add(\"x\",1);42}",
        "fn main()->i64{let value=u8::wrapping_sub(1u8);42}",
        "fn main()->i64{if false{u8::wrapping_mul(1u8,2u8,3u8);}42}",
        "fn main()->i64{let value=true || u8::wrapping_add()==0u8;42}",
        "fn main()->i64{let value=u8::wrapping_mul(2u16,3u8);42}",
        "fn main()->i64{if false{u8::wrapping_sub(2u8,1u16);}42}",
        "fn main()->i64{let value=false && {let result:u16=u8::wrapping_add(1u8,2u8);true};42}",
        "fn main()->i64{if false{let value=u8::MAX+1u16;}42}",
        "fn main()->i64{if false{let value=u8::MAX==1u16;}42}",
        "fn main()->i64{if false{let value:i64=u8::MAX;}42}",
        "fn main()->i64{if false{let value:i8=u64::BITS;}42}",
        "fn main()->i64{let value=u64::MAX;if false{value();}42}",
        "fn main()->i64{if false{({u64::MAX})();}42}",
        "fn choose<T>(a:T,b:T)->T{a}fn main()->i64{let value=42u64;let result=choose(*&value,7i64);42}",
        "fn relay(v:Option<u16>)->Option<u8>{v}fn main()->i64{match relay(Some(300u16)){Some(n)=>n as i64,None=>7}}",
        "type Word=Option<u16>;fn take(v:Option<i16>)->i64{42}fn relay(v:Word)->i64{take(v)}fn main()->i64{relay(None)}",
    ] {
        let parsed = crate::compiler::rust_front::parse_rust_source(source).unwrap();
        assert!(
            crate::native_emit::c_backend::emit_c_module(&parsed).is_err(),
            "{source}"
        );
        let path = temp_path("integer-source-invalid.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for entry in [None, Some("main")] {
                for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                    let out = temp_path("integer-source-invalid.artifact");
                    let mut request =
                        default_request(path.clone(), target, entry, Some(out.clone()));
                    request.profile = profile;
                    let report = compile_owned(&request);
                    assert!(
                        !report.success,
                        "{source} {target:?} {profile:?}: {report:?}"
                    );
                    assert!(!report.execution_started);
                    assert_eq!(report.eval_result, None);
                    assert_eq!(report.artifact_path, None);
                    assert!(!out.exists());
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_used_type_alias_cycles_refuse_before_optimization_without_artifacts() {
    for (name, body) in [
        ("live-declaration", "let value:A;42"),
        ("cold-branch", "if false{let value:A;}42"),
        ("lazy-and", "false && {let value:A;true};42"),
        ("lazy-or", "true || {let value:A;false};42"),
    ] {
        let source = format!("type A=B;type B=A;fn main()->i64{{{body}}}");
        let parsed = crate::compiler::rust_front::parse_rust_source(&source).unwrap();
        assert!(
            crate::typecheck::TypeChecker::new()
                .typed_proof_functions(&parsed.decls)
                .get("main")
                .is_some_and(crate::core_ir::type_proofs::ResolutionFailure::is_invalid),
            "{name}: {parsed:?}"
        );
        assert!(crate::native_emit::c_backend::emit_c_module(&parsed).is_err());
        let path = temp_path(&format!("type-alias-cycle-{name}.rs"));
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for entry in [None, Some("main")] {
                for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                    let out = temp_path("type-alias-cycle.artifact");
                    let mut request =
                        default_request(path.clone(), target, entry, Some(out.clone()));
                    request.profile = profile;
                    let report = compile_owned(&request);
                    assert!(
                        !report.success && !report.execution_started,
                        "{name} {target:?} {entry:?} {profile:?}: {report:?}"
                    );
                    assert_eq!(
                        report.reason_code.as_deref(),
                        Some("rust-invalid-associated-type"),
                        "{report:?}"
                    );
                    assert_eq!(report.eval_result, None);
                    assert_eq!(report.eval_exit_code, None);
                    assert_eq!(report.artifact_path, None);
                    assert_eq!(report.executable_path, None);
                    assert_eq!(report.abi_path, None);
                    assert!(report.external_invocations.is_empty());
                    assert!(!out.exists());
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_invalid_type_proofs_in_unused_code_refuse_before_entry_pruning() {
    for source in [
        "type A=B;type B=A;fn unused()->i64{let value:A;77}fn main()->i64{42}",
        "type Byte=u8;type Byte=u16;fn unused(){let value:Byte;}fn main()->i64{42}",
        "type A=B;type B=A;static UNUSED:A=0;fn main()->i64{42}",
    ] {
        let path = temp_path("unused-invalid-source.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for entry in [None, Some("main")] {
                for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                    let out = temp_path("unused-invalid-source.artifact");
                    let mut request =
                        default_request(path.clone(), target, entry, Some(out.clone()));
                    request.profile = profile;
                    let report = compile_owned(&request);
                    assert!(
                        !report.success && !report.execution_started,
                        "{source} {target:?} {entry:?} {profile:?}: {report:?}"
                    );
                    assert_eq!(
                        report.reason_code.as_deref(),
                        Some("rust-invalid-associated-type")
                    );
                    assert_eq!(report.eval_result, None);
                    assert_eq!(report.eval_exit_code, None);
                    assert_eq!(report.artifact_path, None);
                    assert_eq!(report.executable_path, None);
                    assert_eq!(report.abi_path, None);
                    assert!(report.external_invocations.is_empty());
                    assert!(!out.exists());
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_type_alias_cycle_in_an_explicitly_selected_helper_refuses_without_artifacts() {
    let source = "type A=B;type B=A;fn bad()->i64{let value:A;77}fn main()->i64{42}";
    let path = temp_path("type-alias-cycle-selected-helper.rs");
    fs::write(&path, source).unwrap();
    for target in [CompileTarget::Jit, CompileTarget::Native] {
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            let out = temp_path("type-alias-cycle-helper.artifact");
            let mut request = default_request(path.clone(), target, Some("bad"), Some(out.clone()));
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(
                !report.success && !report.execution_started,
                "{target:?} {profile:?}: {report:?}"
            );
            assert_eq!(
                report.reason_code.as_deref(),
                Some("rust-invalid-associated-type")
            );
            assert_eq!(report.eval_result, None);
            assert_eq!(report.artifact_path, None);
            assert_eq!(report.executable_path, None);
            assert_eq!(report.abi_path, None);
            assert!(!out.exists());
        }
    }
    fs::remove_file(path).unwrap();
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
#[test]
fn rust_concrete_aliases_and_scoped_imports_preserve_values() {
    for (name, source) in [
        (
            "concrete-chain",
            "type A=B;type B=i64;fn main()->i64{let value:A;42}",
        ),
        (
            "concrete-assignment",
            "type A=B;type B=i64;fn main()->i64{let value:A;value=42;value}",
        ),
        (
            "owned-glob-in-result",
            "mod owned{pub type Word=u64;}use owned::*;fn answer()->Result<Word,i64>{Ok(42)}fn main()->Result<Word,i64>{answer()}",
        ),
        (
            "owned-glob-inner-scope",
            "type Word=u8;mod owned{pub type Word=u64;}fn main()->i64{use owned::*;let value:Word=4294967296;((value>>32)+41)as i64}",
        ),
        (
            "owned-glob-private-reexport-back-edge",
            "pub use common::*;mod common{pub use inner::*;mod inner{pub use path::*;pub use iter::*;mod path{pub type Word=u64;}mod iter{use crate::Word;pub type Selected=Word;}}}fn main()->i64{let value:Selected=4294967296;((value>>32)+41)as i64}",
        ),
        (
            "block-import-chain",
            "mod values{pub fn answer()->i64{42}}fn main()->i64{use values::answer as First;use First as Second;Second()}",
        ),
        (
            "block-import-chain-global-decoy",
            "fn First()->i64{7}mod values{pub fn answer()->i64{42}}fn main()->i64{use values::answer as First;use First as Second;Second()}",
        ),
        (
            "block-prefix-type-value-namespaces",
            "mod values{pub fn answer()->i64{42}}mod functions{pub fn values(){}}fn main()->i64{{use functions::values;use values::answer as Second;Second()}}",
        ),
        (
            "block-module-import-prefix",
            "mod values{pub fn answer()->i64{42}}fn main()->i64{use values as V;use V::answer as Second;Second()}",
        ),
        (
            "block-nested-module-import-prefix",
            "mod parent{pub mod values{pub fn answer()->i64{42}}pub fn run()->i64{use self::values as V;use V::answer as Second;Second()}}fn main()->i64{parent::run()}",
        ),
        (
            "separate-type-and-value-namespaces",
            "type Result=i64;fn Result(value:i64)->i64{if value==0{return 42;}Result(value-1)}fn main()->i64{Result(2)}",
        ),
        (
            "module-and-imported-value-share-name",
            "mod answer{pub fn answer()->i64{21}}use answer::answer;fn main()->i64{answer()+answer::answer()}",
        ),
        (
            "alias-cfg-control-0",
            "#[cfg(any())]type Byte=u16;#[cfg(not(any()))]type Byte=u8;fn main()->i64{Byte::wrapping_add(255,43) as i64}",
        ),
        (
            "alias-cfg-control-1",
            "mod other{pub type Byte=u16;}#[cfg(any())]use other::Byte;type Byte=u8;fn main()->i64{Byte::wrapping_add(255,43) as i64}",
        ),
        (
            "alias-cfg-control-2",
            "#[cfg(any())]type Byte=Byte;type Byte=u8;fn main()->i64{Byte::wrapping_add(255,43) as i64}",
        ),
        (
            "alias-cfg-control-3",
            "mod values{pub fn Byte()->i64{7}}use values::Byte;type Byte=u8;fn main()->i64{if Byte()==7{Byte::wrapping_add(255,43) as i64}else{0}}",
        ),
        (
            "alias-cfg-control-4",
            "mod values{pub fn Byte()->i64{7}}type Byte=u8;fn main()->i64{{use values::Byte;if Byte()==7{Byte::wrapping_add(255,43) as i64}else{0}}}",
        ),
        (
            "alias-cfg-control-5",
            "#[cfg_attr(all(),cfg(any()))]type Byte=u16;#[cfg_attr(any(),cfg(any()))]type Byte=u8;fn main()->i64{Byte::wrapping_add(255,43) as i64}",
        ),
        (
            "alias-cfg-control-6",
            "fn u8(){}type Byte=u8;fn main()->i64{Byte::wrapping_add(255,43) as i64}",
        ),
    ] {
        let path = temp_path(&format!("type-alias-control-{name}.rs"));
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            let mut request = default_request(path.clone(), CompileTarget::Jit, Some("main"), None);
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(
                report.success && report.execution_started,
                "{name} {profile:?}: {report:?}"
            );
            assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{report:?}");
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_external_module_calls_preserve_function_namespaces_across_profiles() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (name, files) in [
        (
            "direct-child",
            vec![
                ("main.rs", "mod child;fn main()->i64{child::helper()}"),
                ("child.rs", "pub fn helper()->i64{42}"),
            ],
        ),
        (
            "module-member-names",
            vec![
                (
                    "main.rs",
                    "mod child;fn main()->i64{child::wrapping_add(child::MIN,22)}",
                ),
                (
                    "child.rs",
                    "pub const MIN:i64=20;pub fn wrapping_add(left:i64,right:i64)->i64{left+right}",
                ),
            ],
        ),
        (
            "crate-sibling",
            vec![
                (
                    "main.rs",
                    "mod alpha;mod shared;fn main()->i64{alpha::answer()}",
                ),
                ("alpha.rs", "pub fn answer()->i64{crate::shared::helper()}"),
                ("shared.rs", "pub fn helper()->i64{42}"),
            ],
        ),
    ] {
        let root = temp_path(&format!("rust-module-call-{name}"));
        fs::create_dir_all(&root).unwrap();
        for (file, source) in files {
            fs::write(root.join(file), source).unwrap();
        }
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            for target in [CompileTarget::Jit, CompileTarget::Native] {
                let out = root.join(format!("artifact-{profile:?}-{target:?}"));
                let mut request = default_request(
                    root.join("main.rs"),
                    target,
                    Some("main"),
                    Some(out.clone()),
                );
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(report.success, "{name} {profile:?} {target:?}: {report:?}");
                if target == CompileTarget::Jit {
                    assert!(report.execution_started, "{report:?}");
                    assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{report:?}");
                } else {
                    let result = std::process::Command::new(&out).output().unwrap();
                    assert_eq!(
                        result.status.code(),
                        Some(42),
                        "{name} {profile:?}: {result:?}"
                    );
                }
            }
        }
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn rust_private_module_function_calls_refuse_after_root_binding() {
    for (external, rooted) in [(false, true), (true, true), (false, false), (true, false)] {
        let root = temp_path("rust-private-module-call");
        fs::create_dir_all(&root).unwrap();
        let source = if external {
            fs::write(root.join("hidden.rs"), "fn helper()->i64{42}").unwrap();
            "mod hidden;fn main()->i64{crate::hidden::helper()}"
        } else {
            "mod hidden{fn helper()->i64{42}}fn main()->i64{crate::hidden::helper()}"
        };
        let source = if rooted {
            source.to_owned()
        } else {
            source.replace("crate::hidden", "hidden")
        };
        fs::write(root.join("main.rs"), source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            for target in [CompileTarget::Jit, CompileTarget::Native] {
                let out = root.join(format!("refused-{profile:?}-{target:?}"));
                let mut request = default_request(
                    root.join("main.rs"),
                    target,
                    Some("main"),
                    Some(out.clone()),
                );
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(
                    !report.success && !report.execution_started,
                    "external={external} {profile:?} {target:?}: {report:?}"
                );
                assert_eq!(report.eval_result, None);
                assert!(!out.exists());
            }
        }
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn rust_explicit_placeholders_infer_only_the_missing_type_arguments() {
    check_rust_execution_cases(&[
        (
            true,
            "fn first<T>(x:T,_y:T)->T{x}fn keep<A,B>(x:B)->B{x}fn main()->i64{let n:u8=first::<_>(17,5u8);keep::<bool,_>(25i64)+n as i64}",
        ),
        (
            true,
            "struct Row{n:i64}impl Row{fn pick<A,B>(&self,_a:A,b:B)->B{b}}fn main()->i64{let r=Row{n:3};r.pick::<u8,_>(7,17i64)+Row::pick::<_,i64>(&r,true,25i64)}",
        ),
        (
            true,
            "fn empty<A,B>(_a:A)->Option<B>{None}fn main()->i64{let x:Option<u16>=empty::<u8,_>(9u8);match x{None=>42,Some(_)=>7}}",
        ),
        (
            false,
            "fn empty<T>()->Option<T>{None}fn main()->i64{let x=empty::<_>();42}",
        ),
        (
            false,
            "fn bad<T>()->Option<T>{Some(9u8)}fn main()->i64{let x:Option<u8>=bad::<_>();42}",
        ),
        (false, "fn keep<A,B>(x:B)->B{x}fn main()->i64{keep(42i64)}"),
        (
            false,
            "fn keep<A,B>(x:B)->B{x}fn main()->i64{keep::<_,i64>(42i64)}",
        ),
        (
            false,
            "fn first<T>(x:T,_y:T)->T{x}fn main()->i64{first::<_>(256,3u8) as i64}",
        ),
        (
            false,
            "struct Row{n:i64}impl Row{fn pick<A,B>(&self,_a:A,b:B)->B{b}}fn main()->i64{let r=Row{n:3};if false{(&r).pick::<u8,_>(7u16,42i64);}42}",
        ),
    ]);
}

#[test]
fn rust_explicit_generic_calls_preserve_concrete_kinds_and_scopes() {
    for source in [
        r#"fn size<T>(s:&str,n:T)->i64{s.len() as i64}fn main()->i64{let text="abc".to_string();let alias=&text;size::<u8>(&text,7u8)*10+size(alias,4i64)*4}"#,
        "struct Row{n:i64}impl Row{fn pick<T>(&self,v:T)->T{v}}fn main()->i64{let r=Row{n:7};r.pick::<u8>(20u8) as i64+r.pick(22i64)}",
        "struct Row{n:i64}impl Row{fn read<T>(&self)->i64{self.n}}fn main()->i64{let r=Row{n:21};Row::read::<bool>(&r)+r.read::<u8>()}",
        "type Byte=u8;fn choose<Byte>(value:Byte)->Byte{value}fn main()->i64{if choose::<u16>(65535u16)==65535u16 && Byte::MAX==255u8{42}else{7}}",
        "fn choose<T>(value:T)->T{value}fn main()->i64{if choose::<bool>(true){choose::<i64>(42)}else{7}}",
        "fn choose<T>(value:T)->T{value}fn outer<T>(value:T)->T{choose::<T>(value)}fn main()->i64{outer::<i64>(42)}",
        "mod child{pub fn choose<T>(value:T)->T{value}}fn main()->i64{child::choose::<i64>(42)}",
        "type Byte=u16;fn choose<T>(value:T)->T{value}fn main()->i64{type Byte=u8;choose::<Byte>(42u8) as i64}",
        "mod values{pub fn choose<T>(value:T)->T{value}}use values::choose;fn main()->i64{choose::<u16>(42u16) as i64}",
        "fn choose<T>(value:T)->T{value}fn main()->i64{let pick=choose::<i64>;pick(42)}",
        "fn choose<T>(value:T)->T{value}fn main()->i64{let pick=choose::<u8>;let next=pick;next(42u8) as i64}",
        "struct Any{value:i64}fn choose<T>(value:T)->T{value}fn main()->i64{let first=choose(Any{value:17});let second=choose::<Any>(Any{value:25});first.value+second.value}",
        "enum Cell{Number{value:i64},Empty}fn choose<T>(a:T,b:T)->T{a}fn step()->i64{2}fn read(cell:&Cell)->i64{match cell{Cell::Number{value}=>{return choose(*value,[step();1][0]);},Cell::Empty=>7,_=>9}}fn main()->i64{read(&Cell::Number{value:42})}",
        "fn choose<T>(a:T,b:T)->T{a}fn read(value:&u64)->u64{choose(*value,7u64)}fn main()->i64{let value=42u64;read(&value) as i64}",
        "struct Row{left:i64,right:i64}fn choose<T>(a:&T,b:&T)->i64{42}fn main()->i64{let value=Box::new(Row{left:19,right:23});let reference=&value;choose(&*reference,&value)}",
        "struct Row{left:i64,right:i64}fn relay<T>(value:&Box<T>)->&Box<T>{&*value}fn main()->i64{let value=Box::new(Row{left:19,right:23});let reference=relay(&value);reference.left+reference.right}",
    ] {
        let path = temp_path("rust-explicit-generic.rs");
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            for target in [CompileTarget::Jit, CompileTarget::Native] {
                let out = temp_path("rust-explicit-generic-out");
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(
                    report.success && report.degradations.is_empty(),
                    "{source} {profile:?} {target:?}: {report:?}"
                );
                if target == CompileTarget::Jit {
                    assert_eq!(report.eval_result, Some(EvalValue::Int(42)));
                } else {
                    assert_eq!(
                        std::process::Command::new(&out).status().unwrap().code(),
                        Some(42)
                    );
                    fs::remove_file(&out).unwrap();
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_explicit_generic_type_errors_cannot_disappear_in_cold_branches() {
    for source in [
        r#"fn read<T>(s:&String,n:T)->T{n}fn main()->i64{read("abc",42i64)}"#,
        r#"fn read<T>(s:Option<&str>,n:T)->T{n}fn main()->i64{let s="abc".to_string();let v=Some(&s);read::<i64>(v,42i64)}"#,
        "struct Row{n:i64}impl Row{fn pick<T>(&self,v:T)->i64{self.n}}fn main()->i64{let r=Row{n:42};r.pick::<u8>(9i64)}",
        "struct Row{n:i64}impl Row{fn read<T>(&self)->i64{self.n}}fn main()->i64{let r=Row{n:42};r.read::<u8,bool>()}",
        "struct Row{n:i64}impl Row{fn read<T>(&self)->i64{self.n}}fn main()->i64{let r=Row{n:42};r.read()}",
        "struct Row{n:i64}impl Row{fn read<T>(&self)->i64{self.n}}fn main()->i64{let r=Row{n:42};Row::read::<u8>(r)}",
        "trait Good{}struct Row{n:i64}impl Row{fn read<T:Good>(&self)->i64{self.n}}fn main()->i64{let r=Row{n:42};r.read::<u8>()}",
        "fn choose<T>(value:T)->T{value}fn main()->i64{choose::<u8>(65535u16) as i64}",
        "fn choose<T>(value:T)->T{value}fn main()->i64{if false{choose::<u8>(65535u16);}42}",
        "fn choose<T>(value:T)->T{value}fn main()->i64{choose::<u8,u16>(42u8) as i64}",
        "mod hidden{fn choose<T>(value:T)->T{value}}fn main()->i64{crate::hidden::choose::<i64>(42)}",
        "fn choose<T>(value:T)->T{42u8}fn main()->i64{choose::<u8>(0u8) as i64}",
        "fn choose<T>(value:T)->T{value+value}fn main()->i64{choose::<u16>(21u16) as i64}",
        "type A=A;fn choose<T>()->i64{42}fn main()->i64{choose::<A>()}",
        "fn choose<T>(value:T)->T{let ignored=value;value}fn main()->i64{choose::<u16>(42u16) as i64}",
        "fn choose<T>()->i64{42}fn main()->i64{choose::<NoSuchType>()}",
        "trait Allowed{}impl Allowed for u8{}struct Row;impl Row{fn choose<T:Allowed>(v:T)->T{v}}fn main()->i64{Row::choose::<u16>(42u16) as i64}",
        "struct Row<T>(T);fn choose<T>()->i64{42}fn main()->i64{choose::<Row>()}",
        "fn choose<T>()->i64{42}fn main()->i64{choose::<bool<u8>>()}",
        "type A=(&NoSuchType,);fn choose<T>()->i64{42}fn main()->i64{choose::<A>()}",
        "fn choose<T>(value:&T)->T{*value}fn main()->i64{choose::<u8>(&42u8) as i64}",
        "type A=A;struct Row{value:A}fn choose<T>()->i64{42}fn main()->i64{choose::<Row>()}",
        "fn choose<T>(value:&T)->T{*value}fn main()->i64{if false{choose::<u8>(&42u8);}42}",
        "fn steal<T>(value:&Box<T>)->Box<T>{*value}fn main()->i64{let value=Box::new(42i64);let stolen=steal(&value);*stolen}",
        "fn steal<T>(value:&Box<T>)->Box<T>{*value}fn main()->i64{if false{let value=Box::new(42i64);let stolen=steal(&value);}42}",
        "fn steal(value:&Box<i64>)->Box<i64>{*value}fn main()->i64{let value=Box::new(42i64);let stolen=steal(&value);*stolen}",
        "fn steal(value:&mut Box<i64>)->Box<i64>{*value}fn main()->i64{let mut value=Box::new(42i64);let stolen=steal(&mut value);*stolen}",
        "fn main()->i64{if false{let value=Box::new(42i64);let reference=&value;*reference;}42}",
        "fn steal(value:&Box<Box<i64>>)->Box<i64>{**value}fn main()->i64{let value=Box::new(Box::new(42i64));let stolen=steal(&value);*stolen}",
        "struct Holder{value:Box<i64>}fn steal(holder:&Holder)->Box<i64>{holder.value}fn main()->i64{let holder=Holder{value:Box::new(42i64)};let stolen=steal(&holder);*stolen}",
        "fn relay<T>(value:&Box<T>)->&Box<T>{&*missing}fn main()->i64{let value=Box::new(42i64);let reference=relay(&value);**reference}",
        "fn choose<T>(value:T)->T{value}fn main()->i64{choose::<u8>(42u16) as i64}",
        "fn bad()->i64 where i64:Iterator{42}fn main()->i64{bad()}",
    ] {
        let path = temp_path("rust-explicit-generic-invalid.rs");
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            for target in [CompileTarget::Jit, CompileTarget::Native] {
                let out = temp_path("rust-explicit-generic-invalid-out");
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(
                    !report.success && !report.execution_started,
                    "{source} {profile:?} {target:?}: {report:?}"
                );
                assert_eq!(report.eval_result, None);
                assert!(!out.exists());
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
#[test]
fn rust_fixed_array_copies_preserve_values_and_effects() {
    for (name, source) in [
        (
            "local-i64",
            "fn main()->i64{let a=[20i64,22i64];let mut b=a;b[0]=0;a[0]+a[1]}",
        ),
        (
            "assignment-i64",
            "fn main()->i64{let a=[20i64,22i64];let mut b=[0i64,0i64];b=a;b[0]=0;a[0]+a[1]}",
        ),
        (
            "assignment-inferred",
            "fn main()->i64{let a=[20i64,22i64];let mut b=[0,0];b=a;b[0]=0;a[0]+a[1]}",
        ),
        (
            "explicit-u8",
            "fn main()->i64{let a=[20u8,22u8];let mut b=a;b[0]=0u8;(a[0] as i64)+(a[1] as i64)}",
        ),
        (
            "bool-copy",
            "fn main()->i64{let a=[true,false];let mut b=a;b[0]=false;if a[0] && !a[1]{42}else{7}}",
        ),
        (
            "float-copy",
            "fn main()->i64{let a=[20.5f64,21.5f64];let mut b=a;b[0]=0.0f64;(a[0]+a[1]) as i64}",
        ),
        (
            "nested-shadow",
            "fn main()->i64{let a=[20i64,22i64];{let a=[1u8,2u8];let mut b=a;b[0]=0u8;if a[0]!=1u8{return 7;}}let mut b=a;b[0]=0;a[0]+a[1]}",
        ),
        (
            "rhs-block-once",
            "fn main()->i64{let mut trace=0i64;let a=[20i64,22i64];let mut b={trace=trace+1;a};b[0]=0;if trace==1{a[0]+a[1]}else{7}}",
        ),
        (
            "conditional-alias",
            "fn main()->i64{let a=[20i64,22i64];let mut b=if true{a}else{a};b[0]=0;a[0]+a[1]}",
        ),
        (
            "match-alias",
            "fn main()->i64{let a=[20i64,22i64];let mut b=match 1i64{0=>a,_=>a};b[0]=0;a[0]+a[1]}",
        ),
        (
            "returned-array",
            "fn values()->[i64;2]{[20i64,22i64]}fn main()->i64{let a=values();let mut b=a;b[0]=0;a[0]+a[1]}",
        ),
        (
            "byvalue-argument",
            "fn take(mut items:[i64;2])->i64{items[0]=0;items[1]}fn main()->i64{let a=[20i64,22i64];let seen=take(a);if seen==22{a[0]+a[1]}else{7}}",
        ),
        (
            "empty-bool-copy",
            "fn main()->i64{let a:[bool;0]=[];let b=a;if a.len()==0 && b.len()==0{42}else{7}}",
        ),
        (
            "constant-repeat-copy",
            "const N:usize=2;fn main()->i64{let a=[21i64;N];let mut b=a;b[0]=0;a[0]+a[1]}",
        ),
    ] {
        let path = temp_path("rust-fixed-array-copy.rs");
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            for target in [CompileTarget::Jit, CompileTarget::Native] {
                let out = temp_path("rust-fixed-array-copy-out");
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(
                    report.success && report.degradations.is_empty(),
                    "{name} {profile:?} {target:?}: {report:?}"
                );
                assert!(report.external_invocations.is_empty(), "{name}: {report:?}");
                if target == CompileTarget::Jit {
                    assert!(report.execution_started, "{name}: {report:?}");
                    assert_eq!(
                        report.eval_result,
                        Some(EvalValue::Int(42)),
                        "{name} {profile:?}: {report:?}"
                    );
                } else {
                    assert_eq!(
                        report.executable_path.as_deref(),
                        Some(out.to_string_lossy().as_ref()),
                        "{name}: {report:?}"
                    );
                    assert_eq!(
                        std::process::Command::new(&out).status().unwrap().code(),
                        Some(42),
                        "{name} {profile:?}"
                    );
                    fs::remove_file(out).unwrap();
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_fixed_array_type_errors_refuse_before_optimization() {
    for (name, source) in [
        (
            "cold-wrong-length-call",
            "fn accept(items:[i64;2])->i64{items[0]}fn main()->i64{if false{accept([1i64]);}42}",
        ),
        (
            "conditional-lengths",
            "fn main()->i64{let ignored=if true{[1i64]}else{[2i64,3i64]};42}",
        ),
        (
            "match-lengths",
            "fn main()->i64{let ignored=match 0i64{0=>[1i64],_=>[2i64,3i64]};42}",
        ),
        (
            "conditional-explicit-widths",
            "fn main()->i64{let ignored=if true{[1u8]}else{[2u16]};42}",
        ),
        (
            "mixed-literal-live",
            "fn main()->i64{let ignored=[1u8,2u16];42}",
        ),
        (
            "mixed-literal-cold",
            "fn main()->i64{if false{let ignored=[1u8,2u16];}42}",
        ),
        (
            "inferred-range-backprop",
            "fn main()->i64{let a=[300];let b:[u8;1]=a;42}",
        ),
        (
            "cold-wrong-length-local",
            "fn main()->i64{if false{let ignored:[i64;2]=[1i64];}42}",
        ),
    ] {
        let path = temp_path("rust-fixed-array-invalid.rs");
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            for target in [CompileTarget::Jit, CompileTarget::Native] {
                for entry in [None, Some("main")] {
                    let out = temp_path("rust-fixed-array-invalid-out");
                    let mut request =
                        default_request(path.clone(), target, entry, Some(out.clone()));
                    request.profile = profile;
                    let report = compile_owned(&request);
                    assert!(
                        !report.success && !report.execution_started,
                        "{name} {profile:?} {target:?} {entry:?}: {report:?}"
                    );
                    assert_eq!(report.eval_result, None);
                    assert_eq!(report.eval_exit_code, None);
                    assert_eq!(report.artifact_path, None);
                    assert_eq!(report.executable_path, None);
                    assert_eq!(report.abi_path, None);
                    assert!(report.external_invocations.is_empty(), "{name}: {report:?}");
                    assert!(!out.exists(), "{name}: refused build left {out:?}");
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
#[test]
fn rust_fixed_array_external_constants_keep_copy_semantics() {
    let directory = temp_path("fixed-array-external");
    fs::create_dir(&directory).unwrap();
    let source = directory.join("main.rs");
    fs::write(
        directory.join("values.rs"),
        "pub const N:usize={let mut n=0;while n<2{n+=1;}n};",
    )
    .unwrap();
    fs::write(
        &source,
        "mod values;use values::N;fn main()->i64{let a=[21i64;N];let mut b=a;b[0]=0;a[0]+a[1]}",
    )
    .unwrap();
    for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            let out = directory.join(format!("program-{profile:?}-{target:?}"));
            let mut request =
                default_request(source.clone(), target, Some("main"), Some(out.clone()));
            request.profile = profile;
            let report = compile_owned(&request);
            assert!(
                report.success && report.degradations.is_empty(),
                "{profile:?} {target:?}: {report:?}"
            );
            assert!(report.external_invocations.is_empty(), "{report:?}");
            if target == CompileTarget::Jit {
                assert!(report.execution_started, "{report:?}");
                assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{report:?}");
            } else {
                assert_eq!(
                    std::process::Command::new(&out).status().unwrap().code(),
                    Some(42),
                    "{report:?}"
                );
            }
        }
    }
    fs::remove_dir_all(directory).unwrap();
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn rust_empty_fixed_arrays_link_with_native_callers() {
    let directory = temp_path("empty-array-native-caller");
    fs::create_dir(&directory).unwrap();
    let source = directory.join("empty.rs");
    let caller = directory.join("caller.c");
    fs::write(&source, "fn empty()->[i64;0]{let a:[i64;0]=[];let b=a;b}").unwrap();
    fs::write(
        &caller,
        r#"
#include <stdint.h>
struct Array { uint64_t *data; uint64_t length; };
extern struct Array empty(void);
int main(void) {
    struct Array first=empty(), second=empty();
    return first.data && second.data && first.data!=second.data
        && first.length==0 && second.length==0 ? 0 : 1;
}
"#,
    )
    .unwrap();
    for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
        let object = directory.join(format!("empty-{profile:?}.o"));
        let executable = directory.join(format!("caller-{profile:?}"));
        let mut request = default_request(
            source.clone(),
            CompileTarget::Native,
            Some("empty"),
            Some(object.clone()),
        );
        request.profile = profile;
        request.linkage = NativeLinkage::StaticLib;
        let report = compile_owned(&request);
        assert!(
            report.success && report.external_invocations.is_empty(),
            "{report:?}"
        );
        let linked = std::process::Command::new("clang")
            .arg(&caller)
            .arg(&object)
            .arg("-o")
            .arg(&executable)
            .output()
            .unwrap();
        assert!(linked.status.success(), "{linked:?}");
        assert_eq!(
            std::process::Command::new(&executable)
                .status()
                .unwrap()
                .code(),
            Some(0)
        );
    }
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn rust_fixed_array_external_count_errors_survive_unused_functions() {
    let directory = temp_path("fixed-array-external-invalid");
    fs::create_dir(&directory).unwrap();
    let source = directory.join("main.rs");
    fs::write(directory.join("values.rs"), "pub const N:u8=3;").unwrap();
    fs::write(
        &source,
        "mod values;fn unused()->i64{let a=[7;values::N];42}fn main()->i64{42}",
    )
    .unwrap();
    for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for entry in [None, Some("main")] {
                let out = directory.join(format!("program-{profile:?}-{target:?}-{entry:?}"));
                let mut request = default_request(source.clone(), target, entry, Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(
                    !report.success && !report.execution_started,
                    "{profile:?} {target:?} {entry:?}: {report:?}"
                );
                assert_eq!(report.eval_result, None);
                assert_eq!(report.eval_exit_code, None);
                assert_eq!(report.artifact_path, None);
                assert_eq!(report.executable_path, None);
                assert_eq!(report.abi_path, None);
                assert!(report.external_invocations.is_empty(), "{report:?}");
                assert!(!out.exists(), "{report:?}");
            }
        }
    }
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn rust_constant_negation_preserves_cold_values_and_nominal_dispatch() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (name, source) in [
        (
            "cold-global",
            "const N:i64=if true{42}else{-i64::MIN};fn main()->i64{N}",
        ),
        (
            "cold-inline",
            "fn main()->i64{(const{if true{42i8}else{-i8::MIN}}) as i64}",
        ),
        (
            "cold-global-alias",
            "const MIN:i64=i64::MIN;const N:i64=if true{42}else{-MIN};fn main()->i64{N}",
        ),
        (
            "nominal-negation",
            "struct Row{x:i64}impl std::ops::Neg for Row{type Output=i64;fn neg(self)->i64{self.x}}fn main()->i64{-Row{x:42}}",
        ),
    ] {
        let path = temp_path("rust-constant-negation-valid.rs");
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            for target in [CompileTarget::Jit, CompileTarget::Native] {
                let out = temp_path("rust-constant-negation-valid-out");
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(report.success, "{name} {profile:?} {target:?}: {report:?}");
                assert!(report.degradations.is_empty(), "{name}: {report:?}");
                assert!(report.external_invocations.is_empty(), "{name}: {report:?}");
                if target == CompileTarget::Jit {
                    assert!(report.execution_started, "{name}: {report:?}");
                    assert_eq!(
                        report.eval_result,
                        Some(EvalValue::Int(42)),
                        "{name}: {report:?}"
                    );
                } else {
                    assert_eq!(
                        report.executable_path.as_deref(),
                        Some(out.to_string_lossy().as_ref())
                    );
                    assert_eq!(
                        std::process::Command::new(&out).status().unwrap().code(),
                        Some(42),
                        "{name} {profile:?}"
                    );
                    fs::remove_file(out).unwrap();
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_constant_negation_errors_survive_entry_pruning() {
    for (name, source) in [
        ("live-global", "const BAD:i64=-i64::MIN;fn main()->i64{BAD}"),
        ("live-inline", "fn main()->i64{(const{-i8::MIN}) as i64}"),
        (
            "unused-global-alias",
            "const MIN:i64=i64::MIN;const BAD:i64=-MIN;fn main()->i64{42}",
        ),
        (
            "unused-forward-alias",
            "const BAD:i64=-MIN;const MIN:i64=i64::MIN;fn main()->i64{42}",
        ),
        (
            "unused-inline-alias",
            "const MIN:i64=i64::MIN;fn unused()->i64{const{-MIN}}fn main()->i64{42}",
        ),
    ] {
        let path = temp_path("rust-constant-negation-invalid.rs");
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            for target in [CompileTarget::Jit, CompileTarget::Native] {
                for entry in [None, Some("main")] {
                    let out = temp_path("rust-constant-negation-invalid-out");
                    let mut request =
                        default_request(path.clone(), target, entry, Some(out.clone()));
                    request.profile = profile;
                    let report = compile_owned(&request);
                    assert!(
                        !report.success && !report.execution_started,
                        "{name} {profile:?} {target:?} {entry:?}: {report:?}"
                    );
                    assert_eq!(
                        report.reason_code.as_deref(),
                        Some("rust-invalid-associated-type"),
                        "{name}: {report:?}"
                    );
                    assert_eq!(report.eval_result, None);
                    assert_eq!(report.eval_exit_code, None);
                    assert_eq!(report.artifact_path, None);
                    assert_eq!(report.executable_path, None);
                    assert_eq!(report.abi_path, None);
                    assert!(report.external_invocations.is_empty(), "{name}: {report:?}");
                    assert!(!out.exists(), "{name}: refused build left {out:?}");
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_unused_alias_declarations_refuse_before_entry_pruning() {
    for source in [
        "type Id<T>=T<u8>;fn main()->i64{let value:Id<i64>=42;value}",
        "type Bad=u8<u16>;fn main()->i64{42}",
        "type Bad=bool<u8>;fn main()->i64{42}",
        "type A<#[cfg(feature=\"x\")] T=u8>=u8;type B=A<u8,u16>;fn main()->i64{42}",
        "struct Row<#[cfg(feature=\"x\")] T>{#[cfg(feature=\"x\")] value:T}type B=Row<u8,u16>;fn main()->i64{42}",
        "mod owner{pub type Id<T=super::Id>=T;}use owner::Id;fn main()->i64{42}",
        "mod owner{pub type Id<T>=super::Id<T>;}use owner::Id;fn main()->i64{42}",
        "type Id<T=Id>=T;fn main()->i64{42}",
        "type A<T=B>=T;type B<U=A>=U;fn main()->i64{42}",
        "type A<T>=A<T>;fn main()->i64{42}",
        "type A<T>=B<T>;type B<U>=A<U>;fn main()->i64{42}",
        "type A<T>=(T,A<T>);fn main()->i64{42}",
        "type A<T>=A<(T,)>;fn main()->i64{42}",
        "type Identity<T>=T;type Wrong=Identity<u8,u16>;fn main()->i64{42}",
        "struct Row<T>{value:T}type Broken<T>=(T,Row);fn main()->i64{42}",
        "fn value(){}type Broken<T>=(T,value);fn main()->i64{42}",
        "type Bad<T,T>=(T,T);fn main()->i64{42}",
        "type A=B;type B=A;fn main()->i64{42}",
        "type Byte=u8;type Byte=u16;fn main()->i64{42}",
        "fn unused(){fn nested(){type A=A;}}fn main()->i64{42}",
        "fn unused(){mod child{type A=A;}}fn main()->i64{42}",
        "fn unused(){let callback=||{type A=A;};}fn main()->i64{42}",
        "const N:i64={type A=A;42};fn main()->i64{42}",
        "type A=A;",
    ] {
        let path = temp_path("unused-alias-declaration.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                for entry in [None, Some("main")] {
                    let out = temp_path("unused-alias-declaration-out");
                    let mut request =
                        default_request(path.clone(), target, entry, Some(out.clone()));
                    request.profile = profile;
                    let report = compile_owned(&request);
                    assert!(
                        !report.success && !report.execution_started,
                        "{source}: {report:?}"
                    );
                    assert_eq!(
                        report.reason_code.as_deref(),
                        Some("rust-invalid-associated-type"),
                        "{source}: {report:?}"
                    );
                    assert_eq!(report.eval_result, None);
                    assert_eq!(report.eval_exit_code, None);
                    assert_eq!(report.artifact_path, None);
                    assert_eq!(report.executable_path, None);
                    assert_eq!(report.abi_path, None);
                    assert!(report.external_invocations.is_empty());
                    assert!(!out.exists());
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_unused_alias_declarations_preserve_valid_and_deferred_scopes() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "type A=B;type B=u8;fn main()->i64{42}",
        "fn unused(){{mod same{pub type A=u8;}type X=same::A;}{mod same{pub type A=u16;}type X=same::A;}}fn main()->i64{42}",
        "type A=u8;fn unused(){type A=u16;mod child{type X=super::A;type Y=self::X;}}fn main()->i64{42}",
        "#[cfg(any())]mod disabled{type A=A;}fn main()->i64{42}",
        "#[cfg(feature=\"unknown\")]mod deferred{type A=A;}fn main()->i64{42}",
    ] {
        let path = temp_path("unused-alias-declaration-valid.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                let out = temp_path("unused-alias-declaration-valid-out");
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(report.success, "{source}: {report:?}");
                assert!(report.degradations.is_empty(), "{source}: {report:?}");
                assert!(report.external_invocations.is_empty());
                if target == CompileTarget::Jit {
                    assert!(report.execution_started);
                    assert_eq!(report.eval_result, Some(EvalValue::Int(42)));
                } else {
                    assert_eq!(
                        std::process::Command::new(&out).status().unwrap().code(),
                        Some(42),
                        "{source}: {report:?}"
                    );
                    fs::remove_file(out).unwrap();
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_generic_alias_applications_execute_with_source_type_semantics() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "trait Trait{type Assoc<U>;}type A<T:Trait,U>=T::Assoc<U>;fn main()->i64{42}",
        "trait Trait{type Assoc<U>;}type Id<V>=V;type A<T:Trait,U>=T::Assoc<Id<U>>;fn main()->i64{42}",
        "type Id<T>=T<>;fn main()->i64{let value:Id<i64>=42;value}",
        "type Id=u8<>;fn main()->i64{if Id::wrapping_add(255,43)==42{42}else{7}}",
        "type Borrow<'a,T>=&'a T;fn unused(value:&u8){let local:Borrow<u8>=value;}fn main()->i64{42}",
        "type Id<T=u8>=T;fn main()->i64{if Id::<u8>::wrapping_add(255,43)==42{42}else{7}}",
        "type Id<T=u8>=T;type Concrete=Id;fn main()->i64{if Concrete::wrapping_add(255,43)==42{42}else{7}}",
        "mod owner{pub type Id<T=super::Id<u8>>=T;}use owner::Id;fn main()->i64{let value:Id=255;if value.wrapping_add(43)==42{42}else{7}}",
        "mod owner{pub type Identity<T>=T;}use owner::Identity;fn main()->i64{let value:Identity<Identity<u8>>=255;if value.wrapping_add(43)==42{42}else{7}}",
        "type Pick<'a,a>=a;fn main()->i64{42}",
        "type Identity<U>=U;type Alias<#[cfg(feature=\"x\")] T=Identity<u8,u16>>=u8;fn main()->i64{42}",
        "type Id<T=Id<u8>>=T;fn main()->i64{let value:Id=255;if value.wrapping_add(43)==42{42}else{7}}",
        "fn main()->i64{let pair:(u8,u8)=(255,43);if pair.0.wrapping_add(pair.1)==42{42}else{7}}",
        "type Pair=(Vec<i64>,i64);fn main()->i64{let items:Vec<i64>=vec![13,19];let pair:Pair=(items,23);pair.0[1]+pair.1}",
        "type Identity<T>=T;fn main()->i64{let value:Identity<bool>=true;if value{42}else{7}}",
        "type Identity<T>=T;fn main()->i64{let value:Identity<f64>=20.5;if value+21.5==42.0{42}else{7}}",
        "type Identity<T>=T;fn main()->i64{let value:Identity<Identity<u8>>=255;if value.wrapping_add(43)==42{42}else{7}}",
        "type Identity<T>=T;fn main()->i64{let value:Identity<u8>=255;if value.wrapping_add(43)==42{42}else{7}}",
        "type Byte<T=u8>=T;fn main()->i64{let value:Byte=255;if value.wrapping_add(43)==42{42}else{7}}",
        "type Identity<T>=T;type Nested<U>=Identity<U>;fn main()->i64{let value:Nested<u8>=255;if value.wrapping_add(43)==42{42}else{7}}",
        "type Pair<T>=(T,T);fn main()->i64{let pair:Pair<i64>=(20,22);pair.0+pair.1}",
        "mod owner{pub type T=u16;pub type Identity<U>=U;}type T=u8;fn main()->i64{let value:owner::Identity<T>=255;if value.wrapping_add(43)==42{42}else{7}}",
        "type T=u16;type Identity<U>=U;fn main()->i64{type T=u8;let value:Identity<T>=255;if value.wrapping_add(43)==42{42}else{7}}",
        "type PairDefault<A=u8,B=A>=(A,B);fn main()->i64{let pair:PairDefault=(255,43);if pair.0.wrapping_add(pair.1)==42{42}else{7}}",
        "mod owner{pub type T=u8;pub type Defaulted<U=T>=U;}type T=u16;fn main()->i64{let value:owner::Defaulted=255;if value.wrapping_add(43)==42{42}else{7}}",
        "type Pair<T>=[T;2];fn main()->i64{let a:Pair<i64>=[20,22];let mut b=a;b[0]=0;a[0]+a[1]}",
    ] {
        let path = temp_path("generic-alias-application.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                let out = temp_path("generic-alias-application-out");
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(report.success, "{source}: {report:?}");
                assert!(report.degradations.is_empty(), "{source}: {report:?}");
                assert!(report.external_invocations.is_empty());
                if target == CompileTarget::Jit {
                    assert!(report.execution_started, "{source}: {report:?}");
                    assert_eq!(
                        report.eval_result,
                        Some(EvalValue::Int(42)),
                        "{source}: {report:?}"
                    );
                } else {
                    assert_eq!(
                        std::process::Command::new(&out).status().unwrap().code(),
                        Some(42),
                        "{source}: {report:?}"
                    );
                    fs::remove_file(out).unwrap();
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_generic_alias_applications_require_owned_source_facts() {
    for source in [
        "type Identity<'a,T>=T;fn main()->i64{let value:Identity<u8>=42;value as i64}",
        "type Id<T=u8>=T;fn main()->i64{if Id::wrapping_add(255,43)==42{42}else{7}}",
        "type Id<T=u8>=T;fn main()->i64{if Id::MAX==255{42}else{7}}",
    ] {
        let path = temp_path("generic-alias-value-owner.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                for entry in [None, Some("main")] {
                    let out = temp_path("generic-alias-value-owner-out");
                    let mut request =
                        default_request(path.clone(), target, entry, Some(out.clone()));
                    request.profile = profile;
                    let report = compile_owned(&request);
                    assert!(!report.execution_started, "{source}: {report:?}");
                    assert_eq!(report.eval_result, None, "{source}: {report:?}");
                    assert_eq!(report.eval_exit_code, None);
                    assert_eq!(report.artifact_path, None);
                    assert_eq!(report.executable_path, None);
                    assert_eq!(report.abi_path, None);
                    assert!(report.external_invocations.is_empty());
                    assert!(!out.exists());
                    if target == CompileTarget::Native {
                        assert!(!report.success, "{source}: {report:?}");
                    }
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_unused_generic_alias_parameters_refuse_before_entry_pruning() {
    for source in [
        "type Ignored<T>=u8;fn main()->i64{42}",
        "type A<T:Copy>=u8;fn main()->i64{42}",
        "type A<T> where T:Copy =u8;fn main()->i64{42}",
        "type A<T=u8,U=T>=U;fn main()->i64{42}",
        "type Ignore<T>=u8;type A<T>=Ignore<T>;fn main()->i64{42}",
        "type Ignore<T=u8>=u8;type A<T>=Ignore<T>;fn main()->i64{42}",
        "type Ignore<T>=u8;type Next<T>=Ignore<T>;type A<T>=Next<T>;fn main()->i64{42}",
        "type First<A,B>=A;type Outer<T,U>=First<T,U>;fn main()->i64{42}",
        "trait Trait{type Item;}type A<T:Trait<Item=u8>>=u8;fn main()->i64{42}",
        "type A<T=u8,const N:usize=1>=[u8;N];fn main()->i64{42}",
        "type A<#[cfg(all())] T>=u8;fn main()->i64{42}",
    ] {
        let path = temp_path("unused-generic-alias.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                for entry in [None, Some("main")] {
                    let out = temp_path("unused-generic-alias-out");
                    let mut request =
                        default_request(path.clone(), target, entry, Some(out.clone()));
                    request.profile = profile;
                    let report = compile_owned(&request);
                    assert!(!report.success, "{source}: {report:?}");
                    assert_eq!(
                        report.reason_code.as_deref(),
                        Some("rust-invalid-associated-type"),
                        "{source}: {report:?}"
                    );
                    assert!(!report.execution_started);
                    assert_eq!(report.eval_result, None);
                    assert_eq!(report.eval_exit_code, None);
                    assert_eq!(report.artifact_path, None);
                    assert_eq!(report.executable_path, None);
                    assert_eq!(report.abi_path, None);
                    assert!(report.external_invocations.is_empty());
                    assert!(!out.exists());
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_f32_values_preserve_source_width_and_rounding() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "fn main()->i64{let a:f32=16777216.0;let b:f32=1.0;if a+b==16777216.0{42}else{7}}",
        "fn main()->i64{let a=16777216f32;let b=1f32;if a+b==16777216f32{42}else{7}}",
        "fn main()->i64{let a:f32=16777216.0;let b:f32=1.0;if a+b-a==0.0{42}else{7}}",
        "fn main()->i64{let a:f64=16777216.0;let b:f64=1.0;if a+b==16777217.0{42}else{7}}",
        "fn check(x:f32)->bool{x==16777216.0}fn main()->i64{if check(16777217.0){42}else{7}}",
        "fn add(x:f32,y:f32)->f32{x+y}fn main()->i64{if add(16777216.0,1.0)==16777216.0{42}else{7}}",
        "fn main()->i64{let x:f32=16777217.0;if x==16777216.0{42}else{7}}",
        "fn main()->i64{let x:f32=1.0000000596046447753906250000001;if x==1.00000011920928955078125f32{42}else{7}}",
    ] {
        let path = temp_path("rust-f32-source-width.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                let out = temp_path("rust-f32-source-width-out");
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(report.success, "{source}: {report:?}");
                assert!(report.degradations.is_empty(), "{source}: {report:?}");
                assert!(report.external_invocations.is_empty());
                if target == CompileTarget::Jit {
                    assert!(report.execution_started, "{source}: {report:?}");
                    assert_eq!(
                        report.eval_result,
                        Some(EvalValue::Int(42)),
                        "{source}: {report:?}"
                    );
                } else {
                    assert_eq!(
                        std::process::Command::new(&out).status().unwrap().code(),
                        Some(42),
                        "{source}: {report:?}"
                    );
                    fs::remove_file(out).unwrap();
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_f32_aggregate_values_preserve_width() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "fn main()->i64{let values:[f32;1]=[16777217.0];if values[0]==16777216.0{42}else{7}}",
        "fn main()->i64{let original=[1.0f32,16777217.0];let mut copied=original;copied[0]=2.0;if original[0]==1.0 && copied[0]==2.0 && original[1]==16777216.0 && copied[1]==16777216.0{42}else{7}}",
        "fn main()->i64{let values=[0.1,0.2];if values[0]+values[1]==0.30000000000000004f64{42}else{7}}",
        "fn main()->i64{let values:[f32;2]=[16777217.0;2];if values[0]==16777216.0 && values[1]==16777216.0{42}else{7}}",
        "struct Row{value:f32}fn main()->i64{let mut row=Row{value:16777216.0};row.value=row.value+1.0;if row.value==16777216.0{42}else{7}}",
        "fn main()->i64{let mut values=(16777216.0f32,0.0f32);values.1=values.0+1.0;if values.1==16777216.0{42}else{7}}",
        "fn main()->i64{let a=[1.0000000596046447753906250000001];let x:f32=a[0];if x==1.00000011920928955078125f32{42}else{7}}",
        "fn main()->i64{let a:[f32;1]=[1.0000000596046447753906250000001];let x:f32=a[0];if x==1.00000011920928955078125f32{42}else{7}}",
        "fn main()->i64{let p=(1.0000000596046447753906250000001,);let x:f32=p.0;if x==1.00000011920928955078125f32{42}else{7}}",
        "fn main()->i64{let p:(f32,)=(1.0000000596046447753906250000001,);let x:f32=p.0;if x==1.00000011920928955078125f32{42}else{7}}",
        "fn main()->i64{let p=(1.0000000596046447753906250000001,);let q=(1.0000000596046447753906250000001,);let x:f32=p.0;let y:f64=q.0;if x==1.00000011920928955078125f32 && (y as f32)==1.0f32{42}else{7}}",
        "fn main()->i64{let p=((1.0000000596046447753906250000001,),);let x:f32=p.0.0;if x==1.00000011920928955078125f32{42}else{7}}",
        "fn main()->i64{let a=[1.0000000596046447753906250000001];let b=a;let x:f32=b[0];if x==1.00000011920928955078125f32{42}else{7}}",
        "static mut COUNT:i64=0;fn main()->i64{let p=({unsafe{COUNT+=1;}1.0000000596046447753906250000001},);let x:f32=p.0;if x==1.00000011920928955078125f32 && unsafe{COUNT==1}{42}else{7}}",
    ] {
        let path = temp_path("rust-f32-aggregate.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                let out = temp_path("rust-f32-aggregate-out");
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(report.success, "{source}: {report:?}");
                assert!(report.degradations.is_empty(), "{source}: {report:?}");
                assert!(report.external_invocations.is_empty());
                if target == CompileTarget::Jit {
                    assert!(report.execution_started, "{source}: {report:?}");
                    assert_eq!(
                        report.eval_result,
                        Some(EvalValue::Int(42)),
                        "{source}: {report:?}"
                    );
                } else {
                    assert_eq!(
                        std::process::Command::new(&out).status().unwrap().code(),
                        Some(42),
                        "{source}: {report:?}"
                    );
                    fs::remove_file(out).unwrap();
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
    for source in [
        "fn unused(){let values=[1.0f32,2.0f64];}fn main()->i64{42}",
        "fn main()->i64{let p=(1.0f64,);if false{let _x:f32=p.0;}42}",
    ] {
        let path = temp_path("rust-f32-mixed-array.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                for entry in [None, Some("main")] {
                    let out = temp_path("rust-f32-mixed-array-out");
                    let mut request =
                        default_request(path.clone(), target, entry, Some(out.clone()));
                    request.profile = profile;
                    let report = compile_owned(&request);
                    assert!(!report.success, "{source}: {report:?}");
                    assert_eq!(
                        report.reason_code.as_deref(),
                        Some("rust-invalid-associated-type"),
                        "{source}: {report:?}"
                    );
                    assert!(!report.execution_started);
                    assert_eq!(report.eval_result, None);
                    assert_eq!(report.eval_exit_code, None);
                    assert_eq!(report.artifact_path, None);
                    assert_eq!(report.executable_path, None);
                    assert_eq!(report.abi_path, None);
                    assert!(report.external_invocations.is_empty());
                    assert!(!out.exists());
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_f32_generic_call_contexts_preserve_precision() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "fn id<T>(x:T)->T{x}fn main()->i64{if id(1.0f32)==1.0f32{42}else{7}}",
        "fn id<T>(x:T)->T{x}fn main()->i64{let x:f32=id(16777217.0);if x==16777216.0{42}else{7}}",
        "fn id<T>(x:T)->T{x}fn main()->i64{let x=id::<f32>(16777217.0);if x==16777216.0{42}else{7}}",
        "fn first<T>(a:T,b:T)->T{a}fn main()->i64{if first(16777217.0,0.0f32)==16777216.0f32{42}else{7}}",
        "fn second<T>(a:T,b:T)->T{b}fn main()->i64{if second(0.0f32,16777217.0)==16777216.0f32{42}else{7}}",
        "fn id<T>(x:T)->T{x}fn main()->i64{let id=|value:f32|->f32{42.0};if id(1.0)==42.0f32{42}else{7}}",
        "fn main()->i64{let a=1.0000000596046447753906250000001;let f=||->f32{a};if f()==1.00000011920928955078125f32{42}else{7}}",
        "fn main()->i64{let a:f32=1.0000000596046447753906250000001;let f=||->f32{a};if f()==1.00000011920928955078125f32{42}else{7}}",
        "fn main()->i64{let x=42;let f=||x;f()}",
        "fn main()->i64{let a:f32=20.0;let b:i64=22;let f=||{(a as i64)+b};f()}",
        "fn main()->i64{let factory=|x:f32|move ||x;let f=factory(42.0f32);if f()==42.0f32{42}else{7}}",
    ] {
        let path = temp_path("rust-f32-generic-context.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                let out = temp_path("rust-f32-generic-context-out");
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(report.success, "{source}: {report:?}");
                assert!(report.degradations.is_empty(), "{source}: {report:?}");
                assert!(report.external_invocations.is_empty());
                if target == CompileTarget::Jit {
                    assert!(report.execution_started, "{source}: {report:?}");
                    assert_eq!(
                        report.eval_result,
                        Some(EvalValue::Int(42)),
                        "{source}: {report:?}"
                    );
                } else {
                    assert_eq!(
                        std::process::Command::new(&out).status().unwrap().code(),
                        Some(42),
                        "{source}: {report:?}"
                    );
                    fs::remove_file(out).unwrap();
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
    let source = "fn id<T>(x:T)->T{x}fn main()->i64{let x:f32=id(1.0f64);42}";
    let path = temp_path("rust-f32-generic-mismatch.rs");
    fs::write(&path, source).unwrap();
    for target in [CompileTarget::Jit, CompileTarget::Native] {
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            for entry in [None, Some("main")] {
                let out = temp_path("rust-f32-generic-mismatch-out");
                let mut request = default_request(path.clone(), target, entry, Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(!report.success, "{source}: {report:?}");
                assert_eq!(
                    report.reason_code.as_deref(),
                    Some("rust-invalid-associated-type"),
                    "{source}: {report:?}"
                );
                assert!(!report.execution_started);
                assert_eq!(report.eval_result, None);
                assert_eq!(report.eval_exit_code, None);
                assert_eq!(report.artifact_path, None);
                assert_eq!(report.executable_path, None);
                assert_eq!(report.abi_path, None);
                assert!(report.external_invocations.is_empty());
                assert!(!out.exists());
            }
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn invalid_or_unproven_captured_closures_refuse_before_execution() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "fn main()->i64{let mut x=41;let mut f=||{x+=1;x};f()}",
        "fn main()->i64{let mut x=41;(||{x+=1;x})()}",
        "fn main()->i64{let bias=8i64;let f=|x|x^bias;f(3i64)+f(12u32)}",
        "fn main()->i64{let bias=8i64;let f=|x|x^bias;let y=7i64;f(3i64)+f(&y)}",
        "fn main()->i64{let bias=8i64;let f=|x|x^bias;f(3i64);if false{f(true);}42}",
        "fn main()->i64{let bias=8i64;let f=|x|x^bias;f(3i64);if false{f(1i64,2i64);}42}",
        "fn main()->i64{let bias=8i64;let f=|x,y|{if y{return x^bias;}x};let id=|g|g;let other=id(f);f(3i64,true);if false{other(23i64,0u8);}42}",
        "fn main()->i64{let bias=8i64;let f=|x|x^bias;let pass=|g|g;let other=pass(f);let y=7i64;f(3i64);if false{other(&y);}42}",
        "fn main()->i64{let bias=8i64;let f=|x|x^bias;let id=|v|v;let y=7i64;let a=f(3i64);match id(0i64){z if f(&y)>z=>a,_=>42}}",
        "fn main()->i64{let bias=8;let f=|x|x^bias;let _:u32=bias;f(34i64)}",
        "fn main()->i64{let bias=8;let f=|x|x^bias;f(34)}",
        "fn main()->i64{let mut bias=8i64;let f=|x|x^bias;bias=9;f(3i64)}",
        "fn main()->i64{let bias=8i64;let alias=&bias;let f=|x|x^bias;f(3i64)}",
        "fn main()->i64{let bias=8i64;let f=|x|{let value=x^bias;&value};let _r=f(34i64);42}",
        "fn main()->i64{let bias=8i64;let f=|x|{let value=x^bias;(&value,3i64)};let _r=f(34i64);42}",
        "fn main()->i64{let bias=8i64;let f=|x|->i64{let y=x^bias;&y};let _r=f(34i64);42}",
        "fn main()->i64{let bias=8i64;let f=|x|x^bias;let y:u32=f(34i64);y as i64}",
        "fn main()->i64{let f={let bias=8i64;|x|x^bias};f(34i64)}",
        "fn main()->i64{let make=||{let bias=8i64;|x|x^bias};let f=make();f(34i64)}",
    ] {
        let path = temp_path("refused-capture.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                let out = temp_path("refused-capture-out");
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(!report.success, "{source}: {report:?}");
                assert!(!report.execution_started, "{report:?}");
                assert_eq!(report.eval_result, None);
                assert_eq!(report.eval_exit_code, None);
                assert_eq!(report.artifact_path, None);
                assert_eq!(report.executable_path, None);
                assert_eq!(report.abi_path, None);
                assert!(report.external_invocations.is_empty());
                assert!(!out.exists());
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn captured_environment_refusal_survives_native_normalization() {
    let source = "fn main()->i64{let mut x=41;let mut f=||{x+=1;x};f()}";
    let mut module = crate::compiler::rust_front::parse_rust_source(source).unwrap();
    crate::lower_core::desugar_module(&mut module);
    module = crate::typecheck::normalize_module(crate::parser_registry::ParserId::Rust, &module);
    let before = format!("{module:#?}");
    assert!(
        crate::core_ir::type_proofs::present(&module.decls),
        "missing environment refusal: {before}"
    );
    super::optimize_retained_module(
        &mut module,
        &Default::default(),
        Some("main"),
        EmitProfile::Default,
        false,
        crate::integer_semantics::IntegerSemantics::Word64,
    )
    .unwrap();
    assert!(
        crate::core_ir::type_proofs::present(&module.decls),
        "before: {before}\nafter: {module:#?}"
    );
}

#[test]
fn rust_captured_match_guards_preserve_scope_and_execute() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "fn main()->i64{match 42{n if (||n==42)()=>return 42,_=>return 7}}",
        "fn main()->i64{let threshold=40;let f=||->i64{match 42{n if n>threshold=>return 42,_=>return 7};};f()}",
        "fn main()->i64{let threshold=40;let f=||->i64{match 42{n if n>threshold=>42,_=>7}};f()}",
        "fn main()->i64{let threshold=100;let f=||->i64{match 42{threshold if threshold==42=>return 42,_=>return 7};};let value=f();if threshold==100{value}else{7}}",
        "fn main()->i64{let threshold=100;let f=||->i64{match 42{threshold if threshold==42=>42,_=>7}};let value=f();if threshold==100{value}else{7}}",
        "fn main()->i64{let threshold=40;let f=||->i64{let answer=match 42{n if n>threshold=>42,_=>7};answer};f()}",
    ] {
        let path = temp_path("rust-captured-match-guard.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                let out = temp_path("rust-captured-match-guard-out");
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(report.success, "{source} {profile:?}: {report:?}");
                assert!(report.degradations.is_empty(), "{source}: {report:?}");
                assert!(report.external_invocations.is_empty());
                if target == CompileTarget::Jit {
                    assert!(report.execution_started, "{source}: {report:?}");
                    assert_eq!(
                        report.eval_result,
                        Some(EvalValue::Int(42)),
                        "{source} {profile:?}"
                    );
                } else {
                    assert_eq!(
                        std::process::Command::new(&out).status().unwrap().code(),
                        Some(42),
                        "{source} {profile:?}"
                    );
                    fs::remove_file(out).unwrap();
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_shared_iter_count_preserves_usize_and_receiver_effects() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "struct Row{compatible:bool,hit:bool}fn main()->i64{let rows=[Row{compatible:true,hit:false},Row{compatible:false,hit:true},Row{compatible:true,hit:true}];let n=rows.iter().filter(|m| m.compatible).count();if n as f64==2.0f64 && rows.iter().filter(|m:&&Row| m.hit&&!m.compatible).count()==1usize{42}else{7}}",
        "struct Row{compatible:bool,ms:u64,hit:bool}fn main()->i64{let rows=vec![Row{hit:true,ms:8,compatible:false},Row{compatible:true,ms:4,hit:false},Row{compatible:false,hit:false,ms:2},Row{ms:1,hit:false,compatible:true}];let n=rows.iter().filter(|m|m.compatible).count();let hits=rows.iter().filter(|m|m.hit).count();if n==2usize && hits==1usize{42}else{7}}",
        "struct Row { valid: bool, size: u64 }
         fn main() -> i64 {
             let items = vec![Row { valid: false, size: 98 }, Row { valid: true, size: 40 }];
             let n = items.iter().filter(|x| x.valid).count();
             let total = items.len();
             if n as f64 / total as f64 == 0.5f64 && items[n].size == 40 { 42 } else { 9 }
         }",
        "fn main()->i64{let rows=vec![1,2];let n=rows.iter().count();if n as f64==2.0f64{42}else{7}}",
        "fn size(a:&[i64])->f32{a.iter().count() as f32}fn main()->i64{if size(&[5,3,9])==3.0f32{42}else{7}}",
        "fn main()->i64{let a=[4u8,9,2,1];((&a).iter().count()*10+a[1..3].iter().count()) as i64}",
        "fn main()->i64{let a=vec![17,3,8,1];let mut n=0;let k=(&a[{n+=1;2}..]).iter().count();n*40+k as i64}",
        "static mut CALLS:i64=0;fn make()->Vec<i64>{unsafe{CALLS+=1;}Vec::with_capacity(8)}fn main()->i64{let n=make().iter().count();if n==0usize && unsafe{CALLS}==1{42}else{7}}",
        "fn iter(_a:Vec<i64>)->Vec<i64>{vec![9]}fn count(_a:Vec<i64>)->usize{99usize}fn main()->i64{let a:Vec<i64>=vec![1,2];40+a.iter().count() as i64}",
        "fn main()->i64{40+vec![1,2].iter::<>().count::<>() as i64}",
        "struct Rows{n:i64}impl Rows{fn iter(&self)->Rows{Rows{n:self.n+2}}fn count(&self)->i64{self.n}}fn main()->i64{let rows=Rows{n:40};rows.iter().count()}",
        "struct Rows{n:i64}struct Cursor{n:i64}impl Rows{fn iter(&self)->Cursor{Cursor{n:self.n+2}}}impl Cursor{fn count<T>(self)->i64{self.n*2}}fn main()->i64{let rows=Rows{n:19};rows.iter().count::<u8>()}",
        "struct Rows{n:i64}impl Rows{fn iter<T>(self)->Rows{Rows{n:self.n+2}}fn count<U>(self)->i64{self.n}}fn main()->i64{let rows=Rows{n:40};rows.iter::<u8>().count::<u8>()}",
    ] {
        let path = temp_path("iter-count.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            let out = temp_path("iter-count-out");
            let report = compile_owned(&default_request(
                path.clone(),
                target,
                Some("main"),
                Some(out.clone()),
            ));
            assert!(
                report.success && report.degradations.is_empty(),
                "{source}: {report:?}"
            );
            if target == CompileTarget::Jit {
                assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{source}");
            } else {
                assert_eq!(
                    std::process::Command::new(&out).status().unwrap().code(),
                    Some(42),
                    "{source}"
                );
                fs::remove_file(out).unwrap();
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_shared_iter_count_refuses_unproven_adapters() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for call in [
        "iter().filter(|m| **m > 1).count()",
        "iter_mut().count()",
        "iter().copied().count()",
        "iter::<u8>().count()",
        "iter().count::<u8>()",
        "iter().count(9)",
        "count()",
    ] {
        let path = temp_path("unsupported-count.rs");
        fs::write(
            &path,
            format!("fn count(_a:Vec<i64>)->usize{{99usize}}fn main()->i64{{let mut a=vec![1,2];a.{call} as i64}}"),
        )
        .unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            let out = temp_path("unsupported-count-out");
            let report = compile_owned(&default_request(
                path.clone(),
                target,
                Some("main"),
                Some(out.clone()),
            ));
            assert!(
                !report.success && !report.execution_started && !out.exists(),
                "{call}: {report:?}"
            );
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_shared_len_casts_read_the_sequence_descriptor() {
    check_rust_execution_cases(&[
        (
            true,
            "fn main()->i64{let values=vec![2u64,6,9,20];
             if (&values).len() as f32==4.0f32 && (&values).len() as f64==4.0f64 && values[2]==9u64{42}else{7}}",
        ),
        (
            true,
            "fn main()->i64{let values=vec![2u64,6,9,20];let mut calls=0;
             let n=(&values[{calls+=1;2}..]).len() as f64;let view=&values[1..];
             if calls==1 && n==2.0f64 && view.len() as f32==3.0f32{42}else{7}}",
        ),
        (
            true,
            "fn len(_v:Vec<u64>)->i64{-1}fn main()->i64{let values:Vec<u64>=vec![2u64,6,9,20];
             let n=(&values).len();if n as f64!=4.0f64 || values.len() as f32!=4.0f32{return 7;}
             let n=len(values);if n as f64 == -1.0f64{42}else{7}}",
        ),
        (
            true,
            "struct Row{n:i64}impl Row{fn len(&self)->i64{self.n}}
             fn main()->i64{let row=Row{n:-1};if (&row).len() as f64 == -1.0f64{42}else{7}}",
        ),
        (
            false,
            "fn main()->i64{let values=vec![2u64,6,9,20];let n=(&values).len(0) as f64;42}",
        ),
        (
            false,
            "fn len(_v:Vec<u64>,_x:i64)->usize{4}fn main()->i64{let values:Vec<u64>=vec![2u64,6,9,20];
             let n=values.len(0i64) as f64;42}",
        ),
        (
            false,
            "fn take(v:Vec<u64>)->usize{v.len()}fn main()->i64{let values=vec![2u64,6,9,20];
             let n=take(&values) as f64;42}",
        ),
    ]);
}

#[test]
fn rust_integer_float_casts_preserve_precision_and_sign() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "fn main()->i64{let values=vec![1u64,3,8];let count=values.len();let n=count;let index=(values.len()-1) as f64 * 0.5;if index==1.0 && n as f32==3.0f32{42}else{7}}",
        "fn main()->i64{let size=\"π猫\".len()|0x8000000000000000usize;if size as f64==9223372036854775808.0{42}else{7}}",
        "struct Row{x:i64}impl Row{fn len(&self)->i64{self.x}}fn main()->i64{let r=Row{x:-1};if r.len()as f64 == -1.0{42}else{7}}",
        "fn main()->i64{let value:i8=-127;let actual:f32=value as f32;if actual==-127.0f32{42}else{7}}",
        "fn main()->i64{let value:i8=-127;let actual:f64=value as f64;if actual==-127.0f64{42}else{7}}",
        "fn main()->i64{let value:u8=255;let actual:f32=value as f32;if actual==255.0f32{42}else{7}}",
        "fn main()->i64{let value:u8=255;let actual:f64=value as f64;if actual==255.0f64{42}else{7}}",
        "fn main()->i64{let value:i16=-32767;let actual:f32=value as f32;if actual==-32767.0f32{42}else{7}}",
        "fn main()->i64{let value:i16=-32767;let actual:f64=value as f64;if actual==-32767.0f64{42}else{7}}",
        "fn main()->i64{let value:u16=65535;let actual:f32=value as f32;if actual==65535.0f32{42}else{7}}",
        "fn main()->i64{let value:u16=65535;let actual:f64=value as f64;if actual==65535.0f64{42}else{7}}",
        "fn main()->i64{let value:i32=-2147483647;let actual:f32=value as f32;if actual==-2147483648.0f32{42}else{7}}",
        "fn main()->i64{let value:i32=-2147483647;let actual:f64=value as f64;if actual==-2147483647.0f64{42}else{7}}",
        "fn main()->i64{let value:u32=4294967295;let actual:f32=value as f32;if actual==4294967296.0f32{42}else{7}}",
        "fn main()->i64{let value:u32=4294967295;let actual:f64=value as f64;if actual==4294967295.0f64{42}else{7}}",
        "fn main()->i64{let value:i64=-9223372036854775807;let actual:f32=value as f32;if actual==-9223372036854775808.0f32{42}else{7}}",
        "fn main()->i64{let value:i64=-9223372036854775807;let actual:f64=value as f64;if actual==-9223372036854775808.0f64{42}else{7}}",
        "fn main()->i64{let value:u64=18446744073709551615;let actual:f32=value as f32;if actual==18446744073709551616.0f32{42}else{7}}",
        "fn main()->i64{let value:u64=18446744073709551615;let actual:f64=value as f64;if actual==18446744073709551616.0f64{42}else{7}}",
        "fn main()->i64{let value:isize=-9223372036854775807;let actual:f32=value as f32;if actual==-9223372036854775808.0f32{42}else{7}}",
        "fn main()->i64{let value:isize=-9223372036854775807;let actual:f64=value as f64;if actual==-9223372036854775808.0f64{42}else{7}}",
        "fn main()->i64{let value:usize=18446744073709551615;let actual:f32=value as f32;if actual==18446744073709551616.0f32{42}else{7}}",
        "fn main()->i64{let value:usize=18446744073709551615;let actual:f64=value as f64;if actual==18446744073709551616.0f64{42}else{7}}",
        "fn main()->i64{let value:i64=4611686293305294849;let actual:f32=value as f32;if actual==4611686568183201792.0f32{42}else{7}}",
        "fn main()->i64{let value:i64=4611686293305294849;let actual:f64=value as f64;if actual==4611686293305294848.0f64{42}else{7}}",
        "fn main()->i64{let value:u64=9223372586610589697;let actual:f32=value as f32;if actual==9223373136366403584.0f32{42}else{7}}",
        "fn main()->i64{let value:u64=9223372586610589697;let actual:f64=value as f64;if actual==9223372586610589696.0f64{42}else{7}}",
        "fn main()->i64{let value:i32=2147483647;let actual:f32=value as f32;if actual==2147483648.0f32{42}else{7}}",
        "fn main()->i64{let value:i32=2147483647;let actual:f64=value as f64;if actual==2147483647.0f64{42}else{7}}",
        "fn main()->i64{let value:u64=9223372036854775808;let actual:f32=value as f32;if actual==9223372036854775808.0f32{42}else{7}}",
        "fn main()->i64{let value:u64=9223372036854775808;let actual:f64=value as f64;if actual==9223372036854775808.0f64{42}else{7}}",
        "fn main()->i64{let mut count:i64=0;let value:i64=4611686293305294849;let actual:f32={count+=1;value} as f32;if actual==4611686568183201792.0f32 && count==1{42}else{7}}",
        "fn main()->i64{let mut count:i64=0;let value:i64=4611686293305294849;let actual:f64={count+=1;value} as f64;if actual==4611686293305294848.0f64 && count==1{42}else{7}}",
    ] {
        let path = temp_path("rust-integer-float.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                let out = temp_path("rust-integer-float-out");
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(report.success, "{source} {profile:?}: {report:?}");
                assert!(report.degradations.is_empty(), "{source}: {report:?}");
                assert!(report.external_invocations.is_empty());
                if target == CompileTarget::Jit {
                    assert!(report.execution_started, "{source}: {report:?}");
                    assert_eq!(
                        report.eval_result,
                        Some(EvalValue::Int(42)),
                        "{source} {profile:?}"
                    );
                } else {
                    assert_eq!(
                        std::process::Command::new(&out).status().unwrap().code(),
                        Some(42),
                        "{source} {profile:?}"
                    );
                    fs::remove_file(out).unwrap();
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_integer_float_casts_preserve_default_integer_range_refusals() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "fn main()->i64{let items=vec![1u64];let n=items.len();if false{let bad=(n-1i64)as f64;}42}",
        "fn main()->i64{let value=18446744073709551615;if false{let x=value as f32;}42}",
        "fn main()->i64{let value:i64=18446744073709551615;if false{let x=value as f64;}42}",
        "fn main()->i64{if false{let x=2147483648 as f32;}42}",
        "fn main()->i64{let value=2147483648;if false{let x=value as f64;}42}",
        "fn unused()->f32{2147483648 as f32}fn main()->i64{42}",
        "fn main()->i64{let value:i8=128;if false{let x=value as f32;}42}",
    ] {
        let path = temp_path("rust-integer-float-invalid.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                for entry in [None, Some("main")] {
                    let out = temp_path("rust-integer-float-invalid-out");
                    let mut request =
                        default_request(path.clone(), target, entry, Some(out.clone()));
                    request.profile = profile;
                    let report = compile_owned(&request);
                    assert!(!report.success, "{source} {profile:?}: {report:?}");
                    assert_eq!(
                        report.reason_code.as_deref(),
                        Some("rust-invalid-associated-type"),
                        "{source}: {report:?}"
                    );
                    assert!(!report.execution_started);
                    assert_eq!(report.eval_result, None);
                    assert_eq!(report.eval_exit_code, None);
                    assert_eq!(report.artifact_path, None);
                    assert_eq!(report.executable_path, None);
                    assert_eq!(report.abi_path, None);
                    assert!(report.external_invocations.is_empty());
                    assert!(!out.exists());
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_integer_literal_casts_infer_source_types_and_preserve_explicit_sources() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "fn main()->i64{let value=2147483648 as i64;if value==2147483648i64{42}else{7}}",
        "fn main()->i64{let value=2147483648 as u32;if value==2147483648u32{42}else{7}}",
        "fn main()->i64{let value=18446744073709551615 as u64;if value==u64::MAX{42}else{7}}",
        "fn main()->i64{let value=18446744073709551615 as usize;if value==usize::MAX{42}else{7}}",
        "fn main()->i64{let value=(-2147483649) as i64;if value==(-2147483649i64){42}else{7}}",
        "fn main()->i64{let value=-9223372036854775808 as i64;if value==i64::MIN{42}else{7}}",
        "fn main()->i64{let value=(!2147483648) as i64;if value==(-2147483649i64){42}else{7}}",
        "fn main()->i64{let value=(-(-2147483648)) as i64;if value==2147483648i64{42}else{7}}",
        "fn main()->i64{let value=256i64 as u8;if value==0u8{42}else{7}}",
        "fn main()->i64{let value=(-1i32) as u64;if value==u64::MAX{42}else{7}}",
        "fn main()->i64{let value=18446744073709551615usize as u64;if value==u64::MAX{42}else{7}}",
        "fn main()->i64{if (true as u8)==1u8{42}else{7}}",
        "fn main()->i64{let mut count=0;let value={count+=1;256i64} as u8;if value==0u8 && count==1{42}else{7}}",
        "fn main()->i64{let mut count=0;let value={count+=1;2147483648} as i64;if value==2147483648i64 && count==1{42}else{7}}",
        "fn main()->i64{let value=-{2147483648} as i64;if value==(-2147483648i64){42}else{7}}",
        "fn main()->i64{let value={let prior=-1;0} as u8;if value==0u8{42}else{7}}",
        "fn main()->i64{let mut count=0;let value=(unsafe{count+=1;2147483648}) as i64;if value==2147483648i64 && count==1{42}else{7}}",
        "fn main()->i64{let value=(const{2147483648}) as i64;if value==2147483648i64{42}else{7}}",
    ] {
        let path = temp_path("rust-integer-literal-cast.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                let out = temp_path("rust-integer-literal-cast-out");
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(report.success, "{source} {profile:?}: {report:?}");
                assert!(report.degradations.is_empty(), "{source}: {report:?}");
                assert!(report.external_invocations.is_empty());
                if target == CompileTarget::Jit {
                    assert!(report.execution_started, "{source}: {report:?}");
                    assert_eq!(
                        report.eval_result,
                        Some(EvalValue::Int(42)),
                        "{source} {profile:?}"
                    );
                } else {
                    assert_eq!(
                        std::process::Command::new(&out).status().unwrap().code(),
                        Some(42),
                        "{source} {profile:?}"
                    );
                    fs::remove_file(out).unwrap();
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_integer_literal_casts_refuse_invalid_sources_before_execution() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "fn main()->i64{let value=256 as u8;42}",
        "fn main()->i64{if false{let value=128 as i8;}42}",
        "fn main()->i64{let value=(-129) as i8;42}",
        "fn main()->i64{let value=(!256) as u8;42}",
        "fn main()->i64{let value=-1 as u64;42}",
        "fn main()->i64{let value=(-0) as u8;42}",
        "fn main()->i64{let value=-(0) as u8;42}",
        "fn main()->i64{if false{let value=(-(-1)) as u8;}42}",
        "fn main()->i64{let value=18446744073709551615 as i64;42}",
        "fn main()->i64{let value=18446744073709551615 as u32;42}",
        "fn main()->i64{let value=2147483648 as i32;42}",
        "fn main()->i64{let prior=2147483648;let value=prior as i64;42}",
        "fn main()->i64{let value=(2147483648+0) as i64;42}",
        "fn main()->i64{let value=2147483648 as f64;42}",
        "fn unused()->u8{256 as u8}fn main()->i64{42}",
        "fn main()->i64{let value={-0} as u8;42}",
        "fn main()->i64{let value=-{0} as u8;42}",
        "fn main()->i64{let value={let prior=2147483648;0} as i64;42}",
        "fn main()->i64{let value={if 2147483648==0{};0} as i64;42}",
        "fn main()->i64{let value=(unsafe{-0}) as u8;42}",
        "fn main()->i64{let value=(const{-0}) as u8;42}",
        "fn main()->i64{let value=(const{let prior=2147483648;0}) as i64;42}",
    ] {
        let path = temp_path("rust-integer-literal-cast-invalid.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                for entry in [None, Some("main")] {
                    let out = temp_path("rust-integer-literal-cast-invalid-out");
                    let mut request =
                        default_request(path.clone(), target, entry, Some(out.clone()));
                    request.profile = profile;
                    let report = compile_owned(&request);
                    assert!(!report.success, "{source} {profile:?}: {report:?}");
                    assert_eq!(
                        report.reason_code.as_deref(),
                        Some("rust-invalid-associated-type"),
                        "{source}: {report:?}"
                    );
                    assert!(!report.execution_started);
                    assert_eq!(report.eval_result, None);
                    assert_eq!(report.eval_exit_code, None);
                    assert_eq!(report.artifact_path, None);
                    assert_eq!(report.executable_path, None);
                    assert_eq!(report.abi_path, None);
                    assert!(report.external_invocations.is_empty());
                    assert!(!out.exists());
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_f64_round_matches_rust_at_ieee_boundaries() {
    let mut source = String::from(
        "fn rounded(bits:u64)->u64{f64::from_bits(bits).round().to_bits()}fn main()->i64{",
    );
    for magnitude in [
        0.0,
        f64::from_bits(1),
        0.25,
        f64::from_bits(0.5f64.to_bits() - 1),
        0.5,
        f64::from_bits(0.5f64.to_bits() + 1),
        1.49,
        1.5,
        2.5,
        16_777_216.5,
        4_503_599_627_370_495.5,
        4_503_599_627_370_496.0,
        4_503_599_627_370_497.0,
        f64::MAX,
        f64::INFINITY,
        f64::from_bits(0x7ff8_1234_5678_9abc),
        f64::from_bits(0x7ff0_0000_0000_0001),
    ] {
        for value in [magnitude, -magnitude] {
            let bits = value.to_bits();
            let expected = if value.is_nan() {
                bits | (1 << 51) // Quiet the NaN, retaining its sign and payload.
            } else {
                value.round().to_bits()
            };
            source.push_str(&format!(
                "if rounded({bits}u64)!={expected}u64{{return 7;}}"
            ));
        }
    }
    source.push_str("42}");
    check_rust_execution_cases(&[(true, &source)]);
}

#[test]
fn rust_f64_round_resolves_only_owned_calls_and_evaluates_once() {
    check_rust_execution_cases(&[
        (
            true,
            "fn index(len:usize,p:f64)->usize{((len-1) as f64*p).round() as usize}
             fn main()->i64{if index(6,0.5)==3 && index(6,0.49)==2 && index(11,0.95)==10{42}else{7}}",
        ),
        (
            true,
            "static mut CALLS:i64=0;fn next()->f64{unsafe{CALLS+=1;}20.5}
             fn main()->i64{let x=next().round().round();let y=next().round();
             if x+y==42.0f64 && unsafe{CALLS==2}{42}else{7}}",
        ),
        (
            true,
            "type Number=f64;fn rounded(x:&Number)->Number{x.round()}
             fn main()->i64{let x=41.5f64;if rounded(&x)==42.0f64 && Number::round(2.5)==3.0f64{42}else{7}}",
        ),
        (
            true,
            "struct Price{value:i64}impl Price{fn round(self)->i64{self.value}}
             fn main()->i64{let p=Price{value:40};p.round()+1.5f64.round() as i64}",
        ),
        (false, "fn main()->i64{1.5f64.round(1) as i64}"),
        (false, "fn main()->i64{let x=1.5;x.round() as i64}"),
        (false, "fn main()->i64{f64::round(1.5f32) as i64}"),
        (false, "fn main()->i64{f64::round(&1.5f64) as i64}"),
        (false, "fn main()->i64{let x:f32=1.5f64.round();42}"),
    ]);
}

#[test]
fn rust_ieee_bit_conversions_preserve_transfers_and_effects() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let patterns32 = [
        0u32, 0x80000000, 1, 0x007fffff, 0x7f7fffff, 0x7f800000, 0xff800000, 0x7f800001,
        0xff800001, 0x7fc12345, 0xffc12345,
    ];
    let patterns64 = [
        0u64,
        0x8000000000000000,
        1,
        0x000fffffffffffff,
        0x7fefffffffffffff,
        0x7ff0000000000000,
        0xfff0000000000000,
        0x7ff0000000000001,
        0xfff0000000000001,
        0x7ff8123456789abc,
        0xfff8123456789abc,
    ];
    let checks = patterns32
        .iter()
        .map(|bits| format!("check32({bits}u32)"))
        .chain(patterns64.iter().map(|bits| format!("check64({bits}u64)")))
        .collect::<Vec<_>>()
        .join(" && ");
    for definitions in [
        "fn check32(bits:u32)->bool{f32::from_bits(bits).to_bits()==bits}fn check64(bits:u64)->bool{f64::from_bits(bits).to_bits()==bits}",
        "fn id32(value:f32)->f32{value}fn id64(value:f64)->f64{value}fn check32(bits:u32)->bool{id32(f32::from_bits(bits)).to_bits()==bits}fn check64(bits:u64)->bool{id64(f64::from_bits(bits)).to_bits()==bits}",
        "struct Row32{value:f32}struct Row64{value:f64}fn check32(bits:u32)->bool{let row=Row32{value:f32::from_bits(bits)};row.value.to_bits()==bits}fn check64(bits:u64)->bool{let row=Row64{value:f64::from_bits(bits)};row.value.to_bits()==bits}",
        "fn check32(bits:u32)->bool{let values=[f32::from_bits(bits)];values[0].to_bits()==bits}fn check64(bits:u64)->bool{let values=[f64::from_bits(bits)];values[0].to_bits()==bits}",
        "fn check32(bits:u32)->bool{let values=vec![f32::from_bits(bits)];values[0].to_bits()==bits}fn check64(bits:u64)->bool{let values=vec![f64::from_bits(bits)];values[0].to_bits()==bits}",
        "fn identity<T>(value:T)->T{value}fn check32(bits:u32)->bool{identity(f32::from_bits(bits)).to_bits()==bits}fn check64(bits:u64)->bool{identity(f64::from_bits(bits)).to_bits()==bits}",
        "fn check32(bits:u32)->bool{let id=|value:f32|->f32{value};id(f32::from_bits(bits)).to_bits()==bits}fn check64(bits:u64)->bool{let id=|value:f64|->f64{value};id(f64::from_bits(bits)).to_bits()==bits}",
        "static mut COUNT:i64=0;fn input32(bits:u32)->u32{unsafe{COUNT+=1;}bits}fn input64(bits:u64)->u64{unsafe{COUNT+=1;}bits}fn check32(bits:u32)->bool{let before=unsafe{COUNT};let value=f32::from_bits(input32(bits));value.to_bits()==bits && unsafe{COUNT==before+1}}fn check64(bits:u64)->bool{let before=unsafe{COUNT};let value=f64::from_bits(input64(bits));value.to_bits()==bits && unsafe{COUNT==before+1}}",
    ] {
        let source = format!("{definitions}fn main()->i64{{if {checks}{{42}}else{{7}}}}");
        let path = temp_path("rust-ieee-transfer.rs");
        fs::write(&path, &source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                let out = temp_path("rust-ieee-transfer-out");
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(
                    report.success && report.degradations.is_empty(),
                    "{source} {target:?}/{profile:?}: {report:?}"
                );
                assert!(report.external_invocations.is_empty());
                if target == CompileTarget::Jit {
                    assert!(report.execution_started);
                    assert_eq!(
                        report.eval_result,
                        Some(EvalValue::Int(42)),
                        "{source} {profile:?}"
                    );
                } else {
                    assert_eq!(
                        std::process::Command::new(&out).status().unwrap().code(),
                        Some(42),
                        "{source} {profile:?}"
                    );
                    fs::remove_file(out).unwrap();
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_ieee_bit_conversions_refuse_invalid_primitive_sources() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        "fn main()->i64{let value=f32::from_bits(1i32);42}",
        "fn main()->i64{if false{let value=f32::from_bits(1usize);}42}",
        "fn main()->i64{let value=f64::from_bits(1i64);42}",
        "fn main()->i64{let bits=1usize;let value=f64::from_bits(bits);42}",
        "fn source()->usize{1usize}fn main()->i64{let value=f64::from_bits(source());42}",
        "fn main()->i64{let value=f64::from_bits(1u32);42}",
        "fn main()->i64{let value=f32::from_bits(1u64);42}",
        "fn main()->i64{let value:usize=1.0f64.to_bits();42}",
        "fn main()->i64{let value:u64=1.0f32.to_bits();42}",
        "fn main()->i64{let value=f32::from_bits();42}",
        "fn main()->i64{let value=f64::from_bits(1u64,2u64);42}",
        "fn main()->i64{let value=f32::to_bits(1.0f64);42}",
        "fn main()->i64{let value=f64::to_bits(1.0f32);42}",
    ] {
        let path = temp_path("rust-ieee-invalid.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                let out = temp_path("rust-ieee-invalid-out");
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(!report.success, "{source}: {report:?}");
                assert_eq!(
                    report.reason_code.as_deref(),
                    Some("rust-invalid-associated-type"),
                    "{source}: {report:?}"
                );
                assert!(!report.execution_started);
                assert_eq!(report.eval_result, None);
                assert_eq!(report.artifact_path, None);
                assert!(report.external_invocations.is_empty());
                assert!(!out.exists());
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_ieee_trait_static_calls_preserve_owned_scope_and_dispatch_priority() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        r#"fn value()->i64{42}trait First{fn value()->i64{7}}trait Second{fn value()->i64{9}}fn main()->i64{value()}"#,
        r#"fn main()->i64{42}trait Decoy{fn main()->i64{7}}"#,
        r#"mod left{pub fn value()->i64{17}pub trait Make{fn value()->i64{7}}}mod right{pub fn value()->i64{25}pub trait Make{fn value()->i64{9}}}fn main()->i64{left::value()+right::value()}"#,
        r#"mod source{pub fn value()->i64{42}pub trait Make{fn value()->i64{7}}}use source::value;fn main()->i64{value()}"#,
        r#"mod defs{pub trait Make{fn value()->f32;}pub struct Row;impl Make for Row{fn value()->f32{42.0}}}type Make=u8;fn main()->i64{{use defs::Make;if defs::Row::value()==42.0f32{42}else{7}}}"#,
        r#"mod m{pub trait Make{fn value()->i64;}pub struct Hidden;impl Make for Hidden{fn value()->i64{42}}pub type Alias=Hidden;}use m::Make;fn main()->i64{m::Alias::value()}"#,
        r#"#[derive(Default)]struct Item;trait Make{fn default()->i64;}impl Make for Item{fn default()->i64{7}}impl Item{fn default()->i64{42}}fn main()->i64{Item::default()}"#,
        r#"pub struct Item;pub trait Make{fn value()->i64;}mod implementations{use super::Make;impl Make for crate::Item{fn value()->i64{42}}}fn main()->i64{Item::value()}"#,
        r#"mod traits{pub trait Make{fn value()->i64;}}use traits::Make as Alias;struct Item;impl Alias for Item{fn value()->i64{42}}fn main()->i64{Item::value()}"#,
        r#"trait Factory { fn value()->f32; } struct Item; impl Factory for Item { fn value()->f32{42.0} } fn main()->i64{if Item::value()==42.0f32{42}else{7}}"#,
        r#"trait Factory { fn value()->f32; } struct Item; impl Factory for Item{fn value()->f32{7.0}} impl Item{fn value()->f32{42.0}} fn main()->i64{if Item::value()==42.0f32{42}else{7}}"#,
        r#"mod source{pub trait Factory{fn value()->f32;} pub struct Item; impl Factory for Item{fn value()->f32{42.0}}} use source::Factory as Make; fn main()->i64{if source::Item::value()==42.0{42}else{7}}"#,
        r#"trait Factory{fn value()->f32;} struct Item; impl Factory for Item{fn value()->f32{42.0}} type Alias=Item; fn main()->i64{if Alias::value()==42.0{42}else{7}}"#,
        r#"#[cfg(any())] trait Hidden{fn value()->f32;} trait Factory{fn value()->f32;} struct Item; impl Factory for Item{#[cfg(not(any()))] fn value()->f32{42.0} #[cfg(any())] fn value()->f32{7.0}} fn main()->i64{if Item::value()==42.0{42}else{7}}"#,
        r#"mod source{pub trait Factory{fn value()->f32;} pub struct Item; impl Factory for Item{fn value()->f32{42.0}}} fn main()->i64{if <source::Item as source::Factory>::value()==42.0{42}else{7}}"#,
        r#"trait Factory{fn value()->i64;} struct Item; impl Factory for Item{fn value()->i64{42}} fn main()->i64{Item::value()}"#,
        r#"trait Make{type Output;fn value()->Self::Output;}struct Factory;impl Make for Factory{type Output=f32;fn value()->Self::Output{Self::Output::from_bits(2139095041u32)}}fn main()->i64{if Factory::value().to_bits()==2139095041u32{42}else{7}}"#,
    ] {
        let path = temp_path("rust-ieee-trait-static.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                let out = temp_path("rust-ieee-trait-static-out");
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(
                    report.success && report.degradations.is_empty(),
                    "{source} {target:?}/{profile:?}: {report:?}"
                );
                assert!(report.external_invocations.is_empty());
                if target == CompileTarget::Jit {
                    assert!(report.execution_started);
                    assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{source}");
                } else {
                    assert_eq!(
                        std::process::Command::new(&out).status().unwrap().code(),
                        Some(42),
                        "{source}"
                    );
                    fs::remove_file(out).unwrap();
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_ieee_trait_static_calls_refuse_invalid_source_contracts() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for source in [
        r#"trait A{fn value()->f32;} trait B{fn value()->f32;} struct Item; impl A for Item{fn value()->f32{42.0}} impl B for Item{fn value()->f32{7.0}} fn main()->i64{if Item::value()==42.0{42}else{7}}"#,
        r#"mod source{pub trait Factory{fn value()->f32;} pub struct Item; impl Factory for Item{fn value()->f32{42.0}}} fn main()->i64{if source::Item::value()==42.0{42}else{7}}"#,
        r#"trait Make{fn value()->bool;}struct Row;impl Make for Row{fn value()->i64{42}}fn main()->i64{Row::value()}"#,
        r#"trait Make{fn value(x:bool)->i64;}struct Row;impl Make for Row{fn value(x:i64)->i64{x}}fn main()->i64{Row::value(42)}"#,
        r#"trait Make{fn value(x:i64)->i64;}struct Row;impl Make for Row{fn value()->i64{42}}fn main()->i64{Row::value()}"#,
        r#"trait Make{fn value()->Result<i64,bool>;}struct Row;impl Make for Row{fn value()->i64{42}}fn main()->i64{Row::value()}"#,
        r#"trait Make{fn value()->Result<i64,bool>;}struct Row;impl Make for Row{fn value()->Result<i64,u8>{Ok(42)}}fn main()->i64{match Row::value(){Ok(value)=>value,Err(_)=>7}}"#,
        r#"trait Make{fn value(x:&str)->i64;}struct Row;impl Make for Row{fn value(x:&String)->i64{42}}fn main()->i64{let x=String::from("x");Row::value(&x)}"#,
        r#"type Text=str;type Owned=String;trait Make{fn value(x:&Text)->i64;}struct Row;impl Make for Row{fn value(x:&Owned)->i64{42}}fn main()->i64{let x=String::from("x");Row::value(&x)}"#,
        r#"trait Make{fn value()->Self::Extra;}struct Row;impl Make for Row{type Extra=i64;fn value()->i64{42}}fn main()->i64{Row::value()}"#,
    ] {
        let path = temp_path("rust-ieee-trait-static-invalid.rs");
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                let out = temp_path("rust-ieee-trait-static-invalid-out");
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(!report.success, "{source}: {report:?}");
                assert_eq!(
                    report.reason_code.as_deref(),
                    Some("rust-invalid-associated-type"),
                    "{source}: {report:?}"
                );
                assert!(!report.execution_started);
                assert_eq!(report.eval_result, None);
                assert_eq!(report.artifact_path, None);
                assert!(report.external_invocations.is_empty());
                assert!(!out.exists());
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
#[test]
fn rust_retained_neg_result_casts_preserve_operand_effects_once() {
    for (name, source) in [
        (
            "explicit-result-cast",
            r#"struct Row{x:i64}impl std::ops::Neg for Row{type Output=i32;fn neg(self)->i32{42}}fn negate<T:std::ops::Neg<Output=i32>>(value:T)->i64{(-value) as i64}fn main()->i64{negate(Row{x:7})}"#,
        ),
        (
            "operand-effect-once",
            r#"static mut COUNT:i64=0;struct Row{x:i64}impl std::ops::Neg for Row{type Output=i32;fn neg(self)->i32{42}}fn negate<T:std::ops::Neg<Output=i32>>(value:T)->i64{(-{unsafe{COUNT+=1;}value}) as i64}fn main()->i64{let answer=negate(Row{x:7});if unsafe{COUNT==1}{answer}else{7}}"#,
        ),
    ] {
        let path = temp_path(&format!("retained-neg-result-{name}.rs"));
        fs::write(&path, source).unwrap();
        for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
            for target in [CompileTarget::Jit, CompileTarget::Native] {
                let artifact = temp_path("retained-neg-result-native");
                let mut request = default_request(path.clone(), target, Some("main"), None);
                request.profile = profile;
                if target == CompileTarget::Native {
                    request.out = Some(artifact.clone());
                }
                let report = compile_owned(&request);
                assert!(report.success, "{name} {profile:?} {target:?}: {report:?}");
                assert!(report.degradations.is_empty(), "{report:?}");
                if target == CompileTarget::Jit {
                    assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{report:?}");
                } else {
                    assert_eq!(
                        std::process::Command::new(&artifact)
                            .status()
                            .unwrap()
                            .code(),
                        Some(42)
                    );
                    fs::remove_file(&artifact).unwrap();
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_nested_function_aliases_preserve_lexical_callable_identity() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    let cases = [
        (
            "bool-function-address",
            "static mut CALLS:i64=0;fn flag()->bool{unsafe{CALLS+=1;}true}fn main()->i64{let address=flag as usize;if address!=0 && unsafe{CALLS==0}{42}else{7}}",
        ),
        (
            "float-function-address",
            "static mut CALLS:i64=0;fn number()->f64{unsafe{CALLS+=1;}7.0}fn main()->i64{let address=number as usize;if address!=0 && unsafe{CALLS==0}{42}else{7}}",
        ),
        (
            "record-function-address",
            "static mut CALLS:i64=0;struct Record{value:i64}fn record()->Record{unsafe{CALLS+=1;}Record{value:7}}fn main()->i64{let address=record as usize;if address!=0 && unsafe{CALLS==0}{42}else{7}}",
        ),
        (
            "nested-alias",
            "fn answer()->i64{7}mod outer{mod inner{pub fn answer()->i64{42}}pub use self::inner::answer as pick;pub fn run()->i64{pick()}}fn main()->i64{outer::run()}",
        ),
        (
            "alias-chain",
            "fn answer()->i64{7}mod outer{mod inner{pub fn answer()->i64{42}}pub use self::inner::answer as first;pub use self::first as pick;pub fn run()->i64{pick()}}fn main()->i64{outer::run()}",
        ),
        (
            "sibling-helper",
            "fn helper()->i64{7}mod outer{fn helper()->i64{42}pub fn run()->i64{helper()}}fn main()->i64{outer::run()}",
        ),
        (
            "function-value",
            "fn helper()->i64{7}mod outer{fn helper()->i64{42}pub fn run()->i64{let pick=helper;pick()}}fn main()->i64{outer::run()}",
        ),
        (
            "function-argument",
            "fn helper()->i64{7}mod outer{fn helper()->i64{42}fn apply(pick:fn()->i64)->i64{pick()}pub fn run()->i64{apply(helper)}}fn main()->i64{outer::run()}",
        ),
        (
            "parameter-shadow",
            "fn selected()->i64{42}mod outer{fn helper()->i64{7}pub fn run(helper:fn()->i64)->i64{helper()}}fn main()->i64{outer::run(selected)}",
        ),
        (
            "self-ignores-local",
            "fn selected()->i64{7}mod outer{fn helper()->i64{42}pub fn run(helper:fn()->i64)->i64{self::helper()}}fn main()->i64{outer::run(selected)}",
        ),
        (
            "root-self-ignores-local",
            "fn operation(n:usize)->usize{n+2}fn count(operation:usize)->usize{self::operation(operation)}fn main()->i64{count(40) as i64}",
        ),
        (
            "closure-capture-shadow",
            "fn selected()->i64{42}mod outer{fn helper()->i64{7}pub fn run(helper:fn()->i64)->i64{let pick=||helper();pick()}}fn main()->i64{outer::run(selected)}",
        ),
    ];
    for (name, source) in cases {
        let path = temp_path(&format!("rust-nested-function-{name}.rs"));
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                let out = temp_path(&format!("rust-nested-function-{name}-out"));
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(report.success, "{name} {target:?} {profile:?}: {report:?}");
                assert!(report.external_invocations.is_empty(), "{report:?}");
                assert!(report.degradations.is_empty(), "{report:?}");
                if target == CompileTarget::Jit {
                    assert!(report.execution_started, "{report:?}");
                    assert_eq!(report.eval_result, Some(EvalValue::Int(42)), "{report:?}");
                } else {
                    assert!(out.is_file(), "{report:?}");
                    assert_eq!(
                        std::process::Command::new(&out).status().unwrap().code(),
                        Some(42),
                        "{name} {profile:?}"
                    );
                    fs::remove_file(out).unwrap();
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn rust_nested_function_qualification_preserves_privacy_and_conditional_refusal() {
    if !native_backend::native_subset_host_available() {
        return;
    }
    for (name, source) in [
        (
            "private-function",
            "mod hidden{fn answer()->i64{42}}fn main()->i64{hidden::answer()}",
        ),
        (
            "conditional-function",
            "mod outer{#[cfg(feature=\"optional\")]pub fn answer()->i64{42}pub fn run()->i64{answer()}}fn main()->i64{outer::run()}",
        ),
    ] {
        let path = temp_path(&format!("rust-nested-function-{name}.rs"));
        fs::write(&path, source).unwrap();
        for target in [CompileTarget::Jit, CompileTarget::Native] {
            for profile in [EmitProfile::Default, EmitProfile::Lean, EmitProfile::Harden] {
                let out = temp_path(&format!("rust-nested-function-{name}-out"));
                let mut request =
                    default_request(path.clone(), target, Some("main"), Some(out.clone()));
                request.profile = profile;
                let report = compile_owned(&request);
                assert!(!report.success, "{name} {target:?} {profile:?}: {report:?}");
                assert!(!report.execution_started, "{report:?}");
                assert_eq!(report.eval_result, None);
                assert_eq!(report.eval_exit_code, None);
                assert_eq!(report.artifact_path, None);
                assert_eq!(report.executable_path, None);
                assert_eq!(report.abi_path, None);
                assert!(report.external_invocations.is_empty(), "{report:?}");
                if name == "private-function" {
                    assert_eq!(
                        report.reason_code.as_deref(),
                        Some("rust-invalid-associated-type"),
                        "{report:?}"
                    );
                } else {
                    let reason = report.reason.as_deref().unwrap_or("");
                    assert!(reason.contains("cfg predicates"), "{report:?}");
                    if target == CompileTarget::Native {
                        assert_eq!(
                            report.reason_code.as_deref(),
                            Some("native-lowering-failed"),
                            "{report:?}"
                        );
                        assert!(
                            reason.starts_with(
                                "unsupported Rust associated type in native callable `"
                            ),
                            "{report:?}"
                        );
                    } else {
                        assert_eq!(
                            report.reason_code.as_deref(),
                            Some("jit-failed"),
                            "{report:?}"
                        );
                        assert!(
                            reason.starts_with("jit-lowering-failed: source-type-proof:"),
                            "{report:?}"
                        );
                    }
                }
                assert!(!out.exists(), "{report:?}");
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn test_finalize_report() {
    let mut request = default_request(PathBuf::from("test.rs"), CompileTarget::Native, None, None);
    request.jobs = 2;
    let started = Instant::now();
    let mut base = base_report(&request, request.jobs, started);
    base.success = true;

    // Test success case
    let cwd = std::path::Path::new(".");
    let report_success = finalize_report(base.clone(), started, cwd, "hash1");
    assert!(report_success.success);
    assert!(report_success.timing_waves_us.is_some());
    assert_eq!(report_success.timing_waves_us.as_ref().unwrap().len(), 2);

    // Test forbidden invocation case
    let _token = crate::external_guard::ExternalInvocationGuard::enter();
    crate::external_guard::ExternalInvocationGuard::record("rustc");
    let report_failure = finalize_report(base.clone(), started, cwd, "hash2");
    assert!(!report_failure.success);
    assert_eq!(
        report_failure.reason_code.as_deref(),
        Some("external-tool-invoked")
    );
    assert_eq!(
        report_failure.reason.as_deref(),
        Some("forbidden external tool invocation(s): rustc")
    );
    assert_eq!(
        report_failure.error.as_deref(),
        Some("forbidden external tool invocation(s): rustc")
    );
}

/// A project with one local npm package and no adapter, laid out as
/// `in add npm:demo` with a `path:` version leaves it.
fn npm_project(entry: &str) -> (PathBuf, PathBuf) {
    let root = temp_path("npm-project");
    let package = root.join("vendor/demo");
    fs::create_dir_all(&package).unwrap();
    fs::write(
        root.join("inauguration.package"),
        "name: npm-project\nversion: 0.1.0\ndependencies:\n  npm:demo:\n    version: path:vendor/demo\n    kind: npm\n",
    )
    .unwrap();
    fs::write(
        package.join("package.json"),
        "{\"name\":\"demo\",\"version\":\"1.0.0\",\"main\":\"index.js\"}",
    )
    .unwrap();
    fs::write(package.join("index.js"), entry).unwrap();
    let source = root.join("main.in");
    (root, source)
}

fn write_npm_project_main(source: &std::path::Path, body: &str) {
    fs::write(
        source,
        format!("package npm-project;\nmodule npm-project.main;\nuse npm:demo;\n{body}"),
    )
    .unwrap();
}

#[test]
fn npm_function_runs_in_the_jit_with_the_program_that_calls_it() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let (root, source) = npm_project("exports.greet = name => `hello ${name}`;\n");
    for name in ["Ada", "Lin"] {
        write_npm_project_main(
            &source,
            &format!("fn main() -> String {{ return demo_greet(\"{name}\"); }}\n"),
        );
        let report = compile_owned(&default_request(
            source.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        assert!(report.success, "{name}: {report:?}");
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Str(format!("hello {name}")))
        );
    }
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_call_to_an_npm_function_that_cannot_be_compiled_stops_before_execution() {
    let (root, source) =
        npm_project("exports.greet = name => `hello ${name}`;\nexports.id = n => n;\n");
    write_npm_project_main(&source, "fn main() -> Int { return demo_id(1); }\n");

    // The same check guards `in execute` and `in build`: a native build fails
    // before it writes an artifact, whether it builds a program or a library.
    let mut library = default_request(
        source.clone(),
        CompileTarget::Native,
        None,
        Some(temp_path("npm-project-library")),
    );
    library.linkage = NativeLinkage::StaticLib;
    let mut requests = vec![library];
    for target in [CompileTarget::Jit, CompileTarget::Native] {
        requests.push(default_request(
            source.clone(),
            target,
            Some("main"),
            Some(temp_path("npm-project-program")),
        ));
    }
    let reports = requests.iter().map(compile_owned).collect::<Vec<_>>();
    fs::remove_dir_all(&root).unwrap();
    for (request, report) in requests.iter().zip(&reports) {
        let label = format!("{:?} {:?}", request.target, request.linkage);
        assert!(
            !report.success && !report.execution_started,
            "{label}: {report:?}"
        );
        assert_eq!(report.artifact_path, None, "{label}: {report:?}");
        assert!(
            !request.out.as_ref().expect("an output path").exists(),
            "{label}: {report:?}"
        );
        assert!(
            report.error.as_deref().is_some_and(|error| {
                error.contains("`main` calls `demo_id`")
                    && error.contains("the type of parameter `n` cannot be inferred")
            }),
            "{label}: {report:?}"
        );
    }
}

#[test]
fn a_package_imported_by_two_files_is_compiled_once() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let (root, source) = npm_project("exports.greet = name => `hello ${name}`;\n");
    fs::write(
            root.join("helper.in"),
            "package npm-project;\nmodule npm-project.helper;\nuse npm:demo;\n\nfn helper() -> String { return demo_greet(\"Lin\"); }\n",
        )
        .unwrap();
    fs::write(
            &source,
            "package npm-project;\nmodule npm-project.main;\nimport \"./helper.in\";\nuse npm:demo;\n\nfn main() -> String { return helper() + demo_greet(\"Ada\"); }\n",
        )
        .unwrap();
    let report = compile_owned(&default_request(
        source,
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    fs::remove_dir_all(&root).unwrap();
    assert!(report.success, "{report:?}");
    assert_eq!(
        report.eval_result,
        Some(EvalValue::Str("hello Linhello Ada".to_string()))
    );
}

#[test]
fn npm_numbers_are_javascript_numbers() {
    if !super::jit::host_supports_jit() {
        return;
    }
    let (root, source) = npm_project(
        "exports.half = () => 1 / 2;\nexports.big = () => 4611686018427387904 + 4611686018427387904;\nexports.local = b => { let y = 0; if (b) { let x = 1; y = x; } return y; }\n",
    );
    // Integer division would give 0, a 64-bit sum would wrap, and the branch
    // declares a local of its own.
    for (body, expected) in [
        ("fn main() -> Float { return demo_half(); }", 0.5),
        (
            "fn main() -> Float { return demo_big(); }",
            9223372036854775808.0,
        ),
        ("fn main() -> Float { return demo_local(true); }", 1.0),
        ("fn main() -> Float { return demo_local(false); }", 0.0),
    ] {
        write_npm_project_main(&source, &format!("{body}\n"));
        let report = compile_owned(&default_request(
            source.clone(),
            CompileTarget::Jit,
            Some("main"),
            None,
        ));
        assert!(report.success, "{body}: {report:?}");
        assert_eq!(
            report.eval_result,
            Some(EvalValue::Float(expected)),
            "{body}"
        );
    }
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn two_packages_may_not_offer_the_same_name() {
    // The same import name means two different packages here: each file
    // resolves `npm:demo` against the manifest nearest to it.
    let (root, source) = npm_project("exports.f = () => 1;\n");
    let sub = root.join("sub");
    let other = sub.join("vendor/demo");
    fs::create_dir_all(&other).unwrap();
    fs::write(
        sub.join("inauguration.package"),
        "name: sub-project\nversion: 0.1.0\ndependencies:\n  npm:demo:\n    version: path:vendor/demo\n    kind: npm\n",
    )
    .unwrap();
    fs::write(
        other.join("package.json"),
        "{\"name\":\"demo\",\"version\":\"1.0.0\",\"main\":\"index.js\"}",
    )
    .unwrap();
    fs::write(other.join("index.js"), "exports.f = () => 2;\n").unwrap();
    fs::write(
        sub.join("helper.in"),
        "package npm-project;\nmodule npm-project.helper;\nuse npm:demo;\n\nfn helper() -> Float { return demo_f(); }\n",
    )
    .unwrap();
    fs::write(
        &source,
        "package npm-project;\nmodule npm-project.main;\nimport \"./sub/helper.in\";\nuse npm:demo;\n\nfn main() -> Float { return helper() + demo_f(); }\n",
    )
    .unwrap();
    let report = compile_owned(&default_request(
        source,
        CompileTarget::Jit,
        Some("main"),
        None,
    ));
    fs::remove_dir_all(&root).unwrap();
    assert!(!report.success && !report.execution_started, "{report:?}");
    assert!(
        report
            .error
            .as_deref()
            .is_some_and(|error| error.contains("`demo_f` is offered by two packages")),
        "{report:?}"
    );
}
/// A manifest that makes a package depend on a crate of Rust.
const RUST_PACKAGE_MANIFEST: &str = "name: sample\nversion: 0.1.0\ndependencies:\n  inuit-abi:\n    kind: rust\n    version: 0.1.0\n";

#[test]
fn jit_does_not_replace_a_nested_package_entry_with_a_sibling_source() {
    let folder = temp_path("nested-package");
    fs::create_dir_all(folder.join("src")).unwrap();
    fs::write(
        folder.join("inauguration.package"),
        format!("{RUST_PACKAGE_MANIFEST}entry: src/main.inx\n"),
    )
    .unwrap();
    fs::write(folder.join("src/main.inx"), "main:\n  return 42\n").unwrap();
    let request = default_request(folder.clone(), CompileTarget::Jit, Some("main"), None);
    for sibling in [true, false] {
        let path = folder.join("other.rs");
        if sibling {
            fs::write(&path, "fn main() -> i64 { 73 }").unwrap();
        } else {
            fs::remove_file(path).unwrap();
        }
        let report = compile_owned(&request);
        assert!(!report.success && !report.execution_started, "{report:?}");
        assert_eq!(
            report.reason_code.as_deref(),
            Some("jit-rust-package-unsupported")
        );
    }
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn nine_argument_c_externs_work_with_and_without_a_rust_dependency() {
    let folder = temp_path("rust-package-interface");
    fs::create_dir_all(&folder).unwrap();
    for (rust, manifest) in [
        (false, "name: sample\nversion: 0.1.0\n"),
        (true, RUST_PACKAGE_MANIFEST),
    ] {
        fs::write(folder.join("inauguration.package"), manifest).unwrap();
        for (result, expected) in [
            ("42", 42),
            ("ninth(1, 2, 3, 4, 5, 6, 7, 8, 123456789)", 123456789),
        ] {
            let source = folder.join(format!("probe-{rust}.in"));
            fs::write(&source, format!(
                "extern c fn ninth(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, g: Int, h: Int, i: Int) -> Int\n\
                 fn probe() -> Int {{ return {result}; }}\n"
            )).unwrap();
            let out = folder.join("probe.o");
            let mut request = default_request(
                source,
                CompileTarget::Native,
                Some("probe"),
                Some(out.clone()),
            );
            request.linkage = NativeLinkage::StaticLib;
            request.target_triple = Some("x86_64-unknown-linux-gnu".to_string());
            let report = compile_owned(&request);
            assert!(
                report.success && report.rust_crate == rust,
                "expected {expected}: {report:?}"
            );
            assert_eq!(report.wide_externs, [("ninth".to_string(), 9)]);
            #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
            {
                let harness = folder.join("check.c");
                let program = folder.join("check");
                fs::write(
                    &harness,
                    r#"
extern long probe(void);
long ninth(long a, long b, long c, long d, long e, long f, long g, long h, long i) { return i; }
int main(void) { return probe() != EXPECTED; }
"#,
                )
                .unwrap();
                assert!(
                    std::process::Command::new("cc")
                        .arg(format!("-DEXPECTED={expected}L"))
                        .arg(harness)
                        .arg(&out)
                        .arg("-o")
                        .arg(&program)
                        .status()
                        .unwrap()
                        .success()
                );
                assert!(
                    std::process::Command::new(program)
                        .status()
                        .unwrap()
                        .success()
                );
            }
        }
    }
    fs::remove_dir_all(&folder).unwrap();
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
#[test]
fn native_cache_tracks_the_effective_package_entry() {
    let folder = temp_path("package-entry");
    fs::create_dir_all(&folder).unwrap();
    let source = folder.join("call.in");
    let out = folder.join("program");
    fs::write(
        &source,
        "fn answer() -> Int { return 42; }\nfn main() -> Int { return 7; }\n",
    )
    .unwrap();
    let build = |entry: &str, override_entry: Option<&str>, expected, cache_hit| {
        fs::write(
            folder.join("inauguration.package"),
            format!("name: sample\nversion: 0.1.0\nentry: {entry}\n"),
        )
        .unwrap();
        let report = compile_owned(&default_request(
            source.clone(),
            CompileTarget::Native,
            override_entry,
            Some(out.clone()),
        ));
        assert!(report.success, "{report:?}");
        assert_eq!(
            std::process::Command::new(&out).status().unwrap().code(),
            Some(expected),
            "{report:?}"
        );
        assert_eq!(report.cache_hit, cache_hit, "{report:?}");
    };
    build("answer", None, 42, false);
    build("answer", None, 42, true);
    build("main", None, 7, false);
    build("main", Some("answer"), 42, false);
    build("answer", Some("answer"), 42, true);
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn native_cache_tracks_current_rust_dependencies_for_files_and_folders() {
    const PLAIN: &str = "name: sample\nversion: 0.1.0\n";
    let workspace = temp_path("rust-package-project");
    let folder = workspace.join("sample");
    fs::create_dir_all(&folder).unwrap();
    let source = folder.join("call.in");
    let manifest = folder.join("inauguration.package");
    let out = workspace.join("sample.o");
    let request = |path: PathBuf| {
        let mut request =
            default_request(path, CompileTarget::Native, Some("main"), Some(out.clone()));
        request.linkage = NativeLinkage::StaticLib;
        request.target_triple = Some("x86_64-unknown-linux-gnu".to_string());
        request
    };
    fs::write(&manifest, RUST_PACKAGE_MANIFEST).unwrap();
    fs::write(&source, "fn main( -> Int { return 1; }").unwrap();
    for path in [&source, &folder] {
        let failed = compile_owned(&request(path.clone()));
        assert_eq!(failed.reason_code.as_deref(), Some("frontend-parse-failed"));
        assert!(!failed.success && failed.rust_crate, "{failed:?}");
    }

    fs::write(&source, r#"
extern c fn eight(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, g: Int, h: Int) -> Int
extern c fn ten(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, g: Int, h: Int, i: Int, j: Int) -> Int
fn local(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, g: Int, h: Int, i: Int) -> Int { return i; }
fn main() -> Int { return 1; }
"#).unwrap();
    for contents in [
        "name: sample\nversion: 0.1.0\ndependencies:\n  serde:\n    kind: cargo\n    version: 1.0\n",
        PLAIN,
        "this is not a manifest",
    ] {
        fs::write(&manifest, contents).unwrap();
        let report = compile_owned(&request(source.clone()));
        assert!(report.success, "{contents}: {:?}", report.reason);
        assert!(!report.rust_crate);
    }
    fs::write(&manifest, RUST_PACKAGE_MANIFEST).unwrap();
    let mut missing_out = request(source.clone());
    missing_out.out = None;
    let rejected = compile_owned(&missing_out);
    assert!(!rejected.success && rejected.rust_crate);
    fs::write(&manifest, PLAIN).unwrap();
    let plain = compile_owned(&missing_out);
    assert!(!plain.cache_hit && !plain.rust_crate);
    assert_eq!(
        plain.reason.as_deref(),
        Some("native compile requires --out executable path")
    );

    // Successful builds can reuse the artifact as the manifest changes.
    for path in [source, folder] {
        let request = request(path);
        let plain = compile_owned(&request);
        assert!(plain.success && !plain.rust_crate, "{plain:?}");
        fs::write(&manifest, RUST_PACKAGE_MANIFEST).unwrap();
        let linked = compile_owned(&request);
        assert!(
            linked.success && linked.cache_hit && linked.rust_crate,
            "{linked:?}"
        );
        assert_eq!(linked.wide_externs, [("ten".to_string(), 10)]);
        let json = serde_json::to_value(&linked).unwrap();
        assert!(json.get("rust_crate").is_none());
        assert!(json.get("wide_externs").is_none());
        fs::write(&manifest, PLAIN).unwrap();
        let plain = compile_owned(&request);
        assert!(
            plain.success && plain.cache_hit && !plain.rust_crate,
            "{plain:?}"
        );
        assert_eq!(plain.wide_externs, linked.wide_externs);
    }
    fs::remove_dir_all(workspace).unwrap();
}

/// Link a program of a package with local crates, as `in build` does, in a
/// folder of its own. Each crate has a package name, its source and the name
/// of its library, or none for the name of the package. Returns the folder of
/// the package, or the complaint of the compiler or of the linker.
fn host_link(crates: &[(&str, &str, &str)], program: &str, name: &str) -> Result<PathBuf, String> {
    let folder = temp_path(name);
    let _ = fs::remove_dir_all(&folder);
    let mut manifest = String::from("name: sample\nversion: 0.1.0\ndependencies:\n");
    for (name, source, library) in crates {
        fs::create_dir_all(folder.join(name).join("src")).unwrap();
        let library = if library.is_empty() {
            String::new()
        } else {
            format!("[lib]\nname = \"{library}\"\n")
        };
        fs::write(
            folder.join(name).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{library}"
            ),
        )
        .unwrap();
        fs::write(folder.join(name).join("src/lib.rs"), source).unwrap();
        manifest +=
            &format!("  {name}:\n    kind: rust\n    version: 0.1.0\n    source: path:./{name}\n");
    }
    fs::write(folder.join("inauguration.package"), manifest).unwrap();
    let source = folder.join("main.in");
    fs::write(&source, program).unwrap();
    let (_, package) = crate::package_rust::RustPackage::resolve(&source)?;
    let package = package.ok_or("the package depends on no crate of Rust")?;
    for _ in 0..2 {
        // A second link, as a second build does, must need nothing new.
        let mut request =
            default_request(source.clone(), CompileTarget::Native, Some("main"), None);
        let lock = package.prepare(&mut request)?;
        let report = compile_owned(&request);
        if !report.success {
            return Err(report.error.or(report.reason).unwrap_or_default());
        }
        package.link(&request, &lock, &folder.join("demo"), false, &report)?;
    }
    Ok(folder)
}

fn exit_code(executable: &Path) -> Option<i32> {
    std::process::Command::new(executable)
        .status()
        .unwrap()
        .code()
}

#[test]
fn hosted_link_refuses_a_symbol_that_two_dependencies_export() {
    let first = "#[no_mangle]\npub extern \"C\" fn shared(x: i64) -> i64 { x + 11 }\n";
    let second = "#[no_mangle]\npub extern \"C\" fn shared(x: i64) -> i64 { x + 42 }\n";
    let program = "extern c fn shared(x: Int) -> Int;\nfn main() -> Int { return shared(1); }\n";
    let error = host_link(
        &[("first", first, ""), ("second", second, "")],
        program,
        "hosted-link-two-providers",
    )
    .expect_err("a binding cannot choose between two exports of `shared`");
    assert!(error.contains("defines `shared` twice"), "{error}");
}

#[test]
fn hosted_link_ignores_a_function_that_is_not_an_export() {
    // The second crate has a function of that name with the Rust calling
    // convention. Its symbol is mangled, so it does not export `shared`.
    let export = "#[no_mangle]\npub extern \"C\" fn shared(x: i64) -> i64 { x + 11 }\n";
    let mangled = "pub fn shared(x: u64) -> u64 { x + 42 }\n";
    let program = "extern c fn shared(x: Int) -> Int;\nfn main() -> Int { return shared(31); }\n";
    let folder = host_link(
        &[("first", export, ""), ("second", mangled, "")],
        program,
        "hosted-link-mangled",
    )
    .unwrap();
    assert_eq!(exit_code(&folder.join("demo")), Some(42));
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn hosted_link_refuses_a_binding_whose_export_has_another_arity() {
    let export = "#[no_mangle]\npub extern \"C\" fn rust_add(x: i64, y: i64) -> i64 { x + y }\n";
    let program =
        "extern c fn rust_add(x: Int) -> Int;\nfn main() -> Int { return rust_add(19); }\n";
    let error = host_link(&[("adder", export, "")], program, "hosted-link-other-arity")
        .expect_err("a binding of one argument cannot call an export of two");
    assert!(
        error.contains("export `rust_add` of dependency `adder` does not match its binding"),
        "{error}"
    );
}

#[test]
fn hosted_link_checks_a_crate_whose_library_has_another_name() {
    let export = "#[no_mangle]\npub extern \"C\" fn rust_add(x: i64, y: i64) -> i64 { x + y }\n";
    let program =
        "extern c fn rust_add(x: Int) -> Int;\nfn main() -> Int { return rust_add(19); }\n";
    let error = host_link(
        &[("adder", export, "math")],
        program,
        "hosted-link-library-name",
    )
    .expect_err("a library of another name exports no less");
    assert!(
        error.contains("export `rust_add` of dependency `adder` does not match its binding"),
        "{error}"
    );
}

#[test]
fn hosted_link_refuses_an_export_that_returns_nothing_for_an_int_result() {
    for (export, program) in [
        (
            "#[no_mangle]\npub extern \"C\" fn answer(x: i64) {}\n",
            "extern c fn answer(x: Int) -> Int;\nfn main() -> Int { return answer(1); }\n",
        ),
        (
            "#[no_mangle]\npub extern \"C\" fn answer(x: i64) -> i64 { x }\n",
            "extern c fn answer(x: Int) -> Void;\nfn main() -> Int { answer(1); return 42; }\n",
        ),
    ] {
        let error = host_link(&[("first", export, "")], program, "hosted-link-result-kind")
            .expect_err("no result is not a whole number");
        assert!(
            error.contains("export `answer` of dependency `first` does not match its binding"),
            "{error}"
        );
    }
}

#[test]
fn hosted_link_keeps_the_convention_of_each_export_it_checked() {
    let plain = "#[no_mangle]\npub extern \"C\" fn answer(x: i64) -> i64 { x + 41 }\n";
    let unwinding = "#[no_mangle]\npub extern \"C-unwind\" fn again(x: u64) -> u64 { x }\n";
    let program = "extern c fn answer(x: Int) -> Int;\nextern c fn again(x: Int) -> Int;\nfn main() -> Int { return answer(again(1)); }\n";
    let folder = host_link(
        &[("first", plain, ""), ("second", unwinding, "")],
        program,
        "hosted-link-mixed",
    )
    .unwrap();
    // Each bridge of the package calls its export with the convention rustc
    // named, so that a later build compiles no Rust.
    let library = fs::read_to_string(folder.join(".build/rust/lib.rs")).unwrap();
    assert!(
        library.contains(
            "extern \"C\" fn in_bridge0_answer(p0: i64) -> i64 { in_call_c1(dep0::answer, InInt::new(p0)) }"
        ),
        "{library}"
    );
    assert!(
        library.contains(
            "extern \"C-unwind\" fn in_bridge1_again(p0: i64) -> i64 { in_call_u1(dep1::again, InInt::new(p0)) }"
        ),
        "{library}"
    );
    assert_eq!(exit_code(&folder.join("demo")), Some(42));
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn hosted_link_calls_the_export_that_rustc_checked() {
    // A module of the crate exports `total`. The root of the crate re-exports
    // another function of that name, whose symbol is mangled.
    let export = "mod hidden {\n    #[no_mangle]\n    pub extern \"C\" fn total(x: i64) -> i64 {\n        x + 1\n    }\n}\npub use checked::total;\nmod checked {\n    pub extern \"C\" fn total(x: i64) -> i64 {\n        x + 41\n    }\n}\n";
    let program = "extern c fn total(x: Int) -> Int;\nfn main() -> Int { return total(1); }\n";
    let folder = host_link(
        &[("first", export, "")],
        program,
        "hosted-link-checked-item",
    )
    .unwrap();
    assert_eq!(exit_code(&folder.join("demo")), Some(42));
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn hosted_link_refuses_a_symbol_that_two_libraries_of_one_name_export() {
    // Cargo identifies each dependency by its package, although both
    // libraries have the name `same`.
    let first = "#[no_mangle]\npub extern \"C\" fn shared(x: i64) -> i64 { x + 11 }\n";
    let second = "#[no_mangle]\npub extern \"C\" fn shared(x: i64) -> i64 { x + 42 }\n";
    let program = "extern c fn shared(x: Int) -> Int;\nfn main() -> Int { return shared(1); }\n";
    let error = host_link(
        &[("first", first, "same"), ("second", second, "same")],
        program,
        "hosted-link-two-library-names",
    )
    .expect_err("a binding cannot choose between two exports of `shared`");
    assert!(error.contains("defines `shared` twice"), "{error}");
}

#[test]
fn hosted_link_leaves_a_symbol_defined_only_in_a_module_unchecked() {
    // The first build calls a bridge to an export the crate states at its
    // root. The crate then keeps the symbol in a module only, where rustc
    // cannot name it. The next build calls the raw symbol. That binding is
    // not checked, which is an explicit exception.
    let folder = temp_path("hosted-link-no-bridge-left");
    let _ = fs::remove_dir_all(&folder);
    let sources = folder.join("first/src");
    fs::create_dir_all(&sources).unwrap();
    fs::write(
        folder.join("first/Cargo.toml"),
        "[package]\nname = \"first\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        folder.join("inauguration.package"),
        "name: sample\nversion: 0.1.0\ndependencies:\n  first:\n    kind: rust\n    version: 0.1.0\n    source: path:./first\n",
    )
    .unwrap();
    let source = folder.join("main.in");
    fs::write(
        &source,
        "extern c fn total(x: Int) -> Int;\nfn main() -> Int { return total(1); }\n",
    )
    .unwrap();
    let (_, package) = crate::package_rust::RustPackage::resolve(&source).unwrap();
    let package = package.unwrap();
    let link = |request: &OwnedCompileRequest| {
        let mut request = request.clone();
        let lock = package.prepare(&mut request).unwrap();
        let report = compile_owned(&request);
        assert!(report.success, "{report:?}");
        package
            .link(&request, &lock, &folder.join("demo"), false, &report)
            .unwrap();
        report
    };
    let request = default_request(source, CompileTarget::Native, Some("main"), None);
    fs::write(
        sources.join("lib.rs"),
        "#[no_mangle]\npub extern \"C\" fn total(x: i64) -> i64 { x + 41 }\n",
    )
    .unwrap();
    // The crate states the export at its root, so the program calls a bridge.
    link(&request);
    assert_eq!(exit_code(&folder.join("demo")), Some(42));
    // The crate keeps the symbol in a module and no longer states it at its
    // root. The raw symbol still resolves.
    fs::write(
        sources.join("lib.rs"),
        "mod hidden {\n    #[no_mangle]\n    pub extern \"C\" fn total(x: i64) -> i64 {\n        x + 41\n    }\n}\n",
    )
    .unwrap();
    link(&request);
    assert_eq!(exit_code(&folder.join("demo")), Some(42));
    // No bridge leads to a symbol that no dependency states at its root.
    let library = fs::read_to_string(folder.join(".build/rust/lib.rs")).unwrap();
    assert!(!library.contains("in_bridge"), "{library}");
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn hosted_link_keeps_a_bridge_apart_from_a_name_of_the_program() {
    // The program defines a function with the name that the bridge to `total`
    // would otherwise take. A call to `total` must still reach the crate.
    let export = "#[no_mangle]\npub extern \"C\" fn total(x: i64) -> i64 { x + 41 }\n";
    let program = "extern c fn total(x: Int) -> Int;\nfn in_bridge0_total(x: Int) -> Int { return 7; }\nfn main() -> Int { return total(1); }\n";
    let folder = host_link(&[("first", export, "")], program, "hosted-link-bridge-name").unwrap();
    let library = fs::read_to_string(folder.join(".build/rust/lib.rs")).unwrap();
    assert!(!library.contains("fn in_bridge0_total("), "{library}");
    assert_eq!(exit_code(&folder.join("demo")), Some(42));
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn hosted_link_names_the_convention_of_an_export_that_returns_nothing() {
    // rustc reports a function that returns nothing without a result.
    let export = "#[no_mangle]\npub extern \"C-unwind\" fn answer(x: i64) {}\n";
    let program =
        "extern c fn answer(x: Int) -> Void;\nfn main() -> Int { answer(1); return 42; }\n";
    let folder = host_link(
        &[("first", export, "")],
        program,
        "hosted-link-nothing-unwinding",
    )
    .unwrap();
    let library = fs::read_to_string(folder.join(".build/rust/lib.rs")).unwrap();
    assert!(
        library.contains("extern \"C-unwind\" fn in_bridge0_answer(p0: i64) {"),
        "{library}"
    );
    assert_eq!(exit_code(&folder.join("demo")), Some(42));
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn hosted_link_refuses_an_export_that_returns_nothing_across_a_panic() {
    // The export returns nothing with a panic allowed across it. rustc
    // reports it without a result, which must still be seen as a mismatch.
    let export = "#[no_mangle]\npub extern \"C-unwind\" fn answer(x: i64) {}\n";
    let program = "extern c fn answer(x: Int) -> Int;\nfn main() -> Int { return answer(1); }\n";
    let error = host_link(
        &[("first", export, "")],
        program,
        "hosted-link-nothing-for-int",
    )
    .expect_err("a function that returns nothing does not match a binding with a result");
    assert!(
        error.contains("export `answer` of dependency `first` does not match its binding"),
        "{error}"
    );
}

/// A package with a local crate that depends on two versions of one package.
fn two_versions(name: &str) -> (PathBuf, crate::package_rust::RustPackage) {
    let folder = temp_path(name);
    let _ = fs::remove_dir_all(&folder);
    for (dir, version, result) in [("old", "0.1.0", 1), ("new", "0.2.0", 2)] {
        fs::create_dir_all(folder.join(dir).join("src")).unwrap();
        fs::write(
            folder.join(dir).join("Cargo.toml"),
            format!("[package]\nname = \"shared\"\nversion = \"{version}\"\nedition = \"2021\"\n"),
        )
        .unwrap();
        fs::write(
            folder.join(dir).join("src/lib.rs"),
            format!("#[no_mangle]\npub extern \"C\" fn shared(x: i64) -> i64 {{ x + {result} }}\n"),
        )
        .unwrap();
    }
    for dir in ["first", "second"] {
        let version = if dir == "first" { "old" } else { "new" };
        fs::create_dir_all(folder.join(dir).join("src")).unwrap();
        fs::write(
            folder.join(dir).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{dir}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies.shared]\npath = \"../{version}\"\n"
            ),
        )
        .unwrap();
        fs::write(folder.join(dir).join("src/lib.rs"), "pub fn anchor() {}\n").unwrap();
    }
    let source = folder.join("main.in");
    fs::write(
        &source,
        "extern c fn shared(x: Int) -> Int;\nfn main() -> Int { return shared(1); }\n",
    )
    .unwrap();
    fs::write(
        folder.join("inauguration.package"),
        "name: sample\nversion: 0.1.0\ndependencies:\n  first:\n    kind: rust\n    version: 0.1.0\n    source: path:./first\n  second:\n    kind: rust\n    version: 0.1.0\n    source: path:./second\n",
    )
    .unwrap();
    let (_, package) = crate::package_rust::RustPackage::resolve(&source).unwrap();
    let package = package.unwrap();
    (folder, package)
}

#[test]
fn hosted_link_refuses_a_symbol_that_two_versions_of_one_package_define() {
    // Neither direct dependency states `shared` at its root. Cargo compiled
    // two versions of the package that define it, and the linker would
    // choose between them.
    let (folder, package) = two_versions("hosted-link-two-versions");
    let mut request = default_request(
        folder.join("main.in"),
        CompileTarget::Native,
        Some("main"),
        None,
    );
    let lock = package.prepare(&mut request).unwrap();
    let report = compile_owned(&request);
    assert!(report.success, "{report:?}");
    let error = package
        .link(&request, &lock, &folder.join("demo"), false, &report)
        .expect_err("a binding cannot choose between two versions of one package");
    // The message carries the identifier of each package as Cargo writes it,
    // which holds the folder and the version of a package of a path.
    assert!(
        error.contains("`shared` is defined by")
            && error.contains("/old#")
            && error.contains("0.1.0")
            && error.contains("/new#")
            && error.contains("0.2.0"),
        "{error}"
    );
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn hosted_link_refuses_a_declaration_that_mismatches_a_packed_wrapper() {
    // The package generates `in_bytes_adder_answer` with two parameters.
    let folder = temp_path("hosted-link-wrapper-arity");
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(folder.join("adder/src")).unwrap();
    fs::write(
        folder.join("adder/Cargo.toml"),
        "[package]\nname = \"adder\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        folder.join("adder/src/lib.rs"),
        "pub fn answer(bytes: &[u8]) -> u32 { if bytes == [0xF7] { 14 } else { 42 } }\n",
    )
    .unwrap();
    fs::write(
        folder.join("inauguration.package"),
        "name: sample\nversion: 0.1.0\ndependencies:\n  adder:\n    kind: rust\n    version: 0.1.0\n    source: path:./adder\n    build:\n      bytes-u32: answer\n",
    )
    .unwrap();
    let source = folder.join("main.in");
    fs::write(
        &source,
        "extern c fn in_bytes_adder_answer(word: Int) -> Int;\nfn main() -> Int { return in_bytes_adder_answer(1); }\n",
    )
    .unwrap();
    let (_, package) = crate::package_rust::RustPackage::resolve(&source).unwrap();
    let package = package.unwrap();
    let mut request = default_request(source, CompileTarget::Native, Some("main"), None);
    let lock = package.prepare(&mut request).unwrap();
    let report = compile_owned(&request);
    assert!(report.success, "{report:?}");
    let error = package
        .link(&request, &lock, &folder.join("demo"), false, &report)
        .expect_err("a wrapper of the package is called with the parameters it has");
    assert!(
        error.contains("binding `in_bytes_adder_answer` does not match the wrapper"),
        "{error}"
    );
    fs::remove_dir_all(folder).unwrap();
}

/// True when rustc has the standard library of the freestanding target, so
/// that a crate can be built for it on this machine. The directory that rustc
/// names already ends in `lib`; it must hold the library of `core`.
///
/// The machine of a developer may lack the target, and a test that needs it
/// then does nothing. A runner of continuous integration installs the target,
/// and the test fails there when it is missing, so that the runner cannot
/// pass a test that did not run.
fn freestanding_target_is_installed() -> bool {
    let output = std::process::Command::new("rustc")
        .args([
            "--target",
            "x86_64-unknown-none",
            "--print",
            "target-libdir",
        ])
        .output();
    let installed = match output {
        Ok(output) if output.status.success() => {
            String::from_utf8(output.stdout).ok().is_some_and(|dir| {
                std::fs::read_dir(dir.trim_end()).is_ok_and(|entries| {
                    entries.flatten().any(|entry| {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        name.starts_with("libcore-") && name.ends_with(".rlib")
                    })
                })
            })
        }
        _ => false,
    };
    if !installed && std::env::var_os("CI").is_some() {
        panic!(
            "rustc has no standard library for x86_64-unknown-none; a runner of continuous \
             integration installs it with `rustup target add x86_64-unknown-none`"
        );
    }
    installed
}

#[test]
fn sci_package_calls_keep_the_calls_of_their_loader() {
    if !freestanding_target_is_installed() {
        return;
    }
    let folder = temp_path("sci-package-loader-calls");
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(folder.join("adder/src")).unwrap();
    fs::write(
        folder.join("adder/Cargo.toml"),
        "[package]\nname = \"adder\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        folder.join("adder/src/lib.rs"),
        "#![no_std]\n#[no_mangle]\npub extern \"C\" fn rust_add(x: i64, y: i64) -> i64 { x + y }\n",
    )
    .unwrap();
    fs::write(
        folder.join("inauguration.package"),
        "name: kernel\nversion: 0.1.0\ndependencies:\n  adder:\n    kind: rust\n    version: 0.1.0\n    source: path:./adder\n",
    )
    .unwrap();
    let source = folder.join("library.inx");
    fs::write(
        &source,
        "extern c fn rust_add(x: Int, y: Int) -> Int;\nextern c fn host_hook(x: Int) -> Int;\nrust { fn add(x: i64, y: i64) -> i64 { rust_add(x, y) } }\nfn lib-entry(x: Int) -> Int { return add(x, host_hook(1)); }\n",
    )
    .unwrap();
    let mut request = default_request(source, CompileTarget::Native, Some("lib-entry"), None);
    request.emit = Some(OwnedEmit::Sci { base: 0x100fc0 });
    request.target_triple = Some("x86_64-unknown-none".to_string());
    let out = folder.join("library.sci");
    request.out = Some(out.clone());
    let report = compile_owned(&request);
    assert!(report.success, "{report:?}");
    let image = fs::read(&out).unwrap();
    let [_, _, _, _, exported, exports, imported, imports] = parse_sci_header(&image);
    // An SCI image exports every function that its program defines, and a
    // function of a Rust region is one of them.
    // The order of the exports is no part of the image's contract.
    let mut names = sci_names(&image, exports, exported);
    names.sort();
    assert_eq!(names, ["add".to_owned(), "lib-entry".to_owned()]);
    // The export of the archive is linked. The call that only the loader
    // can supply stays a call placeholder in the text and is the only
    // import of the image.
    assert_eq!(
        sci_names(&image, imports, imported),
        ["host_hook".to_owned()]
    );
    let site = sci_sites(&image, imports, imported)[0] as usize;
    assert_eq!(image[64 + site], 0xE8);
    assert_eq!(&image[65 + site..69 + site], [0; 4]);
    fs::remove_dir_all(folder).unwrap();
}

/// Compiles `program`, which links the crates `crates`, each with a name and
/// the source of its library, to an SCI image. Returns `None` where rustc has
/// no standard library for the freestanding target.
fn compile_guest(
    name: &str,
    crates: &[(&str, &str)],
    program: &str,
) -> Result<Option<Vec<u8>>, String> {
    if !freestanding_target_is_installed() {
        return Ok(None);
    }
    let folder = temp_path(name);
    let _ = fs::remove_dir_all(&folder);
    let mut manifest = String::from("name: guest\nversion: 0.1.0\ndependencies:\n");
    for (crate_name, source) in crates {
        fs::create_dir_all(folder.join(format!("{crate_name}/src"))).unwrap();
        fs::write(
            folder.join(format!("{crate_name}/Cargo.toml")),
            format!(
                "[package]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"
            ),
        )
        .unwrap();
        fs::write(folder.join(format!("{crate_name}/src/lib.rs")), source).unwrap();
        manifest.push_str(&format!(
            "  {crate_name}:\n    kind: rust\n    version: 0.1.0\n    source: path:./{crate_name}\n"
        ));
    }
    fs::write(folder.join("inauguration.package"), manifest).unwrap();
    let source = folder.join("library.in");
    fs::write(&source, program).unwrap();
    let mut request = default_request(source, CompileTarget::Native, Some("lib-entry"), None);
    request.emit = Some(OwnedEmit::Sci { base: 0x100fc0 });
    request.target_triple = Some("x86_64-unknown-none".to_string());
    let out = folder.join("library.sci");
    request.out = Some(out.clone());
    let report = compile_owned(&request);
    let image = fs::read(&out).ok();
    let _ = fs::remove_dir_all(&folder);
    if !report.success {
        return Err(report.error.or(report.reason).unwrap_or_default());
    }
    // A compile that reports success wrote the image. A test that reads it
    // must not pass because the file is missing.
    let image =
        image.ok_or_else(|| "the compile reported success and wrote no image".to_owned())?;
    Ok(Some(image))
}

#[test]
fn sci_package_imports_what_the_rust_code_of_a_crate_calls() {
    // The crate calls a function that only the loader of the image supplies.
    // The program declares it under its link name and does not call it.
    let guest = "#![no_std]\nextern \"C\" {\n    #[link_name = \"tagged-report\"]\n    fn tagged_report(x: i64) -> i64;\n}\n#[no_mangle]\npub extern \"C\" fn report(x: i64) -> i64 {\n    unsafe { tagged_report(x) }\n}\n";
    let program = "extern c fn tagged-report(x: Int) -> Int;\nextern c fn report(x: Int) -> Int;\nfn lib-entry(x: Int) -> Int { return report(x); }\n";
    let Some(image) = compile_guest("sci-guest-import", &[("guest", guest)], program).unwrap()
    else {
        return;
    };
    let [_, _, _, _, exported, exports, imported, imports] = parse_sci_header(&image);
    assert_eq!(
        sci_names(&image, exports, exported),
        ["lib-entry".to_owned()]
    );
    // The stub that the call of the crate reaches is the only import.
    assert_eq!(
        sci_names(&image, imports, imported),
        ["tagged-report".to_owned()]
    );
    let [site] = sci_sites(&image, imports, imported)[..] else {
        panic!("one import record");
    };
    let site = site as usize;
    // The stub calls the provider of the import. Its displacement is a
    // placeholder that the loader writes, as the displacement of a call that
    // the program makes is.
    assert_eq!(image[64 + site], 0xE8);
    assert_eq!(&image[65 + site..69 + site], [0; 4]);
}

#[test]
fn sci_package_binds_what_the_rust_code_finds_in_another_crate() {
    // A crate calls a function that another crate of the build defines. The
    // linker binds the call to that crate, and the image imports nothing.
    let base = "#![no_std]\n#[no_mangle]\npub extern \"C\" fn base(x: i64) -> i64 { x + 41 }\n";
    let guest = "#![no_std]\nextern \"C\" {\n    fn base(x: i64) -> i64;\n}\n#[no_mangle]\npub extern \"C\" fn report(x: i64) -> i64 {\n    unsafe { base(x) }\n}\n";
    let program =
        "extern c fn report(x: Int) -> Int;\nfn lib-entry(x: Int) -> Int { return report(x); }\n";
    let Some(image) = compile_guest(
        "sci-guest-bound",
        &[("base", base), ("guest", guest)],
        program,
    )
    .unwrap() else {
        return;
    };
    let [_, _, _, _, exported, exports, imported, imports] = parse_sci_header(&image);
    assert_eq!(
        sci_names(&image, exports, exported),
        ["lib-entry".to_owned()]
    );
    assert_eq!(sci_names(&image, imports, imported), Vec::<String>::new());
}

#[test]
fn sci_package_refuses_a_rust_call_to_a_name_the_program_does_not_declare() {
    // Nothing in the build defines the function that the crate calls, and the
    // program does not declare it, so no signature of it can be checked.
    let guest = "#![no_std]\nextern \"C\" {\n    #[link_name = \"tagged-report\"]\n    fn tagged_report(x: i64) -> i64;\n}\n#[no_mangle]\npub extern \"C\" fn report(x: i64) -> i64 {\n    unsafe { tagged_report(x) }\n}\n";
    let program =
        "extern c fn report(x: Int) -> Int;\nfn lib-entry(x: Int) -> Int { return report(x); }\n";
    let error = compile_guest("sci-guest-undeclared", &[("guest", guest)], program)
        .expect_err("a call of a crate to a name that nothing defines needs a declaration");
    assert!(
        error.contains("calls `tagged-report`, which no library of the build defines"),
        "{error}"
    );
}

#[test]
fn sci_package_refuses_a_rust_call_to_a_declaration_of_other_types() {
    // The program declares the function with a parameter that an import
    // cannot pass.
    let guest = "#![no_std]\nextern \"C\" {\n    #[link_name = \"tagged-report\"]\n    fn tagged_report(x: i64) -> i64;\n}\n#[no_mangle]\npub extern \"C\" fn report(x: i64) -> i64 {\n    unsafe { tagged_report(x) }\n}\n";
    let program = "extern c fn tagged-report(x: Float) -> Int;\nextern c fn report(x: Int) -> Int;\nfn lib-entry(x: Int) -> Int { return report(x); }\n";
    let error = compile_guest("sci-guest-float", &[("guest", guest)], program)
        .expect_err("an import must state parameters and a result that can be checked");
    assert!(
        error.contains(
            "binding `tagged-report` is called from Rust code and must take Int parameters"
        ),
        "{error}"
    );
}

#[test]
fn sci_package_binds_a_call_to_the_default_version_of_a_symbol() {
    // A crate defines a symbol under a version that is the default one. The
    // linker binds a call to the name without the version to it.
    let guest = r#"#![no_std]
core::arch::global_asm!(
    ".globl versioned_hook",
    ".symver versioned_hook, hook@@V1",
    "versioned_hook:",
    "mov eax, edi",
    "add eax, 41",
    "ret",
);
"#;
    let program =
        "extern c fn hook(x: Int) -> Int;\nfn lib-entry(x: Int) -> Int { return hook(x); }\n";
    let Some(image) = compile_guest("sci-guest-versioned", &[("guest", guest)], program).unwrap()
    else {
        return;
    };
    let [_, _, _, _, exported, exports, imported, imports] = parse_sci_header(&image);
    assert_eq!(
        sci_names(&image, exports, exported),
        ["lib-entry".to_owned()]
    );
    // The archive defines the function. The image imports nothing.
    assert_eq!(sci_names(&image, imports, imported), Vec::<String>::new());
}

#[test]
fn sci_package_imports_a_rust_call_under_a_mangled_link_name() {
    // A link name that has a demangled form is still the name of its
    // relocation, and that is the name of the import. The program declares
    // the link name.
    let guest = "#![no_std]\nextern \"C\" {\n    #[link_name = \"_Z11tagged_hookl\"]\n    fn tagged_hook(x: i64) -> i64;\n}\n#[no_mangle]\npub extern \"C\" fn report(x: i64) -> i64 {\n    unsafe { tagged_hook(x) }\n}\n";
    let program = "extern c fn _Z11tagged_hookl(x: Int) -> Int;\nextern c fn report(x: Int) -> Int;\nfn lib-entry(x: Int) -> Int { return report(x); }\n";
    let Some(image) = compile_guest("sci-guest-mangled", &[("guest", guest)], program).unwrap()
    else {
        return;
    };
    let [_, _, _, _, exported, exports, imported, imports] = parse_sci_header(&image);
    assert_eq!(
        sci_names(&image, exports, exported),
        ["lib-entry".to_owned()]
    );
    assert_eq!(
        sci_names(&image, imports, imported),
        ["_Z11tagged_hookl".to_owned()]
    );
}

#[test]
fn sci_package_ignores_the_wording_of_the_linker_in_a_path() {
    // A folder of the package carries the wording of the report of the linker
    // in its name. Only the symbol of a diagnostic names an import.
    let guest = "#![no_std]\nextern \"C\" {\n    #[link_name = \"tagged-report\"]\n    fn tagged_report(x: i64) -> i64;\n}\n#[no_mangle]\npub extern \"C\" fn report(x: i64) -> i64 {\n    unsafe { tagged_report(x) }\n}\n";
    let program = "extern c fn tagged-report(x: Int) -> Int;\nextern c fn report(x: Int) -> Int;\nfn lib-entry(x: Int) -> Int { return report(x); }\n";
    let Some(image) = compile_guest(
        "sci-guest-path/undefined reference to `bogus`",
        &[("guest", guest)],
        program,
    )
    .unwrap() else {
        return;
    };
    let [_, _, _, _, exported, exports, imported, imports] = parse_sci_header(&image);
    assert_eq!(
        sci_names(&image, exports, exported),
        ["lib-entry".to_owned()]
    );
    assert_eq!(
        sci_names(&image, imports, imported),
        ["tagged-report".to_owned()]
    );
}

#[test]
fn sci_package_imports_a_rust_call_declared_twice_with_other_counts() {
    // A crate may declare one name under two configurations with different
    // counts, as wasip2 declares `now`. The program declares the count of the
    // declaration that holds, and the import stands although the other
    // declaration counts other arguments.
    let guest = "#![no_std]\nextern \"C\" {\n    #[cfg(all())]\n    #[link_name = \"twice-declared\"]\n    fn once(x: i64) -> i64;\n    #[cfg(any())]\n    #[link_name = \"twice-declared\"]\n    fn twice(x: i64, y: i64) -> i64;\n}\n#[no_mangle]\npub extern \"C\" fn report(x: i64) -> i64 {\n    unsafe { once(x) }\n}\n";
    let program = "extern c fn twice-declared(x: Int) -> Int;\nextern c fn report(x: Int) -> Int;\nfn lib-entry(x: Int) -> Int { return report(x); }\n";
    let Some(image) =
        compile_guest("sci-guest-declared-twice", &[("guest", guest)], program).unwrap()
    else {
        return;
    };
    let [_, _, _, _, exported, exports, imported, imports] = parse_sci_header(&image);
    assert_eq!(
        sci_names(&image, exports, exported),
        ["lib-entry".to_owned()]
    );
    assert_eq!(
        sci_names(&image, imports, imported),
        ["twice-declared".to_owned()]
    );
}

#[test]
fn sci_package_compares_an_import_declared_under_its_own_name() {
    // The declaration of the crate has no link name, so the function is
    // linked under its own name. The program may declare that name when the
    // declaration lies in a module of the crate, and it must count the
    // arguments of the declaration.
    let guest = "#![no_std]\nmod hooks {\n    extern \"C\" {\n        pub fn plain_hook(a: i64, b: i64) -> i64;\n    }\n    pub fn call(a: i64, b: i64) -> i64 {\n        unsafe { plain_hook(a, b) }\n    }\n}\n#[no_mangle]\npub extern \"C\" fn report(x: i64) -> i64 {\n    hooks::call(x, 1)\n}\n";
    let program = |parameters: &str| {
        format!(
            "extern c fn plain_hook({parameters}) -> Int;\nextern c fn report(x: Int) -> Int;\nfn lib-entry(x: Int) -> Int {{ return report(x); }}\n"
        )
    };
    let error = compile_guest(
        "sci-guest-own-name",
        &[("guest", guest)],
        &program("a: Int"),
    )
    .expect_err("the program declares one argument for a function of two");
    assert!(
        error.contains("calls `plain_hook` with 2 arguments and the program declares 1"),
        "{error}"
    );
    let Some(image) = compile_guest(
        "sci-guest-own-name-agreed",
        &[("guest", guest)],
        &program("a: Int, b: Int"),
    )
    .unwrap() else {
        return;
    };
    let [_, _, _, _, exported, exports, imported, imports] = parse_sci_header(&image);
    assert_eq!(
        sci_names(&image, exports, exported),
        ["lib-entry".to_owned()]
    );
    assert_eq!(
        sci_names(&image, imports, imported),
        ["plain_hook".to_owned()]
    );
}

#[test]
fn sci_package_compares_an_import_with_a_link_name_under_cfg_attr() {
    // libc gives most of its link names through `cfg_attr`. The name is read
    // there, and a program that counts other arguments for it is refused.
    let guest = "#![no_std]\nextern \"C\" {\n    #[cfg_attr(all(), link_name = \"conditional-hook\")]\n    fn hook(x: i64) -> i64;\n}\n#[no_mangle]\npub extern \"C\" fn report(x: i64) -> i64 {\n    unsafe { hook(x) }\n}\n";
    let program = |parameters: &str| {
        format!(
            "extern c fn conditional-hook({parameters}) -> Int;\nextern c fn report(x: Int) -> Int;\nfn lib-entry(x: Int) -> Int {{ return report(x); }}\n"
        )
    };
    let error = compile_guest(
        "sci-guest-cfg-attr",
        &[("guest", guest)],
        &program("a: Int, b: Int"),
    )
    .expect_err("the program declares two arguments for a function of one");
    assert!(
        error.contains("calls `conditional-hook` with 1 argument and the program declares 2"),
        "{error}"
    );
    let Some(image) = compile_guest(
        "sci-guest-cfg-attr-agreed",
        &[("guest", guest)],
        &program("a: Int"),
    )
    .unwrap() else {
        return;
    };
    let [_, _, _, _, exported, exports, imported, imports] = parse_sci_header(&image);
    assert_eq!(
        sci_names(&image, exports, exported),
        ["lib-entry".to_owned()]
    );
    assert_eq!(
        sci_names(&image, imports, imported),
        ["conditional-hook".to_owned()]
    );
}

#[test]
fn sci_package_refuses_an_import_whose_declaration_counts_other_arguments() {
    // The crate declares eight arguments. A stub moves the arguments that
    // lie on the stack as the declaration of the program counts them: a
    // program that declares seven would give the provider a register that the
    // stub saves in the place of the eighth argument.
    let guest = "#![no_std]\nextern \"C\" {\n    #[link_name = \"wide-hook\"]\n    fn wide_hook(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64, h: i64) -> i64;\n}\n#[no_mangle]\npub extern \"C\" fn report(x: i64) -> i64 {\n    unsafe { wide_hook(1, 2, 3, 4, 5, 6, 7, x) }\n}\n";
    let program = |parameters: &str| {
        format!(
            "extern c fn wide-hook({parameters}) -> Int;\nextern c fn report(x: Int) -> Int;\nfn lib-entry(x: Int) -> Int {{ return report(x); }}\n"
        )
    };
    let list = |count: usize| {
        (0..count)
            .map(|index| format!("{}: Int", (b'a' + index as u8) as char))
            .collect::<Vec<_>>()
            .join(", ")
    };
    for declared in [7, 9] {
        let error = compile_guest(
            "sci-guest-other-count",
            &[("guest", guest)],
            &program(&list(declared)),
        )
        .expect_err(
            "the stub of an import cannot move arguments that the program does not declare",
        );
        assert!(
            error.contains(&format!(
                "calls `wide-hook` with 8 arguments and the program declares {declared}"
            )),
            "{error}"
        );
    }
    // Declarations that agree give the import its stub.
    let Some(image) =
        compile_guest("sci-guest-eight", &[("guest", guest)], &program(&list(8))).unwrap()
    else {
        return;
    };
    let [_, _, _, _, exported, exports, imported, imports] = parse_sci_header(&image);
    assert_eq!(
        sci_names(&image, exports, exported),
        ["lib-entry".to_owned()]
    );
    assert_eq!(
        sci_names(&image, imports, imported),
        ["wide-hook".to_owned()]
    );
}

#[test]
fn sci_package_imports_a_rust_jump_in_the_place_of_a_call() {
    // A compiler that builds without position independent code ends a
    // function that calls another one with a direct jump to it, of the
    // opcode 0xE9. The Rust compiler of a host jumps through its table of
    // addresses instead, so the guest is written in assembly and the
    // assembler of the toolchain writes the instruction.
    let guest = "#![no_std]\ncore::arch::global_asm!(\n    \".globl report\",\n    \"report:\",\n    \"    jmp tagged_hook\",\n);\n";
    let program = "extern c fn tagged_hook(x: Int) -> Int;\nextern c fn report(x: Int) -> Int;\nfn lib-entry(x: Int) -> Int { return report(x); }\n";
    let Some(image) = compile_guest("sci-guest-direct-jump", &[("guest", guest)], program).unwrap()
    else {
        return;
    };
    let [_, _, _, _, exported, exports, imported, imports] = parse_sci_header(&image);
    assert_eq!(
        sci_names(&image, exports, exported),
        ["lib-entry".to_owned()]
    );
    // The jump of the crate reaches the stub of the import, which returns
    // to the caller of the function that jumped.
    assert_eq!(
        sci_names(&image, imports, imported),
        ["tagged_hook".to_owned()]
    );
}

#[test]
fn sci_package_imports_a_rust_call_under_a_link_name_longer_than_readelf_prints() {
    // A listing of readelf that is not wide cuts a name of more than
    // twenty-two characters to its first seventeen and `[...]`, and the
    // import was looked up under that cut name.
    let guest = "#![no_std]\nextern \"C\" {\n    #[link_name = \"a_long_import_name_over_22_chars\"]\n    fn loader_hook(x: i64) -> i64;\n}\n#[no_mangle]\npub extern \"C\" fn report(x: i64) -> i64 {\n    unsafe { loader_hook(x) }\n}\n";
    let program = "extern c fn a_long_import_name_over_22_chars(x: Int) -> Int;\nextern c fn report(x: Int) -> Int;\nfn lib-entry(x: Int) -> Int { return report(x); }\n";
    let Some(image) = compile_guest("sci-guest-long-name", &[("guest", guest)], program).unwrap()
    else {
        return;
    };
    let [_, _, _, _, exported, exports, imported, imports] = parse_sci_header(&image);
    assert_eq!(
        sci_names(&image, exports, exported),
        ["lib-entry".to_owned()]
    );
    // The import has the whole link name.
    assert_eq!(
        sci_names(&image, imports, imported),
        ["a_long_import_name_over_22_chars".to_owned()]
    );
}

#[test]
fn sci_package_imports_a_rust_call_through_a_low_register() {
    // A compiler may load the address of a function into rax and then call
    // it, or jump to it in the place of a call, with an instruction of two
    // bytes. The Rust compiler of a host calls through its table of
    // addresses, so the guest is written in assembly and the assembler of the
    // toolchain writes the instruction. The call ends with a return, and the
    // jump ends the function.
    for (through, ends) in [("call rax", "\n    \"    ret\","), ("jmp rax", "")] {
        let guest = format!(
            "#![no_std]\ncore::arch::global_asm!(\n    \".globl report\",\n    \"report:\",\n    \"    mov rax, [rip + tagged_hook@GOTPCREL]\",\n    \"    {through}\",{ends}\n);\n"
        );
        let program = "extern c fn tagged_hook(x: Int) -> Int;\nextern c fn report(x: Int) -> Int;\nfn lib-entry(x: Int) -> Int { return report(x); }\n";
        let Some(image) = compile_guest(
            "sci-guest-low-register",
            &[("guest", guest.as_str())],
            program,
        )
        .unwrap() else {
            return;
        };
        let [_, _, _, _, exported, exports, imported, imports] = parse_sci_header(&image);
        assert_eq!(
            sci_names(&image, exports, exported),
            ["lib-entry".to_owned()]
        );
        // The call or the jump of the crate reaches the stub of the import.
        assert_eq!(
            sci_names(&image, imports, imported),
            ["tagged_hook".to_owned()],
            "{through}"
        );
    }
}

#[test]
fn the_stub_of_an_import_with_stack_arguments_keeps_a_frame() {
    // Seven integer arguments place the seventh on the stack. A stub that
    // returns through a call must keep a frame to move that argument to
    // where the provider reads it.
    let guest = "#![no_std]\nextern \"C\" {\n    #[link_name = \"wide-hook\"]\n    fn wide_hook(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64) -> i64;\n}\n#[no_mangle]\npub extern \"C\" fn report(x: i64) -> i64 {\n    unsafe { wide_hook(1, 2, 3, 4, 5, 6, x) }\n}\n";
    let program = "extern c fn wide-hook(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, g: Int) -> Int;\nextern c fn report(x: Int) -> Int;\nfn lib-entry(x: Int) -> Int { return report(x); }\n";
    let Some(image) = compile_guest("sci-guest-wide", &[("guest", guest)], program).unwrap() else {
        return;
    };
    let [_, _, _, _, _, _, imported, imports] = parse_sci_header(&image);
    assert_eq!(
        sci_names(&image, imports, imported),
        ["wide-hook".to_owned()]
    );
    let [site] = sci_sites(&image, imports, imported)[..] else {
        panic!("one import record");
    };
    let site = site as usize;
    assert_eq!(image[64 + site], 0xE8);
    // It copies the stack arguments to the stack pointer that the call
    // leaves, where the provider reads them: `lea r10, [rsp]`.
    let before = &image[64 + site - 64..64 + site];
    assert!(
        before
            .windows(4)
            .any(|bytes| bytes == [0x4C, 0x8D, 0x14, 0x24]),
        "{before:02x?}"
    );
    // The address that is read and the value that is copied are two
    // registers: `mov rbx, [rax]` and `mov [r10], rbx`. The register rbx is
    // saved before the call and restored after it.
    assert!(
        before
            .windows(6)
            .any(|bytes| bytes == [0x48, 0x8B, 0x18, 0x49, 0x89, 0x1A]),
        "{before:02x?}"
    );
    assert!(
        before
            .windows(4)
            .any(|bytes| bytes == [0x48, 0x89, 0x5D, 0xF8]),
        "{before:02x?}"
    );
    // After the call it restores that register, then its frame, and returns.
    assert_eq!(
        &image[69 + site..78 + site],
        [0x48, 0x8B, 0x5D, 0xF8, 0x48, 0x89, 0xEC, 0x5D, 0xC3]
    );
}

#[test]
fn sci_package_ignores_a_dead_reference_to_a_name_the_program_does_not_declare() {
    // A function of the crate that nothing calls reads a name that the
    // program does not declare. The linker discards its section, and the
    // image keeps no reference to the name.
    let guest = "#![no_std]\nextern \"C\" {\n    fn lost_hook(x: i64) -> i64;\n    #[link_name = \"tagged-report\"]\n    fn tagged_report(x: i64) -> i64;\n}\n#[no_mangle]\npub extern \"C\" fn unused() -> i64 {\n    unsafe { lost_hook(1) }\n}\n#[no_mangle]\npub extern \"C\" fn report(x: i64) -> i64 {\n    unsafe { tagged_report(x) }\n}\n";
    let program = "extern c fn tagged-report(x: Int) -> Int;\nextern c fn report(x: Int) -> Int;\nfn lib-entry(x: Int) -> Int { return report(x); }\n";
    let Some(image) = compile_guest("sci-guest-dead", &[("guest", guest)], program).unwrap() else {
        return;
    };
    let [_, _, _, _, exported, exports, imported, imports] = parse_sci_header(&image);
    assert_eq!(
        sci_names(&image, exports, exported),
        ["lib-entry".to_owned()]
    );
    assert_eq!(
        sci_names(&image, imports, imported),
        ["tagged-report".to_owned()]
    );
}

#[test]
fn sci_package_refuses_a_rust_reference_to_data_declared_as_a_function() {
    // A function of the crate reads a cell of data, and the program declares
    // that name as a function. A stub would answer as code where data is read.
    let guest = "#![no_std]\nextern \"C\" {\n    #[link_name = \"host-value\"]\n    static host_value: i64;\n}\n#[no_mangle]\npub extern \"C\" fn report(x: i64) -> i64 {\n    unsafe { x + host_value }\n}\n";
    let program = "extern c fn host-value() -> Int;\nextern c fn report(x: Int) -> Int;\nfn lib-entry(x: Int) -> Int { return report(x); }\n";
    let error = compile_guest("sci-guest-data", &[("guest", guest)], program)
        .expect_err("a cell of data is no function to import");
    assert!(
        error.contains("refers to `host-value` with a relocation that is no call"),
        "{error}"
    );
}

/// The eight fields of eight bytes at the start of an SCI v2 image: its magic,
/// its version, its entry, its size, the number of its exports, the place of
/// its table of exports, the number of its imports and the place of its table
/// of imports.
fn parse_sci_header(image: &[u8]) -> [u64; 8] {
    let field = |at: usize| {
        u64::from_le_bytes(
            image[at..at + 8]
                .try_into()
                .expect("a field of the SCI header"),
        )
    };
    assert_eq!(field(0), 0x5343490000000002, "the magic of an SCI v2 image");
    [
        field(0),
        field(8),
        field(16),
        field(24),
        field(32),
        field(40),
        field(48),
        field(56),
    ]
}

/// The places of the calls of the records of a table of imports.
fn sci_sites(image: &[u8], table: u64, count: u64) -> Vec<u64> {
    (0..count as usize)
        .map(|index| {
            let at = table as usize + 16 * index;
            u64::from_le_bytes(image[at + 8..at + 16].try_into().unwrap())
        })
        .collect()
}

fn sci_names(image: &[u8], table: u64, count: u64) -> Vec<String> {
    (0..count as usize)
        .map(|index| {
            let at = table as usize + 16 * index;
            let name = u64::from_le_bytes(image[at..at + 8].try_into().unwrap()) as usize;
            let end = name + image[name..].iter().position(|byte| *byte == 0).unwrap();
            String::from_utf8_lossy(&image[name..end]).into_owned()
        })
        .collect()
}
