//! The Core IR type `f32`: a 32-bit float whose every result is exact to the bit.
//!
//! A front gives a value this type with [`typ`]. A value is stored as the
//! built-in `Float` holding a number exact in 32 bits. [`lower_module`] gives
//! the arithmetic its meaning: every step is computed in 64 bits and rounded
//! to 32. For `+`, `-`, `*` and `/` that is the
//! result of the 32-bit operation, because a second rounding cannot change the
//! first when the operands have 24 significant bits and the intermediate result
//! has 53 (Figueroa, "When is double rounding innocuous?", 1995; Roux,
//! "Innocuous Double Rounding of Basic Arithmetic Operations", 2014).
//!
//! The other operations move bits or work on whole numbers, where each step is
//! exact. A front names them as calls, such as `#float32-floor`, and the same
//! lowering writes them in basic Core IR. All of it is ordinary Core IR, so
//! every backend lowers it with operations it already has.

use super::{Decl, Expr, FloatVal, LoopKind, Stmt, Typ, UnifiedModule};
use crate::parser_registry::ParserId;
use std::collections::HashMap;

/// How every front spells the type.
pub(crate) const NAME: &str = "f32";
/// A decimal literal whose readings in 32 and 64 bits differ keeps its digits
/// until a type names its width.
pub(crate) const LITERAL: &str = "#float32-literal";

const ROUND: &str = "float-cast-f32";
const BITS: &str = "float-to-bits-f32";
const FROM_BITS: &str = "bits-to-float-f32";
const FROM_INT: &str = "int-to-float-f32";

/// Locals the lowering introduces. `#` cannot begin a name written in source.
const VALUE: &str = "#float32-value-";
const OTHER: &str = "#float32-other-";
const WHOLE: &str = "#float32-whole-";

/// The first 32-bit float that is a whole number with no whole number before
/// it. A smaller float has a whole-number truncation, and a distance from it,
/// that 64 bits hold exactly.
const WHOLE_LIMIT: f64 = 8388608.0;

pub(crate) fn typ() -> Typ {
    Typ::Named(NAME.into())
}

pub(crate) fn is_f32(typ: &Typ) -> bool {
    matches!(typ, Typ::Named(name) if name == NAME)
}

/// A decimal literal. One that is exact in 32 bits reads the same at either
/// width. Another keeps its digits, because reading it in 64 bits and rounding
/// again can give another number than reading it in 32 bits.
pub(crate) fn literal(digits: &str, value: f64) -> Expr {
    if f64::from(value as f32) == value {
        Expr::FloatLit(FloatVal(value))
    } else {
        unary(LITERAL, Expr::StringLit(digits.to_string()))
    }
}

/// A module that does not name the type reads every literal in 64 bits, as it
/// always did. Only a module that names the type keeps the digits of a literal
/// until [`lower_module`] reads them.
pub(crate) fn materialize_unused_literals(module: &mut UnifiedModule) {
    if module.decls.iter().any(decl_names_f32) {
        return;
    }
    crate::core_opt::map_decl_exprs_mut(&mut module.decls, &mut read_literals_in_64_bits);
}

/// Reads in 64 bits every literal of the expression that kept its digits.
pub(crate) fn read_literals_in_64_bits(expr: &mut Expr) {
    if let Expr::Unary { op, expr: digits } = expr
        && op == LITERAL
        && let Expr::StringLit(digits) = digits.as_ref()
    {
        *expr = Expr::FloatLit(FloatVal(digits.parse::<f64>().unwrap_or(f64::NAN)));
    }
}

/// The call a front writes for a method of the type. `count` is the number of
/// arguments after the receiver, which comes first. `None` when the method is
/// not one of the type or the count is wrong.
pub(crate) fn operation(method: &str, count: usize) -> Option<&'static str> {
    Some(match (method, count) {
        ("to_bits", 0) => "#float32-to-bits",
        ("from_bits", 1) => "#float32-from-bits",
        ("abs", 0) => "#float32-abs",
        ("floor", 0) => "#float32-floor",
        ("ceil", 0) => "#float32-ceil",
        ("round", 0) => "#float32-round",
        ("trunc", 0) => "#float32-trunc",
        ("min", 1) => "#float32-min",
        ("max", 1) => "#float32-max",
        ("to_int", 0) => "#float32-to-int",
        ("to_i32", 0) => "#float32-to-i32",
        ("to_u32", 0) => "#float32-to-u32",
        _ => return None,
    })
}

/// How many operands a call to an operation takes: the receiver, and for the
/// smaller or the larger also the other float.
fn operands_of(name: &str) -> usize {
    if matches!(name, "#float32-min" | "#float32-max") {
        2
    } else {
        1
    }
}

/// The type a call to an operation gives, for as long as it is a call.
pub(crate) fn call_result(name: &str) -> Option<Typ> {
    Some(match name {
        "#float32-to-bits" | "#float32-to-int" | "#float32-to-i32" | "#float32-to-u32" => Typ::Int,
        "#float32-from-bits" | "#float32-abs" | "#float32-floor" | "#float32-ceil"
        | "#float32-round" | "#float32-trunc" | "#float32-min" | "#float32-max" => typ(),
        _ => return None,
    })
}

/// The type an operation of Core IR gives, or `None` for any other operation.
pub(crate) fn unary_result(op: &str) -> Option<Typ> {
    match op {
        ROUND | FROM_BITS | FROM_INT | "uint-to-float-f32" => Some(typ()),
        "int-to-float" | "bits-to-float-f64" => Some(Typ::Float),
        BITS | "float-to-bits-f64" => Some(Typ::Int),
        op if op.starts_with("float-saturate-") => Some(Typ::Int),
        _ => None,
    }
}

/// Give every `f32` in the module its exact meaning.
///
/// Each arithmetic step on values of the type is followed by a rounding. A
/// literal takes the width of the type it is given to, and an integer becomes
/// the nearest float where the type asks for one. A caller gives a parameter
/// of the type an exact value, because the lowering rounds the argument at the
/// call. After it, storage of every kind takes the built-in `Float`. In `.in`
/// arithmetic, an integer beside a `Float` also needs an explicit conversion
/// before the Core IR verifier checks the operands. Lowering is idempotent.
///
/// The result names each function that has a float in its signature, with the
/// width of each. A signature has lost the type by then, and the one who calls
/// the function still needs the width to pass a float as the convention of C
/// says.
///
/// The compiler runs this for the fronts that give a value the type. The Rust
/// front gives the floats of Rust their exact meaning in Core IR of its own,
/// and a module of that front is never given this lowering: its widening casts
/// leave no trace in Core IR, and reading its values as this type would round
/// the other operand of a comparison.
/// The floats in the signatures of a module: for each function that has one,
/// the width in bits of each of its parameters, zero for a parameter that is
/// not a float, and of its result.
#[derive(Clone, Debug, Default)]
pub(crate) struct FloatSignatures {
    functions: HashMap<String, (Vec<u8>, Option<u8>)>,
}

impl FloatSignatures {
    /// The widths of the parameters of the function and of its result, for a
    /// function that has a float in its signature.
    pub(crate) fn get(&self, name: &str) -> Option<&(Vec<u8>, Option<u8>)> {
        self.functions.get(name)
    }

    fn record(&mut self, name: &str, params: &[(String, Typ)], ret: &Typ) {
        let widths: Vec<u8> = params.iter().map(|(_, typ)| width(typ)).collect();
        let result = width(ret);
        if widths.iter().any(|width| *width != 0) || result != 0 {
            self.functions
                .insert(name.to_string(), (widths, (result != 0).then_some(result)));
        }
    }
}

