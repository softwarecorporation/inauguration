//! Owned string operations lowered through the normal Rust/Core IR pipeline.
use super::*;

pub(super) const U64_PARSE: &str = "#rust-parse-u64";
pub(super) const USIZE_OPTION: &str = "#rust-parse-usize-option";
pub(crate) const USIZE_TEXT: &str = "#rust-format-usize";
pub(crate) const USIZE_HEX: &str = "#rust-format-usize-hex";
pub(crate) const STR_BYTE: &str = "#rust-str-byte";
pub(crate) const SPLIT_ONCE: &str = "#rust-str-split-once";
pub(crate) const FIND: &str = "#rust-str-find";
pub(crate) const REPLACE: &str = "#rust-str-replace";
pub(crate) const FIRST_LINE: &str = "#rust-str-first-line";

/// Recognize the direct chain only. Its receiver still needs a source type proof.
pub(crate) fn first_line_source(expr: &mut Expr) -> Option<&mut Expr> {
    let mut call = expr;
    for method in ["next", "lines"] {
        let Expr::Call { callee, args } = call else {
            return None;
        };
        let Expr::Ident(name) = callee.as_ref() else {
            return None;
        };
        if crate::core_ir::receiver_name(name) != Some(method) {
            return None;
        }
        let [receiver] = args.as_mut_slice() else {
            return None;
        };
        call = receiver;
    }
    Some(call)
}

/// A typed `?` binding or an `Option<usize>` return can supply the parse argument.
pub(super) fn usize_source(expr: &mut Expr, inferred: bool) -> Option<&mut Expr> {
    let Expr::Call { callee, args } = expr else {
        return None;
    };
    let Expr::Ident(ok) = callee.as_ref() else {
        return None;
    };
    if crate::core_ir::receiver_name(ok) != Some("ok") {
        return None;
    }
    let [Expr::Call { callee, args }] = args.as_mut_slice() else {
        return None;
    };
    let method = match callee.as_ref() {
        Expr::Ident(name) if inferred => name,
        Expr::Unary { op, expr }
            if matches!(crate::core_ir::rust_generics::decode_arguments(op)?.as_slice(),
                [Typ::Named(name)] if name == "#rust-integer-usize") =>
        {
            let Expr::Ident(name) = expr.as_ref() else {
                return None;
            };
            name
        }
        _ => return None,
    };
    let [text] = args.as_mut_slice() else {
        return None;
    };
    (crate::core_ir::receiver_name(method) == Some("parse")).then_some(text)
}

pub(super) fn unmaterialized_result() -> Expr {
    Expr::Ident(
        crate::core_ir::type_proofs::ResolutionFailure::Unsupported(
            "storing an owned parse Result requires a tagged Result value; consume it with ?, return, or an immediate error match".into(),
        )
        .symbol(),
    )
}

