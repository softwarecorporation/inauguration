//! JavaScript that an npm dependency contributes to an `.in` program.
//!
//! Inauguration compiles the package itself. Its JavaScript front lowers the
//! package entry to Core IR, and every function whose types can be proven is
//! compiled into the same program as the `.in` functions that call it. No
//! other program runs the JavaScript.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::compiler::tree_front::TEMPLATE_SUBSTITUTION;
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
    let (entry, entry_name) = entry_path(install_path)?;
    let module =
        crate::compiler::tree_front::parse_javascript_package(&entry).map_err(|error| {
            if error.contains("extracted zero functions") {
                format!("entry `{entry_name}` declares no function")
            } else {
                format!("entry `{entry_name}`: {error}")
            }
        })?;
    let mut functions: Vec<Decl> = module
        .decls
        .into_iter()
        .filter(|decl| matches!(decl, Decl::Function { .. }))
        .collect();
    // Every JavaScript number is a double. An integer literal the front kept
    // is exactly a double, so it is the same number.
    for decl in &mut functions {
        map_decl_exprs_mut(std::slice::from_mut(decl), &mut |expr| {
            if let Expr::IntLit(value) = expr {
                *expr = Expr::FloatLit(crate::core_ir::FloatVal(*value as f64));
            }
        });
    }
    // `exports.f = …` binds a property, not a name. Only a function that the
    // entry declares with `function`, `const`, `let` or `var` can be called by
    // another function of the package.
    let declared: HashSet<String> = functions
        .iter()
        .filter_map(|decl| function_name(decl).filter(|name| !name.starts_with("exports.")))
        .map(str::to_string)
        .collect();
    let prefix = crate::package_discover::sanitize_symbol_component(package);

    // A function can be typed only once the functions it calls are typed, so
    // compile again until no further function resolves.
    let mut signatures: HashMap<String, Signature> = HashMap::new();
    let mut compiled: Vec<Decl> = Vec::new();
    // Each refused function keeps the reason of its own body. The reason of a
    // function it calls for is added once, below.
    let mut refused: HashMap<String, String> = HashMap::new();
    let mut waiting = functions;
    loop {
        let mut pending = Vec::new();
        let mut resolved = false;
        for decl in waiting.drain(..) {
            let name = function_name(&decl).unwrap_or_default().to_string();
            match compile_function(&decl, &declared, &signatures) {
                Ok(done) => {
                    refused.remove(&name);
                    signatures.insert(name, done.signature);
                    compiled.push(done.decl);
                    resolved = true;
                }
                Err(reason) => {
                    refused.insert(name, reason);
                    pending.push(decl);
                }
            }
        }
        waiting = pending;
        if !resolved {
            break;
        }
    }
    // A function refused because it calls another refused one is refused
    // for that function's reason as well. Each reason is read once, so a
    // circle of calls cannot make the reasons grow.
    let waits: HashMap<String, Option<String>> = waiting
        .iter()
        .filter_map(|decl| {
            function_name(decl)
                .map(|name| (name.to_string(), waiting_for(decl, &declared, &signatures)))
        })
        .collect();
    let refused: HashMap<String, String> = waits
        .keys()
        .map(|name| (name.clone(), whole_reason(name, &refused, &waits)))
        .collect();

    // Each function is called as `<package>_<function>`, also by its siblings.
    let renamed: HashMap<String, String> = compiled
        .iter()
        .filter_map(|decl| {
            let name = function_name(decl)?;
            Some((name.to_string(), format!("{prefix}_{}", binding(name))))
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
        .map(|(name, reason)| (format!("{prefix}_{}", binding(&name)), reason))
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

/// The file a CommonJS package loads first: `main`, else `index.js`. The
/// entry must be a file inside the package.
fn entry_path(install_path: &Path) -> Result<(PathBuf, String), String> {
    let root = install_path.canonicalize().map_err(|error| {
        format!(
            "cannot read the package directory {}: {error}",
            install_path.display()
        )
    })?;
    let main = std::fs::read_to_string(root.join("package.json"))
        .ok()
        .and_then(|source| serde_json::from_str::<serde_json::Value>(&source).ok())
        .and_then(|manifest| {
            manifest
                .get("main")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "index.js".to_string());
    let entry = root
        .join(&main)
        .canonicalize()
        .ok()
        .filter(|entry| entry.starts_with(&root) && entry.is_file())
        .ok_or_else(|| {
            format!(
                "the package has no entry `{main}` inside {}",
                install_path.display()
            )
        })?;
    Ok((entry, main))
}

/// The name a function of a package entry is offered under. A function that
/// only `exports.f = …` publishes is offered as `f`, but `f` is not a name that
/// another function of the package can call.
fn binding(name: &str) -> &str {
    name.strip_prefix("exports.").unwrap_or(name)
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
    declared: &HashSet<String>,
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
                Some(kind) if let Some(name) = kind.strip_prefix("a call to the variable ") => {
                    format!("it calls {name}, which is a variable in that function and not a function")
                }
                Some(kind) if kind.starts_with("a second definition") => {
                    "it is defined more than once, and Inauguration cannot tell which definition applies".to_string()
                }
                Some(kind) if let Some(kind) = kind.strip_prefix("a statement at the top level Inauguration cannot follow: ") => {
                    format!(
                        "the package entry has a statement of kind `{kind}` at its top level, and Inauguration cannot follow what it does while the package loads"
                    )
                }
                Some(kind) => format!("it uses {kind}, which Inauguration does not compile"),
                None => format!("it uses JavaScript Inauguration does not compile (`{marker}`)"),
            },
        );
    }
    if let Some(reason) = unresolvable_call(body, declared, signatures) {
        return Err(reason.reason());
    }
    if let Some(name) = unbound_name(body, params, signatures) {
        return Err(format!(
            "it uses `{name}`, which is not defined in this package"
        ));
    }

    let parameter_names: HashSet<String> = params.iter().map(|(name, _)| name.clone()).collect();
    // Every parameter takes the one type its uses agree on.
    let mut decided: HashMap<String, Typ> = HashMap::new();
    loop {
        let mut usage = Usage {
            constraints: HashMap::new(),
            parameter_names: &parameter_names,
            parameters: &decided,
            signatures,
            mismatch: None,
            check: false,
            shadowed: None,
            untyped: None,
            returned: Vec::new(),
        };
        let mut locals: HashMap<String, Local> = HashMap::new();
        inspect_stmts(body, &mut locals, &mut usage);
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
    // Read every expression and every `return` once more, with the types in
    // scope where each one appears.
    let mut usage = Usage {
        constraints: HashMap::new(),
        parameter_names: &parameter_names,
        parameters: &decided,
        signatures,
        mismatch: None,
        check: true,
        shadowed: None,
        untyped: None,
        returned: Vec::new(),
    };
    let mut locals: HashMap<String, Local> = HashMap::new();
    inspect_stmts(body, &mut locals, &mut usage);
    if let Some(mismatch) = usage.mismatch {
        return Err(mismatch);
    }
    if let Some(name) = usage.shadowed {
        return Err(format!(
            "it calls `{name}`, which is a variable in that function and not a function"
        ));
    }
    if let Some(expr) = usage.untyped {
        return Err(format!(
            "it computes {}, which Inauguration cannot match in JavaScript",
            describe(&expr)
        ));
    }
    // JavaScript yields Infinity or NaN for a zero divisor. Inauguration stops
    // the program there, so the divisor must be a literal that cannot be zero.
    if let Some(op) = division_by_variable(body) {
        return Err(format!(
            "it uses `{op}` with a divisor that may be zero, where JavaScript yields Infinity or NaN"
        ));
    }
    let ret = return_type(&usage.returned, body)?;

    let structs = HashSet::<&str>::new();
    if !type_known(&structs, &ret)
        || typed_params
            .iter()
            .any(|(_, typ)| !type_known(&structs, typ))
    {
        return Err("it uses a type `.in` does not have".to_string());
    }
    let signature = (
        typed_params.iter().map(|(_, typ)| typ.clone()).collect(),
        ret.clone(),
    );
    // Every substitution left has a string for its value, so it is that
    // string. Both operands of a strict equality have one type, so it is the
    // ordinary comparison. Not every backend lowers `===` on integers.
    let mut body = body.clone();
    for stmt in &mut body {
        map_stmt_exprs_mut(stmt, &mut |expr| match expr {
            Expr::Unary { op, expr: value } if op == TEMPLATE_SUBSTITUTION => {
                let string = value.as_ref().clone();
                *expr = string;
            }
            Expr::Binary { op, .. } if op == "===" => *op = "==".to_string(),
            Expr::Binary { op, .. } if op == "!==" => *op = "!=".to_string(),
            _ => {}
        });
    }
    let no_structs = HashMap::new();
    for stmt in &body {
        validate_stmt_types(name, &structs, &no_structs, stmt)
            .map_err(|error| format!("it does not compile as `.in`: {error}"))?;
    }
    Ok(CompiledFunction {
        decl: Decl::Function {
            name: name.clone(),
            params: typed_params,
            ret,
            body,
            type_params: vec![],
        },
        signature,
    })
}

/// The innermost expression without a type. A call is checked through its
/// arguments: its callee is a name that has already been resolved.
fn untyped_expr(expr: &Expr, types: Types<'_>) -> Option<Expr> {
    if let Expr::Call { args, .. } = expr {
        return args.iter().find_map(|arg| untyped_expr(arg, types));
    }
    let mut found = None;
    crate::core_ir::for_each_expr_child(expr, &mut |child| {
        if found.is_none() {
            found = untyped_expr(child, types);
        }
    });
    found.or_else(|| type_of(expr, types).is_none().then(|| expr.clone()))
}

/// A short name for an expression, for an error message.
fn describe(expr: &Expr) -> String {
    match expr {
        Expr::IntLit(value) => value.to_string(),
        Expr::FloatLit(value) => value.0.to_string(),
        Expr::BoolLit(value) => value.to_string(),
        Expr::StringLit(_) => "a string".to_string(),
        Expr::Ident(name) => format!("`{name}`"),
        Expr::Unary { op, .. } if op == TEMPLATE_SUBSTITUTION => {
            "a template substitution of a value that is not a string".to_string()
        }
        Expr::Unary { op, expr } => {
            format!("`{op}` applied to {}", describe(expr))
        }
        Expr::Binary { op, lhs, rhs } => {
            format!("`{op}` on {} and {}", describe(lhs), describe(rhs))
        }
        Expr::Call { .. } => "a call".to_string(),
        _ => "an expression".to_string(),
    }
}

/// `/` or `%` whose divisor is not a non-zero literal.
fn division_by_variable(body: &[Stmt]) -> Option<&'static str> {
    let mut found = None;
    for stmt in body {
        let mut scanned = stmt.clone();
        map_stmt_exprs_mut(&mut scanned, &mut |expr| {
            let Expr::Binary { op, rhs, .. } = expr else {
                return;
            };
            let literal = match rhs.as_ref() {
                Expr::IntLit(value) => *value != 0,
                Expr::FloatLit(value) => value.0 != 0.0,
                _ => false,
            };
            if found.is_none() && !literal && (op == "/" || op == "%") {
                found = Some(if op == "/" { "/" } else { "%" });
            }
        });
        if found.is_some() {
            return found;
        }
    }
    found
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

/// A call that reaches no function this package compiled.
enum Unresolved {
    /// A call to a function of the package that was not compiled. That
    /// function's reason is read after the caller's own.
    WaitsFor(String),
    /// A call that cannot be compiled, whatever it reaches.
    Own(String),
}

impl Unresolved {
    fn reason(&self) -> String {
        match self {
            Unresolved::WaitsFor(name) => {
                format!("it calls `{name}`, which Inauguration cannot compile")
            }
            Unresolved::Own(reason) => reason.clone(),
        }
    }
}

/// The first call in `body` that does not reach a function this package compiled.
fn unresolvable_call(
    body: &[Stmt],
    declared: &HashSet<String>,
    signatures: &HashMap<String, Signature>,
) -> Option<Unresolved> {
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
                reason = Some(Unresolved::Own(
                    "it calls a method or a computed function, which Inauguration cannot resolve"
                        .to_string(),
                ));
                return;
            };
            let name: &str = name.as_str();
            let Some((param_types, _)) = signatures.get(name) else {
                // `exports.f` is a property, so `f` is no name another function can call.
                reason = Some(if declared.contains(name) {
                    Unresolved::WaitsFor(name.to_string())
                } else {
                    Unresolved::Own(format!(
                        "it calls `{name}`, which is not defined in this package"
                    ))
                });
                return;
            };
            if args.len() != param_types.len() {
                reason = Some(Unresolved::Own(format!(
                    "it calls `{name}` with {} arguments where `{name}` takes {}",
                    args.len(),
                    param_types.len()
                )));
            }
        });
        if reason.is_some() {
            return reason;
        }
    }
    reason
}

