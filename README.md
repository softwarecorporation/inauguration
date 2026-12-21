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
| Rust (closures, generics, traits, async, unsafe) | parse only / skipped |
| 37 other languages (Swift, Go, Zig, etc.) | Tree-sitter parse → Core IR |
| Native AArch64 backend | JIT + Mach-O binary |
| Native x86_64 backend | JIT + freestanding boot image |
| MIR layer | offset-deferred assembly |
| Compiler daemon | Unix socket server, eval/build path |
| Self-hosting (native) | in progress |

## Procedural macros the compiler expands

Inauguration expands the procedural macros below itself. It never runs a macro's own code and never calls rustc. The list lives in one place in the code, `OWNED_MACROS` in `in-cli/src/compiler/rust_front/derive_macros.rs`, and a test keeps this section in step with it.

| Macro | What it supports |
|---|---|
| `clap::Parser` | a struct whose fields are `bool` flags, `String`, `Option<String>`, `Vec<String>`, integers, `f32` and `f64`, enums with `ValueEnum`, or one field with `#[command(subcommand)]`. `#[arg]` accepts `long`, `short`, `default_value`, `default_value_t`, `help`, `value_name`, `value_enum` and `action = clap::ArgAction::SetTrue`. `#[command]` accepts `name`, `version` and `about`. |
| `clap::Subcommand` | an enum whose variants are unit variants or struct variants with the fields `clap::Parser` accepts. `#[command]` accepts `name`, `about`, `visible_alias`, `visible_aliases` and `subcommand`. |
| `clap::ValueEnum` | an enum of unit variants. A value is the variant's name in kebab case. |

For what they support, the clap derives reproduce clap's outcome: which value, flag or subcommand each argument produces, the defaults, a short option joined to its value, `--` ending the options, and a usage error, including a value outside an enumerated option or text that is not the option's float, that stops the program with exit code 2. Help is printed to the standard output. Help and usage text follow clap's layout and the wording of the attributes, without aiming for byte-for-byte agreement.

A derive that is not in the table is left on the item and is not expanded. An attribute or a field type that these three macros do not support is refused where the item is defined, with a message such as: derive `clap::Parser` on `Cli`: `flatten` on field `common` is not supported. It is never expanded as something else.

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
