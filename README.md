# inauguration

Rust CLI for the inauguration Swift toolchain experiments: embedded hybrid
pipeline (AST refresh → frontend → SIL analysis wave), hotreload daemon (Unix
sockets), SwiftPM staging under `.build/bin` and `.build/artifacts`, plugins,
and workspace-only integration commands (`in test`).

## Install

```bash
cargo install inauguration
```

Build with `--features extended` when the V frontend (and the other optional
Tree-sitter fronts) is needed:

```bash
cargo install inauguration --features extended
```

Full repository layout, benchmarks, Wax/Homebrew installers, and contribution
docs live in the GitHub repo.

## What it is

`inauguration` is a compiler toolchain that lowers multiple source languages
into a shared Core IR and then compiles that IR to native machine code or runs
it in a JIT. It targets its own backends for AArch64 and x86_64.

## Current status

- **JIT execution**: `.in`, `.icore`, and many polyglot samples run through the
  owned JIT on macOS and Linux.
- **npm functions**: `use npm:<package>;` in a `.in` program calls the package's
  JavaScript as `<package>_<function>`. Inauguration lowers the package entry
  file (`main` in `package.json`, else `index.js`) with its own JavaScript
  front and compiles those functions into the same program. It starts no Node
  process and embeds no JavaScript engine. A package that ships an
  `inauguration.adapter.json` keeps the adapter its author declared.
