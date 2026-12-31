//! Extension-gated mixed `.in` source with explicit, scalar Rust regions.

use crate::core_ir::{Decl, Typ, UnifiedModule};
use crate::in_lang_parse::util::{is_ident_continue, is_ident_start};
use std::collections::HashSet;
use std::path::Path;
use syn::ext::IdentExt;
use syn::visit::Visit;
use syn::visit_mut::VisitMut;

// Rust's `r#name` and `name` refer to the same binding. Validate and lower
// the same tree so a raw spelling cannot change name resolution at the boundary.
struct RustNames;

impl VisitMut for RustNames {
    fn visit_ident_mut(&mut self, ident: &mut syn::Ident) {
        *ident = ident.unraw();
    }
}

pub(crate) fn is_inx(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("inx"))
}

pub fn parse_inx_file(path: &Path) -> Result<UnifiedModule, String> {
    parse_file(path, true)
}

pub(crate) fn parse_file(path: &Path, require_main: bool) -> Result<UnifiedModule, String> {
    if !is_inx(path) {
        return Err(".inx: mixed syntax requires the .inx extension".into());
    }
    let source = match std::fs::read_to_string(path) {
        Ok(source) => source,
        Err(error) => {
            let mut complaint = String::from("read ");
            complaint.push_str(&path.to_string_lossy());
            complaint.push_str(": ");
            complaint.push_str(&error.to_string());
            return Err(complaint);
        }
    };
    let parts = parse_regions(path, &source)?;
    crate::in_lang_parse::module::parse_in_with_foreign(
        path,
        &parts.in_source,
        parts.foreign,
        require_main,
    )
}

pub(crate) struct MixedSource<'a> {
    pub in_source: String,
    pub foreign: Vec<Decl>,
    pub regions: Vec<&'a str>,
}

pub(crate) fn parse_regions<'a>(path: &Path, source: &'a str) -> Result<MixedSource<'a>, String> {
    let (in_source, rust_source, regions) = split_regions(source)?;
    let foreign = if regions.is_empty() {
        Vec::new()
    } else {
        let mut file =
            syn::parse_file(&rust_source).map_err(|error| format!(".inx Rust syntax: {error}"))?;
        RustNames.visit_file_mut(&mut file);
        let surface = crate::in_lang_parse::parse_in_surface_info(&in_source)?;
        let mut functions = HashSet::new();
        let bindings = surface
            .externs
            .into_iter()
            .filter(|b| b.language == "c")
            .chain(crate::package_extern::package_bindings(
                path,
                &surface.semantic_imports,
            ))
            .filter(|b| {
                matches!(b.ret, Some(Typ::Int | Typ::Bool))
                    && b.params
                        .iter()
                        .all(|(_, typ)| matches!(typ, Typ::Int | Typ::Bool))
                    && !crate::core_ir_verifier::is_intrinsic(&b.name)
                    && !matches!(b.name.as_str(), "alloc" | "malloc" | "calloc" | "realloc")
                    && functions.insert(b.name.clone())
            })
            .map(|b| crate::in_lang_parse::surface::binding_decl(&b))
            .collect::<Vec<_>>();
        validate_rust(&file, functions)?;
        let mut artifact = super::rust_front::lower_rust_file(
            file,
            "inx",
            path.parent().unwrap_or(Path::new(".")),
            true,
        )
        .map_err(|error| format!(".inx Rust: {error}"))?;
        if artifact.boundary.is_some() || !artifact.unary_methods.is_empty() {
            return Err(".inx: Rust metadata-dependent declarations are unsupported".into());
        }
        // Resolve Rust's scalar proofs before crossing into `.in` inference, not by erasing them.
        // The .in parser owns these declarations. Borrow their signatures only for Rust checking.
        let rust_count = artifact.semantic.decls.len();
        artifact.semantic.decls.extend(bindings);
        let mut module = crate::typecheck::normalize_module(
            crate::parser_registry::ParserId::Rust,
            &artifact.semantic,
        );
        crate::typecheck::typecheck_module(&module, crate::typecheck::ModuleKind::Library)
            .and_then(|()| crate::core_ir_verifier::check_execution_contracts(&module))
            .map_err(|error| format!(".inx Rust: {error}"))?;
        module.decls.truncate(rust_count);
        module.decls
    };
    Ok(MixedSource {
        in_source,
        foreign,
        regions,
    })
}

