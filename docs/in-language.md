# inlang (`.in`)

**inlang** is inauguration’s surface for compiler orchestration, agent reports, and bounded programs. You can write it in **human-readable** form (colons + indentation, no braces) or **brace form**; the parser normalizes human syntax to braces before Core IR. Pipeline: **Core IR** → **MIR** → **native JIT** (no LLVM, no bytecode VM).

**Identifiers** use **kebab-case** (`read-file`, `str-eq`). Underscores are not part of names; the lone `_` remains the match wildcard. Binary minus needs spacing or numeric operands (`a - b`, `1-2`); `foo-bar` is one identifier.

**Crepuscularity** is the sibling UI stack (`.crepus`, GPUI, WASM sites). Inauguration owns compilation; crepuscularity owns rendering. The **docs-site** is a crepuscularity web target (`crepus web build` / `web serve`), same as crepuscularity’s own docs-site.

Workflow flags and CI entry points stay in the repo [README](../README.md#core-commands). This page covers grammar, imports, and IR shape.

## Quick start (human-readable)

End a function header with `:` and indent its body with spaces. In the
[addition example](../apps/in-sample/add.in), neither the arguments nor
the result need a type annotation:

```in
add(a, b):
  return a + b

main:
  let total = add(2, 3)
  return total
```

`in execute apps/in-sample/add.in --verbose` reports `Int(5)`. The CLI
exits with status 1 for a nonzero result. A native executable built with
`in build --path apps/in-sample/add.in --out /tmp/add` exits with status 5.
To see what the compiler inferred, run
`in canonicalize --path apps/in-sample/add.in`. It writes the explicit
agent form to standard output and leaves the source alone:

```in
fn add(a: Int, b: Int) -> Int {
  return (a + b)
}

fn main() -> Int {
  let total: Int = add(2, 3)
  return total
}
```

The compiler resolves local imports before it infers types. Each function
has one signature shared by all calls. Calling `add(2, 3)` and then
`add("a", "b")` gives a type conflict. If nothing calls `add` and the
body leaves several types possible, the compiler asks for a concrete call
or an explicit type. It never guesses a type for an omitted parameter.

`in canonicalize --path agent.in --check` checks whether the file already
matches the explicit output. Imported definitions stay in their own files.
The compiler uses the same parser and type rules for both forms. It does
not retry an invalid brace declaration as an indented function.

### Declare capabilities and call a host function

```in
import std.io

needs process.stdout

host-log(text: String) uses process.stdout

Message:
  text: String

main:
  print "hello from inlang"
  host-log "visible to in agent"
```

Same program in **brace form** (what you see after canonicalize / in tools that emit braces):

```in
import std.io;

capability process.stdout;

extern human fn host-log(text: String) -> void requires process.stdout;

struct Message {
  String text;
}

fn main() -> void {
  print("hello from inlang");
  host-log("visible to in agent");
  return;
}
```

```bash
in build --path hello.in
in execute --path hello.in
in graph --path hello.in --json
```

## Call Rust from a mixed `.inx` file

In [mixed.inx](../apps/in-sample/mixed.inx), the indented `main` calls
`add` in `.in` and passes 21 to the Rust function `twice`:

```inx
rust {
  fn twice(x: i64) -> i64 { x * 2 }
}

add(a, b):
  return a + b

main:
  let total = add(8, 13)
  return twice(total)
```

`in execute apps/in-sample/mixed.inx --verbose` reports `Int(42)`.
`in build --path apps/in-sample/mixed.inx --out /tmp/mixed` builds a
native program that exits with 42.

`in canonicalize --path apps/in-sample/mixed.inx` prints the explicit
`.in` declarations followed by the original Rust regions in source order.
Keep the `.inx` extension when saving this output. The compiler checks the
Rust signatures before using them to infer the `.in` types.

Start each `rust { ... }` region in column one. Each region must contain
complete functions. Rust functions take and return `i64` or `bool` and
can call one another. Their bodies support scalar expressions and returns.
Keep `main` outside the Rust regions. Local Rust bindings, macros, generics,
and calls from Rust back into `.in` are outside this subset. Only `.inx`
accepts mixed source. `.in` and `.rs` keep their own grammars.

## Values from conditions and blocks

Brace-form expressions can select a value with `if` or evaluate statements before a trailing block value:

```in
fn main() -> Int {
  let base = 20;
  let answer = (if (false) { 0 } else { let value = 22; value });
  return base + answer;
}
```

A semicolon discards the last expression, leaving a unit value. A block-local binding stays inside the block. Returns and loop jumps inside a value block still target the enclosing function or loop; evaluating a block does not create a closure.

## Syntax by example

Brace functions and external declarations use `name: Type` parameters.
Indented functions can omit any or all of their parameter types and the
return type. The first statement in each block sets its indentation.

### Human-readable rules

| You write | Meaning |
| --- | --- |
| `import std.io` or `import "./lib.in"` | Semicolon optional on human lines |
| `needs capability.name` | `capability capability.name;` |
| `enable my-extension` | `enable my-extension;` |
| `Name:` then indented lines | Struct (`field: Type` per line) or function body |
| `add(a, b):` | Function with inferred parameters and result |
| `fn name(a: Int) -> String:` | Function with indented body |
| `main:` | Entry function with inferred result, `void` when it returns no value |
| `print "text"` | Call — becomes `print("text")` |
| `host-log "msg"` | Bare words → call with string arg |
| `bump` on its own line | Bare identifier → `bump()` |
| `done` | `return` |
| `sig uses cap.a, cap.b` | `extern human fn sig -> void requires cap.a, cap.b;` |
| `parallel:` | `parallel { … }` block |
| `distributed train:` | `distributed fn train() -> void { … }` |

Full example (human):

```in
package demo.app
module demo.app.main

import std.io
import std.process

needs process.stdout

host_log(msg: String) uses process.stdout

Message:
  text: String

main:
  print "ok"
  host_log "docs hook ran"
  process_run "./scripts/build-docs-site.sh"
  done
```

### Package, module, imports (brace form)

```in
package demo.app;
module demo.app.main;

import "./helpers.in";
import std.io;
import std.process;

fn main() -> void {
  print("ok");
  return;
}
```

Semantic package wiring (needs `inauguration.package` nearby):

```in
use my.lib;
bind my.lib as lib;
```

An npm package is compiled by Inauguration itself. Its functions are called as `<package>_<function>`:

```in
use npm:demo;

fn main() -> String { return demo_greet("Ada"); }
```

Which JavaScript this runs is listed in [Language fronts](languages.md#npm-packages).

### Rust crates in native packages

A package with an `.in` or `.inx` entry can depend on Rust crates. Cargo
compiles the crates into one static library. `in build` links that library
with the program, which calls the exported functions through `extern c fn`.
An `.inx` program can use both local `rust { ... }` functions and crate exports.

Run `in build --path . --out ./demo` in a directory with this `inauguration.package`.
If the directory also contains `Cargo.toml`, the directory build selects Cargo.
Pass `--path main.in` to build the `.in` program instead.
Selecting a file still honors its nearest valid package manifest. Cargo can
run dependency build scripts even when that file calls no crate functions.
To build a self-contained file without those dependencies, copy it outside
the package tree first.
Without Cargo or a foreign stage, a valid package entry takes precedence over
`src/main.rs`, `src/lib.rs`, `main.rs` and `lib.rs`. If the manifest is malformed
or its entry is missing, the directory build still checks those Rust files.
An explicit `.in` file can build on its own under a malformed manifest. The
compiler warns that package dependencies are unavailable. A valid manifest
with an invalid Rust dependency still fails the build.

If the manifest changes while the build waits for the package lock or links
the program, retry the build. A failed link leaves the previous executable intact.

```yaml
name: demo
version: 0.1.0
entry: main.in
dependencies:
  adder:
    kind: rust
    version: =0.1.0
    source: path:./adder
```

The key names the crate. `kind` names the language of the dependency, so that
another language can take the same place later, and `version` is a requirement
of Cargo. A crate comes from one of three places:

* A local folder containing the crate's `Cargo.toml`: `source: path:<folder>`.
  Relative paths start beside `inauguration.package`. Absolute paths, `..` and
  symlinks can point outside the repository. Check that you trust the crate at
  the resolved path before building.
* crates.io: neither `source` nor `rev`. `=0.1.0` asks for that version and
  `0.1.0` for a release that is compatible with it.
* A repository at one commit: `source` is the URL of the repository and `rev`
  is the hash of the commit, with all of its 40 digits. Cargo finds the crate in
  the workspace of the repository.

When a crate hides its C functions behind features, name them under the
dependency with `build:` and, indented below it, `features:` and the names
separated by commas. Cargo enables the crate's defaults unless you also set
`default-features: false` under `build:`. This affects that dependency only.
Explicit features still apply, and another dependency can enable features
of the same crate. Use unquoted `true` or `false`.

`in install` leaves a Rust dependency alone: nothing of it
is installed before a build. Build only packages that you trust, because Cargo
runs the build scripts and the procedural macros of a crate.

A crate must be a library that Cargo can depend on. For one safe Rust function
with the signature `fn(&[u8]) -> u32`, the build can generate a C wrapper:

```yaml
dependencies:
  crc32fast:
    kind: rust
    version: =1.5.0
    build:
      bytes-u32: hash
```

Declare `extern c fn in_bytes_crc32fast_hash(word: Int, count: Int) -> Int;`.
The wrapper passes the first `count` bytes of `word` in little-endian order.
For example, `in_bytes_crc32fast_hash(16711745, 3)` hashes `[65, 0, 255]` and
returns `2736509288`. Counts outside 0 through 8 return `-1` without calling
Rust. Use a single ASCII function name at the crate root. In the wrapper name,
replace hyphens in the crate name with underscores.

For up to 16 bytes, the same dependency also provides
`extern c fn in_bytes16_crc32fast_hash(first: Int, second: Int, count: Int) -> Int;`.
The first eight bytes come from `first`, then the next eight from `second`,
both little-endian. Counts outside 0 through 16 return `-1`. For example,
`in_bytes16_crc32fast_hash(4050765991979987505, 57, 9)` hashes the ASCII
digits `123456789` and returns `3421780262`.

For a caller-owned buffer, the same `bytes-u32` entry generates a third symbol:

```in
extern c fn in_buffer_crc32fast_hash(address: Int, capacity: Int, count: Int) -> Int;
```

All arguments and the result are signed 64-bit integers. Pass the address of
the first byte, the available space in bytes starting there, and the number of
bytes to read. For example, `in_buffer_crc32fast_hash(data, 24, 24)` hashes all
24 bytes in memory order. The wrapper returns the crate's `u32` as a nonnegative
`Int`. Negative lengths or `count > capacity` return `-1`. With valid lengths,
zero `count` ignores the address and calls the crate with an empty slice, so
`(0, 0, 0)` is valid. For nonempty input, a nonpositive address or an
`address + capacity` that overflows `Int` returns `-1` before any read.

**The caller must guarantee the storage is valid.** The wrapper cannot verify
an allocation from an integer address or detect a false capacity. Keep the
first `count` bytes initialized, readable in one live allocation and unchanged
throughout the call. The wrapper borrows those bytes without copying, retaining
or freeing them. Use the packed forms if you cannot guarantee that lifetime.

For other functions, the crate must export a C interface: a symbol that keeps its
name and takes and returns C-compatible values. In `adder/src/lib.rs` (Rust
2021 edition; use `#[unsafe(no_mangle)]` in the 2024 edition):

```rust
#[no_mangle]
pub extern "C" fn adder_add(a: i64, b: i64) -> i64 {
    a + b
}
```

Inauguration reads neither a header nor the Rust source of the crate. Write the
signature into the program, in `main.in` or in a file that it imports:

```in
extern c fn adder_add(a: Int, b: Int) -> Int;

fn main() -> Int { return adder_add(19, 23); }
```

`./demo` exits with 42. Match the order and the width of the arguments to the
Rust export. On every target a crate function takes at most eight arguments.
On Linux x86-64, `in build` uses the linker's cross-reference table (`--cref`)
to enforce this limit on calls resolved from the Cargo archive. Unused
declarations and calls to separate C libraries do not count. Apple Silicon
currently limits all external calls to eight arguments.
Each argument and the result must be an `Int`, which carries an `i64` or an
address on these 64-bit targets. This package calling convention does not pass
floats in floating-point registers, so a crate function must neither take nor
return a float. Keep pointers valid for the duration of the call and prevent
Rust panics from crossing the C interface. A missing export fails at link time.

Before linking, `in` asks rustc to check each declaration against the function
that a dependency states at its root under that name: the number of arguments,
the types of the arguments and whether a result comes back. A mismatch refuses
the build. A name that two dependencies define is refused as well, and so is a
raw name that two packages of the build define. The program then calls each
checked function through a bridge that the build generates, so a call reaches
the function rustc checked and not another one that happens to own the same
symbol.

One kind of call is not checked. A symbol that no dependency states at its root
is called by its raw name: a C function that a bundled library exports, or a
Rust function that a crate defines inside a module. The build links it and
prints a warning for it. To have such a function checked, export it at the root
of the crate.

When a crate itself calls a function that no library of the build defines, the
program must declare that function, with as many `Int` parameters as the
crate declares and an `Int` or no result. A declaration that counts another
number of arguments than the crate declares in plain text is refused. The
item of the crate that calls it has a name of its own and reaches
the function through `#[link_name]`, because a declaration of the program may
not name a private item of a dependency. A shared library image then imports
it, and its loader binds the call as it binds a call made in the program. A name that a library of the build
defines is linked to it and is not imported. A boot image has no loader, so
its link still fails on such a call.

The program is compiled to a native object, which `cc` links with the library.
No JIT runs it and none of the runtime that `in execute` lends a program is
linked into it, so it can call its own functions and the C functions that it
declares, such as those of the C library, and nothing else.
The [package test](../fixtures/rust-package/README.md) uses a field survey
screen written for the test. `scripts/check-rust-package-inuit.sh` builds the
program and compares its output with the picture that `inuit render` writes.

`in build` builds these packages on Apple Silicon macOS and on x86-64 Linux, and
needs Cargo and `cc`. Without `--out` the program is written to `.build/rust/app`.
Choose a custom output outside `.build/rust`. The rest of that directory is
reserved for the build lock, compiler output and Cargo files.
Cargo keeps its lockfile and what it compiled in `.build/rust`, so a second build
compiles no crate that did not change. `--release` builds the crates in the
release profile of Cargo. Neither `in execute` nor `in compile --target jit`
links a Cargo archive. Both refuse a package with Rust dependencies before
running its entry. The native package build does not support `--result-channel`.

### Freestanding Rust and C++ in x86-64 boot images

`in compile --emit boot` reads the nearest `inauguration.package` above the
`.in` file when you explicitly select `x86_64-unknown-none`. For example:

```yaml
name: kernel
version: 0.1.0
dependencies:
  adder:
    kind: rust
    version: 0.1.0
    source: path:./adder
  adjust:
    kind: cpp
    version: 0.1.0
    source: path:./adjust.cpp
```

Export unmangled C functions from both libraries. Match each `.in` `Int` to
Rust `i64` or C++ `int64_t`. The linker checks names, not signatures; a
function of a Rust crate is checked by rustc against its declaration first,
and the program calls it through a bridge to the checked function. Keep
the interface to scalar integers; C++ classes and Rust types stay inside
their libraries.

```in
extern c fn rust_add(x: Int, y: Int) -> Int;
extern c fn adjust(x: Int) -> Int;
fn kernel-entry(x: Int) -> Int { return rust_add(adjust(x), 16); }
```

```sh
in compile --path kernel.in --entry kernel-entry --emit boot \
  --trampoline trampoline.bin --target native --target-triple x86_64-unknown-none \
  --linkage static-lib --out kernel.bin
```

Use a 4096-byte trampoline that enters long mode and calls the SCI jump at
0x101000 with a System V stack. Inauguration emits the kernel object. On
x86-64 Linux, GNU `ld` links it statically and `objcopy` extracts the code
and writable data. Only `.in` functions appear in the kernel export table.
Reserve `.build/boot` for intermediate files. Build only trusted packages:
Cargo build scripts run on the host.

- Rust uses the same dependency sources and features as hosted builds. Install
  `rustup target add x86_64-unknown-none`. Supply `#![no_std]` library crates
  with an rlib target. For example, add `default-features: false` alongside
  `bytes-u32: hash` in the `crc32fast` example above to build without `std`.
  The generated release
  staticlib supplies one panic handler that spins forever. No unwinding,
  allocator or hosted native libraries are supplied.
- Each `kind: cpp` names one local `.cc`, `.cpp`, `.cxx` or `.a` file. `g++`
  compiles sources as freestanding C++17 without exceptions, RTTI, vector
  registers or the red zone. Supply archives built for the same ABI. There
  is no C++ package fetch, startup code, TLS or global constructor support.
- The link supplies no libc or C++ runtime. Provide any needed memory routines
  or other symbols explicitly. A missing symbol in live code fails the link
  before the previous image is replaced. Regular object emission and dynamic
  SCI emission do not perform this package link.

`scripts/check-boot-package.sh` boots Rust-only, mixed and archive-only
examples with NASM and QEMU and checks missing runtime diagnostics.

### Types, constants, variables

```in
const MAX = 128;
var counter: Int = 0;

fn bump() -> Int {
  counter = counter + 1;
  return counter;
}
```

Built-ins: `Int`, `String`, `Bool`, `void` / `Void`, plus struct/class names you declare.

### The type `f32`

```in
// How far a point is from the nearer of two edges that cross at the middle.
fn reach(px: f32, py: f32, w: f32, h: f32) -> f32 {
  let across = (px - w * 0.5).abs();
  let down = (py - h * 0.5).abs();
  return across.max(down).round();
}
```

`Float` is a 64-bit float and `f32` is a 32-bit float. Every result on `f32` is the same to the last bit as Rust's `f32` gives for the same operation: `+`, `-`, `*`, `/`, the six comparisons, and these:

| Written | Gives |
| --- | --- |
| `value.to_bits()` | the 32 bits of the float, as an `Int` |
| `f32_from_bits(bits)` | the float with these 32 bits |
| `value.abs()` | the float without its sign |
| `value.min(other)`, `value.max(other)` | the smaller or the larger; a float that is not a number loses |
| `value.floor()`, `value.ceil()`, `value.trunc()` | the nearest whole number below, above, or toward zero |
| `value.round()` | the nearest whole number; halfway goes away from zero |
| `value.to_int()`, `value.to_i32()`, `value.to_u32()` | the whole number toward zero, stopping at the limits of the width; zero for a float that is not a number |

A `Float` has `value.to_bits()` and `f64_from_bits(bits)` in the same way, for its 64 bits.

- In `.in` a literal is read in the width of the type it is given to. `let value: f32 = 0.1;` is the `f32` nearest to 0.1, as it is in Rust. The JSON front carries a literal as a 64-bit float, so a program in `.icore` rounds it to 32 bits.
- In `.in` and `.inx`, `+`, `-`, `*` and `/` convert an `Int` next to a `Float` to the nearest `Float`. For example, `3 / 2.0` gives `1.5`, while `3 / 2` gives `1`.
- An `Int` becomes the nearest `f32` where an `f32` is expected.
- Beside a value of type `Float`, a step is computed in 64 bits. A result that is then given to an `f32` is rounded to 32 bits there.
- An `if` used as a value takes the width of its branches that are not literals. In `x + (if c { y } else { 0.0 })` with `x` and `y` of type `f32`, the `0.0` is an `f32` and the sum is rounded to 32 bits.
- A value of `f32` is carried in the built-in `Float` as a number exact in 32 bits, so a field or an array element of type `f32` takes 8 bytes. To read a 32-bit float that another language wrote in memory, write `f32_from_bits(load32(address))`.

The type belongs to Core IR and not only to `.in`: the `.in` front and the JSON front give a value the type, and any front could. The compiler gives its arithmetic the same meaning when it builds or runs a program, and when it measures coverage. The emitters behind `in --emit c`, `--emit rust`, `--emit go` and `--emit boot` do not give it that meaning, so a program that names `f32` is not ready for them.

### Struct and class

```in
struct Point {
  Int x;
  Int y;
}

class Greeter {
  name: String;

  fn hello() -> String {
    return "hi " + name;
  }
}

fn main() -> String {
  let p = Point { x: 1, y: 2 };
  let g = Greeter { name: "Ada" };
  return g.hello();
}
```

### Interface and component (contracts)

```in
interface Writer {
  fn write(msg: String) -> void;
}

component AppShell {
  target "aarch64-apple-darwin"
  deterministic true

  export main: BootEntry
  capability serial: DebugConsole(write)
}
```

Interfaces are surface contracts; components declare exports, targets, and capability needs for `in agent` / SCI-style checks. Canonical formatting preserves these declarations and their metadata.

Double-quoted component targets use the same string escapes as ordinary string literals (`\\`, `\"`, `\n`, `\r`, `\t`); write `\\` for a literal backslash. Bare targets remain supported. A trailing semicolon is optional.

### Functions, control flow, calls

```in
fn fib(n: Int) -> Int {
  if n <= 1 {
    return n;
  } else {
    return fib(n - 1) + fib(n - 2);
  }
}

fn sum_to(limit: Int) -> Int {
  let acc: Int = 0;
  let i: Int = 0;
  while i < limit {
    acc = acc + i;
    i = i + 1;
  }
  return acc;
}

fn main() -> Int {
  return fib(10) + sum_to(5);
}
```

`for i in 0..8 { … }` is recognized where the front supports bounded ranges.

### Raw native function pointers

`invoke-native(pointer)`, `invoke-native1(pointer, value)`, and `invoke-native2(pointer, first, second)` call a nonthrowing native function with zero, one, or two `Int` parameters and an `Int` result. Underscore spellings are aliases. Target and arguments are evaluated once, left to right.

This is an unsafe machine-ABI boundary: the caller must supply a valid address with the correct target ABI and callee-saved register behavior. It must not point to a function that propagates language exceptions. Known incompatible or throwing targets are refused; a null dynamic target traps. Arbitrary integer addresses cannot prove this contract statically. Integer carriers use the existing backend width: 64 bits in x86_64, AArch64 and C emission, and 32 bits in Thumb.

Ordinary `invoke` / `invoke1` / `invoke2` retain language exception propagation and require its writable runtime context. Use the explicit native boundary for CPU capsules and foreign native functions; do not disable exception checks on ordinary calls.

### Freestanding boot data

For x86_64, i386 and i686 `--emit boot`, the image loads contiguously at `0x100000`: a 4096-byte trampoline, a 256-byte boot header, code and exports, then padding and initialized writable data at `0x200000`. The packager refuses code/export overlap with data and physical addresses beyond 4 GiB before replacing the output. Global references and data pointers use that fixed data address; boot code must retain the loaded initializers rather than zeroing them again.

The boot-only header records the data address as little-endian `u64` at offset 64 and byte length at offset 72. Both fields are zero when there is no data. Existing header fields are unchanged. These fields extend the 256-byte boot wrapper, not the separate 64-byte dynamic component format. A kernel must reserve the entire loaded data range before placing its heap. AArch64 boot emission still refuses writable data relocations.

On i386 and i686, global code references use four-byte absolute addresses.
Static data retains eight-byte cells, with pointer addresses in the low word
and zero in the high word. Relocation rejects out-of-range addresses rather than
truncating them. `scripts/check-i386-boot-data.py --compiler <source-built-in>`
boots scalar mutation and pointer-relocation cases in QEMU for both targets
across default, lean and harden profiles. These are 18 writable-data regression
cases and six no-global control boots. Guest success uses QEMU exit status 5,
distinct from loader errors at status 1 and unexpected guest returns at status 3.
The gate also rejects corrupt and missing images and checks wrong guest returns
in all six target/profile combinations. With an older compiler,
`--expect-writable-refusal` checks that all 18 data cases refuse without emitting
an image while the six no-global controls still boot.

### Extern and capabilities

```in
capability memory;

extern rust fn alloc(size: Int) -> Int;
extern c fn free(ptr: Int) -> void requires memory;
extern c fn sqrtf(value: f32) -> f32;

fn main() -> void {
  return;
}
```

Native code for AArch64, the architecture of the Mac, follows the convention of C for floats. An `f32` is a C `float` and a `Float` is a C `double`, as an argument and as a result of a function, so a program in C or in Rust can call a function written in `.in` that takes or gives a float. A float that is not a number keeps its bits on both sides of the call. The convention passes eight arguments in registers, so a function with more than eight float parameters, or a call with more than eight arguments, is refused with a message. A function that is only declared, like `sqrtf` above, is not defined by native code: a call to it goes to the library that defines it.

Native code for x86_64 does not follow it yet: there a float passes in a register of integers, with its bits inside.

A static library compiled for the guest `x86_64-unknown-none` computes its floats in software. Every operation on a float is a call to a function of a runtime that is written in `.in` with whole numbers only, so the code has no instruction for a vector register. Each result is the one that the registers of x86_64 give, and a module holds only the functions of the runtime that it calls. A boot image for the same target does not do this yet: it still uses the instructions of the processor.

Missing `capability` lines for `requires` show up as `in agent` warnings (`AGENT-MISSING-CAPABILITY`).

### Orchestration metadata

```in
enable distributed-workers;

@pure
fn hash(data: String) -> Int {
  return 0;
}

distributed fn train(data: String) -> Int {
  return 0;
}

parallel {
  step(0);
  step(1);
}

fn step(id: Int) -> void {
  return;
}
```

`distributed`, `parallel`, and `enable` are **facts** for graphs and agents; remote/threaded execution is not guaranteed yet.

### Stdlib-style I/O (JIT builtins)

```in
import std.io;
import std.fs;
import std.process;

fn main() -> void {
  print("hello");
  write_file("/tmp/out.txt", "data");
  process_run("./scripts/build-docs-site.sh");
  return;
}
```

### Kernel / bare-metal subset (when lowering allows)

```in
const PORT: Int = 0x3F8;

fn uart_put(c: Int) -> void {
  outb(PORT, c);
  return;
}

fn read_word(addr: Int) -> Int {
  return load64(addr);
}

fn halt_loop() -> void {
  while true {
    hlt();
  }
}
```

`load*` / `store*`, `inb` / `outb`, `hlt`, `sti`, `cli`, and friends target freestanding emit paths; availability depends on target and type support in `native-emit`.

### Named fields over an existing buffer

Use `view64` for a native 64-bit word layout such as this x86_64 syscall frame:

```in
struct Frame {
  Int nr; Int a1; Int a2; Int a3; Int a4;
  Int a5; Int a6; Int userRsp; Int flags;
}

fn sanitize(frame: Int) -> Int {
  let saved = view64(Frame, frame, 72);
  saved.flags = (saved.flags & 0x8d5) | 2;
  return saved.nr;
}
```

The compiler checks that the byte count is an integer literal or an inlined
literal constant equal to the size of the whole record. Declare one `Int` per
eight bytes in memory order, with unique names and no implicit padding. Here
`nr` starts at byte 0 and `flags` at byte 64. Name any reserved words explicitly.

The local evaluates the address once. Reads and assignments (including `|=`)
use `load64` and `store64` on the original buffer. No record is allocated or
copied. Use the fields directly; you cannot reassign or pass the view itself.
Pass the address to another function if it needs its own view.

**The caller guarantees the memory is valid.** Check dynamic lengths before
binding. The compiler rejects null, misaligned or wrapping literal addresses,
but does not check a runtime address, actual allocation size or lifetime. Keep
the entire range eight-byte aligned, live and accessible for every access.

### Expressions and operators

Integer literals support decimal, hexadecimal (`0x`), octal (`0o`) and binary (`0b`) notation; uppercase prefixes are accepted. The signed 64-bit minimum is accepted with unary minus in every base, including `-0x8000000000000000`. Invalid digits and values outside the signed 64-bit range are refused.

Float literals support decimal and scientific notation, including `1e3`, `1e+3`, and `1.25E-2`. Exponent signs remain part of the literal inside arithmetic expressions; names such as `e` and hexadecimal integers remain ordinary operands.

```in
fn ops(a: Int, b: Int) -> Bool {
  let sum = a + b;
  let masked = (a << 4) | (b & 0xFF);
  return sum == 42 && masked != 0;
}
```

`&&` and `||` evaluate left to right and short-circuit: `&&` evaluates its
right operand only when the left is true; `||` evaluates it only when the left
is false. Skipped operands perform no calls, side effects, or runtime checks.
Their result is a Boolean (the native/Core IR representation is normalized to
0 or 1). Bitwise `&` and `|` evaluate both operands.

For integers, `!value` is true when the value is zero, and `!!value` is true
when it is nonzero. Both return `Bool` and evaluate the operand once. Boolean
and integer literal negations fold in global initializers, so
`var enabled: Bool = !!42;` is valid.

Logical negation of a Float compares its numeric value with zero. Both signed
zeros yield true; nonzero values and NaN yield false. Literal Float negations
also fold in Boolean global initializers.

Arithmetic, bitwise, and comparisons chain as in the table in [parser-surface.md](parser-surface.md); method calls desugar to mangled functions on classes.

## Ideology

- **Ultraminimal surface**: declarations first; bounded bodies in Core IR today; richer control flow grows in `in_lang_parse.rs` / `lower_core.rs`.
- **Agent-native**: `package`, `module`, `import`, `use`, `capability`, `extern`, and orchestration metadata feed `in agent` and `in graph` without hidden side effects.
- **Shared pipeline**: every front that emits `UnifiedModule` shares the same driver and JIT path ([multi-frontend-ir.md](multi-frontend-ir.md)).

## Top-level declarations (v0.2+)

| Form | Role |
|------|------|
| `package name;` / `module name;` | Dotted identity for reports (at most one each per file) |
| `import "./lib.in";` | Merge local `.in` declarations |
| `import std.io;` | Synthesize stdlib bindings (`print`, …) |
| `use pkg.key;` / `bind pkg.key as alias;` | Semantic package imports (manifest resolution) |
| `capability name;` | Declared outside-world capability facts |
| `enable ext;` | Orchestration extension fact (registry validation) |
| `struct` / `class` / `interface` / `component` | Types and contracts (see skill + conformance) |
| `fn name(params) -> Ret { … }` | Functions; **`fn main`** required for entry |
| `extern rust fn …;` | Foreign binding stub + capability `requires` |

### Stdlib imports

`std.io`, `std.fs`, `std.http`, `std.json`, `std.process`, `std.cli`, `std.env`, `std.path` add extern-style declarations. JIT-backed today includes **`print`**, **`read_file`**, **`write_file`**, **`process_run`**, **`env_get`**, **`env_set`**, **`env_has`**, and path helpers where wired in `native_stdlib` / `lower_stdlib`. `http_get`, full `json_parse`, and remote package install remain contract/diagnostic surfaces until runtime tests land.

### Orchestration (v0.4 contract)

| Command | Purpose |
|---------|---------|
| `in canonicalize --path <file>` | Deterministic `.in` formatting |
| `in graph --path <file> [--json]` | Parser decision, symbols, calls, package identity |
| `in package --path <dir\|manifest\|source>` | Manifest + dependency graph facts |
| `in agent` | Effects, capabilities, orchestration facts |

Canonicalization preserves identity directives, imports, capabilities, foreign
binding metadata, annotations, and topology/orchestration blocks in source order.
Generated import
bindings are omitted from source output. Extern declarations and grouped struct
methods retain their source syntax.

See [orchestration-compiler.md](orchestration-compiler.md).

## Types and bodies

- Types: `Int`, `String`, `Bool`, `void` / `Void`, named structs, fixed-size array types (`[Type]`).
- Parameters: `name: Type`, or just `name` in an indented function.
- Bodies: `let`, assign, `return`, `if` / `else`, `while`, calls, literals, array indexing, field access and assignment (bounded subset).

## Runtime boundaries

Treat roadmap bullets as **contracts** until `in test` and runtime code back them: GPU scheduling, remote `distributed fn`, semantic `use` install, and full FFI execution.

## `hybrid_sil` merge

Merged textual SIL keeps legacy last-`sil @` `function_id` while exposing per-function records in `SilArtifact::functions`. Emitters place **`@main` last** for single-function views. Details: [multi-frontend-ir.md](multi-frontend-ir.md).

## See also

- [docs-site.md](docs-site.md) — crepuscularity web site layout
- [general-compiler.md](general-compiler.md) — multi-language driver
- [native-backend.md](native-backend.md) — AArch64 / x86_64 JIT
- [parser-surface.md](parser-surface.md) — `ParserId` resolution