/// The width in bits of a float in a signature, and zero for anything else.
pub(crate) fn width(typ: &Typ) -> u8 {
    if is_f32(typ) {
        32
    } else if *typ == Typ::Float {
        64
    } else {
        0
    }
}

thread_local! {
    /// The floats in the signatures of the module the compiler is lowering to native code.
    static SIGNATURES: std::cell::RefCell<Option<FloatSignatures>> =
        const { std::cell::RefCell::new(None) };
}

/// Lends the signatures to the native lowerer for as long as it lives.
pub(crate) struct SignatureGuard(Option<FloatSignatures>);

impl SignatureGuard {
    pub(crate) fn lend(signatures: FloatSignatures) -> Self {
        Self(SIGNATURES.with(|held| held.replace(Some(signatures))))
    }
}

impl Drop for SignatureGuard {
    fn drop(&mut self) {
        SIGNATURES.with(|held| *held.borrow_mut() = self.0.take());
    }
}

/// The signatures lent to the native lowerer, and none when the compiler
/// pipeline lent none.
pub(crate) fn lent_signatures() -> FloatSignatures {
    SIGNATURES
        .with(|held| held.borrow().clone())
        .unwrap_or_default()
}

pub(crate) fn lower_module(
    module: &mut UnifiedModule,
    parser: ParserId,
    quiet_nan: bool,
) -> Result<FloatSignatures, String> {
    let pass = Pass::new(&module.decls, parser, quiet_nan);
    let mut signatures = FloatSignatures::default();
    for decl in &mut module.decls {
        match decl {
            Decl::Function {
                name,
                params,
                ret,
                body,
                ..
            } => {
                signatures.record(name, params, ret);
                pass.function(params, ret, body)?;
                pass.stored(params, ret);
            }
            Decl::Class {
                fields, methods, ..
            } => {
                for method in methods.iter_mut() {
                    if let Decl::Function {
                        name,
                        params,
                        ret,
                        body,
                        ..
                    } = method
                    {
                        signatures.record(name, params, ret);
                        pass.function(params, ret, body)?;
                        pass.stored(params, ret);
                    }
                }
                for (_, typ) in fields {
                    store_as_float(typ);
                }
            }
            Decl::Global {
                typ,
                init: Some(init),
                ..
            } => {
                let env = pass.globals.clone();
                pass.expr(init, Some(typ), &env, &Typ::Void)?;
                store_as_float(typ);
            }
            Decl::Struct { fields, .. } => {
                for (_, typ) in fields {
                    store_as_float(typ);
                }
            }
            _ => {}
        }
    }
    Ok(signatures)
}

/// After the lowering every operation on a value of the type is explicit, so
/// its storage takes the carrier: a local, a field, a global or a signature.
fn store_as_float(typ: &mut Typ) {
    match typ {
        Typ::Named(name) if name == NAME => *typ = Typ::Float,
        Typ::Array(item) | Typ::Vector(item) => store_as_float(item),
        _ => {}
    }
}

#[derive(Clone, Copy)]
enum Whole {
    Floor,
    Ceil,
    Round,
    Trunc,
}

/// Writes a call to an operation in basic Core IR. The receiver is `args[0]`.
/// `id` tells the expansion's temporaries apart from those of an operation
/// nested in it, since a local is known by its name in the whole function.
fn expand(name: &str, mut args: Vec<Expr>, id: u32, quiet_nan: bool) -> Expr {
    let mut receiver = || take(&mut args[0]);
    match name {
        "#float32-to-bits" => unary(BITS, receiver()),
        "#float32-from-bits" => unary(FROM_BITS, receiver()),
        "#float32-abs" => from_bits(binary(
            "&",
            unary(BITS, receiver()),
            Expr::IntLit(0x7fff_ffff),
        )),
        "#float32-floor" => whole_number(Whole::Floor, receiver(), id, quiet_nan),
        "#float32-ceil" => whole_number(Whole::Ceil, receiver(), id, quiet_nan),
        // Rust's `round` comes from the library on every processor and gives
        // a float that is not a number back quiet.
        "#float32-round" => whole_number(Whole::Round, receiver(), id, true),
        "#float32-trunc" => whole_number(Whole::Trunc, receiver(), id, quiet_nan),
        "#float32-min" => smaller_or_larger(true, receiver(), take(&mut args[1]), id),
        "#float32-max" => smaller_or_larger(false, receiver(), take(&mut args[1]), id),
        "#float32-to-int" => saturating(receiver(), "i64"),
        "#float32-to-i32" => saturating(receiver(), "i32"),
        "#float32-to-u32" => saturating(receiver(), "u32"),
        _ => unreachable!("float32: not an operation"),
    }
}

/// The whole number nearest a float, toward zero. The conversion stops at the
/// limits of `width` (`i64`, `i32` or `u32`) and gives zero for a float that is
/// not a number, as a cast in Rust does.
fn saturating(value: Expr, width: &str) -> Expr {
    unary(&format!("float-saturate-{width}"), value)
}

/// A local of an expansion, apart from those of other expansions.
fn temp(prefix: &str, id: u32) -> String {
    format!("{prefix}{id}")
}

/// The smaller or the larger of two floats. A float that is not a number loses
/// against one that is, and of two zeros the negative one is the smaller and
/// the positive one the larger, as IEEE 754 decides.
fn smaller_or_larger(min: bool, left: Expr, right: Expr, id: u32) -> Expr {
    if repeatable(&left) && repeatable(&right) {
        let tie = (left.clone(), right.clone());
        return ordered(min, left, right, tie);
    }
    let (value, other) = (temp(VALUE, id), temp(OTHER, id));
    let (value, other) = (value.as_str(), other.as_str());
    let (left, right, body) = match (repeatable(&left), repeatable(&right)) {
        (true, false) => (left, ident(other), vec![bind(other, right)]),
        (false, true) => (ident(value), right, vec![bind(value, left)]),
        _ => (
            ident(value),
            ident(other),
            vec![bind(value, left), bind(other, right)],
        ),
    };
    block(
        body,
        ordered(min, left.clone(), right.clone(), (left, right)),
    )
}

/// Two floats that are neither less nor greater are equal, or one of them is
/// not a number: then the one that is a number is the result. Equal floats
/// differ only as zeros of different signs, and there the sign decides.
/// `tie` holds expressions for the two floats to read once they are known to
/// be equal.
fn ordered(min: bool, left: Expr, right: Expr, tie: (Expr, Expr)) -> Expr {
    let (smaller, larger) = if min {
        (&left, &right)
    } else {
        (&right, &left)
    };
    let negative = binary(
        "!=",
        binary("&", unary(BITS, left.clone()), Expr::IntLit(0x8000_0000)),
        Expr::IntLit(0),
    );
    // A negative zero is the smaller and a positive zero the larger.
    let (negative_zero, positive_zero) = if min {
        (tie.0.clone(), tie.1.clone())
    } else {
        (tie.1.clone(), tie.0.clone())
    };
    conditional(
        binary("<", left.clone(), right.clone()),
        smaller.clone(),
        conditional(
            binary("<", right.clone(), left.clone()),
            larger.clone(),
            conditional(
                binary("!=", left.clone(), left.clone()),
                tie.1.clone(),
                conditional(
                    binary("!=", right.clone(), right.clone()),
                    tie.0.clone(),
                    conditional(negative, negative_zero, positive_zero),
                ),
            ),
        ),
    )
}