fn blank(bytes: &[u8]) -> Vec<u8> {
    bytes
        .iter()
        .map(|byte| {
            if matches!(byte, b'\r' | b'\n') {
                *byte
            } else {
                b' '
            }
        })
        .collect()
}

fn error_at(source: &str, offset: usize, message: &str) -> String {
    let line = source.as_bytes()[..offset]
        .iter()
        .filter(|byte| **byte == b'\n')
        .count()
        + 1;
    format!(".inx at line {line}: {message}")
}

// This only finds lexical boundaries. Rust syntax and meaning belong to syn/rust_front.
fn skip_literal_or_comment(source: &str, at: usize) -> Result<Option<usize>, String> {
    let bytes = source.as_bytes();
    let rest = &bytes[at..];
    if rest.starts_with(b"//") {
        return Ok(Some(
            bytes[at..]
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(bytes.len(), |end| at + end),
        ));
    }
    if rest.starts_with(b"/*") {
        let mut depth = 1;
        let mut cursor = at + 2;
        while cursor < bytes.len() {
            if bytes[cursor..].starts_with(b"/*") {
                depth += 1;
                cursor += 2;
            } else if bytes[cursor..].starts_with(b"*/") {
                depth -= 1;
                cursor += 2;
                if depth == 0 {
                    return Ok(Some(cursor));
                }
            } else {
                cursor += 1;
            }
        }
        return Err(error_at(source, at, "unterminated block comment"));
    }
    if bytes[at] == b'r' {
        let mut quote = at + 1;
        while bytes.get(quote) == Some(&b'#') {
            quote += 1;
        }
        if bytes.get(quote) == Some(&b'"') {
            let hashes = quote - at - 1;
            let mut cursor = quote + 1;
            while cursor < bytes.len() {
                if bytes[cursor] == b'"'
                    && bytes.get(cursor + 1..cursor + 1 + hashes) == Some(&bytes[at + 1..quote])
                {
                    return Ok(Some(cursor + 1 + hashes));
                }
                cursor += 1;
            }
            return Err(error_at(source, at, "unterminated raw string"));
        }
    }
    let quote = bytes[at];
    if quote == b'"' || quote == b'\'' {
        let mut cursor = at + 1;
        while cursor < bytes.len() {
            if bytes[cursor] == quote {
                return Ok(Some(cursor + 1));
            }
            // A lifetime is not a character literal. syn will reject it on this surface.
            if quote == b'\'' && bytes[cursor] == b'\n' {
                return Ok(None);
            }
            cursor += if bytes[cursor] == b'\\' { 2 } else { 1 };
        }
        if quote == b'"' {
            return Err(error_at(source, at, "unterminated string"));
        }
    }
    Ok(None)
}

