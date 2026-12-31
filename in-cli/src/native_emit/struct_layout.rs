//! Native word fields in declaration order for aggregate value transfer.
use crate::core_ir::Typ;
use std::collections::HashMap;

/// Strict admission for independently stored fixed-array record payloads.
pub(crate) fn flat_record_fields(
    structs: &HashMap<String, Vec<(String, Typ)>>,
    name: &str,
) -> Result<Vec<(String, Typ)>, String> {
    let fields = structs
        .get(name)
        .ok_or_else(|| format!("unknown flat record layout `{name}`"))?;
    if fields.is_empty() {
        return Err(format!("empty flat record layout `{name}`"));
    }
    let mut names = std::collections::HashSet::with_capacity(fields.len());
    fields
        .iter()
        .map(|(field, typ)| {
            if !names.insert(field.as_str()) {
                return Err(format!("duplicate flat record field `{name}.{field}`"));
            }
            let typ = typ.canonical();
            if !matches!(typ, Typ::Int | Typ::Bool | Typ::Float | Typ::String) {
                return Err(format!("unsupported flat record field `{name}.{field}`"));
            }
            Ok((field.clone(), typ))
        })
        .collect()
}

pub(crate) fn arm_array_field_element(
    structs: &HashMap<String, Vec<(String, Typ)>>,
    elem: &Typ,
) -> bool {
    match elem.canonical() {
        Typ::Int | Typ::Bool | Typ::String | Typ::Float => true,
        Typ::Named(name) => flat_record_fields(structs, &name).is_ok(),
        _ => false,
    }
}

fn is_tagged_record(name: &str, fields: &[(String, Typ)]) -> bool {
    matches!(fields.first(), Some((field, Typ::Int)) if field == "__discriminant")
        || matches!(fields, [(_, Typ::Bool), (_, payload)]
            if matches!(payload.canonical(), Typ::Named(_))
                && crate::core_ir::rust_options::fields(name).as_deref() == Some(fields))
}

/// Local fixed-array record payloads: flat scalar records plus proven finite
/// tagged records whose nested tagged children terminate in scalar leaves.
pub(crate) fn local_record_array_fields(
    structs: &HashMap<String, Vec<(String, Typ)>>,
    name: &str,
) -> Result<Vec<(String, Typ)>, String> {
    if structs
        .get(name)
        .is_some_and(|schema| is_tagged_record(name, schema))
    {
        fields(structs, name, FieldLayout::Tagged)
    } else {
        flat_record_fields(structs, name)
    }
}

pub(crate) fn scalar_fields(
    structs: &HashMap<String, Vec<(String, Typ)>>,
    name: &str,
) -> Result<Vec<(String, Typ)>, String> {
    fields(structs, name, FieldLayout::Scalar)
}

pub(crate) fn vector_record_fields(
    structs: &HashMap<String, Vec<(String, Typ)>>,
    name: &str,
) -> Result<Vec<(String, Typ)>, String> {
    fields(structs, name, FieldLayout::VectorRecord)
}

/// The x86 owned ABI stores vectors as one pointer to an owned array.
pub(crate) fn x86_fields(
    structs: &HashMap<String, Vec<(String, Typ)>>,
    name: &str,
) -> Result<Vec<(String, Typ)>, String> {
    fields(structs, name, FieldLayout::X86)
}

/// ARM aggregates transfer scalar arrays as pointer/length words. Vector headers
/// occupy pointer/length/capacity words independently of the pointee's layout.
pub(crate) fn arm_fields(
    structs: &HashMap<String, Vec<(String, Typ)>>,
    name: &str,
) -> Result<Vec<(String, Typ)>, String> {
    fields(structs, name, FieldLayout::Arm)
}

#[derive(Clone, Copy)]
enum FieldLayout {
    Scalar,
    VectorRecord,
    Tagged,
    Arm,
    X86,
}

