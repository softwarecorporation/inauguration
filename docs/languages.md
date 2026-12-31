# Language fronts

Parser fronts route into one **Core IR → MIR → native_emit/JIT** pipeline. Run `in languages` or `in languages --json` for the live matrix. A `jit` capability means the front emits function bodies the in-process JIT can run for the scalar subset (ints, bools, direct calls, `if`/`while`). Declaration-only fronts stay off that list. Host language runtimes (JVM, CPython, libc) are still not bundled.

| Language | Parser | Capabilities | Front | Runtime / Compilation Status |
| :--- | :--- | :--- | :--- | :--- |
| **in** | `in` | `jit, parse, lower, typecheck, boundary` | `in_lang_parse` | self-hosted Core IR to textual SIL and in-memory JIT |
| **icore** | `icore` | `jit, parse, lower, typecheck, boundary` | `compiler::icore` | self-hosted Core IR to textual SIL and in-memory JIT |
| **Swift** | `swift` | `jit, parse, lower, typecheck` | `compiler::tree_front` | Core IR, textual SIL, Boundary IR; Swift runtime is not bundled |
| **Rust** | `rust` | `jit, parse, lower, typecheck, boundary` | `compiler::rust_front` | in-memory JIT executes the scalar subset; rustc is validation only |
| **Go** | `go` | `jit, parse, lower, typecheck` | `compiler::tree_front` | Core IR and textual SIL |
| **V** | `v` | `jit, parse, lower, typecheck, boundary` | `compiler::tree_front` | Core IR and textual SIL |
| **C** | `c` | `jit, parse, lower, typecheck` | `compiler::tree_front` | Core IR and textual SIL; libc/runtime ABI is not bundled |
| **C++** | `cpp` | `jit, parse, lower, typecheck` | `compiler::tree_front` | Core IR and textual SIL; standard library/runtime ABI is not bundled |
| **Objective-C** | `objc` | `jit, parse, lower` | `compiler::tree_front` | Scalar class methods and direct class sends; no Objective-C runtime |
| **Objective-C++** | `objc++` | `jit, parse, lower, typecheck` | `compiler::tree_front` | Scalar class sends and C++ helpers; no Objective-C++ runtime or ABI |
| **Java** | `java` | `jit, parse, lower, typecheck` | `compiler::tree_front` | Core IR and textual SIL; JVM runtime is not bundled |
| **Groovy** | `groovy` | `jit, parse, lower, typecheck` | `compiler::tree_front` | Core IR and textual SIL; JVM runtime is not bundled |
| **JavaScript** | `javascript` | `jit, parse, lower, typecheck, boundary` | `compiler::tree_front` | Core IR, Boundary IR, textual SIL, and in-memory JIT; JS runtime is not bundled |
| **TypeScript** | `typescript` | `jit, parse, lower, typecheck, boundary` | `compiler::tree_front` | Core IR, Boundary IR, textual SIL, and in-memory JIT; TS checker/runtime is not bundled |
| **Kotlin** | `kotlin` | `jit, parse, lower, typecheck` | `compiler::tree_front` | Core IR and textual SIL; JVM runtime is not bundled |
| **Scala** | `scala` | `jit, parse, lower, typecheck` | `compiler::tree_front` | Core IR and textual SIL; JVM runtime is not bundled |
| **C#** | `csharp` | `jit, parse, lower, typecheck` | `compiler::tree_front` | Core IR and textual SIL; CLR runtime is not bundled |
| **F#** | `fsharp` | `parse, lower` | `compiler::tree_front` | Core IR declarations only; CLR runtime is not bundled |
| **VB.NET** | `vb` | `parse, lower, typecheck, boundary` | `compiler::vb_boundary` | Core IR and textual SIL; CLR runtime is not bundled |
| **Python** | `python` | `jit, parse, lower, typecheck` | `compiler::tree_front` | Core IR and textual SIL; Python runtime is not bundled |
| **Ruby** | `ruby` | `jit, parse, lower, typecheck` | `compiler::tree_front` | Core IR and textual SIL; Ruby runtime is not bundled |
| **PHP** | `php` | `jit, parse, lower, typecheck` | `compiler::tree_front` | Core IR and textual SIL; PHP runtime is not bundled |
| **Perl** | `perl` | `jit, parse, lower` | `compiler::tree_front` | Core IR and textual SIL; Perl runtime is not bundled |
| **Zig** | `zig` | `jit, parse, lower, typecheck, boundary` | `compiler::tree_front` | Core IR and textual SIL; Zig runtime/ABI is not bundled |
| **Dart** | `dart` | `jit, parse, lower, typecheck` | `compiler::tree_front` | Core IR and textual SIL; Dart runtime is not bundled |
| **Lua** | `lua` | `jit, parse, lower, typecheck` | `compiler::tree_front` | in-memory JIT for free functions and int returns; `function t:m()` methods are skipped |
| **Clojure** | `clojure` | `parse, lower, typecheck, boundary` | `compiler::clojure_boundary` | Core IR and textual SIL; JVM runtime is not bundled |
| **Elixir** | `elixir` | `parse, lower` | `compiler::tree_front` | Core IR declarations only; BEAM runtime is not bundled |
| **Erlang** | `erlang` | `parse, lower` | `compiler::tree_front` | Core IR declarations only; BEAM runtime is not bundled |
| **Haskell** | `haskell` | `parse, lower` | `compiler::tree_front` | Core IR declarations only; Haskell runtime is not bundled |
| **Nim** | `nim` | `parse, lower, typecheck, boundary` | `compiler::nim_boundary` | Core IR and textual SIL; Nim runtime is not bundled |
| **OCaml** | `ocaml` | `jit, parse, lower, typecheck` | `compiler::tree_front` | Core IR and textual SIL; OCaml runtime is not bundled |
| **Julia** | `julia` | `parse, lower` | `compiler::tree_front` | Core IR declarations only; Julia runtime is not bundled |
| **R** | `r` | `parse, lower` | `compiler::tree_front` | Core IR declarations only; R runtime is not bundled |
| **D** | `d` | `parse, lower, typecheck, boundary` | `compiler::d_boundary` | Core IR and textual SIL; D runtime is not bundled |
| **Crystal** | `crystal` | `parse, lower, typecheck, boundary` | `compiler::crystal_boundary` | Core IR and textual SIL; Crystal runtime is not bundled |
| **Odin** | `odin` | `parse, lower, typecheck, boundary` | `compiler::odin_boundary` | Core IR and textual SIL; Odin runtime is not bundled |
| **Hare** | `hare` | `parse, lower, typecheck, boundary` | `compiler::hare_boundary` | Core IR and textual SIL; Hare runtime is not bundled |
| **HolyC** | `holyc` | `jit, parse, lower` | `compiler::tree_front (tree-sitter-holyc)` | Core IR and textual SIL; TempleOS runtime is not bundled |

