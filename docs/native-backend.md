# Native backend contract

`in execute` runs compiled machine code in memory. `in compile --target native`
writes an artifact to disk. Both paths start from the same Core IR.

On Apple Silicon macOS the host executable path lowers AArch64 function bodies
and uses the system assembler and linker to produce Mach-O. On x86-64 Linux
the compiler writes a static ELF executable directly. Explicit target triples
select separate writers, some of which support only a pure scalar exit value.

## Native compile reports

| Host | `implemented` | `stage` | `reason_code` | `artifact_kind` |
|------|---------------|---------|---------------|-----------------|
| `aarch64-apple-darwin` host executable | `true` | `owned-native-subset` | `native-aarch64-subset` | `mach-o-executable` |
| `aarch64-apple-darwin` staticlib | `true` | `owned-native-subset-aarch64-static` | `native-object-subset` | `mach-o-static-archive` |
| `aarch64-apple-darwin` app bundle | `true` | `owned-native-subset-aarch64-app` | `native-aarch64-darwin-app-subset` | `.app` bundle |
| `x86_64-unknown-linux-gnu` staticlib | `true` | `owned-object-subset` | `native-object-subset` | `elf-relocatable-object` |
| `x86_64-unknown-linux-gnu` executable | `true` | `owned-native-subset-x86_64` | `native-x86_64-linux-exit-subset` | `elf-executable` |
| `x86_64-unknown-linux-gnu` AppDir | `true` | `owned-native-subset-x86_64-appdir` | `native-x86_64-linux-appdir-subset` | `AppDir` |
| `x86_64-pc-windows-msvc` executable | `true` | `owned-native-subset-x86_64` | `native-x86_64-windows-exe-subset` | `pe-executable` |
| `aarch64-unknown-linux-gnu` staticlib | `true` | `owned-native-subset-aarch64-static` | `native-object-subset` | `elf-relocatable-object` |
| `aarch64-unknown-linux-gnu` executable | `true` | `owned-native-subset-aarch64` | `native-aarch64-linux-exit-subset` | `elf-executable` |
| `armv7-unknown-linux-gnueabihf` staticlib | `true` | `owned-object-subset` | `native-object-subset` | `elf32-relocatable-object` |
| `armv7-unknown-linux-gnueabihf` executable | `true` | `owned-native-subset-arm32` | `native-armv7-linux-exit-subset` | `elf32-executable` |
| `wasm32-unknown-unknown` staticlib | `true` | `owned-object-subset` | `native-object-subset` | `wasm-module` |
| other | `false` | `contract-only` | `native-backend-not-implemented` | `none` |

Run `bash scripts/check-native-answer-sample.sh` on Apple Silicon macOS or
x86-64 Linux. It compiles `answer` in `apps/polyglot-sample/sample.in` and
requires the emitted program to exit 42, even if the compile report already
predicts that value.

`in backend --target native --json` describes the target registry. Its generic
`native` entry still reports `contract-only` outside Apple Silicon macOS.
Use `in compile --target native --json` with a source and output path to check
what the compiler can emit for a particular program.

The target registry also carries checked-in In target equivalents for the Rust target triple matrix. These names are compiler target identities for planning, reports, manifests, and future lowering work. They do not imply object emission, linking, ABI lowering, or a native runtime until a target-specific backend is implemented and tested in this repository.