- **Which JavaScript runs**: a function declared at the top level of that
  entry file whose parameters and return value are `Float`, `Bool` or
  `String` (or that returns nothing), with types Inauguration infers from how
  the function uses them. Every JavaScript number is a double, so every number
  is a `Float`. Its body may use number, boolean and string literals without
  escapes or a quote beside the delimiter (an integer literal must fit a signed
  64-bit integer and be exact as a double), parameters, local variables that keep
  one type, assignments as separate statements, `+`, `-`, `*` and `/` on numbers
  (`/` only by a literal other than zero), comparisons of two values of one type,
  order comparisons of numbers, `&&` and `||` on booleans, `!`, unary `-`,
  `if`/`else`, `while`, `return`, comments between statements, string
  concatenation with `+` and template literals that substitute
  strings, with the escapes `\n`, `\t`, `\r`, `\b`, `\f`, `\v`, `\\`,
  `` ` ``, `$` and a line continuation, and calls to other declared functions of
  the same file that also compile. `exports.f = …` may assign to a property more
  than once: the last assignment is the one that counts. Everything else does not
  run, including classes, objects, arrays, closures, variables defined outside
  functions, `require` or imports of other files, `for` loops, `try`/`catch`,
  `switch`, compound assignments such as `+=`, `%`, an assignment inside an
  expression, division by a value that may be zero, a variable that changes type,
  a function declared inside another function, a name defined or assigned more
  than once at the top level, a call to a name that is a variable in the function,
  including the name of a function expression, a tagged template, any other
  escape, and any other call inside a function, such as `console.log` or a
  method.
  Outside its functions, the entry file may contain only a directive such as `"use
  strict"`; a declaration whose initializer is a literal, a function, the name of
  a declared function, `void`, `typeof`, `!` or a sign applied to such a value, or
  a call to `require` with a string; a class with plain methods only; an
  assignment of such a value to one exported property;
  `Object.defineProperty(exports, "__esModule", { value: true });` when no
  statement assigns to `exports.__esModule`; and a declaration of a function. Any
  other statement at the top level keeps every function of the package from being
  offered, because Inauguration cannot follow what it does while the package
  loads. A declaration at the top level that binds the name `exports`, `module`,
  `require` or `Object` makes the statements that use that name refused, and so
  does a name written with a Unicode escape. Inauguration assumes that a module
  loaded with `require` does not write the exports of the package. A property
  assigned from a declared function under another name, as in `exports.alias =
  greet`, is not offered under that name; `greet` itself is. `const g = () => 1;
  exports.f = g;` refuses the whole package, because Inauguration does not track
  whether `g` has its value there.
  A function that cannot be compiled is not offered: a program that calls it
  does not compile. `in execute` stops before anything runs and `in build`
  writes no artifact, and the error names the function and, when a parameter's
  type cannot be inferred, the parameter. See
  [Language fronts](docs/languages.md#npm-packages).
- **Native binaries**: Mach-O arm64 executables via `as`+`ld` on macOS; static
  libs / boot images for x86_64 freestanding.
- **Compiler daemon**: `in daemon start` keeps the compiler resident; repeated
  `in eval` / `in build` calls skip the binary startup cost.
- **Self-hosting**: `in build --path in-cli/src/main.rs` parses and type-checks
  the Rust source (1965 functions) via the owned Core IR path. A full native
  self-build is still blocked by stdlib surface coverage; see the language support
  table below.
- **Script runner**: `in eval <file>` is the fastest way to run an `.in`, `.rs`,
  `.zig`, `.go`, `.v`, or `.poly` script through the JIT. The V frontend is
  included in builds with `--features extended`; `in execute` and `in build`
  are available for explicit compile/artifact paths.
- **Bytecode VM**: retired. `in eval`, `in execute`, and `in build` use the
  JIT-only path.

## Local C headers

`import "./graphics.h";` in an `.in` file reads external C prototypes relative
to that file. Link the generated native object with the C implementation.
For example, this header lets `.in` call `pixel_index(current_surface(), 7, 3)`
without knowing the layout of `Surface`:

```c
typedef struct Surface Surface;
const Surface *current_surface(void);
long pixel_index(const Surface *, long x, long y);
```

Use one fixed-arity prototype per declaration, the default C calling convention
and the actual linker symbol. Use `(void)` for no arguments. On LP64 targets,
`long`, `unsigned long`, `size_t`, `ssize_t` and opaque data pointers cross as
integer words. Pointer parameters can be named or unnamed. A function can also
return `void`. The importer skips `#pragma once` and `#include` without loading
other headers. It does not expand macros or resolve typedefs. Local definitions
of `size_t` or `ssize_t`, attributes, assembly labels, variadics, callbacks,
floating-point scalars and structs passed by value are unsupported.

## Unified stdlib

One portable systems-level stdlib backs all language fronts. Calls like
`std::fs::read_dir`, `os.listdir`, or `os.ReadDir` lower to the same Core IR
stdlib call, then to `inrt` C-ABI wrappers, then to libSystem/glibc or direct
syscalls.

## Install

```bash
wax install inauguration        # macOS (Homebrew-based)
cargo install inauguration      # crates.io (all platforms)
./install.sh                    # from source
```

Binary: ~8.7MB (release, LTO+strip), no LLVM dependency.

## Language support

| Feature | Status |
|---------|--------|
| `.in` / `.icore` | parse, typecheck, native/JIT |
| Rust (simple functions, structs, methods) | parse, native binary (as+ld) |
| Rust (closures, traits, async, unsafe) | parse only / skipped |
| Rust generic functions and `impl Trait` parameters | specialize when argument types are known; a trait bound is checked where the body uses it |
| Rust `Result<T, E>` returns | Success returns `T`. Failure uses the error slot. To [identify `T` without its layout](docs/multi-frontend-ir.md#rust-associated-function-lookup), a direct parameter must name the same two-part path as its lowered type, such as `dep::Item`. |
| Rust `Option<T>` | `is_some()` and `is_none()` read the tag without consuming the payload. Matching `Some(x)` on `&Option<T>` lets generic calls use the known type of `x`. Nested tuple and struct patterns check each `Some` and `None` tag. |
| 37 other languages (Swift, Go, Zig, etc.) | Tree-sitter parse → Core IR |
| Native AArch64 backend | JIT + Mach-O binary |
| Native x86_64 backend | JIT + freestanding boot image |
| MIR layer | offset-deferred assembly |
| Compiler daemon | Unix socket server, eval/build path |
| Self-hosting (native) | in progress |

A generic function or `impl Trait` parameter specializes when a call's argument types are known. For imported traits, an unrelated nested `impl` does not prevent specialization. Each method call on the parameter must resolve to exactly one implementation in the compiled sources, and a call that finds none or several fails with the type and the method. An unused deferred bound is accepted without a check, which is a deliberate difference from rustc. Local trait bounds still require a complete implementation catalog.

## Procedural macros the compiler expands

Inauguration expands the procedural macros below itself. It never runs a macro's own code and never calls rustc. The list lives in one place in the code, `OWNED_MACROS` in `in-cli/src/compiler/rust_front/derive_macros.rs`, and a test keeps this section in step with it.

| Macro | What it supports |
|---|---|
| `clap::Parser` | a struct whose fields are `bool` flags, `String`, `Option<String>`, `Vec<String>`, integers, `f32` and `f64`, enums with `ValueEnum`, or one field with `#[command(subcommand)]`. `#[arg]` accepts `long`, `short`, `default_value`, `default_value_t`, `help`, `value_name`, `value_enum` and `action = clap::ArgAction::SetTrue`. `#[command]` accepts `name`, `version` and `about`. |
| `clap::Subcommand` | an enum whose variants are unit variants or struct variants with the fields `clap::Parser` accepts. `#[command]` accepts `name`, `about`, `visible_alias`, `visible_aliases` and `subcommand`. |
| `clap::ValueEnum` | an enum of unit variants. A value is the variant's name in kebab case. |

For what they support, the clap derives reproduce clap's outcome: which value, flag or subcommand each argument produces, the defaults, a short option joined to its value, `--` ending the options, and a usage error, including a repeated option, an option given without its value, a value outside an enumerated option, or text that is not the option's float or integer, that stops the program with exit code 2. Help is printed to the standard output, for the command that was asked. Help and usage text follow clap's layout and the wording of the attributes, without aiming for byte-for-byte agreement.

The compiler expands `#[derive(Parser)]` when the declaring module imports `Parser` directly from `clap`, including a renamed import or `use clap::*`. A local module or another provider named `clap` shadows relative paths. Use `::clap::Parser` to name the external crate explicitly. The compiler leaves other derives and indirect re-exports such as `use api::Parser` unexpanded. Import directly from `clap` instead.

An attribute or a field type that these three macros do not support is refused where the item is defined, with a message such as: derive `clap::Parser` on `Cli`: `flatten` on field `common` is not supported. It is never expanded as something else.

## Performance

Measured on macOS ARM64 (M3), `in` v0.7.1.

| Workload | Cold | Warm (cached) | Daemon |
|----------|------:|---------------:|-------:|
| `fib(30)` JIT build | ~35 ms | <1 ms | ~0.3 ms |
| `fib(35)` JIT runtime | ~55 ms | ~55 ms | ~55 ms |
| Self-host parse (1965 fns) | ~175 ms | ~175 ms | resident |
| Space kernel compile | ~50 ms | ~30 ms | resident |
| Polyglot sample compile | ~1.9 s | ~0.5 s | ~0.5 s |

### Performance notes

- Cold times are dominated by the `in` binary's process startup (~30 ms), not by
  the compiler pipeline. The actual parse/lower/emit for small programs is under
  2 ms. `in daemon start` removes that startup for repeated eval/build calls.
- The JIT is the default and only execution path; the bytecode VM is retired.
- `.in` imports and external Rust modules are parsed in parallel.
- AArch64 function lowering is now parallel (one thread per function).
- The compile cache already works by source hash; the next win is avoiding
  re-linking the runtime builtins when the source hasn't changed.

## Repository layout

| Path | What |
|------|------|
| `in-cli/src/` | CLI, parsers, Core IR, native emit, JIT, inrt |
| `in-cli/src/compiler/` | Rust front, Tree-sitter front, pipeline |
| `in-cli/src/native_emit/` | AArch64/x86_64 lowering, assembly emit, Mach-O writer |
| `in-cli/src/inrt.rs` | Builtin runtime — `.in` language stdlib |
| `plugins/registry/` | Project accelerators |
| `scripts/` | Validation, benchmarks, install |

## License

MPL-2.0