/// Rounds to a whole number with arithmetic that is exact at every step.
///
/// The local `WHOLE` is the truncation of the float. For a floor it is one too high when
/// the float is below zero and not whole. A float that is not a number, has no
/// end, or is already as large as [`WHOLE_LIMIT`] is its own answer, because no
/// float of that size has a fraction. The ceiling is the negation of the floor
/// of the negation, which keeps the sign of a zero result.
fn whole_number(kind: Whole, original: Expr, id: u32, quiet_nan: bool) -> Expr {
    let value_name = temp(VALUE, id);
    let whole_name = temp(WHOLE, id);
    let (value, whole) = (value_name.as_str(), whole_name.as_str());
    let source = match kind {
        Whole::Ceil => unary("-", ident(value)),
        _ => ident(value),
    };
    let result = match kind {
        Whole::Floor => floor_of(&source, whole),
        Whole::Ceil => unary("-", floor_of(&source, whole)),
        Whole::Trunc => trunc_of(&source, whole),
        Whole::Round => round_of(&source, whole),
    };
    let result = block(
        vec![Stmt::Let(
            whole.to_string(),
            Some(typ()),
            narrow(unary("int-to-float", unary("float-to-int", source))),
        )],
        result,
    );
    // A float that is not a number is its own answer. Rust's rounding follows
    // the processor: on AArch64 it leaves the float quiet, as the instruction
    // of the processor does and as adding it to itself does, and on x86_64 it
    // returns the float with the bits it came with.
    let unchanged = if quiet_nan {
        conditional(
            binary("!=", ident(value), ident(value)),
            step("+", ident(value), ident(value)),
            ident(value),
        )
    } else {
        ident(value)
    };
    let result = conditional(limited(value, WHOLE_LIMIT), result, unchanged);
    block(
        vec![Stmt::Let(value.to_string(), Some(typ()), original)],
        result,
    )
}

/// Rust f64 uses the same exact fraction test as f32, but never narrows the
/// receiver or its truncation. At 2^52 and above every finite f64 is integral.
pub(crate) fn round_f64(original: Expr, id: u32) -> Expr {
    let value = temp("#float64-value-", id);
    let whole = temp("#float64-whole-", id);
    let rounded = block(
        vec![Stmt::Let(
            whole.clone(),
            Some(Typ::Float),
            unary("int-to-float", unary("float-to-int", ident(&value))),
        )],
        round_of(&ident(&value), &whole),
    );
    // Only a signaling NaN changes in this arm: addition quiets it as round does.
    let unchanged = conditional(
        binary("!=", ident(&value), ident(&value)),
        binary("+", ident(&value), ident(&value)),
        ident(&value),
    );
    let limit = (1_u64 << (f64::MANTISSA_DIGITS - 1)) as f64;
    let result = conditional(limited(&value, limit), rounded, unchanged);
    block(vec![Stmt::Let(value, Some(Typ::Float), original)], result)
}

/// Whether a float can be rounded as a whole number.
fn limited(value: &str, limit: f64) -> Expr {
    binary(
        "&&",
        binary(">=", ident(value), Expr::FloatLit(FloatVal(-limit))),
        binary("<", ident(value), Expr::FloatLit(FloatVal(limit))),
    )
}

fn floor_of(source: &Expr, whole: &str) -> Expr {
    conditional(
        binary(">", ident(whole), source.clone()),
        step("-", ident(whole), float_literal(1.0)),
        conditional(
            binary("<", ident(whole), source.clone()),
            ident(whole),
            source.clone(),
        ),
    )
}

/// The whole number toward zero. A float that is whole is itself, so that a
/// negative zero keeps its sign, and a float below one that is not whole gives
/// a zero with its sign.
fn trunc_of(source: &Expr, whole: &str) -> Expr {
    let zero = Expr::FloatLit(FloatVal(0.0));
    conditional(
        binary("!=", ident(whole), source.clone()),
        conditional(
            binary("==", ident(whole), zero.clone()),
            conditional(
                binary("<", source.clone(), zero),
                unary("-", ident(whole)),
                ident(whole),
            ),
            ident(whole),
        ),
        source.clone(),
    )
}

/// Halfway goes away from zero. The difference and adjustments are exact at
/// either width; adding 0.5 before truncation would round the predecessor of
/// 0.5 up to 1.0. The f32 pass gives these operations their receiver's width.
fn round_of(source: &Expr, whole: &str) -> Expr {
    let fraction = binary("-", source.clone(), ident(whole));
    let one = Expr::FloatLit(FloatVal(1.0));
    conditional(
        binary(">=", fraction.clone(), Expr::FloatLit(FloatVal(0.5))),
        binary("+", ident(whole), one.clone()),
        conditional(
            binary("<=", fraction, Expr::FloatLit(FloatVal(-0.5))),
            binary("-", ident(whole), one),
            trunc_of(source, whole),
        ),
    )
}

/// Whether an expression may be evaluated more than once without another
/// effect: it reads, and calls nothing.
fn repeatable(expr: &Expr) -> bool {
    match expr {
        Expr::Ident(_) | Expr::IntLit(_) | Expr::FloatLit(_) | Expr::BoolLit(_) => true,
        Expr::Unary { expr, .. } | Expr::Field { base: expr, .. } => repeatable(expr),
        Expr::Binary { lhs, rhs, .. }
        | Expr::Index {
            base: lhs,
            index: rhs,
            ..
        } => repeatable(lhs) && repeatable(rhs),
        _ => false,
    }
}

/// One step of arithmetic on the type, rounded.
fn step(op: &str, left: Expr, right: Expr) -> Expr {
    narrow(binary(op, left, right))
}

/// A literal of the type. It is exact in 32 bits, and the rounding marks it as
/// a value of the type and folds away.
fn float_literal(value: f64) -> Expr {
    narrow(Expr::FloatLit(FloatVal(value)))
}

/// Round a `Float` to the 24 significant bits of the type. The result is exact
/// in 32 bits.
fn narrow(value: Expr) -> Expr {
    unary(ROUND, value)
}

fn from_bits(bits: Expr) -> Expr {
    unary(FROM_BITS, bits)
}

fn unary(op: &str, value: Expr) -> Expr {
    Expr::Unary {
        op: op.into(),
        expr: Box::new(value),
    }
}

fn binary(op: &str, left: Expr, right: Expr) -> Expr {
    Expr::Binary {
        op: op.into(),
        lhs: Box::new(left),
        rhs: Box::new(right),
    }
}

fn ident(name: &str) -> Expr {
    Expr::Ident(name.to_string())
}

fn conditional(condition: Expr, then: Expr, otherwise: Expr) -> Expr {
    Expr::Conditional {
        cond: Box::new(condition),
        then_expr: Box::new(then),
        else_expr: Box::new(otherwise),
    }
}

/// A value of the type bound to a local.
fn bind(name: &str, value: Expr) -> Stmt {
    Stmt::Let(name.to_string(), Some(typ()), value)
}

fn block(body: Vec<Stmt>, result: Expr) -> Expr {
    Expr::Block {
        body,
        result: Some(Box::new(result)),
    }
}

fn take(expr: &mut Expr) -> Expr {
    std::mem::replace(expr, Expr::UnitLit)
}

/// Whether a type is the type or holds it.
fn names_f32(typ: &Typ) -> bool {
    match typ {
        Typ::Array(item) | Typ::Vector(item) => names_f32(item),
        _ => is_f32(typ),
    }
}

