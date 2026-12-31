//! Fixed-array source facts retained until Rust value transfers are resolved.
use super::{Expr, Typ};

const TYPE_PREFIX: &str = "#rust-fixed-array:";
const VALUE_PREFIX: &str = "#rust-fixed-array-value:";
pub(crate) const PENDING_REPEAT: &str = "#rust-pending-array-repeat";

pub(crate) const SLICE: &str = "#rust-slice";
pub(crate) const RECORD_ITER_SLICE: &str = "#rust-record-iter-slice";
pub(crate) const SLICE_INCLUSIVE: &str = "#rust-slice-inclusive";
pub(crate) const SLICE_FROM: &str = "#rust-slice-from";
pub(crate) const JOIN_STRINGS: &str = "#rust-slice-join";
pub(crate) const TO_VEC: &str = "#rust-slice-to-vec";
pub(crate) const TRIM: &str = "#rust-str-trim";
pub(crate) const COPY_LE_BYTES: &str = "#rust-copy-le-bytes";
pub(crate) const COPY_BYTE_STRING: &str = "#rust-copy-byte-string";
pub(crate) const EXTEND_LE_BYTES: &str = "#rust-extend-le-bytes";
pub(crate) const EXTEND_SLICE: &str = "#rust-extend-slice";
pub(crate) const EXTEND_UTF8: &str = "#rust-extend-utf8";
pub(crate) const PATCH_BYTES: &str = "#rust-patch-bytes";

pub(crate) const RECORD_SLOT: &str = "#rust-record-slot:";
pub(crate) const RECORD_CAPACITY: &str = "#rust-record-capacity:";

pub(crate) fn record_slot(item: &Typ) -> Option<&str> {
    let Typ::Named(name) = item else { return None };
    name.strip_prefix(RECORD_SLOT)
        .filter(|name| !name.is_empty())
}

pub(crate) fn is_byte_copy(name: &str) -> bool {
    matches!(
        name,
        COPY_LE_BYTES
            | COPY_BYTE_STRING
            | EXTEND_LE_BYTES
            | EXTEND_SLICE
            | EXTEND_UTF8
            | PATCH_BYTES
    )
}

/// Unicode White_Space in scan order, grouped by UTF-8 width. Keep the
/// exhaustive check against Rust's Unicode version out of compiler startup.
const WHITESPACE: &str = "\t\n\u{b}\u{c}\r \u{85}\u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}";

pub(crate) fn whitespace_words(backwards: bool) -> &'static [Vec<i64>; 4] {
    static WORDS: std::sync::LazyLock<[[Vec<i64>; 4]; 2]> = std::sync::LazyLock::new(|| {
        let mut words: [[Vec<i64>; 4]; 2] = Default::default();
        for ch in WHITESPACE.chars() {
            let mut bytes = [0; 4];
            let bytes = ch.encode_utf8(&mut bytes).as_bytes();
            let pack = |word, byte: &u8| (word << 8) | i64::from(*byte);
            words[0][bytes.len() - 1].push(bytes.iter().fold(0, pack));
            words[1][bytes.len() - 1].push(bytes.iter().rev().fold(0, pack));
        }
        words
    });
    &WORDS[usize::from(backwards)]
}

pub(crate) fn slice_arity(name: &str) -> Option<usize> {
    match name {
        SLICE | SLICE_INCLUSIVE | RECORD_ITER_SLICE => Some(3),
        SLICE_FROM => Some(2),
        TO_VEC | TRIM => Some(1),
        _ => None,
    }
}

pub(crate) fn scalar(typ: &Typ) -> bool {
    matches!(typ, Typ::Int | Typ::Float | Typ::Bool)
        || matches!(typ, Typ::Named(name) if super::rust_integer_type_name(name).is_some() || super::rust_floats::is_proof(name))
}