fn split_regions(source: &str) -> Result<(String, String, Vec<&str>), String> {
    let bytes = source.as_bytes();
    let mut in_source = bytes.to_vec();
    let mut rust_source = blank(bytes);
    let mut delimiters = Vec::new();
    let mut regions = Vec::new();
    let mut at_item_start = true;
    let mut cursor = 0;
    while cursor < bytes.len() {
        // Lexical boundaries are ASCII; leave UTF-8 content untouched between them.
        if !source.is_char_boundary(cursor) {
            cursor += 1;
            continue;
        }
        if let Some(end) = skip_literal_or_comment(source, cursor)? {
            cursor = end;
            continue;
        }
        if is_ident_start(char::from(bytes[cursor])) {
            let start = cursor;
            while cursor < bytes.len() && is_ident_continue(char::from(bytes[cursor])) {
                cursor += 1;
            }
            // Only a standalone item can introduce a region. In `if rust {`,
            // the brace belongs to the `.in` statement, not its operand.
            let region_keyword = at_item_start && &source[start..cursor] == "rust";
            at_item_start = false;
            if !region_keyword {
                continue;
            }
            let mut open = cursor;
            loop {
                while bytes.get(open).is_some_and(u8::is_ascii_whitespace) {
                    open += 1;
                }
                if open < bytes.len()
                    && (bytes[open..].starts_with(b"//") || bytes[open..].starts_with(b"/*"))
                    && let Some(end) = skip_literal_or_comment(source, open)?
                {
                    open = end;
                    continue;
                }
                break;
            }
            if bytes.get(open) != Some(&b'{') {
                continue;
            }
            let line_start = source[..start].rfind('\n').map_or(0, |at| at + 1);
            if !delimiters.is_empty() || start != line_start {
                return Err(error_at(
                    source,
                    start,
                    "rust regions must start at column 1 at top level",
                ));
            }
            let mut depth = 1;
            let mut end = open + 1;
            while end < bytes.len() && depth != 0 {
                if !source.is_char_boundary(end) {
                    end += 1;
                    continue;
                }
                if let Some(next) = skip_literal_or_comment(source, end)? {
                    end = next;
                    continue;
                }
                match bytes[end] {
                    b'{' => depth += 1,
                    b'}' => depth -= 1,
                    _ => {}
                }
                end += 1;
            }
            if depth != 0 {
                return Err(error_at(source, start, "unterminated rust region"));
            }
            // A region must be complete on its own; concatenation must not repair broken syntax.
            syn::parse_file(&source[open + 1..end - 1])
                .map_err(|error| error_at(source, start, &format!("Rust syntax: {error}")))?;
            rust_source[open + 1..end - 1].copy_from_slice(&bytes[open + 1..end - 1]);
            in_source[start..end].copy_from_slice(&blank(&bytes[start..end]));
            regions.push(&source[start..end]);
            at_item_start = true;
            cursor = end;
            continue;
        }
        at_item_start = matches!(bytes[cursor], b'\n' | b';' | b'{' | b'}')
            || (at_item_start && bytes[cursor].is_ascii_whitespace());
        match bytes[cursor] {
            b'{' | b'(' | b'[' => delimiters.push(bytes[cursor]),
            b'}' | b')' | b']' => {
                let expected = match bytes[cursor] {
                    b'}' => b'{',
                    b')' => b'(',
                    _ => b'[',
                };
                if delimiters.pop() != Some(expected) {
                    return Err(error_at(source, cursor, "mismatched delimiter"));
                }
            }
            _ => {}
        }
        cursor += 1;
    }
    if !delimiters.is_empty() {
        return Err(".inx: incomplete .in declaration".into());
    }
    Ok((
        String::from_utf8(in_source).map_err(|error| error.to_string())?,
        String::from_utf8(rust_source).map_err(|error| error.to_string())?,
        regions,
    ))
}

fn plain_path(path: &syn::Path) -> Option<String> {
    (path.leading_colon.is_none()
        && path.segments.len() == 1
        && matches!(path.segments[0].arguments, syn::PathArguments::None))
    .then(|| path.segments[0].ident.to_string())
}

fn scalar_type(typ: &syn::Type) -> bool {
    matches!(typ, syn::Type::Path(path) if path.qself.is_none()
        && plain_path(&path.path).is_some_and(|name| matches!(name.as_str(), "i64" | "bool")))
}