/// Whether a declaration gives a value the type.
fn decl_names_f32(decl: &Decl) -> bool {
    match decl {
        Decl::Function {
            params, ret, body, ..
        } => {
            names_f32(ret)
                || params.iter().any(|(_, typ)| names_f32(typ))
                || body.iter().any(stmt_names_f32)
        }
        Decl::Struct { fields, .. } => fields.iter().any(|(_, typ)| names_f32(typ)),
        Decl::Class {
            fields, methods, ..
        } => fields.iter().any(|(_, typ)| names_f32(typ)) || methods.iter().any(decl_names_f32),
        Decl::Global { typ, .. } => names_f32(typ),
        _ => false,
    }
}

fn stmt_names_f32(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Declare(_, typ) => names_f32(typ),
        Stmt::Let(_, typ, value) => typ.as_ref().is_some_and(names_f32) || expr_names_f32(value),
        Stmt::Expr(expr) | Stmt::Throw(expr) => expr_names_f32(expr),
        Stmt::If {
            then_body,
            else_body,
            ..
        } => then_body.iter().chain(else_body).any(stmt_names_f32),
        Stmt::Loop { body, .. } => body.iter().any(stmt_names_f32),
        Stmt::Match { arms, .. } => arms.iter().any(|arm| arm.body.iter().any(stmt_names_f32)),
        Stmt::Try { body, catches, .. } => {
            body.iter().any(stmt_names_f32)
                || catches
                    .iter()
                    .any(|catch| catch.body.iter().any(stmt_names_f32))
        }
        _ => false,
    }
}

/// A block or a closure inside an expression may name the type in a local.
fn expr_names_f32(expr: &Expr) -> bool {
    match expr {
        Expr::Block { body, result } => {
            body.iter().any(stmt_names_f32) || result.as_deref().is_some_and(expr_names_f32)
        }
        Expr::Closure {
            params, ret, body, ..
        } => {
            names_f32(ret)
                || params.iter().any(|(_, typ)| names_f32(typ))
                || body.iter().any(stmt_names_f32)
        }
        other => {
            let mut found = false;
            crate::core_ir::for_each_expr_child(other, &mut |child| found |= expr_names_f32(child));
            found
        }
    }
}

/// The width an operand lends to an operation.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Width {
    /// A value of the type.
    Narrow,
    /// A value of another width, which the result takes.
    Wide,
    /// A literal that is exact in 32 bits, so it belongs to either width.
    Either,
}

struct Pass {
    /// The parameters and the return type of each function, by name.
    signatures: HashMap<String, (Vec<Typ>, Typ)>,
    /// The fields of each struct and class, by name.
    fields: HashMap<String, HashMap<String, Typ>>,
    globals: HashMap<String, Typ>,
    /// JSON Core IR already specifies conversions for 64-bit arithmetic.
    promote_integers: bool,
    /// Tells the temporaries of one expansion from those of the next.
    expansions: std::cell::Cell<u32>,
    /// Whether a rounding leaves a float that is not a number quiet, as on
    /// AArch64, or with the bits it came with, as on x86_64.
    quiet_nan: bool,
}

impl Pass {
    fn new(decls: &[Decl], parser: ParserId, quiet_nan: bool) -> Self {
        let mut signatures = HashMap::new();
        let mut fields = HashMap::new();
        let mut globals = HashMap::new();
        let mut record = |decl: &Decl| match decl {
            Decl::Function {
                name, params, ret, ..
            } => {
                signatures.insert(
                    name.clone(),
                    (
                        params.iter().map(|(_, typ)| typ.clone()).collect(),
                        ret.clone(),
                    ),
                );
            }
            Decl::Struct {
                name,
                fields: declared,
                ..
            }
            | Decl::Class {
                name,
                fields: declared,
                ..
            } => {
                fields.insert(name.clone(), declared.iter().cloned().collect());
            }
            Decl::Global { name, typ, .. } => {
                globals.insert(name.clone(), typ.clone());
            }
            _ => {}
        };
        for decl in decls {
            record(decl);
            if let Decl::Class { methods, .. } = decl {
                for method in methods {
                    record(method);
                }
            }
        }
        Pass {
            signatures,
            fields,
            globals,
            promote_integers: matches!(parser, ParserId::In | ParserId::Inx),
            expansions: std::cell::Cell::new(0),
            quiet_nan,
        }
    }

    /// A signature is stored with the carrier once its function is lowered.
    fn stored(&self, params: &mut [(String, Typ)], ret: &mut Typ) {
        for (_, typ) in params {
            store_as_float(typ);
        }
        store_as_float(ret);
    }

    /// The number of the next expansion.
    fn next_expansion(&self) -> u32 {
        let id = self.expansions.get();
        self.expansions.set(id + 1);
        id
    }

    fn function(
        &self,
        params: &[(String, Typ)],
        ret: &Typ,
        body: &mut [Stmt],
    ) -> Result<(), String> {
        let mut env = self.globals.clone();
        env.extend(params.iter().cloned());
        self.statements(body, &mut env, ret)
    }

    fn statements(
        &self,
        stmts: &mut [Stmt],
        env: &mut HashMap<String, Typ>,
        ret: &Typ,
    ) -> Result<(), String> {
        for stmt in stmts {
            match stmt {
                Stmt::Declare(name, typ) => {
                    env.insert(name.clone(), typ.clone());
                    store_as_float(typ);
                }
                Stmt::Let(name, typ, value) => {
                    let declared = typ.clone();
                    let actual = self.expr(value, declared.as_ref(), env, ret)?;
                    if let Some(typ) = declared.or(actual) {
                        env.insert(name.clone(), typ);
                    }
                    if let Some(typ) = typ {
                        store_as_float(typ);
                    }
                }
                Stmt::Assign(name, value) => {
                    let expected = env.get(name).cloned();
                    self.expr(value, expected.as_ref(), env, ret)?;
                }
                Stmt::IndexAssign { base, index, value } => {
                    let element = match self.expr(base, None, env, ret)? {
                        Some(Typ::Array(item)) | Some(Typ::Vector(item)) => Some(*item),
                        _ => None,
                    };
                    self.expr(index, None, env, ret)?;
                    self.expr(value, element.as_ref(), env, ret)?;
                }
                Stmt::FieldAssign { base, name, value } => {
                    let field = self.field_type(base, name, env, ret)?;
                    self.expr(value, field.as_ref(), env, ret)?;
                }
                Stmt::Return(value) => {
                    if let Some(value) = value {
                        self.expr(value, Some(ret), env, ret)?;
                    }
                }
                Stmt::If {
                    cond,
                    then_body,
                    else_body,
                } => {
                    self.expr(cond, None, env, ret)?;
                    self.statements(then_body, env, ret)?;
                    self.statements(else_body, env, ret)?;
                }
                Stmt::Loop { kind, cond, body } => {
                    if let LoopKind::For { binding } = kind {
                        env.insert(binding.clone(), Typ::Int);
                    }
                    if let Some(cond) = cond {
                        self.expr(cond, None, env, ret)?;
                    }
                    self.statements(body, env, ret)?;
                }
                Stmt::Match { scrutinee, arms } => {
                    self.expr(scrutinee, None, env, ret)?;
                    for arm in arms {
                        if let Some(guard) = &mut arm.guard {
                            self.expr(guard, None, env, ret)?;
                        }
                        self.statements(&mut arm.body, env, ret)?;
                    }
                }
                Stmt::Throw(value) => {
                    self.expr(value, None, env, ret)?;
                }
                Stmt::Try { body, catches } => {
                    self.statements(body, env, ret)?;
                    for catch in catches {
                        self.statements(&mut catch.body, env, ret)?;
                    }
                }
                Stmt::Expr(value) => {
                    self.expr(value, None, env, ret)?;
                }
                Stmt::Break | Stmt::Continue | Stmt::Propagate => {}
            }
        }
        Ok(())
    }