The object backends include `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `armv7-unknown-linux-gnueabihf`, and `wasm32-unknown-unknown`. x86_64 ELF objects contain real function bodies, writable `.data`, external call relocations, and section-relative references to globals, strings and function addresses. The freestanding `i386-unknown-none`, `i686-unknown-none` and `x86_64-unknown-none` object paths preserve these sections and export every function. A static library for `x86_64-unknown-none` computes every operation on a float by a call to the software float runtime in `in-cli/src/native_emit/soft_float.in`, which uses whole numbers only and is included as far as a module calls it, so the code has no vector register instruction. The calls to the runtime add no relocation. A module that takes the address of a function, refers to a global or a string literal, or calls a function outside itself still has the relocations of those references. A boot image for this target does not use the runtime: it still uses the instructions of the processor. A static library for `x86_64-unknown-linux-gnu` exports every function under its own name, except a function named `main`: every program that links the library has a `main` of its own, and the linker refuses a second. The linker chooses final section addresses independently of `--base`; Harden preserves library export and external names. `scripts/check-freestanding-object-data.py` verifies i386 and x86_64 linking and execution in QEMU across all profiles, including separate code/data placement. `aarch64-unknown-linux-gnu` and `aarch64-unknown-none` emit ELF64 AArch64 objects containing real function bodies, including parameters, internal calls, and every exported function at its actual code offset. External calls and writable globals are rejected until ELF relocations support them. The emitted AArch64 bodies are tested on the host; Linux runtime execution remains unverified. ARMv7 objects and WebAssembly modules still cover const-evaluable scalar entry functions.

### x86-64 SCI array runtime

SCI emission retains all defined functions, including functions that the entry
does not reach. It rejects generated heap array allocation because target
allocator and failure-handler declarations are not yet supported. Explicit
source-authored external calls remain SCI imports.

**Record return allocation.** Returning a fresh record of scalar fields can
avoid a writable language error slot, but the record still needs storage that
outlives the callee. The freestanding object leaves allocation and failure
handling to the linker. SCI needs versioned declarations for both services,
collision checks, loader authorization, and bounded storage with teardown and
failure isolation per guest. A host-linked object test does not establish that
an SCI loader provides those services.

Older compiler versions emitted `malloc` and `abort` for generated allocation
and could also emit `memcpy` for array copies. The proposed replacement uses
explicitly namespaced, versioned services rather than libc names. Symbol names
alone do not prove a provider's signature, provenance, or authority. See the
[proposed target contract](internal/reviews/verification-and-self-host-2026-11-05.md).

### Differential result channel

On Linux x86-64 and macOS arm64, `in execute --result-channel` writes the JIT
entry result to file descriptor 3. `in build --result-channel --out <path>`
emits a host executable that writes its entry result to descriptor 3 after the
entry returns. Both accept no-argument entries with Int, Bool, Void, Float and
String results. A Linux executable also accepts a String
entry without the channel and exits 0, which is the status the JIT gives a
string result. Without the flag, execution and emitted executables do not use
the channel.

Each record contains `INR1`, a one-byte type tag (1 for Int, 2 for Bool, 3 for
Void, 4 for Float, 5 for String), and an eight-byte little-endian value. Bool
values are 0 or 1; Void has a zero payload; Float uses its exact IEEE-754 bits.
A String record holds its byte length in the value and carries exactly that
many bytes after the header; an empty string is the header alone. A String entry
exits 0, because its value is in the record and not in the process status. The
JIT record carries the string as the command reports it, where invalid UTF-8 is
replaced; the native record carries the entry's bytes. A program whose entry
returns invalid UTF-8 therefore shows as a disagreement, never as agreement.
A failed execution or write must not be treated as a result, and a String
record whose length does not match its bytes is malformed.
The differential deliberately treats positive and negative zero, and NaNs with
different payloads, as disagreements. These are representation differences to
investigate, not proof that every source program can observe a semantic difference.
The differential checker also compares stdout and checks process termination;
it rejects missing or malformed records.

`in compile --target native --target-triple aarch64-apple-darwin --linkage static-lib --entry answer --out target/libanswer.a` emits an `ar` archive containing a Mach-O ARM64 object member with an exported `_answer` symbol. The archive contains real Core IR function bodies, a linker index, and external call relocations. Integer parameters, multiple exports, and libc calls are verified by linking and running C callers. Writable-global references and degraded exports are rejected until the object writer can represent them.

`in compile --target native --target-triple x86_64-unknown-linux-gnu --linkage executable --entry answer --out target/answer`
emits an ELF64 executable with function bodies, writable data and an error slot.
The entry takes no arguments. The executable uses Linux syscalls directly and
does not require libc or a dynamic loader. It reserves and grows word vectors
in anonymous `mmap` storage. The mappings live until process exit, including
old allocations after growth.

A Linux executable with a lowered body embeds the machine-code routines for the
calls the JIT resolves through its wrapper table where a Linux routine exists:
`print`, `print-int`, signed decimal `to-string`, `str-concat`, `str-contains`, `str-starts-with`,
`str-ends-with` and `+` on strings, with `str-eq` expanded inline.
Each routine keeps its JIT wrapper's contract, so a
program prints and compares the same bytes in both builds. A call with another
contract is refused, a function the program defines keeps its own body, and a
wrapper with no embedded routine, such as `read-file`, is refused by name as an
unresolved runtime import. The runtime's own names, such as `__inrt_print`, are
not wrapper calls and are refused the same way.

On macOS arm64 and Linux x86-64, `str-starts-with` and `str-ends-with`
compare the prefix or suffix by byte length. An empty pattern matches any
string, and an embedded NUL counts as a byte. Rust `str` receivers can call
`starts_with`, `ends_with` and `contains` with a borrowed string pattern,
including after a checked range such as `text[1..].starts_with("π")`.
The range must still start and end on UTF-8 boundaries. This support does
not implement arbitrary Rust `Pattern` types.

`aarch64-unknown-linux-gnu` and `armv7-unknown-linux-gnueabihf` executables
still use a pure scalar exit stub. `scripts/check-native-arm-linux-executables.sh`
checks both ELF headers, then runs each binary with the matching QEMU user
emulator or, if absent, Docker with support for that platform. The script
reports a runtime skip when neither is available. A running binary must exit 42.

`in compile --target native --target-triple x86_64-pc-windows-msvc --linkage executable --entry answer --out target/answer.exe` emits a PE32+ AMD64 console executable whose entry imports `kernel32.dll!ExitProcess` and exits with the const-evaluated scalar value. It does not link a CRT, emit unwind metadata, or claim Windows ABI/runtime coverage beyond this minimal process-exit artifact.

`in compile --target native --target-triple aarch64-apple-darwin --linkage executable --entry answer --out target/Answer.app` emits a macOS `.app` bundle containing the owned AArch64 Mach-O executable plus `Info.plist` and `PkgInfo`. A normal host executable path without `.app` remains the host native route.

`in compile --target native --target-triple x86_64-unknown-linux-gnu --linkage executable --entry answer --out target/Answer.AppDir` emits a Linux AppDir with an `AppRun` ELF executable and desktop entry. `.AppImage` remains fail-closed with `native-package-not-implemented` until the repository owns an AppImage runtime and SquashFS writer.

Explicit `--target-triple` requests fail closed when the owned backend has no target/linkage implementation. They do not fall through to the host Mach-O path.

The runnable cross-artifact example lives in `apps/native-artifact-sample/`. Run `bash scripts/check-native-artifact-sample.sh` to build and inspect the supported ELF, PE, Mach-O bundle, AppDir, object, archive, and WASM outputs from one `.in` source file.

`bash scripts/check-native-linkable-objects.sh` links the x86_64 ELF relocatable object into a C harness and runs it on Linux x86_64 hosts with `cc`; other hosts skip that runtime gate.

`bash scripts/check-native-windows-executable.sh` validates the PE32+ import table and runs the generated `.exe` through Wine when Wine or Docker is available. This is a runtime smoke test, not a replacement for native Windows CI.

## Compile cache (Wave 6)

`in compile` hashes source path + content into `target/in/cache/<frontend_hash>/metadata.json`, storing the serialized owned compile report (including `frontend_hash`). Repeated compiles with the same frontend input reuse cached metadata when target, entry, and module id match.

## Scope

The native backend lowers checked Core IR to target code. Each artifact has its own entry, runtime and linkage constraints.

| Area | First contract |
|------|----------------|
| Input | A checked Core IR subset with explicit functions, locals, calls, returns, and scalar values. |
| Output | Host executables and the target-specific artifacts listed above. |
| Runtime | Only the runtime pieces present in this repository may be claimed. |
| Diagnostics | Unsupported constructs fail closed with `native-backend-not-implemented` or a narrower backend reason code. |
| Observability | Backend reports include input language, frontend level, IR stage, backend stage, artifact kind, timing, jobs, cache hit, and reason codes. |

## Non-goals for the first backend slice

- No claim of arbitrary Swift, C++, Rust, Go, V, JavaScript, Python, JVM, CLR, or Ruby native execution on every host.
- No silent `swiftc`, `clang`, `rustc`, `go`, `v`, or system linker fallback on a self-hosted native path.
- No broad ABI promise before the value model, call convention, symbols, object format, and runtime ownership are documented with tests.

## Integration points

- `docs/architecture/universal-compiler-roadmap.md`: keeps the native runtime spine and production-claim ladder honest.
- `docs/architecture/general-compiler.md`: defines the current source front to Core IR to textual SIL path.
- `in-cli/src/target.rs`: defines target registry entries.
- `in-cli/src/native_emit/`: lowers native code and writes target artifacts.
- `in-cli/src/compile_cache.rs`: owns compile metadata cache under `target/in/cache/`.
- `in-cli/src/owned_compile/native.rs`: dispatches native compilation and reports artifact status.