fn validate_rust(file: &syn::File, mut functions: HashSet<String>) -> Result<(), String> {
    if !file.attrs.is_empty() || file.items.is_empty() {
        return Err(".inx: Rust regions require plain scalar functions".into());
    }
    for item in &file.items {
        let syn::Item::Fn(function) = item else {
            return Err(".inx: unsupported Rust declaration; expected a scalar function".into());
        };
        let sig = &function.sig;
        let name = sig.ident.to_string();
        if name == "main" {
            return Err(".inx: main must be declared in .in, outside Rust regions".into());
        }
        if !functions.insert(name) {
            return Err(".inx: duplicate Rust function".into());
        }
        if !function.attrs.is_empty()
            || !matches!(
                function.vis,
                syn::Visibility::Inherited | syn::Visibility::Public(_)
            )
            || sig.constness.is_some()
            || sig.asyncness.is_some()
            || sig.unsafety.is_some()
            || sig.abi.is_some()
            || sig.variadic.is_some()
            || !sig.generics.params.is_empty()
            || sig.generics.where_clause.is_some()
            || !matches!(&sig.output, syn::ReturnType::Type(_, typ) if scalar_type(typ))
        {
            return Err(".inx: unsupported Rust signature; use plain i64/bool functions".into());
        }
    }
    for item in &file.items {
        let syn::Item::Fn(function) = item else {
            continue;
        };
        let mut parameters = HashSet::new();
        for input in &function.sig.inputs {
            let syn::FnArg::Typed(input) = input else {
                return Err(".inx: unsupported Rust receiver".into());
            };
            let syn::Pat::Ident(pattern) = input.pat.as_ref() else {
                return Err(".inx: unsupported Rust parameter pattern".into());
            };
            if !input.attrs.is_empty()
                || !pattern.attrs.is_empty()
                || pattern.by_ref.is_some()
                || pattern.mutability.is_some()
                || pattern.subpat.is_some()
                || !scalar_type(&input.ty)
                || !parameters.insert(pattern.ident.to_string())
            {
                return Err(
                    ".inx: unsupported Rust parameter; use unique immutable i64/bool names".into(),
                );
            }
        }
        let mut gate = ScalarBody {
            functions: &functions,
            locals: parameters,
            allow_return: true,
            error: None,
        };
        gate.visit_block(&function.block);
        if let Some(error) = gate.error {
            return Err(format!(
                ".inx: unsupported Rust body in `{}`: {error}",
                function.sig.ident
            ));
        }
    }
    Ok(())
}

struct ScalarBody<'a> {
    functions: &'a HashSet<String>,
    locals: HashSet<String>,
    allow_return: bool,
    error: Option<&'static str>,
}

impl<'ast> ScalarBody<'_> {
    fn fail(&mut self, message: &'static str) {
        if self.error.is_none() {
            self.error = Some(message);
        }
    }

    fn check_value_expr(&mut self, expression: &'ast syn::Expr) {
        let previous = self.allow_return;
        self.allow_return = false;
        self.visit_expr(expression);
        self.allow_return = previous;
    }

    fn check_local(&mut self, local: &'ast syn::Local) {
        if !local.attrs.is_empty() {
            self.fail("attributes require metadata");
            return;
        }
        let Some(init) = &local.init else {
            self.fail("local bindings require an immutable i64/bool initializer");
            return;
        };
        if init.diverge.is_some() {
            self.fail("let-else bindings are unsupported");
            return;
        }
        let (pattern, annotated) = match &local.pat {
            syn::Pat::Ident(pattern) => (pattern, None),
            syn::Pat::Type(typed) => {
                if !typed.attrs.is_empty() {
                    self.fail("attributes require metadata");
                    return;
                }
                let syn::Pat::Ident(pattern) = typed.pat.as_ref() else {
                    self.fail("local bindings require immutable i64/bool names");
                    return;
                };
                (pattern, Some(typed.ty.as_ref()))
            }
            _ => {
                self.fail("local bindings require immutable i64/bool names");
                return;
            }
        };
        if !pattern.attrs.is_empty() {
            self.fail("attributes require metadata");
            return;
        }
        if pattern.by_ref.is_some()
            || pattern.mutability.is_some()
            || pattern.subpat.is_some()
            || annotated.is_some_and(|typ| !scalar_type(typ))
        {
            self.fail("local bindings require immutable i64/bool names");
            return;
        }
        // The initializer sees the outer scope; the binding enters scope only afterward.
        self.check_value_expr(&init.expr);
        if self.error.is_none() {
            self.locals.insert(pattern.ident.to_string());
        }
    }

