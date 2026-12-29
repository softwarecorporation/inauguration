# in compiler bootstrap

[`native.in`](native.in) is a self-hosting compiler for the single-file `.in` subset it uses. It reads source on stdin, checks the whole program and writes Darwin arm64 assembly on stdout. The independent **Self-host** CI job builds the full Rust CLI from `in-cli/src/main.rs`; this subset does not compile Rust or replace that job.

## Reproduce the native build

On Apple Silicon with Xcode command-line tools, run from the repository root:

```sh
cargo build --locked --release --manifest-path in-cli/Cargo.toml --features extended --bin in
bash scripts/check-native-bootstrap.sh
```

The [check](../../scripts/check-native-bootstrap.sh) accepts `IN_BIN` to select a different seed. It prints tool paths and SHA-256 hashes. The Rust CLI builds stage 1 once. Stage 1 compiles `native.in` into stage 2, and stage 2 compiles the same source into stage 3. The script invokes Apple `as` and `ld` explicitly and links `libSystem`. The generated compilers run with an empty environment except for a `PATH` with no tools. They import only memory, byte comparison, I/O and exit routines.

The check compares the stage 2 and 3 assembly, objects and entire executables, then checks that stage 3 reproduces the assembly. It builds fresh programs with the seed and all three stages and compares stdout and exit codes. Invalid inputs must fail without emitting assembly. Finally, it changes the compiler's addition instruction in a temporary source copy and checks the changed executable's arithmetic.

## Supported input

The compiler reads function signatures before bodies, so forward calls and recursion work. Use `fn main() -> Int`, `Int`, `Bool`, length-prefixed `String`, `void` returns, integer globals, `let`, assignment, `if`/`else`, `while`, `return`, and semicolons. It supports signed integer arithmetic, bitwise operations, comparisons, short-circuit Boolean operators, calls to `extern c fn`, `print`, `str-len`, and 8- and 64-bit loads and stores. Memory addresses are raw integers. Only run trusted programs.

Use decimal literals, ASCII letter-led names with letters, digits or hyphens, and whitespace around subtraction. There are no imports, structs, closures or local shadowing. Limits are 256 KiB of source, 8 MiB of assembly, 512 declarations, eight parameters per function, 32 simultaneous locals including parameters, and 96 levels of nested blocks and expressions.

[`compiler.in`](compiler.in) remains the separate Rust-backed stdlib fixture that reads and parses [`sample.expr`](sample.expr).