    /// Lowers an expression for the type of the place it goes to, when that is
    /// known, makes it that type, and returns the type it has now.
    fn expr(
        &self,
        expr: &mut Expr,
        expected: Option<&Typ>,
        env: &HashMap<String, Typ>,
        ret: &Typ,
    ) -> Result<Option<Typ>, String> {
        let actual = self.lower(expr, expected, env, ret)?;
        self.coerce(expr, actual, expected)
    }

    fn lower(
        &self,
        expr: &mut Expr,
        expected: Option<&Typ>,
        env: &HashMap<String, Typ>,
        ret: &Typ,
    ) -> Result<Option<Typ>, String> {
        let f32 = expected.is_some_and(is_f32);
        match expr {
            Expr::Unary { op, expr: value } if op == LITERAL => {
                let Expr::StringLit(digits) = value.as_ref() else {
                    return Err("float32: a literal has no digits".into());
                };
                let value = Expr::FloatLit(FloatVal(read(digits, f32)?));
                *expr = if f32 { narrow(value) } else { value };
                Ok(Some(if f32 { typ() } else { Typ::Float }))
            }
            // A literal exact in 32 bits belongs to the type as it is. The
            // rounding marks it as a value of the type and folds away.
            Expr::FloatLit(_) => {
                if f32 {
                    *expr = narrow(take(expr));
                }
                Ok(Some(if f32 { typ() } else { Typ::Float }))
            }
            Expr::IntLit(_) if f32 => {
                *expr = unary(FROM_INT, take(expr));
                Ok(Some(typ()))
            }
            Expr::Ident(_) => Ok(self.leaf_type(expr, env)),
            Expr::Unary { op, expr: value } => match op.as_str() {
                "-" => self.expr(value, expected, env, ret),
                "!" => {
                    self.expr(value, None, env, ret)?;
                    Ok(Some(Typ::Bool))
                }
                // A step that is already rounded is left with one rounding.
                ROUND => {
                    self.expr(value, None, env, ret)?;
                    if matches!(
                        value.as_ref(),
                        Expr::Unary { op, .. } if op == ROUND
                    ) {
                        *expr = take(value);
                    }
                    Ok(Some(typ()))
                }
                _ => {
                    self.expr(value, None, env, ret)?;
                    Ok(self.leaf_type(expr, env))
                }
            },
            Expr::Binary { .. } => self.binary(expr, expected, env, ret),
            Expr::Call { callee, args } => {
                let name = match callee.as_ref() {
                    Expr::Ident(name) => Some(name.as_str()),
                    _ => None,
                };
                let operands = match name.filter(|name| call_result(name).is_some()) {
                    Some(name) if args.len() == operands_of(name) => {
                        Some((name, std::mem::take(args)))
                    }
                    _ => None,
                };
                if let Some((name, mut operands)) = operands {
                    // The receiver is a value of the type.
                    if name != "#float32-from-bits" {
                        self.expr(&mut operands[0], Some(&typ()), env, ret)?;
                    }
                    for operand in &mut operands[1..] {
                        self.expr(operand, None, env, ret)?;
                    }
                    // The expansion gives the type wherever it sits, as the call
                    // did, and not only where a place asks for the type.
                    let own = matches!(call_result(name), Some(result) if is_f32(&result));
                    let expected = if own { Some(typ()) } else { expected.cloned() };
                    let id = self.next_expansion();
                    *expr = expand(name, operands, id, self.quiet_nan);
                    return self.lower(expr, expected.as_ref(), env, ret);
                }
                if let Some((params, returns)) = name.and_then(|name| self.signatures.get(name)) {
                    let count = params.len().min(args.len());
                    for (arg, param) in args.iter_mut().zip(params) {
                        self.expr(arg, Some(param), env, ret)?;
                    }
                    for arg in &mut args[count..] {
                        self.expr(arg, None, env, ret)?;
                    }
                    return Ok(Some(returns.clone()));
                }
                for arg in args.iter_mut() {
                    self.expr(arg, None, env, ret)?;
                }
                Ok(name
                    .and_then(crate::core_ir_verifier::intrinsic_return_type)
                    .cloned())
            }
            Expr::Field { base, name } => self.field_type(base, name, env, ret),
            Expr::Index { base, index } => {
                self.expr(base, None, env, ret)?;
                self.expr(index, None, env, ret)?;
                Ok(match self.leaf_type(base, env) {
                    Some(Typ::Array(item)) | Some(Typ::Vector(item)) => Some(*item),
                    _ => None,
                })
            }
            Expr::ArrayLit(items) => {
                let element = match expected {
                    Some(Typ::Array(item)) => Some((**item).clone()),
                    _ => None,
                };
                for item in items {
                    self.expr(item, element.as_ref(), env, ret)?;
                }
                Ok(element.map(|item| Typ::Array(Box::new(item))))
            }
            Expr::StructInit { name, fields } => {
                let declared = self.fields.get(name);
                for (field, value) in fields {
                    let expected = declared.and_then(|fields| fields.get(field));
                    self.expr(value, expected, env, ret)?;
                }
                Ok(Some(Typ::Named(name.clone())))
            }
            Expr::Conditional {
                cond,
                then_expr,
                else_expr,
            } => {
                self.expr(cond, None, env, ret)?;
                // A branch that is a literal is lowered after the other branch
                // and takes its width, as a literal operand takes the width of
                // the other operand. Lowered first it would be read in 64
                // bits wherever nothing around names the type, and a literal
                // that keeps its digits would lose them.
                let (left, right) = match (literal_branch(then_expr), literal_branch(else_expr)) {
                    (false, true) => {
                        let left = self.expr(then_expr, expected, env, ret)?;
                        let width = if is_narrow(&left) {
                            Some(typ())
                        } else {
                            expected.cloned()
                        };
                        (left, self.expr(else_expr, width.as_ref(), env, ret)?)
                    }
                    (true, false) => {
                        let right = self.expr(else_expr, expected, env, ret)?;
                        let width = if is_narrow(&right) {
                            Some(typ())
                        } else {
                            expected.cloned()
                        };
                        (self.expr(then_expr, width.as_ref(), env, ret)?, right)
                    }
                    _ => (
                        self.expr(then_expr, expected, env, ret)?,
                        self.expr(else_expr, expected, env, ret)?,
                    ),
                };
                Ok(joined(left, right))
            }
            Expr::MatchValue { scrutinee, arms } => {
                self.expr(scrutinee, None, env, ret)?;
                let mut result = None;
                for arm in arms {
                    if let Some(guard) = &mut arm.guard {
                        self.expr(guard, None, env, ret)?;
                    }
                    let inner = env.clone();
                    let typ = self.expr(&mut arm.value, expected, &inner, ret)?;
                    result = joined(result, typ);
                }
                Ok(result)
            }
            Expr::Block { body, result } => {
                let mut inner = env.clone();
                self.statements(body, &mut inner, ret)?;
                match result {
                    Some(result) => self.expr(result, expected, &inner, ret),
                    None => Ok(Some(Typ::Void)),
                }
            }
            Expr::Closure {
                params,
                ret: returns,
                body,
                ..
            } => {
                let mut inner = env.clone();
                inner.extend(params.iter().cloned());
                self.statements(body, &mut inner, returns)?;
                for (_, typ) in params {
                    store_as_float(typ);
                }
                store_as_float(returns);
                Ok(None)
            }
            Expr::UnitLit => Ok(Some(Typ::Void)),
            Expr::StringLit(_) => Ok(Some(Typ::String)),
            Expr::BoolLit(_) => Ok(Some(Typ::Bool)),
            Expr::IntLit(_) => Ok(Some(Typ::Int)),
        }
    }