## Resolution

For details on how language/file extensions map to specific parsers, using the `IN_PARSER` environment variable or shebang resolution directives (e.g. `#!in parser=...`), see [Parser Surface](parser-surface.md).

## Runtime boundary

Owned path is **JIT / native_emit** on AArch64 and x86_64. External toolchains (`rustc`, `swiftc`, …) are optional parity checks in `in test --external-parity`, not the default execution engine.

## npm packages

A `.in` program imports an npm dependency with `use npm:<package>;` and calls its functions as `<package>_<function>`. Inauguration reads the package entry file (`main` in `package.json`, else `index.js`), lowers it with the JavaScript front above and compiles the functions into the same program. No Node process or JavaScript engine is involved. A package that ships an `inauguration.adapter.json` keeps its declared adapter instead.

**Runs:** a function declared at the top level of the entry file, written as `function f() {}`, `const f = () => {}`, `const f = function() {}`, or published with `exports.f = () => {}` or `module.exports.f = () => {}`, when

- every parameter and the return value is `Float`, `Bool` or `String`, or the function returns nothing, and
- the type of each one can be inferred from how the function uses it: a parameter concatenated with a string is a `String`, one used in arithmetic or compared with a number is a `Float`, one used as a condition or with `!`, `&&` or `||` is a `Bool`, one compared for equality takes the type of the other value, and one passed to another function of the file takes that function's parameter type.

Every JavaScript number is a double, so every number is a `Float` and a `.in` program passes numbers as `Float` values. Such a function may use:

