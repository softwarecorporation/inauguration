//! JavaScript that an npm dependency contributes to an `.in` program.
//!
//! Inauguration compiles the package itself. Its JavaScript front lowers the
//! package entry to Core IR, and every function whose types can be proven is
//! compiled into the same program as the `.in` functions that call it. No
//! other program runs the JavaScript.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::core_ir::{Decl, Expr, Stmt, Typ};
use crate::core_opt::{map_decl_exprs_mut, map_stmt_exprs_mut};
use crate::in_lang_parse::validate::{type_known, validate_stmt_types};

/// Parameter types and the return type of a function the package compiles to.
type Signature = (Vec<Typ>, Typ);

/// Compile the functions an npm package offers to the `.in` module that
/// imports it. `caller_decls` are that module's own declarations.
///
/// A function that cannot be compiled is left out, and a program that calls
/// it fails here, before anything runs.
pub fn npm_package_functions(
    install_path: &Path,
    package: &str,
    caller_decls: &[Decl],
) -> Result<Vec<Decl>, String> {
    let entry = entry_path(install_path)?;
    let entry_name = entry
        .strip_prefix(install_path)
        .unwrap_or(&entry)
        .display()
        .to_string();
    let module = crate::compiler::tree_front::parse_javascript_package(&entry)
        .map_err(|error| format!("entry `{entry_name}`: {error}"))?;
    let functions: Vec<Decl> = module
        .decls
        .into_iter()
        .filter(|decl| matches!(decl, Decl::Function { .. }))
        .collect();
    let entry_functions: HashSet<String> = functions
        .iter()
        .filter_map(|decl| function_name(decl).map(str::to_string))
        .collect();
    let prefix = crate::package_discover::sanitize_symbol_component(package);

    // A function can be typed only once the functions it calls are typed, so
    // compile again until no further function resolves.
    let mut signatures: HashMap<String, Signature> = HashMap::new();
    let mut compiled: Vec<Decl> = Vec::new();
    let mut refused: HashMap<String, String> = HashMap::new();
    let mut pending = functions;
    while !pending.is_empty() {
        let mut waiting = Vec::new();
        let mut resolved = 0;
        for decl in pending {
            let name = function_name(&decl).unwrap_or_default().to_string();
            match compile_function(&decl, &entry_functions, &signatures) {
                Ok(done) => {
                    refused.remove(&name);
                    signatures.insert(name, done.signature);
                    compiled.push(done.decl);
                    resolved += 1;
                }
                Err(reason) => {
                    refused.insert(name, reason);
                    waiting.push(decl);
                }
            }
        }
        pending = waiting;
        if resolved == 0 {
            break;
        }
    }

    // Each function is called as `<package>_<function>`, also by its siblings.
    let renamed: HashMap<String, String> = compiled
        .iter()
        .filter_map(|decl| {
            let name = function_name(decl)?;
            Some((name.to_string(), format!("{prefix}_{name}")))
        })
        .collect();
    map_decl_exprs_mut(&mut compiled, &mut |expr| {
        let Expr::Call { callee, .. } = expr else {
            return;
        };
        let Expr::Ident(name) = callee.as_mut() else {
            return;
        };
        if let Some(qualified) = renamed.get(name.as_str()) {
            *name = qualified.clone();
        }
    });
    for decl in &mut compiled {
        if let Decl::Function { name, .. } = decl
            && let Some(qualified) = renamed.get(name.as_str())
        {
            *name = qualified.clone();
        }
    }

    let refused: HashMap<String, String> = refused
        .into_iter()
        .map(|(name, reason)| (format!("{prefix}_{name}"), reason))
        .collect();
    for decl in caller_decls.iter().chain(compiled.iter()) {
        let Decl::Function {
            name: caller, body, ..
        } = decl
        else {
            continue;
        };
        let mut called = None;
        for stmt in body {
            let mut scanned = stmt.clone();
            map_stmt_exprs_mut(&mut scanned, &mut |expr| {
                let Expr::Call { callee, .. } = expr else {
                    return;
                };
                let Expr::Ident(name) = callee.as_ref() else {
                    return;
                };
                if called.is_none() && refused.contains_key(name.as_str()) {
                    called = Some(name.clone());
                }
            });
        }
        if let Some(called) = called {
            return Err(format!(
                "`{caller}` calls `{called}`, which Inauguration cannot compile: {}",
                refused[&called]
            ));
        }
    }
    Ok(compiled)
}