    /// An operation whose operands have the type keeps its width, and a step
    /// of it is rounded. An operand of another width gives its width to the
    /// result. A literal takes the width of the other operand.
    fn binary(
        &self,
        expr: &mut Expr,
        expected: Option<&Typ>,
        env: &HashMap<String, Typ>,
        ret: &Typ,
    ) -> Result<Option<Typ>, String> {
        let Expr::Binary { op, lhs, rhs } = expr else {
            return Ok(None);
        };
        let arithmetic = matches!(op.as_str(), "+" | "-" | "*" | "/" | "%");
        let comparison = matches!(op.as_str(), "==" | "!=" | "<" | "<=" | ">" | ">=");
        if !(arithmetic || comparison) {
            let left = self.expr(lhs, None, env, ret)?;
            let right = self.expr(rhs, None, env, ret)?;
            let logical = matches!(op.as_str(), "&&" | "||");
            return Ok(match (logical, left, right) {
                (true, _, _) => Some(Typ::Bool),
                (false, Some(Typ::Int), Some(Typ::Int)) => Some(Typ::Int),
                _ => None,
            });
        }
        // A literal waits for the width that the other operand names.
        let literals = [literal_operand(lhs), literal_operand(rhs)];
        let left = if literals[0] {
            None
        } else {
            self.expr(lhs, None, env, ret)?
        };
        let right = if literals[1] {
            None
        } else {
            self.expr(rhs, None, env, ret)?
        };
        let widths = [
            width_of(left.as_ref(), literals[0]),
            width_of(right.as_ref(), literals[1]),
        ];
        let Some(_) = widths.iter().flatten().next() else {
            return Ok(match (left, right) {
                (Some(Typ::Int), Some(Typ::Int)) => Some(Typ::Int),
                _ => None,
            });
        };
        let is_narrow = !widths.contains(&Some(Width::Wide))
            && (widths.contains(&Some(Width::Narrow)) || expected.is_some_and(is_f32));
        let width = if is_narrow { typ() } else { Typ::Float };
        for (operand, typ, literal) in [
            (lhs, left.as_ref(), literals[0]),
            (rhs, right.as_ref(), literals[1]),
        ] {
            if literal {
                self.expr(operand, Some(&width), env, ret)?;
            } else if typ == Some(&Typ::Int) {
                if is_narrow {
                    **operand = unary(FROM_INT, take(operand));
                } else if self.promote_integers && matches!(op.as_str(), "+" | "-" | "*" | "/") {
                    **operand = unary("int-to-float", take(operand));
                }
            }
        }
        if !is_narrow || !arithmetic {
            return Ok(Some(if arithmetic { Typ::Float } else { Typ::Bool }));
        }
        *expr = narrow(take(expr));
        Ok(Some(typ()))
    }

    /// Lowers the base of a field access and returns the type of the field.
    fn field_type(
        &self,
        base: &mut Expr,
        name: &str,
        env: &HashMap<String, Typ>,
        ret: &Typ,
    ) -> Result<Option<Typ>, String> {
        self.expr(base, None, env, ret)?;
        Ok(match self.leaf_type(base, env) {
            Some(Typ::Named(owner)) => self
                .fields
                .get(&owner)
                .and_then(|fields| fields.get(name))
                .cloned(),
            _ => None,
        })
    }

    /// Makes an expression of type `actual` one of type `expected`, when
    /// `expected` is the type and the expression is a float or a whole number.
    fn coerce(
        &self,
        expr: &mut Expr,
        actual: Option<Typ>,
        expected: Option<&Typ>,
    ) -> Result<Option<Typ>, String> {
        let (actual, expected) = match (actual, expected) {
            (Some(actual), Some(expected)) => (actual, expected),
            (actual, _) => return Ok(actual),
        };
        if !is_f32(expected) || is_f32(&actual) {
            return Ok(Some(actual));
        }
        match actual {
            Typ::Float => *expr = narrow(take(expr)),
            Typ::Int => *expr = unary(FROM_INT, take(expr)),
            _ => return Ok(Some(actual)),
        }
        Ok(Some(typ()))
    }

    /// The type of an expression that is already a value: a name, a literal or
    /// an operation of the type.
    fn leaf_type(&self, expr: &Expr, env: &HashMap<String, Typ>) -> Option<Typ> {
        match expr {
            Expr::Ident(name) => env.get(name).cloned(),
            Expr::IntLit(_) => Some(Typ::Int),
            Expr::FloatLit(_) => Some(Typ::Float),
            Expr::Unary { op, .. } => unary_result(op),
            _ => None,
        }
    }
}

/// The type of an expression that may take either of two branches.
fn joined(left: Option<Typ>, right: Option<Typ>) -> Option<Typ> {
    match (left, right) {
        (Some(left), Some(right)) if left == right => Some(left),
        (Some(left), Some(right)) if float(&left) || float(&right) => Some(Typ::Float),
        _ => None,
    }
}

fn float(typ: &Typ) -> bool {
    *typ == Typ::Float || is_f32(typ)
}

/// Reads a decimal literal in the width the type names.
fn read(digits: &str, f32: bool) -> Result<f64, String> {
    if !f32 {
        return digits
            .parse::<f64>()
            .map_err(|_| format!("float32: invalid literal `{digits}`"));
    }
    let value: f32 = digits
        .parse()
        .map_err(|_| format!("float32: invalid literal `{digits}`"))?;
    if value.is_finite() {
        Ok(f64::from(value))
    } else {
        Err(format!(
            "float32: literal `{digits}` is out of range for f32"
        ))
    }
}

/// Whether an operand is a literal that still has to choose its width.
fn holds_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Unary { op, expr } if op == LITERAL => true,
        Expr::Unary { op, expr } if op == "-" => holds_literal(expr),
        _ => false,
    }
}

/// A float literal in the module is exact in 32 bits: any other keeps its
/// digits in a wrapper.
fn literal_value(expr: &Expr) -> bool {
    match expr {
        Expr::FloatLit(_) => true,
        Expr::Unary { op, expr } if op == "-" => literal_value(expr),
        _ => false,
    }
}

/// An expression that is a literal or a choice between literals. It has no
/// width of its own and takes the width of the other operand. The `.in` front
/// writes a branch in parentheses as a block with no statement.
pub(crate) fn literal_operand(expr: &Expr) -> bool {
    match unpacked(expr) {
        Expr::Conditional {
            then_expr,
            else_expr,
            ..
        } => literal_operand(then_expr) && literal_operand(else_expr),
        expr => holds_literal(expr) || literal_value(expr),
    }
}

/// A branch of a choice that is a literal of either width.
fn literal_branch(expr: &Expr) -> bool {
    let expr = unpacked(expr);
    holds_literal(expr) || literal_value(expr)
}