- number, boolean and string literals without escape sequences and without a quote character beside the delimiter; a number literal is a finite decimal with a fraction or an exponent, or a decimal, hexadecimal or binary integer that fits a signed 64-bit integer and that a double holds exactly, so `9007199254740993` does not run while `4611686018427387904` does, and the octal `010` does not run;
- parameters and local variables declared with `let`, `const` or `var`, one per statement, where each variable keeps one type and is read or assigned only after its declaration in its block; assignments to variables as statements of their own, never to a `const`;
- `+`, `-`, `*` and `/` on numbers, with `/` only by a literal other than zero, because JavaScript yields `Infinity` or `NaN` for zero and Inauguration would stop the program;
- `==`, `!=`, `===` and `!==` on two values of one type; `<`, `>`, `<=` and `>=` on numbers; `&&` and `||` on booleans; `!` on a boolean; and unary `-`;
- `if`/`else`, `while` and `return`;
- comments between the statements of a block;
- string concatenation with `+` and template literals that substitute strings, with the escapes `\n`, `\t`, `\r`, `\b`, `\f`, `\v`, `\\`, `` ` ``, `$` and a line continuation;
- calls to other functions that the entry declares with `function`, `const`, `let` or `var` and that also compile. A call to a name that is a parameter or a variable of the calling function does not run, even when a package function has that name. A function published only by `exports.f = …` is offered to the program as `f` when the last assignment to that property is a function, but `f` is not a name another function can call. A property may be assigned more than once, as in `exports.f = () => 1; exports['f'] = () => 2;`, and the last assignment is the one that counts. `exports.g = exports.f = …`, `module.exports = …` and `exports[key] = …` are not such an assignment and are refused, see below.

**The top level of the entry file:** outside functions, Inauguration follows only these statements:

- a directive such as `"use strict"`;
- a declaration of a function, or of a value whose initializer is a literal, a function, the name of a function the file declares with `function`, `-`, `+`, `!`, `void` or `typeof` applied to such a value, or a call to `require` with one string;
- a class with plain methods only, without `extends`, a field initializer, a static block, a computed name or a decorator;
- an assignment with `=` of such a value to one exported property;
- `Object.defineProperty(exports, "__esModule", { value: true });`, which TypeScript writes before its exports, when no statement assigns to `exports.__esModule`.

Any other statement at the top level keeps every function of the package from being offered, because Inauguration cannot follow what it does while the package loads. That includes `module.exports = …`, `exports[key] = …`, `exports.g = exports.f = …`, `delete exports.f`, any other call, a class with a static block and an assignment inside a block. A name that the top level binds twice, as `function f() {}` and `var f = 42` do, is refused as defined more than once. A declaration at the top level that binds the name `exports`, `module`, `require` or `Object` makes every statement that uses that name refused: after `function require(s) { … }`, a call to `require` runs a function of the package and not the module loader. A name written with a Unicode escape, as `exports.\u0066` or `var \u0066`, is refused as well, because Inauguration compares names as written.

**Assumed:** a module loaded with `require` does not write the exports of the module being loaded. A circular `require` can do that, and Inauguration does not follow it.

**An exported property and a declared function:** `exports.alias = greet` is followed when `greet` is declared with `function`, but `alias` is not offered: a function is offered under an exported property only when the last value assigned to it is a function expression. `greet` itself is offered. `const g = () => 1; exports.f = g;` is not followed and refuses the whole package, because Inauguration does not track whether `g` has its value at that point.

**Does not run:** everything else, including classes, objects, arrays, closures, variables defined outside functions, `require` or imports of other files, `for` loops, `try`/`catch`, `switch`, string literals with escape sequences, compound assignments such as `+=`, `%`, an assignment inside an expression, division by a value that may be zero, a variable that changes type, a function declared inside another function, a name defined or assigned more than once at the top level, a call to a name that is a variable in the function, including the name of a function expression, a tagged template, any other template escape, and any other call, such as `console.log` or a method.

A function that cannot be compiled is not offered. A program that calls it does not compile: `in execute` stops before anything runs, `in build` writes no artifact, and the error names the function and, when a parameter's type cannot be inferred, the parameter. The same package still serves a program that calls only its compiled functions.

```
package demo.app;
module demo.app.main;
use npm:demo;

fn main() -> String { return demo_greet("Ada"); }
```

With `vendor/demo/index.js` containing `` exports.greet = name => `hello ${name}`; `` and `npm:demo` declared in `inauguration.package`, `in execute --verbose main.in` prints `[jit] Execution completed with result: String("hello Ada")`.

## What we took from Valen

[Valen](https://github.com/valen-lang/Valen) is a single-language LLVM compiler. Two of its ideas fit this pipeline; the LLVM backend does not.

- **Borrow regions.** Valen tags every value with a region (`mut` or shared) and records `param_index_to_noalias` for LLVM. Core IR now carries the same fact on `UnifiedModule.regions`. The AArch64 and x86_64 prologues compare those registers and trap when two `mut` pointers are the same object. Fronts that have not assigned a region emit no check.
- **Foreign staging.** Valen's `Valen.toml` orchestrator copies foreign sources into a workspace a native backend can see. `inauguration.foreign.toml` does the same for fronts this compiler already lowers: list the sources, `foreign_stage` parses each with its own front, and the merged module is one JIT unit. A later source replaces an earlier function of the same name.

```
[project]
name = "staged"
entry = "answer"

[[sources]]
path = "answer.c"
parser = "c"
```