/// The file a CommonJS package loads first: `main`, else `index.js`.
fn entry_path(install_path: &Path) -> Result<PathBuf, String> {
    let main = std::fs::read_to_string(install_path.join("package.json"))
        .ok()
        .and_then(|source| serde_json::from_str::<serde_json::Value>(&source).ok())
        .and_then(|manifest| {
            manifest
                .get("main")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "index.js".to_string());
    let entry = install_path.join(&main);
    entry.is_file().then_some(entry).ok_or_else(|| {
        format!(
            "the package has no entry `{main}` in {}",
            install_path.display()
        )
    })
}

fn function_name(decl: &Decl) -> Option<&str> {
    match decl {
        Decl::Function { name, .. } => Some(name),
        _ => None,
    }
}

struct CompiledFunction {
    decl: Decl,
    signature: Signature,
}

/// Give a lowered function the types `.in` can call it with, or say what stops
/// it. Nothing is defaulted: a parameter the body does not tie to one type is
/// refused, and so is a call to anything this package did not compile.
fn compile_function(
    decl: &Decl,
    entry_functions: &HashSet<String>,
    signatures: &HashMap<String, Signature>,
) -> Result<CompiledFunction, String> {
    let Decl::Function {
        name, params, body, ..
    } = decl
    else {
        return Err("is not a function".to_string());
    };
    if body.is_empty() {
        return Err("it has no body".to_string());
    }
    if let Some(marker) = first_marker(body) {
        return Err(
            match marker.strip_prefix(crate::core_ir::UNSUPPORTED_SYNTAX) {
                Some(kind) => format!("it uses {kind}, which Inauguration does not compile"),
                None => format!("it uses JavaScript Inauguration does not compile (`{marker}`)"),
            },
        );
    }
    if let Some(reason) = unresolvable_call(body, entry_functions, signatures) {
        return Err(reason);
    }
    if let Some(name) = unbound_name(body, params, signatures) {
        return Err(format!(
            "it uses `{name}`, which is not defined in this package"
        ));
    }

    // The front has already made a parameter that builds strings a String.
    // Every other parameter takes the one type its uses agree on.
    let mut decided: HashMap<String, Typ> = params
        .iter()
        .filter(|(_, typ)| *typ == Typ::String)
        .cloned()
        .collect();
    // The local types of the last pass type the `return` expressions.
    let mut locals;
    loop {
        let mut usage = Usage {
            constraints: HashMap::new(),
            signatures,
            mismatch: None,
        };
        let mut env = decided.clone();
        inspect_stmts(body, &mut env, &mut usage);
        if let Some(mismatch) = usage.mismatch {
            return Err(mismatch);
        }
        let mut newly_decided = Vec::new();
        for (param, _) in params {
            let Some(required) = usage.constraints.get(param) else {
                continue;
            };
            let mut types = required.clone();
            types.extend(decided.get(param).cloned());
            match join(&types) {
                Err(conflict) => {
                    return Err(format!("it uses parameter `{param}` as both {conflict}"));
                }
                Ok(Some(typ)) if !decided.contains_key(param) => {
                    newly_decided.push((param.clone(), typ));
                }
                Ok(_) => {}
            }
        }
        locals = env;
        if newly_decided.is_empty() {
            break;
        }
        decided.extend(newly_decided);
    }
    let mut typed_params = Vec::with_capacity(params.len());
    for (param, _) in params {
        let Some(typ) = decided.get(param) else {
            return Err(format!(
                "the type of parameter `{param}` cannot be inferred"
            ));
        };
        typed_params.push((param.clone(), typ.clone()));
    }
    let ret = return_type(body, &locals, signatures)?;

    let structs = HashSet::<&str>::new();
    if !type_known(&structs, &ret)
        || typed_params
            .iter()
            .any(|(_, typ)| !type_known(&structs, typ))
    {
        return Err("it uses a type `.in` does not have".to_string());
    }
    let no_structs = HashMap::new();
    for stmt in body {
        validate_stmt_types(name, &structs, &no_structs, stmt)
            .map_err(|error| format!("it does not compile as `.in`: {error}"))?;
    }
    let signature = (
        typed_params.iter().map(|(_, typ)| typ.clone()).collect(),
        ret.clone(),
    );
    Ok(CompiledFunction {
        decl: Decl::Function {
            name: name.clone(),
            params: typed_params,
            ret,
            body: body.clone(),
            type_params: vec![],
        },
        signature,
    })
}

/// The first compiler marker in a body. The JavaScript front writes one for
/// every construct it refuses, such as a statement it cannot lower.
fn first_marker(body: &[Stmt]) -> Option<String> {
    let mut marker = None;
    for stmt in body {
        let mut scanned = stmt.clone();
        map_stmt_exprs_mut(&mut scanned, &mut |expr| {
            if let Expr::Ident(name) = expr
                && name.starts_with('#')
                && marker.is_none()
            {
                marker = Some(name.clone());
            }
        });
    }
    marker
}

/// The first call in `body` that does not reach a function this package compiled.
fn unresolvable_call(
    body: &[Stmt],
    entry_functions: &HashSet<String>,
    signatures: &HashMap<String, Signature>,
) -> Option<String> {
    let mut reason = None;
    for stmt in body {
        let mut scanned = stmt.clone();
        map_stmt_exprs_mut(&mut scanned, &mut |expr| {
            if reason.is_some() {
                return;
            }
            let Expr::Call { callee, args } = expr else {
                return;
            };
            let Expr::Ident(name) = callee.as_ref() else {
                reason = Some(
                    "it calls a method or a computed function, which Inauguration cannot resolve"
                        .to_string(),
                );
                return;
            };
            let Some((param_types, _)) = signatures.get(name.as_str()) else {
                reason = Some(if entry_functions.contains(name.as_str()) {
                    format!("it calls `{name}`, which Inauguration cannot compile")
                } else {
                    format!("it calls `{name}`, which is not defined in this package")
                });
                return;
            };
            if args.len() != param_types.len() {
                reason = Some(format!(
                    "it calls `{name}` with {} arguments where `{name}` takes {}",
                    args.len(),
                    param_types.len()
                ));
            }
        });
        if reason.is_some() {
            return reason;
        }
    }
    reason
}

/// The first name a body uses that nothing defines: a variable from outside
/// the function, or an assignment to one.
fn unbound_name(
    body: &[Stmt],
    params: &[(String, Typ)],
    signatures: &HashMap<String, Signature>,
) -> Option<String> {
    let mut statements = Vec::new();
    collect_stmts(body, &mut statements);
    let bound: HashSet<&str> = params
        .iter()
        .map(|(name, _)| name.as_str())
        .chain(signatures.keys().map(String::as_str))
        .chain(statements.iter().filter_map(|stmt| match stmt {
            Stmt::Let(name, _, _) => Some(name.as_str()),
            _ => None,
        }))
        .collect();
    let mut unbound = None;
    for stmt in statements {
        if let Stmt::Assign(name, _) = stmt
            && !bound.contains(name.as_str())
        {
            return Some(name.clone());
        }
        let mut scanned = stmt.clone();
        map_stmt_exprs_mut(&mut scanned, &mut |expr| {
            if let Expr::Ident(name) = expr
                && unbound.is_none()
                && !bound.contains(name.as_str())
            {
                unbound = Some(name.clone());
            }
        });
        if unbound.is_some() {
            return unbound;
        }
    }
    None
}

fn collect_stmts<'a>(stmts: &'a [Stmt], out: &mut Vec<&'a Stmt>) {
    for stmt in stmts {
        out.push(stmt);
        match stmt {
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_stmts(then_body, out);
                collect_stmts(else_body, out);
            }
            Stmt::Loop { body, .. } => collect_stmts(body, out),
            Stmt::Match { arms, .. } => {
                for arm in arms {
                    collect_stmts(&arm.body, out);
                }
            }
            Stmt::Try { body, catches } => {
                collect_stmts(body, out);
                for catch in catches {
                    collect_stmts(&catch.body, out);
                }
            }
            _ => {}
        }
    }
}