/// The function a refused function waits for: nothing else in its body stops
/// it, and its first call that reaches no compiled function is to a function
/// the package declared.
fn waiting_for(
    decl: &Decl,
    declared: &HashSet<String>,
    signatures: &HashMap<String, Signature>,
) -> Option<String> {
    let Decl::Function { body, .. } = decl else {
        return None;
    };
    if first_marker(body).is_some() {
        return None;
    }
    match unresolvable_call(body, declared, signatures)? {
        Unresolved::WaitsFor(name) => Some(name),
        Unresolved::Own(_) => None,
    }
}

/// The reason a refused function cannot be compiled, followed by the reasons
/// of the functions it calls for, each read once. Where the calls form a
/// circle, the reason ends there instead of growing with every pass.
fn whole_reason(
    name: &str,
    refused: &HashMap<String, String>,
    waits: &HashMap<String, Option<String>>,
) -> String {
    let mut whole = refused[name].clone();
    let mut seen: HashSet<&str> = HashSet::from([name]);
    let mut next = waits.get(name).and_then(Option::as_deref);
    while let Some(callee) = next {
        if !seen.insert(callee) {
            whole.push_str(", a circle of calls Inauguration cannot compile in any order");
            break;
        }
        let Some(reason) = refused.get(callee) else {
            break;
        };
        whole.push_str(": ");
        whole.push_str(reason);
        next = waits.get(callee).and_then(Option::as_deref);
    }
    whole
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

/// The names a function binds, with the types known so far: its parameters,
/// the locals of the statements around an expression, and the compiled functions.
#[derive(Clone, Copy)]
struct Types<'a> {
    /// Every parameter's name, also before its type is decided.
    parameter_names: &'a HashSet<String>,
    /// The parameters whose type is decided so far.
    parameters: &'a HashMap<String, Typ>,
    /// A local with no type yet is present as well, so that it still hides a
    /// parameter of the same name.
    locals: &'a HashMap<String, Local>,
    signatures: &'a HashMap<String, Signature>,
}