/// Auto-deref the receiver, not the element: indexing &[&str] yields &str.
pub(crate) fn indexed_element(mut base: Typ) -> Option<Typ> {
    while let Typ::Named(name) = &base {
        let Some(reference) = super::rust_references::decode(name) else {
            return decode(name).map(|array| array.element);
        };
        base = reference.referent;
    }
    match base {
        Typ::Vector(item) if record_slot(&item).is_some() => Some(item.canonical()),
        Typ::Array(item) | Typ::Vector(item) => Some(*item),
        _ => None,
    }
}

/// The owned sequence ABI addresses scalar elements in word slots. Keep
/// their source identities until reference and integer proofs have run.
pub(crate) fn slice_type(op: &str, mut base: Typ) -> Option<Typ> {
    if op == RECORD_ITER_SLICE {
        let item = indexed_element(base)?;
        return matches!(item.canonical(), Typ::Named(_)).then(|| Typ::Array(Box::new(item)));
    }
    while let Typ::Named(name) = &base {
        if name == super::source_types::STR {
            return (op != TO_VEC).then_some(Typ::String);
        }
        if let Some(reference) = super::rust_references::decode(name) {
            base = reference.referent;
        } else {
            base = Typ::Array(Box::new(decode(name)?.element));
        }
    }
    if op == TRIM {
        return (base == Typ::String).then_some(Typ::String);
    }
    if op == TO_VEC {
        let (Typ::Array(elem) | Typ::Vector(elem)) = base else {
            return None;
        };
        // A reference or nominal value may share a scalar ABI without sharing
        // its Clone implementation. Check the source type before erasure.
        return (scalar(&elem) || *elem == Typ::String).then_some(Typ::Vector(elem));
    }
    match base {
        Typ::String => Some(Typ::String),
        Typ::Array(elem) | Typ::Vector(elem)
            if matches!(
                elem.canonical(),
                Typ::Int | Typ::Float | Typ::Bool | Typ::String
            ) =>
        {
            Some(Typ::Array(elem))
        }
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct FixedArray {
    pub element: Typ,
    pub length: usize,
}

pub(crate) fn typ(element: Typ, length: usize) -> Typ {
    Typ::Named(format!(
        "{TYPE_PREFIX}{}",
        serde_json::to_string(&FixedArray { element, length }).expect("array type serializes")
    ))
}

pub(crate) fn decode(name: &str) -> Option<FixedArray> {
    serde_json::from_str(name.strip_prefix(TYPE_PREFIX)?).ok()
}

pub(crate) fn value(expression: Expr, length: usize) -> Expr {
    Expr::Unary {
        op: format!("{VALUE_PREFIX}{length}"),
        expr: Box::new(expression),
    }
}

pub(crate) fn value_length(operation: &str) -> Option<usize> {
    let digits = operation.strip_prefix(VALUE_PREFIX)?;
    let length: usize = digits.parse().ok()?;
    (digits == length.to_string()).then_some(length)
}

/// Reuse the shared immutable metadata traversal without cloning ordinary modules.
pub(crate) fn has_metadata(module: &super::UnifiedModule) -> bool {
    super::type_proofs::metadata_present(
        &module.decls,
        super::type_proofs::MetadataKind::RustFixedArrays,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_trim_whitespace_matches_rust_unicode_tables() {
        assert!(
            WHITESPACE
                .chars()
                .eq(('\0'..=char::MAX).filter(|c| c.is_whitespace()))
        );
    }

    #[test]
    fn fixed_array_facts_preserve_exact_element_identity_and_length() {
        let element = Typ::Named("#rust-integer-u8".into());
        let Typ::Named(name) = typ(element.clone(), 2) else {
            unreachable!()
        };
        assert_eq!(decode(&name), Some(FixedArray { element, length: 2 }));
        assert!(decode("Vec<u8>").is_none());
        let Expr::Unary { op, expr } = value(Expr::ArrayLit(vec![]), 0) else {
            unreachable!()
        };
        assert_eq!(value_length(&op), Some(0));
        assert_eq!(*expr, Expr::ArrayLit(vec![]));
        assert!(value_length("#rust-fixed-array-value:-1").is_none());
        assert!(value_length("#rust-fixed-array-value:01").is_none());
    }
}

#[cfg(test)]
mod integration_tests {
    use super::*;
    use crate::core_ir::{
        Decl, Stmt, UnifiedModule,
        type_proofs::{self, ResolutionFailure},
    };
    #[test]
    fn array_elements_share_namespace_substitution_and_recursive_proofs() {
        let mut decls = vec![Decl::Function {
            name: "take".into(),
            params: vec![("value".into(), typ(Typ::Generic("T".into()), 3))],
            ret: Typ::Int,
            type_params: vec![],
            body: vec![],
        }];
        let invalid = ResolutionFailure::Invalid("element cycle".into());
        crate::core_bindings::substitute_type_parameters(
            &mut decls[0],
            &std::collections::HashMap::from([("T".into(), invalid.clone().typ())]),
        );
        let Decl::Function { params, .. } = &decls[0] else {
            panic!()
        };
        assert_eq!(type_proofs::failure_in_type(&params[0].1), Some(invalid));
        assert!(type_proofs::present(&decls));
        assert!(has_metadata(&UnifiedModule::new(decls)));
        let plain = UnifiedModule::new(vec![Decl::Function {
            name: "main".into(),
            params: vec![],
            ret: Typ::Int,
            type_params: vec![],
            body: vec![Stmt::Return(Some(Expr::IntLit(42)))],
        }]);
        assert!(!has_metadata(&plain));
        let mut value_only = plain;
        if let Decl::Function { body, .. } = &mut value_only.decls[0] {
            body.push(Stmt::Expr(value(Expr::ArrayLit(vec![]), 0)));
        }
        assert!(has_metadata(&value_only));
        let source = typ(Typ::Named("#rust-integer-u8".into()), 3);
        assert_eq!(source.inference_type(), source);
        assert_eq!(source.canonical(), Typ::Array(Box::new(Typ::Int)));
    }
}

#[cfg(test)]
mod immutable_presence_tests {
    use super::*;
    use crate::core_ir::{Decl, MatchArm, MethodSig, Stmt, UnifiedModule, Visibility};

    fn function(body: Vec<Stmt>) -> Decl {
        Decl::Function {
            name: "main".into(),
            params: vec![],
            ret: Typ::Int,
            body,
            type_params: vec![],
        }
    }
    fn expression(value: Expr) -> Decl {
        function(vec![Stmt::Expr(value)])
    }

    #[test]
    fn shared_scan_finds_array_facts_in_schemas_closures_patterns_and_generic_arguments() {
        let fixed = typ(Typ::Int, 2);
        let reference =
            crate::core_ir::rust_references::typ(crate::core_ir::rust_references::ReferenceType {
                mutable: false,
                referent: fixed.clone(),
                runtime: Typ::Int,
            });
        // Reference proof keeps its exact referent inside the encoded tuple shape.
        let tuple = crate::core_ir::tuples::typ(std::slice::from_ref(&reference));
        let Typ::Named(pattern_type) = &tuple else {
            panic!("tuple")
        };
        let pattern = format!("{pattern_type}{{}}");
        assert!(crate::core_ir::MatchPattern::parse(&pattern).is_ok());
        let cases = vec![
            Decl::Global {
                name: "initializer".into(),
                typ: Typ::Int,
                init: Some(Box::new(value(Expr::ArrayLit(vec![]), 0))),
                mutable: false,
                constant_value: false,
            },
            Decl::Global {
                name: "items".into(),
                typ: fixed.clone(),
                init: None,
                mutable: false,
                constant_value: false,
            },
            Decl::Struct {
                name: "Bag".into(),
                fields: vec![("items".into(), fixed.clone())],
                type_params: vec![],
            },
            Decl::Class {
                name: "Bag".into(),
                fields: vec![("items".into(), tuple.clone())],
                methods: vec![],
                visibility: Visibility::Pub,
                extends: None,
                implements: vec![],
                type_params: vec![],
            },
            Decl::Class {
                name: "Methods".into(),
                fields: vec![],
                methods: vec![function(vec![Stmt::Declare("items".into(), fixed.clone())])],
                visibility: Visibility::Pub,
                extends: None,
                implements: vec![],
                type_params: vec![],
            },
            Decl::Interface {
                name: "Factory".into(),
                methods: vec![MethodSig {
                    name: "make".into(),
                    params: vec![],
                    ret: fixed.clone(),
                }],
                visibility: Visibility::Pub,
                type_params: vec![],
            },
            expression(Expr::Closure {
                params: vec![],
                ret: fixed.clone(),
                body: vec![],
                captures: vec![],
            }),
            expression(Expr::Closure {
                params: vec![("items".into(), reference)],
                ret: Typ::Void,
                body: vec![],
                captures: vec![],
            }),
            expression(Expr::Closure {
                params: vec![],
                ret: Typ::Void,
                body: vec![Stmt::Declare("items".into(), fixed)],
                captures: vec![],
            }),
            function(vec![Stmt::Match {
                scrutinee: Expr::IntLit(0),
                arms: vec![MatchArm {
                    pattern,
                    guard: None,
                    body: vec![],
                }],
            }]),
            function(vec![Stmt::Match {
                scrutinee: Expr::BoolLit(true),
                arms: vec![MatchArm {
                    pattern: "true".into(),
                    guard: Some(value(Expr::ArrayLit(vec![]), 0)),
                    body: vec![],
                }],
            }]),
            expression(Expr::Unary {
                op: PENDING_REPEAT.into(),
                expr: Box::new(Expr::Call {
                    callee: Box::new(Expr::Ident(crate::core_ir::ARRAY_REPEAT.into())),
                    args: vec![Expr::IntLit(42), Expr::Ident("external_count".into())],
                }),
            }),
            expression(Expr::Unary {
                op: crate::core_ir::rust_generics::arguments(&[Typ::Vector(Box::new(tuple))]),
                expr: Box::new(Expr::Ident("callable".into())),
            }),
        ];
        for (index, decl) in cases.into_iter().enumerate() {
            let module = UnifiedModule::new(vec![decl]);
            let before = module.clone();
            assert!(has_metadata(&module), "case {index}: {module:?}");
            assert!(
                !crate::core_ir::type_proofs::present(&module.decls),
                "ordinary array metadata is not a type failure: {index}"
            );
            assert_eq!(module, before);
        }
    }

    #[test]
    fn presence_modes_keep_failures_and_ordinary_source_values_distinct() {
        let failure = crate::core_ir::type_proofs::ResolutionFailure::Invalid("cycle".into()).typ();
        let failure_only = UnifiedModule::new(vec![expression(Expr::Unary {
            op: crate::core_ir::rust_generics::arguments(&[failure]),
            expr: Box::new(Expr::Ident("callable".into())),
        })]);
        assert!(crate::core_ir::type_proofs::present(&failure_only.decls));
        assert!(!has_metadata(&failure_only));
        let plain = UnifiedModule::new(vec![function(vec![
            Stmt::Declare("items".into(), Typ::Array(Box::new(Typ::Int))),
            Stmt::Expr(Expr::StringLit(format!("{TYPE_PREFIX}{VALUE_PREFIX}0"))),
            Stmt::Match {
                scrutinee: Expr::BoolLit(true),
                arms: vec![MatchArm {
                    pattern: "true".into(),
                    guard: None,
                    body: vec![Stmt::Return(Some(Expr::IntLit(42)))],
                }],
            },
        ])]);
        assert!(!has_metadata(&plain));
        assert!(!crate::core_ir::type_proofs::present(&plain.decls));
    }
}