/// What a body requires of its parameters, read with the types known so far.
struct Usage<'a> {
    constraints: HashMap<String, Vec<Typ>>,
    signatures: &'a HashMap<String, Signature>,
    /// The first place the body passes one type where a call expects another.
    mismatch: Option<String>,
}

/// Read every statement in order, so a local has the type of its initializer.
fn inspect_stmts(stmts: &[Stmt], env: &mut HashMap<String, Typ>, usage: &mut Usage<'_>) {
    for stmt in stmts {
        let mut scanned = stmt.clone();
        map_stmt_exprs_mut(&mut scanned, &mut |expr| note(expr, env, usage));
        match stmt {
            Stmt::Let(name, annotation, init) => {
                let typ = annotation
                    .clone()
                    .or_else(|| type_of(init, env, usage.signatures));
                if let Some(typ) = typ {
                    env.insert(name.clone(), typ);
                } else {
                    env.remove(name);
                }
            }
            Stmt::If { cond, .. }
            | Stmt::Loop {
                cond: Some(cond), ..
            } => {
                require(cond, Typ::Bool, usage);
            }
            _ => {}
        }
    }
}

/// Tie each bare parameter in `expr` to the type the expression needs from it.
fn note(expr: &Expr, env: &HashMap<String, Typ>, usage: &mut Usage<'_>) {
    match expr {
        Expr::Unary { op, expr: value } if op == "!" => require(value, Typ::Bool, usage),
        Expr::Binary { op, lhs, rhs } => {
            for (value, other) in [(lhs.as_ref(), rhs.as_ref()), (rhs.as_ref(), lhs.as_ref())] {
                let Expr::Ident(name) = value else {
                    continue;
                };
                let Some(other) = type_of(other, env, usage.signatures) else {
                    continue;
                };
                if let Some(required) = operand_requires(op, &other) {
                    usage
                        .constraints
                        .entry(name.clone())
                        .or_default()
                        .push(required);
                }
            }
        }
        Expr::Call { callee, args } => {
            let Expr::Ident(callee) = callee.as_ref() else {
                return;
            };
            let Some((param_types, _)) = usage.signatures.get(callee.as_str()) else {
                return;
            };
            for (arg, param) in args.iter().zip(param_types) {
                let Expr::Ident(name) = arg else {
                    if let Some(actual) = type_of(arg, env, usage.signatures)
                        && actual != *param
                        && usage.mismatch.is_none()
                    {
                        usage.mismatch = Some(format!(
                            "it passes {} where `{callee}` expects {}",
                            type_name(&actual),
                            type_name(param)
                        ));
                    }
                    continue;
                };
                usage
                    .constraints
                    .entry(name.clone())
                    .or_default()
                    .push(param.clone());
            }
        }
        _ => {}
    }
}

