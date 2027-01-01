use super::util::{is_ident_name, trim};
use crate::core_ir::Typ;

pub(crate) fn parse_in_type(s: &str) -> Typ {
    let s = trim(s);
    if s.eq_ignore_ascii_case("void") || s == "()" {
        return Typ::Void;
    }
    if s.starts_with('[') && s.ends_with(']') {
        return Typ::Array(Box::new(parse_in_type(&s[1..s.len() - 1])));
    }
    if let Some(item) = s.strip_prefix("Vec<").and_then(|s| s.strip_suffix('>')) {
        return Typ::Vector(Box::new(parse_in_type(item)));
    }
    match s {
        "Int" => Typ::Int,
        "Float" => Typ::Float,
        "f32" => crate::core_ir::float32::typ(),
        "String" => Typ::String,
        "Bool" => Typ::Bool,
        "Void" => Typ::Void,
        other => Typ::Named(other.to_string()),
    }
}

pub(crate) fn parse_param(token: &str) -> Result<(String, Typ), String> {
    if let Some((name, ty)) = token.split_once(':')
        && explicit_ident(trim(name))
        && let Some(ty) = explicit_type(ty)
    {
        return Ok((trim(name).to_owned(), ty));
    }
    Err(format!("parameter must be `name: Type`, got `{token}`"))
}

// Explicit signatures also name native symbols and qualified entries like App.main.
fn explicit_ident(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c == '_' || c.is_alphabetic())
        && chars.all(|c| c == '_' || c == '-' || c.is_alphanumeric())
}

fn explicit_type(text: &str) -> Option<Typ> {
    let ty = parse_in_type(text);
    let mut element = &ty;
    while let Typ::Array(inner) | Typ::Vector(inner) = element {
        element = inner;
    }
    if let Typ::Named(name) = element
        && !name.split('.').all(explicit_ident)
    {
        return None;
    }
    Some(ty)
}

pub(crate) fn parse_fn_header(
    after_fn_keyword: &str,
) -> Result<(String, Vec<(String, Typ)>, Typ), String> {
    parse_signature(after_fn_keyword, None)
}

#[derive(Default)]
pub(super) struct HumanHeader {
    pub omitted_params: Vec<usize>,
    pub omitted_return: bool,
}

pub(super) fn parse_signature(
    after_fn_keyword: &str,
    mut human: Option<&mut HumanHeader>,
) -> Result<(String, Vec<(String, Typ)>, Typ), String> {
    let after = trim(after_fn_keyword).trim_end_matches(';').trim();
    let open_idx = after.find('(');
    // Parameters may contain both `()` and `Vec<T>`; neither ends the list.
    let close_idx = open_idx.and_then(|open| {
        let mut depth = 0;
        for (i, byte) in after.bytes().enumerate().skip(open) {
            match byte {
                b'(' => depth += 1,
                b')' if depth == 1 => return Some(i),
                b')' => depth -= 1,
                _ => {}
            }
        }
        None
    });
    let (name, param_blob, tail) = match (open_idx, close_idx) {
        (Some(i), Some(j)) if j > i => (
            trim(&after[..i]),
            trim(&after[i + 1..j]),
            trim(&after[j + 1..]),
        ),
        _ => {
            return Err(format!(
                ".in: invalid function name or missing parameter list in `{after}`; expected `name(...)`"
            ));
        }
    };
    if let Some(header) = human.as_deref_mut() {
        header.omitted_return = tail.is_empty();
    }
    let valid_name = if human.is_some() {
        is_ident_name(name)
    } else {
        name.split('.').all(explicit_ident)
    };
    if !valid_name {
        return Err(format!(".in: invalid function name `{name}`"));
    }
    let mut params = Vec::new();
    if !param_blob.is_empty() {
        let mut names = std::collections::HashSet::new();
        for token in param_blob.split(',').map(trim) {
            let param = trim(token.split_once(':').map_or(token, |(id, _)| id));
            if !names.insert(param) {
                return Err(format!(".in: duplicate parameter `{param}` of `{name}`"));
            }
            if let Some(header) = human.as_deref_mut()
                && is_ident_name(token)
            {
                // The merged graph resolves these slots before lowering.
                header.omitted_params.push(params.len());
                params.push((token.to_owned(), Typ::Void));
            } else {
                let binding = parse_param(token).map_err(|_| {
                    format!(
                        ".in: parameter {} of `{name}` must be `name: Type`, got `{token}`",
                        params.len() + 1
                    )
                })?;
                params.push(binding);
            }
        }
    }
    let ret = if tail.is_empty() {
        Typ::Void
    } else {
        tail.split_once('>')
            .filter(|(arrow, _)| trim(arrow) == "-")
            .and_then(|(_, ty)| explicit_type(ty))
            .ok_or_else(|| format!(".in: expected `-> Type` after `{name}` parameters"))?
    };
    Ok((name.to_string(), params, ret))
}