pub(super) fn retain_helpers(module: &mut UnifiedModule) -> Result<(), String> {
    let mut needed = false;
    let mut parse_index = false;
    let mut format_index = false;
    let mut format_hex = false;
    let mut split = false;
    let mut find = false;
    let mut replace = false;
    let mut first_line = false;
    crate::core_opt::map_decl_exprs_mut(&mut module.decls, &mut |expr| {
        first_line = first_line || first_line_source(expr).is_some();
        if let Expr::Ident(name) = expr {
            needed |= name == U64_PARSE;
            parse_index |= name == USIZE_OPTION;
            // The type checker can select the unsigned helper after this scan.
            format_index |= name == USIZE_TEXT || name == FORMAT_VALUE;
            format_hex |= name == FORMAT_HEX;
            replace |= crate::core_ir::receiver_name(name) == Some("replace");
            let method = crate::core_ir::receiver_name(name)
                .or_else(|| name.strip_prefix(crate::core_ir::RUST_CHAR_PATTERN));
            split |= matches!(method, Some("split_once" | "rsplit_once"));
            find |= method == Some("find");
        }
    });
    if first_line {
        add_helper(
            module,
            FIRST_LINE,
            r#"
        fn first_line(text: &str) -> Option<&str> {
            if text.len() == 0 { return None; }
            let mut end: usize = 0;
            while end < text.len() {
                if __in_str_byte(text, end) == 10 {
                    if end > 0 && __in_str_byte(text, end-1) == 13 { end -= 1; }
                    return Some(&text[..end]);
                }
                end += 1;
            }
            Some(text)
        }
        "#,
        )?;
    }
    // Only a complete UTF-8 match proves that both slice boundaries are
    // valid. Search one byte at a time to retain overlapping candidates.
    let search = |result: &str, found: &str| {
        format!(
            r#"
        fn search<'a>(text: &'a str, pattern: &str, reverse: bool) -> Option<{result}> {{
            let width = pattern.len();
            if width > text.len() {{ return None; }}
            let last = text.len() - width;
            let mut offset: usize = 0;
            while offset <= last {{
                let start = if reverse {{ last - offset }} else {{ offset }};
                let mut i: usize = 0;
                while i < width {{
                    if __in_str_byte(text, start+i) != __in_str_byte(pattern, i) {{ break; }}
                    i += 1;
                }}
                if i == width {{ return Some({found}); }}
                offset += 1;
            }}
            None
        }}
        "#
        )
    };
    if split {
        add_helper(
            module,
            SPLIT_ONCE,
            &search(
                "(&'a str, &'a str)",
                "(&text[..start], &text[start+width..])",
            ),
        )?;
    }
    if find {
        add_helper(module, FIND, &search("usize", "start"))?;
    }
    if replace {
        // A nonempty match consumes its full width. Empty matches instead
        // advance one Unicode scalar, including a final match at the end.
        add_helper(
            module,
            REPLACE,
            r#"
        fn replace(text: &str, pattern: &str, replacement: &str) -> String {
            let length = text.len();
            let width = pattern.len();
            if width > length || (width == 0 && replacement.len() == 0) {
                return text.to_string();
            }
            let last = length - width;
            let mut result = "".to_string();
            let mut start: usize = 0;
            let mut pos: usize = 0;
            while pos <= last {
                let mut i: usize = 0;
                while i < width {
                    if __in_str_byte(text, pos+i) != __in_str_byte(pattern, i) { break; }
                    i += 1;
                }
                if i != width { pos += 1; continue; }
                if start < pos { result = __in_str_concat(result, &text[start..pos]); }
                if replacement.len() > 0 { result = __in_str_concat(result, replacement); }
                pos += width;
                start = pos;
                if width == 0 {
                    if pos == length { break; }
                    pos += 1;
                    while pos < length {
                        let byte = __in_str_byte(text, pos);
                        if byte < 128 || byte >= 192 { break; }
                        pos += 1;
                    }
                }
            }
            if start < length { result = __in_str_concat(result, &text[start..]); }
            result
        }
        "#,
        )?;
    }
    if parse_index {
        // Keep the target's usize bound even when the compiler runs on a wider host.
        add_helper(
            module,
            USIZE_OPTION,
            r#"
        fn parse_index(text: &str) -> Option<usize> {
            let length = text.len();
            if length == 0 { return None; }
            let mut i: usize = 0;
            if __in_str_byte(text, 0) == 43 { i = 1; }
            if i == length { return None; }
            let mut value: usize = 0;
            while i < length {
                let byte = __in_str_byte(text, i);
                if byte < 48 || byte > 57 { return None; }
                let digit = (byte - 48) as usize;
                if value > (usize::MAX - digit) / 10 { return None; }
                value = value * 10 + digit;
                i += 1;
            }
            Some(value)
        }
        "#,
        )?;
    }
    if format_index {
        // The native formatter is signed. For the high half, format the
        // quotient (which fits) and append its one remaining decimal digit.
        add_helper(
            module,
            USIZE_TEXT,
            r#"
        fn format_index(value: usize) -> String {
            if value <= isize::MAX as usize { return __in_format_signed(value as isize); }
            __in_str_concat(__in_format_signed((value / 10) as isize),
                            __in_format_signed((value % 10) as isize))
        }
        "#,
        )?;
    }
    if format_hex {
        add_helper(
            module,
            USIZE_HEX,
            r#"
        fn format_hex(value: usize, width: usize) -> String {
            let digits = "0123456789abcdef";
            let mut result = "".to_string();
            let mut remaining = value;
            while remaining != 0 || result.len() == 0 {
                let i = remaining % 16;
                result = __in_str_concat(&digits[i..i+1], result);
                remaining = remaining / 16;
            }
            if width <= result.len() { return result; }
            let needed = width - result.len();
            let mut zeros = "0".to_string();
            while zeros.len() < needed { zeros = __in_str_concat(&zeros, &zeros); }
            __in_str_concat(&zeros[..needed], result)
        }
        "#,
        )?;
    }
    if !needed {
        return Ok(());
    }
    // Keep the algorithm in owned code rather than importing rustc's Result or
    // ParseIntError layout. Errors use the existing fallible-call error slot;
    // they can be propagated or mapped without inventing a foreign ABI.
    // The callers still carry source types. Erasing the helper's `&str` here
    // would make the type checker demand an owned String from those callers.
    add_helper(
        module,
        U64_PARSE,
        r#"
        fn parse_u64(text: &str, radix: u32) -> Result<u64, i64> {
            if radix < 2 || radix > 36 { __in_parse_panic(); }
            let length = text.len();
            let mut index: usize = 0;
            if length == 0 { return Err(0i64); }
            if __in_str_byte(text, 0) == 43 { index = 1; }
            if index == length { return Err(1i64); }
            let mut value: u64 = 0;
            let base = radix as u64;
            while index < length {
                let byte = __in_str_byte(text, index);
                let digit: u64;
                if byte >= 48 && byte <= 57 { digit = (byte - 48) as u64; }
                else if byte >= 65 && byte <= 90 { digit = (byte - 55) as u64; }
                else if byte >= 97 && byte <= 122 { digit = (byte - 87) as u64; }
                else { return Err(1i64); }
                if digit >= base { return Err(1i64); }
                if value > (u64::MAX - digit) / base { return Err(2i64); }
                value = value * base + digit;
                index += 1;
            }
            Ok(value)
        }
        "#,
    )
}