/// Record that a bare parameter is used where `typ` is expected.
fn require(value: &Expr, typ: Typ, usage: &mut Usage<'_>) {
    if let Expr::Ident(name) = value {
        usage.constraints.entry(name.clone()).or_default().push(typ);
    }
}

/// The type a binary operator needs from one operand once the other has a
/// known type. `+` builds a string beside a string and a number beside a
/// number; arithmetic and order comparisons need numbers; `&&` and `||`
/// need booleans.
fn operand_requires(op: &str, other: &Typ) -> Option<Typ> {
    let integer = matches!(other, Typ::Int | Typ::Bool);
    match op {
        "+" if *other == Typ::String => Some(Typ::String),
        // JavaScript `/` is floating point and `%` on integers keeps the sign of the dividend.
        "/" if *other == Typ::Float => Some(Typ::Float),
        "%" if integer => Some(Typ::Int),
        "+" | "-" | "*" | "<" | ">" | "<=" | ">=" if *other == Typ::Float => Some(Typ::Float),
        "+" | "-" | "*" | "<" | ">" | "<=" | ">=" if integer => Some(Typ::Int),
        "&&" | "||" if *other == Typ::Bool => Some(Typ::Bool),
        _ => None,
    }
}

/// The type of an expression whose every operand already has one.
fn type_of(
    expr: &Expr,
    env: &HashMap<String, Typ>,
    signatures: &HashMap<String, Signature>,
) -> Option<Typ> {
    match expr {
        Expr::IntLit(_) => Some(Typ::Int),
        Expr::FloatLit(_) => Some(Typ::Float),
        Expr::BoolLit(_) => Some(Typ::Bool),
        Expr::StringLit(_) => Some(Typ::String),
        Expr::Ident(name) => env.get(name).cloned(),
        Expr::Unary { op, expr } => match op.as_str() {
            "!" => Some(Typ::Bool),
            "-" => type_of(expr, env, signatures).and_then(numeric_type),
            _ => None,
        },
        Expr::Binary { op, lhs, rhs } => binary_type(
            op,
            type_of(lhs, env, signatures),
            type_of(rhs, env, signatures),
        ),
        Expr::Call { callee, args } => {
            let Expr::Ident(name) = callee.as_ref() else {
                return None;
            };
            let (param_types, ret) = signatures.get(name.as_str())?;
            (args.len() == param_types.len()).then(|| ret.clone())
        }
        _ => None,
    }
}

