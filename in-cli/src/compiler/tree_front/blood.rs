//! Scalar Blood, using Anomaly's Tree-sitter grammar. Never discard recovered
//! syntax or effect clauses: the shared extractor otherwise permits partial files.
use super::extract::node_txt;
use crate::core_ir::{Decl, Expr, Stmt, Typ};
use std::collections::HashMap;
use tree_sitter::Node;

fn error(n: Node<'_>, reason: &str) -> String {
    let p = n.start_position();
    format!(
        "Blood {}:{}: {reason} ({})",
        p.row + 1,
        p.column + 1,
        n.kind()
    )
}

fn children(n: Node<'_>) -> Vec<Node<'_>> {
    n.named_children(&mut n.walk())
        .filter(|c| !c.is_extra())
        .collect()
}

fn field<'a>(n: Node<'a>, name: &str) -> Result<Node<'a>, String> {
    n.child_by_field_name(name)
        .ok_or_else(|| error(n, &format!("expected {name}")))
}

fn scalar(src: &[u8], n: Node<'_>) -> Result<Typ, String> {
    match node_txt(src, n) {
        "i64" => Ok(Typ::Int),
        "bool" => Ok(Typ::Bool),
        _ => Err(error(n, "unsupported type; expected i64 or bool")),
    }
}

// Fold only closed exits whose intermediates also fit the source width.
fn exit_code(src: &[u8], n: Node<'_>, depth: usize) -> Result<u8, String> {
    if depth > 64 {
        return Err(error(n, "u8 exit expression too deep"));
    }
    match (n.kind(), children(n).as_slice()) {
        ("primary", [inner]) if n.child_count() == 1 => exit_code(src, *inner, depth + 1),
        ("tuple_expr", [inner]) if n.child_count() == 3 => exit_code(src, *inner, depth + 1),
        ("number", []) => {
            let text = node_txt(src, n);
            text.strip_suffix("u8")
                .unwrap_or(text)
                .parse::<u8>()
                .map_err(|_| error(n, "expected literal u8 exit code"))
        }
        ("binary_expr", [left, right]) => {
            let a = exit_code(src, *left, depth + 1)?;
            let b = exit_code(src, *right, depth + 1)?;
            match n
                .children(&mut n.walk())
                .find(|c| !c.is_named())
                .map(|c| c.kind())
            {
                Some("+") => a.checked_add(b),
                Some("-") => a.checked_sub(b),
                Some("*") => a.checked_mul(b),
                _ => return Err(error(n, "unsupported u8 exit operator")),
            }
            .ok_or_else(|| error(n, "exit arithmetic outside u8 range"))
        }
        _ => Err(error(n, "expected constant u8 exit expression")),
    }
}

struct Function<'a> {
    src: &'a [u8],
    functions: &'a HashMap<String, (Vec<Typ>, Typ)>,
    locals: HashMap<String, Typ>,
}