/// The expression itself, or the result of a block around it that has no
/// statement of its own.
fn unpacked(expr: &Expr) -> &Expr {
    match expr {
        Expr::Block {
            body,
            result: Some(result),
        } if body.is_empty() => unpacked(result),
        _ => expr,
    }
}

fn is_narrow(typ: &Option<Typ>) -> bool {
    matches!(typ, Some(typ) if is_f32(typ))
}

fn width_of(typ: Option<&Typ>, literal: bool) -> Option<Width> {
    if literal {
        return Some(Width::Either);
    }
    match typ {
        Some(typ) if is_f32(typ) => Some(Width::Narrow),
        Some(Typ::Float) => Some(Width::Wide),
        _ => None,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_ir::Decl;

    /// The rule of the machine the tests run on.
    const QUIET: bool = cfg!(target_arch = "aarch64");

    fn lowered(source: &str) -> UnifiedModule {
        let mut module = crate::in_lang_parse::parse_in_library_source(source).unwrap();
        lower_module(&mut module, ParserId::In, QUIET).unwrap();
        module
    }

    /// The statements of the function `main`.
    fn statements(module: &UnifiedModule) -> &[Stmt] {
        let Some(Decl::Function { body, .. }) = module
            .decls
            .iter()
            .find(|decl| matches!(decl, Decl::Function { name, .. } if name == "main"))
        else {
            panic!("function");
        };
        body
    }

    /// The value of the `let` statement at `index`.
    fn value(module: &UnifiedModule, index: usize) -> &Expr {
        match &statements(module)[index] {
            Stmt::Let(_, _, value) => value,
            other => panic!("{other:?}"),
        }
    }

    /// The value bound to the local `name` in `main`.
    fn bound<'a>(module: &'a UnifiedModule, name: &str) -> &'a Expr {
        statements(module)
            .iter()
            .find_map(|stmt| match stmt {
                Stmt::Let(bound, _, value) if bound == name => Some(value),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no `let {name}`"))
    }

    fn is_operation(op: &str, expr: &Expr) -> bool {
        matches!(expr, Expr::Unary { op: found, .. } if found == op)
    }

    /// The branch itself: the `.in` front writes a branch in parentheses as
    /// a block with no statement.
    fn branch(expr: &Expr) -> &Expr {
        match expr {
            Expr::Block {
                body,
                result: Some(result),
            } if body.is_empty() => result,
            expr => expr,
        }
    }

    fn inner(expr: &Expr) -> &Expr {
        match expr {
            Expr::Unary { expr, .. } => expr,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn arithmetic_is_rounded_after_each_step_and_storage_takes_the_carrier() {
        let module =
            lowered("fn add(a: f32, b: f32) -> f32 { let sum: f32 = a + b; return sum * 2.0; }");
        let Some(Decl::Function {
            params, ret, body, ..
        }) = module.decls.first()
        else {
            panic!("function");
        };
        // A signature takes the carrier once its function is lowered.
        assert!(params.iter().all(|(_, typ)| *typ == Typ::Float) && *ret == Typ::Float);
        let Stmt::Let(_, typ, sum) = &body[0] else {
            panic!("{body:?}");
        };
        // A local of the type is stored as the carrier once its steps are rounded.
        assert_eq!(typ.as_ref(), Some(&Typ::Float));
        assert!(is_operation(ROUND, sum));
        assert!(matches!(
            inner(sum),
            Expr::Binary { op, .. } if op == "+"
        ));
        let Stmt::Return(Some(product)) = &body[1] else {
            panic!("{body:?}");
        };
        assert!(is_operation(ROUND, product));
        // A literal exact in 32 bits joins a step marked with the type. The
        // marking folds away when constants are folded.
        assert!(matches!(
            inner(product),
            Expr::Binary { op, rhs, .. }
                if op == "*" && is_operation(ROUND, rhs) && matches!(inner(rhs), Expr::FloatLit(_))
        ));
    }

    #[test]
    fn a_literal_is_read_in_the_width_of_its_type() {
        let digits = "1.0000000596046447753906250000001";
        let module = lowered(&format!(
            "fn main() -> Int {{ let narrow: f32 = {digits}; let wide: Float = {digits}; return 0; }}"
        ));
        // Reading in 64 bits and rounding again would give 1.0.
        assert!(is_operation(ROUND, value(&module, 0)));
        let Expr::FloatLit(narrow) = inner(value(&module, 0)) else {
            panic!();
        };
        assert_eq!(narrow.0, f64::from(1.000_000_1_f32));
        let Expr::FloatLit(wide) = value(&module, 1) else {
            panic!();
        };
        assert_eq!(wide.0, digits.parse::<f64>().unwrap());
    }

    #[test]
    fn a_literal_beyond_the_type_is_refused() {
        let mut module = crate::in_lang_parse::parse_in_source(
            "fn main() -> Int { let big: f32 = 1e39; return 0; }",
        )
        .unwrap();
        assert!(
            lower_module(&mut module, ParserId::In, QUIET)
                .unwrap_err()
                .contains("out of range")
        );
        let mut module = crate::in_lang_parse::parse_in_source(
            "fn main() -> Float { let big: Float = 1e39; return big; }",
        )
        .unwrap();
        assert!(lower_module(&mut module, ParserId::In, QUIET).is_ok());
    }

    #[test]
    fn operations_are_calls_that_the_shared_lowering_writes_in_basic_ir() {
        // A front names an operation as a call, and every stage that reads
        // types knows what the call gives.
        let parsed = crate::in_lang_parse::parse_in_source(
            "fn half() -> Float { return 0.5; }\nfn main(x: f32, n: Int) -> Int {\nlet a = x.floor().to_bits();\nlet b = f32_from_bits(n);\nlet c = x.min(half());\nlet d = x.to_u32();\nreturn a + n;\n}",
        )
        .unwrap();
        assert!(matches!(
            bound(&parsed, "a"),
            Expr::Call { callee, args, .. }
                if matches!(callee.as_ref(), Expr::Ident(name) if name == "#float32-to-bits")
                    && matches!(args.as_slice(), [Expr::Call { callee, .. }] if matches!(callee.as_ref(), Expr::Ident(name) if name == "#float32-floor"))
        ));
        assert_eq!(
            crate::core_ir_verifier::intrinsic_return_type("#float32-floor"),
            Some(&typ())
        );
        assert_eq!(
            crate::core_ir_verifier::intrinsic_return_type("#float32-to-bits"),
            Some(&Typ::Int)
        );
        assert_eq!(operation("min", 1), Some("#float32-min"));
        assert_eq!(operation("min", 0), None);

        let module = lowered(
            "fn half() -> Float { return 0.5; }\nfn main(x: f32, n: Int) -> Int {\nlet a = x.floor().to_bits();\nlet b = f32_from_bits(n);\nlet c = x.min(half());\nlet d = x.to_u32();\nreturn a + n;\n}",
        );
        assert!(is_operation(BITS, bound(&module, "a")));
        assert!(matches!(bound(&module, "b"), Expr::Unary { op, .. } if op == FROM_BITS));
        assert!(matches!(bound(&module, "c"), Expr::Block { body, .. } if body.len() == 1));
        // The other float is rounded to the type before the two are compared.
        let Expr::Block { body, .. } = bound(&module, "c") else {
            panic!();
        };
        let Stmt::Let(_, typ, expr) = &body[0] else {
            panic!("{body:?}");
        };
        assert_eq!(typ.as_ref(), Some(&Typ::Float));
        assert!(is_operation(ROUND, expr));
        assert!(is_operation("float-saturate-u32", bound(&module, "d")));
    }

    #[test]
    fn a_module_that_does_not_name_the_type_reads_literals_in_64_bits() {
        let plain = crate::in_lang_parse::parse_in_source(
            "const RATE = 1.1; fn main() -> Float { return RATE + 0.1; }",
        )
        .unwrap();
        assert!(matches!(
            &statements(&plain)[0],
            Stmt::Return(Some(Expr::Binary { op, lhs, rhs, .. }))
                if op == "+"
                    && matches!(lhs.as_ref(), Expr::FloatLit(_))
                    && matches!(rhs.as_ref(), Expr::FloatLit(_))
        ));
        let typed = crate::in_lang_parse::parse_in_source(
            "fn main() -> Float { let narrow: f32 = 1.1; return narrow; }",
        )
        .unwrap();
        // 1.1 is not exact in 32 bits, so it keeps its digits for the lowering.
        assert!(is_operation(LITERAL, value(&typed, 0)));
        let module = lowered("fn main() -> Float { let narrow: f32 = 1.1; return narrow; }");
        let Expr::FloatLit(narrow) = inner(value(&module, 0)) else {
            panic!();
        };
        assert_eq!(narrow.0, f64::from(1.1_f32));
    }

    /// The choice that the right side of the first `let` of `main` holds,
    /// inside its rounding when there is one.
    fn choice_of(module: &UnifiedModule) -> &Expr {
        let Expr::Unary { expr: sum, .. } = value(module, 0) else {
            panic!("{:?}", value(module, 0));
        };
        let Expr::Binary { rhs, .. } = sum.as_ref() else {
            panic!("{sum:?}");
        };
        match rhs.as_ref() {
            Expr::Unary { expr, .. } => expr.as_ref(),
            choice => choice,
        }
    }

    #[test]
    fn a_literal_branch_takes_the_width_of_the_other_branch() {
        // 1.0000000596046447753906250000001 is 1.0000001 in 32 bits. Read in
        // 64 bits and rounded again it gives 1.0.
        let module = lowered(
            "fn main(y: f32, c: Bool) -> f32 { let sum: f32 = y + (if c { 1.0000000596046447753906250000001 } else { y }); return sum; }",
        );
        let Expr::Conditional { then_expr, .. } = choice_of(&module) else {
            panic!();
        };
        let first = then_expr.clone();
        let module = lowered(
            "fn main(y: f32, c: Bool) -> f32 { let sum: f32 = y + (if c { y } else { 1.0000000596046447753906250000001 }); return sum; }",
        );
        let Expr::Conditional { else_expr, .. } = choice_of(&module) else {
            panic!();
        };
        let second = else_expr.clone();
        // Each literal is read in 32 bits, where it is not exact.
        for literal in [&first, &second] {
            // The `.in` front writes a branch in parentheses as a block with
            // no statement.
            let literal = branch(literal);
            assert!(is_operation(ROUND, literal), "{literal:?}");
            assert!(
                matches!(inner(literal), Expr::FloatLit(value) if value.0 == f64::from(1.000_000_1_f32)),
                "{literal:?}"
            );
        }
    }

    #[test]
    fn a_module_without_the_type_is_left_alone_and_lowering_repeats() {
        let source = "fn main(a: Float) -> Float { let sum = a + 1.0; return sum; }";
        let mut plain = crate::in_lang_parse::parse_in_source(source).unwrap();
        let before = plain.clone();
        lower_module(&mut plain, ParserId::In, QUIET).unwrap();
        assert_eq!(plain.decls, before.decls);

        let mut once = lowered("fn main(a: f32) -> f32 { return a + 1.0; }");
        let first = once.clone();
        lower_module(&mut once, ParserId::In, QUIET).unwrap();
        assert_eq!(once.decls, first.decls);
    }

    #[test]
    fn whole_numbers_and_wider_floats_follow_the_type_of_the_result() {
        let module = lowered(
            "fn main(x: f32, w: Float, n: Int) -> Float { let a: f32 = n; let b = x + w; let c: f32 = b + n; let d = x + n; let e = x == 1; return w; }",
        );
        // A whole number becomes the nearest float of the type.
        assert!(is_operation(FROM_INT, value(&module, 0)));
        // A wider operand gives its width to the step.
        assert!(matches!(
            value(&module, 1),
            Expr::Binary { op, .. } if op == "+"
        ));
        // The step is rounded where the type asks for it.
        assert!(is_operation(ROUND, value(&module, 2)));
        assert!(matches!(
            inner(value(&module, 2)),
            Expr::Binary { op, .. } if op == "+"
        ));
        assert!(is_operation(ROUND, value(&module, 3)));
        assert!(matches!(
            inner(value(&module, 3)),
            Expr::Binary { rhs, .. } if is_operation(FROM_INT, rhs)
        ));
        // A comparison of the type with a whole number converts the whole number
        // to the nearest float of the type.
        assert!(matches!(
            value(&module, 4),
            Expr::Binary { op, rhs, .. }
                if op == "==" && is_operation(FROM_INT, rhs) && matches!(inner(rhs), Expr::IntLit(_))
        ));
    }

    #[test]
    fn an_operation_inside_a_larger_expression_is_rounded_at_every_step() {
        // Inuit's painter writes `across.max(0.0) * across.max(0.0) + ...` on
        // one line. Read in 64 bits because its literal branch was, the sum
        // skipped the rounding of its product and differed from Rust by one
        // bit in about one point of 27.
        let module = lowered(
            "fn main(a: f32, d: f32) -> f32 { let e: f32 = a + d.max(0.0) * d.max(0.0); let f: f32 = d.max(0.0) * d.max(0.0); return e + f; }",
        );
        let Expr::Unary { expr: sum, .. } = value(&module, 0) else {
            panic!("{:?}", value(&module, 0));
        };
        let Expr::Binary { op, rhs, .. } = sum.as_ref() else {
            panic!("{sum:?}");
        };
        assert_eq!(op, "+");
        assert!(is_operation(ROUND, rhs), "the product is rounded: {rhs:?}");
        assert!(matches!(inner(rhs), Expr::Binary { op, .. } if op == "*"));
        // A product that ends an expression is rounded once.
        assert!(is_operation(ROUND, value(&module, 1)));
        assert!(!is_operation(ROUND, inner(value(&module, 1))));
    }

    #[test]
    fn a_choice_takes_the_width_of_its_branches_that_are_not_literals() {
        let module = lowered(
            "fn main(x: f32, y: f32, c: Bool) -> f32 { let a: f32 = x + (if c { y } else { 0.0 }); let b: f32 = x * (if c { 0.5 } else { 1.5 }); return a + b; }",
        );
        for (index, literal_branch) in [(0, false), (1, true)] {
            let sum = inner(value(&module, index));
            let Expr::Binary { rhs, .. } = sum else {
                panic!("{sum:?}");
            };
            let Expr::Conditional {
                then_expr,
                else_expr,
                ..
            } = rhs.as_ref()
            else {
                panic!("{rhs:?}");
            };
            let (literal, value) = if literal_branch {
                (then_expr, else_expr)
            } else {
                (else_expr, then_expr)
            };
            assert!(is_operation(ROUND, branch(literal)), "{literal:?}");
            assert_eq!(
                is_operation(ROUND, branch(value)),
                literal_branch,
                "{value:?}"
            );
        }
    }
}