fn numeric_type(typ: Typ) -> Option<Typ> {
    match typ {
        Typ::Int | Typ::Bool => Some(Typ::Int),
        Typ::Float => Some(Typ::Float),
        _ => None,
    }
}

fn binary_type(op: &str, lhs: Option<Typ>, rhs: Option<Typ>) -> Option<Typ> {
    let (lhs, rhs) = (lhs?, rhs?);
    let number = |typ: &Typ| matches!(typ, Typ::Int | Typ::Float | Typ::Bool);
    let integer = |typ: &Typ| matches!(typ, Typ::Int | Typ::Bool);
    match op {
        "+" if lhs == Typ::String && rhs == Typ::String => Some(Typ::String),
        "+" | "-" | "*" => (number(&lhs) && number(&rhs)).then(|| {
            if lhs == Typ::Float || rhs == Typ::Float {
                Typ::Float
            } else {
                Typ::Int
            }
        }),
        // JavaScript division is floating point, and its remainder keeps the sign of the dividend.
        "/" if lhs == Typ::Float && rhs == Typ::Float => Some(Typ::Float),
        "%" if integer(&lhs) && integer(&rhs) => Some(Typ::Int),
        // Strings compare for order only through the methods of a JS runtime.
        "<" | ">" | "<=" | ">=" => (number(&lhs) && number(&rhs)).then_some(Typ::Bool),
        "==" | "!=" | "===" | "!==" | "&&" | "||" => Some(Typ::Bool),
        _ => None,
    }
}

/// One type that satisfies every use, or the conflict between two of them.
fn join(types: &[Typ]) -> Result<Option<Typ>, String> {
    let text = types.contains(&Typ::String);
    let number = types
        .iter()
        .any(|typ| matches!(typ, Typ::Int | Typ::Float | Typ::Bool));
    if text && number {
        return Err("String and a number".to_string());
    }
    if text {
        return Ok(Some(Typ::String));
    }
    if types.contains(&Typ::Float) {
        return Ok(Some(Typ::Float));
    }
    if types.contains(&Typ::Int) {
        return Ok(Some(Typ::Int));
    }
    Ok(number.then_some(Typ::Bool))
}

/// The one type every `return` in the body yields. A body that can finish
/// without returning, or that returns more than one type, is refused.
fn return_type(
    body: &[Stmt],
    env: &HashMap<String, Typ>,
    signatures: &HashMap<String, Signature>,
) -> Result<Typ, String> {
    let mut returned = Vec::new();
    collect_returns(body, &mut returned);
    if returned.iter().all(Option::is_none) {
        return Ok(Typ::Void);
    }
    if returned.iter().any(Option::is_none) {
        return Err("it returns a value on some paths and none on others".to_string());
    }
    if !matches!(body.last(), Some(Stmt::Return(Some(_)))) {
        return Err("it can finish without returning a value".to_string());
    }
    let mut types = Vec::new();
    for expr in returned.into_iter().flatten() {
        let typ = type_of(expr, env, signatures)
            .ok_or_else(|| "its return type cannot be inferred".to_string())?;
        if !types.contains(&typ) {
            types.push(typ);
        }
    }
    match types.as_slice() {
        [typ] => Ok(typ.clone()),
        [] => Err("its return type cannot be inferred".to_string()),
        _ => Err(format!(
            "it returns both {}",
            types
                .iter()
                .map(|typ| type_name(typ))
                .collect::<Vec<_>>()
                .join(" and ")
        )),
    }
}

fn collect_returns<'a>(stmts: &'a [Stmt], returned: &mut Vec<Option<&'a Expr>>) {
    for stmt in stmts {
        match stmt {
            Stmt::Return(value) => returned.push(value.as_ref()),
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_returns(then_body, returned);
                collect_returns(else_body, returned);
            }
            Stmt::Loop { body, .. } => collect_returns(body, returned),
            Stmt::Match { arms, .. } => {
                for arm in arms {
                    collect_returns(&arm.body, returned);
                }
            }
            Stmt::Try { body, catches } => {
                collect_returns(body, returned);
                for catch in catches {
                    collect_returns(&catch.body, returned);
                }
            }
            Stmt::Expr(Expr::Block { body, .. }) => collect_returns(body, returned),
            _ => {}
        }
    }
}