fn add_helper(module: &mut UnifiedModule, target: &str, source: &str) -> Result<(), String> {
    let mut helper = parse_rust_artifact_source(source, target)?.semantic;
    for declaration in &mut helper.decls {
        if let Decl::Function { name, .. } = declaration {
            *name = target.into();
        }
    }
    crate::core_opt::map_decl_exprs_mut(&mut helper.decls, &mut |expr| {
        if let Expr::Ident(name) = expr {
            match name.as_str() {
                "__in_str_byte" => *name = STR_BYTE.into(),
                "__in_str_concat" => *name = "str-concat".into(),
                "__in_format_signed" => *name = "to-string".into(),
                "__in_parse_panic" => *name = crate::core_ir::COMPILER_UNREACHABLE.into(),
                _ => {}
            }
        }
    });
    module.decls.extend(helper.decls);
    Ok(())
}

pub(super) fn decimal_call(
    method: &syn::ExprMethodCall,
    locals: &HashMap<String, String>,
) -> Option<Expr> {
    if method.method != "parse" || !method.args.is_empty() {
        return None;
    }
    let arguments = method.turbofish.as_ref()?;
    let syn::GenericArgument::Type(typ) = arguments.args.first()? else {
        return None;
    };
    if arguments.args.len() != 1
        || generic_argument_type(typ).ok()? != Typ::Named("#rust-integer-u64".into())
    {
        return None;
    }
    // Method spelling alone is not proof of FromStr: user-defined receivers
    // may have an unrelated parse method. Only select an owned string receiver.
    let string = match method.receiver.as_ref() {
        syn::Expr::Lit(value) => matches!(value.lit, syn::Lit::Str(_)),
        syn::Expr::Path(path) => path.path.get_ident().is_some_and(|name| {
            locals
                .get(&name.to_string())
                .is_some_and(|typ| typ == "String")
                && type_aliases::source_signature_type(&syn::parse_quote!(String))
                    .ok()
                    .zip(
                        type_aliases::source_signature_type(&syn::parse_quote!(
                            ::std::string::String
                        ))
                        .ok(),
                    )
                    .is_some_and(|(source, standard)| source == standard)
        }),
        _ => false,
    };
    string.then(|| Expr::Call {
        callee: Box::new(Expr::Ident(U64_PARSE.into())),
        args: vec![
            lower_expr_with_types(&method.receiver, &mut locals.clone()),
            rust_integer_literal(10, "u32"),
        ],
    })
}

pub(super) fn map_error(
    method: &syn::ExprMethodCall,
    locals: &mut HashMap<String, String>,
) -> Option<Expr> {
    if method.method != "map_err" || method.turbofish.is_some() || method.args.len() != 1 {
        return None;
    }
    let syn::Expr::Closure(mapper) = method.args.first()? else {
        return None;
    };
    // ParseIntError remains opaque: never expose its private runtime code as a
    // Rust integer. Mappers which inspect it need an owned error-value type.
    if mapper.inputs.len() != 1
        || mapper.asyncness.is_some()
        || !matches!(mapper.inputs.first(), Some(syn::Pat::Wild(_)))
    {
        return None;
    }
    struct Returns(bool);
    impl<'ast> syn::visit::Visit<'ast> for Returns {
        fn visit_expr_return(&mut self, _: &'ast syn::ExprReturn) {
            self.0 = true;
        }
    }
    let mut returns = Returns(false);
    syn::visit::Visit::visit_expr(&mut returns, &mapper.body);
    if returns.0 {
        // An inlined mapper must not turn a closure return into a caller return.
        return None;
    }
    let receiver = lower_fallible_expr(&method.receiver, locals);
    if !matches!(&receiver, Expr::Call {callee,..} if matches!(callee.as_ref(), Expr::Ident(name) if name == U64_PARSE))
    {
        return None;
    }
    let mut inner = locals.clone();
    let result = "#rust-parsed-value".to_string();
    Some(Expr::Block {
        body: vec![
            Stmt::Declare(result.clone(), Typ::Named("#rust-integer-u64".into())),
            Stmt::Try {
                body: vec![Stmt::Assign(result.clone(), receiver)],
                catches: vec![CatchArm {
                    pattern: "_".into(),
                    body: vec![Stmt::Throw(lower_expr_with_types(&mapper.body, &mut inner))],
                }],
            },
        ],
        result: Some(Box::new(Expr::Ident(result))),
    })
}