fn fields(
    structs: &HashMap<String, Vec<(String, Typ)>>,
    name: &str,
    layout: FieldLayout,
) -> Result<Vec<(String, Typ)>, String> {
    fn walk(
        structs: &HashMap<String, Vec<(String, Typ)>>,
        name: &str,
        prefix: &str,
        visiting: &mut Vec<String>,
        out: &mut Vec<(String, Typ)>,
        layout: FieldLayout,
    ) -> Result<(), String> {
        if visiting.iter().any(|item| item == name) || visiting.len() >= 40 {
            return Err(format!("recursive scalar-field layout `{name}`"));
        }
        let fields = structs
            .get(name)
            .ok_or_else(|| format!("unknown scalar-field layout `{name}`"))?;
        if matches!(layout, FieldLayout::Tagged | FieldLayout::VectorRecord) {
            if (matches!(layout, FieldLayout::Tagged) && !is_tagged_record(name, fields))
                || fields.is_empty()
                || fields.len() > 4096 - out.len()
            {
                return Err(format!("unsupported tagged record layout `{name}`"));
            }
            let mut names = std::collections::HashSet::with_capacity(fields.len());
            for (field, typ) in fields {
                if field.contains('.') || !names.insert(field) {
                    return Err(format!("ambiguous record field `{name}.{field}`"));
                }
                if let Typ::Named(key) = typ
                    && (crate::core_ir::rust_references::decode(key).is_some()
                        || crate::core_ir::rust_boxes::address_payload(key).is_some())
                {
                    return Err(format!("indirect tagged record field `{name}.{field}`"));
                }
            }
        }
        visiting.push(name.into());
        for (field, typ) in fields {
            if matches!(layout, FieldLayout::Tagged | FieldLayout::VectorRecord)
                && out.len() >= 4096
            {
                return Err(format!("oversized tagged record layout `{name}`"));
            }
            let field = if prefix.is_empty() {
                field.clone()
            } else {
                format!("{prefix}.{field}")
            };
            if crate::core_ir::rust_references::aggregate_referent(typ).is_some() {
                out.push((field, Typ::Int));
                continue;
            }
            match typ.canonical() {
                typ @ (Typ::Int | Typ::Bool | Typ::String | Typ::Float) => out.push((field, typ)),
                typ @ Typ::Vector(_) if matches!(layout, FieldLayout::X86) => {
                    out.push((field, typ))
                }
                Typ::Vector(_) if matches!(layout, FieldLayout::Arm) => {
                    for suffix in ["ptr", "len", "cap"] {
                        out.push((format!("{field}.{suffix}"), Typ::Int));
                    }
                }
                Typ::Array(item)
                    if matches!(layout, FieldLayout::Arm)
                        && arm_array_field_element(structs, &item) =>
                {
                    out.push((format!("{field}.ptr"), Typ::Int));
                    out.push((format!("{field}.len"), Typ::Int));
                }
                Typ::Named(name) => walk(structs, &name, &field, visiting, out, layout)?,
                _ => return Err(format!("unsupported scalar-field layout `{name}.{field}`")),
            }
        }
        visiting.pop();
        Ok(())
    }
    let mut fields = Vec::new();
    walk(structs, name, "", &mut Vec::new(), &mut fields, layout)?;
    Ok(fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arm_scalar_array_fields_are_pointer_length_pairs_in_declaration_order() {
        for elem in [Typ::Int, Typ::Bool, Typ::Float, Typ::String] {
            let structs = HashMap::from([
                (
                    "Holder".into(),
                    vec![("items".into(), Typ::Array(Box::new(elem)))],
                ),
                (
                    "Outer".into(),
                    vec![
                        ("before".into(), Typ::Int),
                        ("holder".into(), Typ::Named("Holder".into())),
                        ("after".into(), Typ::Bool),
                    ],
                ),
            ]);
            assert_eq!(
                arm_fields(&structs, "Outer").unwrap(),
                vec![
                    ("before".into(), Typ::Int),
                    ("holder.items.ptr".into(), Typ::Int),
                    ("holder.items.len".into(), Typ::Int),
                    ("after".into(), Typ::Bool),
                ]
            );
            assert!(scalar_fields(&structs, "Outer").is_err());
            assert!(x86_fields(&structs, "Outer").is_err());
        }
    }

    #[test]
    fn arm_array_fields_reject_unsupported_element_layouts() {
        for elem in [
            Typ::Void,
            Typ::Named("Unknown".into()),
            Typ::Array(Box::new(Typ::Int)),
            Typ::Vector(Box::new(Typ::Int)),
            Typ::Generic("T".into()),
        ] {
            let structs = HashMap::from([(
                "Holder".into(),
                vec![("items".into(), Typ::Array(Box::new(elem)))],
            )]);
            assert!(arm_fields(&structs, "Holder").is_err());
        }
    }

    #[test]
    fn x86_vector_fields_are_pointers_in_nested_layouts() {
        let structs = HashMap::from([
            (
                "Bag".into(),
                vec![("items".into(), Typ::Vector(Box::new(Typ::Int)))],
            ),
            (
                "Outer".into(),
                vec![
                    ("id".into(), Typ::Int),
                    ("bag".into(), Typ::Named("Bag".into())),
                ],
            ),
        ]);
        assert_eq!(
            x86_fields(&structs, "Outer").unwrap(),
            vec![
                ("id".into(), Typ::Int),
                ("bag.items".into(), Typ::Vector(Box::new(Typ::Int))),
            ]
        );
        assert!(scalar_fields(&structs, "Outer").is_err());
    }
}

#[cfg(test)]
mod flat_record_admission_tests {
    use super::*;

    #[test]
    fn flat_admission_does_not_inherit_recursive_scalar_flattening() {
        let schemas = HashMap::from([
            ("Leaf".into(), vec![("value".into(), Typ::Int)]),
            (
                "Outer".into(),
                vec![("leaf".into(), Typ::Named("Leaf".into()))],
            ),
            ("Empty".into(), vec![]),
            (
                "Duplicate".into(),
                vec![("value".into(), Typ::Int), ("value".into(), Typ::Bool)],
            ),
            (
                "Array".into(),
                vec![("values".into(), Typ::Array(Box::new(Typ::Int)))],
            ),
            (
                "Vector".into(),
                vec![("values".into(), Typ::Vector(Box::new(Typ::Int)))],
            ),
        ]);
        assert_eq!(
            flat_record_fields(&schemas, "Leaf").unwrap(),
            vec![("value".into(), Typ::Int)]
        );
        assert_eq!(
            scalar_fields(&schemas, "Outer").unwrap(),
            vec![("leaf.value".into(), Typ::Int)]
        );
        for name in ["Outer", "Empty", "Duplicate", "Array", "Vector", "Unknown"] {
            assert!(flat_record_fields(&schemas, name).is_err(), "{name}");
        }
    }

    #[test]
    fn local_record_array_layout_permits_finite_tagged_children_and_refuses_others() {
        let shared_e2 = crate::core_ir::rust_references::value_type(
            crate::core_ir::rust_references::SHARED_VALUE,
            Typ::Named("E2".into()),
        )
        .unwrap();
        let boxed_e2 = crate::core_ir::rust_boxes::address(Typ::Named("E2".into()));
        let boxed_int = crate::core_ir::rust_boxes::address(Typ::Int);
        let mut schemas = HashMap::from([
            (
                "E2".into(),
                vec![
                    ("__discriminant".into(), Typ::Int),
                    ("V_0".into(), Typ::String),
                ],
            ),
            ("UnitEnum".into(), vec![("__discriminant".into(), Typ::Int)]),
            (
                "E".into(),
                vec![
                    ("__discriminant".into(), Typ::Int),
                    ("U_0".into(), Typ::String),
                    ("F_0".into(), Typ::Named("E2".into())),
                ],
            ),
            (
                "Diamond".into(),
                vec![
                    ("__discriminant".into(), Typ::Int),
                    ("Left_0".into(), Typ::Named("E2".into())),
                    ("Right_0".into(), Typ::Named("E2".into())),
                    ("Flag_0".into(), Typ::Named("UnitEnum".into())),
                ],
            ),
            (
                "Deep".into(),
                vec![
                    ("__discriminant".into(), Typ::Int),
                    ("Outer_0".into(), Typ::Named("E".into())),
                ],
            ),
            ("Plain".into(), vec![("x".into(), Typ::Int)]),
            (
                "PlainWithEnum".into(),
                vec![("inner".into(), Typ::Named("E2".into()))],
            ),
            (
                "EnumWithPlain".into(),
                vec![
                    ("__discriminant".into(), Typ::Int),
                    ("P_0".into(), Typ::Named("Plain".into())),
                ],
            ),
            (
                "EnumWithRef".into(),
                vec![
                    ("__discriminant".into(), Typ::Int),
                    ("R_0".into(), shared_e2),
                    ("F_0".into(), Typ::Named("E2".into())),
                ],
            ),
            (
                "EnumWithBoxedChild".into(),
                vec![
                    ("__discriminant".into(), Typ::Int),
                    ("B_0".into(), boxed_e2),
                    ("F_0".into(), Typ::Named("E2".into())),
                ],
            ),
            (
                "EnumWithBoxedInt".into(),
                vec![
                    ("__discriminant".into(), Typ::Int),
                    ("B_0".into(), boxed_int),
                    ("F_0".into(), Typ::Named("E2".into())),
                ],
            ),
            (
                "EnumWithArray".into(),
                vec![
                    ("__discriminant".into(), Typ::Int),
                    ("A_0".into(), Typ::Array(Box::new(Typ::Int))),
                ],
            ),
            (
                "EnumWithVec".into(),
                vec![
                    ("__discriminant".into(), Typ::Int),
                    ("V_0".into(), Typ::Vector(Box::new(Typ::Int))),
                ],
            ),
            (
                "SelfRec".into(),
                vec![
                    ("__discriminant".into(), Typ::Int),
                    ("Next_0".into(), Typ::Named("SelfRec".into())),
                ],
            ),
            (
                "MutA".into(),
                vec![
                    ("__discriminant".into(), Typ::Int),
                    ("B_0".into(), Typ::Named("MutB".into())),
                ],
            ),
            (
                "MutB".into(),
                vec![
                    ("__discriminant".into(), Typ::Int),
                    ("A_0".into(), Typ::Named("MutA".into())),
                ],
            ),
            (
                "EnumWithUnknown".into(),
                vec![
                    ("__discriminant".into(), Typ::Int),
                    ("M_0".into(), Typ::Named("Missing".into())),
                ],
            ),
        ]);

        let expected_e = vec![
            ("__discriminant".into(), Typ::Int),
            ("U_0".into(), Typ::String),
            ("F_0.__discriminant".into(), Typ::Int),
            ("F_0.V_0".into(), Typ::String),
        ];
        assert_eq!(
            local_record_array_fields(&schemas, "E").unwrap(),
            expected_e
        );
        assert_eq!(scalar_fields(&schemas, "E").unwrap(), expected_e);
        assert_eq!(arm_fields(&schemas, "E").unwrap(), expected_e);
        assert_eq!(x86_fields(&schemas, "E").unwrap(), expected_e);
        assert!(flat_record_fields(&schemas, "E").is_err());

        let Typ::Named(option) = crate::core_ir::rust_options::typ(Typ::Named("E2".into())) else {
            unreachable!()
        };
        let fields = crate::core_ir::rust_options::fields(&option).unwrap();
        schemas.insert(option.clone(), fields.clone());
        schemas.insert("Lookalike".into(), fields);
        assert_eq!(
            local_record_array_fields(&schemas, &option).unwrap(),
            vec![
                ("tag".into(), Typ::Bool),
                ("value.__discriminant".into(), Typ::Int),
                ("value.V_0".into(), Typ::String),
            ]
        );
        assert!(flat_record_fields(&schemas, &option).is_err());
        assert!(local_record_array_fields(&schemas, "Lookalike").is_err());

        for valid in ["Plain", "E2", "UnitEnum", "Diamond", "Deep"] {
            assert_eq!(
                local_record_array_fields(&schemas, valid).unwrap(),
                scalar_fields(&schemas, valid).unwrap(),
                "{valid}"
            );
        }

        for rejected in [
            "PlainWithEnum",
            "EnumWithPlain",
            "EnumWithRef",
            "EnumWithBoxedChild",
            "EnumWithBoxedInt",
            "EnumWithArray",
            "EnumWithVec",
            "SelfRec",
            "MutA",
            "MutB",
            "EnumWithUnknown",
            "Missing",
        ] {
            assert!(
                local_record_array_fields(&schemas, rejected).is_err(),
                "{rejected}"
            );
        }
    }
}