fn type_name(typ: &Typ) -> &'static str {
    match typ {
        Typ::Int => "Int",
        Typ::Float => "Float",
        Typ::Bool => "Bool",
        Typ::String => "String",
        _ => "Void",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn scratch() -> PathBuf {
        // Tests start together, so the clock alone does not name a directory.
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let temp = std::env::temp_dir().join(format!(
            "package-js-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&temp).expect("temp dir");
        std::fs::write(temp.join("package.json"), "{\"main\":\"index.js\"}").expect("manifest");
        temp
    }

    fn compile(entry: &str, callers: &[Decl]) -> Result<Vec<Decl>, String> {
        let temp = scratch();
        std::fs::write(temp.join("index.js"), entry).expect("entry");
        let result = npm_package_functions(&temp, "demo", callers);
        let _ = std::fs::remove_dir_all(&temp);
        result
    }

    /// Each compiled function as `(name, parameter types, return type)`.
    fn signatures(decls: &[Decl]) -> Vec<(String, Vec<Typ>, Typ)> {
        decls
            .iter()
            .filter_map(|decl| match decl {
                Decl::Function {
                    name, params, ret, ..
                } => Some((
                    name.clone(),
                    params.iter().map(|(_, typ)| typ.clone()).collect(),
                    ret.clone(),
                )),
                _ => None,
            })
            .collect()
    }

    /// A `.in` entry whose only statement calls `callee` with one argument.
    fn calling(callee: &str, argument: Expr) -> Decl {
        Decl::Function {
            name: "main".to_string(),
            params: Vec::new(),
            ret: Typ::Int,
            body: vec![Stmt::Return(Some(Expr::Call {
                callee: Box::new(Expr::Ident(callee.to_string())),
                args: vec![argument],
            }))],
            type_params: Vec::new(),
        }
    }

    #[test]
    fn compiles_an_exported_arrow_that_builds_a_string() {
        let decls = compile("exports.greet = name => `hello ${name}`;\n", &[]).expect("compile");
        assert_eq!(
            signatures(&decls),
            vec![("demo_greet".to_string(), vec![Typ::String], Typ::String)]
        );
        let [Decl::Function { body, .. }] = decls.as_slice() else {
            panic!("one function: {decls:?}");
        };
        assert!(
            matches!(
                body.as_slice(),
                [Stmt::Return(Some(Expr::Binary { op, lhs, rhs, .. }))]
                    if op == "+"
                        && matches!(lhs.as_ref(), Expr::StringLit(text) if text == "hello ")
                        && matches!(rhs.as_ref(), Expr::Ident(name) if name == "name")
            ),
            "{body:?}"
        );
    }

    #[test]
    fn infers_each_parameter_from_how_the_body_uses_it() {
        let decls = compile(
            "function abs(n) { if (n < 0) { return -n; } return n; }\n\
             function flag(ok) { return !ok; }\n\
             function share(n) { return n * 0.5; }\n\
             function greeting(name) { return \"hello \" + name; }\n\
             function title(n) { return `Dr ${n}`; }\n\
             function alias(name) { let s = name; return `Dr ${s}`; }\n\
             function ratio(n) { return n / 2.5; }\n\
             function halve(n) { return n / 2; }\n\
             function rest(n) { return n % 0.5; }\n\
             function twice(n) { return helper(n) + helper(n); }\n\
             function helper(n) { return n + 1; }\n",
            &[],
        )
        .expect("compile");
        let found = signatures(&decls);
        for expected in [
            ("demo_abs".to_string(), vec![Typ::Int], Typ::Int),
            ("demo_flag".to_string(), vec![Typ::Bool], Typ::Bool),
            ("demo_share".to_string(), vec![Typ::Float], Typ::Float),
            ("demo_ratio".to_string(), vec![Typ::Float], Typ::Float),
            ("demo_greeting".to_string(), vec![Typ::String], Typ::String),
            ("demo_title".to_string(), vec![Typ::String], Typ::String),
            ("demo_alias".to_string(), vec![Typ::String], Typ::String),
            ("demo_helper".to_string(), vec![Typ::Int], Typ::Int),
            ("demo_twice".to_string(), vec![Typ::Int], Typ::Int),
        ] {
            assert!(found.contains(&expected), "{expected:?} in {found:?}");
        }
        assert_eq!(found.len(), 9, "{found:?}");
        // Integer division and a float remainder would not match JavaScript.
        for refused in ["demo_halve", "demo_rest"] {
            assert!(
                !found.iter().any(|(name, _, _)| name == refused),
                "{refused} in {found:?}"
            );
        }
    }

    #[test]
    fn a_parameter_with_no_inferable_type_is_refused_by_name() {
        for (entry, function, parameter) in [
            ("function id(n) { return n; }\n", "id", "n"),
            ("function add(a, b) { return a + b; }\n", "add", "a"),
        ] {
            let callee = format!("demo_{function}");
            let error = compile(entry, &[calling(&callee, Expr::IntLit(1))])
                .expect_err("a call to it must fail");
            assert!(
                error.contains(&format!("`main` calls `{callee}`")),
                "{error}"
            );
            assert!(
                error.contains(&format!(
                    "the type of parameter `{parameter}` cannot be inferred"
                )),
                "{error}"
            );
            // A program that does not call it still compiles.
            assert!(compile(entry, &[]).expect("unused").is_empty());
        }
        let error = compile(
            "function mix(n) { return (n + \"!\") + (n * 2); }\n",
            &[calling("demo_mix", Expr::StringLit("x".to_string()))],
        )
        .expect_err("conflicting uses");
        assert!(
            error.contains("it uses parameter `n` as both String and a number"),
            "{error}"
        );
    }

    #[test]
    fn a_call_to_a_function_that_cannot_be_compiled_fails_before_the_program() {
        let entry = "exports.spin = n => { for (;;) { n = n + 1; } };\n\
                     exports.wrap = n => spin(n);\n\
                     exports.bump = n => { n += 1; return n * 2; };\n\
                     exports.set = n => { this.x = n; return n * 2; };\n\
                     exports.reset = n => { total = 1; return n * 2; };\n\
                     exports.step = (n, stride) => { let a = 1, b = 2; return n + a; };\n\
                     exports.blocked = n => { { let q = 1; } return n * 2; };\n\
                     function inc(n) { return n + 1; }\n";
        let decls = compile(entry, &[calling("demo_inc", Expr::IntLit(1))]).expect("compile");
        assert_eq!(
            signatures(&decls),
            vec![("demo_inc".to_string(), vec![Typ::Int], Typ::Int)]
        );
        for (callee, reason) in [
            (
                "demo_spin",
                "it uses for_statement, which Inauguration does not compile",
            ),
            (
                "demo_bump",
                "it uses augmented_assignment_expression, which Inauguration does not compile",
            ),
            (
                "demo_set",
                "it uses member_expression, which Inauguration does not compile",
            ),
            (
                "demo_reset",
                "it uses `total`, which is not defined in this package",
            ),
            (
                "demo_step",
                "it uses lexical_declaration, which Inauguration does not compile",
            ),
            (
                "demo_blocked",
                "it uses statement_block, which Inauguration does not compile",
            ),
            (
                "demo_wrap",
                "it calls `spin`, which Inauguration cannot compile",
            ),
        ] {
            let error = compile(entry, &[calling(callee, Expr::IntLit(1))])
                .expect_err("a call to it must fail");
            assert!(
                error.contains(&format!("`main` calls `{callee}`")),
                "{error}"
            );
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn a_package_without_its_entry_is_an_error() {
        let temp = scratch();
        let error = npm_package_functions(&temp, "demo", &[]).expect_err("no entry");
        assert!(error.contains("has no entry `index.js`"), "{error}");
        // Without `main`, a package loads `index.js`.
        std::fs::write(temp.join("index.js"), "exports.one = () => 1;\n").expect("entry");
        std::fs::remove_file(temp.join("package.json")).expect("remove manifest");
        let decls = npm_package_functions(&temp, "demo", &[]).expect("default entry");
        assert_eq!(
            signatures(&decls),
            vec![("demo_one".to_string(), Vec::new(), Typ::Int)]
        );
        let _ = std::fs::remove_dir_all(&temp);
    }
}