#[cfg(test)]
mod tests {
    use crate::core_ir::{Decl, Typ};
    use crate::in_lang_parse::parse_in_source;

    #[test]
    fn vector_signatures_and_inferred_locals_round_trip() {
        let source = "fn cap(xs: Vec<Int>) -> Int { return vector-capacity(xs); }\n\
                      fn make(n: Int) -> Vec<Int> { return vector-with-capacity-int(n); }\n\
                      main:\n  let v = make(3)\n  return cap(v)";
        let canonical = crate::in_canonical::canonicalize_in_source(source).unwrap();
        assert!(
            canonical.contains("let v: Vec<Int> = make(3)"),
            "{canonical}"
        );
        let replay = parse_in_source(&canonical).unwrap();
        assert_eq!(parse_in_source(source).unwrap(), replay);
        assert_eq!(
            crate::in_canonical::canonicalize_in_source(&canonical).unwrap(),
            canonical
        );
    }

    #[test]
    fn explicit_signatures_reject_malformed_declarations_before_inference() {
        for (declaration, diagnostic) in [
            ("fn task(x: Vec<>) {}", "name: Type"),
            ("fn task(x: Vec<Int) {}", "name: Type"),
            ("fn task(x: Vec<[Bad..Name]>) {}", "name: Type"),
            ("fn task() -> Vec<Int>> {}", "-> Type"),
            ("fn task() -> Vec<Int, Bool> {}", "-> Type"),
            ("fn task() => Int {}", "-> Type"),
            ("fn task() junk -> Int { return 42 }", "-> Type"),
            ("extern c fn task() -> Int -> Bool;", "-> Type"),
            ("interrupt fn irq_2() wrong {}", "-> Type"),
            ("fn task(,x: Int) {}", "parameter 1"),
            ("extern c fn task(x: Int,, y: Int);", "parameter 2"),
            ("fn task(x: Int,) {}", "parameter 2"),
            ("fn task(x:: Int) {}", "name: Type"),
            ("fn task(bad name: Int) {}", "name: Type"),
            ("fn task(42x: Int) {}", "name: Type"),
            ("fn task(x: Int, x: Bool) {}", "duplicate parameter `x`"),
            ("fn task", "missing parameter list"),
            ("fn () {}", "invalid function name"),
            ("fn bad name() {}", "invalid function name"),
            ("fn 7bad() {}", "invalid function name"),
            ("fn bad..part() {}", "invalid function name"),
            ("fn bad name {}", "invalid function name"),
            ("extern c fn bad name;", "invalid function name"),
        ] {
            let source = format!("{declaration}\nmain:\n  done");
            let error = parse_in_source(&source).expect_err(declaration);
            assert!(error.contains(diagnostic), "{declaration}: {error}");
        }
        assert!(parse_in_source("fn main -> void { return 42; }").is_err());
    }

    #[test]
    fn explicit_signatures_keep_legacy_names_and_void_results() {
        let module = parse_in_source(
            "extern c fn raw_alias(_v: Int) requires fs.read;\n\
             interrupt fn irq_2() {}\n\
             fn App.read-val(_α2: [Int]) - > [Int] { return _α2; }\n\
             fn flush(token: ()) -> () {}\n\
             fn main() {}\n\
             distributed train:\n  done",
        )
        .unwrap();
        for name in ["raw_alias", "irq_2", "flush", "main"] {
            assert!(
                module.decls.iter().any(|decl| matches!(decl,
                    Decl::Function { name: actual, ret: Typ::Void, .. } if actual == name
                )),
                "{name}"
            );
        }
        assert!(module.decls.iter().any(|decl| matches!(decl,
            Decl::Function { name, params, ret, .. } if name == "App.read-val"
                && *ret == Typ::Array(Box::new(Typ::Int))
                && matches!(params.as_slice(), [(id, ty)] if id == "_α2" && ty == ret)
        )));
    }
}