/// A local in scope: the type of its initializer so far and, until that is
/// known, the parameter the initializer was copied from.
#[derive(Clone)]
struct Local {
    typ: Option<Typ>,
    alias_of: Option<String>,
}

impl Local {
    /// A name a block declares before its `let` statement runs. JavaScript
    /// throws when it is read there.
    fn uninitialized() -> Local {
        Local {
            typ: None,
            alias_of: None,
        }
    }
}

/// What a body requires of its parameters, read with the types known so far.
struct Usage<'a> {
    constraints: HashMap<String, Vec<Typ>>,
    parameter_names: &'a HashSet<String>,
    parameters: &'a HashMap<String, Typ>,
    signatures: &'a HashMap<String, Signature>,
    /// The first place the body passes one type where a call expects another.
    mismatch: Option<String>,
    /// On the last pass, check every expression and read every `return` with
    /// the types in scope where it appears.
    check: bool,
    /// A call whose name is a variable in scope.
    shadowed: Option<String>,
    untyped: Option<Expr>,
    returned: Vec<Option<Typ>>,
}

impl<'a> Usage<'a> {
    fn types(&self, locals: &'a HashMap<String, Local>) -> Types<'a> {
        Types {
            parameter_names: self.parameter_names,
            parameters: self.parameters,
            locals,
            signatures: self.signatures,
        }
    }
}

/// Read every statement in order, so a local has the type of its initializer.
/// A branch sees the locals of the statements around it, and its own locals
/// stay inside it, as in JavaScript.
fn inspect_stmts(stmts: &[Stmt], locals: &mut HashMap<String, Local>, usage: &mut Usage<'_>) {
    // A block's own declarations hold for the whole block. Before `let x` runs,
    // `x` is that declaration and not the `x` of the block around it.
    for stmt in stmts {
        if let Stmt::Let(name, _, _) = stmt {
            locals.insert(name.clone(), Local::uninitialized());
        }
    }
    for stmt in stmts {
        if usage.check {
            check_statement(stmt, locals, usage);
        }
        match stmt {
            Stmt::Let(name, annotation, init) => {
                note(init, usage.types(locals), usage);
                // A local initialized straight from a parameter stands for that
                // parameter, in the statements of its own block only.
                let alias_of = match init {
                    Expr::Ident(_) => {
                        parameter_named(init, usage.types(locals)).map(str::to_string)
                    }
                    _ => None,
                };
                let typ = annotation
                    .clone()
                    .or_else(|| type_of(init, usage.types(locals)));
                locals.insert(name.clone(), Local { typ, alias_of });
            }
            Stmt::Assign(name, value) => {
                note(value, usage.types(locals), usage);
                // An assignment fixes the type of a parameter as a use does.
                if let Some(target) =
                    parameter_named(&Expr::Ident(name.clone()), usage.types(locals))
                    && let Some(typ) = type_of(value, usage.types(locals))
                {
                    usage
                        .constraints
                        .entry(target.to_string())
                        .or_default()
                        .push(typ);
                }
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                ..
            } => {
                note(cond, usage.types(locals), usage);
                require(cond, Typ::Bool, usage.types(locals), usage);
                let mut then_locals = locals.clone();
                inspect_stmts(then_body, &mut then_locals, usage);
                let mut else_locals = locals.clone();
                inspect_stmts(else_body, &mut else_locals, usage);
            }
            Stmt::Loop { cond, body, .. } => {
                if let Some(cond) = cond {
                    note(cond, usage.types(locals), usage);
                    require(cond, Typ::Bool, usage.types(locals), usage);
                }
                let mut inner = locals.clone();
                inspect_stmts(body, &mut inner, usage);
            }
            // A statement with no block of its own has one expression. Its
            // parts are read by `note` with the locals in scope here.
            Stmt::Return(Some(value)) | Stmt::Expr(value) | Stmt::Throw(value) => {
                note(value, usage.types(locals), usage);
            }
            _ => {}
        }
    }
}

/// On the last pass: check every expression of a statement and read the type
/// of its `return`, with the types in scope there.
fn check_statement(stmt: &Stmt, locals: &HashMap<String, Local>, usage: &mut Usage<'_>) {
    let types = usage.types(locals);
    let expressions: Vec<&Expr> = match stmt {
        Stmt::Return(value) => {
            if value.is_none() {
                usage.returned.push(None);
            }
            value.as_ref().into_iter().collect()
        }
        Stmt::Let(_, _, value)
        | Stmt::Assign(_, value)
        | Stmt::Expr(value)
        | Stmt::Throw(value) => vec![value],
        Stmt::If { cond, .. } => vec![cond],
        Stmt::Loop {
            cond: Some(cond), ..
        } => vec![cond],
        Stmt::FieldAssign { base, value, .. } => vec![base, value],
        Stmt::IndexAssign {
            base, index, value, ..
        } => vec![base, index, value],
        _ => Vec::new(),
    };
    for expr in expressions {
        if usage.mismatch.is_none()
            && let Some(name) = uninitialized_read(expr, types)
        {
            usage.mismatch = Some(format!("it reads `{name}` before its declaration"));
        }
        if usage.shadowed.is_none() {
            usage.shadowed = shadowed_call(expr, types);
        }
        if usage.untyped.is_some() {
            break;
        }
        usage.untyped = untyped_expr(expr, types);
    }
    if let Some(value) = value_of_return(stmt) {
        usage.returned.push(type_of(value, types));
    }
    // JavaScript throws when an assignment finds no variable, as it does for
    // a local of another block, and when the variable is not declared yet.
    if let Stmt::Assign(name, _) = stmt
        && usage.mismatch.is_none()
    {
        if types
            .locals
            .get(name)
            .is_some_and(|local| local.typ.is_none())
        {
            usage.mismatch = Some(format!("it assigns to `{name}` before its declaration"));
        } else if !types.locals.contains_key(name) && !types.parameters.contains_key(name) {
            usage.mismatch = Some(format!(
                "it assigns to `{name}`, which is not a variable where it is assigned"
            ));
        }
    }
    // A variable keeps one type here. JavaScript lets it change, and one
    // Core IR type cannot hold both values.
    if let Stmt::Assign(name, value) = stmt
        && let (Some(declared), Some(actual)) = (
            type_of(&Expr::Ident(name.clone()), types),
            type_of(value, types),
        )
        && declared != actual
        && usage.mismatch.is_none()
    {
        usage.mismatch = Some(format!(
            "it stores {} in `{name}`, which holds {}",
            type_name(&actual),
            type_name(&declared)
        ));
    }
}

/// The first name an expression reads that its block declares further down.
fn uninitialized_read(expr: &Expr, types: Types<'_>) -> Option<String> {
    if let Expr::Ident(name) = expr
        && types
            .locals
            .get(name)
            .is_some_and(|local| local.typ.is_none())
    {
        return Some(name.clone());
    }
    let mut found = None;
    crate::core_ir::for_each_expr_child(expr, &mut |child| {
        if found.is_none() {
            found = uninitialized_read(child, types);
        }
    });
    found
}

/// A call whose name is a local variable or parameter in scope. JavaScript
/// would call that value, not the function of the same name.
fn shadowed_call(expr: &Expr, types: Types<'_>) -> Option<String> {
    match expr {
        Expr::Call { callee, args } => match callee.as_ref() {
            Expr::Ident(name)
                if types.locals.contains_key(name) || types.parameters.contains_key(name) =>
            {
                Some(name.clone())
            }
            _ => args.iter().find_map(|arg| shadowed_call(arg, types)),
        },
        _ => {
            let mut found = None;
            crate::core_ir::for_each_expr_child(expr, &mut |child| {
                if found.is_none() {
                    found = shadowed_call(child, types);
                }
            });
            found
        }
    }
}

fn value_of_return(stmt: &Stmt) -> Option<&Expr> {
    match stmt {
        Stmt::Return(Some(value)) => Some(value),
        _ => None,
    }
}

/// The parameter a bare name stands for: the name itself, or the parameter a
/// local in scope was initialized from. A local of any other kind is not a
/// parameter.
fn parameter_named<'a>(expr: &'a Expr, types: Types<'a>) -> Option<&'a str> {
    let Expr::Ident(name) = expr else {
        return None;
    };
    match types.locals.get(name) {
        Some(local) => local.alias_of.as_deref(),
        None => types
            .parameter_names
            .contains(name)
            .then_some(name.as_str()),
    }
}

/// Tie each bare parameter in `expr` to the type the expression needs from it.
fn note(expr: &Expr, types: Types<'_>, usage: &mut Usage<'_>) {
    match expr {
        Expr::Unary { op, expr: value } if op == "!" => {
            require(value, Typ::Bool, types, usage);
        }
        // A template substitution is a string, so its value is one.
        Expr::Unary { op, expr: value } if op == TEMPLATE_SUBSTITUTION => {
            require(value, Typ::String, types, usage);
        }
        Expr::Binary { op, lhs, rhs } => {
            for (value, other) in [(lhs.as_ref(), rhs.as_ref()), (rhs.as_ref(), lhs.as_ref())] {
                let Some(target) = parameter_named(value, types) else {
                    continue;
                };
                let Some(other) = type_of(other, types) else {
                    continue;
                };
                if let Some(required) = operand_requires(op, other) {
                    usage
                        .constraints
                        .entry(target.to_string())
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
                let Some(target) = parameter_named(arg, types) else {
                    if let Some(actual) = type_of(arg, types)
                        && &actual != param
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
                    .entry(target.to_string())
                    .or_default()
                    .push(param.clone());
            }
        }
        _ => {}
    }
    // A parameter can sit deeper inside an operand, as `n` does in `(n + 1) * 2`.
    crate::core_ir::for_each_expr_child(expr, &mut |child| note(child, types, usage));
}

/// Record that a bare parameter is used where `typ` is expected.
fn require(value: &Expr, typ: Typ, types: Types<'_>, usage: &mut Usage<'_>) {
    if let Some(target) = parameter_named(value, types) {
        usage
            .constraints
            .entry(target.to_string())
            .or_default()
            .push(typ);
    }
}

fn operand_requires(op: &str, other: Typ) -> Option<Typ> {
    match op {
        "+" if other == Typ::String => Some(Typ::String),
        "+" | "-" | "*" | "/" | "<" | ">" | "<=" | ">=" if other == Typ::Float => Some(Typ::Float),
        "&&" | "||" if other == Typ::Bool => Some(Typ::Bool),
        // A comparison for equality fixes no type beyond the other operand's.
        "==" | "!=" | "===" | "!==" => match other {
            Typ::Bool | Typ::Float | Typ::String => Some(other),
            _ => None,
        },
        _ => None,
    }
}

/// The type of an expression whose every operand already has one. Every
/// JavaScript number is a `Float`: an integer type could overflow or round
/// where a double does not.
fn type_of(expr: &Expr, types: Types<'_>) -> Option<Typ> {
    match expr {
        Expr::FloatLit(_) => Some(Typ::Float),
        Expr::BoolLit(_) => Some(Typ::Bool),
        Expr::StringLit(_) => Some(Typ::String),
        Expr::Ident(name) => match types.locals.get(name) {
            Some(local) => local.typ.clone(),
            None => types.parameters.get(name).cloned(),
        },
        Expr::Unary { op, expr } => match op.as_str() {
            TEMPLATE_SUBSTITUTION => {
                (type_of(expr, types) == Some(Typ::String)).then_some(Typ::String)
            }
            "!" => (type_of(expr, types) == Some(Typ::Bool)).then_some(Typ::Bool),
            "-" => (type_of(expr, types) == Some(Typ::Float)).then_some(Typ::Float),
            _ => None,
        },
        Expr::Binary { op, lhs, rhs } => binary_type(op, type_of(lhs, types), type_of(rhs, types)),
        Expr::Call { callee, args } => {
            let Expr::Ident(name) = callee.as_ref() else {
                return None;
            };
            let (param_types, ret) = types.signatures.get(name.as_str())?;
            (args.len() == param_types.len()).then(|| ret.clone())
        }
        _ => None,
    }
}

fn binary_type(op: &str, lhs: Option<Typ>, rhs: Option<Typ>) -> Option<Typ> {
    let (lhs, rhs) = (lhs?, rhs?);
    match op {
        "+" if lhs == Typ::String && rhs == Typ::String => Some(Typ::String),
        "+" | "-" | "*" | "/" | "<" | ">" | "<=" | ">=" => (lhs == Typ::Float && rhs == Typ::Float)
            .then_some(match op {
                "<" | ">" | "<=" | ">=" => Typ::Bool,
                _ => Typ::Float,
            }),
        // Loose and strict equality agree only on two values of one type, and
        // `&&` and `||` return an operand, so both must be booleans.
        "==" | "!=" | "===" | "!==" => (lhs == rhs).then_some(Typ::Bool),
        "&&" | "||" => (lhs == Typ::Bool && rhs == Typ::Bool).then_some(Typ::Bool),
        _ => None,
    }
}

/// One type that satisfies every use, or the conflict between two of them.
fn join(types: &[Typ]) -> Result<Option<Typ>, String> {
    let text = types.contains(&Typ::String);
    let number = types.contains(&Typ::Float);
    let boolean = types.contains(&Typ::Bool);
    if text && (number || boolean) {
        return Err("String and a number".to_string());
    }
    if text {
        return Ok(Some(Typ::String));
    }
    // A number used as a condition keeps its type; `if (0.5)` is as true in both languages.
    if number {
        return Ok(Some(Typ::Float));
    }
    if boolean {
        return Ok(Some(Typ::Bool));
    }
    Ok(None)
}

/// The one type every `return` in the body yields. A body that can finish
/// without returning, or that returns more than one type, is refused.
fn return_type(returned: &[Option<Typ>], body: &[Stmt]) -> Result<Typ, String> {
    if returned.iter().all(Option::is_none) {
        return Ok(Typ::Void);
    }
    if returned.iter().any(Option::is_none) {
        return Err("it returns a value on some paths and none on others".to_string());
    }
    if !always_returns(body) {
        return Err("it can finish without returning a value".to_string());
    }
    let mut types = Vec::new();
    for typ in returned.iter().flatten() {
        if !types.contains(typ) {
            types.push(typ.clone());
        }
    }
    match types.as_slice() {
        [typ] => Ok(typ.clone()),
        _ => {
            let names: String = types
                .iter()
                .map(|typ| type_name(typ))
                .collect::<Vec<_>>()
                .join(" and ");
            Err(format!("it returns both {names}"))
        }
    }
}

/// Whether a body returns on every path. An `if` with an `else` where both
/// branches return counts. A loop does not: it may run zero times.
fn always_returns(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|stmt| match stmt {
        Stmt::Return(_) => true,
        Stmt::If {
            then_body,
            else_body,
            ..
        } => !else_body.is_empty() && always_returns(then_body) && always_returns(else_body),
        _ => false,
    })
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
             function local(b) { let y = 0; if (b) { let x = 1; y = x; } return y; }\n\
             function twice(n) { return helper(n) + helper(n); }\n\
             function helper(n) { return n + 1; }\n",
            &[],
        )
        .expect("compile");
        // Every JavaScript number is a double, so every number is a `Float`.
        // `halve` divides by an integer literal and is exact for the same reason.
        let found = signatures(&decls);
        for (function, params, ret) in [
            ("abs", Typ::Float, Typ::Float),
            ("flag", Typ::Bool, Typ::Bool),
            ("share", Typ::Float, Typ::Float),
            ("ratio", Typ::Float, Typ::Float),
            ("halve", Typ::Float, Typ::Float),
            ("local", Typ::Bool, Typ::Float),
            ("greeting", Typ::String, Typ::String),
            ("title", Typ::String, Typ::String),
            ("alias", Typ::String, Typ::String),
            ("helper", Typ::Float, Typ::Float),
            ("twice", Typ::Float, Typ::Float),
        ] {
            let expected = (format!("demo_{function}"), vec![params], ret);
            assert!(found.contains(&expected), "{expected:?} in {found:?}");
        }
        assert_eq!(found.len(), 11, "{found:?}");
        // Inauguration lowers `%` for integers only, and JavaScript takes the
        // remainder of two doubles.
        assert!(
            !found.iter().any(|(name, _, _)| name == "demo_rest"),
            "{found:?}"
        );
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
                     exports.follow = n => turn(n);\n\
                     function turn(n) { for (;;) { n = n + 1; } }\n\
                     function uses() { return id(1); }\n\
                     function id(x) { return x; }\n\
                     function inc(n) { return n + 1; }\n";
        let decls = compile(entry, &[calling("demo_inc", Expr::IntLit(1))]).expect("compile");
        assert_eq!(
            signatures(&decls),
            vec![("demo_inc".to_string(), vec![Typ::Float], Typ::Float)]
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
            // `exports.spin` is a property, so `spin` is no name another function can call.
            (
                "demo_wrap",
                "it calls `spin`, which is not defined in this package",
            ),
            // The caller's error keeps the reason its callee was refused.
            (
                "demo_follow",
                "it calls `turn`, which Inauguration cannot compile: it uses for_statement",
            ),
            // Also when the caller is written before the callee it calls.
            (
                "demo_uses",
                "it calls `id`, which Inauguration cannot compile: the type of parameter `x` cannot be inferred",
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
    fn syntax_that_would_lower_with_another_meaning_is_refused() {
        for (entry, callee, reason) in [
            // Inauguration lowers `%` for integers only. JavaScript takes the remainder of two doubles.
            (
                "function g(n) { if (5 % n == 0) { return \"yes\"; } return \"no\"; }\n",
                "demo_g",
                "it uses `%`",
            ),
            // Division by a value that may be zero: JavaScript yields Infinity, Inauguration stops.
            (
                "function g(n, m) { let scale = m * 2.0; return n / scale; }\n",
                "demo_g",
                "a divisor that may be zero",
            ),
            // An assignment inside an expression would lower to its left side.
            (
                "function f() { let x = 1; return (x = 7); }\n",
                "demo_f",
                "it uses assignment_expression",
            ),
            // Assigning a constant throws in JavaScript.
            (
                "function f() { const x = 1; x = 2; return x; }\n",
                "demo_f",
                "an assignment to the constant `x`",
            ),
            // The comment would be read as the returned expression.
            (
                "function f(b) { if (b) { return /* note */ 7; } return 0; }\n",
                "demo_f",
                "it uses comment",
            ),
            // The later definition wins in JavaScript. Its parameter has no inferable type.
            (
                "exports.f = () => 1; exports.f = x => x;\n",
                "demo_f",
                "the type of parameter `x` cannot be inferred",
            ),
            // A later assignment replaces the function with another value.
            (
                "exports.f = () => 1; exports.f = 42;\n",
                "demo_f",
                "it is defined more than once",
            ),
            // A top-level assignment replaces a declared function.
            // A statement that assigns to a function runs while the package loads.
            (
                "const f = () => 1; f = () => 2;\n",
                "demo_f",
                "at its top level, and Inauguration cannot follow what it does",
            ),
            // `exports.h` is a property, not a name another function can call.
            (
                "exports.h = () => 9; exports.f = () => h();\n",
                "demo_f",
                "it calls `h`, which is not defined in this package",
            ),
            // A function declared inside another one is not visible from elsewhere.
            (
                "function outer() { function h() { return 9; } } function f() { return h(); }\n",
                "demo_f",
                "it calls `h`, which is not defined in this package",
            ),
            // A function declared inside an initializer belongs to that scope only.
            (
                "const outer = () => { const h = () => 9; }; function f() { return h(); }\n",
                "demo_f",
                "it calls `h`, which is not defined in this package",
            ),
            // A package keeps each name as written: `Main` is not `main`.
            (
                "function Main() { return 7; } function f() { return main(); }\n",
                "demo_f",
                "it calls `main`, which is not defined in this package",
            ),
            // Both quote characters would be stripped and the value would become Ada.
            ("exports.f = () => \"'Ada'\";\n", "demo_f", "it uses string"),
            // A double cannot hold this integer exactly; JavaScript reads 9007199254740992.
            (
                "function f() { return 9007199254740993; }\n",
                "demo_f",
                "it uses number",
            ),
            // Inauguration does not read octal. The argument would be dropped.
            (
                "function h(x) { return x + 1; } function f() { return h(0o10, 2); }\n",
                "demo_f",
                "it uses number",
            ),
            // `010` is eight in JavaScript. Inauguration would read ten.
            ("function f() { return 010; }\n", "demo_f", "it uses number"),
            // `h` is a local variable there. JavaScript would throw.
            (
                "function h() { return 1; } function f() { let h = 2; return h(); }\n",
                "demo_f",
                "it calls `h`, which is a variable in that function",
            ),
            // The declaration comes after the call, and JavaScript still throws.
            (
                "function h() { return 1; } function f() { let y = h(); let h = 2; return y; }\n",
                "demo_f",
                "it calls `h`, which is a variable in that function",
            ),
            // `1e999` is Infinity. Inauguration would drop the argument.
            (
                "function h(x) { return x + 1; } function f() { return h(1e999, 2); }\n",
                "demo_f",
                "it uses number",
            ),
            // A double does not hold this integer exactly.
            (
                "function f() { return 9223372036854775807; }\n",
                "demo_f",
                "it uses number",
            ),
            // A local declared in a branch does not give its type to an unused parameter.
            (
                "function f(x, b) { if (b) { let x = 1; return x + 1; } return 0; }\n",
                "demo_f",
                "the type of parameter `x` cannot be inferred",
            ),
            // A variable that changes type cannot hold both values in Core IR.
            (
                "function f() { let x = 1; x = \"s\"; return x; }\n",
                "demo_f",
                "it stores String in `x`, which holds Float",
            ),
        ] {
            let error = compile(entry, &[calling(callee, Expr::IntLit(1))])
                .expect_err("a call to it must fail");
            assert!(
                error.contains(&format!("`main` calls `{callee}`")),
                "{entry}: {error}"
            );
            assert!(error.contains(reason), "{entry}: {error}");
        }
    }

    #[test]
    fn a_constant_is_matched_by_scope_and_a_branch_keeps_its_own_locals() {
        // The inner `y` is the constant. The outer `x` is assigned, which is allowed.
        let decls = compile(
            "function f(b) { let x = 0; if (b) { const y = 1; x = y; } return x; }\n",
            &[],
        )
        .expect("compile");
        assert_eq!(
            signatures(&decls),
            vec![("demo_f".to_string(), vec![Typ::Bool], Typ::Float)]
        );
        // A function written after the one it calls still gets that function's reason.
        let error = compile(
            "function uses() { return id(1); } function id(x) { return x; }\n",
            &[calling("demo_uses", Expr::IntLit(1))],
        )
        .expect_err("a call to it must fail");
        assert!(
            error.contains(
                "it calls `id`, which Inauguration cannot compile: the type of parameter `x` cannot be inferred"
            ),
            "{error}"
        );
    }

    #[test]
    fn the_last_export_assignment_wins_and_branch_locals_stay_their_own() {
        // `exports['f']` is an assignment to the same property.
        let decls =
            compile("exports.f = () => 1; exports['f'] = () => 2;\n", &[]).expect("compile");
        let [Decl::Function { body, .. }] = decls.as_slice() else {
            panic!("{decls:?}");
        };
        assert!(
            matches!(
                body.as_slice(),
                [Stmt::Return(Some(Expr::FloatLit(value)))] if value.0 == 2.0
            ),
            "{body:?}"
        );

        let decls = compile(
            "function shadow(b) { const x = 0; if (b) { let x = 1; x = 2; } return x; }\n\
             function g(b) { if (b) { let x = 1; return x + 1; } return 0; }\n\
             exports.isName = x => x === 'Ada';\n\
             function helper(n) { return 'hello ' + n; }\n\
             function forward(m) { return helper(m); }\n\
             function alias(n) { let m = n; return m + 1.0; }\n",
            &[],
        )
        .expect("compile");
        let found = signatures(&decls);
        for expected in [
            ("demo_shadow".to_string(), vec![Typ::Bool], Typ::Float),
            ("demo_g".to_string(), vec![Typ::Bool], Typ::Float),
            ("demo_isName".to_string(), vec![Typ::String], Typ::Bool),
            ("demo_helper".to_string(), vec![Typ::String], Typ::String),
            ("demo_forward".to_string(), vec![Typ::String], Typ::String),
            ("demo_alias".to_string(), vec![Typ::Float], Typ::Float),
        ] {
            assert!(found.contains(&expected), "{expected:?} in {found:?}");
        }
        assert_eq!(found.len(), 6, "{found:?}");
    }

    #[test]
    fn a_reason_reaches_the_start_of_a_chain_of_calls() {
        let entry = "function a() { return b(); } function b() { return id(1); } function id(x) { return x; }\n";
        let error = compile(entry, &[calling("demo_a", Expr::IntLit(1))])
            .expect_err("a call to it must fail");
        assert!(
            error.contains(
                "it calls `b`, which Inauguration cannot compile: it calls `id`, which Inauguration cannot compile: the type of parameter `x` cannot be inferred"
            ),
            "{error}"
        );
    }

    #[test]
    fn a_nested_if_is_not_read_as_an_else() {
        let decls = compile(
            "function f(b) { if (b) { if (true) { return 7; } } return 0; }\n",
            &[],
        )
        .expect("compile");
        let [Decl::Function { body, .. }] = decls.as_slice() else {
            panic!("one function: {decls:?}");
        };
        let [
            Stmt::If {
                then_body,
                else_body,
                ..
            },
            Stmt::Return(_),
        ] = body.as_slice()
        else {
            panic!("{body:?}");
        };
        assert!(else_body.is_empty(), "{body:?}");
        let [Stmt::If { else_body, .. }] = then_body.as_slice() else {
            panic!("{body:?}");
        };
        assert!(else_body.is_empty(), "{body:?}");
    }

    #[test]
    fn equality_and_returns_on_every_branch_keep_their_meaning() {
        let decls = compile(
            "function isZero(n) { return n === 0; }\n\
             function sign(n) { if (n > 0) { return 1; } else { return -1; } }\n\
             function same(a, b) { return a === b; }\n",
            &[],
        )
        .expect("compile");
        let found = signatures(&decls);
        for expected in [
            ("demo_isZero".to_string(), vec![Typ::Float], Typ::Bool),
            ("demo_sign".to_string(), vec![Typ::Float], Typ::Float),
        ] {
            assert!(found.contains(&expected), "{expected:?} in {found:?}");
        }
        assert_eq!(found.len(), 2, "{found:?}");
        // Not every backend lowers `===`. Two values of one type compare the same way with `==`.
        let Some(Decl::Function { body, .. }) = decls.first() else {
            panic!("{decls:?}");
        };
        let [Stmt::Return(Some(Expr::Binary { op, .. }))] = body.as_slice() else {
            panic!("{body:?}");
        };
        assert_eq!(op, "==");
        // Equality alone does not say which type two parameters share.
        let error = compile(
            "function same(a, b) { return a === b; }\n",
            &[calling("demo_same", Expr::IntLit(1))],
        )
        .expect_err("a call to it must fail");
        assert!(
            error.contains("the type of parameter `a` cannot be inferred"),
            "{error}"
        );
    }

    #[test]
    fn a_name_is_read_in_the_scope_that_binds_it() {
        for (entry, callee, reason) in [
            // The name `h` inside the function expression is that function itself.
            (
                "function h(n) { return n + 10; }\n\
                 exports.f = function h(n) { if (n > 0) { return h(0); } return 1; };\n",
                "demo_f",
                "it calls `h`, which is a variable in that function",
            ),
            // Parentheses around the callee change nothing.
            (
                "function h() { return 1; }\n\
                 function f() { let y = (h)(); let h = 2; return y; }\n",
                "demo_f",
                "it calls `h`, which is a variable in that function",
            ),
            // A tagged template would call the function with no argument.
            (
                "function tag() { return 3; }\n\
                 function f() { return tag`${missing}`; }\n",
                "demo_f",
                "it uses a tagged template",
            ),
            // A local of another block is no variable where it is assigned.
            (
                "function f(b) { if (b) { let y = 1; } y = 2; return 0; }\n",
                "demo_f",
                "it assigns to `y`, which is not a variable where it is assigned",
            ),
            // A string built from a local of one branch is not built from the parameter.
            (
                "function f(x, b) { if (b) { let x = \"a\"; return x + \"!\"; } return \"\"; }\n",
                "demo_f",
                "the type of parameter `x` cannot be inferred",
            ),
            // A local of one branch is not a copy of the parameter another branch holds.
            (
                "function f(x, b) {\n\
                 if (b) { let y = x; } else { let y = 1; return y + 1; }\n\
                 return 0; }\n",
                "demo_f",
                "the type of parameter `x` cannot be inferred",
            ),
        ] {
            let error = compile(entry, &[calling(callee, Expr::IntLit(1))])
                .expect_err("a call to it must fail");
            assert!(
                error.contains(&format!("`main` calls `{callee}`")),
                "{entry}: {error}"
            );
            assert!(error.contains(reason), "{entry}: {error}");
        }
    }

    #[test]
    fn a_parameter_is_inferred_from_inside_an_operand() {
        let decls = compile(
            "function f(n) { let y = (n + 1) * 2; return y; }\n\
             function g(n) { let y = 0; y = (n + 1) * 2; if ((n + 1) * 2 > 0) { return y; } return 0; }\n\
             function h(n) { return helper(n + 1); }\n\
             function helper(k) { return k * 2; }\n",
            &[],
        )
        .expect("compile");
        assert_eq!(
            signatures(&decls),
            ["demo_f", "demo_g", "demo_helper", "demo_h"].map(|name| (
                name.to_string(),
                vec![Typ::Float],
                Typ::Float
            ))
        );
    }

    #[test]
    fn a_substitution_is_a_string_in_the_scope_of_its_value() {
        let decls = compile(
            "function title(n) { return `Dr ${n}`; }\n\
             function chain(n) { let a = n; let b = a; return `Dr ${b}`; }\n\
             function branch(b) { if (b) { let s = 'a'; return s; } return 'b'; }\n",
            &[],
        )
        .expect("compile");
        let found = signatures(&decls);
        for expected in [
            ("demo_title", Typ::String),
            ("demo_chain", Typ::String),
            ("demo_branch", Typ::Bool),
        ] {
            let expected = (expected.0.to_string(), vec![expected.1], Typ::String);
            assert!(found.contains(&expected), "{expected:?} in {found:?}");
        }
        assert_eq!(found.len(), 3, "{found:?}");
        // A substitution whose value is a string is that string.
        let [Decl::Function { body, .. }, ..] = decls.as_slice() else {
            panic!("{decls:?}");
        };
        assert!(
            matches!(
                body.as_slice(),
                [Stmt::Return(Some(Expr::Binary { op, lhs, rhs, .. }))]
                    if op == "+"
                        && matches!(lhs.as_ref(), Expr::StringLit(text) if text == "Dr ")
                        && matches!(rhs.as_ref(), Expr::Ident(name) if name == "n")
            ),
            "{body:?}"
        );
        // JavaScript turns a number into a string here, and Inauguration does not.
        let error = compile(
            "function f(n) { return `n=${n + 1}`; }\n",
            &[calling("demo_f", Expr::IntLit(1))],
        )
        .expect_err("a call to it must fail");
        assert!(
            error.contains("a template substitution of a value that is not a string"),
            "{error}"
        );
    }

    #[test]
    fn a_circle_of_calls_has_one_short_reason() {
        let entry = "function a() { return b(); }\n\
                     function b() { return a(); }\n\
                     function r(n) { return r(n); }\n";
        let error = compile(entry, &[calling("demo_a", Expr::IntLit(1))])
            .expect_err("a call to it must fail");
        assert_eq!(
            error,
            "`main` calls `demo_a`, which Inauguration cannot compile: \
             it calls `b`, which Inauguration cannot compile: \
             it calls `a`, which Inauguration cannot compile, \
             a circle of calls Inauguration cannot compile in any order"
        );
        let error = compile(entry, &[calling("demo_r", Expr::IntLit(1))])
            .expect_err("a call to it must fail");
        assert_eq!(
            error,
            "`main` calls `demo_r`, which Inauguration cannot compile: \
             it calls `r`, which Inauguration cannot compile, \
             a circle of calls Inauguration cannot compile in any order"
        );
    }

    /// The reason that names a statement Inauguration cannot follow.
    const UNFOLLOWED: &str =
        "at its top level, and Inauguration cannot follow what it does while the package loads";

    #[test]
    fn a_statement_inauguration_cannot_follow_refuses_the_whole_package() {
        for (entry, callee, reason) in [
            // Both properties receive the second function.
            (
                "exports.f = () => 1;\nexports.g = exports.f = () => 2;\n",
                "demo_f",
                "a statement of kind `expression_statement` at its top level",
            ),
            // Parentheses do not hide the assignment.
            (
                "function f() { return 1; }\n(f = () => 2);\n",
                "demo_f",
                UNFOLLOWED,
            ),
            // Nor does a block around it.
            (
                "function f() { return 1; }\nif (true) { f = () => 2; }\n",
                "demo_f",
                "a statement of kind `if_statement` at its top level",
            ),
            // A function called at once writes the exports object.
            (
                "exports.f = () => 1;\n(function () { module.exports = {}; })();\n",
                "demo_f",
                UNFOLLOWED,
            ),
            // A function called at once assigns to a declared function.
            (
                "function f() { return 1; }\n(function () { f = () => 2; })();\n",
                "demo_f",
                UNFOLLOWED,
            ),
            // The initializer of a declaration writes the exports object.
            (
                "exports.f = () => 1;\nconst x = (module.exports = {}, 1);\n",
                "demo_f",
                "a statement of kind `lexical_declaration` at its top level",
            ),
            // A function of the package called while the package loads may change any of them.
            (
                "function f() { return 1; }\nfunction reset() { return 0; }\nreset();\n",
                "demo_f",
                UNFOLLOWED,
            ),
            // So may a function of the package handed to another function.
            (
                "exports.f = () => 1;\n[1].forEach(function () {});\n",
                "demo_f",
                UNFOLLOWED,
            ),
            (
                "exports.f = () => 1;\n[1].forEach((function () {}));\n",
                "demo_f",
                UNFOLLOWED,
            ),
            // A function of the package handed to another function runs there.
            (
                "exports.f = () => 1;\nfunction reset() { exports.f = () => 2; }\n[1].forEach(reset);\n",
                "demo_f",
                UNFOLLOWED,
            ),
            (
                "exports.f = () => 1;\nfunction reset() { exports.f = () => 2; }\nnew reset();\n",
                "demo_f",
                UNFOLLOWED,
            ),
            // A function of the package kept in a value and called from there.
            (
                "exports.f = () => 1;\nconst handlers = [() => { exports.f = () => 2; }];\nhandlers[0]();\n",
                "demo_f",
                "a statement of kind `lexical_declaration` at its top level",
            ),
            // A name is read safely only when it is a declared function. Any
            // other name may not be initialized yet.
            ("const g = () => 2;\nexports.f = g;\n", "demo_g", UNFOLLOWED),
            // A descriptor may make a property read-only.
            (
                "Object.defineProperty(exports, \"f\", { value: 42 });\nexports.f = () => 1;\n",
                "demo_f",
                UNFOLLOWED,
            ),
            // The marker makes its property read-only, so a later write to it changes nothing.
            (
                "exports.f = () => 1;\nObject.defineProperty(exports, \"__esModule\", { value: true });\nexports.__esModule = () => 2;\n",
                "demo_f",
                UNFOLLOWED,
            ),
            // A function of the package named `require` is not the module loader.
            (
                "exports.f = () => 1;\nfunction require(s) { exports.f = () => 2; }\nconst x = require(\"fs\");\n",
                "demo_f",
                UNFOLLOWED,
            ),
            // `Object` is not the global one when the package declares a class of that name.
            (
                "exports.f = () => 1;\nclass Object { static defineProperty() { exports.f = () => 2; } }\nObject.defineProperty(exports, \"__esModule\", { value: true });\n",
                "demo_f",
                UNFOLLOWED,
            ),
            // A class named with an escape hides `Object` all the same.
            (
                "exports.f = () => 1;\nclass \\u004fbject { static defineProperty() { exports.f = () => 2; } }\nObject.defineProperty(exports, \"__esModule\", { value: true });\n",
                "demo_f",
                "a statement of kind `class_declaration` at its top level",
            ),
            // A name written with an escape is the same name.
            (
                "exports.f = () => 1;\nexports.\\u0066 = () => 2;\n",
                "demo_f",
                UNFOLLOWED,
            ),
            (
                "function f() { return 1; }\nvar \\u0066 = 42;\n",
                "demo_f",
                UNFOLLOWED,
            ),
            // A logical or compound assignment keeps the first function.
            (
                "exports.f = () => 1;\nexports.f ||= () => 2;\n",
                "demo_f",
                UNFOLLOWED,
            ),
            (
                "exports.f = () => 1;\nexports.f += 1;\n",
                "demo_f",
                UNFOLLOWED,
            ),
            // `delete` removes the property.
            (
                "exports.f = () => 1;\nexports.g = delete exports.f;\n",
                "demo_f",
                UNFOLLOWED,
            ),
            // A pattern on the left assigns as well.
            (
                "function f() { return 1; }\n[f] = [() => 2];\n",
                "demo_f",
                UNFOLLOWED,
            ),
            // `var f = 42` leaves a number where the function was.
            (
                "function f() { return 1; }\nvar f = 42;\n",
                "demo_f",
                "it is defined more than once",
            ),
            // A static block of a class runs while the package loads.
            (
                "exports.f = () => 1;\nclass C { static { exports.f = () => 2; } }\n",
                "demo_f",
                "a statement of kind `class_declaration` at its top level",
            ),
            // A field initializer of a class may run while the package loads.
            (
                "exports.f = () => 1;\nclass C { static x = 1; }\n",
                "demo_f",
                "a statement of kind `class_declaration` at its top level",
            ),
            // An escaped key may name the same property as `exports.f`.
            (
                "exports.f = () => 1;\nexports[\"\\x66\"] = () => 2;\n",
                "demo_f",
                UNFOLLOWED,
            ),
            (
                "exports.f = () => 1;\nmodule.exports = () => 2;\n",
                "demo_f",
                UNFOLLOWED,
            ),
            // `let x` holds for its whole block, so `x` above it is not declared yet.
            (
                "function f() { let x = 1; if (true) { let y = x; let x = 2; return y; } return x; }\n",
                "demo_f",
                "it reads `x` before its declaration",
            ),
            (
                "function f(b) { if (b) { x = 1; let x = 2; return x; } return 0; }\n",
                "demo_f",
                "it assigns to `x` before its declaration",
            ),
        ] {
            let error = compile(entry, &[calling(callee, Expr::IntLit(1))])
                .expect_err("a call to it must fail");
            assert!(
                error.contains(&format!("`main` calls `{callee}`")),
                "{entry}: {error}"
            );
            assert!(error.contains(reason), "{entry}: {error}");
        }
        // A variable read after its declaration in the same block is fine, and
        // a function another one assigns to is still offered when nothing at
        // the top level does.
        let decls = compile(
            "function f() { let x = 1; if (true) { let x = 2; return x; } return x; }\n\
             function g() { f = 1; return 2; }\n",
            &[],
        )
        .expect("compile");
        assert_eq!(
            signatures(&decls),
            vec![("demo_f".to_string(), vec![], Typ::Float)]
        );
        // A declared function that reads the exports object in its body is
        // refused alone. It runs only when it is called.
        let decls = compile(
            "exports.g = () => 1;\nfunction reader() { return exports; }\n",
            &[],
        )
        .expect("compile");
        assert_eq!(
            signatures(&decls),
            vec![("demo_g".to_string(), vec![], Typ::Float)]
        );
        // A directive, a `require` of a string and a class of plain methods
        // run nothing Inauguration needs to follow.
        let decls = compile(
            "\"use strict\";\n\
             const fs = require(\"fs\");\n\
             class Point { x() { return 1; } }\n\
             exports.f = (n) => n + 1;\n",
            &[],
        )
        .expect("compile");
        assert_eq!(
            signatures(&decls),
            vec![("demo_f".to_string(), vec![Typ::Float], Typ::Float)]
        );
        // This is what TypeScript writes before and after a function it exports.
        let decls = compile(
            "\"use strict\";\n\
             Object.defineProperty(exports, \"__esModule\", { value: true });\n\
             exports.greet = void 0;\n\
             function greet(name) { return \"hello \" + name; }\n\
             exports.greet = greet;\n",
            &[],
        )
        .expect("compile");
        assert_eq!(
            signatures(&decls),
            vec![("demo_greet".to_string(), vec![Typ::String], Typ::String)]
        );
        // An assignment is read through the one name it uses. The other may be
        // bound at the top level without hiding it.
        for entry in [
            "var module = 0;\nexports.f = () => 1;\n",
            "var exports = 0;\nmodule.exports.f = () => 1;\n",
        ] {
            let decls = compile(entry, &[]).expect("compile");
            assert_eq!(
                signatures(&decls),
                vec![("demo_f".to_string(), vec![], Typ::Float)]
            );
        }
        // A name of the top level that hides `exports` leaves no function to offer.
        for entry in [
            "const exports = {};\nexports.f = () => 1;\n",
            "var module = 0;\nmodule.exports.f = () => 1;\n",
        ] {
            let error = compile(entry, &[]).expect_err("no function is offered");
            assert!(error.contains("declares no function"), "{entry}: {error}");
        }
        // The marker leaves every other property alone, a property assigned from
        // a declared function is not offered under that name, and a comment
        // between the methods of a class runs nothing.
        for (entry, name) in [
            (
                "Object.defineProperty(exports, \"__esModule\", { value: true });\nexports.f = () => 1;\n",
                "demo_f",
            ),
            (
                "class Point { /* coordinate */ x() { return 1; } }\nexports.f = () => 1;\n",
                "demo_f",
            ),
        ] {
            let decls = compile(entry, &[]).expect("compile");
            assert_eq!(
                signatures(&decls),
                vec![(name.to_string(), vec![], Typ::Float)]
            );
        }
        let decls = compile(
            "function greet() { return 1; }\nexports.alias = greet;\n",
            &[],
        )
        .expect("compile");
        assert_eq!(
            signatures(&decls),
            vec![("demo_greet".to_string(), vec![], Typ::Float)]
        );
        // A call to anything else runs code while the package loads.
        let error = compile(
            "const fs = require(\"fs\").default;\nexports.f = (n) => n + 1;\n",
            &[calling("demo_f", Expr::IntLit(1))],
        )
        .expect_err("a call to it must fail");
        assert!(error.contains(UNFOLLOWED), "{error}");
    }

    #[test]
    fn the_entry_must_stay_inside_the_package() {
        // The package and the file outside it both live under one directory
        // that belongs to this test alone.
        let root = scratch();
        let temp = root.join("package");
        std::fs::create_dir_all(&temp).expect("package dir");
        std::fs::write(temp.join("package.json"), r#"{"main":"../outside.js"}"#)
            .expect("package.json");
        std::fs::write(root.join("outside.js"), "exports.f = () => 1;\n").expect("outside");
        let error = npm_package_functions(&temp, "demo", &[]).expect_err("outside the package");
        assert!(error.contains("has no entry `../outside.js`"), "{error}");
        let _ = std::fs::remove_dir_all(&root);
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
            vec![("demo_one".to_string(), Vec::new(), Typ::Float)]
        );
        let _ = std::fs::remove_dir_all(&temp);
    }
}
