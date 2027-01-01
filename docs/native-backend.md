# Native backend contract

`inauguration` owns these backend paths today:

1. **Bytecode VM subset** (all hosts): supported Core IR fronts lower to textual SIL, then to `.bca` bytecode assembly, then execute in the in-tree stack VM.
2. **Native exit-stub subset** (`aarch64-apple-darwin` only): scalar-return entry functions in the Core IR subset are const-evaluated through the bytecode pipeline and emitted as a tiny owned Mach-O executable that exits with the evaluated code. No `swiftc`, `clang`, or linker invocation occurs on this path.
3. **Target-triple object/module subsets**: selected non-host triples emit inspectable object, archive, module, or minimal executable artifacts for const-evaluable scalar entry functions without invoking an external linker or language compiler.

All languages including Swift go through the unified Core IR pipeline. The old `swiftc`/SwiftPM fallback has been removed — Swift is now a Tree-sitter Core IR front like all other languages.

## Stable status

### Bytecode backend

| Field | Value |
|-------|-------|
| `name` | `bytecode` |
| `implemented` | `true` (all hosts) |
| `stage` | `owned-runtime-subset` |
| `reason_code` | `bytecode-vm-subset` |
| `reason` | `inauguration owns this bytecode assembly format, SIL-to-bytecode lowering path, and stack VM runtime for the supported Core IR subset` |
| `input_stage` | `core-ir-to-textual-sil` |
| `artifact_kind` | `bytecode-assembly` |

### Native backend

| Host | `implemented` | `stage` | `reason_code` | `artifact_kind` |
|------|---------------|---------|---------------|-----------------|
| `aarch64-apple-darwin` host executable | `true` | `owned-native-subset` | `native-aarch64-subset` | `mach-o-executable` |
| `aarch64-apple-darwin` staticlib | `true` | `owned-native-subset-aarch64-static` | `native-object-subset` | `mach-o-static-archive` |
| `aarch64-apple-ios`, `aarch64-apple-ios-sim`, `aarch64-apple-ios-macabi` staticlib | `true` | `owned-native-subset-aarch64-static` | `native-object-subset` | `mach-o-static-archive` |
| `x86_64-apple-darwin`, `x86_64-apple-ios`, `x86_64-apple-ios-macabi` staticlib | `true` | `owned-native-subset-x86_64-static` | `native-object-subset` | `mach-o-static-archive` |
| `aarch64-linux-android` staticlib | `true` | `owned-native-subset-aarch64-static` | `native-object-subset` | `elf-relocatable-object` |
| `x86_64-linux-android` staticlib | `true` | `owned-object-subset` | `native-object-subset` | `elf-relocatable-object` |
| `aarch64-apple-darwin` app bundle | `true` | `owned-native-subset-aarch64-app` | `native-aarch64-darwin-app-subset` | `.app` bundle |
| `x86_64-unknown-linux-gnu` staticlib | `true` | `owned-object-subset` | `native-object-subset` | `elf-relocatable-object` |
| `x86_64-unknown-linux-gnu` executable | `true` | `owned-native-subset-x86_64` | `native-x86_64-linux-exit-subset` | `elf-executable` |
| `x86_64-unknown-linux-gnu` AppDir | `true` | `owned-native-subset-x86_64-appdir` | `native-x86_64-linux-appdir-subset` | `AppDir` |
| `x86_64-pc-windows-msvc` executable | `true` | `owned-native-subset-x86_64` | `native-x86_64-windows-exe-subset` | `pe-executable` |
| `x86_64-pc-windows-msvc` staticlib | `true` | `owned-object-subset` | `native-object-subset` | `coff-static-archive` |
| `aarch64-unknown-linux-gnu` staticlib | `true` | `owned-native-subset-aarch64-static` | `native-object-subset` | `elf-relocatable-object` |
| `aarch64-unknown-linux-gnu` executable | `true` | `owned-native-subset-aarch64` | `native-aarch64-linux-exit-subset` | `elf-executable` |
| `armv7-unknown-linux-gnueabihf` staticlib | `true` | `owned-object-subset` | `native-object-subset` | `elf32-relocatable-object` |
| `armv7-unknown-linux-gnueabihf` executable | `true` | `owned-native-subset-arm32` | `native-armv7-linux-exit-subset` | `elf32-executable` |
| `wasm32-unknown-unknown` staticlib | `true` | `owned-object-subset` | `native-object-subset` | `wasm-module` |
| other | `false` | `contract-only` | `native-backend-not-implemented` | `none` |

On Apple Silicon macOS, `in compile --path apps/polyglot-sample/sample.in --target native --entry answer --out target/in/answer-sample` produces an owned executable that exits `42`. On Linux and other hosts, the same command reports `native-backend-not-implemented` and bytecode remains the primary owned executable path.

`in backend --path <file> --target bytecode --json` reports the owned bytecode backend and artifact facts for supported inputs. `in backend --target native --json` mirrors the host-specific native status above.