    fn check_stmt(&mut self, statement: &'ast syn::Stmt) {
        if self.error.is_some() {
            return;
        }
        match statement {
            syn::Stmt::Local(local) => self.check_local(local),
            syn::Stmt::Expr(syn::Expr::Return(value), _) => {
                if !self.allow_return {
                    self.fail("return is not allowed in scalar value expressions");
                    return;
                }
                if !value.attrs.is_empty() {
                    self.fail("attributes require metadata");
                    return;
                }
                let Some(expr) = &value.expr else {
                    self.fail("expected i64/bool expressions or direct calls to region functions");
                    return;
                };
                self.check_value_expr(expr);
            }
            syn::Stmt::Expr(syn::Expr::Block(block), _) => {
                if !block.attrs.is_empty() {
                    self.fail("attributes require metadata");
                    return;
                }
                if block.label.is_some() {
                    self.fail("expected i64/bool expressions or direct calls to region functions");
                    return;
                }
                self.visit_block(&block.block);
            }
            syn::Stmt::Expr(expression, _) => self.check_value_expr(expression),
            _ => self.fail("only immutable scalar lets, expressions, and returns are supported"),
        }
    }
}

impl<'ast> Visit<'ast> for ScalarBody<'_> {
    fn visit_attribute(&mut self, _: &'ast syn::Attribute) {
        self.fail("attributes require metadata");
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        if self.error.is_some() {
            return;
        }
        let valid_tail = match block.stmts.last() {
            Some(syn::Stmt::Expr(syn::Expr::Return(_), _)) => self.allow_return,
            Some(syn::Stmt::Expr(_, None)) => true,
            _ => false,
        };
        if !valid_tail {
            self.fail("scalar blocks require a tail value or explicit return");
            return;
        }
        let outer = self.locals.clone();
        for statement in &block.stmts {
            self.check_stmt(statement);
            if self.error.is_some() {
                break;
            }
        }
        self.locals = outer;
    }

    fn visit_stmt(&mut self, statement: &'ast syn::Stmt) {
        self.check_stmt(statement);
    }

    fn visit_expr(&mut self, expression: &'ast syn::Expr) {
        if self.error.is_some() {
            return;
        }
        let supported = match expression {
            syn::Expr::Lit(literal) => match &literal.lit {
                syn::Lit::Bool(_) => true,
                syn::Lit::Int(value) => {
                    matches!(value.suffix(), "" | "i64") && value.base10_parse::<i64>().is_ok()
                }
                _ => false,
            },
            syn::Expr::Path(path) => {
                path.qself.is_none()
                    && plain_path(&path.path).is_some_and(|name| self.locals.contains(&name))
            }
            syn::Expr::Binary(binary) => matches!(
                binary.op,
                syn::BinOp::Add(_)
                    | syn::BinOp::Sub(_)
                    | syn::BinOp::Mul(_)
                    | syn::BinOp::Eq(_)
                    | syn::BinOp::Ne(_)
                    | syn::BinOp::Lt(_)
                    | syn::BinOp::Le(_)
                    | syn::BinOp::Gt(_)
                    | syn::BinOp::Ge(_)
                    | syn::BinOp::And(_)
                    | syn::BinOp::Or(_)
            ),
            syn::Expr::Unary(unary) => matches!(unary.op, syn::UnOp::Neg(_) | syn::UnOp::Not(_)),
            syn::Expr::Block(block) => block.label.is_none(),
            syn::Expr::Paren(_) | syn::Expr::Group(_) => true,
            syn::Expr::Call(call) => {
                if let syn::Expr::Path(path) = call.func.as_ref()
                    && path.attrs.is_empty()
                    && path.qself.is_none()
                    && let Some(name) = plain_path(&path.path)
                    && self.functions.contains(&name)
                    && !self.locals.contains(&name)
                {
                    for attr in &call.attrs {
                        self.visit_attribute(attr);
                    }
                    for argument in &call.args {
                        self.check_value_expr(argument);
                    }
                    return;
                }
                false
            }
            _ => false,
        };
        if supported {
            syn::visit::visit_expr(self, expression);
        } else {
            self.fail("expected i64/bool expressions or direct calls to region functions or scalar bindings");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_literals_and_comments_are_byte_exact_outside_regions() {
        let ordinary = "// rust { not a region }\r\nfn main() -> Int:\r\n  let text = \"é \\\" {\r\nrust { still a literal }\r\n}\"\r\n  return 0\r\n";
        let region = "rust { fn answer()->i64 { 42 /* } /* { */ */ } }\r\n";
        let source = format!("{region}{ordinary}");
        let (in_source, rust_source, regions) = split_regions(&source).unwrap();
        assert_eq!(&in_source[region.len()..], ordinary);
        assert_eq!(regions, [region.trim_end()]);
        assert_eq!(source.len(), in_source.len());
        assert_eq!(source.len(), rust_source.len());
        assert!(rust_source.contains("42 /* } /* { */ */"));
    }

    #[test]
    fn in_conditions_keep_rust_identifiers_alongside_a_region() {
        let ordinary = "fn main() -> Int {
  let rust = true;
  let use-rust = rust;
  if rust {
    if use-rust { return answer(); }
  }
  return 0;
}
";
        let region = "rust { fn answer() -> i64 { 42 } }";
        let source = format!("{ordinary}{region}");
        let (in_source, _, regions) = split_regions(&source).unwrap();
        assert_eq!(&in_source[..ordinary.len()], ordinary);
        assert_eq!(regions, [region]);
    }

    #[test]
    fn standalone_rust_regions_still_require_column_one_at_top_level() {
        for source in [
            "  rust { fn answer() -> i64 { 42 } }",
            "fn main() -> Int {\nrust { fn answer() -> i64 { 42 } }\nreturn 0; }",
            "fn main() -> Int { let x = 0; rust { fn answer() -> i64 { 42 } } return x; }",
        ] {
            assert!(
                split_regions(source).unwrap_err().contains("top level"),
                "{source}"
            );
        }
    }

    #[test]
    fn rust_raw_strings_and_characters_cannot_close_the_region() {
        let region = "rust { fn text()->i64 { r###\"é } \\\" rust {\"###; '}'; 42 } }";
        let source = format!("{region}\nfn main()->Int{{return 0}}");
        let (in_source, rust_source, regions) = split_regions(&source).unwrap();
        assert_eq!(regions, [region]);
        assert!(in_source.ends_with("\nfn main()->Int{return 0}"));
        assert_eq!(
            &rust_source[6..region.len() - 1],
            &region[6..region.len() - 1]
        );
    }

    #[test]
    fn partial_regions_are_not_joined_into_a_valid_function() {
        let source =
            "rust { fn answer() }\nrust { -> i64 { 42 } }\nfn main()->Int{return answer()}";
        assert!(split_regions(source).unwrap_err().contains("Rust syntax"));
    }

    #[test]
    fn rust_calls_a_scalar_c_binding_from_the_same_file() {
        let source = "extern c fn in_buffer_adler2_adler32_slice(address: Int, capacity: Int, count: Int) -> Int;
rust {
    fn checksum(p: i64) -> i64 { in_buffer_adler2_adler32_slice(p, 24, 24) }
}
fn lib-entry(p: Int) -> Int { return checksum(p) }";
        let parts = parse_regions(Path::new("reference.inx"), source).unwrap();
        assert_eq!(parts.foreign.len(), 1);
    }

    #[test]
    fn scalar_bindings_preserve_types_and_call_restrictions() {
        let path = Path::new("test.inx");
        let valid =
            "extern c fn check(p: Int) -> Bool;\nrust { fn ok(p: i64) -> bool { check(p) } }";
        parse_regions(path, valid).unwrap();
        for bad in [
            valid.replace("Int", "String"),
            valid.replace("Int", "Bool"),
            valid.replace("Bool", "Int"),
            valid.replace("check(p)", "check()"),
            valid.replace("check(p)", "let check = p; check(p)"),
            valid.replace("check(p)", "other::check(p)"),
            valid.replace("extern c", "extern rust"),
            valid.replace("check", "alloc"),
            valid.replace("check", "load64"),
        ] {
            assert!(parse_regions(path, &bad).is_err(), "accepted {bad}");
        }
    }

    fn validate_source(rust_source: &str) -> Result<(), String> {
        let mut file = syn::parse_file(rust_source).map_err(|error| error.to_string())?;
        RustNames.visit_file_mut(&mut file);
        validate_rust(&file, HashSet::new())
    }

    #[test]
    fn immutable_scalar_local_lets_pass_validation_with_lexical_scopes() {
        for source in [
            "fn value() -> i64 { let x = 1; x }",
            "fn value(seed: i64) -> i64 { let a: i64 = seed + 1; let b = a * 2; return b; }",
            "fn check(flag: bool) -> bool { let ok: bool = !(!flag); let copy = ok && true; copy }",
            "fn shadow(x: i64) -> i64 { let x = x + 1; let b = { let x = x * 2; x + 3 }; x + b }",
            "fn raw_names(r#x: i64) -> i64 { let r#y: i64 = x + 1; let y = r#y * 2; r#y }",
            "fn inc(x: i64) -> i64 { x + 1 } fn use_shadow() -> i64 { let r#inc = r#inc(41); inc }",
            "fn inc(x: i64) -> i64 { x + 1 } fn scoped_shadow() -> i64 { let a = { let inc = 41; inc }; inc(a) }",
            "fn early_return(x: i64) -> i64 { let y = x * 2; { let z = y + 2; return z; } }",
            "fn return_block(x: i64) -> i64 { return { let y: i64 = x * 2; y }; }",
        ] {
            validate_source(source).unwrap_or_else(|error| panic!("{source}: {error}"));
        }
    }

    #[test]
    fn invalid_local_let_forms_scopes_and_initializers_are_refused() {
        for (source, expected) in [
            (
                "fn bad() -> i64 { let mut x = 1; x }",
                "local bindings require immutable i64/bool names",
            ),
            (
                "fn bad() -> i64 { let x: i64; 0 }",
                "local bindings require an immutable i64/bool initializer",
            ),
            (
                "fn bad() -> i64 { let x; 0 }",
                "local bindings require an immutable i64/bool initializer",
            ),
            (
                "fn bad() -> i64 { let x = 1 else { return 0; }; x }",
                "let-else bindings are unsupported",
            ),
            (
                "fn bad() -> i64 { let (x, y) = (1, 2); x }",
                "local bindings require immutable i64/bool names",
            ),
            (
                "fn bad() -> i64 { let (x) = 1; x }",
                "local bindings require immutable i64/bool names",
            ),
            (
                "fn bad() -> i64 { let _ = 1; 42 }",
                "local bindings require immutable i64/bool names",
            ),
            (
                "fn bad() -> i64 { let ref x = 1; 42 }",
                "local bindings require immutable i64/bool names",
            ),
            (
                "fn bad() -> i64 { let x @ y = 1; x }",
                "local bindings require immutable i64/bool names",
            ),
            (
                "fn bad() -> i64 { let x: i32 = 1; 0 }",
                "local bindings require immutable i64/bool names",
            ),
            (
                "fn bad() -> i64 { let x: &i64 = &1; 0 }",
                "local bindings require immutable i64/bool names",
            ),
            (
                "fn bad() -> i64 { let x: _ = 1; x }",
                "local bindings require immutable i64/bool names",
            ),
            (
                "fn bad() -> i64 { let x: std::primitive::i64 = 1; x }",
                "local bindings require immutable i64/bool names",
            ),
            (
                "fn bad() -> i64 { #[allow(unused)] let x = 1; x }",
                "attributes require metadata",
            ),
            (
                "fn bad() -> i64 { let x = #[allow(unused)] 1; x }",
                "attributes require metadata",
            ),
            (
                "fn bad() -> i64 { let x = 1; }",
                "scalar blocks require a tail value or explicit return",
            ),
            (
                "fn bad() -> i64 { let x = 1; x = 2; x }",
                "expected i64/bool expressions or direct calls to region functions",
            ),
            (
                "fn bad() -> i64 { let x = 1; x += 2; x }",
                "expected i64/bool expressions or direct calls to region functions",
            ),
            (
                "fn bad() -> i64 { let x = x; x }",
                "expected i64/bool expressions or direct calls to region functions",
            ),
            (
                "fn bad() -> i64 { let r#x = x; x }",
                "expected i64/bool expressions or direct calls to region functions",
            ),
            (
                "fn bad() -> i64 { let a = b; let b = 1; a }",
                "expected i64/bool expressions or direct calls to region functions",
            ),
            (
                "fn bad() -> i64 { let a = { let inner = 20; inner }; inner }",
                "expected i64/bool expressions or direct calls to region functions",
            ),
            (
                "fn bad() -> i64 { { let inner = 20; inner }; inner }",
                "expected i64/bool expressions or direct calls to region functions",
            ),
            (
                "fn bad() -> i64 { let a = { let inner = 20; inner } + { inner }; a }",
                "expected i64/bool expressions or direct calls to region functions",
            ),
            (
                "fn a() -> i64 { let secret = 1; secret } fn b() -> i64 { secret }",
                "expected i64/bool expressions or direct calls to region functions",
            ),
            (
                "fn inc(x: i64) -> i64 { x + 1 } fn bad() -> i64 { let inc = 41; inc(1) }",
                "expected i64/bool expressions or direct calls to region functions",
            ),
            (
                "fn inc(x: i64) -> i64 { x + 1 } fn bad() -> i64 { let r#inc = 41; inc(1) }",
                "expected i64/bool expressions or direct calls to region functions",
            ),
            (
                "fn inc(x: i64) -> i64 { x + 1 } fn bad() -> i64 { let f = inc; 42 }",
                "expected i64/bool expressions or direct calls to region functions",
            ),
            (
                "fn bad() -> i64 { let x = return 42; 0 }",
                "expected i64/bool expressions or direct calls to region functions",
            ),
            (
                "fn bad() -> i64 { let x = (return 42); 0 }",
                "expected i64/bool expressions or direct calls to region functions",
            ),
            (
                "fn bad() -> i64 { let x = { return 42; }; x }",
                "scalar blocks require a tail value or explicit return",
            ),
            (
                "fn bad() -> i64 { let x = { return 42; 0 }; x }",
                "return is not allowed in scalar value expressions",
            ),
            (
                "fn bad() -> i64 { let unused = 1u8 as i64; 42 }",
                "expected i64/bool expressions or direct calls to region functions",
            ),
            (
                "fn bad() -> i64 { let unused = unimplemented!(); 42 }",
                "expected i64/bool expressions or direct calls to region functions",
            ),
            (
                "fn bad() -> i64 { let unused = \"hi\"; 42 }",
                "expected i64/bool expressions or direct calls to region functions",
            ),
            (
                "fn bad() -> i64 { let unused = &42; 42 }",
                "expected i64/bool expressions or direct calls to region functions",
            ),
            (
                "fn bad() -> i64 { let x = missing; x }",
                "expected i64/bool expressions or direct calls to region functions",
            ),
        ] {
            let error = validate_source(source).expect_err(source);
            assert!(
                error.contains(expected),
                "expected `{expected}` for `{source}`, got `{error}`"
            );
        }
    }
}
