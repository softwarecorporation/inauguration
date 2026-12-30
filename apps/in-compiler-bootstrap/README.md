# in compiler bootstrap

[`native.in`](native.in) is a self-hosting compiler for the single-file `.in` subset it uses. It reads source on stdin, checks the whole program and writes Darwin arm64 assembly on stdout. The independent **Self-host** CI job builds the full Rust CLI from `in-cli/src/main.rs`; this subset does not compile Rust or replace that job.

## Reproduce the native build

On Apple Silicon with Xcode command-line tools, run from the repository root:

```sh
cargo build --locked --release --manifest-path in-cli/Cargo.toml --features extended --bin in
bash scripts/check-native-bootstrap.sh
```

The [check](../../scripts/check-native-bootstrap.sh) accepts `IN_BIN` to select a different seed. It prints tool paths and SHA-256 hashes. The Rust CLI builds stage 1 once. Stage 1 compiles `native.in` into stage 2, and stage 2 compiles the same source into stage 3. The script invokes Apple `as` and `ld` explicitly and links `libSystem`. The generated compilers run with an empty environment except for a `PATH` with no tools. They import only memory, byte comparison, I/O and exit routines.

The check compares the stage 2 and 3 assembly, objects and entire executables, then checks that stage 3 reproduces the assembly. It builds fresh programs, [compile examples](../../examples/compile) and [control-flow fixtures](../../conformance/control-flow) with the seed and all three stages and compares stdout and exit codes. Invalid inputs must fail without emitting assembly. Finally, it changes the compiler's addition instruction in a temporary source copy and checks the changed executable's arithmetic.

To keep the verified compiler, run `bash scripts/check-native-bootstrap.sh --out ./compiler`. Then `./compiler < apps/in-compiler-bootstrap/native.in > compiler.s` rebuilds its own assembly without running the Rust CLI.

## Link a library from Rust or C

A named `module` without `main` builds as a library. Each defined function with only `Int` parameters and an `Int` or `void` return exports its original name, including hyphens. Use 64-bit words on both sides. The module name does not prefix the symbols. Globals and functions with any other signature stay private. A library needs at least one export.

```sh
printf '%s\n' 'module example.words;' 'fn twice(n: Int) -> Int { return n + n; }' | ./compiler > words.s
xcrun as -arch arm64 -o words.o words.s
nm -gUj words.o
```

The bootstrap check compares library assembly from all three stages and links a C caller against the stage 3 object. It checks word width, a private helper, a mutable global and the public symbol table.

## Supported input

Start with optional dotted `package` and `module` declarations. For an executable, define `fn main() -> Int` or `fn main() -> Bool`. The compiler reads function signatures before bodies, so forward calls and recursion work. Functions can use `Int`, `Bool`, length-prefixed `String`, and `void` returns. Initialize globals with signed integer literals: `var` creates writable storage and `const` inlines the value. Local `let` and `var` declarations can shadow earlier bindings after the initializer runs.

Use `if`/`else if`/`else`, `while`, `for i in start..end`, `start..=end`, `start..`, `break`, `continue` and `return`. Range bounds run once, from left to right. Changing `i` in the body does not change the next iteration. Expressions support signed integer arithmetic, bitwise operations, comparisons and short-circuit Boolean operators. Scalar assignments include compound updates. Programs can call `extern c fn`, `print` and `str-len`.

`load8`, `load16`, `load32` and `load64` read an integer from a raw byte address. Narrow loads fill the high bits with zeros. The corresponding `store` operations write only the low bits of the value. Only run trusted programs.

Use `[Int]` for local arrays, function arguments and return values. A literal such as `[1, 2, 3]` evaluates its elements in order. `array-repeat(value, 3)` evaluates `value` once, even for a count of zero. Counts must be nonnegative integer literals. Both forms support up to 4,096 elements. Use `array-len(xs)`, `for x in xs`, and checked reads and writes such as `xs[i] += n`. Assigning an array to another variable shares its storage. Arrays live until the process exits and cannot cross `extern c` calls.

When `p` is an `Int` address, `p[i]` reads or writes the word at `p + 8 * i`. Unlike `[Int]`, raw memory has no length header or bounds check. The caller must supply a valid address and index.

Separate statements with a newline or semicolon. The last statement before `}` needs neither. Integer literals accept decimal, `0x` hexadecimal, `0o` octal and `0b` binary in the signed 64-bit range. Start names with an ASCII letter or underscore. Later characters may also be digits or hyphens. Put whitespace around subtraction. There are no imports, structs or closures. Limits are 256 KiB of source, 8 MiB of assembly, 512 declarations, eight parameters per function, 32 simultaneous locals including parameters, and 96 levels of nested blocks and expressions.

[`compiler.in`](compiler.in) remains the separate Rust-backed stdlib fixture that reads and parses [`sample.expr`](sample.expr).