The target registry also carries checked-in In target equivalents for the Rust target triple matrix. These names are compiler target identities for planning, reports, manifests, and future lowering work. They do not imply object emission, linking, ABI lowering, or a native runtime until a target-specific backend is implemented and tested in this repository.

The object backends include `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `armv7-unknown-linux-gnueabihf`, and `wasm32-unknown-unknown`. x86_64 ELF objects contain real function bodies, writable `.data`, external call relocations, and section-relative references to globals, strings and function addresses. The freestanding `i386-unknown-none`, `i686-unknown-none` and `x86_64-unknown-none` object paths preserve these sections and export every function. A static library for `x86_64-unknown-none` computes every operation on a float by a call to the software float runtime in `in-cli/src/native_emit/soft_float.in`, which uses whole numbers only and is included as far as a module calls it, so the code has no vector register instruction. The calls to the runtime add no relocation. A module that takes the address of a function, refers to a global or a string literal, or calls a function outside itself still has the relocations of those references. A boot image for this target does not use the runtime: it still uses the instructions of the processor. A static library for `x86_64-unknown-linux-gnu` exports every function under its own name, except a function named `main`: every program that links the library has a `main` of its own, and the linker refuses a second. The linker chooses final section addresses independently of `--base`; Harden preserves library export and external names. `scripts/check-freestanding-object-data.py` verifies i386 and x86_64 linking and execution in QEMU across all profiles, including separate code/data placement.

For a guest that copies only `.text`, declare lookup tables as `const pairs: [Int] = [10, 20, 30];` and read them with `pairs[i]`. When every stored global in an `x86_64-unknown-none` static library is a `const Int` or `const [Int]`, the compiler appends the aligned storage to `.text`. These RIP-relative loads are an exception to the global relocation rule above. A `var` or another stored type keeps the whole module's global storage in `.data`. `scripts/check-guest-tables.py` runs the same `.text` at two addresses and changes one word in a third copy to check that the code reads the table.

AArch64 ELF objects export functions at their actual code offsets. Linux and Android use `R_AARCH64_CALL26` for external calls. The freestanding `aarch64-unknown-none` target rejects external calls. All three reject writable global references. ARMv7 objects and WebAssembly modules still cover const-evaluable scalar entry functions.

### x86-64 SCI array runtime

SCI emission retains all defined functions, including functions that the entry
does not reach. It rejects generated heap array allocation because target
allocator and failure-handler declarations are not yet supported. Explicit
source-authored external calls remain SCI imports.

Older compiler versions emitted `malloc` and `abort` for generated allocation
and could also emit `memcpy` for array copies. The proposed replacement uses
explicitly namespaced, versioned services rather than libc names. Symbol names
alone do not prove a provider's signature, provenance, or authority. See the
[proposed target contract](internal/reviews/verification-and-self-host-2026-11-05.md).

### Differential result channel

On Linux x86-64, `in execute --result-channel` writes the JIT entry result to
file descriptor 3. `in build --result-channel --out <path>` emits an executable
that writes its entry result to descriptor 3 after it runs. Both accept Int,
Bool, Void, Float and String results. A Linux executable also accepts a String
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

`in compile --target native --target-triple x86_64-unknown-linux-gnu --linkage executable --entry answer --out target/answer` emits a minimal ELF64 Linux executable that exits with the const-evaluated scalar value through the Linux `exit` syscall. This is not general x86_64 native lowering: it has no linker, libc, dynamic loader, relocations, argv/envp contract, heap, imports, or general function ABI support.

A Linux executable with a lowered body embeds the machine-code routines for the
calls the JIT resolves through its wrapper table where a Linux routine exists:
`print`, `print-int`, `str-concat`, `str-contains` and `+` on strings, with
`str-eq` expanded inline. Each routine keeps its JIT wrapper's contract, so a
program prints and compares the same bytes in both builds. A call with another
contract is refused, a function the program defines keeps its own body, and a
wrapper with no embedded routine, such as `read-file`, is refused by name as an
unresolved runtime import. The runtime's own names, such as `__inrt_print`, are
not wrapper calls and are refused the same way.

For iOS, its simulator and Mac Catalyst, use `--linkage static-lib` and select the exact target triple. The archive records the link platform, so a device archive cannot substitute for a simulator archive even on the same CPU. Link it into the application with the platform toolchain.

On Intel, `x86_64-apple-ios` selects the simulator, `x86_64-apple-ios-macabi` selects Mac Catalyst and `x86_64-apple-darwin` selects macOS. All three support static libraries only. Scalar exports use the System V ABI. The linker resolves direct external calls; the compiler rejects imported float signatures, absolute references and writable data.

On Intel Apple and x86-64 Android, C callers can also pass records of two or four `f32` fields by value. Two fields share one SSE register. If the remaining registers cannot hold the entire record, the caller passes it on the stack. The compiler rejects other by-value record parameters and record results on these exports.

On ARM64, a record of two or four `f32` fields takes one consecutive S register per field. The record and any other float arguments must fit in `s0` through `s7`. Integer arguments use a separate set of eight registers. The compiler rejects calls to imported functions that take these records, and rejects returning them by value.

For ARM64 static libraries, a record of three or more `Int` fields exceeds the 16-byte AAPCS64 limit. The caller passes a pointer to a copy, including when both functions belong to the same library. The compiler rejects returning these records by value and passing them to imported functions.

The `.in` and `.icore` frontends record scalar float widths before lowering. If a frontend leaves only a `Float` carrier, the ARM64, Microsoft x64 and Intel Apple or Android static library backends reject the export. For example, a Rust `f32` parameter without width metadata cannot safely be read as a C `double`.

For 64-bit Android, `--linkage static-lib` produces a position-independent ELF object for the NDK linker. The compiler rejects absolute text relocations. On x86-64, scalar float exports use the System V ABI; imported float signatures are unsupported. Neither mobile backend builds the final application or shared library. ARMv7 Android is unsupported.

`aarch64-unknown-linux-gnu` and `armv7-unknown-linux-gnueabihf` also emit minimal Linux executables for the same const-evaluated scalar subset. They use target-native Linux `exit` syscalls and are checked structurally on all hosts, with QEMU runtime checks when `qemu-aarch64` or `qemu-arm` is installed.

`in compile --target native --target-triple x86_64-pc-windows-msvc --linkage executable --entry answer --out target/answer.exe` emits a PE32+ AMD64 console executable whose entry imports `kernel32.dll!ExitProcess` and exits with the const-evaluated scalar value.

With `--linkage static-lib --profile lean --out target/example.lib`, the compiler writes an indexed archive containing one AMD64 COFF object. Microsoft x64 callers can use up to 16 `Int`, `Bool`, `f32` or `Float` arguments and an `Int`, `f32` or `Float` result. Records of two or four `f32` fields are accepted as arguments when the stack arguments and widened records fit in 120 bytes. Defined functions other than `main` are exported. Declared external functions can take up to four `Int` arguments and return `Int`. The caller supplies their definitions. Data relocations, frames requiring stack probes and unwinding across generated code are unsupported.

Run `scripts/check-native-windows-static.sh` with the built `in`, Clang and `lld-link` on `PATH`. It links the archives directly, runs the PE if `wine64` is available, and independently tests the relocation-free code with a Linux x86-64 `ms_abi` caller using GNU binutils.

`in compile --target native --target-triple aarch64-apple-darwin --linkage executable --entry answer --out target/Answer.app` emits a macOS `.app` bundle containing the owned AArch64 Mach-O executable plus `Info.plist` and `PkgInfo`. A normal host executable path without `.app` remains the host native route.

`in compile --target native --target-triple x86_64-unknown-linux-gnu --linkage executable --entry answer --out target/Answer.AppDir` emits a Linux AppDir with an `AppRun` ELF executable and desktop entry. `.AppImage` remains fail-closed with `native-package-not-implemented` until the repository owns an AppImage runtime and SquashFS writer.

Explicit `--target-triple` requests fail closed when the owned backend has no target/linkage implementation. They do not fall through to the host Mach-O path.

The runnable cross-artifact example lives in `apps/native-artifact-sample/`. Run `bash scripts/check-native-artifact-sample.sh` to build and inspect the supported ELF, PE, Mach-O bundle, AppDir, object, archive, and WASM outputs from one `.in` source file.

On Linux x86_64, `bash scripts/check-native-linkable-objects.sh` runs the x86_64 C harnesses locally and the ARM64 Linux and Android harnesses under QEMU. It requires `cc`, `clang`, `ld.lld` and `qemu-aarch64` on `PATH`. Other hosts skip this check.

`bash scripts/check-native-windows-executable.sh` validates the PE32+ import table and runs the generated `.exe` through Wine when Wine or Docker is available. This is a runtime smoke test, not a replacement for native Windows CI.

## Compile cache (Wave 6)

`in compile` hashes source path + content into `target/in/cache/<frontend_hash>/metadata.json`, storing the serialized owned compile report (including `frontend_hash`). Repeated compiles with the same frontend input reuse cached metadata when target, entry, and module id match.

## Scope

The native backend is the stage after source fronts, Core IR, textual SIL, and SIL analysis. It is responsible for turning a checked program into a runnable artifact without silently delegating code generation to a language toolchain.

| Area | First contract |
|------|----------------|
| Input | A checked Core IR subset with explicit functions, locals, calls, returns, and scalar values. |
| Output | `.bca` bytecode assembly on all hosts; Mach-O exit stubs on `aarch64-apple-darwin` for const-evaluable scalar entry functions. |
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
- `in-cli/src/native_backend.rs`: owns backend status records for bytecode and native targets.
- `in-cli/src/native_emit/`: emits the aarch64 Mach-O exit stub.
- `in-cli/src/compile_cache.rs`: owns compile metadata cache under `target/in/cache/`.
- `in-cli/src/owned_compile.rs`: owned `in compile` pipeline and reports.