impl Function<'_> {
    fn expr(&self, n: Node<'_>) -> Result<(Expr, Typ), String> {
        let src = self.src;
        let text = node_txt(src, n);
        let parts = children(n);
        match (n.kind(), parts.as_slice()) {
            ("primary" | "argument", [inner]) if n.child_count() == 1 => self.expr(*inner),
            ("tuple_expr", [inner]) if n.child_count() == 3 => self.expr(*inner),
            ("number", []) => text
                .strip_suffix("i64")
                .unwrap_or(text)
                .parse::<i64>()
                .map(|v| (Expr::IntLit(v), Typ::Int))
                .map_err(|_| error(n, "expected decimal i64")),
            ("boolean", []) => Ok((Expr::BoolLit(text == "true"), Typ::Bool)),
            ("path", [_]) => self
                .locals
                .get(text)
                .cloned()
                .map(|ty| (Expr::Ident(text.into()), ty))
                .ok_or_else(|| error(n, "unknown local")),
            ("unary_expr", [inner]) => {
                let (expr, ty) = self.expr(*inner)?;
                let op = n.child(0).unwrap().kind();
                if !matches!((op, &ty), ("-", Typ::Int) | ("!", Typ::Bool)) {
                    return Err(error(n, "unsupported unary operation"));
                }
                Ok((
                    Expr::Unary {
                        op: op.into(),
                        expr: Box::new(expr),
                    },
                    ty,
                ))
            }
            ("binary_expr", [left, right]) => {
                let (lhs, a) = self.expr(*left)?;
                let (rhs, b) = self.expr(*right)?;
                let op = n
                    .children(&mut n.walk())
                    .find(|c| !c.is_named())
                    .unwrap()
                    .kind();
                let ty = match op {
                    "==" | "!=" if a == b => Typ::Bool,
                    "<" | "<=" | ">" | ">=" if a == Typ::Int && a == b => Typ::Bool,
                    "+" | "-" | "*" | "&" | "|" | "^" if a == Typ::Int && a == b => Typ::Int,
                    _ => return Err(error(n, "unsupported binary operation or operand types")),
                };
                Ok((
                    Expr::Binary {
                        op: op.into(),
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    },
                    ty,
                ))
            }
            ("call_expr", [function, arguments @ ..]) => {
                let name = node_txt(src, *function);
                let (params, ret) = self
                    .functions
                    .get(name)
                    .ok_or_else(|| error(*function, "unknown function"))?;
                if params.len() != arguments.len() || self.locals.contains_key(name) {
                    return Err(error(n, "invalid direct call"));
                }
                let mut args = Vec::new();
                for (arg, expected) in arguments.iter().zip(params) {
                    let (value, ty) = self.expr(*arg)?;
                    if ty != *expected {
                        return Err(error(*arg, "argument type mismatch"));
                    }
                    args.push(value);
                }
                Ok((
                    Expr::Call {
                        callee: Box::new(Expr::Ident(name.into())),
                        args,
                    },
                    ret.clone(),
                ))
            }
            _ => Err(error(n, "unsupported expression")),
        }
    }

    fn body(&mut self, block: Node<'_>, ret: &Typ, exit_byte: bool) -> Result<Vec<Stmt>, String> {
        let statements = children(block);
        let mut body = Vec::new();
        let mut bound = Vec::new();
        for (index, statement) in statements.iter().enumerate() {
            if statement.kind() != "statement" {
                return Err(error(*statement, "unsupported block header"));
            }
            let [n] = children(*statement)[..] else {
                return Err(error(*statement, "expected statement"));
            };
            if index + 1 < statements.len() {
                if n.kind() != "let_statement" || n.child_by_field_name("otherwise").is_some() {
                    return Err(error(n, "expected simple let before tail expression"));
                }
                let pattern = field(n, "pattern")?;
                let name = node_txt(self.src, pattern);
                if !identifier(name) || self.locals.contains_key(name) {
                    return Err(error(pattern, "expected fresh local name"));
                }
                let (value, ty) = self.expr(field(n, "value")?)?;
                if let Some(t) = n.child_by_field_name("type")
                    && scalar(self.src, t)? != ty
                {
                    return Err(error(t, "local type mismatch"));
                }
                self.locals.insert(name.into(), ty.clone());
                bound.push(name);
                body.push(Stmt::Let(name.into(), Some(ty), value));
            } else if n.kind() == "if_expr" {
                let (cond, ty) = self.expr(field(n, "condition")?)?;
                if ty != Typ::Bool {
                    return Err(error(n, "expected boolean condition"));
                }
                body.push(Stmt::If {
                    cond,
                    then_body: self.body(field(n, "then")?, ret, exit_byte)?,
                    else_body: self.body(field(n, "else")?, ret, exit_byte)?,
                });
            } else {
                let value = if n.kind() == "return_expr" {
                    n.named_child(0)
                        .ok_or_else(|| error(n, "expected return value"))?
                } else {
                    n
                };
                let result = if exit_byte {
                    Expr::IntLit(exit_code(self.src, value, 0)?.into())
                } else {
                    let (expr, ty) = self.expr(value)?;
                    if ty != *ret {
                        return Err(error(value, "return type mismatch"));
                    }
                    expr
                };
                body.push(Stmt::Return(Some(result)));
            }
        }
        for name in bound {
            self.locals.remove(name);
        }
        if body.is_empty() {
            return Err(error(block, "missing return value"));
        }
        Ok(body)
    }
}

fn identifier(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub(super) fn extract_blood(
    src: &[u8],
    root: Node<'_>,
    namespace: &mut Option<String>,
) -> Result<Vec<Decl>, String> {
    if root.has_error() {
        let mut bad = root;
        while let Some(child) = bad.children(&mut bad.walk()).find(|c| c.has_error()) {
            bad = child;
        }
        return Err(error(bad, "syntax error"));
    }
    let mut functions = HashMap::new();
    let mut items = Vec::new();
    for item in children(root) {
        if item.kind() == "namespace_item" && items.is_empty() && namespace.is_none() {
            *namespace = Some(
                children(item)
                    .iter()
                    .map(|n| node_txt(src, *n))
                    .collect::<Vec<_>>()
                    .join("."),
            );
            continue;
        }
        if item.kind() != "fn_item" {
            return Err(error(item, "unsupported declaration"));
        }
        let name = node_txt(src, field(item, "name")?);
        for part in children(item) {
            if !matches!(
                part.kind(),
                "visibility" | "identifier" | "parameters" | "scalar_type" | "block"
            ) {
                return Err(error(part, "unsupported function clause or type"));
            }
        }
        if !identifier(name)
            || item
                .children_by_field_name("name", &mut item.walk())
                .count()
                != 1
        {
            return Err(error(item, "expected unqualified function name"));
        }
        let mut params = Vec::new();
        for p in children(field(item, "parameters")?) {
            let param = node_txt(src, field(p, "name")?);
            if p.child_count() != 3 || !identifier(param) || params.iter().any(|(n, _)| n == param)
            {
                return Err(error(p, "expected unique plain parameter"));
            }
            params.push((param.to_owned(), scalar(src, field(p, "type")?)?));
        }
        let result = field(item, "return")?;
        let exit_byte = name == "main" && node_txt(src, result) == "u8";
        if name == "main" && !params.is_empty() {
            return Err(error(item, "expected parameterless main"));
        }
        let ret = if exit_byte {
            Typ::Int
        } else {
            scalar(src, result)?
        };
        let types = params.iter().map(|(_, ty)| ty.clone()).collect();
        if functions
            .insert(name.to_owned(), (types, ret.clone()))
            .is_some()
        {
            return Err(error(item, "duplicate function"));
        }
        items.push((name, params, ret, exit_byte, field(item, "body")?));
    }
    items
        .into_iter()
        .map(|(name, params, ret, exit_byte, block)| {
            let mut function = Function {
                src,
                functions: &functions,
                locals: params.iter().cloned().collect(),
            };
            let body = function.body(block, &ret, exit_byte)?;
            Ok(Decl::Function {
                name: name.into(),
                params,
                ret,
                body,
                type_params: vec![],
            })
        })
        .collect()
}
